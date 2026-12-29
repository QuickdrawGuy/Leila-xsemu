#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

#[path = "Input/firstperson.rs"]
pub mod firstperson;
#[path = "SystemApi/host.rs"]
mod host;
#[path = "Fixes/joinwake.rs"]
pub mod joinwake;
#[path = "Input/mousehook.rs"]
pub mod mousehook;
#[path = "SystemApi/modules/mod.rs"]
pub mod modules;
#[path = "Input/inputnames.rs"]
pub mod inputnames;
#[path = "Fixes/population.rs"]
pub mod population;
#[path = "SystemApi/registry.rs"]
mod registry;
#[path = "Fixes/rainrange.rs"]
pub mod rainrange;
#[path = "Fixes/rr_boot.rs"]
pub mod rr_boot;
#[path = "Fixes/rr_raw.rs"]
pub mod rr_raw;
#[path = "SystemApi/runtime.rs"]
pub mod runtime;
#[path = "Fixes/rtultra.rs"]
pub mod rtultra;
#[path = "Input/mapmouse.rs"]
pub mod mapmouse;
#[path = "Fixes/scriptevents.rs"]
pub mod scriptevents;
#[path = "Config/settings/settings.rs"]
pub mod settings;
#[path = "Fixes/spatial_fallback.rs"]
pub mod spatial_fallback;
#[path = "Fixes/sound_choice.rs"]
pub mod sound_choice;
#[path = "Input/vehicle.rs"]
pub mod vehicle;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use leila_gpu::bvh;
pub use leila_gpu::modmenu;
pub use leila_gpu::cardmem;
pub use leila_gpu::cardzones;
pub use leila_gpu::dlss;
pub use leila_gpu::dlssfg;
pub use leila_gpu::mfg;
pub use leila_gpu::ffx;
pub use leila_gpu::fsr;
pub use leila_gpu::xess;
pub use leila_gpu::ray_regen;
pub use leila_gpu::sharpen;
pub use leila_gpu::slfg;
pub use leila_gpu::console;
pub use leila_gpu::copyback;
pub use leila_gpu::descriptor::translate_as_host;
pub use leila_gpu::reflex;
pub use leila_gpu::antilag;
pub use leila_gpu::{fence::wait_on_address, opt_fence_wait};
pub use modules::xmem::alias_pool_pages;
pub use leila_gpu::title_wc_heap;
pub use leila_gpu::wcdemand;
pub use leila_gpu::descriptor::view_slot_freed;
pub use leila_gpu::descriptor::view_slot_freeing;
pub use leila_gpu::heapfeed;
pub use leila_gpu::mips;
pub use leila_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use leila_gpu::tableslots;
pub use leila_gpu::rootsize;
pub use leila_gpu::pager;
pub use leila_gpu::pieces;
pub use leila_gpu::streamed;
pub use leila_gpu::nativedraws;
pub use leila_gpu::tablefill;
pub use leila_gpu::list::thin_drain;
pub use leila_gpu::texevents;
pub use leila_gpu::texjobs;
pub use leila_gpu::wcheap;

use leila_loader::{ImportResolver, Provenance, Resolution};
use leila_pe::ImportSymbol;

#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

pub(crate) fn hook_return_lost(hook: &str) -> ! {
    let text = hook_return_lost_text(hook, std::thread::current().name());
    tracing::error!("{text}");
    leila_loader::log_crash(&text);
    std::process::abort();
}

fn hook_return_lost_text(hook: &str, thread: Option<&str>) -> String {
    format!(
        "leila: {hook} returned on thread {} with no call of it pending (its return address is lost); ending",
        thread.unwrap_or("?")
    )
}

#[cfg(test)]
mod hook_return_lost_tests {
    #[test]
    fn the_crash_log_names_the_hook_and_the_thread() {
        let text = super::hook_return_lost_text("the map camera hook", Some("title 7"));
        assert!(
            text.starts_with("leila: the map camera hook returned on thread title 7 "),
            "{text}"
        );
        assert!(super::hook_return_lost_text("x", None).contains("thread ?"));
    }
}
