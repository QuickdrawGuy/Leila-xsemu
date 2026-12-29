use super::*;

const FULL_CARD: [(i64, f64, f64, f64); 31] = [
    (-82, 73.4, 8689.0, 98.0),
    (-77, 78.9, 7780.0, 99.0),
    (-72, 78.9, 6818.0, 100.0),
    (-67, 76.0, 6589.0, 100.0),
    (-62, 39.3, 3105.0, 87.0),
    (-56, 11.4, 745.0, 93.0),
    (-51, 2.1, 12.0, 48.0),
    (-46, 1.7, 14.0, 77.0),
    (-41, 2.1, 16.0, 80.0),
    (-36, 2.0, 8.0, 61.0),
    (-31, 12.7, 1078.0, 71.0),
    (-26, 11.1, 1104.0, 73.0),
    (-21, 24.8, 2667.0, 89.0),
    (-16, 53.3, 7406.0, 100.0),
    (-11, 53.2, 7412.0, 100.0),
    (-5, 52.4, 7389.0, 100.0),
    (0, 54.5, 7447.0, 97.0),
    (5, 240.4, 6854.0, 100.0),
    (11, 251.4, 6476.0, 100.0),
    (17, 240.1, 6480.0, 100.0),
    (23, 241.2, 6471.0, 100.0),
    (29, 236.8, 6729.0, 100.0),
    (34, 243.9, 5244.0, 100.0),
    (40, 245.6, 4299.0, 100.0),
    (46, 249.7, 4843.0, 100.0),
    (51, 139.9, 1570.0, 100.0),
    (56, 113.4, 1432.0, 100.0),
    (62, 215.9, 4335.0, 100.0),
    (67, 215.8, 4359.0, 100.0),
    (72, 37.1, 647.0, 93.0),
    (77, 4.1, 9.0, 33.0),
];

const AFTER_A_MENU: [(i64, f64, f64, f64); 24] = [
    (-68, 58.2, 6903.0, 98.0),
    (-63, 57.4, 6992.0, 100.0),
    (-58, 57.9, 7097.0, 100.0),
    (-53, 57.3, 7035.0, 100.0),
    (-48, 57.5, 6956.0, 100.0),
    (-43, 56.4, 6913.0, 100.0),
    (-38, 58.2, 7017.0, 100.0),
    (-32, 55.7, 6850.0, 100.0),
    (-27, 16.3, 329.0, 64.0),
    (-22, 14.6, 83.0, 73.0),
    (-17, 14.6, 83.0, 71.0),
    (-12, 14.8, 83.0, 73.0),
    (-7, 14.6, 83.0, 72.0),
    (-2, 14.6, 83.0, 72.0),
    (7, 27.7, 101.0, 45.0),
    (15, 3851.9, 8884.0, 23.0),
    (20, 387.1, 5262.0, 85.0),
    (25, 319.6, 5901.0, 100.0),
    (33, 903.9, 5902.0, 41.0),
    (39, 496.4, 6124.0, 62.0),
    (44, 335.0, 6323.0, 95.0),
    (50, 337.8, 6643.0, 100.0),
    (56, 370.2, 7054.0, 86.0),
    (62, 342.1, 7199.0, 100.0),
];

fn events(lines: &[(i64, f64, f64, f64)], may: impl Fn(Step) -> May) -> Vec<(i64, Event)> {
    let mut watch = Watch::new();
    let mut out = Vec::new();
    for pair in lines.windows(2) {
        let (from, (to, ms, draws, busy)) = (pair[0].0, pair[1]);
        for second in (from + 1).max(to - 10)..=to {
            let s = Second { at: (second + 1_000) as u64 * 1000, ms, draws, busy: Some(busy), making: false };
            if let Some(event) = watch.second(s, false, &may) {
                out.push((second, event));
            }
        }
    }
    out
}

#[test]
fn the_drop_is_noticed_once_within_seconds_and_the_load_before_it_is_not() {
    let all = events(&FULL_CARD, |_| May::Yes);
    let kinds: Vec<_> = all.iter().map(|(at, e)| (*at, matches!(e, Event::Began { .. }))).collect();
    assert_eq!(kinds.iter().filter(|k| k.1).count(), 1, "{all:?}");
    assert_eq!(all[0].0, 4);
    let Event::Began { ms, draws, now } = all[0].1 else { panic!("{all:?}") };
    assert!((50.0..56.0).contains(&ms) && draws > 7000.0 && now.ms > 240.0);
    assert_eq!(all[1..], [(6, Event::Act(Step::Back)), (11, Event::Act(Step::Free)), (60, Event::Nothing)]);
}

#[test]
fn a_drop_behind_a_menu_is_noticed_once() {
    let all = events(&AFTER_A_MENU, |_| May::No);
    assert!(matches!(all[..], [(24, Event::Began { .. }), (_, Event::Nothing)]), "{all:?}");
}

#[test]
fn without_a_reason_nothing_is_done_and_it_rests() {
    let all = events(&FULL_CARD, |_| May::No);
    assert!(matches!(all[..], [(4, Event::Began { .. }), (6, Event::Nothing)]), "{all:?}");
}

struct Play {
    watch: Watch,
    at: u64,
    draws: f64,
    busy: f64,
    making: bool,
    way: bool,
}

impl Play {
    fn new() -> Play {
        let mut play = Play { watch: Watch::new(), at: 1_000_000, draws: 5000.0, busy: 100.0, making: false, way: false };
        assert!(play.run(60, 50.0, |_| May::Yes).is_empty());
        play
    }

    fn run(&mut self, secs: u64, ms: f64, may: impl Fn(Step) -> May) -> Vec<(u64, Event)> {
        (1..=secs)
            .filter_map(|n| {
                self.at += 1000;
                let s = Second { at: self.at, ms, draws: self.draws, busy: Some(self.busy), making: self.making };
                self.watch.second(s, self.way, &may).map(|event| (n, event))
            })
            .collect()
    }

    fn menu(&mut self, secs: u64) {
        let draws = std::mem::replace(&mut self.draws, 80.0);
        assert!(self.run(secs, 14.0, |step| panic!("{step:?} in a menu")).is_empty());
        self.draws = draws;
    }
}

const ALL: fn(Step) -> May = |_| May::Yes;

#[test]
fn a_step_that_helps_is_said_and_not_taken_again_soon() {
    let mut play = Play::new();
    let all = play.run(8, 240.0, ALL);
    assert!(matches!(all[..], [(4, Event::Began { .. }), (6, Event::Act(Step::Back))]), "{all:?}");
    assert_eq!(play.run(5, 52.0, ALL), [(3, Event::Over(7000, true))]);
    assert!(play.run(60, 50.0, ALL).is_empty());
    let all = play.run(60, 240.0, ALL);
    assert!(matches!(all[..], [(4, Event::Began { .. }), (6, Event::Act(Step::Free)), (51, Event::Nothing)]), "{all:?}");
}

#[test]
fn a_state_that_stays_is_never_taken_for_usual_and_tried_again_after_each_rest() {
    let mut play = Play::new();
    let all = play.run(900, 240.0, ALL);
    let rounds: Vec<u64> = all.iter().filter(|e| matches!(e.1, Event::Began { ms: 50.0, .. })).map(|e| e.0).collect();
    assert_eq!(rounds, [4, 356, 708], "{all:?}");
    for round in all.chunks(4) {
        let kinds: Vec<_> = round.iter().map(|e| e.1).collect();
        assert!(matches!(kinds[..], [Event::Began { .. }, Event::Act(Step::Back), Event::Act(Step::Free), Event::Nothing]), "{round:?}");
    }
    assert_eq!(play.run(3, 51.0, ALL), [(3, Event::Over(899_000, true))]);
}

#[test]
fn a_menu_neither_ends_it_nor_loses_the_next_step() {
    let mut play = Play::new();
    assert_eq!(play.run(7, 240.0, ALL).len(), 2);
    play.menu(5);
    let all = play.run(60, 240.0, ALL);
    assert_eq!(all, [(4, Event::Act(Step::Free)), (49, Event::Nothing)]);
    play.menu(400);
    let all = play.run(10, 240.0, ALL);
    assert!(matches!(all[..], [(4, Event::Began { ms: 50.0, .. }), (6, Event::Act(Step::Back))]), "{all:?}");
    play.menu(5);
    let Some((3, Event::Over(_, true))) = play.run(10, 50.0, ALL).pop() else { panic!("fine behind a menu") };
}

#[test]
fn another_scene_ends_it_after_a_minute() {
    let mut play = Play::new();
    play.run(60, 240.0, ALL);
    play.draws = 1500.0;
    let all = play.run(100, 70.0, ALL);
    assert!(matches!(all[..], [(60, Event::Over(_, false))]), "{all:?}");
}

#[test]
fn slow_seconds_of_another_reason_do_not_become_usual() {
    let mut play = Play::new();
    play.making = true;
    assert!(play.run(300, 240.0, ALL).is_empty());
    (play.making, play.busy) = (false, 60.0);
    assert!(play.run(60, 240.0, ALL).is_empty());
    play.busy = 100.0;
    let all = play.run(5, 240.0, ALL);
    assert!(matches!(all[..], [(4, Event::Began { ms: 50.0, .. })]), "{all:?}");
    let mut play = Play::new();
    play.draws = 14_000.0;
    assert!(play.run(300, 140.0, ALL).is_empty());
    assert_eq!(median(play.watch.usual.iter().map(|u| u.1)), 140.0);
}

#[test]
fn a_way_back_is_looked_at_once_it_is_done() {
    let mut play = Play::new();
    assert_eq!(play.run(6, 240.0, ALL).len(), 2);
    play.way = true;
    assert!(play.run(4, 240.0, ALL).is_empty());
    play.way = false;
    assert!(play.run(4, 240.0, ALL).is_empty());
    assert!(play.run(2, 52.0, ALL).is_empty() && play.run(1, 240.0, ALL).is_empty());
    assert_eq!(play.run(3, 52.0, ALL), [(3, Event::Over(16_000, true))]);
    assert_eq!(play.watch.taken(play.at), [(Step::Back, 14)]);
    let mut play = Play::new();
    play.way = true;
    let all = play.run(60, 240.0, ALL);
    assert_eq!(all[2], (40, Event::Act(Step::Free)), "{all:?}");
}

#[test]
fn a_step_waits_for_the_answer_and_is_asked_again() {
    let later = |step| if step == Step::Back { May::Later } else { May::Yes };
    let mut play = Play::new();
    assert_eq!(play.run(8, 240.0, later).len(), 1);
    assert_eq!(play.run(1, 240.0, ALL), [(1, Event::Act(Step::Back))]);
    let mut play = Play::new();
    let all = play.run(12, 240.0, later);
    assert!(matches!(all[..], [(4, Event::Began { .. }), (10, Event::Act(Step::Free))]), "{all:?}");
    let all = play.run(60, 240.0, ALL);
    assert_eq!(all, [(43, Event::Act(Step::Back)), (48, Event::Nothing)]);
}

#[test]
fn other_reasons_for_long_frames_are_left_alone() {
    let s = Second { at: 0, ms: 240.0, draws: 6000.0, busy: Some(100.0), making: false };
    assert!(slow(&s, 53.0, 7400.0));
    for other in [
        Second { ms: 130.0, ..s },
        Second { ms: 99.0, ..s },
        Second { draws: 900.0, ..s },
        Second { draws: 3000.0, ..s },
        Second { draws: 16_000.0, ..s },
        Second { busy: Some(60.0), ..s },
        Second { busy: None, ..s },
        Second { making: true, ..s },
    ] {
        assert!(!slow(&other, 53.0, 7400.0), "{other:?}");
    }
    assert!(!slow(&Second { ms: 99.0, ..s }, 20.0, 7400.0));
}

#[test]
fn the_heap_goes_back_only_if_it_moved() {
    assert_eq!([(5_000, false, CARDS), (600_000, false, PCS), (600_000, true, ASKED)].map(|(m, l, h)| goes_back(Some(m), l, h)), [May::Yes; 3]);
    assert_eq!(goes_back(Some(600_000), false, ASKED), May::Later);
    assert_eq!([CARDS, NOT_TOLD].map(|heap| goes_back(Some(600_000), false, heap)), [May::No; 2]);
    assert_eq!([ASKED, CARDS, PCS, NOT_TOLD].map(|heap| goes_back(None, true, heap)), [May::No; 4]);
}

#[test]
fn it_is_on_unless_turned_off() {
    assert_eq!([None, Some(""), Some("1")].map(asked_of), [Asked::On; 3]);
    assert_eq!([Some("0"), Some("Off"), Some(" log ")].map(asked_of), [Asked::Off, Asked::Off, Asked::Log]);
}

#[test]
#[ignore = "reads the logs TEST_SLOW_LOGS names"]
fn recorded_sessions() {
    let after = |line: &str, what: &str| -> Option<f64> {
        let rest = line[..line.find(what)?].trim_end();
        rest[rest.rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |i| i + 1)..].parse().ok()
    };
    for path in std::env::var("TEST_SLOW_LOGS").expect("TEST_SLOW_LOGS").split(';') {
        let text = String::from_utf8_lossy(&std::fs::read(path).expect(path)).into_owned();
        let mut lines = Vec::new();
        for line in text.lines().filter(|l| l.contains(" ms/frame (") && l.contains("% busy")) {
            let time = &line[line.find('T').unwrap() + 1..];
            let clock: Vec<i64> = time[..8].split(':').map(|p| p.parse().unwrap()).collect();
            let at = clock[0] * 3600 + clock[1] * 60 + clock[2];
            let making = after(line, " being made)").unwrap_or(0.0);
            let of = |what| after(line, what).unwrap();
            lines.push((at, of(" ms/frame ("), of(" draws/frame"), if making > 0.0 { 0.0 } else { of("% busy") }));
        }
        let day = lines.first().map_or(0, |l| l.0);
        for l in &mut lines {
            l.0 = (l.0 - day).rem_euclid(86_400);
        }
        println!("{path}: {} lines", lines.len());
        for (at, event) in events(&lines, |_| May::Yes) {
            let t = (at + day) % 86_400;
            println!("  {:02}:{:02}:{:02} {event:?}", t / 3600, t / 60 % 60, t % 60);
        }
    }
}

#[test]
#[ignore = "requires a hardware D3D12 adapter"]
fn a_heap_of_targets_is_timed_while_they_are_written() {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::core::Interface;
    const BYTES: u64 = 64 << 20;
    let host = crate::host::host().expect("a D3D12 device");
    let device = &host.device;
    unsafe {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BYTES,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_NONE,
        };
        let mut heap: Option<ID3D12Heap> = None;
        device.CreateHeap(&desc, &mut heap).expect("a heap for all kinds");
        let heap = heap.unwrap();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 3840,
            Height: 2160,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut target: Option<ID3D12Resource> = None;
        device.CreatePlacedResource(&heap, 0, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target).unwrap();
        let target = target.unwrap();
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
        let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).unwrap();
        let view = views.GetCPUDescriptorHandleForHeapStart();
        device.CreateRenderTargetView(&target, None, view);
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).unwrap();
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).unwrap();
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &alloc, None).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let wait = |value: u64| {
            while fence.GetCompletedValue() < value {
                std::thread::yield_now();
            }
        };
        let colour = [0.25, 0.5, 0.75, 1.0];
        for _ in 0..200 {
            list.ClearRenderTargetView(view, &colour, None);
        }
        list.Close().unwrap();
        for i in 1..=20 {
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, i).unwrap();
            let (said, told) = read_at(host, Some((heap.clone(), BYTES)));
            println!("{said}");
            assert_ne!(told, Some(false));
            wait(i);
        }
        device.GetDeviceRemovedReason().unwrap();
        let mut out: Option<ID3D12Resource> = None;
        let row = (3840 * 4u64).next_multiple_of(256);
        let back = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let buffer = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..crate::poolheap::buffer_desc(row * 2160) };
        device.CreateCommittedResource(&back, D3D12_HEAP_FLAG_NONE, &buffer, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut out).unwrap();
        let out = out.unwrap();
        alloc.Reset().unwrap();
        list.Reset(&alloc, None).unwrap();
        list.ResourceBarrier(&[crate::host::transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&target),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&out),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: 3840, Height: 2160, Depth: 1, RowPitch: row as u32 },
                },
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        queue.Signal(&fence, 21).unwrap();
        wait(21);
        let mut at = std::ptr::null_mut();
        out.Map(0, None, Some(&mut at)).unwrap();
        let texels = std::slice::from_raw_parts(at as *const [u8; 4], (row / 4 * 2160) as usize);
        assert!(texels.iter().all(|t| *t == texels[0]) && texels[0][0].abs_diff(64) <= 1 && texels[0][3] == 255, "{:?}", texels[0]);
    }
}
