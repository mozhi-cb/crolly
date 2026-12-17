//! crolly — MZX native module (Rust).
//!
//! Exports:
//!   add(a, b) -> int

use std::ffi::{c_char, c_int, CString};
use std::slice;

#[repr(C)]
#[derive(Copy, Clone)]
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

unsafe fn new_value(t: MzType) -> *mut MzValue {
    let v = Box::new(MzValue {
        r#type: t,
        r#as: MzValueAs { i: 0 },
    });
    Box::into_raw(v)
}

unsafe fn new_int(n: i64) -> *mut MzValue {
    let v = new_value(MzType::Int);
    (*v).r#as.i = n;
    v
}

unsafe fn new_error(msg: &str) -> *mut MzValue {
    let v = new_value(MzType::Error);
    let c = CString::new(msg).unwrap_or_else(|_| CString::new("error").unwrap());
    (*v).r#as.e.message = c.into_raw();
    v
}

unsafe extern "C" fn fn_add(args: *const MzValue, _argc: usize) -> *mut MzValue {
    if args.is_null() {
        return new_error("add: expected 2 integer arguments");
    }
    let root = &*args;
    if !matches!(root.r#type, MzType::Array) || root.r#as.a.count < 2 {
        return new_error("add: expected 2 integer arguments");
    }
    let items = slice::from_raw_parts(root.r#as.a.items, root.r#as.a.count);
    if items[0].is_null() || items[1].is_null() {
        return new_error("add: expected 2 integer arguments");
    }
    let a = &*items[0];
    let b = &*items[1];
    if !matches!(a.r#type, MzType::Int) || !matches!(b.r#type, MzType::Int) {
        return new_error("add: both arguments must be integers");
    }
    new_int(a.r#as.i + b.r#as.i)
}

static NAME: &[u8] = b"crolly\0";
static VERSION: &[u8] = b"0.1.0\0";
static EXPORT_ADD: &[u8] = b"add\0";

/// Newtype that lets read-only C descriptor structs (which contain raw
/// pointers, so are not `Sync` by default) live in `static` items. The
/// descriptor data is immutable after module init, so sharing it across
/// threads is safe.
struct Frozen<T>(T);
unsafe impl<T> Sync for Frozen<T> {}

static EXPORTS: Frozen<[MzExport; 1]> = Frozen([MzExport {
    name: EXPORT_ADD.as_ptr() as *const c_char,
    arity: 2,
    func: fn_add,
}]);

static DESC: Frozen<MzModuleDesc> = Frozen(MzModuleDesc {
    name: NAME.as_ptr() as *const c_char,
    version: VERSION.as_ptr() as *const c_char,
    abi: 1, // MZX_ABI_VERSION
    export_count: 1,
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
            if !val.r#as.s.ptr.is_null() {
                let len = val.r#as.s.len;
                let s = Vec::from_raw_parts(val.r#as.s.ptr as *mut u8, len + 1, len + 1);
                drop(s);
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
