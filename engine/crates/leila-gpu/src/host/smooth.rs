use std::collections::VecDeque;
use std::time::Instant;

const RECENT: usize = 120;
const HITCH_TIMES: f32 = 2.0;
const HITCH_MS: f32 = 50.0;
const PAUSE_MS: f32 = 150.0;
const EVENTS: usize = 10;

pub(super) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        crate::toggled!("LEILA_SMOOTHNESS")
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        crate::asked_for!("LEILA_SMOOTHNESS")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub present: u32,
    pub present_refresh: u32,
    pub sync_refresh: u32,
    pub sync_qpc: i64,
}

pub(super) struct Smoothness {
    qpc_hz: f64,
    first: Option<Instant>,
    since: Option<Instant>,
    last: Option<Instant>,
    last_frame: Option<u64>,
    last_gap: Option<f32>,
    recent: VecDeque<f32>,
    last_count: Option<u32>,
    last_shown: Option<Shown>,
    w: Window,
}

#[derive(Default)]
struct Window {
    presents: u32,
    title_frames: u32,
    repeated: u32,
    gaps: Vec<(f32, f64)>,
    delta_sum: f64,
    deltas: u32,
    counts: Option<(u32, u32)>,
    display: bool,
    updates: u32,
    held: u32,
    dropped: u32,
    display_longest: f64,
    ticks: i64,
    refreshes: u32,
}

impl Smoothness {
    pub(super) fn new(qpc_hz: i64) -> Self {
        Self {
            qpc_hz: qpc_hz.max(1) as f64,
            first: None,
            since: None,
            last: None,
            last_frame: None,
            last_gap: None,
            recent: VecDeque::with_capacity(RECENT),
            last_count: None,
            last_shown: None,
            w: Window::default(),
        }
    }

    pub(super) fn present(&mut self, at: Instant, frame: u64, count: Option<u32>, shown: Option<Shown>, tearing: bool) -> Option<String> {
        let first = *self.first.get_or_insert(at);
        let since = *self.since.get_or_insert(at);
        let w = &mut self.w;
        w.presents += 1;
        if self.last_frame == Some(frame) {
            w.repeated += 1;
        } else {
            w.title_frames += 1;
        }
        self.last_frame = Some(frame);
        if let Some(last) = self.last.replace(at) {
            let gap = at.saturating_duration_since(last).as_secs_f32() * 1000.0;
            w.gaps.push((gap, at.saturating_duration_since(first).as_secs_f64()));
            if let Some(before) = self.last_gap.replace(gap) {
                w.delta_sum += f64::from((gap - before).abs());
                w.deltas += 1;
            }
            if self.recent.len() == RECENT {
                self.recent.pop_front();
            }
            self.recent.push_back(gap);
        }
        if let Some(count) = count {
            w.counts = Some(w.counts.map_or((count, count), |(from, _)| (from, count)));
            self.last_count = Some(count);
        }
        if let Some(s) = shown.filter(|s| s.sync_qpc != 0) {
            if let Some(before) = self.last_shown {
                w.display = true;
                let refreshes = s.sync_refresh.wrapping_sub(before.sync_refresh);
                if refreshes > 0 && refreshes < 1 << 20 {
                    w.ticks += s.sync_qpc - before.sync_qpc;
                    w.refreshes += refreshes;
                }
                let presents = s.present.wrapping_sub(before.present);
                let advanced = s.present_refresh.wrapping_sub(before.present_refresh);
                if presents > 0 && presents < 1 << 20 && advanced < 1 << 20 {
                    w.updates += 1;
                    w.held += advanced.saturating_sub(presents);
                    if !tearing {
                        w.dropped += presents.saturating_sub(advanced);
                    }
                    w.display_longest = w.display_longest.max(f64::from(advanced));
                }
            }
            self.last_shown = Some(s);
        }
        if at.saturating_duration_since(since).as_secs_f64() < 1.0 {
            return None;
        }
        self.since = Some(at);
        let w = std::mem::take(&mut self.w);
        let t = at.saturating_duration_since(first).as_secs_f64();
        Some(self.line(t, w))
    }

    fn line(&self, t: f64, w: Window) -> String {
        let median = median(&self.recent);
        let mut hitches = 0;
        let mut pauses = 0;
        let mut longest = 0.0f32;
        let mut events = Vec::new();
        for &(gap, at) in &w.gaps {
            longest = longest.max(gap);
            let pause = gap > PAUSE_MS;
            let hitch = gap > HITCH_MS && gap > HITCH_TIMES * median;
            pauses += u32::from(pause);
            hitches += u32::from(hitch);
            if (pause || hitch) && events.len() < EVENTS {
                events.push(format!("{at:.3}:{gap:.1}:{}", if pause { 'p' } else { 'h' }));
            }
        }
        let variability = if w.deltas > 0 { w.delta_sum / f64::from(w.deltas) } else { 0.0 };
        let generated = w
            .counts
            .map_or_else(|| "-".to_owned(), |(from, to)| (i64::from(to.wrapping_sub(from)) - i64::from(w.presents.saturating_sub(1))).max(0).to_string());
        let display = if w.display && w.refreshes > 0 {
            let period = w.ticks as f64 / self.qpc_hz * 1000.0 / f64::from(w.refreshes);
            format!(
                "display=dxgi updates={} display_longest_ms={:.1} held={} dropped={} refresh_ms={period:.2}",
                w.updates,
                w.display_longest * period,
                w.held,
                w.dropped
            )
        } else {
            "display=none updates=- display_longest_ms=- held=- dropped=- refresh_ms=-".to_owned()
        };
        format!(
            "smoothness: t={t:.3} presents={} title_frames={} repeated={} generated={generated} median_ms={median:.1} \
             longest_ms={longest:.1} hitches={hitches} pauses={pauses} var_ms={variability:.2} {display} events={}",
            w.presents,
            w.title_frames,
            w.repeated,
            if events.is_empty() { "-".to_owned() } else { events.join(",") }
        )
    }
}

fn median(values: &VecDeque<f32>) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f32> = values.iter().copied().collect();
    sorted.sort_unstable_by(f32::total_cmp);
    sorted[sorted.len() / 2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn run(s: &mut Smoothness, start: Instant, gaps: &[f32]) -> Vec<String> {
        let mut at = start;
        let mut lines = Vec::new();
        for (i, gap) in gaps.iter().enumerate() {
            at += Duration::from_secs_f32(gap / 1000.0);
            lines.extend(s.present(at, i as u64, None, None, false));
        }
        lines
    }

    fn field<'a>(line: &'a str, name: &str) -> &'a str {
        line.split_whitespace()
            .find_map(|kv| kv.strip_prefix(name).and_then(|v| v.strip_prefix('=')))
            .unwrap_or_else(|| panic!("no {name} in {line}"))
    }

    #[test]
    fn an_even_second_has_no_hitches() {
        let mut s = Smoothness::new(10_000_000);
        let lines = run(&mut s, Instant::now(), &[16.7; 70]);
        assert_eq!(lines.len(), 1);
        assert_eq!(field(&lines[0], "hitches"), "0");
        assert_eq!(field(&lines[0], "pauses"), "0");
        assert_eq!(field(&lines[0], "var_ms"), "0.00");
        assert_eq!(field(&lines[0], "events"), "-");
        assert_eq!(field(&lines[0], "display"), "none");
    }

    #[test]
    fn a_long_gap_is_a_pause_and_a_hitch() {
        let mut s = Smoothness::new(10_000_000);
        let mut gaps = vec![16.7; 40];
        gaps.push(200.0);
        gaps.extend([16.7; 30]);
        let lines = run(&mut s, Instant::now(), &gaps);
        assert_eq!(field(&lines[0], "pauses"), "1");
        assert_eq!(field(&lines[0], "hitches"), "1");
        assert!(field(&lines[0], "events").ends_with(":200.0:p"), "{}", lines[0]);
        assert_eq!(field(&lines[0], "longest_ms"), "200.0");
    }

    #[test]
    fn a_gap_of_twice_a_slow_median_under_50_ms_is_no_hitch() {
        let mut s = Smoothness::new(10_000_000);
        let mut gaps = vec![20.0; 40];
        gaps.push(45.0);
        gaps.extend([20.0; 20]);
        let lines = run(&mut s, Instant::now(), &gaps);
        assert_eq!(field(&lines[0], "hitches"), "0");
    }

    #[test]
    fn uneven_frames_vary() {
        let mut s = Smoothness::new(10_000_000);
        let gaps: Vec<f32> = (0..60).map(|i| if i % 2 == 0 { 10.0 } else { 30.0 }).collect();
        let lines = run(&mut s, Instant::now(), &gaps);
        let var: f64 = field(&lines[0], "var_ms").parse().unwrap();
        assert!((var - 20.0).abs() < 0.1, "{var}");
    }

    #[test]
    fn the_same_title_frame_twice_is_repeated() {
        let mut s = Smoothness::new(10_000_000);
        let start = Instant::now();
        let mut line = None;
        for i in 0..80u64 {
            let at = start + Duration::from_millis(16 * (i + 1));
            line = line.or(s.present(at, i / 2, None, None, false));
        }
        let line = line.unwrap();
        assert_eq!(field(&line, "repeated"), field(&line, "title_frames"));
    }

    #[test]
    fn display_statistics_give_held_dropped_and_the_refresh() {
        let hz = 1_000_000i64;
        let mut s = Smoothness::new(hz);
        let start = Instant::now();
        let mut line = None;
        let (mut present, mut refresh) = (0u32, 100u32);
        for i in 0..70u32 {
            let at = start + Duration::from_millis(u64::from(16 * (i + 1)));
            if i < 20 {
                present += 2;
                refresh += 1;
            } else {
                present += 1;
                refresh += 3;
            }
            let shown = Shown {
                present,
                present_refresh: refresh,
                sync_refresh: refresh,
                sync_qpc: i64::from(refresh) * hz / 60,
            };
            line = line.or(s.present(at, u64::from(i), Some(present), Some(shown), false));
        }
        let line = line.unwrap();
        assert_eq!(field(&line, "display"), "dxgi");
        assert_eq!(field(&line, "dropped"), "19");
        let refresh_ms: f64 = field(&line, "refresh_ms").parse().unwrap();
        assert!((refresh_ms - 16.67).abs() < 0.05, "{refresh_ms}");
        let longest: f64 = field(&line, "display_longest_ms").parse().unwrap();
        assert!((longest - 50.0).abs() < 0.1, "{longest}");
        assert!(field(&line, "held").parse::<u32>().unwrap() >= 2);
        assert!(field(&line, "generated").parse::<u32>().unwrap() >= 19);
    }
}
