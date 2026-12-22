use std::collections::BTreeSet;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

const L0_BITS: usize = 10;
const L1_BITS: usize = 10;
const L2_BITS: usize = 11;

const L0_LEN: usize = 1 << L0_BITS;
const L1_LEN: usize = 1 << L1_BITS;
const L2_LEN: usize = 1 << L2_BITS;
const L2_WORDS: usize = L2_LEN / 64;

const L1_SHIFT: usize = L2_BITS;
const L0_SHIFT: usize = L1_BITS + L2_BITS;
const MAX_PAGE: usize = 1usize << (L0_BITS + L1_BITS + L2_BITS);

#[inline]
fn split(page: usize) -> (usize, usize, usize, usize) {
    let i0 = page >> L0_SHIFT;
    let i1 = (page >> L1_SHIFT) & (L1_LEN - 1);
    let i2 = page & (L2_LEN - 1);
    (i0, i1, i2 >> 6, i2 & 63)
}

#[inline]
fn word_mask(lo: usize, hi: usize) -> u64 {
    let width = hi - lo;
    if width >= 64 {
        u64::MAX
    } else {
        ((1u64 << width) - 1) << lo
    }
}

type BitLeaf = [u64; L2_WORDS];
type BitL1 = [Option<Box<BitLeaf>>; L1_LEN];
type BitL0 = [Option<Box<BitL1>>; L0_LEN];

pub(crate) struct PageBits {
    root: Option<Box<BitL0>>,
    overflow: BTreeSet<usize>,
    count: usize,
}

impl PageBits {
    pub(crate) const fn new() -> Self {
        Self {
            root: None,
            overflow: BTreeSet::new(),
            count: 0,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub(crate) fn contains(&self, page: usize) -> bool {
        if page >= MAX_PAGE {
            return self.overflow.contains(&page);
        }
        let Some(root) = self.root.as_deref() else {
            return false;
        };
        let (i0, i1, w, b) = split(page);
        let Some(l1) = root[i0].as_deref() else {
            return false;
        };
        let Some(leaf) = l1[i1].as_deref() else {
            return false;
        };
        (leaf[w] & (1u64 << b)) != 0
    }

    #[inline]
    fn leaf_mut(&mut self, i0: usize, i1: usize) -> &mut BitLeaf {
        let root = self.root.get_or_insert_with(|| Box::new([const { None }; L0_LEN]));
        let l1 = root[i0].get_or_insert_with(|| Box::new([const { None }; L1_LEN]));
        l1[i1].get_or_insert_with(|| Box::new([0u64; L2_WORDS]))
    }

    #[inline]
    pub(crate) fn insert(&mut self, page: usize) -> bool {
        if page >= MAX_PAGE {
            let added = self.overflow.insert(page);
            self.count += usize::from(added);
            return added;
        }
        let (i0, i1, w, b) = split(page);
        let leaf = self.leaf_mut(i0, i1);
        let mask = 1u64 << b;
        if (leaf[w] & mask) != 0 {
            return false;
        }
        leaf[w] |= mask;
        self.count += 1;
        true
    }

    #[inline]
    pub(crate) fn remove(&mut self, page: usize) -> bool {
        if page >= MAX_PAGE {
            let gone = self.overflow.remove(&page);
            self.count -= usize::from(gone);
            return gone;
        }
        let Some(root) = self.root.as_deref_mut() else {
            return false;
        };
        let (i0, i1, w, b) = split(page);
        let Some(l1) = root[i0].as_deref_mut() else {
            return false;
        };
        let Some(leaf) = l1[i1].as_deref_mut() else {
            return false;
        };
        let mask = 1u64 << b;
        if (leaf[w] & mask) == 0 {
            return false;
        }
        leaf[w] &= !mask;
        self.count -= 1;
        true
    }

    pub(crate) fn insert_range(&mut self, first: usize, last: usize) {
        if first >= last {
            return;
        }
        let mut p = first;
        let fast_end = last.min(MAX_PAGE);
        while p < fast_end {
            let i0 = p >> L0_SHIFT;
            let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_end = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
            let leaf = self.leaf_mut(i0, i1);
            let mut added = 0usize;
            while p < leaf_end {
                let w = (p & (L2_LEN - 1)) >> 6;
                let lo = p & 63;
                let hi = (lo + (leaf_end - p)).min(64);
                let mask = word_mask(lo, hi);
                let before = leaf[w];
                let after = before | mask;
                if after != before {
                    leaf[w] = after;
                    added += (after ^ before).count_ones() as usize;
                }
                p += hi - lo;
            }
            self.count += added;
        }
        while p < last {
            self.insert(p);
            p += 1;
        }
    }

    pub(crate) fn remove_range(&mut self, first: usize, last: usize) {
        if first >= last || self.count == 0 {
            return;
        }
        let mut p = first;
        let fast_end = last.min(MAX_PAGE);
        if let Some(root) = self.root.as_deref_mut() {
            let mut removed = 0usize;
            while p < fast_end {
                let i0 = p >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref_mut() else {
                    p = ((i0 + 1) << L0_SHIFT).min(fast_end);
                    continue;
                };
                let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref_mut() else {
                    p = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                    continue;
                };
                let leaf_end = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                while p < leaf_end {
                    let w = (p & (L2_LEN - 1)) >> 6;
                    let lo = p & 63;
                    let hi = (lo + (leaf_end - p)).min(64);
                    let mask = word_mask(lo, hi);
                    let before = leaf[w];
                    let after = before & !mask;
                    if after != before {
                        leaf[w] = after;
                        removed += (before ^ after).count_ones() as usize;
                    }
                    p += hi - lo;
                }
            }
            self.count -= removed;
        } else if p < fast_end {
            p = fast_end;
        }
        if p < last && !self.overflow.is_empty() {
            let gone: Vec<usize> = self.overflow.range(p..last).copied().collect();
            for page in gone {
                self.overflow.remove(&page);
                self.count -= 1;
            }
        }
    }

    pub(crate) fn for_each_in_range(&self, first: usize, last: usize, mut f: impl FnMut(usize)) {
        if first >= last || self.count == 0 {
            return;
        }
        let mut p = first;
        let fast_end = last.min(MAX_PAGE);
        if let Some(root) = self.root.as_deref() {
            while p < fast_end {
                let i0 = p >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref() else {
                    p = ((i0 + 1) << L0_SHIFT).min(fast_end);
                    continue;
                };
                let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref() else {
                    p = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                    continue;
                };
                let leaf_base = (p >> L1_SHIFT) << L1_SHIFT;
                let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                while p < leaf_end {
                    let w = (p & (L2_LEN - 1)) >> 6;
                    let lo = p & 63;
                    let hi = (lo + (leaf_end - p)).min(64);
                    let mut bits = leaf[w] & word_mask(lo, hi);
                    let word_base = leaf_base + (w << 6);
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        f(word_base + bit);
                        bits &= bits - 1;
                    }
                    p += hi - lo;
                }
            }
        } else if p < fast_end {
            p = fast_end;
        }
        if p < last && !self.overflow.is_empty() {
            for &page in self.overflow.range(p..last) {
                f(page);
            }
        }
    }

    pub(crate) fn first_missing(&self, first: usize, last: usize) -> usize {
        if first >= last {
            return last;
        }
        let mut p = first;
        let fast_end = last.min(MAX_PAGE);
        if p < fast_end {
            let Some(root) = self.root.as_deref() else {
                return p;
            };
            while p < fast_end {
                let i0 = p >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref() else {
                    return p;
                };
                let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref() else {
                    return p;
                };
                let leaf_base = (p >> L1_SHIFT) << L1_SHIFT;
                let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                while p < leaf_end {
                    let w = (p & (L2_LEN - 1)) >> 6;
                    let lo = p & 63;
                    let hi = (lo + (leaf_end - p)).min(64);
                    let mask = word_mask(lo, hi);
                    let missing = (!leaf[w]) & mask;
                    if missing != 0 {
                        return leaf_base + (w << 6) + missing.trailing_zeros() as usize;
                    }
                    p += hi - lo;
                }
            }
        }
        if p < last {
            for &present in self.overflow.range(p..last) {
                if present > p {
                    return p;
                }
                p = present + 1;
            }
            if p < last {
                return p;
            }
        }
        last
    }

    pub(crate) fn missing_runs(&self, first: usize, last: usize) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        if first >= last {
            return runs;
        }
        let mut push_missing = |from: usize, to: usize| {
            if from >= to {
                return;
            }
            match runs.last_mut() {
                Some(last_run) if last_run.1 == from => last_run.1 = to,
                _ => runs.push((from, to)),
            }
        };
        let mut p = first;
        let fast_end = last.min(MAX_PAGE);
        if p < fast_end {
            match self.root.as_deref() {
                None => {
                    push_missing(p, fast_end);
                    p = fast_end;
                }
                Some(root) => {
                    while p < fast_end {
                        let i0 = p >> L0_SHIFT;
                        let Some(l1) = root[i0].as_deref() else {
                            let next = ((i0 + 1) << L0_SHIFT).min(fast_end);
                            push_missing(p, next);
                            p = next;
                            continue;
                        };
                        let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
                        let Some(leaf) = l1[i1].as_deref() else {
                            let next = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                            push_missing(p, next);
                            p = next;
                            continue;
                        };
                        let leaf_base = (p >> L1_SHIFT) << L1_SHIFT;
                        let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                        while p < leaf_end {
                            let w = (p & (L2_LEN - 1)) >> 6;
                            let lo = p & 63;
                            let hi = (lo + (leaf_end - p)).min(64);
                            let mask = word_mask(lo, hi);
                            let missing = (!leaf[w]) & mask;
                            if missing == 0 {
                                p += hi - lo;
                                continue;
                            }
                            if missing == mask {
                                push_missing(p, p + (hi - lo));
                                p += hi - lo;
                                continue;
                            }
                            let word_base = leaf_base + (w << 6);
                            let mut rem = missing;
                            while rem != 0 {
                                let start_bit = rem.trailing_zeros() as usize;
                                let shifted = rem >> start_bit;
                                let len = shifted.trailing_ones() as usize;
                                push_missing(word_base + start_bit, word_base + start_bit + len);
                                rem &= !word_mask(start_bit, start_bit + len);
                            }
                            p += hi - lo;
                        }
                    }
                }
            }
        }
        if p < last {
            let mut cur = p;
            for &present in self.overflow.range(p..last) {
                if present > cur {
                    push_missing(cur, present);
                }
                cur = present + 1;
            }
            if cur < last {
                push_missing(cur, last);
            }
        }
        runs
    }
}

#[allow(dead_code)]
struct AtomicBitLeaf {
    words: [AtomicU64; L2_WORDS],
}

#[allow(dead_code)]
impl AtomicBitLeaf {
    fn new_boxed() -> *mut Self {
        Box::into_raw(Box::new(Self {
            words: [const { AtomicU64::new(0) }; L2_WORDS],
        }))
    }
}

#[allow(dead_code)]
struct AtomicBitL1 {
    leaves: [AtomicPtr<AtomicBitLeaf>; L1_LEN],
}

#[allow(dead_code)]
impl AtomicBitL1 {
    fn new_boxed() -> *mut Self {
        Box::into_raw(Box::new(Self {
            leaves: [const { AtomicPtr::new(std::ptr::null_mut()) }; L1_LEN],
        }))
    }
}

#[allow(dead_code)]
pub(crate) struct AtomicPageBits {
    root: [AtomicPtr<AtomicBitL1>; L0_LEN],
}

#[allow(dead_code)]
impl AtomicPageBits {
    pub(crate) const fn new() -> Self {
        Self {
            root: [const { AtomicPtr::new(std::ptr::null_mut()) }; L0_LEN],
        }
    }

    #[inline]
    pub(crate) fn covers(first: usize, last: usize) -> bool {
        first <= last && last <= MAX_PAGE
    }

    fn get_or_alloc_leaf(&self, i0: usize, i1: usize) -> &AtomicBitLeaf {
        let mut l1_ptr = self.root[i0].load(Ordering::Acquire);
        if l1_ptr.is_null() {
            let fresh = AtomicBitL1::new_boxed();
            match self.root[i0].compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => l1_ptr = fresh,
                Err(existing) => {
                    unsafe { drop(Box::from_raw(fresh)) };
                    l1_ptr = existing;
                }
            }
        }
        let l1 = unsafe { &*l1_ptr };
        let mut leaf_ptr = l1.leaves[i1].load(Ordering::Acquire);
        if leaf_ptr.is_null() {
            let fresh = AtomicBitLeaf::new_boxed();
            match l1.leaves[i1].compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => leaf_ptr = fresh,
                Err(existing) => {
                    unsafe { drop(Box::from_raw(fresh)) };
                    leaf_ptr = existing;
                }
            }
        }
        unsafe { &*leaf_ptr }
    }

    pub(crate) fn set_range(&self, first: usize, last: usize) {
        let mut p = first;
        let end = last.min(MAX_PAGE);
        while p < end {
            let i0 = p >> L0_SHIFT;
            let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_end = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(end);
            let leaf = self.get_or_alloc_leaf(i0, i1);
            while p < leaf_end {
                let w = (p & (L2_LEN - 1)) >> 6;
                let lo = p & 63;
                let hi = (lo + (leaf_end - p)).min(64);
                leaf.words[w].fetch_or(word_mask(lo, hi), Ordering::Release);
                p += hi - lo;
            }
        }
    }

    pub(crate) fn clear_range(&self, first: usize, last: usize) {
        let mut p = first;
        let end = last.min(MAX_PAGE);
        while p < end {
            let i0 = p >> L0_SHIFT;
            let l1_ptr = self.root[i0].load(Ordering::Acquire);
            if l1_ptr.is_null() {
                p = ((i0 + 1) << L0_SHIFT).min(end);
                continue;
            }
            let l1 = unsafe { &*l1_ptr };
            let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_ptr = l1.leaves[i1].load(Ordering::Acquire);
            if leaf_ptr.is_null() {
                p = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(end);
                continue;
            }
            let leaf = unsafe { &*leaf_ptr };
            let leaf_end = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(end);
            while p < leaf_end {
                let w = (p & (L2_LEN - 1)) >> 6;
                let lo = p & 63;
                let hi = (lo + (leaf_end - p)).min(64);
                leaf.words[w].fetch_and(!word_mask(lo, hi), Ordering::Release);
                p += hi - lo;
            }
        }
    }

    pub(crate) fn all_set(&self, first: usize, last: usize) -> bool {
        if first >= last {
            return true;
        }
        if last > MAX_PAGE {
            return false;
        }
        let mut p = first;
        while p < last {
            let i0 = p >> L0_SHIFT;
            let l1_ptr = self.root[i0].load(Ordering::Acquire);
            if l1_ptr.is_null() {
                return false;
            }
            let l1 = unsafe { &*l1_ptr };
            let i1 = (p >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_ptr = l1.leaves[i1].load(Ordering::Acquire);
            if leaf_ptr.is_null() {
                return false;
            }
            let leaf = unsafe { &*leaf_ptr };
            let leaf_end = (((p >> L1_SHIFT) + 1) << L1_SHIFT).min(last);
            while p < leaf_end {
                let w = (p & (L2_LEN - 1)) >> 6;
                let lo = p & 63;
                let hi = (lo + (leaf_end - p)).min(64);
                let mask = word_mask(lo, hi);
                if (leaf.words[w].load(Ordering::Acquire) & mask) != mask {
                    return false;
                }
                p += hi - lo;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn ref_first_missing(set: &BTreeSet<usize>, first: usize, last: usize) -> usize {
        let mut expected = first;
        for &b in set.range(first..last) {
            if b != expected {
                return expected;
            }
            expected += 1;
        }
        expected
    }

    fn ref_missing_runs(set: &BTreeSet<usize>, first: usize, last: usize) -> Vec<(usize, usize)> {
        let mut runs = Vec::new();
        let mut expected = first;
        for &b in set.range(first..last) {
            if b > expected {
                runs.push((expected, b));
            }
            expected = b + 1;
        }
        if expected < last {
            runs.push((expected, last));
        }
        runs
    }

    #[test]
    fn page_bits_matches_btreeset_across_47bit_and_overflow() {
        let mut pb = PageBits::new();
        let mut ref_set = BTreeSet::new();

        let bases = [0usize, 2040, 100_000, 0x7400_0000_0000 >> 16, MAX_PAGE - 8];
        for base in bases {
            pb.insert_range(base + 2, base + 135);
            ref_set.extend(base + 2..base + 135);

            pb.remove_range(base + 60, base + 70);
            for x in base + 60..base + 70 {
                ref_set.remove(&x);
            }

            assert!(pb.remove(base + 2));
            assert!(!pb.remove(base + 2));
            ref_set.remove(&(base + 2));

            assert!(pb.insert(base + 64));
            assert!(!pb.insert(base + 64));
            ref_set.insert(base + 64);

            for &(lo, hi) in &[
                (base, base + 150),
                (base + 3, base + 60),
                (base + 59, base + 72),
                (base + 70, base + 135),
                (base + 64, base + 65),
            ] {
                assert_eq!(pb.first_missing(lo, hi), ref_first_missing(&ref_set, lo, hi));
                assert_eq!(pb.missing_runs(lo, hi), ref_missing_runs(&ref_set, lo, hi));
                let mut got = Vec::new();
                pb.for_each_in_range(lo, hi, |p| got.push(p));
                let want: Vec<usize> = ref_set.range(lo..hi).copied().collect();
                assert_eq!(got, want);
            }
        }
        assert_eq!(pb.is_empty(), ref_set.is_empty());
    }

    #[test]
    fn overflow_only_page_ranges_respect_their_bounds() {
        let mut pb = PageBits::new();
        pb.insert_range(MAX_PAGE + 10, MAX_PAGE + 13);
        assert_eq!(pb.first_missing(MAX_PAGE + 10, MAX_PAGE + 13), MAX_PAGE + 13);
        let mut got = Vec::new();
        pb.for_each_in_range(MAX_PAGE + 11, MAX_PAGE + 12, |p| got.push(p));
        assert_eq!(got, vec![MAX_PAGE + 11]);
        pb.remove_range(MAX_PAGE + 11, MAX_PAGE + 12);
        assert!(pb.contains(MAX_PAGE + 10));
        assert!(!pb.contains(MAX_PAGE + 11));
        assert!(pb.contains(MAX_PAGE + 12));
        assert_eq!(pb.missing_runs(MAX_PAGE + 10, MAX_PAGE + 13), vec![(MAX_PAGE + 11, MAX_PAGE + 12)]);
    }

    #[test]
    fn atomic_page_bits_set_clear_and_all_set() {
        let bits = AtomicPageBits::new();
        let base = 0x7400_0000_0000usize >> 16;
        assert!(!bits.all_set(base, base + 10));
        bits.set_range(base, base + 2100);
        assert!(bits.all_set(base, base + 2100));
        assert!(bits.all_set(base + 63, base + 2049));
        assert!(!bits.all_set(base - 1, base + 10));
        assert!(!bits.all_set(base, base + 2101));
        bits.clear_range(base + 1000, base + 1001);
        assert!(!bits.all_set(base, base + 2100));
        assert!(bits.all_set(base, base + 1000));
        assert!(bits.all_set(base + 1001, base + 2100));
    }
}
