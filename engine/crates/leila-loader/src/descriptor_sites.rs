use crate::heap_sites::Tls;

pub struct Site {
    pub window: usize,
    pub store: usize,
    pub store_len: u8,
    pub len: u16,
    pub digest: u64,
    pub tls: &'static [Tls],
}

#[rustfmt::skip]
pub const SITES: [Site; 6] = [
    Site { window: 0x4d9f04f, store: 10, store_len: 5, len: 21, digest: 0x24aaddbb91f5d641, tls: &[] },
    Site { window: 0x4d9f10d, store: 10, store_len: 5, len: 22, digest: 0x01c469e424969744, tls: &[] },
    Site { window: 0x4d9f19c, store: 12, store_len: 6, len: 26, digest: 0x5d1242630e29f130, tls: &[] },
    Site { window: 0x4eec95d, store: 11, store_len: 6, len: 23, digest: 0x4873c890f037004c, tls: &[] },
    Site { window: 0x4eeca08, store: 10, store_len: 6, len: 22, digest: 0xdafe62094030da4e, tls: &[] },
    Site { window: 0x4eeca82, store: 11, store_len: 6, len: 24, digest: 0xccfe4b9b6cb8f5b1, tls: &[] },
];
