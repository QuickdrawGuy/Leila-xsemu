use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_TYPE_UAV};

use crate::host::HostList;

const PROGRAMS: [(&str, &str); 58] = [
    ("bad01f53f53248e5", "material tiles"),
    ("52a86f2c41d1882b", "shadow map min/max"),
    ("9991e29feaa26e3e", "shadow tiles"),
    ("67353810417f6c19", "traced shadow tile counts"),
    ("4e9b58cc637d9272", "traced shadow tiles"),
    ("b8f3f7979d6bbc50", "raster shadow tiles"),
    ("191ecaed66eea3b1", "sun filter"),
    ("be6ce5d849d51127", "sun filter CB"),
    ("ab5455fc6abb804f", "sun filter alpha"),
    ("922e1d0ee1e19a85", "sun filter alpha CB"),
    ("ce79e9eba7ae0348", "sun filter PPPC"),
    ("20b78ee12ecdb57d", "sun filter CB PPPC"),
    ("d7db57731ada919b", "sun filter alpha PPPC"),
    ("f133e35efed2a48a", "sun filter alpha CB PPPC"),
    ("a1b20bc47e3c9597", "far sun full"),
    ("17829ac71aab4e8d", "far sun with history"),
    ("e8c962358d862e3f", "far sun leak plug full"),
    ("afeea48bbb9913ad", "far sun leak plug with history"),
    ("eae3498e6553afa8", "raster shadow tile counts"),
    ("65de113e23fa4fdd", "misc filter"),
    ("804b342cb4b9d1e9", "misc filter CB"),
    ("466ec41d3f9d24c0", "misc filter PPPC"),
    ("56f3bf2d9388e5a7", "misc filter CB PPPC"),
    ("31d703207b51549a", "misc filter alpha"),
    ("fa0bd10a35bfef3c", "misc filter alpha PPPC"),
    ("240cb516c1af0bc3", "misc filter hair"),
    ("b4b0427232707598", "misc filter hair PPPC"),
    ("1d44a723bdebbf27", "misc filter hair alpha"),
    ("abd7a22106898c66", "misc filter hair alpha PPPC"),
    ("0c028454b58543f0", "raster shadow clear"),
    ("eab96ed5d1684967", "traced shadow clear"),
    ("1580e5a72e54fcdf", "shadow tile clear"),
    ("7b2c3c1db2298f44", "shadow tile balance"),
    ("fea2b7d3f17b504f", "material tiles 2"),
    ("881646f629ed5b13", "traced sun far"),
    ("e9c39e7efe3c508d", "traced sun"),
    ("534b3645dd344ab2", "traced sun tiled far"),
    ("fb515ca95d694c18", "traced sun tiled"),
    ("43ce3255529b200a", "traced sun history"),
    ("b1e1f8b58b12a8bb", "traced sun history far"),
    ("1250dc0656b3c091", "traced sun history tiled"),
    ("813783478ebb80e6", "traced sun history tiled far"),
    ("c2d3fdeffa839418", "traced sun history 1/2"),
    ("a96bb7e19625fc8d", "traced sun history 1/2 far"),
    ("ffd9788ba9fec033", "traced sun history 1/2 tiled"),
    ("a41f0b553a07e79d", "traced sun history 1/2 tiled far"),
    ("9ad3577822ed8af2", "traced sun history 1/4"),
    ("9701445db7a7e2f9", "traced sun history 1/4 far"),
    ("693d1d787d4a22eb", "traced sun history 1/4 tiled"),
    ("22f3f0f74693bff9", "traced sun history 1/4 tiled far"),
    ("d50c03da6d935d87", "traced sun history 1/8"),
    ("f656e96a62bb116b", "traced sun history 1/8 far"),
    ("7ec122fc9eedf367", "traced sun history 1/8 tiled"),
    ("221925bf9ed4e06e", "traced sun history 1/8 tiled far"),
    ("a0544eac81df1fc8", "far sun whole"),
    ("d4c32d1ea3b676be", "far sun whole with history"),
    ("ff6a098566877642", "far sun whole leak plug"),
    ("ba263b6ab4b6d619", "far sun whole leak plug with history"),
];

struct Seen {
    ran: AtomicU32,
    dropped: AtomicU32,
    groups: AtomicU64,
}

static SEEN: [Seen; PROGRAMS.len()] =
    [const { Seen { ran: AtomicU32::new(0), dropped: AtomicU32::new(0), groups: AtomicU64::new(0) } }; PROGRAMS.len()];
static EVER: AtomicBool = AtomicBool::new(false);

pub(crate) fn of(hash: &str) -> Option<u8> {
    PROGRAMS.iter().position(|(program, _)| *program == hash).map(|i| i as u8)
}

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LIGHT_WAITS");
        if on {
            tracing::info!("light tiles and sun shadow: each pass waits for the writes before it (LEILA_LIGHT_WAITS=1)");
        }
        on
    })
}

pub(crate) fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::LIGHT_WAITS)
}

pub(crate) fn waits(light: Option<u8>) -> bool {
    light.is_some() && on()
}

pub(crate) fn order(list: &HostList) {
    crate::waits::noted(Some(list), crate::waits::By::NoRt);
    unsafe {
        list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }])
    };
}

pub(crate) fn ran(light: Option<u8>, groups: Option<[u32; 3]>) {
    let Some(seen) = light.and_then(|i| SEEN.get(usize::from(i))) else { return };
    seen.ran.fetch_add(1, Relaxed);
    seen.groups.store(groups.map_or(0, packed), Relaxed);
    if !EVER.load(Relaxed) {
        EVER.store(true, Relaxed);
    }
}

pub(crate) fn dropped(light: Option<u8>) {
    if let Some(seen) = light.and_then(|i| SEEN.get(usize::from(i))) {
        seen.dropped.fetch_add(1, Relaxed);
    }
}

fn packed(groups: [u32; 3]) -> u64 {
    groups.iter().rev().fold(0, |all, n| all << 16 | u64::from((*n).min(0xFFFF)))
}

fn size(groups: u64) -> String {
    match groups {
        0 => "indirect".to_owned(),
        g => format!("{}x{}x{}", g & 0xFFFF, g >> 16 & 0xFFFF, g >> 32 & 0xFFFF),
    }
}

fn told(met: &[(&str, u32, u32, u64)]) -> String {
    let one = |(name, ran, out, groups): &(&str, u32, u32, u64)| match (ran, out) {
        (0, out) => format!("{name} LEFT OUT {out} times"),
        (_, 0) => format!("{name} {}", size(*groups)),
        (_, out) => format!("{name} {} (LEFT OUT {out} times)", size(*groups)),
    };
    met.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn news(met: &[(&str, u32, u32, u64)]) -> String {
    let rough = |out: u32| out.checked_ilog10().map_or(0, |digits| 10u32.pow(digits));
    told(&met.iter().map(|&(name, ran, out, groups)| (name, ran, rough(out), groups)).collect::<Vec<_>>())
}

const LINES: u32 = 40;

pub(crate) fn line() {
    static LAST: Mutex<(String, [u32; 2])> = Mutex::new((String::new(), [0; 2]));
    let met: Vec<_> = PROGRAMS
        .iter()
        .zip(&SEEN)
        .map(|((_, name), s)| (*name, s.ran.swap(0, Relaxed), s.dropped.swap(0, Relaxed), s.groups.load(Relaxed)))
        .filter(|(_, ran, out, _)| ran | out != 0)
        .collect();
    if met.is_empty() {
        return;
    }
    let waits = if on() { "on" } else { "off" };
    let now = format!("waits {waits}: {}", news(&met));
    let out = usize::from(met.iter().any(|m| m.2 != 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.0 == now || last.1[out] >= LINES {
        return;
    }
    last.1[out] += 1;
    let ([rw, rh], [ow, oh]) = crate::vrs::sizes();
    let pool = if crate::cardmem::share_pool() { "shared" } else { "apart" };
    tracing::info!("light passes, drawn {rw}x{rh} shown {ow}x{oh}, alias pool {pool}, waits {waits}: {}", told(&met));
    last.0 = now;
}

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::LIGHT_WAITS != 0 && !EVER.load(Relaxed)).then_some("no light tile or sun shadow pass ran")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_program_is_named_once_by_a_whole_hash() {
        for (i, (hash, name)) in PROGRAMS.iter().enumerate() {
            assert!(hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "{hash}");
            assert_eq!(of(hash), Some(i as u8), "{hash} twice");
            assert!(PROGRAMS.iter().filter(|(_, n)| n == name).count() == 1, "{name} twice");
        }
        assert_eq!(of(""), None);
    }

    #[test]
    fn the_sun_shadow_programs_are_the_titles() {
        let titles = [
            ("65de113e23fa4fdd", "CS_ShadowRenderTiledMisc"),
            ("804b342cb4b9d1e9", "CS_ShadowRenderTiledMiscCB"),
            ("466ec41d3f9d24c0", "CS_ShadowRenderTiledMiscPPPC"),
            ("56f3bf2d9388e5a7", "CS_ShadowRenderTiledMiscCBPPPC"),
            ("31d703207b51549a", "CS_ShadowRenderTiledMiscAlpha"),
            ("fa0bd10a35bfef3c", "CS_ShadowRenderTiledMiscAlphaPPPC"),
            ("240cb516c1af0bc3", "CS_ShadowRenderTiledMiscHair"),
            ("b4b0427232707598", "CS_ShadowRenderTiledMiscHairPPPC"),
            ("1d44a723bdebbf27", "CS_ShadowRenderTiledMiscHairAlpha"),
            ("abd7a22106898c66", "CS_ShadowRenderTiledMiscHairAlphaPPPC"),
            ("0c028454b58543f0", "CS_ShadowUnifiedClearRaster"),
            ("eab96ed5d1684967", "CS_ShadowUnifiedClearRT"),
            ("1580e5a72e54fcdf", "CS_ShadowTileSimpleClear"),
            ("7b2c3c1db2298f44", "CS_ShadowTileBalanceRTCost"),
            ("fea2b7d3f17b504f", "CS_MaterialTiles"),
            ("881646f629ed5b13", "CS_RTShadowTrace32HQFarOnly"),
            ("e9c39e7efe3c508d", "CS_RTShadowTrace32HQ"),
            ("534b3645dd344ab2", "CS_RTShadowTrace32HQ_TiledFarOnly"),
            ("fb515ca95d694c18", "CS_RTShadowTrace32HQ_Tiled"),
            ("43ce3255529b200a", "CS_RTShadowTrace32TemporalHQ"),
            ("b1e1f8b58b12a8bb", "CS_RTShadowTrace32TemporalHQFarOnly"),
            ("1250dc0656b3c091", "CS_RTShadowTrace32TemporalHQ_Tiled"),
            ("813783478ebb80e6", "CS_RTShadowTrace32TemporalHQ_TiledFarOnly"),
            ("c2d3fdeffa839418", "CS_RTShadowTrace32TemporalHQ_OneOver2RPP"),
            ("a96bb7e19625fc8d", "CS_RTShadowTrace32TemporalHQ_OneOver2RPPFarOnly"),
            ("ffd9788ba9fec033", "CS_RTShadowTrace32TemporalHQ_OneOver2RPP_Tiled"),
            ("a41f0b553a07e79d", "CS_RTShadowTrace32TemporalHQ_OneOver2RPP_TiledFarOnly"),
            ("9ad3577822ed8af2", "CS_RTShadowTrace32TemporalHQ_OneOver4RPP"),
            ("9701445db7a7e2f9", "CS_RTShadowTrace32TemporalHQ_OneOver4RPPFarOnly"),
            ("693d1d787d4a22eb", "CS_RTShadowTrace32TemporalHQ_OneOver4RPP_Tiled"),
            ("22f3f0f74693bff9", "CS_RTShadowTrace32TemporalHQ_OneOver4RPP_TiledFarOnly"),
            ("d50c03da6d935d87", "CS_RTShadowTrace32TemporalHQ_OneOver8RPP"),
            ("f656e96a62bb116b", "CS_RTShadowTrace32TemporalHQ_OneOver8RPPFarOnly"),
            ("7ec122fc9eedf367", "CS_RTShadowTrace32TemporalHQ_OneOver8RPP_Tiled"),
            ("221925bf9ed4e06e", "CS_RTShadowTrace32TemporalHQ_OneOver8RPP_TiledFarOnly"),
            ("a0544eac81df1fc8", "CS_RTDistantShadowTrace32"),
            ("d4c32d1ea3b676be", "CS_RTDistantShadowTraceTemporalUpsample4X32"),
            ("ff6a098566877642", "CS_RTDistantShadowTraceLeakPlug32"),
            ("ba263b6ab4b6d619", "CS_RTDistantShadowTraceLeakPlugTemporalUpsample4X32"),
        ];
        let said = |title: &str| {
            let name = title
                .replace("CS_ShadowRenderTiledMisc", "misc filter")
                .replace("CS_RTShadowTrace32TemporalHQ", "traced sun history")
                .replace("CS_RTShadowTrace32HQ", "traced sun")
                .replace("CS_RTDistantShadowTrace", "far sun whole")
                .replace("LeakPlug", " leak plug")
                .replace("TemporalUpsample4X", " with history")
                .trim_end_matches("32")
                .to_owned();
            [("_OneOver", " 1/"), ("RPP", ""), ("_Tiled", " tiled"), ("FarOnly", " far"), ("Hair", " hair"), ("Alpha", " alpha"), ("CB", " CB"), ("PPPC", " PPPC")]
                .iter()
                .fold(name, |name, (from, to)| name.replace(from, to))
        };
        assert_eq!(PROGRAMS.len(), 19 + titles.len());
        for ((hash, title), (listed, name)) in titles.iter().zip(&PROGRAMS[19..]) {
            assert_eq!(hash, listed, "{title}");
            match *title {
                "CS_ShadowUnifiedClearRaster" => assert_eq!(*name, "raster shadow clear"),
                "CS_ShadowUnifiedClearRT" => assert_eq!(*name, "traced shadow clear"),
                "CS_ShadowTileSimpleClear" => assert_eq!(*name, "shadow tile clear"),
                "CS_ShadowTileBalanceRTCost" => assert_eq!(*name, "shadow tile balance"),
                "CS_MaterialTiles" => assert_eq!(*name, "material tiles 2"),
                _ => assert_eq!(*name, said(title)),
            }
        }
    }

    #[test]
    fn nothing_waits_unless_asked() {
        assert!(!waits(None) && !waits(Some(0)));
    }

    #[test]
    fn the_line_says_sizes_and_what_was_left_out() {
        let groups = packed([172, 98, 1]);
        assert_eq!(size(groups), "172x98x1");
        let met = [("a", 3, 0, groups), ("b", 2, 1, 0), ("c", 0, 4, 0)];
        assert_eq!(told(&met), "a 172x98x1, b indirect (LEFT OUT 1 times), c LEFT OUT 4 times");
    }

    #[test]
    fn only_a_count_of_another_size_is_news() {
        let out = |n| news(&[("a", 3, n, 1)]);
        assert_eq!(out(290), out(310));
        assert!(out(1) != out(0) && out(3) != out(290));
    }

    #[test]
    fn the_arm_says_why_it_did_nothing() {
        assert!(flip_idle(crate::flip::LIGHT_WAITS).is_some_and(|why| !why.contains(';')));
        assert_eq!(flip_idle(!crate::flip::LIGHT_WAITS), None);
    }
}
