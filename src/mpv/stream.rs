//! libmpv stream_cb.h. mpv owns a Reader from a successful open through close.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::catch_unwind;
use std::path::Path;

use super::{Error, Mpv, check, ffi::MpvHandle};
use crate::phone::copy::Reader;

#[repr(C)]
struct Info {
    cookie: *mut Reader,
    read: unsafe extern "C" fn(*mut Reader, *mut u8, u64) -> i64,
    seek: unsafe extern "C" fn(*mut Reader, i64) -> i64,
    size: unsafe extern "C" fn(*mut Reader) -> i64,
    close: unsafe extern "C" fn(*mut Reader),
    cancel: unsafe extern "C" fn(*mut Reader),
}

unsafe extern "C" {
    fn mpv_stream_cb_add_ro(
        ctx: *mut MpvHandle,
        protocol: *const c_char,
        data: *mut c_void,
        open: unsafe extern "C" fn(*mut c_void, *mut c_char, *mut Info) -> c_int,
    ) -> c_int;
}

pub(super) fn register(mpv: &Mpv) -> Result<(), Error> {
    // SAFETY: the initialized core retains only static code and no user data.
    let result = unsafe { mpv_stream_cb_add_ro(mpv.raw(), c"mutty-phone".as_ptr(), std::ptr::null_mut(), open) };
    check(result, || "register phone streams".into())
}

unsafe extern "C" fn open(_: *mut c_void, uri: *mut c_char, info: *mut Info) -> c_int {
    let opened = catch_unwind(|| {
        // SAFETY: mpv provides a terminated URI and writable info for this call.
        let name = unsafe { CStr::from_ptr(uri) }.to_str().ok()?;
        let cookie = Box::into_raw(Box::new(Reader::open(Path::new(name))?));
        // SAFETY: all fields match mpv_stream_cb_info, including the cancel callback.
        unsafe {
            info.write(Info {
                cookie,
                read,
                seek,
                size,
                close,
                cancel,
            })
        };
        Some(())
    });
    if matches!(opened, Ok(Some(()))) { 0 } else { -13 } // MPV_ERROR_LOADING_FAILED
}

unsafe extern "C" fn read(cookie: *mut Reader, buf: *mut u8, count: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf.is_null() || count > isize::MAX as u64 {
        return -1;
    }
    catch_unwind(|| {
        // SAFETY: mpv loans count writable bytes for this call, possibly
        // uninitialized. The cookie lives until close.
        let (reader, out) = unsafe {
            (
                &*cookie,
                std::slice::from_raw_parts_mut(buf.cast::<std::mem::MaybeUninit<u8>>(), count as usize),
            )
        };
        reader.read(out).unwrap_or(-1)
    })
    .unwrap_or(-1)
}

unsafe extern "C" fn seek(cookie: *mut Reader, offset: i64) -> i64 {
    // SAFETY: mpv calls seek only between open and close.
    catch_unwind(|| unsafe { &*cookie }.seek(offset)).unwrap_or(-1)
}

unsafe extern "C" fn size(cookie: *mut Reader) -> i64 {
    // SAFETY: mpv calls size only between open and close.
    catch_unwind(|| unsafe { &*cookie }.size()).unwrap_or(-1)
}

unsafe extern "C" fn cancel(cookie: *mut Reader) {
    // SAFETY: cancellation may race a read, so both borrow the live reader immutably.
    drop(catch_unwind(|| unsafe { &*cookie }.cancel()));
}

unsafe extern "C" fn close(cookie: *mut Reader) {
    // SAFETY: mpv calls close once after the last callback on a successful open.
    drop(catch_unwind(|| drop(unsafe { Box::from_raw(cookie) })));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_reads_touch_only_the_returned_bytes() {
        let file = std::fs::File::open("Cargo.toml").unwrap();
        let mut reader = Reader::fixture(file, 1);
        let mut bytes = [0xffu8; 64];
        // SAFETY: the reader and output live through both callbacks.
        unsafe {
            assert_eq!(size(&mut reader), 1);
            assert_eq!(read(&mut reader, bytes.as_mut_ptr(), bytes.len() as u64), 1);
        }
        assert_ne!(bytes[0], 0xff);
        assert_eq!(&bytes[1..], &[0xff; 63]);
    }
}
