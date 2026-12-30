use super::PadState;

#[derive(Default)]
pub(super) struct Taps {
    previous: u16,
    pending: u16,
    expires: [u64; 16],
}

fn bits(p: PadState) -> u16 {
    (p.buttons & 0x3fff) as u16 | (u16::from(p.left_trigger > 0.5) << 14) | (u16::from(p.right_trigger > 0.5) << 15)
}

impl Taps {
    pub(super) fn poll(&mut self, mut keys: PadState, active: bool, now: u64) -> PadState {
        if !active {
            self.previous = 0;
            self.pending = 0;
            return keys;
        }
        let down = bits(keys);
        let rising = down & !std::mem::replace(&mut self.previous, down);
        self.pending |= rising;
        let mut check = self.pending;
        while check != 0 {
            let i = check.trailing_zeros() as usize;
            let bit = 1u16 << i;
            check &= !bit;
            if rising & bit != 0 {
                self.expires[i] = now.saturating_add(100_000);
            } else if now >= self.expires[i] {
                self.pending &= !bit;
            }
        }
        keys.buttons |= u32::from(self.pending & 0x3fff);
        if self.pending & (1 << 14) != 0 { keys.left_trigger = 1.0; }
        if self.pending & (1 << 15) != 0 { keys.right_trigger = 1.0; }
        keys
    }

    pub(super) fn read(&mut self, pad: PadState) { self.pending &= !bits(pad); }
}

fn pad_taps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_PAD_TAPS");
        tracing::info!(on, "controllers: short presses between two readings are kept (LEILA_PAD_TAPS)");
        on
    })
}

const TAPS: u8 = 2;
const KEPT_US: u64 = 200_000;
const TRIGGER_DOWN: f32 = 0.5;
const TRIGGER_UP: f32 = 0.1;

#[derive(Default)]
pub(super) struct PadTaps {
    down: u16,
    read: u16,
    last_read: Option<u64>,
    waiting: [u8; 16],
    expires: [u64; 16],
    depth: [f32; 2],
}

impl PadTaps {
    pub(super) fn poll(&mut self, pad: PadState, now: u64) -> PadState {
        if pad_taps() { self.step(pad, now) } else { pad }
    }

    fn step(&mut self, mut pad: PadState, now: u64) -> PadState {
        let mut down = (pad.buttons & 0x3fff) as u16;
        for (i, level) in [pad.left_trigger, pad.right_trigger].into_iter().enumerate() {
            let bit = 1 << (14 + i);
            let was = self.down & bit != 0;
            if level > TRIGGER_DOWN || was && level > TRIGGER_UP {
                down |= bit;
                self.depth[i] = if was { self.depth[i].max(level) } else { level };
            }
        }
        let rising = down & !std::mem::replace(&mut self.down, down);
        let reads = self.last_read.is_some_and(|at| now.saturating_sub(at) < KEPT_US);
        for i in 0..16 {
            let bit = 1u16 << i;
            if rising & bit != 0 && reads {
                self.waiting[i] = (self.waiting[i] + 1).min(TAPS);
                self.expires[i] = now + KEPT_US;
            } else if now >= self.expires[i] || !reads {
                self.waiting[i] = 0;
            }
            if self.waiting[i] == 0 {
                continue;
            }
            let shown = self.read & bit == 0;
            match i {
                14 if shown => pad.left_trigger = pad.left_trigger.max(self.depth[0]),
                15 if shown => pad.right_trigger = pad.right_trigger.max(self.depth[1]),
                14 => pad.left_trigger = 0.0,
                15 => pad.right_trigger = 0.0,
                _ if shown => pad.buttons |= u32::from(bit),
                _ => pad.buttons &= !u32::from(bit),
            }
        }
        pad
    }

    pub(super) fn read(&mut self, pad: PadState, now: u64) {
        let seen = bits(pad);
        let taken = seen & !std::mem::replace(&mut self.read, seen);
        for i in 0..16 {
            if taken & 1 << i != 0 {
                self.waiting[i] = self.waiting[i].saturating_sub(1);
            }
        }
        self.last_read = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::A;

    fn seen(every: u64, end: u64, press: impl Fn(u64) -> PadState) -> Vec<PadState> {
        let mut taps = PadTaps::default();
        let mut all = Vec::new();
        for now in (0..end).step_by(4_000) {
            let pad = taps.step(press(now), now);
            if now % every == 0 {
                taps.read(pad, now);
                all.push(pad);
            }
        }
        all
    }

    fn presses(all: &[PadState]) -> usize {
        all.windows(2).filter(|w| bits(w[1]) & !bits(w[0]) != 0).count()
    }

    #[test]
    fn a_pads_16ms_presses_all_arrive_at_25_frames() {
        let rest = PadState::default();
        let a = PadState { buttons: A, ..rest };
        for late in (0..40_000).step_by(4_000) {
            let press = |now: u64| if (80_000..1_080_000).contains(&now) && (now + late) % 100_000 < 16_000 { a } else { rest };
            let raw = (80_000..1_080_000).step_by(4_000).filter(|&t| bits(press(t)) != 0 && bits(press(t - 4_000)) == 0).count();
            assert_eq!(presses(&seen(40_000, 1_200_000, press)), raw, "{late}");
        }
        for (count, kept) in [(2, 2), (3, 2)] {
            let press = |now: u64| if (0..count).any(|k| (84_000 + 12_000 * k..88_000 + 12_000 * k).contains(&now)) { a } else { rest };
            assert_eq!(presses(&seen(40_000, 600_000, press)), kept);
        }
    }

    #[test]
    fn held_buttons_and_half_pressed_triggers_are_left_as_they_are() {
        let rest = PadState::default();
        let held = |now: u64| if (100_000..500_000).contains(&now) { PadState { buttons: A, ..rest } } else { rest };
        for (i, pad) in seen(40_000, 800_000, held).into_iter().enumerate() {
            let now = i as u64 * 40_000;
            assert_eq!(pad.buttons, held(now).buttons, "{now}");
        }
        let gas = |now: u64| PadState { right_trigger: if now % 12_000 == 0 { 0.55 } else { 0.42 }, ..rest };
        for (i, pad) in seen(40_000, 800_000, gas).into_iter().enumerate().skip(2) {
            let now = i as u64 * 40_000;
            assert_eq!(pad.right_trigger, gas(now).right_trigger, "{now}");
        }
        let shot = |now: u64| PadState { right_trigger: if (84_000..100_000).contains(&now) { 0.8 } else { 0.0 }, ..rest };
        let shots = seen(40_000, 400_000, shot);
        assert_eq!(shots.iter().filter(|p| p.right_trigger == 0.8).count(), 1);
    }

    #[test]
    fn a_press_nobody_reads_is_forgotten() {
        let rest = PadState::default();
        let a = PadState { buttons: A, ..rest };
        let mut taps = PadTaps::default();
        taps.read(rest, 0);
        taps.step(a, 4_000);
        assert_eq!(taps.step(rest, 100_000), a);
        assert_eq!(taps.step(rest, 204_000), rest);
        let mut taps = PadTaps::default();
        taps.step(a, 4_000);
        assert_eq!(taps.step(rest, 8_000), rest);
    }

    #[test]
    fn a_16ms_press_reaches_a_30fps_reader_once_on_its_own_device() {
        let neutral = PadState::default();
        let held = PadState { buttons: A, right_trigger: 1., ..neutral };
        let mut slots: [Taps; 2] = Default::default();
        for slot in &mut slots {
            slot.poll(held, true, 8_000);
            assert_eq!(slot.poll(neutral, true, 24_000), held);
        }
        slots[1].read(held);
        assert_eq!(slots[1].poll(neutral, true, 32_000), neutral);
        let read = slots[0].poll(neutral, true, 32_000);
        assert_eq!(read, held);
        slots[0].read(read);
        assert_eq!(slots[0].poll(neutral, true, 40_000), neutral);
    }

    #[test]
    fn unread_edges_expire_independently_and_capture_changes_discard_them() {
        let mut t = Taps::default();
        let rest = PadState::default();
        t.poll(PadState { left_trigger: 1., right_x: 0.8, ..rest }, true, 5);
        let second = PadState { buttons: A, ..rest };
        t.poll(second, true, 80_005);
        assert_eq!(t.poll(rest, true, 100_005), second);
        assert_eq!(t.poll(rest, false, 105_005), rest);
        assert_eq!(t.poll(rest, true, 115_005), rest);
    }
}
