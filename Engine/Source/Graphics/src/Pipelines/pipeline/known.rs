use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

const NO_DXIL_PART: [&str; 29] = [
    "17af85f170e66f30", "1b0961d15e7af683", "1de0e90736bc3069", "32aa8384586e0f12", "3d147e8190574516",
    "430ff9c768c4e480", "477b52e73ddeb6f2", "47d8c225abfcb246", "4999e8e0fa0d7f82", "4ab82e66bf9f5019",
    "528278df1274cb33", "540c166e0daa503b", "55c46e739fa0796a", "6a51068f7bb4f482", "6a6c7b7fde59134f",
    "70f82b31569a52c4", "80a0178d3a9d8d12", "85dea520c893a3d9", "8b437ab61d8008fe", "8cbd7f5b9ce7530c",
    "8e614708143ef917", "8fb5e4aa9c542c3f", "ba578b59c8c28a57", "c99e30956be0deaf", "df8eeb24720566e1",
    "f46117391dd81461", "f5ab5dcf95536794", "f7fc6c984427fef3", "fdce2a0a9fb1521a",
];

pub(super) fn harmless(stage: &str, hash: &str, error: &str) -> bool {
    stage == "compute" && error.contains("no DXIL part") && NO_DXIL_PART.binary_search(&hash).is_ok()
}

static MET: AtomicU32 = AtomicU32::new(0);
static SAID: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);
const QUIET: std::time::Duration = std::time::Duration::from_secs(2);

fn summary(count: u32) -> String {
    format!(
        "shader: {count} of the title's {} compute programs without a DXIL part did not translate, their pipelines' draws \
         are dropped (known, harmless, see #81)",
        NO_DXIL_PART.len()
    )
}

pub(super) fn met() {
    MET.fetch_add(1, Relaxed);
    say_when_quiet();
}

fn say_when_quiet() {
    if WAITING.swap(true, Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("leila-known-shaders".to_owned()).spawn(|| {
        loop {
            let seen = MET.load(Relaxed);
            std::thread::sleep(QUIET);
            if MET.load(Relaxed) == seen {
                break;
            }
        }
        say();
        WAITING.store(false, Relaxed);
        if MET.load(Relaxed) != SAID.load(Relaxed) {
            say_when_quiet();
        }
    });
    if spawned.is_err() {
        say();
        WAITING.store(false, Relaxed);
    }
}

fn say() {
    let met = MET.load(Relaxed);
    let count = met.wrapping_sub(SAID.swap(met, Relaxed));
    if count > 0 {
        tracing::info!("{}", summary(count));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ERROR: &str = "converter shader.dxil v2: malformed shader: no DXIL part";

    #[test]
    fn the_list_is_sorted_and_of_whole_hashes() {
        assert!(NO_DXIL_PART.windows(2).all(|pair| pair[0] < pair[1]));
        for hash in NO_DXIL_PART {
            assert!(hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{hash}");
        }
    }

    #[test]
    fn only_a_listed_compute_program_without_a_dxil_part_is_known() {
        for hash in NO_DXIL_PART {
            assert!(harmless("compute", hash, ERROR), "{hash}");
        }
        assert!(!harmless("compute", "0123456789abcdef", ERROR));
        assert!(!harmless("pixel", NO_DXIL_PART[0], ERROR));
        assert!(!harmless("compute", NO_DXIL_PART[0], "converter shader.dxil v2: unsupported instruction"));
        assert!(!harmless("compute", "6a6c7b7fde59134f-quad-mask", ERROR));
    }

    #[test]
    fn the_summary_says_the_count_and_the_issue() {
        assert_eq!(
            summary(29),
            "shader: 29 of the title's 29 compute programs without a DXIL part did not translate, their pipelines' draws \
             are dropped (known, harmless, see #81)"
        );
    }
}
