use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub(super) const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

const CAP: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Key {
    pub(super) kind: u32,
    pub(super) format: DXGI_FORMAT,
    pub(super) size: [u32; 2],
}

pub(super) struct Entry {
    pub(super) key: Key,
    pub(super) texture: ID3D12Resource,
    pub(super) heap: ID3D12DescriptorHeap,
}

unsafe impl Send for Entry {}
unsafe impl Sync for Entry {}

pub(super) struct Pool {
    views: u32,
    entries: Mutex<Vec<Arc<Entry>>>,
}

fn find_free<T>(entries: &[Arc<T>], matches: impl Fn(&T) -> bool) -> Option<Arc<T>> {
    entries.iter().find(|e| Arc::strong_count(e) == 1 && matches(e)).cloned()
}

impl Pool {
    pub(super) const fn new(views: u32) -> Pool {
        Pool { views, entries: Mutex::new(Vec::new()) }
    }

    pub(super) fn acquire(&self, device: &ID3D12Device, key: Key) -> Option<Arc<Entry>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = find_free(&entries, |e| e.key == key) {
            return Some(found);
        }
        entries.retain(|e| e.key == key || Arc::strong_count(e) > 1);
        let mut texture: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let heap_views: ID3D12DescriptorHeap = unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(key.size[0]),
                        Height: key.size[1],
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: key.format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    },
                    REST,
                    None,
                    &mut texture,
                )
                .ok()?;
            device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: self.views,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .ok()?
        };
        let texture = texture?;
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &texture);
        let entry = Arc::new(Entry { key, texture, heap: heap_views });
        if entries.len() < CAP {
            entries.push(entry.clone());
        }
        Some(entry)
    }

    pub(super) fn release(&self) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

pub(super) fn compile(
    device: &ID3D12Device,
    source: &str,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    let code = crate::host::compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("HLSL compile: {e}"))?;
    unsafe {
        let root: ID3D12RootSignature =
            device.CreateRootSignature(0, &code).map_err(|e| format!("CreateRootSignature: {e}"))?;
        let pso: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
            .map_err(|e| format!("CreateComputePipelineState: {e}"))?;
        Ok((root, pso))
    }
}

pub(super) fn srv(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
    }
}

pub(super) fn uav(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    }
}

#[cfg(test)]
mod tests {
    use super::find_free;
    use std::sync::Arc;

    #[test]
    fn an_entry_is_rewritten_only_after_its_lists_let_it_go() {
        let entries = vec![Arc::new(1u32), Arc::new(2u32), Arc::new(1u32)];
        let first = find_free(&entries, |&k| k == 1).expect("a fresh entry of key 1");
        let second = find_free(&entries, |&k| k == 1).expect("the other entry of key 1");
        assert!(!Arc::ptr_eq(&first, &second));
        assert!(find_free(&entries, |&k| k == 1).is_none(), "both held by lists");
        assert_eq!(*find_free(&entries, |&k| k == 2).unwrap(), 2, "another key is apart");
        drop(first);
        assert!(find_free(&entries, |&k| k == 1).is_some());
    }
}
