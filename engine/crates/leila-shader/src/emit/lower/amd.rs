use super::super::bitcode::V;
use super::{Lower, Site, Source, Why};

impl Lower<'_> {
    pub(super) fn size_view_handle(
        &mut self,
        site: Site,
        first: u8,
        src: &Source,
        props: (u32, u32),
        buffer: bool,
    ) -> Result<V, Why> {
        if !buffer || self.x.res.waterfall.loads.contains(&site) {
            return self.handle(site, src, false, props);
        }
        let index = self.heap_index(site, first, false)?;
        let h = self.source_heap_handle(src, index, false, true, props, None);
        self.s.nonuniform_handles -= 1;
        Ok(h)
    }

    pub(super) fn size_heap_handle(&mut self, index: V, props: (u32, u32), twin: bool) -> V {
        let h = self.s.heap_handle_at(self.cur, index, false, true, props, twin);
        self.s.nonuniform_handles -= 1;
        h
    }
}
