use std::ops::Range;
use std::sync::{Arc, Mutex};

use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind, Register};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[derive(Debug, Clone, Copy)]
pub struct Moved {
    pub rva: u32,
    pub len: u32,
    pub room: u32,
    pub sites: u32,
    pub extra: &'static [u32],
    pub fields: &'static [(u32, i32)],
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("the image's headers cannot be read")]
    Headers,
    #[error("range {0} (title+{1:#x}) has {2} references in this image, not {3}")]
    Sites(usize, u32, u32, u32),
    #[error("an absolute pointer at title+{0:#x} points into range {1}")]
    Pointer(u32, usize),
    #[error("the operand at title+{0:#x} may address range {1} from the image base")]
    ImageRelative(u32, usize),
    #[error("the instruction at title+{0:#x} named for range {1} has no RIP-relative operand")]
    Extra(u32, usize),
    #[error("no room near the image for {0:#x} bytes")]
    NoRoom(usize),
    #[error("the block of ours is out of reach of the reference at title+{0:#x}")]
    Reach(u32),
    #[error("the code at title+{0:#x} cannot be made writable")]
    Protect(u32),
}

struct Layout {
    code: Vec<Range<u32>>,
    functions: Vec<(u32, u32)>,
    pointers: Vec<u32>,
}

unsafe fn layout(base: usize) -> Option<Layout> {
    unsafe {
        let u16_at = |at: usize| ((base + at) as *const u16).read_unaligned();
        let u32_at = |at: usize| ((base + at) as *const u32).read_unaligned();
        if u16_at(0) != 0x5A4D {
            return None;
        }
        let pe = u32_at(0x3C) as usize;
        if u32_at(pe) != 0x4550 || u16_at(pe + 24) != 0x20B {
            return None;
        }
        let sections = u16_at(pe + 6) as usize;
        let optional = pe + 24;
        let first = optional + u16_at(pe + 20) as usize;
        let directory = |i: usize| (u32_at(optional + 112 + 8 * i), u32_at(optional + 112 + 8 * i + 4));
        let mut code = Vec::with_capacity(sections);
        for s in 0..sections {
            let at = first + 40 * s;
            if u32_at(at + 36) & 0x2000_0000 != 0 {
                code.push(u32_at(at + 12)..u32_at(at + 12) + u32_at(at + 8));
            }
        }
        let (table, size) = directory(3);
        let count = size as usize / 12;
        let mut functions: Vec<(u32, u32)> = Vec::with_capacity(count);
        for i in 0..count {
            let (b, e) = (u32_at(table as usize + 12 * i), u32_at(table as usize + 12 * i + 4));
            if b < e {
                functions.push((b, e));
            }
        }
        if !functions.windows(2).all(|w| w[0].0 < w[1].0) {
            functions.sort_unstable();
        }
        let (relocations, size) = directory(5);
        let mut pointers = Vec::new();
        let mut at = relocations as usize;
        let end = at + size as usize;
        while at + 8 <= end {
            let (page, block) = (u32_at(at), u32_at(at + 4) as usize);
            if block < 8 || at + block > end {
                break;
            }
            for e in (at + 8..at + block).step_by(2) {
                let entry = u16_at(e);
                if entry >> 12 == 10 {
                    pointers.push(page + (entry & 0xFFF) as u32);
                }
            }
            at += block;
        }
        Some(Layout { code, functions, pointers })
    }
}

const LAYOUT_CACHE_CAP: usize = 4;

static LAYOUT_CACHE: Mutex<Vec<(usize, u64, Arc<Layout>)>> = Mutex::new(Vec::new());

fn hash_region(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let word = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        hash = (hash ^ word).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(29);
    }
    for &byte in chunks.remainder() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(29);
    }
    hash
}

unsafe fn layout_key(base: usize) -> Option<u64> {
    unsafe {
        let u16_at = |at: usize| ((base + at) as *const u16).read_unaligned();
        let u32_at = |at: usize| ((base + at) as *const u32).read_unaligned();
        if u16_at(0) != 0x5A4D {
            return None;
        }
        let pe = u32_at(0x3C) as usize;
        if u32_at(pe) != 0x4550 || u16_at(pe + 24) != 0x20B {
            return None;
        }
        let sections = u16_at(pe + 6) as usize;
        let optional = pe.checked_add(24)?;
        let first = optional.checked_add(u16_at(pe + 20) as usize)?;
        let end = first.checked_add(sections.checked_mul(40)?)?;
        if end > (1 << 20) {
            return None;
        }
        let size_of_image = u64::from(u32_at(optional + 56));
        let directory = |i: usize| {
            (
                u32_at(optional + 112 + 8 * i) as u64,
                u64::from(u32_at(optional + 112 + 8 * i + 4)),
            )
        };
        let (table, table_size) = directory(3);
        let (reloc, reloc_size) = directory(5);
        let table_bytes = (table_size / 12) * 12;
        if (table == 0 && table_size != 0) || table + table_bytes > size_of_image {
            return None;
        }
        if reloc_size != 0 && reloc + reloc_size > size_of_image {
            return None;
        }
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        hash = hash_region(hash, std::slice::from_raw_parts(base as *const u8, end));
        let count = (table_bytes / 12) as usize;
        for i in 0..count {
            let word = ((base + table as usize + 12 * i) as *const u64).read_unaligned();
            hash = (hash ^ word).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(29);
        }
        if reloc_size != 0 {
            let bytes = std::slice::from_raw_parts((base + reloc as usize) as *const u8, reloc_size as usize);
            hash = hash_region(hash, bytes);
        }
        Some(hash)
    }
}

unsafe fn cached_layout(base: usize) -> Option<Arc<Layout>> {
    let Some(key) = (unsafe { layout_key(base) }) else {
        return unsafe { layout(base) }.map(Arc::new);
    };
    {
        let cache = LAYOUT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, layout)) = cache.iter().find(|&&(at, k, _)| at == base && k == key) {
            return Some(Arc::clone(layout));
        }
    }
    let parsed = unsafe { layout(base) }?;
    let layout = Arc::new(parsed);
    let mut cache = LAYOUT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, existing)) = cache.iter().find(|&&(at, k, _)| at == base && k == key) {
        return Some(Arc::clone(existing));
    }
    if cache.len() >= LAYOUT_CACHE_CAP {
        cache.remove(0);
    }
    cache.push((base, key, Arc::clone(&layout)));
    Some(layout)
}

fn holder(ranges: &[(u32, u32, usize)], rva: u32) -> Option<usize> {
    let i = ranges.partition_point(|&(begin, ..)| begin <= rva);
    let (begin, len, index) = *ranges.get(i.checked_sub(1)?)?;
    (rva - begin < len).then_some(index)
}

#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub field: u32,
    pub range: usize,
}

#[inline]
fn scan_window(
    code: &[u8],
    offset: usize,
    start: u32,
    ranges: &[(u32, u32, usize)],
    lowest: u32,
    span: u32,
    w4: u32,
    out: &mut Vec<u32>,
) {
    let value = u32::from_le_bytes([code[offset], code[offset + 1], code[offset + 2], code[offset + 3]]);
    let next = start.wrapping_add(offset as u32 + 4).wrapping_add(value);
    if next.wrapping_sub(lowest.wrapping_sub(4)) >= w4 && value.wrapping_sub(lowest) >= span {
        return;
    }
    if [0u32, 1, 2, 4].iter().any(|&tail| holder(ranges, next.wrapping_add(tail)).is_some())
        || holder(ranges, value).is_some()
    {
        out.push(start + offset as u32);
    }
}

fn scan_scalar_from(
    code: &[u8],
    from: usize,
    start: u32,
    ranges: &[(u32, u32, usize)],
    lowest: u32,
    span: u32,
    w4: u32,
    out: &mut Vec<u32>,
) {
    for (i, w) in code[from..].windows(4).enumerate() {
        let offset = from + i;
        let value = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        let next = start.wrapping_add(offset as u32 + 4).wrapping_add(value);
        if next.wrapping_sub(lowest.wrapping_sub(4)) >= w4 && value.wrapping_sub(lowest) >= span {
            continue;
        }
        if [0u32, 1, 2, 4].iter().any(|&tail| holder(ranges, next.wrapping_add(tail)).is_some())
            || holder(ranges, value).is_some()
        {
            out.push(start + offset as u32);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn scan_avx2(
    code: &[u8],
    start: u32,
    ranges: &[(u32, u32, usize)],
    lowest: u32,
    span: u32,
    w4: u32,
    out: &mut Vec<u32>,
) {
    use std::arch::x86_64::*;
    let sign = _mm256_set1_epi32(i32::MIN);
    let low_minus4 = _mm256_set1_epi32(lowest.wrapping_sub(4) as i32);
    let w4_x = _mm256_set1_epi32((w4 ^ 0x8000_0000) as i32);
    let lowest_v = _mm256_set1_epi32(lowest as i32);
    let span_x = _mm256_set1_epi32((span ^ 0x8000_0000) as i32);
    let step = _mm256_set1_epi32(32);
    let mut off = [_mm256_setzero_si256(); 4];
    for k in 0..4u32 {
        let mut lanes = [0i32; 8];
        for (j, lane) in lanes.iter_mut().enumerate() {
            *lane = start.wrapping_add(k).wrapping_add(4).wrapping_add(4 * j as u32) as i32;
        }
        off[k as usize] = unsafe { _mm256_loadu_si256(lanes.as_ptr().cast()) };
    }
    let mut i = 0usize;
    while i + 35 <= code.len() {
        let ptr = code.as_ptr();
        let mut hits = 0u32;
        for k in 0..4usize {
            let value = unsafe { _mm256_loadu_si256(ptr.add(i + k).cast()) };
            let next = _mm256_add_epi32(value, off[k]);
            let d1 = _mm256_sub_epi32(next, low_minus4);
            let keep1 = _mm256_cmpgt_epi32(w4_x, _mm256_xor_si256(d1, sign));
            let d2 = _mm256_sub_epi32(value, lowest_v);
            let keep2 = _mm256_cmpgt_epi32(span_x, _mm256_xor_si256(d2, sign));
            let keep = _mm256_or_si256(keep1, keep2);
            let mut mask = _mm256_movemask_ps(_mm256_castsi256_ps(keep)) as u32;
            while mask != 0 {
                let j = mask.trailing_zeros() as u32;
                mask &= mask - 1;
                hits |= 1u32 << (k as u32 + 4 * j);
            }
            off[k] = _mm256_add_epi32(off[k], step);
        }
        while hits != 0 {
            let at = hits.trailing_zeros() as usize;
            hits &= hits - 1;
            scan_window(code, i + at, start, ranges, lowest, span, w4, out);
        }
        i += 32;
    }
    scan_scalar_from(code, i, start, ranges, lowest, span, w4, out);
}

fn scan_candidates(
    code: &[u8],
    start: u32,
    ranges: &[(u32, u32, usize)],
    lowest: u32,
    highest: u32,
    out: &mut Vec<u32>,
) {
    let span = highest - lowest;
    let w4 = span + 4;
    #[cfg(target_arch = "x86_64")]
    if code.len() >= 35 && std::arch::is_x86_feature_detected!("avx2") {
        unsafe { scan_avx2(code, start, ranges, lowest, span, w4, out) };
        return;
    }
    scan_scalar_from(code, 0, start, ranges, lowest, span, w4, out);
}

unsafe fn decode(base: usize, begin: u32, end: u32, mut each: impl FnMut(&Instruction, &Decoder<'_>)) {
    let bytes = unsafe { std::slice::from_raw_parts((base + begin as usize) as *const u8, (end - begin) as usize) };
    let mut at = 0;
    let mut ins = Instruction::default();
    while at < bytes.len() {
        if bytes[at] == 0xCC {
            at += 1;
            continue;
        }
        let mut decoder = Decoder::with_ip(64, &bytes[at..], (base + begin as usize + at) as u64, DecoderOptions::NONE);
        let mut good = 0;
        while decoder.can_decode() {
            decoder.decode_out(&mut ins);
            if ins.is_invalid() {
                break;
            }
            each(&ins, &decoder);
            good = decoder.position();
        }
        at += good.max(1);
    }
}

pub unsafe fn search(base: usize, moved: &[Moved]) -> Result<(Vec<Site>, u32, u32, Vec<Range<u32>>), MoveError> {
    let layout = unsafe { cached_layout(base) }.ok_or(MoveError::Headers)?;
    let mut ranges: Vec<(u32, u32, usize)> = moved.iter().enumerate().map(|(i, m)| (m.rva, m.len, i)).collect();
    ranges.sort_unstable();
    let (lowest, highest) = match (ranges.first(), ranges.last()) {
        (Some(first), Some(last)) => (first.0, last.0 + last.1),
        _ => return Ok((Vec::new(), 0, 0, layout.code.clone())),
    };

    for &at in &layout.pointers {
        let to = unsafe { ((base + at as usize) as *const u64).read_unaligned() };
        if let Some(rva) = to.checked_sub(base as u64).and_then(|rva| u32::try_from(rva).ok())
            && rva >= lowest
            && rva < highest
            && let Some(range) = holder(&ranges, rva)
        {
            return Err(MoveError::Pointer(at, range));
        }
    }

    let mut candidates: Vec<u32> = Vec::new();
    for section in &layout.code {
        let code = unsafe { std::slice::from_raw_parts((base + section.start as usize) as *const u8, section.len()) };
        scan_candidates(code, section.start, &ranges, lowest, highest, &mut candidates);
    }

    let mut sites: Vec<Site> = Vec::new();
    let mut counts = vec![0u32; moved.len()];
    let mut done_until = 0u32;
    let mut c = 0;
    while c < candidates.len() {
        let at = candidates[c];
        if at < done_until {
            c += 1;
            continue;
        }
        let Some(section) = layout.code.iter().find(|s| s.contains(&at)) else {
            c += 1;
            continue;
        };
        let i = layout.functions.partition_point(|&(begin, _)| begin <= at);
        let (begin, end) = match i.checked_sub(1).map(|i| layout.functions[i]) {
            Some((begin, end)) if at < end => (begin, end),
            before => (
                before.map_or(section.start, |(_, end)| end.max(section.start)),
                layout.functions.get(i).map_or(section.end, |&(begin, _)| begin.min(section.end)),
            ),
        };
        let mut image_relative = None;
        unsafe {
            decode(base, begin, end, |ins, decoder| {
                let rva = (ins.ip() - base as u64) as u32;
                if (0..ins.op_count()).all(|op| ins.op_kind(op) != OpKind::Memory) {
                    return;
                }
                let offsets = decoder.get_constant_offsets(ins);
                if ins.is_ip_rel_memory_operand() {
                    let to = ins.ip_rel_memory_address().wrapping_sub(base as u64);
                    if let Some(range) = u32::try_from(to).ok().and_then(|to| holder(&ranges, to)) {
                        if offsets.displacement_size() == 4 {
                            sites.push(Site { field: rva + offsets.displacement_offset() as u32, range });
                            counts[range] += 1;
                        }
                    }
                } else if ins.memory_base() != Register::None || ins.memory_index() != Register::None {
                    let displacement = ins.memory_displacement64();
                    if offsets.displacement_size() == 4 {
                        if let Some(range) = holder(&ranges, displacement as u32) {
                            image_relative.get_or_insert((rva, range));
                        }
                    }
                }
            });
        }
        if let Some((rva, range)) = image_relative {
            return Err(MoveError::ImageRelative(rva, range));
        }
        done_until = end;
        c += 1;
    }

    for (i, m) in moved.iter().enumerate() {
        if counts[i] != m.sites {
            return Err(MoveError::Sites(i, m.rva, counts[i], m.sites));
        }
    }

    let mut outside: Vec<Site> = Vec::new();
    for (range, m) in moved.iter().enumerate() {
        for &at in m.extra {
            let mut field = None;
            unsafe {
                let bytes = std::slice::from_raw_parts((base + at as usize) as *const u8, 15);
                let mut decoder = Decoder::with_ip(64, bytes, (base + at as usize) as u64, DecoderOptions::NONE);
                let ins = decoder.decode();
                let offsets = decoder.get_constant_offsets(&ins);
                if !ins.is_invalid() && ins.is_ip_rel_memory_operand() && offsets.displacement_size() == 4 {
                    field = Some(at + offsets.displacement_offset() as u32);
                }
            }
            outside.push(Site { field: field.ok_or(MoveError::Extra(at, range))?, range });
        }
        for &(field, value) in m.fields {
            if unsafe { ((base + field as usize) as *const i32).read_unaligned() } != value {
                return Err(MoveError::Extra(field, range));
            }
            outside.push(Site { field, range });
        }
    }
    sites.append(&mut outside);
    Ok((sites, lowest, highest, layout.code.clone()))
}

#[cfg(windows)]
pub unsafe fn move_data(base: usize, moved: &[Moved]) -> Result<Vec<usize>, MoveError> {
    let (sites, lowest, highest, code) = unsafe { search(base, moved) }?;
    if moved.is_empty() {
        return Ok(Vec::new());
    }

    let span = |m: &Moved| ((m.rva & 63) as usize + m.room.max(m.len) as usize).next_multiple_of(64);
    let total: usize = moved.iter().map(span).sum();
    let block = crate::tls::near_block(base + lowest as usize, (highest - lowest) as usize, total).map_err(|_| MoveError::NoRoom(total))? as usize;
    let mut homes = Vec::with_capacity(moved.len());
    let mut next = block;
    for m in moved {
        homes.push(next + (m.rva & 63) as usize);
        next += span(m);
    }
    let aimed: Vec<(u32, i32)> = sites
        .iter()
        .map(|s| {
            let delta = homes[s.range] as i64 - (base + moved[s.range].rva as usize) as i64;
            let old = unsafe { ((base + s.field as usize) as *const i32).read_unaligned() };
            i32::try_from(old as i64 + delta).map(|new| (s.field, new)).map_err(|_| MoveError::Reach(s.field))
        })
        .collect::<Result<_, _>>()?;

    unsafe {
        for (m, &home) in moved.iter().zip(&homes) {
            std::ptr::copy_nonoverlapping((base + m.rva as usize) as *const u8, home as *mut u8, m.len as usize);
        }
        for section in &code {
            let start = base + section.start as usize;
            let mut old = 0u32;
            if VirtualProtect(start as *const _, section.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err(MoveError::Protect(section.start));
            }
            for &(field, new) in aimed.iter().filter(|(field, _)| section.contains(field)) {
                ((base + field as usize) as *mut i32).write_unaligned(new);
            }
            VirtualProtect(start as *const _, section.len(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as *const _, section.len());
        }
    }
    tracing::debug!(ranges = moved.len(), references = aimed.len(), block = format_args!("{block:#x}"), bytes = total, "title data: moved");
    Ok(homes)
}

pub unsafe fn function_ends(base: usize, starts: &[u32]) -> Vec<Option<u32>> {
    let Some(layout) = (unsafe { cached_layout(base) }) else { return vec![None; starts.len()] };
    starts
        .iter()
        .map(|&start| {
            let i = layout.functions.partition_point(|&(begin, _)| begin < start);
            layout.functions.get(i).filter(|&&(begin, _)| begin == start).map(|&(_, end)| end).or_else(|| {
                let limit = layout.functions.get(i).map_or(u32::MAX, |&(begin, _)| begin).min(start.saturating_add(256));
                layout.functions.get(i.wrapping_sub(1)).is_none_or(|&(_, end)| end <= start).then_some(())?;
                let bytes = unsafe { std::slice::from_raw_parts((base + start as usize) as *const u8, (limit - start) as usize) };
                let mut decoder = Decoder::with_ip(64, bytes, start as u64, DecoderOptions::NONE);
                while decoder.can_decode() {
                    let ins = decoder.decode();
                    if ins.is_invalid() {
                        return None;
                    }
                    if ins.mnemonic() == iced_x86::Mnemonic::Ret {
                        return Some(ins.next_ip() as u32);
                    }
                }
                None
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_candidates(
        code: &[u8],
        start: u32,
        ranges: &[(u32, u32, usize)],
        lowest: u32,
        highest: u32,
    ) -> Vec<u32> {
        let mut out = Vec::new();
        for (i, w) in code.windows(4).enumerate() {
            let value = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            let next = start.wrapping_add(i as u32 + 4).wrapping_add(value);
            if next.wrapping_sub(lowest.wrapping_sub(4)) >= highest - lowest + 4 && value.wrapping_sub(lowest) >= highest - lowest {
                continue;
            }
            if [0u32, 1, 2, 4].iter().any(|&tail| holder(ranges, next.wrapping_add(tail)).is_some())
                || holder(ranges, value).is_some()
            {
                out.push(start + i as u32);
            }
        }
        out
    }

    #[test]
    fn candidate_scan_fast_paths_match_the_scalar_walk() {
        let ranges = [(0x1000u32, 0x100u32, 0usize), (0x1200, 0x40, 1)];
        let (lowest, highest) = (0x1000u32, 0x1240u32);
        let (span, w4) = (highest - lowest, highest - lowest + 4);
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_rand = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for start in [0x1400_0000u32, 0xffff_ff00u32] {
            for len in [0usize, 1, 3, 4, 7, 31, 34, 35, 36, 63, 64, 67, 100, 257] {
                let mut code: Vec<u8> = (0..len).map(|_| next_rand() as u8).collect();
                if len >= 4 {
                    for _ in 0..16 {
                        let offset = (next_rand() as usize) % (len - 3);
                        let target = lowest + (next_rand() as u32 % span);
                        let tail = [0u32, 1, 2, 4][(next_rand() as usize) % 4];
                        let value = match next_rand() % 4 {
                            0 => next_rand() as u32,
                            1 => target,
                            2 => target.wrapping_sub(start.wrapping_add(offset as u32 + 4)),
                            _ => target
                                .wrapping_sub(tail)
                                .wrapping_sub(start.wrapping_add(offset as u32 + 4)),
                        };
                        code[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                    }
                }
                let expected = reference_candidates(&code, start, &ranges, lowest, highest);
                let mut scalar = Vec::new();
                scan_scalar_from(&code, 0, start, &ranges, lowest, span, w4, &mut scalar);
                assert_eq!(scalar, expected, "scalar walk disagrees (len {len})");
                let mut fast = Vec::new();
                scan_candidates(&code, start, &ranges, lowest, highest, &mut fast);
                assert_eq!(fast, expected, "candidate scan disagrees (len {len}, start {start:#x})");
            }
        }
    }

    #[test]
    fn layout_is_cached_per_mapped_image() {
        let bytes = overrun_image();
        let base = bytes.as_ptr() as usize;
        let first = unsafe { cached_layout(base) }.expect("headers");
        let second = unsafe { cached_layout(base) }.expect("headers");
        assert!(Arc::ptr_eq(&first, &second), "a second layout was parsed for the same image");
    }

    fn overrun_image() -> Vec<u8> {
        let reloc_rva = 0x1000u32;
        let dir_rva = reloc_rva + 8;
        let size = dir_rva + 8;
        let mut bytes = vec![0u8; size as usize];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        let pe = 0x80usize;
        bytes[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        bytes[pe..pe + 4].copy_from_slice(b"PE\0\0");
        bytes[pe + 4..pe + 6].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        bytes[pe + 20..pe + 22].copy_from_slice(&112u16.to_le_bytes());
        let optional = pe + 24;
        bytes[optional..optional + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        bytes[optional + 56..optional + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        let d = optional + 112 + 8 * 5;
        bytes[d..d + 4].copy_from_slice(&reloc_rva.to_le_bytes());
        bytes[d + 4..d + 8].copy_from_slice(&8u32.to_le_bytes());
        bytes[reloc_rva as usize..reloc_rva as usize + 4].copy_from_slice(&0u32.to_le_bytes());
        bytes[reloc_rva as usize + 4..reloc_rva as usize + 8].copy_from_slice(&4096u32.to_le_bytes());
        for i in 0..(size as usize - reloc_rva as usize - 8) / 2 {
            let at = reloc_rva as usize + 8 + 2 * i;
            bytes[at..at + 2].copy_from_slice(&0xA000u16.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn layout_stops_at_the_relocation_directory_end() {
        let bytes = overrun_image();
        let base = bytes.as_ptr() as usize;
        let layout = unsafe { layout(base) }.expect("headers");
        assert!(
            layout.pointers.is_empty(),
            "walked past the relocation directory: {:?}",
            layout.pointers
        );
    }

    #[test]
    fn search_accepts_an_image_with_an_overlong_relocation_block() {
        let mut bytes = vec![0u8; 0x3000];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        let pe = 0x80usize;
        bytes[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        bytes[pe..pe + 4].copy_from_slice(b"PE\0\0");
        bytes[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        bytes[pe + 20..pe + 22].copy_from_slice(&112u16.to_le_bytes());
        let optional = pe + 24;
        bytes[optional..optional + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        bytes[optional + 56..optional + 60].copy_from_slice(&0x3000u32.to_le_bytes());
        let d = optional + 112 + 8 * 5;
        bytes[d..d + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[d + 4..d + 8].copy_from_slice(&8u32.to_le_bytes());
        bytes[0x1000..0x1004].copy_from_slice(&0x2000u32.to_le_bytes());
        bytes[0x1004..0x1008].copy_from_slice(&4096u32.to_le_bytes());
        bytes[0x1008..0x100A].copy_from_slice(&0xA000u16.to_le_bytes());
        let base = bytes.as_ptr() as usize;
        bytes[0x2000..0x2008].copy_from_slice(&((base + 0x2000) as u64).to_le_bytes());
        let moved = [Moved {
            rva: 0x2000,
            len: 0x100,
            room: 0x100,
            sites: 0,
            extra: &[],
            fields: &[],
        }];
        let result = unsafe { search(base, &moved) };
        assert!(result.is_ok(), "spurious rejection: {result:?}");
    }
}
