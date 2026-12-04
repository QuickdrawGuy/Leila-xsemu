use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU8;

use super::*;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_FETCH_CHECK").is_some_and(|v| v == "1"))
}

pub(super) type Piece = (u64, u32);

pub(super) static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[derive(Default)]
pub(super) struct Suspects(HashSet<Piece>);

impl Suspects {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn wanted(&self, piece: Piece, flagged: bool) -> bool {
        flagged || (!self.0.is_empty() && self.0.contains(&piece))
    }

    pub(super) fn fetched(&mut self, piece: Piece, same: bool) {
        STATS[0].fetch_add(1, Ordering::Relaxed);
        if same {
            if self.0.remove(&piece) {
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.0.insert(piece);
            STATS[1].fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) type Landed = (std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64);

pub(super) struct Check {
    pub(super) copies: Vec<Landed>,
    pub(super) total: u64,
    of: Vec<(Piece, Option<u32>)>,
    within: Vec<usize>,
    found: Vec<AtomicU8>,
}

impl Check {
    pub(super) fn new<'a>(plans: impl Iterator<Item = &'a CardPlan>, differs: &[u32], landed: &mut [Landed]) -> Check {
        let mut index: HashMap<Piece, usize> = HashMap::new();
        let (mut copies, mut of, mut within, mut total) = (Vec::new(), Vec::new(), Vec::new(), 0u64);
        for (shadow, lo, _, at) in landed {
            let number = shadow.card_piece_of(*lo);
            let piece = (shadow.id(), number);
            let i = *index.entry(piece).or_insert_with(|| {
                let (from, to) = shadow.card_hashed(number);
                copies.push((shadow.clone(), from, to, total));
                of.push((piece, None));
                total += (to - from) as u64;
                copies.len() - 1
            });
            *at = copies[i].3 + (*lo - copies[i].1) as u64;
            within.push(i);
        }
        for r in plans.flat_map(|plan| &plan.ranges).filter(|r| r.compared && !r.picked) {
            for p in 0..r.span.pieces {
                if let Some(&i) = index.get(&(r.shadow.id(), r.span.first + p))
                    && let Some(&d) = differs.get((r.at + p) as usize)
                {
                    of[i].1 = Some(folded(d));
                }
            }
        }
        let found = of.iter().map(|_| AtomicU8::new(0)).collect();
        Check { copies, total, of, within, found }
    }

    pub(super) unsafe fn look(&self, i: usize, data: usize) {
        let i = self.within[i];
        if self.found[i].load(Ordering::Relaxed) != 0 {
            return;
        }
        let Some(hash) = self.of[i].1 else {
            return;
        };
        let (_, from, to, at) = &self.copies[i];
        let bytes = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, to - from) };
        self.found[i].store(if self::hash(bytes) == hash { 1 } else { 2 }, Ordering::Relaxed);
    }

    pub(super) fn done(&self, suspects: &mut Suspects) {
        for ((piece, _), found) in self.of.iter().zip(&self.found) {
            match found.load(Ordering::Relaxed) {
                0 => {}
                found => suspects.fetched(*piece, found == 1),
            }
        }
    }
}

pub(super) fn flagged(result: u32) -> bool {
    result & 1 != 0
}

pub(super) fn folded(result: u32) -> u32 {
    result >> 1
}

pub(super) fn hash(bytes: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        return unsafe { hash_avx2(bytes) };
    }
    hash_plain(bytes)
}

const MUL: [u32; 4] = [0x0100_0193, 0x9E37_79B1, 0x85EB_CA77, 0xC2B2_AE3D];
const SEED: [u32; 4] = [0x9E37_79B9, 0x85EB_CA6B, 0xC2B2_AE35, 0x27D4_EB2F];

fn step(h: &mut [u32; 4], with: [u32; 4]) {
    let x: [u32; 4] = std::array::from_fn(|i| (h[i] ^ with[i]).wrapping_mul(MUL[i]));
    *h = std::array::from_fn(|i| x[(i + 1) % 4] ^ (x[i] >> 15));
}

fn finish(parts: &[[u32; 4]; 64]) -> u32 {
    let mut h = parts[0];
    for part in &parts[1..] {
        step(&mut h, *part);
    }
    let f = h[0] ^ h[1].wrapping_mul(3) ^ h[2].wrapping_mul(5) ^ h[3].wrapping_mul(7);
    f & 0x7FFF_FFFF
}

fn seeds() -> [[u32; 4]; 64] {
    std::array::from_fn(|thread| SEED.map(|s| s.wrapping_add(thread as u32)))
}

fn tail(parts: &mut [[u32; 4]; 64], bytes: &[u8]) {
    for (thread, chunk) in bytes.chunks_exact(16).enumerate() {
        let with = std::array::from_fn(|i| u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]));
        step(&mut parts[thread], with);
    }
}

fn hash_plain(bytes: &[u8]) -> u32 {
    let mut parts = seeds();
    for row in bytes.chunks(1024) {
        tail(&mut parts, row);
    }
    finish(&parts)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn hash_avx2(bytes: &[u8]) -> u32 {
    use std::arch::x86_64::*;
    let mut parts = seeds();
    let rows = bytes.chunks_exact(1024);
    let rest = rows.remainder();
    let mul = _mm256_setr_epi32(
        MUL[0] as i32, MUL[1] as i32, MUL[2] as i32, MUL[3] as i32, MUL[0] as i32, MUL[1] as i32, MUL[2] as i32, MUL[3] as i32,
    );
    let state = parts.as_mut_ptr().cast::<__m256i>();
    for row in rows {
        let from = row.as_ptr().cast::<__m256i>();
        for k in 0..32 {
            unsafe {
                let h = _mm256_xor_si256(_mm256_loadu_si256(state.add(k)), _mm256_loadu_si256(from.add(k)));
                let x = _mm256_mullo_epi32(h, mul);
                let turned = _mm256_shuffle_epi32::<0b00_11_10_01>(x);
                _mm256_storeu_si256(state.add(k), _mm256_xor_si256(turned, _mm256_srli_epi32::<15>(x)));
            }
        }
    }
    tail(&mut parts, rest);
    finish(&parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wide_hash_is_the_plain_one() {
        let bytes: Vec<u8> = (0..65_536u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for n in [0usize, 16, 32, 1008, 1024, 1040, 5000 & !15, 65_536] {
            assert_eq!(hash(&bytes[..n]), hash_plain(&bytes[..n]), "{n} bytes");
        }
        let mut other = bytes.clone();
        other[40_000] ^= 1;
        assert_ne!(hash(&bytes), hash(&other));
    }

    fn landed(flights: &[&[u32]], seen: &[(usize, usize)], check: bool) -> (u32, u32) {
        let piece: Piece = (1, 0);
        let mut suspects = Suspects::default();
        let (mut held, mut ended, mut fetches) = (0, 0, 0);
        for (f, steps) in flights.iter().enumerate() {
            let before = ended;
            ended = *steps.last().expect("a step");
            let flagged = ended != before;
            if if check { !suspects.wanted(piece, flagged) } else { !flagged } {
                continue;
            }
            fetches += 1;
            let (at, step) = seen[f];
            assert!(at >= f);
            held = flights[at][step];
            suspects.fetched(piece, held == ended);
        }
        (held, fetches)
    }

    #[test]
    fn a_piece_caught_in_between_is_fetched_again() {
        let count: &[u32] = &[0, 3, 5];
        assert_eq!(landed(&[count, count], &[(1, 0), (1, 2)], false), (0, 1), "the CPU's side keeps what was in between");
        assert_eq!(landed(&[count, count], &[(1, 0), (1, 2)], true), (5, 2));
        let four = [count; 4];
        assert_eq!(landed(&four, &[(1, 0), (2, 1), (3, 0), (3, 2)], true), (5, 4));
        assert_eq!(landed(&four, &[(0, 2), (1, 2), (2, 2), (3, 2)], true), (5, 1));
        assert_eq!(landed(&four, &[(0, 2), (1, 2), (2, 2), (3, 2)], false), (5, 1));
    }

    #[test]
    #[ignore]
    fn hash_costs() {
        let (bytes, held) = (vec![0x5Au8; 96 << 20], vec![0x5Au8; 96 << 20]);
        let pieces = || bytes.chunks(64 << 10).zip(held.chunks(64 << 10));
        let compare = |a: &[u8], b: &[u8]| a.chunks(4096).zip(b.chunks(4096)).filter(|(a, b)| a != b).count() as u32;
        for _ in 0..5 {
            let mut all = 0u32;
            let mut time = |f: &dyn Fn(&[u8], &[u8]) -> u32| {
                let t = std::time::Instant::now();
                for (a, b) in pieces() {
                    all ^= f(a, b);
                }
                t.elapsed().as_secs_f64() * 1e3
            };
            let (hashed, compared, both) = (
                time(&|a, _| hash(a)),
                time(&compare),
                time(&|a, b| hash(a) ^ compare(a, b)),
            );
            println!("96 MB: hashed {hashed:.2} ms, compared {compared:.2} ms, both {both:.2} ms ({all:#x})");
        }
    }
}
