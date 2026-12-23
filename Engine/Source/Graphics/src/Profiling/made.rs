use std::collections::HashMap;
use std::panic::Location;
use std::sync::Mutex;

type Site = (&'static str, &'static Location<'static>);

type Counts = HashMap<Site, (u64, u64)>;
static MADE: Mutex<Option<Counts>> = Mutex::new(None);

#[inline]
#[track_caller]
pub(crate) fn at(what: &'static str, bytes: u64) {
    let enabled = cfg!(feature = "diagnostics") || tracing::enabled!(tracing::Level::DEBUG);
    record(&MADE, enabled, what, bytes);
}

#[inline]
#[track_caller]
fn record(counts: &Mutex<Option<Counts>>, enabled: bool, what: &'static str, bytes: u64) {
    if !enabled {
        return;
    }
    let site = (what, Location::caller());
    let mut made = counts.lock().unwrap_or_else(|e| e.into_inner());
    let entry = made.get_or_insert_with(HashMap::new).entry(site).or_default();
    entry.0 += 1;
    entry.1 += bytes;
}

fn finish(counts: &Mutex<Option<Counts>>, enabled: bool) -> Option<Counts> {
    let made = counts.lock().unwrap_or_else(|e| e.into_inner()).take();
    enabled.then(|| made.unwrap_or_default())
}

pub(crate) fn log(frames: f64) {
    let Some(made) = finish(&MADE, tracing::enabled!(tracing::Level::DEBUG)) else { return };
    let mut sites: Vec<(Site, (u64, u64))> = made.into_iter().collect();
    sites.sort_by_key(|&(_, (n, _))| std::cmp::Reverse(n));
    let all: u64 = sites.iter().map(|s| s.1.0).sum();
    let bytes: u64 = sites.iter().map(|s| s.1.1).sum();
    let short = |l: &Location| {
        let file = l.file().rsplit(['/', '\\']).next().unwrap_or("?").to_owned();
        format!("{file}:{}", l.line())
    };
    let said: Vec<String> = sites
        .iter()
        .take(16)
        .map(|((what, at), (n, b))| {
            format!("{what} at {} {:.2} ({:.0} KiB each)", short(at), *n as f64 / frames, *b as f64 / (*n).max(1) as f64 / 1024.0)
        })
        .collect();
    let [placed, given, retried, heaps, released] = crate::heaps::counts();
    tracing::debug!(
        "host objects made a frame: {:.1} ({:.2} MB) at {} places: {}; buffers placed in heaps of ours since the start: \
         {placed} ({given} given back, {retried} retried after a refused piece tag), in {heaps} heaps ({released} released since the start)",
        all as f64 / frames,
        bytes as f64 / frames / 1e6,
        sites.len(),
        said.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_sites_stay_unallocated_and_filtered_reports_end_the_interval() {
        let counts = Mutex::new(None);
        for _ in 0..4096 {
            record(&counts, false, "texture", 4096);
        }
        assert!(counts.lock().unwrap().is_none());
        record(&counts, true, "old buffer", 8192);
        assert!(finish(&counts, false).is_none());
        assert!(counts.lock().unwrap().is_none());
        for _ in 0..3 {
            record(&counts, true, "buffer", 64);
        }
        let report = finish(&counts, true).unwrap();
        assert_eq!(report.len(), 1);
        let (&(what, _), &totals) = report.iter().next().unwrap();
        assert_eq!((what, totals), ("buffer", (3, 192)));
        assert!(finish(&counts, true).unwrap().is_empty());
    }
}
