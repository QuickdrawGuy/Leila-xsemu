use std::borrow::Cow;
use std::sync::{Mutex, OnceLock};

use leila_shader::emit::StaticSampler;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};

type Words = [u32; 10];

const TITLE: [Words; 27] = [
    [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
];

const TITLE_ANISO_16: [Words; 4] = [
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x10, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x10, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x10, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x10, 0x1, 0x0, 0x0, 0x41400000],
];

pub(crate) fn asked(samplers: &[StaticSampler]) -> Cow<'_, [StaticSampler]> {
    if crate::sampler::aniso_16() { raised(samplers) } else { Cow::Borrowed(samplers) }
}

fn raised(samplers: &[StaticSampler]) -> Cow<'_, [StaticSampler]> {
    const PLAIN_ANISOTROPIC: u32 = 0x55;
    fn raise(s: &StaticSampler) -> bool {
        s.filter == PLAIN_ANISOTROPIC && s.max_anisotropy > 1
    }
    if !samplers.iter().any(raise) {
        return Cow::Borrowed(samplers);
    }
    let mut samplers = samplers.to_vec();
    for s in samplers.iter_mut().filter(|s| raise(s)) {
        s.max_anisotropy = crate::sampler::MOST_ANISOTROPY;
    }
    Cow::Owned(samplers)
}

const GENERATION: u32 = 1;

struct List {
    samplers: Vec<Words>,
    placed: usize,
}

impl List {
    fn prime<E>(
        mut make: impl FnMut(&Words) -> Result<(), E>,
    ) -> (Self, Option<(&'static Words, E)>) {
        for (placed, w) in TITLE.iter().enumerate() {
            if let Err(e) = make(w) {
                return (Self::primed(placed), Some((w, e)));
            }
        }
        (Self::primed(TITLE.len()), None)
    }

    fn prime_aniso_16<E>(
        &mut self,
        mut make: impl FnMut(&Words) -> Result<(), E>,
    ) -> Option<(&'static Words, E)> {
        for w in &TITLE_ANISO_16 {
            if let Err(e) = make(w) {
                return Some((w, e));
            }
            self.samplers.push(*w);
            self.placed += 1;
        }
        None
    }

    fn primed(placed: usize) -> Self {
        Self {
            samplers: TITLE[..placed].to_vec(),
            placed,
        }
    }

    fn identity(&self) -> Vec<u8> {
        let mut identity = b"title places".to_vec();
        if self.placed != TITLE.len() {
            identity.extend((self.placed as u32).to_le_bytes());
        }
        identity
    }
}

struct Made {
    list: List,
    _roots: Vec<ID3D12RootSignature>,
}

unsafe impl Send for Made {}

static MADE: OnceLock<Mutex<Made>> = OnceLock::new();

struct Primed {
    samplers: Vec<Words>,
    placed: usize,
}

static PRIMED: OnceLock<Primed> = OnceLock::new();

pub(crate) fn prime(device: &ID3D12Device) {
    if crate::host::on_wine() || !nvidia(device) {
        return;
    }
    let mut roots = Vec::with_capacity(TITLE.len());
    let mut make = |w: &Words| root_with(device, w).map(|root| roots.push(root));
    let (mut list, mut refused) = List::prime(&mut make);
    if refused.is_none() && crate::sampler::aniso_16() {
        refused = list.prime_aniso_16(&mut make);
    }
    match refused {
        Some((w, e)) => {
            tracing::warn!(error = %e, sampler = ?w, placed = list.placed, "static samplers: one was refused, the order ends before it this run; pipelines with it or a later one are compiled at every start")
        }
        None => tracing::info!(
            samplers = list.placed,
            "static samplers: made first, in a fixed order (NVIDIA)"
        ),
    }
    let snapshot = Primed {
        samplers: list.samplers.clone(),
        placed: list.placed,
    };
    if MADE.set(Mutex::new(Made {
        list,
        _roots: roots,
    })).is_ok() {
        let _ = PRIMED.set(snapshot);
    }
}

pub(crate) fn places(device: &ID3D12Device, samplers: &[StaticSampler]) -> Vec<u8> {
    let Some(made) = MADE.get().filter(|_| !samplers.is_empty()) else {
        return Vec::new();
    };
    if let Some(primed) = PRIMED.get()
        && let Some(places) = primed_places(primed, samplers, || {
            RUN_OWN.set(true);
            run()
        })
    {
        return places;
    }
    let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
    let Made {
        list,
        _roots: roots,
    } = &mut *made;
    places_in(
        list,
        samplers,
        || {
            RUN_OWN.set(true);
            run()
        },
        |w| match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => tracing::warn!(error = %e, "static samplers: refused"),
        },
    )
}

fn places_in(
    list: &mut List,
    samplers: &[StaticSampler],
    run: impl Fn() -> u128,
    mut unlisted: impl FnMut(&Words),
) -> Vec<u8> {
    let mut places = Vec::with_capacity(samplers.len());
    for s in samplers {
        let w = words(s);
        let place = list.samplers.iter().position(|m| *m == w).unwrap_or_else(|| {
            tracing::warn!(sampler = ?w, "static samplers: one not in the list, its pipelines are compiled at every start");
            unlisted(&w);
            list.samplers.push(w);
            list.samplers.len() - 1
        });
        places.push((place as u32, (place >= list.placed).then(&run)));
    }
    encode(&places)
}

fn primed_places(primed: &Primed, samplers: &[StaticSampler], run: impl Fn() -> u128) -> Option<Vec<u8>> {
    let mut found = Vec::with_capacity(samplers.len());
    for s in samplers {
        let w = words(s);
        found.push(primed.samplers.iter().position(|m| *m == w)?);
    }
    let places: Vec<(u32, Option<u128>)> = found
        .into_iter()
        .map(|place| (place as u32, (place >= primed.placed).then(&run)))
        .collect();
    Some(encode(&places))
}

fn encode(places: &[(u32, Option<u128>)]) -> Vec<u8> {
    if places.is_empty() {
        return Vec::new();
    }
    let mut name = b"sampler places".to_vec();
    name.extend(GENERATION.to_le_bytes());
    for &(place, run) in places {
        name.extend(place.to_le_bytes());
        if let Some(run) = run {
            name.extend(run.to_le_bytes());
        }
    }
    name
}

thread_local! {
    static RUN_OWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn take_run_own() -> bool {
    RUN_OWN.replace(false)
}

pub(crate) fn identity() -> Vec<u8> {
    let Some(made) = MADE.get() else {
        return b"unordered".to_vec();
    };
    made.lock()
        .unwrap_or_else(|e| e.into_inner())
        .list
        .identity()
}

fn run() -> u128 {
    static RUN: OnceLock<u128> = OnceLock::new();
    *RUN.get_or_init(|| std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos()) ^ u128::from(std::process::id()) << 96)
}

fn nvidia(device: &ID3D12Device) -> bool {
    unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
            .and_then(|a| a.GetDesc1())
            .is_ok_and(|d| d.VendorId == 0x10de)
    }
}

fn words(s: &StaticSampler) -> Words {
    let [u, v, w] = s.address;
    [
        s.filter,
        u,
        v,
        w,
        s.mip_lod_bias.to_bits(),
        s.max_anisotropy,
        s.comparison,
        s.border,
        s.min_lod.to_bits(),
        s.max_lod.to_bits(),
    ]
}

fn root_with(device: &ID3D12Device, w: &Words) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumStaticSamplers: 1, pStaticSamplers: &sampler, ..Default::default() };
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(w: &Words) -> StaticSampler {
        StaticSampler {
            filter: w[0],
            address: [w[1], w[2], w[3]],
            mip_lod_bias: f32::from_bits(w[4]),
            max_anisotropy: w[5],
            comparison: w[6],
            border: w[7],
            min_lod: f32::from_bits(w[8]),
            max_lod: f32::from_bits(w[9]),
        }
    }

    const RELEASED: [Words; 27] = [
        [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
        [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
        [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
        [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
        [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
        [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
        [
            0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000,
        ],
        [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
        [
            0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000,
        ],
        [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
        [0x0, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    ];

    const _: () = assert!(
        TITLE.len() == RELEASED.len(),
        "TITLE and RELEASED differ in length: append a new sampler to both"
    );

    #[test]
    fn the_released_places_are_kept() {
        assert_eq!(
            TITLE, RELEASED,
            "a released static sampler place moved. NEVER reorder, change or remove an entry of \
             RELEASED or TITLE: append new samplers at the end of both. A moved place \
             makes every blob on players' disks sample through the wrong samplers on native \
             Windows NVIDIA, with no error (blocky shadows, dark skin); it needs a maintainer's \
             decision and a Cache FULL release"
        );
    }

    #[test]
    fn the_16_sample_ones_follow_the_titles() {
        let (mut list, refused) = List::prime(|_| Ok::<(), ()>(()));
        assert!(refused.is_none());
        assert_eq!(list.identity(), b"title places");
        assert!(list.prime_aniso_16(|_| Ok::<(), ()>(())).is_none());
        assert_eq!(list.placed, TITLE.len() + TITLE_ANISO_16.len());
        assert_eq!(list.samplers, [&TITLE[..], &TITLE_ANISO_16[..]].concat());
        assert_ne!(list.identity(), b"title places");

        let own: Vec<StaticSampler> = TITLE.iter().map(sampler).collect();
        let mut moved = Vec::new();
        for (place, (now, own)) in raised(&own).iter().zip(&own).enumerate() {
            let at = list.samplers.iter().position(|w| *w == words(now)).expect("placed");
            assert!(at < list.placed);
            if own.filter == 0x55 {
                assert_eq!(*now, StaticSampler { max_anisotropy: 16, ..*own });
                moved.push((place, at));
            } else {
                assert_eq!((now, at), (own, place));
            }
        }
        assert_eq!(moved, [(10, 27), (14, 28), (16, 29), (17, 29), (18, 30)]);

        for (filter, max_anisotropy) in [(0xd5, 4), (0x155, 4), (0x55, 1), (0x15, 1)] {
            let one = [StaticSampler { filter, max_anisotropy, ..own[10] }];
            assert!(matches!(raised(&one), Cow::Borrowed(s) if s == one));
        }
    }

    #[test]
    fn a_refused_16_sample_one_keeps_the_places_before_it() {
        let mut list = List::primed(TITLE.len());
        let mut asked = 0;
        let refused = list.prime_aniso_16(|_| {
            asked += 1;
            if asked == 3 { Err("refused") } else { Ok(()) }
        });
        assert_eq!(refused, Some((&TITLE_ANISO_16[2], "refused")));
        assert_eq!((asked, list.placed, list.samplers.len()), (3, TITLE.len() + 2, TITLE.len() + 2));
    }

    #[test]
    fn the_titles_samplers_are_distinct() {
        let distinct: std::collections::HashSet<_> = TITLE.iter().collect();
        assert_eq!(distinct.len(), TITLE.len());
    }

    #[test]
    fn generation_passes_over_earlier_blobs() {
        let root = b"a serialized root signature".as_slice();
        let named = |places: &[u8]| super::super::blobs::name("compute", &[root, places].concat(), &[b"code"], "");
        for place in [0u32, 1, 7, 24] {
            let before = [b"sampler places".as_slice(), &place.to_le_bytes()].concat();
            let now = encode(&[(place, None)]);
            assert_eq!(now, [b"sampler places".as_slice(), &GENERATION.to_le_bytes(), &place.to_le_bytes()].concat());
            assert_ne!(now, before);
            assert_ne!(named(&now), named(&before));
        }
        let two = encode(&[(3, None), (5, None)]);
        assert_ne!(two, [b"sampler places".as_slice(), &3u32.to_le_bytes(), &5u32.to_le_bytes()].concat());
        assert_eq!(encode(&[(3, Some(9))]).len(), 14 + 4 + 4 + 16);
        assert!(encode(&[]).is_empty());
        assert_eq!(named(&encode(&[])), super::super::blobs::name("compute", root, &[b"code"], ""));
    }

    #[test]
    fn places_lookup_encodes_title_and_unlisted_with_generation() {
        use std::cell::Cell;
        let root = b"a serialized root signature".as_slice();
        let named = |places: &[u8]| super::super::blobs::name("compute", &[root, places].concat(), &[b"code"], "");
        let tag = |places: &[u32]| {
            let mut bytes = b"sampler places".to_vec();
            bytes.extend(GENERATION.to_le_bytes());
            places.iter().for_each(|p| bytes.extend(p.to_le_bytes()));
            bytes
        };
        let run_id = 0x0123_4567_89ab_cdef_0011_2233_4455_6677u128;
        let runs = Cell::new(0);
        let run = || {
            runs.set(runs.get() + 1);
            run_id
        };
        let made_now = Cell::new(0);
        let mut list = List::primed(TITLE.len());

        for (i, w) in TITLE.iter().enumerate() {
            let now = places_in(&mut list, &[sampler(w)], run, |_| {
                made_now.set(made_now.get() + 1)
            });
            let before = [b"sampler places".as_slice(), &(i as u32).to_le_bytes()].concat();
            assert_eq!(now, tag(&[i as u32]));
            assert_ne!(now, before);
            assert_ne!(named(&now), named(&before));
        }
        let two = places_in(
            &mut list,
            &[sampler(&TITLE[3]), sampler(&TITLE[5])],
            run,
            |_| unreachable!(),
        );
        assert_eq!(two, tag(&[3, 5]));
        assert_ne!(
            named(&two),
            named(
                &[
                    b"sampler places".as_slice(),
                    &3u32.to_le_bytes(),
                    &5u32.to_le_bytes()
                ]
                .concat()
            )
        );
        assert_eq!(
            (runs.get(), made_now.get(), list.samplers.len()),
            (0, 0, TITLE.len())
        );

        let mut other = TITLE[0];
        other[4] = 0.25f32.to_bits();
        let first = places_in(
            &mut list,
            &[sampler(&TITLE[2]), sampler(&other)],
            run,
            |w| {
                assert_eq!(*w, other);
                made_now.set(made_now.get() + 1);
            },
        );
        let mut own = tag(&[2, TITLE.len() as u32]);
        own.extend(run_id.to_le_bytes());
        assert_eq!(first, own);
        assert_eq!(
            (
                runs.get(),
                made_now.get(),
                list.samplers.len(),
                list.samplers[TITLE.len()]
            ),
            (1, 1, TITLE.len() + 1, other)
        );
        let again = places_in(
            &mut list,
            &[sampler(&TITLE[2]), sampler(&other)],
            run,
            |_| unreachable!(),
        );
        assert_eq!(again, first);
        assert_eq!((runs.get(), list.samplers.len()), (2, TITLE.len() + 1));

        let none = places_in(&mut list, &[], run, |_| unreachable!());
        assert!(none.is_empty());
        assert_eq!(runs.get(), 2);
        assert_eq!(named(&none), super::super::blobs::name("compute", root, &[b"code"], ""));
    }

    const RUN: u128 = 0x0123_4567_89ab_cdef_0011_2233_4455_6677;

    fn one(place: usize, own: bool) -> Vec<u8> {
        encode(&[(place as u32, own.then_some(RUN))])
    }

    fn check_refused_at(refused: usize) {
        use std::cell::Cell;
        let made_now = Cell::new(0);
        let mut list = List::primed(refused);
        assert_eq!(list.samplers, TITLE[..refused]);
        for (i, w) in TITLE[..refused].iter().enumerate() {
            let name = places_in(
                &mut list,
                &[sampler(w)],
                || unreachable!("placed {i}"),
                |_| unreachable!(),
            );
            assert_eq!(name, one(i, false), "placed {i} of {refused}");
        }
        for (i, w) in TITLE.iter().enumerate().skip(refused) {
            let name = places_in(
                &mut list,
                &[sampler(w)],
                || RUN,
                |m| {
                    assert_eq!(m, w, "made the one met");
                    made_now.set(made_now.get() + 1);
                },
            );
            assert_eq!(name, one(i, true), "met {i} after a refusal at {refused}");
            let again = places_in(&mut list, &[sampler(w)], || RUN, |_| unreachable!());
            assert_eq!(again, name, "met {i} again after a refusal at {refused}");
        }
        assert_eq!(made_now.get(), TITLE.len() - refused);
        assert_eq!(list.samplers, TITLE);
    }

    #[test]
    fn priming_stops_at_the_first_refusal() {
        for refused in 0..=TITLE.len() {
            let mut asked = Vec::new();
            let (list, refusal) = List::prime(|w| {
                asked.push(*w);
                if asked.len() == refused + 1 {
                    Err("refused")
                } else {
                    Ok(())
                }
            });
            assert_eq!(list.placed, refused, "refused at {refused}");
            assert_eq!(list.samplers, TITLE[..refused]);
            assert_eq!(
                asked,
                TITLE[..(refused + 1).min(TITLE.len())],
                "asked after a refusal"
            );
            assert_eq!(refusal, TITLE.get(refused).map(|w| (w, "refused")));
        }
    }

    #[test]
    fn a_refusal_of_the_next_to_last_keeps_the_places_before_it() {
        check_refused_at(TITLE.len() - 2);
    }

    #[test]
    fn a_refusal_of_the_last_keeps_the_places_before_it() {
        check_refused_at(TITLE.len() - 1);
    }

    #[test]
    fn a_refusal_anywhere_keeps_the_places_before_it() {
        for refused in 0..TITLE.len() {
            check_refused_at(refused);
        }
    }

    #[test]
    fn a_refused_sampler_met_at_its_title_index_is_this_runs() {
        let at = TITLE.len() - 2;
        let mut list = List::primed(at);
        let name = places_in(&mut list, &[sampler(&TITLE[at])], || RUN, |_| {});
        assert_eq!(list.samplers.len(), at + 1);
        assert_eq!(name, one(at, true));
        let both = places_in(
            &mut list,
            &[sampler(&TITLE[at - 1]), sampler(&TITLE[at])],
            || RUN,
            |_| unreachable!(),
        );
        assert_eq!(
            both,
            encode(&[(at as u32 - 1, None), (at as u32, Some(RUN))])
        );
    }

    #[test]
    fn samplers_met_out_of_order_after_a_refusal_are_this_runs() {
        let at = TITLE.len() - 2;
        let mut other = TITLE[0];
        other[4] = 0.25f32.to_bits();
        let mut list = List::primed(at);
        let met = [other, TITLE[at + 1], TITLE[at]];
        for (i, w) in met.iter().enumerate() {
            let name = places_in(&mut list, &[sampler(w)], || RUN, |_| {});
            assert_eq!(name, one(at + i, true), "met {i}th");
        }
        assert_eq!(list.samplers[at..], met);
        let mut whole = List::primed(TITLE.len());
        let name = places_in(
            &mut whole,
            &[sampler(&TITLE[at])],
            || RUN,
            |_| unreachable!(),
        );
        assert_eq!(name, one(at, false), "a whole list shares it");
    }

    #[test]
    fn the_identity_tells_a_whole_list_from_each_part() {
        let whole = List::primed(TITLE.len());
        assert_eq!(whole.identity(), b"title places");
        let mut seen = std::collections::HashSet::from([whole.identity()]);
        for placed in 0..TITLE.len() {
            let mut list = List::primed(placed);
            let identity = list.identity();
            assert_eq!(
                identity,
                [b"title places".as_slice(), &(placed as u32).to_le_bytes()].concat(),
                "every run that placed {placed}"
            );
            assert!(
                seen.insert(identity.clone()),
                "placed {placed} reads another list's manifest"
            );
            for w in &TITLE[placed..] {
                places_in(&mut list, &[sampler(w)], || RUN, |_| {});
            }
            assert_eq!(list.samplers, TITLE);
            assert_eq!(
                list.identity(),
                identity,
                "placed {placed}, then met the rest"
            );
        }
    }

    #[test]
    fn the_primed_snapshot_matches_the_listed_places() {
        use std::cell::Cell;
        for placed in 0..=TITLE.len() {
            let snapshot = Primed {
                samplers: TITLE[..placed].to_vec(),
                placed,
            };
            for i in 0..placed {
                let runs = Cell::new(0);
                let run = || {
                    runs.set(runs.get() + 1);
                    RUN
                };
                let fast = primed_places(&snapshot, &[sampler(&TITLE[i])], &run).expect("in the snapshot");
                let mut list = List::primed(placed);
                let slow = places_in(&mut list, &[sampler(&TITLE[i])], run, |_| unreachable!());
                assert_eq!(fast, slow, "placed {placed}, sampler {i}");
                assert_eq!(runs.get(), 0, "placed {placed}, sampler {i}");
            }
            for w in &TITLE[placed..] {
                let runs = Cell::new(0);
                let declined = primed_places(&snapshot, &[sampler(w)], || {
                    runs.set(runs.get() + 1);
                    RUN
                });
                assert!(declined.is_none(), "placed {placed}: a sampler past it");
                assert_eq!(runs.get(), 0, "no run number is drawn for a declined lookup");
            }
        }
        let placed = TITLE.len() - 2;
        let snapshot = Primed {
            samplers: TITLE[..placed].to_vec(),
            placed,
        };
        let mut list = List::primed(placed);
        let pair = [sampler(&TITLE[2]), sampler(&TITLE[5])];
        let runs = Cell::new(0);
        let run = || {
            runs.set(runs.get() + 1);
            RUN
        };
        let fast = primed_places(&snapshot, &pair, &run).expect("both in the snapshot");
        assert_eq!(fast, places_in(&mut list, &pair, run, |_| unreachable!()));
        assert_eq!(runs.get(), 0);
        assert!(primed_places(&snapshot, &[sampler(&TITLE[placed])], || RUN).is_none());
        let mut other = TITLE[0];
        other[4] = 0.25f32.to_bits();
        assert!(primed_places(&snapshot, &[sampler(&other)], || RUN).is_none());
    }

    #[test]
    #[ignore = "needs an NVIDIA card on native Windows"]
    fn places_are_the_lists() {
        let device = &crate::host::host().expect("a device").device;
        if crate::host::on_wine() || !nvidia(device) {
            assert_eq!(identity(), b"unordered");
            eprintln!("not NVIDIA on native Windows, static samplers are not primed; skipped");
            return;
        }
        assert_eq!(identity(), b"title places");
        let _ = take_run_own();
        for (i, w) in TITLE.iter().enumerate() {
            let name = places(device, &[sampler(w)]);
            assert_eq!(
                name,
                [b"sampler places".as_slice(), &GENERATION.to_le_bytes(), &(i as u32).to_le_bytes()].concat()
            );
            assert!(!take_run_own(), "a listed sampler's place is every run's");
        }
        let mut other = TITLE[0];
        other[4] = 0.25f32.to_bits();
        let name = places(device, &[sampler(&other)]);
        assert_eq!(name.len(), 14 + 4 + 4 + 16);
        assert!(take_run_own(), "one not listed has this run's own");
        assert!(!take_run_own(), "taken");
        assert_eq!(name, places(device, &[sampler(&other)]));
        assert!(take_run_own());
        assert!(places(device, &[]).is_empty());
        assert!(!take_run_own());
        assert_eq!(identity(), b"title places");
    }
}
