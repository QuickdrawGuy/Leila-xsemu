use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

const SOURCE: &str = r#"
cbuffer Record : register(b0) {
    uint kind;
    uint stride;
    uint records;
    uint args_offset;
    uint has_count;
    uint count_offset;
};
StructuredBuffer<uint> src_args : register(t0);
StructuredBuffer<uint> count_buf : register(t1);
RWStructuredBuffer<uint> dst_args : register(u0);
RWStructuredBuffer<uint> budget : register(u1);
static const uint BUDGET = 1u << 27;
static const uint MOST_DRAW = 1u << 23;
static const uint GROUPS = 1u << 20;
static const uint SPLIT = 4;
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint group_all_fit;
groupshared uint largest_asked;
groupshared uint all_asked;
groupshared uint changed_count;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint eff_count = records;
    if ((has_count & 8u) != 0) {
        if (id.x == 0) {
            uint at = args_offset / 4u;
            uint3 given = uint3(src_args[at], src_args[at + 1u], src_args[at + 2u]);
            uint was;
            if (max(given.x, max(given.y, given.z)) > 65535u) {
                InterlockedAdd(budget[7], 1u, was);
                InterlockedMax(budget[9], count_offset, was);
            }
            InterlockedMax(budget[8], given.x, was);
        }
        eff_count = 0;
    }
    bool split = (has_count & 4u) != 0;
    if ((has_count & 1u) != 0) {
        eff_count = min(eff_count, count_buf[count_offset / 4u]);
    }
    bool active = id.x < eff_count;
    uint stride_words = stride / 4u;
    uint src_at = (args_offset / 4u) + id.x * stride_words;
    uint dst_at = id.x * stride_words;
    uint rkind = kind;
    uint cost = 0;
    uint asked = 0;
    uint2 draw_counts = uint2(0, 0);
    uint3 groups = uint3(0, 0, 0);
    uint3 orig = uint3(0, 0, 0);
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
        changed_count = 0;
        group_all_fit = 0;
    }
    if (active && rkind <= 1) {
        uint2 want = uint2(src_args[src_at], src_args[src_at + 1u]);
        orig = uint3(want.x, want.y, 0u);
        if (want.x >= MOST_DRAW) {
            want = uint2(0, 0);
        }
        uint count = want.x;
        uint instances = min(want.y, (1u << 26) / max(count, 1u));
        cost = count * instances;
        draw_counts = uint2(count, instances);
    } else if (active && rkind == 2) {
        uint3 given = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        orig = given;
        uint3 g = min(given, uint3(65535u, 65535u, 65535u));
        if (split && g.y <= 1u && g.z <= 1u && given.x <= SPLIT * 65535u) {
            g.x = given.x;
        }
        if (g.z != 0 && g.x * g.y > GROUPS / g.z) {
            g = uint3(0, 0, 0);
        }
        cost = g.x * g.y * g.z * 64u;
        groups = g;
    } else if (active) {
        uint3 g = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        orig = g;
        if (g.x > 65535u) {
            g = uint3(0, 0, 0);
        }
        asked = g.x;
        g = uint3(g.x, min(g.y, 1u), min(g.z, 1u));
        cost = g.x * g.y * g.z * 128u;
        groups = g;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && rkind > 2 && asked != 0) {
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    uint first = id.x - gi;
    uint n = eff_count > first ? min(64u, eff_count - first) : 0u;
    if (gi == 0 && n > 0) {
        uint total_cost = 0;
        for (uint j = 0; j < n; j++) {
            uint c = costs[j];
            if (c > BUDGET - total_cost) {
                total_cost = BUDGET + 1u;
                break;
            }
            total_cost += c;
        }
        if (total_cost == 0) {
            group_all_fit = 1u;
        } else {
            uint before;
            InterlockedOr(budget[0], 0, before);
            bool all_fit = false;
            while (before < BUDGET) {
                uint next;
                if (total_cost <= BUDGET - before) {
                    next = before + total_cost;
                    all_fit = true;
                } else {
                    all_fit = false;
                    next = before;
                    for (uint j = 0; j < n; j++) {
                        uint c = costs[j];
                        if (c > 0 && next < BUDGET) {
                            next = (BUDGET - next <= c) ? BUDGET : (next + c);
                        }
                    }
                }
                if (next == before) break;
                uint prev;
                InterlockedCompareExchange(budget[0], before, next, prev);
                if (prev == before) break;
                before = prev;
            }
            if (all_fit && before < BUDGET) {
                group_all_fit = 1u;
            } else {
                uint at = before;
                for (uint k = 0; k < n; k++) {
                    uint c = costs[k];
                    uint fit = 1;
                    if (c > 0) {
                        fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                        at = (at >= BUDGET || BUDGET - at <= c) ? BUDGET : (at + c);
                    }
                    fits[k] = fit;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    bool over = active && group_all_fit == 0u && fits[gi] == 0u;
    if (active) {
        bool changed;
        if (rkind <= 1) {
            uint2 out2 = over ? uint2(0, 0) : draw_counts;
            changed = out2.x != orig.x || out2.y != orig.y;
        } else {
            uint3 out3 = over ? uint3(0, 0, 0) : groups;
            changed = out3.x != orig.x || out3.y != orig.y || out3.z != orig.z;
        }
        if (changed) {
            uint was;
            InterlockedAdd(changed_count, 1u, was);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0) {
        uint was;
        if (rkind > 2 && all_asked != 0) {
            InterlockedMax(budget[1], largest_asked, was);
            InterlockedAdd(budget[2], all_asked, was);
        }
        InterlockedAdd(budget[6], n, was);
        if (changed_count != 0) {
            InterlockedAdd(budget[5], changed_count, was);
        }
    }
    if (!active) {
        return;
    }
    if (rkind <= 1) {
        if (over) {
            draw_counts = uint2(0, 0);
        }
        dst_args[dst_at] = draw_counts.x;
        dst_args[dst_at + 1u] = draw_counts.y;
        for (uint off = 2u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    } else {
        if (over) {
            groups = uint3(0, 0, 0);
        }
        if (split) {
            for (uint part = 0; part < SPLIT; part++) {
                uint before = part * 65535u;
                uint x = groups.x > before ? min(groups.x - before, 65535u) : 0u;
                dst_args[dst_at + part * 3u] = x;
                dst_args[dst_at + part * 3u + 1u] = groups.y;
                dst_args[dst_at + part * 3u + 2u] = groups.z;
            }
            return;
        }
        dst_args[dst_at] = groups.x;
        dst_args[dst_at + 1u] = groups.y;
        dst_args[dst_at + 2u] = groups.z;
        for (uint off = 3u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    }
}
"#;

struct Clamp {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

unsafe impl Send for Clamp {}
unsafe impl Sync for Clamp {}

fn clamp() -> Option<&'static Clamp> {
    static CLAMP: std::sync::OnceLock<Option<Clamp>> = std::sync::OnceLock::new();
    CLAMP
        .get_or_init(|| match make() {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "no argument clamp: indirect execution dropped");
                None
            }
        })
        .as_ref()
}

pub(crate) fn own_pipeline() -> Option<&'static ID3D12PipelineState> {
    clamp().map(|c| &c.pso)
}

fn make() -> windows::core::Result<Clamp> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    make_for(device)
}

fn make_for(device: &ID3D12Device) -> windows::core::Result<Clamp> {
    make_from(device, &source_for(split_parts()))
}

fn make_from(device: &ID3D12Device, source: &str) -> windows::core::Result<Clamp> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("clamp"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("argument clamp: its shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = root_signature(device)?;
    unsafe {
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(Clamp { root, pso })
    }
}

fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, 6),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

fn min_stride(kind: u32) -> Option<u32> {
    match kind {
        0 => Some(16),
        1 => Some(20),
        2 | 10 => Some(12),
        _ => None,
    }
}

fn validate_layout(
    (kind, stride, records): (u32, u32, u32),
    src_offset: u64,
    count_offset: Option<u64>,
) -> Option<u64> {
    let min = min_stride(kind)?;
    if stride < min || !stride.is_multiple_of(4) || !src_offset.is_multiple_of(4) {
        return None;
    }
    if count_offset.is_some_and(|off| !off.is_multiple_of(4)) {
        return None;
    }
    let bytes = u64::from(stride).checked_mul(u64::from(records))?;
    (bytes <= u64::from(u32::MAX)).then_some(bytes)
}

pub(crate) const SPLIT: u32 = 4;
pub(crate) const PART: u32 = 65_535;
pub(crate) const PART_BYTES: u64 = 12;
const MIN_SPLIT: u32 = 2;
const DEFAULT_SPLIT: u32 = SPLIT;
const MAX_SPLIT: u32 = 17;

fn parse_split_parts(raw: Option<&str>) -> u32 {
    match raw.map(str::trim).and_then(|v| v.parse::<u32>().ok()) {
        Some(n) => n.clamp(MIN_SPLIT, MAX_SPLIT),
        None => DEFAULT_SPLIT,
    }
}

pub(crate) fn split_parts() -> u32 {
    static PARTS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PARTS.get_or_init(|| {
        let parts = parse_split_parts(std::env::var("LEILA_INDIRECT_PARTS").ok().as_deref());
        if parts != DEFAULT_SPLIT {
            tracing::info!(
                parts,
                "indirect: group-base dispatches split into {parts} parts (LEILA_INDIRECT_PARTS)"
            );
        }
        parts
    })
}

fn source_for(parts: u32) -> std::borrow::Cow<'static, str> {
    if parts == DEFAULT_SPLIT {
        return std::borrow::Cow::Borrowed(SOURCE);
    }
    let replacement = format!("static const uint SPLIT = {parts}u;");
    let source = SOURCE.replace("static const uint SPLIT = 4;", replacement.as_str());
    if parts > 2 {
        std::borrow::Cow::Owned(source.replace("static const uint BUDGET = 1u << 27;", "static const uint BUDGET = 1u << 29;"))
    } else {
        std::borrow::Cow::Owned(source)
    }
}

pub(crate) fn budget_for(parts: u32) -> u32 {
    if parts > 2 { 1 << 29 } else { 1 << 27 }
}

pub(crate) fn budget() -> u32 {
    budget_for(split_parts())
}

pub(crate) fn bound_split(list: &HostList, src: (&ID3D12Resource, u64)) -> Option<(ID3D12Resource, u64)> {
    let spec = (2, 12, 1);
    validate_layout(spec, src.1, None)?;
    let (c, budget) = (clamp()?, list.budget()?);
    let bytes = u64::from(split_parts()) * PART_BYTES;
    let (dst, at) = list.indirect_slot(bytes)?;
    clamp_into_at(list, c, (&dst, at), budget, src, None, spec, IN_PARTS).then_some((dst, at))
}

const IN_PARTS: u32 = 4;
#[cfg(feature = "diagnostics")]
const CHECK: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Bound {
    Cpu = 0,
    Writer = 1,
    Screen = 2,
    Unread = 3,
}

const FULLRES_REFLECTIONS: &[&str] = &[
    "03e3e26783a5799b",
    "0ffd3b911e35e7d0",
    "63381c3250b287fa",
    "6547aeeef562cc81",
    "6d7fe7745ab9c6d8",
    "7168dd781ca7efb9",
    "cdaa46da629ca631",
    "d2b169b82f67ec5b",
    "dd411d22d78b3625",
    "edb8e66237fc38e6",
    "f22a76fcb967ee59",
    "ff6fdf23ce0b9048",
];

const RAW_REFLECTIONS: &[&str] = &[
    "049459e0c78e0d50",
    "11276d0c8bbe180a",
    "fd8393c7f4e0e3da",
];

fn rt_fullres_reflections() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_RT_FULLRES_REFLECTIONS").is_ok_and(|v| v.trim() == "1"))
}

const OVER: &[&str] = &[
    "0ea6fac38d096770",
    "1f1fbd86759b3da2",
    "2dc364df5d3278b8",
    "34992f2b65a789a5",
    "559d9f0184e15fe3",
    "71883e40620a567a",
    "940c2635dc1312f4",
    "a7ea75e2653e54d1",
    "b1eb5db361c10621",
    "b96880482a17f632",
    "c4183d3cbee28e8e",
    "cad2edef5ecea3ba",
    "e4a9f58e3acfcf7b",
];

pub(crate) fn smart_split_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SMART_SPLIT");
        if on {
            tracing::info!("indirect: parts by output size, one-part dispatches unclamped (LEILA_SMART_SPLIT)");
        }
        on
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OverKind {
    Tile8x8,
    FinalGather16x16x8,
    ByContent,
}

fn over_kind(hash: &str) -> OverKind {
    match hash {
        "2dc364df5d3278b8" | "940c2635dc1312f4" => OverKind::FinalGather16x16x8,
        "0ea6fac38d096770" | "559d9f0184e15fe3" | "a7ea75e2653e54d1" | "b1eb5db361c10621" => OverKind::ByContent,
        _ => OverKind::Tile8x8,
    }
}

fn split_parts_for(kind: OverKind, width: u32, height: u32, most: u32) -> u32 {
    if width == 0 || height == 0 {
        return most;
    }
    let groups = match kind {
        OverKind::ByContent => return most,
        OverKind::Tile8x8 => u64::from(width.div_ceil(8)) * u64::from(height.div_ceil(8)),
        OverKind::FinalGather16x16x8 => u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16)) * 8,
    };
    groups.div_ceil(u64::from(PART)).clamp(1, u64::from(most)) as u32
}

pub(crate) fn parts_for(hash: &str) -> Option<u32> {
    let most = split_parts();
    if smart_split_on() == crate::flip::on_more(crate::flip::SMART_SPLIT) {
        return Some(most);
    }
    let (width, height) = crate::host::output_size();
    let n = split_parts_for(over_kind(hash), width, height, most);
    if n == 1 {
        AS_MADE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    (n > 1).then_some(n)
}

static AS_MADE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::SMART_SPLIT != 0 && !AS_MADE.load(std::sync::atomic::Ordering::Relaxed))
        .then_some("no dispatch of the split programs fits one part at this output size")
}
const BOUNDED: &[(&str, Bound)] = &[
    ("0184869d6e47e5fa", Bound::Writer),
    ("037ba4fa5aecbf89", Bound::Writer),
    ("06796b9a23b4a7b1", Bound::Writer),
    ("0a4eca09cad151c0", Bound::Writer),
    ("0d6e8ac93ccea91b", Bound::Writer),
    ("13f18b271bfdaca6", Bound::Writer),
    ("1ac5f63486c4698b", Bound::Writer),
    ("20ab5ea44cad8dca", Bound::Writer),
    ("26cf79a814c4a7c8", Bound::Writer),
    ("2854b7f2e22168ed", Bound::Screen),
    ("2862e80ae0bfbd1f", Bound::Writer),
    ("2d1a812e23c2b70f", Bound::Writer),
    ("2dc1a06791036e46", Bound::Writer),
    ("374e035a642e7955", Bound::Screen),
    ("38c735dff962d023", Bound::Writer),
    ("3b471c122be79b3e", Bound::Cpu),
    ("481d8caa494c661c", Bound::Writer),
    ("4a88a9732b2f30c4", Bound::Writer),
    ("4c97c2ac777ebc3c", Bound::Writer),
    ("4c9cd93d98b9347f", Bound::Writer),
    ("4fed4bf6248dbea2", Bound::Writer),
    ("542917a7b1af4dcd", Bound::Writer),
    ("5b919f378a79b1a1", Bound::Writer),
    ("5d31643ffcd84085", Bound::Writer),
    ("5d6ccbb896943e8f", Bound::Screen),
    ("5e197ce95da2d6ad", Bound::Writer),
    ("63381c3250b287fa", Bound::Screen),
    ("6697dff15287e544", Bound::Writer),
    ("6f47c21364591991", Bound::Screen),
    ("7398df71d31fc190", Bound::Writer),
    ("756fa3f4e4b4e935", Bound::Writer),
    ("764ca63daec9c616", Bound::Cpu),
    ("776d835da5ffa646", Bound::Writer),
    ("782e8e19cfa21ce1", Bound::Writer),
    ("7a071f906f98311b", Bound::Writer),
    ("7c1419b5888b6d38", Bound::Writer),
    ("7cd148448c6f5f5e", Bound::Screen),
    ("84eafa50504bc9ef", Bound::Writer),
    ("85f8e9aba7fde2a6", Bound::Writer),
    ("87df99711607dd60", Bound::Writer),
    ("8a7b68076089f7a8", Bound::Writer),
    ("8bbcbda6008eaa37", Bound::Writer),
    ("8d0899ce5fcf72a7", Bound::Writer),
    ("90f66a7ce8cd6085", Bound::Writer),
    ("9146291b38ea9ce1", Bound::Cpu),
    ("915ed81ea580a276", Bound::Writer),
    ("919bafe017d59512", Bound::Writer),
    ("95233550c259a69e", Bound::Writer),
    ("962a7cfc5520cf4f", Bound::Writer),
    ("982f3cccd5c04294", Bound::Writer),
    ("9c15f00bc28065f6", Bound::Writer),
    ("9c6637ef8c1f1d96", Bound::Writer),
    ("a76402b7158613cf", Bound::Writer),
    ("a9983f75e1e974a1", Bound::Writer),
    ("aa1b3f9d32f16240", Bound::Screen),
    ("ab8bd5a9904baf76", Bound::Writer),
    ("b3077d23eaff71b8", Bound::Writer),
    ("b461734931c923ed", Bound::Writer),
    ("b4939788e50c1ed7", Bound::Writer),
    ("b90ad53ea8b086b0", Bound::Writer),
    ("bba90b2f0ff2eada", Bound::Writer),
    ("bc6ca78d5425c179", Bound::Writer),
    ("c33149466b5352ed", Bound::Writer),
    ("c5c4a7e31b5aa399", Bound::Writer),
    ("c7feccae4e01e454", Bound::Writer),
    ("ce30cb330ef34306", Bound::Writer),
    ("d1934235b4c1a802", Bound::Writer),
    ("d6328cc01ebc6026", Bound::Screen),
    ("d650520811a54b13", Bound::Screen),
    ("d9978c76c746d809", Bound::Writer),
    ("dafaedf3b3cf3c09", Bound::Writer),
    ("db18772fff8e2c62", Bound::Writer),
    ("dd1a1a8167ae636e", Bound::Writer),
    ("df3aef23e6df0b24", Bound::Writer),
    ("e1efefa86dc88889", Bound::Writer),
    ("e5008781a83e9e6d", Bound::Writer),
    ("e510f34f4e2abadb", Bound::Writer),
    ("e71c92f2a86c8760", Bound::Writer),
    ("e8dae012dd07a9ba", Bound::Cpu),
    ("ede59e0c382bd4d9", Bound::Writer),
    ("fb251bdc3c450bd3", Bound::Writer),
    ("fc5e66f8f873d3bb", Bound::Cpu),
    ("ff6fdf23ce0b9048", Bound::Screen),
];

pub(crate) fn bounded(hash: &str) -> Option<Bound> {
    let raw = crate::rrraw::armed();
    bounded_with(hash, rt_fullres_reflections() || raw, raw)
}

fn bounded_with(hash: &str, fullres_reflections: bool, raw_reflections: bool) -> Option<Bound> {
    if OVER.binary_search(&hash).is_ok() {
        return None;
    }
    if fullres_reflections && FULLRES_REFLECTIONS.binary_search(&hash).is_ok() {
        return None;
    }
    if raw_reflections && RAW_REFLECTIONS.binary_search(&hash).is_ok() {
        return None;
    }
    Some(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).map_or(Bound::Unread, |i| BOUNDED[i].1))
}

const GUARDED: &[&str] = &[
    "08e50a381bf0a55d",
    "0f9382de73901605",
    "0fa0a1fcb90a8d21",
    "117143a278e9a631",
    "306e8053bb5c7b83",
    "3592426e3e9142d8",
    "36f04a4ed0ad1d9b",
    "381ef16494cc782d",
    "3adb6fc86da11a5b",
    "3d121c93c7f9a057",
    "41d9434155880e8a",
    "6d7fe7745ab9c6d8",
    "8e5d070d8d4793ea",
    "9ac4b1d124bf5473",
    "a74a0746279f960d",
    "aeb93e0888250bd3",
    "b58eb3ca6ee46427",
    "ca91c1392fd098a4",
    "d5f6125b52723fc9",
    "f22a76fcb967ee59",
    "f76abe011ea678b3",
];

fn guard_enabled(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(crate) fn guarded(hash: &str) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| guard_enabled(std::env::var("LEILA_RT_DISPATCH_GUARD").ok().as_deref())) {
        return false;
    }
    GUARDED.binary_search(&hash).is_ok()
}

pub(crate) fn bound_guarded(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    stride: u32,
    records: u32,
    count: Option<(&ID3D12Resource, u64)>,
) -> Option<(ID3D12Resource, u64)> {
    let spec = (2, stride, records.max(1));
    let bytes = validate_layout(spec, src.1, count.map(|(_, off)| off))?;
    let (c, budget) = (clamp()?, list.budget()?);
    let (dst, at) = list.indirect_slot(bytes)?;
    clamp_into_at(list, c, (&dst, at), budget, src, count, spec, 0).then_some((dst, at))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn record_check(list: &HostList, (src, src_offset): (&ID3D12Resource, u64), tag: u32) -> bool {
    let Some(bytes) = validate_layout((2, 12, 1), src_offset, None) else { return false };
    let (Some(c), Some(budget)) = (clamp(), list.budget()) else { return false };
    let base = unsafe { src.GetGPUVirtualAddress() };
    let (src_gpu, args_offset) = match src_offset.checked_add(bytes).filter(|&end| end <= u64::from(u32::MAX)) {
        Some(_) => (base, src_offset as u32),
        None => (base + src_offset, 0),
    };
    if !src_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    list.note_op(|| "check (ours, the group counts of a record executed as made by its count's bound)".to_owned());
    let constants = [2u32, 12, 1, args_offset, CHECK, tag];
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRootUnorderedAccessView(4, budget);
        l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, src_gpu);
        l.SetComputeRootUnorderedAccessView(3, budget);
        l.Dispatch(1, 1, 1);
    }
    true
}

#[cfg(feature = "diagnostics")]
pub(crate) static EXEMPT_ASKED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[allow(clippy::too_many_arguments)]
fn clamp_into_at(
    list: &HostList,
    c: &Clamp,
    (dst, at): (&ID3D12Resource, u64),
    budget: u64,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    how: u32,
) -> bool {
    let recorded = record_clamp_at(c, &list.list, (dst, at), budget, src, count, spec, how);
    if recorded {
        list.note_work();
        if crate::barriers::clamp_buffer_barrier() {
            crate::barriers::wait_buffers(list, crate::barriers::Wait::ClampAfter, &[dst]);
        } else {
            crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
        }
    }
    recorded
}

#[allow(clippy::too_many_arguments)]
fn record_clamp_at(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, dst_at): (&ID3D12Resource, u64),
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    how: u32,
) -> bool {
    let Some(bytes) = validate_layout(
        (kind, stride, records),
        src_offset,
        count.map(|(_, off)| off),
    ) else {
        return false;
    };
    let (src_base, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_base.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    let (src_gpu, args_offset) = match src_offset
        .checked_add(bytes)
        .filter(|&end| end <= u64::from(u32::MAX))
    {
        Some(_) => (src_base, src_offset as u32),
        None => {
            let Some(rebased) = src_base.checked_add(src_offset) else {
                return false;
            };
            (rebased, 0)
        }
    };
    let (count_gpu, has_count, count_offset) = match count {
        Some((buf, off)) => {
            let base = unsafe { buf.GetGPUVirtualAddress() };
            if !base.is_multiple_of(4) {
                return false;
            }
            match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (base, 1u32, off as u32),
                None => {
                    let Some(rebased) = base.checked_add(off) else {
                        return false;
                    };
                    (rebased, 1u32, 0u32)
                }
            }
        }
        None => (src_gpu, 0u32, 0u32),
    };
    let constants = [kind, stride, records, args_offset, has_count | how, count_offset];
    record_passes(c, l, budget, &[(src_gpu, count_gpu, dst_gpu, constants, records)]);
    true
}

type Pass = (u64, u64, u64, [u32; 6], u32);

fn record_passes(c: &Clamp, l: &ID3D12GraphicsCommandList, budget: u64, passes: &[Pass]) {
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
    unsafe {
        let mut bound = false;
        for &(src_gpu, count_gpu, dst_gpu, constants, records) in passes {
            if records == 0 {
                continue;
            }
            if !bound {
                l.SetComputeRootSignature(&c.root);
                l.SetPipelineState(&c.pso);
                l.SetComputeRootUnorderedAccessView(4, budget);
                bound = true;
            }
            l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, src_gpu);
            l.SetComputeRootShaderResourceView(2, count_gpu);
            l.SetComputeRootUnorderedAccessView(3, dst_gpu);
            l.Dispatch(records.div_ceil(64), 1, 1);
        }
    }
}

#[cfg(test)]
mod guarded_tests {
    use super::{GUARDED, bounded, guard_enabled};

    #[test]
    fn guarded_is_sorted_and_unique() {
        assert!(GUARDED.windows(2).all(|w| w[0] < w[1]), "GUARDED must be sorted for its binary search");
    }

    #[test]
    fn every_guarded_program_is_found() {
        for h in GUARDED {
            assert!(GUARDED.binary_search(h).is_ok(), "{h}");
        }
        assert!(GUARDED.binary_search(&"0000000000000000").is_err());
    }

    #[test]
    fn guarded_programs_otherwise_run_unclamped() {
        for h in GUARDED {
            assert!(bounded(h).is_some(), "{h} is already executed in parts");
        }
    }

    #[test]
    fn rt_dispatch_guard_switch_defaults_on_and_accepts_off_words() {
        assert!(guard_enabled(None));
        assert!(guard_enabled(Some("1")));
        assert!(guard_enabled(Some("on")));
        for off in ["0", "off", "false", "no", " OFF "] {
            assert!(!guard_enabled(Some(off)), "{off}");
        }
    }
}

#[cfg(test)]
mod clamp_shader_tests {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::{Interface, PCSTR, s};

    use super::{IN_PARTS, PART, SOURCE, SPLIT, budget_for, make_for, record_clamp_at, source_for};

    #[test]
    fn split_covers_four_parts_and_matches_the_shader() {
        assert_eq!(SPLIT, 4);
        assert!(SOURCE.contains(&format!("static const uint SPLIT = {SPLIT};")));
        assert!(SOURCE.contains("given.x <= SPLIT * 65535u"));
        for given in [0u32, 1, PART, PART + 1, 131_070, 131_071, 153_920, 154_800, 259_200, SPLIT * PART] {
            let parts: Vec<u32> = (0..SPLIT)
                .map(|part| {
                    let before = part * PART;
                    if given > before { (given - before).min(PART) } else { 0 }
                })
                .collect();
            assert_eq!(parts.iter().sum::<u32>(), given, "{given}: parts sum");
            assert!(parts.iter().all(|&x| x <= PART), "{given}: a part past 65,535");
            assert_eq!(parts.iter().filter(|&&x| x > 0).count(), given.div_ceil(PART) as usize, "{given}: non-empty parts");
        }
        assert_eq!(SPLIT * PART, 262_140);
    }

    #[test]
    fn smart_split_parts_follow_the_output_size() {
        use super::{OVER, OverKind, over_kind, split_parts_for};
        let most = SPLIT;
        assert_eq!(split_parts_for(OverKind::Tile8x8, 0, 0, most), most);
        assert_eq!(split_parts_for(OverKind::ByContent, 1920, 1080, most), most);
        assert_eq!(split_parts_for(OverKind::Tile8x8, 1920, 1080, most), 1);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 1920, 1080, most), 1);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 1280, 720, most), 1);
        assert_eq!(split_parts_for(OverKind::Tile8x8, 2560, 1440, most), 1);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 2560, 1440, most), 2);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 3440, 1440, most), 3);
        assert_eq!(split_parts_for(OverKind::Tile8x8, 3840, 2160, most), 2);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 3840, 2160, most), 4);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 5120, 2880, most), most);
        assert_eq!(split_parts_for(OverKind::FinalGather16x16x8, 5120, 2880, 8), 8);
        let kinds: Vec<_> = OVER.iter().map(|h| over_kind(h)).collect();
        assert_eq!(kinds.iter().filter(|k| **k == OverKind::FinalGather16x16x8).count(), 2);
        assert_eq!(kinds.iter().filter(|k| **k == OverKind::ByContent).count(), 4);
    }
    #[test]
    fn indirect_split_parts_parse_and_clamp() {
        use super::{DEFAULT_SPLIT, MAX_SPLIT, parse_split_parts, source_for};
        assert_eq!(DEFAULT_SPLIT, 4);
        assert_eq!(parse_split_parts(None), 4);
        assert_eq!(parse_split_parts(Some("")), 4);
        assert_eq!(parse_split_parts(Some("abc")), 4);
        assert_eq!(parse_split_parts(Some("1")), 2);
        assert_eq!(parse_split_parts(Some("2")), 2);
        assert_eq!(parse_split_parts(Some(" 4 ")), 4);
        assert_eq!(parse_split_parts(Some("17")), 17);
        assert_eq!(parse_split_parts(Some("18")), MAX_SPLIT);
        assert_eq!(MAX_SPLIT, (1u32 << 20).div_ceil(65_535));
        assert!(matches!(source_for(DEFAULT_SPLIT), std::borrow::Cow::Borrowed(_)));
        assert_eq!(source_for(DEFAULT_SPLIT).as_ref(), SOURCE);
        let four = source_for(4);
        assert!(four.contains("static const uint SPLIT = 4;"));
        let eight = source_for(8);
        assert!(eight.contains("static const uint SPLIT = 8u;"));
        assert!(!eight.contains("static const uint SPLIT = 4;"));
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let res = unsafe {
            D3DCompile(
                four.as_ptr().cast(),
                four.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "4-part clamp shader failed to compile: {res:?}");
    }

    #[test]
    fn split_parts_hold_the_largest_render_size() {
        assert_eq!(source_for(super::DEFAULT_SPLIT).as_ref(), SOURCE);
        assert_eq!(budget_for(super::DEFAULT_SPLIT), 1 << 29);
        assert_eq!(budget_for(2), 1 << 27);
        let two = source_for(2);
        assert!(two.contains("static const uint SPLIT = 2u;"));
        assert!(!two.contains("static const uint BUDGET = 1u << 29;"));
        let eight = source_for(8);
        assert!(eight.contains("static const uint SPLIT = 8u;"));
        assert!(eight.contains("static const uint BUDGET = 1u << 29;"));
        assert!(eight.contains("static const uint GROUPS = 1u << 20;"));
        assert_eq!(budget_for(8), 1 << 29);
        let tiles = (7680 / 16) * 136;
        assert!(tiles <= 65_535, "the tile programs executed as made pass PART");
        let final_gather = 8 * tiles;
        assert!(final_gather <= 8 * 65_535, "{final_gather} groups in 8 parts");
        assert!(final_gather <= 1 << 20, "past the clamp's GROUPS");
        let sizes = [
            (2480, 1792),
            (2560, 1856),
            (2960, 1664),
            (3440, 1440),
            (3840, 2160),
            (5120, 1440),
            (5120, 2160),
            (3840, 2400),
        ];
        for (w, h) in sizes {
            let groups = 8 * u32::div_ceil(w, 16) * u32::div_ceil(h, 16);
            assert!(groups > 2 * 65_535 && groups <= 8 * 65_535, "{w}x{h}: {groups}");
        }
        let largest_record = 8u64 * 65_535 * 64;
        assert!(super::OVER.len() as u64 * largest_record <= u64::from(1u32 << 29));
    }

    #[test]
    fn clamp_shader_compiles_and_uses_group_aggregated_atomics() {
        assert!(SOURCE.contains("InterlockedAdd(budget[6], n, was)"));
        assert!(SOURCE.contains("InterlockedAdd(budget[5], changed_count, was)"));
        assert!(!SOURCE.contains("InterlockedAdd(budget[6], 1u"));
        assert!(!SOURCE.contains("InterlockedAdd(budget[5], 1u"));
        assert!(SOURCE.contains("if (c > BUDGET - total_cost) {\n                total_cost = BUDGET + 1u;\n                break;\n            }"));

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let res = unsafe {
            D3DCompile(
                SOURCE.as_ptr().cast(),
                SOURCE.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "indirect clamp shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        assert!(unsafe { blob.GetBufferSize() } > 0);

        let eight = source_for(8);
        let (mut code8, mut errors8): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        let res8 = unsafe {
            D3DCompile(
                eight.as_ptr().cast(),
                eight.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code8,
                Some(&mut errors8),
            )
        };
        assert!(res8.is_ok(), "8-part clamp shader failed to compile: {res8:?}");
        assert!(code8.is_some());
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn clamp_shader_executes_bit_exact_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device");
        let clamp = make_for(&device).expect("compile clamp pipeline");

        let make_shared = |bytes: u64| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut buf,
                    )
                    .expect("CreateCommittedResource failed");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map failed");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };

        let (src, src_p) = make_shared(4096);
        let (dst, dst_p) = make_shared(4096);
        let (budget, budget_p) = make_shared(256);
        unsafe {
            for i in 0..70u32 {
                let base = (i * 4) as usize;
                if i == 5 {
                    *src_p.add(base) = 1 << 24;
                    *src_p.add(base + 1) = 1;
                } else {
                    *src_p.add(base) = 100;
                    *src_p.add(base + 1) = 3;
                }
                *src_p.add(base + 2) = 7;
                *src_p.add(base + 3) = 11;
            }
        }

        let (ov_src, ov_src_p) = make_shared(256);
        let (ov_dst, ov_dst_p) = make_shared(256);
        let (ov_budget, ov_budget_p) = make_shared(256);
        unsafe {
            for i in 0..4u32 {
                let base = (i * 4) as usize;
                *ov_src_p.add(base) = if i == 3 { 0 } else { 500 };
                *ov_src_p.add(base + 1) = if i == 3 { 0 } else { 2 };
                *ov_src_p.add(base + 2) = i;
                *ov_src_p.add(base + 3) = i + 10;
            }
            *ov_budget_p.add(0) = (1u32 << 27) - 2_500;
        }

        let (split_src, split_src_p) = make_shared(256);
        let (split_dst, split_dst_p) = make_shared(256);
        let (split_budget, split_budget_p) = make_shared(256);
        unsafe {
            *split_src_p.add(0) = 115_200;
            *split_src_p.add(1) = 1;
            *split_src_p.add(2) = 1;
        }

        let (mesh_src, mesh_src_p) = make_shared(256);
        let (mesh_dst, mesh_dst_p) = make_shared(256);
        let (mesh_budget, mesh_budget_p) = make_shared(256);
        unsafe {
            *mesh_src_p.add(0) = 10;
            *mesh_src_p.add(1) = 1;
            *mesh_src_p.add(2) = 1;
            *mesh_src_p.add(3) = 50;
            *mesh_src_p.add(4) = 1;
            *mesh_src_p.add(5) = 1;
            *mesh_src_p.add(6) = u32::MAX;
            *mesh_src_p.add(7) = 1;
            *mesh_src_p.add(8) = 1;
        }

        let (wrap_src, wrap_src_p) = make_shared(4096);
        let (wrap_dst, wrap_dst_p) = make_shared(4096);
        let (wrap_budget, wrap_budget_p) = make_shared(256);
        unsafe {
            for i in 0..64u32 {
                let base = (i * 4) as usize;
                *wrap_src_p.add(base) = 1;
                *wrap_src_p.add(base + 1) = 1u32 << 26;
                *wrap_src_p.add(base + 2) = i;
                *wrap_src_p.add(base + 3) = i + 1;
            }
        }

        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList");

            assert!(record_clamp_at(
                &clamp,
                &list,
                (&dst, 0),
                budget.GetGPUVirtualAddress(),
                (&src, 0),
                None,
                (0, 16, 70),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&ov_dst, 0),
                ov_budget.GetGPUVirtualAddress(),
                (&ov_src, 0),
                None,
                (0, 16, 4),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&split_dst, 0),
                split_budget.GetGPUVirtualAddress(),
                (&split_src, 0),
                None,
                (2, 12, 1),
                IN_PARTS,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&mesh_dst, 0),
                mesh_budget.GetGPUVirtualAddress(),
                (&mesh_src, 0),
                None,
                (10, 12, 3),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&wrap_dst, 0),
                wrap_budget.GetGPUVirtualAddress(),
                (&wrap_src, 0),
                None,
                (0, 16, 64),
                0,
            ));

            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.Signal(&fence, 1).expect("Signal");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);

            assert_eq!((*dst_p.add(0), *dst_p.add(1), *dst_p.add(2), *dst_p.add(3)), (100, 3, 7, 11));
            assert_eq!((*dst_p.add(5 * 4), *dst_p.add(5 * 4 + 1)), (0, 0));
            assert_eq!((*dst_p.add(69 * 4), *dst_p.add(69 * 4 + 1)), (100, 3));
            assert_eq!(*budget_p.add(0), 69 * 300);
            assert_eq!(*budget_p.add(1), 0, "non-mesh dispatch must not touch largest_asked");
            assert_eq!(*budget_p.add(2), 0, "non-mesh dispatch must not touch all_asked");
            assert_eq!(*budget_p.add(5), 1, "only sentinel draw changed");
            assert_eq!(*budget_p.add(6), 70, "all 70 draw records counted");

            assert_eq!((*ov_dst_p.add(0), *ov_dst_p.add(1)), (500, 2));
            assert_eq!((*ov_dst_p.add(4), *ov_dst_p.add(5)), (500, 2));
            assert_eq!((*ov_dst_p.add(8), *ov_dst_p.add(9)), (0, 0));
            assert_eq!((*ov_dst_p.add(12), *ov_dst_p.add(13)), (0, 0));
            assert_eq!(*ov_budget_p.add(0), 1u32 << 27, "budget should saturate cleanly");
            assert_eq!(*ov_budget_p.add(5), 1, "only record 2 overflowed");
            assert_eq!(*ov_budget_p.add(6), 4, "all 4 records counted");

            assert_eq!((*split_dst_p.add(0), *split_dst_p.add(1), *split_dst_p.add(2)), (65_535, 1, 1));
            assert_eq!((*split_dst_p.add(3), *split_dst_p.add(4), *split_dst_p.add(5)), (49_665, 1, 1));
            assert_eq!((*split_dst_p.add(6), *split_dst_p.add(7), *split_dst_p.add(8)), (0, 0, 0));
            assert_eq!((*split_dst_p.add(9), *split_dst_p.add(10), *split_dst_p.add(11)), (0, 0, 0));
            assert_eq!(*split_budget_p.add(0), 115_200 * 64);
            assert_eq!(*split_budget_p.add(5), 0);
            assert_eq!(*split_budget_p.add(6), 1);

            assert_eq!((*mesh_dst_p.add(0), *mesh_dst_p.add(1), *mesh_dst_p.add(2)), (10, 1, 1));
            assert_eq!((*mesh_dst_p.add(3), *mesh_dst_p.add(4), *mesh_dst_p.add(5)), (50, 1, 1));
            assert_eq!((*mesh_dst_p.add(6), *mesh_dst_p.add(7), *mesh_dst_p.add(8)), (0, 0, 0));
            assert_eq!(*mesh_budget_p.add(0), 60 * 128);
            assert_eq!(*mesh_budget_p.add(1), 50, "largest_asked = 50");
            assert_eq!(*mesh_budget_p.add(2), 60, "all_asked = 10 + 50");
            assert_eq!(*mesh_budget_p.add(5), 1, "1 mesh sentinel record changed");
            assert_eq!(*mesh_budget_p.add(6), 3, "all 3 mesh records counted");

            for i in 0..64usize {
                let expected = if i < 2 { (1, 1u32 << 26) } else { (0, 0) };
                assert_eq!(
                    (*wrap_dst_p.add(i * 4), *wrap_dst_p.add(i * 4 + 1)),
                    expected,
                    "record {i} mismatch in 64x2^26 upper-bound saturation test"
                );
            }
            assert_eq!(*wrap_budget_p.add(0), 1u32 << 27, "budget must saturate at BUDGET");
            assert_eq!(*wrap_budget_p.add(5), 62, "records 2..64 (62 records) must be clamped");
            assert_eq!(*wrap_budget_p.add(6), 64, "all 64 records counted");
        }
    }
}

#[cfg(test)]
mod bound_tests {
    use super::{Bound, FULLRES_REFLECTIONS, OVER, RAW_REFLECTIONS, bounded_with as bounded_for};

    fn bounded_with(hash: &str, fullres_reflections: bool) -> Option<Bound> {
        bounded_for(hash, fullres_reflections, false)
    }

    #[test]
    fn fullres_reflection_passes_split_in_parts_only_when_asked() {
        assert!(FULLRES_REFLECTIONS.windows(2).all(|w| w[0] < w[1]), "sorted for binary_search");
        for h in ["63381c3250b287fa", "ff6fdf23ce0b9048"] {
            assert_eq!(bounded_with(h, false), Some(Bound::Screen), "{h}");
            assert_eq!(bounded_with(h, true), None, "{h}");
        }
        for h in [
            "03e3e26783a5799b",
            "0ffd3b911e35e7d0",
            "6547aeeef562cc81",
            "6d7fe7745ab9c6d8",
            "7168dd781ca7efb9",
            "cdaa46da629ca631",
            "d2b169b82f67ec5b",
            "dd411d22d78b3625",
            "edb8e66237fc38e6",
            "f22a76fcb967ee59",
        ] {
            assert_eq!(bounded_with(h, false), Some(Bound::Unread), "{h}");
            assert_eq!(bounded_with(h, true), None, "{h}");
        }
        for h in ["71883e40620a567a", "34992f2b65a789a5"] {
            assert_eq!(bounded_with(h, false), None, "{h}");
            assert_eq!(bounded_with(h, true), None, "{h}");
        }
        assert_eq!(bounded_with("0000000000000000", true), Some(Bound::Unread));
    }

    #[test]
    fn raw_reflection_traces_split_in_parts_only_with_raw_reflections() {
        assert!(RAW_REFLECTIONS.windows(2).all(|w| w[0] < w[1]), "sorted for binary_search");
        for h in RAW_REFLECTIONS {
            assert!(FULLRES_REFLECTIONS.binary_search(h).is_err() && OVER.binary_search(h).is_err(), "{h}");
            assert_eq!(bounded_for(h, false, false), Some(Bound::Unread), "{h}");
            assert_eq!(bounded_for(h, true, false), Some(Bound::Unread), "{h}");
            assert_eq!(bounded_for(h, true, true), None, "{h}");
        }
        for h in FULLRES_REFLECTIONS {
            assert_eq!(bounded_for(h, true, true), None, "{h}");
        }
        assert_eq!(bounded_for("0000000000000000", true, true), Some(Bound::Unread));
    }
}
