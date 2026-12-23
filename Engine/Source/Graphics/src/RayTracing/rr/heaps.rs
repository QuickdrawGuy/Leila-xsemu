use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, ID3D12DescriptorHeap, ID3D12Device,
};

const CAP: usize = 8;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_RR_HEAP_POOL");
        if on {
            tracing::info!("Ray Reconstruction: LEILA_RR_HEAP_POOL=1, descriptor heaps reused");
        }
        on
    })
}

pub(super) struct Entry {
    pub(super) heap: ID3D12DescriptorHeap,
}

unsafe impl Send for Entry {}
unsafe impl Sync for Entry {}

fn find_free<T>(entries: &[Arc<T>]) -> Option<Arc<T>> {
    entries.iter().find(|e| Arc::strong_count(e) == 1).cloned()
}

pub(super) struct Pool {
    descriptors: u32,
    entries: Mutex<Vec<Arc<Entry>>>,
}

impl Pool {
    pub(super) const fn new(descriptors: u32) -> Pool {
        Pool {
            descriptors,
            entries: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn acquire(&self, device: &ID3D12Device) -> windows::core::Result<Arc<Entry>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = find_free(&entries) {
            return Ok(found);
        }
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: self.descriptors,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })?
        };
        let entry = Arc::new(Entry { heap });
        if entries.len() < CAP {
            entries.push(entry.clone());
        }
        Ok(entry)
    }

    pub(super) fn release(&self) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::find_free;
    use std::sync::Arc;

    #[test]
    fn a_heap_is_free_only_after_its_lists_let_it_go() {
        let entries = vec![Arc::new(1u32), Arc::new(2u32)];
        let held_first = find_free(&entries).expect("a fresh pool's first entry");
        assert_eq!(*held_first, 1);
        let held_second = find_free(&entries).expect("the second entry");
        assert_eq!(*held_second, 2);
        assert!(find_free(&entries).is_none(), "both are held by lists");
        drop(held_first);
        assert_eq!(*find_free(&entries).expect("the first is free again"), 1);
        drop(held_second);
        assert!(find_free(&entries).is_some());
    }
}
