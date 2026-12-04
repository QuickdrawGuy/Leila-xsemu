use std::sync::atomic::{AtomicU64, Ordering};

const PHYSICAL_FLOOR_MB: u64 = 1024;
const COMMIT_FLOOR_MB: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Figures {
    pub(crate) physical: u64,
    pub(crate) free_physical: u64,
    pub(crate) free_commit: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Floors {
    pub(crate) physical: u64,
    pub(crate) commit: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allow,
    Throttle,
    Commit,
}

impl Verdict {
    pub(crate) fn refuses(self) -> bool {
        self == Verdict::Commit
    }

    fn text(self) -> &'static str {
        match self {
            Verdict::Allow => "allowed",
            Verdict::Throttle => "free physical memory would fall under its soft floor",
            Verdict::Commit => "the commit left would fall under its floor",
        }
    }
}

pub(crate) fn floors_of(physical_mb: Option<&str>, commit_mb: Option<&str>) -> Floors {
    let mb = |v: Option<&str>, default: u64| {
        v.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default).saturating_mul(1 << 20)
    };
    Floors { physical: mb(physical_mb, PHYSICAL_FLOOR_MB), commit: mb(commit_mb, COMMIT_FLOOR_MB) }
}

pub(crate) fn decide(size: u64, figures: Option<Figures>, floors: Floors) -> Verdict {
    let Some(f) = figures else {
        return Verdict::Allow;
    };
    if floors.commit > 0 && f.free_commit.saturating_sub(size) < floors.commit {
        return Verdict::Commit;
    }
    if floors.physical > 0 && f.free_physical.saturating_sub(size) < floors.physical {
        return Verdict::Throttle;
    }
    Verdict::Allow
}

pub(crate) fn figures_now() -> Option<Figures> {
    let m = crate::residency::memory_status()?;
    Some(Figures { physical: m.ullTotalPhys, free_physical: m.ullAvailPhys, free_commit: crate::residency::available_commit(&m) })
}

pub(crate) fn floors() -> Floors {
    static FLOORS: std::sync::OnceLock<Floors> = std::sync::OnceLock::new();
    *FLOORS.get_or_init(|| {
        let floors = floors_of(
            std::env::var("LEILA_MEMORY_FLOOR_MB").ok().as_deref(),
            std::env::var("LEILA_COMMIT_FLOOR_MB").ok().as_deref(),
        );
        tracing::info!(
            physical_mb = floors.physical >> 20,
            commit_mb = floors.commit >> 20,
            "memory guard: a driver compile starts one at a time while free physical memory is under the first floor, and is put off while it would leave commit under the second (LEILA_MEMORY_FLOOR_MB, LEILA_COMMIT_FLOOR_MB; 0 turns a check off)"
        );
        floors
    })
}

static REFUSED: AtomicU64 = AtomicU64::new(0);

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn refused_all() -> u64 {
    REFUSED.load(Ordering::Relaxed)
}

thread_local! {
    static DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn refuse_compile(what: &str, verdict: Verdict, figures: Option<Figures>) {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n.is_power_of_two() {
        tracing::warn!(
            what,
            so_far = n,
            free_physical_mb = figures.map_or(0, |f| f.free_physical >> 20),
            free_commit_mb = figures.map_or(0, |f| f.free_commit >> 20),
            reason = verdict.text(),
            "memory guard: a compile is put off (it is made again later; the process goes on)"
        );
    }
    DEFERRED.set(true);
}

pub(crate) fn take_deferred() -> bool {
    DEFERRED.replace(false)
}

pub(crate) fn deferred() -> bool {
    DEFERRED.get()
}

pub(crate) fn refusal() -> windows::core::Error {
    windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY)
}

#[cfg(test)]
mod tests {
    use super::{Figures, Floors, Verdict, decide, floors_of};

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn figures(free_physical: u64, free_commit: u64) -> Option<Figures> {
        Some(Figures { physical: 31 * GB, free_physical, free_commit })
    }

    fn floors() -> Floors {
        floors_of(None, None)
    }

    #[test]
    fn the_defaults_are_one_gb_of_memory_and_four_of_commit() {
        assert_eq!(floors(), Floors { physical: GB, commit: 4 * GB });
        assert_eq!(floors_of(Some(" 1024 "), Some("0")), Floors { physical: GB, commit: 0 });
        assert_eq!(floors_of(Some("many"), Some("")), floors(), "what is not a number is the default");
    }

    #[test]
    fn plenty_of_room_lets_a_compile_through() {
        assert_eq!(decide(GB, figures(20 * GB, 40 * GB), floors()), Verdict::Allow);
        assert_eq!(decide(GB, figures(2 * GB, 5 * GB), floors()), Verdict::Allow);
    }

    #[test]
    fn free_memory_under_its_floor_throttles_and_refuses_nothing() {
        assert_eq!(decide(0, figures(GB - 1, 40 * GB), floors()), Verdict::Throttle);
        assert_eq!(decide(64 * MB, figures(GB + 63 * MB, 40 * GB), floors()), Verdict::Throttle);
        assert_eq!(decide(64 * MB, figures(GB + 64 * MB, 40 * GB), floors()), Verdict::Allow);
        let v = decide(40 * GB, figures(2 * GB, 400 * GB), floors());
        assert_eq!(v, Verdict::Throttle);
        assert!(!v.refuses());
        assert_eq!(decide(0, figures(0, 0), floors()), Verdict::Commit);
        assert!(Verdict::Commit.refuses() && !Verdict::Allow.refuses());
    }

    #[test]
    fn commit_under_its_floor_refuses_even_with_free_memory() {
        assert_eq!(decide(0, figures(20 * GB, 4 * GB - 1), floors()), Verdict::Commit);
        assert_eq!(decide(GB, figures(20 * GB, 4 * GB + GB - 1), floors()), Verdict::Commit);
        assert_eq!(decide(GB, figures(20 * GB, 5 * GB), floors()), Verdict::Allow);
    }

    #[test]
    fn a_floor_of_zero_is_not_checked_and_unknown_figures_let_it_through() {
        let off = floors_of(Some("0"), Some("0"));
        assert_eq!(decide(40 * GB, figures(0, 0), off), Verdict::Allow);
        assert_eq!(decide(40 * GB, None, floors()), Verdict::Allow);
        let commit_only = floors_of(Some("0"), None);
        assert_eq!(decide(0, figures(0, 40 * GB), commit_only), Verdict::Allow);
        assert_eq!(decide(0, figures(40 * GB, 0), commit_only), Verdict::Commit);
    }

    #[test]
    fn a_compile_refused_for_memory_is_told_to_its_maker_once() {
        super::take_deferred();
        assert!(!super::deferred());
        super::refuse_compile("a test", Verdict::Commit, figures(GB, 2 * GB));
        assert!(super::deferred(), "looking does not take it");
        assert!(super::take_deferred(), "refused: told");
        assert!(!super::take_deferred(), "and taken");
    }
}
