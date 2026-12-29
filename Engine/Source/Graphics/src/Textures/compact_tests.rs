use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_SOURCE;

use super::*;
use crate::host::{Host, HostList, host, transition};

fn desc(edge: u32) -> [u32; 14] {
    [3, 0, 0, 0, edge, 0, edge, 1 | 3 << 16, 28, 1, 0, 0, 0, 0]
}

fn bytes_of(desc: &[u32; 14]) -> usize {
    let key = crate::resource::placed_desc_key(desc);
    crate::texevents::handle_shape(&key, 0).expect("a console layout").layout().size as usize
}

fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9) | 1;
    let word = std::iter::repeat_with(move || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x.to_le_bytes()
    });
    word.flatten().take(len).collect()
}

fn run(host: &Host, record: impl FnOnce(&HostList)) {
    let mut list = host.new_list().expect("list");
    list.mark_title();
    record(&list);
    list.close();
    host.execute(&[&list]);
    crate::frame::pass_for_test(1);
}

fn loaded(seed: u32) -> u64 {
    let desc = desc(1024);
    let bytes = noise(seed, bytes_of(&desc));
    let of = Loaded { texture: seed as usize, desc, memory: bytes.as_ptr() as usize, size: bytes.len() as u64, row_prefix_len: 0 };
    let handle = hand_out_loaded(&of);
    field_names(handle, true);
    handle
}

fn streamed(index: u32) -> u64 {
    let desc = desc(512);
    let bytes = noise(1 << 20 | index, bytes_of(&desc));
    let handle = hand_out(&Range {
        kind: Kind::Whole,
        texinfo: 1 + index as usize,
        class: 0,
        desc,
        first: 0,
        size: bytes.len() as u64,
        cpu_read: false,
        shifted: false,
        content: Some(Content { path: 7, index }),
    });
    if wants_reads(handle) {
        let to = read_into(handle, 0, bytes.len() as u64);
        let into = destination(to as usize, bytes.len());
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        landed(into, true);
    }
    issued(handle);
    handle
}

fn shown(handle: u64) -> Arc<Hosted> {
    with_mips(|m| record(m, handle).ok().and_then(|r| r.shown.clone()).expect("shown").2)
}

fn texels(host: &Host, hosted: &Hosted) -> Vec<u8> {
    let texture = hosted.made().expect("made");
    let mut out = vec![0u8; 512 * 512 * 4];
    let (rest, source) = (hosted.rest(), D3D12_RESOURCE_STATE_COPY_SOURCE);
    run(host, |list| {
        unsafe { list.list.ResourceBarrier(&[transition(texture, rest, source)]) };
        let (buffer, _) = crate::capture::read_back(&host.device, &list.list, texture).expect("read back");
        unsafe { list.list.ResourceBarrier(&[transition(texture, source, rest)]) };
        list.defer_read_back(buffer, out.as_mut_ptr(), [512 * 4, 512, 512 * 4]);
    });
    out
}

#[test]
#[ignore = "requires a hardware D3D12 adapter and LEILA_TEX_COMPACT=1; sets the budget and the frame, run alone"]
fn half_empty_heaps_are_emptied_and_every_texel_stays() {
    assert!(enabled(), "set LEILA_TEX_COMPACT=1");
    let host = host().expect("D3D12 host");
    run(host, |_| ());
    let (mut keep, mut drop, mut pairs) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..220 {
        let handle = loaded(i);
        if i % 2 == 0 { keep.push(handle) } else { drop.push(handle) }
        if i % 4 == 0 {
            pairs.push(streamed(i));
        }
        if i % 16 == 15 {
            run(host, |_| ());
        }
    }
    let level = |h: u64| [0, 1, 2].map(|l| level_image(h, l).expect("a level").bytes);
    let before: Vec<_> = keep.iter().map(|&h| level(h)).collect();
    run(host, |_| ());
    let pairs: Vec<(u64, u64)> = pairs.into_iter().zip((0..220).step_by(4)).map(|(h, i)| (h, streamed(i))).collect();
    run(host, |_| ());
    run(host, |_| ());
    assert!(pairs.iter().all(|&(a, b)| Arc::ptr_eq(&shown(a), &shown(b))), "one texture for both");
    let mips: Vec<_> = pairs.iter().map(|&(a, _)| texels(host, &shown(a))).collect();
    let pinned = keep[7];
    with_mips(|m| record(m, pinned).ok().unwrap().loaded.as_mut().unwrap().had_object = true);
    drop.iter().for_each(|&h| field_names(h, false));
    run(host, |_| ());
    run(host, |_| ());
    let heaps = |all: &[u64]| all.iter().map(|&h| shown(h).heap()).collect::<Vec<_>>();
    let (at, pairs_at) = (heaps(&keep), heaps(&pairs.iter().map(|p| p.0).collect::<Vec<_>>()));
    let used = || host.video_memory().expect("figures")[1];
    let ([all, taken], card) = (crate::texheap::bytes().unwrap(), used());
    println!("{} MB of heaps, {} MB taken, card use {} MB", all >> 20, taken >> 20, card >> 20);

    crate::cardmem::ask(Some(1 << 20));
    for _ in 0..400 {
        run(host, |_| ());
    }
    let done = with_mips(|m| m.compact.done);
    println!("moved out of {} heaps, {} MB", done[0], done[1] >> 20);
    assert!(done[0] >= 2);
    let moved = keep.iter().zip(&at).filter(|&(&h, &at)| shown(h).heap() != at).count();
    let pairs_moved = pairs.iter().zip(&pairs_at).filter(|&(p, &at)| shown(p.0).heap() != at).count();
    println!("{moved} loaded and {pairs_moved} streamed textures moved");
    assert!(moved > 0 && pairs_moved > 0);
    assert_eq!(shown(pinned).heap(), at[7], "an object of the title's names it");

    for (h, was) in keep.iter().zip(&before) {
        assert!(level(*h) == *was, "a loaded texture's texels");
    }
    for (&(a, b), was) in pairs.iter().zip(&mips) {
        let hosted = shown(a);
        assert!(Arc::ptr_eq(&hosted, &shown(b)), "still one texture for both");
        let users = with_mips(|m| m.store.by_name.values().find(|s| Arc::ptr_eq(&s.hosted, &hosted)).map(|s| s.users));
        assert_eq!(users, Some(2), "the store's too");
        assert!(texels(host, &hosted) == *was, "a streamed texture's texels");
    }

    assert_eq!(crate::texheap::bytes().unwrap()[0], all);
    std::thread::sleep(std::time::Duration::from_millis(HELD_MS + 300));
    crate::frame::pass_for_test(HELD_FRAMES);
    for _ in 0..4 {
        run(host, |_| ());
    }
    let now = crate::texheap::bytes().unwrap()[0];
    println!("{} MB of heaps, card use {} MB", now >> 20, used() >> 20);
    let block = if crate::cardpack::buffers() { crate::texheap::BLOCK / 2 } else { crate::texheap::BLOCK };
    assert!(all - now >= (done[0] - 1) * block, "the emptied heaps are gone");
    assert!(card - used() >= (done[0] - 1) * block, "and the card's use fell with them");
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}

#[test]
#[ignore = "requires a hardware D3D12 adapter and 3 GB of its memory; sets the budget and the frame, run alone, with and without LEILA_CARD_PACK=1"]
fn a_drive_leaves_little_empty_space_and_every_moved_texel_stays() {
    const MB: u64 = 1 << 20;
    const FRAMES: u64 = 8 * 1200;
    struct Shown {
        handle: u64,
        heap: usize,
        bytes: u64,
        sums: Option<[u64; 3]>,
    }
    fn sum(handle: u64) -> [u64; 3] {
        use std::hash::Hasher;
        [0, 1, 2].map(|l| {
            let mut h = std::hash::DefaultHasher::new();
            h.write(&level_image(handle, l).expect("a level").bytes);
            h.finish()
        })
    }
    let host = host().expect("D3D12 host");
    run(host, |_| ());
    HELD_IN_TEST.store(0, Relaxed);
    let fast = std::env::var("TEST_FAST").is_ok_and(|v| v == "1");
    let sizes = [128u32, 256, 512, 1024, 2048].map(|edge| (desc(edge), bytes_of(&desc(edge))));
    let mut memory = noise(1, sizes[4].1);
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut part = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as f64 / (1u64 << 53) as f64
    };
    let start = host.video_memory().expect("figures")[1];
    let mut live: std::collections::BTreeMap<u64, Vec<Shown>> = Default::default();
    let (mut in_use, mut made, mut checked, mut free_sum, mut looks, mut most) = (0u64, 0usize, 0, 0, 0, 0);
    let mut fresh: Vec<(u64, usize)> = Vec::new();
    let mut frame_us = [0u64; 2];
    for frame in 0..FRAMES {
        for (end, at) in std::mem::take(&mut fresh) {
            if let Some(t) = live.get_mut(&end).and_then(|all| all.get_mut(at)) {
                t.sums = Some(sum(t.handle));
                t.heap = shown(t.handle).heap();
            }
        }
        for t in live.remove(&frame).unwrap_or_default() {
            in_use -= t.bytes;
            if let Some(sums) = t.sums.filter(|_| t.heap != 0 && shown(t.handle).heap() != t.heap) {
                assert!(sum(t.handle) == sums, "a moved texture's texels");
                checked += 1;
            }
            field_names(t.handle, false);
        }
        let want = 850.0 + 130.0 * (frame as f64 / 900.0).sin() + 60.0 * (frame as f64 / 170.0).sin();
        for _ in 0..24 {
            if in_use as f64 >= want * MB as f64 {
                break;
            }
            let class = match part() {
                p if p < 0.45 => 0,
                p if p < 0.75 => 1,
                p if p < 0.92 => 2,
                p if p < 0.987 => 3,
                _ => 4,
            };
            let mean = match part() {
                p if p < 0.12 => 16_000.0,
                p if p < 0.6 => 1_500.0,
                _ => 300.0,
            };
            let life = (-mean * (1.0 - part()).ln()) as u64 + 5;
            let (desc, size) = sizes[class];
            made += 1;
            for page in memory[..size].chunks_mut(4096) {
                page[..8].copy_from_slice(&(made as u64).to_le_bytes());
            }
            let of = Loaded { texture: made, desc, memory: memory.as_ptr() as usize, size: size as u64, row_prefix_len: 0 };
            let handle = hand_out_loaded(&of);
            field_names(handle, true);
            in_use += size as u64;
            let all = live.entry(frame + life).or_default();
            all.push(Shown { handle, heap: 0, bytes: size as u64, sums: None });
            fresh.push((frame + life, all.len() - 1));
        }
        if frame == 600 {
            let now = host.video_memory().expect("figures")[1];
            crate::cardmem::ask(Some(now + 300 * MB));
        }
        if fast {
            assert!(crate::cardpack::textures(), "set LEILA_CARD_PACK=1");
            crate::cardpack::ask_fast();
        }
        let began = std::time::Instant::now();
        run(host, |_| ());
        frame_us[0] += began.elapsed().as_micros() as u64;
        frame_us[1] += 1;
        if frame % 300 == 299 && frame > 1200 {
            let [heaps, taken] = crate::texheap::bytes().unwrap();
            let free = (heaps - taken) >> 20;
            (free_sum, looks, most) = (free_sum + free, looks + 1, free.max(most));
            if frame % 1200 == 1199 {
                let card = host.video_memory().expect("figures")[1].saturating_sub(start) >> 20;
                println!("{} min: heaps {} MB, free in them {free}, the card's use {card} MB", frame / 1200 + 1, heaps >> 20);
            }
        }
    }
    for t in live.into_values().flatten() {
        if let Some(sums) = t.sums.filter(|_| t.heap != 0 && shown(t.handle).heap() != t.heap) {
            assert!(sum(t.handle) == sums, "a moved texture's texels");
            checked += 1;
        }
    }
    let (done, no_room, stay) = with_mips(|m| (m.compact.done, m.compact.no_room, m.compact.stay));
    let took = TOOK.each_ref().map(|t| t.load(Relaxed));
    println!("{} of {} frames at the faster pace, the longest {} us", took[3], took[0], took[4]);
    assert_eq!(took[3] > 1000, fast);
    println!(
        "free on average {} MB, {most} at most; {made} textures made; moved out of {} heaps, {} MB, stopped for want of room {no_room}, left alone {stay:?}; \
         {checked} moved textures compared whole; {} us a frame on the processor, the longest {} us; {} us a submission",
        free_sum / looks, done[0], done[1] >> 20, took[1] / took[0].max(1), took[2], frame_us[0] / frame_us[1]
    );
    if crate::cardpack::textures() {
        assert!(checked > 100 && free_sum / looks < 300);
    }
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}

#[test]
#[ignore = "requires a hardware D3D12 adapter"]
fn what_the_card_takes_to_copy_a_texture() {
    let host = host().expect("D3D12 host");
    run(host, |_| ());
    for edge in [256u32, 1024, 2048] {
        let desc = desc(edge);
        let bytes = noise(7, bytes_of(&desc));
        let of = Loaded { texture: edge as usize, desc, memory: bytes.as_ptr() as usize, size: bytes.len() as u64, row_prefix_len: 0 };
        let handle = hand_out_loaded(&of);
        field_names(handle, true);
        run(host, |_| ());
        run(host, |_| ());
        assert!((0..50).any(|_| {
            run(host, |_| ());
            level_image(handle, 0).is_some() && shown(handle).made().is_some()
        }));
        let from = shown(handle);
        let (a, rest) = (from.made().unwrap(), from.rest());
        let mut b: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &a.GetDesc(), rest, None, &mut b) }.expect("a texture");
        let b = &b.unwrap();
        let time = |copies: usize| {
            let list = host.new_list().expect("list");
            let mut list = list;
            unsafe {
                list.list.ResourceBarrier(&[
                    transition(a, rest, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(b, rest, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                for _ in 0..copies {
                    list.list.CopyResource(b, a);
                    list.list.ResourceBarrier(&[
                        transition(b, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                        transition(b, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                    ]);
                }
                list.list.ResourceBarrier(&[
                    transition(a, D3D12_RESOURCE_STATE_COPY_SOURCE, rest),
                    transition(b, D3D12_RESOURCE_STATE_COPY_DEST, rest),
                ]);
            }
            list.close();
            let began = std::time::Instant::now();
            host.wait_for_test(&[&list]);
            began.elapsed().as_secs_f64() * 1e3
        };
        time(1);
        let n = 2048 / (edge as usize / 256);
        let ms = (time(2 * n) - time(n)) / n as f64;
        println!("{edge}: {:.2} MB, {ms:.4} ms a copy, {:.3} ms for 4 MB", bytes.len() as f64 / 1e6, ms * 4e6 / bytes.len() as f64);
    }
}
