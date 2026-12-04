use std::borrow::Cow;

use crate::ShaderError::{self, Malformed};
use crate::dxbc::{u32_at, u64_at};

const XDAT_OFFSET: usize = 0x18;
const MAX_XDAT_ENTRIES: usize = 64;
const KIND_NATIVE_UNPACKED: u32 = 0x0c;
const KIND_NATIVE: u32 = 0x0d;
const XBCH_VERSION: u32 = 3;
const XBCH_HEADER: usize = 0x18;
const FSSM_VERSION: u32 = 0x101;
const FSSM_HEADER: usize = 0x10;
const GRAPHICS_SLOT_COUNT: u64 = 6;
const SLOTS: [(HwStage, usize); 8] = [
    (HwStage::Ls, 0x08),
    (HwStage::Hs, 0x10),
    (HwStage::Es, 0x18),
    (HwStage::Gs, 0x20),
    (HwStage::Vs, 0x28),
    (HwStage::Ps, 0x30),
    (HwStage::Ms, 0x48),
    (HwStage::Cs, 0x60),
];
const ABSENT: u64 = 0xDEAD_BEEF_DEAD_BEEF;
const RECORD_SIZE: u64 = 0x54;
const RECORD_FLAGS: usize = 0x14;
const FLAG_WAVE32: u32 = 1 << 5;
const RECORD_REGS: usize = 0x50;
const RECORD_LAYOUT: usize = 0x28;
const RECORD_USED: usize = 0x30;
const RECORD_COUNTS: usize = 0x38;
const ENTRY_SIZE: u64 = 20;
const MAX_SEMANTICS: u32 = 32;
const PS_INPUTS: usize = 0x24;
const PS_INPUT_COUNT: usize = 0x124;
const PS_INPUT_ADDR: usize = 0x134;
const PS_DB_SHADER_CONTROL: usize = 0x138;
const PS_PATCH_SIZE: usize = 0x148;
const PS_PATCHES: usize = 0x14c;
const PATCH_SLOT_DWORDS: usize = 10;
const PATCH_FULL: usize = 9;
const PATCH_BYTES: usize = 4 + 10 * PATCH_SLOT_DWORDS * 4;
const MRTS: usize = 8;
const VS_INPUTS: usize = 0x24;
const VS_INPUT_COUNT: usize = 0xc4;
const VS_OUTPUTS: usize = 0xc8;
const VS_OUTPUT_COUNT: usize = 0x188;
const CS_RSRC2: usize = 0x24;
const CS_THREADS: usize = 0x28;
const RECORD_LDS: usize = 0x4c;
const MS_CLIP_CNTL: usize = 0x194;
const MS_INFO: usize = 0x448;
const FSPX_VERSION: u32 = 1;
const FSPX_HEADER: usize = 0x10;
const FSPX_PACKET: u32 = 0;
const FSPX_CODE: u32 = 6;
const FSPX_METADATA: u32 = 7;
const PACKET_THREADS: usize = 0x0c;
const PACKET_FLAGS: usize = 0x12;
const PACKET_WAVE32: u16 = 1 << 4;
const PACKET_RSRC1: usize = 0x14;
const PACKET_RSRC2: usize = 0x18;
const FSPX_RECORDS: usize = 0x18;
const FSPX_RECORD: usize = 32;
const MAX_UNPACKED: u64 = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HwStage {
    Ls,
    Hs,
    Es,
    Gs,
    Vs,
    Ps,
    Ms,
    Cs,
}

impl HwStage {
    pub fn user_sgpr(self, index: u8) -> u8 {
        match self {
            HwStage::Ls | HwStage::Hs | HwStage::Es | HwStage::Gs | HwStage::Ms => index + 8,
            HwStage::Vs | HwStage::Ps | HwStage::Cs => index,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeProgram {
    pub stage: HwStage,
    pub wave64: bool,
    pub vgprs: u16,
    pub layout: Vec<RootParam>,
    pub used: Vec<UsedResource>,
    pub io: StageIo,
    pub code: Vec<u8>,
}

impl NativeProgram {
    pub fn patched_code(&self) -> Vec<u8> {
        self.code_for_ir().into_owned()
    }

    pub(crate) fn code_for_ir(&self) -> Cow<'_, [u8]> {
        let StageIo::Ps { patches, .. } = &self.io else {
            return Cow::Borrowed(&self.code);
        };
        if patches.iter().all(|patch| {
            let _ = patch.offset as usize * 4;
            patch.code.is_empty()
        }) {
            return Cow::Borrowed(&self.code);
        }
        let mut code = self.code.clone();
        for p in patches {
            let at = p.offset as usize * 4;
            for (i, word) in p.code.iter().enumerate() {
                code[at + 4 * i..at + 4 * i + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        Cow::Owned(code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Usage {
    Generic,
    ClipDistance,
    Other(u8),
}

impl Usage {
    fn from_raw(raw: u8) -> Self {
        match raw {
            6 => Usage::Generic,
            7 => Usage::ClipDistance,
            n => Usage::Other(n),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsInput {
    pub usage: Usage,
    pub row: u8,
    pub mask: u8,
    pub attr: u8,
    pub flat: bool,
    pub fp16: bool,
    pub pack2: bool,
    pub row2: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsInput {
    pub usage: Usage,
    pub row: u8,
    pub mask: u8,
    pub vgpr: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsOutput {
    pub usage: Usage,
    pub row: u8,
    pub param: u8,
    pub fp16: bool,
    pub pack2: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPatch {
    pub mrt: u8,
    pub offset: u32,
    pub code: Vec<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StageIo {
    #[default]
    None,
    Vs {
        inputs: Vec<VsInput>,
        outputs: Vec<VsOutput>,
    },
    Ps {
        inputs: Vec<PsInput>,
        input_addr: u32,
        db_shader_control: u32,
        patches: Vec<ExportPatch>,
    },
    Cs(ComputeIo),
    Ms(MeshIo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshIo {
    pub outputs: Vec<VsOutput>,
    pub clip_cntl: u32,
    pub threads: u32,
    pub max_vertices: u32,
    pub max_primitives: u32,
    pub topology: u8,
    pub lds_bytes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeIo {
    pub rsrc2: u32,
    pub threads: [u32; 3],
}

impl ComputeIo {
    pub fn user_sgprs(&self) -> u8 {
        (self.rsrc2 >> 1 & 0x1F) as u8
    }

    pub fn system_sgprs(&self) -> ([Option<u8>; 3], Option<u8>) {
        let mut next = self.user_sgprs();
        let mut take = |bit: u32| {
            (self.rsrc2 >> bit & 1 != 0).then(|| {
                next += 1;
                next - 1
            })
        };
        let ids = [take(7), take(8), take(9)];
        (ids, take(10))
    }

    pub fn initialized_sgprs(&self) -> u8 {
        let (ids, info) = self.system_sgprs();
        let end = ids.into_iter().chain([info]).flatten().map(|s| s + 1).max();
        end.unwrap_or(0).max(self.user_sgprs()) + (self.rsrc2 & 1) as u8
    }

    pub fn thread_id_vgprs(&self) -> u8 {
        (self.rsrc2 >> 11 & 3) as u8 + 1
    }

    pub fn lds_bytes(&self) -> u32 {
        (self.rsrc2 >> 15 & 0x1FF) * 512
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootType {
    Constants,
    Descriptor,
    Table,
    ImmediateSampler,
    ResourceHeap,
    SamplerHeap,
    Other(u32),
}

impl RootType {
    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => RootType::Constants,
            1 => RootType::Descriptor,
            3 => RootType::Table,
            4 => RootType::ImmediateSampler,
            5 => RootType::ResourceHeap,
            6 => RootType::SamplerHeap,
            n => RootType::Other(n),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootParam {
    pub root: RootType,
    pub table_offset_dwords: u32,
    pub sgprs: u32,
    pub base_register: u32,
    pub user_data: u8,
    pub slot: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    Srv,
    Sampler,
    Cbv,
    Uav,
    Other(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsedResource {
    pub kind: ResourceType,
    pub root: RootType,
    pub table_offset_dwords: u32,
    pub lower_bound: u32,
    pub stride: u32,
    pub dwords: u8,
    pub user_data: u8,
    pub slot: u8,
}

pub fn native_programs(part: &[u8]) -> Result<Vec<NativeProgram>, ShaderError> {
    if part.starts_with(b"FSPX") {
        return Ok(vec![fspx_program(part)?]);
    }
    if part.get(XDAT_OFFSET..XDAT_OFFSET + 4) != Some(b"XDAT") {
        return Ok(Vec::new());
    }
    let count = u32_at(part, XDAT_OFFSET + 4)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return Err(Malformed("implausible XDAT entry count"));
    }
    let mut out = Vec::new();
    for i in 0..count {
        let at = XDAT_OFFSET + 12 + 12 * i;
        let kind = u32_at(part, at)?;
        if !matches!(kind, KIND_NATIVE_UNPACKED | KIND_NATIVE) {
            continue;
        }
        let offset = u32_at(part, at + 4)?.into();
        let size = u32_at(part, at + 8)?.into();
        let blob = bytes(part, offset, size).ok_or(Malformed("XDAT entry out of bounds"))?;
        if kind == KIND_NATIVE {
            out.extend(programs(&unpack(blob)?)?);
        } else {
            out.extend(programs(blob)?);
        }
    }
    Ok(out)
}

pub fn fspx_program(part: &[u8]) -> Result<NativeProgram, ShaderError> {
    if u32_at(part, 4)? != FSPX_VERSION {
        return Err(Malformed("unknown FSPX version"));
    }
    let count = u32_at(part, 8)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return Err(Malformed("implausible FSPX entry count"));
    }
    let entry = |kind: u32| -> Result<&[u8], ShaderError> {
        for i in 0..count {
            let at = FSPX_HEADER + 16 * i;
            if u32_at(part, at)? == kind {
                let (offset, size) = (u32_at(part, at + 4)?, u32_at(part, at + 8)?);
                return bytes(part, offset.into(), size.into())
                    .ok_or(Malformed("FSPX entry out of bounds"));
            }
        }
        Err(Malformed("FSPX entry missing"))
    };
    let packet = entry(FSPX_PACKET)?;
    let code = entry(FSPX_CODE)?;
    let meta = entry(FSPX_METADATA)?;
    if u32_at(meta, 8)? as usize * 4 != code.len() {
        return Err(Malformed("FSPX code size disagrees"));
    }
    let wave64 = u16_at(packet, PACKET_FLAGS)? & PACKET_WAVE32 == 0;
    let granules = (u32_at(packet, PACKET_RSRC1)? & 0x3F) + 1;
    let vgprs = (granules * if wave64 { 4 } else { 8 }).min(256) as u16;
    let threads = |i: usize| u16_at(packet, PACKET_THREADS + 2 * i).map(u32::from);
    let (layout, used) = records(meta, FSPX_RECORDS)?;
    Ok(NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs,
        layout,
        used,
        io: StageIo::Cs(ComputeIo {
            rsrc2: u32_at(packet, PACKET_RSRC2)?,
            threads: [threads(0)?, threads(1)?, threads(2)?],
        }),
        code: code.to_vec(),
    })
}

fn records(meta: &[u8], from: usize) -> Result<(Vec<RootParam>, Vec<UsedResource>), ShaderError> {
    let mut layout: Vec<RootParam> = Vec::new();
    let mut used = Vec::new();
    for e in meta.get(from..).unwrap_or(&[]).as_chunks::<FSPX_RECORD>().0 {
        match e[0] {
            0x41 => {}
            0x42 => continue,
            0x43 => break,
            _ => return Err(Malformed("unknown FSPX metadata record")),
        }
        let root = RootType::from_raw(e[5].into());
        let u = UsedResource {
            kind: match e[4] {
                0 => ResourceType::Srv,
                1 => ResourceType::Sampler,
                2 => ResourceType::Cbv,
                3 => ResourceType::Uav,
                n => ResourceType::Other(n),
            },
            root,
            table_offset_dwords: le32(e, 8),
            lower_bound: le32(e, 12),
            stride: 0,
            dwords: e[20],
            user_data: e[21],
            slot: e[22],
        };
        let sgprs = match root {
            RootType::Table => 1,
            RootType::Descriptor => 2,
            RootType::Constants => u32::from(e[20]),
            RootType::ImmediateSampler => 0,
            _ => return Err(Malformed("an FSPX resource of an unknown root type")),
        };
        if sgprs > 0 && !layout.iter().any(|p| p.slot == u.slot) {
            layout.push(RootParam {
                root,
                table_offset_dwords: 0,
                sgprs,
                base_register: u.lower_bound,
                user_data: u.user_data,
                slot: u.slot,
            });
        }
        used.push(u);
    }
    Ok((layout, used))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LooseMetadata {
    pub version: u32,
    pub code_dwords: u32,
    pub layout: Vec<RootParam>,
    pub used: Vec<UsedResource>,
    records: usize,
}

pub fn loose_metadata(meta: &[u8]) -> Result<LooseMetadata, ShaderError> {
    let version = u32_at(meta, 0)?;
    let (head, from) = match version {
        2 => (0xc, 0x10),
        3 => (0x14, 0x38),
        0x403 => (0x14, FSPX_RECORDS),
        _ => return Err(Malformed("unknown loose metadata version")),
    };
    if u32_at(meta, 4)? as usize + head != meta.len() {
        return Err(Malformed("loose metadata size disagrees"));
    }
    if meta.len() < from {
        return Err(Malformed("loose metadata shorter than its head"));
    }
    let (layout, used) = records(meta, from)?;
    Ok(LooseMetadata {
        version,
        code_dwords: u32_at(meta, 8)?,
        layout,
        used,
        records: from,
    })
}

pub fn loose_compute(packet: &[u8], code: &[u8], meta: &[u8]) -> Result<Vec<u8>, ShaderError> {
    if packet.len() != 0x1c {
        return Err(Malformed("loose pipeline registers of an unknown size"));
    }
    let threads: u64 = (0..3)
        .map(|i| u16_at(packet, PACKET_THREADS + 2 * i).map(u64::from))
        .product::<Result<u64, _>>()?;
    if threads == 0 || threads > 1024 || u32_at(packet, PACKET_RSRC2)? == 0 {
        return Err(Malformed("loose pipeline registers without a thread group"));
    }
    let m = loose_metadata(meta)?;
    let dwords = match m.code_dwords {
        0 => code.len() / 4,
        n => n as usize,
    };
    let code = code.get(..dwords * 4).ok_or(Malformed("loose code shorter than its metadata"))?;
    let records = &meta[m.records..];
    let mut kind7 = Vec::with_capacity(FSPX_RECORDS + records.len());
    kind7.extend(0x403u32.to_le_bytes());
    kind7.extend(((FSPX_RECORDS + records.len() - 0x14) as u32).to_le_bytes());
    kind7.extend((dwords as u32).to_le_bytes());
    kind7.extend([0; 8]);
    kind7.extend([0x40, 0, 0, 0]);
    kind7.extend(records);
    let parts: [(u32, &[u8]); 3] = [(FSPX_PACKET, packet), (FSPX_CODE, code), (FSPX_METADATA, &kind7)];
    let mut fspx = Vec::new();
    fspx.extend(b"FSPX");
    fspx.extend(FSPX_VERSION.to_le_bytes());
    fspx.extend((parts.len() as u32).to_le_bytes());
    fspx.extend([0; 4]);
    let mut offset = FSPX_HEADER + 16 * parts.len();
    for (kind, data) in parts {
        for v in [kind, offset as u32, data.len() as u32, 0] {
            fspx.extend(v.to_le_bytes());
        }
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in parts {
        fspx.extend(data);
        fspx.resize(fspx.len().next_multiple_of(4), 0);
    }
    let size = fspx.len() as u32;
    fspx[12..16].copy_from_slice(&size.to_le_bytes());
    fspx_program(&fspx)?;
    Ok(crate::dxbc::build(&[(crate::FourCC::ACCC, &fspx)]))
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, ShaderError> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or(Malformed("FSPX data out of bounds"))
}

fn unpack(blob: &[u8]) -> Result<Vec<u8>, ShaderError> {
    if blob.get(0..4) != Some(b"XBCH") {
        return Err(Malformed("native blob lacks XBCH magic"));
    }
    if u32_at(blob, 4)? != XBCH_VERSION {
        return Err(Malformed("unknown XBCH version"));
    }
    let packed = u64_at(blob, 8)?;
    let unpacked = u64_at(blob, 16)?;
    if unpacked > MAX_UNPACKED {
        return Err(Malformed("implausible XBCH unpacked size"));
    }
    let stream =
        bytes(blob, XBCH_HEADER as u64, packed).ok_or(Malformed("XBCH stream out of bounds"))?;
    let out = inflate_zlib_exact(stream, unpacked as usize)
        .ok_or(Malformed("XBCH stream does not inflate to its stated size"))?;
    Ok(out)
}

fn inflate_zlib_exact(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    let mut state = zlib_rs::Inflate::new(true, 15);
    let mut out = Vec::new();
    let (mut in_pos, mut out_pos) = (0usize, 0usize);
    loop {
        if out_pos == expected {
            let mut extra = [0u8; 1];
            let status = state
                .decompress(
                    &source[in_pos..],
                    &mut extra,
                    zlib_rs::InflateFlush::NoFlush,
                )
                .ok()?;
            return (status == zlib_rs::Status::StreamEnd
                && state.total_out() as usize == expected)
                .then_some(out);
        }
        if out_pos == out.len() {
            let next_len = if out.is_empty() {
                expected.min(source.len().saturating_mul(4).max(4096))
            } else {
                out.len().saturating_mul(2).min(expected)
            };
            out.resize(next_len, 0);
        }
        let status = state
            .decompress(
                &source[in_pos..],
                &mut out[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            )
            .ok()?;
        let next_in = state.total_in() as usize;
        let next_out = state.total_out() as usize;
        match status {
            zlib_rs::Status::StreamEnd => {
                out.truncate(next_out);
                return (next_out == expected).then_some(out);
            }
            zlib_rs::Status::Ok if next_in != in_pos || next_out != out_pos => {
                in_pos = next_in;
                out_pos = next_out;
            }
            zlib_rs::Status::Ok | zlib_rs::Status::BufError => return None,
        }
    }
}

fn programs(fssm: &[u8]) -> Result<Vec<NativeProgram>, ShaderError> {
    if fssm.get(0..4) != Some(b"FSSM") {
        return Err(Malformed("native blob lacks FSSM magic"));
    }
    if u32_at(fssm, 4)? != FSSM_VERSION {
        return Err(Malformed("unknown FSSM version"));
    }
    let payload = &fssm[FSSM_HEADER.min(fssm.len())..];
    if u64_at(fssm, 8)? != payload.len() as u64 {
        return Err(Malformed("FSSM payload size disagrees"));
    }
    if u64_at(payload, 0)? != GRAPHICS_SLOT_COUNT {
        return Err(Malformed("unexpected FSSM slot count"));
    }
    let mut out = Vec::new();
    for (stage, at) in SLOTS {
        let start = u64_at(payload, at)?;
        if start == ABSENT {
            continue;
        }
        let record =
            bytes(payload, start, RECORD_SIZE).ok_or(Malformed("FSSM record out of bounds"))?;
        let code = bytes(payload, u64_at(record, 0)?, u64_at(record, 8)?)
            .ok_or(Malformed("native code out of bounds"))?;
        let vgprs = (u32_at(record, RECORD_REGS)? & 0x3FF) as u16;
        if vgprs > 256 {
            return Err(Malformed("implausible VGPR count"));
        }
        let table = |at: usize, count_at: usize| -> Result<&[u8], ShaderError> {
            let len = ENTRY_SIZE * u64::from(u32_at(record, count_at)?);
            if len == 0 {
                return Ok(&[]);
            }
            bytes(payload, u64_at(record, at)?, len)
                .ok_or(Malformed("FSSM root table out of bounds"))
        };
        let layout = table(RECORD_LAYOUT, RECORD_COUNTS)?
            .as_chunks::<{ ENTRY_SIZE as usize }>()
            .0
            .iter()
            .map(|e| RootParam {
                root: RootType::from_raw(le32(e, 0)),
                table_offset_dwords: le32(e, 4),
                sgprs: le32(e, 8),
                base_register: le32(e, 12),
                user_data: e[16],
                slot: e[17],
            })
            .collect();
        let used = table(RECORD_USED, RECORD_COUNTS + 4)?
            .as_chunks::<{ ENTRY_SIZE as usize }>()
            .0
            .iter()
            .map(|e| UsedResource {
                kind: match e[0] {
                    0 => ResourceType::Srv,
                    1 => ResourceType::Sampler,
                    2 => ResourceType::Cbv,
                    3 => ResourceType::Uav,
                    n => ResourceType::Other(n),
                },
                root: RootType::from_raw(e[1].into()),
                table_offset_dwords: le32(e, 4),
                lower_bound: le32(e, 8),
                stride: le32(e, 12),
                dwords: e[16],
                user_data: e[17],
                slot: e[18],
            })
            .collect();
        let stage_data = &payload[(start + RECORD_SIZE) as usize..];
        let io = match stage {
            HwStage::Ps => ps_io(stage_data, code.len())?,
            HwStage::Vs => vs_io(stage_data)?,
            HwStage::Cs => StageIo::Cs(ComputeIo {
                rsrc2: u32_at(stage_data, CS_RSRC2)?,
                threads: [
                    u32_at(stage_data, CS_THREADS)?,
                    u32_at(stage_data, CS_THREADS + 4)?,
                    u32_at(stage_data, CS_THREADS + 8)?,
                ],
            }),
            HwStage::Ms => ms_io(stage_data, u32_at(record, RECORD_LDS)?)?,
            _ => StageIo::None,
        };
        out.push(NativeProgram {
            stage,
            wave64: u32_at(record, RECORD_FLAGS)? & FLAG_WAVE32 == 0,
            vgprs,
            layout,
            used,
            io,
            code: code.to_vec(),
        });
    }
    Ok(out)
}

fn semantics(data: &[u8], at: usize, size: usize, count_at: usize) -> Result<&[u8], ShaderError> {
    let count = u32_at(data, count_at)?;
    if count > MAX_SEMANTICS {
        return Err(Malformed("implausible semantic count"));
    }
    data.get(at..at + size * count as usize)
        .ok_or(Malformed("stage data out of bounds"))
}

fn ps_io(data: &[u8], code_len: usize) -> Result<StageIo, ShaderError> {
    let inputs = semantics(data, PS_INPUTS, 8, PS_INPUT_COUNT)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|e| PsInput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            mask: e[2] & 0xf,
            attr: e[3],
            flat: e[7] & 1 != 0,
            fp16: e[7] & 8 != 0,
            pack2: e[7] & 0x10 != 0,
            row2: e[5],
        })
        .collect();
    let size = u32_at(data, PS_PATCH_SIZE)? as usize;
    if size > PATCH_SLOT_DWORDS {
        return Err(Malformed("implausible export patch size"));
    }
    let mut patches = Vec::new();
    for mrt in 0..MRTS {
        let at = PS_PATCHES + mrt * PATCH_BYTES;
        let offset = u32_at(data, at)?;
        if offset == u32::MAX {
            continue;
        }
        if (offset as usize + size) * 4 > code_len {
            return Err(Malformed("export patch outside the code"));
        }
        let full = at + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
        let code = (0..size)
            .map(|i| u32_at(data, full + 4 * i))
            .collect::<Result<_, _>>()?;
        patches.push(ExportPatch {
            mrt: mrt as u8,
            offset,
            code,
        });
    }
    Ok(StageIo::Ps {
        inputs,
        input_addr: u32_at(data, PS_INPUT_ADDR)?,
        db_shader_control: u32_at(data, PS_DB_SHADER_CONTROL)?,
        patches,
    })
}

fn vs_outputs(data: &[u8]) -> Result<Vec<VsOutput>, ShaderError> {
    Ok(semantics(data, VS_OUTPUTS, 6, VS_OUTPUT_COUNT)?
        .as_chunks::<6>()
        .0
        .iter()
        .map(|e| VsOutput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            param: e[2],
            fp16: e[5] & 1 != 0,
            pack2: e[5] & 2 != 0,
        })
        .collect())
}

fn vs_io(data: &[u8]) -> Result<StageIo, ShaderError> {
    let inputs = semantics(data, VS_INPUTS, 5, VS_INPUT_COUNT)?
        .as_chunks::<5>()
        .0
        .iter()
        .map(|e| VsInput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            mask: e[2] & 0xf,
            vgpr: e[3],
        })
        .collect();
    let outputs = vs_outputs(data)?;
    Ok(StageIo::Vs { inputs, outputs })
}

fn ms_io(data: &[u8], lds_bytes: u32) -> Result<StageIo, ShaderError> {
    let outputs = vs_outputs(data)?;
    let info = data
        .get(MS_INFO..MS_INFO + 8)
        .ok_or(Malformed("stage data out of bounds"))?;
    let half = |at: usize| u32::from(u16::from_le_bytes([info[at], info[at + 1]]));
    Ok(StageIo::Ms(MeshIo {
        outputs,
        clip_cntl: u32_at(data, MS_CLIP_CNTL)?,
        threads: half(0),
        max_vertices: half(2),
        max_primitives: half(4),
        topology: info[7],
        lds_bytes,
    }))
}

fn le32(entry: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(entry[at..at + 4].try_into().unwrap())
}

fn bytes(data: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    data.get(start..start.checked_add(usize::try_from(len).ok()?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VS_CODE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    const PS_CODE: [u8; 4] = [9, 10, 11, 12];
    const VGPRS: u32 = 28;

    fn slot(stage: HwStage) -> usize {
        SLOTS.iter().find(|s| s.0 == stage).unwrap().1
    }

    const STAGE_DATA: usize = PS_PATCHES + MRTS * PATCH_BYTES;

    fn empty_stage_data() -> Vec<u8> {
        let mut data = vec![0; STAGE_DATA];
        for mrt in 0..MRTS {
            let at = PS_PATCHES + mrt * PATCH_BYTES;
            data[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        data
    }

    fn stage_data_at(blob: &[u8], stage: HwStage) -> usize {
        FSSM_HEADER
            + u64_at(blob, FSSM_HEADER + slot(stage)).unwrap() as usize
            + RECORD_SIZE as usize
    }

    fn fssm(programs: &[(HwStage, &[u8])]) -> Vec<u8> {
        let mut payload = GRAPHICS_SLOT_COUNT.to_le_bytes().to_vec();
        payload.resize(slot(HwStage::Cs) + 8, 0);
        for (_, at) in SLOTS {
            payload[at..at + 8].copy_from_slice(&ABSENT.to_le_bytes());
        }
        for &(stage, code) in programs {
            let slot = slot(stage);
            let record = payload.len() as u64;
            payload[slot..slot + 8].copy_from_slice(&record.to_le_bytes());
            let code_at = record + RECORD_SIZE + STAGE_DATA as u64;
            payload.extend_from_slice(&code_at.to_le_bytes());
            payload.extend_from_slice(&(code.len() as u64).to_le_bytes());
            let flags = if stage == HwStage::Ps { FLAG_WAVE32 } else { 0 };
            payload.extend_from_slice(&[0; 4]);
            payload.extend_from_slice(&flags.to_le_bytes());
            payload.resize(record as usize + RECORD_REGS, 0);
            payload.extend_from_slice(&(VGPRS | 31 << 20).to_le_bytes());
            payload.extend_from_slice(&empty_stage_data());
            payload.extend_from_slice(code);
        }
        let mut out = b"FSSM".to_vec();
        out.extend_from_slice(&FSSM_VERSION.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    fn xbch(unpacked: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(unpacked.len())];
        let (stream, rc) =
            zlib_rs::compress_slice(&mut buf, unpacked, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let mut out = b"XBCH".to_vec();
        out.extend_from_slice(&XBCH_VERSION.to_le_bytes());
        out.extend_from_slice(&(stream.len() as u64).to_le_bytes());
        out.extend_from_slice(&(unpacked.len() as u64).to_le_bytes());
        out.extend_from_slice(stream);
        out
    }

    fn part(blobs: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = vec![0u8; XDAT_OFFSET];
        out.extend_from_slice(b"XDAT");
        out.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x24u32.to_le_bytes());
        let mut offset = out.len() + 12 * blobs.len();
        for (kind, blob) in blobs {
            for v in [*kind, offset as u32, blob.len() as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            offset += blob.len();
        }
        for (_, blob) in blobs {
            out.extend_from_slice(blob);
        }
        out
    }

    #[test]
    fn nv06_linked_pixel_preserves_mask_metadata() {
        use crate::dxbc::{Container, FourCC};
        use crate::emit::{self, USER_PIXEL_MASK};

        let words = [
            0x7E00_02F2u32,
            0x7E02_02F2,
            0x7E04_02F2,
            0x7E06_02F2,
            0xF800_180F,
            0x0302_0100,
            0xBF81_0000,
        ];

        let code: Vec<u8> = words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();

        let mut blob = fssm(&[(HwStage::Ps, &code)]);
        let stage = stage_data_at(&blob, HwStage::Ps);

        blob[stage + PS_INPUT_ADDR..][..4]
            .copy_from_slice(&(1u32 << 1).to_le_bytes());

        let native = part(&[(KIND_NATIVE, &xbch(&blob))]);

        let mut output = Vec::new();

        for value in [1u32, 8, 0, 40, 0, 64, 3, 0] {
            output.extend_from_slice(&value.to_le_bytes());
        }

        output.extend_from_slice(&[15, 0, 0, 0]);
        output.extend_from_slice(&0u32.to_le_bytes());
        output.extend_from_slice(b"SV_Target\0");

        let bytes = crate::dxbc::build(&[
            (FourCC::DXIL, &native),
            (FourCC::OSG1, &output),
        ]);

        let plain = emit::translate(&bytes).expect("plain pixel");
        let linked = emit::link_pixel(&bytes).expect("linked pixel");

        let masked = emit::with_pixel_mask(|| {
            emit::translate(&bytes)
        }).expect("masked pixel");

        let linked_masked = emit::with_pixel_mask(|| {
            emit::link_pixel(&bytes)
        }).expect("linked masked pixel");

        let has_mask = |shader: &emit::HostShader| {
            shader.user_data.iter().any(|u| {
                u.root == RootType::Other(USER_PIXEL_MASK)
            })
        };

        assert!(!has_mask(&plain));
        assert!(!has_mask(&linked));
        assert!(has_mask(&masked));
        assert!(has_mask(&linked_masked));

        assert_eq!(plain.user_data, linked.user_data);
        assert_eq!(masked.user_data, linked_masked.user_data);

        assert_eq!(masked.root_cbvs, linked_masked.root_cbvs);
        assert_eq!(masked.root_srvs, linked_masked.root_srvs);
        assert_eq!(masked.root_uavs, linked_masked.root_uavs);
        assert_eq!(masked.samplers, linked_masked.samplers);
        assert_eq!(masked.static_samplers, linked_masked.static_samplers);
        assert_eq!(masked.root_indexed_views, linked_masked.root_indexed_views);

        assert_ne!(linked.dxil, linked_masked.dxil);

        for shader in [&plain, &linked, &masked, &linked_masked] {
            let container = Container::parse(&shader.dxil)
                .expect("valid DXIL container");

            assert!(container.part(FourCC::DXIL).is_some());
            assert!(container.part(FourCC::PSV0).is_some());
        }

        let after = emit::link_pixel(&bytes).expect("linked pixel again");
        assert_eq!(linked, after);

        #[cfg(windows)]
        {
            if let Ok(mut validator) = emit::validator::Validator::load(
                emit::validator::Validator::default_path().as_deref(),
            ) {
                for shader in [&plain, &linked, &masked, &linked_masked] {
                    let mut dxil = shader.dxil.clone();
                    validator.validate(&mut dxil)
                        .expect("DXIL validation");
                }

                eprintln!("NV06_DXIL_VALIDATOR_PASS");
            } else {
                eprintln!("NV06_DXIL_VALIDATOR_UNAVAILABLE");
            }
        }

        eprintln!("NV06_TRANSLATION_COMPOSITION_PASS");
    }

    type SigRow = (&'static str, u32, u32, u32, u8, u8);

    fn signature_part(rows: &[SigRow]) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [rows.len() as u32, 8] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let mut names = Vec::new();
        for &(name, index, system, register, mask, rw) in rows {
            let name_at = (8 + 32 * rows.len() + names.len()) as u32;
            for v in [0, name_at, index, system, 3, register] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&[mask, rw, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes());
            names.extend_from_slice(name.as_bytes());
            names.push(0);
        }
        out.extend_from_slice(&names);
        out
    }

    fn mesh_container(rows: &[SigRow]) -> Vec<u8> {
        use crate::dxbc::FourCC;
        let words = [
            0x7E08_02F2u32,
            0x7E12_02FF,
            0x8000_0000,
            0xF800_0941,
            0x0000_0009,
            0xF800_08CF,
            0x0404_0404,
            0xBF81_0000,
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut blob = fssm(&[(HwStage::Ms, &code)]);
        let e = stage_data_at(&blob, HwStage::Ms);
        blob[e + MS_INFO..][..8].copy_from_slice(&[0x80, 0, 0x80, 0, 0x80, 0, 0, 2]);
        let native = part(&[(KIND_NATIVE, &xbch(&blob))]);
        let mut all: Vec<SigRow> = vec![("SV_Position", 0, 1, 0, 0xF, 0)];
        all.extend_from_slice(rows);
        crate::dxbc::build(&[(FourCC::DXIL, &native), (FourCC::OSG1, &signature_part(&all))])
    }

    fn mesh_declares(dxil: &[u8]) -> ((u16, u16), Vec<(String, u32, u32)>) {
        use crate::dxbc::{Container, FourCC};
        let c = Container::parse(dxil).expect("a container");
        let psv = c.part(FourCC::PSV0).expect("PSV0").data;
        let half = |at: usize| u16::from_le_bytes([psv[at], psv[at + 1]]);
        let osg = c.part(FourCC::OSG1).expect("OSG1").data;
        let (count, base) = (u32_at(osg, 0).unwrap() as usize, u32_at(osg, 4).unwrap() as usize);
        let rows = (0..count)
            .map(|i| {
                let at = base + 32 * i;
                let name_at = u32_at(osg, at + 4).unwrap() as usize;
                let name = osg[name_at..].split(|&b| b == 0).next().unwrap();
                (
                    String::from_utf8_lossy(name).into_owned(),
                    u32_at(osg, at + 8).unwrap(),
                    osg[at + 24].count_ones(),
                )
            })
            .collect();
        ((half(16), half(18)), rows)
    }

    #[test]
    fn oversized_mesh_outputs_fit_linked_at_the_title_maxima() {
        use crate::dxbc::FourCC;
        use crate::emit;
        let texcoords = |n: u32| -> Vec<SigRow> { (0..n).map(|i| ("TEXCOORD", i, 0, i + 1, 0xF, 0)).collect() };
        let scalars = |rows: &[(String, u32, u32)]| rows.iter().map(|r| r.2).sum::<u32>();

        let at_limit = mesh_container(&texcoords(15));
        let fits = emit::translate(&at_limit).expect("at the limit");
        assert!(!emit::mesh_requires_link(&fits.dxil).unwrap());
        let (maxima, rows) = mesh_declares(&fits.dxil);
        assert_eq!((maxima, scalars(&rows)), ((128, 128), 64));

        let mut over_rows = texcoords(15);
        over_rows.push(("COLOR", 0, 0, 16, 0x1, 0));
        let over = mesh_container(&over_rows);
        let template = emit::translate(&over).expect("past the limit");
        assert!(emit::mesh_requires_link(&template.dxil).unwrap());
        let (maxima, rows) = mesh_declares(&template.dxil);
        assert_eq!((maxima, scalars(&rows)), ((128, 128), 65));

        let pixel = crate::dxbc::build(&[(
            FourCC::ISG1,
            &signature_part(&[
                ("TEXCOORD", 3, 0, 0, 0xF, 0x3),
                ("COLOR", 0, 0, 1, 0x1, 0x1),
                ("TEXCOORD", 7, 0, 2, 0xF, 0),
            ]),
        )]);
        let linked = emit::link_mesh(&over, Some(&pixel)).expect("linked");
        assert!(!emit::mesh_requires_link(&linked.dxil).unwrap());
        let (maxima, rows) = mesh_declares(&linked.dxil);
        assert_eq!(maxima, (128, 128));
        assert_eq!(
            rows,
            [("SV_Position".to_owned(), 0, 4), ("TEXCOORD".to_owned(), 3, 2), ("COLOR".to_owned(), 0, 1)]
        );
        assert_eq!(linked.user_data, template.user_data);
        assert_eq!(
            (&linked.root_cbvs, &linked.root_srvs, &linked.root_uavs),
            (&template.root_cbvs, &template.root_srvs, &template.root_uavs)
        );

        let depth = emit::link_mesh(&over, None).expect("linked for depth");
        assert_eq!(mesh_declares(&depth.dxil), ((128, 128), vec![("SV_Position".to_owned(), 0, 4)]));

        let all: Vec<SigRow> = over_rows.iter().map(|&(n, i, s, r, m, _)| (n, i, s, r, m, m)).collect();
        let greedy = crate::dxbc::build(&[(FourCC::ISG1, &signature_part(&all))]);
        assert!(emit::link_mesh(&over, Some(&greedy)).is_err());

        assert_eq!(emit::translate(&over).unwrap(), template);
    }

    #[test]
    fn finds_graphics_programs() {
        let native = xbch(&fssm(&[(HwStage::Vs, &VS_CODE), (HwStage::Ps, &PS_CODE)]));
        let data = part(&[(0x0a, b"xbop"), (KIND_NATIVE, &native)]);
        let found = native_programs(&data).unwrap();
        assert_eq!(
            found,
            [
                NativeProgram {
                    stage: HwStage::Vs,
                    wave64: true,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Vs {
                        inputs: vec![],
                        outputs: vec![],
                    },
                    code: VS_CODE.to_vec()
                },
                NativeProgram {
                    stage: HwStage::Ps,
                    wave64: false,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Ps {
                        inputs: vec![],
                        input_addr: 0,
                        db_shader_control: 0,
                        patches: vec![],
                    },
                    code: PS_CODE.to_vec()
                },
            ]
        );
    }

    #[test]
    fn finds_unpacked_programs() {
        let cs_code = [13, 14, 15, 16];
        let mut blob = fssm(&[
            (HwStage::Vs, &VS_CODE),
            (HwStage::Ps, &PS_CODE),
            (HwStage::Cs, &cs_code),
        ]);
        let cs = stage_data_at(&blob, HwStage::Cs);
        for (i, value) in [0x9cu32, 8, 4, 1].into_iter().enumerate() {
            let at = cs + CS_RSRC2 + 4 * i;
            blob[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }

        let data = part(&[(KIND_NATIVE_UNPACKED, &blob)]);
        assert_eq!(
            native_programs(&data).unwrap(),
            [
                NativeProgram {
                    stage: HwStage::Vs,
                    wave64: true,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Vs {
                        inputs: vec![],
                        outputs: vec![],
                    },
                    code: VS_CODE.to_vec(),
                },
                NativeProgram {
                    stage: HwStage::Ps,
                    wave64: false,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Ps {
                        inputs: vec![],
                        input_addr: 0,
                        db_shader_control: 0,
                        patches: vec![],
                    },
                    code: PS_CODE.to_vec(),
                },
                NativeProgram {
                    stage: HwStage::Cs,
                    wave64: true,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 0x9c,
                        threads: [8, 4, 1],
                    }),
                    code: cs_code.to_vec(),
                },
            ]
        );
    }

    #[test]
    fn reads_mixed_xdat_entries_in_order() {
        let ps = fssm(&[(HwStage::Ps, &PS_CODE)]);
        let cs_code = [13, 14, 15, 16];
        let cs = xbch(&fssm(&[(HwStage::Cs, &cs_code)]));
        let vs = fssm(&[(HwStage::Vs, &VS_CODE)]);
        let mut data = part(&[
            (KIND_NATIVE_UNPACKED, &ps),
            (0xff, b"ignored"),
            (KIND_NATIVE, &cs),
            (KIND_NATIVE_UNPACKED, &vs),
        ]);
        let unknown_offset = XDAT_OFFSET + 12 + 12 + 4;
        data[unknown_offset..unknown_offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());

        let found = native_programs(&data).unwrap();
        let programs: Vec<_> = found.iter().map(|p| (p.stage, p.code.as_slice())).collect();
        assert_eq!(
            programs,
            [
                (HwStage::Ps, PS_CODE.as_slice()),
                (HwStage::Cs, cs_code.as_slice()),
                (HwStage::Vs, VS_CODE.as_slice()),
            ]
        );
    }

    #[test]
    fn rejects_invalid_unpacked_headers() {
        let good = fssm(&[(HwStage::Vs, &VS_CODE)]);
        let parse = |blob: &[u8]| native_programs(&part(&[(KIND_NATIVE_UNPACKED, blob)]));
        for len in 0..FSSM_HEADER {
            assert!(
                matches!(parse(&good[..len]), Err(Malformed(_))),
                "header length {len}"
            );
        }

        let mut bad = good.clone();
        bad[..4].copy_from_slice(b"TEST");
        assert!(matches!(parse(&bad), Err(Malformed(_))), "wrong magic");

        bad = good.clone();
        bad[4..8].copy_from_slice(&(FSSM_VERSION + 1).to_le_bytes());
        assert!(matches!(parse(&bad), Err(Malformed(_))), "unknown version");

        let payload_len = (good.len() - FSSM_HEADER) as u64;
        bad = good;
        for size in [payload_len - 1, payload_len + 1, u64::MAX] {
            bad[8..FSSM_HEADER].copy_from_slice(&size.to_le_bytes());
            assert!(
                matches!(parse(&bad), Err(Malformed(_))),
                "payload size {size}"
            );
        }
    }

    #[test]
    fn rejects_out_of_bounds_unpacked_entries() {
        let blob = fssm(&[(HwStage::Vs, &VS_CODE)]);
        let good = part(&[(KIND_NATIVE_UNPACKED, &blob)]);
        let entry = XDAT_OFFSET + 12;
        for (field, value) in [
            (entry + 4, good.len() as u32 + 1),
            (entry + 8, blob.len() as u32 + 1),
            (entry + 8, u32::MAX),
        ] {
            let mut data = good.clone();
            data[field..field + 4].copy_from_slice(&value.to_le_bytes());
            assert!(matches!(
                native_programs(&data),
                Err(Malformed("XDAT entry out of bounds"))
            ));
        }
    }

    #[test]
    fn reads_root_tables() {
        let mut blob = fssm(&[(HwStage::Ps, &PS_CODE)]);
        let record = FSSM_HEADER + u64_at(&blob, FSSM_HEADER + slot(HwStage::Ps)).unwrap() as usize;
        let tables = (blob.len() - FSSM_HEADER) as u64;
        for v in [3u32, 2, 1, 5] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&[9, 1, 0, 0, 0, 3, 0, 0]);
        for v in [2u32, 5, 4] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&[8, 9, 1, 0]);
        let payload = (blob.len() - FSSM_HEADER) as u64;
        blob[8..16].copy_from_slice(&payload.to_le_bytes());
        blob[record + RECORD_LAYOUT..][..8].copy_from_slice(&tables.to_le_bytes());
        blob[record + RECORD_USED..][..8].copy_from_slice(&(tables + ENTRY_SIZE).to_le_bytes());
        blob[record + RECORD_COUNTS..][..8].copy_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0]);

        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        assert_eq!(
            p.layout,
            [RootParam {
                root: RootType::Table,
                table_offset_dwords: 2,
                sgprs: 1,
                base_register: 5,
                user_data: 9,
                slot: 1
            }]
        );
        assert_eq!(
            p.used,
            [UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 2,
                lower_bound: 5,
                stride: 4,
                dwords: 8,
                user_data: 9,
                slot: 1
            }]
        );

        blob[record + RECORD_COUNTS] = 9;
        assert!(native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).is_err());
    }

    #[test]
    fn code_for_ir_borrows_without_export_words() {
        for stage in [HwStage::Cs, HwStage::Vs, HwStage::Ps] {
            let data = part(&[(KIND_NATIVE, &xbch(&fssm(&[(stage, &VS_CODE)])))]);
            let mut programs = native_programs(&data).unwrap();
            let p = &mut programs[0];
            let Cow::Borrowed(code) = p.code_for_ir() else {
                panic!("unpatched {stage:?} code was copied");
            };
            assert!(std::ptr::eq(code, p.code.as_slice()));
            let mut owned = p.patched_code();
            owned[0] ^= 1;
            assert_eq!(p.code, VS_CODE);

            if let StageIo::Ps { patches, .. } = &mut p.io {
                patches.push(ExportPatch {
                    mrt: 0,
                    offset: 0,
                    code: Vec::new(),
                });
                assert!(matches!(p.code_for_ir(), Cow::Borrowed(_)));
            }
        }
    }

    #[test]
    fn reads_pixel_io_and_applies_the_full_export_patch() {
        let code = [0xBF80_0000u32; 4];
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut blob = fssm(&[(HwStage::Ps, &bytes)]);
        let e = stage_data_at(&blob, HwStage::Ps);
        blob[e + PS_INPUTS..][..8].copy_from_slice(&[6, 1, 3, 0, 0, 0, 1, 1]);
        blob[e + PS_INPUT_COUNT..][..4].copy_from_slice(&1u32.to_le_bytes());
        blob[e + PS_INPUT_ADDR..][..4].copy_from_slice(&2u32.to_le_bytes());
        blob[e + PS_PATCH_SIZE..][..4].copy_from_slice(&2u32.to_le_bytes());
        let patch = e + PS_PATCHES + PATCH_BYTES;
        blob[patch..][..4].copy_from_slice(&1u32.to_le_bytes());
        let full = patch + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
        blob[full..][..8].copy_from_slice(&[0x1f, 0x18, 0, 0xf8, 0, 1, 2, 3]);

        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        let StageIo::Ps {
            inputs,
            input_addr,
            patches,
            ..
        } = &p.io
        else {
            panic!("{:?}", p.io)
        };
        let input = PsInput {
            usage: Usage::Generic,
            row: 1,
            mask: 3,
            attr: 0,
            flat: true,
            fp16: false,
            pack2: false,
            row2: 0,
        };
        assert_eq!((&inputs[..], *input_addr), (&[input][..], 2));
        assert_eq!(patches.len(), 1);
        assert_eq!((patches[0].mrt, patches[0].offset), (1, 1));
        let Cow::Owned(patched) = p.code_for_ir() else {
            panic!("export patches need an owned copy");
        };
        assert_eq!(p.patched_code(), patched);
        assert_eq!(p.code, bytes);
        assert_eq!(patched[..4], p.code[..4]);
        assert_eq!(patched[4..12], [0x1f, 0x18, 0, 0xf8, 0, 1, 2, 3]);
        assert_eq!(patched[12..], p.code[12..]);

        blob[patch..][..4].copy_from_slice(&3u32.to_le_bytes());
        assert!(native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).is_err());
    }

    #[test]
    fn finds_mesh_and_compute_programs() {
        for stage in [HwStage::Ms, HwStage::Cs] {
            let data = part(&[(KIND_NATIVE, &xbch(&fssm(&[(stage, &VS_CODE)])))]);
            let found = native_programs(&data).unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].stage, stage);
        }
    }

    #[test]
    fn reads_mesh_outputs_and_limits() {
        let mut blob = fssm(&[(HwStage::Ms, &VS_CODE)]);
        let e = stage_data_at(&blob, HwStage::Ms);
        blob[e + VS_OUTPUTS..][..12].copy_from_slice(&[6, 1, 0, 0, 0, 0, 6, 0, 0x82, 0, 0, 0]);
        blob[e + VS_OUTPUT_COUNT..][..4].copy_from_slice(&2u32.to_le_bytes());
        blob[e + MS_CLIP_CNTL..][..4].copy_from_slice(&0x0040_000Fu32.to_le_bytes());
        blob[e + MS_INFO..][..8].copy_from_slice(&[0x80, 0, 0x80, 0, 0x40, 0, 13, 2]);
        let record = e - RECORD_SIZE as usize;
        blob[record + RECORD_LDS..][..4].copy_from_slice(&16u32.to_le_bytes());
        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        let out = |row, param| VsOutput {
            usage: Usage::Generic,
            row,
            param,
            fp16: false,
            pack2: false,
        };
        assert_eq!(
            p.io,
            StageIo::Ms(MeshIo {
                outputs: vec![out(1, 0), out(0, 0x82)],
                clip_cntl: 0x0040_000F,
                threads: 128,
                max_vertices: 128,
                max_primitives: 64,
                topology: 2,
                lds_bytes: 16,
            })
        );
    }

    #[test]
    fn mesh_stage_io_ignores_unused_vs_input_count() {
        let mut blob = fssm(&[(HwStage::Ms, &VS_CODE)]);
        let e = stage_data_at(&blob, HwStage::Ms);
        blob[e + VS_INPUT_COUNT..][..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        assert!(matches!(p.io, StageIo::Ms(_)));
    }

    #[test]
    fn compute_dispatch_settings() {
        let cs = ComputeIo {
            rsrc2: 0x1098A,
            threads: [16, 16, 1],
        };
        assert_eq!(cs.user_sgprs(), 5);
        assert_eq!(cs.system_sgprs(), ([Some(5), Some(6), None], None));
        assert_eq!((cs.thread_id_vgprs(), cs.lds_bytes()), (2, 1024));
        let cs = ComputeIo {
            rsrc2: 0x138C,
            threads: [8, 8, 1],
        };
        assert_eq!(cs.system_sgprs(), ([Some(6), Some(7), Some(8)], None));
        assert_eq!((cs.thread_id_vgprs(), cs.lds_bytes()), (3, 0));
    }

    #[test]
    fn initialized_sgprs_covers_user_system_and_scratch() {
        let cs = ComputeIo {
            rsrc2: 0x1098A,
            threads: [16, 16, 1],
        };
        assert_eq!(cs.initialized_sgprs(), 7);
        let cs = ComputeIo {
            rsrc2: 0x78C,
            threads: [8, 8, 1],
        };
        assert_eq!(cs.initialized_sgprs(), 10);
        let cs = ComputeIo {
            rsrc2: 0x78D,
            threads: [8, 8, 1],
        };
        assert_eq!(cs.initialized_sgprs(), 11);
    }

    #[test]
    fn reads_every_native_blob() {
        let es = xbch(&fssm(&[(HwStage::Es, &VS_CODE)]));
        let vs = xbch(&fssm(&[(HwStage::Vs, &VS_CODE)]));
        let data = part(&[(0x12, &[0; 16]), (KIND_NATIVE, &es), (KIND_NATIVE, &vs)]);
        let stages: Vec<_> = native_programs(&data)
            .unwrap()
            .iter()
            .map(|p| p.stage)
            .collect();
        assert_eq!(stages, [HwStage::Es, HwStage::Vs]);
    }

    #[test]
    fn pc_layout_has_none() {
        assert!(native_programs(&[0u8; 64]).unwrap().is_empty());
        assert!(
            native_programs(&part(&[(0x0a, b"xbop")]))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_corrupt_blobs() {
        let good = xbch(&fssm(&[(HwStage::Ls, &VS_CODE)]));
        let corrupt = |at: usize, byte: u8| {
            let mut blob = good.clone();
            blob[at] = byte;
            native_programs(&part(&[(KIND_NATIVE, &blob)]))
        };
        assert!(corrupt(4, 9).is_err(), "unknown version");
        assert!(corrupt(16, 0xFF).is_err(), "stated size");
        assert!(corrupt(XBCH_HEADER + 2, 0xFF).is_err(), "zlib stream");
        assert!(native_programs(&part(&[(KIND_NATIVE, &good[..20])])).is_err());

        let mut bad_record = fssm(&[(HwStage::Ls, &VS_CODE)]);
        let at = FSSM_HEADER + slot(HwStage::Ls);
        bad_record[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(native_programs(&part(&[(KIND_NATIVE, &xbch(&bad_record))])).is_err());
    }

    #[test]
    fn rejects_truncated_oversized_and_bad_checksum_xbch_streams() {
        let plain = fssm(&[(HwStage::Vs, &VS_CODE)]);
        let good = xbch(&plain);
        assert_eq!(unpack(&good).unwrap(), plain);

        let mut truncated = good[..good.len() - 1].to_vec();
        let new_packed = (truncated.len() - XBCH_HEADER) as u64;
        truncated[8..16].copy_from_slice(&new_packed.to_le_bytes());
        assert!(unpack(&truncated).is_err());

        let mut oversized = good.clone();
        oversized[16..24].copy_from_slice(&((plain.len() - 1) as u64).to_le_bytes());
        assert!(unpack(&oversized).is_err());

        let mut underfilled = good.clone();
        underfilled[16..24].copy_from_slice(&((plain.len() + 1) as u64).to_le_bytes());
        assert!(unpack(&underfilled).is_err());

        let mut bad_adler = good.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert!(unpack(&bad_adler).is_err());
    }

    #[allow(clippy::too_many_arguments)]
    fn record(tag: u8, kind: u8, root: u8, offset: u32, register: u32, dwords: u8, user: u8, slot: u8) -> [u8; 32] {
        let mut r = [0u8; 32];
        r[0] = tag;
        r[4] = kind;
        r[5] = root;
        r[8..12].copy_from_slice(&offset.to_le_bytes());
        r[12..16].copy_from_slice(&register.to_le_bytes());
        r[16..20].copy_from_slice(&4u32.to_le_bytes());
        r[20] = dwords;
        r[21] = user;
        r[22] = slot;
        r[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        r
    }

    fn loose_v3() -> Vec<u8> {
        let mut m = vec![0u8; 0x38];
        m[0] = 3;
        m.extend(record(0x41, 0, 3, 0, 266, 8, 4, 0));
        m.extend(record(0x41, 3, 3, 8, 25, 8, 4, 0));
        m.extend(record(0x42, 0, 0, 0, 266, 0, 0, 0));
        m.extend(record(0x43, 0, 0, 0, 0, 0, 0, 0));
        let size = (m.len() - 0x14) as u32;
        m[4..8].copy_from_slice(&size.to_le_bytes());
        m
    }

    fn packet(threads: [u16; 3], rsrc2: u32) -> Vec<u8> {
        let mut p = vec![0u8; 0x1c];
        for (i, t) in threads.iter().enumerate() {
            p[PACKET_THREADS + 2 * i..][..2].copy_from_slice(&t.to_le_bytes());
        }
        p[PACKET_RSRC1..][..4].copy_from_slice(&0x402c_0345u32.to_le_bytes());
        p[PACKET_RSRC2..][..4].copy_from_slice(&rsrc2.to_le_bytes());
        p
    }

    #[test]
    fn loose_metadata_reads_both_versions() {
        let m = loose_metadata(&loose_v3()).unwrap();
        assert_eq!((m.version, m.code_dwords), (3, 0));
        assert_eq!(m.layout.len(), 1);
        assert_eq!(m.used.iter().map(|u| (u.kind, u.lower_bound)).collect::<Vec<_>>(),
            [(ResourceType::Srv, 266), (ResourceType::Uav, 25)]);
        let mut v2 = vec![2, 0, 0, 0, 0, 0, 0, 0, 0x66, 0, 0, 0, 0x40, 8, 1, 0];
        v2.extend(record(0x41, 2, 3, 0x10, 2, 4, 8, 2));
        v2.extend(record(0x43, 0, 0, 0, 0, 0, 0, 0));
        let size = (v2.len() - 0xc) as u32;
        v2[4..8].copy_from_slice(&size.to_le_bytes());
        let m = loose_metadata(&v2).unwrap();
        assert_eq!((m.version, m.code_dwords, m.used[0].kind), (2, 0x66, ResourceType::Cbv));
        v2.push(0);
        assert!(loose_metadata(&v2).is_err());
    }

    fn loose_v403() -> Vec<u8> {
        let mut m = vec![0u8; FSPX_RECORDS];
        m[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        m[8..12].copy_from_slice(&0x60u32.to_le_bytes());
        m[20..24].copy_from_slice(&[0x40, 2, 5, 0]);
        m.extend(record(0x41, 1, 3, 0, 3, 8, 2, 0));
        m.extend(record(0x41, 0, 3, 0, 17, 8, 3, 1));
        m.extend(record(0x41, 3, 3, 0, 5, 8, 4, 2));
        m.extend(record(0x42, 0, 0, 0, 17, 0, 0, 0));
        m.extend(record(0x41, 2, 1, 0, 0, 4, 5, 3));
        m.extend(record(0x41, 1, 4, 0, 5, 4, 0, 9));
        m.extend(record(0x43, 0, 0, 0, 0, 0, 0, 0));
        let size = (m.len() - 0x14) as u32;
        m[4..8].copy_from_slice(&size.to_le_bytes());
        m
    }

    #[test]
    fn loose_metadata_reads_version_0x403() {
        let meta = loose_v403();
        let m = loose_metadata(&meta).unwrap();
        assert_eq!((m.version, m.code_dwords, m.used.len()), (0x403, 0x60, 5));
        assert_eq!(m.used.iter().map(|u| u.kind).collect::<Vec<_>>(),
            [ResourceType::Sampler, ResourceType::Srv, ResourceType::Uav, ResourceType::Cbv, ResourceType::Sampler]);
        assert_eq!(m.used.iter().map(|u| u.lower_bound).collect::<Vec<_>>(), [3, 17, 5, 0, 5]);
        assert_eq!((m.used[4].root, m.used[4].slot), (RootType::ImmediateSampler, 9));
        assert_eq!(m.layout.iter().map(|p| (p.root, p.sgprs, p.user_data)).collect::<Vec<_>>(),
            [(RootType::Table, 1, 2), (RootType::Table, 1, 3), (RootType::Table, 1, 4), (RootType::Descriptor, 2, 5)]);
        let mut code = vec![0u8; 0x60 * 4];
        code[0x17c..].copy_from_slice(&0xbf81_0000u32.to_le_bytes());
        assert!(loose_compute(&packet([64, 1, 1], 0x8c), &code, &meta).is_ok());
        let mut long = meta.clone();
        long.push(0);
        assert!(loose_metadata(&long).is_err());
    }

    #[test]
    fn short_loose_metadata_and_huge_thread_groups_are_refused() {
        for (version, len) in [(2u32, 0xc), (3, 0x14), (0x403, 0x14)] {
            let mut meta = vec![0u8; len];
            meta[..4].copy_from_slice(&version.to_le_bytes());
            assert!(loose_metadata(&meta).is_err(), "version {version:#x}, {len} bytes");
            let code = vec![0u8; 0x40];
            assert!(loose_compute(&packet([64, 1, 1], 0x8c), &code, &meta).is_err());
        }
        let code = vec![0u8; 0x40];
        assert!(loose_compute(&packet([1162, 1162, 54075], 0x8c), &code, &loose_v3()).is_err());
    }

    #[test]
    fn loose_compute_parts_make_a_container() {
        let mut code = vec![0u8; 0x40];
        code[0x3c..].copy_from_slice(&0xbf81_0000u32.to_le_bytes());
        let c = loose_compute(&packet([8, 8, 1], 0x8c), &code, &loose_v3()).unwrap();
        let c = crate::Container::parse(&c).unwrap();
        let p = native_programs(c.part(crate::FourCC::ACCC).unwrap().data).unwrap().remove(0);
        assert_eq!(p.stage, HwStage::Cs);
        assert_eq!(p.code, code);
        assert_eq!(p.io, StageIo::Cs(ComputeIo { rsrc2: 0x8c, threads: [8, 8, 1] }));
        assert_eq!(p.used.len(), 2);
        assert!(loose_compute(&packet([0x49ef, 0, 1], 0), &code, &loose_v3()).is_err());
        assert!(loose_compute(&packet([64, 32, 1], 0x8c), &code, &loose_v3()).is_err());
    }
}
