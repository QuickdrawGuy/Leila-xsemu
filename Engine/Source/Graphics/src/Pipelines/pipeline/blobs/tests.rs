use std::cell::RefCell;
use std::fs;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("leila-pso-test-{}-{nonce}-{seq}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_running_note_names_the_pipeline_and_its_shaders_without_waiting() {
    let calls = [(7, "make", "shader 0xabc".to_owned(), 500_000)];
    assert_eq!(
        super::describe_calls(&calls, 1_000_000),
        "pipelines: make of shader 0xabc running for 500.0 ms on thread 7"
    );
    assert_eq!(super::describe_calls(&[], 0), "pipelines: no creation running");
    let held = super::CALLS.lock().unwrap_or_else(|e| e.into_inner());
    assert!(super::running_note().contains("try again"), "the abort handler does not wait for the lock");
    drop(held);
}

#[test]
fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let start = std::sync::Barrier::new(THREADS);
        let paths: Vec<PathBuf> = std::thread::scope(|s| {
            let made: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        let scratch = Scratch::new();
                        let path = scratch.0.clone();
                        std::mem::forget(scratch);
                        path
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        for path in &unique {
            let _ = fs::remove_dir_all(path);
        }
        assert_eq!(unique.len(), paths.len(), "two scratch folders got one name");
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, own: &[u8], warmup: bool) -> bool {
        let (result, skipped) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == own => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(own))
                },
                |pso| Ok(pso.clone()),
            )
        });
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), own);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

const CAP: u64 = RETAINED_MB_DEFAULT << 20;

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new(root, Scope::NativeWindows(Some(identity)), CAP)
}

fn entry(store: &Store) -> PathBuf {
    path_of(store.entries.as_deref().unwrap(), PSO)
}

const HANG_GUARD: Duration = Duration::from_secs(120);

fn await_persistence(store: &Store, blob: &[u8]) {
    let path = entry(store);
    let began = Instant::now();
    while !store.pending.lock().unwrap().is_empty() {
        assert!(
            began.elapsed() < HANG_GUARD,
            "the writer still had {path:?} after {HANG_GUARD:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let bytes = [header(blob).as_slice(), blob].concat();
    assert!(
        fs::read(&path).is_ok_and(|actual| actual == bytes),
        "entry did not reach disk: {path:?}"
    );
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

#[test]
fn a_promoted_pipeline_passed_over_is_not_compiled_from_the_original_translations() {
    use super::super::host::promoted_or_lists;
    const LISTS: &str = "fedcba9876543210fedcba9876543210";

    let scratch = Scratch::new();
    let first = disk(&scratch.0, A);
    keep(&first, PSO, Arc::from(BLOB_A), false);
    await_persistence(&first, BLOB_A);
    drop(first);
    let store = disk(&scratch.0, A);
    let made = RefCell::new(Vec::new());
    let form = |lists: bool, refused: bool| {
        let name = if lists { LISTS } else { PSO };
        pipeline_in(
            Some(&store),
            name,
            "mesh triangles",
            |_| {
                if refused && !lists {
                    return Err(E_INVALIDARG.into());
                }
                made.borrow_mut().push(name);
                Ok(name)
            },
            |_| Ok(Arc::from(BLOB_B)),
        )
        .ok()
    };
    let start = |warming: bool, refused: bool| {
        let _ = take_last_name();
        let done = unless_on_disk(warming, || {
            promoted_or_lists(
                |lists, promoted| {
                    *promoted = !lists;
                    form(lists, refused)
                },
                passed_over,
            )
        });
        (done, take_last_name(), made.take())
    };

    assert_eq!(start(true, false), ((None, true), Some(PSO.to_owned()), vec![]));
    assert!(!store.on_disk(LISTS));
    assert_eq!(start(false, false), ((Some(PSO), false), Some(PSO.to_owned()), vec![PSO]));
    assert_eq!(start(false, true), ((Some(LISTS), false), Some(LISTS.to_owned()), vec![LISTS]));

    let warm = unless_on_disk(true, || {
        promoted_or_lists(
            |lists, promoted| {
                *promoted = !lists;
                if lists { form(true, false) } else { None }
            },
            passed_over,
        )
    });
    assert_eq!(warm, (None, true));
    assert_eq!(take_last_name().as_deref(), Some(LISTS));
}

fn a_b_a(identity_b: WindowsIdentity) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let a = disk(&scratch.0, A);
    assert!(
        !driver.request(&a, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let b = disk(&scratch.0, identity_b);
    assert!(
        !b.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&b, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&b, BLOB_B);
    drop(b);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    for (store, blob) in [(&a, BLOB_A), (&b, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    let a = disk(&scratch.0, A);
    let path = entry(&a);
    let mut broken = fs::read(&path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&path, broken).unwrap();
    assert!(
        a.on_disk(PSO),
        "prewarm stat still sees a file of the expected size"
    );
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    let incompatible = b"intact blob the test driver will reject";
    write(a.entries.as_deref().unwrap(), PSO, incompatible, true);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    driver.request(&a, BLOB_A, false);
    driver.request(&b, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write(&legacy, PSO, BLOB_A, false);
        let store = Store::new(&scratch.0, Scope::Wine { pix, vkd3d }, CAP);
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

fn retained_names(retained: &Retained) -> Vec<&str> {
    retained.order.iter().map(|(name, _)| name.as_str()).collect()
}

fn assert_ledger(map: &HashMap<String, Arc<[u8]>>, retained: &Retained) {
    let mut names = retained_names(retained);
    names.sort_unstable();
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(names, keys);
    let ledger: u64 = retained.order.iter().map(|(_, len)| *len as u64).sum();
    let held: u64 = map.values().map(|blob| blob.len() as u64).sum();
    assert_eq!(retained.bytes, ledger);
    assert_eq!(retained.bytes, held);
}

fn blob(len: usize) -> Arc<[u8]> {
    vec![0xAB; len].into()
}

#[test]
fn retained_blobs_evict_oldest_first_within_the_cap() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "b"]);
    assert_eq!(retained.bytes, 8);
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["b", "c"]);
    assert!(!map.contains_key("a"));
    assert_ledger(&map, &retained);
    retain(&mut map, &mut retained, "d", blob(2), 10);
    assert_eq!(retained_names(&retained), ["b", "c", "d"]);
    assert_eq!(retained.bytes, 10);
    retain(&mut map, &mut retained, "e", blob(7), 10);
    assert_eq!(retained_names(&retained), ["d", "e"]);
    assert_eq!(retained.bytes, 9);
    assert_ledger(&map, &retained);
}

#[test]
fn a_retained_blob_replaced_is_counted_once_and_as_the_newest() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    let replacement = blob(3);
    retain(&mut map, &mut retained, "a", replacement.clone(), 10);
    assert_eq!(retained_names(&retained), ["b", "a"]);
    assert_eq!(retained.bytes, 7);
    assert!(Arc::ptr_eq(&map["a"], &replacement));
    assert_ledger(&map, &retained);
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_ledger(&map, &retained);
    for len in [1, 5, 2, 6] {
        retain(&mut map, &mut retained, "c", blob(len), 10);
        assert_ledger(&map, &retained);
    }
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_eq!(retained.bytes, 9);
}

#[test]
fn a_blob_over_the_cap_is_not_retained_and_drops_the_one_it_replaces() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "big", blob(11), 10);
    assert_eq!(retained_names(&retained), ["a"]);
    assert!(!map.contains_key("big"));
    retain(&mut map, &mut retained, "a", blob(11), 10);
    assert!(map.is_empty());
    assert_eq!(retained.bytes, 0);
    assert_ledger(&map, &retained);
}

#[test]
fn a_cap_of_zero_retains_nothing() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 0);
    retain(&mut map, &mut retained, "empty", blob(0), 0);
    assert!(map.is_empty());
    assert!(retained.order.is_empty());
    assert_eq!(retained.bytes, 0);
}

#[test]
fn a_process_store_keeps_to_the_cap_it_is_given() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let none = Store::new(&scratch.0, Scope::NativeWindows(None), 0);
    assert!(none.entries.is_none());
    for _ in 0..2 {
        assert!(!driver.request(&none, BLOB_A, true), "nothing retained to pass over for");
        driver.assert_calls(&[Call::Compiled]);
        assert!(!none.on_disk(PSO));
    }
    assert!(none.pending.lock().unwrap().is_empty());

    let room = Store::new(&scratch.0, Scope::NativeWindows(None), BLOB_A.len() as u64);
    assert!(!driver.request(&room, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(room.on_disk(PSO));
    assert!(driver.request(&room, BLOB_A, true), "retained: passed over");
    assert!(!driver.request(&room, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn retained_cap_reads_megabytes_with_a_default() {
    assert_eq!(retained_cap(None), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some("not a number")), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some(" 16 ")), 16 << 20);
    assert_eq!(retained_cap(Some("0")), 0);
    assert_eq!(retained_cap(Some(&u64::MAX.to_string())), u64::MAX);
}

#[test]
fn temporary_names_never_repeat_and_stay_beside_the_entry() {
    let path = path_of(Path::new("cache"), PSO);
    let (a, b) = (temp_beside(&path), temp_beside(&path));
    assert_ne!(a, b);
    for tmp in [a, b] {
        assert_eq!(tmp.parent(), path.parent());
        assert!(tmp.extension().is_some_and(|e| e == "tmp"));
        assert_ne!(tmp, path);
    }
}

#[test]
fn writes_into_one_shard_from_many_threads_leave_whole_files_and_no_temporaries() {
    let scratch = Scratch::new();
    let names: Vec<String> = (0..160u32).map(|i| format!("ab{i:030x}")).collect();
    std::thread::scope(|scope| {
        for chunk in names.chunks(40) {
            let dir = &scratch.0;
            scope.spawn(move || {
                for name in chunk {
                    write(dir, name, name.as_bytes(), false);
                }
            });
        }
    });
    for name in &names {
        let expected = [header(name.as_bytes()).as_slice(), name.as_bytes()].concat();
        assert_eq!(fs::read(path_of(&scratch.0, name)).unwrap(), expected);
    }
    let shard: Vec<_> = fs::read_dir(scratch.0.join("ab")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(shard.len(), names.len(), "stray files in the shard: {shard:?}");
}

#[test]
fn writer_count_takes_one_to_eight_and_else_the_default() {
    assert_eq!(writer_count(None), DEFAULT_WRITERS);
    assert_eq!(writer_count(Some("x")), DEFAULT_WRITERS);
    assert_eq!(writer_count(Some(" 2 ")), 2);
    assert_eq!(writer_count(Some("0")), 1);
    assert_eq!(writer_count(Some("99")), 8);
}

#[test]
fn many_entries_kept_at_once_all_reach_disk_whole_and_leave_the_queue() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let names: Vec<String> = (0..300u32).map(|i| format!("{:02x}{i:030x}", i % 7)).collect();
    for name in &names {
        keep(&store, name, Arc::from(name.as_bytes()), false);
    }
    let dir = store.entries.clone().unwrap();
    let began = Instant::now();
    loop {
        let missing = names
            .iter()
            .filter(|n| fs::read(path_of(&dir, n)).ok().as_deref() != Some(&[header(n.as_bytes()).as_slice(), n.as_bytes()].concat()))
            .count();
        let queued = store.pending.lock().unwrap().len();
        if missing == 0 && queued == 0 {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(10), "{missing} not written, {queued} still queued");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_blob_that_would_pass_the_cap_is_neither_kept_nor_written() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    assert!(fits(0, 1 << 40, 100) && fits(50, 50, 100) && !fits(51, 50, 100) && fits(u64::MAX, 1, 0));
    store.held.store(100, Relaxed);
    let before = COUNTS.not_kept.load(Relaxed);
    keep_capped(&store, PSO, Arc::from(BLOB_A), false, 110);
    assert!(COUNTS.not_kept.load(Relaxed) > before);
    assert!(store.pending.lock().unwrap().is_empty());
    assert!(!store.on_disk(PSO));
    store.pending.lock().unwrap().insert(PSO.to_owned(), Arc::from(BLOB_B));
    keep_capped(&store, PSO, Arc::from(BLOB_A), true, 110);
    assert!(store.pending.lock().unwrap().is_empty());
    assert_eq!(store.held.load(Relaxed), 100);
    keep_capped(&store, PSO, Arc::from(BLOB_A), false, 1000);
    await_persistence(&store, BLOB_A);
    let began = Instant::now();
    while store.held.load(Relaxed) != 100 || !store.pending.lock().unwrap().is_empty() {
        assert!(began.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    let memory = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    memory.held.store(u64::MAX / 2, Relaxed);
    keep_capped(&memory, PSO, Arc::from(BLOB_A), false, 1);
    assert!(memory.on_disk(PSO));
}

#[test]
fn the_end_waits_while_writes_go_on_and_stops_when_they_do_not() {
    use std::cell::Cell;
    let poll = Duration::from_millis(1);
    assert_eq!(wait_for_writes(Duration::from_secs(5), Duration::from_secs(5), poll, || 0, || 0), 0);
    let (left, ticks) = (Cell::new(40u64), Cell::new(0u64));
    let began = Instant::now();
    let rest = wait_for_writes(
        Duration::from_secs(10),
        Duration::from_millis(30),
        Duration::from_millis(2),
        || left.get(),
        || {
            ticks.set(ticks.get() + 1);
            if ticks.get() % 2 == 0 {
                left.set(left.get().saturating_sub(1));
            }
            left.get()
        },
    );
    assert_eq!(rest, 0);
    assert!(began.elapsed() > Duration::from_millis(30));
    let began = Instant::now();
    assert_eq!(wait_for_writes(Duration::from_secs(10), Duration::from_millis(50), poll, || 7, || 3), 7);
    assert!(began.elapsed() >= Duration::from_millis(50) && began.elapsed() < Duration::from_secs(5));
    let moving = Cell::new(0u64);
    let began = Instant::now();
    let rest = wait_for_writes(Duration::from_millis(80), Duration::from_secs(5), poll, || 9, || {
        moving.set(moving.get() + 1);
        moving.get()
    });
    assert_eq!(rest, 9);
    assert!(began.elapsed() >= Duration::from_millis(80) && began.elapsed() < Duration::from_secs(5));
}

#[test]
fn blob_views_skip_only_the_header_of_whole_entries() {
    let whole: Vec<u8> = [header(BLOB_A).as_slice(), BLOB_A].concat();
    assert!(whole_entry(&whole));
    assert!(!whole_entry(BLOB_A));
    assert!(!whole_entry(&whole[..HEADER]));
    assert_eq!(Blob::Disk(whole.clone()).bytes(), BLOB_A);
    assert_eq!(
        Blob::Packed(crate::pipeline::readpack::Served::Owned(Arc::from(whole.as_slice()))).bytes(),
        BLOB_A
    );
    assert_eq!(Blob::Blob(Arc::from(BLOB_A)).bytes(), BLOB_A);
    let mut bad = whole.clone();
    let end = bad.len() - 1;
    bad[end] ^= 1;
    assert!(!whole_entry(&bad));
}

#[test]
fn a_read_entry_passes_the_blob_without_its_header_copy() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let dir = store.entries.as_deref().unwrap();
    write(dir, PSO, BLOB_A, false);
    match read_entry(&store, PSO) {
        Found::Blob(blob) => assert_eq!(blob.bytes(), BLOB_A),
        Found::Absent => panic!("entry absent"),
        Found::Damaged => panic!("entry damaged"),
    }
    assert!(matches!(
        read_entry(&store, "ffffffffffffffffffffffffffffffff"),
        Found::Absent
    ));
    let path = path_of(dir, PSO);
    let mut broken = fs::read(&path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&path, broken).unwrap();
    assert!(matches!(read_entry(&store, PSO), Found::Damaged));
}

#[test]
fn end_wait_is_in_milliseconds_with_the_longer_default() {
    assert_eq!(end_wait(None), Duration::from_secs(15));
    assert_eq!(end_wait(Some("2000")), Duration::from_secs(2));
    assert_eq!(end_wait(Some("soon")), Duration::from_secs(15));
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

#[test]
fn raw_blob_bytes_handles_null_empty_oversize_and_valid_slices() {
    let payload = b"vkd3d-cached-pso";
    unsafe {
        assert!(raw_blob_bytes(std::ptr::null(), 0).is_empty());
        assert!(raw_blob_bytes(std::ptr::null(), 64).is_empty());
        assert!(raw_blob_bytes(payload.as_ptr(), 0).is_empty());
        assert!(raw_blob_bytes(payload.as_ptr(), usize::MAX).is_empty());
        assert!(raw_blob_bytes(payload.as_ptr(), isize::MAX as usize + 1).is_empty());
        assert_eq!(raw_blob_bytes(payload.as_ptr(), payload.len()), payload);
    }
}

#[test]
fn the_blob_queue_guard_tightens_the_queue_to_commit_headroom() {
    let gib = 1u64 << 30;
    let mib = 1u64 << 20;
    assert_eq!(queue_cap(None), QUEUE_CAP);
    assert_eq!(queue_cap(Some((64 * gib, 64 * gib))), QUEUE_CAP);
    assert_eq!(queue_cap(Some((gib, 64 * gib))), gib / 8);
    assert_eq!(queue_cap(Some((0, 0))), QUEUE_FLOOR);
    assert_eq!(queue_cap(Some((10 * gib, 2 * gib))), 256 * mib);
    assert_eq!(queue_cap(Some((2 * gib, 10 * gib))), 256 * mib);
    let mut last = 0;
    for headroom in (0..=8 * gib).step_by(64 * mib as usize) {
        let cap = queue_cap(Some((headroom, 64 * gib)));
        assert!(cap >= last && (QUEUE_FLOOR..=QUEUE_CAP).contains(&cap));
        last = cap;
    }
    let configured = 2048 * mib;
    assert_eq!(effective_pending_cap(configured, false, Some((gib, gib))), configured);
    assert_eq!(effective_pending_cap(configured, true, Some((gib, gib))), gib / 8);
    assert_eq!(effective_pending_cap(configured, true, None), QUEUE_CAP);
    assert_eq!(effective_pending_cap(64 * mib, true, Some((gib, gib))), 64 * mib);
    assert_eq!(effective_pending_cap(0, true, Some((gib, gib))), 0);
}

#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    in_play(|| driver.request(&store, BLOB_A, false));
    in_play(|| driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));
}

#[test]
fn scan_on_disk_ignores_malformed_buckets_and_short_files() {
    let scratch = Scratch::new();
    let root = &scratch.0;
    let rest = "0123456789abcdef0123456789abcd";
    let make = |bucket: &str, file: &str, len: usize| {
        let dir = root.join(bucket);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(file), vec![0u8; len]).unwrap();
    };
    make("00", rest, HEADER + 1);
    make("ff", "fedcba9876543210fedcba98765432", HEADER + 5);
    make("0", rest, HEADER + 1);
    make("zz", rest, HEADER + 1);
    make("AB", rest, HEADER + 1);
    make("01", rest, HEADER);
    make("02", "not-a-blob", HEADER + 1);
    let known = scan_on_disk(root);
    assert!(known.contains(&format!("00{rest}")), "{known:?}");
    assert!(known.contains("fffedcba9876543210fedcba98765432"), "{known:?}");
    assert_eq!(known.len(), 2, "{known:?}");
}

#[test]
fn blob_index_sees_existing_entries_and_own_writes_within_its_scope() {
    let scratch = Scratch::new();
    let store = Store::new_indexed(&scratch.0, Scope::NativeWindows(Some(A)), CAP, true);
    assert!(!store.on_disk(PSO));
    keep_capped(&store, PSO, Arc::from(BLOB_A), true, CAP);
    await_persistence(&store, BLOB_A);
    assert!(store.known.as_ref().unwrap().lock().unwrap().contains(PSO));

    let next = Store::new_indexed(&scratch.0, Scope::NativeWindows(Some(A)), CAP, true);
    assert!(next.on_disk(PSO), "the scan lists the entry written in the earlier run");
    let other_id = WindowsIdentity { adapter: [0xB2; 32], driver: 10, pix: false };
    let other = Store::new_indexed(&scratch.0, Scope::NativeWindows(Some(other_id)), CAP, true);
    assert!(!other.on_disk(PSO), "another adapter's folder does not list it");
}
