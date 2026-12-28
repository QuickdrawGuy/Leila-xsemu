use std::ptr::{from_ref, null};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::core::{IUnknown, Interface, PCSTR};

use super::{
    ACCESS_COPY_DEST, ACCESS_DEPTH_STENCIL_WRITE, ACCESS_NO_ACCESS, GROUP_TEXTURE, Group,
    LAYOUT_COPY_DEST, LAYOUT_DEPTH_STENCIL_READ, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNDEFINED,
    LAYOUT_UNORDERED_ACCESS, SYNC_COPY, SYNC_DEPTH_STENCIL, SYNC_NONE, TextureRecord, WHOLE,
    title_groups, title_transition,
};
use crate::copyback::{self, buffers};
use crate::host::{Host, HostList, host, transition, wait_test_support};
use crate::object::{S_OK, This};
use crate::resource::{self, HostTexture};

struct TitleTexture(IUnknown, Arc<HostTexture>);

impl TitleTexture {
    fn new(
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
        mips: u16,
        initial: D3D12_RESOURCE_STATES,
    ) -> Self {
        Self::sized(64, 4, format, flags, mips, initial)
    }

    fn sized(
        width: u64,
        height: u32,
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
        mips: u16,
        initial: D3D12_RESOURCE_STATES,
    ) -> Self {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: mips,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flags,
            ..Default::default()
        };
        let mut raw = null();
        assert_eq!(
            resource::create_committed(
                null(),
                from_ref(&heap).cast(),
                0,
                from_ref(&desc).cast(),
                initial.0 as u32,
                null(),
                &resource::PAGEABLE_IIDS[0],
                &mut raw
            ),
            S_OK
        );
        assert!(!raw.is_null());
        let owner = unsafe { IUnknown::from_raw(raw.cast_mut().cast()) };
        Self(owner, resource::host_copy(raw).expect("host texture"))
    }

    fn guest(&self) -> This {
        self.0.as_raw().cast()
    }
    fn key(&self) -> usize {
        Arc::as_ptr(&self.1) as usize
    }

    fn copy_from(&self, list: &HostList, src: &Self) {
        list.uses(
            src.guest(),
            &src.1,
            D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32,
        );
        list.uses(
            self.guest(),
            &self.1,
            D3D12_RESOURCE_STATE_COPY_DEST.0 as u32,
        );
        unsafe { list.list.CopyResource(&self.1.texture, &src.1.texture) };
    }
}

fn mip_one_barrier(list: &HostList, texture: This, from_undefined: bool) {
    let mut sync = [SYNC_NONE, SYNC_COPY];
    let mut access = [ACCESS_NO_ACCESS, ACCESS_COPY_DEST];
    let mut layout = [LAYOUT_UNDEFINED, LAYOUT_COPY_DEST];
    if !from_undefined {
        sync.reverse();
        access.reverse();
        layout.reverse();
    }
    title_barrier(
        list,
        TextureRecord {
            sync,
            access,
            layout,
            resource: texture as usize,
            sub: [1, 0, 0, 0, 0, 0],
            flags: 0,
            _pad: 0,
        },
    );
}

fn title_barrier(list: &HostList, entry: TextureRecord) {
    let group = Group {
        kind: GROUP_TEXTURE,
        count: 1,
        records: from_ref(&entry).cast(),
    };
    title_groups(list, 1, from_ref(&group).cast()).expect("a direct list takes every title call");
}

unsafe extern "system" fn message(
    _: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut std::ffi::c_void,
) {
    if severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 || id == D3D12_MESSAGE_ID_INVALID_BARRIER_ACCESS
    {
        let error = unsafe { &*context.cast::<AtomicI32>() };
        if error.compare_exchange(-1, id.0, Relaxed, Relaxed).is_ok() && !description.is_null() {
            use std::io::Write;
            let text = unsafe { std::ffi::CStr::from_ptr(description.as_ptr().cast()) };
            let _ = writeln!(
                std::io::stderr().lock(),
                "D3D12 ID {}: {}",
                id.0,
                text.to_string_lossy()
            );
        }
    }
}
struct Callback(ID3D12InfoQueue1, u32, &'static AtomicI32);
impl Callback {
    fn listen(host: &Host, error: &'static AtomicI32) -> Option<Self> {
        let queue = host.device.cast::<ID3D12InfoQueue1>().ok()?;
        error.store(-1, Relaxed);
        let mut cookie = 0;
        unsafe {
            queue.RegisterMessageCallback(
                Some(message),
                D3D12_MESSAGE_CALLBACK_FLAG_NONE,
                from_ref(error).cast_mut().cast(),
                &mut cookie,
            )
        }
        .unwrap();
        Some(Self(queue, cookie, error))
    }

    fn assert_clean(&self) {
        assert_eq!(self.2.load(Relaxed), -1, "D3D12 validation message ID");
    }
}
impl Drop for Callback {
    fn drop(&mut self) {
        let _ = unsafe { self.0.UnregisterMessageCallback(self.1) };
    }
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers; run in isolation with GPU timing off"]
fn generated_copyback_scopes_on_hardware() {
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!("D3D12 adapter: {}", wait_test_support::adapter_name(host));
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    assert!(
        !leila_core::switch::on("LEILA_D3D12_DEBUG") || callback.is_some(),
        "install Windows Graphics Tools for debug validation"
    );

    let [plain, mixed] = std::array::from_fn(|_| {
        TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            2,
            D3D12_RESOURCE_STATE_COMMON,
        )
    });
    let bytes = buffers::texture_buffer(plain.guest() as usize, buffers::Case::ReadMap).unwrap();
    buffers::texture_buffer(mixed.guest() as usize, buffers::Case::ReadMap).unwrap();

    let mut read = host.new_list().unwrap();
    read.mark_title();
    plain.copy_from(&read, &mixed);
    let target = D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32;
    title_transition(&read, plain.guest() as usize, u32::MAX, 0, target);
    read.uses(plain.guest(), &plain.1, target);
    let rtv = host.rtv(0, Some(&plain.1.texture), None);
    unsafe {
        read.list
            .ClearRenderTargetView(rtv, &[1.0, 0.0, 0.0, 1.0], None)
    };
    title_transition(&read, plain.guest() as usize, u32::MAX, target, 0);
    read.close();

    let mut discard = host.new_list().unwrap();
    discard.mark_title();
    mip_one_barrier(&discard, mixed.guest(), true);
    mixed.copy_from(&discard, &plain);
    title_transition(&discard, mixed.guest() as usize, 0, 0, target);
    mip_one_barrier(&discard, mixed.guest(), false);
    discard.close();

    let runs = [&read, &discard];
    let fence = || wait_test_support::queue_state(host, crate::queues::GRAPHICS).signalled;
    let before = fence();
    host.execute(&runs);
    assert_eq!(
        fence() - before,
        1,
        "scope cuts must not add fences (LEILA_GPU_TIMING=0)"
    );
    assert_eq!(
        unsafe { (bytes as *const [u8; 4]).read() },
        [255, 0, 0, 255],
        "production copyback did not land"
    );

    let mut moved = Vec::new();
    let mut behind = copyback::behind(host, &runs, crate::host::finished() + 1, &mut moved)
        .expect("generated texture copyback");
    behind.sources.sort_unstable();
    let mut expected = [(plain.key(), false, false), (mixed.key(), true, true)];
    expected.sort_unstable();
    assert_eq!(behind.sources, expected);
    assert_eq!(moved, [mixed.key()]);

    let done: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    host.run_own(&behind.list.cast().unwrap(), &done, 1)
        .unwrap();
    unsafe { done.SetEventOnCompletion(1, Default::default()) }.unwrap();
    discard.land_readbacks_for_test();
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    if let Some(callback) = callback {
        callback.assert_clean();
    }
}

fn read_twin_texel(host: &Host, depth: &TitleTexture) -> u32 {
    let twin = resource::host_side(depth.guest(), true)
        .expect("host depth texture")
        .twin()
        .expect("D32 colour twin");
    let texture = &twin.colour.texture;
    let (rest, source) = (
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    let mut texel = [0u8; 4];
    let probe = host.new_list().unwrap();
    unsafe {
        probe
            .list
            .ResourceBarrier(&[transition(texture, rest, source)])
    };
    let (buffer, _) = crate::capture::read_back(&host.device, &probe.list, texture)
        .expect("copy twin to readback");
    unsafe {
        probe
            .list
            .ResourceBarrier(&[transition(texture, source, rest)])
    };
    probe.defer_read_back(buffer, texel.as_mut_ptr(), [4, 1, 4]);
    probe.close();
    host.execute(&[&probe]);
    u32::from_le_bytes(texel)
}

#[test]
#[ignore = "requires hardware D3D12 enhanced barriers and LEILA_D3D12_DEBUG=1; run in isolation"]
fn terminal_depth_uav_twin_copy_on_hardware() {
    const CLEAR: f32 = 0.25;
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!("D3D12 adapter: {}", wait_test_support::adapter_name(host));
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR)
        .expect("enable LEILA_D3D12_DEBUG=1 with Windows Graphics Tools installed");
    for (extra_flag, after, inbound) in [
        (
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            LAYOUT_UNORDERED_ACCESS,
            true,
        ),
        (D3D12_RESOURCE_FLAG_NONE, LAYOUT_DEPTH_STENCIL_READ, false),
    ] {
        eprintln!("Terminal depth barrier: guest layout {after}, inbound twin copy {inbound}");
        let depth = TitleTexture::new(
            DXGI_FORMAT_D32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | extra_flag,
            1,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
        );
        let mut list = host.new_list().unwrap();
        list.mark_title();
        list.uses(
            depth.guest(),
            &depth.1,
            D3D12_RESOURCE_STATE_DEPTH_WRITE.0 as u32,
        );
        let view = D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let dsv = host.dsv(&depth.1.texture, Some(&view));
        unsafe {
            list.list
                .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, CLEAR, 0, None)
        };

        let copies = || resource::TWINS[3].load(Relaxed);
        let before = copies();
        title_barrier(
            &list,
            TextureRecord {
                sync: [SYNC_DEPTH_STENCIL, SYNC_NONE],
                access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_NO_ACCESS],
                layout: [LAYOUT_DEPTH_STENCIL_WRITE, after],
                resource: depth.guest() as usize,
                sub: WHOLE,
                flags: 0,
                _pad: 0,
            },
        );
        assert_eq!(
            copies(),
            before + u64::from(inbound),
            "inbound copies recorded by the final title barrier (layout {after})"
        );
        callback.assert_clean();
        list.close();
        host.execute(&[&list]);
        callback.assert_clean();
        if inbound {
            assert_eq!(
                read_twin_texel(host, &depth),
                CLEAR.to_bits(),
                "depth bits in the native twin"
            );
            callback.assert_clean();
        }
    }
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers; run in isolation"]
fn a_target_put_out_comes_back_for_the_list_that_uses_it() {
    let host = host().expect("D3D12 host with enhanced barriers");
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    let target = TitleTexture::new(
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        1,
        D3D12_RESOURCE_STATE_COMMON,
    );
    let bytes = buffers::texture_buffer(target.guest() as usize, buffers::Case::ReadMap).unwrap();
    let rt = (super::ACCESS_COMMON, super::LAYOUT_COMMON);
    let none = (ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
    let step = |list: &HostList, from: (u32, u32), to: (u32, u32)| {
        let sync = |side: (u32, u32)| if side == none { SYNC_NONE } else { super::SYNC_ALL };
        title_barrier(list, TextureRecord {
            sync: [sync(from), sync(to)],
            access: [from.0, to.0],
            layout: [from.1, to.1],
            resource: target.guest() as usize,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        });
    };
    let draw = |list: &HostList, colour: [f32; 4]| {
        let state = D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32;
        title_transition(list, target.guest() as usize, u32::MAX, 0, state);
        list.uses(target.guest(), &target.1, state);
        let rtv = host.rtv(0, Some(&target.1.texture), None);
        unsafe { list.list.ClearRenderTargetView(rtv, &colour, None) };
        title_transition(list, target.guest() as usize, u32::MAX, state, 0);
    };
    let list = || {
        let mut list = host.new_list().unwrap();
        list.mark_title();
        list
    };
    let home = target.1.home().expect("a target in memory of its own");

    let done_with = list();
    draw(&done_with, [1.0, 0.0, 0.0, 1.0]);
    assert!(!target.1.in_no_layout());
    step(&done_with, rt, none);
    done_with.close();
    host.execute(&[&done_with]);
    assert!(target.1.in_no_layout());

    assert!(home.put_out(&host.device, |_| true));
    let again = list();
    step(&again, none, rt);
    draw(&again, [0.0, 1.0, 0.0, 1.0]);
    again.close();
    assert!(home.is_away());
    host.execute(&[&again]);
    assert!(!home.is_away());
    assert!(!target.1.in_no_layout());
    assert_eq!(unsafe { (bytes as *const [u8; 4]).read() }, [0, 255, 0, 255]);

    assert!(home.put_out(&host.device, |_| true));
    let _ = super::bracket(&target.1, super::ACCESS_COPY_SOURCE);
    assert!(!home.is_away(), "the layer's own use brings it back too");
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    if let Some(callback) = callback {
        callback.assert_clean();
    }
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers; run in isolation"]
fn a_depth_twin_put_out_comes_back_for_unordered_access() {
    let host = host().expect("D3D12 host with enhanced barriers");
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    let depth = TitleTexture::new(
        DXGI_FORMAT_D32_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        1,
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
    );
    let twin = resource::host_side(depth.guest(), true).unwrap().twin().expect("D32 colour twin");
    let home = twin.colour.home().expect("a twin in memory of its own");
    let run = |record: &dyn Fn(&HostList)| {
        let mut list = host.new_list().unwrap();
        list.mark_title();
        record(&list);
        list.close();
        host.execute(&[&list]);
    };
    let step = |list: &HostList, from: u32, to: u32| {
        let side = |layout: u32| {
            if layout == LAYOUT_UNDEFINED { (SYNC_NONE, ACCESS_NO_ACCESS) } else { (super::SYNC_ALL, super::ACCESS_COMMON) }
        };
        title_barrier(list, TextureRecord {
            sync: [side(from).0, side(to).0],
            access: [side(from).1, side(to).1],
            layout: [from, to],
            resource: depth.guest() as usize,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        });
    };
    let clear = |list: &HostList, to: f32| {
        list.uses(depth.guest(), &depth.1, D3D12_RESOURCE_STATE_DEPTH_WRITE.0 as u32);
        let view = D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let dsv = host.dsv(&depth.1.texture, Some(&view));
        unsafe { list.list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, to, 0, None) };
    };

    run(&|list| {
        clear(list, 0.25);
        step(list, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS);
    });
    assert!(!depth.1.out_of_unordered_access(), "shaders may write the twin");
    run(&|list| step(list, LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE));
    assert!(depth.1.out_of_unordered_access());

    assert!(home.put_out(&host.device, |_| true));
    run(&|list| clear(list, 0.5));
    assert!(home.is_away(), "the depth texture's own uses need no twin");
    run(&|list| step(list, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS));
    assert!(!home.is_away());
    assert_eq!(read_twin_texel(host, &depth), 0.5f32.to_bits());

    run(&|list| step(list, LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED));
    assert!(depth.1.out_of_unordered_access());
    assert!(home.put_out(&host.device, |_| true));
    run(&|list| step(list, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS));
    assert!(!home.is_away());

    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    if let Some(callback) = callback {
        callback.assert_clean();
    }
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers and LEILA_EVICT_IDLE=1; sets the budget and the frame, run alone"]
fn a_full_card_loses_only_the_target_the_title_is_done_with() {
    let host = host().expect("D3D12 host with enhanced barriers");
    let made = || {
        TitleTexture::sized(
            2048,
            2048,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            1,
            D3D12_RESOURCE_STATE_COMMON,
        )
    };
    let [done, live] = [made(), made()];
    let barrier = |list: &HostList, to_none: bool| {
        let mut sync = [super::SYNC_ALL, SYNC_NONE];
        let mut access = [super::ACCESS_COMMON, ACCESS_NO_ACCESS];
        let mut layout = [super::LAYOUT_COMMON, LAYOUT_UNDEFINED];
        if !to_none {
            sync.reverse();
            access.reverse();
            layout.reverse();
        }
        let resource = done.guest() as usize;
        title_barrier(list, TextureRecord { sync, access, layout, resource, sub: WHOLE, flags: 0, _pad: 0 });
    };
    let run = |record: &dyn Fn(&HostList)| {
        let mut list = host.new_list().unwrap();
        list.mark_title();
        record(&list);
        list.close();
        host.execute(&[&list]);
    };
    let away = |t: &TitleTexture| t.1.home().expect("memory of its own").is_away();
    let [other, busy] = [made(), made()];
    let depth = TitleTexture::sized(
        2048,
        2048,
        DXGI_FORMAT_D32_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        1,
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
    );
    let twin = resource::host_side(depth.guest(), true).unwrap().twin().expect("D32 colour twin");
    let twin_away = || twin.colour.home().expect("memory of its own").is_away();
    let depth_to = |list: &HostList, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES| {
        title_transition(list, depth.guest() as usize, u32::MAX, before.0 as u32, after.0 as u32);
    };
    let (write, unordered) = (D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    run(&|list| {
        depth_to(list, write, unordered);
        depth_to(list, unordered, write);
        other.copy_from(list, &done);
        other.copy_from(list, &live);
        barrier(list, true);
    });
    std::thread::sleep(std::time::Duration::from_millis(10_300));
    crate::frame::pass_for_test(200);
    let anything = || run(&|list| other.copy_from(list, &busy));

    crate::cardmem::figures();
    anything();
    assert!(!away(&done) && !twin_away(), "room on the card: nothing goes");

    crate::cardmem::ask(Some(1 << 20));
    crate::frame::pass_for_test(1);
    assert!(crate::cardmem::figures().is_some_and(|f| f.used > f.target()));
    anything();
    assert!(away(&done) && twin_away());
    assert!(!away(&depth), "the depth texture itself holds contents");
    assert!(!away(&live), "it still holds contents");
    assert!(!away(&other) && !away(&busy));

    run(&|list| barrier(list, false));
    assert!(!away(&done));
    anything();
    assert!(!away(&done), "just used: it stays");
    run(&|list| depth_to(list, write, unordered));
    assert!(!twin_away());
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}
