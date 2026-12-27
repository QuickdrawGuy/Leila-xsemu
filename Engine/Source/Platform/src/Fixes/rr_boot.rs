use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use leila_gpu::rrraw::{ArmReport, TitleMode};

struct Site {
    name: &'static str,
    rva: usize,
    stock: &'static [u8],
    raw: &'static [u8],
}

const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

static SITES: [Site; 7] = [
    Site {
        name: "upscale_store",
        rva: 0x015E_B674,
        stock: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
        raw: &[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0x00],
    },
    Site {
        name: "spatial_store",
        rva: 0x01EE_D726,
        stock: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
        raw: &[0x31, 0xc9, 0x0f, 0x1f, 0x40, 0x00],
    },
    Site {
        name: "cut_each_frame",
        rva: 0x0022_AF09,
        stock: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
        raw: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
    },
    Site { name: "grid_low", rva: 0x06B4_D780, stock: HALF_GRID, raw: FULL_GRID },
    Site { name: "grid_medium", rva: 0x06B4_D880, stock: HALF_GRID, raw: FULL_GRID },
    Site { name: "grid_high", rva: 0x06B4_D980, stock: HALF_GRID, raw: FULL_GRID },
    Site { name: "no_screen_space", rva: 0x0359_2879, stock: &[0x0f, 0x93, 0xc0], raw: &[0xb0, 0x00, 0x90] },
];

const SPATIAL_SKIPPED: &[u8] = &[0xb9, 0x00, 0x00, 0x00, 0x00, 0x90];

fn to_place(site: &Site, found: &[u8]) -> Option<bool> {
    if found == site.stock {
        Some(true)
    } else if found == site.raw || (site.name == "spatial_store" && found == SPATIAL_SKIPPED) {
        Some(false)
    } else {
        None
    }
}

static ARMED: AtomicBool = AtomicBool::new(false);

pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

pub fn status() -> String {
    let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_default();
    leila_core::i18n::text(status_of(armed(), leila_gpu::rr::running() && !leila_gpu::rrraw::boot_failing(), refused)).to_owned()
}

static REFUSED: Mutex<Option<&'static str>> = Mutex::new(None);

fn status_of(armed: bool, reconstruction: bool, refused: &str) -> &'static str {
    match (armed, reconstruction, refused) {
        (true, true, _) => "status.raw_reflections_on",
        (true, false, _) => "status.raw_reflections_stopped",
        (false, _, "no_ray_tracing") => "status.raw_reflections_no_rays",
        (false, _, "site_mismatch" | "patch_failed" | "other_build") => "status.raw_reflections_build",
        (false, _, _) => "status.raw_reflections_off",
    }
}

fn refuse(reason: &'static str) {
    *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
    leila_gpu::rrraw::arm(ArmReport { sites: 0, hooks: 0, title: TitleMode::Boot, reason });
}

pub fn other_build() {
    if leila_gpu::rrraw::requested() {
        println!("reflections    off: not the retail game's build");
        refuse("other_build");
    }
}

pub unsafe fn arm_at_boot(base: usize, reconstruction: bool) -> Result<(), String> {
    if !leila_gpu::rrraw::requested() {
        return Ok(());
    }
    if !reconstruction {
        println!("reflections    off: it needs DLSS with Ray Reconstruction on at the start");
        refuse("no_ray_reconstruction");
        return Ok(());
    }
    if leila_gpu::inline_rt_switched_off() || !leila_gpu::host_inline_rt() {
        println!("reflections    off: ray tracing is off in this run");
        refuse("no_ray_tracing");
        return Ok(());
    }
    let found = |site: &Site| unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, site.stock.len()) };
    if let Some(site) = SITES.iter().find(|site| to_place(site, found(site)).is_none()) {
        println!("reflections    off: {} at title+{:#x} is not the retail game's ({:02x?})", site.name, site.rva, found(site));
        refuse("site_mismatch");
        return Ok(());
    }
    let left: Vec<&Site> = SITES.iter().filter(|site| to_place(site, found(site)) == Some(true)).collect();
    for (at, site) in left.iter().enumerate() {
        if let Err(error) = unsafe { leila_loader::patch(base + site.rva, site.stock, site.raw) } {
            println!("reflections    off: {} at title+{:#x} not placed: {error}", site.name, site.rva);
            for done in &left[..at] {
                unsafe { leila_loader::patch(base + done.rva, done.raw, done.stock) }
                    .map_err(|error| format!("raw reflections: {} could not be taken back: {error}", done.name))?;
            }
            refuse("patch_failed");
            return Ok(());
        }
    }
    ARMED.store(true, Relaxed);
    let report = ArmReport { sites: ArmReport::ALL_SITES, hooks: 0, title: TitleMode::Boot, reason: "ok" };
    if leila_gpu::rrraw::arm(report) {
        leila_gpu::rr::lock_filters();
        println!("reflections    on: unfiltered reflections at the render size, cleaned by Ray Reconstruction");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_patch_keeps_the_length_and_no_two_overlap() {
        for site in &SITES {
            assert_eq!(site.stock.len(), site.raw.len(), "{}", site.name);
            assert_ne!(site.stock, site.raw, "{}", site.name);
        }
        for (i, a) in SITES.iter().enumerate() {
            for b in &SITES[i + 1..] {
                assert!(a.rva + a.stock.len() <= b.rva || b.rva + b.stock.len() <= a.rva, "{} and {}", a.name, b.name);
            }
        }
    }

    #[test]
    fn a_site_is_patched_once_and_an_unknown_one_not_at_all() {
        for site in &SITES {
            assert_eq!(to_place(site, site.stock), Some(true), "{}", site.name);
            assert_eq!(to_place(site, site.raw), Some(false), "{}", site.name);
            assert_eq!(to_place(site, &vec![0xcc; site.stock.len()]), None, "{}", site.name);
            assert_eq!(to_place(site, SPATIAL_SKIPPED), (site.name == "spatial_store").then_some(false), "{}", site.name);
        }
    }

    #[test]
    fn the_menu_says_how_it_stands() {
        let mut seen = std::collections::BTreeSet::new();
        for (armed, reconstruction, refused) in [
            (true, true, ""),
            (true, false, ""),
            (false, true, ""),
            (false, true, "no_ray_tracing"),
            (false, true, "site_mismatch"),
        ] {
            let key = status_of(armed, reconstruction, refused);
            assert!(leila_core::i18n::lookup(key).is_some(), "{key}");
            assert!(seen.insert(key), "{key}");
        }
        assert_eq!(status_of(false, false, "no_ray_reconstruction"), status_of(false, true, ""));
    }
}
