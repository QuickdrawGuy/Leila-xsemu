#[path = "Submission/submitzones.rs"]
mod submitzones;
#[path = "Descriptors/cardtable.rs"]
mod cardtable;
#[path = "Device/cardpick.rs"]
pub mod cardpick;
#[path = "Diagnostics/compare.rs"]
pub mod compare;
#[path = "Memory/carduploads.rs"]
mod carduploads;
#[path = "Memory/cardhome.rs"]
mod cardhome;
#[path = "Memory/cardwindow.rs"]
mod cardwindow;
#[path = "Submission/submitahead.rs"]
mod submitahead;
#[path = "Submission/feed.rs"]
mod feed;
#[path = "Profiling/gapcount.rs"]
mod gapcount;
#[path = "Submission/waits.rs"]
mod waits;
#[path = "Device/clear.rs"]
pub mod clear;
#[path = "Profiling/flip.rs"]
pub mod flip;
#[path = "Profiling/ablate/ablate.rs"]
mod ablate;
#[path = "Pacing/hitch.rs"]
pub mod hitch;
#[path = "Pacing/framewaits.rs"]
pub mod framewaits;
#[path = "Interface/modmenu/mod.rs"]
pub mod modmenu;
#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "Device/affinity.rs"]
mod affinity;
#[cfg(all(windows, target_arch = "x86_64"))]
pub use affinity::set_preload_cores;
#[cfg(feature = "aftermath")]
#[path = "Diagnostics/aftermath.rs"]
mod aftermath;
#[path = "Pacing/antilag.rs"]
pub mod antilag;
#[path = "Profiling/dispatch_log.rs"]
mod dispatch_log;
#[path = "Submission/allocators.rs"]
mod allocators;
#[path = "Device/arc_lists.rs"]
mod arc_lists;
#[path = "Diagnostics/askwhy.rs"]
mod askwhy;
#[path = "Textures/texheap.rs"]
mod texheap;
#[path = "Submission/barriers/barriers.rs"]
mod barriers;
#[path = "Descriptors/byteviews.rs"]
mod byteviews;
#[path = "Device/caps.rs"]
mod caps;
#[path = "Profiling/pix/mod.rs"]
mod pix;
#[path = "Profiling/made.rs"]
mod made;
#[path = "Heaps/heaps.rs"]
mod heaps;
#[path = "Heaps/sparse.rs"]
mod sparse;
#[path = "Memory/cardmem/cardmem.rs"]
pub mod cardmem;
#[path = "Memory/cardpace.rs"]
pub mod cardpace;
#[path = "Memory/cardpack.rs"]
mod cardpack;
#[path = "Memory/cardrest.rs"]
mod cardrest;
#[path = "Memory/cardroom.rs"]
mod cardroom;
#[path = "Memory/cardslow.rs"]
mod cardslow;
#[path = "Memory/hostmem.rs"]
mod hostmem;
#[path = "Heaps/poolheap.rs"]
mod poolheap;
#[path = "Device/afterreset.rs"]
pub mod afterreset;
#[path = "Heaps/placedrt.rs"]
mod placedrt;
#[path = "Heaps/ownedslab.rs"]
mod ownedslab;
#[path = "HostCopies/copyheaps.rs"]
mod copyheaps;
#[path = "Heaps/heapfeed/heapfeed.rs"]
pub mod heapfeed;
#[path = "Heaps/inplace.rs"]
pub mod inplace;
#[cfg(feature = "diagnostics")]
#[path = "Profiling/passes.rs"]
mod passes;
#[path = "Textures/pager/pager.rs"]
pub mod pager;
#[path = "Textures/pieces.rs"]
pub mod pieces;
#[path = "Textures/mips.rs"]
pub mod mips;
#[path = "Textures/detile_gpu.rs"]
mod detile_gpu;
#[path = "Heaps/bufobj/bufobj.rs"]
mod bufobj;
#[path = "Descriptors/slotfree.rs"]
pub mod slotfree;
#[path = "Diagnostics/shows.rs"]
mod shows;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/tableslots.rs"]
pub mod tableslots;
#[path = "RayTracing/bvh.rs"]
pub mod bvh;
#[path = "Upscaling/dlss/dlss.rs"]
pub mod dlss;
#[path = "FrameGeneration/dlssfg.rs"]
pub mod dlssfg;
#[path = "Upscaling/nr.rs"]
pub mod nr;
#[path = "FrameGeneration/frame_warp/frame_warp.rs"]
pub mod frame_warp;
#[path = "FrameGeneration/latewarp/latewarp.rs"]
pub(crate) mod latewarp;
#[path = "RayTracing/rr/rr.rs"]
pub mod rr;
#[path = "RayTracing/rrraw/rrraw.rs"]
pub mod rrraw;
#[path = "Present/present_queue.rs"]
mod present_queue;
#[path = "Pacing/present_pace.rs"]
mod present_pace;
#[path = "Pacing/present_latency.rs"]
mod present_latency;
#[path = "Draw/dof.rs"]
pub mod dof;
#[path = "FrameGeneration/mfg.rs"]
pub mod mfg;
#[path = "Upscaling/mip_bias.rs"]
mod mip_bias;
#[path = "FrameGeneration/slfg/slfg.rs"]
pub mod slfg;
#[path = "RayTracing/smooth_reflections/smooth_reflections.rs"]
pub mod smooth_reflections;
#[path = "Upscaling/ffx.rs"]
pub mod ffx;
#[path = "Upscaling/fsr.rs"]
pub mod fsr;
#[path = "Upscaling/xess.rs"]
pub mod xess;
#[path = "FrameGeneration/xefg/xefg.rs"]
mod xefg;
#[path = "FrameGeneration/fgwake.rs"]
mod fgwake;
#[path = "FrameGeneration/fsrfg.rs"]
mod fsrfg;
#[path = "FrameGeneration/fsrmulti.rs"]
mod fsrmulti;
#[path = "FrameGeneration/mvfg.rs"]
mod mvfg;
#[path = "RayTracing/ray_regen.rs"]
pub mod ray_regen;
#[path = "RayTracing/reflection.rs"]
mod reflection;
#[path = "Present/capture.rs"]
pub mod capture;
#[path = "Device/console.rs"]
pub mod console;
#[path = "HostCopies/copyback/copyback.rs"]
pub mod copyback;
#[path = "Draw/cullfirst.rs"]
mod cullfirst;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/constcheck.rs"]
mod constcheck;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/passrec.rs"]
pub mod passrec;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/copystat.rs"]
mod copystat;
#[cfg(feature = "diagnostics")]
pub use copystat::Counting;
#[path = "Descriptors/descriptor/descriptor.rs"]
pub mod descriptor;
#[path = "Device/device.rs"]
pub mod device;
#[path = "Draw/draw.rs"]
mod draw;
#[path = "Device/drivercache.rs"]
mod drivercache;
#[path = "Pipelines/root_srv.rs"]
mod root_srv;
#[path = "Device/perf_flags.rs"]
mod perf_flags;
pub use perf_flags::opt_fence_wait;
#[path = "Device/dxgi.rs"]
pub mod dxgi;
#[path = "Submission/fence.rs"]
pub mod fence;
#[path = "Pacing/frame.rs"]
pub mod frame;
#[path = "HostCopies/finals.rs"]
mod finals;
#[path = "Profiling/cardzones.rs"]
pub mod cardzones;
#[path = "Diagnostics/drawstat.rs"]
mod drawstat;
#[path = "Submission/fillclose.rs"]
mod fillclose;
#[path = "Descriptors/formatviews.rs"]
mod formatviews;
#[path = "Draw/hairtables.rs"]
mod hairtables;
#[path = "Descriptors/halves.rs"]
mod halves;
#[path = "Present/hdr.rs"]
pub mod hdr;
#[path = "Present/hudless.rs"]
pub(crate) mod hudless;
#[path = "Device/host/host.rs"]
mod host;
#[path = "Device/nvapi.rs"]
pub mod nvapi;
#[path = "Draw/indirect.rs"]
mod indirect;
#[path = "Profiling/lab.rs"]
mod lab;
#[path = "Submission/list/list.rs"]
pub mod list;
#[cfg(feature = "diagnostics")]
#[path = "Profiling/loopreport.rs"]
mod loopreport;
#[path = "Device/object.rs"]
pub mod object;
#[path = "Interface/overlay/overlay.rs"]
pub mod overlay;
#[path = "Present/output_mode.rs"]
mod output_mode;
#[path = "Memory/pagetable.rs"]
mod pagetable;
#[path = "Present/photo.rs"]
pub mod photo;
#[path = "Pipelines/pipeline/pipeline.rs"]
pub mod pipeline;
#[path = "Draw/primitive.rs"]
mod primitive;
#[path = "Draw/query.rs"]
pub mod query;
#[path = "Submission/queue.rs"]
pub mod queue;
#[path = "Submission/rank.rs"]
pub mod rank;
#[path = "Submission/queues.rs"]
mod queues;
#[path = "Pacing/reflex.rs"]
pub mod reflex;
#[path = "Memory/regions.rs"]
pub mod regions;
#[path = "Memory/releases.rs"]
pub mod releases;
#[path = "Memory/evict.rs"]
mod evict;
#[path = "Memory/residency.rs"]
mod residency;
#[path = "Heaps/resource.rs"]
pub mod resource;
#[path = "Pipelines/root.rs"]
pub mod root;
#[path = "Pipelines/rootsize.rs"]
pub mod rootsize;
#[path = "RayTracing/rt/rt.rs"]
mod rt;
#[path = "Descriptors/sampler.rs"]
mod sampler;
pub mod shader_cache;
#[path = "Pipelines/shader_replace/shader_replace.rs"]
pub mod shader_replace;
#[path = "Upscaling/sharpen.rs"]
pub mod sharpen;
#[path = "Draw/vrs.rs"]
pub mod vrs;
#[path = "Memory/memory.rs"]
mod memory;
#[path = "HostCopies/shadow/shadow.rs"]
mod shadow;
#[path = "Memory/safecopy.rs"]
mod safecopy;
#[path = "Memory/simdbytes.rs"]
mod simdbytes;
#[path = "HostCopies/uploadcopy.rs"]
mod uploadcopy;
#[path = "HostCopies/uploadretry.rs"]
mod uploadretry;
#[path = "Diagnostics/faultlog.rs"]
mod faultlog;
#[path = "Heaps/staging.rs"]
mod staging;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/nullviews.rs"]
mod nullviews;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/skinstat.rs"]
mod skinstat;
#[path = "Submission/signature.rs"]
pub mod signature;
#[path = "Textures/texevents.rs"]
pub mod texevents;
#[path = "Textures/texjobs.rs"]
pub mod texjobs;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/pickwatch.rs"]
mod pickwatch;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/texlevels.rs"]
mod texlevels;
#[path = "Device/tdr.rs"]
mod tdr;
#[path = "Profiling/traffic.rs"]
mod traffic;
#[path = "Submission/lightwaits.rs"]
mod lightwaits;
#[path = "Submission/listahead.rs"]
mod listahead;
#[path = "Draw/nativedraws.rs"]
pub mod nativedraws;
#[path = "Submission/nativerecord.rs"]
mod nativerecord;
#[path = "Submission/listbinds.rs"]
mod listbinds;
#[path = "Draw/meshlean/meshlean.rs"]
mod meshlean;
#[path = "Memory/ownmem.rs"]
mod ownmem;
#[path = "Textures/texture.rs"]
mod texture;
#[path = "Memory/titleviews.rs"]
mod titleviews;
#[path = "Present/planes.rs"]
pub mod planes;
#[path = "Profiling/stall.rs"]
mod stall;
#[path = "Heaps/storagelean/storagelean.rs"]
pub mod storagelean;
#[path = "Textures/streamed.rs"]
pub mod streamed;
#[path = "Descriptors/tablefill.rs"]
pub mod tablefill;
#[path = "Diagnostics/tally.rs"]
mod tally;
#[path = "Profiling/vmcalls.rs"]
mod vmcalls;
#[path = "HostCopies/watch.rs"]
mod watch;
#[path = "Heaps/wcheap.rs"]
pub mod wcheap;
#[path = "Heaps/wcdemand.rs"]
pub mod wcdemand;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/writers.rs"]
mod writers;

pub use host::{
    WindowMessageHandler, alt_enter, dispatch_presenter_message, draws_per_frame, high_performance_adapter_vram_mb, on_alt_enter,
    on_every_report, on_failure, on_frame_thread, on_placement_line, on_recording_thread, on_presenter_message, on_report,
    set_borderless, title_window_made, variable_refresh,
};
pub use output_mode::{set_default_present_cap, set_present_size};
pub use pipeline::host::shadow_coverage_offered;
pub use cardwindow::hint as card_way_hint;
pub use host::{card_writes_offered, full_window_helps, nvidia_card, radeon_card, whole_card_written};
pub use latewarp::file_found as frame_warp_file;
pub use sparse::geometry_whole_offered;
pub use rt::{allow_no_ray_tracing, host_inline_rt, inline_rt_switched_off, turn_off_inline_rt};
pub use hostmem::title_wc_heap;
pub use titleviews::title_memory_view;
pub fn mapping_call<T>(unmap: bool, f: impl FnOnce() -> T) -> T {
    let _zone = if unmap {
        leila_tracy::zone!("title memory: unmap a view")
    } else {
        leila_tracy::zone!("title memory: map a view")
    };
    vmcalls::timed(f, |_| if unmap { vmcalls::Vm::Unmap } else { vmcalls::Vm::Map })
}
#[derive(Clone, Copy)]
pub enum MappingCall {
    Split,
}
pub fn mapping_call_of<T>(kind: MappingCall, f: impl FnOnce() -> T, ok: impl FnOnce(&T) -> bool) -> T {
    let _zone = match kind {
        MappingCall::Split => leila_tracy::zone!("title memory: split a placeholder"),
    };
    vmcalls::timed(f, |r| match kind {
        MappingCall::Split if ok(r) => vmcalls::Vm::Split,
        MappingCall::Split => vmcalls::Vm::SplitFailed,
    })
}
pub fn mapping_note(what: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_note(what, n);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (what, n);
}
#[derive(Clone, Copy)]
pub enum MappingOrigin {
    Scatter,
    Title { at: usize, image: usize },
}
pub fn mapping_change(origin: MappingOrigin, map: bool, pages: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_change(origin, map, pages);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (origin, map, pages);
}
pub use watch::{
    ViewShort, kernel_write_begins, kernel_writes_later, kernel_wrote, title_memory_reading, title_memory_remapped,
    title_memory_remapping,
    title_memory_view_again, title_memory_view_call, title_memory_view_cut, title_memory_view_short,
};

#[path = "Present/hud_layout.rs"]
pub mod hud_layout;
