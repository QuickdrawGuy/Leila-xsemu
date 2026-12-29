use std::ffi::c_void;

use leila_gpu::device;
use leila_gpu::object::{HRESULT, Iid, Object};

use crate::{HleExport, HleModule};

extern "system" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    leila_gpu::resource::use_allocator(super::xmem::XMemAlloc, super::xmem::XMemFree);
    leila_gpu::on_failure(host_gpu_failed);
    device::create(adapter, parameters, iid, out)
}

fn host_gpu_failed(what: &str) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    super::gameinput::shutdown();
    super::xgamesave::settle();
    leila_loader::log_crash(&format!("leila: host GPU failure: {what}"));
    const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
    unsafe { TerminateProcess(GetCurrentProcess(), DXGI_ERROR_DEVICE_REMOVED) };
    unreachable!("the process has ended")
}

pub fn use_shader_cache(dir: std::path::PathBuf, pipelines: std::path::PathBuf) {
    leila_gpu::pipeline::use_pipeline_cache(pipelines);
    leila_gpu::shader_cache::use_shader_cache(dir);
}

pub use leila_gpu::pipeline::{
    configure_graphics_pipeline_residency, preload_list, render_phases_hooked, save_pipeline_cache, stacks_at_stall,
    wait_until_all_made,
};
pub use leila_gpu::shader_replace;

pub fn set_default_present_cap(width: u32, height: u32) {
    leila_gpu::set_default_present_cap(width, height);
}

pub fn feed_watchdog_at(at: usize) {
    leila_gpu::pipeline::feed_watchdog_at(at);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            HleExport {
                name: "D3D12ConfigureVirtualMemoryX",
                address: device::configure_virtual_memory as *const () as usize,
            },
            HleExport {
                name: "D3D12XboxCreateDevice",
                address: create_device as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeRootSignature",
                address: leila_gpu::root::serialize as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeVersionedRootSignature",
                address: leila_gpu::root::serialize_versioned as *const () as usize,
            },
            HleExport {
                name: "D3D12CreateRootSignatureDeserializer",
                address: leila_gpu::root::create_deserializer as *const () as usize,
            },
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const device::IID) as usize,
            },
        ],
    }
}

pub use leila_gpu::hud_layout::{
    enable_live, selected_edges, selected_virtual_size, set_active_virtual_size, virtual_hud,
};
