#[path = "Patching/console_insn/console_insn.rs"]
mod console_insn;
#[path = "Diagnostics/crash.rs"]
mod crash;
#[path = "Patching/detour.rs"]
mod detour;
#[path = "Gameplay/gone_objects.rs"]
mod gone_objects;
#[path = "Patching/hooks.rs"]
mod hooks;
#[path = "Image/prepare.rs"]
pub mod prepare;
#[path = "Gameplay/ps5_rumble.rs"]
pub mod ps5_rumble;
#[path = "Patching/after.rs"]
mod after;
#[path = "Patching/callhook.rs"]
pub mod callhook;
#[path = "Gameplay/leila_actions/leila_actions.rs"]
pub mod leila_actions;
#[path = "Image/relocate.rs"]
mod relocate;
#[path = "Patching/replay.rs"]
mod replay;
#[path = "Image/resolve.rs"]
pub mod resolve;
#[path = "Diagnostics/stacks.rs"]
mod stacks;
#[path = "Image/threads.rs"]
mod threads;
#[path = "Image/thunks.rs"]
mod thunks;
#[path = "Image/tls.rs"]
mod tls;
#[cfg(feature = "diagnostics")]
#[path = "Diagnostics/tls_watch.rs"]
mod tls_watch;
#[path = "Gameplay/title_waits.rs"]
mod title_waits;
#[path = "Gameplay/vehicle_notch.rs"]
pub mod vehicle_notch;
#[path = "Image/windows.rs"]
mod windows;

pub use console_insn::zero_loops_fault;
pub use crash::{
    last_line, locate, log_crash, log_crashes_to, note_title_output, report_crashes, report_unhandled,
};
pub use after::call_after;
pub use detour::{DetourError, call_site, call_stub, detour, near_data, patch, replace};
pub use prepare::{PrepareError, PreparedImage, prepare, prepare_owned};
pub use relocate::{MoveError, Moved, function_ends, move_data};
pub use replay::{MAX_ADDED, detour_found, replay_bytes, replay_dirty, replay_for, replay_install, replayed};
pub use hooks::{watchdog_heartbeat, watchdog_quit_flag};
pub use resolve::{ImportResolver, Provenance, Resolution};
pub use stacks::{dump_stacks, dump_stacks_on_schedule, profile_on_schedule, stack_of};
pub use threads::disable_thread_calls;
pub use thunks::UnimplementedPolicy;
pub use gone_objects::answer_gone_objects;
pub use title_waits::wait_at_title_breaks;
pub use tls::title_tls_index;
#[cfg(feature = "diagnostics")]
pub use tls_watch::{TlsWatchCounts, tls_watch_counts};
pub use windows::{
    BindReport, LoadedImage, MissingImport, SlotError, WithTitleDlls, load, load_title_dll,
    load_title_dlls,
};

pub const DLL_PROCESS_ATTACH: u32 = 1;
pub const DLL_PROCESS_DETACH: u32 = 0;
