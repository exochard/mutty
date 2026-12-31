//! The chain as a filter that mpv can load: a LADSPA library. mutty's `build.rs`
//! makes it from this file and puts it inside the program, so it uses nothing but
//! the standard library. mutty also has it as a crate, to run songs through the
//! same chain while it measures them.

use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, PoisonError};

pub mod around;
pub mod chain;

use chain::{Chain, NUMBERS, Recipe, heard};

/// Behind the recipe stand the number of the song, how many recipes had been sent
/// to filters that run when this one was, and whether the song before runs into
/// this one.
pub const SONG: usize = NUMBERS;
pub const SENT: usize = SONG + 1;
pub const JOINED: usize = SONG + 2;
pub const CONTROLS: usize = NUMBERS + 3;
/// After these come left and right, in and out.
const PORTS: usize = CONTROLS + 4;

/// `LADSPA_PortRangeHint`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Hint {
    kind: c_int,
    low: f32,
    high: f32,
}

/// `LADSPA_Descriptor`, as `ladspa.h` has it.
#[repr(C)]
struct Descriptor {
    id: c_ulong,
    label: *const c_char,
    properties: c_int,
    name: *const c_char,
    maker: *const c_char,
    copyright: *const c_char,
    port_count: c_ulong,
    port_kinds: *const c_int,
    port_names: *const *const c_char,
    port_hints: *const Hint,
    data: *mut c_void,
    instantiate: extern "C" fn(*const Descriptor, c_ulong) -> *mut c_void,
    connect_port: unsafe extern "C" fn(*mut c_void, c_ulong, *mut f32),
    activate: *const c_void,
    run: unsafe extern "C" fn(*mut c_void, c_ulong),
    run_adding: *const c_void,
    set_run_adding_gain: *const c_void,
    deactivate: *const c_void,
    cleanup: unsafe extern "C" fn(*mut c_void),
}

struct Names([*const c_char; PORTS]);

// SAFETY: both only hold pointers to constants.
unsafe impl Sync for Descriptor {}
unsafe impl Sync for Names {}

const NAME: &CStr = c"mutty";
const INPUT: c_int = 1;
const OUTPUT: c_int = 2;
const CONTROL: c_int = 4;
const AUDIO: c_int = 8;

static KINDS: [c_int; PORTS] = {
    let mut kinds = [INPUT | CONTROL; PORTS];
    [kinds[CONTROLS], kinds[CONTROLS + 1]] = [INPUT | AUDIO; 2];
    [kinds[CONTROLS + 2], kinds[CONTROLS + 3]] = [OUTPUT | AUDIO; 2];
    kinds
};
static NAMES: Names = Names([NAME.as_ptr(); PORTS]);
static HINTS: [Hint; PORTS] = [Hint {
    kind: 0,
    low: 0.0,
    high: 0.0,
}; PORTS];

static FILTER: Descriptor = Descriptor {
    id: 0,
    label: NAME.as_ptr(),
    properties: 0,
    name: NAME.as_ptr(),
    maker: NAME.as_ptr(),
    copyright: c"MIT".as_ptr(),
    port_count: PORTS as c_ulong,
    port_kinds: KINDS.as_ptr(),
    port_names: NAMES.0.as_ptr(),
    port_hints: HINTS.as_ptr(),
    data: null_mut(),
    instantiate,
    connect_port,
    activate: null(),
    run,
    run_adding: null(),
    set_run_adding_gain: null(),
    deactivate: null(),
    cleanup,
};

/// mpv makes a new filter for every song and after every seek. The chain stays,
/// so that music which runs on over the join does so here too. Only one core of
/// mutty plays, and only that one has the filter.
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

// Only the serial travels through mpv during playback. A superseded
// command can see either its own complete recipe or none at all.
static PENDING: Mutex<Option<(f32, Recipe)>> = Mutex::new(None);

/// # Safety
/// The caller supplies NUMBERS readable floats for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mutty_publish(serial: f32, values: *const [f32; NUMBERS]) {
    // SAFETY: the player owns the array until we return.
    let recipe = Recipe::from_numbers(unsafe { *values });
    *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = Some((serial, recipe));
}

struct Kept {
    chain: Chain,
    song: f32,
    sent: f32,
}

struct Instance {
    rate: f64,
    ports: [*mut f32; PORTS],
    is_new: bool,
}

impl Kept {
    /// Take in the controls of a filter. One that is new for the same song comes
    /// after a seek: mpv has made it with the recipe the song began with, and the
    /// one that was sent since holds.
    fn hear(&mut self, controls: [f32; CONTROLS], is_new: bool) {
        let (song, sent) = (controls[SONG], controls[SENT]);
        let had_chain = self.song.is_finite();
        let is_another = song != self.song;
        let mut recipe = self.chain.recipe();
        if is_another {
            recipe = Recipe::from_numbers(std::array::from_fn(|i| controls[i]));
            (self.song, self.sent) = (song, 0.);
        }
        if sent > self.sent
            && let Some((id, update)) = *PENDING.lock().unwrap_or_else(PoisonError::into_inner)
            && id == sent
        {
            recipe = update;
            self.sent = sent;
        }
        let runs_on = !is_new || is_another && controls[JOINED] != 0.0 && had_chain;
        if runs_on {
            self.chain.follow(recipe);
        } else {
            // Nothing of what was heard before belongs to what comes.
            self.chain = Chain::new(self.chain.rate(), recipe);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn ladspa_descriptor(index: c_ulong) -> *const Descriptor {
    if index == 0 { &FILTER } else { null() }
}

extern "C" fn instantiate(_: *const Descriptor, rate: c_ulong) -> *mut c_void {
    let instance = Instance {
        rate: rate as f64,
        ports: [null_mut(); PORTS],
        is_new: true,
    };
    Box::into_raw(Box::new(instance)).cast()
}

unsafe extern "C" fn connect_port(instance: *mut c_void, port: c_ulong, to: *mut f32) {
    // SAFETY: the host passes what `instantiate` gave it.
    let instance = unsafe { &mut *instance.cast::<Instance>() };
    if let Some(slot) = instance.ports.get_mut(port as usize) {
        *slot = to;
    }
}

unsafe extern "C" fn run(instance: *mut c_void, count: c_ulong) {
    // SAFETY: the host passes what `instantiate` gave it.
    let Instance { rate, ports, is_new } = unsafe { &mut *instance.cast::<Instance>() };
    if ports.iter().any(|port| port.is_null()) {
        return;
    }
    // SAFETY: the host has connected every port, a number to each control.
    let controls: [f32; CONTROLS] = std::array::from_fn(|i| unsafe { *ports[i] });
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let kept = match &mut *kept {
        Some(kept) if kept.chain.rate() == *rate => kept,
        other => other.insert(Kept {
            chain: Chain::new(*rate, Recipe::PLAIN),
            // Unlike any song's, so the recipe is taken from the controls.
            song: f32::NAN,
            sent: 0.0,
        }),
    };
    kept.hear(controls, std::mem::take(is_new));
    let sound = &ports[CONTROLS..];
    for i in 0..count as usize {
        // SAFETY: each of the four holds `count` samples. Output may be the same
        // memory as input, so a moment is read whole before it is written.
        unsafe {
            let input = [*sound[0].add(i), *sound[1].add(i)];
            let [left, right] = kept.chain.pass(heard(input));
            *sound[2].add(i) = left as f32;
            *sound[3].add(i) = right as f32;
        }
    }
}

unsafe extern "C" fn cleanup(instance: *mut c_void) {
    // SAFETY: the host gives back what `instantiate` made, once.
    drop(unsafe { Box::from_raw(instance.cast::<Instance>()) });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A filter as a host has it, with its controls and two samples each way.
    struct Host {
        instance: *mut c_void,
        controls: Box<[f32; CONTROLS]>,
        sound: Box<[[f32; 480]; 4]>,
    }

    impl Host {
        fn new(level: f32, [song, sent, joined]: [f32; 3]) -> Self {
            let recipe = Recipe { level, ..Recipe::PLAIN };
            let mut controls = Box::new([0.0; CONTROLS]);
            controls[..NUMBERS].copy_from_slice(&recipe.to_numbers());
            controls[NUMBERS..].copy_from_slice(&[song, sent, joined]);
            let mut host = Host {
                instance: instantiate(&FILTER, 48_000),
                controls,
                sound: Box::new([[0.1; 480]; 4]),
            };
            let controls = host.controls.iter_mut().map(|v| &raw mut *v);
            let sound = host.sound.iter_mut().map(|v| v.as_mut_ptr());
            for (port, to) in controls.chain(sound).enumerate() {
                // SAFETY: both boxes live as long as the filter.
                unsafe { connect_port(host.instance, port as c_ulong, to) };
            }
            host
        }

        fn send(&mut self, level: f32, sent: f32) {
            let recipe = Recipe { level, ..Recipe::PLAIN };
            // SAFETY: the array is copied during this call.
            unsafe { mutty_publish(sent, &recipe.to_numbers()) };
            self.controls[SENT] = sent;
        }

        /// The level that holds, and the first sample that comes out.
        fn run(&mut self) -> (f32, f32) {
            // SAFETY: every port is connected, to 480 samples where it is sound.
            unsafe { run(self.instance, 480) };
            let kept = KEPT.lock().unwrap();
            (kept.as_ref().unwrap().chain.recipe().level, self.sound[2][0])
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            // SAFETY: it came from `instantiate` and is not used again.
            unsafe { cleanup(self.instance) };
        }
    }

    #[test]
    fn the_last_recipe_sent_holds_until_the_next_song() {
        let mut host = Host::new(-3.0, [1.0, 0.0, 0.0]);
        assert_eq!(host.run(), (-3.0, 0.0));
        // An incomplete update must never enter a running chain.
        host.controls[SENT] = 0.5;
        host.controls[0] = 7.;
        host.run();
        assert_eq!(KEPT.lock().unwrap().as_ref().unwrap().chain.recipe().tone[0], 0.);
        host.send(5.0, 1.0);
        assert_eq!(host.run().0, 5.0);
        // After a seek mpv makes it anew, as it was made for this song.
        let mut again = Host::new(-3.0, [1.0, 0.0, 0.0]);
        assert_eq!(again.run(), (5.0, 0.0));
        // Back to what the new one was made with.
        again.send(-3.0, 2.0);
        assert_eq!(again.run().0, -3.0);
        // A song that this one runs into goes on with the end of it.
        let (level, first) = Host::new(1.0, [2.0, 0.0, 1.0]).run();
        assert!(level == 1.0 && first > 0.05, "{first}");
        let mut changed = Host::new(-8., [4., 0., 1.]);
        // SAFETY: this test owns the live host instance.
        unsafe {
            (*changed.instance.cast::<Instance>()).rate = 44100.;
        }
        changed.controls[NUMBERS - 1] = 0.6;
        // The first sample at the new rate can land in a later host buffer.
        let delay = Chain::new(44100., Recipe::PLAIN).latency();
        let frames = changed.sound[2].len();
        for _ in 0..=delay / frames {
            changed.run();
        }
        assert!((changed.sound[2][delay % frames] - 0.03981).abs() < 0.0001);
        // One that is chosen does not.
        assert_eq!(Host::new(2.0, [3.0, 0.0, 0.0]).run(), (2.0, 0.0));
    }
}
