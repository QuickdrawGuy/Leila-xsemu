use std::collections::HashMap;
use std::ffi::c_void;

use anyhow::{Result, bail};
use iced_x86::{
    Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess,
    OpKind, Register,
};
use leila_pe::ImageInfo;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
    VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const TLS64_ADDRESS_OF_INDEX: usize = 16;
const LOAD_LEN: usize = 9;
const THUNK_SIZE: usize = 32;

static TITLE_INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

pub fn title_tls_index() -> Option<u32> {
    let index = TITLE_INDEX.load(std::sync::atomic::Ordering::Relaxed);
    (index != u32::MAX).then_some(index)
}

pub(crate) unsafe fn redirect(base: usize, info: &ImageInfo) -> Result<usize> {
    let Some(tls) = &info.tls else { return Ok(0) };
    let index_at = unsafe {
        ((base + tls.directory_rva as usize + TLS64_ADDRESS_OF_INDEX) as *const usize).read()
    } as *mut u32;
    let index = unsafe { index_at.read() };
    TITLE_INDEX.store(index, std::sync::atomic::Ordering::Relaxed);
    if index == 0 {
        return Ok(0);
    }
    let thunks = thunks(near(base, info.size_of_image as usize)?, index)?;
    let tls_idx_rva = (index_at as usize).wrapping_sub(base);
    let elide_on = elide_enabled();
    let keep_idx_on = flag_enabled("LEILA_TLS_KEEP_INDEX");
    let pdata_funcs: Vec<(u32, u32)> = if elide_on || keep_idx_on {
        read_pdata_funcs(base, info)
    } else {
        Vec::new()
    };
    let mut regions: Vec<(usize, usize, u32, usize)> = Vec::new();
    for section in info
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
    {
        let start = base + section.rva as usize;
        let len = section.virtual_size as usize;
        let mut old = 0;
        if unsafe { VirtualProtect(start as _, len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            bail!(
                "VirtualProtect(code) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        regions.push((start, len, old, section.rva as usize));
    }
    let mut elide_stats = ElideStats::default();
    let mut keep_idx_active = keep_idx_on && !pdata_funcs.is_empty() && !regions.is_empty();
    let mut keep_idx_stats = KeepIdxStats::default();
    let mut elide_skips: Vec<Vec<usize>> = Vec::with_capacity(regions.len());
    let mut keep_plans: Vec<Option<(Vec<usize>, Vec<ScaledRewrite>)>> =
        Vec::with_capacity(regions.len());
    for &(start, len, _, section_rva) in &regions {
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        let skip_inline = if elide_on && !pdata_funcs.is_empty() {
            let (skips, stats) =
                elide_dyn_tls_guards(code, section_rva, tls_idx_rva, index, &pdata_funcs);
            elide_stats.merge(stats);
            skips
        } else {
            Vec::new()
        };
        let plan = if keep_idx_active {
            match analyze_keep_tls_index(code, section_rva, &skip_inline, &pdata_funcs) {
                Some((extra_skips, rewrites, kstats)) => {
                    keep_idx_stats.merge(kstats);
                    Some((extra_skips, rewrites))
                }
                None => {
                    keep_idx_active = false;
                    tracing::warn!("static TLS: keep-index verification failed; falling back to _tls_index=0");
                    None
                }
            }
        } else {
            None
        };
        elide_skips.push(skip_inline);
        keep_plans.push(plan);
    }
    if !keep_idx_active {
        keep_idx_stats = KeepIdxStats::default();
    }
    let mut patched = 0;
    for (n, &(start, len, mut old, _)) in regions.iter().enumerate() {
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        let mut skip_inline = elide_skips[n].clone();
        if keep_idx_active
            && let Some((extra_skips, rewrites)) = &keep_plans[n]
        {
            for rw in rewrites {
                apply_scaled_to_zero_rewrite(code, *rw);
            }
            skip_inline.extend(extra_skips.iter().copied());
            skip_inline.sort_unstable();
            skip_inline.dedup();
        }
        let patched_here = patch(code, start, thunks, &skip_inline);
        unsafe {
            VirtualProtect(start as _, len, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as _, len);
        }
        patched += patched_here?;
    }
    if !keep_idx_active {
        unsafe { index_at.write(0) };
    }
    if elide_on || keep_idx_active {
        tracing::info!(
            index,
            keep_index = keep_idx_active,
            remaining_thunks = patched,
            guards_skipped = elide_stats.guards_skipped,
            slide_inlined = elide_stats.slide_inlined,
            cmp_je_nopped = elide_stats.cmp_je_nopped,
            scaled_native = keep_idx_stats.scaled_native,
            mixed_rewritten = keep_idx_stats.mixed_rewritten,
            "static TLS: redirected + dead guards elided + native scaled TLS kept (LEILA_TLS_ELIDE={}, LEILA_TLS_KEEP_INDEX={})",
            u8::from(elide_on),
            u8::from(keep_idx_active),
        );
    } else {
        tracing::info!(index, patched, "static TLS: redirected (LEILA_TLS_ELIDE=0, LEILA_TLS_KEEP_INDEX=0)");
    }
    Ok(patched)
}

fn parse_flag(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn flag_enabled(name: &str) -> bool {
    parse_flag(std::env::var(name).ok().as_deref())
}

pub(crate) fn elide_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| flag_enabled("LEILA_TLS_ELIDE"))
}

#[derive(Default, Clone, Copy, Debug)]
struct ElideStats {
    guards_skipped: usize,
    slide_inlined: usize,
    cmp_je_nopped: usize,
}

impl ElideStats {
    fn merge(&mut self, other: Self) {
        self.guards_skipped += other.guards_skipped;
        self.slide_inlined += other.slide_inlined;
        self.cmp_je_nopped += other.cmp_je_nopped;
    }
}

fn read_pdata_funcs(base: usize, info: &ImageInfo) -> Vec<(u32, u32)> {
    let Some(sec) = info
        .sections
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(".pdata"))
    else {
        return Vec::new();
    };
    let len = sec.virtual_size as usize;
    if len < 12 {
        return Vec::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts((base + sec.rva as usize) as *const u8, len) };
    let mut funcs = Vec::with_capacity(len / 12);
    for chunk in bytes.chunks_exact(12) {
        let begin = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let end = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        if end > begin {
            funcs.push((begin, end));
        }
    }
    funcs.sort_unstable_by_key(|&(b, _)| b);
    funcs
}

const DYN_TLS_INIT_SIG: [u8; 10] = [0x45, 0x33, 0xC0, 0x33, 0xC9, 0x41, 0x8D, 0x50, 0x02, 0xE9];

#[inline]
fn gpr_index(reg: Register) -> Option<u8> {
    match reg.full_register() {
        Register::RAX => Some(0),
        Register::RCX => Some(1),
        Register::RDX => Some(2),
        Register::RBX => Some(3),
        Register::RSP => Some(4),
        Register::RBP => Some(5),
        Register::RSI => Some(6),
        Register::RDI => Some(7),
        Register::R8 => Some(8),
        Register::R9 => Some(9),
        Register::R10 => Some(10),
        Register::R11 => Some(11),
        Register::R12 => Some(12),
        Register::R13 => Some(13),
        Register::R14 => Some(14),
        Register::R15 => Some(15),
        _ => None,
    }
}

#[inline]
fn match_gs_load(code: &[u8], pos: usize) -> Option<u8> {
    if pos + LOAD_LEN > code.len() {
        return None;
    }
    let c = &code[pos..pos + LOAD_LEN];
    let rex = c[1];
    let reg = ((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
    if c[0] == 0x65
        && (rex == 0x48 || rex == 0x4C)
        && c[2] == 0x8B
        && c[3] & 0xC7 == 0x04
        && c[4..] == [0x25, 0x58, 0, 0, 0]
        && reg != 4
    {
        Some(reg)
    } else {
        None
    }
}

#[inline]
fn match_self_deref(code: &[u8], pos: usize, len: usize, reg: u8) -> bool {
    if len != 3 || pos + 3 > code.len() || (reg & 7) == 4 || (reg & 7) == 5 {
        return false;
    }
    let hi = (reg >> 3) & 1;
    let lo = reg & 7;
    let expected_rex = 0x48 | (hi << 2) | hi;
    let expected_modrm = (lo << 3) | lo;
    code[pos] == expected_rex && code[pos + 1] == 0x8B && code[pos + 2] == expected_modrm
}

#[inline]
fn match_tls_index_load(
    code: &[u8],
    off: usize,
    len: usize,
    section_rva: usize,
    tls_idx_rva: usize,
) -> Option<u8> {
    let (base, hi) = if len == 6 {
        (off, 0u8)
    } else if len == 7 && code[off] == 0x44 {
        (off + 1, 8u8)
    } else {
        return None;
    };
    if code[base] != 0x8B || (code[base + 1] & 0xC7) != 0x05 {
        return None;
    }
    let disp = i32::from_le_bytes(code[base + 2..base + 6].try_into().unwrap()) as isize;
    let target_rva = (section_rva + base + 6).wrapping_add_signed(disp);
    if target_rva != tls_idx_rva {
        return None;
    }
    Some(hi | ((code[base + 1] >> 3) & 7))
}

#[inline]
fn match_tls_block_load(code: &[u8], off: usize, len: usize, arr_reg: u8, idx_reg: u8) -> Option<u8> {
    if len != 4 || off + 4 > code.len() {
        return None;
    }
    let rex = code[off];
    if !matches!(rex, 0x48 | 0x49 | 0x4A | 0x4B | 0x4C | 0x4D | 0x4E | 0x4F)
        || code[off + 1] != 0x8B
        || (code[off + 2] & 0xC7) != 0x04
        || (code[off + 3] & 0xC0) != 0xC0
    {
        return None;
    }
    let blk_reg = ((code[off + 2] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
    let sib_base = (code[off + 3] & 7) | if rex & 1 != 0 { 8 } else { 0 };
    let sib_idx = ((code[off + 3] >> 3) & 7) | if rex & 2 != 0 { 8 } else { 0 };
    if sib_base == arr_reg && sib_idx == idx_reg {
        Some(blk_reg)
    } else {
        None
    }
}

#[inline]
fn match_tls_guard_cmp(code: &[u8], off: usize, len: usize) -> Option<u8> {
    if len == 7
        && code[off] == 0x80
        && (code[off + 1] & 0xF8) == 0xB8
        && code[off + 2..off + 7] == [0x08, 0, 0, 0, 0]
    {
        Some(code[off + 1] & 7)
    } else if len == 8
        && code[off] == 0x41
        && code[off + 1] == 0x80
        && (code[off + 2] & 0xF8) == 0xB8
        && code[off + 3..off + 8] == [0x08, 0, 0, 0, 0]
    {
        Some(8 | (code[off + 2] & 7))
    } else {
        None
    }
}

fn fill_nops(mut dst: &mut [u8]) {
    const NOPS: [&[u8]; 9] = [
        &[0x90],
        &[0x66, 0x90],
        &[0x0F, 0x1F, 0x00],
        &[0x0F, 0x1F, 0x40, 0x00],
        &[0x0F, 0x1F, 0x44, 0x00, 0x00],
        &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
        &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
        &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
    ];
    while !dst.is_empty() {
        let take = dst.len().min(9);
        dst[..take].copy_from_slice(NOPS[take - 1]);
        dst = &mut dst[take..];
    }
}

fn emit_jmp_and_nop(code: &mut [u8], from: usize, to: usize, nop_end: usize) {
    let rel8 = (to as isize) - (from as isize + 2);
    let jmp_len = if (-128..=127).contains(&rel8) {
        code[from] = 0xEB;
        code[from + 1] = rel8 as i8 as u8;
        2
    } else {
        let rel32 = ((to as isize) - (from as isize + 5)) as i32;
        code[from] = 0xE9;
        code[from + 1..from + 5].copy_from_slice(&rel32.to_le_bytes());
        5
    };
    if from + jmp_len < nop_end {
        fill_nops(&mut code[from + jmp_len..nop_end]);
    }
}

#[inline]
fn inline_tls_len(index: u32) -> usize {
    if index * 8 <= 120 { 13 } else { 16 }
}

fn emit_slide_inline_tls(code: &mut [u8], at: usize, end: usize, reg: u8, index: u32) {
    let hi = (reg >> 3) & 1;
    let lo = reg & 7;
    code[at..at + 9].copy_from_slice(&[
        0x65,
        0x48 | (hi << 2),
        0x8B,
        (lo << 3) | 4,
        0x25,
        0x58,
        0x00,
        0x00,
        0x00,
    ]);
    let disp = index * 8;
    let written = if disp <= 120 {
        code[at + 9] = 0x48 | (hi << 2) | hi;
        code[at + 10] = 0x8B;
        code[at + 11] = 0x40 | (lo << 3) | lo;
        code[at + 12] = disp as u8;
        13
    } else {
        code[at + 9] = 0x48 | (hi << 2) | hi;
        code[at + 10] = 0x8B;
        code[at + 11] = 0x80 | (lo << 3) | lo;
        code[at + 12..at + 16].copy_from_slice(&disp.to_le_bytes());
        16
    };
    if at + written < end {
        if end - (at + written) <= 9 {
            fill_nops(&mut code[at + written..end]);
        } else {
            emit_jmp_and_nop(code, at + written, end, end);
        }
    }
}

#[inline]
fn has_interior_target(
    targets: &HashMap<u64, usize>,
    start: u64,
    end: u64,
    ignore_one: Option<u64>,
) -> bool {
    targets.iter().any(|(&t, &cnt)| {
        t > start && t < end && (cnt > 1 || ignore_one != Some(t))
    })
}

fn is_reg_dead_at(
    insns: &[Instruction],
    addr_to_idx: &HashMap<u64, usize>,
    factory: &mut InstructionInfoFactory,
    start_idx: usize,
    reg: u8,
) -> bool {
    if !matches!(reg, 0 | 1 | 2 | 8 | 9 | 10 | 11) {
        return false;
    }
    let mut visited = vec![false; insns.len()];
    let mut stack = vec![start_idx];
    while let Some(mut idx) = stack.pop() {
        loop {
            if idx >= insns.len() {
                return false;
            }
            if visited[idx] {
                break;
            }
            visited[idx] = true;
            let ins = &insns[idx];
            let info = factory.info(ins);
            let mut full_write = false;
            for ur in info.used_registers() {
                if gpr_index(ur.register()) != Some(reg) {
                    continue;
                }
                match ur.access() {
                    OpAccess::Read
                    | OpAccess::CondRead
                    | OpAccess::ReadWrite
                    | OpAccess::ReadCondWrite => return false,
                    OpAccess::Write => {
                        if ur.register().size() >= 4 {
                            full_write = true;
                        }
                    }
                    _ => {}
                }
            }
            match ins.flow_control() {
                FlowControl::Next => {
                    if full_write {
                        break;
                    }
                    idx += 1;
                }
                FlowControl::Return => {
                    if reg == 0 {
                        return false;
                    }
                    break;
                }
                FlowControl::Call => {
                    if matches!(reg, 10 | 11) {
                        break;
                    }
                    return false;
                }
                FlowControl::UnconditionalBranch => {
                    if full_write {
                        break;
                    }
                    let Some(&tgt) = addr_to_idx.get(&ins.near_branch_target()) else {
                        return false;
                    };
                    idx = tgt;
                }
                FlowControl::ConditionalBranch => {
                    if full_write {
                        break;
                    }
                    let Some(&tgt) = addr_to_idx.get(&ins.near_branch_target()) else {
                        return false;
                    };
                    stack.push(tgt);
                    idx += 1;
                }
                _ => return false,
            }
        }
    }
    true
}

fn are_regs_dead_at(
    insns: &[Instruction],
    addr_to_idx: &HashMap<u64, usize>,
    factory: &mut InstructionInfoFactory,
    start_idx: usize,
    mut mask: u16,
) -> bool {
    while mask != 0 {
        let reg = mask.trailing_zeros() as u8;
        mask &= mask - 1;
        if !is_reg_dead_at(insns, addr_to_idx, factory, start_idx, reg) {
            return false;
        }
    }
    true
}

fn elide_dyn_tls_guards(
    code: &mut [u8],
    section_rva: usize,
    tls_idx_rva: usize,
    index: u32,
    pdata_funcs: &[(u32, u32)],
) -> (Vec<usize>, ElideStats) {
    let mut skip_inline = Vec::new();
    let mut stats = ElideStats::default();
    let n = code.len();
    let sec_end_rva = section_rva + n;

    let Some(init_off) = code
        .windows(DYN_TLS_INIT_SIG.len())
        .position(|w| w == DYN_TLS_INIT_SIG)
    else {
        return (skip_inline, stats);
    };
    let init_rva = (section_rva + init_off) as u64;

    let mut target_funcs: Vec<(u32, u32)> = Vec::new();
    let mut pos = 0usize;
    while pos + 5 <= n {
        if code[pos] == 0xE8 {
            let rel = i32::from_le_bytes(code[pos + 1..pos + 5].try_into().unwrap()) as isize;
            if (pos + 5).checked_add_signed(rel) == Some(init_off) {
                let call_rva = (section_rva + pos) as u32;
                let idx = pdata_funcs.partition_point(|&(b, _)| b <= call_rva);
                if idx > 0 {
                    let (fb, fe) = pdata_funcs[idx - 1];
                    if call_rva >= fb
                        && call_rva < fe
                        && (fb as usize) >= section_rva
                        && (fe as usize) <= sec_end_rva
                    {
                        target_funcs.push((fb, fe));
                    }
                }
            }
        }
        pos += 1;
    }
    target_funcs.sort_unstable();
    target_funcs.dedup();

    let mut factory = InstructionInfoFactory::new();
    let mut insns: Vec<Instruction> = Vec::new();
    let mut addr_to_idx: HashMap<u64, usize> = HashMap::new();
    let mut branch_targets: HashMap<u64, usize> = HashMap::new();
    let inline_len = inline_tls_len(index);

    for (fb, fe) in target_funcs {
        let fb_off = (fb as usize) - section_rva;
        let fe_off = (fe as usize) - section_rva;
        insns.clear();
        addr_to_idx.clear();
        branch_targets.clear();

        let mut decoder = Decoder::with_ip(64, &code[fb_off..fe_off], fb as u64, DecoderOptions::NONE);
        let mut has_indirect_branch = false;
        while decoder.can_decode() {
            let ins = decoder.decode();
            if ins.is_invalid() {
                break;
            }
            let idx = insns.len();
            addr_to_idx.insert(ins.ip(), idx);
            match ins.flow_control() {
                FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch => {
                    *branch_targets.entry(ins.near_branch_target()).or_insert(0) += 1;
                }
                FlowControl::IndirectBranch => {
                    has_indirect_branch = true;
                }
                _ => {}
            }
            insns.push(ins);
        }
        if insns.len() < 3 {
            continue;
        }

        let mut patched_until = 0usize;
        for k in 0..insns.len() - 1 {
            if k < patched_until {
                continue;
            }
            let cmp_ins = &insns[k];
            if cmp_ins.mnemonic() != Mnemonic::Cmp {
                continue;
            }
            let cmp_off = (cmp_ins.ip() as usize) - section_rva;
            let Some(blk_reg) = match_tls_guard_cmp(code, cmp_off, cmp_ins.len()) else {
                continue;
            };

            let j_ins = &insns[k + 1];
            let guard_kind = match j_ins.mnemonic() {
                Mnemonic::Jne => {
                    let after_addr = j_ins.near_branch_target();
                    let Some(&after_idx) = addr_to_idx.get(&after_addr) else {
                        continue;
                    };
                    if after_idx <= k + 2 {
                        continue;
                    }
                    let mut saw_init = false;
                    let mut pure_cold = true;
                    for c_ins in &insns[k + 2..after_idx] {
                        match c_ins.flow_control() {
                            FlowControl::Next => {}
                            FlowControl::Call if c_ins.near_branch_target() == init_rva => {
                                saw_init = true;
                            }
                            _ => {
                                pure_cold = false;
                                break;
                            }
                        }
                    }
                    if !saw_init || !pure_cold {
                        continue;
                    }
                    Some((true, after_idx, after_addr))
                }
                Mnemonic::Je => {
                    let cold_addr = j_ins.near_branch_target();
                    let Some(&cold_idx) = addr_to_idx.get(&cold_addr) else {
                        continue;
                    };
                    let cold_ins = &insns[cold_idx];
                    if cold_ins.flow_control() != FlowControl::Call
                        || cold_ins.near_branch_target() != init_rva
                    {
                        continue;
                    }
                    let after_idx = k + 2;
                    let after_addr = j_ins.next_ip();
                    Some((false, after_idx, after_addr))
                }
                _ => None,
            };
            let Some((is_inline_jne, after_idx, after_addr)) = guard_kind else {
                continue;
            };
            let after_off = (after_addr as usize) - section_rva;

            let contiguous = if k >= 3 && k - 3 >= patched_until {
                let i0 = &insns[k - 3];
                let i1 = &insns[k - 2];
                let i2 = &insns[k - 1];
                let o0 = (i0.ip() as usize) - section_rva;
                let o1 = (i1.ip() as usize) - section_rva;
                let o2 = (i2.ip() as usize) - section_rva;
                let regs = if let (Some(idx_reg), Some(arr_reg)) = (
                    match_tls_index_load(code, o0, i0.len(), section_rva, tls_idx_rva),
                    if i1.len() == LOAD_LEN {
                        match_gs_load(code, o1)
                    } else {
                        None
                    },
                ) {
                    Some((idx_reg, arr_reg))
                } else if let (Some(arr_reg), Some(idx_reg)) = (
                    if i0.len() == LOAD_LEN {
                        match_gs_load(code, o0)
                    } else {
                        None
                    },
                    match_tls_index_load(code, o1, i1.len(), section_rva, tls_idx_rva),
                ) {
                    Some((idx_reg, arr_reg))
                } else {
                    None
                };
                if let Some((idx_reg, arr_reg)) = regs
                    && match_tls_block_load(code, o2, i2.len(), arr_reg, idx_reg) == Some(blk_reg)
                {
                    Some((i0.ip(), o0, idx_reg, arr_reg))
                } else {
                    None
                }
            } else {
                None
            };

            let own_after = is_inline_jne.then_some(after_addr);
            if let Some((g_start_addr, g_start_off, idx_reg, arr_reg)) = contiguous {
                let guard_mask = (1u16 << idx_reg) | (1u16 << arr_reg) | (1u16 << blk_reg);

                if !has_indirect_branch && after_idx + 1 < insns.len() {
                    let s0 = &insns[after_idx];
                    let s1 = &insns[after_idx + 1];
                    let s0_off = (s0.ip() as usize) - section_rva;
                    let s1_off = (s1.ip() as usize) - section_rva;
                    let end_addr = s1.next_ip();
                    let end_off = (end_addr as usize) - section_rva;
                    if s0.len() == LOAD_LEN
                        && let Some(nr) = match_gs_load(code, s0_off)
                        && match_self_deref(code, s1_off, s1.len(), nr)
                        && end_off - g_start_off >= inline_len
                        && !has_interior_target(&branch_targets, g_start_addr, end_addr, own_after)
                        && are_regs_dead_at(
                            &insns,
                            &addr_to_idx,
                            &mut factory,
                            after_idx + 2,
                            guard_mask & !(1u16 << nr),
                        )
                    {
                        emit_slide_inline_tls(code, g_start_off, end_off, nr, index);
                        skip_inline.push(g_start_off);
                        stats.guards_skipped += 1;
                        stats.slide_inlined += 1;
                        patched_until = after_idx + 2;
                        continue;
                    }
                }

                if !has_interior_target(&branch_targets, g_start_addr, after_addr, None)
                    && are_regs_dead_at(&insns, &addr_to_idx, &mut factory, after_idx, guard_mask)
                {
                    emit_jmp_and_nop(code, g_start_off, after_off, after_off);
                    stats.guards_skipped += 1;
                    patched_until = after_idx;
                    continue;
                }
            }

            if !has_interior_target(&branch_targets, cmp_ins.ip(), after_addr, None) {
                if is_inline_jne {
                    emit_jmp_and_nop(code, cmp_off, after_off, after_off);
                } else {
                    fill_nops(&mut code[cmp_off..after_off]);
                }
                stats.cmp_je_nopped += 1;
                patched_until = after_idx;
            }
        }
    }

    skip_inline.sort_unstable();
    (skip_inline, stats)
}

#[derive(Default, Clone, Copy, Debug)]
struct KeepIdxStats {
    scaled_native: usize,
    mixed_rewritten: usize,
}

impl KeepIdxStats {
    fn merge(&mut self, other: Self) {
        self.scaled_native += other.scaled_native;
        self.mixed_rewritten += other.mixed_rewritten;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScaledRewrite {
    off: usize,
    len: usize,
    dst_reg: u8,
    base_reg: u8,
}

fn apply_scaled_to_zero_rewrite(code: &mut [u8], rw: ScaledRewrite) {
    debug_assert!(rw.len >= 4 && rw.base_reg != 4);
    let hi_b = (rw.dst_reg >> 3) & 1;
    let lo_b = rw.dst_reg & 7;
    let hi_a = (rw.base_reg >> 3) & 1;
    let lo_a = rw.base_reg & 7;
    let rex = 0x48 | (hi_b << 2) | hi_a;
    let written = if lo_a == 4 {
        code[rw.off..rw.off + 4].copy_from_slice(&[rex, 0x8B, (lo_b << 3) | 4, 0x24]);
        4
    } else if lo_a == 5 {
        code[rw.off..rw.off + 4].copy_from_slice(&[rex, 0x8B, 0x40 | (lo_b << 3) | 5, 0x00]);
        4
    } else {
        code[rw.off..rw.off + 3].copy_from_slice(&[rex, 0x8B, (lo_b << 3) | lo_a]);
        3
    };
    if written < rw.len {
        fill_nops(&mut code[rw.off + written..rw.off + rw.len]);
    }
}

#[inline]
fn as_scaled_tls_load(ins: &Instruction, reg: u8) -> Option<u8> {
    if ins.mnemonic() != Mnemonic::Mov
        || ins.len() < 4
        || ins.op0_kind() != OpKind::Register
        || ins.op0_register().size() != 8
        || ins.op1_kind() != OpKind::Memory
        || gpr_index(ins.memory_base()) != Some(reg)
        || ins.memory_index() == Register::None
        || ins.memory_index_scale() != 8
        || ins.memory_displacement64() != 0
    {
        return None;
    }
    if gpr_index(ins.memory_index()) == Some(reg) {
        return None;
    }
    gpr_index(ins.op0_register())
}

#[inline]
fn is_pure_zero_deref(ins: &Instruction, reg: u8) -> bool {
    let mem_idx = if ins.op0_kind() == OpKind::Memory {
        0
    } else if ins.op_count() > 1 && ins.op1_kind() == OpKind::Memory {
        1
    } else {
        return false;
    };
    if gpr_index(ins.memory_base()) != Some(reg)
        || ins.memory_index() != Register::None
        || ins.memory_displacement64() != 0
    {
        return false;
    }
    let other = 1 - mem_idx;
    if other < ins.op_count() && ins.op_kind(other) == OpKind::Register {
        if gpr_index(ins.op_register(other)) == Some(reg) {
            return ins.mnemonic() == Mnemonic::Mov && other == 0;
        }
    }
    true
}

fn analyze_keep_tls_index(
    code: &[u8],
    section_rva: usize,
    already_skipped: &[usize],
    pdata_funcs: &[(u32, u32)],
) -> Option<(Vec<usize>, Vec<ScaledRewrite>, KeepIdxStats)> {
    let n = code.len();
    let sec_end_rva = section_rva + n;
    let mut skip_cursor = 0usize;
    let mut func_sites: HashMap<(u32, u32), Vec<usize>> = HashMap::new();

    let mut leaf_sites: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    while pos + LOAD_LEN <= n {
        while skip_cursor < already_skipped.len() && already_skipped[skip_cursor] < pos {
            skip_cursor += 1;
        }
        if skip_cursor < already_skipped.len() && already_skipped[skip_cursor] == pos {
            skip_cursor += 1;
            pos += LOAD_LEN;
            continue;
        }
        if match_gs_load(code, pos).is_some() {
            let rva = (section_rva + pos) as u32;
            let idx = pdata_funcs.partition_point(|&(b, _)| b <= rva);
            if idx > 0 {
                let (fb, fe) = pdata_funcs[idx - 1];
                if rva >= fb
                    && rva < fe
                    && (fb as usize) >= section_rva
                    && (fe as usize) <= sec_end_rva
                {
                    func_sites.entry((fb, fe)).or_default().push(pos);
                    pos += LOAD_LEN;
                    continue;
                }
            }
            let gap_end_rva = if idx < pdata_funcs.len() {
                (pdata_funcs[idx].0 as usize).min(sec_end_rva)
            } else {
                sec_end_rva
            };
            if gap_end_rva < section_rva + pos + LOAD_LEN {
                tracing::warn!(rva = format_args!("{:#x}", rva), "keep-index: leaf site past gap_end");
                return None;
            }
            leaf_sites.push((pos, gap_end_rva - section_rva));
            pos += LOAD_LEN;
        } else {
            pos += 1;
        }
    }

    let mut extra_skips = Vec::new();
    let mut rewrites = Vec::new();
    let mut stats = KeepIdxStats::default();
    let mut factory = InstructionInfoFactory::new();
    let mut insns: Vec<Instruction> = Vec::new();
    let mut addr_to_idx: HashMap<u64, usize> = HashMap::new();

    let mut analyze_unit = |unit_insns: &[Instruction],
                            unit_a2i: &HashMap<u64, usize>,
                            site_offs: &[usize],
                            unit_rva: u32|
     -> Option<()> {
        struct SiteInfo {
            off: usize,
            reg: u8,
            scaled_uses: Vec<(usize, u8)>,
            thunked: bool,
        }
        let mut sites: Vec<SiteInfo> = Vec::with_capacity(site_offs.len());
        for &off in site_offs {
            let rva = (section_rva + off) as u64;
            let Some(&s_idx) = unit_a2i.get(&rva) else {
                tracing::warn!(
                    unit = format_args!("{:#x}", unit_rva),
                    site = format_args!("{:#x}", rva),
                    "keep-index: site not aligned in decoded unit"
                );
                return None;
            };
            let reg = match_gs_load(code, off)?;
            let mut visited = vec![false; unit_insns.len()];
            let mut stack = vec![s_idx + 1];
            let mut scaled_uses: Vec<(usize, u8)> = Vec::new();
            let mut has_zero = false;
            let mut has_other = false;

            while let Some(mut idx) = stack.pop() {
                loop {
                    if idx >= unit_insns.len() {
                        has_other = true;
                        break;
                    }
                    if visited[idx] {
                        break;
                    }
                    visited[idx] = true;
                    let ins = &unit_insns[idx];
                    let info = factory.info(ins);
                    let mut reads_reg = false;
                    let mut full_write = false;
                    for ur in info.used_registers() {
                        if gpr_index(ur.register()) != Some(reg) {
                            continue;
                        }
                        match ur.access() {
                            OpAccess::Read
                            | OpAccess::CondRead
                            | OpAccess::ReadWrite
                            | OpAccess::ReadCondWrite => reads_reg = true,
                            OpAccess::Write => {
                                if ur.register().size() >= 4 {
                                    full_write = true;
                                }
                            }
                            _ => {}
                        }
                    }

                    if reads_reg {
                        if let Some(dst_reg) = as_scaled_tls_load(ins, reg) {
                            scaled_uses.push((idx, dst_reg));
                        } else if is_pure_zero_deref(ins, reg) {
                            has_zero = true;
                        } else {
                            if ins.memory_index() != Register::None
                                && ins.memory_index_scale() == 8
                                && gpr_index(ins.memory_base()) == Some(reg)
                            {
                                tracing::warn!(
                                    site = format_args!("{:#x}", rva),
                                    use_rva = format_args!("{:#x}", ins.ip()),
                                    mnemonic = ?ins.mnemonic(),
                                    "keep-index: unsupported scaled TLS use"
                                );
                                return None;
                            }
                            has_other = true;
                        }
                    }

                    match ins.flow_control() {
                        FlowControl::Next => {
                            if full_write {
                                break;
                            }
                            idx += 1;
                        }
                        FlowControl::Return => break,
                        FlowControl::Call => {
                            if full_write {
                                break;
                            }
                            if matches!(reg, 0 | 1 | 2 | 8 | 9 | 10 | 11) {
                                break;
                            }
                            idx += 1;
                        }
                        FlowControl::UnconditionalBranch => {
                            if full_write {
                                break;
                            }
                            if let Some(&tgt) = unit_a2i.get(&ins.near_branch_target()) {
                                idx = tgt;
                            } else {
                                break;
                            }
                        }
                        FlowControl::ConditionalBranch => {
                            if full_write {
                                break;
                            }
                            let Some(&tgt) = unit_a2i.get(&ins.near_branch_target()) else {
                                has_other = true;
                                break;
                            };
                            stack.push(tgt);
                            idx += 1;
                        }
                        FlowControl::IndirectBranch => {
                            if full_write {
                                break;
                            }
                            has_other = true;
                            break;
                        }
                        _ => {
                            has_other = true;
                            break;
                        }
                    }
                }
            }

            let thunked = has_zero || has_other || scaled_uses.is_empty();
            sites.push(SiteInfo {
                off,
                reg,
                scaled_uses,
                thunked,
            });
        }

        loop {
            let mut changed = false;
            let mut thunked_scaled: HashMap<usize, u8> = HashMap::new();
            for s in &sites {
                if s.thunked {
                    for &(u_idx, _) in &s.scaled_uses {
                        thunked_scaled.insert(u_idx, s.reg);
                    }
                }
            }
            for s in &mut sites {
                if !s.thunked
                    && s.scaled_uses
                        .iter()
                        .any(|&(u_idx, _)| thunked_scaled.contains_key(&u_idx))
                {
                    s.thunked = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut func_rewrites: HashMap<usize, ScaledRewrite> = HashMap::new();
        for s in &sites {
            if !s.thunked {
                extra_skips.push(s.off);
                stats.scaled_native += 1;
            } else {
                for &(u_idx, dst_reg) in &s.scaled_uses {
                    let ins = &unit_insns[u_idx];
                    let rw = ScaledRewrite {
                        off: (ins.ip() as usize) - section_rva,
                        len: ins.len(),
                        dst_reg,
                        base_reg: s.reg,
                    };
                    if let Some(prev) = func_rewrites.insert(u_idx, rw) {
                        if prev != rw {
                            tracing::warn!(
                                use_rva = format_args!("{:#x}", ins.ip()),
                                "keep-index: conflicting base/dst regs at scaled rewrite"
                            );
                            return None;
                        }
                    }
                }
            }
        }
        stats.mixed_rewritten += func_rewrites.len();
        rewrites.extend(func_rewrites.into_values());
        Some(())
    };

    let mut sorted_funcs: Vec<((u32, u32), Vec<usize>)> = func_sites.into_iter().collect();
    sorted_funcs.sort_unstable_by_key(|&((fb, _), _)| fb);

    for ((fb, fe), site_offs) in sorted_funcs {
        let fb_off = (fb as usize) - section_rva;
        let fe_off = (fe as usize) - section_rva;
        insns.clear();
        addr_to_idx.clear();

        let mut decoder = Decoder::with_ip(64, &code[fb_off..fe_off], fb as u64, DecoderOptions::NONE);
        while decoder.can_decode() {
            let ins = decoder.decode();
            if ins.is_invalid() {
                tracing::warn!(
                    func = format_args!("{:#x}..{:#x}", fb, fe),
                    bad_rva = format_args!("{:#x}", ins.ip()),
                    "keep-index: invalid instruction in .pdata func"
                );
                return None;
            }
            addr_to_idx.insert(ins.ip(), insns.len());
            insns.push(ins);
        }
        analyze_unit(&insns, &addr_to_idx, &site_offs, fb)?;
    }

    let mut leaf_i = 0usize;
    while leaf_i < leaf_sites.len() {
        let (start_off, gap_end_off) = leaf_sites[leaf_i];
        let start_rva = (section_rva + start_off) as u32;
        insns.clear();
        addr_to_idx.clear();
        let mut decoder = Decoder::with_ip(
            64,
            &code[start_off..gap_end_off],
            start_rva as u64,
            DecoderOptions::NONE,
        );
        let mut decode_end_off = start_off;
        while decoder.can_decode() {
            let ins = decoder.decode();
            if ins.is_invalid() || ins.mnemonic() == Mnemonic::Int3 {
                break;
            }
            addr_to_idx.insert(ins.ip(), insns.len());
            decode_end_off = (ins.next_ip() as usize) - section_rva;
            insns.push(ins);
        }
        let mut group = vec![start_off];
        leaf_i += 1;
        while leaf_i < leaf_sites.len() && leaf_sites[leaf_i].0 < decode_end_off {
            group.push(leaf_sites[leaf_i].0);
            leaf_i += 1;
        }
        analyze_unit(&insns, &addr_to_idx, &group, start_rva)?;
    }

    Some((extra_skips, rewrites, stats))
}

fn find_byte(hay: &[u8], needle: u8) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if hay.len() >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { find_byte_avx2(hay, needle) };
        }
        if hay.len() >= 16 {
            return unsafe { find_byte_sse2(hay, needle) };
        }
    }
    hay.iter().position(|&b| b == needle)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_byte_avx2(hay: &[u8], needle: u8) -> Option<usize> {
    use std::arch::x86_64::*;
    let tag = _mm256_set1_epi8(needle as i8);
    let ptr = hay.as_ptr();
    let mut i = 0usize;
    while i + 32 <= hay.len() {
        let eq = unsafe {
            let v = _mm256_loadu_si256(ptr.add(i).cast());
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, tag)) as u32
        };
        if eq != 0 {
            return Some(i + eq.trailing_zeros() as usize);
        }
        i += 32;
    }
    while i < hay.len() {
        if hay[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn find_byte_sse2(hay: &[u8], needle: u8) -> Option<usize> {
    use std::arch::x86_64::*;
    let tag = _mm_set1_epi8(needle as i8);
    let ptr = hay.as_ptr();
    let mut i = 0usize;
    while i + 16 <= hay.len() {
        let eq = unsafe {
            let v = _mm_loadu_si128(ptr.add(i).cast());
            _mm_movemask_epi8(_mm_cmpeq_epi8(v, tag)) as u32
        };
        if eq != 0 {
            return Some(i + eq.trailing_zeros() as usize);
        }
        i += 16;
    }
    while i < hay.len() {
        if hay[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn patch(code: &mut [u8], at: usize, thunks: usize, skip_inline: &[usize]) -> Result<usize> {
    let mut count = 0;
    let mut skip_cursor = 0usize;
    let mut i = 0usize;
    if code.len() < LOAD_LEN {
        return Ok(0);
    }
    let limit = code.len() - (LOAD_LEN - 1);
    while i < limit {
        while skip_cursor < skip_inline.len() && skip_inline[skip_cursor] < i {
            skip_cursor += 1;
        }
        if skip_cursor < skip_inline.len() && skip_inline[skip_cursor] == i {
            skip_cursor += 1;
            i += LOAD_LEN;
            continue;
        }
        let bound = match skip_inline.get(skip_cursor) {
            Some(&skip) => skip.min(limit),
            None => limit,
        };
        let Some(hit) = find_byte(&code[i..bound], 0x65).map(|j| i + j) else {
            if skip_cursor < skip_inline.len() && skip_inline[skip_cursor] < limit {
                i = skip_inline[skip_cursor];
                continue;
            }
            break;
        };
        let c = &code[hit..hit + LOAD_LEN];
        let rex = c[1];
        let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
        if c[0] == 0x65
            && (rex == 0x48 || rex == 0x4C)
            && c[2] == 0x8B
            && c[3] & 0xC7 == 0x04
            && c[4..] == [0x25, 0x58, 0, 0, 0]
            && reg != 4
        {
            let rel = (thunks + reg * THUNK_SIZE) as i64 - (at + hit + 5) as i64;
            let Ok(rel) = i32::try_from(rel) else {
                bail!("TLS thunk out of rel32 reach");
            };
            code[hit] = 0xE8;
            code[hit + 1..hit + 5].copy_from_slice(&rel.to_le_bytes());
            code[hit + 5..hit + 9].copy_from_slice(&[0x0F, 0x1F, 0x40, 0x00]);
            count += 1;
            i = hit + LOAD_LEN;
        } else {
            i = hit + 1;
        }
    }
    Ok(count)
}

fn thunks(block: *mut u8, index: u32) -> Result<usize> {
    let disp = (index * 8).to_le_bytes();
    for reg in 0..16u8 {
        let (r, low) = (reg >> 3, reg & 7);
        let mut code = vec![0x65, 0x48 | r << 2, 0x8B, low << 3 | 4, 0x25, 0x58, 0, 0, 0];
        code.extend([0x48 | r << 2 | r, 0x8D, 0x80 | low << 3 | low]);
        if low == 4 {
            code.push(0x24);
        }
        code.extend(disp);
        code.push(0xC3);
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                block.add(usize::from(reg) * THUNK_SIZE),
                code.len(),
            )
        };
    }
    let mut old = 0;
    if unsafe { VirtualProtect(block as _, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!(
            "VirtualProtect(TLS thunks) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), block as _, 4096);
    }
    Ok(block as usize)
}

pub(crate) fn near(base: usize, size: usize) -> Result<*mut u8> {
    near_block(base, size, 4096)
}

pub(crate) fn near_block(base: usize, size: usize, len: usize) -> Result<*mut u8> {
    const GRANULE: usize = 0x1_0000;
    if size >= 1 << 30 {
        bail!("image too large for a page of ours within rel32 reach");
    }
    let above = (base + size).next_multiple_of(GRANULE);
    for k in 0..(1usize << 14) {
        for hint in [
            base.checked_sub(len.next_multiple_of(GRANULE) + k * GRANULE),
            Some(above + k * GRANULE),
        ] {
            let Some(hint) = hint else { continue };
            let p = unsafe {
                VirtualAlloc(
                    hint as *const c_void,
                    len,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if !p.is_null() {
                return Ok(p.cast());
            }
        }
    }
    bail!("no free page near the image")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOAD: [u8; LOAD_LEN] = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0];

    fn buffer() -> Vec<u8> {
        let mut code = vec![0xCC; 16];
        code[..LOAD_LEN].copy_from_slice(&LOAD);
        code
    }

    #[test]
    fn patch_rewrites_load_within_reach() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_7FF6_9000_0000;
        let mut code = buffer();
        let count = patch(&mut code, at, thunks, &[]).unwrap();
        assert_eq!(count, 1);
        assert_eq!(code[0], 0xE8);
        let rel = (thunks + 0 * THUNK_SIZE) as i64 - (at + 5) as i64;
        assert_eq!(code[1..5], i32::try_from(rel).unwrap().to_le_bytes());
        assert_eq!(code[5..9], [0x0F, 0x1F, 0x40, 0x00]);
    }

    #[test]
    fn patch_bails_without_writing_when_thunk_out_of_reach() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_01A0_0000_0000;
        let mut code = buffer();
        let before = code.clone();
        let err = patch(&mut code, at, thunks, &[]).unwrap_err();
        assert!(err.to_string().contains("rel32"), "{err}");
        assert_eq!(code, before, "code must be untouched on bail");
    }

    #[test]
    fn slide_inline_encodes_valid_x64_and_skips_thunk_patch() {
        let mut code = vec![0x90u8; 48];
        emit_slide_inline_tls(&mut code, 0, 45, 0, 2);
        assert_eq!(&code[0..9], &[0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0]);
        assert_eq!(&code[9..13], &[0x48, 0x8B, 0x40, 16]);
        assert_eq!(code[13], 0xEB);
        assert_eq!(code[14], 30);
        let patched = patch(&mut code, 0x7FF6_8000_0000, 0x7FF6_9000_0000, &[0]).unwrap();
        assert_eq!(patched, 0);

        let mut code32 = vec![0x90u8; 48];
        emit_slide_inline_tls(&mut code32, 0, 45, 0, 18);
        assert_eq!(&code32[0..9], &[0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0]);
        assert_eq!(&code32[9..16], &[0x48, 0x8B, 0x80, 144, 0, 0, 0]);
        assert_eq!(code32[16], 0xEB);
        assert_eq!(code32[17], 27);
        let patched32 = patch(&mut code32, 0x7FF6_8000_0000, 0x7FF6_9000_0000, &[0]).unwrap();
        assert_eq!(patched32, 0);
    }

    #[test]
    fn elide_preserves_preceding_sub_rsp_0x48_and_slides_disp32() {
        let section_rva = 0x1000usize;
        let tls_idx_rva = 0x5000usize;
        let mut code = Vec::new();
        code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x48]);
        let disp = (tls_idx_rva as isize - (section_rva + 10) as isize) as i32;
        code.extend_from_slice(&[0x8B, 0x05]);
        code.extend_from_slice(&disp.to_le_bytes());
        code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25, 0x58, 0, 0, 0]);
        code.extend_from_slice(&[0x48, 0x8B, 0x04, 0xC1]);
        code.extend_from_slice(&[0x80, 0xB8, 0x08, 0, 0, 0, 0]);
        code.extend_from_slice(&[0x75, 0x05]);
        let call_rel = (64isize - 37isize) as i32;
        code.push(0xE8);
        code.extend_from_slice(&call_rel.to_le_bytes());
        code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0]);
        code.extend_from_slice(&[0x48, 0x8B, 0x00]);
        code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x48]);
        code.push(0xC3);
        let fn_end = section_rva + code.len();
        code.resize(64, 0xCC);
        code.extend_from_slice(&DYN_TLS_INIT_SIG);
        code.extend_from_slice(&[0, 0, 0, 0]);

        let pdata = [(section_rva as u32, fn_end as u32)];
        let (skips, stats) = elide_dyn_tls_guards(&mut code, section_rva, tls_idx_rva, 18, &pdata);
        assert_eq!(&code[0..4], &[0x48, 0x83, 0xEC, 0x48], "sub rsp, 0x48 must stay intact");
        assert_eq!(stats.slide_inlined, 1);
        assert_eq!(stats.guards_skipped, 1);
        assert_eq!(skips, vec![4]);
        assert_eq!(&code[4..13], &[0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0]);
        assert_eq!(&code[13..20], &[0x48, 0x8B, 0x80, 144, 0, 0, 0]);
    }

    #[test]
    fn elide_keeps_guard_setup_when_blk_reg_live_after_jne() {
        let section_rva = 0x1000usize;
        let tls_idx_rva = 0x5000usize;
        let mut code = Vec::new();
        let disp = (tls_idx_rva as isize - (section_rva + 6) as isize) as i32;
        code.extend_from_slice(&[0x8B, 0x05]);
        code.extend_from_slice(&disp.to_le_bytes());
        code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25, 0x58, 0, 0, 0]);
        code.extend_from_slice(&[0x48, 0x8B, 0x04, 0xC1]);
        let cmp_off = code.len();
        code.extend_from_slice(&[0x80, 0xB8, 0x08, 0, 0, 0, 0]);
        code.extend_from_slice(&[0x75, 0x05]);
        let call_rel = (64isize - (code.len() + 5) as isize) as i32;
        code.push(0xE8);
        code.extend_from_slice(&call_rel.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x8B, 0x40, 0x10, 0xC3]);
        let fn_end = section_rva + code.len();
        code.resize(64, 0xCC);
        code.extend_from_slice(&DYN_TLS_INIT_SIG);
        code.extend_from_slice(&[0, 0, 0, 0]);

        let orig_setup = code[..cmp_off].to_vec();
        let pdata = [(section_rva as u32, fn_end as u32)];
        let (skips, stats) = elide_dyn_tls_guards(&mut code, section_rva, tls_idx_rva, 18, &pdata);
        assert!(skips.is_empty());
        assert_eq!(stats.guards_skipped, 0);
        assert_eq!(stats.cmp_je_nopped, 1);
        assert_eq!(&code[..cmp_off], &orig_setup[..], "guard setup must stay intact when rax is live");
        assert_eq!(code[cmp_off], 0xEB, "cmp+jne+call must be replaced with jmp after");
    }

    #[test]
    fn scaled_to_zero_rewrite_decodes_cleanly_for_all_240_reg_pairs() {
        let gprs = [
            Register::RAX, Register::RCX, Register::RDX, Register::RBX,
            Register::RSP, Register::RBP, Register::RSI, Register::RDI,
            Register::R8,  Register::R9,  Register::R10, Register::R11,
            Register::R12, Register::R13, Register::R14, Register::R15,
        ];
        for (base_idx, &base_reg) in gprs.iter().enumerate() {
            if base_idx == 4 {
                continue;
            }
            for (dst_idx, &dst_reg) in gprs.iter().enumerate() {
                for orig_len in [4usize, 5] {
                    let mut buf = vec![0xCCu8; orig_len];
                    apply_scaled_to_zero_rewrite(
                        &mut buf,
                        ScaledRewrite {
                            off: 0,
                            len: orig_len,
                            dst_reg: dst_idx as u8,
                            base_reg: base_idx as u8,
                        },
                    );
                    let mut dec = Decoder::with_ip(64, &buf, 0x1000, DecoderOptions::NONE);
                    let ins = dec.decode();
                    assert!(!ins.is_invalid(), "invalid mov for dst={dst_reg:?} base={base_reg:?}");
                    assert_eq!(ins.mnemonic(), Mnemonic::Mov);
                    assert_eq!(ins.op0_register(), dst_reg);
                    assert_eq!(ins.memory_base(), base_reg);
                    assert_eq!(ins.memory_index(), Register::None);
                    assert_eq!(ins.memory_displacement64(), 0);
                    let mut consumed = ins.len();
                    while dec.can_decode() {
                        let pad = dec.decode();
                        assert_eq!(pad.mnemonic(), Mnemonic::Nop, "trailing byte must be NOP");
                        consumed += pad.len();
                    }
                    assert_eq!(consumed, orig_len);
                }
            }
        }
    }

    #[test]
    fn keep_tls_index_skips_scaled_only_and_rewrites_mixed() {
        let section_rva = 0x1000usize;
        let mut code = Vec::new();
        let f1_start = code.len();
        code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25, 0x58, 0, 0, 0]);
        code.extend_from_slice(&[0x48, 0x8B, 0x04, 0xC1]);
        code.push(0xC3);
        let f1_end = code.len();

        let f2_start = code.len();
        code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25, 0x58, 0, 0, 0]);
        let f2_scaled_off = code.len();
        code.extend_from_slice(&[0x48, 0x8B, 0x04, 0xC1]);
        code.extend_from_slice(&[0x48, 0x8B, 0x11]);
        code.push(0xC3);
        let f2_end = code.len();

        let pdata = [
            ((section_rva + f1_start) as u32, (section_rva + f1_end) as u32),
            ((section_rva + f2_start) as u32, (section_rva + f2_end) as u32),
        ];
        let (skips, rewrites, stats) =
            analyze_keep_tls_index(&code, section_rva, &[], &pdata).expect("must succeed");
        assert_eq!(skips, vec![f1_start]);
        assert_eq!(stats.scaled_native, 1);
        assert_eq!(stats.mixed_rewritten, 1);
        assert_eq!(rewrites.len(), 1);
        assert_eq!(rewrites[0].off, f2_scaled_off);
        assert_eq!(rewrites[0].base_reg, 1);
        assert_eq!(rewrites[0].dst_reg, 0);
    }

    #[test]
    fn new_switches_default_off_and_parse_opt_in() {
        for unset in [None, Some(""), Some("0"), Some("off"), Some("OFF"), Some("false"), Some("no"), Some("junk")] {
            assert!(!parse_flag(unset), "{unset:?}");
        }
        for on in [Some("1"), Some("on"), Some("ON"), Some("true"), Some("yes"), Some(" Yes ")] {
            assert!(parse_flag(on), "{on:?}");
        }
    }

    #[test]
    fn keep_index_refuses_an_unproven_scaled_use() {
        let section_rva = 0x1000usize;
        let mut code = Vec::new();
        code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25, 0x58, 0, 0, 0]);
        code.extend_from_slice(&[0x48, 0x8B, 0x44, 0xD1, 0x10]);
        code.push(0xC3);
        let pdata = [(section_rva as u32, (section_rva + code.len()) as u32)];
        assert!(analyze_keep_tls_index(&code, section_rva, &[], &pdata).is_none());
    }

    #[test]
    fn find_byte_finds_the_first_occurrence_at_any_length() {
        let mut rng = 0x243f_6a88_85a3_08d3u64;
        for len in 0..200usize {
            let mut data = vec![0u8; len];
            for b in &mut data {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                *b = rng as u8;
            }
            if len > 0 {
                data[(rng as usize) % len] = 0x65;
            }
            let expected = data.iter().position(|&b| b == 0x65);
            assert_eq!(find_byte(&data, 0x65), expected, "len {len}");
            for start in [0usize, 1, 7, 16, 31, 32, 33, len / 2] {
                if start <= len {
                    let expected = data[start..].iter().position(|&b| b == 0x65);
                    assert_eq!(find_byte(&data[start..], 0x65), expected, "from {start}, len {len}");
                }
            }
        }
        for len in [16usize, 17, 31, 32, 33, 48, 64, 65, 319, 320, 321] {
            for pos in [0usize, 1, 15, 16, 31, 32, 33, len - 1] {
                if pos < len {
                    let mut data = vec![0u8; len];
                    data[pos] = 0x65;
                    assert_eq!(find_byte(&data, 0x65), Some(pos), "len {len}, pos {pos}");
                }
            }
        }
    }

    #[test]
    fn patch_skips_non_matching_0x65_bytes_before_a_load() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_7FF6_9000_0000;
        let mut code = vec![0x90u8; 64];
        code[3] = 0x65;
        code[16..25].copy_from_slice(&[0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 1]);
        code[40..49].copy_from_slice(&LOAD);
        let count = patch(&mut code, at, thunks, &[]).unwrap();
        assert_eq!(count, 1);
        assert_eq!(code[40], 0xE8);
        assert_eq!(code[16..25], [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 1]);
    }

    #[test]
    fn patch_skips_an_inline_site_after_a_non_matching_0x65() {
        let at = 0x0000_7FF6_8000_0000;
        let thunks = 0x0000_7FF6_9000_0000;
        let mut code = vec![0x90u8; 96];
        code[5] = 0x65;
        emit_slide_inline_tls(&mut code, 32, 45, 0, 2);
        code[80..89].copy_from_slice(&LOAD);
        let count = patch(&mut code, at, thunks, &[32]).unwrap();
        assert_eq!(count, 1);
        assert_eq!(code[32], 0x65, "slide-inlined site must not be thunked");
        assert_eq!(code[80], 0xE8);
    }
}
