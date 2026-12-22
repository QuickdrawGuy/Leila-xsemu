#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub(crate) const S_FALSE: HRESULT = 1;
pub(crate) const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub(crate) const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub(crate) const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub(crate) const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub(crate) const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
pub(crate) const NOT_FOUND: HRESULT = 0x887A_0002_u32 as i32;
pub(crate) const MORE_DATA: HRESULT = 0x887A_0003_u32 as i32;

pub type Iid = [u8; 16];

pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Iid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

pub fn guid_text(g: &Iid) -> String {
    let a = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let b = u16::from_le_bytes([g[4], g[5]]);
    let c = u16::from_le_bytes([g[6], g[7]]);
    let d: String = g[8..].iter().map(|x| format!("{x:02x}")).collect();
    format!("{a:08x}-{b:04x}-{c:04x}-{}-{}", &d[..4], &d[4..])
}

#[repr(C)]
pub struct Object {
    functions: *const *const (),
    bits: u32,
    refs: AtomicU32,
}
unsafe impl Sync for Object {}

impl Object {
    pub(crate) const fn new<const N: usize>(table: &'static Table<N>) -> Self {
        Object {
            functions: table.0.as_ptr(),
            bits: 0,
            refs: AtomicU32::new(0),
        }
    }

    pub(crate) fn table(&self) -> *const *const () {
        self.functions
    }
}

pub(crate) type This = *const Object;

#[repr(transparent)]
pub(crate) struct Table<const N: usize>(pub [*const (); N]);
unsafe impl<const N: usize> Sync for Table<N> {}

pub(crate) extern "system" fn add_ref(this: This) -> u32 {
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

pub(crate) unsafe fn add_ref_alive(this: This) -> bool {
    unsafe { &*this }
        .refs
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| (n > 0).then(|| n + 1))
        .is_ok()
}

pub(crate) extern "system" fn release(this: This) -> u32 {
    let refs = &unsafe { &*this }.refs;
    let _ = refs.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
    refs.load(Ordering::Relaxed)
}

pub(crate) fn answer(kind: usize, iid: *const Iid, found: Option<This>, out: *mut This) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let hr = match found {
        Some(object) => {
            add_ref(object);
            unsafe { out.write(object) };
            return S_OK;
        }
        None => E_NOINTERFACE,
    };
    let iid = unsafe { iid.as_ref() }.map(guid_text).unwrap_or_default();
    tracing::warn!(object = KINDS[kind], %iid, "interface: not known, none is given");
    unsafe { out.write(std::ptr::null()) };
    hr
}

pub(crate) fn is(iid: *const Iid, known: &[Iid]) -> bool {
    unsafe { iid.as_ref() }.is_some_and(|i| known.contains(i))
}

pub(crate) fn hand_out<T>(
    kind: usize,
    object: Box<T>,
    iid: *const Iid,
    known: &[Iid],
    out: *mut This,
) -> HRESULT {
    if !is(iid, known) {
        return answer(kind, iid, None, out);
    }
    if out.is_null() {
        return S_FALSE;
    }
    answer(kind, iid, Some(Box::into_raw(object).cast()), out)
}

pub(crate) fn release_boxed<T>(this: This) -> u32 {
    release_boxed_held::<T, ()>(this, || ())
}

pub(crate) fn release_boxed_held<T, G>(this: This, hold: impl FnOnce() -> G) -> u32 {
    let refs = &unsafe { &*this }.refs;
    match refs.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)) {
        Ok(1) => {
            let held = hold();
            let addr = this as usize;
            if PRIVATE_LEN.load(Ordering::Acquire) != 0 {
                remove_private_data(addr);
            }
            if NAMED_LEN.load(Ordering::Acquire) != 0 {
                remove_title_name(addr);
            }
            drop(unsafe { Box::from_raw(this.cast_mut().cast::<T>()) });
            drop(held);
            0
        }
        Ok(n) => n - 1,
        Err(_) => 0,
    }
}

static PRIVATE: Mutex<BTreeMap<(usize, Iid), Vec<u8>>> = Mutex::new(BTreeMap::new());
static PRIVATE_LEN: AtomicUsize = AtomicUsize::new(0);

fn private_data() -> std::sync::MutexGuard<'static, BTreeMap<(usize, Iid), Vec<u8>>> {
    PRIVATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn remove_private_data_from(map: &mut BTreeMap<(usize, Iid), Vec<u8>>, addr: usize) -> usize {
    let mut removed = 0usize;
    let range = (addr, [0u8; 16])..=(addr, [u8::MAX; 16]);
    while let Some(key) = map.range(range.clone()).next().map(|(&k, _)| k) {
        map.remove(&key);
        removed += 1;
    }
    removed
}

fn remove_private_data(addr: usize) {
    let mut map = private_data();
    if remove_private_data_from(&mut map, addr) != 0 {
        PRIVATE_LEN.store(map.len(), Ordering::Release);
    }
}

extern "system" fn get_private_data(
    this: This,
    id: *const Iid,
    size: *mut u32,
    data: *mut u8,
) -> HRESULT {
    let (Some(id), Some(size)) = (unsafe { (id.as_ref(), size.as_mut()) }) else {
        return E_INVALIDARG;
    };
    if PRIVATE_LEN.load(Ordering::Acquire) == 0 {
        *size = 0;
        return NOT_FOUND;
    }
    let map = private_data();
    let Some(value) = map.get(&(this as usize, *id)) else {
        *size = 0;
        return NOT_FOUND;
    };
    let len = value.len() as u32;
    let room = std::mem::replace(size, len);
    if data.is_null() {
        return S_OK;
    }
    if room < len {
        return MORE_DATA;
    }
    unsafe { data.copy_from_nonoverlapping(value.as_ptr(), value.len()) };
    S_OK
}

extern "system" fn set_private_data(
    this: This,
    id: *const Iid,
    size: u32,
    data: *const u8,
) -> HRESULT {
    let Some(&id) = (unsafe { id.as_ref() }) else {
        return E_INVALIDARG;
    };
    let mut map = private_data();
    if data.is_null() {
        map.remove(&(this as usize, id));
    } else {
        let value = unsafe { std::slice::from_raw_parts(data, size as usize) };
        map.insert((this as usize, id), value.to_vec());
    }
    PRIVATE_LEN.store(map.len(), Ordering::Release);
    S_OK
}

pub(crate) const fn d3d12_object<const N: usize>(mut f: [*const (); N]) -> [*const (); N] {
    f[3] = get_private_data as *const ();
    f[4] = set_private_data as *const ();
    f[6] = set_name as *const ();
    f
}

static NAMED: std::sync::Mutex<Option<std::collections::HashMap<usize, String>>> = std::sync::Mutex::new(None);
static NAMED_LEN: AtomicUsize = AtomicUsize::new(0);

fn remove_title_name(addr: usize) -> Option<String> {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let map = named.as_mut()?;
    let removed = map.remove(&addr);
    if removed.is_some() {
        NAMED_LEN.store(map.len(), Ordering::Release);
    }
    removed
}

pub(crate) fn title_name(this: This) -> Option<String> {
    if NAMED_LEN.load(Ordering::Acquire) == 0 {
        return None;
    }
    remove_title_name(this as usize)
}

pub(crate) extern "system" fn set_name(this: This, name: *const u16) -> HRESULT {
    let names_on = crate::host::names_on();
    if !names_on && !tracing::enabled!(tracing::Level::TRACE) {
        return S_OK;
    }
    let name = if name.is_null() {
        String::new()
    } else {
        let len = (0..).take_while(|&i| unsafe { *name.add(i) } != 0).count();
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) })
    };
    tracing::trace!(object = ?this, %name, "object: named");
    if names_on && !name.is_empty() {
        static COUNTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !COUNTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::debug!(%name, "object names: the title names its objects, the first");
        }
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let map = named.get_or_insert_default();
        map.insert(this as usize, name);
        NAMED_LEN.store(map.len(), Ordering::Release);
    }
    S_OK
}

pub(crate) extern "system" fn parent_device(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let device = crate::device::device();
    answer(
        DEVICE,
        iid,
        crate::device::is_device(iid).then_some(device),
        out,
    )
}

pub(crate) const DEVICE: usize = 0;
pub(crate) const DXGI_DEVICE: usize = 1;
pub(crate) const ADAPTER: usize = 2;
pub(crate) const FACTORY: usize = 3;
pub(crate) const OUTPUT: usize = 4;
pub(crate) const HEAP: usize = 5;
pub(crate) const RESOURCE: usize = 6;
pub(crate) const FENCE: usize = 7;
pub(crate) const QUEUE: usize = 8;
pub(crate) const ALLOCATOR: usize = 9;
pub(crate) const LIST: usize = 10;
pub(crate) const DESCRIPTOR_HEAP: usize = 11;
pub(crate) const ROOT_SIGNATURE: usize = 12;
pub(crate) const QUERY_HEAP: usize = 13;
pub(crate) const COMMAND_SIGNATURE: usize = 14;
pub(crate) const PIPELINE: usize = 15;
const KINDS: [&str; 16] = [
    "device",
    "DXGI device",
    "adapter",
    "factory",
    "output",
    "heap",
    "resource",
    "fence",
    "command queue",
    "command allocator",
    "command list",
    "descriptor heap",
    "root signature",
    "query heap",
    "command signature",
    "pipeline state",
];

const MAX_SLOTS: usize = 160;

static REPORTED: [[AtomicBool; MAX_SLOTS]; KINDS.len()] =
    [const { [const { AtomicBool::new(false) }; MAX_SLOTS] }; KINDS.len()];

extern "system" fn missing<const KIND: usize, const SLOT: usize>() -> HRESULT {
    if !REPORTED[KIND][SLOT].swap(true, Ordering::Relaxed) {
        tracing::warn!(
            object = KINDS[KIND],
            slot = format_args!("{:#x}", SLOT * 8),
            caller = caller(),
            "method: not implemented"
        );
    }
    E_NOTIMPL
}

#[inline(never)]
fn caller() -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    };
    let mut frame = std::ptr::null_mut();
    if unsafe { RtlCaptureStackBackTrace(2, 1, &mut frame, std::ptr::null_mut()) } == 1 {
        let mut module = std::ptr::null_mut();
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                frame as *const u16,
                &mut module,
            )
        };
        if found != 0 {
            return format!("+{:#x}", frame as usize - module as usize);
        }
        return format!("{frame:?}");
    }
    String::new()
}

pub(crate) extern "system" fn ignore() -> HRESULT {
    S_OK
}

macro_rules! missing {
    ($kind:ident; $($slot:literal)*) => { [$(missing::<$kind, $slot> as *const ()),*] };
}

pub(crate) const fn missing_table<const KIND: usize, const N: usize>() -> [*const (); N] {
    let all = missing!(KIND;
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
        32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60
        61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89
        90 91 92 93 94 95 96 97 98 99 100 101 102 103 104 105 106 107 108 109 110 111 112 113
        114 115 116 117 118 119 120 121 122 123 124 125 126 127 128 129 130 131 132 133 134 135
        136 137 138 139 140 141 142 143 144 145 146 147 148 149 150 151 152 153 154 155 156 157
        158 159
    );
    assert!(N <= all.len());
    let mut table = [std::ptr::null(); N];
    let mut i = 0;
    while i < N {
        table[i] = all[i];
        i += 1;
    }
    table[1] = add_ref as *const ();
    table[2] = release as *const ();
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct Dummy {
        header: Object,
        value: u64,
    }

    static DUMMY_TABLE: Table<8> = Table([std::ptr::null(); 8]);

    #[test]
    fn remove_private_data_from_removes_only_target_object_entries() {
        let mut map = BTreeMap::new();
        let id_a = guid(1, 2, 3, [4; 8]);
        let id_b = guid(5, 6, 7, [8; 8]);
        let id_max = [u8::MAX; 16];
        let id_zero = [0u8; 16];

        map.insert((0x1000, id_a), vec![1]);
        map.insert((0x2000, id_zero), vec![2]);
        map.insert((0x2000, id_a), vec![3]);
        map.insert((0x2000, id_b), vec![4]);
        map.insert((0x2000, id_max), vec![5]);
        map.insert((0x3000, id_a), vec![6]);

        assert_eq!(remove_private_data_from(&mut map, 0x2000), 4);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&(0x1000, id_a)).map(Vec::as_slice), Some(&[1][..]));
        assert_eq!(map.get(&(0x3000, id_a)).map(Vec::as_slice), Some(&[6][..]));
        assert_eq!(remove_private_data_from(&mut map, 0x2000), 0);
    }

    #[test]
    fn release_boxed_cleans_up_private_data_and_stale_title_name() {
        let obj = Box::into_raw(Box::new(Dummy {
            header: Object::new(&DUMMY_TABLE),
            value: 0xDEAD_BEEF,
        }));
        let this = obj.cast::<Object>() as This;
        assert_eq!(add_ref(this), 1);

        let id1 = guid(0x11, 0x22, 0x33, [0x44; 8]);
        let id2 = guid(0x55, 0x66, 0x77, [0x88; 8]);
        let payload = [1u8, 2, 3, 4];
        assert_eq!(set_private_data(this, &id1, payload.len() as u32, payload.as_ptr()), S_OK);
        assert_eq!(set_private_data(this, &id2, payload.len() as u32, payload.as_ptr()), S_OK);

        {
            let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
            let map = named.get_or_insert_default();
            map.insert(this as usize, String::from("transient_obj"));
            NAMED_LEN.store(map.len(), Ordering::Release);
        }

        let mut len = 4u32;
        let mut out = [0u8; 4];
        assert_eq!(get_private_data(this, &id1, &mut len, out.as_mut_ptr()), S_OK);
        assert_eq!(out, payload);

        assert_eq!(release_boxed::<Dummy>(this), 0);
        assert_eq!(title_name(this), None);

        let mut check_len = 4u32;
        assert_eq!(get_private_data(this, &id1, &mut check_len, out.as_mut_ptr()), NOT_FOUND);
        assert_eq!(check_len, 0);
        assert_eq!(get_private_data(this, &id2, &mut check_len, out.as_mut_ptr()), NOT_FOUND);
    }

    #[test]
    #[ignore]
    fn bench_release_private_data_and_set_name() {
        use std::hint::black_box;
        use std::time::Instant;

        const ENTRIES: usize = 4_096;
        const RELEASES: usize = 20_000;
        let id = guid(0xAA, 0xBB, 0xCC, [0xDD; 8]);
        let mut map_old = BTreeMap::new();
        let mut map_new = BTreeMap::new();
        for i in 0..ENTRIES {
            let addr = 0x1000_0000 + i * 0x100;
            map_old.insert((addr, id), vec![1u8; 8]);
            map_new.insert((addr, id), vec![1u8; 8]);
        }

        let t0 = Instant::now();
        for i in 0..RELEASES {
            let miss_addr = 0x8000_0000 + i * 0x100;
            map_old.retain(|&(object, _), _| object != miss_addr);
        }
        let retain_ms = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(map_old.len());

        let t0 = Instant::now();
        for i in 0..RELEASES {
            let miss_addr = 0x8000_0000 + i * 0x100;
            black_box(remove_private_data_from(&mut map_new, miss_addr));
        }
        let range_ms = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(map_new.len());

        let utf16: Vec<u16> = "StreamingTexture_WorldChunk_0042_Mip0\0".encode_utf16().collect();
        const SET_ITERS: usize = 500_000;

        let t0 = Instant::now();
        let mut sum = 0usize;
        for _ in 0..SET_ITERS {
            let p = utf16.as_ptr();
            let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
            let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) });
            sum = sum.wrapping_add(s.len());
        }
        let alloc_ms = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(sum);

        let t0 = Instant::now();
        let mut hr_sum = 0i32;
        for _ in 0..SET_ITERS {
            hr_sum = hr_sum.wrapping_add(set_name(std::ptr::null(), utf16.as_ptr()));
        }
        let fast_ms = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(hr_sum);

        eprintln!(
            "PRIVATE cleanup ({RELEASES} releases, {ENTRIES} entries): retain {retain_ms:.2} ms -> range {range_ms:.2} ms ({:.1}x)",
            retain_ms / range_ms.max(0.001)
        );
        eprintln!(
            "set_name ({SET_ITERS} calls, names_on=false): UTF-16+String {alloc_ms:.2} ms -> fast-path {fast_ms:.2} ms ({:.1}x)",
            alloc_ms / fast_ms.max(0.001)
        );
    }
}
