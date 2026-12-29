use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::carduploads::Refused;

pub(crate) const SIZES: [u64; 5] = [24 << 20, 20 << 20, 16 << 20, 12 << 20, 8 << 20];
const POOL_FROM: u64 = 8 << 20;
const TILE: u64 = 1 << 16;
const TABLE: u64 = leila_shader::emit::SLOT_STRIDES_COUNT as u64 * 4;

pub(crate) type Table = (ID3D12Resource, u64, usize);

fn own_tiles(slots: u32) -> Option<u32> {
    let tiles = (u64::from(slots) * 4).div_ceil(TILE);
    (slots > 0 && tiles * TILE <= TABLE && (1 + 2 * tiles) * TILE <= POOL_FROM).then_some(tiles as u32)
}

fn tiled(device: &ID3D12Device, queue: &ID3D12CommandQueue, heap: &ID3D12Heap, at: u32, own: u32) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: TABLE,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    unsafe { device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)? };
    let made = made.ok_or_else(windows::core::Error::empty)?;
    let start = D3D12_TILED_RESOURCE_COORDINATE::default();
    let all = (TABLE / TILE) as u32;
    let size = D3D12_TILE_REGION_SIZE { NumTiles: all, UseBox: false.into(), ..Default::default() };
    let flags = [D3D12_TILE_RANGE_FLAG_NONE, D3D12_TILE_RANGE_FLAG_REUSE_SINGLE_TILE];
    let (from, tiles) = ([at, 0], [own, all - own]);
    let ranges = if all > own { 2 } else { 1 };
    unsafe {
        queue.UpdateTileMappings(
            &made,
            1,
            Some(&start),
            Some(&size),
            heap,
            ranges,
            Some(flags.as_ptr()),
            Some(from.as_ptr()),
            Some(tiles.as_ptr()),
            D3D12_TILE_MAPPING_FLAG_NONE,
        );
    }
    Ok(made)
}

fn both(device: &ID3D12Device, heap: &ID3D12Heap, own: u32) -> windows::core::Result<[ID3D12Resource; 2]> {
    unsafe {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc)?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let tables = [tiled(device, &queue, heap, 1, own)?, tiled(device, &queue, heap, 1 + own, own)?];
        queue.Signal(&fence, 1)?;
        let since = std::time::Instant::now();
        while fence.GetCompletedValue() < 1 {
            if since.elapsed().as_secs() >= 2 {
                std::mem::forget((queue, fence, tables, heap.clone()));
                return Err(windows::core::Error::empty());
            }
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
        Ok(tables)
    }
}

static HELD: OnceLock<(ID3D12Resource, ID3D12Heap, u64)> = OnceLock::new();

pub(crate) fn heap() -> Option<(ID3D12Heap, u64)> {
    HELD.get().map(|(_, heap, bytes)| (heap.clone(), *bytes))
}

pub(crate) fn tables(host: &crate::host::Host, slots: u32) -> Option<[Table; 2]> {
    static ONCE: OnceLock<()> = OnceLock::new();
    let pool = crate::carduploads::in_window();
    if !(pool || crate::cardwindow::first()) || !crate::cardwindow::by_the_driver(host) || crate::host::on_wine() {
        return None;
    }
    let own = own_tiles(slots)?;
    let mut first = false;
    ONCE.get_or_init(|| first = true);
    if !first {
        return None;
    }
    let mut full = true;
    let sizes = if pool { &SIZES[..] } else { &SIZES[SIZES.len() - 1..] };
    let had = crate::carduploads::first_that_fits(sizes, |bytes| {
        host.uploads_on_card(bytes).inspect_err(|why| full = *why == Refused::Full)
    });
    let Some((bytes, (buffer, heap, data))) = had else {
        if full && pool {
            crate::carduploads::none_left();
        }
        return None;
    };
    let tables = match both(&host.device, &heap, own) {
        Ok(tables) => tables,
        Err(e) => {
            tracing::warn!(error = %e, "card window (LEILA_CARD_WINDOW): the tables of strides and shifts were not made beside the pool");
            return None;
        }
    };
    unsafe { std::ptr::write_bytes(data, 0, POOL_FROM as usize) };
    let mut at = data as usize + TILE as usize;
    let tables = tables.map(|table| {
        let had = (table.clone(), unsafe { table.GetGPUVirtualAddress() }, at);
        at += own as usize * TILE as usize;
        had
    });
    if !pool {
        let _ = HELD.set((buffer, heap, bytes));
        tracing::info!("card window (LEILA_CARD_WINDOW): the tables of strides and shifts lie in {} MiB beside the graphics heap", bytes >> 20);
        return Some(tables);
    }
    tracing::info!(
        "card uploads (LEILA_CARD_UPLOADS): the tables of strides and shifts and {} MiB for uploads share {} MiB of card memory",
        (bytes - POOL_FROM) >> 20,
        bytes >> 20
    );
    crate::carduploads::behind(buffer, heap, data, POOL_FROM, bytes);
    Some(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_tables_and_the_zeros_lie_below_the_pool() {
        assert_eq!(own_tiles(1_000_000), Some(62));
        assert_eq!(own_tiles(1), Some(1));
        assert_eq!(own_tiles(63 * 16384), Some(63));
        assert_eq!((own_tiles(63 * 16384 + 1), own_tiles(0)), (None, None));
        assert!(SIZES.is_sorted_by(|a, b| a > b) && SIZES[SIZES.len() - 1] == POOL_FROM);
    }
}
