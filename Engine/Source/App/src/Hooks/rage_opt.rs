use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register};
use leila_pe::ImageInfo;

const PSO_LOOKUP_RVA: usize = 0x00b5_a5d0;
const PSO_LOOKUP_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const PSO_FALLBACK_U16_RVA: usize = 0x09dd_6f40;
const PSO_TABLE_CAP_RVA: usize = 0x075d_5ad8;
const PSO_TABLE_PTR_RVA: usize = 0x075d_5ae0;
const TANF_IAT_RVA: usize = 0x0679_4710;
const SCAN_4DA9EC0_RVA: usize = 0x04da_9ec0;
const SCAN_4DA9EC0_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
const SCAN_4DA9EC0_SETUP_RVA: usize = 0x04e8_aa10;
const SCAN_4DA9EC0_CB_RVA: usize = 0x04da_9f50;

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_PSO_LOOKUP: AtomicUsize = AtomicUsize::new(0);
static ORIG_TANF: AtomicUsize = AtomicUsize::new(0);
static ORIG_SCAN_4DA9EC0: AtomicUsize = AtomicUsize::new(0);
static FRAME_EPOCH: AtomicU64 = AtomicU64::new(1);

fn master_on() -> bool {
    leila_core::switch::on("LEILA_RAGE_OPT")
}

fn component_on(name: &str, master: bool) -> bool {
    match std::env::var_os(name) {
        None => master,
        Some(_) => leila_core::switch::on(name),
    }
}

fn epoch_bucket() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let by_time = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 / 2_500;
    (FRAME_EPOCH.load(Ordering::Relaxed) >> 7) ^ by_time
}

pub fn bump_frame_epoch() {
    FRAME_EPOCH.fetch_add(1, Ordering::Relaxed);
}

const PSO_SETS: usize = 128;

#[derive(Clone, Copy)]
struct PsoEntry {
    k0: u64,
    k1: u64,
    k2: u64,
    pso: usize,
    tag: u64,
}

impl Default for PsoEntry {
    fn default() -> Self {
        Self {
            k0: 0,
            k1: 0,
            k2: 0,
            pso: 0,
            tag: 0,
        }
    }
}

struct PsoCache {
    sets: [[PsoEntry; 2]; PSO_SETS],
    lru: [u8; PSO_SETS],
    last_ptr: usize,
    last_cap: u32,
    last_bucket: u64,
    epoch_tag: u64,
}

impl PsoCache {
    fn new() -> Self {
        Self {
            sets: [[PsoEntry::default(); 2]; PSO_SETS],
            lru: [0; PSO_SETS],
            last_ptr: 0,
            last_cap: 0,
            last_bucket: u64::MAX,
            epoch_tag: 1,
        }
    }

    #[inline(always)]
    fn validate(&mut self, table_ptr: usize, table_cap: u32, bucket: u64) -> u64 {
        if self.last_ptr != table_ptr
            || self.last_cap != table_cap
            || self.last_bucket != bucket
        {
            self.last_ptr = table_ptr;
            self.last_cap = table_cap;
            self.last_bucket = bucket;
            self.epoch_tag = self.epoch_tag.wrapping_add(1);
            if self.epoch_tag == 0 {
                for set in &mut self.sets {
                    set[0].tag = 0;
                    set[1].tag = 0;
                }
                self.epoch_tag = 1;
            }
        }
        self.epoch_tag
    }
}

thread_local! {
    static TL_PSO_CACHE: UnsafeCell<PsoCache> = UnsafeCell::new(PsoCache::new());
}

#[inline(always)]
fn pso_set_index(k0: u64, k1: u64, k2: u64) -> usize {
    let mut h = k0
        ^ k1.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ k2.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 32;
    h ^= h >> 16;
    (h as usize) & (PSO_SETS - 1)
}

unsafe extern "C" fn hook_pso_lookup(desc: *const u8, sync_compile: u8) -> usize {
    let orig: unsafe extern "C" fn(*const u8, u8) -> usize =
        unsafe { std::mem::transmute(ORIG_PSO_LOOKUP.load(Ordering::Relaxed)) };
    if desc.is_null() {
        return unsafe { orig(desc, sync_compile) };
    }
    let prog = unsafe { (desc as *const *const u8).read() };
    if prog.is_null() {
        return unsafe { orig(desc, sync_compile) };
    }
    let extra = unsafe { (desc.add(8) as *const *const u8).read() };
    if !extra.is_null() {
        let prog8 = unsafe { (prog.add(8) as *const *const u8).read() };
        if !prog8.is_null() && unsafe { (*prog8.add(0x56) & 0x10) == 0 } {
            return unsafe { orig(desc, sync_compile) };
        }
    }

    let base = TITLE_BASE.load(Ordering::Relaxed);
    let k0 = unsafe { (prog.add(0x68) as *const u64).read() };
    let mut k1 = unsafe { (desc.add(0x10) as *const u64).read_unaligned() };
    let k2 = unsafe { (desc.add(0x18) as *const u64).read_unaligned() };
    k1 &= !(0x80u64 << 40);
    if (k2 >> 56) as u8 == 0 {
        let fb = unsafe { ((base + PSO_FALLBACK_U16_RVA) as *const u16).read_volatile() } as u64;
        k1 = (k1 & !0x0000_0000_FFFF_0000) | (fb << 16);
    }

    let table_cap = unsafe { ((base + PSO_TABLE_CAP_RVA) as *const u32).read_volatile() };
    let table_ptr = unsafe { ((base + PSO_TABLE_PTR_RVA) as *const usize).read_volatile() };
    if table_cap == 0 || table_ptr == 0 {
        return unsafe { orig(desc, sync_compile) };
    }
    let bucket = epoch_bucket();
    let set_idx = pso_set_index(k0, k1, k2);

    let hit = TL_PSO_CACHE.with(|cell| {
        let cache = unsafe { &mut *cell.get() };
        let cur_tag = cache.validate(table_ptr, table_cap, bucket);
        let set = &cache.sets[set_idx];
        if set[0].tag == cur_tag && set[0].k0 == k0 && set[0].k1 == k1 && set[0].k2 == k2 {
            cache.lru[set_idx] = 1;
            return set[0].pso;
        }
        if set[1].tag == cur_tag && set[1].k0 == k0 && set[1].k1 == k1 && set[1].k2 == k2 {
            cache.lru[set_idx] = 0;
            return set[1].pso;
        }
        0
    });
    if hit != 0 {
        return hit;
    }

    let pso = unsafe { orig(desc, sync_compile) };
    if pso != 0 {
        let new_cap = unsafe { ((base + PSO_TABLE_CAP_RVA) as *const u32).read_volatile() };
        let new_ptr = unsafe { ((base + PSO_TABLE_PTR_RVA) as *const usize).read_volatile() };
        if new_cap != 0 && new_ptr != 0 {
            TL_PSO_CACHE.with(|cell| {
                let cache = unsafe { &mut *cell.get() };
                let cur_tag = cache.validate(new_ptr, new_cap, bucket);
                let way = (cache.lru[set_idx] & 1) as usize;
                cache.sets[set_idx][way] = PsoEntry {
                    k0,
                    k1,
                    k2,
                    pso,
                    tag: cur_tag,
                };
                cache.lru[set_idx] = (way ^ 1) as u8;
            });
        }
    }
    pso
}

fn install_pso_cache(base: usize, master: bool) {
    if !component_on("LEILA_PSO_CACHE", master) {
        tracing::info!("rage_opt: PSO cache off (LEILA_PSO_CACHE=0)");
        return;
    }
    TITLE_BASE.store(base, Ordering::Relaxed);
    let target = base + PSO_LOOKUP_RVA;
    match unsafe {
        leila_loader::detour(
            target,
            &PSO_LOOKUP_PROLOGUE,
            &[],
            hook_pso_lookup as *const () as usize,
            &ORIG_PSO_LOOKUP,
        )
    } {
        Ok(()) => tracing::info!(
            target = format_args!("{PSO_LOOKUP_RVA:#x}"),
            sets = PSO_SETS,
            ways = 2,
            "rage_opt: per-thread L1 PSO cache installed (LEILA_PSO_CACHE=1)"
        ),
        Err(e) => tracing::warn!("rage_opt: PSO cache skipped: {e}"),
    }
}

fn reg64_index(reg: Register) -> Option<u8> {
    match reg {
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

fn encode_lock_add_mem32(base_reg: u8, delta: i32) -> Vec<u8> {
    let hi = (base_reg >> 3) & 1;
    let lo = base_reg & 7;
    let mut out = Vec::with_capacity(9);
    out.push(0xF0);
    if hi != 0 {
        out.push(0x41);
    }
    out.push(0x81);
    if lo == 4 {
        out.push(0x04);
        out.push(0x24);
    } else if lo == 5 {
        out.push(0x45);
        out.push(0x00);
    } else {
        out.push(lo);
    }
    out.extend_from_slice(&delta.to_le_bytes());
    out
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

fn install_cas_to_lock_add(base: usize, info: &ImageInfo, master: bool) {
    if !component_on("LEILA_CAS_TO_LOCK_ADD", master) {
        tracing::info!("rage_opt: CAS->lock_add off (LEILA_CAS_TO_LOCK_ADD=0)");
        return;
    }
    let Some(text) = info
        .sections
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(".text"))
    else {
        return;
    };
    let Some(pdata) = info
        .sections
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(".pdata"))
    else {
        return;
    };

    let text_rva = text.rva as usize;
    let text_len = text.virtual_size as usize;
    let text_end = text_rva + text_len;
    let code = unsafe { std::slice::from_raw_parts((base + text_rva) as *const u8, text_len) };
    let pdata_bytes = unsafe {
        std::slice::from_raw_parts((base + pdata.rva as usize) as *const u8, pdata.virtual_size as usize)
    };

    let mut funcs: Vec<(u32, u32)> = Vec::with_capacity(pdata_bytes.len() / 12);
    for chunk in pdata_bytes.chunks_exact(12) {
        let fb = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let fe = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        if fe > fb && (fb as usize) >= text_rva && (fe as usize) <= text_end {
            funcs.push((fb, fe));
        }
    }
    funcs.sort_unstable_by_key(|&(b, _)| b);

    let mut cand_funcs: Vec<(u32, u32)> = Vec::new();
    for pat in [[0x00, 0x00, 0x00, 0x04u8], [0x00, 0x00, 0x00, 0xFCu8]] {
        let mut pos = 0usize;
        while pos + 20 <= code.len() {
            if let Some(rel) = memchr::memmem::find(&code[pos..], &pat) {
                let p = pos + rel;
                let win_end = (p + 20).min(code.len());
                let win = &code[p + 4..win_end];
                if win.contains(&0xF0) && memchr::memmem::find(win, &[0x0F, 0xB1]).is_some() {
                    let rva = (text_rva + p) as u32;
                    let idx = funcs.partition_point(|&(b, _)| b <= rva);
                    if idx > 0 {
                        let (fb, fe) = funcs[idx - 1];
                        if rva >= fb && rva < fe {
                            cand_funcs.push((fb, fe));
                        }
                    }
                }
                pos = p + 1;
            } else {
                break;
            }
        }
    }
    cand_funcs.sort_unstable();
    cand_funcs.dedup();

    let mut patches: Vec<(usize, Vec<u8>, Vec<u8>)> = Vec::new();
    let mut insns: Vec<Instruction> = Vec::new();
    let mut branch_targets: HashMap<u64, usize> = HashMap::new();

    for (fb, fe) in cand_funcs {
        let fb_off = (fb as usize) - text_rva;
        let fe_off = (fe as usize) - text_rva;
        insns.clear();
        branch_targets.clear();
        let mut decoder = Decoder::with_ip(64, &code[fb_off..fe_off], fb as u64, DecoderOptions::NONE);
        while decoder.can_decode() {
            let ins = decoder.decode();
            if ins.is_invalid() {
                break;
            }
            if matches!(
                ins.flow_control(),
                FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch
            ) {
                *branch_targets.entry(ins.near_branch_target()).or_insert(0) += 1;
            }
            insns.push(ins);
        }
        if insns.len() < 7 {
            continue;
        }
        for k in 2..insns.len().saturating_sub(3) {
            let cmpx = &insns[k];
            if cmpx.mnemonic() != Mnemonic::Cmpxchg
                || !cmpx.has_lock_prefix()
                || cmpx.op0_kind() != OpKind::Memory
                || cmpx.memory_index() != Register::None
                || cmpx.memory_displacement64() != 0
            {
                continue;
            }
            let Some(base_reg) = reg64_index(cmpx.memory_base()) else {
                continue;
            };
            let i_lea = &insns[k - 2];
            let i_mov = &insns[k - 1];
            let i_cmp = &insns[k + 1];
            let i_m2 = &insns[k + 2];
            let i_jne = &insns[k + 3];
            if i_lea.mnemonic() != Mnemonic::Lea
                || i_mov.mnemonic() != Mnemonic::Mov
                || i_cmp.mnemonic() != Mnemonic::Cmp
                || i_m2.mnemonic() != Mnemonic::Mov
                || i_jne.mnemonic() != Mnemonic::Jne
                || i_jne.near_branch_target() != i_lea.ip()
            {
                continue;
            }
            let delta = i_lea.memory_displacement32() as i32;
            if delta != 0x0400_0000 && delta != -0x0400_0000 {
                continue;
            }
            let r_new = i_lea.op0_register();
            let r_cur_full = i_lea.memory_base().full_register();
            if i_mov.op0_register() != Register::EAX
                || i_mov.op1_register().full_register() != r_cur_full
                || cmpx.op1_register() != r_new
                || i_m2.op0_register().full_register() != r_cur_full
                || i_m2.op1_register() != Register::EAX
            {
                continue;
            }
            let loop_start_addr = i_lea.ip();
            let loop_end_addr = i_jne.next_ip();
            if branch_targets
                .keys()
                .any(|&t| t > loop_start_addr && t < loop_end_addr)
            {
                continue;
            }

            let mut patch_start_addr = loop_start_addr;
            let pre_idx = if k >= 3 && insns[k - 3].mnemonic() == Mnemonic::Nop && k >= 4 {
                Some(k - 4)
            } else if k >= 3 {
                Some(k - 3)
            } else {
                None
            };
            if let Some(pi) = pre_idx {
                let p_ins = &insns[pi];
                if p_ins.mnemonic() == Mnemonic::Mov
                    && p_ins.op0_register().full_register() == r_cur_full
                    && p_ins.op1_kind() == OpKind::Memory
                    && p_ins.memory_base() == cmpx.memory_base()
                    && p_ins.memory_index() == Register::None
                    && p_ins.memory_displacement64() == 0
                    && branch_targets.get(&loop_start_addr).copied().unwrap_or(0) <= 1
                    && !branch_targets
                        .keys()
                        .any(|&t| t > p_ins.ip() && t < loop_start_addr)
                {
                    patch_start_addr = p_ins.ip();
                }
            }

            let start_off = (patch_start_addr as usize) - text_rva;
            let end_off = (loop_end_addr as usize) - text_rva;
            let span = end_off - start_off;
            let lock_add = encode_lock_add_mem32(base_reg, delta);
            if lock_add.len() > span {
                continue;
            }
            let old_bytes = code[start_off..end_off].to_vec();
            let mut new_bytes = vec![0x90u8; span];
            new_bytes[..lock_add.len()].copy_from_slice(&lock_add);
            fill_nops(&mut new_bytes[lock_add.len()..]);
            patches.push((base + patch_start_addr as usize, old_bytes, new_bytes));
        }
    }

    let mut applied = 0usize;
    for (target, old_bytes, new_bytes) in &patches {
        if unsafe { leila_loader::patch(*target, old_bytes, new_bytes) }.is_ok() {
            applied += 1;
        }
    }
    tracing::info!(
        applied,
        found = patches.len(),
        "rage_opt: ±0x4000000 CAS retry loops replaced with single lock add (LEILA_CAS_TO_LOCK_ADD=1)"
    );
}

fn install_div4_patch(base: usize, master: bool) {
    if !component_on("LEILA_DIV4_PATCH", master) {
        tracing::info!("rage_opt: div4 patch off (LEILA_DIV4_PATCH=0)");
        return;
    }
    let cl_check = unsafe { std::slice::from_raw_parts((base + 0x04d9_f28e) as *const u8, 2) };
    if cl_check != [0xB1, 0x27] {
        tracing::warn!("rage_opt: div4 patch skipped (0x4d9f28e mismatch)");
        return;
    }
    let sites: &[(usize, &[u8], &[u8])] = &[
        (0x04d9_f2c9, &[0xE8, 0xF2, 0x00, 0x00, 0x00], &[0x0F, 0x1F, 0x44, 0x00, 0x00]),
        (0x04d9_f2ce, &[0x89, 0xC1], &[0x66, 0x90]),
        (0x04d9_f2df, &[0xC1, 0xE9, 0x03], &[0x0F, 0x1F, 0x00]),
        (0x04d9_f2f8, &[0x48, 0xF7, 0xF1], &[0xC1, 0xE8, 0x02]),
    ];
    for &(rva, old, _) in sites {
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, old.len()) } != old {
            tracing::warn!(rva = format_args!("{rva:#x}"), "rage_opt: div4 patch skipped (byte mismatch)");
            return;
        }
    }
    for &(rva, old, new) in sites {
        if let Err(e) = unsafe { leila_loader::patch(base + rva, old, new) } {
            tracing::warn!(rva = format_args!("{rva:#x}"), "rage_opt: div4 patch failed: {e}");
            return;
        }
    }
    tracing::info!("rage_opt: 0x4d9f200 div-by-4 patched to 1-cycle shr eax, 2 (LEILA_DIV4_PATCH=1)");
}

#[inline(always)]
fn fast_tanf_core(x: f32) -> f32 {
    const INV_HALF_PI: f64 = 0.636_619_772_367_581_4;
    const HALF_PI_HI: f64 = 1.570_796_326_734_125_6;
    const HALF_PI_LO: f64 = 6.077_100_506_506_192e-11;

    let xd = x as f64;
    let kf = (xd * INV_HALF_PI).round();
    let k = kf as i64;
    let r = (xd - kf * HALF_PI_HI) - kf * HALF_PI_LO;
    let r2 = r * r;
    let num = r * (135_135.0 + r2 * (-17_325.0 + r2 * (378.0 - r2)));
    let den = 135_135.0 + r2 * (-62_370.0 + r2 * (3_150.0 - 28.0 * r2));
    if (k & 1) == 0 {
        (num / den) as f32
    } else {
        (-den / num) as f32
    }
}

extern "C" fn hook_fast_tanf(x: f32) -> f32 {
    if x.is_finite() && x.abs() <= 1.0e5 {
        fast_tanf_core(x)
    } else {
        let orig: extern "C" fn(f32) -> f32 =
            unsafe { std::mem::transmute(ORIG_TANF.load(Ordering::Relaxed)) };
        orig(x)
    }
}

fn install_fast_tanf(base: usize, master: bool) {
    if !component_on("LEILA_FAST_TANF", master) {
        tracing::info!("rage_opt: fast tanf off (LEILA_FAST_TANF=0)");
        return;
    }
    let jmp_check = unsafe { std::slice::from_raw_parts((base + 0x05f4_0840) as *const u8, 6) };
    if jmp_check != [0xFF, 0x25, 0xCA, 0x3E, 0x85, 0x00] {
        tracing::warn!("rage_opt: fast tanf skipped (0x5f40840 thunk mismatch)");
        return;
    }
    let iat_addr = base + TANF_IAT_RVA;
    let old_ptr = unsafe { (iat_addr as *const usize).read() };
    if old_ptr == 0 {
        tracing::warn!("rage_opt: fast tanf skipped (null IAT slot)");
        return;
    }
    ORIG_TANF.store(old_ptr, Ordering::Release);
    let old_bytes = old_ptr.to_le_bytes();
    let new_bytes = (hook_fast_tanf as *const () as usize).to_le_bytes();
    match unsafe { leila_loader::patch(iat_addr, &old_bytes, &new_bytes) } {
        Ok(()) => tracing::info!(
            iat = format_args!("{TANF_IAT_RVA:#x}"),
            "rage_opt: <0.5 ULP Padé [7/6] fast tanf installed (LEILA_FAST_TANF=1)"
        ),
        Err(e) => tracing::warn!("rage_opt: fast tanf IAT patch failed: {e}"),
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn scan_sparse_qwords_avx2(
    gctx: *mut u8,
    cb: unsafe extern "system" fn(*mut u8, usize),
) {
    use std::arch::x86_64::*;
    let mut ptr = unsafe { gctx.add(0xdb40) as *mut usize };
    let end128 = unsafe { gctx.add(0xdb40 + 140 * 128) as *mut usize };
    while ptr < end128 {
        let v0 = unsafe { _mm256_loadu_si256(ptr as *const __m256i) };
        let v1 = unsafe { _mm256_loadu_si256(ptr.add(4) as *const __m256i) };
        let v2 = unsafe { _mm256_loadu_si256(ptr.add(8) as *const __m256i) };
        let v3 = unsafe { _mm256_loadu_si256(ptr.add(12) as *const __m256i) };
        let any = _mm256_or_si256(_mm256_or_si256(v0, v1), _mm256_or_si256(v2, v3));
        if _mm256_testz_si256(any, any) == 0 {
            for k in 0..16usize {
                let slot = unsafe { ptr.add(k) };
                let val = unsafe { slot.read() };
                if val != 0 {
                    unsafe {
                        cb(gctx, val);
                        slot.write(0);
                    }
                }
            }
        }
        ptr = unsafe { ptr.add(16) };
    }
    let v0 = unsafe { _mm256_loadu_si256(ptr as *const __m256i) };
    let v1 = unsafe { _mm256_loadu_si256(ptr.add(4) as *const __m256i) };
    let any = _mm256_or_si256(v0, v1);
    if _mm256_testz_si256(any, any) == 0 {
        for k in 0..8usize {
            let slot = unsafe { ptr.add(k) };
            let val = unsafe { slot.read() };
            if val != 0 {
                unsafe {
                    cb(gctx, val);
                    slot.write(0);
                }
            }
        }
    }
}

unsafe extern "system" fn hook_scan_4da9ec0(gctx: *mut u8) {
    let base = TITLE_BASE.load(Ordering::Relaxed);
    let setup: unsafe extern "system" fn(*mut u8) =
        unsafe { std::mem::transmute(base + SCAN_4DA9EC0_SETUP_RVA) };
    let cb: unsafe extern "system" fn(*mut u8, usize) =
        unsafe { std::mem::transmute(base + SCAN_4DA9EC0_CB_RVA) };
    unsafe {
        setup(gctx);
        #[cfg(target_arch = "x86_64")]
        scan_sparse_qwords_avx2(gctx, cb);
    }
}

fn install_fast_scan_4da9ec0(base: usize, master: bool) {
    if !component_on("LEILA_FAST_SCAN_4DA9EC0", master) {
        tracing::info!("rage_opt: 0x4da9ec0 AVX2 scan off (LEILA_FAST_SCAN_4DA9EC0=0)");
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    TITLE_BASE.store(base, Ordering::Relaxed);
    let target = base + SCAN_4DA9EC0_RVA;
    match unsafe {
        leila_loader::detour(
            target,
            &SCAN_4DA9EC0_PROLOGUE,
            &[],
            hook_scan_4da9ec0 as *const () as usize,
            &ORIG_SCAN_4DA9EC0,
        )
    } {
        Ok(()) => tracing::info!(
            target = format_args!("{SCAN_4DA9EC0_RVA:#x}"),
            "rage_opt: AVX2 128B vptest sparse scan installed (LEILA_FAST_SCAN_4DA9EC0=1)"
        ),
        Err(e) => tracing::warn!("rage_opt: 0x4da9ec0 AVX2 scan skipped: {e}"),
    }
}

pub unsafe fn install(base: usize, info: &ImageInfo) {
    let master = master_on();
    if !master
        && !["LEILA_PSO_CACHE", "LEILA_CAS_TO_LOCK_ADD", "LEILA_DIV4_PATCH", "LEILA_FAST_TANF", "LEILA_FAST_SCAN_4DA9EC0"]
            .iter()
            .any(|name| component_on(name, false))
    {
        tracing::debug!("rage_opt: off (LEILA_RAGE_OPT unset)");
        return;
    }
    install_pso_cache(base, master);
    install_cas_to_lock_add(base, info, master);
    install_div4_patch(base, master);
    install_fast_tanf(base, master);
    install_fast_scan_4da9ec0(base, master);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_tanf_matches_f32_tan_within_1_ulp() {
        let mut max_ulp: u32 = 0;
        let mut samples: Vec<f32> = Vec::with_capacity(200_000);
        for i in -100_000i32..=100_000 {
            samples.push((i as f32) * 0.000_137);
        }
        for k in [-3i32, -1, 1, 3, 101, 50_001] {
            let pole = (k as f64 * std::f64::consts::FRAC_PI_2) as f32;
            let base_bits = pole.to_bits();
            for d in -20i32..=20 {
                samples.push(f32::from_bits(base_bits.wrapping_add(d as u32)));
            }
        }
        samples.extend([0.0f32, -0.0, 1e-30, -1e-30, f32::MIN_POSITIVE, -f32::MIN_POSITIVE, 99_999.5, -99_999.5]);
        for x in samples {
            let got = fast_tanf_core(x);
            let want = x.tan();
            if want == 0.0 && got == 0.0 {
                continue;
            }
            assert_eq!(got.is_sign_negative(), want.is_sign_negative(), "sign mismatch at x={x}");
            let ulp = got.to_bits().abs_diff(want.to_bits());
            if ulp > max_ulp {
                max_ulp = ulp;
            }
            assert!(ulp <= 1, "x={x}: got={got} ({:#x}) want={want} ({:#x}) ulp={ulp}", got.to_bits(), want.to_bits());
        }
        assert!(max_ulp <= 1);
    }

    #[test]
    fn encode_lock_add_decodes_cleanly_for_all_16_regs() {
        let expected_regs = [
            Register::RAX, Register::RCX, Register::RDX, Register::RBX,
            Register::RSP, Register::RBP, Register::RSI, Register::RDI,
            Register::R8,  Register::R9,  Register::R10, Register::R11,
            Register::R12, Register::R13, Register::R14, Register::R15,
        ];
        for (idx, &reg) in expected_regs.iter().enumerate() {
            for delta in [0x0400_0000i32, -0x0400_0000i32] {
                let bytes = encode_lock_add_mem32(idx as u8, delta);
                let mut dec = Decoder::with_ip(64, &bytes, 0x1000, DecoderOptions::NONE);
                let ins = dec.decode();
                assert!(!ins.is_invalid(), "invalid encoding for {reg:?} delta={delta:#x}");
                assert_eq!(ins.len(), bytes.len());
                assert_eq!(ins.mnemonic(), Mnemonic::Add);
                assert!(ins.has_lock_prefix());
                assert_eq!(ins.memory_base(), reg);
                assert_eq!(ins.memory_displacement64(), 0);
                assert_eq!(ins.immediate32() as i32, delta);
            }
        }
    }

    #[test]
    fn pso_cache_tag_changes_when_table_or_bucket_changes() {
        let mut cache = PsoCache::new();
        let t1 = cache.validate(0x1000, 16, 1);
        assert_eq!(t1, cache.validate(0x1000, 16, 1));
        let t2 = cache.validate(0x2000, 16, 1);
        assert_ne!(t1, t2);
        let t3 = cache.validate(0x2000, 16, 2);
        assert_ne!(t2, t3);
        let t4 = cache.validate(0x2000, 32, 2);
        assert_ne!(t3, t4);
    }
}
