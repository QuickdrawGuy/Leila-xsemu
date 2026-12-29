use anyhow::{Context, Result, bail, ensure};
use iced_x86::{Decoder, DecoderOptions};
use leila_pe::ImageInfo;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

static STAGE_ADDRESS: AtomicUsize = AtomicUsize::new(0);
static RECREATE_UI: AtomicU8 = AtomicU8::new(0);
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);
static OUTPUT: AtomicU64 = AtomicU64::new(0);

pub fn stage_address() -> Option<usize> {
    match STAGE_ADDRESS.load(Ordering::Acquire) {
        0 => None,
        address => Some(address),
    }
}

pub fn pool_address() -> Option<usize> {
    stage_address().map(|address| address + 8)
}

pub fn configure_live(base: usize, request: usize, output: (u32, u32)) {
    OUTPUT.store(u64::from(output.0) | u64::from(output.1) << 32, Ordering::Relaxed);
    TITLE_BASE.store(base, Ordering::Relaxed);
    RESET_REQUEST.store(request, Ordering::Release);
    if let Some((stage, _)) = requested_stage() {
        leila_hle::modules::d3d12x::enable_live(stage);
    }
}

fn requested_stage() -> Option<((u32, u32), (u32, u32))> {
    let output = OUTPUT.load(Ordering::Acquire);
    let output = (output as u32, (output >> 32) as u32);
    let stage = leila_hle::modules::d3d12x::selected_virtual_size(output)?;
    Some((stage, output))
}

pub fn frame_begins() {
    let request = RESET_REQUEST.load(Ordering::Acquire);
    let Some(address) = stage_address() else { return };
    let Some((stage, _)) = requested_stage() else { return };
    if request == 0 || !leila_gpu::afterreset::rested() { return; }
    let desired = u64::from(stage.0) | u64::from(stage.1) << 32;
    unsafe {
        if (*(address as *const AtomicU64)).load(Ordering::Acquire) != desired {
            (request as *mut u8).write_volatile(1);
        }
    }
}

pub fn resetting() {
    let base = TITLE_BASE.load(Ordering::Acquire);
    let Some(address) = stage_address() else { return };
    let Some((stage, output)) = requested_stage() else { return };
    if base == 0 { return; }
    let desired = u64::from(stage.0) | u64::from(stage.1) << 32;
    unsafe {
        let current = &*(address as *const AtomicU64);
        if current.load(Ordering::Acquire) == desired { return; }
        let settings: extern "system" fn() -> *mut u8 = std::mem::transmute(base + 0x0504_c1b0);
        let settings = settings();
        if settings.is_null() { return; }
        (settings.add(0x1ec) as *mut u32).write_unaligned(stage.0);
        (settings.add(0x1f0) as *mut u32).write_unaligned(stage.1);
        (*(pool_address().unwrap() as *const std::sync::atomic::AtomicU32))
            .fetch_max(crate::hooks::ui_pool_bytes_for_layout(stage, output), Ordering::AcqRel);
        current.store(desired, Ordering::Release);
        leila_hle::modules::d3d12x::set_active_virtual_size(stage);
        RECREATE_UI.store(1, Ordering::Release);
        tracing::info!(width = stage.0, height = stage.1, "HUD: applying stage at frame reset");
    }
}

fn recreate_ui_compare_stub(request: usize, title_flag: usize) -> Vec<u8> {
    let mut code = vec![0x52, 0x50, 0x48, 0xba];
    code.extend_from_slice(&(request as u64).to_le_bytes());
    code.extend_from_slice(&[0x31, 0xc0, 0x86, 0x02, 0x84, 0xc0, 0x58, 0x75, 0x0e]);
    code.extend_from_slice(&[0x48, 0xba]);
    code.extend_from_slice(&(title_flag as u64).to_le_bytes());
    code.extend_from_slice(&[0x38, 0x02, 0x5a, 0xc3]);
    code.extend_from_slice(&[0x5a, 0xc3]);
    code
}

const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const TITLE_SIZE: usize = 0x092d_7924;
const REFERENCES: [u32; 66] = [
    0x0323910e, 0x0323911c, 0x05b6d756, 0x05b6d7bf, 0x001204ca, 0x001204e1,
    0x0020b464, 0x0020b46c, 0x0073c7c0, 0x0073c7c8, 0x00961776, 0x0096177c,
    0x00cab820, 0x00cab828, 0x0156b7a7, 0x0156b7d7, 0x017c0bfa, 0x017c0c08,
    0x01833fe3, 0x01833fed, 0x01a4b883, 0x01a4b88f, 0x01edb02d, 0x01edb046,
    0x01edc2b4, 0x01edc2bb, 0x01fb4e38, 0x01fb4e3e, 0x023402dd, 0x023402f3,
    0x025d3945, 0x025d394b, 0x025efad0, 0x025efae0, 0x02627eef, 0x02627ef5,
    0x027f6bc7, 0x027f6bcd, 0x028c0794, 0x028c07b1, 0x028edcbb, 0x028edd00,
    0x028fde4a, 0x028fde50, 0x032bcf46, 0x032bcf56, 0x032be26d, 0x032be275,
    0x03a00051, 0x03a00086, 0x03c2dd60, 0x03c2dd68, 0x04f21f00, 0x04f21f10,
    0x05b67adc, 0x05b67ae3, 0x05b67bba, 0x05b67bc1, 0x05b6d9ca, 0x05b6d9d2,
    0x05bc2a2c, 0x05bc2a32, 0x05bfa640, 0x05bfa648, 0x05efbd20, 0x05efbd28,
];

struct Change {
    address: usize,
    before: Vec<u8>,
    after: Vec<u8>,
}

pub fn install(base: usize, hash: &str, original: &[u8], output: (u32, u32)) -> Result<()> {
    ensure!(hash == RETAIL, "virtual HUD supports the retail executable only");
    let info = ImageInfo::parse(original)?;
    let memory = leila_loader::near_data(base, 16)?;
    ensure!(memory % std::mem::align_of::<AtomicU64>() == 0, "unaligned HUD size storage");
    let (virtual_width, virtual_height) = leila_hle::modules::d3d12x::selected_virtual_size(output)
        .context("HUD dimensions exceed supported texture limits")?;
    unsafe { (memory as *mut AtomicU64).write(AtomicU64::new(u64::from(virtual_width) | (u64::from(virtual_height) << 32))) };
    let mut changes = Vec::with_capacity(REFERENCES.len());
    for rva in REFERENCES {
        let file_offset = info.rva_to_file_offset(rva).context("HUD reference missing in executable")? as usize;
        let bytes = original.get(file_offset..file_offset + 15).context("short HUD reference")?;
        let address = base + rva as usize;
        let mut decoder = Decoder::with_ip(64, bytes, address as u64, DecoderOptions::NONE);
        let instruction = decoder.decode();
        let offsets = decoder.get_constant_offsets(&instruction);
        ensure!(!instruction.is_invalid() && instruction.is_ip_rel_memory_operand() && offsets.displacement_size() == 4,
            "HUD reference {rva:#x} is not the expected instruction");
        let target = instruction.ip_rel_memory_address() as usize;
        ensure!(target == base + TITLE_SIZE || target == base + TITLE_SIZE + 4,
            "HUD reference {rva:#x} targets another field");
        let length = instruction.len();
        let before = bytes[..length].to_vec();
        let mapped = unsafe { std::slice::from_raw_parts(address as *const u8, length) };
        ensure!(mapped == before, "HUD reference {rva:#x} differs from the original");
        let mut after = before.clone();
        let destination = memory + target - (base + TITLE_SIZE);
        let displacement = i32::try_from(destination as i64 - (address + length) as i64)
            .context("HUD storage is outside RIP-relative reach")?;
        let offset = offsets.displacement_offset();
        after[offset..offset + 4].copy_from_slice(&displacement.to_le_bytes());
        changes.push(Change { address, before, after });
    }
    {
        let rva = 0x032b_e289_u32;
        let file_offset = info.rva_to_file_offset(rva).context("HUD rectangle branch missing")? as usize;
        let before = original.get(file_offset..file_offset + 2).context("short HUD rectangle branch")?;
        ensure!(before == [0x76, 0x2c], "unexpected HUD rectangle branch");
        let address = base + rva as usize;
        let mapped = unsafe { std::slice::from_raw_parts(address as *const u8, 2) };
        ensure!(mapped == before, "HUD rectangle branch differs from the original");
        changes.push(Change { address, before: before.to_vec(), after: vec![0xeb, 0x2c] });
    }
    let mut applied = 0;
    for change in &changes {
        if let Err(error) = unsafe { leila_loader::patch(change.address, &change.before, &change.after) } {
            for previous in changes[..applied].iter().rev() {
                if unsafe { leila_loader::patch(previous.address, &previous.after, &previous.before) }.is_err() {
                    bail!("could not roll back an incomplete HUD patch after {error}");
                }
            }
            return Err(error.into());
        }
        applied += 1;
    }
    let compare = base + 0x0248_d829;
    let expected = [0x38, 0x05, 0xc5, 0x60, 0x4b, 0x08];
    let stub = recreate_ui_compare_stub(&RECREATE_UI as *const AtomicU8 as usize, base + 0x0a94_38f4);
    unsafe { leila_loader::call_stub(compare, &expected, &stub) }?;
    let actual = unsafe { (*(memory as *const AtomicU64)).load(Ordering::Relaxed) };
    STAGE_ADDRESS.store(memory, Ordering::Release);
    println!("hud            experimental virtual stage {}x{} ({} verified patches)", actual as u32, actual >> 32, applied);
    Ok(())
}
