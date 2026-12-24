use super::*;

fn stages(sync: u32) -> u32 {
    if sync & SYNC_ALL != 0 { u32::MAX } else { expand_sync(sync) }
}

fn covers(outer: (u32, u32), inner: (u32, u32)) -> bool {
    let (syncs, needs) = (stages(outer.0), stages(inner.0));
    syncs & needs == needs && (outer.1 == ACCESS_COMMON || (inner.1 != ACCESS_COMMON && outer.1 & inner.1 == inner.1))
}

fn join_sync(a: u32, b: u32) -> u32 {
    if (a | b) & SYNC_ALL != 0 { SYNC_ALL } else { a | b }
}

fn join_access(a: u32, b: u32) -> u32 {
    if a == ACCESS_COMMON || b == ACCESS_COMMON { ACCESS_COMMON } else { a | b }
}

fn split(t: &Texture) -> bool {
    t.sync.iter().any(|s| s & SYNC_SPLIT != 0)
}

fn placed(t: &Texture) -> bool {
    t.flags != 0 || t.layout.contains(&LAYOUT_UNDEFINED) || t.access.contains(&ACCESS_NO_ACCESS)
}

fn overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    let plain = |s: [u32; 6]| if s[1] == 0 { [s[0], 0, 0, 0, 0, 0] } else { s };
    let odd = |s: [u32; 6]| s[1] != 0 && (s[3] == 0 || s[5] == 0);
    odd(a) || odd(b) || subresources_overlap(plain(a), plain(b))
}

fn rectangle(sub: [u32; 6], shape: [u32; 3]) -> [u32; 6] {
    let [mips, slices, planes] = shape;
    let total = u64::from(mips) * u64::from(slices) * u64::from(planes);
    if sub[1] != 0 || sub[0] == ALL_SUBRESOURCES || u64::from(sub[0]) >= total {
        return sub;
    }
    let (mip, rest) = (sub[0] % mips, sub[0] / mips);
    [mip, 1, rest % slices, 1, rest / slices, 1]
}

pub(super) fn merge_ranges(textures: &mut Vec<Texture>) {
    const MOST: usize = 256;
    if textures.len() > MOST {
        return compact_ranges(textures);
    }
    let mut chained: Vec<*mut core::ffi::c_void> = Vec::new();
    for (i, a) in textures.iter().enumerate() {
        let meets = |b: &Texture| b.resource == a.resource && overlap(a.sub, b.sub);
        if !chained.contains(&a.resource) && textures[i + 1..].iter().any(meets) {
            chained.push(a.resource);
        }
    }
    loop {
        let before = textures.len();
        let mut i = 0;
        while i < textures.len() {
            let mut a = textures[i];
            let mut j = i + 1;
            while j < textures.len() && !chained.contains(&a.resource) && (j == i + 1 || !placed(&a)) {
                let mut b = textures[j];
                if extend_range(&mut a, &b) {
                    textures.remove(j);
                } else if extend_range(&mut b, &a) {
                    a = b;
                    textures.remove(j);
                } else {
                    j += 1;
                }
            }
            textures[i] = a;
            i += 1;
        }
        if textures.len() == before {
            return;
        }
    }
}

fn whole(sub: [u32; 6], shape: [u32; 3]) -> [u32; 6] {
    if sub == [0, shape[0], 0, shape[1], 0, shape[2]] { WHOLE } else { sub }
}

fn merge_title(textures: &mut Vec<Texture>, shape: impl Fn(*mut core::ffi::c_void) -> Option<[u32; 3]>) {
    if textures.len() < 2 {
        return;
    }
    let shape = |t: &Texture| shape(t.resource).filter(|s| s.iter().all(|&n| n != 0));
    for t in textures.iter_mut() {
        if let Some(shape) = shape(t) {
            t.sub = rectangle(t.sub, shape);
        }
    }
    merge_ranges(textures);
    for t in textures.iter_mut() {
        if let Some(shape) = shape(t) {
            t.sub = whole(t.sub, shape);
        }
    }
}

pub(super) fn uncovered(globals: &[Global], textures: &mut Vec<Texture>) {
    textures.retain(|t| {
        let same = t.layout[0] == t.layout[1] && !placed(t) && !split(t);
        let as_global = Global { sync: t.sync, access: t.access };
        !(same && globals.iter().any(|g| g.subsumes_with(as_global, true)))
    });
}

struct Readable {
    resource: usize,
    sub: [u32; 6],
    layout: u32,
    after: Option<(u32, u32)>,
    owed: Option<Global>,
}

#[derive(Default)]
pub(crate) struct Reads(Vec<Readable>);

const READ_ACCESS: u32 = ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | 0x40 | 0x2000 | 0x10000;

fn read_side(layout: u32, access: u32) -> bool {
    layout != LAYOUT_COMMON && is_read_layout(layout) && layout != 18 && access & !READ_ACCESS == 0
}

impl Reads {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    fn left_out(&mut self, t: &mut Texture, terminal: bool, drops: bool) -> bool {
        const MOST: usize = 128;
        let resource = t.resource as usize;
        let after = (t.sync[1], t.access[1]);
        let plain = t.flags == 0 && !split(t) && !terminal;
        let readable = plain && t.sync[1] != SYNC_NONE && read_side(t.layout[1], t.access[1]);
        let read =
            readable && t.layout[0] == t.layout[1] && t.sync[0] != SYNC_NONE && read_side(t.layout[0], t.access[0]);
        if read {
            let room = self.0.len() < MOST;
            let known = self
                .0
                .iter_mut()
                .find(|r| r.resource == resource && r.sub == t.sub && r.layout == t.layout[1] && r.after.is_some());
            match known {
                Some(r) if drops && r.after.is_some_and(|seen| covers(seen, after)) => {
                    let said = r.owed.unwrap_or(Global { sync: t.sync, access: t.access });
                    r.owed = Some(Global {
                        sync: [join_sync(said.sync[0], t.sync[0]), join_sync(said.sync[1], t.sync[1])],
                        access: [join_access(said.access[0], t.access[0]), join_access(said.access[1], t.access[1])],
                    });
                    return true;
                }
                Some(r) => {
                    r.after = r.after.map(|seen| (join_sync(seen.0, after.0), join_access(seen.1, after.1)));
                }
                None if room => {
                    self.0.push(Readable { resource, sub: t.sub, layout: t.layout[1], after: Some(after), owed: None });
                }
                None => {}
            }
            return false;
        }
        let placed = t.layout[0] == LAYOUT_UNDEFINED || t.access[0] == ACCESS_NO_ACCESS || t.flags != 0;
        let takes = t.sync[0] != SYNC_NONE && !split(t);
        let mut wait = t.sync[0];
        self.0.retain_mut(|r| {
            let meets = r.resource == resource && overlap(r.sub, t.sub);
            if (meets || placed)
                && takes
                && let Some(owed) = r.owed
            {
                wait = join_sync(wait, owed.sync[0]);
            }
            if !meets {
                return true;
            }
            if takes && ((t.sub[0] == ALL_SUBRESOURCES && t.sub[1] == 0) || t.sub == r.sub) {
                return false;
            }
            r.after = None;
            r.owed.is_some()
        });
        t.sync[0] = wait;
        if readable && self.0.len() < MOST {
            self.0.push(Readable { resource, sub: t.sub, layout: t.layout[1], after: Some(after), owed: None });
        }
        false
    }

    fn widen(&self, globals: &mut [Global]) {
        for owed in self.0.iter().filter_map(|r| r.owed) {
            for g in globals.iter_mut() {
                if stages(g.sync[0]) & stages(owed.sync[1]) != 0 {
                    g.sync[0] = join_sync(g.sync[0], owed.sync[0]);
                }
            }
        }
    }

    pub(crate) fn owed(&mut self) -> Vec<Global> {
        let mut owed: Vec<Global> = self
            .0
            .drain(..)
            .filter_map(|r| r.owed)
            .map(|g| if g.global_takes() { g } else { Global { access: [ACCESS_COMMON; 2], ..g } })
            .collect();
        coalesce_global_slice(&mut owed, true);
        owed
    }
}

pub(super) fn title(list: &HostList, read: &mut Read) {
    let drops = Fewer::Reads.on();
    if drops || list.has_reads() {
        let (textures, says, kept) = (&mut read.textures, &read.says, &mut read.kept);
        list.with_reads(|reads| {
            let before = textures.len();
            reads.widen(kept);
            let mut at = 0;
            textures.retain_mut(|t| {
                let terminal = says[at].2;
                at += 1;
                !reads.left_out(t, terminal, drops)
            });
            Fewer::Reads.saved(before - textures.len());
        });
    }
    if Fewer::Ranges.on() {
        let before = read.textures.len();
        let copies = &read.copies;
        merge_title(&mut read.textures, |resource| {
            copies.iter().find(|c| c.texture.as_raw() == resource).map(|c| c.shape())
        });
        Fewer::Ranges.saved(before - read.textures.len());
    }
}

impl Batch {
    pub(crate) fn take_early(&mut self, globals: &mut Vec<Global>, textures: &mut Vec<Texture>) {
        if self.textures.iter().chain(textures.iter()).any(|t| split(t) || placed(t)) {
            return;
        }
        let before = globals.len() + textures.len();
        globals.retain(|g| {
            let goes = !self.chain_lost(std::slice::from_ref(g), &[]);
            if goes {
                self.globals.push(*g);
            }
            !goes
        });
        coalesce_global_slice(&mut self.globals, aggregate_sync_scopes());
        let all = textures.clone();
        let mut at = 0;
        textures.retain(|t| {
            let meets = |o: &Texture| o.resource == t.resource && overlap(o.sub, t.sub);
            let alone = !all.iter().enumerate().any(|(i, o)| i != at && meets(o));
            at += 1;
            let goes = alone && !self.textures.iter().any(meets) && !self.chain_lost(&[], std::slice::from_ref(t));
            if goes {
                self.textures.push(*t);
            }
            !goes
        });
        crate::waits::Fewer::Early.saved(before - globals.len() - textures.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(resource: usize, sync: [u32; 2], layout: [u32; 2]) -> Texture {
        let access = layout.map(|l| if l == LAYOUT_GENERIC_READ { ACCESS_SHADER_RESOURCE } else { 0x8 });
        Texture { sync, access, layout, resource: resource as *mut core::ffi::c_void, sub: WHOLE, flags: 0 }
    }

    const PIXEL: u32 = 0x10;
    const TARGET: u32 = 0x40;
    const G: u32 = LAYOUT_GENERIC_READ;

    #[test]
    fn ranges_fill_rectangles_in_any_order_and_chains_stay() {
        let t = |sub| Texture { sub, ..read(1, [TARGET, PIXEL], [LAYOUT_RENDER_TARGET, G]) };
        let mut all: Vec<_> = [4, 0, 2, 5, 1, 3].map(|n| t([n, 0, 0, 0, 0, 0])).into();
        merge_title(&mut all, |_| Some([3, 2, 1]));
        assert_eq!(all.iter().map(|t| t.sub).collect::<Vec<_>>(), [WHOLE]);
        let mut most: Vec<_> = [4, 0, 2, 1, 3].map(|n| t([n, 0, 0, 0, 0, 0])).into();
        merge_title(&mut most, |_| Some([3, 2, 1]));
        let mut named: Vec<u32> =
            (0..6).filter(|&n| most.iter().any(|t| subresource_in_range([3, 2, 1], t.sub, n))).collect();
        named.sort_unstable();
        assert_eq!((named, most.len() < 5), (vec![0, 1, 2, 3, 4], true));
        let mut chain = vec![t([0, 1, 0, 1, 0, 1]), t([1, 1, 0, 1, 0, 1]), t([0, 1, 0, 1, 0, 1])];
        merge_ranges(&mut chain);
        assert_eq!(chain.len(), 3);
        let mut other = vec![t([0, 1, 0, 1, 0, 1]), Texture { sync: [SYNC_ALL; 2], ..t([1, 1, 0, 1, 0, 1]) }];
        other.push(Texture { resource: 2 as *mut core::ffi::c_void, ..t([1, 1, 0, 1, 0, 1]) });
        merge_ranges(&mut other);
        assert_eq!(other.len(), 3);
        let begin = |sub| Texture { layout: [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET], ..t(sub) };
        let between = Texture { resource: 2 as *mut core::ffi::c_void, ..t([0, 1, 0, 1, 0, 1]) };
        let mut apart = vec![begin([0, 1, 0, 1, 0, 1]), between, begin([1, 1, 0, 1, 0, 1])];
        merge_ranges(&mut apart);
        assert_eq!(apart.len(), 3);
        let mut beside = vec![begin([0, 1, 0, 1, 0, 1]), begin([1, 1, 0, 1, 0, 1]), between];
        merge_ranges(&mut beside);
        assert_eq!(beside.len(), 2);
    }

    #[test]
    fn ranges_not_fully_said_may_be_any() {
        assert!(overlap([ALL_SUBRESOURCES, 0, 7, 1, 0, 0], [3, 0, 0, 0, 0, 0]));
        assert!(overlap([0, 1, 0, 1, 0, 0], [0, 1, 0, 1, 0, 1]));
        assert!(!overlap([2, 0, 0, 1, 0, 1], [3, 0, 0, 0, 0, 0]));
        assert!(!overlap([0, 1, 0, 1, 0, 1], [1, 1, 0, 1, 0, 1]));
    }

    #[test]
    fn a_global_barrier_holds_only_entries_that_keep_their_layout() {
        let unordered = Texture {
            access: [ACCESS_UNORDERED_ACCESS; 2],
            ..read(1, [SYNC_COMPUTE_SHADING; 2], [LAYOUT_UNORDERED_ACCESS; 2])
        };
        let moved = read(2, [TARGET, PIXEL], [LAYOUT_RENDER_TARGET, G]);
        let mut textures = vec![unordered, moved, Texture { flags: 1, ..unordered }];
        uncovered(&[FULL], &mut textures);
        assert_eq!(textures.len(), 2);
        let narrow = Global { sync: [SYNC_COMPUTE_SHADING, PIXEL], access: [ACCESS_UNORDERED_ACCESS; 2] };
        let mut textures = vec![unordered];
        uncovered(&[narrow], &mut textures);
        assert_eq!(textures.len(), 1);
        let mut textures = vec![Texture { access: [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS], ..unordered }];
        uncovered(&[FULL], &mut textures);
        assert_eq!(textures.len(), 1);
    }

    #[test]
    fn a_read_seen_already_is_left_out_and_the_next_write_waits_for_it() {
        let mut reads = Reads::default();
        assert!(!reads.left_out(&mut read(1, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), false, true));
        let mut made = read(2, [TARGET, SYNC_ALL_SHADING], [LAYOUT_RENDER_TARGET, G]);
        assert!(!reads.left_out(&mut made, false, true));
        assert!(reads.left_out(&mut read(2, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), false, true));
        assert!(!reads.left_out(&mut read(2, [PIXEL, SYNC_COPY], [G, G]), false, true));
        assert!(!reads.left_out(&mut read(2, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), true, true));
        let mut reads = Reads::default();
        assert!(!reads.left_out(&mut { made }, false, true));
        assert!(reads.left_out(&mut read(2, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), false, true));
        let mut globals = [Global { sync: [SYNC_COMPUTE_SHADING, PIXEL], access: [ACCESS_UNORDERED_ACCESS; 2] }];
        reads.widen(&mut globals);
        assert_eq!(globals[0].sync, [SYNC_COMPUTE_SHADING | PIXEL, PIXEL]);
        let mut write = read(2, [SYNC_COMPUTE_SHADING, TARGET], [G, LAYOUT_RENDER_TARGET]);
        assert!(!reads.left_out(&mut write, false, false));
        assert_eq!(write.sync, [SYNC_COMPUTE_SHADING | PIXEL, TARGET]);
        assert!(reads.is_empty() && reads.owed().is_empty());
    }

    #[test]
    fn what_no_later_barrier_took_is_said_at_the_end() {
        let mut reads = Reads::default();
        assert!(!reads.left_out(&mut read(2, [TARGET, SYNC_ALL_SHADING], [LAYOUT_RENDER_TARGET, G]), false, true));
        assert!(reads.left_out(&mut read(2, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), false, true));
        let part = [0, 1, 0, 1, 0, 1];
        let mut write = Texture { sub: part, ..read(2, [SYNC_COMPUTE_SHADING, TARGET], [G, LAYOUT_RENDER_TARGET]) };
        assert!(!reads.left_out(&mut write, false, true));
        assert_eq!(write.sync[0], SYNC_COMPUTE_SHADING | PIXEL);
        assert!(!reads.left_out(&mut read(2, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), false, true));
        let mut over = read(3, [SYNC_COMPUTE_SHADING, TARGET], [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        over.access[0] = ACCESS_NO_ACCESS;
        assert!(!reads.left_out(&mut over, false, true));
        assert_eq!(over.sync[0], SYNC_COMPUTE_SHADING | PIXEL);
        assert!(!reads.is_empty());
        reads.clear();
        assert!(reads.is_empty());
        assert!(!reads.left_out(&mut read(2, [TARGET, SYNC_ALL_SHADING], [LAYOUT_RENDER_TARGET, G]), false, true));
        assert!(reads.left_out(&mut read(2, [PIXEL, SYNC_COMPUTE_SHADING], [G, G]), false, true));
        let owed = reads.owed();
        let said = Global { sync: [PIXEL, SYNC_COMPUTE_SHADING], access: [ACCESS_SHADER_RESOURCE; 2] };
        assert_eq!(owed, [said]);
        assert!(said.global_takes());
    }

    #[test]
    fn of_a_call_that_has_to_wait_what_can_go_ahead_goes() {
        let g = Global { sync: [SYNC_COMPUTE_SHADING; 2], access: [ACCESS_UNORDERED_ACCESS; 2] };
        let first = read(1, [TARGET, PIXEL], [LAYOUT_RENDER_TARGET, G]);
        let mut held = Batch::default();
        assert!(held.try_merge(&[g], &[first]));
        let second = read(1, [PIXEL, TARGET], [G, LAYOUT_RENDER_TARGET]);
        let other = read(2, [TARGET, PIXEL], [LAYOUT_RENDER_TARGET, G]);
        assert!(!held.try_merge(&[g], &[second, other]));
        let (mut globals, mut textures) = (vec![g], vec![second, other]);
        held.take_early(&mut globals, &mut textures);
        assert_eq!((globals.len(), textures.len()), (0, 1));
        assert!(textures[0].resource == second.resource);
        assert_eq!((held.globals.len(), held.textures.len()), (1, 2));
        let begin = read(3, [TARGET, PIXEL], [LAYOUT_UNDEFINED, G]);
        let (mut globals, mut textures) = (vec![g], vec![second, begin]);
        held.take_early(&mut globals, &mut textures);
        assert_eq!((globals.len(), textures.len()), (1, 2));
    }
}
