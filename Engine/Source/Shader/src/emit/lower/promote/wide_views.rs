use super::{Attr, Bin, HwStage, Key, Lower, Pass, PASS, RootType, Site, UserData, V};
use std::cell::{Cell, RefCell};

const PROGRAMS: [(u64, u32); 8] = [
    (0x25eb_c920_75b6_2822, 0),
    (0x1cd9_bc63_4417_a981, 64 - 17),
    (0x78a7_a69c_077e_cfdc, 64 - 17),
    (0x60aa_3af5_24b8_e3d4, 64 - 17),
    (0xa9a0_b814_cd93_8ec0, 64 - 17),
    (0x7aff_bd5b_baa8_30f3, 0),
    (0x6318_f669_e4f1_7d65, 64 - 13),
    (0xb375_6505_5f2f_7d3b, 32),
];

pub const SLOT: u8 = 144;
pub const MOST: usize = 256;
const WORD: u32 = 0x600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Word,
    Constants,
    Buffer,
}

pub fn word(u: &UserData) -> Option<(usize, Form)> {
    let RootType::Other(k) = u.root else { return None };
    let n = k.checked_sub(WORD)?;
    let form = match n / 256 {
        0 => Form::Word,
        1 => Form::Constants,
        2 => Form::Buffer,
        _ => return None,
    };
    Some(((n % 256) as usize, form))
}

fn record(n: usize, key: Key, form: Form) -> UserData {
    UserData { index: 0, slot: key.0, dword: key.1, root: RootType::Other(WORD + 256 * form as u32 + n as u32) }
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_WIDE_VIEWS").is_ok_and(|v| v.trim() == "1"))
}

fn listed(hash: u64) -> Option<u32> {
    PROGRAMS.iter().find(|p| p.0 == hash).map(|p| p.1)
}

pub fn wide(hash: u64) -> bool {
    listed(hash).is_some() && on()
}

type Words = Vec<(Key, Form, V)>;

thread_local! {
    static LAST: Cell<u64> = const { Cell::new(0) };
    static WORDS: RefCell<Words> = const { RefCell::new(Vec::new()) };
}

pub(super) fn begin() {
    LAST.set(crate::emit::by_hash::current_hash());
    WORDS.with_borrow_mut(Vec::clear);
}

pub(super) fn cap(stage: u32) -> u32 {
    listed(LAST.get()).filter(|_| on()).unwrap_or(stage)
}

pub(super) fn words() -> bool {
    listed(LAST.get()).is_some_and(|dwords| dwords != 0) && on()
}

pub(super) fn cost() -> u32 {
    if words() { 2 } else { 0 }
}

pub(super) fn records(root_cbvs: &[u8]) -> Vec<UserData> {
    if !root_cbvs.contains(&SLOT) {
        return Vec::new();
    }
    WORDS.with_borrow(|w| w.iter().enumerate().map(|(n, &(key, form, _))| record(n, key, form)).collect())
}

pub(crate) fn keyed(digest: [u8; 32], hash: u64) -> [u8; 32] {
    if wide(hash) { moved(digest) } else { digest }
}

fn moved(digest: [u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&digest);
    crate::identity::WIDE_VIEWS.feed(&mut h);
    *h.finalize().as_bytes()
}

impl Lower<'_> {
    pub(super) fn draw_word(&mut self, load: Site, first: u8) -> Option<V> {
        let a = self.scalar.get(&load)?;
        let rp = self.x.native.layout.get(a.param)?;
        let delta = a.offset.checked_add(4 * u32::from(first))?;
        if rp.root != RootType::Table || a.dynamic.is_some() || self.x.res.waterfall.loads.contains(&load)
            || !delta.is_multiple_of(32) || delta >= 0x100000
        {
            return None;
        }
        self.draw_value(Key(rp.slot, delta / 4, false), Form::Word)
    }

    pub(super) fn draw_value(&mut self, key: Key, form: Form) -> Option<V> {
        let planned = PASS.with_borrow(|p| matches!(p, Some(Pass::Bundle(plan)) if plan.direct));
        if !planned || !words() || self.x.native.stage != HwStage::Ps
            || !self.x.native.used.iter().any(|u| {
                u.root == RootType::Table && u.slot == key.0 && u.table_offset_dwords == key.1
                    && u.kind != crate::ResourceType::Sampler
            })
        {
            return None;
        }
        let zero = self.user_zero;
        if zero.is_none() && super::super::user_zero_wanted(self.x.native.stage) {
            return None;
        }
        let known = WORDS.with_borrow(|w| match w.iter().find(|w| (w.0, w.1) == (key, form)) {
            Some(w) => Err(w.2),
            None => Ok(w.len()),
        });
        let n = match known {
            Err(v) => return Some(v),
            Ok(n) if n >= MOST => return None,
            Ok(n) => n as u32,
        };
        let entry = self.s.entry;
        let h = self.s.root_cbv_handle(SLOT);
        let mut row = self.s.m.i32(n / 4);
        if let Some(zero) = zero {
            row = self.s.m.bin(entry, Bin::Add, row, zero);
        }
        let r = self.s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, self.s.t.cbuf_ret, 59, &[h, row]);
        let mut v = self.s.m.extract(entry, r, n % 4);
        if form != Form::Word {
            let reach = self.s.m.i32(crate::emit::shader::CONSTANTS_REACH as u32);
            v = self.s.op(entry, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[v, reach]);
        }
        WORDS.with_borrow_mut(|w| w.push((key, form, v)));
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_programs_change() {
        for (hash, dwords) in PROGRAMS {
            assert!(dwords == 0 || (32..=64).contains(&dwords));
            assert_eq!(listed(hash), Some(dwords));
            assert_eq!(listed(hash ^ 1), None);
        }
        assert_eq!(listed(0), None);
        LAST.set(1);
        assert_eq!((cap(32), cap(64), cost()), (32, 64, 0));
        assert_eq!(keyed([7; 32], 1), [7; 32]);
        if !on() {
            LAST.set(PROGRAMS[1].0);
            assert_eq!((cap(32), cost()), (32, 0));
            assert_eq!(keyed([7; 32], PROGRAMS[1].0), [7; 32]);
        }
        LAST.set(0);
        assert_ne!(moved([7; 32]), [7; 32]);
    }

    #[test]
    fn a_record_names_its_dword_and_form_and_nothing_else() {
        for form in [Form::Word, Form::Constants, Form::Buffer] {
            for n in [0, 5, MOST - 1] {
                let u = record(n, Key(3, 16, false), form);
                assert_eq!(word(&u), Some((n, form)));
                assert_eq!((u.index, u.slot, u.dword), (0, 3, 16));
                assert!(super::super::direct(&u).is_none() && super::super::bundle(&u).is_none());
                assert!(super::super::direct_base(&u).is_none() && super::super::view(&u).is_none());
                assert!(super::super::cbv_index(&u).is_none() && !super::super::sampler(&u));
            }
        }
        for root in [RootType::Table, RootType::Other(WORD - 1), RootType::Other(WORD + 0x300)] {
            assert_eq!(word(&UserData { index: 0, slot: 0, dword: 0, root }), None);
        }
        assert!(crate::emit::root_srv::index(SLOT).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_words_join_the_stock_interface() {
        let mut base = crate::emit::host::stub_ps();
        base.user_data = vec![UserData { index: 0, root: RootType::Table, slot: 2, dword: 0 }];
        let mut fast = base.clone();
        fast.root_cbvs.push(SLOT);
        fast.user_data.push(record(0, Key(2, 8, false), Form::Word));
        let cost = crate::emit::root_srv::dwords(&base) + 2;
        assert!(super::super::merge_interface(&base, fast.clone(), cost - 1).is_none());
        let merged = super::super::merge_interface(&base, fast.clone(), cost).unwrap();
        assert_eq!(merged.root_cbvs.last(), Some(&SLOT));
        assert_eq!(merged.user_data, fast.user_data);
        assert_eq!(merged.user_data_dwords(), base.user_data_dwords());
        fast.user_data.pop();
        assert!(super::super::merge_interface(&base, fast, 64).is_none());
    }
}
