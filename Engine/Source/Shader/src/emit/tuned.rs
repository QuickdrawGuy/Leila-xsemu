use super::bitcode::opt;

pub(crate) const SELECT_TREES: u32 = 1 << 0;
pub(crate) const FORWARD: u32 = 1 << 1;
pub(crate) const SCHEDULE: u32 = 1 << 2;
pub(crate) const MED3_CLAMP: u32 = 1 << 3;
pub(crate) const CLASS_CONE: u32 = 1 << 4;
pub(crate) const CLASS_VARS: u32 = 1 << 5;
pub(crate) const CLASS_SIGN: u32 = 1 << 6;
pub(crate) const FAST_FP: u32 = 1 << 7;
pub(crate) const FINITE_MUL: u32 = 1 << 8;

const EXACT: u32 = opt::ALL & !(opt::VOP3_ACC | opt::PARTIAL_WAVE_TAIL);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tuned {
    hash: u64,
    add: u32,
    drop: u32,
    off: u32,
}

const TABLE: &[Tuned] = &[];

impl Tuned {
    fn passes(&self, asked: u32) -> u32 {
        (asked | self.add & EXACT) & !self.drop
    }

    fn moved(&self, digest: [u8; 32]) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&digest).update(b"LEILA_TUNED 1");
        for bits in [self.add, self.drop, self.off] {
            h.update(&bits.to_le_bytes());
        }
        *h.finalize().as_bytes()
    }
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_TUNED").is_ok_and(|v| v.trim() == "1"))
}

fn find(table: &'static [Tuned], hash: u64) -> Option<&'static Tuned> {
    table.binary_search_by_key(&hash, |t| t.hash).ok().map(|i| &table[i])
}

fn entry_of(hash: u64) -> Option<&'static Tuned> {
    if on() { find(TABLE, hash) } else { None }
}

fn entry() -> Option<&'static Tuned> {
    entry_of(super::by_hash::current_hash())
}

pub(super) fn passes() -> Option<u32> {
    passes_of(super::by_hash::current_hash())
}

pub(super) fn passes_of(hash: u64) -> Option<u32> {
    static ASKED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let entry = entry_of(hash)?;
    let asked = *ASKED.get_or_init(|| super::parse_shader_opt(std::env::var("LEILA_SHADER_OPT").ok().as_deref()));
    Some(entry.passes(asked))
}

pub(crate) fn off(switch: u32) -> bool {
    entry().is_some_and(|t| t.off & switch != 0)
}

pub(super) fn keyed(digest: [u8; 32], hash: u64) -> [u8; 32] {
    entry_of(hash).map_or(digest, |t| t.moved(digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_SWITCHES: [u32; 9] =
        [SELECT_TREES, FORWARD, SCHEDULE, MED3_CLAMP, CLASS_CONE, CLASS_VARS, CLASS_SIGN, FAST_FP, FINITE_MUL];

    #[test]
    fn the_table_is_in_order_and_adds_exact_passes_alone() {
        assert!(TABLE.windows(2).all(|w| w[0].hash < w[1].hash), "sorted by hash, each once");
        let known = ALL_SWITCHES.iter().fold(0, |all, bit| all | bit);
        for t in TABLE {
            assert_eq!(t.add & !EXACT, 0, "{:016x} adds a pass that changes results", t.hash);
            assert_eq!(t.add & t.drop, 0, "{:016x} adds and drops a pass", t.hash);
            assert_eq!(t.drop & !opt::ALL, 0, "{:016x}", t.hash);
            assert_eq!(t.off & !known, 0, "{:016x}", t.hash);
            assert_ne!((t.add, t.drop, t.off), (0, 0, 0), "{:016x} changes nothing", t.hash);
        }
    }

    #[test]
    fn every_switch_has_a_bit_of_its_own() {
        assert!(ALL_SWITCHES.iter().all(|b| b.is_power_of_two()));
        assert_eq!(ALL_SWITCHES.iter().fold(0, |all, b| all ^ b).count_ones(), ALL_SWITCHES.len() as u32);
    }

    #[test]
    fn an_entry_changes_its_own_passes_and_key() {
        let t = Tuned { hash: 2, add: opt::WAVE_GATES, drop: opt::HOIST, off: 0 };
        let asked = opt::HOIST | opt::DEAD;
        assert_eq!(t.passes(asked), opt::WAVE_GATES | opt::DEAD);
        assert_eq!(t.passes(0), opt::WAVE_GATES);
        assert_eq!(Tuned { add: opt::VOP3_ACC, ..t }.passes(asked), opt::DEAD, "a pass that changes results stays out");
        let digest = [7; 32];
        let own = t.moved(digest);
        assert_ne!(own, digest);
        for other in [
            Tuned { add: 0, ..t },
            Tuned { drop: 0, ..t },
            Tuned { off: SCHEDULE, ..t },
            Tuned { add: t.drop, drop: t.add, ..t },
        ] {
            assert_ne!(other.moved(digest), own, "{other:?}");
        }
    }

    #[test]
    fn a_program_is_found_by_its_hash_and_no_other() {
        static ROWS: [Tuned; 2] =
            [Tuned { hash: 3, add: 0, drop: 1, off: 0 }, Tuned { hash: 9, add: 0, drop: 2, off: 0 }];
        assert_eq!(find(&ROWS, 9), Some(&ROWS[1]));
        assert_eq!(find(&ROWS, 4), None);
        assert_eq!(find(&[], 3), None);
    }

    #[test]
    fn nothing_applies_outside_a_program_or_without_the_switch() {
        assert_eq!(super::super::by_hash::current_hash(), 0);
        assert_eq!(passes(), None);
        assert!(TABLE.iter().all(|t| on() || passes_of(t.hash).is_none()));
        assert!(ALL_SWITCHES.iter().all(|&s| !off(s)));
        assert_eq!(keyed([5; 32], 0), [5; 32]);
    }
}
