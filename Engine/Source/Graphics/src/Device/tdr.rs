use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};

const KEY: &str = r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tdr {
    pub(crate) level: Option<u32>,
    pub(crate) delay: Option<u32>,
    pub(crate) ddi_delay: Option<u32>,
}

impl Tdr {
    pub(crate) fn read() -> Self {
        Tdr {
            level: dword("TdrLevel"),
            delay: dword("TdrDelay"),
            ddi_delay: dword("TdrDdiDelay"),
        }
    }

    pub(crate) fn warning(&self) -> Option<&'static str> {
        match self.level {
            Some(0) => Some(
                "TdrLevel is 0: Windows never resets a hung GPU, so a GPU hang freezes \
                 the whole PC instead of ending the run with a device removal; delete \
                 TdrLevel (or set it to 3) and raise TdrDelay to give slow frames room",
            ),
            Some(1) => Some(
                "TdrLevel is 1: a GPU timeout stops Windows with a blue screen instead \
                 of ending the run with a device removal; delete TdrLevel (or set it \
                 to 3) and raise TdrDelay to give slow frames room",
            ),
            _ => None,
        }
    }

    pub(crate) fn short_delay(&self) -> bool {
        !matches!(self.level, Some(0) | Some(1)) && self.delay.is_none_or(|d| d < 10)
    }

    pub(crate) fn delay_warning(&self) -> Option<String> {
        if !self.short_delay() {
            return None;
        }
        let delay = self.delay.map_or_else(|| "the default 2 s".to_owned(), |d| format!("{d} s"));
        Some(format!(
            "TdrDelay is {delay}: a slow frame (first world load, shader compile on a 6-core CPU or a 6-8 GB card) \
             can trip Windows' GPU timeout and end the run as a device removal (0x887A0005 / 0x887A0006); a \
             TdrDelay of 10 s or more gives slow frames room (HKLM\\{KEY} TdrDelay, DWORD seconds)"
        ))
    }
}

fn dword(name: &str) -> Option<u32> {
    let key = wide(KEY);
    let name = wide(name);
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (status == ERROR_SUCCESS).then_some(value)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shown(value: Option<u32>) -> String {
    value.map_or_else(|| "default".to_owned(), |v| v.to_string())
}

pub(crate) fn log() {
    let tdr = Tdr::read();
    tracing::info!(
        level = %shown(tdr.level),
        delay = %shown(tdr.delay),
        ddi_delay = %shown(tdr.ddi_delay),
        "GPU timeout detection (TdrLevel, TdrDelay, TdrDdiDelay)"
    );
    if let Some(warning) = tdr.warning() {
        tracing::warn!("{warning}");
    }
    if let Some(warning) = tdr.delay_warning() {
        tracing::warn!("{warning}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(level: Option<u32>) -> Tdr {
        Tdr {
            level,
            ..Tdr::default()
        }
    }

    #[test]
    fn off_and_bugcheck_warn() {
        assert!(level(Some(0)).warning().unwrap().contains("freezes"));
        assert!(level(Some(1)).warning().unwrap().contains("blue screen"));
    }

    #[test]
    fn recovery_and_the_default_do_not_warn() {
        for l in [None, Some(2), Some(3)] {
            assert_eq!(level(l).warning(), None, "TdrLevel {l:?}");
        }
    }

    #[test]
    fn delay_alone_does_not_warn() {
        let tdr = Tdr {
            level: Some(3),
            delay: Some(60),
            ddi_delay: Some(60),
        };
        assert_eq!(tdr.warning(), None);
        assert_eq!(tdr.delay_warning(), None);
    }

    #[test]
    fn a_default_or_short_tdr_delay_warns_without_touching_a_warning_level() {
        let tdr = |level, delay| Tdr { level, delay, ddi_delay: None };
        for t in [tdr(None, None), tdr(Some(3), Some(2)), tdr(None, Some(5)), tdr(Some(3), Some(9))] {
            let text = t.delay_warning().expect("short delay warns");
            assert!(text.contains("0x887A0005") && text.contains("0x887A0006"), "{text}");
            assert!(text.contains("TdrDelay") && text.contains("10 s"), "{text}");
        }
        for delay in [Some(10), Some(30)] {
            assert_eq!(tdr(Some(3), delay).delay_warning(), None, "{delay:?}");
            assert_eq!(tdr(None, delay).delay_warning(), None, "{delay:?}");
        }
        for level in [Some(0), Some(1)] {
            assert!(!tdr(level, None).short_delay(), "TdrLevel {level:?}");
        }
    }

    #[test]
    fn a_missing_value_reads_as_the_default() {
        assert_eq!(dword("LeilaTestNoSuchValue"), None);
    }

    #[test]
    fn shown_names_the_default() {
        assert_eq!(shown(None), "default");
        assert_eq!(shown(Some(60)), "60");
    }
}
