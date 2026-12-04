use std::collections::HashMap;
use std::sync::Mutex;

use leila_shader::emit::{PAIR_MISS_ENTRIES, program_key};
use windows::Win32::Graphics::Direct3D12::*;

use crate::host::host;

struct Misses {
    _buffer: ID3D12Resource,
    data: *mut u32,
    gpu: u64,
    frame: u64,
    names: HashMap<u32, String>,
}

unsafe impl Send for Misses {}

static MISSES: Mutex<Option<Misses>> = Mutex::new(None);

fn made(slot: &mut Option<Misses>) -> Option<&mut Misses> {
    if slot.is_none() {
        let bytes = u64::from(PAIR_MISS_ENTRIES) * 8;
        let (buffer, data) = host()?.shared_buffer(bytes)?;
        crate::host::name(&buffer, || "pair exchanges that ran out".to_owned());
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        *slot = Some(Misses {
            _buffer: buffer,
            data: data.cast::<u32>(),
            gpu,
            frame: u64::MAX,
            names: HashMap::new(),
        });
    }
    slot.as_mut()
}

pub(crate) fn name(container: &[u8], hash: &str) {
    let mut guard = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = made(&mut guard) {
        m.names.insert(program_key(container), hash.to_owned());
    }
}

pub(crate) fn address() -> Option<u64> {
    let mut guard = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    let m = made(&mut guard)?;
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        m.take();
    }
    Some(m.gpu)
}

impl Misses {
    fn take(&mut self) {
        let mut total = 0u64;
        let mut by: Vec<(String, u32)> = Vec::new();
        for e in 0..PAIR_MISS_ENTRIES as usize {
            let (key, count) = unsafe { (self.data.add(2 * e).read_volatile(), self.data.add(2 * e + 1)) };
            let n = unsafe { count.read_volatile() };
            if n == 0 {
                continue;
            }
            unsafe { count.write_volatile(0) };
            total += u64::from(n);
            let name = self.names.get(&key).cloned().unwrap_or_else(|| format!("key {key:08x}"));
            by.push((name, n));
        }
        if total == 0 {
            return;
        }
        by.sort_unstable_by_key(|x| std::cmp::Reverse(x.1));
        let list: Vec<String> = by.iter().map(|(h, n)| format!("{h} x{n}")).collect();
        tracing::warn!(
            total,
            programs = by.len(),
            "pair exchanges that ran out: {total} this frame, by program hash: {} (waves of console programs on a 32-lane card that waited their bound for the other half while it was still running; their groups left the program without storing more, so that output is missing for the frame, never stale; a program that stays in this line has halves that meet a different number of times: LEILA_WAVE_PAIR_NOT=<hash> keeps it out of the form)",
            list.join(", ")
        );
    }
}
