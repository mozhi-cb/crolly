//! crolly — a search-engine + web-crawler MZX native module (Rust).
//!
//! Exports:
//!   normalize_url(url)                                -> string
//!   extract_links(html, base)                         -> [url]
//!   fetch(url)                                        -> {ok,status,url,title,text,links,error}
//!   crawl(seeds, max_pages, opts?)                    -> {ok,pages,visited,crawled,error}
//!   search_docs(docs, query, limit)                   -> [hit]
//!   new_index()                                       -> handle (int)
//!   index_add(handle, id, title, text, url)           -> bool
//!   index_search(handle, query, limit)                -> [hit]
//!   free_index(handle)                                -> bool
//!
//! HTTP uses ureq with rustls (pure-Rust TLS), so the compiled .mzx carries no
//! system-OpenSSL dependency. HTML parsing uses scraper.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_int, CString, CStr};
use std::mem;
use std::slice;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use scraper::{ElementRef, Html, Node};

// =====================================================================
// MZX ABI
// =====================================================================

#[repr(C)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum MzType {
    Null = 0,
    Int = 1,
    Float = 2,
    String = 3,
    Bool = 4,
    Array = 5,
    Map = 6,
    Error = 7,
    Callback = 8,
}

#[repr(C)]
pub union MzValueAs {
    pub i: i64,
    pub f: f64,
    pub b: c_int,
    pub s: MzString,
    pub a: MzArray,
    pub m: MzMap,
    pub e: MzError,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MzString {
    pub ptr: *const c_char,
    pub len: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MzArray {
    pub items: *mut *mut MzValue,
    pub count: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MzMap {
    pub keys: *mut *const c_char,
    pub values: *mut *mut MzValue,
    pub count: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MzError {
    pub message: *const c_char,
}

#[repr(C)]
pub struct MzValue {
    pub r#type: MzType,
    pub r#as: MzValueAs,
}

pub type MzFn = unsafe extern "C" fn(*const MzValue, usize) -> *mut MzValue;

#[repr(C)]
pub struct MzExport {
    pub name: *const c_char,
    pub arity: c_int,
    pub func: MzFn,
}

#[repr(C)]
pub struct MzModuleDesc {
    pub name: *const c_char,
    pub version: *const c_char,
    pub abi: c_int,
    pub export_count: usize,
    pub exports: *const MzExport,
}

// =====================================================================
// MzValue constructors (owned; the host frees via mz_value_free)
// =====================================================================

unsafe fn new_value(t: MzType) -> *mut MzValue {
    let v = Box::new(MzValue { r#type: t, r#as: MzValueAs { i: 0 } });
    Box::into_raw(v)
}

unsafe fn new_int(n: i64) -> *mut MzValue {
    let v = new_value(MzType::Int);
    (*v).r#as.i = n;
    v
}

unsafe fn new_float(f: f64) -> *mut MzValue {
    let v = new_value(MzType::Float);
    (*v).r#as.f = f;
    v
}

unsafe fn new_bool(b: bool) -> *mut MzValue {
    let v = new_value(MzType::Bool);
    (*v).r#as.b = if b { 1 } else { 0 };
    v
}

unsafe fn new_string(s: &str) -> *mut MzValue {
    let v = new_value(MzType::String);
    // Strip embedded NULs, then allocate a NUL-terminated CString. `len` is the
    // byte length WITHOUT the terminator; the host requires ptr[len] == '\0'.
    let sanitized = s.replace('\0', "");
    let len = sanitized.len();
    let cstr = CString::new(sanitized).unwrap();
    (*v).r#as.s = MzString { ptr: cstr.into_raw(), len };
    v
}

unsafe fn new_array(items: Vec<*mut MzValue>) -> *mut MzValue {
    let v = new_value(MzType::Array);
    let count = items.len();
    let mut ptrs = Vec::with_capacity(count);
    ptrs.extend(items);
    let raw = ptrs.as_mut_ptr();
    mem::forget(ptrs);
    (*v).r#as.a = MzArray { items: raw, count };
    v
}

unsafe fn new_map(keys: Vec<String>, values: Vec<*mut MzValue>) -> *mut MzValue {
    let v = new_value(MzType::Map);
    let count = keys.len();
    let mut key_ptrs: Vec<*const c_char> = Vec::with_capacity(count);
    for k in keys {
        let sanitized = k.replace('\0', "");
        key_ptrs.push(CString::new(sanitized).unwrap().into_raw());
    }
    let kraw = key_ptrs.as_mut_ptr();
    mem::forget(key_ptrs);
    let mut vals = Vec::with_capacity(count);
    // values are already owned; move them in preserving order
    vals.extend(values);
    let vraw = vals.as_mut_ptr();
    mem::forget(vals);
    (*v).r#as.m = MzMap { keys: kraw, values: vraw, count };
    v
}

unsafe fn new_error(msg: &str) -> *mut MzValue {
    let v = new_value(MzType::Error);
    let c = CString::new(msg).unwrap_or_else(|_| CString::new("error").unwrap());
    (*v).r#as.e.message = c.into_raw();
    v
}

// =====================================================================
// MzValue readers (borrow; the host owns the arg array)
// =====================================================================

unsafe fn v_str(v: &MzValue) -> String {
    match v.r#type {
        MzType::String => {
            let s = &v.r#as.s;
            if s.ptr.is_null() {
                String::new()
            } else {
                String::from_utf8_lossy(slice::from_raw_parts(s.ptr as *const u8, s.len))
                    .into_owned()
            }
        }
        MzType::Int => format!("{}", v.r#as.i),
        MzType::Float => format!("{}", v.r#as.f),
        _ => String::new(),
    }
}

unsafe fn v_int(v: &MzValue) -> i64 {
    match v.r#type {
        MzType::Int => v.r#as.i,
        MzType::Float => v.r#as.f as i64,
        _ => 0,
    }
}

unsafe fn v_bool(v: &MzValue) -> bool {
    v.r#type == MzType::Bool && v.r#as.b != 0
}

unsafe fn v_as_array<'a>(v: &'a MzValue) -> Option<&'a [*mut MzValue]> {
    if v.r#type != MzType::Array {
        return None;
    }
    let count = v.r#as.a.count;
    if count == 0 {
        return Some(&[]);
    }
    Some(slice::from_raw_parts(v.r#as.a.items, count))
}

unsafe fn v_map_get<'a>(v: &'a MzValue, key: &str) -> Option<&'a MzValue> {
    if v.r#type != MzType::Map {
        return None;
    }
    let m = &v.r#as.m;
    let kbytes = key.as_bytes();
    for i in 0..m.count {
        let kptr = *m.keys.add(i);
        if kptr.is_null() {
            continue;
        }
        let k = CStr::from_ptr(kptr).to_string_lossy();
        if k.as_bytes() == kbytes {
            let vptr = *m.values.add(i);
            if vptr.is_null() {
                return None;
            }
            return Some(&*vptr);
        }
    }
    None
}

/// The runtime passes `args` as a pointer to a single MzValue that IS an array
/// of the call's arguments (confirmed against the interpreter call site).
unsafe fn args_of<'a>(args: *const MzValue) -> Option<&'a [*mut MzValue]> {
    if args.is_null() {
        return None;
    }
    let root = &*args;
    if root.r#type != MzType::Array {
        return None;
    }
    let count = root.r#as.a.count;
    if count == 0 {
        return Some(&[]);
    }
    Some(slice::from_raw_parts(root.r#as.a.items, count))
}

// =====================================================================
// URL utilities
// =====================================================================

fn url_scheme(url: &str) -> Option<String> {
    let i = url.find("://")?;
    Some(url[..i].to_lowercase())
}

fn strip_fragment(url: &str) -> String {
    match url.find('#') {
        Some(i) => url[..i].to_string(),
        None => url.to_string(),
    }
}

fn strip_query_fragment(url: &str) -> String {
    let s = strip_fragment(url);
    match s.find('?') {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// "https://host" (scheme + authority, no path).
fn scheme_host(url: &str) -> String {
    match url.find("://") {
        Some(i) => {
            let rest = &url[i + 3..];
            let end = rest.find('/').unwrap_or(rest.len());
            format!("{}://{}", &url[..i], &rest[..end])
        }
        None => String::new(),
    }
}

fn url_host(url: &str) -> String {
    let sh = scheme_host(url);
    let hostport = match sh.find("://") {
        Some(i) => &sh[i + 3..],
        None => &sh,
    };
    let host = hostport.rsplit('@').next().unwrap_or(hostport);
    let host = host.split(':').next().unwrap_or(host);
    host.to_lowercase()
}

/// Resolve "." / ".." segments, preserving the scheme://host prefix and any
/// leading slash. Pragmatic (not full RFC 3986) but covers normal web URLs.
fn collapse_dots(url: &str) -> String {
    let (prefix, path) = match url.find("://") {
        Some(i) => {
            let rest = &url[i + 3..];
            match rest.find('/') {
                Some(j) => (url[..i + 3 + j].to_string(), rest[j..].to_string()),
                None => (url.to_string(), String::new()),
            }
        }
        None => (String::new(), url.to_string()),
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            ".." => {
                stack.pop();
            }
            "." | "" => {}
            _ => stack.push(seg),
        }
    }
    let mut collapsed = stack.join("/");
    if path.starts_with('/') {
        collapsed = format!("/{}", collapsed);
    }
    format!("{}{}", prefix, collapsed)
}

fn normalize_url(url: &str) -> String {
    let mut u = url.trim().to_string();
    if u.is_empty() {
        return u;
    }
    // Drop the fragment.
    u = strip_fragment(&u);
    // Lowercase scheme and authority.
    if let Some(i) = u.find("://") {
        let scheme = u[..i].to_lowercase();
        let rest = &u[i + 3..];
        let auth_end = rest.find('/').unwrap_or(rest.len());
        let auth = rest[..auth_end].to_lowercase();
        let path = &rest[auth_end..];
        // Strip default ports.
        let auth = if (scheme == "http" && auth.ends_with(":80"))
            || (scheme == "https" && auth.ends_with(":443"))
        {
            auth.trim_end_matches(":80").trim_end_matches(":443").to_string()
        } else {
            auth
        };
        u = format!("{}://{}{}", scheme, auth, path);
    }
    collapse_dots(&u)
}

/// Resolve `href` (possibly relative) against `base`. Returns "" for
/// non-HTTP schemes (javascript:, mailto:, data:, tel:, ...).
fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        if href.is_empty() {
            return normalize_url(base);
        }
        // fragment-only: attach to the base without its fragment
        return normalize_url(&format!("{}{}", strip_fragment(base), href));
    }
    let hl = href.to_lowercase();
    if hl.starts_with("http://") || hl.starts_with("https://") {
        return normalize_url(href);
    }
    if hl.starts_with("//") {
        let scheme = url_scheme(base).unwrap_or_else(|| "https".to_string());
        return normalize_url(&format!("{}:{}", scheme, href));
    }
    // Reject other schemes (javascript:, mailto:, data:, tel:, ...).
    if let Some(colon) = hl.find(':') {
        let scheme_part = &hl[..colon];
        if !scheme_part.is_empty()
            && scheme_part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
        {
            return String::new();
        }
    }
    if href.starts_with('/') {
        return normalize_url(&format!("{}{}", scheme_host(base), href));
    }
    // Relative path: resolve against the base's directory.
    let base_path = strip_query_fragment(base);
    let dir = match base_path.rfind('/') {
        Some(i) => &base_path[..=i],
        None => "",
    };
    collapse_dots(&format!("{}{}", dir, href))
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

// =====================================================================
// HTML extraction (scraper)
// =====================================================================

fn extract_title(html: &str) -> String {
    let doc = Html::parse_document(html);
    match scraper::Selector::parse("title") {
        Ok(sel) => doc
            .select(&sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(""))
            .unwrap_or_default()
            .trim()
            .to_string(),
        Err(_) => String::new(),
    }
}

fn collect_text(el: ElementRef, out: &mut String) {
    for node in el.children() {
        match node.value() {
            Node::Text(t) => {
                out.push_str(t);
                out.push(' ');
            }
            Node::Element(_) => {
                if let Some(child) = ElementRef::wrap(node) {
                    let name = child.value().name().to_lowercase();
                    if name == "script" || name == "style" || name == "noscript" {
                        continue;
                    }
                    collect_text(child, out);
                }
            }
            _ => {}
        }
    }
}

fn extract_text(html: &str) -> String {
    let doc = Html::parse_document(html);
    let sel = match scraper::Selector::parse("body") {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    match doc.select(&sel).next() {
        Some(b) => {
            let mut out = String::new();
            collect_text(b, &mut out);
            out.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        None => String::new(),
    }
}

fn extract_links(html: &str, base: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let sel = match scraper::Selector::parse("a[href]") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for el in doc.select(&sel) {
        if let Some(href) = el.value().attr("href") {
            let abs = resolve_url(base, href);
            if abs.is_empty() || !is_http_url(&abs) {
                continue;
            }
            if seen.insert(abs.clone()) {
                out.push(abs);
            }
        }
    }
    out
}

// =====================================================================
// HTTP fetch (ureq + rustls)
// =====================================================================

struct FetchResult {
    status: u16,
    body: String,
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(timeout)
        .user_agent(concat!("crolly/", env!("CARGO_PKG_VERSION"), " (+https://github.com/mozhi-cb/crolly)"))
        .build()
}

fn fetch_url(url: &str, timeout: Duration) -> Result<FetchResult, String> {
    let agent = http_agent(timeout);
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("fetch failed: {}", e))?;
    let status = resp.status();
    let body = resp
        .into_string()
        .map_err(|e| format!("read body failed: {}", e))?;
    Ok(FetchResult { status, body })
}

// =====================================================================
// Crawler (one-shot breadth-first)
// =====================================================================

struct Page {
    url: String,
    status: u16,
    title: String,
    text: String,
    links: Vec<String>,
}

struct CrawlOptions {
    same_host: bool,
    delay_ms: u64,
    timeout: Duration,
}

const MAX_TEXT: usize = 200_000; // cap stored page text
const MAX_LINKS_PER_PAGE: usize = 500;
const HARD_MAX_PAGES: usize = 1000;

fn crawl_bfs(seeds: Vec<String>, max_pages: usize, opts: &CrawlOptions) -> (Vec<Page>, Vec<String>) {
    let max_pages = max_pages.min(HARD_MAX_PAGES);
    let mut visited: HashSet<String> = HashSet::new();
    let mut frontier: VecDeque<String> = VecDeque::new();
    for s in &seeds {
        let n = normalize_url(s);
        if is_http_url(&n) && visited.insert(n.clone()) {
            frontier.push_back(n);
        }
    }
    let host = seeds
        .first()
        .map(|s| url_host(&normalize_url(s)))
        .unwrap_or_default();

    let mut pages: Vec<Page> = Vec::new();
    let mut failed = 0usize;
    while let Some(url) = frontier.pop_front() {
        if pages.len() >= max_pages {
            break;
        }
        if opts.delay_ms > 0 && !pages.is_empty() {
            std::thread::sleep(Duration::from_millis(opts.delay_ms));
        }
        match fetch_url(&url, opts.timeout) {
            Ok(f) => {
                let title = extract_title(&f.body);
                let mut text = extract_text(&f.body);
                if text.len() > MAX_TEXT {
                    text.truncate(MAX_TEXT);
                }
                let mut links = extract_links(&f.body, &url);
                links.truncate(MAX_LINKS_PER_PAGE);
                pages.push(Page { url: url.clone(), status: f.status, title, text, links: links.clone() });
                for l in links {
                    if opts.same_host && url_host(&l) != host {
                        continue;
                    }
                    if visited.insert(l.clone()) {
                        frontier.push_back(l);
                    }
                }
            }
            Err(_) => {
                failed += 1;
                if failed > max_pages.saturating_mul(3) + 10 {
                    break; // too many consecutive failures; stop early
                }
            }
        }
    }
    let visited_list: Vec<String> = visited.into_iter().collect();
    (pages, visited_list)
}

// =====================================================================
// BM25 search index
// =====================================================================

fn ends_with(w: &str, suffix: &str) -> bool {
    w.len() >= suffix.len() && &w[w.len() - suffix.len()..] == suffix
}

fn ends_with_double(w: &[char]) -> bool {
    w.len() >= 2 && w[w.len() - 1] == w[w.len() - 2]
}

/// Small English stemmer (folds ing/ed/ies/s endings). Best-effort.
fn stem(word: &str) -> String {
    let mut chars: Vec<char> = word.chars().collect();
    let n = chars.len();
    if ends_with(word, "ies") && n > 4 {
        chars.truncate(n - 3);
        chars.push('y');
    } else if ends_with(word, "ing") && n > 5 {
        chars.truncate(n - 3);
        if ends_with_double(&chars) {
            chars.pop();
        }
    } else if ends_with(word, "ed") && n > 4 {
        chars.truncate(n - 2);
        if ends_with_double(&chars) {
            chars.pop();
        }
    } else if ends_with(word, "s") && !ends_with(word, "ss") && n > 3 {
        chars.pop();
    }
    chars.into_iter().collect()
}

fn tokenize(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut raw: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in lower.chars() {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            raw.push(mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        raw.push(cur);
    }
    raw.into_iter()
        .map(|t| stem(&t))
        .filter(|t| t.chars().count() >= 2)
        .collect()
}

struct Doc {
    id: String,
    title: String,
    text: String,
    url: String,
}

struct SearchIndex {
    docs: HashMap<String, Doc>,
    postings: HashMap<String, HashMap<String, i64>>,
    lengths: HashMap<String, usize>,
    total_len: usize,
}

const K1: f64 = 1.5;
const B: f64 = 0.75;

impl SearchIndex {
    fn new() -> Self {
        SearchIndex {
            docs: HashMap::new(),
            postings: HashMap::new(),
            lengths: HashMap::new(),
            total_len: 0,
        }
    }

    fn add(&mut self, id: String, title: String, text: String, url: String) {
        // Title is indexed twice-weighted (repeated), like the reference impl.
        let indexed = format!("{} {} {}", title, title, text);
        let tokens = tokenize(&indexed);
        let mut tf: HashMap<String, i64> = HashMap::new();
        for t in &tokens {
            *tf.entry(t.clone()).or_insert(0) += 1;
        }
        self.lengths.insert(id.clone(), tokens.len());
        self.total_len += tokens.len();
        for (term, count) in tf {
            self.postings
                .entry(term)
                .or_default()
                .insert(id.clone(), count);
        }
        self.docs.insert(id.clone(), Doc { id, title, text, url });
    }

    fn avg_len(&self) -> f64 {
        let n = self.docs.len();
        if n == 0 {
            return 1.0;
        }
        self.total_len as f64 / n as f64
    }

    fn search(&self, query: &str, limit: usize) -> Vec<(String, f64)> {
        let qtokens = tokenize(query);
        if qtokens.is_empty() || self.docs.is_empty() {
            return Vec::new();
        }
        let mut terms: Vec<String> = Vec::new();
        for t in qtokens {
            if !terms.contains(&t) {
                terms.push(t);
            }
        }
        let n = self.docs.len() as f64;
        let avgdl = self.avg_len();
        let mut scores: HashMap<String, f64> = HashMap::new();
        for term in &terms {
            if let Some(plist) = self.postings.get(term) {
                let df = plist.len() as f64;
                let idf = (((n - df + 0.5) / (df + 0.5)) + 1.0).ln();
                for (doc_id, tf) in plist {
                    let dl = *self.lengths.get(doc_id).unwrap_or(&1) as f64;
                    let tff = *tf as f64;
                    let denom = tff + K1 * (1.0 - B + B * dl / avgdl);
                    let contrib = idf * (tff * (K1 + 1.0)) / denom;
                    *scores.entry(doc_id.clone()).or_insert(0.0) += contrib;
                }
            }
        }
        let mut hits: Vec<(String, f64)> = scores
            .into_iter()
            .filter(|(_, s)| *s > 0.0)
            .collect();
        hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        hits.truncate(limit);
        hits
    }
}

fn make_snippet(text: &str, terms: &[String]) -> String {
    let lower = text.to_lowercase();
    let mut pos: isize = -1;
    for t in terms {
        if t.chars().count() < 3 {
            continue;
        }
        if let Some(i) = lower.find(t.as_str()) {
            let ip = i as isize;
            if pos < 0 || ip < pos {
                pos = ip;
            }
        }
    }
    if pos < 0 {
        return if text.len() > 160 {
            format!("{}...", safe_slice(text, 0, 160))
        } else {
            text.to_string()
        };
    }
    let start = (pos - 50).max(0) as usize;
    let end = (start + 160).min(text.len());
    let mut snip = safe_slice(text, start, end).to_string();
    if start > 0 {
        snip = format!("...{}", snip);
    }
    if end < text.len() {
        snip.push_str("...");
    }
    snip
}

/// Byte-slice that lands on a char boundary.
fn safe_slice(s: &str, start: usize, end: usize) -> &str {
    let start = floor_char_boundary(s, start);
    let end = floor_char_boundary(s, end.min(s.len()));
    if start <= end {
        &s[start..end]
    } else {
        ""
    }
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

// =====================================================================
// Index handle registry (stateful search indexes)
// =====================================================================

static INDEXES: Mutex<Vec<(i64, SearchIndex)>> = Mutex::new(Vec::new());
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

// =====================================================================
// Exported functions
// =====================================================================

unsafe extern "C" fn fn_normalize_url(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) => x,
        None => return new_error("normalize_url: expected (url)"),
    };
    if items.is_empty() || items[0].is_null() {
        return new_error("normalize_url: expected (url)");
    }
    let url = v_str(&*items[0]);
    new_string(&normalize_url(&url))
}

unsafe extern "C" fn fn_extract_links(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if x.len() >= 2 => x,
        _ => return new_error("extract_links: expected (html, base)"),
    };
    let html = v_str(&*items[0]);
    let base = v_str(&*items[1]);
    let links = extract_links(&html, &base);
    let vals: Vec<*mut MzValue> = links.iter().map(|l| new_string(l)).collect();
    new_array(vals)
}

unsafe extern "C" fn fn_fetch(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if !x.is_empty() && !x[0].is_null() => x,
        _ => return new_error("fetch: expected (url)"),
    };
    let url = v_str(&*items[0]);
    let timeout = Duration::from_secs(15);
    match fetch_url(&url, timeout) {
        Ok(f) => {
            let title = extract_title(&f.body);
            let mut text = extract_text(&f.body);
            if text.len() > MAX_TEXT {
                text.truncate(MAX_TEXT);
            }
            let links = extract_links(&f.body, &url);
            let link_vals: Vec<*mut MzValue> = links.iter().map(|l| new_string(l)).collect();
            new_map(
                vec!["ok".into(), "status".into(), "url".into(), "title".into(), "text".into(), "links".into(), "error".into()],
                vec![
                    new_bool(true),
                    new_int(f.status as i64),
                    new_string(&url),
                    new_string(&title),
                    new_string(&text),
                    new_array(link_vals),
                    new_string(""),
                ],
            )
        }
        Err(e) => new_map(
            vec!["ok".into(), "status".into(), "url".into(), "title".into(), "text".into(), "links".into(), "error".into()],
            vec![
                new_bool(false),
                new_int(0),
                new_string(&url),
                new_string(""),
                new_string(""),
                new_array(Vec::new()),
                new_string(&e),
            ],
        ),
    }
}

unsafe extern "C" fn fn_crawl(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if x.len() >= 2 => x,
        _ => return new_error("crawl: expected (seeds, max_pages[, opts])"),
    };
    // seeds: array of urls, or a single url string
    let seeds_val = &*items[0];
    let mut seeds: Vec<String> = Vec::new();
    if let Some(arr) = v_as_array(seeds_val) {
        for s in arr {
            if s.is_null() {
                continue;
            }
            seeds.push(v_str(&**s));
        }
    } else {
        seeds.push(v_str(seeds_val));
    }
    let max_pages = v_int(&*items[1]).max(0) as usize;

    // opts (optional map): {same_host, delay_ms, timeout_ms}
    let mut same_host = true;
    let mut delay_ms = 0u64;
    let mut timeout = Duration::from_secs(15);
    if items.len() >= 3 && !items[2].is_null() {
        let opts = &*items[2];
        if let Some(sh) = v_map_get(opts, "same_host") {
            same_host = v_bool(sh);
        }
        if let Some(d) = v_map_get(opts, "delay_ms") {
            delay_ms = v_int(d).max(0) as u64;
        }
        if let Some(t) = v_map_get(opts, "timeout_ms") {
            let t = v_int(t).max(1) as u64;
            timeout = Duration::from_millis(t);
        }
    }
    let opts = CrawlOptions { same_host, delay_ms, timeout };

    let (pages, visited) = crawl_bfs(seeds, max_pages, &opts);

    let mut page_vals: Vec<*mut MzValue> = Vec::new();
    for p in &pages {
        let link_vals: Vec<*mut MzValue> = p.links.iter().map(|l| new_string(l)).collect();
        page_vals.push(new_map(
            vec!["url".into(), "status".into(), "title".into(), "text".into(), "links".into()],
            vec![
                new_string(&p.url),
                new_int(p.status as i64),
                new_string(&p.title),
                new_string(&p.text),
                new_array(link_vals),
            ],
        ));
    }
    let visited_vals: Vec<*mut MzValue> = visited.iter().map(|u| new_string(u)).collect();
    new_map(
        vec!["ok".into(), "pages".into(), "visited".into(), "crawled".into(), "error".into()],
        vec![
            new_bool(true),
            new_array(page_vals),
            new_array(visited_vals),
            new_int(pages.len() as i64),
            new_string(""),
        ],
    )
}

/// Build hit values from (doc_id, score) pairs.
unsafe fn build_hits(index: &SearchIndex, hits: Vec<(String, f64)>, terms: &[String]) -> Vec<*mut MzValue> {
    let mut out = Vec::new();
    for (doc_id, score) in hits {
        let doc = match index.docs.get(&doc_id) {
            Some(d) => d,
            None => continue,
        };
        let snippet = make_snippet(&doc.text, terms);
        out.push(new_map(
            vec!["id".into(), "title".into(), "url".into(), "score".into(), "snippet".into()],
            vec![
                new_string(&doc.id),
                new_string(&doc.title),
                new_string(&doc.url),
                new_float(score),
                new_string(&snippet),
            ],
        ));
    }
    out
}

unsafe extern "C" fn fn_search_docs(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if x.len() >= 2 => x,
        _ => return new_error("search_docs: expected (docs, query[, limit])"),
    };
    let docs_val = &*items[0];
    let query = v_str(&*items[1]);
    let limit = if items.len() >= 3 && !items[2].is_null() {
        v_int(&*items[2]).max(1) as usize
    } else {
        10
    };

    let mut index = SearchIndex::new();
    if let Some(arr) = v_as_array(docs_val) {
        let mut auto = 0i64;
        for d in arr {
            if d.is_null() {
                continue;
            }
            let dv = &**d;
            let id = match v_map_get(dv, "id") {
                Some(v) if !v_str(v).is_empty() => v_str(v),
                _ => {
                    auto += 1;
                    format!("doc-{}", auto)
                }
            };
            let title = v_map_get(dv, "title").map(|v| v_str(v)).unwrap_or_default();
            let text = v_map_get(dv, "text").map(|v| v_str(v)).unwrap_or_default();
            let url = v_map_get(dv, "url").map(|v| v_str(v)).unwrap_or_default();
            index.add(id, title, text, url);
        }
    }
    let terms: Vec<String> = {
        let mut t: Vec<String> = Vec::new();
        for tok in tokenize(&query) {
            if !t.contains(&tok) {
                t.push(tok);
            }
        }
        t
    };
    let hits = index.search(&query, limit);
    let vals = build_hits(&index, hits, &terms);
    new_array(vals)
}

unsafe extern "C" fn fn_new_index(_args: *const MzValue, _argc: usize) -> *mut MzValue {
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::SeqCst);
    match INDEXES.lock() {
        Ok(mut guard) => guard.push((handle, SearchIndex::new())),
        Err(_) => return new_error("new_index: lock poisoned"),
    }
    new_int(handle)
}

unsafe extern "C" fn fn_index_add(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if x.len() >= 5 => x,
        _ => return new_error("index_add: expected (handle, id, title, text, url)"),
    };
    let handle = v_int(&*items[0]);
    let id = v_str(&*items[1]);
    let title = v_str(&*items[2]);
    let text = v_str(&*items[3]);
    let url = v_str(&*items[4]);
    match INDEXES.lock() {
        Ok(mut guard) => {
            if let Some(slot) = guard.iter_mut().find(|(h, _)| *h == handle) {
                slot.1.add(id, title, text, url);
                new_bool(true)
            } else {
                new_bool(false)
            }
        }
        Err(_) => new_error("index_add: lock poisoned"),
    }
}

unsafe extern "C" fn fn_index_search(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if x.len() >= 2 => x,
        _ => return new_error("index_search: expected (handle, query[, limit])"),
    };
    let handle = v_int(&*items[0]);
    let query = v_str(&*items[1]);
    let limit = if items.len() >= 3 && !items[2].is_null() {
        v_int(&*items[2]).max(1) as usize
    } else {
        10
    };
    let guard = match INDEXES.lock() {
        Ok(g) => g,
        Err(_) => return new_error("index_search: lock poisoned"),
    };
    let index = match guard.iter().find(|(h, _)| *h == handle) {
        Some((_, idx)) => idx,
        None => return new_array(Vec::new()),
    };
    let terms: Vec<String> = {
        let mut t: Vec<String> = Vec::new();
        for tok in tokenize(&query) {
            if !t.contains(&tok) {
                t.push(tok);
            }
        }
        t
    };
    let hits = index.search(&query, limit);
    let vals = build_hits(index, hits, &terms);
    new_array(vals)
}

unsafe extern "C" fn fn_free_index(args: *const MzValue, _argc: usize) -> *mut MzValue {
    let items = match args_of(args) {
        Some(x) if !x.is_empty() && !x[0].is_null() => x,
        _ => return new_error("free_index: expected (handle)"),
    };
    let handle = v_int(&*items[0]);
    match INDEXES.lock() {
        Ok(mut guard) => {
            let before = guard.len();
            guard.retain(|(h, _)| *h != handle);
            new_bool(guard.len() < before)
        }
        Err(_) => new_error("free_index: lock poisoned"),
    }
}

// =====================================================================
// Module descriptor
// =====================================================================

static NAME: &[u8] = b"crolly\0";
static VERSION: &[u8] = b"0.2.0\0";

static EXP_NORMALIZE: &[u8] = b"normalize_url\0";
static EXP_EXTRACT_LINKS: &[u8] = b"extract_links\0";
static EXP_FETCH: &[u8] = b"fetch\0";
static EXP_CRAWL: &[u8] = b"crawl\0";
static EXP_SEARCH_DOCS: &[u8] = b"search_docs\0";
static EXP_NEW_INDEX: &[u8] = b"new_index\0";
static EXP_INDEX_ADD: &[u8] = b"index_add\0";
static EXP_INDEX_SEARCH: &[u8] = b"index_search\0";
static EXP_FREE_INDEX: &[u8] = b"free_index\0";

/// Newtype that lets read-only C descriptor structs (which contain raw
/// pointers, so are not `Sync` by default) live in `static` items. The
/// descriptor data is immutable after module init, so sharing it across
/// threads is safe.
struct Frozen<T>(T);
unsafe impl<T> Sync for Frozen<T> {}

static EXPORTS: Frozen<[MzExport; 9]> = Frozen([
    MzExport { name: EXP_NORMALIZE.as_ptr() as *const c_char, arity: 1, func: fn_normalize_url },
    MzExport { name: EXP_EXTRACT_LINKS.as_ptr() as *const c_char, arity: 2, func: fn_extract_links },
    MzExport { name: EXP_FETCH.as_ptr() as *const c_char, arity: 1, func: fn_fetch },
    MzExport { name: EXP_CRAWL.as_ptr() as *const c_char, arity: 2, func: fn_crawl },
    MzExport { name: EXP_SEARCH_DOCS.as_ptr() as *const c_char, arity: 2, func: fn_search_docs },
    MzExport { name: EXP_NEW_INDEX.as_ptr() as *const c_char, arity: 0, func: fn_new_index },
    MzExport { name: EXP_INDEX_ADD.as_ptr() as *const c_char, arity: 5, func: fn_index_add },
    MzExport { name: EXP_INDEX_SEARCH.as_ptr() as *const c_char, arity: 2, func: fn_index_search },
    MzExport { name: EXP_FREE_INDEX.as_ptr() as *const c_char, arity: 1, func: fn_free_index },
]);

static DESC: Frozen<MzModuleDesc> = Frozen(MzModuleDesc {
    name: NAME.as_ptr() as *const c_char,
    version: VERSION.as_ptr() as *const c_char,
    abi: 1, // MZX_ABI_VERSION
    export_count: 9,
    exports: EXPORTS.0.as_ptr(),
});

#[no_mangle]
pub unsafe extern "C" fn mz_module_init() -> *const MzModuleDesc {
    &DESC.0 as *const MzModuleDesc
}

#[no_mangle]
pub unsafe extern "C" fn mz_value_free(v: *mut MzValue) {
    if v.is_null() {
        return;
    }
    let val = Box::from_raw(v);
    match val.r#type {
        MzType::String => {
            // Allocated by CString::new in new_string; free with the canonical
            // inverse (the host only ever frees values this module returned).
            if !val.r#as.s.ptr.is_null() {
                drop(CString::from_raw(val.r#as.s.ptr as *mut c_char));
            }
        }
        MzType::Error => {
            if !val.r#as.e.message.is_null() {
                drop(CString::from_raw(val.r#as.e.message as *mut c_char));
            }
        }
        MzType::Array => {
            if !val.r#as.a.items.is_null() {
                let items = Vec::from_raw_parts(
                    val.r#as.a.items,
                    val.r#as.a.count,
                    val.r#as.a.count,
                );
                for item in items {
                    if !item.is_null() {
                        mz_value_free(item);
                    }
                }
            }
        }
        MzType::Map => {
            if !val.r#as.m.keys.is_null() {
                let keys = Vec::from_raw_parts(
                    val.r#as.m.keys as *mut *mut c_char,
                    val.r#as.m.count,
                    val.r#as.m.count,
                );
                for k in keys {
                    if !k.is_null() {
                        drop(CString::from_raw(k));
                    }
                }
            }
            if !val.r#as.m.values.is_null() {
                let vals = Vec::from_raw_parts(
                    val.r#as.m.values,
                    val.r#as.m.count,
                    val.r#as.m.count,
                );
                for item in vals {
                    if !item.is_null() {
                        mz_value_free(item);
                    }
                }
            }
        }
        _ => {}
    }
}