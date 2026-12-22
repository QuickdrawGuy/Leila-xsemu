#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

#[cfg(feature = "diagnostics")]
mod at {
    pub(super) const DONE: usize = 0;
    pub(super) const DONE_BYTES: usize = 1;
    pub(super) const DONE_US: usize = 2;
    pub(super) const CLOSES: usize = 3;
    pub(super) const LEFT_ELSEWHERE: usize = 4;
    pub(super) const LEFT: usize = 5;
    pub(super) const LEFT_BYTES: usize = 6;
    pub(super) const UNCLOSED: usize = 7;
    pub(super) const COMPARED: usize = 8;
    pub(super) const DIFFERENT: usize = 9;
    pub(super) const DIFFERENT_BYTES: usize = 10;
}

#[cfg(feature = "diagnostics")]
fn add(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

#[derive(Default)]
pub(crate) struct AtClose {
    fills: Vec<(usize, usize, usize)>,
    #[cfg(feature = "diagnostics")]
    kept: Vec<u8>,
    #[cfg(feature = "diagnostics")]
    copied: Vec<(usize, usize, usize)>,
}

impl AtClose {
    pub(crate) fn hold(&mut self, dst: usize, src: usize, len: usize, from: crate::host::StepFrom) -> bool {
        if from != crate::host::StepFrom::FillTable {
            return false;
        }
        if !crate::regions::in_execute_read(src, len) {
            #[cfg(feature = "diagnostics")]
            {
                add(at::LEFT_ELSEWHERE, 1);
                add(at::LEFT, 1);
                add(at::LEFT_BYTES, len as u64);
            }
            return false;
        }
        self.fills.push((dst, src, len));
        true
    }

    pub(crate) fn run(&mut self, closed: bool) {
        if self.fills.is_empty() {
            return;
        }
        let _zone = leila_tracy::zone!("list: fills of table constant views at the close");
        #[cfg(feature = "diagnostics")]
        {
            let started = std::time::Instant::now();
            for &(dst, src, len) in &self.fills {
                let read = crate::safecopy::step();
                let offset = self.kept.len();
                self.kept.resize(offset + len, 0);
                crate::host::copy_mapped(self.kept[offset..].as_mut_ptr(), src as *const u8, len, false);
                unsafe { std::ptr::copy_nonoverlapping(self.kept[offset..].as_ptr(), dst as *mut u8, len) };
                self.copied.push((src, len, offset));
                crate::safecopy::count_step(crate::host::StepFrom::FillTable, read.how(), len);
                drop(read);
                add(if closed { at::DONE_BYTES } else { at::LEFT_BYTES }, len as u64);
            }
            let n = self.fills.len() as u64;
            if closed {
                add(at::DONE, n);
                add(at::CLOSES, 1);
                add(at::DONE_US, started.elapsed().as_micros() as u64);
            } else {
                add(at::UNCLOSED, n);
                add(at::LEFT, n);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            let _ = closed;
            let mut failed: Vec<usize> = Vec::new();
            let batched = if let Some((min_src, span)) = source_bounds(&self.fills) {
                if !crate::regions::touches_taken(min_src, span) {
                    if crate::regions::in_committed_heap(min_src, span) {
                        for (i, &(dst, src, len)) in self.fills.iter().enumerate() {
                            if len > 0
                                && !(crate::uploadcopy::try_copy_known(dst as *mut u8, src as *const u8, len)
                                    || crate::safecopy::copy_known(src as *const u8, dst as *mut u8, len))
                            {
                                failed.push(i);
                            }
                        }
                        true
                    } else if let Some(_held) = crate::watch::title_memory_reading_now(min_src, span) {
                        if crate::titleviews::shown(min_src, span) {
                            for (i, &(dst, src, len)) in self.fills.iter().enumerate() {
                                if len > 0
                                    && !(crate::uploadcopy::try_copy_known(dst as *mut u8, src as *const u8, len)
                                        || crate::safecopy::copy_known(src as *const u8, dst as *mut u8, len))
                                {
                                    failed.push(i);
                                }
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                true
            };
            if !batched {
                for &(dst, src, len) in &self.fills {
                    crate::uploadcopy::copy_mapped_upload(dst as *mut u8, src as *const u8, len);
                }
            } else if !failed.is_empty() {
                for i in failed {
                    let (dst, src, len) = self.fills[i];
                    crate::uploadcopy::copy_mapped_upload(dst as *mut u8, src as *const u8, len);
                }
            }
        }
        self.fills.clear();
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn check(&mut self) {
        if self.copied.is_empty() {
            return;
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let mut now: Vec<u8> = Vec::new();
        for &(src, len, offset) in &self.copied {
            now.clear();
            now.resize(len, 0);
            let read = crate::safecopy::step();
            crate::host::copy_mapped(now.as_mut_ptr(), src as *const u8, len, false);
            drop(read);
            add(at::COMPARED, 1);
            let then = &self.kept[offset..offset + len];
            if then != now.as_slice() {
                let differ = then.iter().zip(&now).filter(|(a, b)| a != b).count();
                let first = then.iter().zip(&now).position(|(a, b)| a != b).unwrap_or(0);
                add(at::DIFFERENT, 1);
                add(at::DIFFERENT_BYTES, differ as u64);
                if SAID.fetch_add(1, Relaxed) < 16 {
                    tracing::warn!(
                        "fills of table constant views: one filled at its list's close differs from its source at \
                         submission: {src:#x}+{len:#x}, {differ} bytes, the first at +{first:#x} ({}) (the first 16)",
                        crate::regions::describe(crate::regions::base_of(src))
                    );
                }
            }
        }
        self.kept.clear();
        self.copied.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.fills.is_empty()
    }

    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.fills.reuse();
        #[cfg(feature = "diagnostics")]
        {
            self.kept.reuse();
            self.copied.reuse();
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let c: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Relaxed) as f64).collect();
    let f = |i: usize| c[i] / frames;
    if f(at::DONE) + f(at::LEFT) == 0.0 {
        return;
    }
    let check = format!(
        "; check: {:.0} compared with their source at submission, {:.1} different ({:.0} bytes)",
        f(at::COMPARED),
        f(at::DIFFERENT),
        f(at::DIFFERENT_BYTES)
    );
    tracing::debug!(
        "  fills of table constant views per frame: {:.0} done at their list's close ({:.2} MB, {:.2} ms summed over the \
         recording threads, at {:.0} closes); {:.0} left to the submission ({:.2} MB): {:.0} with the source \
         outside the transient pool, {:.0} held for a close that did not come{check}",
        f(at::DONE),
        f(at::DONE_BYTES) / 1e6,
        f(at::DONE_US) / 1e3,
        f(at::CLOSES),
        f(at::LEFT),
        f(at::LEFT_BYTES) / 1e6,
        f(at::LEFT_ELSEWHERE),
        f(at::UNCLOSED),
    );
}

#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn source_bounds(fills: &[(usize, usize, usize)]) -> Option<(usize, usize)> {
    let mut min_src = usize::MAX;
    let mut max_end = 0usize;
    for &(_, src, len) in fills {
        if len > 0 {
            min_src = min_src.min(src);
            max_end = max_end.max(src.saturating_add(len));
        }
    }
    (max_end > min_src).then(|| (min_src, max_end - min_src))
}

#[cfg(test)]
mod source_bounds_tests {
    use super::source_bounds;

    #[test]
    fn the_span_runs_from_the_lowest_source_to_the_highest_end() {
        assert_eq!(source_bounds(&[]), None);
        assert_eq!(source_bounds(&[(1, 0x5000, 0), (2, 0x9000, 0)]), None);
        assert_eq!(source_bounds(&[(1, 0x5000, 0x100)]), Some((0x5000, 0x100)));
        assert_eq!(
            source_bounds(&[(1, 0x8000, 0x40), (2, 0x5000, 0x100), (3, 0x1000, 0), (4, 0x6000, 0x1000)]),
            Some((0x5000, 0x3040))
        );
        assert_eq!(source_bounds(&[(1, usize::MAX - 4, 16)]), Some((usize::MAX - 4, 4)));
    }
}
