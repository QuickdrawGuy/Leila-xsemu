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
    assert!(all - now >= (done[0] - 1) * crate::texheap::BLOCK, "the emptied heaps are gone");
    assert!(card - used() >= (done[0] - 1) * crate::texheap::BLOCK, "and the card's use fell with them");
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}
