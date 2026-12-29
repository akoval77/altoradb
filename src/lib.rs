//! P0: identify calls to the client ABI without creating an Oracle environment.
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::ptr::null_mut;

type Ptr = *mut c_void;
type Alloc = Option<unsafe extern "C" fn(Ptr, usize) -> Ptr>;
type Realloc = Option<unsafe extern "C" fn(Ptr, Ptr, usize) -> Ptr>;
type Free = Option<unsafe extern "C" fn(Ptr, Ptr)>;
const OCI_ERROR: i32 = -1;

// No argument values, no append, no logging unless enabled for this process.
// The first successful exclusive create records one name even across DLL reloads.
fn mark(name: &str) {
    if let Some(dir) = std::env::var_os("ALTORA_OCI_PROBE_DIR") {
        let dir = Path::new(&dir);
        if dir.is_absolute() {
            let pid = std::process::id();
            let first = dir.join(format!("altora-{pid}-first.txt"));
            if let Ok(mut output) = OpenOptions::new().write(true).create_new(true).open(first) {
                let _ = output.write_all(name.as_bytes());
            }
            let file = dir.join(format!("altora-{pid}-{name}.called"));
            let _ = OpenOptions::new().write(true).create_new(true).open(file);
        }
    }
}

/// Report this probe's own version.
///
/// # Safety
/// Each non-null output must be writable for one aligned 32-bit integer.
#[no_mangle]
pub unsafe extern "C" fn OCIClientVersion(
    major: *mut i32,
    minor: *mut i32,
    update: *mut i32,
    patch: *mut i32,
    port: *mut i32,
) {
    mark("OCIClientVersion");
    for (out, value) in [major, minor, update, patch, port]
        .into_iter()
        .zip([0, 1, 0, 0, 0])
    {
        if !out.is_null() {
            unsafe { out.write(value) };
        }
    }
}

#[no_mangle]
pub extern "C" fn OCIInitialize(
    _mode: u32,
    _ctx: Ptr,
    _alloc: Alloc,
    _realloc: Realloc,
    _free: Free,
) -> i32 {
    mark("OCIInitialize");
    OCI_ERROR
}

unsafe fn unavailable(env: *mut Ptr, user: *mut Ptr) -> i32 {
    for out in [env, user] {
        if !out.is_null() {
            unsafe { out.write(null_mut()) };
        }
    }
    OCI_ERROR
}

/// # Safety
/// Non-null env and user outputs must each be writable for one aligned pointer.
#[no_mangle]
pub unsafe extern "C" fn OCIEnvInit(
    env: *mut Ptr,
    _mode: u32,
    _extra: usize,
    user: *mut Ptr,
) -> i32 {
    mark("OCIEnvInit");
    unsafe { unavailable(env, user) }
}

/// # Safety
/// Non-null env and user outputs must each be writable for one aligned pointer.
#[no_mangle]
pub unsafe extern "C" fn OCIEnvCreate(
    env: *mut Ptr,
    _mode: u32,
    _ctx: Ptr,
    _alloc: Alloc,
    _realloc: Realloc,
    _free: Free,
    _extra: usize,
    user: *mut Ptr,
) -> i32 {
    mark("OCIEnvCreate");
    unsafe { unavailable(env, user) }
}

/// # Safety
/// Non-null env and user outputs must each be writable for one aligned pointer.
#[no_mangle]
pub unsafe extern "C" fn OCIEnvNlsCreate(
    env: *mut Ptr,
    _mode: u32,
    _ctx: Ptr,
    _alloc: Alloc,
    _realloc: Realloc,
    _free: Free,
    _extra: usize,
    user: *mut Ptr,
    _charset: u16,
    _ncharset: u16,
) -> i32 {
    mark("OCIEnvNlsCreate");
    unsafe { unavailable(env, user) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_allows_missing_outputs() {
        let mut minor = -1;
        unsafe { OCIClientVersion(null_mut(), &mut minor, null_mut(), null_mut(), null_mut()) };
        assert_eq!(minor, 1);
    }

    #[test]
    fn accepts_absent_outputs() {
        let n = null_mut();
        unsafe {
            assert_eq!(OCIEnvInit(n, 0, 0, n), -1);
            assert_eq!(OCIEnvCreate(n, 0, null_mut(), None, None, None, 0, n), -1);
            assert_eq!(
                OCIEnvNlsCreate(n, 0, null_mut(), None, None, None, 0, n, 0, 0),
                -1
            );
        }
    }

    #[test]
    fn never_returns_a_handle() {
        let mut sentinel = 0u8;
        let mut env = std::ptr::from_mut(&mut sentinel).cast();
        let mut user = env;
        assert_eq!(unsafe { OCIEnvInit(&mut env, 0, 4, &mut user) }, -1);
        assert!(env.is_null() && user.is_null());
    }
}
