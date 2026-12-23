use std::cell::OnceCell;
use std::ffi::{CString, c_char, c_void};
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use leila_formats::gfx;
use leila_loader::{LoadedImage, SlotError};

use super::{HookOffsets, Refusal, Style, font::Fonts};

const TEXT_BUFFER_BYTES: usize = 512;
const LARGEST_MOVIE_BYTES: usize = 256 << 10;
const MOST_DRAWN: usize = 8;
const MOST_STORED: usize = 64;
const STRING_FLAG_MASK: usize = 3;
const STRING_TEXT_OFFSET_BYTES: usize = 12;

#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct UiString(usize);

#[repr(C)]
struct Location {
    kind: u32,
    name: UiString,
}

const _: () = assert!(offset_of!(Location, kind) == 0 && offset_of!(Location, name) == 8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    HandedOver,
    LoadedByAMovie,
}

impl TryFrom<u32> for Request {
    type Error = u32;

    fn try_from(kind: u32) -> Result<Self, u32> {
        match kind {
            0 => Ok(Self::HandedOver),
            3 => Ok(Self::LoadedByAMovie),
            other => Err(other),
        }
    }
}

type BuildAddress = unsafe extern "system" fn(*mut c_void, *mut UiString, *const Location);
type AssignString = unsafe extern "system" fn(*mut UiString, *const c_char);

struct Title {
    build_address: BuildAddress,
    assign_string: AssignString,
}

static TITLE: OnceLock<Title> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Fixed(Style),
    Auto { pad: Option<Style> },
}

static STYLE: OnceLock<Mode> = OnceLock::new();

fn mode() -> Mode {
    STYLE.get().copied().unwrap_or(Mode::Fixed(Style::KeyCaps))
}

static SERVED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
enum Warning {
    Unreadable,
    NothingDrawn,
    TooManyMovies,
}

static WARNED: AtomicU8 = AtomicU8::new(0);

fn warn_once(warning: Warning) {
    let bit = 1 << warning as u8;
    if WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::warn!(
            ?warning,
            "prompts: the icon movie keeps its gamepad pictures"
        );
    }
}

struct Drawn {
    original: Box<[u8]>,
    style: Style,
    redrawn: &'static [u8],
}

struct Stored {
    tag: String,
    address: usize,
    len: usize,
    keys: Option<&'static [u8]>,
    pad: Option<&'static [u8]>,
}

struct Kept {
    drawn: Vec<Drawn>,
    refused: Vec<(Box<[u8]>, Style)>,
    stored: Vec<Stored>,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    drawn: Vec::new(),
    refused: Vec::new(),
    stored: Vec::new(),
});

fn kept() -> MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the pointer does not lead to code of the image")]
    NotATitlePointer,
    #[error("the hook is already placed")]
    AlreadyPlaced,
    #[error(transparent)]
    Slot(#[from] SlotError),
}

pub unsafe fn install(
    image: &LoadedImage,
    offsets: HookOffsets,
    style: Style,
) -> Result<(), Refused> {
    unsafe { place(image, offsets, Mode::Fixed(style)) }
}

pub unsafe fn install_auto(image: &LoadedImage, offsets: HookOffsets, pad: Option<Style>) -> Result<(), Refused> {
    unsafe { place(image, offsets, Mode::Auto { pad }) }
}

unsafe fn place(image: &LoadedImage, offsets: HookOffsets, mode: Mode) -> Result<(), Refused> {
    let assign_string = image.code_address(offsets.string_assign.0)?;
    let slot = offsets.movie_address_builder.0;
    let build_address = unsafe { image.read_pointer(slot) }?;
    let builder_offset = build_address
        .checked_sub(image.base())
        .and_then(|offset| u32::try_from(offset).ok())
        .ok_or(Refused::NotATitlePointer)?;
    if image.code_address(builder_offset).is_err() {
        return Err(Refused::NotATitlePointer);
    }
    let title = unsafe {
        Title {
            build_address: std::mem::transmute::<usize, BuildAddress>(build_address),
            assign_string: std::mem::transmute::<usize, AssignString>(assign_string),
        }
    };
    TITLE.set(title).map_err(|_| Refused::AlreadyPlaced)?;
    STYLE.set(mode).map_err(|_| Refused::AlreadyPlaced)?;
    let hook: BuildAddress = movie_address;
    unsafe { image.write_pointer(slot, hook as usize) }?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct InMemory<'a> {
    address: usize,
    len: usize,
    tag: &'a str,
}

impl<'a> InMemory<'a> {
    fn parse(text: &'a str) -> Option<Self> {
        let (fields, tag) = text.strip_prefix("memory:$")?.split_once(':')?;
        let mut fields = fields.split(',');
        let address = usize::from_str_radix(fields.next()?, 16).ok()?;
        let len: usize = fields.next()?.parse().ok()?;
        let span_fits = address != 0 && address.checked_add(len).is_some();
        (span_fits && (gfx::HEADER_BYTES..=LARGEST_MOVIE_BYTES).contains(&len)).then_some(Self {
            address,
            len,
            tag,
        })
    }
}

fn address_text(movie: &[u8], name: &str) -> Option<CString> {
    CString::new(format!(
        "memory:${:016X},{},0:darner:{name}",
        movie.as_ptr().addr(),
        movie.len()
    ))
    .ok()
}

struct UiText {
    bytes: [u8; TEXT_BUFFER_BYTES],
    len: usize,
}

impl UiText {
    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|text| std::str::from_utf8(text).ok())
            .unwrap_or_default()
    }

    unsafe fn read(string: UiString) -> Option<Self> {
        let block = string.0 & !STRING_FLAG_MASK;
        if block == 0 {
            return None;
        }
        let from = block.checked_add(STRING_TEXT_OFFSET_BYTES)? as *const u8;
        let mut text = Self {
            bytes: [0; TEXT_BUFFER_BYTES],
            len: 0,
        };
        for at in 0..TEXT_BUFFER_BYTES {
            let byte = unsafe { from.add(at).read() };
            if byte == 0 {
                text.len = at;
                let valid = std::str::from_utf8(text.bytes.get(..at)?).is_ok();
                return (valid && at > 0).then_some(text);
            }
            *text.bytes.get_mut(at)? = byte;
        }
        None
    }
}

unsafe fn copy_of(memory: &InMemory) -> Option<Box<[u8]>> {
    let from = memory.address as *const u8;
    let header = unsafe { from.cast::<[u8; gfx::HEADER_BYTES]>().read_unaligned() };
    if !gfx::names_movie(&header, memory.len) {
        return None;
    }
    let mut copy = Vec::with_capacity(memory.len);
    unsafe {
        from.copy_to_nonoverlapping(copy.as_mut_ptr(), memory.len);
        copy.set_len(memory.len);
    }
    Some(copy.into_boxed_slice())
}

fn redrawn(original: Box<[u8]>, style: Style) -> Option<&'static [u8]> {
    let drawn_before = |kept: &Kept| {
        kept.drawn
            .iter()
            .find(|drawn| drawn.original == original && drawn.style == style)
            .map(|drawn| drawn.redrawn)
    };
    {
        let kept = kept();
        if let Some(redrawn) = drawn_before(&kept) {
            return Some(redrawn);
        }
        if kept.refused.iter().any(|(o, s)| *o == original && *s == style) {
            return None;
        }
        if kept.drawn.len() >= MOST_DRAWN {
            drop(kept);
            warn_once(Warning::TooManyMovies);
            return None;
        }
    }
    let fonts = OnceCell::new();
    let glyph = |character| fonts.get_or_init(Fonts::open).glyph(character);
    let warning = match style.redraw(&original, &glyph) {
        Ok(drawn) => {
            let drawn = drawn.into_boxed_slice();
            let mut kept = kept();
            if let Some(redrawn) = drawn_before(&kept) {
                return Some(redrawn);
            }
            let redrawn: &'static [u8] = Box::leak(drawn);
            kept.drawn.push(Drawn { original, style, redrawn });
            drop(kept);
            match style {
                Style::KeyCaps => tracing::info!(
                    bytes = redrawn.len(),
                    "prompts: key caps drawn into the icon movie"
                ),
                Style::PlayStation => tracing::info!(
                    bytes = redrawn.len(),
                    "prompts: PlayStation symbols drawn into the icon movie"
                ),
            }
            return Some(redrawn);
        }
        Err(Refusal::NotIconMovie) => return None,
        Err(Refusal::Unreadable) => Warning::Unreadable,
        Err(Refusal::NothingDrawn) => Warning::NothingDrawn,
    };
    let mut kept = kept();
    if kept.refused.len() < MOST_DRAWN * 2 && !kept.refused.iter().any(|(o, s)| *o == original && *s == style) {
        kept.refused.push((original, style));
    }
    drop(kept);
    warn_once(warning);
    None
}

unsafe fn keep(memory: &InMemory) {
    let original = unsafe { copy_of(memory) };
    let (keys, pad) = match (original, mode()) {
        (None, _) => (None, None),
        (Some(o), Mode::Fixed(style)) => {
            let r = redrawn(o, style);
            (r, r)
        }
        (Some(o), Mode::Auto { pad }) => {
            let keys = redrawn(o.clone(), Style::KeyCaps);
            let pad = match (keys, pad) {
                (Some(_), Some(style)) => redrawn(o, style),
                _ => None,
            };
            (keys, pad)
        }
    };
    let mut kept = kept();
    kept.stored.retain(|stored| stored.tag != memory.tag);
    if keys.is_none() && pad.is_none() {
        return;
    }
    if kept.stored.len() >= MOST_STORED {
        kept.stored.remove(0);
    }
    kept.stored.push(Stored {
        tag: memory.tag.to_owned(),
        address: memory.address,
        len: memory.len,
        keys,
        pad,
    });
}

fn wants_keys(mode: Mode) -> bool {
    match mode {
        Mode::Fixed(_) => true,
        Mode::Auto { .. } => leila_core::pad::keyboard_last(),
    }
}

fn served(memory: &InMemory) -> Option<&'static [u8]> {
    let keys = wants_keys(mode());
    kept()
        .stored
        .iter()
        .find(|stored| {
            stored.tag == memory.tag && stored.address == memory.address && stored.len == memory.len
        })
        .and_then(|stored| if keys { stored.keys } else { stored.pad })
}

fn serve(title: &Title, out: *mut UiString, name: UiString, memory: &InMemory) {
    let Some(movie) = served(memory) else {
        return;
    };
    let Some(text) =
        unsafe { UiText::read(name) }.and_then(|name| address_text(movie, name.as_str()))
    else {
        return;
    };
    unsafe { (title.assign_string)(out, text.as_ptr()) };
    if !SERVED.swap(true, Ordering::Relaxed) {
        match mode() {
            Mode::Fixed(Style::KeyCaps) => {
                tracing::info!("prompts: the title loads the icon movie with key caps");
            }
            Mode::Fixed(Style::PlayStation) => {
                tracing::info!("prompts: the title loads the icon movie with PlayStation symbols");
            }
            Mode::Auto { .. } => tracing::info!(
                "prompts: the title loads the icon movie with the icons of the input used last (key caps or the pad's)"
            ),
        }
    }
}

extern "system" fn movie_address(this: *mut c_void, out: *mut UiString, location: *const Location) {
    let Some(title) = TITLE.get() else {
        return;
    };
    unsafe { (title.build_address)(this, out, location) };
    if out.is_null() || location.is_null() {
        return;
    }
    let (Location { kind, name }, answer) =
        unsafe { (location.read_unaligned(), out.read_unaligned()) };
    let Ok(request) = Request::try_from(kind) else {
        return;
    };
    let Some(answer) = (unsafe { UiText::read(answer) }) else {
        return;
    };
    let Some(memory) = InMemory::parse(answer.as_str()) else {
        return;
    };
    match request {
        Request::HandedOver => unsafe { keep(&memory) },
        Request::LoadedByAMovie => serve(title, out, name, &memory),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::Mutex;

    use super::super::fixtures::{icon_movie, known_icons};
    use super::{
        InMemory, LARGEST_MOVIE_BYTES, Location, Mode, Request, Style, TEXT_BUFFER_BYTES, TITLE, Title,
        UiString, UiText, address_text, movie_address, wants_keys,
    };

    fn block(text: &[u8]) -> Vec<u64> {
        let mut bytes = vec![0u8; 12];
        bytes.extend(text);
        bytes.push(0);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let (words, _) = bytes.as_chunks::<8>();
        words.iter().map(|word| u64::from_le_bytes(*word)).collect()
    }

    fn string(block: &[u64]) -> UiString {
        UiString(block.as_ptr().addr())
    }

    #[test]
    fn an_address_in_memory_gives_its_address_length_and_tag() {
        assert_eq!(
            InMemory::parse("memory:$00000000DEADBEEF,300,0:tag-one"),
            Some(InMemory {
                address: 0xDEAD_BEEF,
                len: 300,
                tag: "tag-one",
            })
        );
    }

    #[test]
    fn other_addresses_are_not_in_memory() {
        for text in [
            "disk:/our/movie",
            "memory:$0000000000000000,10,0:tag",
            "memory:$00000000DEADBEEF,0,0:tag",
            "memory:$00000000DEADBEEF,7,0:tag",
            "memory:$00000000DEADBEEF,ten,0:tag",
            "memory:$00000000DEADBEEF,10,0",
            "memory:$XYZ,10,0:tag",
        ] {
            assert_eq!(InMemory::parse(text), None, "{text}");
        }
        let too_large = format!("memory:$00000000DEADBEEF,{},0:tag", LARGEST_MOVIE_BYTES + 1);
        assert_eq!(InMemory::parse(&too_large), None);
        assert!(InMemory::parse("memory:$00000000DEADBEEF,8,0:tag").is_some());
    }

    #[test]
    fn an_address_whose_span_wraps_is_not_in_memory() {
        for text in [
            "memory:$FFFFFFFFFFFFFFF0,300,0:tag",
            "memory:$FFFFFFFFFFFFFFFF,8,0:tag",
            "memory:$FFFFFFFFFFFFFFF8,8,0:tag",
        ] {
            assert_eq!(InMemory::parse(text), None, "{text}");
        }
        assert!(InMemory::parse("memory:$FFFFFFFFFFFFFFF7,8,0:tag").is_some());
    }

    #[test]
    fn our_address_text_parses_back_to_our_movie() {
        let movie = [1u8; 9];

        let text = address_text(&movie, "our.movie").unwrap();

        assert_eq!(
            InMemory::parse(text.to_str().unwrap()),
            Some(InMemory {
                address: movie.as_ptr().addr(),
                len: 9,
                tag: "darner:our.movie",
            })
        );
    }

    #[test]
    fn a_string_gives_its_text_whatever_its_flag_bits() {
        let block = block(b"memory:$1,2,0:tag");

        let read = unsafe { UiText::read(UiString(block.as_ptr().addr() | 2)) };

        assert_eq!(read.as_ref().map(UiText::as_str), Some("memory:$1,2,0:tag"));
    }

    #[test]
    fn a_null_an_empty_an_overlong_or_a_wrapping_string_gives_nothing() {
        let empty = block(b"");
        let longest = block(&[b'a'; TEXT_BUFFER_BYTES - 1]);
        let overlong = block(&[b'a'; TEXT_BUFFER_BYTES]);

        let read = unsafe {
            [
                UiText::read(UiString(1)).is_some(),
                UiText::read(UiString(usize::MAX)).is_some(),
                UiText::read(string(&empty)).is_some(),
                UiText::read(string(&longest)).is_some(),
                UiText::read(string(&overlong)).is_some(),
            ]
        };

        assert_eq!(read, [false, false, false, true, false]);
    }

    #[test]
    fn only_two_kinds_of_request_are_acted_on() {
        assert_eq!(Request::try_from(0), Ok(Request::HandedOver));
        assert_eq!(Request::try_from(3), Ok(Request::LoadedByAMovie));
        for kind in [1, 2, 4, u32::MAX] {
            assert_eq!(Request::try_from(kind), Err(kind));
        }
    }

    unsafe extern "system" fn build_address(
        this: *mut c_void,
        out: *mut UiString,
        _: *const Location,
    ) {
        unsafe { out.write(UiString(this.addr())) };
    }

    static ASSIGNED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    unsafe extern "system" fn assign_string(_: *mut UiString, text: *const c_char) {
        let text = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
        ASSIGNED.lock().unwrap().push(text);
    }

    fn ask(kind: u32, name: &[u64], answer: &[u64]) -> Vec<String> {
        let location = Location {
            kind,
            name: string(name),
        };
        let mut out = UiString(0);
        movie_address(
            answer.as_ptr().cast_mut().cast(),
            &raw mut out,
            &raw const location,
        );
        assert_eq!(out.0, answer.as_ptr().addr());
        std::mem::take(&mut *ASSIGNED.lock().unwrap())
    }

    fn in_memory(movie: &[u8], tag: &str) -> Vec<u64> {
        block(
            format!(
                "memory:${:016X},{},0:{tag}",
                movie.as_ptr().addr(),
                movie.len()
            )
            .as_bytes(),
        )
    }

    #[test]
    fn a_movie_loaded_by_name_is_answered_with_the_redrawn_copy_of_what_the_store_holds() {
        assert!(
            TITLE
                .set(Title {
                    build_address,
                    assign_string,
                })
                .is_ok()
        );
        let name = block(b"our.movie");
        let icons = icon_movie(&known_icons());
        let again = icons.clone();
        let other = [&b"GFX\x0b"[..], &13u32.to_le_bytes(), &[0; 5]].concat();
        let (one, two) = (in_memory(&icons, "tag-one"), in_memory(&again, "tag-two"));

        assert_eq!(ask(3, &name, &one), [""; 0]);

        assert_eq!(ask(0, &name, &one), [""; 0]);
        let served = ask(3, &name, &one);
        assert_eq!(served.len(), 1);
        let ours = InMemory::parse(&served[0]).unwrap();
        assert_eq!(ours.tag, "darner:our.movie");
        assert_ne!(ours.address, icons.as_ptr().addr());
        assert_eq!(ask(2, &name, &one), [""; 0]);

        assert_eq!(ask(0, &name, &two), [""; 0]);
        assert_eq!(ask(3, &name, &two), served);

        let moved = in_memory(&again, "tag-one");
        assert_eq!(ask(3, &name, &moved), [""; 0]);

        let replaced = in_memory(&other, "tag-one");
        assert_eq!(ask(0, &name, &replaced), [""; 0]);
        assert_eq!(ask(3, &name, &one), [""; 0]);
        assert_eq!(ask(3, &name, &two), served);
    }

    #[test]
    fn auto_mode_follows_the_input_used_last() {
        leila_core::pad::note_input(false);
        assert!(!wants_keys(Mode::Auto { pad: None }), "pad last: the pad's pictures");
        leila_core::pad::note_input(true);
        assert!(wants_keys(Mode::Auto { pad: Some(Style::PlayStation) }), "keyboard last: key caps");
        assert!(wants_keys(Mode::Fixed(Style::PlayStation)));
        assert!(wants_keys(Mode::Fixed(Style::KeyCaps)));
    }
}
