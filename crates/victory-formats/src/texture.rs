//! Follows AMD's address library (addrlib), as shipped in Mesa under
//! `src/amd/addrlib`, which carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    pub const SW_64KB_S_T: Swizzle = Swizzle(17);
    pub const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    pub const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_4KB_R_X: Swizzle = Swizzle(23);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    pub const SW_64KB_S_X: Swizzle = Swizzle(25);
    pub const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);

    pub fn block_log2(self) -> Option<u32> {
        Some(match self.0 {
            0 => 0,
            1 | 2 => 8,
            5 | 6 | 21..=23 => 12,
            9 | 10 | 17 | 18 | 24..=27 => 16,
            _ => return None,
        })
    }

    fn standard(self) -> bool {
        matches!(self.0, 1 | 5 | 9 | 17 | 21 | 25)
    }

    fn display(self) -> bool {
        matches!(self.0, 2 | 6 | 10 | 18 | 22 | 26)
    }

    fn z_order(self) -> bool {
        self.0 == 24
    }

    pub fn xor(self) -> bool {
        self.0 >= 16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unsupported,
    TooSmall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub dimension: Dimension,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    pub element_bytes: u32,
    pub block: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

fn dim(texels: u32, mip: u32, block: u32) -> u32 {
    (texels >> mip).max(1).div_ceil(block)
}

fn padded_dim(texels: u32, mip: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << mip)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    pub offset: u64,
    pub tail: Option<Tail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    pub offset: u32,
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub desc: Desc,
    pub block: [u32; 3],
    block_log2: [u8; 3],
    pub thick: bool,
    pub slices: u32,
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    pub first_tail_mip: u32,
    pub mips: Vec<Mip>,
    table: Option<TableRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripKind {
    Rows4x16,
    Rows2x32,
    Rows2x16,
    SingleRow,
}

struct SwizzleTable {
    axes: [Box<[u32]>; 3],
    run_bytes: usize,
    run_elems: usize,
    col_runs: Box<[u16]>,
    col_strips: Box<[u16]>,
    strip: StripKind,
}

#[derive(Clone, Copy)]
struct TableRef(&'static SwizzleTable);

impl PartialEq for TableRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for TableRef {}

impl std::fmt::Debug for TableRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwizzleTable")
            .field("run_bytes", &self.0.run_bytes)
            .field("strip", &self.0.strip)
            .finish()
    }
}

impl SwizzleTable {
    fn build(kind: usize, element_log2: u32, block_log2: u32) -> Self {
        let axes =
            pattern(kind, element_log2, block_log2).map(|bits| spread(&bits).into_boxed_slice());
        let elem_bytes = 1usize << element_log2;
        let bw = axes[0].len();
        let bh = axes[1].len();
        let mut run_elems = 1usize;
        while run_elems * 2 <= bw && axes[0][run_elems] as usize == run_elems * elem_bytes {
            run_elems *= 2;
        }
        let mut run_bytes = run_elems * elem_bytes;
        let runs_valid = run_bytes.is_power_of_two()
            && matches!(run_bytes, 4 | 8 | 16 | 32)
            && bw.is_multiple_of(run_elems)
            && (0..bw / run_elems).all(|c| {
                let base = axes[0][c * run_elems];
                (base as usize).is_multiple_of(run_bytes)
                    && (0..run_elems)
                        .all(|k| axes[0][c * run_elems + k] == base + (k * elem_bytes) as u32)
            })
            && axes[1]
                .iter()
                .all(|&o| (o as usize).is_multiple_of(run_bytes))
            && axes[2]
                .iter()
                .all(|&o| (o as usize).is_multiple_of(run_bytes));
        if !runs_valid {
            run_elems = 1;
            run_bytes = elem_bytes;
        }
        let col_runs: Box<[u16]> = (0..bw / run_elems)
            .map(|c| (axes[0][c * run_elems] as usize / run_bytes) as u16)
            .collect();

        let matches_strip = |rows: usize, strip_bytes: usize| {
            runs_valid
                && run_bytes * rows == strip_bytes
                && bh >= rows
                && bh.is_multiple_of(rows)
                && axes[0]
                    .iter()
                    .step_by(run_elems)
                    .all(|&o| (o as usize).is_multiple_of(strip_bytes))
                && (0..bh).step_by(rows).all(|y| {
                    let base = axes[1][y];
                    (base as usize).is_multiple_of(strip_bytes)
                        && (1..rows).all(|k| axes[1][y + k] == base + (k * run_bytes) as u32)
                })
        };
        let (strip, strip_div) = if run_bytes == 16 && matches_strip(4, 64) {
            (StripKind::Rows4x16, 64)
        } else if run_bytes == 32 && matches_strip(2, 64) {
            (StripKind::Rows2x32, 64)
        } else if run_bytes == 16 && matches_strip(2, 32) {
            (StripKind::Rows2x16, 32)
        } else {
            (StripKind::SingleRow, 0)
        };
        let col_strips: Box<[u16]> = if strip_div != 0 {
            (0..bw / run_elems)
                .map(|c| (axes[0][c * run_elems] as usize / strip_div) as u16)
                .collect()
        } else {
            Box::from([])
        };
        Self {
            axes,
            run_bytes,
            run_elems,
            col_runs,
            col_strips,
            strip,
        }
    }
}

static SWIZZLE_TABLES: LazyLock<[[[SwizzleTable; 3]; 5]; 3]> = LazyLock::new(|| {
    std::array::from_fn(|kind| {
        std::array::from_fn(|elem_log2| {
            std::array::from_fn(|block_idx| {
                SwizzleTable::build(kind, elem_log2 as u32, 8 + 4 * block_idx as u32)
            })
        })
    })
});

fn swizzle_table(kind: usize, element_log2: u32, block_log2: u32) -> TableRef {
    let block_idx = ((block_log2 - 8) / 4) as usize;
    TableRef(&SWIZZLE_TABLES[kind][element_log2 as usize][block_idx])
}

const MICRO: [[&[u8; 16]; 5]; 3] = [
    [
        b"x0x1x2x3y0y1y2y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1y2x2",
        b"------x0y0y1x1x2",
        b"--------y0y1x0x1",
    ],
    [
        b"x0x1x2y1y0y2x3y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1x2y2",
        b"------x0y0x1x2y1",
        b"--------x0y0x1y1",
    ],
    [
        b"x0x1z0y0z1y1x2z2",
        b"--x0z0y0z1y1x1z2",
        b"----x0y0z0y1x1z1",
        b"------x0z0y0x1z1",
        b"--------z0y0x0z1",
    ],
];

fn pattern(kind: usize, element_log2: u32, block_log2: u32) -> [Vec<u32>; 3] {
    let mut axes: [Vec<u32>; 3] = Default::default();
    let micro = MICRO[kind][element_log2 as usize];
    for bit in 0..8u32 {
        let (axis, index) = (micro[2 * bit as usize], micro[2 * bit as usize + 1]);
        let axis = match axis {
            b'x' => 0,
            b'y' => 1,
            b'z' => 2,
            _ => continue,
        };
        let index = usize::from(index - b'0');
        let to = &mut axes[axis];
        if to.len() <= index {
            to.resize(index + 1, 0);
        }
        to[index] = bit;
    }
    let order: &[usize] = if kind == 2 { &[1, 0, 2] } else { &[1, 0] };
    for (bit, axis) in (8..block_log2).zip(order.iter().cycle()) {
        axes[*axis].push(bit);
    }
    axes
}

fn spread(bits: &[u32]) -> Vec<u32> {
    (0..1u32 << bits.len())
        .map(|c| {
            bits.iter()
                .enumerate()
                .map(|(i, &to)| ((c >> i) & 1) << to)
                .sum()
        })
        .collect()
}

const MAX_MIPS: u32 = 16;

const MAX_EXTENT: u32 = 1 << 14;

const BLOCK_256_2D: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];
const BLOCK_256_3D: [[u32; 3]; 5] = [[8, 4, 8], [4, 4, 8], [4, 4, 4], [4, 2, 4], [2, 2, 4]];
const BLOCK_1K_3D: [[u32; 3]; 5] = [[16, 8, 8], [8, 8, 8], [8, 8, 4], [8, 4, 4], [4, 4, 4]];

impl Layout {
    pub fn new(desc: &Desc) -> Result<Layout, Error> {
        let d = *desc;
        let block_log2 = d.swizzle.block_log2().ok_or(Error::Invalid)?;
        let valid = (1..=MAX_EXTENT).contains(&d.width)
            && (1..=MAX_EXTENT).contains(&d.height)
            && (1..=MAX_EXTENT).contains(&d.depth)
            && (1..=MAX_MIPS).contains(&d.mips)
            && d.element_bytes.is_power_of_two()
            && d.element_bytes <= 16
            && matches!(d.block, 1 | 4)
            && d.samples.is_power_of_two()
            && d.samples <= 8
            && (d.samples == 1 || (d.dimension == Dimension::Tex2d && d.mips == 1))
            && (d.dimension != Dimension::Tex1d || d.height == 1)
            && (d.dimension != Dimension::Tex3d
                || matches!(d.swizzle.0, 0 | 5 | 9 | 17 | 21 | 24..=27));
        if !valid {
            return Err(Error::Invalid);
        }
        if block_log2 == 0 {
            Ok(Layout::linear(d))
        } else {
            Ok(Layout::tiled(d, block_log2))
        }
    }

    fn linear(d: Desc) -> Layout {
        let bpe = u64::from(d.element_bytes);
        let align = 256 / d.element_bytes;
        let three_d = d.dimension == Dimension::Tex3d;
        let mut mips = vec![];
        let mut offset = 0;
        for i in (0..d.mips).rev() {
            let h = padded_dim(d.height, i, d.block);
            let pitch = padded_dim(d.width, i, d.block).next_multiple_of(align);
            mips.push(Mip {
                width: dim(d.width, i, d.block),
                height: dim(d.height, i, d.block),
                depth: if three_d { dim(d.depth, i, 1) } else { 1 },
                pitch,
                rows: h,
                depth_pitch: if three_d { d.depth } else { 1 },
                offset,
                tail: None,
            });
            offset += u64::from(pitch) * u64::from(h) * bpe;
        }
        mips.reverse();
        Layout {
            desc: d,
            block: [align, 1, 1],
            block_log2: [align.trailing_zeros() as u8, 0, 0],
            thick: false,
            slices: d.depth,
            slice_size: offset,
            size: offset * u64::from(d.depth),
            alignment: 256,
            first_tail_mip: d.mips,
            mips,
            table: None,
        }
    }

    fn tiled(d: Desc, block_log2: u32) -> Layout {
        let element_log2 = d.element_bytes.trailing_zeros();
        let bpe = u64::from(d.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick = d.dimension == Dimension::Tex3d && (d.swizzle.standard() || d.swizzle.display());
        let block = if thick {
            let amp = (block_log2 - 10) / 3;
            let rest = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [b[0] << amp, b[1] << (amp + rest / 2), b[2] << (amp + u32::from(rest != 0))]
        } else {
            let samples_log2 = d.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = d.depth.next_multiple_of(block[2]);
        let three_d = d.dimension == Dimension::Tex3d;
        let mip_depth = |i: u32| if thick { padded_dim(d.depth, i, 1) } else { 1 };
        let depth_of = |i: u32| if three_d { dim(d.depth, i, 1) } else { 1 };
        let (width, height) = (|i| dim(d.width, i, d.block), |i| dim(d.height, i, d.block));
        let padded = |i| (padded_dim(d.width, i, d.block), padded_dim(d.height, i, d.block));
        let addressable = !d.swizzle.xor() && d.samples == 1;
        let table = addressable.then(|| {
            let kind = if thick {
                2
            } else {
                usize::from(d.swizzle.display())
            };
            swizzle_table(kind, element_log2, block_log2)
        });
        let mut mips = Vec::with_capacity(d.mips as usize);
        let mut first_tail_mip = d.mips;
        let mut slice_size = 0u64;
        if d.mips == 1 {
            let pitch = width(0).next_multiple_of(block[0]);
            let rows = height(0).next_multiple_of(block[1]);
            mips.push(Mip {
                width: width(0),
                height: height(0),
                depth: depth_of(0),
                pitch,
                rows,
                depth_pitch: if three_d { slices } else { 1 },
                offset: 0,
                tail: None,
            });
            slice_size = u64::from(pitch) * u64::from(rows) * bpe * u64::from(d.samples);
        } else {
            let mut tail_max = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_max[1] >>= 1,
                    1 => tail_max[0] >>= 1,
                    _ => tail_max[2] >>= 1,
                }
            } else {
                tail_max[0] >>= 1;
            }
            let effective = if thick {
                block_log2 - (block_log2 - 8) / 3
            } else {
                block_log2
            };
            let max_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            let mut fixed = tail_max;
            if d.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut sizes = [0u64; MAX_MIPS as usize];
            for i in 0..d.mips {
                let (w, h) = padded(i);
                if w <= fixed[0] && h <= fixed[1] && d.mips - i <= max_in_tail {
                    first_tail_mip = i;
                    slice_size += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = w.next_multiple_of(block[0]);
                let rows = h.next_multiple_of(block[1]);
                let depth = mip_depth(i).next_multiple_of(block[2]);
                let one = u64::from(pitch) * u64::from(rows) * bpe;
                slice_size += one;
                sizes[i as usize] = one * u64::from(block[2]);
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if three_d { depth } else { 1 },
                    offset: 0,
                    tail: None,
                });
            }
            let mut offset = if first_tail_mip < d.mips {
                block_bytes
            } else {
                0
            };
            for i in (0..first_tail_mip as usize).rev() {
                mips[i].offset = offset;
                offset += sizes[i];
            }
            let micro = if thick {
                let b = BLOCK_256_3D[element_log2 as usize];
                [b[0], b[1]]
            } else {
                BLOCK_256_2D[element_log2 as usize]
            };
            let (mut pitch, mut rows) = (tail_max[0], tail_max[1]);
            for i in first_tail_mip..d.mips {
                let m = max_in_tail - 1 - (i - first_tail_mip);
                let offset = if m > 6 { 16 << m } else { m << 8 };
                let bits = |from: u32| (0..6).map(|b| ((offset >> (from + 2 * b)) & 1) << b).sum();
                let (mut x, mut y): (u32, u32) = (bits(9), bits(8));
                if block_log2 & 1 != 0 {
                    std::mem::swap(&mut x, &mut y);
                    if element_log2 & 1 != 0 {
                        y = (y << 1) | (x & 1);
                        x >>= 1;
                    }
                }
                let tx = x * micro[0];
                let ty = y * micro[1];
                let tz = 0;
                let tail_offset = if thick {
                    if let Some(t) = table {
                        let axes = &t.0.axes;
                        axes[0][tx as usize] | axes[1][ty as usize] | axes[2][tz as usize]
                    } else {
                        (0..6)
                            .map(|b| (((y >> b) & 1) << (8 + 3 * b)) | (((x >> b) & 1) << (9 + 3 * b)))
                            .sum()
                    }
                } else {
                    offset
                };
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if thick {
                        mip_depth(i).next_multiple_of(BLOCK_256_3D[element_log2 as usize][2])
                    } else {
                        1
                    },
                    offset: 0,
                    tail: Some(Tail {
                        offset: tail_offset,
                        x: tx,
                        y: ty,
                        z: tz,
                    }),
                });
                pitch = (pitch >> 1).max(micro[0]);
                rows = (rows >> 1).max(micro[1]);
            }
        }
        let slice_size = slice_size * u64::from(block[2]);
        let slices = slices / block[2];
        Layout {
            desc: d,
            block,
            block_log2: [
                block[0].trailing_zeros() as u8,
                block[1].trailing_zeros() as u8,
                block[2].trailing_zeros() as u8,
            ],
            thick,
            slices,
            slice_size,
            size: slice_size * u64::from(slices),
            alignment: block_bytes,
            first_tail_mip,
            mips,
            table,
        }
    }

    pub fn addressable(&self) -> bool {
        self.desc.swizzle == Swizzle::LINEAR || self.table.is_some()
    }

    fn split(&self, z: u32) -> (u32, u32) {
        if self.thick {
            let bz = self.block_log2[2];
            (z >> bz, z & ((1 << bz) - 1))
        } else {
            (z, 0)
        }
    }

    pub fn offset(&self, mip: u32, x: u32, y: u32, z: u32) -> Result<u64, Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = if self.desc.dimension == Dimension::Tex3d {
            m.depth
        } else {
            self.slices
        };
        let inside = x < m.width && y < m.height && z < depth;
        if !inside || !self.addressable() {
            return Err(if inside {
                Error::Unsupported
            } else {
                Error::Invalid
            });
        }
        let (slice, z) = self.split(z);
        let base = u64::from(slice) * self.slice_size + m.offset;
        if self.desc.swizzle == Swizzle::LINEAR {
            let row = u64::from(y) * u64::from(m.pitch) + u64::from(x);
            return Ok(base + row * u64::from(self.desc.element_bytes));
        }
        Ok(base + self.row(m, y, z) + self.column(m, x))
    }

    fn row(&self, m: &Mip, y: u32, z: u32) -> u64 {
        let axes = &self.table.expect("addressable tiled layout").0.axes;
        let [bw_l2, bh_l2, _] = self.block_log2;
        let log2 = self.alignment.trailing_zeros();
        let y = y + m.tail.map_or(0, |t| t.y);
        let z = z + m.tail.map_or(0, |t| t.z);
        let blocks = u64::from(y >> bh_l2) * u64::from(m.pitch >> bw_l2);
        (blocks << log2) + u64::from(axes[1][(y & ((1 << bh_l2) - 1)) as usize] | axes[2][z as usize])
    }

    fn column(&self, m: &Mip, x: u32) -> u64 {
        let axes = &self.table.expect("addressable tiled layout").0.axes;
        let bw_l2 = self.block_log2[0];
        let x = x + m.tail.map_or(0, |t| t.x);
        (u64::from(x >> bw_l2) << self.alignment.trailing_zeros())
            + u64::from(axes[0][(x & ((1 << bw_l2) - 1)) as usize])
    }

    pub fn subresource_depth(&self, mip: u32) -> u32 {
        self.mips.get(mip as usize).map_or(0, |m| m.depth)
    }

    pub fn bytes_from(&self, first: u32) -> u64 {
        let whole = first == 0
            || self.slices != 1
            || self.thick
            || self.desc.dimension == Dimension::Tex3d
            || self.desc.samples != 1
            || first >= self.desc.mips;
        if whole {
            return self.size;
        }
        self.mips[first as usize..]
            .iter()
            .map(|m| match m.tail {
                Some(_) => self.alignment,
                None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(self.desc.element_bytes),
            })
            .max()
            .unwrap_or(self.size)
            .min(self.size)
    }

    pub fn detile(
        &self,
        tiled: &[u8],
        mip: u32,
        slice: u32,
        linear: &mut [u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<true>(tiled, linear, mip, slice, row_pitch, depth_pitch)
    }

    pub fn tile(
        &self,
        tiled: &mut [u8],
        mip: u32,
        slice: u32,
        linear: &[u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<false>(linear, tiled, mip, slice, row_pitch, depth_pitch)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk<const DETILE: bool>(
        &self,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if self.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= self.slices {
            return Err(Error::Invalid);
        }
        if !self.addressable() {
            return Err(Error::Unsupported);
        }
        let n = self.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let slice_len = (m.height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;
        if row_pitch < bytes || (depth > 1 && depth_pitch < slice_len) {
            return Err(Error::TooSmall);
        }
        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .and_then(|offset| offset.checked_add(slice_len))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        if tiled_len < self.bytes_from(mip) as usize || linear_len < need {
            return Err(Error::TooSmall);
        }
        if self.desc.swizzle == Swizzle::LINEAR {
            for z in 0..depth {
                let (s, _) = self.split(first + z);
                let base = u64::from(s) * self.slice_size + m.offset;
                let linear_z = z as usize * depth_pitch;
                const MAX_BATCH: usize = 64 * 1024;
                if m.pitch == m.width && row_pitch == bytes && slice_len <= MAX_BATCH {
                    copy_run::<DETILE>(src, dst, base as usize, linear_z, slice_len);
                    continue;
                }
                for y in 0..m.height {
                    let linear_row = linear_z + y as usize * row_pitch;
                    let tiled_row = (base + u64::from(y) * u64::from(m.pitch) * n as u64) as usize;
                    copy_run::<DETILE>(src, dst, tiled_row, linear_row, bytes);
                }
            }
            return Ok(());
        }

        let table = self.table.ok_or(Error::Unsupported)?.0;
        let block_log2 = self.alignment.trailing_zeros();
        let block_bytes = self.alignment as usize;

        if let Some(tail) = m.tail {
            thread_local! {
                static TAIL_RUNS: std::cell::RefCell<Vec<(usize, usize, usize)>> =
                    const { std::cell::RefCell::new(Vec::new()) };
            }
            let [tx, ty, tz] = [tail.x as usize, tail.y as usize, tail.z as usize];
            let w = m.width as usize;
            TAIL_RUNS.with(|runs| {
                let mut runs = runs.borrow_mut();
                runs.clear();
                let mut x = 0;
                while x < w {
                    let o = table.axes[0][tx + x] as usize;
                    let mut k = 1;
                    while x + k < w && table.axes[0][tx + x + k] as usize == o + k * n {
                        k += 1;
                    }
                    runs.push((o, x * n, k * n));
                    x += k;
                }
                let (body, last) = runs.split_at(runs.len().saturating_sub(1));
                let chunk_size = body.first().map(|run| run.2).filter(|&size| {
                    body.iter().all(|&(offset, _, len)| len == size && offset.is_multiple_of(size))
                });
                for z in 0..depth {
                    let (s, inner) = self.split(first + z);
                    let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                    let z_off = table.axes[2][tz + inner as usize] as usize;
                    let linear_z = z as usize * depth_pitch;
                    for y in 0..m.height as usize {
                        let tiled_row = base + ((table.axes[1][ty + y] as usize) | z_off);
                        let linear_row = linear_z + y * row_pitch;
                        match chunk_size {
                            Some(8) if tiled_row.is_multiple_of(8) => {
                                copy_runs::<8, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(16) if tiled_row.is_multiple_of(16) => {
                                copy_runs::<16, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(32) if tiled_row.is_multiple_of(32) => {
                                copy_runs::<32, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(64) if tiled_row.is_multiple_of(64) => {
                                copy_runs::<64, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(128) if tiled_row.is_multiple_of(128) => {
                                copy_runs::<128, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            _ => copy_runs::<0, DETILE>(src, dst, body, tiled_row, linear_row),
                        }
                        copy_runs::<0, DETILE>(src, dst, last, tiled_row, linear_row);
                    }
                }
            });
            return Ok(());
        }

        let bw = self.block[0] as usize;
        let bh = self.block[1] as usize;
        let blocks_per_row = (m.pitch >> self.block_log2[0]) as usize;
        let tile_rows = (m.height as usize).div_ceil(bh);
        let tile_cols = (m.width as usize).div_ceil(bw);

        let tile_row = |src: &[u8], dst: &mut [u8], dst_at: usize, z: u32, by: usize| {
            let (s, inner) = self.split(first + z);
            let base = (u64::from(s) * self.slice_size + m.offset) as usize;
            let z_off = table.axes[2][inner as usize] as usize;
            let linear_z = z as usize * depth_pitch;
            let y0 = by * bh;
            let tile_h = (m.height as usize - y0).min(bh);
            let tile_row_base = base + ((by * blocks_per_row) << block_log2);
            for bx in 0..tile_cols {
                let x0 = bx * bw;
                let tile_w = (m.width as usize - x0).min(bw);
                let block_start = tile_row_base + (bx << block_log2);
                let lin_base = linear_z + y0 * row_pitch + x0 * n - dst_at;
                let block = BlockCopy {
                    block_start,
                    block_bytes,
                    lin_base,
                    row_pitch,
                    elem_bytes: n,
                    z_off,
                    table,
                };
                copy_block::<DETILE>(src, dst, &block, tile_w, tile_h, block_log2);
            }
        };

        const PARALLEL_MIN_BYTES: usize = 16 << 20;
        let units = depth as usize * tile_rows;
        let unit_at = |u: usize| (u / tile_rows) * depth_pitch + (u % tile_rows) * bh * row_pitch;
        let total = depth as usize * m.height as usize * bytes;
        let ordered = depth == 1 || depth_pitch >= (m.height as usize - 1) * row_pitch + bytes;
        let wanted = if DETILE && ordered && units >= 8 && total >= PARALLEL_MIN_BYTES {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(4)
                .min(total / (2 << 20))
                .min(units)
        } else {
            1
        };
        let helpers = Helpers::take(&DETILE_HELPERS_BUSY, wanted.saturating_sub(1));
        let workers = 1 + helpers.0;
        if workers <= 1 {
            for u in 0..units {
                tile_row(src, dst, 0, (u / tile_rows) as u32, u % tile_rows);
            }
            return Ok(());
        }
        let per_band = units.div_ceil(workers);
        let end = need;
        let tile_row = &tile_row;
        std::thread::scope(|scope| {
            let mut rest = &mut dst[..end];
            let mut at = 0usize;
            let mut u0 = 0usize;
            while u0 < units {
                let u1 = (u0 + per_band).min(units);
                let band_end = if u1 < units { unit_at(u1) } else { end };
                let (band, tail) = std::mem::take(&mut rest).split_at_mut(band_end - at);
                rest = tail;
                let band_start = at;
                at = band_end;
                let mut run = move || {
                    for u in u0..u1 {
                        tile_row(src, band, band_start, (u / tile_rows) as u32, u % tile_rows);
                    }
                };
                if u1 < units {
                    scope.spawn(run);
                } else {
                    run();
                }
                u0 = u1;
            }
        });
        drop(helpers);
        Ok(())
    }
}

const DETILE_HELPERS: usize = 3;

static DETILE_HELPERS_BUSY: AtomicUsize = AtomicUsize::new(0);

struct Helpers<'a>(usize, &'a AtomicUsize);

impl<'a> Helpers<'a> {
    fn take(busy: &'a AtomicUsize, want: usize) -> Self {
        if want == 0 {
            return Helpers(0, busy);
        }
        let mut now = busy.load(Ordering::Relaxed);
        loop {
            let n = want.min(DETILE_HELPERS.saturating_sub(now));
            if n == 0 {
                return Helpers(0, busy);
            }
            match busy.compare_exchange_weak(now, now + n, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Helpers(n, busy),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Helpers<'_> {
    fn drop(&mut self) {
        if self.0 > 0 {
            self.1.fetch_sub(self.0, Ordering::AcqRel);
        }
    }
}

struct BlockCopy<'a> {
    block_start: usize,
    block_bytes: usize,
    lin_base: usize,
    row_pitch: usize,
    elem_bytes: usize,
    z_off: usize,
    table: &'a SwizzleTable,
}

fn copy_run<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    tiled: usize,
    linear: usize,
    len: usize,
) {
    let (from, to) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    dst[to..][..len].copy_from_slice(&src[from..][..len]);
}

fn copy_runs<const N: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    runs: &[(usize, usize, usize)],
    tiled_row: usize,
    linear_row: usize,
) {
    if N == 0 {
        for &(tiled, linear, len) in runs {
            copy_run::<DETILE>(src, dst, tiled_row + tiled, linear_row + linear, len);
        }
    } else if DETILE {
        let tiled = src.as_chunks::<N>().0;
        let linear = dst[linear_row..][..runs.len() * N].as_chunks_mut::<N>().0;
        for (out, &(offset, ..)) in linear.iter_mut().zip(runs) {
            *out = tiled[(tiled_row + offset) / N];
        }
    } else {
        let tiled = dst.as_chunks_mut::<N>().0;
        let linear = src[linear_row..][..runs.len() * N].as_chunks::<N>().0;
        for (input, &(offset, ..)) in linear.iter().zip(runs) {
            tiled[(tiled_row + offset) / N] = *input;
        }
    }
}

fn copy_block<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    block: &BlockCopy<'_>,
    tile_w: usize,
    tile_h: usize,
    block_log2: u32,
) {
    let table = block.table;
    let full_cols = tile_w / table.run_elems;
    let rem_start = full_cols * table.run_elems;
    let mut ly = 0usize;

    if full_cols > 0 {
        let col_strips = &table.col_strips[..full_cols.min(table.col_strips.len())];
        let strip_ok = !col_strips.is_empty()
            && match table.strip {
                StripKind::Rows4x16 | StripKind::Rows2x32 => block.z_off.is_multiple_of(64),
                StripKind::Rows2x16 => block.z_off.is_multiple_of(32),
                StripKind::SingleRow => false,
            };
        if strip_ok {
            ly = match block_log2 {
                16 => copy_strips::<1024, 2048, DETILE>(src, dst, block, tile_h, col_strips),
                12 => copy_strips::<64, 128, DETILE>(src, dst, block, tile_h, col_strips),
                8 => copy_strips::<4, 8, DETILE>(src, dst, block, tile_h, col_strips),
                _ => 0,
            };
        }

        let col_runs = &table.col_runs[..full_cols];
        let row_bytes = full_cols * table.run_bytes;
        while ly < tile_h {
            let yz = (table.axes[1][ly] as usize) | block.z_off;
            let lin_row = block.lin_base + ly * block.row_pitch;
            match table.run_bytes {
                32 => copy_row_runs::<32, DETILE>(
                    src,
                    dst,
                    block,
                    col_runs,
                    yz >> 5,
                    lin_row,
                    row_bytes,
                ),
                16 => copy_row_runs::<16, DETILE>(
                    src,
                    dst,
                    block,
                    col_runs,
                    yz >> 4,
                    lin_row,
                    row_bytes,
                ),
                8 => copy_row_runs::<8, DETILE>(
                    src,
                    dst,
                    block,
                    col_runs,
                    yz >> 3,
                    lin_row,
                    row_bytes,
                ),
                4 => copy_row_runs::<4, DETILE>(
                    src,
                    dst,
                    block,
                    col_runs,
                    yz >> 2,
                    lin_row,
                    row_bytes,
                ),
                other => unreachable!("run_bytes {other} is not 4, 8, 16 or 32"),
            }
            ly += 1;
        }
    }

    if rem_start < tile_w {
        for y in 0..tile_h {
            let yz = (table.axes[1][y] as usize) | block.z_off;
            let lin_row = block.lin_base + y * block.row_pitch;
            for x in rem_start..tile_w {
                let off = block.block_start + ((table.axes[0][x] as usize) | yz);
                copy_run::<DETILE>(
                    src,
                    dst,
                    off,
                    lin_row + x * block.elem_bytes,
                    block.elem_bytes,
                );
            }
        }
    }
}

fn copy_strips<const LINES64: usize, const CHUNKS32: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    block: &BlockCopy<'_>,
    tile_h: usize,
    col_strips: &[u16],
) -> usize {
    let table = block.table;
    let block_end = block.block_start + block.block_bytes;
    let mut ly = 0;
    match table.strip {
        StripKind::Rows4x16 => {
            let end = tile_h & !3;
            if DETILE {
                let tile64 = src[block.block_start..block_end].as_chunks::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][ly] as usize) | block.z_off) >> 6;
                    detile_strip_4x16::<LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &mut dst[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 4;
                }
            } else {
                let tile64 = dst[block.block_start..block_end].as_chunks_mut::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][ly] as usize) | block.z_off) >> 6;
                    tile_strip_4x16::<LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &src[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 4;
                }
            }
        }
        StripKind::Rows2x32 => {
            let end = tile_h & !1;
            if DETILE {
                let tile64 = src[block.block_start..block_end].as_chunks::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][ly] as usize) | block.z_off) >> 6;
                    detile_strip_2::<64, 32, LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &mut dst[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            } else {
                let tile64 = dst[block.block_start..block_end].as_chunks_mut::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][ly] as usize) | block.z_off) >> 6;
                    tile_strip_2::<64, 32, LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &src[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            }
        }
        StripKind::Rows2x16 => {
            let end = tile_h & !1;
            if DETILE {
                let tile32 = src[block.block_start..block_end].as_chunks::<32>().0;
                while ly < end {
                    let y_chunk = ((table.axes[1][ly] as usize) | block.z_off) >> 5;
                    detile_strip_2::<32, 16, CHUNKS32>(
                        tile32,
                        col_strips,
                        y_chunk,
                        &mut dst[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            } else {
                let tile32 = dst[block.block_start..block_end].as_chunks_mut::<32>().0;
                while ly < end {
                    let y_chunk = ((table.axes[1][ly] as usize) | block.z_off) >> 5;
                    tile_strip_2::<32, 16, CHUNKS32>(
                        tile32,
                        col_strips,
                        y_chunk,
                        &src[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            }
        }
        StripKind::SingleRow => {}
    }
    ly
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
fn transpose4x4_avx2(
    a0: __m256i,
    a1: __m256i,
    b0: __m256i,
    b1: __m256i,
    c0: __m256i,
    c1: __m256i,
    d0: __m256i,
    d1: __m256i,
) -> [[__m256i; 2]; 4] {
    [
        [
            _mm256_permute2x128_si256::<0x20>(a0, b0),
            _mm256_permute2x128_si256::<0x20>(c0, d0),
        ],
        [
            _mm256_permute2x128_si256::<0x31>(a0, b0),
            _mm256_permute2x128_si256::<0x31>(c0, d0),
        ],
        [
            _mm256_permute2x128_si256::<0x20>(a1, b1),
            _mm256_permute2x128_si256::<0x20>(c1, d1),
        ],
        [
            _mm256_permute2x128_si256::<0x31>(a1, b1),
            _mm256_permute2x128_si256::<0x31>(c1, d1),
        ],
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
fn transpose4x4_avx512(a: __m512i, b: __m512i, c: __m512i, d: __m512i) -> [__m512i; 4] {
    let ab_lo = _mm512_shuffle_i64x2::<0x44>(a, b);
    let ab_hi = _mm512_shuffle_i64x2::<0xEE>(a, b);
    let cd_lo = _mm512_shuffle_i64x2::<0x44>(c, d);
    let cd_hi = _mm512_shuffle_i64x2::<0xEE>(c, d);
    [
        _mm512_shuffle_i64x2::<0x88>(ab_lo, cd_lo),
        _mm512_shuffle_i64x2::<0xDD>(ab_lo, cd_lo),
        _mm512_shuffle_i64x2::<0x88>(ab_hi, cd_hi),
        _mm512_shuffle_i64x2::<0xDD>(ab_hi, cd_hi),
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn detile_strip_4x16_avx2(
    tile64: &[[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    d0: &mut [[u8; 16]],
    d1: &mut [[u8; 16]],
    d2: &mut [[u8; 16]],
    d3: &mut [[u8; 16]],
    mask: usize,
) -> usize {
    let n = col_strips.len();
    let mut i = 0;
    while i + 4 <= n {
        let idx0 = (y_line | usize::from(col_strips[i])) & mask;
        let idx1 = (y_line | usize::from(col_strips[i + 1])) & mask;
        let idx2 = (y_line | usize::from(col_strips[i + 2])) & mask;
        let idx3 = (y_line | usize::from(col_strips[i + 3])) & mask;
        unsafe {
            let p0 = tile64.as_ptr().add(idx0).cast::<u8>();
            let p1 = tile64.as_ptr().add(idx1).cast::<u8>();
            let p2 = tile64.as_ptr().add(idx2).cast::<u8>();
            let p3 = tile64.as_ptr().add(idx3).cast::<u8>();
            let t = transpose4x4_avx2(
                _mm256_loadu_si256(p0.cast()),
                _mm256_loadu_si256(p0.add(32).cast()),
                _mm256_loadu_si256(p1.cast()),
                _mm256_loadu_si256(p1.add(32).cast()),
                _mm256_loadu_si256(p2.cast()),
                _mm256_loadu_si256(p2.add(32).cast()),
                _mm256_loadu_si256(p3.cast()),
                _mm256_loadu_si256(p3.add(32).cast()),
            );
            for (row, out) in [&mut *d0, &mut *d1, &mut *d2, &mut *d3].into_iter().zip(t) {
                _mm256_storeu_si256(row.as_mut_ptr().add(i).cast(), out[0]);
                _mm256_storeu_si256(row.as_mut_ptr().add(i + 2).cast(), out[1]);
            }
        }
        i += 4;
    }
    i
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn detile_strip_4x16_avx512(
    tile64: &[[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    d0: &mut [[u8; 16]],
    d1: &mut [[u8; 16]],
    d2: &mut [[u8; 16]],
    d3: &mut [[u8; 16]],
    mask: usize,
) -> usize {
    let n = col_strips.len();
    let mut i = 0;
    while i + 4 <= n {
        let idx0 = (y_line | usize::from(col_strips[i])) & mask;
        let idx1 = (y_line | usize::from(col_strips[i + 1])) & mask;
        let idx2 = (y_line | usize::from(col_strips[i + 2])) & mask;
        let idx3 = (y_line | usize::from(col_strips[i + 3])) & mask;
        unsafe {
            let p0 = tile64.as_ptr().add(idx0).cast::<u8>();
            let p1 = tile64.as_ptr().add(idx1).cast::<u8>();
            let p2 = tile64.as_ptr().add(idx2).cast::<u8>();
            let p3 = tile64.as_ptr().add(idx3).cast::<u8>();
            let t = transpose4x4_avx512(
                _mm512_loadu_si512(p0.cast()),
                _mm512_loadu_si512(p1.cast()),
                _mm512_loadu_si512(p2.cast()),
                _mm512_loadu_si512(p3.cast()),
            );
            for (row, out) in [&mut *d0, &mut *d1, &mut *d2, &mut *d3].into_iter().zip(t) {
                _mm512_storeu_si512(row.as_mut_ptr().add(i).cast(), out);
            }
        }
        i += 4;
    }
    i
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tile_strip_4x16_avx2(
    tile64: &mut [[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    s0: &[[u8; 16]],
    s1: &[[u8; 16]],
    s2: &[[u8; 16]],
    s3: &[[u8; 16]],
    mask: usize,
) -> usize {
    let n = col_strips.len();
    let mut i = 0;
    while i + 4 <= n {
        let t = unsafe {
            let p0 = s0.as_ptr().add(i).cast::<u8>();
            let p1 = s1.as_ptr().add(i).cast::<u8>();
            let p2 = s2.as_ptr().add(i).cast::<u8>();
            let p3 = s3.as_ptr().add(i).cast::<u8>();
            transpose4x4_avx2(
                _mm256_loadu_si256(p0.cast()),
                _mm256_loadu_si256(p0.add(32).cast()),
                _mm256_loadu_si256(p1.cast()),
                _mm256_loadu_si256(p1.add(32).cast()),
                _mm256_loadu_si256(p2.cast()),
                _mm256_loadu_si256(p2.add(32).cast()),
                _mm256_loadu_si256(p3.cast()),
                _mm256_loadu_si256(p3.add(32).cast()),
            )
        };
        let idx = [
            (y_line | usize::from(col_strips[i])) & mask,
            (y_line | usize::from(col_strips[i + 1])) & mask,
            (y_line | usize::from(col_strips[i + 2])) & mask,
            (y_line | usize::from(col_strips[i + 3])) & mask,
        ];
        unsafe {
            for (k, out) in idx.into_iter().zip(t) {
                let p = tile64.as_mut_ptr().add(k).cast::<u8>();
                _mm256_storeu_si256(p.cast(), out[0]);
                _mm256_storeu_si256(p.add(32).cast(), out[1]);
            }
        }
        i += 4;
    }
    i
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn tile_strip_4x16_avx512(
    tile64: &mut [[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    s0: &[[u8; 16]],
    s1: &[[u8; 16]],
    s2: &[[u8; 16]],
    s3: &[[u8; 16]],
    mask: usize,
) -> usize {
    let n = col_strips.len();
    let mut i = 0;
    while i + 4 <= n {
        let t = unsafe {
            let p0 = s0.as_ptr().add(i).cast::<u8>();
            let p1 = s1.as_ptr().add(i).cast::<u8>();
            let p2 = s2.as_ptr().add(i).cast::<u8>();
            let p3 = s3.as_ptr().add(i).cast::<u8>();
            transpose4x4_avx512(
                _mm512_loadu_si512(p0.cast()),
                _mm512_loadu_si512(p1.cast()),
                _mm512_loadu_si512(p2.cast()),
                _mm512_loadu_si512(p3.cast()),
            )
        };
        let idx = [
            (y_line | usize::from(col_strips[i])) & mask,
            (y_line | usize::from(col_strips[i + 1])) & mask,
            (y_line | usize::from(col_strips[i + 2])) & mask,
            (y_line | usize::from(col_strips[i + 3])) & mask,
        ];
        unsafe {
            for (k, out) in idx.into_iter().zip(t) {
                let p = tile64.as_mut_ptr().add(k).cast::<u8>();
                _mm512_storeu_si512(p.cast(), out);
            }
        }
        i += 4;
    }
    i
}

#[inline(always)]
fn detile_strip_4x16<const BLOCK_LINES: usize>(
    tile64: &[[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    dst: &mut [u8],
    row_pitch: usize,
) {
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    let (row0, rest) = dst.split_at_mut(row_pitch);
    let (row1, rest) = rest.split_at_mut(row_pitch);
    let (row2, row3) = rest.split_at_mut(row_pitch);
    let d0 = row0[..strip_bytes].as_chunks_mut::<16>().0;
    let d1 = row1[..strip_bytes].as_chunks_mut::<16>().0;
    let d2 = row2[..strip_bytes].as_chunks_mut::<16>().0;
    let d3 = row3[..strip_bytes].as_chunks_mut::<16>().0;
    assert!(tile64.len() == BLOCK_LINES);
    assert!(d0.len() == n && d1.len() == n && d2.len() == n && d3.len() == n);
    let mut start = 0;
    #[cfg(target_arch = "x86_64")]
    if n >= 4 {
        if std::arch::is_x86_feature_detected!("avx512f") {
            start = unsafe {
                detile_strip_4x16_avx512(tile64, col_strips, y_line, d0, d1, d2, d3, mask)
            };
        } else if std::arch::is_x86_feature_detected!("avx2") {
            start = unsafe {
                detile_strip_4x16_avx2(tile64, col_strips, y_line, d0, d1, d2, d3, mask)
            };
        }
    }
    for i in start..n {
        let idx = y_line | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_LINES);
        let chunks = tile64[idx & mask].as_chunks::<16>().0;
        d0[i] = chunks[0];
        d1[i] = chunks[1];
        d2[i] = chunks[2];
        d3[i] = chunks[3];
    }
}

#[inline(always)]
fn tile_strip_4x16<const BLOCK_LINES: usize>(
    tile64: &mut [[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    src: &[u8],
    row_pitch: usize,
) {
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    let s0 = src[..strip_bytes].as_chunks::<16>().0;
    let s1 = src[row_pitch..][..strip_bytes].as_chunks::<16>().0;
    let s2 = src[2 * row_pitch..][..strip_bytes].as_chunks::<16>().0;
    let s3 = src[3 * row_pitch..][..strip_bytes].as_chunks::<16>().0;
    assert!(tile64.len() == BLOCK_LINES);
    assert!(s0.len() == n && s1.len() == n && s2.len() == n && s3.len() == n);
    let mut start = 0;
    #[cfg(target_arch = "x86_64")]
    if n >= 4 {
        if std::arch::is_x86_feature_detected!("avx512f") {
            start = unsafe {
                tile_strip_4x16_avx512(tile64, col_strips, y_line, s0, s1, s2, s3, mask)
            };
        } else if std::arch::is_x86_feature_detected!("avx2") {
            start = unsafe {
                tile_strip_4x16_avx2(tile64, col_strips, y_line, s0, s1, s2, s3, mask)
            };
        }
    }
    for i in start..n {
        let idx = y_line | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_LINES);
        let chunks = tile64[idx & mask].as_chunks_mut::<16>().0;
        chunks[0] = s0[i];
        chunks[1] = s1[i];
        chunks[2] = s2[i];
        chunks[3] = s3[i];
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn detile_strip_2x32_avx2(
    tile: *const u8,
    mask: usize,
    col_strips: &[u16],
    y_chunk: usize,
    d0: *mut u8,
    d1: *mut u8,
) {
    let n = col_strips.len();
    for i in 0..n {
        let idx = (y_chunk | usize::from(col_strips[i])) & mask;
        unsafe {
            let p = tile.add(idx * 64);
            _mm256_storeu_si256(d0.add(i * 32).cast(), _mm256_loadu_si256(p.cast()));
            _mm256_storeu_si256(d1.add(i * 32).cast(), _mm256_loadu_si256(p.add(32).cast()));
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tile_strip_2x32_avx2(
    tile: *mut u8,
    mask: usize,
    col_strips: &[u16],
    y_chunk: usize,
    s0: *const u8,
    s1: *const u8,
) {
    let n = col_strips.len();
    for i in 0..n {
        let idx = (y_chunk | usize::from(col_strips[i])) & mask;
        unsafe {
            let p = tile.add(idx * 64);
            _mm256_storeu_si256(p.cast(), _mm256_loadu_si256(s0.add(i * 32).cast()));
            _mm256_storeu_si256(p.add(32).cast(), _mm256_loadu_si256(s1.add(i * 32).cast()));
        }
    }
}

#[inline(always)]
fn detile_strip_2<const STRIP: usize, const RUN: usize, const BLOCK_CHUNKS: usize>(
    tile: &[[u8; STRIP]],
    col_strips: &[u16],
    y_chunk: usize,
    dst: &mut [u8],
    row_pitch: usize,
) {
    let mask = BLOCK_CHUNKS - 1;
    let n = col_strips.len();
    let strip_bytes = n * RUN;
    let (row0, row1) = dst.split_at_mut(row_pitch);
    let d0 = row0[..strip_bytes].as_chunks_mut::<RUN>().0;
    let d1 = row1[..strip_bytes].as_chunks_mut::<RUN>().0;
    assert!(tile.len() == BLOCK_CHUNKS && d0.len() == n && d1.len() == n);
    #[cfg(target_arch = "x86_64")]
    if RUN == 32 && STRIP == 64 && n != 0 && std::arch::is_x86_feature_detected!("avx2") {
        unsafe {
            detile_strip_2x32_avx2(
                tile.as_ptr().cast(),
                mask,
                col_strips,
                y_chunk,
                d0.as_mut_ptr().cast(),
                d1.as_mut_ptr().cast(),
            );
        }
        return;
    }
    for i in 0..n {
        let idx = y_chunk | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_CHUNKS);
        let chunks = tile[idx & mask].as_chunks::<RUN>().0;
        d0[i] = chunks[0];
        d1[i] = chunks[1];
    }
}

#[inline(always)]
fn tile_strip_2<const STRIP: usize, const RUN: usize, const BLOCK_CHUNKS: usize>(
    tile: &mut [[u8; STRIP]],
    col_strips: &[u16],
    y_chunk: usize,
    src: &[u8],
    row_pitch: usize,
) {
    let mask = BLOCK_CHUNKS - 1;
    let n = col_strips.len();
    let strip_bytes = n * RUN;
    let s0 = src[..strip_bytes].as_chunks::<RUN>().0;
    let s1 = src[row_pitch..][..strip_bytes].as_chunks::<RUN>().0;
    assert!(tile.len() == BLOCK_CHUNKS && s0.len() == n && s1.len() == n);
    #[cfg(target_arch = "x86_64")]
    if RUN == 32 && STRIP == 64 && n != 0 && std::arch::is_x86_feature_detected!("avx2") {
        unsafe {
            tile_strip_2x32_avx2(
                tile.as_mut_ptr().cast(),
                mask,
                col_strips,
                y_chunk,
                s0.as_ptr().cast(),
                s1.as_ptr().cast(),
            );
        }
        return;
    }
    for i in 0..n {
        let idx = y_chunk | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_CHUNKS);
        let chunks = tile[idx & mask].as_chunks_mut::<RUN>().0;
        chunks[0] = s0[i];
        chunks[1] = s1[i];
    }
}

#[inline]
fn copy_row_runs<const N: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    block: &BlockCopy<'_>,
    col_runs: &[u16],
    yz_run: usize,
    lin_row: usize,
    row_bytes: usize,
) {
    let block_end = block.block_start + block.block_bytes;
    if DETILE {
        let tiled = src[block.block_start..block_end].as_chunks::<N>().0;
        let mask = tiled.len() - 1;
        let linear = dst[lin_row..][..row_bytes].as_chunks_mut::<N>().0;
        for (out, &col) in linear.iter_mut().zip(col_runs) {
            let idx = yz_run | usize::from(col);
            debug_assert!(idx < tiled.len());
            *out = tiled[idx & mask];
        }
    } else {
        let tiled = dst[block.block_start..block_end].as_chunks_mut::<N>().0;
        let mask = tiled.len() - 1;
        let linear = src[lin_row..][..row_bytes].as_chunks::<N>().0;
        for (input, &col) in linear.iter().zip(col_runs) {
            let idx = yz_run | usize::from(col);
            debug_assert!(idx < tiled.len());
            tiled[idx & mask] = *input;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub bytes: u32,
    pub block: u32,
    pub stencil: bool,
}

pub fn format(dxgi: u32) -> Option<Format> {
    let (bytes, block, stencil) = match dxgi {
        1..=4 => (16, 1, false),
        9..=18 => (8, 1, false),
        19..=22 | 44..=47 => (4, 1, true),
        23..=43 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1, false),
        48..=59 | 85 | 86 | 115 => (2, 1, false),
        118..=120 => (2, 1, true),
        60..=65 | 190 => (1, 1, false),
        70..=72 | 79..=81 => (8, 4, false),
        73..=78 | 82..=84 | 94..=99 => (16, 4, false),
        _ => return None,
    };
    Some(Format {
        bytes,
        block,
        stencil,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    pub width: u32,
    pub height: u32,
    pub depth_or_array: u32,
    pub mips: u32,
    pub format: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub offset: u64,
    pub stencil: bool,
    pub layout: Layout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub planes: Vec<Plane>,
    pub size: u64,
    pub alignment: u64,
}

impl Texture {
    pub fn new(desc: &TextureDesc) -> Result<Texture, Error> {
        let f = format(desc.format).ok_or(Error::Invalid)?;
        let depth3d = if desc.dimension == Dimension::Tex3d {
            desc.depth_or_array
        } else {
            1
        };
        let mips = match desc.mips {
            0 => 32 - desc.width.max(desc.height).max(depth3d).max(1).leading_zeros(),
            n => n,
        };
        let plane = |bytes| Desc {
            dimension: desc.dimension,
            width: desc.width,
            height: desc.height,
            depth: desc.depth_or_array,
            mips,
            element_bytes: bytes,
            block: f.block,
            samples: desc.samples.max(1),
            swizzle: desc.swizzle,
        };
        let mut planes = vec![Plane {
            offset: 0,
            stencil: false,
            layout: Layout::new(&plane(f.bytes))?,
        }];
        if f.stencil {
            let layout = Layout::new(&plane(1))?;
            let offset = planes[0].layout.size.next_multiple_of(layout.alignment);
            planes.push(Plane {
                offset,
                stencil: true,
                layout,
            });
        }
        let last = &planes[planes.len() - 1];
        let size = last.offset + last.layout.size;
        let alignment = planes.iter().map(|p| p.layout.alignment).max().unwrap_or(1);
        Ok(Texture {
            planes,
            size,
            alignment,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn strip_vector_paths_match_scalar() {
        let n = 8usize;
        let lines_per_block = 16usize;
        let mask = lines_per_block - 1;
        let y_line = 0usize;
        let cols: Vec<u16> = vec![0, 5, 11, 2, 15, 8, 3, 13];
        let rows: Vec<Vec<u8>> = (0..4)
            .map(|r| {
                (0..n * 16)
                    .map(|i| ((r * 53 + i * 17 + 7) & 0xff) as u8)
                    .collect()
            })
            .collect();
        let chunks: Vec<Vec<[u8; 16]>> = rows
            .iter()
            .map(|row| {
                row.chunks_exact(16)
                    .map(|c| c.try_into().unwrap())
                    .collect()
            })
            .collect();
        let mut want_tile = vec![[0u8; 64]; lines_per_block];
        for (i, &c) in cols.iter().enumerate() {
            let idx = (y_line | usize::from(c)) & mask;
            for r in 0..4 {
                want_tile[idx][r * 16..r * 16 + 16].copy_from_slice(&chunks[r][i]);
            }
        }
        let check_tile = |got: &[[u8; 64]]| assert_eq!(got, want_tile.as_slice());
        let check_detile = |out: &[Vec<[u8; 16]>; 4]| {
            for r in 0..4 {
                for i in 0..n {
                    assert_eq!(out[r][i], chunks[r][i], "row {r} chunk {i}");
                }
            }
        };
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                let mut got = vec![[0u8; 64]; lines_per_block];
                assert_eq!(
                    tile_strip_4x16_avx2(
                        &mut got,
                        &cols,
                        y_line,
                        &chunks[0],
                        &chunks[1],
                        &chunks[2],
                        &chunks[3],
                        mask,
                    ),
                    n
                );
                check_tile(&got);
                let mut out: [Vec<[u8; 16]>; 4] =
                    std::array::from_fn(|_| vec![[0u8; 16]; n]);
                let [o0, o1, o2, o3] = &mut out;
                assert_eq!(
                    detile_strip_4x16_avx2(
                        &want_tile,
                        &cols,
                        y_line,
                        o0.as_mut_slice(),
                        o1.as_mut_slice(),
                        o2.as_mut_slice(),
                        o3.as_mut_slice(),
                        mask,
                    ),
                    n
                );
                check_detile(&out);
            }
        }
        if std::arch::is_x86_feature_detected!("avx512f") {
            unsafe {
                let mut got = vec![[0u8; 64]; lines_per_block];
                assert_eq!(
                    tile_strip_4x16_avx512(
                        &mut got,
                        &cols,
                        y_line,
                        &chunks[0],
                        &chunks[1],
                        &chunks[2],
                        &chunks[3],
                        mask,
                    ),
                    n
                );
                check_tile(&got);
                let mut out: [Vec<[u8; 16]>; 4] =
                    std::array::from_fn(|_| vec![[0u8; 16]; n]);
                let [o0, o1, o2, o3] = &mut out;
                assert_eq!(
                    detile_strip_4x16_avx512(
                        &want_tile,
                        &cols,
                        y_line,
                        o0.as_mut_slice(),
                        o1.as_mut_slice(),
                        o2.as_mut_slice(),
                        o3.as_mut_slice(),
                        mask,
                    ),
                    n
                );
                check_detile(&out);
            }
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            let line_bytes: Vec<[u8; 64]> = (0..lines_per_block)
                .map(|l| std::array::from_fn(|i| ((l * 41 + i * 7 + 3) & 0xff) as u8))
                .collect();
            let cols2: Vec<u16> = vec![2, 9, 14, 4, 0, 12, 7, 1];
            let s0: Vec<u8> = (0..n * 32).map(|i| (i * 11 + 5) as u8).collect();
            let s1: Vec<u8> = (0..n * 32).map(|i| (i * 23 + 9) as u8).collect();
            unsafe {
                let mut d0 = vec![0u8; n * 32];
                let mut d1 = vec![0u8; n * 32];
                detile_strip_2x32_avx2(
                    line_bytes.as_ptr().cast(),
                    mask,
                    &cols2,
                    y_line,
                    d0.as_mut_ptr(),
                    d1.as_mut_ptr(),
                );
                for (i, &c) in cols2.iter().enumerate() {
                    let line = &line_bytes[(y_line | usize::from(c)) & mask];
                    assert_eq!(&d0[i * 32..i * 32 + 32], &line[..32]);
                    assert_eq!(&d1[i * 32..i * 32 + 32], &line[32..]);
                }
                let mut got = vec![[0u8; 64]; lines_per_block];
                tile_strip_2x32_avx2(
                    got.as_mut_ptr().cast(),
                    mask,
                    &cols2,
                    y_line,
                    s0.as_ptr(),
                    s1.as_ptr(),
                );
                for (i, &c) in cols2.iter().enumerate() {
                    let line = &got[(y_line | usize::from(c)) & mask];
                    assert_eq!(&line[..32], &s0[i * 32..i * 32 + 32]);
                    assert_eq!(&line[32..], &s1[i * 32..i * 32 + 32]);
                }
            }
        }
    }

    fn verify_roundtrip(desc: Desc, mip: u32, slice: u32, extra_pitch: usize) {
        verify_roundtrip_after(desc, mip, slice, extra_pitch, &|| {});
    }

    fn verify_roundtrip_after(
        desc: Desc,
        mip: u32,
        slice: u32,
        extra_pitch: usize,
        ready: &dyn Fn(),
    ) {
        let layout = Layout::new(&desc).expect("valid layout");
        let m = &layout.mips[mip as usize];
        let n = desc.element_bytes as usize;
        let row_bytes = m.width as usize * n;
        let row_pitch = row_bytes + extra_pitch;
        let depth_pitch = row_pitch * m.height as usize;

        let mut tiled = vec![0u8; layout.size as usize];
        for (i, b) in tiled.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(131) ^ (i >> 7)) & 0xFF) as u8;
        }
        let mut linear = vec![0xAAu8; depth_pitch * m.depth as usize];
        ready();
        layout
            .detile(&tiled, mip, slice, &mut linear, row_pitch, depth_pitch)
            .expect("detile");

        let step_x = (m.width / 17).max(1);
        let step_y = (m.height / 17).max(1);
        for z in 0..m.depth {
            let z_coord = if desc.dimension == Dimension::Tex3d {
                z
            } else {
                slice
            };
            for y in (0..m.height).step_by(step_y as usize) {
                for x in (0..m.width).step_by(step_x as usize) {
                    let off = layout.offset(mip, x, y, z_coord).unwrap() as usize;
                    let lin = z as usize * depth_pitch + y as usize * row_pitch + x as usize * n;
                    assert_eq!(&linear[lin..lin + n], &tiled[off..off + n]);
                }
            }
        }

        let mut retiled = vec![0u8; layout.size as usize];
        layout
            .tile(&mut retiled, mip, slice, &linear, row_pitch, depth_pitch)
            .expect("tile");
        let mut redetiled = vec![0x55u8; depth_pitch * m.depth as usize];
        layout
            .detile(&retiled, mip, slice, &mut redetiled, row_pitch, depth_pitch)
            .expect("re-detile");
        for z in 0..m.depth as usize {
            for y in 0..m.height as usize {
                let off = z * depth_pitch + y * row_pitch;
                assert_eq!(
                    &redetiled[off..off + row_bytes],
                    &linear[off..off + row_bytes]
                );
            }
        }
    }

    fn thick_rgba8(width: u32, height: u32, depth: u32, mips: u32) -> Layout {
        let tex = Texture::new(&TextureDesc {
            dimension: Dimension::Tex3d,
            width,
            height,
            depth_or_array: depth,
            mips,
            format: 28,
            samples: 1,
            swizzle: Swizzle(9),
        })
        .unwrap();
        let l = tex.planes[0].layout.clone();
        assert!(l.thick);
        assert_eq!(l.block, [32, 32, 16]);
        l
    }

    #[test]
    fn thick_3d_slabs_repeat_the_whole_chain_like_addrlib() {
        let l = thick_rgba8(64, 64, 32, 0);
        assert_eq!(l.first_tail_mip, 2);
        assert_eq!(l.slices, 2);
        assert_eq!(l.slice_size, 0x60000);
        assert_eq!(l.size, 0xC0000);
        assert_eq!(l.mips[1].offset, 0x10000);
        assert_eq!(l.mips[0].offset, 0x20000);
        assert_eq!(l.offset(0, 0, 0, 0).unwrap(), 0x20000);
        assert_eq!(l.offset(0, 0, 0, 16).unwrap(), 0x80000);
        assert_eq!(l.offset(1, 0, 0, 0).unwrap(), 0x10000);
        let tail = l.mips[2].tail.unwrap();
        assert_eq!(l.offset(2, 0, 0, 0).unwrap(), u64::from(tail.offset));
    }

    #[test]
    fn thick_3d_partial_last_slab_takes_a_whole_slab() {
        let l = thick_rgba8(64, 64, 17, 0);
        assert_eq!(l.first_tail_mip, 2);
        assert_eq!(l.slices, 2);
        assert_eq!(l.slice_size, 0x60000);
        assert_eq!(l.size, 0xC0000);
        assert_eq!(l.mips[0].depth, 17);
        assert_eq!(l.offset(0, 0, 0, 16).unwrap(), 0x80000);
        assert_eq!(l.offset(0, 0, 0, 17), Err(Error::Invalid));
        let l = thick_rgba8(64, 64, 17, 1);
        assert_eq!((l.slices, l.slice_size, l.size), (2, 0x40000, 0x80000));
        assert_eq!(l.offset(0, 0, 0, 16).unwrap(), 0x40000);
    }

    #[test]
    fn thick_3d_shallower_than_a_block_takes_one_slab() {
        let l = thick_rgba8(64, 64, 8, 0);
        assert_eq!(l.first_tail_mip, 2);
        assert_eq!((l.slices, l.slice_size, l.size), (1, 0x60000, 0x60000));
        assert_eq!(l.mips[0].offset, 0x20000);
        let last = l.offset(0, 0, 0, 7).unwrap();
        assert!((0x20000..0x30000).contains(&last) && last != 0x20000);
        assert_eq!(l.offset(0, 0, 0, 8), Err(Error::Invalid));
        let l = thick_rgba8(64, 64, 8, 1);
        assert_eq!((l.slices, l.slice_size, l.size), (1, 0x40000, 0x40000));
    }

    #[test]
    fn thick_3d_deep_tail_repeats_in_every_slab() {
        let l = thick_rgba8(16, 16, 64, 0);
        assert_eq!(l.first_tail_mip, 0);
        assert_eq!(l.slices, 4);
        assert_eq!(l.slice_size, 0x10000);
        assert_eq!(l.size, 0x40000);
        let first = l.offset(0, 0, 0, 0).unwrap();
        assert!(first < 0x10000);
        for s in 1..4 {
            let slab = first + 0x10000 * u64::from(s);
            assert_eq!(l.offset(0, 0, 0, 16 * s).unwrap(), slab);
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_small_odd_and_large_parallel_mips() {
        verify_roundtrip(
            Desc {
                dimension: Dimension::Tex2d,
                width: 300,
                height: 204,
                depth: 1,
                mips: 4,
                element_bytes: 16,
                block: 4,
                samples: 1,
                swizzle: Swizzle::SW_64KB_S,
            },
            0,
            0,
            64,
        );

        verify_roundtrip(
            Desc {
                dimension: Dimension::Tex2d,
                width: 2048,
                height: 1024,
                depth: 1,
                mips: 1,
                element_bytes: 16,
                block: 4,
                samples: 1,
                swizzle: Swizzle::SW_64KB_D,
            },
            0,
            0,
            256,
        );

        verify_roundtrip(
            Desc {
                dimension: Dimension::Tex2d,
                width: 512,
                height: 512,
                depth: 1,
                mips: 1,
                element_bytes: 4,
                block: 1,
                samples: 1,
                swizzle: Swizzle::SW_64KB_S,
            },
            0,
            0,
            0,
        );
    }

    #[test]
    fn detile_of_a_large_mip_bands_its_tile_rows() {
        for extra_pitch in [0, 64] {
            verify_roundtrip(
                Desc {
                    dimension: Dimension::Tex2d,
                    width: 2048,
                    height: 2048,
                    depth: 1,
                    mips: 1,
                    element_bytes: 4,
                    block: 1,
                    samples: 1,
                    swizzle: Swizzle::SW_64KB_S,
                },
                0,
                0,
                extra_pitch,
            );
        }
    }

    #[test]
    fn detile_of_a_3d_mip_bands_rows_across_its_slices() {
        for extra_pitch in [0, 64] {
            verify_roundtrip(
                Desc {
                    dimension: Dimension::Tex3d,
                    width: 256,
                    height: 256,
                    depth: 64,
                    mips: 1,
                    element_bytes: 4,
                    block: 1,
                    samples: 1,
                    swizzle: Swizzle::SW_64KB_S,
                },
                0,
                0,
                extra_pitch,
            );
        }
    }

    #[test]
    fn detile_helpers_are_bounded_across_callers() {
        let busy = AtomicUsize::new(0);
        let a = Helpers::take(&busy, 3);
        assert_eq!(a.0, 3);
        let b = Helpers::take(&busy, 3);
        assert_eq!(b.0, 0, "a spent budget gives none: the detile runs inline");
        drop(a);
        let c = Helpers::take(&busy, 2);
        let d = Helpers::take(&busy, 3);
        assert_eq!((c.0, d.0), (2, 1), "only what is free");
        drop((b, c, d));
        assert_eq!(busy.load(Ordering::SeqCst), 0);

        let peak = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..2000 {
                        let h = Helpers::take(&busy, 3);
                        peak.fetch_max(busy.load(Ordering::SeqCst), Ordering::SeqCst);
                        drop(h);
                    }
                });
            }
        });
        assert!(peak.load(Ordering::SeqCst) <= DETILE_HELPERS);
        assert_eq!(busy.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn large_detiles_at_once_share_the_helpers() {
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for extra_pitch in [0, 64, 0, 64] {
                let start = &start;
                s.spawn(move || {
                    verify_roundtrip_after(
                        Desc {
                            dimension: Dimension::Tex2d,
                            width: 2048,
                            height: 2048,
                            depth: 1,
                            mips: 1,
                            element_bytes: 4,
                            block: 1,
                            samples: 1,
                            swizzle: Swizzle::SW_64KB_S,
                        },
                        0,
                        0,
                        extra_pitch,
                        &|| {
                            start.wait();
                        },
                    );
                });
            }
        });
    }

    #[test]
    fn volume_depth_pitch_must_cover_the_last_active_row() {
        let pixels = [1, 2, 0xcc, 0xcc, 3, 4, 5, 6, 0xcc, 0xcc, 7, 8];
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex3d,
                depth: 2,
                width: 2,
                height: 2,
                mips: 2,
                element_bytes: 1,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            let mut tiled = vec![0xaa; layout.size as usize];
            let mut back = [0xcc; 12];
            for pitch in [0, 5] {
                assert_eq!(
                    layout.tile(&mut tiled, 0, 0, &pixels, 4, pitch),
                    Err(Error::TooSmall)
                );
                assert!(tiled.iter().all(|&b| b == 0xaa));
                assert_eq!(
                    layout.detile(&tiled, 0, 0, &mut back, 4, pitch),
                    Err(Error::TooSmall)
                );
                assert_eq!(back, [0xcc; 12]);
            }
            layout.tile(&mut tiled, 0, 0, &pixels, 4, 6).unwrap();
            layout.detile(&tiled, 0, 0, &mut back, 4, 6).unwrap();
            assert_eq!(back, pixels);
            layout.tile(&mut tiled, 1, 0, &[42], 1, 0).unwrap();
            let mut mip = [0];
            layout.detile(&tiled, 1, 0, &mut mip, 1, 0).unwrap();
            assert_eq!(mip, [42]);
        }
    }

    #[test]
    fn linear_copies_match_rows_across_slice_and_row_padding() {
        let cases = [(128, 512, 256), (128, 514, 256), (128, 8, 263), (126, 8, 252), (126, 8, 256)];
        for (width, height, row_pitch) in cases {
            let d = desc(Dimension::Tex3d, [width, height, 4], 3, 4, 1, Swizzle::LINEAR);
            let layout = Layout::new(&d).unwrap();
            let mip = &layout.mips[1];
            let depth_pitch = row_pitch * mip.height as usize + 11;
            let mut tiled = vec![0; layout.size as usize];
            fill_pattern(&mut tiled, 17);
            let mut linear = vec![0xab; depth_pitch * mip.depth as usize];
            let mut expected = linear.clone();
            reference_walk::<true>(&layout, &tiled, &mut expected, 1, 0, row_pitch, depth_pitch).unwrap();
            layout.detile(&tiled, 1, 0, &mut linear, row_pitch, depth_pitch).unwrap();
            assert_eq!(linear, expected);

            tiled.fill(0xcd);
            let mut expected = tiled.clone();
            reference_walk::<false>(&layout, &linear, &mut expected, 1, 0, row_pitch, depth_pitch)
                .unwrap();
            layout
                .tile(&mut tiled, 1, 0, &linear, row_pitch, depth_pitch)
                .unwrap();
            assert_eq!(tiled, expected);
        }
    }

    #[test]
    fn thick_3d_mip_chain_shrinks_and_round_trips() {
        let tex = Texture::new(&TextureDesc {
            dimension: Dimension::Tex3d,
            width: 128,
            height: 128,
            depth_or_array: 64,
            mips: 0,
            format: 28,
            samples: 1,
            swizzle: Swizzle(9),
        })
        .unwrap();
        let l = &tex.planes[0].layout;
        assert!(l.thick);
        assert_eq!(l.block, [32, 32, 16]);
        assert_eq!(l.first_tail_mip, 3);
        assert_eq!(l.mips[2].offset, 64 * 1024);
        assert_eq!(l.mips[1].offset, 128 * 1024);
        assert_eq!(l.mips[0].offset, 384 * 1024);
        assert_eq!(l.slice_size, 1408 * 1024);
        assert_eq!(l.size, 4 * 1408 * 1024);

        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut tiled = vec![0u8; l.size as usize];
        for mip in 0..l.mips.len() as u32 {
            let m = &l.mips[mip as usize];
            if let Some(t) = m.tail {
                assert_eq!(u64::from(t.offset), l.offset(mip, 0, 0, 0).unwrap());
            } else {
                let slab = u64::from(m.pitch) * u64::from(m.rows) * 16 * 4;
                for s in 0..u64::from(m.depth_pitch / 16) {
                    let start = s * l.slice_size + m.offset;
                    ranges.push((start, start + slab));
                }
            }
            let row_pitch = m.width as usize * 4;
            let depth_pitch = m.height as usize * row_pitch;
            let linear_len = m.depth as usize * depth_pitch;
            let src: Vec<u8> = (0..linear_len)
                .map(|i| ((i as u32 + mip * 17) & 0xff) as u8)
                .collect();
            l.tile(&mut tiled, mip, 0, &src, row_pitch, depth_pitch)
                .unwrap();
            let mut roundtrip = vec![0u8; linear_len];
            l.detile(&tiled, mip, 0, &mut roundtrip, row_pitch, depth_pitch)
                .unwrap();
            assert_eq!(roundtrip, src, "mip {mip} 3D round-trip mismatch");
        }
        ranges.sort_by_key(|r| r.0);
        for w in ranges.windows(2) {
            assert!(w[0].1 <= w[1].0, "overlapping mips: {:?} vs {:?}", w[0], w[1]);
        }
        assert!(ranges.iter().all(|&(start, _)| start >= l.alignment));
    }

    #[test]
    fn console_formats_189_to_191_have_layouts() {
        for (console, standard) in [(189, 28), (191, 28), (190, 61)] {
            for (dimension, width, height, depth, swizzle, mips) in [
                (Dimension::Tex2d, 256, 128, 4, Swizzle::SW_64KB_S, 8),
                (Dimension::Tex2d, 64, 64, 1, Swizzle::LINEAR, 0),
                (Dimension::Tex3d, 32, 16, 20, Swizzle::SW_4KB_S, 5),
            ] {
                let desc = |format| TextureDesc {
                    dimension,
                    width,
                    height,
                    depth_or_array: depth,
                    mips,
                    format,
                    samples: 1,
                    swizzle,
                };
                assert_eq!(
                    Texture::new(&desc(console)),
                    Texture::new(&desc(standard)),
                    "format {console} vs {standard} {dimension:?} {width}x{height}x{depth}"
                );
            }
        }
    }

    #[test]
    fn block_log2_matches_block_and_tile_detile_round_trips() {
        for (dim, swizzle, bpe, width, height, depth) in [
            (Dimension::Tex2d, Swizzle::LINEAR, 4, 37, 19, 1),
            (Dimension::Tex2d, Swizzle::SW_64KB_S, 4, 128, 64, 1),
            (Dimension::Tex2d, Swizzle::SW_64KB_D, 16, 64, 32, 1),
            (Dimension::Tex3d, Swizzle::SW_64KB_S, 4, 32, 16, 12),
        ] {
            let layout = Layout::new(&Desc {
                dimension: dim,
                width,
                height,
                depth,
                mips: 2,
                element_bytes: bpe,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            for i in 0..3 {
                assert_eq!(1u32 << layout.block_log2[i], layout.block[i]);
            }
            let row_pitch = width as usize * bpe as usize;
            let depth_pitch = row_pitch * height as usize;
            let linear: Vec<u8> = (0..(depth_pitch * depth as usize))
                .map(|i| ((i * 31 + 7) & 0xff) as u8)
                .collect();
            let mut tiled = vec![0u8; layout.size as usize];
            layout.tile(&mut tiled, 0, 0, &linear, row_pitch, depth_pitch).unwrap();
            let mut round = vec![0u8; linear.len()];
            layout.detile(&tiled, 0, 0, &mut round, row_pitch, depth_pitch).unwrap();
            assert_eq!(round, linear);
        }
    }

    fn desc(
        dimension: Dimension,
        [width, height, depth]: [u32; 3],
        mips: u32,
        element_bytes: u32,
        block: u32,
        swizzle: Swizzle,
    ) -> Desc {
        Desc {
            dimension,
            width,
            height,
            depth,
            mips,
            element_bytes,
            block,
            samples: 1,
            swizzle,
        }
    }

    fn fill_pattern(buf: &mut [u8], seed: u64) {
        let mut x = seed ^ 0x9e37_79b9_7f4a_7c15;
        for chunk in buf.chunks_mut(8) {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            let bytes = x.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    fn verify_layout(d: Desc, extra_row_pad: usize) {
        let layout = Layout::new(&d).expect("valid layout");
        assert!(layout.addressable());
        let mut tiled = vec![0u8; layout.size as usize];
        fill_pattern(&mut tiled, 0x1234_5678);
        let bpe = d.element_bytes as usize;
        let slices = if d.dimension == Dimension::Tex3d {
            1
        } else {
            layout.slices
        };

        for mip in 0..d.mips {
            let m = &layout.mips[mip as usize];
            let row_bytes = m.width as usize * bpe;
            let row_pitch = (row_bytes + extra_row_pad).next_multiple_of(256);
            let depth_pitch = row_pitch * m.height as usize;
            let linear_len = depth_pitch * m.depth as usize;
            let mut linear = vec![0xAAu8; linear_len];

            for slice in 0..slices {
                linear.fill(0xAA);
                layout
                    .detile(&tiled, mip, slice, &mut linear, row_pitch, depth_pitch)
                    .unwrap();
                let mut retiled = vec![0x5Au8; layout.size as usize];
                layout
                    .tile(&mut retiled, mip, slice, &linear, row_pitch, depth_pitch)
                    .unwrap();

                for z in 0..m.depth {
                    let z_arg = if d.dimension == Dimension::Tex3d {
                        z
                    } else {
                        slice
                    };
                    for y in 0..m.height {
                        for x in 0..m.width {
                            let off = layout.offset(mip, x, y, z_arg).unwrap() as usize;
                            let lin = z as usize * depth_pitch
                                + y as usize * row_pitch
                                + x as usize * bpe;
                            assert_eq!(
                                &linear[lin..lin + bpe],
                                &tiled[off..off + bpe],
                                "detile {d:?} m={mip} ({x},{y},{z})"
                            );
                            assert_eq!(
                                &retiled[off..off + bpe],
                                &tiled[off..off + bpe],
                                "tile {d:?} m={mip} ({x},{y},{z})"
                            );
                        }
                    }
                }

                let min_bytes = layout.bytes_from(mip) as usize;
                if min_bytes < tiled.len() {
                    let mut linear_min = vec![0x55u8; linear_len];
                    layout
                        .detile(
                            &tiled[..min_bytes],
                            mip,
                            slice,
                            &mut linear_min,
                            row_pitch,
                            depth_pitch,
                        )
                        .unwrap();
                    for z in 0..m.depth {
                        for y in 0..m.height {
                            let row = z as usize * depth_pitch + y as usize * row_pitch;
                            assert_eq!(
                                &linear_min[row..row + row_bytes],
                                &linear[row..row + row_bytes]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_across_2d_swizzles_sizes_and_mips() {
        let swizzles = [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
        ];
        let shapes: &[(u32, u32, u32, u32)] = &[
            (1, 1, 1, 1),
            (3, 5, 1, 1),
            (13, 7, 1, 4),
            (65, 67, 1, 7),
            (128, 128, 2, 8),
            (260, 132, 1, 5),
        ];
        for swizzle in swizzles {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                let blk = if bpe >= 8 { 4 } else { 1 };
                for &(w, h, depth, mips) in shapes {
                    verify_layout(
                        desc(
                            Dimension::Tex2d,
                            [w * blk, h * blk, depth],
                            mips,
                            bpe,
                            blk,
                            swizzle,
                        ),
                        0,
                    );
                }
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_non_minimal_pitch_and_odd_blocks() {
        for swizzle in [
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
        ] {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                verify_layout(
                    desc(Dimension::Tex2d, [197, 131, 1], 4, bpe, 1, swizzle),
                    512,
                );
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_3d_thick_and_1d() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S] {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                verify_layout(desc(Dimension::Tex3d, [35, 19, 19], 4, bpe, 1, swizzle), 0);
            }
        }
        for swizzle in [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_4KB_S,
            Swizzle::SW_64KB_S,
        ] {
            for &bpe in &[1u32, 4, 16] {
                verify_layout(desc(Dimension::Tex1d, [137, 1, 3], 3, bpe, 1, swizzle), 0);
            }
        }
    }

    #[test]
    fn detile_and_tile_handle_unaligned_slices_and_tight_pitches() {
        let layout = Layout::new(&desc(
            Dimension::Tex2d,
            [133, 71, 1],
            1,
            4,
            1,
            Swizzle::SW_64KB_S,
        ))
        .unwrap();
        let m = &layout.mips[0];
        let row_pitch = m.width as usize * 4 + 3;
        let depth_pitch = row_pitch * m.height as usize;
        let mut tiled_buf = vec![0u8; layout.size as usize + 3];
        fill_pattern(&mut tiled_buf, 0xABCD_EF01);
        let tiled = &tiled_buf[1..1 + layout.size as usize];
        let mut linear_buf = vec![0xEEu8; depth_pitch + 3];
        let linear = &mut linear_buf[1..1 + depth_pitch];
        let mut retiled_buf = vec![0x33u8; layout.size as usize + 3];
        let retiled = &mut retiled_buf[1..1 + layout.size as usize];

        layout
            .detile(tiled, 0, 0, linear, row_pitch, depth_pitch)
            .unwrap();
        layout
            .tile(retiled, 0, 0, linear, row_pitch, depth_pitch)
            .unwrap();
        for y in 0..m.height {
            for x in 0..m.width {
                let off = layout.offset(0, x, y, 0).unwrap() as usize;
                let lin = y as usize * row_pitch + x as usize * 4;
                assert_eq!(&linear[lin..lin + 4], &tiled[off..off + 4]);
                assert_eq!(&retiled[off..off + 4], &tiled[off..off + 4]);
            }
        }
    }

    #[test]
    fn swizzle_tables_select_coalesced_strips_for_all_thin_patterns() {
        for block_idx in 0..3 {
            for elem_log2 in 0..5 {
                assert_eq!(
                    SWIZZLE_TABLES[0][elem_log2][block_idx].strip,
                    StripKind::Rows4x16
                );
            }
            assert_eq!(SWIZZLE_TABLES[1][0][block_idx].strip, StripKind::SingleRow);
            assert_eq!(SWIZZLE_TABLES[1][1][block_idx].strip, StripKind::Rows4x16);
            assert_eq!(SWIZZLE_TABLES[1][2][block_idx].strip, StripKind::Rows4x16);
            assert_eq!(SWIZZLE_TABLES[1][3][block_idx].strip, StripKind::Rows2x16);
            assert_eq!(SWIZZLE_TABLES[1][4][block_idx].strip, StripKind::Rows2x32);
        }
        for (kind, by_element) in SWIZZLE_TABLES.iter().enumerate() {
            for by_block in by_element {
                for (block_idx, table) in by_block.iter().enumerate() {
                    if kind == 2 && block_idx == 0 {
                        continue;
                    }
                    assert!(
                        matches!(table.run_bytes, 4 | 8 | 16 | 32),
                        "kind {kind} block {block_idx}: run_bytes {}",
                        table.run_bytes
                    );
                    if kind == 2 {
                        assert_eq!(table.strip, StripKind::SingleRow, "thick block {block_idx}");
                    }
                }
            }
        }
    }

    fn reference_walk<const DETILE: bool>(
        l: &Layout,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let m = l.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if l.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= l.slices {
            return Err(Error::Invalid);
        }
        if !l.addressable() {
            return Err(Error::Unsupported);
        }
        let n = l.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .zip((m.height as usize - 1).checked_mul(row_pitch))
            .and_then(|(depth_offset, row_offset)| depth_offset.checked_add(row_offset))
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        if tiled_len < l.bytes_from(mip) as usize || linear_len < need || row_pitch < bytes {
            return Err(Error::TooSmall);
        }
        if l.desc.swizzle == Swizzle::LINEAR {
            for z in 0..depth {
                let (s, _) = l.split(first + z);
                let base = u64::from(s) * l.slice_size + m.offset;
                for y in 0..m.height {
                    let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                    let tiled_row = base + u64::from(y) * u64::from(m.pitch) * n as u64;
                    copy_run::<DETILE>(src, dst, tiled_row as usize, linear_row, bytes);
                }
            }
            return Ok(());
        }
        let kind = if l.thick {
            2
        } else {
            usize::from(l.desc.swizzle.display())
        };
        let block_log2 = l.desc.swizzle.block_log2().expect("tiled swizzle");
        let pattern = pattern(kind, l.desc.element_bytes.trailing_zeros(), block_log2)
            .map(|bits| spread(&bits));
        let log2 = l.alignment.trailing_zeros();
        let [bw_l2, bh_l2, _] = l.block_log2;
        let row = |y: u32, z: u32| {
            let y = y + m.tail.map_or(0, |t| t.y);
            let z = z + m.tail.map_or(0, |t| t.z);
            let blocks = u64::from(y >> bh_l2) * u64::from(m.pitch >> bw_l2);
            (blocks << log2)
                + u64::from(pattern[1][(y & ((1 << bh_l2) - 1)) as usize] | pattern[2][z as usize])
        };
        let column = |x: u32| {
            let x = x + m.tail.map_or(0, |t| t.x);
            (u64::from(x >> bw_l2) << log2)
                + u64::from(pattern[0][(x & ((1 << bw_l2) - 1)) as usize])
        };
        let mut runs = Vec::new();
        let mut first_linear = 0;
        let mut first_tiled = column(0) as usize;
        for x in 1..m.width {
            let offset = column(x) as usize;
            let at = x as usize * n;
            if offset != first_tiled + (at - first_linear) {
                runs.push((first_tiled, first_linear, at - first_linear));
                first_tiled = offset;
                first_linear = at;
            }
        }
        runs.push((first_tiled, first_linear, bytes - first_linear));
        for z in 0..depth {
            let (s, inner) = l.split(first + z);
            let base = u64::from(s) * l.slice_size + m.offset;
            for y in 0..m.height {
                let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                let tiled_row = (base + row(y, inner)) as usize;
                for &(tiled, linear, len) in &runs {
                    copy_run::<DETILE>(src, dst, tiled_row + tiled, linear_row + linear, len);
                }
            }
        }
        Ok(())
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn pick<T: Copy>(&mut self, items: &[T]) -> T {
            items[self.below(items.len() as u64) as usize]
        }
    }

    fn full_chain(sides: &[u32]) -> u32 {
        32 - sides.iter().copied().max().unwrap_or(1).leading_zeros()
    }

    fn random_desc(rng: &mut Rng) -> Desc {
        let dimension = rng.pick(&[Dimension::Tex1d, Dimension::Tex2d, Dimension::Tex3d]);
        let width = 1 + rng.below(300) as u32;
        let height = match dimension {
            Dimension::Tex1d => 1,
            _ => 1 + rng.below(300) as u32,
        };
        let depth = match dimension {
            Dimension::Tex3d => 1 + rng.below(40) as u32,
            _ => 1 + rng.below(4) as u32,
        };
        let sides: &[u32] = match dimension {
            Dimension::Tex3d => &[width, height, depth],
            _ => &[width, height],
        };
        let mips = 1 + rng.below(u64::from(full_chain(sides))) as u32;
        let samples = if rng.below(16) == 0 {
            rng.pick(&[2, 4])
        } else {
            1
        };
        Desc {
            samples,
            ..desc(
                dimension,
                [width, height, depth],
                mips,
                rng.pick(&[1, 2, 4, 8, 16]),
                rng.pick(&[1, 4]),
                Swizzle(rng.below(30) as u32),
            )
        }
    }

    fn assert_same_bytes(got: &[u8], want: &[u8], what: &str) {
        assert_eq!(got.len(), want.len(), "{what}: length");
        if got == want {
            return;
        }
        if let Some(at) = got.iter().zip(want).position(|(a, b)| a != b) {
            panic!(
                "{what}: first difference at byte {at}: got {:#04x}, want {:#04x}",
                got[at], want[at]
            );
        }
    }

    fn check_against_reference(l: &Layout, rng: &mut Rng) {
        let n = l.desc.element_bytes as usize;
        let slices = if l.desc.dimension == Dimension::Tex3d {
            1
        } else {
            l.slices
        };
        let mut tiled_full = vec![0u8; l.size as usize];
        fill_pattern(&mut tiled_full, rng.next());
        for mip in 0..=l.desc.mips {
            let (width, height, depth) = l
                .mips
                .get(mip as usize)
                .map_or((1, 1, 1), |m| (m.width, m.height, m.depth));
            let bytes = width as usize * n;
            let from = l.bytes_from(mip) as usize;
            for trial in 0..2 {
                let row_pitch = bytes + rng.pick(&[0, 3, 256]);
                let depth_pitch = row_pitch * height as usize + rng.pick(&[0, 5]);
                let need =
                    (depth as usize - 1) * depth_pitch + (height as usize - 1) * row_pitch + bytes;
                let (linear_len, tiled_len, slice) = if trial == 0 {
                    let slice = rng.below(u64::from(slices)) as u32;
                    (need, rng.pick(&[from, l.size as usize]), slice)
                } else {
                    let slice = rng.below(u64::from(slices) + 1) as u32;
                    let tiled_len = rng.pick(&[from.saturating_sub(1), from, l.size as usize]);
                    (need - rng.pick(&[0, 1]), tiled_len, slice)
                };
                let ctx = format!(
                    "{:?} mip={mip} slice={slice} row_pitch={row_pitch} \
                     depth_pitch={depth_pitch} linear_len={linear_len} tiled_len={tiled_len}",
                    l.desc
                );
                let tiled = &tiled_full[..tiled_len];

                let mut want = vec![0xAAu8; linear_len];
                let mut got = want.clone();
                let want_result =
                    reference_walk::<true>(l, tiled, &mut want, mip, slice, row_pitch, depth_pitch);
                let got_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    l.detile(tiled, mip, slice, &mut got, row_pitch, depth_pitch)
                }))
                .unwrap_or_else(|_| panic!("detile panicked: {ctx}"));
                assert_eq!(got_result, want_result, "detile result: {ctx}");
                assert_same_bytes(&got, &want, &format!("detile bytes: {ctx}"));

                let mut linear = vec![0u8; linear_len];
                fill_pattern(&mut linear, rng.next());
                let mut want = tiled.to_vec();
                let mut got = want.clone();
                let want_result = reference_walk::<false>(
                    l,
                    &linear,
                    &mut want,
                    mip,
                    slice,
                    row_pitch,
                    depth_pitch,
                );
                let got_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    l.tile(&mut got, mip, slice, &linear, row_pitch, depth_pitch)
                }))
                .unwrap_or_else(|_| panic!("tile panicked: {ctx}"));
                assert_eq!(got_result, want_result, "tile result: {ctx}");
                assert_same_bytes(&got, &want, &format!("tile bytes: {ctx}"));
            }
        }
    }

    #[test]
    fn detile_and_tile_match_reference_walk() {
        const SHAPES_2D: [[u32; 2]; 10] = [
            [1, 1],
            [2, 3],
            [15, 17],
            [16, 16],
            [17, 4],
            [255, 257],
            [256, 256],
            [257, 129],
            [1024, 4],
            [4, 1024],
        ];
        const SHAPES_3D: [[u32; 3]; 4] = [[1, 1, 1], [8, 8, 8], [33, 17, 9], [64, 32, 33]];
        let mut rng = Rng(0x1716_5eed_d00d_f00d);
        let check = |d: Desc, rng: &mut Rng| match Layout::new(&d) {
            Ok(l) => {
                check_against_reference(&l, rng);
                1
            }
            Err(_) => 0,
        };
        let mut checked = 0;
        for swizzle in [0, 1, 2, 5, 6, 9, 10].map(Swizzle) {
            for element_bytes in [1, 2, 4, 8, 16] {
                for block in [1, 4] {
                    for [w, h] in SHAPES_2D {
                        for mips in [1, full_chain(&[w, h])] {
                            let d = desc(
                                Dimension::Tex2d,
                                [w, h, 1],
                                mips,
                                element_bytes,
                                block,
                                swizzle,
                            );
                            checked += check(d, &mut rng);
                        }
                    }
                    for shape in SHAPES_3D {
                        for mips in [1, full_chain(&shape)] {
                            let d =
                                desc(Dimension::Tex3d, shape, mips, element_bytes, block, swizzle);
                            checked += check(d, &mut rng);
                        }
                    }
                }
            }
        }
        assert_eq!(checked, 7 * 5 * 2 * 10 * 2 + 3 * 5 * 2 * 4 * 2);
        checked = 0;
        for _ in 0..500 {
            let d = random_desc(&mut rng);
            checked += check(d, &mut rng);
        }
        assert!(
            checked > 100,
            "only {checked} random descriptions were valid"
        );
    }
}
