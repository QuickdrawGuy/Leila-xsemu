use super::Shadow;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Graphics::Direct3D12::*;
use crate::memcalls::sys::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

const TILE: usize = 64 << 10;
const TILES: usize = 8;
const BYTES: usize = TILES * TILE;

fn submit(host: &crate::host::Host, shadow: &Arc<Shadow>, readback: &ID3D12Resource, record: impl FnOnce(&crate::host::HostList), step: &str) -> Vec<u8> {
    let commands = host.new_list().expect("command list");
    shadow.refresh(&commands, shadow.start, BYTES as u64);
    record(&commands);
    unsafe {
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        commands.list.CopyBufferRegion(readback, 0, &shadow.buffer, 0, BYTES as u64);
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        commands.list.Close().unwrap();
        host.execute_sync_internal(&commands);
        host.device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("{step}: the device is gone ({e})"));
        assert_eq!(host.log_messages(), None, "{step}");
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: BYTES }), Some(&mut mapped)).unwrap();
        let out = std::slice::from_raw_parts(mapped.cast::<u8>(), BYTES).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        out
    }
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<(usize, u8, u8)> {
    a.iter().zip(b).position(|(x, y)| x != y).map(|at| (at, a[at], b[at]))
}

#[test]
#[ignore = "on the adapter: run it by name with --ignored --nocapture"]
fn a_copy_held_page_by_page_is_title_memory_on_the_card() {
    let host = crate::host::host().expect("D3D12 host required");
    if crate::pagebuf::tier(&host.device) < 2 || !super::cards() || !host.card_ready() {
        eprintln!("no tiled resources of tier 2, or no copies with two sides; skipped");
        return;
    }
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (staging, data) = host.shared_buffer(BYTES as u64).expect("the CPU's side");
    let (buffer, paged) = crate::pagebuf::make_on(&host.device, BYTES as u64).expect("a reserved buffer");
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, base as u64, BYTES as u64);
    shadow.card = Some(super::Card {
        staging: super::CardCpu::Shared(staging),
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;

    let card = submit(host, &shadow, &readback, |_| {}, "all zeros");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "all zeros");
    assert_eq!(given(), 0, "a buffer of zeros takes no memory");

    for (i, b) in title(TILE + 100, 3000).iter_mut().enumerate() {
        *b = (i * 7 + 1) as u8;
    }
    title(5 * TILE + TILE - 4, 4).copy_from_slice(&[1, 2, 3, 4]);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1 and 5");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "tiles 1 and 5 written by the CPU");
    assert_eq!(given(), 2);

    title(3 * TILE - 2, 4).copy_from_slice(&[9, 8, 7, 6]);
    title(TILE + 100, 4).copy_from_slice(&[0, 0, 0, 0]);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 2 and 3");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "tiles 2 and 3 written by the CPU");
    assert_eq!(given(), 4);

    let (upload, upload_data) = host.upload_buffer(512).expect("what the card writes");
    unsafe {
        for i in 0..512 {
            upload_data.add(i).write((i as u8) | 0x80);
        }
    }
    let (in_six, in_one) = (6 * TILE + 4096, TILE + 8192);
    let card = submit(
        host,
        &shadow,
        &readback,
        |commands| {
            shadow.gpu_writes(commands, (base + in_six) as u64, 256);
            shadow.gpu_writes(commands, (base + in_one) as u64, 256);
            unsafe {
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                commands.list.CopyBufferRegion(&shadow.buffer, in_six as u64, &upload, 0, 256);
                commands.list.CopyBufferRegion(&shadow.buffer, in_one as u64, &upload, 256, 256);
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        },
        "the card writes tiles 6 and 1",
    );
    let wrote: Vec<u8> = (0..512).map(|i| (i as u8) | 0x80).collect();
    assert_eq!(&card[in_six..in_six + 256], &wrote[..256], "the card's write where there was no memory");
    assert_eq!(&card[in_one..in_one + 256], &wrote[256..], "the card's write where there was memory");
    assert!(card[6 * TILE..in_six].iter().all(|&b| b == 0) && card[in_six + 256..7 * TILE].iter().all(|&b| b == 0), "the rest of the tile given for the write is zeros");
    assert_eq!(given(), 5);
    assert_eq!(title(in_six, 256), &wrote[..256], "landed in title memory, tile 6");
    assert_eq!(title(in_one, 256), &wrote[256..], "landed in title memory, tile 1");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "after the landing");

    let card = submit(host, &shadow, &readback, |_| {}, "the end");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "the end");
    assert_eq!(given(), 5);
    assert!(paged.written());
    eprintln!("{}", crate::pagebuf::line());
    let live = crate::pagebuf::STATS[0].load(Ordering::Relaxed);
    drop(shadow);
    let _ = live;
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

#[test]
#[ignore = "on the adapter, with LEILA_PAGE_BUFFERS=2: run it by name with --ignored --nocapture"]
fn a_window_held_page_by_page_round_trip_in_mode_two() {
    use crate::pagebuf::{Class, NO_CARD, STATS};
    use crate::memcalls::sys::MEM_DECOMMIT;
    let host = crate::host::host().expect("D3D12 host required");
    let (adapter, software) = host.adapter_name().unwrap_or_else(|| ("unknown".into(), false));
    assert!(!software, "the host is on a software adapter; this test is for the card");
    eprintln!("adapter {adapter}");
    if !crate::pagebuf::two() || !super::cards() || !host.card_ready() {
        eprintln!("not LEILA_PAGE_BUFFERS=2 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    let mirror = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert!(base != 0 && mirror != 0);
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_as(&host.device, BYTES as u64, Class::Windows).expect("a reserved buffer");
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror as *mut u8, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    super::PRIVATE_CPU_BYTES.fetch_add(BYTES as u64, Ordering::Relaxed);
    shadow.card = Some(super::Card {
        staging: super::CardCpu::Private { address: mirror, size: BYTES as u64 },
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    assert!(shadow.sparse_mirror(), "a private mirror of a copy held page by page is filled sparsely");
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;
    let stat = |i: usize| STATS[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };

    NO_CARD.store(true, Ordering::Relaxed);
    let spared = stat(19);
    let card = submit(host, &shadow, &readback, |_| {}, "all zeros");
    equal(&card, "all zeros");
    assert_eq!(given(), 0);
    eprintln!("mirror bytes left untouched: {} KiB", (stat(19) - spared) >> 10);

    for tile in [1usize, 3, 5, 6] {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, 1, 2, 3, 4, 5, 6, 7]);
    }
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1, 3, 5 and 6");
    equal(&card, "tiles 1, 3, 5 and 6");
    assert_eq!(given(), 4);
    assert_eq!(paged.placed(), (0, 4), "in the PC's memory while the card is held back");

    let unmapped = stat(14);
    title(5 * TILE + 64, 8).fill(0);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 5 zeros again");
    equal(&card, "tile 5 zeros again");
    assert_eq!(given(), 3);
    assert_eq!(stat(14), unmapped + 1);

    let freed = stat(15);
    unsafe { VirtualFree((base + TILE) as *mut _, TILE, MEM_DECOMMIT) };
    crate::inplace::title_memory_freeing(base + TILE, TILE);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 freed");
    assert!(card[TILE..2 * TILE].iter().all(|&b| b == 0), "tile 1 reads zeros");
    assert_eq!(given(), 2);
    assert_eq!(stat(15), freed + 1);
    unsafe { VirtualAlloc((base + TILE) as *const _, TILE, MEM_COMMIT, PAGE_READWRITE) };
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 back");
    equal(&card, "tile 1 back");

    let (upload, upload_data) = host.upload_buffer(256).expect("what the card writes");
    unsafe { std::ptr::write_bytes(upload_data, 0x5a, 256) };
    let in_six = 6 * TILE + 4096;
    let card = submit(
        host,
        &shadow,
        &readback,
        |commands| {
            shadow.gpu_writes(commands, (base + in_six) as u64, 256);
            unsafe {
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                commands.list.CopyBufferRegion(&shadow.buffer, in_six as u64, &upload, 0, 256);
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        },
        "the card writes tile 6",
    );
    equal(&card, "the card writes tile 6");
    assert_eq!(title(in_six, 4), &[0x5a; 4], "landed in title memory");
    assert!(paged.tile_written(6));
    title(6 * TILE, TILE).fill(0);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 6 zeros, written by the card");
    equal(&card, "tile 6 zeros, written by the card");
    assert_eq!(given(), 2, "a tile the card wrote keeps its memory");

    NO_CARD.store(false, Ordering::Relaxed);
    let moved = stat(16);
    let (ranges, asked) = paged.want_card(16);
    assert_eq!(asked, 1, "only tile 3 is asked to move");
    shadow.card_changed_runs(ranges.into_iter());
    let card = submit(host, &shadow, &readback, |_| {}, "tile 3 moved to the card");
    equal(&card, "tile 3 moved to the card");
    assert_eq!(stat(16), moved + 1);
    assert_eq!(paged.placed(), (1, 1));
    title(3 * TILE + 200, 2).copy_from_slice(&[7, 7]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 3 changed on the card");
    equal(&card, "tile 3 changed on the card");

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("{}", crate::pagebuf::class_line());
    drop(shadow);
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

#[test]
#[ignore = "on the card LEILA_ADAPTER names, with LEILA_PAGE_BUFFERS=3: run it by name with --ignored --nocapture"]
fn a_window_written_straight_into_its_tiles_round_trip_in_mode_three() {
    use crate::pagebuf::STATS;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    if !crate::pagebuf::three() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not LEILA_PAGE_BUFFERS=3 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_direct_on(&host.device, BYTES as u64).expect("a reserved buffer written straight in");
    let (staging, mirror) = super::CardCpu::lazy(BYTES as u64).expect("a mirror only reserved");
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    shadow.card = Some(super::Card {
        staging,
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    shadow.card.as_ref().unwrap().nomirror.off.store(true, Ordering::SeqCst);
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;
    let stat = |i: usize| STATS[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };
    let sent = stat(25);

    let card = submit(host, &shadow, &readback, |_| {}, "all zeros");
    equal(&card, "all zeros");
    assert_eq!(given(), 0);

    let straight = stat(21);
    for tile in [1usize, 3, 5] {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, 1, 2, 3, 4, 5, 6, 7]);
    }
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1, 3 and 5");
    equal(&card, "tiles 1, 3 and 5");
    assert_eq!(given(), 3);
    assert_eq!(paged.placed(), (0, 3), "in the PC's memory");
    assert!(stat(21) > straight, "written straight in");

    let mapped = stat(22);
    title(3 * TILE + 5000, 3).copy_from_slice(&[9, 9, 9]);
    let card = submit(host, &shadow, &readback, |_| {}, "a change in tile 3");
    equal(&card, "a change in tile 3");
    assert_eq!(stat(22), mapped, "nothing mapped for a tile that has memory");
    assert_eq!(given(), 3);

    let kept = stat(24);
    crate::inplace::title_memory_freeing(base + TILE, TILE);
    assert_eq!(stat(24), kept + TILE as u64, "the bytes freed under a tile with memory are counted as kept");
    assert_eq!(given(), 3);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 freed");
    equal(&card, "tile 1 freed");
    assert_eq!(stat(25), sent, "nothing of the window went up by a send while it was written straight in");
    assert!(paged.is_direct());

    let left = stat(23);
    let (upload, upload_data) = host.upload_buffer(256).expect("what the card writes");
    unsafe { std::ptr::write_bytes(upload_data, 0x5a, 256) };
    let in_six = 6 * TILE + 4096;
    let card = submit(
        host,
        &shadow,
        &readback,
        |commands| {
            shadow.gpu_writes(commands, (base + in_six) as u64, 256);
            unsafe {
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                commands.list.CopyBufferRegion(&shadow.buffer, in_six as u64, &upload, 0, 256);
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        },
        "the card writes tile 6",
    );
    assert!(!paged.is_direct(), "a declared shader write ends the direct way");
    assert_eq!(stat(23), left + 1);
    assert_eq!(title(in_six, 4), &[0x5a; 4], "landed in title memory");
    equal(&card, "the card writes tile 6");

    let sent = stat(25);
    title(100, 4).copy_from_slice(&[1, 2, 3, 4]);
    let card = submit(host, &shadow, &readback, |_| {}, "two sides: a change in tile 0");
    equal(&card, "two sides: a change in tile 0");
    assert!(stat(25) > sent, "sent as a copy with two sides");

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("{}", crate::pagebuf::frame_line(0));
    eprintln!("{}", crate::pagebuf::class_line());
    drop(shadow);
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

fn read_card(host: &crate::host::Host, shadow: &Arc<Shadow>, readback: &ID3D12Resource, step: &str) -> Vec<u8> {
    let commands = host.new_list().expect("command list");
    unsafe {
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        commands.list.CopyBufferRegion(readback, 0, &shadow.buffer, 0, BYTES as u64);
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        commands.list.Close().unwrap();
        host.execute_sync_internal(&commands);
        host.device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("{step}: the device is gone ({e})"));
        assert_eq!(host.log_messages(), None, "{step}");
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: BYTES }), Some(&mut mapped)).unwrap();
        let out = std::slice::from_raw_parts(mapped.cast::<u8>(), BYTES).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        out
    }
}

#[test]
#[ignore = "on the card LEILA_ADAPTER names, with LEILA_PAGE_BUFFERS=4: run it by name with --ignored --nocapture"]
fn a_hot_page_moves_to_the_card_and_back_byte_exact_in_mode_four() {
    use crate::pagebuf::HOT;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    if !crate::pagebuf::four() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not LEILA_PAGE_BUFFERS=4 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_direct_on(&host.device, BYTES as u64).expect("a reserved buffer written straight in");
    let (staging, mirror) = super::CardCpu::lazy(BYTES as u64).expect("a mirror only reserved");
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    shadow.card = Some(super::Card {
        staging,
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    shadow.card.as_ref().unwrap().nomirror.off.store(true, Ordering::SeqCst);
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let hot = |i: usize| HOT[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };
    const AT: usize = TILE + 1234;
    let read_in_pc = |step: &str| -> bool {
        let cpu = paged.cpu_of(1);
        assert_ne!(cpu, 0, "{step}: tile 1 has memory the CPU writes");
        let pc = (cpu + (AT - TILE)) as *mut u8;
        unsafe { pc.write_volatile(!title(AT, 1)[0]) };
        let card = read_card(host, &shadow, &readback, step);
        unsafe { pc.write_volatile(title(AT, 1)[0]) };
        card[AT] != title(AT, 1)[0]
    };
    let fill = |tile: usize, seed: u8| {
        for (i, b) in title(tile * TILE, TILE).iter_mut().enumerate() {
            *b = seed.wrapping_add((i % 251) as u8);
        }
    };

    fill(1, 7);
    fill(2, 90);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1 and 2");
    equal(&card, "tiles 1 and 2");
    assert_eq!(paged.placed(), (0, 2), "in the PC's memory");
    assert!(read_in_pc("tile 1 in the PC's memory"), "shaders read tile 1 in the PC's memory");

    let (moved, whole) = (hot(1), hot(4));
    paged.want_hot(&[1, 4]);
    shadow.hot_touch();
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 to the card");
    equal(&card, "tile 1 to the card");
    assert_eq!(paged.hot_tiles(), 1, "tile 1 hot, tile 4 not");
    assert_eq!(hot(1), moved + 1);
    assert_eq!(hot(4), whole + TILE as u64, "the tile went up whole");
    assert!(!read_in_pc("tile 1 on the card"), "shaders read tile 1 on the card");
    equal(&read_card(host, &shadow, &readback, "tile 1 on the card, read again"), "tile 1 on the card, read again");

    let sent = hot(3);
    title(TILE + 100, 5).copy_from_slice(&[1, 2, 3, 4, 5]);
    title(2 * TILE - 3, 3).copy_from_slice(&[9, 8, 7]);
    title(2 * TILE + 10, 2).copy_from_slice(&[6, 6]);
    let card = submit(host, &shadow, &readback, |_| {}, "writes into hot tile 1");
    equal(&card, "writes into hot tile 1");
    assert!(hot(3) > sent, "the CPU's writes into the hot tile were sent");
    assert_eq!(paged.hot_tiles(), 1);

    let back = hot(2);
    paged.want_cold(&[1]);
    shadow.hot_touch();
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 back to the PC's memory");
    equal(&card, "tile 1 back to the PC's memory");
    assert_eq!(paged.hot_tiles(), 0);
    assert_eq!(hot(2), back + 1);
    assert!(read_in_pc("tile 1 back in the PC's memory"), "shaders read tile 1 in the PC's memory again");

    let sent = hot(3);
    title(TILE + 60_000, 4).copy_from_slice(&[4, 3, 2, 1]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 written in the PC's memory");
    equal(&card, "tile 1 written in the PC's memory");
    assert_eq!(hot(3), sent, "nothing sent for a tile that is not hot");

    paged.want_hot(&[1]);
    shadow.hot_touch();
    title(TILE + 30_000, 3).copy_from_slice(&[0xaa, 0xbb, 0xcc]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 to the card again, written");
    equal(&card, "tile 1 to the card again, written");
    assert_eq!(paged.hot_tiles(), 1);
    assert!(!read_in_pc("tile 1 on the card again"), "shaders read tile 1 on the card again");
    title(TILE, 8).copy_from_slice(&[8; 8]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 written on the card again");
    equal(&card, "tile 1 written on the card again");

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("hot {:?}", HOT.each_ref().map(|h| h.load(Ordering::Relaxed)));
    drop(shadow);
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}
