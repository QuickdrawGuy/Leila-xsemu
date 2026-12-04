use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuFeatures {
    pub avx: bool,
    pub avx2: bool,
    pub fma: bool,
    pub bmi1: bool,
    pub bmi2: bool,
    pub popcnt: bool,
    pub erms: bool,
}

impl CpuFeatures {
    fn detect() -> CpuFeatures {
        #[cfg(target_arch = "x86_64")]
        {
            let erms = {
                let max = std::arch::x86_64::__cpuid(0).eax;
                max >= 7 && std::arch::x86_64::__cpuid_count(7, 0).ebx & (1 << 9) != 0
            };
            CpuFeatures {
                avx: std::is_x86_feature_detected!("avx"),
                avx2: std::is_x86_feature_detected!("avx2"),
                fma: std::is_x86_feature_detected!("fma"),
                bmi1: std::is_x86_feature_detected!("bmi1"),
                bmi2: std::is_x86_feature_detected!("bmi2"),
                popcnt: std::is_x86_feature_detected!("popcnt"),
                erms,
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        CpuFeatures::default()
    }

    pub fn names(&self) -> String {
        let all = [
            ("avx", self.avx),
            ("avx2", self.avx2),
            ("fma", self.fma),
            ("bmi1", self.bmi1),
            ("bmi2", self.bmi2),
            ("popcnt", self.popcnt),
            ("erms", self.erms),
        ];
        let there: Vec<&str> = all.iter().filter(|(_, on)| *on).map(|(name, _)| *name).collect();
        if there.is_empty() { "none".into() } else { there.join(" ") }
    }
}

pub fn cpu() -> CpuFeatures {
    static CPU: OnceLock<CpuFeatures> = OnceLock::new();
    *CPU.get_or_init(CpuFeatures::detect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_twice_gives_the_same_answer() {
        assert_eq!(cpu(), cpu());
        assert_eq!(cpu(), CpuFeatures::detect());
    }

    #[test]
    fn avx2_is_only_claimed_with_avx() {
        let cpu = cpu();
        assert!(!cpu.avx2 || cpu.avx);
        assert!(!cpu.fma || cpu.avx);
    }
}
