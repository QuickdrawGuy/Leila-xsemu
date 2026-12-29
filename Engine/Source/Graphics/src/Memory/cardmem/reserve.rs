use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
    IDXGIFactory4,
};

const STEP: u64 = 32 << 20;
const REFUSALS: u32 = 3;
const AGAIN_MS: u64 = 30_000;

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_CARD_RESERVE") && crate::evict::pages();
        if on {
            tracing::info!("card memory: what the game uses of the card is reserved with the system (LEILA_CARD_RESERVE)");
        }
        on
    })
}

#[derive(Default)]
struct Rule {
    held: u64,
    refused: u32,
    wait: u64,
}

impl Rule {
    fn step(&mut self, on: bool, used: u64, offered: u64, now: u64) -> Option<u64> {
        let most = if on { used.min(offered) / STEP * STEP } else { 0 };
        if most <= self.held {
            return (most < self.held).then_some(most);
        }
        (self.refused < REFUSALS && now >= self.wait).then(|| self.held + STEP)
    }

    fn answered(&mut self, bytes: u64, granted: bool, now: u64) {
        if granted {
            (self.held, self.refused) = (bytes, 0);
        } else if bytes > self.held {
            self.refused += 1;
            self.wait = now + AGAIN_MS;
        } else {
            self.held = bytes;
        }
    }
}

struct Reserve {
    adapter: IDXGIAdapter3,
    rule: Rule,
    said: u64,
}
unsafe impl Send for Reserve {}

pub(crate) fn second() {
    static RESERVE: Mutex<Option<Reserve>> = Mutex::new(None);
    let on = asked() != crate::flip::on_more(crate::flip::CARD_RESERVE);
    let mut reserve = RESERVE.lock().unwrap_or_else(|e| e.into_inner());
    if !on && reserve.is_none() {
        return;
    }
    let Some(host) = crate::host::host_if_initialized() else { return };
    if reserve.is_none() {
        let adapter = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter3>(host.device.GetAdapterLuid()))
        };
        let Ok(adapter) = adapter else { return };
        *reserve = Some(Reserve { adapter, rule: Rule::default(), said: 0 });
    }
    let Some(r) = reserve.as_mut() else { return };
    let now = crate::host::now_ms();
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    if unsafe { r.adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.is_err() {
        return;
    }
    let Some(bytes) = r.rule.step(on, info.CurrentUsage, info.AvailableForReservation, now) else {
        if r.said != r.rule.held {
            r.said = r.rule.held;
            tracing::info!("card memory: {} MB of the card reserved, the system offers {} (LEILA_CARD_RESERVE)", r.said >> 20, info.AvailableForReservation >> 20);
        }
        return;
    };
    let granted = unsafe { r.adapter.SetVideoMemoryReservation(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, bytes) };
    r.rule.answered(bytes, granted.is_ok(), now);
    if let Err(e) = granted {
        tracing::info!(error = %e, "card memory: the system refused {} MB (try {} of {REFUSALS}); {} MB stay reserved (LEILA_CARD_RESERVE)", bytes >> 20, r.rule.refused, r.rule.held >> 20);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn it_grows_a_step_at_a_time_and_goes_down_at_once() {
        let mut rule = Rule::default();
        let mut now = 0;
        while let Some(bytes) = rule.step(true, 5000 * MB, 3500 * MB, now) {
            assert_eq!(bytes, rule.held + STEP);
            rule.answered(bytes, true, now);
            now += 1000;
        }
        assert_eq!(rule.held, 3488 * MB, "whole steps under what is offered");
        assert_eq!(rule.step(true, 1000 * MB, 3500 * MB, now), Some(992 * MB));
        rule.answered(992 * MB, true, now);
        assert_eq!(rule.step(false, 5000 * MB, 3500 * MB, now), Some(0), "switched off");
        rule.answered(0, true, now);
        assert_eq!(rule.step(false, 5000 * MB, 3500 * MB, now), None);
    }

    #[test]
    fn a_system_that_refuses_is_left_alone_after_three_tries() {
        let mut rule = Rule::default();
        rule.answered(STEP, true, 0);
        let mut tries = Vec::new();
        for now in (0..600_000).step_by(1000) {
            if let Some(bytes) = rule.step(true, 5000 * MB, 3500 * MB, now) {
                tries.push(now);
                rule.answered(bytes, false, now);
            }
        }
        assert_eq!(tries, [0, AGAIN_MS, 2 * AGAIN_MS]);
        assert_eq!(rule.held, STEP, "what was granted stays");
        assert_eq!(rule.step(true, 0, 3500 * MB, 700_000), Some(0));
    }
}
