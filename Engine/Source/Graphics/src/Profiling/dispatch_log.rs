use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::pipeline::host::HostPipeline;

const EVERY: Duration = Duration::from_secs(10);

struct Log {
    since: Instant,
    counts: HashMap<String, u64>,
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_DISPATCH_LOG").is_ok_and(|v| v.trim() == "1"))
}

pub(crate) fn note(p: &HostPipeline) {
    if !on() {
        return;
    }
    static LOG: Mutex<Option<Log>> = Mutex::new(None);
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let log = guard.get_or_insert_with(|| Log { since: Instant::now(), counts: HashMap::new() });
    for s in &p.stages {
        *log.counts.entry(s.shader.hash.clone()).or_default() += 1;
    }
    if log.since.elapsed() >= EVERY {
        tracing::info!("dispatch log: {} compute programs: {}", log.counts.len(), line(&log.counts));
        log.counts.clear();
        log.since = Instant::now();
    }
}

fn line(counts: &HashMap<String, u64>) -> String {
    let mut v: Vec<_> = counts.iter().collect();
    v.sort();
    v.iter().map(|(h, n)| format!("{h}:{n}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_line_is_sorted_by_hash() {
        let counts = [("bb".to_owned(), 2), ("aa".to_owned(), 5)].into_iter().collect();
        assert_eq!(super::line(&counts), "aa:5 bb:2");
    }
}
