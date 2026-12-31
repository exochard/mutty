//! libmpv stream_cb.h. mpv has a Reader from a successful open through close,
//! and can still cancel it after that: it unhooks the callback only when it frees
//! the stream. So it is given a number, which means nothing once closed.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::catch_unwind;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use super::{Error, Mpv, check, ffi::MpvHandle};
use crate::phone::copy::Reader;

static OPEN: LazyLock<Mutex<HashMap<usize, Arc<Reader>>>> = LazyLock::new(Mutex::default);

/// The number of a reader, never used twice, in the shape of a pointer.
type Cookie = *mut c_void;

fn keep(reader: Reader) -> Cookie {
    static COUNT: AtomicUsize = AtomicUsize::new(1);
    let number = COUNT.fetch_add(1, Ordering::Relaxed);
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    open.insert(number, Arc::new(reader));
    std::ptr::without_provenance_mut(number)
}

/// `None` once it is closed. The list is not locked while a reader waits.
fn reader(cookie: Cookie) -> Option<Arc<Reader>> {
    let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    open.get(&cookie.addr()).cloned()
}

#[repr(C)]
struct Info {
    cookie: Cookie,
    read: unsafe extern "C" fn(Cookie, *mut u8, u64) -> i64,
    seek: unsafe extern "C" fn(Cookie, i64) -> i64,
    size: unsafe extern "C" fn(Cookie) -> i64,
    close: unsafe extern "C" fn(Cookie),
    cancel: unsafe extern "C" fn(Cookie),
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
        let cookie = keep(Reader::open(Path::new(name))?);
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

unsafe extern "C" fn read(cookie: Cookie, buf: *mut u8, count: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf.is_null() || count > isize::MAX as u64 {
        return -1;
    }
    catch_unwind(|| {
        // SAFETY: mpv loans count writable bytes for this call, possibly
        // uninitialized.
        let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<std::mem::MaybeUninit<u8>>(), count as usize) };
        reader(cookie).and_then(|reader| reader.read(out)).unwrap_or(-1)
    })
    .unwrap_or(-1)
}

unsafe extern "C" fn seek(cookie: Cookie, offset: i64) -> i64 {
    catch_unwind(|| reader(cookie).map_or(-1, |reader| reader.seek(offset))).unwrap_or(-1)
}

unsafe extern "C" fn size(cookie: Cookie) -> i64 {
    catch_unwind(|| reader(cookie).map_or(-1, |reader| reader.size())).unwrap_or(-1)
}

unsafe extern "C" fn cancel(cookie: Cookie) {
    // It may race a read, and come after close.
    drop(catch_unwind(|| reader(cookie).inspect(|reader| reader.cancel())));
}

unsafe extern "C" fn close(cookie: Cookie) {
    drop(catch_unwind(|| {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        open.remove(&cookie.addr())
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_reads_touch_only_the_returned_bytes() {
        let file = std::fs::File::open("Cargo.toml").unwrap();
        let reader = keep(Reader::fixture(file, 1));
        let mut bytes = [0xffu8; 64];
        // SAFETY: the output lives through both callbacks.
        unsafe {
            assert_eq!(size(reader), 1);
            assert_eq!(read(reader, bytes.as_mut_ptr(), bytes.len() as u64), 1);
            close(reader);
        }
        assert_ne!(bytes[0], 0xff);
        assert_eq!(&bytes[1..], &[0xff; 63]);
    }

    #[test]
    fn a_cancel_after_close_reaches_no_other_reader() {
        let open = || {
            let file = std::fs::File::open("Cargo.toml").unwrap();
            keep(Reader::fixture(file, 1))
        };
        let mut byte = 0;
        // SAFETY: the output lives through the callback.
        unsafe {
            let first = open();
            close(first);
            let second = open();
            cancel(first);
            assert_eq!(read(first, &mut byte, 1), -1);
            assert!(reader(first).is_none());
            assert_eq!(read(second, &mut byte, 1), 1);
            seek(second, 0);
            cancel(second);
            assert_eq!(read(second, &mut byte, 1), -1);
            close(second);
        }
    }
}
