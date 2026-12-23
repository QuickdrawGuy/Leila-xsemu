use super::{HRESULT, MEMORY_SOURCE, Request, ZLIB};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MAX_ENTRIES: usize = 4096;
const MAX_RECORD_BYTES: usize = 4 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File { generation: u64, offset: u64, bytes: u32 },
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: HashMap<Key, (Arc<Vec<u8>>, bool)>,
}

impl Shard {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    fn insert(&mut self, key: Key, value: Arc<Vec<u8>>, budget: usize) {
        let cost = value.capacity();
        if cost > budget || self.data.contains_key(&key) {
            return;
        }
        while self.used + cost > budget || self.order.len() >= MAX_ENTRIES {
            let Some(old) = self.order.pop_front() else {
                return;
            };
            if let Some((_, referenced)) = self.data.get_mut(&old)
                && std::mem::take(referenced)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some((old, _)) = self.data.remove(&old) {
                self.used -= old.capacity();
            }
        }
        self.order.push_back(key);
        self.used += cost;
        self.data.insert(key, (value, false));
    }
}

fn budget_mb(ram: Option<u64>) -> usize {
    match ram {
        Some(48..) => 768,
        Some(24..) => 512,
        Some(15..) => 192,
        Some(6..) => 64,
        _ => 0,
    }
}

fn budget() -> usize {
    #[cfg(test)]
    if let Some(limit) = tests::LIMIT.get() {
        return limit;
    }
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        if !leila_core::switch::on("LEILA_INFLATE_CACHE") {
            return 0;
        }
        let mb = std::env::var("LEILA_INFLATE_CACHE_MB")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(super::total_ram_gib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set (LEILA_INFLATE_CACHE)");
        mb * MIB / SHARDS
    })
}

fn shard(key: &Key) -> &'static Mutex<Shard> {
    static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    let seed = match key.source {
        Source::File { generation, offset, .. } => offset ^ generation.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().expect("eight bytes")),
    };
    &shards[(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60) as usize]
}

fn count(hit: bool, size: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| std::env::var("LEILA_INFLATE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests % 1024 == 0 {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            reused_mb = BYTES.load(Relaxed) >> 20,
            "dstorage: zlib reuse (LEILA_INFLATE_CACHE)"
        );
    }
}

pub(super) enum Entry {
    Decoded(Arc<Vec<u8>>),
    Replay(Cow<'static, [u8]>),
}

impl Entry {
    pub(super) fn fill(self, request: &Request, out: &mut [u8]) -> Result<usize, HRESULT> {
        match self {
            Self::Decoded(bytes) => {
                out[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            Self::Replay(source) => super::unpack(request, 0, None, &source, out),
        }
    }
}

pub(super) fn serve(request: &Request) -> Option<Result<Entry, HRESULT>> {
    serve_with_limit(request, budget())
}

fn serve_with_limit(request: &Request, limit: usize) -> Option<Result<Entry, HRESULT>> {
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return None;
    }
    let size = request.destination_size;
    if !(4096..=MAX_RECORD_BYTES).contains(&(size as usize))
        || size as usize > limit
        || request.source_size == 0
        || request.source.is_null()
    {
        return None;
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let source = if memory {
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize) };
        Source::Memory(*blake3::hash(bytes).as_bytes())
    } else {
        let file = unsafe { &*request.source.cast::<super::Instance<super::File>>() };
        Source::File { generation: file.state.generation, offset: request.offset, bytes: request.source_size }
    };
    let key = Key { source, size };
    let bucket = shard(&key);
    let hit = bucket.lock().unwrap_or_else(|e| e.into_inner()).get(&key);
    count(hit.is_some(), size as usize, memory);
    if let Some(data) = hit {
        return Some(Ok(Entry::Decoded(data)));
    }
    Some((|| {
        let compressed = super::unpacked_source(request, 0)?;
        let mut data = vec![0; size as usize];
        if super::inflate(&compressed, &mut data) != Ok(data.len()) {
            return Ok(Entry::Replay(Cow::Owned(compressed.to_vec())));
        }
        let decoded = Arc::new(data);
        bucket.lock().unwrap_or_else(|e| e.into_inner()).insert(key, decoded.clone(), limit);
        Ok(Entry::Decoded(decoded))
    })())
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{Destination, FILE_VTABLE, File, INVALID_DATA, Instance, Object, execute, store};
    use super::*;
    use std::cell::Cell;

    thread_local! {
        pub(in super::super) static NOTIFIED: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
        pub(super) static LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    fn compressed(len: usize) -> Vec<u8> {
        let mut output = vec![0; zlib_rs::compress_bound(len)];
        let (stream, code) = zlib_rs::compress_slice(&mut output, &vec![0x33; len], Default::default());
        assert_eq!(code, zlib_rs::ReturnCode::Ok);
        stream.to_vec()
    }

    fn compare(request: Request, key: Key, expected: Result<(), HRESULT>, cacheable: bool) -> Vec<u8> {
        let mut baseline = Vec::new();
        let size = request.destination_size as usize;
        for limit in [0, MIB, MIB] {
            let mut out = vec![0xa5; size];
            let request = Request { destination: out.as_mut_ptr().cast(), ..request };
            NOTIFIED.set(None);
            LIMIT.set(Some(limit));
            let result = execute(&request, Some(&Destination::Title)).map(drop);
            LIMIT.set(None);
            assert_eq!(result, expected, "{key:?} limit={limit}");
            assert_eq!(NOTIFIED.take(), Some((request.destination as usize, size)));
            if limit == 0 {
                baseline = out;
            } else {
                assert!(out == baseline, "cached output differed from direct output");
                assert_eq!(shard(&key).lock().unwrap().data.contains_key(&key), cacheable);
            }
        }
        baseline
    }

    fn memory_request(source: &[u8], size: usize) -> (Request, Key) {
        let request = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: source.as_ptr().cast(),
            offset: 0,
            source_size: source.len() as u32,
            destination_size: size as u32,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let key = Key { source: Source::Memory(*blake3::hash(source).as_bytes()), size: size as u32 };
        (request, key)
    }

    fn archive(source: &[u8], missing: usize, size: usize, expected: Result<(), HRESULT>) -> Vec<u8> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Relaxed);
        let path = std::env::temp_dir().join(format!("leila-zlib-{}-{id}.rpf", std::process::id()));
        std::fs::write(&path, source).unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        let id = store::FileId::of(path.to_str().unwrap(), &handle);
        let file = Instance {
            base: Object::new("dstorage file", &FILE_VTABLE),
            refs: std::sync::atomic::AtomicU32::new(1),
            state: File::new(handle, None, id),
        };
        let (mut request, mut key) = memory_request(source, size);
        request.source = std::ptr::from_ref(&file).cast();
        request.options = ZLIB;
        request.source_size -= missing as u32;
        key.source = Source::File { generation: file.state.generation, offset: 0, bytes: request.source_size };
        let full = super::super::inflate(source, &mut vec![0; size]) == Ok(size);
        let out = compare(request, key, expected, expected.is_ok() && missing == 0 && full);
        drop(file);
        std::fs::remove_file(path).unwrap();
        out
    }

    #[test]
    fn damaged_streams_preserve_partial_writes_error_and_untouched_tail() {
        for (size, payload) in [(65536, 65536), (393216, 393216), (393216, 393216 - 4096)] {
            let mut source = compressed(payload);
            *source.last_mut().unwrap() ^= 1;
            let out = archive(&source, 0, size, Err(INVALID_DATA));
            assert!(out[..payload].iter().all(|&b| b == 0x33));
            assert!(out[payload..].iter().rev().take(64).all(|&b| b == 0xa5));
            let (request, key) = memory_request(&source, size);
            let out = compare(request, key, Err(INVALID_DATA), false);
            assert!(out[..payload].iter().all(|&b| b == 0x33));
        }
        let (request, key) = memory_request(b"not a zlib stream", 65536);
        assert!(compare(request, key, Err(INVALID_DATA), false).iter().all(|&b| b == 0xa5));
    }

    #[test]
    fn complete_short_and_truncated_records_use_the_same_destination_contract() {
        let full = compressed(65536);
        let out = archive(&full, 0, 65536, Ok(()));
        assert!(out.iter().all(|&b| b == 0x33));
        archive(&full, 1, 65536, Err(INVALID_DATA));
        let (request, key) = memory_request(&full[..full.len() - 1], 65536);
        compare(request, key, Err(INVALID_DATA), false);
        let (request, key) = memory_request(&full, 4 * MIB + 1);
        let out = compare(request, key, Ok(()), false);
        assert_eq!(out[65536], 0xa5);
        let short = compressed(61440);
        let out = archive(&short, 0, 65536, Ok(()));
        assert!(out[..61440].iter().all(|&b| b == 0x33));
    }

    #[test]
    fn short_final_match_replays_the_entire_destination_on_every_request() {
        let short = compressed(61443);
        let (request, key) = memory_request(&short, 65536);
        assert!(matches!(serve_with_limit(&request, MIB), Some(Ok(Entry::Replay(_)))));
        let out = compare(request, key, Ok(()), false);
        assert_eq!(out, archive(&short, 0, 65536, Ok(())));
        assert!(out[..61443].iter().all(|&b| b == 0x33));
    }

    fn key(i: u64) -> Key {
        Key { source: Source::File { generation: i, offset: 0, bytes: 4 }, size: 8 }
    }

    #[test]
    fn clock_keeps_hot_entries_and_active_copies_survive_eviction() {
        let mut cache = Shard::default();
        for i in 0..2 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16);
        }
        let hold = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16);
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        for i in 3..9 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16);
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }

    #[test]
    fn concurrent_misses_cannot_double_charge_or_override_a_value() {
        let mut cache = Shard::default();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8);
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8);
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(budget_mb(Some(8)), 64);
        assert_eq!(budget_mb(Some(11)), 64);
        assert_eq!(budget_mb(Some(15)), 192);
        assert_eq!(budget_mb(Some(2)), 0);
        assert_eq!(budget_mb(None), 0);
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
        let mut src: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0, 160, 115, 3, 255, 173, 16,
            61,
        ];
        let mut req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: src.as_ptr().cast(),
            offset: 0,
            source_size: src.len() as u32,
            destination_size: 4096,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&req, 0).is_none());
        let decoded = |r: &Request| match serve_with_limit(r, MIB).unwrap().unwrap() {
            Entry::Decoded(bytes) => bytes,
            Entry::Replay(_) => panic!("valid stream unexpectedly failed"),
        };
        let first = decoded(&req);
        let again = decoded(&req);
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.as_slice(), &[0x41; 4096]);
        src.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 110, 239, 31, 202, 30, 14, 40, 0, 0, 0, 160, 115, 3, 15, 60, 32, 61,
        ]);
        req.source = src.as_ptr().cast();
        let changed = decoded(&req);
        assert_eq!(changed.as_slice(), &[0x42; 4096]);
        req.options |= super::super::BCPACK;
        assert!(serve_with_limit(&req, MIB).is_none());
    }

    #[test]
    fn source_ranges_and_output_limits_distinguish_entries() {
        let original = key(1);
        let mut other = original;
        if let Source::File { ref mut offset, .. } = other.source {
            *offset = 65536;
        }
        assert_ne!(original, other);
        if let Source::File { ref mut offset, ref mut bytes, .. } = other.source {
            *offset = 0;
            *bytes += 1;
        }
        assert_ne!(original, other);
        assert_ne!(original, key(2));
    }

    #[test]
    fn the_working_set_is_off_unless_asked_for() {
        if std::env::var_os("LEILA_INFLATE_CACHE").is_none() {
            assert_eq!(budget(), 0);
        }
    }
}
