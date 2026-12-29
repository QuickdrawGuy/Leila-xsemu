use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const NOT_READ: u32 = u32::MAX;
static VOLUME: AtomicU32 = AtomicU32::new(NOT_READ);
static MUTE_BACKGROUND: OnceLock<AtomicBool> = OnceLock::new();
static WANTED: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn volume_from(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().trim_end_matches('%').trim().parse::<u32>().ok()).map_or(100, |v| v.min(100))
}

pub fn volume() -> u32 {
    if VOLUME.load(Relaxed) == NOT_READ {
        let read = volume_from(std::env::var("LEILA_VOLUME").ok().as_deref());
        let _ = VOLUME.compare_exchange(NOT_READ, read, Relaxed, Relaxed);
    }
    VOLUME.load(Relaxed)
}

pub fn set_volume(percent: u32) {
    VOLUME.store(percent.min(100), Relaxed);
    changed();
}

fn mute_background_switch() -> &'static AtomicBool {
    MUTE_BACKGROUND.get_or_init(|| AtomicBool::new(leila_core::switch::on("LEILA_MUTE_BACKGROUND")))
}

pub fn mute_background() -> bool {
    mute_background_switch().load(Relaxed)
}

pub fn set_mute_background(on: bool) {
    mute_background_switch().store(on, Relaxed);
    changed();
}

fn wanted_lock() -> MutexGuard<'static, Option<String>> {
    WANTED
        .get_or_init(|| Mutex::new(choice(std::env::var("LEILA_SOUND_DEVICE").ok().as_deref())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn choice(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty() && !["0", "off", "default", "auto"].iter().any(|w| value.eq_ignore_ascii_case(w))).then(|| value.to_owned())
}

pub fn wanted() -> Option<String> {
    wanted_lock().clone()
}

pub fn set_wanted(output: Option<&str>) {
    let new = choice(output);
    if std::mem::replace(&mut *wanted_lock(), new.clone()) == new {
        return;
    }
    {
        let mut s = lock();
        s.back = Back::default();
        s.ask = true;
    }
    changed();
}

pub(crate) fn find(outputs: &[(&str, &str)], wanted: &str) -> Option<usize> {
    let by = |same: fn(&(&str, &str), &str) -> bool| outputs.iter().position(|o| same(o, wanted));
    by(|o, w| o.0.eq_ignore_ascii_case(w)).or_else(|| by(|o, w| !o.1.is_empty() && o.1.eq_ignore_ascii_case(w)))
}

fn level(percent: u32, silent: bool) -> f32 {
    if silent { 0.0 } else { (percent.min(100) as f32 / 100.0).powi(2) }
}

fn silent(was: bool, mute: bool, ours_in_front: Option<bool>) -> bool {
    mute && ours_in_front.map_or(was, |ours| !ours)
}

#[derive(Default)]
struct Back {
    asked: u32,
    next: Option<Instant>,
}

impl Back {
    fn step(&mut self, there: bool, plays: bool, now: Instant) -> bool {
        if plays || !there {
            *self = Self::default();
            return false;
        }
        if self.next.is_some_and(|at| now < at) {
            return false;
        }
        self.next = Some(now + Duration::from_secs(1 << self.asked.min(6)).min(Duration::from_secs(60)));
        self.asked += 1;
        true
    }
}

#[derive(Default)]
struct State {
    #[cfg(windows)]
    streams: Vec<windows::Win32::Media::Audio::IAudioStreamVolume>,
    level: Option<f32>,
    quiet: bool,
    listener: usize,
    plays: Option<String>,
    back: Back,
    ask: bool,
    changes: u64,
}
unsafe impl Send for State {}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static CHANGED: Condvar = Condvar::new();

fn lock() -> MutexGuard<'static, State> {
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn changed() {
    #[cfg(windows)]
    if needed() {
        output::start();
    }
    lock().changes += 1;
    CHANGED.notify_all();
}

fn needed() -> bool {
    volume() != 100 || mute_background() || wanted().is_some()
}

pub(crate) fn missing() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::warn!("audio: the chosen output is not there; Windows' own is used until it is back"));
}

pub(crate) fn refused() {
    lock().plays = None;
}

#[cfg(windows)]
pub(crate) fn let_go() {
    let mut s = lock();
    let old = std::mem::take(&mut s.streams);
    s.level = None;
    s.plays = None;
    drop(s);
    drop(old);
}

#[cfg(windows)]
pub use output::outputs;
#[cfg(windows)]
pub(crate) use output::began;

#[cfg(windows)]
mod output {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;

    use windows::Win32::Media::Audio::{IAudioStreamVolume, ISpatialAudioObjectRenderStreamBase};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::core::Interface;

    use super::*;

    const STREAM_COUNT: usize = 0x4fc;
    const STREAMS: usize = 0x500;
    const MOST_STREAMS: u32 = 2;
    const LISTENER_BEFORE: usize = 0xb0;
    const LISTENER_TABLE: usize = 0x65f_4960;
    const DEFAULT_CHANGED: usize = 6;

    pub(crate) unsafe fn began(manager: *mut c_void, chosen: Option<String>) {
        let at = manager as usize;
        if at == 0 {
            return;
        }
        let streams: Vec<IAudioStreamVolume> = unsafe {
            let count = ((at + STREAM_COUNT) as *const u32).read_volatile();
            (0..if count <= MOST_STREAMS { count as usize } else { 0 })
                .filter_map(|i| {
                    let raw = ((at + STREAMS + 8 * i) as *const *mut c_void).read_volatile();
                    if raw.is_null() {
                        return None;
                    }
                    let stream = ManuallyDrop::new(ISpatialAudioObjectRenderStreamBase::from_raw(raw));
                    match stream.GetService::<IAudioStreamVolume>() {
                        Ok(volume) => Some(volume),
                        Err(e) => {
                            static ONCE: std::sync::Once = std::sync::Once::new();
                            ONCE.call_once(|| tracing::warn!("audio: a stream has no volume of its own: {e}"));
                            None
                        }
                    }
                })
                .collect()
        };
        let listener = unsafe {
            let own = at - LISTENER_BEFORE;
            let table = (own as *const usize).read_volatile();
            let known = crate::vehicle::status_play_state().is_some()
                && crate::runtime::main_image().is_some_and(|base| table == base + LISTENER_TABLE);
            if known { own } else { 0 }
        };
        {
            let mut s = lock();
            s.streams = streams;
            s.listener = listener;
            s.plays = chosen;
            s.level = None;
            if needed() {
                let to = level(volume(), s.quiet);
                apply(&mut s, to);
            }
        }
        changed();
    }

    fn apply(s: &mut State, to: f32) {
        if s.level.unwrap_or(1.0) == to {
            return;
        }
        for stream in &s.streams {
            let done = unsafe {
                stream.GetChannelCount().and_then(|n| stream.SetAllVolumes(&vec![to; n.min(64) as usize]))
            };
            if let Err(e) = done {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("audio: a stream's volume was not set: {e}"));
            }
        }
        s.level = Some(to);
    }

    pub(super) fn start() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let spawned = std::thread::Builder::new().name("leila-sound-choice".into()).spawn(|| {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok() {
                    run();
                }
            });
            if let Err(e) = spawned {
                tracing::warn!("audio: no thread for volume and output: {e}");
            }
        });
    }

    fn run() {
        let mut seen = 0;
        loop {
            let mut s = lock();
            let looks = if mute_background() || s.quiet {
                Some(Duration::from_millis(200))
            } else if s.listener != 0 && s.plays.is_none() && wanted().is_some() {
                Some(Duration::from_secs(1))
            } else {
                None
            };
            if s.changes == seen {
                s = match looks {
                    Some(time) => CHANGED.wait_timeout(s, time).unwrap_or_else(|e| e.into_inner()).0,
                    None => CHANGED.wait(s).unwrap_or_else(|e| e.into_inner()),
                };
            }
            seen = s.changes;
            s.quiet = silent(s.quiet, mute_background(), ours_in_front());
            let to = level(volume(), s.quiet);
            let from = s.level.unwrap_or(1.0);
            drop(s);
            if from != to {
                const STEPS: u32 = 8;
                for i in 1..=STEPS {
                    let mut s = lock();
                    apply(&mut s, if i == STEPS { to } else { from + (to - from) * i as f32 / STEPS as f32 });
                    drop(s);
                    std::thread::sleep(Duration::from_millis(6));
                }
            }
            go_back();
        }
    }

    fn go_back() {
        let wanted = wanted();
        let (listener, plays, ask) = {
            let mut s = lock();
            (s.listener, s.plays.is_some(), std::mem::take(&mut s.ask))
        };
        if listener == 0 {
            return;
        }
        let there = !plays
            && wanted.as_ref().is_some_and(|wanted| {
                let all = unsafe { crate::spatial_fallback::outputs() };
                find(&all.iter().map(|(_, id, name)| (id.as_str(), name.as_str())).collect::<Vec<_>>(), wanted).is_some()
            });
        let again = lock().back.step(there, plays, Instant::now());
        if ask || again {
            tracing::info!(there, changed = ask, "audio: the title is asked to set its output up again");
            unsafe {
                let table = *(listener as *const *const usize);
                let changed: unsafe extern "system" fn(usize, i32, i32, *const u16) -> i32 =
                    std::mem::transmute(*table.add(DEFAULT_CHANGED));
                changed(listener, 0, 0, std::ptr::null());
            }
        }
    }

    fn ours_in_front() -> Option<bool> {
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        unsafe {
            let front = GetForegroundWindow();
            if front.is_null() {
                return None;
            }
            let mut process = 0;
            GetWindowThreadProcessId(front, &mut process);
            Some(process == GetCurrentProcessId())
        }
    }

    pub fn outputs() -> Vec<String> {
        std::thread::spawn(|| {
            let up = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let names = if up { unsafe { crate::spatial_fallback::outputs() } } else { Vec::new() }
                .into_iter()
                .map(|(_, _, name)| name)
                .filter(|name| !name.is_empty())
                .collect();
            if up {
                unsafe { CoUninitialize() };
            }
            names
        })
        .join()
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_as_they_are_written() {
        assert_eq!([None, Some("40"), Some(" 55 % "), Some("250"), Some("loud")].map(volume_from), [100, 40, 55, 100, 100]);
        assert_eq!([None, Some(" "), Some("0"), Some("Default")].map(choice), [None, None, None, None]);
        assert_eq!(choice(Some(" Headset (USB) ")).as_deref(), Some("Headset (USB)"));
        assert_eq!((level(100, false), level(50, false), level(0, false), level(100, true)), (1.0, 0.25, 0.0, 0.0));
    }

    #[test]
    fn an_output_is_found_by_id_then_by_name() {
        let all = [("{0.0}.{a}", "Speakers"), ("{0.0}.{b}", "Headset"), ("{0.0}.{c}", ""), ("Speakers", "Odd")];
        assert_eq!(find(&all, "{0.0}.{B}"), Some(1));
        assert_eq!(find(&all, "headset"), Some(1));
        assert_eq!(find(&all, "Speakers"), Some(3));
        assert_eq!(find(&all, "HDMI"), None);
    }

    #[test]
    fn only_another_window_silences_and_no_window_changes_nothing() {
        assert!(silent(false, true, Some(false)));
        assert!(!silent(true, true, Some(true)));
        assert!(silent(true, true, None) && !silent(false, true, None));
        assert!(!silent(true, false, Some(false)));
    }

    #[test]
    fn a_chosen_output_is_gone_back_to_and_one_that_refuses_is_left_in_peace() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut back = Back::default();
        assert!((0..10).all(|s| !back.step(false, false, at(s))));
        assert!(back.step(true, false, at(10)));
        assert!(!back.step(true, false, at(10)));
        assert!(!back.step(true, true, at(11)));
        assert!(!back.step(false, false, at(12)));
        assert!(back.step(true, false, at(13)));
        let mut back = Back::default();
        let asked = (0..3_600).filter(|&s| back.step(true, false, at(s))).count();
        assert!((55..75).contains(&asked), "{asked}");
    }
}
