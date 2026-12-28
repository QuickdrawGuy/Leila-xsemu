use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{Request, store, text};

const EVERY: Duration = Duration::from_secs(60);
const MOST: usize = 1 << 18;
const NAMED: usize = 8;

type Key = (u64, u64, u32);

struct Block {
    last: Instant,
    times: u32,
    gaps: f64,
    again: u32,
    decoded: u32,
    name: String,
}

#[derive(Default)]
struct Reads {
    blocks: HashMap<Key, Block>,
    since: Option<Instant>,
    requests: u64,
    decoded: u64,
    soon: u64,
    late: u64,
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DSTORAGE_AGAIN"))
}

pub(super) fn served(request: &Request) {
    if !on() {
        return;
    }
    let Some(file) = request.file_source() else { return };
    let file = unsafe { &*file };
    let generation = file.state.generation;
    static READS: Mutex<Option<Reads>> = Mutex::new(None);
    let line = {
        let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
        let reads = reads.get_or_insert_with(Reads::default);
        let now = Instant::now();
        reads.note((generation, request.offset, request.source_size), request.destination_size, now, || {
            let file = file.state.id.as_ref().map_or("", store::FileId::leaf);
            format!("{}{file}, to {:p}", text(request.name), request.destination)
        });
        reads.line(now)
    };
    if let Some(line) = line {
        tracing::info!("{line}");
    }
}

impl Reads {
    fn note(&mut self, key: Key, decoded: u32, now: Instant, name: impl FnOnce() -> String) {
        self.since.get_or_insert(now);
        self.requests += 1;
        self.decoded += u64::from(decoded);
        if let Some(block) = self.blocks.get_mut(&key) {
            let gap = now.saturating_duration_since(block.last);
            *(if gap <= EVERY { &mut self.soon } else { &mut self.late }) += u64::from(decoded);
            block.gaps += gap.as_secs_f64();
            block.again += 1;
            block.times += 1;
            block.last = now;
            block.decoded = decoded;
            return;
        }
        if self.blocks.len() >= MOST {
            self.blocks.clear();
        }
        self.blocks.insert(key, Block { last: now, times: 1, gaps: 0.0, again: 0, decoded, name: name() });
    }

    fn line(&mut self, now: Instant) -> Option<String> {
        let took = now.saturating_duration_since(self.since?);
        if took < EVERY {
            return None;
        }
        let bytes = |b: &Block| u64::from(b.times) * u64::from(b.decoded);
        let mut read: Vec<(&Key, &Block)> = self.blocks.iter().filter(|(_, b)| b.times > 0).collect();
        read.sort_unstable_by_key(|(key, b)| (std::cmp::Reverse(bytes(b)), **key));
        let different: u64 = read.iter().map(|(_, b)| u64::from(b.decoded)).sum();
        let most: Vec<String> = read
            .iter()
            .filter(|(_, b)| b.again > 0)
            .take(NAMED)
            .map(|(key, b)| {
                format!("{:?} file {} at {:#x}: {} times {:.2} MB, {:.1} s apart", b.name, key.0, key.1, b.times, f64::from(b.decoded) / 1e6, b.gaps / f64::from(b.again))
            })
            .collect();
        let line = format!(
            "dstorage, read again (LEILA_DSTORAGE_AGAIN), in {:.0} s: {} requests of {:.1} MB decoded, {:.1} MB of it different; \
             {:.1} MB of blocks read before within {} s, {:.1} MB longer ago, {:.1} MB for the first time; most: {}",
            took.as_secs_f64(),
            self.requests,
            self.decoded as f64 / 1e6,
            different as f64 / 1e6,
            self.soon as f64 / 1e6,
            EVERY.as_secs(),
            self.late as f64 / 1e6,
            (self.decoded - self.soon - self.late) as f64 / 1e6,
            if most.is_empty() { "none twice".to_owned() } else { most.join("; ") }
        );
        for block in self.blocks.values_mut() {
            (block.times, block.again, block.gaps) = (0, 0, 0.0);
        }
        (self.requests, self.decoded, self.soon, self.late) = (0, 0, 0, 0);
        self.since = Some(now);
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u32 = 1_000_000;

    #[test]
    fn a_circle_of_two_blocks_is_told_from_blocks_read_once() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut reads = Reads::default();
        for turn in 0..6 {
            reads.note((1, 0x1000, 9), 2 * MB, at(turn * 10), || "car".into());
            reads.note((1, 0x2000, 9), MB, at(turn * 10), || "tree".into());
        }
        reads.note((1, 0x3000, 9), 4 * MB, at(51), || "once".into());
        assert_eq!(reads.line(at(59)), None);
        let line = reads.line(at(60)).unwrap();
        assert!(line.contains("13 requests of 22.0 MB decoded, 7.0 MB of it different"), "{line}");
        assert!(line.contains("15.0 MB of blocks read before within 60 s, 0.0 MB longer ago, 7.0 MB for the first time"), "{line}");
        assert!(line.contains(r#""car" file 1 at 0x1000: 6 times 2.00 MB, 10.0 s apart; "tree""#), "{line}");
        assert!(!line.contains("once"), "{line}");
    }

    #[test]
    fn a_new_minute_starts_from_nothing_but_knows_the_blocks() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut reads = Reads::default();
        reads.note((1, 0, 9), MB, at(0), || "a".into());
        assert!(reads.line(at(60)).unwrap().ends_with("most: none twice"));
        reads.note((1, 0, 9), MB, at(70), || unreachable!("a known block keeps its name"));
        reads.note((2, 0, 9), MB, at(71), || "a".into());
        reads.note((1, 0, 8), MB, at(72), || "a".into());
        let line = reads.line(at(121)).unwrap();
        assert!(line.contains("3 requests of 3.0 MB decoded, 3.0 MB of it different"), "{line}");
        assert!(line.contains("0.0 MB of blocks read before within 60 s, 1.0 MB longer ago, 2.0 MB for the first time"), "{line}");
        assert!(line.contains("1 times 1.00 MB, 70.0 s apart"), "{line}");
    }

    #[test]
    fn unset_counts_nothing() {
        assert!(!on());
    }
}
