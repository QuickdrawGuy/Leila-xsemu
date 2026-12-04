use super::{
    Attr, Bin, Fields, Inst, Lower, Operand, Reg, ResourceType, Role, RootType, Site, Source, Tag,
    UsedResource, V, Val, Value, Why,
};

impl<'a> Lower<'a> {
    fn slot_size(&mut self, src: &Source) -> Result<Option<V>, Why> {
        let Source::Loaded { load, first } = src else {
            return Ok(None);
        };
        let heap = self
            .scalar
            .get(load)
            .and_then(|a| self.x.native.layout.get(a.param))
            .is_some_and(|p| matches!(p.root, RootType::ResourceHeap));
        if !heap {
            return Ok(None);
        }
        let c = self.cur;
        let slot = self.heap_index(*load, *first, false)?;
        let last = self.s.m.i32(super::super::shader::SLOT_STRIDES_COUNT - 1);
        let slot = self.s.op(c, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[slot, last]);
        self.s.m.tag(slot, Tag::Clamp);
        let at = self.s.m.i32(super::super::shader::VIEW_SIZES_WORD);
        let slot = self.s.m.bin(c, Bin::Add, slot, at);
        Ok(Some(self.load_slot_word(super::super::shader::SLOT_STRIDES, slot)))
    }

    fn sized_view(&self, inst: &Inst, site: Site, code: u8, count: u32) -> Option<bool> {
        let dword = |k: u8| inst.write(Reg::S(code + k));
        let read = |v: Value| {
            self.x.p.blocks.iter().any(|b| {
                b.insts.iter().any(|i| i.reads.iter().any(|r| r.1 == v))
                    || b.phis.iter().any(|p| p.args.contains(&v))
            })
        };
        let only = |allowed: &[u8]| {
            (0..count as u8).all(|k| allowed.contains(&k) || !dword(k).is_some_and(read))
        };
        match count {
            8 => {
                const HEIGHT: u32 = 16 << 16 | 14;
                let v = dword(2)?;
                let height = self.x.p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
                    i.name() == "s_bfe_u32"
                        && i.reads.iter().any(|r| r.1 == v)
                        && matches!(&i.fields, Fields::Sop { src, .. }
                            if matches!(src.get(1), Some(Operand::Literal(HEIGHT))))
                });
                (height && only(&[1, 2, 3])).then_some(true)
            }
            4 => {
                let used = self.used_kind(&Source::Loaded { load: site, first: 0 })?;
                let a = self.scalar.get(&site)?;
                let buffer = used.dwords == 4
                    && a.dynamic.is_none()
                    && used.table_offset_dwords == a.offset / 4
                    && matches!(used.kind, ResourceType::Srv | ResourceType::Uav)
                    && used.stride > 4
                    && used.stride.is_multiple_of(4);
                (buffer && only(&[2])).then_some(false)
            }
            _ => None,
        }
    }

    fn view_address(&mut self, site: Site) -> Option<(V, V)> {
        use crate::emit::shader::USER_VIEW_ADDRESS;
        let a = self.scalar.get(&site).copied()?;
        let rp = *self.x.native.layout.get(a.param)?;
        if rp.root != RootType::Table || a.dynamic.is_some() || a.offset % 32 != 0 {
            return None;
        }
        let dword = a.offset / 4;
        let used = self
            .x
            .native
            .used
            .iter()
            .filter(|u| {
                u.root == RootType::Table
                    && u.user_data == rp.user_data
                    && u.table_offset_dwords <= dword
            })
            .max_by_key(|u| u.table_offset_dwords)?;
        if used.dwords != 4 || !matches!(used.kind, ResourceType::Srv | ResourceType::Uav) {
            return None;
        }
        let lo = self.host_word(RootType::Other(USER_VIEW_ADDRESS), rp.slot, dword);
        let hi = self.host_word(RootType::Other(USER_VIEW_ADDRESS + 1), rp.slot, dword);
        Some((lo, hi))
    }

    fn whole_heap_entry(&self, site: Site) -> bool {
        let Some(a) = self.scalar.get(&site) else { return false };
        if !self.x.native.layout.get(a.param).is_some_and(|p| p.root == RootType::ResourceHeap)
            || !a.offset.is_multiple_of(32)
        {
            return false;
        }
        [a.dynamic, a.dynamic2].into_iter().flatten().all(|index| {
            let Some(&block) = self.def_block.get(&index) else { return false };
            self.x.p.blocks[block].insts.iter().any(|i| {
                let Fields::Sop { dst: Some(Operand::Scalar { code, .. }), src, .. } = &i.fields else {
                    return false;
                };
                i.name() == "s_lshl_b32" && i.write(Reg::S(*code)) == Some(index)
                    && matches!(src.get(1), Some(Operand::Const(133..=159) | Operand::Literal(5..=31)))
            })
        })
    }

    fn reads_heap_address(&self, inst: &Inst, site: Site, code: u8) -> bool {
        if !self.whole_heap_entry(site) {
            return false;
        }
        let (Some(low), Some(high)) = (inst.write(Reg::S(code)), inst.write(Reg::S(code + 1))) else {
            return false;
        };
        let payload = [inst.write(Reg::S(code + 2)), inst.write(Reg::S(code + 3))];
        let mut masked = Vec::new();
        for b in &self.x.p.blocks {
            if b.phis.iter().any(|p| p.args.iter().any(|v| *v == high || payload.contains(&Some(*v)))) {
                return false;
            }
            for i in &b.insts {
                if i.reads.iter().any(|r| payload.contains(&Some(r.1))) {
                    return false;
                }
                if !i.reads.iter().any(|r| r.1 == high) {
                    continue;
                }
                let Fields::Sop { dst: Some(Operand::Scalar { code, .. }), src, .. } = &i.fields else {
                    return false;
                };
                if i.name() != "s_and_b32" || !src.iter().any(|op| matches!(op, Operand::Literal(0..=0xffff))) {
                    return false;
                }
                if src.contains(&Operand::Literal(0xffff)) {
                    masked.extend(i.write(Reg::S(*code)));
                }
            }
        }
        if masked.is_empty() {
            return false;
        }
        self.x.p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
            let Fields::Sop { src, .. } = &i.fields else { return false };
            let [Operand::Scalar { code, .. }, Operand::Const(136) | Operand::Literal(8)] = src.as_slice() else {
                return false;
            };
            i.name() == "s_lshr_b64" && i.read(Reg::S(*code)) == Some(low)
                && i.read(Reg::S(*code + 1)).is_some_and(|v| masked.contains(&v))
        })
    }

    fn heap_view_address(&mut self, site: Site) -> Result<(V, V), Why> {
        let slot = self.heap_index(site, 0, false)?;
        let h = self.s.root_srv_handle(crate::emit::shader::SLOT_VIEW_ADDRESSES);
        let zero = self.s.m.i32(0);
        let count = self.raw_dwords(h, zero, 1)[0];
        let slot = self.s.op(self.cur, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[slot, count]);
        self.s.m.tag(slot, Tag::Clamp);
        let one = self.s.m.i32(1);
        let entry = self.s.m.bin(self.cur, Bin::Add, slot, one);
        let three = self.s.m.i32(3);
        let byte = self.s.m.bin(self.cur, Bin::Shl, entry, three);
        let address = self.raw_dwords(h, byte, 2);
        Ok((address[0], address[1]))
    }

    pub(super) fn descriptor_data(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        const OTHER: Why = "a descriptor's address or format read as data";
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            ..
        } = inst.fields
        else {
            return Err("a scalar memory read as data");
        };
        let count = match inst.name().strip_prefix("s_load_dword") {
            Some("") => 1u32,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Err("a scalar memory read as data"),
        };
        let x = self.x;
        let uses = |of: Site| {
            x.res
                .descriptors
                .iter()
                .filter(|d| d.role == Role::Resource)
                .filter_map(move |d| {
                    d.source.leaves().into_iter().find_map(|l| match *l {
                        Source::Loaded { load, first } if load == of => Some((d.site, first)),
                        _ => None,
                    })
                })
        };
        let by_scalar_load = |u: &(Site, u8)| {
            matches!(x.p.blocks[u.0.0].insts[u.0.1].fields, Fields::Smem { .. })
        };
        let use_of = |of: Site| uses(of).find(|u| !by_scalar_load(u)).or_else(|| uses(of).next());
        let address = self.scalar.get(&site).copied();
        let twin = || {
            let a = address?;
            let same = |s: Site| x.p.blocks[s.0].insts[s.1].name() == inst.name();
            x.res
                .scalar
                .iter()
                .filter(|(s, b)| *s != site && *b == a && same(*s))
                .find_map(|(s, _)| use_of(*s))
        };
        let use_at = use_of(site).or_else(twin);
        let sized = match use_at {
            Some(_) => None,
            None => self.sized_view(inst, site, code, count),
        };
        let layers = inst.write(Reg::S(code + 4)).is_some_and(|v| self.read_as_number(v));
        let unused = if use_at.is_none() && sized.is_none() && count == 8 && !layers {
            self.unused_descriptor_kind(inst, site, code, count)
        } else {
            None
        };
        let (first, props, image, uav, used) = if let Some(kind) = unused {
            kind
        } else {
        let Some((at, first)) = use_at.or(sized.map(|_| (site, 0))) else {
            if self.x.res.lane_copied.contains(&site)
                && let Some(a) = self.scalar.get(&site).copied()
            {
                for k in 0..count {
                    let x = self.s.m.i32(a.offset / 4 + k);
                    self.write(inst, Reg::S(code + k as u8), x, None);
                }
                return Ok(());
            }
            let sampler = x.res.descriptors.iter().any(|d| {
                d.role == Role::Sampler
                    && d.source.leaves().into_iter().any(
                        |l| matches!(*l, Source::Loaded { load, .. } if load == site),
                    )
            });
            if sampler {
                self.stale.extend(inst.writes.iter().map(|w| w.1));
                return Err("a sampler's descriptor read as data");
            }
            let address_words = if count == 4 && self.reads_heap_address(inst, site, code) {
                Some(self.heap_view_address(site)?)
            } else if count <= 4 {
                self.view_address(site)
            } else {
                None
            };
            if let Some((lo, hi)) = address_words {
                for k in 0..count {
                    let reg = Reg::S(code + k as u8);
                    match k {
                        0 => self.write(inst, reg, lo, None),
                        1 => self.write(inst, reg, hi, None),
                        _ => {
                            if let Some(v) = inst.write(reg) {
                                self.vals.insert(v, Val::Missing(OTHER));
                                self.stale.insert(v);
                            }
                        }
                    }
                }
                return Ok(());
            }
            if std::env::var_os("LEILA_DESC_WHY").is_some() {
                eprintln!(
                    "DESC-WHY {:#x} {} scalar={:?} lane_copied={}",
                    inst.machine.offset,
                    inst.name(),
                    address,
                    self.x.res.lane_copied.contains(&site)
                );
            }
            return Err("a descriptor read only as data");
        };
        let src = Source::Loaded { load: site, first };
        let used = self.used_kind(&src);
        let ui: &Inst = &self.x.p.blocks[at.0].insts[at.1];
        let un = ui.name();
        let uav = un.contains("store")
            || un.contains("atomic")
            || used.is_some_and(|u| u.kind == ResourceType::Uav);
        let u = if uav { 0x1000 } else { 0 };
        let (props, image) = match &ui.fields {
            _ if sized.is_some_and(|image| image) => ((2 | u, 0x409), Some(2)),
            _ if sized.is_some() => ((11 | u, 0), None),
            Fields::Image { .. } if un.starts_with("image_bvh") => ((11, 0), None),
            Fields::Image { dim, .. } => {
                let kind = match dim {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    4 => 6,
                    5 => 7,
                    _ => return Err("an image dimension (cube or MSAA)"),
                };
                ((kind | u, 0x409), Some(kind))
            }
            Fields::Buffer { idxen, format, .. } => {
                let stride = used.map_or(0, |u| u.stride);
                let counted = inst
                    .write(Reg::S(code + first + 2))
                    .is_some_and(|v| self.read_as_number(v));
                let props = if un.starts_with("buffer_load_format")
                    || un.starts_with("buffer_store_format")
                {
                    (10 | u, 0x409)
                } else if !counted
                    && *idxen
                    && format.is_none()
                    && stride >= 4
                    && stride.is_multiple_of(4)
                {
                    (12 | u, stride)
                } else {
                    (11 | u, 0)
                };
                if used.is_some_and(|u| u.kind == ResourceType::Cbv) {
                    self.stale.extend(inst.writes.iter().map(|w| w.1));
                    return Err("a constant buffer's descriptor read as data");
                }
                (props, None)
            }
            Fields::Smem { .. } if used.is_some_and(|u| u.kind == ResourceType::Srv) => {
                ((11, 0), None)
            }
            Fields::Smem { .. } => {
                self.stale.extend(inst.writes.iter().map(|w| w.1));
                return Err("a constant buffer's descriptor read as data");
            }
            _ => return Err("a scalar memory read as data"),
        };
        (first, props, image, uav, used)
        };
        let src = Source::Loaded { load: site, first };
        let table_bytes = if image.is_none() && props.0 & 0xFF == 11 && super::super::shader::size_from_table() {
            self.slot_size(&src)?
        } else {
            None
        };
        let c = self.cur;
        let (h, d) = match table_bytes {
            Some(_) => (None, None),
            None => {
                let h = self.size_view_handle(site, first, &src, props, image.is_none())?;
                let i32t = self.s.t.i32;
                let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                let mip = if image.is_some() && !uav {
                    self.s.m.i32(0)
                } else {
                    self.s.m.undef(i32t)
                };
                let d = self
                    .s
                    .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
                (Some(h), Some(d))
            }
        };
        let field = |l: &mut Self, k: u32| l.s.m.extract(c, d.expect("a size query"), k);
        let words: Vec<(u32, V)> = match image {
            Some(kind) => {
                let one = self.s.m.i32(1);
                let w = field(self, 0);
                let (height, depth) = match kind {
                    1 => (one, one),
                    2 => (field(self, 1), one),
                    6 => (one, field(self, 1)),
                    _ => (field(self, 1), field(self, 2)),
                };
                let levels = if uav { one } else { field(self, 3) };
                let less = |l: &mut Self, x: V| l.s.m.bin(c, Bin::Sub, x, one);
                let (w, height, depth, levels) = (
                    less(self, w),
                    less(self, height),
                    less(self, depth),
                    less(self, levels),
                );
                let k = |l: &mut Self, v: u32| l.s.m.i32(v);
                let (k30, k2, k14, k16, mask) = (
                    k(self, 30),
                    k(self, 2),
                    k(self, 14),
                    k(self, 16),
                    k(self, 0x3FFF),
                );
                let d1 = self.s.m.bin(c, Bin::Shl, w, k30);
                let hi = self.s.m.bin(c, Bin::LShr, w, k2);
                let hi = self.s.m.bin(c, Bin::And, hi, mask);
                let ht = self.s.m.bin(c, Bin::Shl, height, k14);
                let d2 = self.s.m.bin(c, Bin::Or, hi, ht);
                let ty = [0, 8, 9, 0, 10, 0, 12, 13][kind as usize];
                let base = k(self, 0xFAC | ty << 28);
                let last = self.s.m.bin(c, Bin::Shl, levels, k16);
                let d3 = self.s.m.bin(c, Bin::Or, base, last);
                vec![(1, d1), (2, d2), (3, d3), (4, depth)]
            }
            None => {
                let n = match (table_bytes, h) {
                    (Some(n), _) => n,
                    (None, Some(h)) => {
                        let n = field(self, 0);
                        self.view_size_without_prefix(h, &src, n)
                    }
                    (None, None) => return Err("a size query"),
                };
                let stride = used.map_or(0, |u| u.stride);
                let counted = inst
                    .write(Reg::S(code + first + 2))
                    .is_some_and(|v| self.read_as_number(v));
                let n = if props.0 & 0xFF == 11 && stride > 1 {
                    let k = self.s.m.i32(stride);
                    self.s.m.bin(c, Bin::UDiv, n, k)
                } else if props.0 & 0xFF == 11
                    && counted
                    && let Some(stride) = self.slot_stride(&src)?
                {
                    let (i32t, one) = (self.s.t.i32, self.s.m.i32(1));
                    let k = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 39, &[stride, one]);
                    self.s.m.bin(c, Bin::UDiv, n, k)
                } else {
                    n
                };
                let mut words = vec![(2, n)];
                let computed = (0..2u8).any(|k| {
                    inst.write(Reg::S(code + first + k))
                        .is_some_and(|v| self.computed_with(v, 6))
                });
                if first == 0
                    && (computed || unused.is_some())
                    && let Some((lo, hi)) = self.view_address(site)
                {
                    words.extend([(0, lo), (1, hi)]);
                }
                words
            }
        };
        for k in 0..count {
            let rel = k.wrapping_sub(u32::from(first));
            match words.iter().find(|w| w.0 == rel) {
                Some(&(_, x)) => self.write(inst, Reg::S(code + k as u8), x, None),
                None => {
                    if let Some(v) = inst.write(Reg::S(code + k as u8)) {
                        self.vals.insert(v, Val::Missing(OTHER));
                        self.stale.insert(v);
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    fn unused_descriptor_kind(
        &self,
        inst: &Inst,
        site: Site,
        code: u8,
        count: u32,
    ) -> Option<(u8, (u32, u32), Option<u32>, bool, Option<&'a UsedResource>)> {
        if self.x.res.lane_copied.contains(&site)
            || self.x.res.descriptors.iter().any(|d| {
                d.role == Role::Sampler
                    && d.source.leaves().into_iter().any(
                        |l| matches!(*l, Source::Loaded { load, .. } if load == site),
                    )
            })
        {
            return None;
        }
        let used = self.used_kind(&Source::Loaded {
            load: site,
            first: 0,
        });
        if used.is_some_and(|u| !matches!(u.kind, ResourceType::Srv | ResourceType::Uav)) {
            return None;
        }
        let read = |k: u32| {
            inst.write(Reg::S(code + k as u8)).is_some_and(|v| {
                self.x
                    .p
                    .blocks
                    .iter()
                    .flat_map(|b| &b.insts)
                    .any(|i| i.reads.iter().any(|r| r.1 == v))
            })
        };
        let uav = used.is_some_and(|u| u.kind == ResourceType::Uav);
        let u = if uav { 0x1000 } else { 0 };
        match count {
            8 if (1..5).any(read) && used.is_none_or(|u| u.dwords == 8) => {
                Some((0, (2 | u, 0x409), Some(2), uav, used))
            }
            4 if read(2) && used.is_none_or(|u| u.dwords == 4) => {
                Some((0, (11 | u, 0), None, uav, used))
            }
            _ => None,
        }
    }
}
