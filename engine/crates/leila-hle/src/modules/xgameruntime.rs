#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    display, speech, storage, xasync, xgame, xgamesave, xgameui, xnetworking, xpackage, xstore,
    xsystem, xuser,
};
use crate::{HleModule, hle_export};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const NOT_SUPPORTED: HRESULT = 0x8007_0032_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
        Guid {
            data1,
            data2,
            data3,
            data4,
        }
    }
}

impl std::fmt::Display for Guid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let d = self.data4;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

#[repr(C)]
pub struct Object {
    vtable: *const *const (),
    area: &'static str,
    slots: usize,
}

unsafe impl Sync for Object {}

impl Object {
    pub const fn new<const N: usize>(area: &'static str, methods: &'static Methods<N>) -> Object {
        Object {
            vtable: methods.0.as_ptr(),
            area,
            slots: N,
        }
    }
}

pub struct Methods<const N: usize>(pub [*const (); N]);

unsafe impl<const N: usize> Sync for Methods<N> {}

macro_rules! spare {
    ($($slot:literal)*) => { [$(missing::<$slot> as *const ()),*] };
}

pub const fn with_spare<const K: usize, const N: usize>(known: [*const (); K]) -> Methods<N> {
    let spare = spare!(
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23
        24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47
        48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71
        72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89 90 91 92 93 94 95
    );
    assert!(K <= N && N <= spare.len());
    let mut table = [std::ptr::null(); N];
    let mut i = 0;
    while i < N {
        table[i] = if i < K { known[i] } else { spare[i] };
        i += 1;
    }
    Methods(table)
}

pub type Interface = (Guid, Guid, &'static Object);

const AREAS: &[&[Interface]] = &[
    xasync::INTERFACES,
    xuser::INTERFACES,
    xsystem::INTERFACES,
    xgame::INTERFACES,
    storage::INTERFACES,
    xnetworking::INTERFACES,
    xpackage::INTERFACES,
    display::INTERFACES,
    xgamesave::INTERFACES,
    xstore::INTERFACES,
    xgameui::INTERFACES,
    speech::INTERFACES,
    ERROR_INTERFACES,
];

pub extern "system" fn add_ref(_: *const Object) -> u32 {
    1
}

pub extern "system" fn missing<const SLOT: usize>(this: *const Object) -> HRESULT {
    let area = unsafe { (*this).area };
    tracing::warn!(
        area,
        slot = format_args!("{:#x}", SLOT * 8),
        "runtime method not implemented"
    );
    xasync::E_NOTIMPL
}

pub fn put<T>(out: *mut T, value: T) -> HRESULT {
    if out.is_null() {
        return xasync::E_INVALIDARG;
    }
    unsafe { out.write(value) };
    S_OK
}

pub fn put_string(text: &str, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    let len = text.len() + 1;
    if buffer.is_null() || size < len {
        return xasync::E_NOT_SUFFICIENT_BUFFER;
    }
    unsafe {
        buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
        buffer.add(text.len()).write(0);
    }
    if !used.is_null() {
        unsafe { used.write(len) };
    }
    S_OK
}

pub fn text(s: *const c_char) -> Option<String> {
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}

pub fn token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn method<F: Copy>(object: &Object, slot: usize) -> F {
    unsafe { std::mem::transmute_copy(&*object.vtable.add(slot / 8)) }
}

#[cfg(test)]
pub(crate) fn assert_room<const N: usize>(methods: &'static Methods<N>, old_len: usize) {
    assert!(N >= old_len + 8, "{N} entries, {old_len} before");
    let object = Object::new("test", methods);
    let spare = &methods.0[old_len..old_len + 8];
    for (i, &entry) in spare.iter().enumerate() {
        assert!(!entry.is_null(), "entry {}", old_len + i);
        assert!(!spare[..i].contains(&entry), "entry {i} repeats");
        type Spare = extern "system" fn(*const Object) -> HRESULT;
        assert_eq!(
            method::<Spare>(&object, (old_len + i) * 8)(&object),
            xasync::E_NOTIMPL,
            "entry {}",
            old_len + i
        );
    }
}

pub extern "system" fn XGameRuntimeInitialize() -> HRESULT {
    tracing::info!("XGameRuntimeInitialize");
    S_OK
}

pub extern "system" fn XGameRuntimeUninitialize() {
    tracing::info!("XGameRuntimeUninitialize");
}

static RUNTIME_BUILD: AtomicU64 = AtomicU64::new(0);

pub fn runtime_build() -> u64 {
    RUNTIME_BUILD.load(Ordering::Relaxed)
}

fn note_build(build: u64) {
    let _ = RUNTIME_BUILD.compare_exchange(0, build, Ordering::Relaxed, Ordering::Relaxed);
    leila_gpu::device::note_runtime_build(build);
}

pub extern "system" fn InitializeApiImpl(version: u64, build: u64) -> HRESULT {
    tracing::info!(version, build, "InitializeApiImpl");
    note_build(build);
    S_OK
}

pub extern "system" fn InitializeApiImplEx(version: u64, build: u64, flags: u64) -> HRESULT {
    tracing::info!(version, build, flags, "InitializeApiImplEx");
    note_build(build);
    S_OK
}

pub extern "system" fn InitializeApiImplEx2(
    version: u64,
    build: u64,
    flags: u64,
    options: *const c_void,
) -> HRESULT {
    tracing::info!(version, build, flags, ?options, "InitializeApiImplEx2");
    note_build(build);
    S_OK
}

pub extern "system" fn UninitializeApiImpl() {
    tracing::info!("UninitializeApiImpl");
}

pub extern "system" fn QueryApiImpl(
    provider: *const Guid,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    static QUERIED: Mutex<Vec<(Guid, Guid, u64)>> = Mutex::new(Vec::new());
    if out.is_null() {
        return E_POINTER;
    }
    let (Some(&provider), Some(&iid)) = (unsafe { provider.as_ref() }, unsafe { iid.as_ref() })
    else {
        return NOT_SUPPORTED;
    };
    #[cfg(feature = "diagnostics")]
    if tracing::enabled!(tracing::Level::DEBUG) {
        static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let from = super::kernel::callers();
        let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if !calls.contains(&from) {
            tracing::debug!(%provider, %iid, %from, "runtime call");
            calls.push(from);
        }
    }
    let found = AREAS
        .iter()
        .flat_map(|area| area.iter())
        .find(|(p, i, _)| (*p, *i) == (provider, iid));
    if let Some(&(_, _, object)) = found {
        unsafe { out.write((object as *const Object).cast_mut().cast()) };
        return S_OK;
    }
    let mut queried = QUERIED.lock().unwrap_or_else(|e| e.into_inner());
    match queried.iter_mut().find(|(p, i, _)| (*p, *i) == (provider, iid)) {
        None => {
            queried.push((provider, iid, 1));
            tracing::warn!(%provider, %iid, "runtime API area not implemented");
        }
        Some((_, _, calls)) => {
            *calls += 1;
            #[cfg(feature = "diagnostics")]
            if calls.is_power_of_two() {
                tracing::info!(%provider, %iid, calls = *calls, "runtime API area not implemented, asked again");
            }
        }
    }
    NOT_SUPPORTED
}

pub extern "system" fn XErrorReport(hr: HRESULT, message: *const c_char) {
    let text = if message.is_null() {
        "".into()
    } else {
        unsafe { CStr::from_ptr(message) }.to_string_lossy()
    };
    tracing::warn!(hr = format_args!("{:#010x}", hr as u32), message = %text, "XErrorReport");
    let callback = *ERROR_CALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((callback, context)) = callback {
        let callback: ErrorCallback = unsafe { std::mem::transmute(callback) };
        let message = if message.is_null() {
            c"".as_ptr()
        } else {
            message
        };
        callback(hr, message, context as *mut c_void);
    }
}

type ErrorCallback = extern "system" fn(HRESULT, *const c_char, *mut c_void) -> bool;

static ERROR_CALLBACK: Mutex<Option<(usize, usize)>> = Mutex::new(None);

pub const ERROR_AREA: Guid = Guid::new(
    0x8ca4_67f7,
    0x22e8,
    0x4096,
    [0x84, 0x56, 0xbb, 0x8a, 0xa1, 0x3f, 0x79, 0xd8],
);
static ERROR_OBJECT: Object = Object::new("errors", &ERROR_METHODS);
const ERROR_INTERFACES: &[Interface] = &[(ERROR_AREA, ERROR_AREA, &ERROR_OBJECT)];

extern "system" fn error_report(_: *const Object, hr: HRESULT, message: *const c_char) {
    XErrorReport(hr, message);
}
extern "system" fn error_set_callback(
    _: *const Object,
    callback: Option<ErrorCallback>,
    context: *mut c_void,
) {
    *ERROR_CALLBACK.lock().unwrap_or_else(|e| e.into_inner()) =
        callback.map(|c| (c as usize, context as usize));
}
extern "system" fn error_set_options(_: *const Object, debugger: u32, no_debugger: u32) {
    tracing::info!(debugger, no_debugger, "XErrorSetOptions: logged only");
}
static ERROR_METHODS: Methods<6> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    error_report as *const (),
    error_set_callback as *const (),
    error_set_options as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xgameruntime",
        dlls: &["xgameruntime.dll"],
        exports: vec![
            hle_export!(XGameRuntimeInitialize),
            hle_export!(XGameRuntimeUninitialize),
            hle_export!(InitializeApiImpl),
            hle_export!(InitializeApiImplEx),
            hle_export!(InitializeApiImplEx2),
            hle_export!(UninitializeApiImpl),
            hle_export!(QueryApiImpl),
            hle_export!(XErrorReport),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::kernel::{FreeLibrary, GetProcAddress, LoadLibraryExA};

    #[test]
    fn method_tables_cover_every_gdk_slot() {
        const GDK_LAST_SLOT: &[(u32, u32, usize)] = &[
            (0x073b_7dcb, 0x073b_7dcb, 0xf0),
            (0x01ac_d177, 0x01ac_d177, 0x120),
            (0x01ac_d177, 0xeb9b_f948, 0x130),
            (0x01ac_d177, 0xcef4_fac0, 0x18),
            (0x7d82_4997, 0x0cc6_a956, 0x50),
            (0xe349_bd1a, 0x1861_cf2e, 0x40),
            (0xb884_675d, 0xb884_675d, 0x18),
            (0x973a_344e, 0x2549_f142, 0x28),
            (0x8836_fe87, 0x8836_fe87, 0x18),
            (0x0651_aae2, 0x0651_aae2, 0x20),
            (0xbbfb_dcc7, 0xbbfb_dcc7, 0x18),
            (0xf4fa_f4d4, 0x41a4_e10c, 0x40),
            (0x37e5_6907, 0xbf23_46b2, 0xa0),
            (0xaf40_6016, 0x0b9d_556e, 0x148),
            (0x03f0_fe74, 0x35f0_7670, 0x20),
            (0x1b33_9674, 0x1b33_9674, 0x28),
            (0xa4f1_aee2, 0x22e6_72d7, 0x88),
            (0x704c_3f58, 0x1bff_f3af, 0x100),
            (0x0dd1_12ac, 0xb09d_803c, 0x298),
            (0x0dd1_12ac, 0x2d42_fea5, 0x240),
            (0xdfcd_4649, 0xeaf6_69df, 0x190),
            (0x3e24_1977, 0xd722_b373, 0xa8),
            (0x0651_aae2, 0x014d_1cc3, 0x38),
            (0x7f0f_e8b8, 0x2e4f_76fe, 0x28),
            (0x95fd_18d2, 0x026b_010c, 0x20),
            (0x8ca4_67f7, 0x8ca4_67f7, 0x28),
        ];
        let interfaces: Vec<_> = AREAS.iter().flat_map(|area| area.iter()).collect();
        for &(provider, iid, last) in GDK_LAST_SLOT {
            let Some((_, _, object)) = interfaces
                .iter()
                .find(|(p, i, _)| (p.data1, i.data1) == (provider, iid))
            else {
                panic!("{provider:08x}/{iid:08x} is no longer served");
            };
            assert!(
                object.slots * 8 > last,
                "{} ({provider:08x}/{iid:08x}): table ends at {:#x}, the GDK calls {last:#x}",
                object.area,
                object.slots * 8 - 8,
            );
        }
    }

    #[test]
    fn reported_errors_reach_the_titles_callback() {
        use std::sync::atomic::{AtomicI32, AtomicUsize};
        static SEEN: AtomicI32 = AtomicI32::new(0);
        static CONTEXT: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn seen(hr: HRESULT, message: *const c_char, context: *mut c_void) -> bool {
            assert_eq!(unsafe { CStr::from_ptr(message) }, c"broken");
            SEEN.store(hr, Ordering::SeqCst);
            CONTEXT.store(context as usize, Ordering::SeqCst);
            true
        }
        let mut object = std::ptr::null_mut();
        assert_eq!(QueryApiImpl(&ERROR_AREA, &ERROR_AREA, &mut object), S_OK);
        let errors = &ERROR_OBJECT;
        type Set = extern "system" fn(*const Object, Option<ErrorCallback>, *mut c_void);
        type Report = extern "system" fn(*const Object, HRESULT, *const c_char);
        type Options = extern "system" fn(*const Object, u32, u32);
        method::<Set>(errors, 0x20)(errors, Some(seen), 0x5a as *mut c_void);
        method::<Report>(errors, 0x18)(errors, 0x8000_4005_u32 as i32, c"broken".as_ptr());
        assert_eq!(SEEN.load(Ordering::SeqCst), 0x8000_4005_u32 as i32);
        assert_eq!(CONTEXT.load(Ordering::SeqCst), 0x5a);
        method::<Set>(errors, 0x20)(errors, None, std::ptr::null_mut());
        method::<Report>(errors, 0x18)(errors, 1, c"broken".as_ptr());
        assert_eq!(SEEN.load(Ordering::SeqCst), 0x8000_4005_u32 as i32);
        method::<Options>(errors, 0x28)(errors, 1, 4);
    }

    #[test]
    fn activation_areas_register_and_refuse_invites() {
        type Register = extern "system" fn(
            *const Object,
            *const c_void,
            *mut c_void,
            *const c_void,
            *mut u64,
        ) -> HRESULT;
        type Unregister = extern "system" fn(*const Object, u64, bool) -> bool;
        type Accept = extern "system" fn(*const Object, *const c_char) -> HRESULT;
        let null = std::ptr::null();
        for (object, accept) in [
            (&xgame::ACTIVATION_OBJECT, Some(0x28)),
            (&xgame::PROTOCOL_OBJECT, None),
            (&xgame::INVITES_OBJECT, Some(0x38)),
        ] {
            let mut token = 0;
            let register = method::<Register>(object, 0x18);
            assert_eq!(
                register(object, null, null.cast_mut(), null, &mut token),
                S_OK
            );
            assert_ne!(token, 0);
            assert!(method::<Unregister>(object, 0x20)(object, token, true));
            if let Some(at) = accept {
                let refused = method::<Accept>(object, at)(object, c"ms-xbl-invite://x".as_ptr());
                assert_eq!(refused, xasync::E_INVALIDARG);
            }
        }
    }

    #[test]
    fn a_query_without_room_for_the_object_fails_with_e_pointer() {
        let (provider, iid) = (&xuser::PROVIDER, &xuser::IID);
        assert_eq!(QueryApiImpl(provider, iid, std::ptr::null_mut()), E_POINTER);
        let unknown = Guid::new(1, 2, 3, [4; 8]);
        assert_eq!(
            QueryApiImpl(&unknown, &unknown, std::ptr::null_mut()),
            E_POINTER
        );
        let mut out = std::ptr::null_mut();
        assert_eq!(QueryApiImpl(provider, iid, &mut out), S_OK);
        assert_eq!(out.cast_const(), (&xuser::OBJECT as *const Object).cast());
    }

    #[test]
    fn title_stub_loads_the_runtime_dynamically() {
        let load = |name: &CStr| LoadLibraryExA(name.as_ptr().cast(), std::ptr::null_mut(), 0x800);
        let runtime = load(c"xgameruntime.dll");
        assert!(!runtime.is_null());
        let proc = |name: &CStr| GetProcAddress(runtime, name.as_ptr().cast());
        for name in [
            c"InitializeApiImpl",
            c"InitializeApiImplEx",
            c"InitializeApiImplEx2",
            c"QueryApiImpl",
            c"UninitializeApiImpl",
            c"XErrorReport",
        ] {
            assert!(!proc(name).is_null(), "{name:?}");
        }
        assert!(proc(c"NotAnExport").is_null());
        let ordinal = std::ptr::without_provenance::<u8>(1);
        assert!(GetProcAddress(runtime, ordinal).is_null());

        type Init = extern "system" fn(u64, u64, u64) -> HRESULT;
        type Query = extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> HRESULT;
        let (init, query) = unsafe {
            (
                std::mem::transmute::<*mut c_void, Init>(proc(c"InitializeApiImplEx")),
                std::mem::transmute::<*mut c_void, Query>(proc(c"QueryApiImpl")),
            )
        };
        assert_eq!(init(1, 2, 2), S_OK);
        let guid = Guid {
            data1: 1,
            data2: 2,
            data3: 3,
            data4: [4; 8],
        };
        let untouched = 0x1234 as *mut c_void;
        let mut out = untouched;
        assert!(query(&guid, &guid, &mut out) < 0);
        assert_eq!(out, untouched);
        assert_eq!(FreeLibrary(runtime), 1);

        #[cfg(windows)]
        {
            let kernel32 = load(c"kernel32.dll");
            assert!(!kernel32.is_null(), "host DLLs still load from the host");
            assert!(!GetProcAddress(kernel32, c"GetTickCount".as_ptr().cast()).is_null());
        }
    }
}
