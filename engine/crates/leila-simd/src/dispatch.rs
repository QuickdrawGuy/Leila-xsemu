use std::sync::OnceLock;

use crate::features::{CpuFeatures, cpu};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimdMode {
    Auto,
    Baseline,
    Avx2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subsystem {
    Memory,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimdConfig {
    pub asked: SimdMode,
    pub vector: bool,
    pub memory: bool,
    pub audio: bool,
    pub fma: bool,
    pub verify: bool,
    pub cpu: CpuFeatures,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    UnknownMode(String),
    NoAvx2,
    NoFma,
}

impl SimdConfig {
    pub fn read(cpu: CpuFeatures, get: impl Fn(&str) -> Option<String>) -> (SimdConfig, Vec<Refused>) {
        let mut refused = Vec::new();
        let toggled = |name: &str| get(name).is_none_or(|v| v != "0");
        let asked_for = |name: &str| get(name).is_some_and(|v| v == "1");
        let asked = match get("LEILA_SIMD").as_deref().map(str::trim) {
            None | Some("") | Some("auto") => SimdMode::Auto,
            Some("baseline") => SimdMode::Baseline,
            Some("avx2") => SimdMode::Avx2,
            Some(other) => {
                refused.push(Refused::UnknownMode(other.to_owned()));
                SimdMode::Auto
            }
        };
        let vector = match asked {
            SimdMode::Baseline => false,
            SimdMode::Auto => cpu.avx2,
            SimdMode::Avx2 => {
                if !cpu.avx2 {
                    refused.push(Refused::NoAvx2);
                }
                cpu.avx2
            }
        };
        let fma = vector && asked_for("LEILA_SIMD_FMA");
        if fma && !cpu.fma {
            refused.push(Refused::NoFma);
        }
        let config = SimdConfig {
            asked,
            vector,
            memory: vector && toggled("LEILA_SIMD_MEMORY"),
            audio: vector && toggled("LEILA_SIMD_AUDIO"),
            fma: fma && cpu.fma,
            verify: vector && asked_for("LEILA_SIMD_VERIFY"),
            cpu,
        };
        (config, refused)
    }

    pub fn enabled(&self, subsystem: Subsystem) -> bool {
        match subsystem {
            Subsystem::Memory => self.memory,
            Subsystem::Audio => self.audio,
        }
    }
}

pub fn config() -> &'static SimdConfig {
    static CONFIG: OnceLock<SimdConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let (config, refused) = SimdConfig::read(cpu(), |name| std::env::var(name).ok());
        for refusal in &refused {
            match refusal {
                Refused::UnknownMode(mode) => {
                    tracing::warn!(mode = %mode, "LEILA_SIMD is auto, baseline or avx2; running auto")
                }
                Refused::NoAvx2 => tracing::warn!("LEILA_SIMD=avx2, but the processor has no AVX2; running the baseline"),
                Refused::NoFma => tracing::warn!("LEILA_SIMD_FMA=1, but the processor has no FMA; not fusing"),
            }
        }
        tracing::info!(
            cpu = %config.cpu.names(),
            mode = ?config.asked,
            vector = config.vector,
            memory = config.memory,
            audio = config.audio,
            fma = config.fma,
            verify = config.verify,
            "SIMD kernels"
        );
        config
    })
}

pub fn enabled(subsystem: Subsystem) -> bool {
    config().enabled(subsystem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> CpuFeatures {
        CpuFeatures { avx: true, avx2: true, fma: true, bmi1: true, bmi2: true, popcnt: true, erms: true }
    }

    fn read(cpu: CpuFeatures, env: &[(&str, &str)]) -> (SimdConfig, Vec<Refused>) {
        SimdConfig::read(cpu, |name| env.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned()))
    }

    #[test]
    fn auto_uses_what_the_processor_has() {
        let (on, refused) = read(all(), &[]);
        assert!(on.vector && on.memory && on.audio && !on.fma && !on.verify);
        assert!(refused.is_empty());
        let (off, refused) = read(CpuFeatures { avx2: false, ..all() }, &[]);
        assert!(!off.vector && !off.memory && !off.audio);
        assert!(refused.is_empty());
    }

    #[test]
    fn baseline_overrides_every_subsystem() {
        let (c, _) = read(all(), &[("LEILA_SIMD", "baseline"), ("LEILA_SIMD_MEMORY", "1"), ("LEILA_SIMD_FMA", "1")]);
        assert!(!c.vector && !c.memory && !c.audio && !c.fma && !c.verify);
        assert!(!c.enabled(Subsystem::Memory) && !c.enabled(Subsystem::Audio));
    }

    #[test]
    fn an_avx2_request_without_avx2_is_refused_safely() {
        let (c, refused) = read(CpuFeatures::default(), &[("LEILA_SIMD", "avx2")]);
        assert!(!c.vector && !c.memory && !c.audio);
        assert_eq!(refused, vec![Refused::NoAvx2]);
    }

    #[test]
    fn subsystems_switch_off_with_zero_only() {
        let (c, _) = read(all(), &[("LEILA_SIMD_MEMORY", "0"), ("LEILA_SIMD_AUDIO", "no")]);
        assert!(!c.memory && c.audio);
    }

    #[test]
    fn fma_is_asked_for_and_needs_the_processor() {
        let (c, _) = read(all(), &[("LEILA_SIMD_FMA", "true")]);
        assert!(!c.fma);
        let (c, _) = read(all(), &[("LEILA_SIMD_FMA", "1")]);
        assert!(c.fma);
        let (c, refused) = read(CpuFeatures { fma: false, ..all() }, &[("LEILA_SIMD_FMA", "1")]);
        assert!(!c.fma);
        assert_eq!(refused, vec![Refused::NoFma]);
    }

    #[test]
    fn an_unknown_mode_runs_auto() {
        let (c, refused) = read(all(), &[("LEILA_SIMD", "avx512")]);
        assert_eq!(c.asked, SimdMode::Auto);
        assert!(c.vector);
        assert_eq!(refused, vec![Refused::UnknownMode("avx512".into())]);
    }
}
