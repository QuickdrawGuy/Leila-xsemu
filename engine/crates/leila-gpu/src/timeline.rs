#[cfg(all(windows, feature = "diagnostics"))]
mod hooks;
#[cfg(all(windows, feature = "diagnostics"))]
mod record;
#[cfg(all(windows, feature = "diagnostics"))]
mod report;

#[cfg(all(windows, feature = "diagnostics"))]
pub use hooks::import;
#[cfg(all(windows, feature = "diagnostics"))]
pub use record::{Span, span};
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) use record::{called, card_wait, on, polled, presented, sent, ticks, title_thread, told};

#[inline(always)]
pub(crate) fn point(_name: &'static str, _id: u64) {
    #[cfg(all(windows, feature = "diagnostics"))]
    if record::on() {
        let now = record::ticks();
        record::put(record::Kind::Point, _name, (now, now), _id, 0, 0);
    }
}

#[cfg(not(all(windows, feature = "diagnostics")))]
pub struct Span;

#[cfg(not(all(windows, feature = "diagnostics")))]
impl Span {
    #[inline(always)]
    pub fn next(&mut self, _name: &'static str) {}

    #[inline(always)]
    pub fn end(self) {}
}

#[cfg(not(all(windows, feature = "diagnostics")))]
#[inline(always)]
pub fn span(_name: &'static str) -> Span {
    Span
}
