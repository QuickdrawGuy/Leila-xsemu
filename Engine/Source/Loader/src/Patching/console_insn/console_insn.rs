mod insertq_thunk;
mod zero_thunk;

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualProtect, VirtualQuery,
};
#[cfg(windows)]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

const PAGE: u64 = 0x1000;
const LINE: u64 = 64;
const WINDOW: usize = 64;
const ZERO_BUDGET: u64 = 1 << 30;
const REGION_USES: u32 = 4096;
const ANSWER_USES: u32 = 4096;
const CLWB_LEN: std::ops::RangeInclusive<u64> = 4..=15;
const CALLER_READS: u64 = 15;
const REPORT_FROM: u64 = 1 << 16;
const PATCH_WAITS: &str = "LEILA_PATCH_WAITS";
const MONITORX: [u8; 3] = [0x0f, 0x01, 0xfa];
const MWAITX: [u8; 3] = [0x0f, 0x01, 0xfb];
const MONITORX_PATCHED: [u8; 3] = [0x0f, 0x1f, 0x00];
const MWAITX_PATCHED: [u8; 3] = [0xf3, 0x90, 0x90];
const SITES: usize = 64;

const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Clzero {
        addr32: bool,
    },
    ZeroLoop {
        limit: usize,
    },
    Rdpru,
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    Clwb {
        plain: bool,
    },
    Extrq {
        dst: usize,
        field: Field,
    },
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    Replaced,
    Patched {
        mwaitx: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Immediate { len: u8, index: u8 },
    Register(usize),
}

impl Op {
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
            Op::Patched { .. } => ("patched wait", 1 << 10),
        }
    }

    fn tally(self) -> usize {
        match self {
            Op::Clzero { .. } | Op::ZeroLoop { .. } => 0,
            Op::Monitorx | Op::Patched { mwaitx: false } => 1,
            Op::Mwaitx | Op::Patched { mwaitx: true } => 2,
            _ => 3,
        }
    }
}

const KINDS: [&str; 4] = ["clzero", "monitorx", "mwaitx", "other"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    op: Option<Op>,
    next: u64,
    short: bool,
}

fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let ins = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let next = ins.next_ip();
    let xmm = |i: u32| xmm_number(ins.op_register(i));
    let op = match ins.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: end,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => gpr_number(ins.op0_register()).map(|reg| Op::Rdpid { reg }),
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if ins.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|dst| Op::Extrq {
            dst,
            field: Field::Immediate {
                len: ins.immediate8(),
                index: ins.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Extrq {
                dst,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Immediate {
                    len: ins.immediate8(),
                    index: ins.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if ins.len() == 2 && CLWB_LEN.contains(&ins.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        _ if bytes.starts_with(&MONITORX_PATCHED) => Some(Op::Patched { mwaitx: false }),
        _ if bytes.starts_with(&MWAITX_PATCHED) => Some(Op::Patched { mwaitx: true }),
        _ => None,
    };
    Decoded { op, next, short }
}

fn wait_patch(op: Op) -> Option<([u8; 3], [u8; 3])> {
    match op {
        Op::Monitorx => Some((MONITORX, MONITORX_PATCHED)),
        Op::Mwaitx => Some((MWAITX, MWAITX_PATCHED)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    at: u64,
    width: usize,
    offset: usize,
}

fn span(at: u64, len: usize) -> Option<Span> {
    [8, 16].into_iter().find_map(|width| {
        let offset = (at % width as u64) as usize;
        (offset + len <= width).then_some(Span {
            at: at - offset as u64,
            width,
            offset,
        })
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Splice {
    Write(u128),
    Done,
    Changed,
}

fn splice(now: u128, offset: usize, old: &[u8], new: &[u8]) -> Splice {
    let mut bytes = now.to_le_bytes();
    let Some(here) = bytes.get_mut(offset..offset + new.len()) else {
        return Splice::Changed;
    };
    if here == new {
        Splice::Done
    } else if here == old {
        here.copy_from_slice(new);
        Splice::Write(u128::from_le_bytes(bytes))
    } else {
        Splice::Changed
    }
}

struct Sites {
    slots: [AtomicU64; SITES],
}

impl Sites {
    const fn new() -> Sites {
        Sites {
            slots: [const { AtomicU64::new(0) }; SITES],
        }
    }

    fn find(&self, at: u64) -> Option<bool> {
        self.slots
            .iter()
            .map(|s| s.load(Relaxed))
            .take_while(|&v| v != 0)
            .find(|v| v >> 1 == at)
            .map(|v| v & 1 == 1)
    }

    fn put(&self, at: u64, patched: bool) -> bool {
        let value = at << 1 | u64::from(patched);
        self.slots
            .iter()
            .any(|s| s.compare_exchange(0, value, Relaxed, Relaxed).is_ok())
    }

    #[cfg(windows)]
    fn refuse(&self, at: u64) {
        for slot in &self.slots {
            let _ = slot.compare_exchange(at << 1 | 1, at << 1, Relaxed, Relaxed);
        }
    }

    fn full(&self) -> bool {
        self.slots.last().is_some_and(|s| s.load(Relaxed) != 0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    Short,
}

fn zero_loop(decoder: &mut Decoder<'_>, at: u64) -> Tail {
    let mut next = || {
        let ins = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(ins)
    };
    let Some(add) = next() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|v| v == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = next() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = next() else { return Tail::Short };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64) && jb.near_branch_target() == at {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

fn gpr_number(reg: Register) -> Option<usize> {
    reg.is_gpr64().then(|| reg.number())
}

fn xmm_number(reg: Register) -> Option<usize> {
    (reg.is_xmm() && reg.number() < 16).then(|| reg.number())
}

fn field_mask(len: u8) -> u64 {
    match len & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

fn extrq(value: u64, len: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(len)
}

fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let mask = field_mask(len);
    let at = index & 63;
    (dst & !(mask << at)) | ((src & mask) << at)
}

fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= CF;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= AF;
    }
    if r == 0 {
        flags |= ZF;
    }
    if r >> 63 != 0 {
        flags |= SF;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= OF;
    }
    flags
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    iterations: u64,
    rax: u64,
    flags: u32,
    more: bool,
}

fn zero_loop_run(rax: u64, limit: u64, max: u64) -> Run {
    let start = u128::from(rax);
    let line = u128::from(LINE);
    let until_end = (u128::from(limit).saturating_sub(start))
        .div_ceil(line)
        .max(1);
    let iterations = until_end.min(u128::from(max.max(1)));
    let after = (start + line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: after,
        flags: cmp_flags(after, limit),
        more: after < limit,
    }
}

#[derive(Debug, Clone, Copy)]
struct Regions {
    slots: [(u64, u64); 4],
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0); 4],
        next: 0,
    };

    fn find(&self, at: u64) -> Option<u64> {
        self.slots
            .iter()
            .find(|(start, end)| *start <= at && at < *end)
            .map(|(_, end)| *end)
    }

    fn remember(&mut self, start: u64, end: u64) {
        let i = self
            .slots
            .iter()
            .position(|(start, end)| start == end)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (start, end);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [(u64, bool, u32); 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [(0, false, 0); 4],
        next: 0,
    };

    fn get(&mut self, at: u64) -> Option<bool> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(a, _, uses)| *uses > 0 && *a == at)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn put(&mut self, at: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (at, readable, ANSWER_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[cfg(windows)]
thread_local! {
    static REGIONS: std::cell::Cell<Regions> = const { std::cell::Cell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::Cell<Answers> = const { std::cell::Cell::new(Answers::EMPTY) };
    static RUN: std::cell::Cell<(u64, u64, u32)> = const { std::cell::Cell::new((0, 0, 0)) };
}

#[cfg(windows)]
static EMULATED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static BY_KIND: [AtomicU64; KINDS.len()] = [const { AtomicU64::new(0) }; KINDS.len()];
#[cfg(windows)]
static PATCHING: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static WAIT_SITES: Sites = Sites::new();
#[cfg(windows)]
static SITES_PATCHED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static SITES_REFUSED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static SITES_FULL: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static QUERIES: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static RESIDENT_ANSWERS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static RESIDENT_MISSES: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static ZEROED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static LOGGED: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static REPLACING: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
pub fn zero_loops_fault(on: bool) -> Option<u64> {
    zero_thunk::fault_again(on).then(|| BY_KIND[0].load(Relaxed))
}

#[cfg(not(windows))]
pub fn zero_loops_fault(_on: bool) -> Option<u64> {
    None
}

#[cfg(windows)]
pub(crate) fn configure() {
    insertq_thunk::configure();
    zero_thunk::configure();
    use std::arch::x86_64::__cpuid;
    let has_monitorx =
        __cpuid(0x8000_0000).eax >= 0x8000_0001 && __cpuid(0x8000_0001).ecx & 1 << 29 != 0;
    if has_monitorx {
        return;
    }
    let on = std::env::var_os(PATCH_WAITS).is_none() || leila_core::switch::on(PATCH_WAITS);
    PATCHING.store(on, Relaxed);
    if on {
        tracing::info!(
            "console instructions: monitorx/mwaitx patched in place where they fault ({PATCH_WAITS}=0 emulates them each time)"
        );
    } else {
        tracing::info!(
            "console instructions: monitorx/mwaitx emulated each time ({PATCH_WAITS}=0)"
        );
    }
}

#[cfg(windows)]
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    let mut bytes = [0u8; WINDOW];
    let room = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), room) };
    let mut decoded = classify(bytes.get(..room).unwrap_or(&[]), rip);
    if decoded.short && room < WINDOW && next_page_readable(rip) {
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
        decoded = classify(&bytes, rip);
    }
    if matches!(decoded.op, None | Some(Op::Clzero { .. })) && zero_thunk::resumes(rip) {
        return -1;
    }
    let Some(op) = decoded.op else {
        let replacing = REPLACING.load(std::sync::atomic::Ordering::Acquire);
        if retry_undecoded(PATCHING.load(Relaxed), replacing, WAIT_SITES.find(rip)) {
            return -1;
        }
        return if insertq_thunk::resumes(rip) { -1 } else { 0 };
    };
    if !unsafe { apply(ctx, op, decoded.next) } {
        return 0;
    }
    let (name, bit) = op.kind();
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::debug!(
            at = format_args!("{rip:#x}"),
            "console instruction: emulating {name}"
        );
    }
    if let Some(kind) = BY_KIND.get(op.tally()) {
        kind.fetch_add(1, Relaxed);
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    if count >= REPORT_FROM && count.is_power_of_two() {
        let kind = |i: usize| BY_KIND.get(i).map_or(0, |k| k.load(Relaxed));
        tracing::debug!(
            emulated = count,
            clzero = kind(0),
            monitorx = kind(1),
            mwaitx = kind(2),
            other = kind(3),
            wait_sites_patched = SITES_PATCHED.load(Relaxed),
            wait_sites_refused = SITES_REFUSED.load(Relaxed),
            wait_sites_full = SITES_FULL.load(Relaxed),
            memory_queries = QUERIES.load(Relaxed),
            resident_answers = RESIDENT_ANSWERS.load(Relaxed),
            resident_misses = RESIDENT_MISSES.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions"
        );
    }
    -1
}

fn retry_undecoded(patching: bool, replacing: bool, site: Option<bool>) -> bool {
    patching && (replacing || site == Some(true))
}

#[cfg(windows)]
unsafe fn apply(ctx: &mut CONTEXT, op: Op, next: u64) -> bool {
    match op {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                ctx.Rax & 0xffff_ffff
            } else {
                ctx.Rax
            };
            let line = address & !(LINE - 1);
            if writable_end(line).is_none() {
                return false;
            }
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        }
        Op::ZeroLoop { limit } => {
            let Some(end) = gpr(ctx, limit).map(|r| *r) else {
                return false;
            };
            let at = ctx.Rip;
            if !unsafe { zero(ctx, end, next) } {
                return false;
            }
            unsafe { zero_thunk::patch(at, next, limit) };
            return true;
        }
        Op::Rdpru => {
            let value = if ctx.Rcx as u32 <= 1 {
                let mut count = 0i64;
                unsafe { QueryPerformanceCounter(&mut count) };
                count as u64
            } else {
                0
            };
            ctx.Rax = value & 0xffff_ffff;
            ctx.Rdx = value >> 32;
        }
        Op::Rdpid { reg } => {
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(ctx, reg) else { return false };
            *r = u64::from(processor);
        }
        Op::Monitorx | Op::Mwaitx => {
            unsafe { patch_wait(ctx.Rip, op) };
            if op == Op::Mwaitx {
                std::hint::spin_loop();
            }
        }
        Op::Clwb { plain } => {
            let len = next.saturating_sub(ctx.Rip) as usize;
            let replaced = unsafe { jump_over(ctx.Rip, len) };
            if !replaced && plain && PAGE - (ctx.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst, field } => {
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(src) => match xmm.get(src) {
                    Some(s) => field_of(s.Low),
                    None => return false,
                },
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, len, index),
                High: 0,
            };
        }
        Op::Insertq { dst, src, field } => {
            if let Field::Immediate { len, index } = field {
                unsafe { insertq_thunk::patch(ctx.Rip, next, dst, src, len, index) };
            }
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(src) else { return false };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(_) => field_of(s.High as u64),
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, len, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
        Op::Patched { .. } => return PATCHING.load(Relaxed),
    }
    ctx.Rip = next;
    true
}

#[cfg(windows)]
unsafe fn patch_wait(at: u64, op: Op) {
    if !PATCHING.load(Relaxed) || WAIT_SITES.find(at).is_some() {
        return;
    }
    if WAIT_SITES.full() {
        if SITES_FULL.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "console instructions: all {SITES} wait sites are taken; waits at other sites are emulated at every execution"
            );
        }
        return;
    }
    let Some((old, new)) = wait_patch(op) else {
        return;
    };
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return;
    }
    if WAIT_SITES.find(at).is_none() && !WAIT_SITES.full() {
        let tried = match span(at, new.len()) {
            None => Err("crosses a 16-byte boundary"),
            Some(span) => match crate::threads::in_title_code(at as usize, new.len() as u32) {
                None => Ok(false),
                Some(false) => Err("outside the title's code"),
                Some(true) => unsafe { exchange(span, &old, &new) }.map(|()| true),
            },
        };
        match tried {
            Ok(false) => {}
            Ok(true) => {
                WAIT_SITES.put(at, true);
                SITES_PATCHED.fetch_add(1, Relaxed);
                let name = op.kind().0;
                tracing::debug!(
                    at = format_args!("{at:#x}"),
                    "console instruction: patched {name} in place"
                );
            }
            Err(why) => {
                WAIT_SITES.put(at, false);
                SITES_REFUSED.fetch_add(1, Relaxed);
                tracing::debug!(
                    at = format_args!("{at:#x}"),
                    "console instruction: wait left to emulation: {why}"
                );
            }
        }
    }
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
}

#[cfg(windows)]
unsafe fn exchange(span: Span, old: &[u8], new: &[u8]) -> Result<(), &'static str> {
    use std::sync::atomic::Ordering::SeqCst;
    if span.width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
        return Err("no 16-byte compare-exchange");
    }
    let word = span.at as *mut u8;
    let mut was = 0;
    if unsafe { VirtualProtect(word.cast(), span.width, PAGE_EXECUTE_READWRITE, &mut was) } == 0 {
        return Err("its protection cannot be changed");
    }
    let swap = |now: u128, next: u128| -> u128 {
        if span.width == 8 {
            let cell = unsafe { AtomicU64::from_ptr(word.cast()) };
            let found = cell.compare_exchange(now as u64, next as u64, SeqCst, SeqCst);
            u128::from(found.unwrap_or_else(|found| found))
        } else {
            unsafe { std::arch::x86_64::cmpxchg16b(word.cast(), now, next, SeqCst, SeqCst) }
        }
    };
    let mut now = swap(0, 0);
    let mut done = Err("its bytes kept changing");
    for _ in 0..4 {
        match splice(now, span.offset, old, new) {
            Splice::Done => done = Ok(()),
            Splice::Changed => done = Err("its bytes are not the instruction's"),
            Splice::Write(next) => {
                let found = swap(now, next);
                if found != now {
                    now = found;
                    continue;
                }
                done = Ok(());
            }
        }
        break;
    }
    unsafe {
        VirtualProtect(word.cast(), span.width, was, &mut was);
        FlushInstructionCache(GetCurrentProcess(), word.cast(), span.width);
    }
    done
}

#[cfg(windows)]
unsafe fn zero(ctx: &mut CONTEXT, limit: u64, end: u64) -> bool {
    let mut rax = ctx.Rax;
    let mut flags = None;
    let mut zeroed = 0u64;
    let mut done = false;
    while zeroed < ZERO_BUDGET {
        let line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(line) else {
            break;
        };
        let fits = region_end.saturating_sub(line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let bytes = run.iterations * LINE;
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, bytes as usize) };
        zeroed += bytes;
        rax = run.rax;
        flags = Some(run.flags);
        if !run.more {
            done = true;
            break;
        }
    }
    let Some(flags) = flags else { return false };
    ZEROED.fetch_add(zeroed, Relaxed);
    ctx.Rax = rax;
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | flags;
    if done {
        ctx.Rip = end;
    }
    true
}

#[cfg(windows)]
fn gpr(ctx: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        15 => &mut ctx.R15,
        _ => return None,
    })
}

#[cfg(windows)]
fn query(at: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    (unsafe { VirtualQuery(at as *const _, &mut info, size) } != 0).then_some(info)
}

#[cfg(windows)]
fn writable_end(at: u64) -> Option<u64> {
    let remembered = REGIONS.try_with(|r| r.get().find(at));
    if let Ok(Some(end)) = remembered {
        return Some(end);
    }
    let in_run = RUN.try_with(|r| {
        let (start, end, uses) = r.get();
        let inside = uses > 0 && start <= at && at < end;
        if inside {
            r.set((start, end, uses - 1));
        }
        inside.then_some(end)
    });
    if let Ok(Some(end)) = in_run {
        return Some(end);
    }
    if let Some(end) = resident_writable_end(at) {
        let _ = RUN.try_with(|r| r.set((at & !(PAGE - 1), end, REGION_USES)));
        return Some(end);
    }
    let info = query(at)?;
    let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let start = info.BaseAddress as u64;
    let end = start.saturating_add(info.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        let mut regions = r.get();
        regions.remember(start, end);
        r.set(regions);
    });
    Some(end)
}

#[cfg(windows)]
const RESIDENT_ASK: usize = 64;

#[cfg(windows)]
fn resident_writable_end(at: u64) -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    let first = at & !(PAGE - 1);
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; RESIDENT_ASK] = unsafe { std::mem::zeroed() };
    for (i, entry) in info.iter_mut().enumerate() {
        entry.VirtualAddress = first.wrapping_add(i as u64 * PAGE) as *mut _;
    }
    let asked = unsafe {
        K32QueryWorkingSetEx(
            GetCurrentProcess(),
            info.as_mut_ptr().cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } != 0;
    let run = if asked {
        info.iter()
            .take_while(|entry| resident_writable(unsafe { entry.VirtualAttributes.Flags } as u64))
            .count() as u64
    } else {
        0
    };
    let counter = if run > 0 { &RESIDENT_ANSWERS } else { &RESIDENT_MISSES };
    counter.fetch_add(1, Relaxed);
    (run > 0).then(|| first + run * PAGE)
}

fn resident_writable(flags: u64) -> bool {
    const RW: u32 = 0x04;
    const ERW: u32 = 0x40;
    const NOCACHE_WRITECOMBINE: u32 = 0x200 | 0x400;
    let protect = ((flags >> 4) & 0x7ff) as u32 & !NOCACHE_WRITECOMBINE;
    flags & 1 != 0 && (protect == RW || protect == ERW)
}

#[cfg(windows)]
fn next_page_readable(rip: u64) -> bool {
    let remembered = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        let readable = answers.get(rip);
        a.set(answers);
        readable
    });
    if let Ok(Some(readable)) = remembered {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    let readable = query(page).is_some_and(|info| {
        let readable = [
            PAGE_READONLY,
            PAGE_READWRITE,
            PAGE_WRITECOPY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ];
        info.State == MEM_COMMIT
            && info.Protect & PAGE_GUARD == 0
            && readable.contains(&(info.Protect & 0xff))
    });
    let _ = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        answers.put(rip, readable);
        a.set(answers);
    });
    readable
}

#[cfg(windows)]
unsafe fn jump_over(at: u64, len: usize) -> bool {
    let word = at & !7;
    let shift = 8 * (at - word);
    let Some(Ok(displacement)) = len.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    if shift > 48 {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let jump = (0xeb | u64::from(displacement as u8) << 8) << shift;
    let mask = 0xffff << shift;
    let mut old = 0;
    let replaced = unsafe {
        let writable = VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) != 0;
        if writable {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let _ = cell.fetch_update(Relaxed, Relaxed, |v| Some((v & !mask) | jump));
            VirtualProtect(word as *const _, 8, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, 2);
        }
        writable
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    replaced
}

#[cfg(test)]
mod tests {
    use super::{
        ANSWER_USES, Answers, MONITORX, MONITORX_PATCHED, MWAITX, MWAITX_PATCHED, Op, SITES, Sites,
        Span, Splice, classify, retry_undecoded, span, splice, wait_patch,
    };

    fn value(bytes: [u8; 16]) -> u128 {
        u128::from_le_bytes(bytes)
    }

    #[test]
    fn the_wait_instructions_and_their_patches_are_told_apart() {
        let op = |bytes: &[u8]| classify(bytes, 0x1000).op;
        assert_eq!(op(&MONITORX), Some(Op::Monitorx));
        assert_eq!(op(&MWAITX), Some(Op::Mwaitx));
        assert_eq!(op(&MONITORX_PATCHED), Some(Op::Patched { mwaitx: false }));
        assert_eq!(op(&MWAITX_PATCHED), Some(Op::Patched { mwaitx: true }));
        assert_eq!(op(&[0xf3, 0x90, 0xc3]), None);
        assert_eq!(op(&[0x0f, 0x1f, 0x40, 0x00]), None);
        assert_eq!(classify(&MONITORX, 0x1000).next, 0x1003);
        assert_eq!(classify(&MWAITX, 0x1000).next, 0x1003);
    }

    #[test]
    fn only_the_wait_instructions_are_patched() {
        assert_eq!(wait_patch(Op::Monitorx), Some((MONITORX, MONITORX_PATCHED)));
        assert_eq!(wait_patch(Op::Mwaitx), Some((MWAITX, MWAITX_PATCHED)));
        assert_eq!(wait_patch(Op::Rdpru), None);
        assert_eq!(wait_patch(Op::Patched { mwaitx: true }), None);
    }

    #[test]
    fn a_patch_inside_an_aligned_8_bytes_takes_those() {
        for (at, offset) in [(0x1000, 0), (0x1003, 3), (0x1005, 5), (0x100d, 5)] {
            assert_eq!(
                span(at, 3),
                Some(Span {
                    at: at - offset as u64,
                    width: 8,
                    offset
                }),
                "{at:#x}"
            );
        }
    }

    #[test]
    fn a_patch_across_8_bytes_takes_the_aligned_16() {
        assert_eq!(
            span(0x1006, 3),
            Some(Span {
                at: 0x1000,
                width: 16,
                offset: 6
            })
        );
        assert_eq!(
            span(0x100f - 2, 3),
            Some(Span {
                at: 0x1008,
                width: 8,
                offset: 5
            })
        );
        assert_eq!(
            span(0x1007, 3),
            Some(Span {
                at: 0x1000,
                width: 16,
                offset: 7
            })
        );
    }

    #[test]
    fn a_patch_across_16_bytes_or_a_page_is_refused() {
        assert_eq!(span(0x100e, 3), None);
        assert_eq!(span(0x100f, 3), None);
        assert_eq!(span(0x1ffe, 3), None);
        assert_eq!(span(0x1ffd, 3).map(|s| s.at + s.width as u64), Some(0x2000));
    }

    #[test]
    fn the_old_bytes_are_replaced_and_the_rest_kept() {
        let mut bytes: [u8; 16] = std::array::from_fn(|i| i as u8 + 1);
        bytes[7..10].copy_from_slice(&MWAITX);
        let mut want = bytes;
        want[7..10].copy_from_slice(&MWAITX_PATCHED);
        assert_eq!(
            splice(value(bytes), 7, &MWAITX, &MWAITX_PATCHED),
            Splice::Write(value(want))
        );
    }

    #[test]
    fn an_8_byte_span_keeps_its_high_bytes_clear() {
        let mut bytes = [0xccu8; 16];
        bytes[8..].fill(0);
        bytes[2..5].copy_from_slice(&MONITORX);
        let Splice::Write(next) = splice(value(bytes), 2, &MONITORX, &MONITORX_PATCHED) else {
            panic!("not written");
        };
        assert_eq!(next >> 64, 0);
        assert_eq!(&next.to_le_bytes()[2..5], &MONITORX_PATCHED);
        assert_eq!(&next.to_le_bytes()[..2], &[0xcc, 0xcc]);
    }

    #[test]
    fn a_patched_site_is_found_patched() {
        let mut bytes = [0x90u8; 16];
        bytes[4..7].copy_from_slice(&MWAITX_PATCHED);
        assert_eq!(
            splice(value(bytes), 4, &MWAITX, &MWAITX_PATCHED),
            Splice::Done
        );
    }

    #[test]
    fn other_bytes_are_left_alone() {
        let mut bytes = [0x90u8; 16];
        bytes[4..8].copy_from_slice(&[0x67, 0x0f, 0x01, 0xfa]);
        assert_eq!(
            splice(value(bytes), 4, &MONITORX, &MONITORX_PATCHED),
            Splice::Changed
        );
        assert_eq!(splice(0, 14, &MWAITX, &MWAITX_PATCHED), Splice::Changed);
    }

    #[test]
    fn sites_are_remembered_with_how_they_went() {
        let sites = Sites::new();
        assert_eq!(sites.find(0x7ff6_1234_5678), None);
        assert!(sites.put(0x7ff6_1234_5678, true));
        assert!(sites.put(0x7ff6_1234_9000, false));
        assert_eq!(sites.find(0x7ff6_1234_5678), Some(true));
        assert_eq!(sites.find(0x7ff6_1234_9000), Some(false));
        assert_eq!(sites.find(0x7ff6_1234_5679), None);
        assert!(!sites.full());
    }

    #[cfg(windows)]
    #[test]
    fn a_refused_site_keeps_its_slot() {
        let sites = Sites::new();
        assert!(sites.put(0x1000, true));
        assert!(sites.put(0x2000, true));
        sites.refuse(0x1000);
        assert_eq!(sites.find(0x1000), Some(false));
        assert_eq!(sites.find(0x2000), Some(true));
    }

    #[test]
    fn sites_stop_being_taken_when_full() {
        let sites = Sites::new();
        for i in 0..SITES as u64 {
            assert!(sites.put(0x1000 + i, i % 2 == 0));
        }
        assert!(sites.full());
        assert!(!sites.put(0x9000, true));
        assert_eq!(sites.find(0x1000 + SITES as u64 - 1), Some(false));
        assert_eq!(sites.find(0x9000), None);
    }

    #[test]
    fn undecoded_bytes_retry_when_their_patch_finished_after_the_read() {
        assert!(retry_undecoded(true, true, None));
        assert!(retry_undecoded(true, false, Some(true)));
        assert!(!retry_undecoded(true, false, Some(false)));
        assert!(!retry_undecoded(true, false, None));
        assert!(!retry_undecoded(false, true, Some(true)));
    }

    #[test]
    fn an_answer_is_forgotten_after_its_uses() {
        for readable in [true, false] {
            let mut answers = Answers::EMPTY;
            answers.put(0x1_000, readable);
            for _ in 0..ANSWER_USES {
                assert_eq!(answers.get(0x1_000), Some(readable));
            }
            assert_eq!(answers.get(0x1_000), None);
            answers.put(0x1_000, !readable);
            assert_eq!(answers.get(0x1_000), Some(!readable));
        }
    }
}

#[cfg(test)]
mod resident_tests {
    use super::*;

    #[cfg(windows)]
    struct Fixed(u64);

    #[cfg(windows)]
    impl Fixed {
        fn new() -> Self {
            use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc};
            let base = unsafe {
                let size = 16 * PAGE as usize;
                let base = VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS);
                assert!(!base.is_null());
                let committed = VirtualAlloc(base, 8 * PAGE as usize, MEM_COMMIT, PAGE_READWRITE);
                assert!(!committed.is_null());
                std::ptr::write_bytes(base.cast::<u8>(), 1, 8 * PAGE as usize);
                base as u64
            };
            Fixed(base)
        }

        fn end(&self) -> u64 {
            self.0 + 8 * PAGE
        }
    }

    #[cfg(windows)]
    impl Drop for Fixed {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn resident_writable_reads_valid_and_protection() {
        let page = |valid: u64, protect: u64| valid | protect << 4;
        assert!(resident_writable(page(1, 0x04)));
        assert!(resident_writable(page(1, 0x40)));
        assert!(
            resident_writable(page(1, 0x04 | 0x400)),
            "write-combined read-write"
        );
        assert!(!resident_writable(page(0, 0x04)), "not in the working set");
        assert!(
            !resident_writable(page(1, 0x02)),
            "read-only (a guarded block)"
        );
        assert!(!resident_writable(page(1, 0x04 | 0x100)), "a guard page");
        assert!(!resident_writable(page(1, 0x08)), "copy-on-write");
        assert!(resident_writable(
            page(1, 0x04) | 0b1110 | 1 << 15 | 0x3f << 16
        ));
    }

    #[cfg(windows)]
    #[test]
    fn resident_writable_end_takes_touched_heap_pages_only() {
        let fixed = Fixed::new();
        let at = fixed.0 + 100;
        let end = resident_writable_end(at);
        assert_eq!(end, Some(fixed.end()), "the 8 touched pages, not the reserved rest");
        assert!(resident_writable_end(0x10).is_none(), "the null page");
        let code = resident_writable_end as *const () as usize as u64;
        assert!(
            resident_writable_end(code).is_none(),
            "code is not writable"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_resident_run_takes_no_region_slot() {
        let fixed = Fixed::new();
        let (at, end) = (fixed.0, fixed.end());
        REGIONS.with(|r| r.set(Regions::EMPTY));
        RUN.with(|r| r.set((0, 0, 0)));
        assert_eq!(writable_end(at), Some(end), "the 8 touched pages");
        let (start, run_end, uses) = RUN.with(|r| r.get());
        assert_eq!((start, run_end, uses), (at, end, REGION_USES));
        assert!(
            REGIONS.with(|r| r.get().slots.iter().all(|(start, end)| start == end)),
            "no region slot taken"
        );
        assert_eq!(writable_end(at + 64), Some(end));
        assert_eq!(RUN.with(|r| r.get().2), REGION_USES - 1);
        RUN.with(|r| r.set((start, end, 0)));
        assert_eq!(writable_end(at), Some(end));
        assert_eq!(RUN.with(|r| r.get().2), REGION_USES, "a fresh answer");
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn a_remembered_region_answers_ten_thousand_times() {
        let mut regions = Regions::EMPTY;
        regions.remember(0x1000, 0x2000);
        for _ in 0..10_000 {
            assert_eq!(regions.find(0x1000), Some(0x2000));
        }
    }

    #[test]
    fn a_region_answers_only_inside_itself() {
        let mut regions = Regions::EMPTY;
        regions.remember(0x1000, 0x2000);
        assert_eq!(regions.find(0x0fff), None);
        assert_eq!(regions.find(0x1fff), Some(0x2000));
        assert_eq!(regions.find(0x2000), None);
    }

    #[test]
    fn a_fifth_region_takes_the_oldest_slot() {
        let mut regions = Regions::EMPTY;
        regions.remember(0x1000, 0x2000);
        regions.remember(0x3000, 0x4000);
        regions.remember(0x5000, 0x6000);
        regions.remember(0x7000, 0x8000);
        regions.remember(0x9000, 0xa000);
        assert_eq!(regions.find(0x1000), None);
        assert_eq!(regions.find(0x3000), Some(0x4000));
        assert_eq!(regions.find(0x5000), Some(0x6000));
        assert_eq!(regions.find(0x7000), Some(0x8000));
        assert_eq!(regions.find(0x9000), Some(0xa000));
    }
}
