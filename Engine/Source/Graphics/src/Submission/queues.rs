use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT,
};

pub(crate) const GRAPHICS: usize = 0;
pub(crate) const COMPUTE: usize = 1;

pub(crate) fn async_compute() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = leila_core::switch::on("LEILA_ASYNC_COMPUTE");
        let on = asked && !one() && crate::host::late();
        if asked && !on {
            tracing::warn!(
                one_queue = one(),
                gpu_timing = !crate::host::late(),
                "host queues: LEILA_ASYNC_COMPUTE asked for but off (LEILA_ONE_QUEUE or LEILA_GPU_TIMING)"
            );
        }
        tracing::info!(
            on,
            "host queues: the title's compute queues on a true D3D12 compute queue (LEILA_ASYNC_COMPUTE; off: a \
             second direct queue)"
        );
        on
    })
}

pub(crate) fn compute_now() -> bool {
    async_compute()
        && !GAVE_UP.load(std::sync::atomic::Ordering::Relaxed)
        && (tracked_features() || (!private_seen() && !private_features()))
}

pub(crate) fn tracked_features() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = leila_core::switch::on("LEILA_ASYNC_COMPUTE_FEATURES");
        let on = asked && async_compute();
        if asked && !on {
            tracing::warn!("host queues: LEILA_ASYNC_COMPUTE_FEATURES asked for but LEILA_ASYNC_COMPUTE is off");
        }
        if on {
            tracing::info!(
                "host queues: private feature resources tracked in the cross-queue order \
                 (LEILA_ASYNC_COMPUTE_FEATURES)"
            );
        }
        on
    })
}

static GAVE_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn give_up(what: std::fmt::Arguments) {
    if !GAVE_UP.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::error!(
            "async compute: a compute list was given {what}, which it cannot take; left out, and the title's compute \
             lists are direct lists from here on (LEILA_ASYNC_COMPUTE)"
        );
    }
}

static PRIVATE_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn private_use(active: bool) -> bool {
    if active && !private_seen() && !tracked_features() {
        PRIVATE_SEEN.store(true, std::sync::atomic::Ordering::Release);
    }
    active
}

pub(crate) fn private_seen() -> bool {
    PRIVATE_SEEN.load(std::sync::atomic::Ordering::Acquire)
}

fn private_features() -> bool {
    let streamline_fg = private_use((crate::slfg::live() && crate::dlssfg::asked_count() != 0) || crate::xefg::latency());
    private_features_from(
        crate::rr::ready(),
        crate::dlssfg::running().is_some(),
        crate::frame_warp::enabled(),
        crate::ray_regen::active() || crate::smooth_reflections::active(),
        streamline_fg,
    )
}

fn private_features_from(rr: bool, frame_generation: bool, frame_warp: bool, ray_regen: bool, streamline_fg: bool) -> bool {
    rr || frame_generation || frame_warp || ray_regen || streamline_fg
}

pub(crate) fn compute_type() -> D3D12_COMMAND_LIST_TYPE {
    if async_compute() { D3D12_COMMAND_LIST_TYPE_COMPUTE } else { D3D12_COMMAND_LIST_TYPE_DIRECT }
}

pub(crate) fn compute_lists(kind: u32) -> bool {
    kind == 2 && compute_now()
}

pub(crate) fn allocator_kind(compute: bool) -> usize {
    if compute { crate::allocators::COMPUTE } else { crate::allocators::DIRECT }
}

pub(crate) fn for_kind(kind: u32) -> usize {
    if kind == 2 && !one() { COMPUTE } else { GRAPHICS }
}

fn parse_one_queue(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.trim() == "1")
}

fn one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_one_queue(std::env::var("LEILA_ONE_QUEUE").ok().as_deref());
        if on {
            tracing::info!("host queues: one (LEILA_ONE_QUEUE=1); the title's compute queues' submissions run on the graphics host queue");
        }
        on
    })
}

pub(crate) const fn other(queue: usize) -> usize {
    1 - queue
}

pub(crate) fn name(queue: usize) -> &'static str {
    if queue == COMPUTE { "compute" } else { "graphics" }
}

pub(crate) const WHY_TITLE: usize = 0;
pub(crate) const WHY_SHARED: usize = 1;
pub(crate) const WHY_SEND: usize = 2;
pub(crate) const WHY_UNTOLD: usize = 3;
pub(crate) const WHY_SETUP: usize = 4;
pub(crate) const WHY_FETCH: usize = 5;
#[cfg(feature = "diagnostics")]
const WHYS: usize = 6;

#[cfg(feature = "diagnostics")]
static COUNTS: [[std::sync::atomic::AtomicU64; 3 + WHYS]; 2] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3 + WHYS] }; 2];
#[cfg(feature = "diagnostics")]
static UNTOLD: [[std::sync::atomic::AtomicU64; 2]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 2];
#[cfg(feature = "diagnostics")]
static UNTOLD_SENDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

pub(crate) const SEND_READBACK: usize = 0;
pub(crate) const SEND_EVENT_TEXTURES: usize = 1;
pub(crate) const SEND_MIP_HANDLES: usize = 2;
pub(crate) const SEND_OBJECT_TEXTURES: usize = 3;
pub(crate) const SEND_COPIES: usize = 4;
pub(crate) const SEND_TILES: usize = 5;

#[cfg(feature = "diagnostics")]
static UNORDERED: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];
#[cfg(feature = "diagnostics")]
static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static REPEATS: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];

pub(crate) fn repeated(queue: usize, syncs: bool, worked: bool) {
    #[cfg(feature = "diagnostics")]
    for (i, on) in [true, syncs, worked].into_iter().enumerate() {
        if on {
            REPEATS[queue][i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, syncs, worked);
}

#[cfg(feature = "diagnostics")]
fn count(queue: usize, at: usize) {
    COUNTS[queue][at].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn submitted(queue: usize) {
    #[cfg(feature = "diagnostics")]
    count(queue, 0);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

pub(crate) fn sent(queue: usize, beside: bool) {
    #[cfg(feature = "diagnostics")]
    {
        count(queue, 1);
        if beside {
            count(queue, 2);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, beside);
}

pub(crate) fn waited(queue: usize, why: usize) {
    #[cfg(feature = "diagnostics")]
    count(queue, 3 + why);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, why);
}

pub(crate) fn untold_textures(queue: usize, found: [u32; 2], waited: bool) {
    #[cfg(feature = "diagnostics")]
    if waited {
        for (c, n) in UNTOLD[queue].iter().zip(found) {
            c.fetch_add(u64::from(n), std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, found, waited);
}

pub(crate) fn untold_send(kind: usize) {
    #[cfg(feature = "diagnostics")]
    UNTOLD_SENDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = kind;
}

pub(crate) fn settled() {
    #[cfg(feature = "diagnostics")]
    SETTLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn unordered(queue: usize, pairs: [u64; 3]) {
    #[cfg(feature = "diagnostics")]
    for (c, n) in UNORDERED[queue].iter().zip(pairs) {
        c.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, pairs);
}

pub(crate) const WRITE_VALUE32: usize = 0;
pub(crate) const WRITE_VALUE64: usize = 1;
pub(crate) const WRITE_GPU_CLOCK: usize = 2;
pub(crate) const WRITE_SYSTEM_CLOCK: usize = 3;
pub(crate) const WRITE_WAITED: usize = 4;
pub(crate) const WRITE_ENDED: usize = 5;
pub(crate) const WRITE_JOINED: usize = 6;
pub(crate) const WRITE_NO_LIST: usize = 7;

#[cfg(feature = "diagnostics")]
static WRITES: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];

pub(crate) fn write(what: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[what].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = what;
}

pub(crate) fn marked(queue: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[8 + queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

pub(crate) fn met_at(early: bool) {
    #[cfg(feature = "diagnostics")]
    WRITES[if early { 10 } else { 11 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = early;
}

#[cfg(feature = "diagnostics")]
fn writes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let w = WRITES.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  bottom-of-pipe writes of the title per frame: values of 32 bits {:.1}, of 64 bits {:.1}, the GPU clock \
         {:.1}, the system clock {:.1}; of the values, {:.1} at memory a value wait has named: their host list \
         ended there {:.1}, joined to the host list before with nothing between {:.1}, left to their flight's end \
         for want of a host list {:.1}; groups the submissions were sent in beyond one each (an \
         ExecuteCommandLists and a fence signal each): graphics {:.1}, compute {:.1}; waits for memory values met \
         by a flight's write: from a mark before the flight's end {:.1}, from its end {:.1}",
        w[WRITE_VALUE32],
        w[WRITE_VALUE64],
        w[WRITE_GPU_CLOCK],
        w[WRITE_SYSTEM_CLOCK],
        w[WRITE_WAITED],
        w[WRITE_ENDED],
        w[WRITE_JOINED],
        w[WRITE_NO_LIST],
        w[8 + GRAPHICS],
        w[8 + COMPUTE],
        w[10],
        w[11],
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    writes_line(frames);
    use std::sync::atomic::Ordering::Relaxed;
    let c = COUNTS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let u = UNORDERED.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let settled = SETTLED.swap(0, Relaxed) as f64 / frames;
    let r = REPEATS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let (g, k) = (&c[GRAPHICS], &c[COMPUTE]);
    let why = |q: &[f64; 3 + WHYS], why: usize| q[3 + why];
    let t = UNTOLD.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let sends = UNTOLD_SENDS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let untold = |q: usize| {
        format!(
            "{:.1} textures of the submissions told to wait by theirs, taken to a copy layout for a copy back and not \
             written, {:.1} of the flights they were told to wait for, taken to a copy layout for a copy back behind \
             the flight and not named by the submission",
            t[q][0], t[q][1]
        )
    };
    let (untold_g, untold_k) = (untold(GRAPHICS), untold(COMPUTE));
    tracing::debug!(
        "  host queues per frame: graphics {:.1} submissions prepared, {:.1} sent with their lists, {:.1} of them \
         with compute work on the card they were not told to wait for; {:.1} waits for compute flights (the title's \
         value waits {:.1}, a texture or range both touch {:.1}, a send touching what a flight names {:.1}, could \
         not tell {:.1} ({untold_g}; of the waits, asked by the layer's sends: {:.1} readback objects' bytes, {:.1} \
         the texture events' uploads, {:.1} the mip handles' copies, {:.1} uploads into texture objects, {:.1} sends \
         to copies in the card's memory and card copies, {:.1} tile mappings taken out), a title list's wait for \
         earlier work {:.1}); {settled:.1} settles with compute flights in the air; compute {:.1} prepared, {:.1} \
         sent, {:.1} of them with graphics work on the card they were not told to wait for; {:.1} waits for the \
         graphics queue, each by what asked the furthest (the title's value waits {:.1}, the sends ahead of them \
         {:.1}, a texture or range both touch {:.1}, could not tell {:.1} ({untold_k}), a title list's wait for earlier work {:.1}, the relay's fetch of card \
         copies' pieces {:.1}); title lists submitted again with no reset since: graphics {:.1} ({:.1} with a wait \
         for earlier work, {:.1} whose first submission did other work, not run again), compute {:.1} ({:.1}, \
         {:.1}); pairs the title's waits leave unordered, one writing what the other touches (0 if the title's \
         fences order all it shares between its queues; the layer orders those it sees): a graphics submission \
         against compute flights {:.1} by textures, {:.1} by ranges of host copies, a compute submission against \
         graphics flights {:.1}, {:.1}; such pairs that both name a copy of memory the GPU owns or a buffer object \
         (reads and writes not told apart; the layer does nothing to those in a list and leaves them to the \
         title's fences): {:.1}, {:.1}",
        g[0],
        g[1],
        g[2],
        g[3..].iter().sum::<f64>(),
        why(g, WHY_TITLE),
        why(g, WHY_SHARED),
        why(g, WHY_SEND),
        why(g, WHY_UNTOLD),
        sends[SEND_READBACK],
        sends[SEND_EVENT_TEXTURES],
        sends[SEND_MIP_HANDLES],
        sends[SEND_OBJECT_TEXTURES],
        sends[SEND_COPIES],
        sends[SEND_TILES],
        why(g, WHY_SETUP),
        k[0],
        k[1],
        k[2],
        k[3..].iter().sum::<f64>(),
        why(k, WHY_TITLE),
        why(k, WHY_SEND),
        why(k, WHY_SHARED),
        why(k, WHY_UNTOLD),
        why(k, WHY_SETUP),
        why(k, WHY_FETCH),
        r[GRAPHICS][0],
        r[GRAPHICS][1],
        r[GRAPHICS][2],
        r[COMPUTE][0],
        r[COMPUTE][1],
        r[COMPUTE][2],
        u[GRAPHICS][0],
        u[GRAPHICS][1],
        u[COMPUTE][0],
        u[COMPUTE][1],
        u[GRAPHICS][2],
        u[COMPUTE][2],
    );
}

#[cfg(test)]
mod tests {
    use super::parse_one_queue;

    #[test]
    fn one_queue_flag_trims_environment_whitespace() {
        assert!(parse_one_queue(Some("1")));
        assert!(parse_one_queue(Some(" 1 \r\n")));
        assert!(!parse_one_queue(None));
        assert!(!parse_one_queue(Some("0 ")));
        assert!(!parse_one_queue(Some("true")));
    }

    #[test]
    fn gpu_timing_keeps_async_compute_off() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "gpu_timing_keeps_async_compute_off",
            &[("LEILA_ASYNC_COMPUTE", "1"), ("LEILA_GPU_TIMING", "1")],
            || {
                assert!(!crate::host::late());
                assert!(!super::async_compute());
                assert_eq!(super::compute_type(), windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT);
            },
        );
    }

    #[test]
    fn async_compute_is_on_when_asked_without_timing() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "async_compute_is_on_when_asked_without_timing",
            &[("LEILA_ASYNC_COMPUTE", "1"), ("LEILA_GPU_TIMING", "0")],
            || assert!(super::async_compute()),
        );
    }

    #[test]
    fn async_compute_features_track_with_async_compute() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "async_compute_features_track_with_async_compute",
            &[
                ("LEILA_ASYNC_COMPUTE", "1"),
                ("LEILA_GPU_TIMING", "0"),
                ("LEILA_ONE_QUEUE", "0"),
                ("LEILA_ASYNC_COMPUTE_FEATURES", "1"),
            ],
            || {
                assert!(super::async_compute());
                assert!(super::tracked_features());
                assert!(super::compute_now());
            },
        );
    }

    #[test]
    fn async_compute_features_need_async_compute() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "async_compute_features_need_async_compute",
            &[("LEILA_ASYNC_COMPUTE", "0"), ("LEILA_ASYNC_COMPUTE_FEATURES", "1")],
            || {
                assert!(!super::async_compute());
                assert!(!super::tracked_features());
            },
        );
    }

    #[test]
    fn streamline_frame_generation_counts_as_a_private_feature() {
        use super::private_features_from;
        let f = private_features_from;
        assert!(!f(false, false, false, false, false));
        assert!(f(false, false, false, false, true), "Streamline frame generation");
        assert!(f(true, false, false, false, false), "Ray Reconstruction");
        assert!(f(false, true, false, false, false), "frame generation");
        assert!(f(false, false, true, false, false), "Frame Warp");
        assert!(f(false, false, false, true, false), "FSR Ray Regeneration");
    }
}
