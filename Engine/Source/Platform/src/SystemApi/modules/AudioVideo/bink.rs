use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use leila_loader::{ImportResolver, Provenance, Resolution};
use leila_pe::ImportSymbol;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    Off,
    NotLooping,
    All,
    Intro,
}

const INTRO: (u32, u32, u32) = (3840, 2160, 450);
static FIRST_SEEN: AtomicBool = AtomicBool::new(false);

fn parse_mode(value: Option<&OsStr>) -> Mode {
    match leila_core::switch::word_in("LEILA_SKIP_BINK", value, &["0", "1", "all"]) {
        Some("1") => Mode::NotLooping,
        Some("all") => Mode::All,
        _ => Mode::Off,
    }
}

#[repr(C)]
#[allow(dead_code)]
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    frame_num: u32,
    last_frame_num: u32,
    frame_rate: u32,
    frame_rate_div: u32,
    read_error: u32,
    open_flags: u32,
}
const _: () = assert!(std::mem::offset_of!(Movie, open_flags) == 0x20);

const WILL_LOOP: u32 = 0x80;

const NAMES: [&str; 9] = [
    "BinkClose",
    "BinkWait",
    "BinkShouldSkip",
    "BinkDoFrame",
    "BinkDoFrameAsync",
    "BinkDoFrameAsyncMulti",
    "BinkDoFrameAsyncWait",
    "BinkNextFrame",
    "BinkGoto",
];
const CLOSE: usize = 0;

type Export = extern "system" fn(*mut Movie, usize, usize, usize) -> usize;

const WRAPPERS: [Export; 9] = [
    close,
    wait,
    should_skip,
    do_frame,
    do_frame_async,
    do_frame_async_multi,
    do_frame_async_wait,
    next_frame,
    goto,
];

static ORIGINALS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];
static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static MOVIES: Mutex<Option<HashMap<usize, bool>>> = Mutex::new(None);

pub fn wrap(dll: &str, name: &str, address: usize) -> usize {
    static FROM_ENV: OnceLock<Mode> = OnceLock::new();
    let mode = *FROM_ENV.get_or_init(|| {
        let mut mode = parse_mode(std::env::var_os("LEILA_SKIP_BINK").as_deref());
        if mode == Mode::Off && std::env::var("LEILA_SKIP_INTRO").is_ok_and(|v| v.trim() == "1") {
            mode = Mode::Intro;
        }
        if mode != Mode::Off {
            tracing::info!(?mode, "Bink movies are skipped");
        }
        mode
    });
    wrap_with(mode, dll, name, address)
}

fn film_black() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_FILM_BLACK");
        tracing::info!(on, "Bink movies: new pictures start black (LEILA_FILM_BLACK)");
        on
    })
}

const REGISTER: &str = "BinkRegisterFrameBuffers";
static REGISTER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
struct Plane {
    at: *mut u8,
    allocate: u32,
    pitch: u32,
}

#[repr(C)]
struct Pictures {
    count: u32,
    luma_width: u32,
    luma_height: u32,
    chroma_width: u32,
    chroma_height: u32,
    now: u32,
    sets: [[Plane; 5]; 3],
}
const _: () = assert!(std::mem::offset_of!(Pictures, sets) == 24 && size_of::<Pictures>() == 24 + 3 * 80);

fn black_planes(p: &Pictures) -> Vec<(*mut u8, usize, u8)> {
    let sides = [p.luma_width, p.luma_height, p.chroma_width, p.chroma_height];
    let sets = p.sets.iter().take(p.count as usize);
    if p.count as usize > p.sets.len()
        || sides.iter().any(|&s| s == 0 || s > 8192)
        || sets.clone().any(|set| set[4].allocate != 0)
    {
        return Vec::new();
    }
    let kinds = [
        (p.luma_width, p.luma_height, 16),
        (p.chroma_width, p.chroma_height, 128),
        (p.chroma_width, p.chroma_height, 128),
        (p.luma_width, p.luma_height, 255),
    ];
    sets.flat_map(|set| set.iter().zip(kinds))
        .filter(|(plane, (width, ..))| {
            plane.allocate != 0 && !plane.at.is_null() && (*width..=4 * 8192).contains(&plane.pitch)
        })
        .map(|(plane, (width, height, byte))| {
            (plane.at, plane.pitch as usize * (height as usize - 1) + width as usize, byte)
        })
        .collect()
}

fn writable(at: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    let end = at.saturating_add(len);
    let mut from = at;
    while from < end {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let known = unsafe { VirtualQuery(from as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
        if !known || info.State != MEM_COMMIT || info.Protect & 0x1ff & !0x400 != PAGE_READWRITE || info.RegionSize == 0 {
            return false;
        }
        from = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

extern "system" fn register(movie: *mut Movie, pictures: usize, b: usize, c: usize) -> usize {
    if let Some(p) = unsafe { (pictures as *const Pictures).as_ref() } {
        for (at, len, byte) in black_planes(p) {
            if writable(at as usize, len) {
                unsafe { std::ptr::write_bytes(at, byte, len) };
            }
        }
    }
    let original: Export = unsafe { std::mem::transmute(REGISTER_ORIGINAL.load(Ordering::Acquire)) };
    original(movie, pictures, b, c)
}

fn wrap_with(mode: Mode, dll: &str, name: &str, address: usize) -> usize {
    let is_bink = dll
        .get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("bink"));
    if is_bink && name == REGISTER && address != 0 && film_black() {
        let first = REGISTER_ORIGINAL.compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire);
        return if first.is_ok() || first == Err(address) { register as *const () as usize } else { address };
    }
    if mode == Mode::Off || !is_bink || address == 0 {
        return address;
    }
    let Some(i) = NAMES.iter().position(|&n| n == name) else {
        return address;
    };
    let first = ORIGINALS[i].compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire);
    if first.is_err_and(|bound| bound != address) {
        tracing::warn!(dll, name, "a second Bink DLL: its movies are not skipped");
        return address;
    }
    MODE.store(mode as u8, Ordering::Relaxed);
    WRAPPERS[i] as usize
}

fn forward(i: usize, movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let address = ORIGINALS[i].load(Ordering::Acquire);
    let original: Export = unsafe { std::mem::transmute::<usize, Export>(address) };
    original(movie, a, b, c)
}

fn movies() -> std::sync::MutexGuard<'static, Option<HashMap<usize, bool>>> {
    MOVIES.lock().unwrap_or_else(|e| e.into_inner())
}

fn skipped(movie: *mut Movie) -> bool {
    if movie.is_null() {
        return false;
    }
    let mut movies = movies();
    let movies = movies.get_or_insert_with(HashMap::new);
    let skip = *movies.entry(movie as usize).or_insert_with(|| {
        let m = unsafe { &*movie };
        let looping = m.open_flags & WILL_LOOP != 0;
        let mode = MODE.load(Ordering::Relaxed);
        let wanted = if mode == Mode::Intro as u8 {
            let first = !FIRST_SEEN.swap(true, Ordering::Relaxed);
            first && (m.width, m.height, m.frames) == INTRO
        } else {
            !looping || mode == Mode::All as u8
        };
        let skip = m.frames > 0 && wanted;
        tracing::info!(
            width = m.width,
            height = m.height,
            frames = m.frames,
            looping,
            skip,
            "Bink movie"
        );
        skip
    });
    if skip {
        unsafe {
            let frames = (*movie).frames;
            (*movie).frame_num = frames;
            (*movie).last_frame_num = frames;
        }
    }
    skip
}

extern "system" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    if let Some(movies) = movies().as_mut() {
        movies.remove(&(movie as usize));
    }
    forward(CLOSE, movie, a, b, c)
}

macro_rules! wrapper {
    ($name:ident, $i:literal, $skipped:expr) => {
        extern "system" fn $name(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
            if skipped(movie) {
                return $skipped;
            }
            forward($i, movie, a, b, c)
        }
    };
}

wrapper!(wait, 1, 0);
wrapper!(should_skip, 2, 0);
wrapper!(do_frame, 3, 0);
wrapper!(do_frame_async, 4, 1);
wrapper!(do_frame_async_multi, 5, 1);
wrapper!(do_frame_async_wait, 6, 1);
wrapper!(next_frame, 7, 0);
wrapper!(goto, 8, 0);

pub struct SkipMovies<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for SkipMovies<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match (self.inner.resolve(dll, symbol), symbol) {
            (
                Resolution::Found {
                    address,
                    provenance: Provenance::Title,
                },
                ImportSymbol::Name { name, .. },
            ) => Resolution::Found {
                address: wrap(dll, name, address),
                provenance: Provenance::Title,
            },
            (found, _) => found,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_values() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(mode(""), Mode::Off);
        assert_eq!(mode("0"), Mode::Off);
        assert_eq!(mode("1"), Mode::NotLooping);
        assert_eq!(mode("all"), Mode::All);
        assert_eq!(mode(" ALL "), Mode::All);
        assert_eq!(mode("yes"), Mode::Off);
    }

    #[test]
    fn new_pictures_are_filled_with_video_black_line_by_line() {
        let mut memory = vec![7u8; 4096];
        let at = memory.as_mut_ptr();
        let none = Plane { at: std::ptr::null_mut(), allocate: 0, pitch: 0 };
        let plane = |from: usize, pitch| Plane { at: unsafe { at.add(from) }, allocate: 1, pitch };
        let mut p = Pictures {
            count: 1,
            luma_width: 32,
            luma_height: 4,
            chroma_width: 16,
            chroma_height: 2,
            now: 0,
            sets: [[plane(0, 64), plane(256, 16), plane(512, 16), plane(1024, 64), none], [none; 5], [none; 5]],
        };
        extern "system" fn dll(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
            5
        }
        REGISTER_ORIGINAL.store(dll as *const () as usize, Ordering::Release);
        assert_eq!(register(std::ptr::null_mut(), &p as *const _ as usize, 0, 0), 5);
        assert_eq!(register(std::ptr::null_mut(), 0, 0, 0), 5, "no pictures: the DLL's to answer");
        for (from, len, byte) in [(0, 3 * 64 + 32, 16), (256, 32, 128), (512, 32, 128), (1024, 224, 255)] {
            assert!(memory[from..from + len].iter().all(|&b| b == byte), "{from}");
            assert_eq!(memory[from + len], 7, "nothing past the picture's last line");
        }

        p.sets[0][4] = p.sets[0][0];
        assert!(black_planes(&p).is_empty());
        p.sets[0][4] = none;
        p.count = 4;
        assert!(black_planes(&p).is_empty());
        p.count = 1;
        p.sets[0][0].pitch = 8;
        assert_eq!(black_planes(&p).len(), 3);
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CLOSED: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn dll_wait(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        7
    }
    extern "system" fn dll_next(movie: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        unsafe { (*movie).frame_num += 1 };
        0
    }
    extern "system" fn dll_close(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CLOSED.fetch_add(1, Ordering::Relaxed);
        0
    }

    fn movie(frames: u32, open_flags: u32) -> Box<Movie> {
        Box::new(Movie {
            width: 1920,
            height: 1080,
            frames,
            frame_num: 1,
            last_frame_num: 0,
            frame_rate: 30,
            frame_rate_div: 1,
            read_error: 0,
            open_flags,
        })
    }

    #[test]
    fn skips_movies_and_passes_the_rest_through() {
        let bind = |mode, dll: &str, name: &str, f: Export| -> Export {
            let address = wrap_with(mode, dll, name, f as usize);
            unsafe { std::mem::transmute::<usize, Export>(address) }
        };
        let dll = "Bink2Scarlett.dll";
        assert_eq!(wrap_with(Mode::Off, dll, "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, "game.dll", "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, dll, "BinkGetRects", 0x1000), 0x1000);

        let wait = bind(Mode::NotLooping, dll, "BinkWait", dll_wait);
        let next = bind(Mode::NotLooping, dll, "BinkNextFrame", dll_next);
        let close = bind(Mode::NotLooping, dll, "BinkClose", dll_close);
        let do_async = bind(Mode::NotLooping, dll, "BinkDoFrameAsyncMulti", dll_wait);
        assert_ne!(wait as usize, dll_wait as *const () as usize);
        assert_eq!(
            wrap_with(Mode::NotLooping, "bink2other.dll", "BinkWait", 0x2000),
            0x2000
        );

        let mut intro = movie(300, 0);
        let intro_ptr: *mut Movie = &mut *intro;
        assert_eq!(wait(intro_ptr, 0, 0, 0), 0);
        assert_eq!((intro.frame_num, intro.last_frame_num), (300, 300));
        assert_eq!(do_async(intro_ptr, 0, 0, 0), 1);
        assert_eq!(next(intro_ptr, 0, 0, 0), 0);
        assert_eq!(intro.frame_num, 300);
        assert_eq!(CALLS.load(Ordering::Relaxed), 0);

        let mut menu = movie(120, WILL_LOOP);
        let menu_ptr: *mut Movie = &mut *menu;
        assert_eq!(wait(menu_ptr, 0, 0, 0), 7);
        next(menu_ptr, 0, 0, 0);
        assert_eq!(menu.frame_num, 2);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);

        close(intro_ptr, 0, 0, 0);
        close(menu_ptr, 0, 0, 0);
        assert_eq!(CLOSED.load(Ordering::Relaxed), 2);
        assert!(movies().as_ref().unwrap().is_empty());

        bind(Mode::All, dll, "BinkWait", dll_wait);
        let mut menu = movie(120, WILL_LOOP);
        let menu_ptr: *mut Movie = &mut *menu;
        assert_eq!(wait(menu_ptr, 0, 0, 0), 0);
        assert_eq!(menu.frame_num, 120);
        close(menu_ptr, 0, 0, 0);
        assert_eq!(wait(std::ptr::null_mut(), 0, 0, 0), 7);

        bind(Mode::Intro, dll, "BinkWait", dll_wait);
        let intro = || {
            let mut m = movie(450, 0);
            (m.width, m.height) = (3840, 2160);
            m
        };
        let mut first = intro();
        let first_ptr: *mut Movie = &mut *first;
        let mut again = intro();
        let again_ptr: *mut Movie = &mut *again;
        let mut logo = movie(450, 0);
        let logo_ptr: *mut Movie = &mut *logo;
        assert_eq!(wait(first_ptr, 0, 0, 0), 0);
        assert_eq!(first.frame_num, 450);
        assert_eq!(wait(again_ptr, 0, 0, 0), 7);
        assert_eq!(wait(logo_ptr, 0, 0, 0), 7);
        for m in [first_ptr, again_ptr, logo_ptr] {
            close(m, 0, 0, 0);
        }
        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut logo = movie(450, 0);
        let logo_ptr: *mut Movie = &mut *logo;
        let mut late = intro();
        let late_ptr: *mut Movie = &mut *late;
        assert_eq!(wait(logo_ptr, 0, 0, 0), 7);
        assert_eq!(wait(late_ptr, 0, 0, 0), 7);
        close(logo_ptr, 0, 0, 0);
        close(late_ptr, 0, 0, 0);
    }
}
