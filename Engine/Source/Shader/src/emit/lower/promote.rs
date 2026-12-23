use super::{Attr, Bin, HwStage, Lower, Reg, RootType, Site, Source, V};
use crate::emit::{HostShader, UserData};
use crate::gfx10::{Fields, NULL, Operand};
use crate::{ResourceType, ShaderError};
use std::cell::RefCell;
use std::collections::BTreeMap;
pub mod wide_views;

const FIRST: u8 = 160;
const COUNT: u8 = 16;
const WORD: u32 = 0x140;
const SAMPLER: u32 = 0x160;
const RANGE: u32 = 0x190;
const SAMPLER_FIRST: u8 = 144;

pub fn gi_raw_enabled() -> bool {
    on("LEILA_GI_RAW")
}

pub fn gi_raw_binding(n: usize) -> Option<(u8, RootType)> {
    let n = u8::try_from(n).ok()?;
    (n < COUNT).then(|| (FIRST + n, RootType::Other(WORD + u32::from(n))))
}

#[test]
fn gi_raw_words_resolve_to_their_own_srv() {
    for i in 0..16 {
        let (reg, root) = gi_raw_binding(i).unwrap();
        let u = UserData { root, index: 8 + i as u32, slot: 1, dword: 0 };
        assert_eq!(view(&u), Some(160 + i as u8));
        assert_eq!(reg, view(&u).unwrap());
        assert!(register(reg));
    }
    assert!(gi_raw_binding(16).is_none());
}

pub fn sampler_register(slot: u8) -> bool {
    (SAMPLER_FIRST..SAMPLER_FIRST + COUNT).contains(&slot)
}

pub fn sampler_range(u: &UserData) -> Option<u8> {
    let RootType::Other(k) = u.root else { return None };
    let n = k.checked_sub(RANGE)?;
    (n < u32::from(COUNT)).then(|| SAMPLER_FIRST + n as u8)
}
const TEXTURE: u32 = 0x180;
const TYPED: u8 = 224;

pub fn typed(slot: u8) -> bool {
    (TYPED..TYPED + COUNT).contains(&slot)
}

pub fn register(slot: u8) -> bool {
    (FIRST..FIRST + COUNT).contains(&slot) || typed(slot)
}

pub fn view(u: &UserData) -> Option<u8> {
    let RootType::Other(k) = u.root else { return None };
    if (TEXTURE..TEXTURE + u32::from(COUNT)).contains(&k) {
        return Some(TYPED + (k - TEXTURE) as u8);
    }
    let n = k.checked_sub(WORD)?;
    (n < u32::from(COUNT)).then(|| FIRST + n as u8)
}

pub fn sampler(u: &UserData) -> bool {
    u.root == RootType::Other(SAMPLER) || sampler_range(u).is_some()
}

const CBV_ROW: u32 = 0x1a0;

pub fn cbv_index(u: &UserData) -> Option<usize> {
    let RootType::Other(kind) = u.root else { return None };
    let n = kind.checked_sub(CBV_ROW)?;
    (n < u32::from(COUNT)).then_some(n as usize)
}

pub fn cbv_enabled() -> bool {
    on("LEILA_PROMOTE_CBV")
}

pub fn used(s: &HostShader) -> bool {
    s.user_data.iter().any(|u| direct(u).is_some() || bundle(u).is_some() || cbv_index(u).is_some() || sampler(u) || view(u).is_some())
}

fn on(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| v == "1")
}

fn direct_enabled() -> bool {
    on("LEILA_BIND_DIRECT")
}

pub fn bundle_enabled() -> bool {
    !direct_enabled() && on("LEILA_BIND_BUNDLE")
}

pub fn enabled() -> bool {
    direct_enabled() || bundle_enabled() || cbv_enabled() || on("LEILA_PROMOTE_TABLES") || on("LEILA_PROMOTE_RAW") || on("LEILA_PROMOTE_TYPED") || on("LEILA_PROMOTE_SAMPLERS")
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Key(u8, u32, bool);

#[derive(Default)]
struct Score {
    cbv: u32,
    reads: u32,
    raw: u32,
    texture: u32,
    image: u32,
    sampler: [u32; 2],
}

#[derive(Default)]
struct Survey {
    first: u32,
    scores: BTreeMap<Key, Score>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Mode { Word, Raw, Texture, Image, Sampler(bool) }

type Plan = BTreeMap<Key, (u8, Mode)>;

impl Survey {
    fn plan(self, budget: u32, tables: bool, raw: bool, typed: bool, samplers: bool) -> Plan {
        let mut candidates = Vec::new();
        for (key, score) in self.scores {
            let (bind, weight) = if samplers && score.sampler != [0, 0] {
                let cmp = score.sampler[1] > score.sampler[0];
                (Mode::Sampler(cmp), score.sampler[usize::from(cmp)])
            } else if raw && score.raw > 0 {
                (Mode::Raw, score.raw)
            } else if typed && score.texture > 0 && score.image == 0 {
                (Mode::Texture, score.texture)
            } else if typed && score.image > 0 && score.texture == 0 {
                (Mode::Image, score.image)
            } else {
                (Mode::Word, 0)
            };
            if !tables && bind == Mode::Word {
                continue;
            }
            let reads = score.reads * if key.2 { 1 } else { 3 };
            let priority = if bind != Mode::Word { reads + weight } else { 2 * reads };
            candidates.push((std::cmp::Reverse(priority), key, bind));
        }
        candidates.sort_unstable();
        let mut plan = Plan::new();
        let mut ranges = 0;
        for (_, key, bind) in candidates {
            let n = plan.len() as u8;
            let words = (self.first + u32::from(n) + 1).next_multiple_of(4);
            if n == COUNT || words + ranges > budget {
                break;
            }
            let direct = bind != Mode::Word && words + ranges < budget;
            if direct || tables {
                plan.insert(key, (n, if direct { bind } else { Mode::Word }));
                ranges += u32::from(direct);
            }
        }
        plan
    }
}

pub const BUNDLE_FIRST: u8 = 64;
const WIDTH: usize = 64;
const BUNDLE: u32 = 0x200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class { Raw, Texture, Image, Sampler, HeapSampler }

impl Class {
    pub fn is_sampler(self) -> bool {
        matches!(self, Self::Sampler | Self::HeapSampler)
    }
}

pub fn bundle(u: &UserData) -> Option<(Class, u8)> {
    let RootType::Other(k) = u.root else { return None };
    let n = k.checked_sub(BUNDLE)?;
    let class = match n / 64 {
        0 => Class::Raw,
        1 => Class::Texture,
        2 => Class::Image,
        3 => Class::Sampler,
        4 => Class::HeapSampler,
        _ => return None,
    };
    Some((class, BUNDLE_FIRST + (n % 64) as u8))
}

const DIRECT: u32 = 0x380;

pub fn direct(u: &UserData) -> Option<(Class, u8)> {
    let RootType::Other(k) = u.root else { return None };
    let n = k.checked_sub(DIRECT)?;
    let class = match n / 64 {
        0 => Class::Raw,
        1 => Class::Texture,
        2 => Class::Image,
        _ => return None,
    };
    Some((class, BUNDLE_FIRST + (n % 64) as u8))
}

const BASE: u32 = 0x480;

pub fn direct_base_enabled() -> bool {
    direct_enabled() && on("LEILA_DIRECT_BASE")
}

pub fn direct_base(u: &UserData) -> Option<(u8, bool)> {
    let RootType::Other(k) = u.root else { return None };
    let n = k.checked_sub(BASE)?;
    (n < 128).then(|| (BUNDLE_FIRST + (n % 64) as u8, n >= 64))
}

#[test]
fn direct_base_words_name_their_register_and_form() {
    for n in 0..64u8 {
        for shift in [false, true] {
            let root = RootType::Other(BASE + u32::from(shift) * 64 + u32::from(n));
            let u = UserData { root, index: 9, slot: 2, dword: 16 };
            assert_eq!(direct_base(&u), Some((BUNDLE_FIRST + n, shift)));
            assert!(direct(&u).is_none() && bundle(&u).is_none() && view(&u).is_none());
            assert!(cbv_index(&u).is_none() && !sampler(&u));
        }
    }
    let u = UserData { root: RootType::Other(BASE + 128), index: 0, slot: 0, dword: 0 };
    assert!(direct_base(&u).is_none());
}

thread_local! {
    static DENSE: RefCell<Option<BTreeMap<u32, u32>>> = const { RefCell::new(None) };
    static DENSE_SEED: RefCell<Option<BTreeMap<u32, u32>>> = const { RefCell::new(None) };
}

pub fn direct_cbv_enabled() -> bool {
    direct_enabled() && cbv_enabled() && on("LEILA_DIRECT_CBV")
}

fn planned_index(index: u32) -> u32 {
    if DENSE.with_borrow(Option::is_some) { 0x1_0000 + index } else { index }
}

pub fn direct_wide_enabled() -> bool {
    direct_enabled() && on("LEILA_DIRECT_WIDE")
}

pub fn user_dense_enabled() -> bool {
    direct_base_enabled() && on("LEILA_USER_DENSE")
}

pub const LAYOUT_USER_DATA: [u64; 3] = [0x6318f669e4f17d65, 0x7c649c422f6208e4, 0xc3f65a5eb6b8cbb3];

pub(super) fn dense_begin(stage: HwStage) {
    wide_views::begin();
    let hash = crate::emit::by_hash::current_hash();
    let dense = user_dense_enabled() && stage == HwStage::Ps && hash != 0 && !LAYOUT_USER_DATA.contains(&hash);
    let start = dense.then(|| DENSE_SEED.with_borrow(|seed| seed.clone()).unwrap_or_default());
    DENSE.set(start);
}

pub(super) fn dense(index: u32) -> u32 {
    DENSE.with_borrow_mut(|dense| match dense {
        Some(places) => {
            let next = places.len() as u32;
            *places.entry(index).or_insert(next)
        }
        None => index,
    })
}

pub fn bundle_cost(s: &HostShader) -> u32 {
    let mut views = false;
    let mut samplers = 0;
    for (class, _) in s.user_data.iter().filter_map(bundle) {
        if class.is_sampler() { samplers += 1 } else { views = true }
    }
    samplers + u32::from(views) + s.user_data.iter().filter_map(direct).count() as u32
}

type View = (Key, Class, (u32, u32));

#[derive(Default)]
struct Census {
    direct: bool,
    views: BTreeMap<View, u32>,
    cbvs: BTreeMap<Key, u32>,
    bases: BTreeMap<Key, u8>,
    depth: Vec<u8>,
}

#[derive(Default)]
struct Assignment {
    direct: bool,
    views: BTreeMap<View, u8>,
    cbvs: BTreeMap<Key, (u8, u32)>,
    bases: BTreeMap<(Key, bool), u32>,
}

impl Census {
    fn weight(&mut self, lower: &Lower<'_>) -> u32 {
        if self.depth.len() != lower.x.p.blocks.len() {
            let blocks = &lower.x.p.blocks;
            self.depth = vec![0; blocks.len()];
            let mut seen = vec![usize::MAX; blocks.len()];
            for (h, block) in blocks.iter().enumerate() {
                if lower.block[h].is_none() { continue }
                let mut work: Vec<_> = block.preds.iter().copied()
                    .filter(|&b| lower.block[b].is_some() && lower.rpo[b] >= lower.rpo[h]).collect();
                if work.is_empty() { continue }
                work.push(h);
                while let Some(b) = work.pop() {
                    if seen[b] == h || lower.block[b].is_none() { continue }
                    seen[b] = h;
                    self.depth[b] = (self.depth[b] + 1).min(4);
                    if b != h { work.extend_from_slice(&blocks[b].preds); }
                }
            }
        }
        1 << (2 * self.depth.get(lower.cur_ir).copied().unwrap_or(0))
    }

    fn assign_direct(self, available: u32, first: u32, cbv: bool, uavs: bool) -> Assignment {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum Item { View(View), Cbv(Key) }
        let new = direct_cbv_enabled() || direct_base_enabled() || direct_wide_enabled();
        let keep = |v: &View| uavs || !new || v.2.0 & 0x1000 == 0;
        let mut candidates: Vec<(u32, Item)> = self.views.iter().filter(|(v, _)| keep(v))
            .map(|(&v, &w)| (w, Item::View(v))).collect();
        if cbv {
            candidates.extend(self.cbvs.iter().map(|(&k, &w)| (w, Item::Cbv(k))));
        }
        let mut plan = Assignment { direct: true, ..Assignment::default() };
        let based = direct_base_enabled();
        let (based, available) = (based && !wide_views::words(), available.saturating_sub(wide_views::cost()));
        let form = |key: &Key| match self.bases.get(key) {
            Some(1) => Some(false),
            Some(2) => Some(true),
            _ => None,
        };
        let mut left = available;
        while left > 0 && !candidates.is_empty() {
            let at = first + (plan.bases.len() + plan.cbvs.len()) as u32;
            let row = (at + 1).next_multiple_of(4) - at.next_multiple_of(4);
            let cbv_fits = plan.cbvs.len() < usize::from(COUNT) && 2 + row <= left;
            let best = candidates.iter().enumerate().filter_map(|(i, &(w, item))| {
                let cost = match item {
                    Item::Cbv(_) if !cbv_fits => return None,
                    Item::Cbv(_) => 2 + row,
                    Item::View(_) if plan.views.len() >= WIDTH => return None,
                    Item::View(v) if based && v.1 == Class::Raw && v.2 == (11, 0) && form(&v.0).is_some()
                        && 1 + row <= left => 1 + row,
                    Item::View(_) => 1,
                };
                Some((u64::from(w) * 12 / u64::from(cost), std::cmp::Reverse(item), i))
            }).max();
            let Some((_, _, i)) = best else { break };
            let (_, mut item) = candidates.swap_remove(i);
            if let Item::View(v) = item
                && v.1 == Class::Raw && cbv_fits
                && candidates.iter().any(|c| c.1 == Item::Cbv(v.0))
            {
                item = Item::Cbv(v.0);
            }
            match item {
                Item::Cbv(key) => {
                    candidates.retain(|c| !matches!(c.1, Item::Cbv(k) if k == key)
                        && !matches!(c.1, Item::View(v) if v.0 == key && v.1 == Class::Raw));
                    left -= 2 + row;
                    plan.cbvs.insert(key, (plan.cbvs.len() as u8, at));
                }
                Item::View(view) => {
                    if view.1 == Class::Raw {
                        candidates.retain(|c| c.1 != Item::Cbv(view.0));
                    }
                    let reg = BUNDLE_FIRST + plan.views.len() as u8;
                    plan.views.insert(view, reg);
                    match form(&view.0) {
                        Some(form) if based && view.1 == Class::Raw && view.2 == (11, 0) && 1 + row <= left => {
                            left -= 1 + row;
                            plan.bases.insert((view.0, form), at);
                        }
                        _ => left -= 1,
                    }
                }
            }
        }
        plan
    }

    fn assign(self, first: u32, budget: u32, cbv: bool) -> Assignment {
        #[derive(PartialEq, Eq, PartialOrd, Ord)]
        enum Item { Table, Sampler(View), Cbv(Key) }
        let mut candidates = Vec::new();
        let mut views = Vec::new();
        for (v, weight) in self.views {
            if v.1.is_sampler() {
                candidates.push((weight, Item::Sampler(v)));
            } else {
                views.push((std::cmp::Reverse(weight), v));
            }
        }
        views.sort_unstable();
        views.truncate(WIDTH);
        if !views.is_empty() {
            candidates.push((views.iter().map(|(std::cmp::Reverse(w), _)| *w).sum(), Item::Table));
        }
        if cbv {
            candidates.extend(self.cbvs.into_iter().map(|(key,w)| (w, Item::Cbv(key))));
        }
        let mut plan = Assignment::default();
        let mut left = budget.saturating_sub(first.next_multiple_of(4));
        let mut sampler = 0;
        while left > 0 {
            let n = plan.cbvs.len() as u32;
            let cbv_cost = 2 + (first + n + 1).next_multiple_of(4) - (first + n).next_multiple_of(4);
            let best = candidates.iter().enumerate().filter_map(|(i, (w, item))| {
                let cost = match item {
                    Item::Cbv(_) if n >= u32::from(COUNT) => return None,
                    Item::Cbv(_) => cbv_cost,
                    Item::Sampler(_) if sampler >= WIDTH => return None,
                    _ => 1,
                };
                (cost <= left).then_some((u64::from(*w) * 6 / u64::from(cost), std::cmp::Reverse(item), i, cost))
            }).max();
            let Some((_, _, i, cost)) = best else { break };
            left -= cost;
            match candidates.swap_remove(i).1 {
                Item::Cbv(k) => { plan.cbvs.insert(k, (n as u8, first + n)); }
                Item::Sampler(v) => {
                    plan.views.insert(v, BUNDLE_FIRST + sampler as u8);
                    sampler += 1;
                }
                Item::Table => {
                    views.sort_unstable_by_key(|(_, v)| v.1);
                    let mut reg = [BUNDLE_FIRST; 2];
                    for &(_, v) in &views {
                        let r = &mut reg[usize::from(v.1 == Class::Image)];
                        plan.views.insert(v, *r);
                        *r += 1;
                    }
                }
            }
        }
        plan
    }
}

pub(crate) fn texture_props(slot: u8, uav: bool) -> Option<(u32, u32)> {
    if !(BUNDLE_FIRST..128).contains(&slot) { return None }
    PASS.with_borrow(|pass| {
        let Pass::Bundle(plan) = pass.as_ref()? else { return None };
        plan.views.iter().find_map(|(&(_, class, shape), &reg)| {
            (slot == reg && shape.0 != 0x100b && class == if uav { Class::Image } else { Class::Texture }).then_some(shape)
        })
    })
}

enum Pass {
    Discover(Census),
    Bundle(Assignment),
    Count(Survey),
    Bind(Plan),
    Cbvs(BTreeMap<Key, (u8, u32)>),
}

thread_local! {
    static PASS: RefCell<Option<Pass>> = const { RefCell::new(None) };
}

pub fn planned(f: impl Fn() -> Result<HostShader, ShaderError>) -> Result<HostShader, ShaderError> {
    let tables = on("LEILA_PROMOTE_TABLES");
    let raw = on("LEILA_PROMOTE_RAW");
    let typed = on("LEILA_PROMOTE_TYPED");
    let samplers = on("LEILA_PROMOTE_SAMPLERS");
    let cbv = cbv_enabled();
    let direct = direct_enabled();
    let bundles = bundle_enabled();
    if !direct && !bundles && !cbv && !tables && !raw && !typed && !samplers {
        return f();
    }
    struct Reset(Option<Pass>);
    impl Drop for Reset {
        fn drop(&mut self) {
            PASS.replace(self.0.take());
            DENSE_SEED.set(None);
            DENSE.set(None);
        }
    }
    DENSE_SEED.set(None);
    let pass = if direct || bundles {
        Pass::Discover(Census { direct, ..Census::default() })
    } else {
        Pass::Count(Survey::default())
    };
    let _reset = Reset(PASS.replace(Some(pass)));
    let base = f()?;
    if bundles && on("LEILA_BUNDLE_PIXEL_ONLY") && base.stage != HwStage::Ps {
        return Ok(base);
    }
    let cap = if base.stage == HwStage::Cs { 64u32 } else { 32 };
    let cap = wide_views::cap(cap);
    let fixed = super::root_srv::dwords(&base) - base.user_data_dwords();
    let first = base.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
    let mut survey = match PASS.take() {
        Some(Pass::Discover(census)) => {
            if base.root_srvs.iter().chain(&base.root_uavs).any(|r| (BUNDLE_FIRST..128).contains(r)) {
                return Ok(base);
            }
            let cbv = cbv && !base.root_cbvs.iter().any(|&r| super::root_srv::index(r).is_some());
            let plan = if direct {
                census.assign_direct(cap.saturating_sub(super::root_srv::dwords(&base)), first, cbv && direct_cbv_enabled(),
                    matches!(base.stage, HwStage::Ps | HwStage::Cs))
            } else {
                census.assign(first, cap.saturating_sub(fixed), cbv)
            };
            if plan.views.is_empty() && plan.cbvs.is_empty() { return Ok(base) }
            PASS.replace(Some(Pass::Bundle(plan)));
            DENSE_SEED.set(DENSE.with_borrow(|dense| dense.clone()));
            let Ok(mut fast) = f() else { return Ok(base) };
            let Some(Pass::Bundle(plan)) = PASS.take() else { unreachable!() };
            let mut metadata = Vec::new();
            for ((key, class, _), reg) in plan.views {
                let slots = if class == Class::Image { &mut fast.root_uavs } else { &mut fast.root_srvs };
                if !class.is_sampler() {
                    if !slots.contains(&reg) { continue }
                    slots.retain(|&r| r != reg);
                }
                let kind = (if direct { DIRECT } else { BUNDLE }) + class as u32 * 64 + u32::from(reg - BUNDLE_FIRST);
                metadata.push(UserData { index: 0, root: RootType::Other(kind), slot: key.0, dword: key.1 });
            }
            metadata.extend(wide_views::records(&fast.root_cbvs));
            fast.user_data.extend(metadata);
            return Ok(merge_interface(&base, fast, cap).unwrap_or(base));
        }
        Some(Pass::Count(s)) => s,
        _ => unreachable!(),
    };
    survey.first = survey.first.max(first);
    if cbv && !base.root_cbvs.iter().any(|&r| super::root_srv::index(r).is_some()) {
        let mut candidates: Vec<_> = survey.scores.iter()
            .filter(|(_, score)| score.cbv != 0)
            .map(|(&key, score)| (std::cmp::Reverse(score.cbv), key))
            .collect();
        candidates.sort_unstable();
        let mut bindings = BTreeMap::new();
        for (n, (_, key)) in candidates.into_iter().take(usize::from(COUNT)).enumerate() {
            let words = first + n as u32 + 1;
            if fixed + words.next_multiple_of(4) + 2 * (n as u32 + 1) > cap {
                break;
            }
            bindings.insert(key, (n as u8, words - 1));
        }
        if !bindings.is_empty() {
            PASS.replace(Some(Pass::Cbvs(bindings)));
            if let Ok(fast) = f()
                && let Some(shader) = merge_interface(&base, fast, cap)
            {
                return Ok(shader);
            }
        }
    }
    let plan = survey.plan(cap.saturating_sub(fixed), tables, raw, typed, samplers);
    if !plan.is_empty() && !base.root_srvs.iter().chain(&base.root_uavs).copied().any(register) {
        PASS.replace(Some(Pass::Bind(plan)));
        if let Ok(shader) = f()
            && used(&shader)
            && super::root_srv::dwords(&shader) <= cap
        {
            return Ok(shader);
        }
    }
    Ok(base)
}

fn merge_interface(base: &HostShader, fast: HostShader, cap: u32) -> Option<HostShader> {
    let mut merged = base.clone();
    merged.dxil = fast.dxil;
    if !fast.root_srvs.iter().all(|s| base.root_srvs.contains(s))
        || fast.root_uavs != base.root_uavs
        || fast.static_samplers != base.static_samplers
    {
        return None;
    }
    if fast.root_cbvs.contains(&wide_views::SLOT) && fast.user_data.iter().any(|u| wide_views::word(u).is_some()) { merged.root_cbvs.push(wide_views::SLOT); }
    for u in fast.user_data {
        if wide_views::word(&u).is_some() { merged.user_data.push(u); continue; }
        if direct(&u).is_some() || bundle(&u).is_some() {
            merged.user_data.push(u);
        } else if direct_base(&u).is_some() {
            if merged.user_data.iter().any(|v| v.index == u.index && direct(v).is_none() && bundle(v).is_none()) {
                return None;
            }
            merged.user_data.push(u);
        } else if let Some(k) = cbv_index(&u) {
            let reg = super::root_srv::FIRST + k as u8;
            if !fast.root_cbvs.contains(&reg) || base.user_data.iter().any(|v| v.index == u.index) {
                return None;
            }
            merged.user_data.push(u);
            merged.root_cbvs.push(reg);
        } else if !base.user_data.contains(&u) {
            return None;
        }
    }
    (merged.user_data.len() > base.user_data.len()
        && fast.root_cbvs.iter().all(|r| merged.root_cbvs.contains(r))
        && super::root_srv::dwords(&merged) <= cap).then_some(merged)
}

impl Lower<'_> {
    pub(super) fn promoted_cbv(&mut self, src: &Source, base: u32, count: u32) -> Option<(V, V)> {
        let Source::Loaded { load, first } = src else { return None };
        if PASS.with_borrow(Option::is_none) || !base.is_multiple_of(4)
            || self.x.res.waterfall.loads.contains(load)
        {
            return None;
        }
        let (slot, dword) = self.table_place(src)?;
        let Fields::Smem { offset, soffset: Operand::Scalar { code: NULL, .. }, .. } =
            &self.x.p.blocks[load.0].insts[load.1].fields else { return None };
        let delta = u32::try_from(*offset).ok()?.checked_add(4 * u32::from(*first))?;
        if delta >= 0x100000 || !delta.is_multiple_of(32) || delta / 4 != dword
            || !self.x.native.used.iter().any(|u| {
                u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dword
                    && u.kind == ResourceType::Cbv
            })
        {
            return None;
        }
        let key = Key(slot, dword, false);
        let end = base.checked_add(4 * count)?;
        super::root_srv::footprint(end)?;
        let (n, index) = PASS.with_borrow_mut(|pass| match pass.as_mut()? {
            Pass::Count(s) => {
                s.scores.entry(key).or_default().cbv += end.div_ceil(16) - base / 16;
                None
            }
            Pass::Discover(s) => {
                let weight = s.weight(self) * (end.div_ceil(16) - base / 16);
                if s.direct && !direct_cbv_enabled() {
                    *s.views.entry((key, Class::Raw, (11, 0))).or_default() += weight;
                } else {
                    *s.cbvs.entry(key).or_default() += weight;
                }
                None
            }
            Pass::Bundle(plan) => plan.cbvs.get(&key).copied(),
            Pass::Cbvs(plan) => plan.get(&key).copied(),
            Pass::Bind(_) => None,
        })?;
        let index = planned_index(index);
        let u = UserData { index, slot: key.0, root: RootType::Other(CBV_ROW + u32::from(n)), dword: key.1 };
        if self.user_reads.get(&index).is_some_and(|old| *old != u) {
            return None;
        }
        self.user_reads.insert(index, u);
        self.note_constants(src, Some(end));
        let bias = self.user_at(index);
        Some((self.s.root_cbv_handle(super::root_srv::FIRST + n), bias))
    }

    pub(super) fn cbv_row(&mut self, h: V, bias: V, row: u32) -> V {
        let k = self.s.m.i32(row);
        let ri = self.s.m.bin(self.cur, Bin::Add, bias, k);
        let ret = self.s.m.named_struct("dx.types.CBufRet.f32", vec![self.s.t.f32; 4]);
        self.s.op(self.cur, "cbufferLoadLegacy.f32", Attr::ReadOnly, ret, 59, &[h, ri])
    }

    fn fixed_key(&self, load: Site, first: u8, sampler: bool) -> Option<Key> {
        if PASS.with_borrow(Option::is_none) || self.x.res.waterfall.loads.contains(&load) {
            return None;
        }
        let a = self.scalar.get(&load)?;
        let rp = self.x.native.layout.get(a.param)?;
        if rp.root != RootType::Table || a.dynamic.is_some() {
            return None;
        }
        let inst = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Smem {
            base: Operand::Scalar { code, .. },
            soffset: Operand::Scalar { code: NULL, .. },
            offset,
            ..
        } = &inst.fields else { return None };
        let base = inst.read(Reg::S(*code))?;
        let delta = u32::try_from(*offset).ok()?.checked_add(4 * u32::from(first))?;
        if self.params.get(&base) != Some(&(a.param, 0))
            || delta >= 0x100000
            || !delta.is_multiple_of(if sampler { 16 } else { 32 })
        {
            return None;
        }
        let dword = delta / 4;
        self.x.native.used.iter().any(|u| {
            u.root == RootType::Table && u.slot == rp.slot && u.table_offset_dwords == dword
                && (u.kind == ResourceType::Sampler) == sampler
        }).then_some(Key(rp.slot, dword, sampler))
    }

    pub(super) fn bundled(&self, src: &Source, sampler: bool, props: (u32, u32)) -> Option<u8> {
        let Source::Loaded { load, first } = src else { return None };
        PASS.with_borrow_mut(|pass| {
            let pass = pass.as_mut()?;
            if !matches!(pass, Pass::Discover(_) | Pass::Bundle(_)) { return None }
            let direct = matches!(pass, Pass::Discover(Census { direct: true, .. }) | Pass::Bundle(Assignment { direct: true, .. }));
            if direct && sampler { return None }
            let class = match (sampler, props) {
                (true, (14 | 0x800e, 0)) => Class::Sampler,
                (false, (11, 0)) => Class::Raw,
                (false, (1 | 2 | 4..=7 | 9 | 10, 0x409)) => Class::Texture,
                (false, (1 | 2 | 4..=7 | 9 | 10, 0x405) | (10, 0x105)) if direct => Class::Texture,
                (false, (0x100b, 0) | (0x1001 | 0x1002 | 0x1004 | 0x1006 | 0x1007 | 0x100a, 0x409 | 0x405 | 0x105))
                    if direct && !self.s.ordered_views && !self.s.coherent_views => Class::Image,
                (false, (0x1002, 0x409)) if !self.s.ordered_views && !self.s.coherent_views => Class::Image,
                _ => return None,
            };
            let a = self.scalar.get(load)?;
            let rp = self.x.native.layout.get(a.param)?;
            let delta = a.offset.checked_add(4 * u32::from(*first))?;
            let class = match rp.root {
                RootType::Table => class,
                RootType::SamplerHeap if sampler => Class::HeapSampler,
                _ => return None,
            };
            if a.dynamic.is_some() || self.x.res.waterfall.loads.contains(load)
                || !delta.is_multiple_of(if sampler { 16 } else { 32 })
                || delta >= 0x100000
            {
                return None;
            }
            let key = Key(rp.slot, delta / 4, sampler);
            let v = (key, class, props);
            match pass {
                Pass::Discover(s) => {
                    let weight = s.weight(self);
                    *s.views.entry(v).or_default() += weight;
                    None
                }
                Pass::Bundle(plan) => plan.views.get(&v).copied(),
                _ => None,
            }
        })
    }

    pub(super) fn direct_base(&mut self, src: &Source, shift: bool) -> Option<V> {
        let Source::Loaded { load, first } = src else { return None };
        if !direct_base_enabled() || PASS.with_borrow(Option::is_none) { return None }
        let a = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(a.param)?;
        let delta = a.offset.checked_add(4 * u32::from(*first))?;
        if rp.root != RootType::Table || a.dynamic.is_some() || self.x.res.waterfall.loads.contains(load)
            || !delta.is_multiple_of(32) || delta >= 0x100000
        {
            return None;
        }
        let key = Key(rp.slot, delta / 4, false);
        if let Some(v) = self.draw_value(key, if shift { wide_views::Form::Buffer } else { wide_views::Form::Constants }) { return Some(v); }
        let (reg, index) = PASS.with_borrow_mut(|pass| match pass.as_mut()? {
            Pass::Discover(s) if s.direct => {
                *s.bases.entry(key).or_default() |= 1 << u8::from(shift);
                None
            }
            Pass::Bundle(plan) if plan.direct => {
                let reg = *plan.views.get(&(key, Class::Raw, (11, 0)))?;
                Some((reg, *plan.bases.get(&(key, shift))?))
            }
            _ => None,
        })?;
        let kind = BASE + u32::from(shift) * 64 + u32::from(reg - BUNDLE_FIRST);
        let index = planned_index(index);
        let u = UserData { index, slot: key.0, root: RootType::Other(kind), dword: key.1 };
        if self.user_reads.get(&index).is_some_and(|old| *old != u) {
            return None;
        }
        self.user_reads.insert(index, u);
        if let Some(&v) = self.direct_bases.get(&index) {
            return Some(v);
        }
        let word = self.user_at(index);
        let reach = self.s.m.i32(crate::emit::shader::CONSTANTS_REACH as u32);
        let v = self.s.op(self.s.entry, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[word, reach]);
        self.direct_bases.insert(index, v);
        Some(v)
    }

    pub(super) fn promoted_word(&mut self, load: Site, first: u8, sampler: bool) -> Option<V> {
        if !sampler && let Some(v) = self.draw_word(load, first) { return Some(v); }
        let key = self.fixed_key(load, first, sampler)?;
        let (n, mode) = PASS.with_borrow_mut(|pass| match pass.as_mut()? {
            Pass::Discover(_) | Pass::Bundle(_) | Pass::Cbvs(_) => None,
            Pass::Count(s) => {
                s.scores.entry(key).or_default().reads += 1;
                let end = self.x.native.layout.iter().map(|e| u32::from(e.user_data) + e.sgprs)
                    .max().unwrap_or(0);
                s.first = s.first.max(end.saturating_sub(self.user_first()));
                None
            }
            Pass::Bind(plan) => plan.get(&key).copied(),
        })?;
        let kind = if matches!(mode, Mode::Sampler(_)) {
            RANGE + u32::from(n)
        } else if sampler {
            SAMPLER
        } else if matches!(mode, Mode::Texture | Mode::Image) {
            TEXTURE + u32::from(n)
        } else {
            WORD + u32::from(n)
        };
        Some(self.host_word(RootType::Other(kind), key.0, key.1))
    }

    pub(super) fn promoted_sampler(&self, load: Site, first: u8, props: (u32, u32)) -> Option<u8> {
        let cmp = match props {
            (14, 0) => false,
            (0x800e, 0) => true,
            _ => return None,
        };
        let key = self.fixed_key(load, first, true)?;
        PASS.with_borrow_mut(|pass| match pass.as_mut()? {
            Pass::Discover(_) | Pass::Bundle(_) | Pass::Cbvs(_) => None,
            Pass::Count(s) => {
                s.scores.entry(key).or_default().sampler[usize::from(cmp)] += 2;
                None
            }
            Pass::Bind(plan) => {
                let &(n, choice) = plan.get(&key)?;
                (choice == Mode::Sampler(cmp)).then_some(SAMPLER_FIRST + n)
            }
        })
    }

    pub(super) fn promoted_texture(&self, src: &Source, props: (u32, u32)) -> Option<u8> {
        let mode = match props {
            (2, 0x409) => Mode::Texture,
            (0x1002, 0x409) if !self.s.ordered_views && !self.s.coherent_views => Mode::Image,
            _ => return None,
        };
        let Source::Loaded { load, first } = src else { return None };
        let key = self.fixed_key(*load, *first, false)?;
        PASS.with_borrow_mut(|pass| match pass.as_mut()? {
            Pass::Discover(_) | Pass::Bundle(_) | Pass::Cbvs(_) => None,
            Pass::Count(s) => {
                let score = s.scores.entry(key).or_default();
                if mode == Mode::Texture { score.texture += 2 } else { score.image += 2 }
                None
            }
            Pass::Bind(plan) => {
                let &(n, choice) = plan.get(&key)?;
                (choice == mode).then_some(TYPED + n)
            }
        })
    }

    pub(super) fn promoted_raw(&self, src: &Source, weight: u32) -> Option<u8> {
        let Source::Loaded { load, first } = src else { return None };
        let key = self.fixed_key(*load, *first, false)?;
        PASS.with_borrow_mut(|pass| match pass.as_mut()? {
            Pass::Discover(_) | Pass::Bundle(_) | Pass::Cbvs(_) => None,
            Pass::Count(s) => {
                s.scores.entry(key).or_default().raw += weight;
                None
            }
            Pass::Bind(plan) => {
                let &(n, direct) = plan.get(&key)?;
                (direct == Mode::Raw).then_some(FIRST + n)
            }
        })
    }
}

#[cfg(all(test, windows))]
#[test]
fn cbv_pair_keeps_original_slots_and_charges_padded_rows() {
    let mut stock = crate::emit::host::stub_ps();
    stock.user_data = vec![UserData { index: 3, root: RootType::Table, slot: 2, dword: 0 }];
    stock.root_srvs = vec![crate::emit::SLOT_TABLES];
    let mut fast = stock.clone();
    fast.user_data = vec![UserData { index: 4, root: RootType::Other(CBV_ROW), slot: 2, dword: 8 }];
    fast.root_srvs.clear();
    fast.root_cbvs = vec![super::root_srv::FIRST];
    assert!(merge_interface(&stock, fast.clone(), 10).is_none());
    let merged = merge_interface(&stock, fast.clone(), 11).unwrap();
    assert_eq!(merged.root_srvs, stock.root_srvs);
    assert_eq!(merged.user_data[0], stock.user_data[0]);
    assert_eq!(cbv_index(&merged.user_data[1]), Some(0));
    fast.user_data[0].index = 3;
    assert!(merge_interface(&stock, fast, 64).is_none());
}

#[test]
fn selection_accounts_for_padding_and_ranges() {
    let survey = || Survey {
        first: 3,
        scores: [
            (Key(0, 0, true), Score { reads: 1, raw: 0, ..Score::default() }),
            (Key(1, 8, false), Score { reads: 2, raw: 4, ..Score::default() }),
        ].into(),
    };
    assert!(survey().plan(3, true, true, false, false).is_empty());
    assert_eq!(survey().plan(4, true, true, false, false)[&Key(1, 8, false)], (0, Mode::Word));
    assert!(survey().plan(4, false, true, false, false).is_empty());
    assert_eq!(survey().plan(5, false, true, false, false)[&Key(1, 8, false)], (0, Mode::Raw));
}

#[test]
fn typed_tables_do_not_mix_resource_classes() {
    let key = Key(1, 0, false);
    let survey = |image| Survey {
        first: 0,
        scores: [(key, Score { reads: 2, texture: 2, image, ..Score::default() })].into(),
    };
    assert!(survey(1).plan(8, false, false, true, false).is_empty());
    assert_eq!(survey(0).plan(5, false, false, true, false)[&key], (0, Mode::Texture));
}

#[test]
fn comparison_sampler_does_not_share_an_ordinary_binding() {
    let key = Key(1, 4, true);
    let s = Survey {
        first: 0,
        scores: [(key, Score { reads: 3, sampler: [2, 4], ..Score::default() })].into(),
    };
    assert_eq!(s.plan(5, false, false, false, true)[&key], (0, Mode::Sampler(true)));
}

#[test]
fn bundle_and_cbv_share_padded_budget() {
    let cb = Key(0, 0, false);
    let sampler = (Key(1, 4, true), Class::Sampler, (14, 0));
    let census = || {
        let mut s = Census::default();
        for i in 0..32 {
            s.views.insert((Key(2, 8*i, false), Class::Texture, (2, 0x409)), 1);
        }
        s.views.insert(sampler, 2);
        s.cbvs.insert(cb, 8);
        s
    };
    let plan = census().assign(3, 7, true);
    assert_eq!(plan.cbvs[&cb], (0, 3));
    assert_eq!(plan.views.len(), 32);
    assert_eq!(plan.views.values().copied().collect::<Vec<_>>(), (64..96).collect::<Vec<_>>());
    let all = census().assign(3, 8, true);
    assert_eq!(all.views[&sampler], 64);
    assert_eq!(all.cbvs.len(), 1);
    let padded = census().assign(4, 8, true);
    assert!(padded.cbvs.is_empty());
    assert_eq!(padded.views.len(), 33);
    assert!(census().assign(3, 8, false).cbvs.is_empty());
    assert!(census().assign(3, 4, true).views.is_empty());
}

#[test]
fn bundle_ranks_by_weight_and_separates_register_classes() {
    let mut s = Census::default();
    for i in 0..64 {
        s.views.insert((Key(0, i * 8, false), Class::Raw, (11, 0)), 1);
    }
    let hot = (Key(0, 64 * 8, false), Class::Image, (0x1002, 0x409));
    s.views.insert(hot, 16);
    let plan = s.assign(0, 1, false);
    assert_eq!(plan.views.len(), 64);
    assert_eq!(plan.views[&hot], BUNDLE_FIRST);
    assert!(!plan.views.contains_key(&(Key(0, 63 * 8, false), Class::Raw, (11, 0))));
    let mut srvs: Vec<_> = plan.views.iter()
        .filter_map(|(v, &reg)| (v.1 == Class::Raw).then_some(reg)).collect();
    srvs.sort_unstable();
    assert_eq!(srvs, (BUNDLE_FIRST..BUNDLE_FIRST + 63).collect::<Vec<_>>());
}

#[cfg(all(test, windows))]
#[test]
fn bundle_metadata_does_not_allocate_constants() {
    let mut shader = crate::emit::host::stub_ps();
    let base = super::root_srv::dwords(&shader);
    for class in [Class::Raw, Class::Image, Class::Sampler] {
        shader.user_data.push(UserData {
            slot: 1, index: 0, dword: 8,
            root: RootType::Other(BUNDLE + class as u32 * 64),
        });
    }
    assert_eq!(shader.user_data_dwords(), 0);
    assert_eq!(super::root_srv::dwords(&shader), base + 2);
}

#[test]
fn direct_assigns_one_register_per_hot_view() {
    let mut census = Census::default();
    let cold = (Key(0, 0, false), Class::Raw, (11, 0));
    let hot = (Key(1, 8, false), Class::Image, (0x100b, 0));
    let warm = (Key(2, 8, false), Class::Texture, (2, 0x409));
    census.views.extend([(cold, 1), (hot, 8), (warm, 3)]);
    let plan = census.assign_direct(2, 0, false, true);
    assert_eq!(plan.views[&hot], BUNDLE_FIRST);
    assert_eq!(plan.views[&warm], BUNDLE_FIRST + 1);
    assert!(!plan.views.contains_key(&cold));
}

#[cfg(all(test, windows))]
#[test]
fn direct_keeps_stock_roots_without_charging_constant_rows() {
    let mut base = crate::emit::host::stub_ps();
    base.root_srvs.push(crate::emit::SLOT_TABLES);
    let mut fast = base.clone();
    fast.root_srvs.clear();
    for (n, class) in [Class::Raw, Class::Texture, Class::Image].into_iter().enumerate() {
        fast.user_data.push(UserData {
            index: 0, slot: 3, dword: n as u32 * 8,
            root: RootType::Other(DIRECT + class as u32 * 64 + n as u32),
        });
    }
    let cost = super::root_srv::dwords(&base) + 3;
    assert!(merge_interface(&base, fast.clone(), cost - 1).is_none());
    let merged = merge_interface(&base, fast, cost).unwrap();
    assert_eq!(merged.root_srvs, base.root_srvs);
    assert_eq!(merged.user_data_dwords(), base.user_data_dwords());
    assert_eq!(direct(&merged.user_data[2]), Some((Class::Image, BUNDLE_FIRST + 2)));
    assert!(merged.user_data.iter().all(|u| bundle(u).is_none()));
    assert!(used(&merged));
}
