use std::mem::transmute;
use std::ptr::null;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC,
    D3D12_COMPARISON_FUNC_EQUAL,
};

use super::{
    ALLOCATOR_IIDS, LIST_FUNCTIONS, LIST_IIDS, List, NEWER_LIST_FUNCTIONS, Object, PAGEABLE_IIDS,
    HRESULT, S_OK, This, Written, create_allocator, defer_write, new_list,
};
use crate::host::wait_test_support::{QueueGate, adapter_name, queue_state};
use crate::host::{Host, host, late};
use crate::queue::{Releaser, release_held};
use crate::queues::{COMPUTE, GRAPHICS, for_kind};

const DIRECT: u32 = D3D12_COMMAND_LIST_TYPE_DIRECT.0 as u32;
const COMPUTE_KIND: u32 = D3D12_COMMAND_LIST_TYPE_COMPUTE.0 as u32;
const EQUAL: u32 = D3D12_COMPARISON_FUNC_EQUAL.0 as u32;
const TIMEOUT: Duration = Duration::from_secs(5);

struct GuestObject(This);

impl GuestObject {
    fn slot(&self, index: usize) -> *const () {
        unsafe { *(*self.0).table().add(index) }
    }
}

impl Drop for GuestObject {
    fn drop(&mut self) {
        let release: extern "system" fn(This) -> u32 = unsafe { transmute(self.slot(2)) };
        release(self.0);
    }
}

fn queue(kind: u32) -> GuestObject {
    let desc = D3D12_COMMAND_QUEUE_DESC {
        Type: if kind == COMPUTE_KIND {
            D3D12_COMMAND_LIST_TYPE_COMPUTE
        } else {
            D3D12_COMMAND_LIST_TYPE_DIRECT
        },
        ..Default::default()
    };
    let mut result = null();
    assert_eq!(
        crate::queue::create(
            null(),
            (&raw const desc).cast(),
            &PAGEABLE_IIDS[0],
            &mut result,
        ),
        S_OK
    );
    GuestObject(result)
}

fn list(kind: u32, newer: bool) -> GuestObject {
    let mut allocator = null();
    assert_eq!(
        create_allocator(null(), kind, &ALLOCATOR_IIDS[0], &mut allocator),
        S_OK
    );
    let allocator = GuestObject(allocator);
    let mut result = null();
    assert_eq!(
        new_list(kind, allocator.0, null(), &LIST_IIDS[0], &mut result),
        S_OK
    );
    unsafe {
        (*result.cast_mut().cast::<List>()).object = Object::new(match (newer, super::thin_on()) {
            (true, false) => &NEWER_LIST_FUNCTIONS,
            (false, false) => &LIST_FUNCTIONS,
            (true, true) => &super::NEWER_THIN_FUNCTIONS,
            (false, true) => &super::THIN_FUNCTIONS,
        });
    }
    crate::object::add_ref(result);
    assert!(super::host_list(result).is_some());
    GuestObject(result)
}

fn submit(queue: &GuestObject, list: &GuestObject) {
    let close: extern "system" fn(This) -> HRESULT = unsafe { transmute(list.slot(9)) };
    assert_eq!(close(list.0), S_OK);
    let execute: extern "system" fn(This, u32, *const This) = unsafe { transmute(queue.slot(10)) };
    execute(queue.0, 1, &list.0);
}

struct GuestWords {
    word: AtomicU64,
    count: AtomicU64,
}

impl GuestWords {
    const fn new(word: u64) -> Self {
        Self {
            word: AtomicU64::new(word),
            count: AtomicU64::new(0),
        }
    }

    fn address(&self) -> u64 {
        self.word.as_ptr() as u64
    }

    fn count(&self) -> u64 {
        self.count.load(Ordering::Acquire)
    }

    fn increment_after(&'static self, list: &GuestObject) {
        static ONE: u64 = 1;
        defer_write(
            list.0,
            self.count.as_ptr() as u64,
            Written::Add((&raw const ONE) as usize),
            8,
        );
    }
}

fn submit_wait32(queue: &GuestObject, newer: bool, words: &'static GuestWords, mask: u32) {
    let list = list(DIRECT, newer);
    let wait: extern "system" fn(This, u64, u32, u32, u32, u32) =
        unsafe { transmute(list.slot(if newer { 73 } else { 71 })) };
    wait(list.0, words.address(), EQUAL, 1, mask, 0);
    words.increment_after(&list);
    submit(queue, &list);
}

fn pump() {
    release_held(false, Releaser::Queue);
}

fn check_runs_once(host: &Host, words: &GuestWords, case: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while words.count() == 0 && Instant::now() < deadline {
        pump();
        sleep(Duration::from_millis(1));
    }
    assert_eq!(words.count(), 1, "{case}");
    let signalled = queue_state(host, GRAPHICS).signalled;
    pump();
    assert_eq!(
        queue_state(host, GRAPHICS).signalled,
        signalled,
        "{case}: repeat poll"
    );
    assert_eq!(words.count(), 1, "{case}: repeat poll");
    println!("{case}: guest counter 1 after the command and after a repeat poll");
}

fn check_held(host: &Host, words: &GuestWords, signalled: u64, case: &str) {
    pump();
    assert_eq!(words.count(), 0, "{case}");
    assert_eq!(
        queue_state(host, GRAPHICS).signalled,
        signalled,
        "{case}: consumer submitted"
    );
    println!("{case}: guest counter 0 after processing ready work");
}

fn check_gpu_producer(host: &Host, consumer: &GuestObject) {
    static WORDS: GuestWords = GuestWords::new(0x0001_0000);

    let producer = queue(COMPUTE_KIND);
    let producer_list = list(COMPUTE_KIND, false);
    let graphics_before = queue_state(host, GRAPHICS).signalled;
    submit_wait32(consumer, false, &WORDS, 0xffff);
    check_held(
        host,
        &WORDS,
        graphics_before,
        "cross-queue wait before the producer",
    );

    let write: extern "system" fn(This, u64, u32, u32, u32) =
        unsafe { transmute(producer_list.slot(69)) };
    write(producer_list.0, WORDS.address(), 0x1234_0001, 0, 0);

    let compute_before = queue_state(host, COMPUTE).signalled;
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    submit(&producer, &producer_list);

    let compute = queue_state(host, COMPUTE);
    let graphics = queue_state(host, GRAPHICS);
    assert!(
        compute.signalled > compute_before,
        "producer was not submitted"
    );
    assert!(
        graphics.signalled > graphics_before,
        "pending masked write did not release the consumer"
    );
    assert!(
        compute_before < graphics.waited_for_other
            && graphics.waited_for_other <= compute.signalled,
        "consumer did not wait for the producer's fence: {compute:?}, {graphics:?}",
    );
    assert!(
        compute.completed < graphics.waited_for_other,
        "producer finished before the gate opened"
    );
    assert!(
        graphics.completed < graphics.signalled,
        "consumer finished while the gate was closed"
    );
    assert_eq!(WORDS.count(), 0, "consumer ran while the gate was closed");
    assert!(
        gate.is_closed(),
        "the test gate timed out during submission"
    );
    println!(
        "cross-queue wait: producer and consumer submitted, guest counter 0 with producer held"
    );

    drop(gate);
    check_runs_once(host, &WORDS, "cross-queue wait after producer completion");
}

#[test]
#[ignore = "requires a D3D12 adapter with enhanced barriers and two host queues"]
fn wait32_mask_on_guest_queues() {
    let host = host().expect("a D3D12 device with enhanced barriers");
    println!("D3D12 adapter: {}", adapter_name(host));
    assert!(late(), "test requires deferred submissions");
    assert_eq!(
        for_kind(COMPUTE_KIND),
        COMPUTE,
        "test requires separate host queues"
    );
    let consumer = queue(DIRECT);

    static LEGACY: GuestWords = GuestWords::new(0xabcd_0001);
    static NEWER: GuestWords = GuestWords::new(0xabcd_0001);
    submit_wait32(&consumer, false, &LEGACY, 0xffff);
    check_runs_once(host, &LEGACY, "legacy table masked EQUAL");
    submit_wait32(&consumer, true, &NEWER, 0xffff);
    check_runs_once(host, &NEWER, "newer table masked EQUAL");

    static CPU_PUBLISHED: GuestWords = GuestWords::new(0x0001_0000);
    let before = queue_state(host, GRAPHICS).signalled;
    submit_wait32(&consumer, false, &CPU_PUBLISHED, 0xffff);
    check_held(
        host,
        &CPU_PUBLISHED,
        before,
        "masked EQUAL with only high bits set",
    );
    CPU_PUBLISHED.word.store(0x1234_0001, Ordering::Release);
    check_runs_once(host, &CPU_PUBLISHED, "masked EQUAL after CPU publication");

    static WIDE: GuestWords = GuestWords::new(0x0000_0002_0000_0001);
    let wide_list = list(DIRECT, false);
    let wait: extern "system" fn(This, u64, u32, u64, u32) =
        unsafe { transmute(wide_list.slot(72)) };
    let reference = 0x0000_0001_0000_0001;
    wait(wide_list.0, WIDE.address(), EQUAL, reference, 0);
    WIDE.increment_after(&wide_list);
    let before = queue_state(host, GRAPHICS).signalled;
    submit(&consumer, &wide_list);
    check_held(host, &WIDE, before, "64-bit EQUAL with differing high bits");
    WIDE.word.store(reference, Ordering::Release);
    check_runs_once(host, &WIDE, "64-bit EQUAL after exact CPU publication");

    check_gpu_producer(host, &consumer);

    static ZERO_MASK: GuestWords = GuestWords::new(0xffff_ffff);
    let before = queue_state(host, GRAPHICS).signalled;
    submit_wait32(&consumer, false, &ZERO_MASK, 0);
    check_held(
        host,
        &ZERO_MASK,
        before,
        "zero mask with a nonzero reference",
    );
    println!("compute host queue type: {:?}, deferred lists: {}", crate::queues::compute_type(), super::thin_on());
    assert_eq!(host.log_messages(), None, "a D3D12 debug layer error");
}

#[test]
fn masks_the_observed_word_only() {
    let word = 0x0000_0002_ABCD_0001_u64;
    use super::ValueWait;

    let wait = ValueWait {
        address: std::ptr::from_ref(&word) as u64,
        comparison: 3,
        reference: 1,
        mask: Some(0xffff),
    };
    assert!(wait.met());
    assert!(wait.holds_for(word));

    let unmasked_reference = ValueWait {
        reference: 0xABCD_0001,
        ..wait
    };
    assert!(!unmasked_reference.met());
    assert!(!unmasked_reference.holds_for(word));

    let zero_mask = ValueWait {
        mask: Some(0),
        ..wait
    };
    assert!(!zero_mask.holds_for(u64::MAX));
    let zero_reference = ValueWait {
        reference: 0,
        ..zero_mask
    };
    assert!(zero_reference.holds_for(u64::MAX));
}

#[repr(C)]
struct TitleTextureBarrier {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
#[repr(C)]
struct TitleGroup {
    kind: u32,
    count: u32,
    records: *const TitleTextureBarrier,
}

fn title_barrier(list: &GuestObject, resource: This, sync: [u32; 2], access: [u32; 2], layout: [u32; 2]) {
    let record = TitleTextureBarrier { sync, access, layout, resource: resource as usize, sub: [u32::MAX, 0, 0, 0, 0, 0], flags: 0, _pad: 0 };
    let group = TitleGroup { kind: 1, count: 1, records: &raw const record };
    super::barrier_groups(list.0, 1, (&raw const group).cast());
}

#[test]
#[ignore = "needs a GPU with enhanced barriers and the D3D12 debug layer; runs this binary again with LEILA_ASYNC_COMPUTE=1"]
fn async_compute_title_list_goes_direct_at_a_target_layout() {
    crate::host::alone_in_process::alone(
        module_path!(),
        "async_compute_title_list_goes_direct_at_a_target_layout",
        &[
            ("LEILA_ASYNC_COMPUTE", "1"),
            ("LEILA_D3D12_DEBUG", "1"),
            ("LEILA_GPU_TIMING", "0"),
            ("LEILA_ONE_QUEUE", "0"),
            ("LEILA_DEFER_LISTS", "0"),
        ],
        async_compute_title_list_body,
    );
}

fn async_compute_title_list_body() {
    use std::ptr::from_ref;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    const SYNC_ALL: u32 = 0x1;
    const SYNC_RENDER_TARGET: u32 = 0x40;
    const SYNC_COPY: u32 = 0x200;
    const ACCESS_COMMON: u32 = 0;
    const ACCESS_RENDER_TARGET: u32 = 0x8;
    const ACCESS_COPY_SOURCE: u32 = 0x800;
    const COMMON: u32 = 0;
    const RENDER_TARGET: u32 = 2;
    const COPY_SOURCE: u32 = 7;
    static WORDS: [GuestWords; 2] = [GuestWords::new(0), GuestWords::new(0)];

    let host = host().expect("a D3D12 device with enhanced barriers");
    println!("D3D12 adapter: {}", adapter_name(host));
    assert!(crate::queues::async_compute(), "LEILA_ASYNC_COMPUTE");
    let graphics = queue(DIRECT);
    let compute = queue(COMPUTE_KIND);
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 64,
        Height: 4,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let mut raw = null();
    assert_eq!(
        crate::resource::create_committed(
            null(),
            from_ref(&heap).cast(),
            0,
            from_ref(&desc).cast(),
            0,
            null(),
            &crate::resource::PAGEABLE_IIDS[0],
            &mut raw,
        ),
        S_OK
    );
    let texture = GuestObject(raw);
    let copy = crate::resource::host_copy(texture.0).expect("host texture");
    let backs: Vec<ID3D12Resource> = (0..2)
        .map(|_| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256 * 4,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let mut b: Option<ID3D12Resource> = None;
            unsafe {
                host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut b)
            }
            .expect("readback buffer");
            b.expect("readback buffer")
        })
        .collect();
    let clear = |list: &GuestObject, colour: [f32; 4]| {
        let h = super::host_list(list.0).expect("host list");
        super::uses(h, texture.0, 0x4);
        let rtv = host.rtv(0, Some(&copy.texture), None);
        unsafe { h.list.ClearRenderTargetView(rtv, &colour, None) };
    };
    let copy_out = |list: &GuestObject, into: &ID3D12Resource| {
        let h = super::host_list(list.0).expect("host list");
        super::uses(h, texture.0, 0x800);
        h.keep(into);
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: 64, Height: 4, Depth: 1, RowPitch: 256 },
        };
        unsafe {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(into),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&copy.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            h.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        }
    };

    let g = list(DIRECT, false);
    title_barrier(&g, texture.0, [SYNC_ALL, SYNC_RENDER_TARGET], [ACCESS_COMMON, ACCESS_RENDER_TARGET], [COMMON, RENDER_TARGET]);
    clear(&g, [1.0, 0.0, 0.0, 1.0]);
    title_barrier(&g, texture.0, [SYNC_RENDER_TARGET, SYNC_COPY], [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE], [RENDER_TARGET, COPY_SOURCE]);
    WORDS[0].increment_after(&g);
    submit(&graphics, &g);
    check_runs_once(host, &WORDS[0], "graphics: red");

    let c = list(COMPUTE_KIND, false);
    assert!(super::host_list(c.0).expect("host list").compute, "a title compute list records into a compute list");
    copy_out(&c, &backs[0]);
    title_barrier(&c, texture.0, [SYNC_COPY, SYNC_RENDER_TARGET], [ACCESS_COPY_SOURCE, ACCESS_RENDER_TARGET], [COPY_SOURCE, RENDER_TARGET]);
    assert!(!super::host_list(c.0).expect("host list").compute, "the barrier to a target's layout went on in a direct list");
    assert_eq!(unsafe { (*c.0.cast::<List>()).earlier.len() }, 1, "the compute part kept");
    clear(&c, [0.0, 1.0, 0.0, 1.0]);
    title_barrier(&c, texture.0, [SYNC_RENDER_TARGET, SYNC_COPY], [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE], [RENDER_TARGET, COPY_SOURCE]);
    copy_out(&c, &backs[1]);
    WORDS[1].increment_after(&c);
    let switches = crate::host::TWIN_SWITCHES[0].load(Ordering::Relaxed);
    submit(&compute, &c);
    check_runs_once(host, &WORDS[1], "compute: red read, then green on its direct part");
    assert!(
        crate::host::TWIN_SWITCHES[0].load(Ordering::Relaxed) > switches,
        "the compute host queue ran the direct part on its direct queue"
    );
    let later = list(COMPUTE_KIND, false);
    title_barrier(&later, texture.0, [SYNC_COPY, SYNC_ALL], [ACCESS_COPY_SOURCE, ACCESS_COMMON], [COPY_SOURCE, COMMON]);
    const SPLIT: u32 = 0x8000_0000;
    title_barrier(&later, texture.0, [SYNC_ALL, SPLIT], [ACCESS_COMMON; 2], [COMMON, 24]);
    crate::queues::private_use(true);
    super::with_state(later.0, |h, _| assert!(!h.compute));
    assert_eq!(super::readback_layout(later.0, &copy, 0), Some(COMMON), "unsubmitted compute part");
    title_barrier(&later, texture.0, [SPLIT, SYNC_ALL], [ACCESS_COMMON; 2], [COMMON, 24]);
    assert_eq!(super::readback_layout(later.0, &copy, 0), Some(18), "newest part wins");
    title_barrier(&later, texture.0, [SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, ACCESS_COPY_SOURCE], [24, COPY_SOURCE]);
    static LAST: GuestWords = GuestWords::new(0);
    LAST.increment_after(&later);
    submit(&compute, &later);
    check_runs_once(host, &LAST, "compute handoff after private activation");
    for (back, want) in backs.iter().zip([[255u8, 0, 0, 255], [0, 255, 0, 255]]) {
        let mut at = std::ptr::null_mut();
        unsafe {
            back.Map(0, None, Some(&mut at)).expect("map");
            let bytes = std::slice::from_raw_parts(at.cast::<u8>(), 256 * 4);
            for row in 0..4 {
                for px in bytes[row * 256..row * 256 + 256].chunks(4) {
                    assert_eq!(px, want, "row {row}");
                }
            }
            back.Unmap(0, None);
        }
    }
    assert_eq!(host.log_messages(), None, "a D3D12 debug layer error");
    println!(
        "async compute: a title compute list went on in a direct list at a target's layout; red and green read back; \
         switches to the direct queue {}, back {}",
        crate::host::TWIN_SWITCHES[0].load(Ordering::Relaxed),
        crate::host::TWIN_SWITCHES[1].load(Ordering::Relaxed)
    );
}
