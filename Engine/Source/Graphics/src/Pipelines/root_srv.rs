use leila_shader::emit::{self, CONSTANTS_IN_HEAP, root_srv};
use std::sync::OnceLock;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("LEILA_ROOT_SRV").is_ok_and(|s| s.trim() == "1"))
}

pub(crate) fn track_views() -> bool {
    static TRACK: OnceLock<bool> = OnceLock::new();
    *TRACK.get_or_init(|| enabled() || emit::promote::cbv_enabled())
}

pub(crate) fn hash_original(hash: &mut blake3::Hasher, source: &str) -> bool {
    if enabled()
        || !(source.contains("LEILA_ROOT_SRV")
            || source.starts_with("//! Optional fixed-offset reads"))
    {
        return false;
    }
    let id = blake3::hash(source.as_bytes()).to_hex();
    match id.as_str() {
        "ba6a026350d0dd68c76026133b9ecea8069fa0dbf28a071c5e00d4d03ddf885f" => return true,
        "5a4cf6c8827f37dc19bdf44f7bfa48476b8c11021fdd7e236f5a29dbd61981cb"
        | "ac58164dc7610971efa1b62518a9567c88e636e94d6fbf9c2076f063a7465db4"
        | "6d6fa1402e89b8a7a87c5bb39b0f8751afed010369cb2e98d6a4dfd771fb1e79"
        | "fd2a064af442dddc04daa2497432b2717b6c59eecc3cc530d6cc080af5ec3080" => {}
        _ => return false,
    }
    let mut skip = false;
    let mut original = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        match line.trim() {
            "// LEILA_ROOT_SRV begin" => skip = true,
            "// LEILA_ROOT_SRV end" => skip = false,
            s if skip || s.ends_with("// LEILA_ROOT_SRV") => {}
            _ => original.push_str(line),
        }
    }
    hash.update(&(original.len() as u64).to_le_bytes());
    hash.update(original.as_bytes());
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Raw {
    pub(crate) gpu: u64,
    pub(crate) bytes: u32,
}

impl Raw {
    pub(crate) fn new(base: u64, width: u64, offset: u64, len: u64) -> Option<Self> {
        if base == 0
            || !offset.is_multiple_of(16)
            || offset.checked_add(len)? > width
            || len == 0
            || !len.is_multiple_of(4)
        {
            return None;
        }
        let gpu = base.checked_add(offset)?;
        gpu.checked_add(len)?;
        gpu.is_multiple_of(16).then_some(Self {
            gpu,
            bytes: u32::try_from(len).ok()?,
        })
    }

    pub(crate) fn cbv_base(self) -> Option<u64> {
        (self.bytes != 0).then_some(self.gpu & !255)
    }

    pub(crate) fn cbv_row(self) -> u32 {
        (self.gpu as u32 & 255) >> 4
    }

    fn covers_cbv(self, need: u32) -> bool {
        self.bytes >= need && need <= 65536 - 16 * self.cbv_row()
    }

    fn at(self, offset: u32) -> Option<Self> {
        let bytes = self.bytes.checked_sub(offset)?;
        (bytes != 0).then_some(Self {
            gpu: self.gpu.checked_add(u64::from(offset))?,
            bytes,
        })
    }
}

pub(crate) struct Read {
    index: usize,
    slot: u8,
    entry: u32,
    need: u32,
}

pub(crate) fn reads(host: &emit::HostShader) -> Vec<Read> {
    host.user_data
        .iter()
        .filter_map(|u| {
            let index = root_srv::size_index(u).or_else(|| emit::promote::cbv_index(u))?;
            let end = host
                .constant_reads
                .iter()
                .find(|&&(slot, dword, _, _)| (slot, dword) == (u.slot, u.dword))
                .map_or(0, |r| r.2);
            Some(Read {
                index,
                slot: u.slot,
                entry: u.dword / 8,
                need: root_srv::footprint(end).unwrap_or(u32::MAX),
            })
        })
        .collect()
}

const SLOTS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CbvMiss {
    NoTable,
    NoWord,
    HeapMissing,
    HeapLimit,
    HeapBytes,
    WordLimit,
    SlotCache,
    Alignment,
    Short,
    Unknown,
}

#[derive(Default)]
pub(crate) struct Views {
    slots: Vec<Option<(usize, u32, Raw)>>,
    originals: Option<std::collections::HashMap<(usize, u32), Raw>>,
    current: Vec<Raw>,
    reasons: Vec<Option<CbvMiss>>,
}

impl Views {
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        if let Some(originals) = &mut self.originals {
            originals.clear();
        }
        self.current.clear();
        self.reasons.clear();
    }

    pub(crate) fn made(&mut self, heap: usize, slot: u32, raw: Raw) {
        if crate::perf_flags::cbv_remember() {
            self.originals.get_or_insert_default().insert((heap, slot), raw);
        }
        self.remember(heap, slot, raw);
    }

    pub(crate) fn remember_kept(&mut self, heap: usize, slot: u32) {
        if let Some(&raw) = self.originals.as_ref().and_then(|m| m.get(&(heap, slot))) {
            self.remember(heap, slot, raw);
        }
    }

    fn remember(&mut self, heap: usize, slot: u32, raw: Raw) {
        if self.slots.is_empty() {
            self.slots.resize(SLOTS * crate::perf_flags::cbv_cache_ways(), None);
        }
        let ways = self.slots.len() / SLOTS;
        let start = (slot as usize % SLOTS) * ways;
        let set = &mut self.slots[start..start + ways];
        if ways > 1 {
            let end = set.iter().position(|v| v.is_none_or(|(h, s, _)| (h, s) == (heap, slot)))
                .unwrap_or(ways - 1);
            set[..=end].rotate_right(1);
        }
        set[0] = Some((heap, slot, raw));
    }

    fn resolve(&self, heap: usize, word: u32, shared: Option<Raw>, limit: u32) -> Result<Raw, CbvMiss> {
        if word & CONSTANTS_IN_HEAP != 0 {
            if limit != 0 && emit::heap_view_slot() >= limit {
                return Err(CbvMiss::HeapLimit);
            }
            return shared.ok_or(CbvMiss::HeapMissing)?.at(word << 4).ok_or(CbvMiss::HeapBytes);
        }
        if limit != 0 && word >= limit {
            return Err(CbvMiss::WordLimit);
        }
        let ways = self.slots.len() / SLOTS;
        let start = (word as usize % SLOTS) * ways;
        self.slots[start..start + ways].iter().flatten()
            .find_map(|&(h, slot, raw)| (h == heap && slot == word).then_some(raw))
            .ok_or(CbvMiss::SlotCache)
    }

    pub(crate) fn cbv_miss(&self, k: usize) -> CbvMiss {
        self.reasons.get(k).copied().flatten().unwrap_or(CbvMiss::NoTable)
    }

    pub(crate) fn bind<'a>(
        &mut self,
        heap: usize,
        shared: Option<Raw>,
        direct: &[Read],
        cbv: bool,
        mut table: impl FnMut(u8) -> Option<(u64, &'a [u32])>,
    ) {
        self.current.clear();
        self.reasons.clear();
        let stats = cbv && crate::perf_flags::direct_miss_stats();
        let limit = emit::view_heap_limit();
        let mut last = None;
        let mut data = None;
        for r in direct {
            if last != Some(r.slot) {
                last = Some(r.slot);
                data = table(r.slot);
            }
            let result = data.ok_or(CbvMiss::NoTable)
                .and_then(|(offset, words)| {
                    offset.checked_mul(8)
                        .and_then(|base| base.checked_add(u64::from(r.entry) * 32))
                        .and_then(|addr| u32::try_from(addr).ok())
                        .ok_or(CbvMiss::NoWord)?;
                    words.get(r.entry as usize).copied().ok_or(CbvMiss::NoWord)
                })
                .and_then(|w| {
                    let raw = self.resolve(heap, w, shared, limit)?;
                    if cbv {
                        let start = if w & CONSTANTS_IN_HEAP != 0 {
                            shared.ok_or(CbvMiss::HeapMissing)?.gpu
                        } else {
                            raw.gpu
                        };
                        if (raw.gpu & !255) < start {
                            return Err(CbvMiss::Alignment);
                        }
                        if r.need == u32::MAX {
                            return Err(CbvMiss::Unknown);
                        }
                        if !raw.covers_cbv(r.need) {
                            return Err(CbvMiss::Short);
                        }
                    } else if raw.bytes < r.need {
                        return Err(CbvMiss::Short);
                    }
                    Ok(raw)
                });
            if stats {
                if self.reasons.len() <= r.index {
                    self.reasons.resize(r.index + 1, None);
                }
                self.reasons[r.index] = result.err();
            }
            let raw = result.unwrap_or_default();
            if r.index < self.current.len() {
                self.current[r.index] = raw;
            } else {
                if r.index > self.current.len() {
                    self.current.resize(r.index, Raw::default());
                }
                self.current.push(raw);
            }
        }
    }

    pub(crate) fn get(&self, k: usize) -> Raw {
        self.current.get(k).copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_list_rebind_changes_both_address_and_bound() {
        let mut views = Views::default();
        let a = Raw::new(0x1000, 4096, 0, 256).unwrap();
        let b = Raw::new(0x1000, 4096, 256, 512).unwrap();
        views.remember(1, 2, a);
        views.remember(1, 3, b);
        let plan = [Read {
            index: 0,
            slot: 4,
            entry: 1,
            need: 256,
        }];
        for (word, expected) in [
            (Some(2), a),
            (Some(3), b),
            (None, Raw::default()),
            (Some(2), a),
        ] {
            let entries = [0, word.unwrap_or_default()];
            views.bind(1, None, &plan, false, |s| {
                assert_eq!(s, 4);
                word.map(|_| (0, entries.as_slice()))
            });
            assert_eq!(views.get(0), expected);
        }
        views.bind(2, None, &plan, false, |_| Some((0, &[0, 2])));
        assert_eq!(views.get(0), Raw::default());
        views.clear();
        views.bind(1, None, &plan, false, |_| Some((0, &[0, 2])));
        assert_eq!(views.get(0), Raw::default());
    }

    #[test]
    fn one_table_lookup_still_checks_every_word_and_clears_sparse_slots() {
        let mut views = Views::default();
        let raw = Raw::new(0x1000, 4096, 0, 256).unwrap();
        views.remember(1, 2, raw);
        let read = |index, slot, entry, need| Read { index, slot, entry, need };
        let plan = [
            read(3, 5, 0, 256),
            read(0, 5, 1, 256),
            read(1, 5, 0, 272),
            read(2, 5, 2, 16),
            read(4, 7, 0, 16),
        ];
        let mut seen = Vec::new();
        views.bind(1, None, &plan, false, |slot| {
            seen.push(slot);
            match slot {
                5 => Some((0, &[2, 2])),
                _ => None,
            }
        });
        assert_eq!(seen, [5, 7]);
        for i in 0..5 {
            assert_eq!(views.get(i), if i == 0 || i == 3 { raw } else { Raw::default() });
        }
        views.bind(1, None, &plan[..2], false, |_| Some((0x1fff_fffc, &[2, 2])));
        assert_eq!(views.get(3), raw);
        assert_eq!(views.get(0), Raw::default());
        views.bind(1, None, &plan[1..2], false, |_| Some((0, &[2, 2])));
        assert_eq!(views.get(0), raw);
        assert_eq!(views.get(3), Raw::default());
        views.bind(1, None, &plan, false, |_| Some((u64::MAX, &[2, 2])));
        assert_eq!(views.get(3), Raw::default());
    }

    #[test]
    fn adjacent_constants_and_cache_eviction_use_the_table() {
        let mut views = Views { slots: vec![None; SLOTS], ..Views::default() };
        let first = Raw::new(0x1000, 1 << 20, 4096, 16u64.next_multiple_of(256)).unwrap();
        views.remember(1, 2, first);
        let bound = views.resolve(1, 2, None, 0).unwrap().bytes;
        assert_eq!(bound, 256);
        for (end, fits) in [(256, true), (260, false), (264, false)] {
            let need = root_srv::footprint(end).unwrap();
            let plan = [Read {
                index: 0,
                slot: 4,
                entry: 1,
                need,
            }];
            views.bind(1, None, &plan, false, |_| Some((0, &[0, 2])));
            assert_eq!(views.get(0), if fits { first } else { Raw::default() });
        }
        let next = Raw::new(0x1000, 1 << 20, 4352, 256).unwrap();
        views.remember(1, 2 + SLOTS as u32, next);
        assert_eq!(views.resolve(1, 2, None, 0), Err(CbvMiss::SlotCache));
        assert_eq!(views.slots.len(), SLOTS);
        assert_eq!(views.resolve(1, 2 + SLOTS as u32, None, 16), Err(CbvMiss::WordLimit));
        assert_eq!(Raw::new(0x1000, 255, 0, 256), None);
        assert_eq!(Raw::new(0x1000, 512, 4, 256), None);
        assert_eq!(Raw::new(0x1000, u64::MAX, u64::MAX - 15, 256), None);
    }

    #[test]
    fn colliding_slots_keep_distinct_keys_and_refresh_without_duplicates() {
        for ways in [2, 4] {
            let mut views = Views { slots: vec![None; SLOTS * ways], ..Views::default() };
            let slot = |i: usize| (2 + i * SLOTS) as u32;
            let raw = |i: usize| Raw::new(0x1000, 4096, i as u64 * 256, 256).unwrap();
            for i in 0..ways {
                views.remember(1, slot(i), raw(i));
            }
            views.remember(1, slot(0), raw(0));
            for i in 0..ways {
                assert_eq!(views.resolve(1, slot(i), None, 0), Ok(raw(i)));
            }
            views.remember(2, slot(0), raw(ways));
            assert_eq!(views.resolve(1, slot(1), None, 0), Err(CbvMiss::SlotCache));
            assert_eq!(views.resolve(1, slot(0), None, 0), Ok(raw(0)));
            assert_eq!(views.resolve(2, slot(0), None, 0), Ok(raw(ways)));
        }
    }

    #[test]
    fn kept_slot_requires_original_heap_and_live_recording() {
        let raw = Raw::new(0x1000, 4096, 256, 512).unwrap();
        let mut views = Views {
            originals: Some([((1, 2), raw)].into_iter().collect()),
            ..Views::default()
        };
        views.remember_kept(2, 2);
        assert_eq!(views.resolve(2, 2, None, 0), Err(CbvMiss::SlotCache));
        views.remember_kept(1, 2);
        assert_eq!(views.resolve(1, 2, None, 0), Ok(raw));
        views.clear();
        views.remember_kept(1, 2);
        assert_eq!(views.resolve(1, 2, None, 0), Err(CbvMiss::SlotCache));
    }

    #[test]
    fn cbv_alignment_and_last_row_are_exact() {
        let mut views = Views::default();
        let heap = Raw::new(0x10000, 131072, 0, 131072).unwrap();
        for row in 0..16 {
            let word = CONSTANTS_IN_HEAP | row;
            let end = 65536 - 16 * row;
            for need in [end, end + 16] {
                let plan = [Read { index: 0, slot: 4, entry: 0, need }];
                views.bind(1, Some(heap), &plan, true, |_| Some((0, std::slice::from_ref(&word))));
                let raw = views.get(0);
                if need == end {
                    assert_eq!(raw.cbv_base(), Some(0x10000));
                    assert_eq!(raw.cbv_row(), row);
                } else {
                    assert_eq!(raw.cbv_base(), None);
                }
            }
        }
        let tight = Raw::new(0x10010, 256, 0, 256).unwrap();
        views.remember(1, 2, tight);
        let plan = [Read { index: 0, slot: 4, entry: 0, need: 16 }];
        views.bind(1, Some(tight), &plan, true, |_| Some((0, &[CONSTANTS_IN_HEAP])));
        assert_eq!(views.get(0).cbv_base(), None);
        views.bind(1, None, &plan, true, |_| Some((0, &[2])));
        assert_eq!(views.get(0).cbv_base(), None);
        let short = Raw::new(0x10000, 256, 0, 256).unwrap();
        assert!(!short.covers_cbv(272));
    }

    #[test]
    fn shared_heap_keeps_its_own_extent_and_offset() {
        let views = Views::default();
        let heap = Raw::new(0x1000, 4096, 0, 1024).unwrap();
        let word = CONSTANTS_IN_HEAP | 60;
        assert_eq!(
            views.resolve(1, word, Some(heap), 0),
            Ok(Raw {
                gpu: 0x13c0,
                bytes: 64
            })
        );
        assert_eq!(views.resolve(1, word, None, 0), Err(CbvMiss::HeapMissing));
        assert_eq!(views.resolve(1, word + 4, Some(heap), 0), Err(CbvMiss::HeapBytes));
    }
}
