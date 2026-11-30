//! Native C ABI conventions: opaque-free pure functions with explicit status codes,
//! pointer-and-length input views, and library-owned output buffers released by
//! `nx_buffer_free`. Panics never cross the boundary.

use crate::json;
use std::panic::{catch_unwind, AssertUnwindSafe};

pub const NX_ABI_VERSION: u32 = 1;
pub const NX_OK: i32 = 0;
pub const NX_NULL_ARGUMENT: i32 = 100;
pub const NX_PANIC: i32 = 98;

#[repr(C)]
pub struct NxBuffer {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl NxBuffer {
    fn empty() -> NxBuffer {
        NxBuffer { ptr: std::ptr::null_mut(), len: 0, cap: 0 }
    }

    fn from_string(s: String) -> NxBuffer {
        let mut b = s.into_bytes().into_boxed_slice().into_vec();
        let out = NxBuffer { ptr: b.as_mut_ptr(), len: b.len(), cap: b.capacity() };
        std::mem::forget(b);
        out
    }
}

#[no_mangle]
pub extern "C" fn nx_abi_version() -> u32 {
    NX_ABI_VERSION
}

unsafe fn run(input: *const u8, len: usize, out: *mut NxBuffer, f: fn(&[u8]) -> Result<String, i32>) -> i32 {
    if out.is_null() {
        return NX_NULL_ARGUMENT;
    }
    *out = NxBuffer::empty();
    if input.is_null() && len != 0 {
        return NX_NULL_ARGUMENT;
    }
    let bytes: &[u8] = if len == 0 { &[] } else { std::slice::from_raw_parts(input, len) };
    match catch_unwind(AssertUnwindSafe(|| f(bytes))) {
        Ok(Ok(s)) => {
            *out = NxBuffer::from_string(s);
            NX_OK
        }
        Ok(Err(code)) => code,
        Err(_) => NX_PANIC,
    }
}

/// Parses strict JSON and writes its canonical encoding.
///
/// # Safety
/// `input` must be valid for `len` bytes (or null when `len == 0`); `out` must be valid for writes.
#[no_mangle]
pub unsafe extern "C" fn nx_canonicalize(input: *const u8, len: usize, out: *mut NxBuffer) -> i32 {
    run(input, len, out, |b| json::parse_bytes(b).map(|v| json::encode(&v)).map_err(|e| e.code.abi_status()))
}

/// Writes the lowercase hex SHA-256 of the canonical encoding.
///
/// # Safety
/// Same as [`nx_canonicalize`].
#[no_mangle]
pub unsafe extern "C" fn nx_hash(input: *const u8, len: usize, out: *mut NxBuffer) -> i32 {
    run(input, len, out, |b| json::parse_bytes(b).map(|v| json::hash(&v)).map_err(|e| e.code.abi_status()))
}

/// Releases a buffer produced by this library. Safe on empty buffers.
///
/// # Safety
/// `buf` must be null or a buffer previously returned by this library and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn nx_buffer_free(buf: *mut NxBuffer) {
    if buf.is_null() {
        return;
    }
    let b = &mut *buf;
    if !b.ptr.is_null() {
        drop(Vec::from_raw_parts(b.ptr, b.len, b.cap));
    }
    *b = NxBuffer::empty();
}
