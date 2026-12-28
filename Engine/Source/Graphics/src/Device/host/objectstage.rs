use super::{CopyClass, CopyRef, Host, ID3D12Resource, Ordering, Pool};
use crate::texevents::ObjectUpload;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Mutex, OnceLock};

const ALIGN: u64 = 512;
const STEP: u64 = 2 << 20;
const LEAST: u64 = 64 << 10;
const MOST: u64 = 32 << 20;
const KEEP: u64 = 512;

static WENT: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicBool = AtomicBool::new(false);
static ALIVE: AtomicUsize = AtomicUsize::new(0);
static STAGES: Mutex<Stages<ID3D12Resource>> = Mutex::new(Stages { kept: Vec::new() });

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_OBJECT_STAGING");
        tracing::info!(on, "texture events: uploads into texture objects cross on the copy queue (LEILA_OBJECT_STAGING)");
        on
    });
    configured != crate::flip::on(crate::flip::OBJECT_STAGING)
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    (arm & crate::flip::OBJECT_STAGING != 0 && !WENT.load(Ordering::Relaxed))
        .then_some("no upload into a texture object crossed on the copy queue (LEILA_UPLOAD_OVERLAP=1 is needed)")
}

struct Stage<T> {
    buffer: T,
    size: u64,
    until: u64,
}

struct Stages<T> {
    kept: Vec<Stage<T>>,
}

impl<T: Clone> Stages<T> {
    fn take(&mut self, need: u64, number: u64, finished: u64, make: impl FnOnce(u64) -> Option<T>) -> Option<T> {
        let free = self.kept.iter_mut().filter(|s| s.size >= need && s.until <= finished).min_by_key(|s| s.size);
        if let Some(stage) = free {
            stage.until = number;
            return Some(stage.buffer.clone());
        }
        let size = need.checked_next_multiple_of(STEP).filter(|&size| size <= MOST)?;
        while self.kept.iter().map(|s| s.size).sum::<u64>() + size > MOST {
            let at = self.kept.iter().position(|s| s.until <= finished)?;
            self.kept.swap_remove(at);
        }
        let buffer = make(size)?;
        self.kept.push(Stage { buffer: buffer.clone(), size, until: number });
        Some(buffer)
    }

    fn trim(&mut self, started: u64, finished: u64) {
        self.kept.retain(|s| s.until > finished || s.until.saturating_add(KEEP) > started);
    }
}

fn places(lens: impl Iterator<Item = u64>) -> (Vec<u64>, u64) {
    let mut end = 0u64;
    let places = lens
        .map(|len| {
            let at = end;
            end = end.saturating_add(len).checked_next_multiple_of(ALIGN).unwrap_or(u64::MAX);
            at
        })
        .collect();
    (places, end)
}

pub(super) struct Staged {
    pub(super) buffer: ID3D12Resource,
    places: Vec<u64>,
}

impl Staged {
    pub(super) fn place(&self, i: usize, offset: u64, at: u64) -> u64 {
        self.places[i] + (offset - at)
    }
}

pub(super) fn send(host: &Host, number: u64, uploads: &[ObjectUpload]) -> Option<Staged> {
    if !on() || REFUSED.load(Ordering::Relaxed) || host.is_uma() {
        return None;
    }
    let (places, total) = places(uploads.iter().map(|u| if u.lease.is_some() { 0 } else { u.len }));
    if !(LEAST..=MOST).contains(&total) {
        return None;
    }
    let buffer = {
        let mut stages = STAGES.lock().unwrap_or_else(|e| e.into_inner());
        let buffer = stages.take(total, number, super::finished(), |size| {
            let made = host.uav_buffer(Pool::Textures, size);
            if made.is_none() {
                REFUSED.store(true, Ordering::Relaxed);
            }
            made
        });
        ALIVE.store(stages.kept.len(), Ordering::Relaxed);
        buffer?
    };
    let copies: Vec<CopyRef<'_>> = uploads
        .iter()
        .zip(&places)
        .filter(|(u, _)| u.lease.is_none())
        .map(|(u, &place)| CopyRef {
            class: CopyClass::Object,
            to: &buffer,
            from: &u.buffer,
            offset: u.at,
            at: place,
            len: u.len,
        })
        .collect();
    host.copy_send_refs(number, &copies);
    host.signal_copies();
    drop(copies);
    WENT.store(true, Ordering::Relaxed);
    Some(Staged { buffer, places })
}

pub(super) fn rest() {
    if ALIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut stages = STAGES.lock().unwrap_or_else(|e| e.into_inner());
    stages.trim(super::started(), super::finished());
    ALIVE.store(stages.kept.len(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_is_written_again_only_once_its_reader_has_finished() {
        let mut stages = Stages { kept: Vec::new() };
        let mut made = 0;
        let mut take = |stages: &mut Stages<u32>, need, number, finished| {
            stages.take(need, number, finished, |_| {
                made += 1;
                Some(made)
            })
        };
        assert_eq!(take(&mut stages, 3 << 20, 10, 9), Some(1));
        assert_eq!(take(&mut stages, 3 << 20, 11, 9), Some(2));
        assert_eq!(take(&mut stages, 3 << 20, 12, 9), Some(3));
        assert_eq!(take(&mut stages, 3 << 20, 13, 10), Some(1));
        assert_eq!(take(&mut stages, 3 << 20, 14, 10), Some(4));
        assert!(stages.kept.iter().all(|s| s.size == 4 << 20));
    }

    #[test]
    fn the_smallest_that_fits_is_taken() {
        let mut stages = Stages { kept: Vec::new() };
        assert_eq!(stages.take(8 << 20, 1, 0, |_| Some('a')), Some('a'));
        assert_eq!(stages.take(1 << 20, 1, 0, |_| Some('b')), Some('b'));
        assert_eq!(stages.take(1 << 20, 2, 1, |_| None), Some('b'));
        assert_eq!(stages.take(3 << 20, 2, 1, |_| None), Some('a'));
    }

    #[test]
    fn all_buffers_together_stay_within_the_limit() {
        let mut stages = Stages { kept: Vec::new() };
        for n in 0..4 {
            assert!(stages.take(8 << 20, 10 + n, 9, |_| Some(n)).is_some());
        }
        assert_eq!(stages.take(8 << 20, 14, 9, |_| panic!("over the limit")), None);
        assert_eq!(stages.take(10 << 20, 15, 11, |_| Some(9)), Some(9));
        assert!(stages.kept.iter().map(|s| s.size).sum::<u64>() <= MOST);
        assert_eq!(stages.take(MOST + 1, 99, 98, |_| panic!("over the limit")), None);
        assert_eq!(stages.take(u64::MAX, 99, 98, |_| panic!("over the limit")), None);
        assert_eq!(Stages::<u8> { kept: Vec::new() }.take(1, 1, 0, |_| None), None);
    }

    #[test]
    fn what_is_at_rest_long_enough_is_let_go() {
        let mut stages = Stages { kept: Vec::new() };
        stages.take(1, 100, 0, |_| Some(1));
        stages.trim(100 + KEEP, 99);
        assert_eq!(stages.kept.len(), 1);
        stages.trim(99 + KEEP, 100);
        assert_eq!(stages.kept.len(), 1);
        stages.trim(100 + KEEP, 100);
        assert!(stages.kept.is_empty());
    }

    #[test]
    fn uploads_lie_apart_on_the_placement_alignment() {
        assert_eq!(places([100, 512, 513, 1].into_iter()), (vec![0, 512, 1024, 2048], 2560));
        assert_eq!(places(std::iter::empty()), (vec![], 0));
        assert_eq!(places([u64::MAX].into_iter()).1, u64::MAX);
    }
}
