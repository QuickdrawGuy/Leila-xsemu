use crate::object::This;

fn safe() -> bool {
    static SAFE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SAFE.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SENDPREP_SAFE");
        tracing::info!(on, "perf: sendprep setup-sync and deferred-write cut guards (LEILA_SENDPREP_SAFE)");
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Split {
    Always,
    Never,
    Dry,
}

fn split_of(text: Option<&str>) -> Split {
    match text.map(str::trim) {
        Some("0") => Split::Never,
        Some(v) if v.eq_ignore_ascii_case("dry") => Split::Dry,
        _ => Split::Always,
    }
}

fn split() -> Split {
    static SPLIT: std::sync::OnceLock<Split> = std::sync::OnceLock::new();
    *SPLIT.get_or_init(|| {
        let split = split_of(std::env::var("LEILA_SENDPREP").ok().as_deref());
        tracing::info!(?split, "perf: large submissions split in two (LEILA_SENDPREP)");
        split
    })
}

fn split_with(configured: Split, flipped: bool) -> Split {
    match (configured, flipped) {
        (Split::Always, true) => Split::Dry,
        (Split::Dry, true) => Split::Always,
        (other, _) => other,
    }
}

fn split_now(configured: Split, flipped: bool, joining: bool) -> Split {
    match split_with(configured, flipped) {
        Split::Always if joining => Split::Dry,
        split => split,
    }
}

const DRY_LEFT: u64 = 2;

static LEFT_WHOLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::SPLIT_DRY != 0 && LEFT_WHOLE.load(std::sync::atomic::Ordering::Relaxed) == 0)
        .then_some("no large submission found the card with enough to run")
}

const PARTS: usize = 2;
const MIN_WEIGHT: u64 = 96;
const MAX_TRIES: usize = 4;

const K_REFRESH: u8 = 0;
const K_COPY: u8 = 1;
const K_FILL: u8 = 2;
const K_HOST: u8 = 3;

#[inline]
fn page_align(from: usize, to: usize) -> (usize, usize) {
    let page = crate::watch::PAGE;
    let mask = page - 1;
    let a = from & !mask;
    let b = to.saturating_add(mask) & !mask;
    (a, b.max(a))
}

#[derive(Default)]
struct Summary {
    weight: u64,
    run: bool,
    reads: Vec<(usize, usize, usize, u8)>,
    writes: Vec<(usize, usize, usize)>,
    title_writes: Vec<(usize, usize)>,
    non_carded_refreshes: Vec<usize>,
}

fn summary(
    hosts: &[&super::HostList],
    line: Option<(&[(usize, usize)], &[(usize, usize, usize)])>,
) -> Summary {
    use super::Step;
    let mut s = Summary::default();
    for h in hosts {
        let d = h.deferred();
        s.weight += 1;
        for step in &d.copies {
            s.weight += 1;
            match step {
                &Step::Copy(dst, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    let src_end = src.saturating_add(len);
                    let dst_end = dst.saturating_add(len);
                    let (sa, sb) = page_align(src, src_end);
                    let (da, db) = page_align(dst, dst_end);
                    s.reads.push((0, sa, sb, K_COPY));
                    s.reads.push((0, da, db, K_COPY));
                    s.title_writes.push((da, db));
                    if let Some((w, _)) = line
                        && (super::touches(w, src, src_end) || super::touches(w, dst, dst_end))
                    {
                        s.writes.push((0, da, db));
                    }
                }
                &Step::Fill(_, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    let (sa, sb) = page_align(src, src.saturating_add(len));
                    s.reads.push((0, sa, sb, K_FILL));
                }
                &Step::HostRead(src, len, _) => {
                    let (sa, sb) = page_align(src, src.saturating_add(len));
                    s.reads.push((0, sa, sb, K_HOST));
                }
                Step::Refresh(copy, address, len, _) | Step::Exact(copy, address, len, _) => {
                    let (from, to) = (*address, address.saturating_add(*len));
                    let (pa, pb) = page_align(from, to);
                    let mine = std::sync::Arc::as_ptr(copy) as usize;
                    s.reads.push((mine, pa, pb, K_REFRESH));
                    if !copy.carded() && s.non_carded_refreshes.last() != Some(&mine) {
                        s.non_carded_refreshes.push(mine);
                    }
                    if matches!(step, Step::Refresh(..))
                        && let Some((w, by)) = line
                        && super::touches_other(w, by, mine, from, to)
                    {
                        for &(o, a, b) in by.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                            let (oa, ob) = page_align(a.max(from), b.min(to));
                            s.writes.push((o, oa, ob));
                        }
                    }
                }
                Step::GpuWrite(copy, address, len) => {
                    let (wa, wb) = page_align(*address, address.saturating_add(*len));
                    s.writes.push((std::sync::Arc::as_ptr(copy) as usize, wa, wb));
                }
                Step::Run(_) => s.run = true,
                Step::Host(_) => {}
            }
        }
        for &(_, at, [row, rows, pitch]) in d.backs.iter() {
            if row > 0 && rows > 0 {
                let span = rows.saturating_sub(1).saturating_mul(pitch).saturating_add(row);
                let (ba, bb) = page_align(at, at.saturating_add(span));
                s.writes.push((0, ba, bb));
            }
        }
        if safe() {
            for &(at, _, len) in &d.writes {
                add_deferred_write(&mut s, at, len);
            }
        }
    }
    s
}

fn early_summary(list: This, line: &Written) -> Summary {
    let hosts = crate::list::host_lists_of(list);
    let mut s = summary(&hosts, Some((&line.0, &line.1)));
    if !safe() {
        for h in &hosts {
            for &(at, _, len) in &h.deferred().writes {
                add_deferred_write(&mut s, at, len);
            }
        }
    }
    s.run |= crate::list::has_setup_sync(list);
    s
}

type Written = (Vec<(usize, usize)>, Vec<(usize, usize, usize)>);

const EARLY_WEIGHT: u64 = MIN_WEIGHT / 2;

pub(crate) enum EarlySend {
    Light,
    Open,
    Sent(EarlyCut),
}

pub(crate) fn send_early(
    host: &super::Host,
    first: &[This],
    later: &[This],
    queue: usize,
    sending: impl FnOnce(),
) -> EarlySend {
    let hosts: Vec<Vec<&super::HostList>> = first.iter().map(|&l| crate::list::host_lists_of(l)).collect();
    if !reaches_weight(&hosts, EARLY_WEIGHT) {
        return EarlySend::Light;
    }
    drop(hosts);
    let mut sent = EarlySend::Open;
    host.send_late(|submitted| {
        let Some(cut) = EarlyCut::new(first, later) else { return };
        sending();
        let (taken, order) = crate::list::detach(first);
        host.execute_late_locked(submitted, taken, order, queue, [0; 2]);
        sent = EarlySend::Sent(cut);
    });
    sent
}

pub(crate) struct EarlyCut {
    prefix: Prefix,
    line: Written,
    later: Vec<(This, Summary)>,
}

impl EarlyCut {
    fn new(first: &[This], later: &[This]) -> Option<EarlyCut> {
        let line: Written = {
            let line = super::line();
            (line.written.clone(), line.by_copy.clone())
        };
        let sums: Vec<Summary> = first.iter().map(|&l| early_summary(l, &line)).collect();
        let mut prefix = Prefix::default();
        prefix.take(&sums, true);
        let rest: Vec<Summary> = later.iter().map(|&l| early_summary(l, &line)).collect();
        if !is_cut_safe(&prefix, &rest) {
            return None;
        }
        Some(EarlyCut { prefix, line, later: later.iter().copied().zip(rest).collect() })
    }

    pub(crate) fn closed(self, rest: &[This]) -> bool {
        let mut known = self.later.into_iter().peekable();
        let sums: Vec<Summary> = rest
            .iter()
            .map(|&l| match known.next_if(|(list, _)| *list == l) {
                Some((_, sum)) => sum,
                None => early_summary(l, &self.line),
            })
            .collect();
        is_cut_safe(&self.prefix, &sums)
    }
}

pub(crate) fn land_all(host: &super::Host) {
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    host.settle(&mut submitted, super::WHY_RUN);
}

fn add_deferred_write(s: &mut Summary, at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let (wa, wb) = page_align(at, at.saturating_add(len));
    s.writes.push((0, wa, wb));
}

fn mark_setup_syncs(sums: &mut [Summary], setup: impl IntoIterator<Item = bool>) {
    for (sum, setup) in sums.iter_mut().zip(setup) {
        sum.run |= setup;
    }
}

#[derive(Default)]
struct Prefix {
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    read: Vec<(usize, usize)>,
    non_carded_refreshes: Vec<usize>,
}

impl Prefix {
    fn take(&mut self, added: &[Summary], need_reads: bool) {
        let writes = added.iter().flat_map(|s| s.writes.iter().copied());
        super::join_ranges(&mut self.written, writes.clone().map(|(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut self.by_copy, writes);
        if need_reads {
            let reads = added.iter().flat_map(|s| &s.reads);
            super::join_ranges(&mut self.read, reads.map(|&(_, a, b, _)| (a, b)));
        }
        let copies = &mut self.non_carded_refreshes;
        copies.extend(added.iter().flat_map(|s| &s.non_carded_refreshes).copied());
        copies.sort_unstable();
        copies.dedup();
    }
}

fn is_cut_safe(p: &Prefix, rest: &[Summary]) -> bool {
    if rest.iter().any(|s| s.run) {
        return false;
    }
    if !p.non_carded_refreshes.is_empty()
        && rest
            .iter()
            .flat_map(|s| s.non_carded_refreshes.iter())
            .any(|copy| p.non_carded_refreshes.binary_search(copy).is_ok())
    {
        return false;
    }
    if rest.iter().flat_map(|s| s.title_writes.iter()).any(|&(a, b)| super::touches(&p.read, a, b)) {
        return false;
    }
    if p.written.is_empty() {
        return true;
    }
    let mut refreshes: super::FastMap<usize, (usize, usize, bool)> =
        super::FastMap::with_capacity_and_hasher(rest.len().min(64), Default::default());
    for &(copy, a, b, kind) in rest.iter().flat_map(|s| &s.reads) {
        if kind == K_REFRESH {
            refreshes
                .entry(copy)
                .and_modify(|(from, to, multiple)| {
                    *from = (*from).min(a);
                    *to = (*to).max(b);
                    *multiple = true;
                })
                .or_insert((a, b, false));
        } else if super::touches(&p.written, a, b) {
            return false;
        }
    }
    for (copy, (from, to, multiple)) in refreshes {
        let blocked = if multiple && copy != 0 {
            super::touches(&p.written, from, to)
        } else {
            super::touches_other(&p.written, &p.by_copy, copy, from, to)
        };
        if blocked {
            return false;
        }
    }
    true
}

fn plan_bounds(sums: &[Summary]) -> Vec<usize> {
    let n = sums.len();
    if n < 2 {
        return vec![0, n];
    }
    let total: u64 = sums.iter().map(|s| s.weight).sum();
    if total < MIN_WEIGHT {
        return vec![0, n];
    }
    let targets: [u64; PARTS - 1] = [total >> 1];
    let mut bounds = vec![0];
    let mut t = 0;
    let mut weight = 0u64;
    let mut prefix = Prefix::default();
    let mut tries = 0;
    let mut taken = 0;
    let last_write = sums.iter().rposition(|s| !s.title_writes.is_empty());
    for j in 1..n {
        weight += sums[j - 1].weight;
        if weight < targets[t] {
            continue;
        }
        prefix.take(&sums[taken..j], last_write.is_some_and(|i| i >= j));
        taken = j;
        if is_cut_safe(&prefix, &sums[j..]) {
            bounds.push(j);
            while t < targets.len() && weight >= targets[t] {
                t += 1;
            }
            if t == targets.len() {
                break;
            }
        } else {
            tries += 1;
            if tries >= MAX_TRIES {
                break;
            }
        }
    }
    bounds.push(n);
    bounds
}

fn reaches_weight(hosts: &[Vec<&super::HostList>], least: u64) -> bool {
    let mut weight = 0u64;
    for group in hosts {
        for h in group {
            let d = h.deferred();
            weight += 1 + d.copies.len() as u64;
            if weight >= least {
                return true;
            }
            for step in &d.copies {
                match step {
                    &super::Step::Copy(_, _, len, _) | &super::Step::Fill(_, _, len, _) => {
                        weight += (len >> 16) as u64;
                        if weight >= least {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

pub(crate) fn execute(host: &super::Host, lists: &[This], queue: usize, cut: bool) {
    host.send_late(|submitted| execute_locked(host, submitted, lists, queue, cut));
}

fn execute_locked(host: &super::Host, submitted: &mut [u64; 2], lists: &[This], queue: usize, cut: bool) {
    let n = lists.len();
    let split = split_now(split(), crate::flip::on_more(crate::flip::SPLIT_DRY), super::joined::on());
    if n < 2 || !cut || split == Split::Never || (1..n).any(|i| !lists[i].is_null() && lists[..i].contains(&lists[i])) {
        let (taken, order) = crate::list::detach(lists);
        return host.execute_late_locked(submitted, taken, order, queue, [0; 2]);
    }
    let hosts: Vec<Vec<&super::HostList>> = lists.iter().map(|&l| crate::list::host_lists_of(l)).collect();
    if !reaches_weight(&hosts, MIN_WEIGHT) {
        drop(hosts);
        let (taken, order) = crate::list::detach(lists);
        return host.execute_late_locked(submitted, taken, order, queue, [0; 2]);
    }
    if split == Split::Dry && !host.runs_dry(DRY_LEFT) {
        LEFT_WHOLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        drop(hosts);
        let (taken, order) = crate::list::detach(lists);
        return host.execute_late_locked(submitted, taken, order, queue, [0; 2]);
    }
    let (written, by_copy) = {
        let line = super::line();
        (line.written.clone(), line.by_copy.clone())
    };
    let mut sums: Vec<Summary> = hosts.iter().map(|h| summary(h, Some((&written, &by_copy)))).collect();
    if safe() {
        mark_setup_syncs(&mut sums, lists.iter().map(|&l| crate::list::has_setup_sync(l)));
    }
    let bounds = plan_bounds(&sums);
    for pair in bounds.windows(2) {
        let (taken, order) = crate::list::detach(&lists[pair[0]..pair[1]]);
        host.execute_late_locked(submitted, taken, order, queue, [0; 2]);
    }
}

#[cfg(test)]
mod tests {
    use super::{K_COPY, K_REFRESH, Summary, add_deferred_write, mark_setup_syncs, page_align, plan_bounds};

    #[test]
    fn joined_submissions_are_cut_only_for_an_idle_card() {
        use super::{Split, split_now};
        assert_eq!(split_now(Split::Always, false, false), Split::Always);
        assert_eq!(split_now(Split::Always, false, true), Split::Dry);
        assert_eq!(split_now(Split::Always, true, true), Split::Dry);
        assert_eq!(split_now(Split::Never, false, true), Split::Never);
    }

    #[test]
    fn the_cuts_setting_is_read_and_its_arm_goes_the_other_way() {
        use super::{Split, split_of, split_with};
        for (text, split) in [
            (None, Split::Always),
            (Some("1"), Split::Always),
            (Some(" 0 "), Split::Never),
            (Some("Dry"), Split::Dry),
        ] {
            assert_eq!(split_of(text), split, "{text:?}");
            assert_eq!(split_with(split, false), split);
        }
        assert_eq!(split_with(Split::Always, true), Split::Dry);
        assert_eq!(split_with(Split::Dry, true), Split::Always);
        assert_eq!(split_with(Split::Never, true), Split::Never);
    }

    #[test]
    fn safe_guards_keep_setup_syncs_in_the_prefix_and_count_deferred_writes() {
        let mut sums: Vec<Summary> = (0..4)
            .map(|_| Summary { weight: 32, ..Default::default() })
            .collect();
        mark_setup_syncs(&mut sums, [false, false, true, false]);
        assert_eq!(plan_bounds(&sums), [0, 3, 4]);
        let mut prefix = Summary { weight: 64, ..Default::default() };
        add_deferred_write(&mut prefix, 0x1000, 8);
        assert_eq!(prefix.writes, vec![(0, 0, 0x10000)]);
        add_deferred_write(&mut prefix, 0x2000, 0);
        assert_eq!(prefix.writes.len(), 1);
        let mut later = Summary { weight: 64, ..Default::default() };
        later.reads.push((0, 0x8000, 0x9000, K_COPY));
        assert_eq!(plan_bounds(&[prefix, later]), [0, 2]);
        assert!(!crate::list::has_setup_sync(std::ptr::null()));
    }

    #[test]
    fn an_early_cut_holds_later_lists_against_the_whole_first_part() {
        use super::{EarlyCut, Prefix};
        let cut = |write: usize| {
            let mut first = Summary { weight: 64, ..Default::default() };
            add_deferred_write(&mut first, write, 8);
            let mut prefix = Prefix::default();
            prefix.take(&[first], true);
            let list = std::ptr::without_provenance(16);
            let mut read = Summary { weight: 1, ..Default::default() };
            read.reads.push((0, 0x10000, 0x20000, K_COPY));
            (EarlyCut { prefix, line: Default::default(), later: vec![(list, read)] }, list)
        };
        let (open, list) = cut(0x10010);
        assert!(!open.closed(&[std::ptr::null(), list]));
        let (closed, list) = cut(0x30010);
        assert!(closed.closed(&[std::ptr::null(), list]));
    }

    #[test]
    fn splits_independent_heavy_lists_into_groups() {
        let sums: Vec<Summary> = (0..8)
            .map(|_| Summary { weight: 20, ..Default::default() })
            .collect();
        let bounds = plan_bounds(&sums);
        assert_eq!(bounds, vec![0, 4, 8]);
    }

    #[test]
    fn prefix_at_each_retry_includes_all_earlier_lists() {
        let mut sums: Vec<Summary> = (0..12)
            .map(|_| Summary { weight: 10, ..Default::default() })
            .collect();
        sums[0].reads.push((0, 10, 20, K_COPY));
        sums[6].title_writes.push((19, 21));
        sums[6].reads.push((0, 30, 40, K_COPY));
        sums[7].title_writes.push((29, 31));
        assert_eq!(plan_bounds(&sums), [0, 8, 12]);

        sums[1].writes.push((1, 50, 60));
        sums[8].reads.push((2, 55, 65, K_REFRESH));
        assert_eq!(plan_bounds(&sums), [0, 9, 12]);
        sums[9].run = true;
        assert_eq!(plan_bounds(&sums), [0, 12]);
    }

    #[test]
    fn refuses_cut_when_suffix_has_run_or_overlapping_write() {
        let mut sums: Vec<Summary> = (0..8)
            .map(|_| Summary { weight: 20, ..Default::default() })
            .collect();
        sums[7].run = true;
        assert_eq!(plan_bounds(&sums), vec![0, 8]);

        let mut sums2: Vec<Summary> = (0..4)
            .map(|_| Summary { weight: 32, ..Default::default() })
            .collect();
        let (ra, rb) = page_align(0x10_0000, 0x10_0100);
        let (wa, wb) = page_align(0x10_8000, 0x10_8100);
        sums2[0].reads.push((0, ra, rb, K_COPY));
        sums2[3].title_writes.push((wa, wb));
        assert_eq!(plan_bounds(&sums2), vec![0, 4]);

        let mut sums3: Vec<Summary> = (0..4)
            .map(|_| Summary { weight: 32, ..Default::default() })
            .collect();
        sums3[0].writes.push((0xAAA, 0x40000, 0x50000));
        sums3[3].reads.push((0xBBB, 0x40000, 0x50000, K_REFRESH));
        assert_eq!(plan_bounds(&sums3), vec![0, 4]);

        sums3[3].reads[0].0 = 0xAAA;
        assert!(plan_bounds(&sums3).len() > 2);

        let mut sums4: Vec<Summary> = (0..4)
            .map(|_| Summary { weight: 32, ..Default::default() })
            .collect();
        sums4[0].non_carded_refreshes.push(0xCCC);
        sums4[3].non_carded_refreshes.push(0xCCC);
        assert_eq!(plan_bounds(&sums4), vec![0, 4]);
    }

    #[test]
    fn grouped_refreshes_keep_multiplicity_and_separate_owners() {
        let mut sums = [Summary::default(), Summary::default()];
        sums[0].weight = 64;
        sums[1].weight = 64;
        sums[0].writes.push((7, 100, 200));
        sums[0].non_carded_refreshes.extend([9, 3, 9]);
        sums[1].reads.extend([(7, 120, 128, K_REFRESH), (5, 0, 100, K_REFRESH)]);
        assert_eq!(plan_bounds(&sums), [0, 1, 2]);
        sums[1].reads.push((7, 120, 128, K_REFRESH));
        assert_eq!(plan_bounds(&sums), [0, 2]);
        assert!(sums[1].reads.pop().is_some());
        sums[1].non_carded_refreshes.push(3);
        assert_eq!(plan_bounds(&sums), [0, 2]);
    }

    #[test]
    fn refuses_cut_when_disjoint_suffix_refreshes_envelope_covers_prefix_write() {
        let mut sums: Vec<Summary> = (0..3)
            .map(|_| Summary { weight: 32, ..Default::default() })
            .collect();
        sums[0].writes.push((0xAAA, 0x40000, 0x50000));
        sums[1].reads.push((0xAAA, 0x30000, 0x31000, K_REFRESH));
        sums[2].reads.push((0xAAA, 0x30000, 0x31000, K_REFRESH));
        sums[2].reads.push((0xAAA, 0x60000, 0x61000, K_REFRESH));

        let mut p1 = super::Prefix::default();
        p1.take(&sums[..1], true);
        assert!(!super::is_cut_safe(&p1, &sums[1..]));

        p1.take(&sums[1..2], true);
        assert!(!super::is_cut_safe(&p1, &sums[2..]));
        assert_eq!(plan_bounds(&sums), vec![0, 3]);

        let mut cross: Vec<Summary> = (0..2)
            .map(|_| Summary { weight: 64, ..Default::default() })
            .collect();
        cross[0].writes.push((0xAAA, 0x40000, 0x50000));
        cross[1].reads.push((0xBBB, 0x30000, 0x31000, K_REFRESH));
        cross[1].reads.push((0xBBB, 0x60000, 0x61000, K_REFRESH));
        assert_eq!(plan_bounds(&cross), vec![0, 2]);
    }
}
