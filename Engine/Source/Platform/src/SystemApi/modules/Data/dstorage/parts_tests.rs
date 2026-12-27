use super::super::{FILE_VTABLE, File, Instance, Object, store};
use super::*;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

fn mixed(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    let mut out = Vec::with_capacity(len + 64);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
        if out.len() > 4096 && x % 3 != 0 {
            let from = out.len() - 8 - (x % 4000) as usize;
            let n = (x >> 32) as usize % 40;
            for i in 0..n {
                out.push(out[from + i % 8]);
            }
        }
    }
    out.truncate(len);
    out
}

fn packed(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![0; zlib_rs::compress_bound(bytes.len())];
    let (stream, code) = zlib_rs::compress_slice(&mut out, bytes, Default::default());
    assert_eq!(code, zlib_rs::ReturnCode::Ok);
    stream.to_vec()
}

struct Archive {
    file: Box<Instance<File>>,
    path: std::path::PathBuf,
}

impl Archive {
    fn new(bytes: &[u8]) -> Archive {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("leila-parts-{}-{}.rpf", std::process::id(), NEXT.fetch_add(1, Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        let id = store::FileId::of(path.to_str().unwrap(), &handle);
        let base = Object::new("dstorage file", &FILE_VTABLE);
        let state = File::new(handle, Some(false), id);
        Archive { file: Box::new(Instance { base, refs: AtomicU32::new(1), state }), path }
    }

    fn request(&self, offset: usize, source: usize, out: &mut [u8]) -> Request {
        Request {
            options: ZLIB,
            source: std::ptr::from_ref(&*self.file).cast(),
            offset: offset as u64,
            source_size: source as u32,
            destination_size: out.len() as u32,
            intermediate_size: 0,
            destination: out.as_mut_ptr().cast(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[test]
fn small_pieces_give_what_a_decode_of_the_whole_does() {
    for len in [LEAST as usize, LEAST as usize + 1, TO * 3, 700_001, 3 << 20] {
        let bytes = mixed(len, len as u64);
        let stream = packed(&bytes);
        let mut all = vec![0xee; 100];
        all.extend_from_slice(&stream);
        all.extend_from_slice(&[0xee; 5000]);
        let archive = Archive::new(&all);
        for source in [stream.len(), stream.len() + 5000] {
            let mut out = vec![0xa5; len];
            let request = archive.request(100, source, &mut out);
            assert_eq!(decode(&request, &mut out), Ok(len));
            assert!(out == bytes, "{len}");
        }
        let mut out = vec![0xa5; len + 9000];
        let request = archive.request(100, stream.len(), &mut out);
        assert_eq!(decode(&request, &mut out), Ok(len));
        assert!(out[..len] == bytes[..] && out[len..].iter().all(|&b| b == 0xa5));
        let mut out = vec![0xa5; len - 1];
        let request = archive.request(100, stream.len(), &mut out);
        assert_eq!(decode(&request, &mut out), Err(INVALID_DATA));
        assert_eq!(super::super::inflate(&stream, &mut vec![0; len - 1]), Err(INVALID_DATA));
        let mut out = vec![0xa5; len];
        let request = archive.request(100, stream.len() - 1, &mut out);
        assert_eq!(decode(&request, &mut out), Err(INVALID_DATA));
        let request = archive.request(100, stream.len() + 6000, &mut out);
        assert_eq!(decode(&request, &mut out), Err(super::super::END_OF_FILE));
        let mut bad = stream.clone();
        *bad.last_mut().unwrap() ^= 1;
        let archive = Archive::new(&bad);
        let request = archive.request(0, bad.len(), &mut out);
        assert_eq!(decode(&request, &mut out), Err(INVALID_DATA));
        assert!(out == bytes, "what was decoded is in place");
    }
}

#[test]
fn reads_that_waited_for_the_drive_make_the_rest_large() {
    assert_eq!([0, 1, 2, 9].map(next_read), [FROM, FROM, FROM_DRIVE, FROM_DRIVE]);
    assert!(FROM_DRIVE > FROM);
}

#[test]
fn a_block_is_known_again_for_a_while_and_few_are_remembered() {
    let start = Instant::now();
    let after = |s: u64| start + Duration::from_secs(s);
    let mut asked = Asked::default();
    assert!(!asked.again((1, 0, 5, 9), start) && !asked.again((2, 0, 5, 9), start), "another open of the file");
    assert!(asked.again((1, 0, 5, 9), after(60)) && !asked.again((2, 0, 5, 9), after(61)));
    for i in 0..3 * REMEMBERED as u64 {
        asked.again((3, i, 5, 9), after(62));
        assert!(asked.0.len() <= REMEMBERED);
    }
}

#[test]
fn a_large_block_is_taken_from_its_second_request_on() {
    let archive = Archive::new(&[0; 100]);
    let mut out = vec![0; LEAST as usize];
    let request = archive.request(0, 100, &mut out);
    assert!(!takes(&request) && takes(&request));
    let small = Request { destination_size: LEAST - 1, ..request };
    assert!(!takes(&small) && !takes(&small));
}

#[test]
#[ignore]
fn beside_bench() {
    const SPAN: usize = (10 << 20) / 64;
    const STEPS: usize = 2_500_000;
    let len = 13_370_000;
    let bytes = mixed(len, 5);
    let archive = Archive::new(&packed(&bytes));
    let source = std::fs::metadata(&archive.path).unwrap().len() as usize;
    let mut out = vec![0; len];
    let request = archive.request(0, source, &mut out);
    decode(&request, &mut out).unwrap();
    assert!(out == bytes);
    let mut order: Vec<usize> = (0..SPAN).collect();
    let mut x = 88172645463325252u64;
    for i in (1..SPAN).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, x as usize % (i + 1));
    }
    let mut ring = vec![[0u32; 16]; SPAN];
    for i in 0..SPAN {
        ring[order[i]][0] = order[(i + 1) % SPAN] as u32;
    }
    let walk = |steps: usize| {
        let (t, mut at) = (Instant::now(), 0u32);
        for _ in 0..steps {
            at = ring[at as usize][0];
        }
        std::hint::black_box(at);
        t.elapsed().as_secs_f64() * 1e3
    };
    let file = std::ptr::from_ref(&*archive.file) as usize;
    let of = |out: &mut [u8]| Request {
        options: ZLIB,
        source: file as *const _,
        offset: 0,
        source_size: source as u32,
        destination_size: out.len() as u32,
        intermediate_size: 0,
        destination: out.as_mut_ptr().cast(),
        _page_offset: 0,
        tag: 0,
        name: std::ptr::null(),
    };
    let loads: [(&str, &(dyn Fn(&mut [u8]) + Sync)); 5] = [
        ("nothing", &|_| ()),
        ("as it is", &|out| {
            out.fill(0);
            let request = of(out);
            let source = super::super::unpacked_source(&request, 0).unwrap();
            super::super::unpack(&request, 0, None, &source, out).unwrap();
        }),
        ("in pieces", &|out| {
            decode(&of(out), out).unwrap();
        }),
        ("as it is, not zeroed", &|out| {
            let request = of(out);
            let source = super::super::unpacked_source(&request, 0).unwrap();
            super::super::unpack(&request, 0, None, &source, out).unwrap();
        }),
        ("the zeroing alone", &|out| out.fill(0)),
    ];
    let mut cost: Vec<Vec<f64>> = vec![Vec::new(); loads.len()];
    for _ in 0..80 {
        for (i, (_, load)) in loads.iter().enumerate() {
            walk(SPAN * 2);
            let alone = walk(STEPS);
            let beside = std::thread::scope(|s| {
                let out = &mut out;
                s.spawn(move || load(out));
                walk(STEPS)
            });
            cost[i].push(beside - alone);
        }
    }
    for (i, (what, _)) in loads.iter().enumerate() {
        cost[i].sort_by(f64::total_cmp);
        let c = &cost[i];
        println!("{what}: a block costs the thread beside it {:.2} ms (quarters {:.2} to {:.2})", c[40], c[20], c[60]);
    }
}

#[test]
fn a_block_still_in_place_is_not_read_again() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    const ALONE: &str = "LEILA_TEST_HELD_ALONE";
    if std::env::var_os(ALONE).is_none() {
        let path = module_path!().split_once("::").unwrap().1;
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{path}::a_block_still_in_place_is_not_read_again"), "--test-threads=1"])
            .envs([(ALONE, "1"), ("LEILA_STORAGE_HELD", "1")])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed;"), "{said}{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    let len = 700_001;
    let bytes = mixed(len, 77);
    let stream = packed(&bytes);
    let archive = Archive::new(&stream);
    const MEM_WRITE_WATCH: u32 = 0x20_0000;
    let out = unsafe {
        let at = VirtualAlloc(std::ptr::null(), 1 << 20, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
        std::slice::from_raw_parts_mut(at.cast::<u8>(), len)
    };
    let request = archive.request(0, stream.len(), out);
    let title = Some(super::super::Destination::Title);
    let mut again = |change: &[usize]| {
        change.iter().for_each(|&i| out[i] ^= 0x5a);
        let decoded = serve(&request, title.as_ref()).unwrap();
        assert!(*out == bytes[..]);
        decoded
    };
    assert!(again(&[]), "the first time");
    assert!(!again(&[]));
    assert!(again(&[64, 70_000]), "written for the first time there");
    assert!(!again(&[64, 70_000]) && !again(&[64]) && !again(&[]));
    let cut = archive.request(0, stream.len() - 1, unsafe { std::slice::from_raw_parts_mut(request.destination.cast(), len) });
    assert_eq!(serve(&cut, title.as_ref()), Err(INVALID_DATA));
    assert!(again(&[]));
}
