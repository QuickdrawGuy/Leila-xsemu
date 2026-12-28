use std::time::Duration;

const LOOK: Duration = Duration::from_millis(50);
const LIST_EVERY: u32 = 100;

pub(super) fn wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| leila_core::switch::on("LEILA_PAD_LIGHTS"))
}

fn change(shown: Option<[u8; 3]>, colour: Option<[u8; 3]>) -> Option<[u8; 3]> {
    colour.filter(|c| shown != Some(*c))
}

#[cfg(windows)]
pub(super) fn start() {
    if !wanted() {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("leila-pad-lights".into()).spawn(|| {
        if let Err(e) = windows_lamps::run() {
            tracing::info!(error = %e, "controller lights: not on this Windows");
        }
    }) {
        tracing::warn!(error = %e, "controller lights: no thread");
    }
}

#[cfg(windows)]
mod windows_lamps {
    use windows::Devices::Enumeration::DeviceInformation;
    use windows::Devices::Lights::{LampArray, LampArrayKind};
    use windows::UI::Color;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::core::HSTRING;

    use super::{LIST_EVERY, LOOK, change};

    struct Lamps {
        id: HSTRING,
        array: LampArray,
        shown: Option<[u8; 3]>,
    }

    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    pub(super) fn run() -> windows::core::Result<()> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        let _com = Com;
        let selector = LampArray::GetDeviceSelector()?;
        tracing::info!("controller lights: on (LEILA_PAD_LIGHTS)");
        let mut lamps: Vec<Lamps> = Vec::new();
        let mut others: Vec<HSTRING> = Vec::new();
        for look in 0u32.. {
            if super::super::playstation::releasing() {
                break;
            }
            if look % LIST_EVERY == 0 {
                lamps.retain(|l| l.array.IsConnected().unwrap_or(false));
                if let Err(e) = list(&selector, &mut lamps, &mut others) {
                    tracing::debug!(error = %e, "controller lights: not listed");
                }
            }
            if !lamps.is_empty() {
                let colour = super::super::playstation::lightbar();
                for l in &mut lamps {
                    if !l.array.IsAvailable().unwrap_or(true) {
                        l.shown = None;
                        continue;
                    }
                    if let Some([r, g, b]) = change(l.shown, colour)
                        && l.array.SetColor(Color { A: 255, R: r, G: g, B: b }).is_ok()
                    {
                        l.shown = Some([r, g, b]);
                    }
                }
            }
            std::thread::sleep(LOOK);
        }
        Ok(())
    }

    fn list(selector: &HSTRING, lamps: &mut Vec<Lamps>, others: &mut Vec<HSTRING>) -> windows::core::Result<()> {
        let found = DeviceInformation::FindAllAsyncAqsFilter(selector)?.join()?;
        let mut ids = Vec::new();
        for i in 0..found.Size()? {
            if let Ok(id) = found.GetAt(i).and_then(|d| d.Id()) {
                ids.push(id);
            }
        }
        others.retain(|id| ids.contains(id));
        for id in ids {
            if others.contains(&id) || lamps.iter().any(|l| l.id == id) {
                continue;
            }
            let Ok(array) = LampArray::FromIdAsync(&id).and_then(|a| a.join()) else { continue };
            if array.LampArrayKind().ok() != Some(LampArrayKind::GameController) {
                others.push(id);
                continue;
            }
            tracing::info!(lamps = array.LampCount().unwrap_or(0), "controller lights: a controller with lamps");
            lamps.push(Lamps { id, array, shown: None });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_is_written_only_when_it_changed() {
        assert_eq!(change(None, None), None);
        assert_eq!(change(None, Some([1, 2, 3])), Some([1, 2, 3]));
        assert_eq!(change(Some([1, 2, 3]), Some([1, 2, 3])), None);
        assert_eq!(change(Some([1, 2, 3]), Some([0, 0, 0])), Some([0, 0, 0]));
        assert_eq!(change(Some([1, 2, 3]), None), None);
    }
}
