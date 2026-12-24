use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    mag: u32,
    min: u32,
    mip: u32,
    mode: u32,
    address: [u32; 3],
    anisotropy: u32,
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    secondary_bias: f32,
    border: [f32; 4],
}

#[derive(Debug, Clone, Copy, Default)]
struct Fixes {
    secondary_bias: bool,
    sanitize: bool,
    aniso_point_mip: bool,
    aniso_point_plain: bool,
    aniso_16: bool,
}

pub(crate) const MOST_ANISOTROPY: u32 = 16;

pub(crate) fn aniso_16() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_ANISO_16");
        if on {
            tracing::info!("samplers: anisotropic filters take up to {MOST_ANISOTROPY} samples (LEILA_ANISO_16)");
        }
        on
    })
}

fn secondary_bias_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SAMPLER_SECONDARY_BIAS");
        if on {
            tracing::info!("samplers: the console sampler's secondary LOD bias is added (LEILA_SAMPLER_SECONDARY_BIAS)");
        }
        on
    })
}

fn sanitize_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_SAMPLER_SANITIZE"))
}

fn aniso_point_mip_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_ANISO_POINT_MIP"))
}

fn aniso_point_plain_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_ANISO_POINT_PLAIN");
        if on {
            tracing::info!("samplers: anisotropic point filters of maximum anisotropy 1 are plain (LEILA_ANISO_POINT_PLAIN)");
        }
        on
    })
}

impl Fields {
    fn point_in_name_only(&self) -> bool {
        const ANISO_POINT: u32 = 2;
        self.anisotropy <= 1 && [self.mag, self.min].contains(&ANISO_POINT)
    }

    fn takes_more_samples(&self, reduction: u32) -> bool {
        const ANISO_LINEAR: u32 = 3;
        reduction == 0 && self.min == ANISO_LINEAR && self.anisotropy > 1
    }

    fn host(&self, fixes: Fixes) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = (self.mag >= 2 || self.min >= 2) && !(fixes.aniso_point_plain && self.point_in_name_only());
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            if fixes.aniso_point_mip {
                0x54 | u32::from(self.mip == 2)
            } else {
                0x55
            }
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let bias = console_bias(self.bias, self.secondary_bias, fixes.secondary_bias);
        let mip_lod_bias = if fixes.sanitize {
            if bias.is_nan() {
                0.0
            } else {
                bias.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
            }
        } else {
            bias
        };
        let address = |i: usize| {
            if fixes.sanitize {
                address_mode(self.address[i])
            } else {
                D3D12_TEXTURE_ADDRESS_MODE(self.address[i] as i32)
            }
        };
        let comparison = if fixes.sanitize {
            if reduction == 1 {
                comparison_func(self.compare)
            } else {
                D3D12_COMPARISON_FUNC_NEVER
            }
        } else {
            D3D12_COMPARISON_FUNC(self.compare.max(1) as i32)
        };
        let (min_lod, max_lod) = if fixes.sanitize {
            let min_lod = finite_lod(self.min_lod, 0.0);
            let max_lod = if self.mip == 0 {
                min_lod
            } else {
                finite_lod(self.max_lod, min_lod).max(min_lod)
            };
            (min_lod, max_lod)
        } else if self.mip == 0 {
            (self.min_lod, self.min_lod)
        } else {
            (self.min_lod, self.max_lod)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: address(0),
            AddressV: address(1),
            AddressW: address(2),
            MipLODBias: mip_lod_bias,
            MaxAnisotropy: if fixes.aniso_16 && self.takes_more_samples(reduction) {
                MOST_ANISOTROPY
            } else if aniso {
                self.anisotropy.clamp(1, MOST_ANISOTROPY)
            } else {
                1
            },
            ComparisonFunc: comparison,
            BorderColor: self.border,
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }
}

fn level_bias(first: f32, second: f32) -> f32 {
    const SECOND: (f32, f32) = (-2.0, 31.0 / 16.0);
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let sum = number(first) + number(second).clamp(SECOND.0, SECOND.1);
    sum.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
}

fn console_bias(first: f32, second: f32, secondary: bool) -> f32 {
    if !secondary {
        return first;
    }
    let bias = level_bias(first, second);
    note_bias(first, second, bias);
    bias
}

fn note_bias(first: f32, second: f32, host: f32) {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    const NOTED: u32 = 8;
    static COUNT: AtomicU32 = AtomicU32::new(0);
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    if COUNT.load(Relaxed) >= NOTED {
        return;
    }
    let pair = u64::from(first.to_bits()) << 32 | u64::from(second.to_bits());
    if LAST.swap(pair, Relaxed) == pair || COUNT.fetch_add(1, Relaxed) >= NOTED {
        return;
    }
    tracing::info!(
        first,
        second,
        host,
        "samplers: the title's level bias {first} plus its secondary bias {second} gives {host} mip levels (first {NOTED} pairs said)"
    );
}

fn address_mode(mode: u32) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

fn comparison_func(func: u32) -> D3D12_COMPARISON_FUNC {
    match func {
        1..=8 => D3D12_COMPARISON_FUNC(func as i32),
        _ => D3D12_COMPARISON_FUNC_NEVER,
    }
}

fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(-D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX)
    }
}

fn query_aniso_point_mip(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS19,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    asked.is_ok() && options.AnisoFilterWithPointMipSupported.as_bool()
}

pub(crate) fn aniso_point_mip(device: &ID3D12Device) -> bool {
    if !aniso_point_mip_enabled() {
        return false;
    }
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| query_aniso_point_mip(device))
}

pub(crate) fn console(words: &[u32; 27], aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
    let fixes = Fixes {
        secondary_bias: secondary_bias_enabled(),
        sanitize: sanitize_enabled(),
        aniso_point_mip,
        aniso_point_plain: aniso_point_plain_enabled(),
        aniso_16: aniso_16(),
    };
    console_with(words, fixes)
}

pub(crate) fn plain(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    if aniso_16() { raised(desc) } else { desc }
}

fn raised(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    if matches!(desc.Filter.0, 0x54 | 0x55) && desc.MaxAnisotropy > 1 {
        D3D12_SAMPLER_DESC { MaxAnisotropy: MOST_ANISOTROPY, ..desc }
    } else {
        desc
    }
}

fn console_with(words: &[u32; 27], fixes: Fixes) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: f(11),
        secondary_bias: f(12),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host(fixes)
}

#[cfg(test)]
mod tests {
    use super::{Fixes, comparison_func, console_with, level_bias};

    fn described(first: f32, second: f32) -> [u32; 27] {
        let mut words = [0u32; 27];
        words[11] = first.to_bits();
        words[12] = second.to_bits();
        words
    }

    const TWO_THIRDS: f32 = -1.584_962_5;

    fn bias_fix(secondary_bias: bool) -> Fixes {
        Fixes { secondary_bias, ..Fixes::default() }
    }

    #[test]
    fn the_secondary_bias_reaches_the_host_sampler() {
        let bias_on = Fixes { secondary_bias: true, ..Fixes::default() };
        assert_eq!(console_with(&described(0.0, -2.0), bias_on).MipLODBias, -2.0);
        assert_eq!(console_with(&described(0.0, -1.585), bias_on).MipLODBias, -1.585);
        assert_eq!(console_with(&described(0.0, 0.0), bias_on).MipLODBias, 0.0);
        assert_eq!(console_with(&described(0.5, 0.0), bias_on).MipLODBias, 0.5);
        assert_eq!(console_with(&described(0.5, -1.5), bias_on).MipLODBias, -1.0);
        assert_eq!(console_with(&described(0.0, -2.0), Fixes::default()).MipLODBias, 0.0);
    }

    #[test]
    fn the_secondary_bias_is_added_to_the_first() {
        assert_eq!(level_bias(0.0, TWO_THIRDS), TWO_THIRDS);
        assert_eq!(level_bias(0.5, -1.0), -0.5);
        assert_eq!(level_bias(0.75, 0.0), 0.75);
    }

    #[test]
    fn the_secondary_bias_stops_at_its_fields_range() {
        assert_eq!(level_bias(0.0, -3.0), -2.0);
        assert_eq!(level_bias(1.0, -3.0), -1.0);
        assert_eq!(level_bias(0.0, 5.0), 1.9375);
    }

    #[test]
    fn the_sum_stays_within_d3d12s_range() {
        assert_eq!(level_bias(-15.5, -2.0), -16.0);
        assert_eq!(level_bias(15.5, 1.9375), super::D3D12_MIP_LOD_BIAS_MAX);
    }

    #[test]
    fn a_word_that_is_no_number_adds_nothing() {
        assert_eq!(level_bias(f32::NAN, -1.0), -1.0);
        assert_eq!(level_bias(0.5, f32::NAN), 0.5);
        assert_eq!(level_bias(f32::INFINITY, f32::NEG_INFINITY), 0.0);
    }

    #[test]
    fn switch_off_uses_only_the_first_bias_and_on_adds_both() {
        let desc = console_with(&described(0.0, TWO_THIRDS), bias_fix(false));
        assert_eq!(desc.MipLODBias.to_bits(), 0.0f32.to_bits());
        let desc = console_with(&described(f32::NAN, -1.0), bias_fix(false));
        assert_eq!(desc.MipLODBias.to_bits(), f32::NAN.to_bits());

        let desc = console_with(&described(0.0, TWO_THIRDS), bias_fix(true));
        assert_eq!(desc.MipLODBias, TWO_THIRDS);
        let desc = console_with(&described(0.5, -1.0), bias_fix(true));
        assert_eq!(desc.MipLODBias, -0.5);
        let desc = console_with(&described(f32::NAN, -1.0), bias_fix(true));
        assert_eq!(desc.MipLODBias, -1.0);
    }

    #[test]
    fn a_bias_stays_within_what_the_hardware_and_the_host_take() {
        assert_eq!(level_bias(0.0, -2.585), -2.0);
        assert_eq!(level_bias(0.0, 3.0), 1.9375);
        assert_eq!(level_bias(-15.0, -2.0), -16.0);
        assert_eq!(level_bias(15.0, 1.0), 15.99);
        assert_eq!(level_bias(f32::NAN, -2.0), -2.0);
        assert_eq!(level_bias(0.5, f32::INFINITY), 0.5);
    }

    #[test]
    fn sanitizing_keeps_every_field_in_host_bounds() {
        let sanitize = Fixes { sanitize: true, ..Fixes::default() };
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[0, 6, 3]);
        w[11] = 24.0f32.to_bits();
        w[16] = 99;
        let d = console_with(&w, sanitize);
        assert_eq!(d.MipLODBias, super::D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [super::D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]
        );
        assert_eq!(d.ComparisonFunc, super::D3D12_COMPARISON_FUNC_NEVER);

        w[11] = (-24.0f32).to_bits();
        w[5] = 1;
        w[16] = 4;
        let d = console_with(&w, sanitize);
        assert_eq!(d.MipLODBias, super::D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(d.ComparisonFunc, super::D3D12_COMPARISON_FUNC_NEVER);

        w[11] = f32::NAN.to_bits();
        w[5] = 0;
        w[6..9].copy_from_slice(&[1, 4, 5]);
        w[16] = 4;
        let d = console_with(&w, sanitize);
        assert_eq!(d.MipLODBias, 0.0);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [
                super::D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                super::D3D12_TEXTURE_ADDRESS_MODE_BORDER,
                super::D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
            ]
        );
        assert_eq!(d.ComparisonFunc, super::D3D12_COMPARISON_FUNC_LESS_EQUAL);
    }

    #[test]
    fn mip_none_clamps_to_min_lod_and_inverted_lod_range_clamps() {
        let sanitize = Fixes { sanitize: true, ..Fixes::default() };
        let mut w = [0u32; 27];
        w[3] = 0;
        w[9] = 3.0f32.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console_with(&w, sanitize);
        assert_eq!((d.MinLOD, d.MaxLOD), (3.0, 3.0));

        w[9] = f32::NAN.to_bits();
        let d = console_with(&w, sanitize);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, 0.0));

        w[3] = 2;
        w[9] = 4.0f32.to_bits();
        w[10] = 1.0f32.to_bits();
        let d = console_with(&w, sanitize);
        assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 4.0));

        w[9] = 2.5f32.to_bits();
        w[10] = f32::NAN.to_bits();
        let d = console_with(&w, sanitize);
        assert_eq!((d.MinLOD, d.MaxLOD), (2.5, 2.5));
    }

    #[test]
    fn comparison_func_rejects_out_of_range_values() {
        assert_eq!(comparison_func(0), super::D3D12_COMPARISON_FUNC_NEVER);
        for valid in 1..=8 {
            assert_eq!(comparison_func(valid), super::D3D12_COMPARISON_FUNC(valid as i32));
        }
        assert_eq!(comparison_func(9), super::D3D12_COMPARISON_FUNC_NEVER);
        assert_eq!(comparison_func(u32::MAX), super::D3D12_COMPARISON_FUNC_NEVER);

        let sanitize = Fixes { sanitize: true, ..Fixes::default() };
        let mut w = [0u32; 27];
        for valid_compare in 2..=7 {
            w[16] = valid_compare;
            let d = console_with(&w, sanitize);
            assert_eq!(d.ComparisonFunc, super::D3D12_COMPARISON_FUNC(valid_compare as i32));
            assert_eq!((d.Filter.0 >> 7) & 3, 1, "compare={valid_compare} must select comparison reduction");
        }
        for invalid in [0u32, 1, 8, 9, 10, u32::MAX] {
            w[16] = invalid;
            let d = console_with(&w, sanitize);
            assert_eq!(d.ComparisonFunc, super::D3D12_COMPARISON_FUNC_NEVER);
            assert_eq!((d.Filter.0 >> 7) & 3, 0, "compare={invalid} must not set comparison reduction");
        }
    }

    #[test]
    fn anisotropic_point_filters_of_one_sample_are_plain() {
        let plain = Fixes { aniso_point_plain: true, ..Fixes::default() };
        for (mag, min, mip, most, filter) in [
            (2, 2, 1, 1, 0x00),
            (2, 2, 2, 1, 0x01),
            (2, 2, 1, 0, 0x00),
            (2, 3, 1, 1, 0x10),
            (3, 2, 1, 1, 0x04),
            (2, 2, 1, 2, 0x55),
            (3, 3, 1, 1, 0x55),
        ] {
            let mut w = [0u32; 27];
            (w[1], w[2], w[3], w[13]) = (mag, min, mip, most);
            assert_eq!(console_with(&w, plain).Filter.0, filter, "{mag} {min} {mip} {most}");
            assert_eq!(console_with(&w, Fixes::default()).Filter.0, 0x55);
            w[16] = 4;
            assert_eq!(console_with(&w, plain).Filter.0, 0x80 | filter);
            w[5] = 1;
            assert_eq!(console_with(&w, plain).Filter.0, 0x100 | filter);
        }
    }

    #[test]
    fn sixteen_samples_only_for_plain_anisotropic_filters() {
        let sixteen = Fixes { aniso_16: true, ..Fixes::default() };
        for (mag, min, most, compare, mode, count) in [
            (3, 3, 2, 0, 0, 16),
            (3, 3, 4, 0, 0, 16),
            (3, 3, 8, 1, 0, 16),
            (1, 3, 8, 8, 0, 16),
            (3, 3, 16, 0, 0, 16),
            (3, 3, 1, 0, 0, 1),
            (2, 2, 4, 0, 0, 4),
            (3, 3, 4, 4, 0, 4),
            (3, 3, 4, 0, 1, 4),
            (3, 3, 4, 0, 2, 4),
            (1, 1, 8, 0, 0, 1),
            (0, 0, 8, 0, 0, 1),
        ] {
            let mut w = [0u32; 27];
            (w[1], w[2], w[3], w[5], w[13], w[16]) = (mag, min, 2, mode, most, compare);
            let (title, raised) = (console_with(&w, Fixes::default()), console_with(&w, sixteen));
            assert_eq!(raised.MaxAnisotropy, count, "{mag} {min} {most} {compare} {mode}");
            assert_eq!(raised.Filter, title.Filter);
            assert_eq!(raised.ComparisonFunc, title.ComparisonFunc);
            assert_eq!((raised.MipLODBias, raised.MinLOD, raised.MaxLOD), (title.MipLODBias, title.MinLOD, title.MaxLOD));
        }
    }

    #[test]
    fn plain_descriptions_are_raised_the_same_way() {
        use super::{D3D12_FILTER, D3D12_SAMPLER_DESC, raised};
        for (filter, most, count) in
            [(0x55, 4, 16), (0x54, 8, 16), (0x55, 1, 1), (0xd5, 4, 4), (0x155, 4, 4), (0x1d5, 4, 4), (0x15, 4, 4)]
        {
            let own = D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(filter), MaxAnisotropy: most, ..Default::default() };
            assert_eq!(raised(own), D3D12_SAMPLER_DESC { MaxAnisotropy: count, ..own }, "{filter:#x} {most}");
        }
    }

    #[test]
    fn anisotropic_samplers_keep_point_mips_where_the_host_can() {
        let mut w = [0u32; 27];
        w[1] = 3;
        w[2] = 3;
        w[13] = 8;
        for (mip, supported, filter) in [
            (1, true, 0x54),
            (1, false, 0x55),
            (2, true, 0x55),
            (2, false, 0x55),
            (0, true, 0x54),
            (0, false, 0x55),
        ] {
            w[3] = mip;
            let d = console_with(&w, Fixes { aniso_point_mip: supported, ..Fixes::default() });
            assert_eq!(d.Filter.0, filter, "mip filter {mip}, point-mip support {supported}");
            assert_eq!(d.MaxAnisotropy, 8);
        }
        w[3] = 1;
        w[16] = 4;
        assert_eq!(console_with(&w, Fixes { aniso_point_mip: true, ..Fixes::default() }).Filter.0, 0xd4);
        assert_eq!(console_with(&w, Fixes::default()).Filter.0, 0xd5);
        w[16] = 0;
        w[5] = 2;
        assert_eq!(console_with(&w, Fixes { aniso_point_mip: true, ..Fixes::default() }).Filter.0, 0x1d4);
        assert_eq!(console_with(&w, Fixes::default()).Filter.0, 0x1d5);
        w[5] = 1;
        assert_eq!(console_with(&w, Fixes { aniso_point_mip: true, ..Fixes::default() }).Filter.0, 0x154);
        assert_eq!(console_with(&w, Fixes::default()).Filter.0, 0x155);
    }
}
