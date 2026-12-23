#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    pub(super) generation: (u32, bool),
    pub(super) screen_fps: f64,
    pub(super) counted: bool,
    pub(super) height: u32,
    pub(super) recent: [f32; 32],
}

pub(super) const O_WHITE: [u8; 3] = [255, 255, 255];
pub(super) const O_LABEL: [u8; 3] = [244, 169, 210];
pub(super) const O_CORAL: [u8; 3] = [255, 158, 122];
