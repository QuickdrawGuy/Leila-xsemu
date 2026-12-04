#[cfg(windows)]
pub mod callhook;
#[cfg(windows)]
mod console_insn;
#[cfg(windows)]
pub mod cbv_align;
#[cfg(windows)]
mod crash;
#[cfg(windows)]
pub mod descriptor_sites;
#[cfg(windows)]
pub mod heap_sites;
pub mod frame_rate;
pub mod prepare;
#[cfg(any(windows, test))]
pub(crate) mod publish;
pub mod resolve;
pub mod scenes;
#[cfg(all(windows, feature = "diagnostics"))]
mod profile;
#[cfg(all(windows, any(test, feature = "diagnostics")))]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod sampler;
#[cfg(all(windows, feature = "diagnostics"))]
mod stacks;
#[cfg(windows)]
mod threads;
#[cfg(windows)]
mod thunks;
#[cfg(windows)]
mod tls;
pub mod detail;
pub mod leila_actions;
#[cfg(windows)]
pub mod save_capture;
#[cfg(windows)]
pub mod write_sites;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use crash::{
    locate, log_crash, log_crashes_to, note_title_output, report_crashes, report_unhandled,
};
#[cfg(all(windows, feature = "diagnostics"))]
pub use crash::save_on_crash;
pub use prepare::{PrepareError, PreparedImage, prepare};
pub use resolve::{ImportResolver, Provenance, Resolution};
#[cfg(all(windows, feature = "diagnostics"))]
pub use stacks::{dump_stacks, dump_stacks_on_schedule};
#[cfg(all(windows, feature = "diagnostics"))]
pub use profile::profile_on_schedule;
#[cfg(all(windows, feature = "diagnostics"))]
pub use sampler::sample_on_request;
#[cfg(windows)]
pub use threads::disable_thread_calls;
#[cfg(windows)]
pub use threads::exit_notices;
#[cfg(windows)]
pub use thunks::{UnimplementedPolicy, unimplemented_call_count};
#[cfg(windows)]
pub use windows::{
    BindReport, LoadedImage, MissingImport, SlotError, WithTitleDlls, load, load_title_dll,
    load_title_dlls,
};

pub const DLL_PROCESS_ATTACH: u32 = 1;
pub const DLL_PROCESS_DETACH: u32 = 0;
