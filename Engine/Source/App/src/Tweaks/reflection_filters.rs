use anyhow::{Context, Result};
use leila_gpu::rr;

#[derive(Clone, Copy)]
struct Site {
    rva: u32,
    old: &'static [u8],
    new: &'static [u8],
}

const HISTORY: [Site; 2] = [
    Site {
        rva: 0x358_e470,
        old: &[0x8b, 0x0d, 0xd6, 0xfa, 0x5b, 0x03],
        new: &[0xb9, 1, 0, 0, 0, 0x90],
    },
    Site {
        rva: 0x358_e486,
        old: &[0x8b, 0x35, 0xc4, 0xfa, 0x5b, 0x03],
        new: &[0xbe, 1, 0, 0, 0, 0x90],
    },
];

const SPATIAL: [Site; 2] = [
    Site {
        rva: 0x15e_b674,
        old: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
        new: &[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0],
    },
    Site {
        rva: 0x1ee_d726,
        old: &[0x8b, 0x8d, 0x38, 0x01, 0, 0],
        new: &[0xb9, 0, 0, 0, 0, 0x90],
    },
];

fn sites(history: bool, spatial: bool) -> impl Iterator<Item = Site> {
    HISTORY
        .into_iter()
        .filter(move |_| history)
        .chain(SPATIAL.into_iter().filter(move |_| spatial))
}

fn apply(sites: &[(usize, Site)], mut patch: impl FnMut(usize, &[u8], &[u8]) -> Result<()>) -> Result<bool> {
    for (i, &(at, site)) in sites.iter().enumerate() {
        if let Err(why) = patch(at, site.old, site.new) {
            for &(addr, prior) in sites[..i].iter().rev() {
                patch(addr, prior.new, prior.old).context("restoring reflection filters")?;
            }
            tracing::warn!(rva = site.rva, %why, "RR reflection changes declined");
            return Ok(false);
        }
    }
    Ok(!sites.is_empty())
}

pub(super) fn install(hash: &str, image: &leila_loader::LoadedImage) -> Result<()> {
    let q = rr::quality();
    if !(q.short_history || q.skip_spatial)
        || !rr::asked()
        || !rr::supported()
        || !hash.eq_ignore_ascii_case(leila_game::SERIES_MASTER_HASH)
    {
        return Ok(());
    }

    let mut group = Vec::new();
    for site in sites(q.short_history, q.skip_spatial) {
        let start = image.code_address(site.rva)?;
        image.code_address(site.rva + site.old.len() as u32 - 1)?;
        let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, site.old.len()) };
        if bytes != site.old {
            tracing::warn!(
                rva = site.rva,
                "RR reflection instructions differ, leaving all filters intact"
            );
            return Ok(());
        }
        group.push((start, site));
    }

    if apply(&group, |at, old, new| {
        unsafe { leila_loader::patch(at, old, new)? };
        Ok(())
    })? {
        rr::lock_filters();
        tracing::info!(
            history_one = q.short_history,
            spatial_off = q.skip_spatial,
            "Ray Reconstruction: installed reflection filters for this run"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_pairs_are_independent_and_reversible() {
        assert_eq!(sites(false, false).count(), 0);
        assert_eq!(sites(true, false).count(), 2);
        assert_eq!(sites(false, true).count(), 2);
        let all: Vec<_> = sites(true, true).enumerate().collect();
        assert_eq!(all.len(), 4);
        for (i, s) in &all {
            assert_eq!(s.old.len(), s.new.len());
            assert!(all.iter().all(|(j, t)| i == j || s.rva.abs_diff(t.rva) >= 7));
        }
        for fail in 0..all.len() {
            let mut memory: Vec<_> = all.iter().map(|(_, s)| s.old.to_vec()).collect();
            let ok = apply(&all, |i, from, to| {
                anyhow::ensure!(i != fail, "fault");
                assert_eq!(memory[i], from);
                memory[i].copy_from_slice(to);
                Ok(())
            })
            .unwrap();
            assert!(!ok);
            assert!(all.iter().all(|(i, s)| memory[*i] == s.old));
        }
    }
}
