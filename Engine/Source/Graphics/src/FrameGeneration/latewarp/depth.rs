use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{READ, WRITE};
use crate::host::transition;

const SOURCE: &str = r#"
#define RS "DescriptorTable(SRV(t0), UAV(u0))"
Texture2D<float> packed_depth : register(t0);
RWTexture2D<float> device_depth : register(u0);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 size;
    device_depth.GetDimensions(size.x, size.y);
    if (all(id.xy < size)) {
        device_depth[id.xy] = packed_depth.Load(int3(id.xy, 0));
    }
}
"#;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Format {
    Plain(DXGI_FORMAT),
    Packed {
        texture: DXGI_FORMAT,
        view: DXGI_FORMAT,
    },
}

impl Format {
    pub(super) fn of(format: DXGI_FORMAT) -> Option<Self> {
        Some(match format {
            DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => {
                Self::Plain(DXGI_FORMAT_R32_FLOAT)
            }
            DXGI_FORMAT_R16_UNORM | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM => {
                Self::Plain(DXGI_FORMAT_R16_UNORM)
            }
            DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => Self::Packed {
                texture: DXGI_FORMAT_R24G8_TYPELESS,
                view: DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            },
            DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => Self::Packed {
                texture: DXGI_FORMAT_R32G8X24_TYPELESS,
                view: DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            },
            _ => return None,
        })
    }

    fn output(self) -> DXGI_FORMAT {
        match self {
            Self::Plain(format) => format,
            Self::Packed { .. } => DXGI_FORMAT_R32_FLOAT,
        }
    }
}

struct Decoder {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Decoder {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let code = crate::host::compile(
            SOURCE,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )?;
        unsafe {
            let root = device.CreateRootSignature(0, &code)?;
            let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })?;
            Ok(Self { root, pso })
        }
    }
}

static DECODER: OnceLock<windows::core::Result<Decoder>> = OnceLock::new();
const SLOTS: usize = 6;
static COPIES: Mutex<Vec<Arc<Surface>>> = Mutex::new(Vec::new());

struct Packed {
    scratch: ID3D12Resource,
    views: ID3D12DescriptorHeap,
}

pub(super) struct Surface {
    key: (u64, u32, Format),
    pub(super) output: ID3D12Resource,
    packed: Option<Packed>,
}

impl Surface {
    fn new(
        device: &ID3D12Device,
        mut desc: D3D12_RESOURCE_DESC,
        format: Format,
        create: impl Fn(&D3D12_RESOURCE_DESC) -> Option<ID3D12Resource>,
    ) -> Result<Self, &'static str> {
        let key = (desc.Width, desc.Height, format);
        desc.Alignment = 0;
        desc.Format = format.output();
        desc.Flags = match format {
            Format::Plain(_) => D3D12_RESOURCE_FLAG_NONE,
            Format::Packed { .. } => D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let output = create(&desc).ok_or("could not allocate the depth snapshot")?;
        let packed = if let Format::Packed { texture, view } = format {
            desc.Format = texture;
            desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            let scratch = create(&desc).ok_or("could not allocate the packed depth copy")?;
            let ty = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            unsafe {
                let views: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: ty,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        ..Default::default()
                    })
                    .map_err(|_| "could not allocate packed depth views")?;
                let cpu = views.GetCPUDescriptorHandleForHeapStart();
                device.CreateShaderResourceView(
                    &scratch,
                    Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: view,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MipLevels: 1,
                                PlaneSlice: 0,
                                ..Default::default()
                            },
                        },
                    }),
                    cpu,
                );
                device.CreateUnorderedAccessView(
                    &output,
                    None::<&ID3D12Resource>,
                    None,
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: cpu.ptr + device.GetDescriptorHandleIncrementSize(ty) as usize,
                    },
                );
                Some(Packed { scratch, views })
            }
        } else {
            None
        };
        Ok(Self {
            key,
            output,
            packed,
        })
    }

    pub(super) fn reserve(
        device: &ID3D12Device,
        desc: D3D12_RESOURCE_DESC,
        format: Format,
    ) -> Result<Arc<Self>, &'static str> {
        if matches!(format, Format::Packed { .. }) {
            DECODER
                .get_or_init(|| Decoder::new(device))
                .as_ref()
                .map_err(|_| "could not create the packed depth decoder")?;
        }
        let key = (desc.Width, desc.Height, format);
        let mut pool = COPIES.lock().unwrap_or_else(|e| e.into_inner());
        pool.retain(|r| Arc::strong_count(r) > 1 || r.key == key);
        if let Some(free) = pool
            .iter()
            .find(|r| Arc::strong_count(r) == 1 && r.key == key)
        {
            return Ok(free.clone());
        }
        if pool.len() >= SLOTS {
            return Err("depth snapshot pool is busy");
        }
        let copy = Arc::new(Self::new(device, desc, format, |desc| {
            crate::dlssfg::texture(desc, READ)
        })?);
        pool.push(copy.clone());
        Ok(copy)
    }

    pub(super) fn uses_compute(&self) -> bool {
        self.packed.is_some()
    }

    pub(super) fn each_resource(&self, mut f: impl FnMut(&ID3D12Resource)) {
        f(&self.output);
        if let Some(packed) = &self.packed {
            f(&packed.scratch);
        }
    }

    pub(super) fn record(&self, list: &ID3D12GraphicsCommandList, source: &ID3D12Resource) {
        let decoder = DECODER.get().and_then(|d| d.as_ref().ok());
        self.copy(list, source, decoder);
    }

    fn copy(
        &self,
        list: &ID3D12GraphicsCommandList,
        source: &ID3D12Resource,
        decoder: Option<&Decoder>,
    ) {
        let to = self.packed.as_ref().map_or(&self.output, |p| &p.scratch);
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
        unsafe {
            list.ResourceBarrier(&[transition(to, READ, copy_dest)]);
            list.CopyResource(to, source);
            list.ResourceBarrier(&[transition(to, copy_dest, READ)]);
            if let Some(packed) = &self.packed {
                let decoder = decoder.expect("a packed surface has a decoder");
                list.ResourceBarrier(&[transition(&self.output, READ, WRITE)]);
                list.SetDescriptorHeaps(&[Some(packed.views.clone())]);
                list.SetComputeRootSignature(&decoder.root);
                list.SetPipelineState(&decoder.pso);
                list.SetComputeRootDescriptorTable(
                    0,
                    packed.views.GetGPUDescriptorHandleForHeapStart(),
                );
                list.Dispatch((self.key.0 as u32).div_ceil(8), self.key.1.div_ceil(8), 1);
                list.ResourceBarrier(&[transition(&self.output, WRITE, READ)]);
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
    use windows::core::Interface;

    const CLEAR: f32 = 0.375;

    pub(in crate::latewarp) struct Inputs {
        _depth: ID3D12Resource,
        _dsv: ID3D12DescriptorHeap,
        _decode: Decoder,
    }

    pub(in crate::latewarp) fn record_packed(
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        [width, height]: [u32; 2],
        format: DXGI_FORMAT,
    ) -> (Surface, Inputs) {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
                | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
            ..Default::default()
        };
        let resource = |desc: &D3D12_RESOURCE_DESC, state| {
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        desc,
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out
        };
        let depth = resource(&desc, D3D12_RESOURCE_STATE_DEPTH_WRITE).unwrap();
        let decode = Decoder::new(device).expect("packed depth decoder");
        let surface = Surface::new(device, desc, Format::of(format).unwrap(), |d| {
            resource(d, READ)
        })
        .expect("depth snapshot");
        let dsv: ID3D12DescriptorHeap = unsafe {
            let dsv: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let view = dsv.GetCPUDescriptorHandleForHeapStart();
            device.CreateDepthStencilView(&depth, None, view);
            list.ClearDepthStencilView(
                view,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                CLEAR,
                231,
                None,
            );
            list.ResourceBarrier(&[transition(
                &depth,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            dsv
        };
        surface.copy(list, &depth, Some(&decode));
        (
            surface,
            Inputs {
                _depth: depth,
                _dsv: dsv,
                _decode: decode,
            },
        )
    }

    #[test]
    fn packed_depth_normalizes_on_the_software_adapter() {
        unsafe {
            let Ok(adapter): windows::core::Result<IDXGIAdapter> =
                CreateDXGIFactory1::<IDXGIFactory4>().and_then(|f| f.EnumWarpAdapter())
            else {
                eprintln!("software adapter unavailable");
                return;
            };
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let copies = [
                DXGI_FORMAT_D24_UNORM_S8_UINT,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            ]
            .map(|format| {
                let (surface, inputs) = record_packed(&device, &list, [13, 11], format);
                list.ResourceBarrier(&[transition(
                    &surface.output,
                    READ,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let read = crate::capture::read_back(&device, &list, &surface.output).unwrap();
                (surface, inputs, read)
            });
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while fence.GetCompletedValue() == 0 && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if fence.GetCompletedValue() == 0 {
                std::mem::forget((copies, list, alloc, queue, device));
                panic!("software adapter did not complete the depth copies");
            }
            device.GetDeviceRemovedReason().unwrap();
            for (_, _, (buffer, footprint)) in copies {
                let mut data = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut data)).unwrap();
                let pitch = footprint.Footprint.RowPitch as usize;
                for (x, y) in [(0, 0), (12, 10)] {
                    let actual = data
                        .cast::<u8>()
                        .add(footprint.Offset as usize + y * pitch + 4 * x)
                        .cast::<f32>()
                        .read_unaligned();
                    assert!((actual - CLEAR).abs() < 1e-6, "depth sample {actual}");
                }
                buffer.Unmap(0, None);
            }
        }
    }

    #[test]
    fn snapshot_formats_expose_only_the_depth_plane() {
        for (input, plain) in [
            (DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_FLOAT),
            (DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_UNORM),
        ] {
            assert_eq!(Format::of(input), Some(Format::Plain(plain)));
        }
        for (input, texture, view) in [
            (
                DXGI_FORMAT_D24_UNORM_S8_UINT,
                DXGI_FORMAT_R24G8_TYPELESS,
                DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            ),
            (
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R32G8X24_TYPELESS,
                DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            ),
        ] {
            assert_eq!(Format::of(input), Some(Format::Packed { texture, view }));
            assert_eq!(Format::of(texture), Format::of(input));
            assert_eq!(Format::of(input).unwrap().output(), DXGI_FORMAT_R32_FLOAT);
        }
        assert_eq!(Format::of(DXGI_FORMAT_R8G8B8A8_UNORM), None);
    }
}
