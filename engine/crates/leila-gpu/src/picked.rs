use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::host::HostList;
use crate::shadow::Shadow;

pub(crate) fn on() -> bool {
    stage() > 0
}

fn stage() -> u8 {
    static STAGE: OnceLock<u8> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("LEILA_PICKED_WRITES").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

pub(crate) fn lands() -> bool {
    stage() > 1
}

fn slice() -> u64 {
    static SLICE: OnceLock<u64> = OnceLock::new();
    *SLICE.get_or_init(|| {
        let mb = std::env::var("LEILA_PICKED_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        mb.unwrap_or(32) << 20
    })
}

const KEY: usize = usize::MAX - 0x7a;

pub(crate) fn runs_in(list: &HostList) {
    list.first_use(KEY);
}

const UNKNOWN: u8 = 0;
const ASKED: u8 = 1;
const NO: u8 = 2;
const YES: u8 = 3;

pub(crate) fn picks(shader: &Arc<crate::pipeline::Shader>, known: &AtomicU8) -> bool {
    match known.load(Relaxed) {
        YES => true,
        UNKNOWN => {
            if known.compare_exchange(UNKNOWN, ASKED, Relaxed, Relaxed).is_ok() {
                ask(shader.clone());
            }
            false
        }
        _ => false,
    }
}

fn ask(shader: Arc<crate::pipeline::Shader>) {
    use std::sync::mpsc::{Sender, channel};
    static ASKS: OnceLock<Mutex<Sender<Arc<crate::pipeline::Shader>>>> = OnceLock::new();
    let asks = ASKS.get_or_init(|| {
        let (send, asks) = channel::<Arc<crate::pipeline::Shader>>();
        let _ = std::thread::Builder::new().name("leila-picked".into()).spawn(move || {
            crate::cores::keep_off_the_frames_cores("leila-picked");
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            for shader in asks {
                let yes = shader.programs().is_none_or(|all| all.iter().any(stores_picked));
                if yes {
                    tracing::info!(hash = %shader.hash, "a shader stores through views it picks from the heap (LEILA_PICKED_WRITES=1)");
                }
                if let Some(t) = shader.translated() {
                    t.picks.store(if yes { YES } else { NO }, Relaxed);
                }
            }
        });
        Mutex::new(send)
    });
    let _ = asks.lock().unwrap_or_else(|e| e.into_inner()).send(shader);
}

fn stores_picked(program: &leila_shader::NativeProgram) -> bool {
    use leila_shader::HwStage;
    use leila_shader::gfx10::Fields;
    use leila_shader::native::RootType;
    use leila_shader::resource::{Role, Source};
    if !matches!(program.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms) {
        return false;
    }
    let heap = |param: usize| program.layout.get(param).is_some_and(|p| p.root == RootType::ResourceHeap);
    if !(0..program.layout.len()).any(heap) {
        return false;
    }
    let Ok(p) = leila_shader::spill::build(program) else {
        return true;
    };
    let plain = leila_shader::resource::track(&p, &program.layout, program.stage, None);
    let res = plain.or_else(|_| {
        let st = leila_shader::structure::structure(&p);
        leila_shader::resource::track(&p, &program.layout, program.stage, st.as_ref().ok())
    });
    let Ok(res) = res else {
        return true;
    };
    res.descriptors.iter().filter(|d| d.role == Role::Resource).any(|d| {
        let inst = &p.blocks[d.site.0].insts[d.site.1];
        let stores = matches!(inst.fields, Fields::Buffer { .. }) && (inst.name().contains("store") || inst.name().contains("atomic"));
        stores
            && d.source.leaves().into_iter().any(|s| match s {
                Source::Loaded { load, .. } | Source::Fetched { load, .. } => res
                    .scalar
                    .iter()
                    .find(|(site, _)| site == load)
                    .is_some_and(|(_, a)| heap(a.param) || a.dynamic.is_some()),
                _ => false,
            })
    })
}

struct Shown {
    copy: Weak<Shadow>,
    from: u64,
    to: u64,
}

#[derive(Default)]
struct State {
    shown: BTreeMap<u64, Shown>,
    found: BTreeSet<u64>,
    next: (u64, u64),
    frame: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

impl State {
    fn turn(&mut self, most: u64) -> Vec<(u64, u64, u64)> {
        let mut out: Vec<(u64, u64, u64)> = Vec::new();
        let mut left = most;
        for _ in 0..=self.shown.len() {
            let (copy, offset) = self.next;
            let Some((&id, s)) = self.shown.range(copy..).next().or_else(|| self.shown.iter().next()) else {
                break;
            };
            let offset = if id == copy { offset } else { 0 };
            let len = s.to - s.from;
            let n = len.saturating_sub(offset).min(left);
            if n > 0 && !self.found.contains(&id) {
                if out.iter().any(|r| r.0 == id) {
                    break;
                }
                out.push((id, s.from + offset, n));
                left -= n;
                if offset + n < len {
                    self.next = (id, offset + n);
                    break;
                }
            }
            self.next = (id + 1, 0);
            if left == 0 {
                break;
            }
        }
        out
    }
}

pub(crate) fn shown(views: Vec<(Arc<Shadow>, u64, u64)>, all: bool) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.get_or_insert_with(State::default);
    if all {
        state.shown.clear();
    }
    for (copy, from, to) in views.into_iter().filter(|v| v.0.carded() && v.1 < v.2) {
        let e = state.shown.entry(copy.id()).or_insert_with(|| Shown {
            copy: Arc::downgrade(&copy),
            from,
            to,
        });
        (e.from, e.to) = (e.from.min(from), e.to.max(to));
    }
}

pub(crate) type Range = (Arc<Shadow>, usize, usize);

#[derive(Default)]
pub(crate) struct Ranges {
    pub(crate) written: Vec<Range>,
    pub(crate) looked: Vec<Range>,
}

pub(crate) fn declare(runs: &[&HostList]) -> Ranges {
    if !on() || !runs.iter().any(|list| list.used(KEY)) {
        return Ranges::default();
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = state.as_mut() else {
        return Ranges::default();
    };
    let frame = crate::frame::current();
    let written: Vec<(u64, u64, u64)> =
        state.found.iter().filter_map(|id| state.shown.get(id).map(|s| (*id, s.from, s.to - s.from))).collect();
    let mut looked = Vec::new();
    if state.frame != frame {
        state.frame = frame;
        looked = state.turn(slice());
    }
    let of = |ranges: Vec<(u64, u64, u64)>, count: usize| -> Vec<Range> {
        COUNTS[count].fetch_add(ranges.iter().map(|r| r.2).sum(), Relaxed);
        ranges
            .into_iter()
            .filter_map(|(id, at, len)| Some((state.shown.get(&id)?.copy.upgrade()?, at as usize, len as usize)))
            .collect()
    };
    Ranges { written: of(written, 0), looked: of(looked, 1) }
}

pub(crate) fn found(copy: &Arc<Shadow>, at: usize) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.get_or_insert_with(State::default).found.insert(copy.id()) {
        let (start, len) = copy.span();
        tracing::info!(
            "a buffer is written through views picked from the heap: {start:#x}+{len:#x} (first seen at +{at:#x}; LEILA_PICKED_WRITES=1): \
             declared with every submission that may write it from here on"
        );
    }
}

static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let [declared, looked] = [0, 1].map(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames / (1 << 20) as f64);
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (shown, found) = state.as_ref().map_or((0, 0), |s| (s.shown.len(), s.found.len()));
    tracing::info!(
        "views picked from the heap, per frame (LEILA_PICKED_WRITES=1): {declared:.1} MB declared for them, {looked:.1} MB \
         looked at in turn; unordered views of {shown} buffers on the card, {found} of them found written"
    );
}

pub(crate) fn with(mut back: Vec<(Arc<Shadow>, Vec<(usize, usize)>)>, picked: &[Range]) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    for (copy, at, len) in picked {
        let range = (*at, *at + *len);
        match back.iter_mut().find(|b| Arc::ptr_eq(&b.0, copy)) {
            Some((_, ranges)) if ranges.contains(&range) => {}
            Some((_, ranges)) => ranges.push(range),
            None => back.push((copy.clone(), vec![range])),
        }
    }
    back
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(sizes: &[u64]) -> State {
        let mut state = State::default();
        for (i, &n) in sizes.iter().enumerate() {
            let from = (i as u64 + 1) << 32;
            state.shown.insert(i as u64 * 3 + 2, Shown { copy: Weak::new(), from, to: from + n });
        }
        state
    }

    #[test]
    fn all_buffers_are_looked_at_in_turn() {
        let sizes = [100u64, 7, 1000, 1, 350];
        let total: u64 = sizes.iter().sum();
        for most in [1u64, 10, 99, 350, 1000, 5000] {
            let mut s = state(&sizes);
            let mut seen = std::collections::BTreeMap::<u64, u64>::new();
            let turns = total.div_ceil(most) + sizes.len() as u64 + 1;
            for _ in 0..turns {
                let turn = s.turn(most);
                assert!(turn.iter().map(|r| r.2).sum::<u64>() <= most);
                for (id, at, n) in turn {
                    let from = s.shown[&id].from;
                    for b in at - from..at - from + n.min(2000) {
                        *seen.entry(id << 32 | b).or_default() += 1;
                    }
                }
            }
            assert_eq!(seen.len() as u64, total, "slices of {most}");
        }
    }

    #[test]
    fn what_was_found_has_no_turn() {
        let mut s = state(&[64, 64, 64]);
        s.found.insert(5);
        let turn = s.turn(1000);
        assert_eq!(turn.iter().map(|r| r.0).collect::<Vec<_>>(), [2, 8]);
        assert!(state(&[]).turn(10).is_empty());
        let mut all = state(&[64]);
        all.found.insert(2);
        assert!(all.turn(10).is_empty());
    }
}
