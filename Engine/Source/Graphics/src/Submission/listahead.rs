use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::object::This;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LISTS_AHEAD");
        if on {
            tracing::info!("lists: what the next draws read is fetched ahead (LEILA_LISTS_AHEAD=1)");
        }
        on
    });
    configured != crate::flip::on_more(crate::flip::LISTS_AHEAD)
}

static DID: AtomicBool = AtomicBool::new(false);

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    (arm & crate::flip::LISTS_AHEAD != 0 && !DID.load(Relaxed)).then_some("no list was translated with something to fetch ahead")
}

pub(crate) const WORDS: usize = 64;

const LINE: usize = 64;
const MOST_LINES: usize = 8;

#[inline]
pub(crate) fn fetch<T: ?Sized>(at: *const T, bytes: usize) {
    if bytes == 0 {
        return;
    }
    let at = at.cast::<u8>();
    let first = at as usize / LINE;
    let last = (at as usize + bytes - 1) / LINE;
    for line in first..=last.min(first + MOST_LINES - 1) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            _mm_prefetch::<_MM_HINT_T0>((line * LINE) as *const i8);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = line;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Pipeline(usize, u8),
    Table(u64, u64),
}

const WAITING: usize = 16;
const RECENT: usize = 8;

pub(crate) struct Ahead {
    steps: [Step; WAITING],
    first: usize,
    count: usize,
    recent: [usize; RECENT],
    next: usize,
}

impl Ahead {
    pub(crate) fn new() -> Self {
        Self { steps: [Step::Table(0, 0); WAITING], first: 0, count: 0, recent: [0; RECENT], next: 0 }
    }

    #[inline]
    fn wait(&mut self, step: Step) {
        if self.count < WAITING {
            self.steps[(self.first + self.count) % WAITING] = step;
            self.count += 1;
        }
    }

    #[inline]
    pub(crate) fn pipeline(&mut self, this: This) {
        let p = this as usize;
        if p == 0 || self.recent.contains(&p) {
            return;
        }
        self.recent[self.next % RECENT] = p;
        self.next += 1;
        crate::pipeline::near(this, 0);
        self.wait(Step::Pipeline(p, 1));
    }

    #[inline]
    pub(crate) fn table(&mut self, handle: u64, layout: Option<u64>) {
        fetch(handle as *const u8, 4 * LINE);
        if let Some(layout) = layout.filter(|&l| l != 0) {
            fetch(layout as *const u8, LINE);
            self.wait(Step::Table(handle, layout));
        }
    }

    #[cfg(test)]
    pub(crate) fn waiting(&self) -> (Vec<usize>, Vec<(u64, u64)>) {
        let (mut pipelines, mut tables) = (Vec::new(), Vec::new());
        for i in 0..self.count {
            match self.steps[(self.first + i) % WAITING] {
                Step::Pipeline(p, _) => pipelines.push(p),
                Step::Table(handle, layout) => tables.push((handle, layout)),
            }
        }
        (pipelines, tables)
    }

    #[inline]
    pub(crate) fn step(&mut self) {
        for _ in 0..self.count.min(2) {
            let step = self.steps[self.first];
            self.first = (self.first + 1) % WAITING;
            self.count -= 1;
            match step {
                Step::Pipeline(p, n) => {
                    if crate::pipeline::near(p as This, n) {
                        self.wait(Step::Pipeline(p, n + 1));
                    }
                }
                Step::Table(handle, layout) => views(handle, crate::tablefill::size(layout)),
            }
            if !DID.load(Relaxed) {
                DID.store(true, Relaxed);
            }
        }
    }
}

#[inline]
fn views(handle: u64, count: u32) {
    for k in 0..u64::from(count).min(16).min(in_page(handle)) {
        if let Some(i) = crate::descriptor::ordinary_view(handle + k * 32) {
            crate::descriptor::stage::near(i);
        }
    }
}

#[inline]
fn in_page(handle: u64) -> u64 {
    (4096 - handle % 4096) / 32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_and_its_arm_says_why_it_did_nothing() {
        crate::host::alone_in_process::alone(module_path!(), "it_is_off_and_its_arm_says_why_it_did_nothing", &[("LEILA_LISTS_AHEAD", "0")], off_body);
    }

    fn off_body() {
        assert!(!on());
        assert_eq!(flip_idle(crate::flip::MESH_LEAN), None);
        assert!(flip_idle(crate::flip::LISTS_AHEAD).is_some_and(|why| !why.contains(';')));
    }

    #[test]
    fn any_address_may_be_asked_for() {
        for at in [0usize, 1, 0xdead_beef, usize::MAX / 2, usize::MAX - 4096] {
            fetch(at as *const u8, 1024);
        }
        fetch(std::ptr::null::<u8>(), 0);
    }

    #[test]
    fn steps_are_taken_in_order_and_one_too_many_is_left_out() {
        let mut a = Ahead::new();
        for n in 0..WAITING + 3 {
            a.wait(Step::Table(n as u64, 0));
        }
        assert_eq!(a.count, WAITING);
        assert_eq!((a.steps[a.first], a.steps[WAITING - 1]), (Step::Table(0, 0), Step::Table(15, 0)));
        a.count = 0;
        a.table(0x1000, None);
        a.table(0x1000, Some(0));
        a.pipeline(std::ptr::null());
        assert_eq!(a.count, 0);
        a.step();
    }

    #[test]
    fn records_past_the_page_are_left() {
        assert_eq!([0x1000, 0x1020, 0x1fe0, 0x1ff0].map(in_page), [128, 127, 1, 0]);
    }

    #[test]
    fn a_tables_records_are_read_within_its_size() {
        let mut layout = [0u8; 40];
        layout[8] = 3;
        let records = [[0u64; 4]; 3];
        let mut a = Ahead::new();
        a.table(records.as_ptr() as u64, Some(layout.as_ptr() as u64));
        assert_eq!(crate::tablefill::size(layout.as_ptr() as u64), 3);
        assert_eq!(a.count, 1);
        a.step();
        assert_eq!(a.count, 0);
    }
}
