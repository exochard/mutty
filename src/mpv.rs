//! The only module that talks to libmpv. Everything outside it sees owned,
//! typed Rust values; raw pointers and `unsafe` stay here.

use std::ffi::{CStr, CString, c_char, c_int};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

mod stream;

mod ffi {
    use std::ffi::{c_char, c_int, c_ulong, c_void};

    #[repr(C)]
    pub struct MpvHandle {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct MpvEvent {
        pub event_id: c_int,
        pub error: c_int,
        pub reply_userdata: u64,
        pub data: *mut c_void,
    }

    #[repr(C)]
    pub struct MpvEventProperty {
        pub name: *const c_char,
        pub format: c_int,
        pub data: *mut c_void,
    }

    #[repr(C)]
    pub struct MpvEventEndFile {
        pub reason: c_int,
        pub error: c_int,
        pub playlist_entry_id: i64,
        pub playlist_insert_id: i64,
        pub playlist_insert_num_entries: c_int,
    }

    #[repr(C)]
    pub struct MpvEventStartFile {
        pub playlist_entry_id: i64,
    }

    #[repr(C)]
    pub union MpvNodeValue {
        pub string: *mut c_char,
        pub flag: c_int,
        pub int64: i64,
        pub double: f64,
        pub list: *mut MpvNodeList,
        pub bytes: *mut c_void,
    }

    #[repr(C)]
    pub struct MpvNode {
        pub value: MpvNodeValue,
        pub format: c_int,
    }

    #[repr(C)]
    pub struct MpvNodeList {
        pub num: c_int,
        pub values: *mut MpvNode,
        pub keys: *mut *mut c_char,
    }

    pub const FORMAT_NONE: c_int = 0;
    pub const FORMAT_STRING: c_int = 1;
    pub const FORMAT_INT64: c_int = 4;
    pub const FORMAT_DOUBLE: c_int = 5;
    pub const FORMAT_NODE_MAP: c_int = 8;

    pub const ERROR_AO_INIT_FAILED: c_int = -14;

    pub const EVENT_NONE: c_int = 0;
    pub const EVENT_SHUTDOWN: c_int = 1;
    pub const EVENT_START_FILE: c_int = 6;
    pub const EVENT_END_FILE: c_int = 7;
    pub const EVENT_PLAYBACK_RESTART: c_int = 21;
    pub const EVENT_PROPERTY_CHANGE: c_int = 22;

    #[link(name = "mpv")]
    unsafe extern "C" {
        pub fn mpv_client_api_version() -> c_ulong;
        pub fn mpv_error_string(error: c_int) -> *const c_char;
        pub fn mpv_create() -> *mut MpvHandle;
        pub fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
        pub fn mpv_terminate_destroy(ctx: *mut MpvHandle);
        pub fn mpv_set_option_string(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
        pub fn mpv_command(ctx: *mut MpvHandle, args: *mut *const c_char) -> c_int;
        pub fn mpv_command_async(ctx: *mut MpvHandle, reply_userdata: u64, args: *mut *const c_char) -> c_int;
        pub fn mpv_command_node(ctx: *mut MpvHandle, args: *mut MpvNode, result: *mut MpvNode) -> c_int;
        pub fn mpv_free_node_contents(node: *mut MpvNode);
        pub fn mpv_observe_property(
            mpv: *mut MpvHandle,
            reply_userdata: u64,
            name: *const c_char,
            format: c_int,
        ) -> c_int;
        pub fn mpv_get_property(ctx: *mut MpvHandle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
        pub fn mpv_command_string(ctx: *mut MpvHandle, args: *const c_char) -> c_int;
        pub fn mpv_get_property_string(ctx: *mut MpvHandle, name: *const c_char) -> *mut c_char;
        pub fn mpv_free(data: *mut c_void);
        pub fn mpv_wait_event(ctx: *mut MpvHandle, timeout: f64) -> *mut MpvEvent;
        pub fn mpv_wakeup(ctx: *mut MpvHandle);
    }
}

/// A libmpv status code turned into a message.
#[derive(Debug, Clone)]
pub struct Error {
    pub context: String,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.message)
    }
}

impl std::error::Error for Error {}

fn error_text(code: c_int) -> String {
    // SAFETY: mpv_error_string returns a static string for every code.
    unsafe { CStr::from_ptr(ffi::mpv_error_string(code)) }
        .to_string_lossy()
        .into_owned()
}

fn check(code: c_int, context: impl FnOnce() -> String) -> Result<(), Error> {
    if code >= 0 {
        Ok(())
    } else {
        Err(Error {
            context: context(),
            message: error_text(code),
        })
    }
}

fn cstring(text: &str) -> Result<CString, Error> {
    CString::new(text).map_err(|_| Error {
        context: format!("{:?}", text.replace('\0', "\\0")),
        message: "contains a NUL byte".into(),
    })
}

/// Major and minor version of the client API this process loaded.
pub fn client_api_version() -> (u32, u32) {
    // SAFETY: no arguments, no preconditions.
    let v = unsafe { ffi::mpv_client_api_version() };
    ((v >> 16) as u32, (v & 0xffff) as u32)
}

/// An initialized mpv core.
pub struct Mpv {
    handle: NonNull<ffi::MpvHandle>,
    /// Held while waiting for an event, which one thread at a time may do.
    waiting: Mutex<()>,
}

// SAFETY: libmpv documents its client API as thread-safe, apart from
// mpv_wait_event, which `waiting` guards.
unsafe impl Send for Mpv {}
// SAFETY: as above.
unsafe impl Sync for Mpv {}

impl Mpv {
    /// Create a core, apply `options` before initialization and start it.
    pub fn new(options: &[(String, String)]) -> Result<Self, Error> {
        // SAFETY: mpv_create has no preconditions and returns NULL on failure.
        let raw = unsafe { ffi::mpv_create() };
        let handle = NonNull::new(raw).ok_or_else(|| Error {
            context: "mpv_create".into(),
            message: "out of memory".into(),
        })?;
        let mpv = Mpv {
            handle,
            waiting: Mutex::new(()),
        };
        for (name, value) in options {
            let n = cstring(name)?;
            let v = cstring(value)?;
            // SAFETY: the handle is live and both strings are NUL-terminated.
            let code = unsafe { ffi::mpv_set_option_string(mpv.raw(), n.as_ptr(), v.as_ptr()) };
            check(code, || format!("option {name}={value}"))?;
        }
        // SAFETY: the handle is live and not yet initialized.
        check(unsafe { ffi::mpv_initialize(mpv.raw()) }, || "mpv_initialize".into())?;
        stream::register(&mpv)?;
        Ok(mpv)
    }

    fn raw(&self) -> *mut ffi::MpvHandle {
        self.handle.as_ptr()
    }

    /// Run a command and wait for mpv to accept it.
    pub fn command(&self, args: &[&str]) -> Result<(), Error> {
        let owned: Vec<CString> = args.iter().map(|a| cstring(a)).collect::<Result<_, _>>()?;
        let mut list = null_terminated(&owned);
        // SAFETY: the array is NULL-terminated and outlives the call.
        let code = unsafe { ffi::mpv_command(self.raw(), list.as_mut_ptr()) };
        check(code, || args.join(" "))
    }

    /// Have mpv run a command in its own time, after those before it. Whether it
    /// could is not told.
    pub fn send(&self, args: &[&str]) -> Result<(), Error> {
        let owned: Vec<CString> = args.iter().map(|a| cstring(a)).collect::<Result<_, _>>()?;
        let mut list = null_terminated(&owned);
        // SAFETY: the array is NULL-terminated, and mpv copies it.
        let code = unsafe { ffi::mpv_command_async(self.raw(), 0, list.as_mut_ptr()) };
        check(code, || args.join(" "))
    }

    /// Put a file on mpv's own playlist, with options that hold for it alone, and
    /// return the entry it became.
    pub fn load(&self, file: &Path, when: Load, options: &[(&str, &str)]) -> Result<EntryId, Error> {
        let mode = match when {
            Load::Now => c"replace",
            // Should mpv have run out of songs by now, it starts with this one.
            Load::After => c"append-play",
        };
        let path = CString::new(file.as_os_str().as_bytes()).map_err(|_| Error {
            context: file.display().to_string(),
            message: "contains a NUL byte".into(),
        })?;
        // By their names, since the places of the arguments differ between
        // versions of mpv.
        let mut given = vec![
            (c"name", c"loadfile".to_owned()),
            (c"url", path),
            (c"flags", mode.to_owned()),
        ];
        if !options.is_empty() {
            // With its length before it, a value may hold any character.
            let options = options
                .iter()
                .map(|(name, value)| format!("{name}=%{}%{value}", value.len()));
            let options: Vec<String> = options.collect();
            given.push((c"options", cstring(&options.join(","))?));
        }
        let mut keys: Vec<*mut c_char> = given.iter().map(|(key, _)| key.as_ptr().cast_mut()).collect();
        let text = |(_, text): &(&CStr, CString)| ffi::MpvNode {
            value: ffi::MpvNodeValue {
                string: text.as_ptr().cast_mut(),
            },
            format: ffi::FORMAT_STRING,
        };
        let mut values: Vec<ffi::MpvNode> = given.iter().map(text).collect();
        let mut list = ffi::MpvNodeList {
            num: given.len() as c_int,
            values: values.as_mut_ptr(),
            keys: keys.as_mut_ptr(),
        };
        let mut args = ffi::MpvNode {
            value: ffi::MpvNodeValue { list: &raw mut list },
            format: ffi::FORMAT_NODE_MAP,
        };
        let mut node = ffi::MpvNode {
            value: ffi::MpvNodeValue { int64: 0 },
            format: ffi::FORMAT_NONE,
        };
        // SAFETY: the map and all it points to outlive the call, which only
        // reads them; mpv fills the other node on success only.
        let code = unsafe { ffi::mpv_command_node(self.raw(), &mut args, &mut node) };
        check(code, || file.display().to_string())?;
        let entry = entry_id(&node);
        // SAFETY: the node came from mpv and is not used again.
        unsafe { ffi::mpv_free_node_contents(&mut node) };
        entry.ok_or_else(|| Error {
            context: file.display().to_string(),
            message: "mpv gave no playlist entry".into(),
        })
    }

    /// The value of a numeric property, while it has one.
    pub fn number(&self, name: &CStr) -> Option<f64> {
        let mut value = 0.0f64;
        // SAFETY: the format says double and the pointer is to one.
        let code =
            unsafe { ffi::mpv_get_property(self.raw(), name.as_ptr(), ffi::FORMAT_DOUBLE, (&raw mut value).cast()) };
        (code >= 0).then_some(value)
    }

    /// The entry that is open or being opened.
    pub fn playing(&self) -> Option<EntryId> {
        self.entry_at(c"playlist-playing-pos")
    }

    /// Take away every entry but the one mpv has chosen, which between two songs it
    /// has yet to open, and tell which that was. mpv runs both commands before it
    /// does anything else, so it cannot go on in between. The title is only where
    /// the answer is kept: without a terminal nothing else is done with it.
    pub fn clear_others(&self) -> Result<Option<EntryId>, Error> {
        let both = c"set term-title \"${?playlist/0/current==yes:${=playlist/0/id}}\
            ${?playlist/1/current==yes:${=playlist/1/id}}\"; playlist-clear";
        // SAFETY: live handle and NUL-terminated text.
        let code = unsafe { ffi::mpv_command_string(self.raw(), both.as_ptr()) };
        check(code, || "playlist-clear".into())?;
        // SAFETY: as above.
        let told = unsafe { ffi::mpv_get_property_string(self.raw(), c"term-title".as_ptr()) };
        if told.is_null() {
            return Ok(None);
        }
        // SAFETY: mpv gave a NUL-terminated text, which is copied before it is freed.
        let id = unsafe { CStr::from_ptr(told) }.to_string_lossy().parse();
        // SAFETY: it is not used from here on.
        unsafe { ffi::mpv_free(told.cast()) };
        Ok(id.ok().map(EntryId))
    }

    fn entry_at(&self, place: &CStr) -> Option<EntryId> {
        let place = self.number(place)?;
        let id = self.number(&cstring(&format!("playlist/{place}/id")).ok()?)?;
        Some(EntryId(id as i64))
    }

    /// Ask for change events on a property, delivered with the given kind.
    pub fn observe(&self, id: u64, name: &str, kind: PropKind) -> Result<(), Error> {
        let n = cstring(name)?;
        let format = match kind {
            PropKind::Double => ffi::FORMAT_DOUBLE,
            PropKind::Text => ffi::FORMAT_STRING,
        };
        // SAFETY: live handle and NUL-terminated name.
        let code = unsafe { ffi::mpv_observe_property(self.raw(), id, n.as_ptr(), format) };
        check(code, || format!("observe {name}"))
    }

    /// Wake a thread blocked in [`Mpv::wait_event`].
    pub fn wakeup(&self) {
        // SAFETY: live handle; mpv_wakeup is safe from any thread.
        unsafe { ffi::mpv_wakeup(self.raw()) }
    }

    /// Block for the next event.
    pub fn wait_event(&self, timeout: f64) -> Event {
        let _turn = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the lock keeps other threads out. The returned event and its
        // data stay valid until the next call, and are copied out before that.
        let ev = unsafe { &*ffi::mpv_wait_event(self.raw(), timeout) };
        match ev.event_id {
            ffi::EVENT_NONE => Event::Nothing,
            ffi::EVENT_SHUTDOWN => Event::Shutdown,
            ffi::EVENT_START_FILE => {
                // SAFETY: START_FILE carries an mpv_event_start_file.
                let data = unsafe { &*(ev.data as *const ffi::MpvEventStartFile) };
                Event::StartFile(EntryId(data.playlist_entry_id))
            }
            ffi::EVENT_PLAYBACK_RESTART => Event::Running,
            ffi::EVENT_END_FILE => {
                // SAFETY: END_FILE carries an mpv_event_end_file.
                let data = unsafe { &*(ev.data as *const ffi::MpvEventEndFile) };
                let reason = match data.reason {
                    0 => EndReason::Eof,
                    4 if data.error == ffi::ERROR_AO_INIT_FAILED => EndReason::NoSound,
                    4 => EndReason::Error(error_text(data.error)),
                    _ => EndReason::Stopped,
                };
                Event::EndFile(EntryId(data.playlist_entry_id), reason)
            }
            ffi::EVENT_PROPERTY_CHANGE => {
                // SAFETY: PROPERTY_CHANGE carries an mpv_event_property.
                let prop = unsafe { &*(ev.data as *const ffi::MpvEventProperty) };
                let value = match prop.format {
                    ffi::FORMAT_NONE => PropValue::Unavailable,
                    // SAFETY: the data pointer matches the declared format.
                    ffi::FORMAT_DOUBLE => PropValue::Double(unsafe { *(prop.data as *const f64) }),
                    ffi::FORMAT_STRING => {
                        // SAFETY: for strings, data points to a char*.
                        let s = unsafe { *(prop.data as *const *const c_char) };
                        if s.is_null() {
                            PropValue::Unavailable
                        } else {
                            // SAFETY: mpv's strings end in NUL and live as long as the event.
                            PropValue::Text(unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
                        }
                    }
                    _ => PropValue::Unavailable,
                };
                Event::Property {
                    id: ev.reply_userdata,
                    value,
                }
            }
            _ => Event::Other,
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the last owner destroys the handle exactly once.
        unsafe { ffi::mpv_terminate_destroy(self.raw()) }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum PropKind {
    Double,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    Unavailable,
    Double(f64),
    Text(String),
}

/// Why a file ended.
#[derive(Clone, Debug, PartialEq)]
pub enum EndReason {
    Eof,
    /// The audio output does not work, whatever the file.
    NoSound,
    /// Another file was asked for, or the core is closing.
    Stopped,
    Error(String),
}

/// A file on mpv's playlist. mpv never uses a number twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryId(i64);

#[derive(Clone, Copy, Debug)]
pub enum Load {
    Now,
    /// When the current file ends.
    After,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Nothing happened in time.
    Nothing,
    Shutdown,
    StartFile(EntryId),
    EndFile(EntryId, EndReason),
    /// Playback has begun or gone on after a seek.
    Running,
    Property {
        id: u64,
        value: PropValue,
    },
    Other,
}

fn null_terminated(owned: &[CString]) -> Vec<*const c_char> {
    owned.iter().map(|c| c.as_ptr()).chain([std::ptr::null()]).collect()
}

/// `playlist_entry_id` out of what `loadfile` answers.
fn entry_id(node: &ffi::MpvNode) -> Option<EntryId> {
    if node.format != ffi::FORMAT_NODE_MAP {
        return None;
    }
    // SAFETY: a map node holds a list whose arrays have `num` elements, and
    // each value's format says which member of the union is set.
    unsafe {
        let list = &*node.value.list;
        (0..list.num as usize).find_map(|i| {
            let value = &*list.values.add(i);
            let name = CStr::from_ptr(*list.keys.add(i));
            let found = name == c"playlist_entry_id" && value.format == ffi::FORMAT_INT64;
            // Only read once the format has said that this is the member set.
            if found { Some(EntryId(value.value.int64)) } else { None }
        })
    }
}
