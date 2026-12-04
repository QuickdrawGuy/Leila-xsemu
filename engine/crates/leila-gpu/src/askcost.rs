#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cost {
    pub call: f64,
    pub page: f64,
    pub found: f64,
    pub density: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Model {
    n: f64,
    p: f64,
    f: f64,
    pp: f64,
    pf: f64,
    ff: f64,
    t: f64,
    tp: f64,
    tf: f64,
    samples: u64,
}

const DECAY: f64 = 1.0 - 1.0 / 2048.0;

pub(crate) const WARM: u64 = 256;

pub(crate) const DEFAULT: Cost = Cost { call: 40_000.0, page: 100.0, found: 1_400.0, density: 0.0 };

impl Model {
    pub(crate) const fn new() -> Model {
        Model { n: 0.0, p: 0.0, f: 0.0, pp: 0.0, pf: 0.0, ff: 0.0, t: 0.0, tp: 0.0, tf: 0.0, samples: 0 }
    }

    pub(crate) fn sample(&mut self, pages: u64, found: u64, ns: u64) {
        let (p, f, t) = (pages as f64, found as f64, ns as f64);
        let d = DECAY;
        self.n = self.n * d + 1.0;
        self.p = self.p * d + p;
        self.f = self.f * d + f;
        self.pp = self.pp * d + p * p;
        self.pf = self.pf * d + p * f;
        self.ff = self.ff * d + f * f;
        self.t = self.t * d + t;
        self.tp = self.tp * d + t * p;
        self.tf = self.tf * d + t * f;
        self.samples += 1;
    }

    pub(crate) fn samples(&self) -> u64 {
        self.samples
    }

    pub(crate) fn cost(&self) -> Cost {
        if self.samples < WARM || self.n <= 0.0 {
            return DEFAULT;
        }
        let density = if self.p > 0.0 { self.f / self.p } else { 0.0 };
        let m = [[self.n, self.p, self.f], [self.p, self.pp, self.pf], [self.f, self.pf, self.ff]];
        let r = [self.t, self.tp, self.tf];
        let det = det3(m);
        let fallback = Cost { density, ..DEFAULT };
        if !det.is_finite() || det.abs() < 1e-9 * (self.n * self.pp * self.ff).abs().max(1e-30) {
            return Cost { call: (self.t / self.n).clamp(1_000.0, 2_000_000.0), ..fallback };
        }
        let solve = |col: usize| {
            let mut mm = m;
            for (row, value) in mm.iter_mut().zip(r) {
                row[col] = value;
            }
            det3(mm) / det
        };
        let (call, page, found) = (solve(0), solve(1), solve(2));
        if !(call.is_finite() && page.is_finite() && found.is_finite()) {
            return fallback;
        }
        Cost {
            call: call.clamp(1_000.0, 2_000_000.0),
            page: page.clamp(0.0, 50_000.0),
            found: found.clamp(0.0, 50_000.0),
            density,
        }
    }
}

fn det3(m: [[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

impl Cost {
    pub(crate) fn gap(&self, most: usize) -> usize {
        let per_page = self.page + self.found * self.density;
        if per_page <= 0.0 {
            return most;
        }
        let gap = (self.call / per_page).floor();
        if gap >= most as f64 { most } else { gap.max(0.0) as usize }
    }
}

static MODEL: std::sync::Mutex<Model> = std::sync::Mutex::new(Model::new());

static GAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_ASK_JOIN_COST").is_some_and(|v| v == "1");
        if on {
            tracing::info!("write-watch askings joined over the gap their measured cost gives (LEILA_ASK_JOIN_COST=1)");
        }
        on
    })
}

pub(crate) const MOST: usize = (8 << 20) / (64 << 10);

pub(crate) fn sample(pages: u64, found: u64, ns: u64) {
    if !on() {
        return;
    }
    let mut model = MODEL.lock().unwrap_or_else(|e| e.into_inner());
    model.sample(pages, found, ns);
    if model.samples() >= WARM && model.samples().is_multiple_of(64) {
        GAP.store(model.cost().gap(MOST), std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn gap(fixed: usize) -> usize {
    if !on() {
        return fixed;
    }
    match GAP.load(std::sync::atomic::Ordering::Relaxed) {
        usize::MAX => fixed,
        gap => gap,
    }
}

pub(crate) fn now() -> (Cost, u64) {
    let model = MODEL.lock().unwrap_or_else(|e| e.into_inner());
    (model.cost(), model.samples())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fit_finds_the_three_parts_of_an_askings_cost() {
        let mut model = Model::new();
        for i in 0..4000u64 {
            let pages = 1 + (i * 37) % 300;
            let found = (i * 13) % 50;
            let ns = 30_000 + 200 * pages + 1_500 * found;
            model.sample(pages, found, ns);
        }
        let cost = model.cost();
        assert!((cost.call - 30_000.0).abs() < 50.0, "{cost:?}");
        assert!((cost.page - 200.0).abs() < 1.0, "{cost:?}");
        assert!((cost.found - 1_500.0).abs() < 2.0, "{cost:?}");
    }

    #[test]
    fn before_enough_askings_the_defaults_stand() {
        let mut model = Model::new();
        for _ in 0..WARM - 1 {
            model.sample(10, 1, 50_000);
        }
        assert_eq!(model.cost(), DEFAULT);
    }

    #[test]
    fn alike_askings_give_their_mean_as_the_call() {
        let mut model = Model::new();
        for _ in 0..1000 {
            model.sample(4, 0, 60_000);
        }
        let cost = model.cost();
        assert!((cost.call - 60_000.0).abs() < 1.0, "{cost:?}");
    }

    #[test]
    fn the_gap_is_where_the_walk_costs_a_call() {
        let cost = Cost { call: 40_000.0, page: 100.0, found: 1_400.0, density: 0.02 };
        assert_eq!(cost.gap(10_000), 312);
        assert_eq!(cost.gap(128), 128);
        let dear = Cost { call: 1_000.0, page: 5_000.0, found: 0.0, density: 0.0 };
        assert_eq!(dear.gap(128), 0);
        let free = Cost { call: 1_000.0, page: 0.0, found: 0.0, density: 0.0 };
        assert_eq!(free.gap(128), 128);
    }

    #[test]
    fn a_dear_reset_shortens_the_gap_in_written_memory() {
        let clean = Cost { call: 40_000.0, page: 100.0, found: 1_400.0, density: 0.0 };
        let written = Cost { density: 1.0, ..clean };
        assert!(written.gap(10_000) < clean.gap(10_000) / 10);
    }
}
