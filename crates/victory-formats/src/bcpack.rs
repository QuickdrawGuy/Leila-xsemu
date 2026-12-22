// SPDX-License-Identifier: GPL-3.0-or-later
// Derived from LarpCeption (https://github.com/larpalpatin/LarpCeption),
// copyright larpalpatin, licensed GPL-3.0-or-later. Adapted for LARP, 2026.

use std::fmt;

mod avx2;
mod avx512;
#[cfg(target_arch = "x86_64")]
mod bc7_fast;
#[cfg(test)]
mod reference;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BCPack: {}", self.0)
    }
}

impl std::error::Error for Error {}

const MODELS: usize = 128;
const BUCKETS: usize = 9;
const HISTORY: usize = 256;
const DICTIONARY: usize = 255;
const LOW: u32 = 1 << 24;
const ROUND_BYTES: usize = 8;

const BUILTIN: &[u8] = include_bytes!("bcpack-tables.bin");

pub const IDENTITY: [&[u8]; 5] = [
    include_bytes!("bcpack.rs"),
    include_bytes!("bcpack/avx2.rs"),
    include_bytes!("bcpack/avx512.rs"),
    include_bytes!("bcpack/bc7_fast.rs"),
    BUILTIN,
];

pub const TABLES_SIZE: usize = MODELS * BUCKETS * 2
    + 256
    + 64
    + 256
    + 64
    + 64
    + 512 * 2
    + DICTIONARY * (6 + 16 + 8 + 32 + 2 + 16 + 4 + 32 + 25 + 33 + 50 + 66);

#[derive(Clone, Copy, Default)]
struct Plain {
    ep: [u8; 8],
    ix: [u8; 32],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ep {
    e: [[u16; 3]; 4],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ix {
    mode: u8,
    ix: [i16; 16],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ep {
    ctrl: u16,
    rows: [[u16; 8]; 3],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ix {
    bits: [u8; 2],
    ix: [[i16; 16]; 2],
}

pub fn old_bc7_reading() -> bool {
    std::env::var_os("LEILA_BCPACK_OLD_BC7").is_some_and(|v| v == "1")
}

pub struct Tables {
    #[cfg(target_arch = "x86_64")]
    packed_bc7: std::sync::OnceLock<(Vec<bc7_fast::Control>, Vec<bc7_fast::History>)>,
    start: [[u32; BUCKETS + 1]; MODELS],
    bucket: Box<[[u8; 256]; MODELS]>,
    slots: Box<[[Slot; BUCKETS]; MODELS]>,
    rank1: [u8; 256],
    rank3a: [u8; 64],
    rank3c: [u8; 256],
    rank4: [u8; 64],
    rank5: [u8; 64],
    ctrl7: [u16; 512],
    bc1: Vec<Plain>,
    bc3: Vec<Plain>,
    bc4: Vec<Plain>,
    bc5: Vec<Plain>,
    bc6: Vec<(Bc6Ep, Bc6Ix)>,
    bc7: Vec<(Bc7Ep, Bc7Ix)>,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    start: u32,
    freq: u32,
    base: u32,
    recip: u64,
}

struct Reader<'a>(&'a [u8], bool);

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self(data, false)
    }
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        if self.0.len() < N {
            self.1 = true;
            return [0; N];
        }
        let (head, rest) = self.0.split_at(N);
        self.0 = rest;
        head.try_into().unwrap_or([0; N])
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.bytes())
    }
    fn truncated(&self) -> bool {
        self.1
    }
}

impl Tables {
    pub fn builtin() -> Result<Tables, Error> {
        Tables::parse(BUILTIN)
    }

    pub fn parse(bytes: &[u8]) -> Result<Tables, Error> {
        Tables::parse_with(bytes, old_bc7_reading())
    }

    pub fn parse_with(bytes: &[u8], old_bc7: bool) -> Result<Tables, Error> {
        if bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader::new(bytes);
        let mut freq = [[0u32; BUCKETS]; MODELS];
        let mut start = [[0u32; BUCKETS + 1]; MODELS];
        let mut bucket = Box::new([[0u8; 256]; MODELS]);
        let mut slots = Box::new([[Slot::default(); BUCKETS]; MODELS]);
        for m in 0..MODELS {
            for f in &mut freq[m] {
                *f = u32::from(r.u16());
            }
            let used = m / 16 + 2;
            let mut at = 0u32;
            for b in 0..used {
                if freq[m][b] == 0 {
                    return Err(Error("a model has an empty bucket"));
                }
                start[m][b] = at;
                slots[m][b] = if b == 0 {
                    Slot {
                        start: 1,
                        freq: freq[m][0] - 1,
                        base: 0,
                        recip: 0,
                    }
                } else {
                    Slot {
                        start: at,
                        freq: freq[m][b],
                        base: 1 << (b - 1),
                        recip: (1u64 << 32).div_ceil(u64::from(freq[m][b])),
                    }
                };
                at += freq[m][b] << b.saturating_sub(1);
            }
            if at != 1 << 16 {
                return Err(Error("a model does not tile 65536"));
            }
            start[m][used..].fill(1 << 16);
            for (window, b) in bucket[m].iter_mut().enumerate() {
                let first = (window as u32) << 8;
                *b = start[m][1..].iter().filter(|&&s| s <= first).count() as u8;
            }
        }
        let rank1 = r.bytes();
        let rank3a = r.bytes();
        let rank3c = r.bytes();
        let rank4 = r.bytes();
        let rank5 = r.bytes();
        let mut ctrl7 = [0u16; 512];
        for c in &mut ctrl7 {
            *c = r.u16();
        }
        let mut plain = |ep: usize, ix: usize| {
            (0..DICTIONARY)
                .map(|_| {
                    let mut p = Plain::default();
                    for v in &mut p.ep[..ep] {
                        *v = r.u8();
                    }
                    for v in &mut p.ix[..ix] {
                        *v = r.u8();
                    }
                    p
                })
                .collect::<Vec<_>>()
        };
        let bc1 = plain(6, 16);
        let bc3 = plain(8, 32);
        let bc4 = plain(2, 16);
        let bc5 = plain(4, 32);
        let bc6 = (0..DICTIONARY)
            .map(|_| {
                r.u8();
                let mut ep = Bc6Ep::default();
                for v in ep.e.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc6Ix {
                    mode: r.u8(),
                    ..Default::default()
                };
                for v in &mut ix.ix {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();
        let bc7 = (0..DICTIONARY)
            .map(|_| {
                let mut ep = Bc7Ep {
                    ctrl: r.u16(),
                    ..Default::default()
                };
                for v in ep.rows.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc7Ix {
                    bits: [r.u8(), r.u8()],
                    ..Default::default()
                };
                if old_bc7 {
                    r.u16();
                    for v in &mut ix.ix.as_flattened_mut()[..31] {
                        *v = r.u16() as i16;
                    }
                } else {
                    for v in ix.ix.as_flattened_mut() {
                        *v = r.u16() as i16;
                    }
                }
                (ep, ix)
            })
            .collect();
        if r.truncated() {
            return Err(Error("truncated input table"));
        }
        Ok(Tables {
            #[cfg(target_arch = "x86_64")]
            packed_bc7: std::sync::OnceLock::new(),
            start,
            bucket,
            slots,
            rank1,
            rank3a,
            rank3c,
            rank4,
            rank5,
            ctrl7,
            bc1,
            bc3,
            bc4,
            bc5,
            bc6,
            bc7,
        })
    }
}

pub fn decode(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables) -> Result<(), Error> {
    decode_with(bc, src, dst, tables, best_path())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LanePath {
    Scalar,
    Avx2,
    Avx512,
}

fn best_path() -> LanePath {
    #[cfg(target_arch = "x86_64")]
    {
        if avx512::usable() {
            return LanePath::Avx512;
        }
        if avx2::usable() {
            return LanePath::Avx2;
        }
    }
    LanePath::Scalar
}

fn decode_with(
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    tables: &Tables,
    path: LanePath,
) -> Result<(), Error> {
    let block = match bc {
        1 | 4 => 8,
        3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if dst.is_empty() || !dst.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let t = tables;
    let (widths, per) = layout(bc);
    let lanes = Lanes::new(widths, per, src, path);
    #[cfg(target_arch = "x86_64")]
    if bc == 7 && path != LanePath::Scalar && bc7_fast::usable() {
        let (controls, dictionary) = packed_bc7_tables(t);
        return BC7_FAST_HISTORY.with_borrow_mut(|history| {
            blocks(t, lanes, dst, block, |i, record, block| unsafe {
                bc7_fast::decode_block(
                    i,
                    record.try_into().unwrap(),
                    block,
                    controls,
                    dictionary,
                    &mut **history,
                )
            })
        });
    }
    match bc {
        1 => PLAIN_HISTORY.with_borrow_mut(|history| {
            blocks(
                t,
                lanes,
                dst,
                block,
                plain(&t.bc1, &BC1, history, |s| bc1_residual(t, s), bc1_pack),
            )
        }),
        3 => PLAIN_HISTORY.with_borrow_mut(|history| {
            blocks(
                t,
                lanes,
                dst,
                block,
                plain(&t.bc3, &BC3, history, |s| bc3_residual(t, s), bc3_pack),
            )
        }),
        4 => PLAIN_HISTORY.with_borrow_mut(|history| {
            blocks(
                t,
                lanes,
                dst,
                block,
                plain(&t.bc4, &BC4, history, |s| bc4_residual(t, s), bc4_pack),
            )
        }),
        5 => PLAIN_HISTORY.with_borrow_mut(|history| {
            blocks(
                t,
                lanes,
                dst,
                block,
                plain(&t.bc5, &BC5, history, |s| bc5_residual(t, s), bc5_pack),
            )
        }),
        6 => BC6_HISTORY.with_borrow_mut(|history| {
            blocks(t, lanes, dst, block, bc6(&t.bc6, history))
        }),
        _ => BC7_HISTORY.with_borrow_mut(|history| {
            blocks(t, lanes, dst, block, bc7(t, history))
        }),
    }
}

fn layout(bc: u8) -> (&'static [u8], usize) {
    match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
        _ => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
    }
}

const CHUNK: usize = 64;
const STUCK: Error = Error("the stream ends early or is corrupt");
const RECORD_SLACK: usize = 32;

#[cfg(target_arch = "x86_64")]
fn packed_bc7_tables(t: &Tables) -> (&[bc7_fast::Control], &[bc7_fast::History]) {
    let (controls, dictionary) = t.packed_bc7.get_or_init(|| {
        (
            t.ctrl7.iter().copied().map(bc7_fast::Control::new).collect(),
            t.bc7.iter().map(bc7_fast::History::from_dictionary).collect(),
        )
    });
    (controls, dictionary)
}

thread_local! {
    static PLAIN_HISTORY: std::cell::RefCell<Vec<Plain>> =
        std::cell::RefCell::new(vec![Plain::default(); HISTORY]);
    #[cfg(target_arch = "x86_64")]
    static BC7_FAST_HISTORY: std::cell::RefCell<Box<[bc7_fast::History; HISTORY]>> =
        std::cell::RefCell::new(Box::new([bc7_fast::History::default(); HISTORY]));
}

fn blocks(
    t: &Tables,
    mut lanes: Lanes,
    dst: &mut [u8],
    block: usize,
    mut make: impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let stride = lanes.n * lanes.per;
    let mut records = [0u8; CHUNK * 32 + RECORD_SLACK];
    let (mut i, mut failed) = (0, None);
    let mut chunks = dst.chunks_mut(CHUNK * block).peekable();
    while let Some(out) = chunks.next() {
        let last_chunk = chunks.peek().is_none();
        let count = out.len() / block;
        lanes.run(t, &mut records, count, last_chunk)?;
        if failed.is_some() {
            continue;
        }
        for (s, out) in records[..count * stride]
            .chunks_exact(stride)
            .zip(out.chunks_exact_mut(block))
        {
            if let Err(e) = make(i, s, out) {
                failed = Some(e);
                break;
            }
            i += 1;
        }
    }
    failed.map_or(Ok(()), Err)
}

struct Lanes<'a> {
    src: &'a [u8],
    next: usize,
    n: usize,
    per: usize,
    live: u32,
    path: LanePath,
    x: [u32; 16],
    left: [u32; 16],
    latch: [u32; 16],
    out: [u32; 16],
    symbols: [u32; 16],
    width: [u8; 16],
    phase: [u8; 16],
    model: [u8; 16],
    latched: u32,
    holding: u32,
    need: u32,
    stalled: u32,
    payload: u32,
    done: u32,
    long: u32,
    reset: u32,
    idle: u32,
    bounds: [[u16; 16]; 8],
    freqs: [[u16; 16]; 9],
}

impl<'a> Lanes<'a> {
    fn new(widths: &[u8], per: usize, src: &'a [u8], path: LanePath) -> Self {
        let n = widths.len();
        let mut width = [0; 16];
        width[..n].copy_from_slice(widths);
        let live = (1u32 << n) - 1;
        Lanes {
            src,
            next: 0,
            n,
            per,
            live,
            path,
            x: [0; 16],
            left: [0; 16],
            latch: [0; 16],
            out: [0; 16],
            symbols: [0; 16],
            width,
            phase: [0; 16],
            model: [0; 16],
            latched: 0,
            holding: 0,
            need: live,
            stalled: 0,
            payload: 0,
            done: 0,
            long: 0,
            reset: 0,
            idle: 0,
            bounds: [[0; 16]; 8],
            freqs: [[0; 16]; 9],
        }
    }

    fn run(
        &mut self,
        t: &Tables,
        records: &mut [u8],
        count: usize,
        last_chunk: bool,
    ) -> Result<(), Error> {
        assert!(records.len() >= count * self.n * self.per + RECORD_SLACK);
        #[cfg(target_arch = "x86_64")]
        match self.path {
            LanePath::Avx512 => {
                return unsafe { avx512::run(self, t, records, count, last_chunk) }
            }
            LanePath::Avx2 => return unsafe { avx2::run(self, t, records, count, last_chunk) },
            LanePath::Scalar => {}
        }
        self.run_scalar(t, records, count, last_chunk)
    }

    fn run_scalar(
        &mut self,
        t: &Tables,
        records: &mut [u8],
        count: usize,
        last_chunk: bool,
    ) -> Result<(), Error> {
        let positions = count * self.per;
        let mut pos = 0;
        while pos < positions {
            let (mut taken, mut moved) = (0, false);
            for j in 0..self.n {
                let bit = 1 << j;
                let before = taken;
                let finished = last_chunk && pos + 1 == positions && self.done & bit != 0;
                if self.stalled & bit == 0 && !finished {
                    self.step(t, j);
                }
                let waiting = self.holding & self.done & bit != 0;
                if self.need & bit != 0 && !waiting && !finished && taken < ROUND_BYTES {
                    if let Some(&b) = self.src.get(self.next) {
                        self.latch[j] = b.into();
                        self.latched |= bit;
                        self.next += 1;
                        taken += 1;
                    }
                }
                let stalled =
                    !finished && ((self.need & bit != 0 && before >= ROUND_BYTES) || waiting);
                self.stalled = if stalled {
                    self.stalled | bit
                } else {
                    self.stalled & !bit
                };
                if !stalled && self.holding & bit != 0 {
                    self.symbols[j] = self.out[j];
                    self.holding &= !bit;
                    self.done |= bit;
                    moved = true;
                }
            }
            if self.done == self.live {
                let first = pos / self.per * self.n * self.per + pos % self.per;
                for j in 0..self.n {
                    records[first + j * self.per] = self.symbols[j] as u8;
                }
                pos += 1;
                self.done = 0;
                moved = true;
            }
            self.idle = if taken > 0 || moved { 0 } else { self.idle + 1 };
            self.stuck()?;
        }
        Ok(())
    }

    #[inline(always)]
    fn stuck(&self) -> Result<(), Error> {
        if self.idle > 3 { Err(STUCK) } else { Ok(()) }
    }

    #[inline(always)]
    fn step(&mut self, t: &Tables, j: usize) {
        let bit = 1 << j;
        if self.payload & bit == 0 {
            self.header(t, j);
            return;
        }
        let mut x = self.x[j];
        if x < LOW && self.latched & bit != 0 {
            self.latched &= !bit;
            self.left[j] = self.left[j].wrapping_sub(1);
            x = x << 8 | self.latch[j];
        }
        let need = self.left[j] != 0 && self.latched & bit == 0;
        self.need = if need {
            self.need | bit
        } else {
            self.need & !bit
        };
        if x > LOW {
            let (sym, next) = rans(t, self.model[j], x);
            self.x[j] = next;
            self.out[j] = sym;
            self.holding |= bit;
        } else if self.left[j] != 0 {
            self.x[j] = x;
        } else {
            self.end(j);
        }
    }

    #[cold]
    fn end(&mut self, j: usize) {
        let bit = 1 << j;
        self.payload &= !bit;
        self.phase[j] = 0;
        self.need = if self.latched & bit == 0 {
            self.need | bit
        } else {
            self.need & !bit
        };
        if self.reset & bit != 0 {
            self.x[j] = 0;
        }
    }

    #[cold]
    fn header(&mut self, t: &Tables, j: usize) {
        let bit = 1 << j;
        if self.latched & bit == 0 {
            return;
        }
        let b = self.latch[j] as u8;
        self.latched &= !bit;
        self.need |= bit;
        let left = self.left[j];
        let (left, phase) = match self.phase[j] {
            0 => {
                let model = (self.width[j] - (b >> 6)) * 16 + (b & 15);
                self.model[j] = model;
                for (b, bounds) in self.bounds.iter_mut().enumerate() {
                    bounds[j] = (t.start[usize::from(model)][b + 1] - 1) as u16 ^ 0x8000;
                }
                for (b, freqs) in self.freqs.iter_mut().enumerate() {
                    freqs[j] = t.slots[usize::from(model)][b].freq as u16;
                }
                self.reset = if b & 0x10 != 0 {
                    self.reset | bit
                } else {
                    self.reset & !bit
                };
                self.long = if b & 0x20 != 0 {
                    self.long | bit
                } else {
                    self.long & !bit
                };
                (0, 1)
            }
            1 if self.long & bit != 0 => (b.into(), 2),
            1 => (u32::from(b) + 1, 3),
            _ => ((u32::from(b) << 8 | left) + 257, 3),
        };
        self.left[j] = left;
        self.phase[j] = phase;
        if phase == 3 {
            self.payload |= bit;
        }
    }
}

#[inline(always)]
fn rans(t: &Tables, model: u8, x: u32) -> (u32, u32) {
    let slot = x & 0xffff;
    let d = &t.slots[usize::from(model & 127)][bucket_of(t, model & 127, slot)];
    let offset = slot.wrapping_sub(d.start);
    let q = ((u64::from(offset) * d.recip) >> 32) as u32;
    let rem = offset.wrapping_sub(q.wrapping_mul(d.freq));
    (d.base + q, (x >> 16).wrapping_mul(d.freq).wrapping_add(rem))
}

#[inline(always)]
fn bucket_of(t: &Tables, model: u8, slot: u32) -> usize {
    let start = &t.start[usize::from(model)];
    let mut b = usize::from(t.bucket[usize::from(model)][(slot >> 8) as usize]);
    while start[b + 1] <= slot {
        b += 1;
    }
    b
}

#[cfg(test)]
fn lanes(
    t: &Tables,
    widths: &[u8],
    per: usize,
    src: &[u8],
    records: &mut [u8],
    path: LanePath,
) -> Result<(), Error> {
    let mut padded = vec![0; records.len() + RECORD_SLACK];
    let count = records.len() / (widths.len() * per);
    Lanes::new(widths, per, src, path).run(t, &mut padded, count, true)?;
    records.copy_from_slice(&padded[..records.len()]);
    Ok(())
}

fn references(s: &[u8], paired: bool) -> (usize, usize) {
    let (d, ix) = if paired {
        (interleave(s[0], s[1]), interleave(s[2], s[3]))
    } else {
        (s[0], s[1])
    };
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

#[inline(always)]
fn interleave(a: u8, b: u8) -> u8 {
    const SPREAD: [u8; 16] = [0, 1, 4, 5, 16, 17, 20, 21, 64, 65, 68, 69, 80, 81, 84, 85];
    SPREAD[usize::from(a & 15)] | SPREAD[usize::from(b & 15)] << 1
}

fn pick<'a, T>(i: usize, r: usize, history: &'a [T], dictionary: &'a [T], zero: &'a T) -> Option<&'a T> {
    match r {
        0 => Some(zero),
        r if r <= i => history.get((i - r) % HISTORY),
        r => dictionary.get(r - i - 1),
    }
}

const OUT_OF_RANGE: Error = Error("dictionary reference out of range");

fn zz(v: u8, bits: u32) -> u8 {
    let mask = ((1u32 << bits) - 1) as u8;
    ((v >> 1) ^ if v & 1 != 0 { mask } else { 0 }) & mask
}

struct Widths {
    ep: [u8; 8],
    ix: [u8; 32],
    paired: bool,
}

const fn widths(ep: [u8; 8], ix3: usize, ix2: usize, paired: bool) -> Widths {
    let mut ix = [0; 32];
    let mut k = 0;
    while k < ix3 + ix2 {
        ix[k] = if k < ix3 { 3 } else { 2 };
        k += 1;
    }
    Widths { ep, ix, paired }
}

const BC1: Widths = widths([5, 6, 5, 5, 6, 5, 0, 0], 0, 16, false);
const BC3: Widths = widths([5, 6, 5, 5, 6, 5, 8, 8], 16, 16, true);
const BC4: Widths = widths([8, 8, 0, 0, 0, 0, 0, 0], 16, 0, false);
const BC5: Widths = widths([8, 8, 8, 8, 0, 0, 0, 0], 32, 0, true);

fn plain<'a>(
    dictionary: &'a [Plain],
    w: &'a Widths,
    history: &'a mut [Plain],
    residual: impl Fn(&[u8]) -> Plain + 'a,
    pack: fn(&Plain, &mut [u8]),
) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + 'a {
    let zero = Plain::default();
    let (ep_mask, ix_mask) = (
        w.ep.map(|bits| ((1u16 << bits) - 1) as u8),
        w.ix.map(|bits| (1u8 << bits) - 1),
    );
    move |i, s, block| {
        let (ep_ref, ix_ref) = references(s, w.paired);
        let ep_ref = pick(i, ep_ref, &history, dictionary, &zero).ok_or(OUT_OF_RANGE)?.ep;
        let ix_ref = pick(i, ix_ref, &history, dictionary, &zero).ok_or(OUT_OF_RANGE)?.ix;
        let mut v = residual(s);
        for k in 0..8 {
            v.ep[k] = v.ep[k].wrapping_add(ep_ref[k]) & ep_mask[k];
        }
        for k in 0..32 {
            v.ix[k] = v.ix[k].wrapping_add(ix_ref[k]) & ix_mask[k];
        }
        history[i % HISTORY] = v;
        pack(&v, block);
        Ok(())
    }
}

fn quads(rank: &[u8; 256], s: &[u8], ix: &mut [u8]) {
    for (q, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym)];
        let base = (q >> 1) * 8 + (q & 1) * 2;
        for (k, p) in [0, 1, 4, 5].into_iter().enumerate() {
            ix[base + p] = v >> (2 * k) & 3;
        }
    }
}

fn pairs(rank: &[u8; 64], s: &[u8], ix: &mut [u8]) {
    for (k, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym & 63)];
        ix[2 * k] = v & 7;
        ix[2 * k + 1] = v >> 4 & 7;
    }
}

fn bc1_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    for (k, bits) in [5, 6, 5, 5, 6, 5].into_iter().enumerate() {
        v.ep[k] = zz(s[2 + k], bits);
    }
    quads(&t.rank1, &s[8..12], &mut v.ix);
    v
}

fn bc3_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain {
        ep: [
            zz(s[14], 5),
            zz(s[16], 6),
            zz(s[18], 5),
            zz(s[15], 5),
            zz(s[17], 6),
            zz(s[19], 5),
            zz(s[4], 8),
            zz(s[5], 8),
        ],
        ..Default::default()
    };
    pairs(&t.rank3a, &s[6..14], &mut v.ix[..16]);
    quads(&t.rank3c, &s[20..24], &mut v.ix[16..]);
    v
}

fn bc4_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    v.ep[..2].copy_from_slice(&[zz(s[2], 8), zz(s[3], 8)]);
    pairs(&t.rank4, &s[4..12], &mut v.ix[..16]);
    v
}

fn bc5_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    for k in 0..4 {
        v.ep[k] = zz(s[4 + k], 8);
    }
    pairs(&t.rank5, &s[8..24], &mut v.ix);
    v
}

const BC1_CODE: [u32; 4] = [0, 2, 3, 1];
const BC4_CODE: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

fn bc1_color(ep: &[u8], ix: &[u8], out: &mut [u8]) {
    let c0 = u16::from(ep[0]) << 11 | u16::from(ep[1]) << 5 | u16::from(ep[2]);
    let c1 = u16::from(ep[3]) << 11 | u16::from(ep[4]) << 5 | u16::from(ep[5]);
    let bits = (0..16).fold(0, |acc, p| {
        acc | BC1_CODE[usize::from(ix[p] & 3)] << (2 * p)
    });
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&bits.to_le_bytes());
}

fn bc4_alpha(e0: u8, e1: u8, ix: &[u8], out: &mut [u8]) {
    let bits = (0..16).fold(0u64, |acc, p| {
        acc | BC4_CODE[usize::from(ix[p] & 7)] << (16 + 3 * p)
    });
    let v = u64::from(e0 ^ 0x80) | u64::from(e1 ^ 0x80) << 8 | bits;
    out[..8].copy_from_slice(&v.to_le_bytes());
}

fn bc1_pack(v: &Plain, out: &mut [u8]) {
    bc1_color(&v.ep, &v.ix, out);
}

fn bc3_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[6], v.ep[7], &v.ix[..16], &mut out[..8]);
    bc1_color(&v.ep, &v.ix[16..], &mut out[8..]);
}

fn bc4_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[0], v.ep[1], &v.ix, out);
}

fn bc5_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[0], v.ep[1], &v.ix[..16], &mut out[..8]);
    bc4_alpha(v.ep[2], v.ep[3], &v.ix[16..], &mut out[8..]);
}

static NIBBLES: [[i16; 2]; 256] = {
    let mut t = [[0; 2]; 256];
    let mut b = 0;
    while b < 256 {
        let mut h = 0;
        while h < 2 {
            let mut u = 0;
            let mut k = 0;
            while k < 4 {
                u |= (b >> (2 * k + h) & 1) << k;
                k += 1;
            }
            t[b][h] = (u >> 1) as i16 ^ -((u & 1) as i16);
            h += 1;
        }
        b += 1;
    }
    t
};

#[inline(always)]
fn nibbles(b: u8, odd_first: bool) -> [i16; 2] {
    let [even, odd] = NIBBLES[usize::from(b)];
    if odd_first { [odd, even] } else { [even, odd] }
}

#[inline(always)]
fn add_indices(cur: &[i16; 16], bits: u8, refs: &[i16; 16], ref_bits: u8) -> [i16; 16] {
    let shift = 16 - u32::from(bits);
    let (ref_mask, ref_shift) = if ref_bits == 0 || ref_bits > 16 {
        (0, 0)
    } else {
        (0xffff, 16 - u32::from(ref_bits))
    };
    std::array::from_fn(|p| {
        let r = ((refs[p] as u16) << ref_shift) & ref_mask;
        (((cur[p] as u16) << shift).wrapping_add(r) as i16) >> shift
    })
}

#[derive(Default)]
struct Bits {
    v: u128,
    at: u32,
}

impl Bits {
    fn put(&mut self, value: u64, n: u32) {
        if n > 0 && self.at < 128 {
            self.v |= (u128::from(value) & ((1u128 << n) - 1)) << self.at;
        }
        self.at += n;
    }
}

const ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

const BC7_BITS: [[u8; 4]; 8] = [
    [4, 4, 4, 0],
    [6, 6, 6, 0],
    [5, 5, 5, 0],
    [7, 7, 7, 0],
    [5, 5, 5, 6],
    [7, 7, 7, 8],
    [7, 7, 7, 7],
    [5, 5, 5, 5],
];
const BC7_INDEX: [[u8; 2]; 8] = [
    [3, 0],
    [3, 0],
    [2, 0],
    [2, 0],
    [3, 2],
    [2, 2],
    [4, 0],
    [2, 0],
];

fn pbits(mode: u16) -> bool {
    matches!(mode, 0 | 1 | 3 | 6 | 7)
}

fn bc7_precision(ctrl: u16) -> [u8; 4] {
    let (mode, rot) = (ctrl & 7, usize::from(ctrl >> 3 & 3));
    let mut p = BC7_BITS[usize::from(mode)];
    if rot != 0 {
        p.swap(3, rot - 1);
    } else if pbits(mode) {
        p[0] += 1;
    }
    p
}

thread_local! {
    static BC7_HISTORY: std::cell::RefCell<Vec<(Bc7Ep, Bc7Ix)>> =
        std::cell::RefCell::new(vec![(Bc7Ep::default(), Bc7Ix::default()); HISTORY]);
}

fn bc7<'a>(
    t: &'a Tables,
    history: &'a mut [(Bc7Ep, Bc7Ix)],
) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + 'a {
    let zero = (Bc7Ep::default(), Bc7Ix::default());
    move |i, s, block| {
        let (ep_ref, ix_ref) = references(s, true);
        let ctrl = t.ctrl7[usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31)];
        if ctrl == 0 {
            return Err(Error("unused BC7 control code"));
        }
        let mode = usize::from(ctrl & 7);
        let subsets = usize::from((ctrl & 0xff) >> 6);
        let prec = bc7_precision(ctrl);
        let three = subsets == 3;
        let or0 = |v: u8| if three { 0 } else { v };
        let if3 = |v: u8| if three { v } else { 0 };
        let stored = [
            [s[4], s[5], s[6], s[7], s[8], s[9], or0(s[10]), or0(s[11])],
            [
                s[12],
                s[13],
                s[14],
                s[15],
                s[16],
                s[17],
                or0(s[18]),
                or0(s[19]),
            ],
            [
                s[20],
                s[21],
                if3(s[10]),
                if3(s[11]),
                if3(s[18]),
                if3(s[19]),
                0,
                0,
            ],
        ];
        let r = &pick(i, ep_ref, history, &t.bc7, &zero).ok_or(OUT_OF_RANGE)?.0;
        let mut ep = Bc7Ep {
            ctrl,
            ..Default::default()
        };
        let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));
        let columns = if prec[3] > 0 { 8 } else { 6 };
        for c in 0..columns {
            let p = prec[c / 2];
            if p == 0 {
                continue;
            }
            let mask = 0xffffu16 << (16 - p);
            for (row, st) in stored.iter().enumerate().take(subsets) {
                let v = st[c];
                let residual =
                    (u16::from(v >> 1) ^ (v & 1).wrapping_neg() as i8 as u16) << (16 - p);
                let base = r.rows[if row < common { row } else { 0 }][c] & mask;
                ep.rows[row][c] = base.wrapping_add(residual);
            }
        }
        let bits = BC7_INDEX[mode];
        let rx = &pick(i, ix_ref, history, &t.bc7, &zero).ok_or(OUT_OF_RANGE)?.1;
        let mut ix = Bc7Ix {
            bits,
            ..Default::default()
        };
        for (set, offsets) in [[22, 24, 26, 28], [12, 14, 16, 20]].into_iter().enumerate() {
            if bits[set] == 0 {
                continue;
            }
            let mut cur = [0; 16];
            for (k, o) in offsets.into_iter().enumerate() {
                for b in 0..2 {
                    let pair = nibbles(s[o + b], k < 3);
                    cur[4 * k + 2 * b] = pair[0];
                    cur[4 * k + 2 * b + 1] = pair[1];
                }
            }
            ix.ix[set] = add_indices(&cur, bits[set], &rx.ix[set], rx.bits[set]);
        }
        history[i % HISTORY] = (ep, ix);
        bc7_pack(&ep, &ix, prec, block);
        Ok(())
    }
}

fn bc7_pack(ep: &Bc7Ep, ix: &Bc7Ix, prec: [u8; 4], out: &mut [u8]) {
    let ctrl = ep.ctrl;
    let mode = ctrl & 7;
    let subsets = usize::from((ctrl & 0xff) >> 6);
    let part = usize::from(ctrl >> 8 & 63);
    let rot = usize::from(ctrl >> 3 & 3);
    let mut w = Bits::default();
    w.put(1 << mode, u32::from(mode) + 1);
    match mode {
        0 => w.put(part as u64, 4),
        1 | 2 | 3 | 7 => w.put(part as u64, 6),
        4 => {
            w.put(rot as u64, 2);
            w.put(u64::from(ctrl >> 5 & 1), 1);
        }
        5 => w.put(rot as u64, 2),
        _ => {}
    }
    let ends = 2 * subsets;
    let field = |row: usize, col: usize, p: u8| u64::from(ep.rows[row][col] >> (16 - p));
    let mut order = [0, 1, 2, 3];
    if rot != 0 {
        order.swap(3, rot - 1);
    }
    for ch in order {
        let p = prec[ch];
        if p == 0 {
            continue;
        }
        let drop = u32::from(ch == 0 && pbits(mode));
        let k = u32::from(p) - drop;
        let (mut all, mut n) = (0u64, 0);
        for e in 0..ends {
            all |= (field(e / 2, 2 * ch + e % 2, p) >> drop & ((1 << k) - 1)) << n;
            n += k;
        }
        w.put(all, n);
    }
    match mode {
        1 => (0..subsets).for_each(|row| w.put(field(row, 0, prec[0]) & 1, 1)),
        m if pbits(m) => (0..ends).for_each(|e| w.put(field(e / 2, e % 2, prec[0]) & 1, 1)),
        _ => {}
    }
    let anchors = match subsets {
        2 => 1 | 1 << ANCHOR2[part],
        3 => 1 | 1 << ANCHOR3A[part] | 1 << ANCHOR3B[part],
        _ => 1u32,
    };
    let mut indices = |set: usize| {
        let bits = u32::from(ix.bits[set]);
        let (mut all, mut n) = (0u64, 0);
        for (p, &v) in ix.ix[set].iter().enumerate() {
            let k = bits - (anchors >> p & 1);
            all |= (u64::from(v as u16) & ((1 << k) - 1)) << n;
            n += k;
        }
        w.put(all, n);
    };
    match mode {
        4 => {
            indices(1);
            indices(0);
        }
        5 => {
            indices(0);
            indices(1);
        }
        _ => indices(0),
    }
    out.copy_from_slice(&w.v.to_le_bytes());
}

const BC6_BITS: [[u8; 4]; 15] = [
    [0; 4],
    [10, 5, 5, 5],
    [7, 6, 6, 6],
    [11, 5, 4, 4],
    [11, 4, 5, 4],
    [11, 4, 4, 5],
    [9, 5, 5, 5],
    [8, 6, 5, 5],
    [8, 5, 6, 5],
    [8, 5, 5, 6],
    [6, 6, 6, 6],
    [10, 10, 10, 10],
    [11, 9, 9, 9],
    [12, 8, 8, 8],
    [16, 4, 4, 4],
];
const BC6_CODE: [(u64, u32); 15] = [
    (0, 0),
    (0, 2),
    (1, 2),
    (2, 5),
    (6, 5),
    (10, 5),
    (14, 5),
    (18, 5),
    (22, 5),
    (26, 5),
    (30, 5),
    (3, 5),
    (7, 5),
    (11, 5),
    (15, 5),
];

#[derive(Clone, Copy)]
struct Run {
    ch: u8,
    ep: u8,
    first: u8,
    len: u8,
}

const fn r(ch: u8, ep: u8, first: u8, len: u8) -> Run {
    Run { ch, ep, first, len }
}

const R: u8 = 0;
const G: u8 = 1;
const B: u8 = 2;
const D: Run = r(3, 0, 0, 5);

#[rustfmt::skip]
const BC6_LAYOUT: [&[Run]; 15] = [
    &[],
    &[
        r(G, 2, 4, 1), r(B, 2, 4, 1), r(B, 3, 4, 1), r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(G, 2, 5, 1), r(G, 3, 4, 1), r(G, 3, 5, 1), r(R, 0, 0, 7), r(B, 3, 0, 1), r(B, 3, 1, 1),
        r(B, 2, 4, 1), r(G, 0, 0, 7), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 7),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 5), r(R, 0, 10, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(G, 3, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 5), r(G, 0, 10, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 0, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(G, 2, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(B, 2, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5),
        r(B, 0, 10, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 1, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(B, 3, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 9), r(B, 2, 4, 1), r(G, 0, 0, 9), r(G, 2, 4, 1), r(B, 0, 0, 9), r(B, 3, 4, 1),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(G, 3, 4, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 3, 2, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 3, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 5),
        r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 6),
        r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 0, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(G, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(G, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 6), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 6), r(G, 3, 4, 1), r(B, 3, 0, 1), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 6),
        r(G, 2, 5, 1), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 6), r(G, 3, 5, 1),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 10), r(G, 1, 0, 10), r(B, 1, 0, 10)],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 9), r(R, 0, 10, 1), r(G, 1, 0, 9),
        r(G, 0, 10, 1), r(B, 1, 0, 9), r(B, 0, 10, 1),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 8), r(R, 0, 10, 2), r(G, 1, 0, 8),
        r(G, 0, 10, 2), r(B, 1, 0, 8), r(B, 0, 10, 2),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 6), r(G, 1, 0, 4),
        r(G, 0, 10, 6), r(B, 1, 0, 4), r(B, 0, 10, 6),
    ],
];

fn bc6_index_bits(mode: u8) -> u8 {
    match mode {
        1..=10 => 3,
        11..=14 => 4,
        _ => 0,
    }
}

thread_local! {
    static BC6_HISTORY: std::cell::RefCell<Vec<(Bc6Ep, Bc6Ix)>> =
        std::cell::RefCell::new(vec![(Bc6Ep::default(), Bc6Ix::default()); HISTORY]);
}

fn bc6<'a>(
    dictionary: &'a [(Bc6Ep, Bc6Ix)],
    history: &'a mut [(Bc6Ep, Bc6Ix)],
) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + 'a {
    let zero = (
        Bc6Ep::default(),
        Bc6Ix {
            mode: 11,
            ..Default::default()
        },
    );
    let z = |v: u16| (v >> 1) ^ (v & 1).wrapping_neg();
    let wide = |a: u8, b: u8| {
        (0..8).fold(0u16, |acc, k| {
            acc | u16::from(a >> k & 1) << (2 * k) | u16::from(b >> k & 1) << (2 * k + 1)
        })
    };
    move |i, s, block| {
        let (ep_ref, ix_ref) = references(s, true);
        let mode = s[30].wrapping_add(1);
        if !(1..=14).contains(&mode) {
            return Err(Error("BC6H mode out of range"));
        }
        let two = mode < 11;
        let shift = BC6_BITS[usize::from(mode)].map(|b| 16 - u32::from(b));
        let e0 = [wide(s[4], s[5]), wide(s[6], s[7]), wide(s[8], s[9])].map(z);
        let e1 = [wide(s[10], s[11]), wide(s[12], s[13]), wide(s[14], s[15])].map(z);
        let (e2, e3) = if two {
            (
                [s[16], s[18], s[20]].map(|v| z(v.into())),
                [s[17], s[19], s[21]].map(|v| z(v.into())),
            )
        } else {
            (e0, e1)
        };
        let r = &pick(i, ep_ref, history, dictionary, &zero).ok_or(OUT_OF_RANGE)?.0;
        let mut ep = Bc6Ep::default();
        let mask = |sh: u32| 0xffffu16 << sh;
        for ((e, &r), res) in ep.e[0].iter_mut().zip(&r.e[0]).zip(e0) {
            *e = r.wrapping_add(res << shift[0]) & mask(shift[0]);
        }
        for (k, res) in [e1, e2, e3]
            .iter()
            .enumerate()
            .take(if two { 3 } else { 1 })
        {
            for c in 0..3 {
                ep.e[k + 1][c] =
                    r.e[k + 1][c].wrapping_add(res[c] << shift[1 + c]) & mask(shift[1 + c]);
            }
        }
        if !two {
            for c in 0..3 {
                ep.e[2][c] = (ep.e[0][c] >> shift[0]) << shift[1];
            }
            ep.e[3] = ep.e[1];
        }
        let rx = &pick(i, ix_ref, history, dictionary, &zero).ok_or(OUT_OF_RANGE)?.1;
        let bits = bc6_index_bits(mode);
        let mut ix = Bc6Ix {
            mode,
            ..Default::default()
        };
        let mut cur = [0; 16];
        for k in 0..8 {
            let pair = nibbles(s[22 + k], k < 6);
            cur[2 * k] = pair[0];
            cur[2 * k + 1] = pair[1];
        }
        ix.ix = add_indices(&cur, bits, &rx.ix, bc6_index_bits(rx.mode));
        history[i % HISTORY] = (ep, ix);
        let field = |k: usize, c: usize| {
            let sh = if k == 0 { shift[0] } else { shift[1 + c] };
            u64::from((ep.e[k][c] ^ 0x8000) >> sh)
        };
        let mut w = Bits::default();
        let (code, n) = BC6_CODE[usize::from(mode)];
        w.put(code, n);
        let part = s[31] & 31;
        for run in BC6_LAYOUT[usize::from(mode)] {
            if run.ch == 3 {
                w.put(part.into(), 5);
            } else {
                w.put(
                    field(run.ep.into(), run.ch.into()) >> run.first,
                    run.len.into(),
                );
            }
        }
        let anchors = 1u32
            | if two {
                1 << ANCHOR2[usize::from(part)]
            } else {
                0
            };
        let (mut all, mut n) = (0u64, 0);
        for (p, &v) in ix.ix.iter().enumerate() {
            let k = u32::from(bits) - (anchors >> p & 1);
            let v = (v as u16).wrapping_add(1 << (bits - 1));
            all |= (u64::from(v) & ((1 << k) - 1)) << n;
            n += k;
        }
        w.put(all, n);
        block.copy_from_slice(&w.v.to_le_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_shipped_tables_parse() {
        assert!(super::Tables::builtin().is_ok());
    }

    use super::*;

    fn tables() -> Vec<u8> {
        let mut t = Vec::new();
        for m in 0..MODELS {
            let g = m / 16;
            for b in 0..BUCKETS {
                let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                t.extend_from_slice(&f.to_le_bytes());
            }
        }
        t.extend((0..=255u8).map(|v| v & 0x77));
        t.extend(0..64u8);
        t.extend(0..=255u8);
        t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
        t.extend(0..64u8);
        for code in 0..512u16 {
            let ctrl: u16 = if code == 0 { 0x46 } else { 0 };
            t.extend_from_slice(&ctrl.to_le_bytes());
        }
        t.resize(TABLES_SIZE, 0);
        t
    }

    fn fragment(width: u8, symbols: &[u8]) -> Vec<u8> {
        let f = 1u32 << (15 - width);
        let mut x = LOW;
        let mut bytes = Vec::new();
        for &s in symbols.iter().rev() {
            let (freq, start) = if s == 0 {
                (f - 1, 1)
            } else {
                (f, u32::from(s) * f)
            };
            while x >= (freq << 16) {
                bytes.push(x as u8);
                x >>= 8;
            }
            x = ((x / freq) << 16) + x % freq + start;
        }
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.reverse();
        let mut out = vec![0];
        if bytes.len() > 256 {
            out[0] |= 0x20;
            let n = bytes.len() - 257;
            out.extend_from_slice(&[n as u8, (n >> 8) as u8]);
        } else {
            out.push((bytes.len() - 1) as u8);
        }
        out.extend(bytes);
        out
    }

    fn stream(widths: &[u8], per: usize, records: &[Vec<u8>]) -> Vec<u8> {
        let t = reference::Tables::parse(&tables()).unwrap();
        let stride = widths.len() * per;
        let mut queues: Vec<std::collections::VecDeque<u8>> = (0..widths.len())
            .map(|j| {
                let syms: Vec<u8> = records
                    .iter()
                    .flat_map(|r| r[j * per..j * per + per].to_vec())
                    .collect();
                let mut bytes = fragment(widths[j], &syms);
                bytes.extend([0, 1, 0, 0]);
                bytes.into()
            })
            .collect();
        let mut out = Vec::new();
        let mut check = vec![0; records.len() * stride];
        let fetch = |j: usize| {
            let b = queues[j]
                .pop_front()
                .expect("a parked lane asked for input");
            out.push(b);
            Some(b)
        };
        reference::lanes(&t, widths, per, records.len(), fetch, &mut check).unwrap();
        assert_eq!(check, records.concat());
        for vector in paths() {
            let mut again = vec![0; check.len()];
            lanes(
                &Tables::parse(&tables()).unwrap(),
                widths,
                per,
                &out,
                &mut again,
                vector,
            )
            .unwrap();
            assert!(again == check, "path {vector:?}");
        }
        out
    }

    fn paths() -> Vec<LanePath> {
        let mut paths = vec![LanePath::Scalar];
        if avx2::usable() {
            paths.push(LanePath::Avx2);
        }
        if avx512::usable() {
            paths.push(LanePath::Avx512);
        }
        paths
    }

    const BC4_LANES: [u8; 12] = [7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];

    fn zigzag(v: i32) -> u8 {
        if v >= 0 {
            (2 * v) as u8
        } else {
            (-2 * v - 1) as u8
        }
    }

    #[test]
    fn repeated_decodes_reuse_thread_local_histories_without_leaking() {
        let t = Tables::parse(&tables()).unwrap();
        let bc1_lanes = [7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7];
        let bc1_records = random_records(&bc1_lanes, 1, 9, false);
        let bc1_src = stream(&bc1_lanes, 1, &bc1_records);
        let bc7_lanes = [3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4];
        let bc7_records = random_records(&bc7_lanes, 2, 9, true);
        let bc7_src = stream(&bc7_lanes, 2, &bc7_records);
        let mut first_bc1 = vec![0; 9 * 8];
        let mut first_bc7 = vec![0; 9 * 16];
        decode(1, &bc1_src, &mut first_bc1, &t).unwrap();
        decode(7, &bc7_src, &mut first_bc7, &t).unwrap();
        let mut again_bc1 = vec![0; 9 * 8];
        let mut again_bc7 = vec![0; 9 * 16];
        decode(7, &bc7_src, &mut again_bc7, &t).unwrap();
        decode(1, &bc1_src, &mut again_bc1, &t).unwrap();
        assert_eq!(again_bc1, first_bc1);
        assert_eq!(again_bc7, first_bc7);
    }

    #[test]
    fn bc4_blocks_with_and_without_references() {
        let t = Tables::parse(&tables()).unwrap();
        let mut b0 = vec![0, 0, zigzag(10), zigzag(-3)];
        b0.extend((0..8).map(|k| ((2 * k) & 7) | ((2 * k + 1) & 7) << 3));
        let mut b1 = vec![0, 1, zigzag(1), zigzag(1)];
        b1.extend((0..8).map(|_| 1 | 1 << 3));
        let src = stream(&BC4_LANES, 1, &[b0, b1]);
        let mut dst = [0u8; 16];
        decode(4, &src, &mut dst, &t).unwrap();
        let block = |e0: u8, e1: u8, ix: &dyn Fn(usize) -> usize| {
            let bits = (0..16).fold(0u64, |a, p| a | BC4_CODE[ix(p)] << (16 + 3 * p));
            (u64::from(e0) | u64::from(e1) << 8 | bits).to_le_bytes()
        };
        assert_eq!(dst[..8], block(138, 125, &|p| p & 7));
        assert_eq!(dst[8..], block(139, 126, &|p| (p + 1) & 7));
    }

    #[test]
    fn lanes_take_bytes_in_schedule_order_and_long_fragments() {
        let t = Tables::parse(&tables()).unwrap();
        let records: Vec<Vec<u8>> = (0..400u32)
            .map(|i| {
                let mut r = vec![0, 0, (i * 7) as u8, (i * 13) as u8];
                r.extend((0..8).map(|k| ((i + k) * 5 % 64) as u8));
                r
            })
            .collect();
        let src = stream(&BC4_LANES, 1, &records);
        for vector in paths() {
            let mut got = vec![0u8; records.len() * 12];
            lanes(&t, &BC4_LANES, 1, &src, &mut got, vector).unwrap();
            assert_eq!(got, records.concat());
        }
    }

    #[test]
    fn bc7_mode6_block() {
        let t = Tables::parse(&tables()).unwrap();
        let mut s = vec![0u8; 32];
        s[4] = zigzag(0x55);
        s[5] = zigzag(-1);
        s[6] = zigzag(3);
        s[10] = zigzag(0x7f >> 1);
        let src = stream(&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, &[s]);
        let mut dst = [0u8; 16];
        decode(7, &src, &mut dst, &t).unwrap();
        let mut w = Bits::default();
        w.put(1 << 6, 7);
        for (v, n) in [
            (0x2a, 7),
            (0x7f, 7),
            (3, 7),
            (0, 7),
            (0, 7),
            (0, 7),
            (0x3f, 7),
            (0, 7),
        ] {
            w.put(v, n);
        }
        w.put(1, 1);
        w.put(1, 1);
        assert_eq!(dst, w.v.to_le_bytes());
    }

    #[test]
    fn dictionary_references_outside_the_dictionary_are_errors_not_panics() {
        let zero = 0u8;
        let history = [0u8; HISTORY];
        let dictionary: Vec<u8> = (0..DICTIONARY as u8).collect();
        assert_eq!(pick(0, 0, &history, &dictionary, &zero), Some(&zero));
        assert_eq!(pick(1, 1, &history, &dictionary, &zero), Some(&history[0]));
        assert_eq!(
            pick(0, DICTIONARY, &history, &dictionary, &zero),
            Some(&dictionary[DICTIONARY - 1])
        );
        assert_eq!(pick(0, DICTIONARY + 1, &history, &dictionary, &zero), None);
        let mut history = vec![Plain::default(); HISTORY];
        let mut make = plain(&[], &BC4, &mut history, |_| Plain::default(), bc4_pack);
        let mut block = [0u8; 8];
        assert_eq!(make(0, &[0, 1], &mut block).unwrap_err(), OUT_OF_RANGE);
    }

    #[test]
    fn malformed_input_is_an_error() {
        let t = Tables::parse(&tables()).unwrap();
        let records: Vec<Vec<u8>> = (0..64u8)
            .map(|i| vec![0, 0, i, i, 1, 2, 3, 4, 5, 6, 7, 8])
            .collect();
        let src = stream(&BC4_LANES, 1, &records);
        let mut dst = vec![0u8; 64 * 8];
        decode(4, &src, &mut dst, &t).unwrap();
        assert!(decode(4, &src[..src.len() / 2], &mut dst, &t).is_err());
        let headers = [[0x30; 8], [0xff; 8]].concat();
        assert!(decode(4, &headers, &mut dst[..8], &t).is_err());
        assert!(decode(4, &[], &mut dst, &t).is_err());
        assert!(decode(4, &src, &mut dst[..12], &t).is_err());
        assert!(decode(4, &src, &mut [], &t).is_err());
        assert!(decode(4, &src, &mut vec![0u8; 65 * 8], &t).is_err());
        assert!(decode(2, &src, &mut dst, &t).is_err());
        assert!(Tables::parse(&[0; 16]).is_err());
        let mut no_tiling = tables();
        no_tiling[0] = 1;
        assert!(Tables::parse(&no_tiling).is_err());
    }

    #[test]
    fn noise_never_panics() {
        let t = Tables::parse(&tables()).unwrap();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for round in 0..300 {
            let len = round * 7 % 900;
            let src: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for bc in [1, 3, 4, 5, 6, 7] {
                let mut dst = vec![0u8; 16 * (1 + round % 40)];
                let _ = decode(bc, &src, &mut dst, &t);
            }
        }
    }

    #[test]
    fn bucket_lookup_matches_a_scan_of_the_starts() {
        let mut narrow = tables();
        for m in 0..MODELS {
            let used = m / 16 + 2;
            let rest = (1u32 << 16) - (1..used).map(|b| 1u32 << (b - 1)).sum::<u32>();
            for b in 0..used {
                let f = if b == 0 { rest } else { 1 };
                narrow[(m * BUCKETS + b) * 2..][..2].copy_from_slice(&(f as u16).to_le_bytes());
            }
        }
        for t in [
            Tables::builtin().unwrap(),
            Tables::parse(&tables()).unwrap(),
            Tables::parse(&narrow).unwrap(),
        ] {
            for model in 0..MODELS as u8 {
                let start = &t.start[usize::from(model)];
                for slot in 0..1u32 << 16 {
                    let scan = start[1..].iter().filter(|&&s| s <= slot).count();
                    assert_eq!(
                        bucket_of(&t, model, slot),
                        scan,
                        "model {model} slot {slot}"
                    );
                }
            }
        }
    }

    fn reference_decode(t: &Tables, model: u8, x: u32) -> (u8, u32) {
        let slots = &t.slots[usize::from(model)];
        let freq = |b: usize| slots[b].freq + u32::from(b == 0);
        let start = &t.start[usize::from(model)];
        let slot = x & 0xffff;
        let b = start[1..BUCKETS].iter().filter(|&&s| s <= slot).count();
        let sym = match b {
            0 => 0,
            1 => 1,
            _ => (1u32 << (b - 1)) + (slot - start[b]) / freq(b),
        } as u8;
        let (f, c) = if sym == 0 {
            (freq(0) - 1, 1)
        } else {
            let k = (8 - sym.leading_zeros()) as usize;
            let f = freq(k);
            (
                f,
                ((u32::from(sym) - (1 << (k - 1))) * f + start[k]) & 0xffff,
            )
        };
        (
            sym,
            (x >> 16).wrapping_mul(f).wrapping_sub(c).wrapping_add(slot),
        )
    }

    #[test]
    fn payload_step_matches_the_reference_decode() {
        for t in [
            Tables::builtin().unwrap(),
            Tables::parse(&tables()).unwrap(),
        ] {
            for model in 0..MODELS as u8 {
                for high in [0x100u32, 0x1234, 0xffff] {
                    let x: Vec<u32> = (0..1u32 << 16).map(|slot| high << 16 | slot).collect();
                    let vector = (avx2::usable() && high == 0xffff)
                        .then(|| unsafe { avx2::rans_all(&t, model, &x) });
                    let vector512 = (avx512::usable() && high == 0xffff)
                        .then(|| unsafe { avx512::rans_all(&t, model, &x) });
                    for (k, &x) in x.iter().enumerate() {
                        let (sym, next) = reference_decode(&t, model, x);
                        let want = (u32::from(sym), next);
                        assert_eq!(rans(&t, model, x), want, "model {model} x {x:#x}");
                        if let Some(vector) = &vector {
                            assert_eq!(vector[k], want, "model {model} x {x:#x}, 16 at a time");
                        }
                        if let Some(vector512) = &vector512 {
                            assert_eq!(
                                vector512[k], want,
                                "model {model} x {x:#x}, 16 at a time with AVX-512"
                            );
                        }
                    }
                }
            }
        }
    }

    fn random_records(widths: &[u8], per: usize, blocks: usize, bc7: bool) -> Vec<Vec<u8>> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        (0..blocks)
            .map(|_| {
                let mut r: Vec<u8> = (0..widths.len() * per)
                    .map(|k| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let alphabet = 1u32 << (widths[k / per] + 1);
                        (seed as u32 % alphabet) as u8
                    })
                    .collect();
                if bc7 {
                    r[30] = 0;
                    r[31] = 0;
                }
                r
            })
            .collect()
    }

    #[test]
    fn every_layout_round_trips_through_the_lanes() {
        let t = Tables::parse(&tables()).unwrap();
        let layouts: [(&[u8], usize); 6] = [
            (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
            (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
            (&BC4_LANES, 1),
            (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
            (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
            (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
        ];
        for (widths, per) in layouts {
            for blocks in [1, 2, 17, 300, 1000] {
                let records = random_records(widths, per, blocks, false);
                let src = stream(widths, per, &records);
                for vector in paths() {
                    let mut got = vec![0u8; records.concat().len()];
                    lanes(&t, widths, per, &src, &mut got, vector).unwrap();
                    assert_eq!(
                        got,
                        records.concat(),
                        "{widths:?} x{per}, {blocks} blocks, path {vector:?}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "needs the format tables and reference chunks"]
    fn reference_chunks() {
        let tables = std::env::var_os("LEILA_BCPACK_TABLES").expect("LEILA_BCPACK_TABLES");
        let cases = std::env::var_os("LEILA_BCPACK_CASES").expect("LEILA_BCPACK_CASES");
        let t = Tables::parse(&std::fs::read(tables).unwrap()).unwrap();
        let mut n = 0;
        for entry in std::fs::read_dir(cases).unwrap() {
            let path = entry.unwrap().path();
            let Some(bc) = path
                .extension()
                .and_then(|e| e.to_str()?.strip_prefix("bc")?.parse().ok())
            else {
                continue;
            };
            let want = std::fs::read(path.with_extension("out")).unwrap();
            let mut got = vec![0u8; want.len()];
            decode(bc, &std::fs::read(&path).unwrap(), &mut got, &t).unwrap();
            assert!(got == want, "{}", path.display());
            n += 1;
        }
        assert!(n > 0);
    }

    #[test]
    fn bc7_dictionary_indices_line_up() {
        let (new, old) = (
            Tables::parse_with(BUILTIN, false).unwrap(),
            Tables::parse_with(BUILTIN, true).unwrap(),
        );
        for (k, ((_, ix), (_, was))) in new.bc7.iter().zip(&old.bc7).enumerate() {
            assert!(
                ix.bits[1] != 0 || ix.ix[1][1..] == [0; 15],
                "entry {k}: {:?}",
                ix.ix
            );
            if k > 0 {
                let widths = i16::from(ix.bits[0]) | i16::from(ix.bits[1]) << 8;
                assert_eq!(ix.ix[0][0], widths, "entry {k}");
            }
            assert_eq!(
                ix.ix.as_flattened()[1..],
                was.ix.as_flattened()[..31],
                "entry {k}"
            );
            assert_eq!(
                add_indices(&[0; 16], 4, &ix.ix[1], ix.bits[1]),
                [0; 16],
                "entry {k}: set 1 unused"
            );
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_bc7_matches_the_lane_decoder() {
        if !std::arch::is_x86_feature_detected!("bmi2") {
            return;
        }
        let t = Tables::builtin().unwrap();
        let records: Vec<Vec<u8>> = (0..4096u32)
            .map(|i| {
                let mut r = vec![0u8; 32];
                r[..4].copy_from_slice(&[(i % 7) as u8, (i / 7 % 13) as u8, (i % 3) as u8, 0]);
                r[30] = (i >> 4) as u8 & 31;
                r[31] = (i as u8) & 15;
                for (k, b) in r.iter_mut().enumerate().take(30).skip(4) {
                    *b = (i.wrapping_mul(0x9e37_79b9) >> (k % 24)) as u8;
                }
                r
            })
            .collect();
        let mut history = vec![(Bc7Ep::default(), Bc7Ix::default()); HISTORY];
        let mut slow = bc7(&t, &mut history);
        let (controls, dictionary) = packed_bc7_tables(&t);
        let mut fast_history = Box::new([bc7_fast::History::default(); HISTORY]);
        let mut fast = |i: usize, record: &[u8], block: &mut [u8]| -> Result<(), Error> {
            unsafe {
                bc7_fast::decode_block(
                    i,
                    record.try_into().unwrap(),
                    block,
                    controls,
                    dictionary,
                    &mut *fast_history,
                )
            }
        };
        let (mut a, mut b) = ([0u8; 16], [0u8; 16]);
        for (i, record) in records.iter().enumerate() {
            let slow_result = slow(i, record, &mut a);
            let fast_result = fast(i, record, &mut b);
            match (slow_result, fast_result) {
                (Ok(()), Ok(())) => assert_eq!(a, b, "block {i}"),
                (Err(slow_error), Err(fast_error)) => assert_eq!(
                    slow_error.to_string(),
                    fast_error.to_string(),
                    "block {i}: both refused"
                ),
                (slow_result, fast_result) => {
                    panic!("block {i}: slow {slow_result:?}, fast {fast_result:?}")
                }
            }
        }
    }

    #[test]
    fn decode_matches_the_first_decoder() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut cases: Vec<(u8, Vec<u8>, usize)> = Vec::new();
        for round in 0..120usize {
            let src: Vec<u8> = (0..64 + round * 37 % 4000)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for bc in [1, 3, 4, 5, 6, 7] {
                cases.push((bc, src.clone(), 1 + round % 97));
            }
        }
        for bc in [1u8, 3, 4, 5, 6, 7] {
            let (widths, per) = layout(bc);
            for blocks in [1, 2, 17, 64, 65, 300] {
                let records = random_records(widths, per, blocks, bc == 7);
                cases.push((bc, stream(widths, per, &records), blocks));
            }
        }
        let (mut same, mut refused) = (0, 0);
        for bytes in [tables(), BUILTIN.to_vec()] {
            let t = Tables::parse(&bytes).unwrap();
            let r = reference::Tables::parse(&bytes).unwrap();
            for (bc, src, blocks) in &cases {
                let size = blocks * if matches!(bc, 1 | 4) { 8 } else { 16 };
                let mut want = vec![0u8; size];
                let want_result = reference::decode(*bc, src, &mut want, &r);
                for path in paths() {
                    let mut got = vec![0u8; size];
                    match (&want_result, decode_with(*bc, src, &mut got, &t, path)) {
                        (Ok(()), Ok(())) => {
                            assert!(got == want, "BC{bc}, {blocks} blocks, path {path:?}");
                            same += 1;
                        }
                        (Err(_), Err(_)) => refused += 1,
                        (w, g) => panic!(
                            "BC{bc}, {blocks} blocks, path {path:?}: first {w:?}, now {g:?}"
                        ),
                    }
                }
            }
        }
        assert!(same > 100 && refused > 0, "{same} same, {refused} refused");
    }

    #[test]
    fn avx2_and_scalar_produce_identical_output() {
        if !avx2::usable() {
            return;
        }
        let t = Tables::parse(&tables()).unwrap();
        let formats: &[(&str, &[u8], usize, bool)] = &[
            ("BC1", &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, false),
            ("BC3", &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, false),
            ("BC4", &BC4_LANES, 1, false),
            ("BC5", &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, false),
            ("BC7", &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, true),
        ];
        for &(name, widths, per, bc7) in formats {
            for count in [1usize, 4, 16, 64, 200] {
                let records = random_records(widths, per, count, bc7);
                let src = stream(widths, per, &records);
                let flat = records.concat();
                let mut scalar_out = vec![0u8; flat.len()];
                let mut avx2_out = vec![0u8; flat.len()];
                lanes(&t, widths, per, &src, &mut scalar_out, LanePath::Scalar).unwrap();
                lanes(&t, widths, per, &src, &mut avx2_out, LanePath::Avx2).unwrap();
                assert_eq!(
                    scalar_out, avx2_out,
                    "AVX2 and scalar differ for {name} with {count} blocks"
                );
            }
        }
    }

    #[test]
    fn avx512_matches_scalar_and_avx2() {
        if !avx512::usable() {
            return;
        }
        let t = Tables::parse(&tables()).unwrap();
        let formats: &[(&str, &[u8], usize, bool)] = &[
            ("BC1", &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, false),
            ("BC3", &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, false),
            ("BC4", &BC4_LANES, 1, false),
            ("BC5", &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, false),
            ("BC7", &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, true),
        ];
        for &(name, widths, per, bc7) in formats {
            for count in [1usize, 4, 16, 64, 200] {
                let records = random_records(widths, per, count, bc7);
                let src = stream(widths, per, &records);
                let flat = records.concat();
                let mut scalar_out = vec![0u8; flat.len()];
                let mut avx512_out = vec![0u8; flat.len()];
                lanes(&t, widths, per, &src, &mut scalar_out, LanePath::Scalar).unwrap();
                lanes(&t, widths, per, &src, &mut avx512_out, LanePath::Avx512).unwrap();
                assert_eq!(
                    scalar_out, avx512_out,
                    "AVX-512 and scalar differ for {name} with {count} blocks"
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn avx2_vs_scalar_timing() {
        if !avx2::usable() {
            eprintln!("AVX2 not available — skipping timing test");
            return;
        }
        let t = Tables::parse(&tables()).unwrap();
        let count = 10_000usize;
        let rounds = 20usize;
        let formats: &[(&str, u8, usize, &[u8], usize, bool)] = &[
            ("BC1", 1, 8, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, false),
            ("BC3", 3, 16, &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, false),
            ("BC4", 4, 8, &BC4_LANES, 1, false),
            ("BC5", 5, 16, &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, false),
            ("BC7", 7, 16, &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, true),
        ];
        eprintln!("BCPack end-to-end decode: {count} blocks x{rounds} rounds (best-of):");
        for &(name, bc, block, widths, per, bc7) in formats {
            let records = random_records(widths, per, count, bc7);
            let src = stream(widths, per, &records);
            let mut dst = vec![0u8; count * block];

            for _ in 0..3 {
                decode_with(bc, &src, &mut dst, &t, LanePath::Scalar).unwrap();
                decode_with(bc, &src, &mut dst, &t, LanePath::Avx2).unwrap();
            }

            let mut best_scalar = u128::MAX;
            for _ in 0..rounds {
                let start = std::time::Instant::now();
                decode_with(bc, &src, &mut dst, &t, LanePath::Scalar).unwrap();
                best_scalar = best_scalar.min(start.elapsed().as_micros());
            }

            let mut best_avx2 = u128::MAX;
            for _ in 0..rounds {
                let start = std::time::Instant::now();
                decode_with(bc, &src, &mut dst, &t, LanePath::Avx2).unwrap();
                best_avx2 = best_avx2.min(start.elapsed().as_micros());
            }

            let speedup = if best_avx2 > 0 { best_scalar as f64 / best_avx2 as f64 } else { f64::INFINITY };
            eprintln!(
                "  {name}: scalar {best_scalar} µs, AVX2 {best_avx2} µs, speedup {speedup:.2}x"
            );
            if avx512::usable() {
                let mut best_avx512 = u128::MAX;
                for _ in 0..rounds {
                    let start = std::time::Instant::now();
                    decode_with(bc, &src, &mut dst, &t, LanePath::Avx512).unwrap();
                    best_avx512 = best_avx512.min(start.elapsed().as_micros());
                }
                let ratio = |base: u128| {
                    if best_avx512 > 0 { base as f64 / best_avx512 as f64 } else { f64::INFINITY }
                };
                eprintln!(
                    "        AVX-512 {best_avx512} µs, vs scalar {:.2}x, vs AVX2 {:.2}x",
                    ratio(best_scalar),
                    ratio(best_avx2)
                );
            }
        }
    }

    #[test]
    fn truncated_table_at_every_length() {
        let full = tables();
        for len in 0..full.len() {
            let result = Tables::parse(&full[..len]);
            assert!(
                result.is_err(),
                "Tables::parse should fail at length {len}, got Ok"
            );
        }
    }

    #[test]
    fn reader_truncated_read_sets_flag_and_returns_zeroes() {
        let data = [0xAA, 0xBB];
        let mut r = super::Reader::new(&data);
        assert!(!r.truncated());
        let got = r.bytes::<2>();
        assert_eq!(got, [0xAA, 0xBB]);
        assert!(!r.truncated());
        let got = r.bytes::<1>();
        assert_eq!(got, [0]);
        assert!(r.truncated(), "truncated flag must be set after short read");
        let got = r.bytes::<4>();
        assert_eq!(got, [0; 4]);
        assert!(r.truncated());
    }

    #[test]
    fn issue_1855_streams() {
        fn unhex(s: &str) -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }
        const BC1: &str = "101010101010101003030303030303030101204020204020010104100404100400000000000000000202051105051105101010100303030301010101010101010000000002020202";
        const BC4: &str = "101010101010101003030303030303030101010140404040010101011010101000000000000000000202020211111111101010100303030340404040101010100000000011111111";
        let tables = Tables::builtin().unwrap();
        for (bc, packed, expected) in [(1u8, BC1, "00000000aaaaaaaa"), (4u8, BC4, "8080499224499224")] {
            let want = unhex(expected);
            let mut out = [0xCCu8; 8];
            decode_with(bc, &unhex(packed), &mut out, &tables, LanePath::Scalar)
                .expect("scalar");
            assert_eq!(out[..], want[..], "BC{bc} scalar");
            let mut out = [0xCCu8; 8];
            decode(bc, &unhex(packed), &mut out, &tables).expect("dispatch");
            assert_eq!(out[..], want[..], "BC{bc} dispatch");
        }
    }

    struct GdkCase {
        bc: u8,
        name: &'static str,
        size: usize,
        hash: u64,
        packed: &'static str,
    }

    #[test]
    fn gdk_reference_cases() {
        fn unhex(s: &str) -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }
        fn fnv(bytes: &[u8]) -> u64 {
            bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
            })
        }
        const CASES: &[GdkCase] = &[
            GdkCase {
                bc: 3,
                name: "bc3-ep1-ix92",
                size: 16,
                hash: 0x6959c6af874abaa5,
                packed: concat!(
                    "101010101010101004040404040404040101011010101004000002080808080170e0000000000000",
                    "c0200309090909020000021111111105101010100404040410040101080102020000000009020303",
                    "11050202",
                ),
            },
            GdkCase {
                bc: 3,
                name: "bc3-gdk-roundtrip-4",
                size: 4112,
                hash: 0x6de54e5a044a2261,
                packed: concat!(
                    "dbdbdedddddddddc0303030303030303010101010101010104044810101010080c0ceb8d8d8d8d26",
                    "2626a2e2e2e2e2aedddcdede0303030301010101100848488d26ebebe2aea2a2",
                ),
            },
            GdkCase {
                bc: 3,
                name: "bc3-request",
                size: 1024,
                hash: 0x5de0ab2efdefac25,
                packed: concat!(
                    "1f1f1f1f1f1f1f1f03830303030303030101010101010101083fa622222222101dff2e0a0a0a0a7c",
                    "20f180c0c0c0c060131f1f1f1fe203030303010101012210a6a60a7c2e2ec060808013d213c213b2",
                    "13a2139213821372136213521342133213221312130212f212e212d212c212b212a2129212821272",
                    "126212521242123212221212120211f211e211d211c211b211a21192118211721162115211421132",
                    "11221112110210f210e210d210c210b210a210921082107210621052104210321022101210021001",
                ),
            },
            GdkCase {
                bc: 5,
                name: "bc5-ep1-ix92",
                size: 16,
                hash: 0x6d9df9ccaf4ea152,
                packed: concat!(
                    "101010101010101004040404040404040101010110101010000002020808080870e0000000000000",
                    "c0200303090909090000020211111111101010100404040410101010080808080000000009090909",
                    "11111111",
                ),
            },
            GdkCase {
                bc: 5,
                name: "bc5-gdk-roundtrip-1",
                size: 1024,
                hash: 0x8dd45b4f75066d25,
                packed: concat!(
                    "90dbdededddddddd03030303030303030401010101010101000110100404040480007c7c06060606",
                    "00826060a0a0a0a0ddddddddd003030303120101010180040404042d0606060601a0a0a0a0cfa1a1",
                    "a1a1a1a1a1a1a1a1a1a01ff31e",
                ),
            },
            GdkCase {
                bc: 5,
                name: "bc5-request",
                size: 1024,
                hash: 0x2d402e6ba5d6aea5,
                packed: concat!(
                    "1f1f1f1f1f1f1f1f03830303030303030101010101010101083fa6a6222222221dff2e2e0a0a0a0a",
                    "20f18080c0c0c0c0131f1f1f1fe20303030301010101222222220a0a0a0ac0c0c0c013d213c213b2",
                    "13a2139213821372136213521342133213221312130212f212e212d212c212b212a2129212821272",
                    "126212521242123212221212120211f211e211d211c211b211a21192118211721162115211421132",
                    "11221112110210f210e210d210c210b210a210921082107210621052104210321022101210021001",
                ),
            },
            GdkCase {
                bc: 6,
                name: "bc6-ep1-ix92",
                size: 16,
                hash: 0x0ea79b2452348c89,
                packed: concat!(
                    "101010101010101004040404040404040101010101040404000002020201010170e0000000000000",
                    "c0200303030202020000020202050505101010101010101004040404040404041010100101010104",
                    "0808080202020201000000000000000009090903030303021111110202020205",
                ),
            },
            GdkCase {
                bc: 6,
                name: "bc6-gdk-roundtrip-0",
                size: 512,
                hash: 0x5f48fa889a752ea5,
                packed: concat!(
                    "1c11dedededcdcdc060303030303030344fe010101010101232e080808010101ffdb1d1d1d000000",
                    "f835404040444444ffdddddddede9fdeec030303030305030101010101010111020202080810082a",
                    "0101011d1dff1d165050504040ea40bb39187fb297276fd00a402c84237eaa2098847e5e8afad82f",
                    "7e0c355329f27a82e4d89df1ba68702b5da49f5025d596e92060acc67e6c6f231a",
                ),
            },
            GdkCase {
                bc: 6,
                name: "bc6-request",
                size: 1024,
                hash: 0x1f1924f92f74a325,
                packed: concat!(
                    "1f1f1f1f1f1f1f1f03830303030303030101010101010101083fa6a6a61010101dff2e2e2e7c7c7c",
                    "20f1808080606060131f1f1f1f1f1f1fe203030303030303010101010101011f222222a6a6a6a603",
                    "0a0a0a2e2e2e2e01c0c0c080808080107c6013d213c213b213a21392138213721362135213421332",
                    "13221312130212f212e212d212c212b212a2129212821272126212521242123212221212120211f2",
                    "11e211d211c211b211a2119211821172116211521142113211221112110210f210e210d210c210b2",
                    "10a210921082107210621052104210321022101210021001",
                ),
            },
            GdkCase {
                bc: 6,
                name: "bc6-mode1-partition1",
                size: 16,
                hash: 0xdb8765aac1b58ce8,
                packed: concat!(
                    "101010101010101004040404040404040101010101040404000002020201010102e0000000000000",
                    "01200303030202020200020202050505101010101010101004040404040404041010100101010104",
                    "0808080202020200000000000000000409090903030303091111110202020200",
                ),
            },
            GdkCase {
                bc: 6,
                name: "bc6-mode11-partition0",
                size: 16,
                hash: 0x7f13062333c576ce,
                packed: concat!(
                    "1010101010101010040404040404040401010101010404040000020202010101c050000000000000",
                    "50100303030202020000020202050505101010101010101004040404040404041010100101010104",
                    "0808080202020200000000000000005409090903030303001111110202020205",
                ),
            },
            GdkCase {
                bc: 7,
                name: "bc7-ep1-ix92",
                size: 16,
                hash: 0x294124880dfc9244,
                packed: concat!(
                    "101010101010101004040404040404040101010101010140000002020202024070e0000000000000",
                    "c0200303030303410000020202020241101010101010101004040404040404044004100101010104",
                    "4001080202020201000000000000000041020903030303024105110202020205",
                ),
            },
            GdkCase {
                bc: 7,
                name: "bc7-gdk-roundtrip-0",
                size: 512,
                hash: 0xf645543ef6cbd325,
                packed: concat!(
                    "1c10dededededede060303030303030301100101010101010c00080808080804ffc01d1d1d1d1d06",
                    "f900404040404080fcdedcdddededede50d00303030303030a010101010101038004010208080801",
                    "590600011d1d1d08848044504040401d23405023010077a7a7277ea7a7a7a77ea7a7a7a77ea7a7a7",
                    "a77aa7a7a7a7baa7a7a7a79fa7a7a7a720a7a7a7a7a0a000",
                ),
            },
            GdkCase {
                bc: 7,
                name: "bc7-request",
                size: 1024,
                hash: 0x774fba5eb1b54b25,
                packed: concat!(
                    "1e1e1e1e1e1e1e1e03830a0a0a0a0a040101101010101070083f67676767671e1dff222222222248",
                    "20f10e0e0e0e0ea2130202020202051ee2041e1e1e1e1e1e7003030a0a0a0a1e1e01021010101003",
                    "4810256767676701a27c0322222222100560840e0e0e0e7c020202026013d213c213b213a2e3e3e3",
                    "e3e3e3e313e3e3921382137213621352134213321322134d4d4d4d4d4d4d4d124d130212f212e212",
                    "d212c212b212a2129229292929292929122929821272126212521242123212221212121f1f1f1f1f",
                    "1f1f1f021f11f211e211d211c211b211a211921182a4a4a4a4a4a4a411a4a4721162115211421132",
                    "112211121102109d9d9d9d9d9d9d9df29d10e210d210c210b210a210921082107210621052104210",
                    "321022101210021001",
                ),
            },
            GdkCase {
                bc: 7,
                name: "bc7-control100",
                size: 16,
                hash: 0x4d52b523c970c4f6,
                packed: concat!(
                    "1010101010101010040404040404040401010101010101400000020202020240e070000000000000",
                    "40900303030303410000020202020241101010101010101004040404040404044004100101010104",
                    "4001080202020200000000000000002041020903030303184105110202020200",
                ),
            },
        ];
        let tables = Tables::builtin().unwrap();
        let rt = reference::Tables::builtin().unwrap();
        for case in CASES {
            let packed = unhex(case.packed);
            let mut rout = vec![0; case.size];
            reference::decode(case.bc, &packed, &mut rout, &rt).expect(case.name);
            assert_eq!(fnv(&rout), case.hash, "{} (reference)", case.name);
            let mut out = vec![0; case.size];
            decode_with(case.bc, &packed, &mut out, &tables, LanePath::Scalar)
                .expect(case.name);
            assert_eq!(fnv(&out), case.hash, "{} (scalar)", case.name);
            let mut out = vec![0; case.size];
            decode(case.bc, &packed, &mut out, &tables).expect(case.name);
            assert_eq!(fnv(&out), case.hash, "{} (dispatch)", case.name);
        }
    }

    #[test]
    fn truncated_table_at_header_boundary() {
        let full = tables();
        let model_end = super::MODELS * super::BUCKETS * 2;
        for len in [model_end.saturating_sub(2), model_end, model_end + 1] {
            if len < full.len() {
                let result = Tables::parse(&full[..len]);
                assert!(
                    result.is_err(),
                    "Tables::parse should fail at model/rank boundary length {len}"
                );
            }
        }
    }
}
