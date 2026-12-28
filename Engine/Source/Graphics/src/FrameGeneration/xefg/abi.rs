#![allow(dead_code)]

use std::ffi::{c_char, c_void};
use std::mem::{offset_of, size_of};

use windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_DESC1;
use windows::core::GUID;

pub(crate) type Handle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub reserved: u16,
}

#[repr(C)]
pub(crate) struct InitParams {
    pub application_swap_chain: *mut c_void,
    pub flags: u32,
    pub most_generated: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
    pub temp_buffer_heap: *mut c_void,
    pub buffer_heap_offset: u64,
    pub temp_texture_heap: *mut c_void,
    pub texture_heap_offset: u64,
    pub pipeline_library: *mut c_void,
    pub interface_mode: i32,
}

#[repr(C)]
pub(crate) struct ResourceData {
    pub kind: i32,
    pub validity: i32,
    pub base: [u32; 2],
    pub size: [u32; 2],
    pub resource: *mut c_void,
    pub state: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameConstants {
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub reset: u32,
    pub frame_ms: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Properties {
    pub descriptors: u32,
    pub temp_buffer: u64,
    pub temp_texture: u64,
    pub constants: u64,
    pub most_generated: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PresentStatus {
    pub shown: u32,
    pub result: i32,
    pub enabled: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SleepMode {
    pub interval_us: u32,
    pub flags: u32,
}

const _: () = {
    assert!(size_of::<Version>() == 8);
    assert!(size_of::<InitParams>() == 72);
    assert!(offset_of!(InitParams, flags) == 8);
    assert!(offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(offset_of!(InitParams, pipeline_library) == 56);
    assert!(offset_of!(InitParams, interface_mode) == 64);
    assert!(size_of::<ResourceData>() == 40);
    assert!(offset_of!(ResourceData, resource) == 24);
    assert!(offset_of!(ResourceData, state) == 32);
    assert!(size_of::<FrameConstants>() == 152);
    assert!(offset_of!(FrameConstants, jitter) == 128);
    assert!(offset_of!(FrameConstants, reset) == 144);
    assert!(size_of::<Properties>() == 40);
    assert!(offset_of!(Properties, most_generated) == 32);
    assert!(size_of::<PresentStatus>() == 12);
    assert!(size_of::<SleepMode>() == 8);
};

pub(crate) const INVERTED_DEPTH: u32 = 1 << 0;
pub(crate) const JITTERED_VECTORS: u32 = 1 << 4;

pub(crate) const DEPTH: i32 = 1;
pub(crate) const MOTION_VECTORS: i32 = 2;
pub(crate) const BACK_BUFFER: i32 = 4;

pub(crate) const UNTIL_NEXT_PRESENT: i32 = 0;
pub(crate) const INTERFACE_NONE: i32 = 1;
pub(crate) const NON_PIXEL_SHADER_RESOURCE: i32 = 0x40;

pub(crate) const LOG_WARNING: i32 = 2;
pub(crate) const LOG_ERROR: i32 = 3;

pub(crate) const LOW_LATENCY: u32 = 1 << 0;

pub(crate) type FramesLog = unsafe extern "C" fn(*const c_char, i32, *mut c_void);
pub(crate) type LatencyLog = unsafe extern "C" fn(*const c_char, i32);

pub(crate) type GetVersion = unsafe extern "C" fn(*mut Version) -> i32;
pub(crate) type CreateContext = unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32;
pub(crate) type SetFramesLog = unsafe extern "C" fn(Handle, i32, Option<FramesLog>, *mut c_void) -> i32;
pub(crate) type SetLatency = unsafe extern "C" fn(Handle, Handle) -> i32;
pub(crate) type InitFromDesc = unsafe extern "C" fn(
    Handle,
    *mut c_void,
    *const DXGI_SWAP_CHAIN_DESC1,
    *const c_void,
    *mut c_void,
    *mut c_void,
    *const InitParams,
) -> i32;
pub(crate) type GetSwapChain = unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32;
pub(crate) type GetProperties = unsafe extern "C" fn(Handle, *mut Properties) -> i32;
pub(crate) type SetNumber = unsafe extern "C" fn(Handle, u32) -> i32;
pub(crate) type TagResource = unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32;
pub(crate) type TagConstants = unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32;
pub(crate) type GetPresentStatus = unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32;
pub(crate) type OnHandle = unsafe extern "C" fn(Handle) -> i32;

pub(crate) type SetLatencyLog = unsafe extern "C" fn(Handle, i32, Option<LatencyLog>) -> i32;
pub(crate) type SetSleepMode = unsafe extern "C" fn(Handle, *const SleepMode) -> i32;
pub(crate) type AddMarker = unsafe extern "C" fn(Handle, u32, u32) -> i32;

pub(crate) const OLD_DRIVER: i32 = -2;

pub(crate) fn result_name(code: i32) -> &'static str {
    match code {
        0 => "success",
        2 => "warning: old driver",
        3 => "warning: too few frames",
        4 => "warning: frame numbers out of order",
        5 => "warning: no status of the last present",
        6 => "warning: another input size",
        -1 => "unsupported device",
        -2 => "unsupported driver",
        -3 => "uninitialized",
        -4 => "invalid argument",
        -5 => "device out of memory",
        -6 => "device error",
        -7 => "not implemented",
        -8 => "invalid context",
        -9 => "operation in progress",
        -10 => "unsupported",
        -11 => "cannot load library",
        -12 => "missing input textures",
        -13 => "unfitting output textures",
        -14 => "unfitting input textures",
        -15 => "latency reduction unsupported",
        -16 => "latency function missing",
        -17 => "a Windows call failed",
        -18 => "invalid DXGI call",
        -19 => "swap chain still in use",
        -20 => "invalid descriptor heap",
        -21 => "wrong call order",
        -1000 => "unknown failure",
        _ => "unnamed result",
    }
}
