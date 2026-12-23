use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub(crate) const TABLE: usize = 1;
pub(crate) const HIT_DWORD: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    Temporal,
    Spatial,
}

impl Pass {
    pub(crate) fn of(hash: &str) -> Option<Self> {
        match hash {
            "71883e40620a567a" => Some(Self::Temporal),
            "63381c3250b287fa" | "ff6fdf23ce0b9048" => Some(Self::Spatial),
            _ => None,
        }
    }

    pub(crate) fn camera(self) -> u32 {
        match self {
            Self::Temporal => 152,
            Self::Spatial => 88,
        }
    }

    pub(crate) fn hit_format(self, desc: D3D12_RESOURCE_DESC, view: Option<[u32; 10]>) -> Option<DXGI_FORMAT> {
        let (typed, typeless) = match self {
            Self::Temporal => (DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS),
            Self::Spatial => (DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16_TYPELESS),
        };
        shader_view(desc, view, typed, Some(typeless)).then_some(typed)
    }

    pub(crate) fn matches(self, size: [u32; 2], render: [u32; 2]) -> bool {
        size == match self {
            Self::Temporal => render,
            Self::Spatial => render.map(|n| n.div_ceil(2)),
        }
    }
}

pub(crate) fn shader_view(
    desc: D3D12_RESOURCE_DESC,
    view: Option<[u32; 10]>,
    typed: DXGI_FORMAT,
    typeless: Option<DXGI_FORMAT>,
) -> bool {
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.MipLevels != 1
        || desc.Width == 0
        || desc.Width > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION as u64
        || desc.Height == 0
        || desc.Height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION
        || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return false;
    }
    match view {
        Some(d) => {
            (desc.Format == typed || Some(desc.Format) == typeless)
            && d[0] == typed.0 as u32
            && d[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32
            && d[2] & 7 == 0
            && d[4] == 0 && d[6] == 0
        }
        None => desc.Format == typed,
    }
}
