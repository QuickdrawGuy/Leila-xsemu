use super::*;
use std::sync::atomic::AtomicU64;

fn threshold() -> Option<u64> {
    static THRESHOLD: OnceLock<Option<u64>> = OnceLock::new();
    *THRESHOLD.get_or_init(|| {
        let asked = std::env::var("LEILA_UPLOAD_QUEUE").ok()?;
        match asked.trim().parse::<u64>().ok()? {
            0 => None,
            1 => Some(0),
            mebibytes => mebibytes.checked_mul(1 << 20),
        }
    })
}

pub(super) fn on() -> bool {
    threshold().is_some()
}

pub(super) fn wants(total: u64) -> bool {
    gate(threshold(), total)
}

fn gate(threshold: Option<u64>, total: u64) -> bool {
    match threshold {
        Some(threshold) => total != 0 && total <= 512 << 20 && total >= threshold,
        None => false,
    }
}

const RETAINED_BYTES: u64 = 256 << 20;

fn bounce_size(total: u64) -> u64 {
    if total > RETAINED_BYTES { total } else { total.next_power_of_two().max(4 << 20) }
}

pub(super) struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    bounce: Option<(ID3D12Resource, u64)>,
}

impl Slot {
    pub(super) fn bounce(&self) -> Option<&ID3D12Resource> {
        self.bounce.as_ref().map(|b| &b.0)
    }
}

struct Queue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    free: Vec<Slot>,
}

unsafe impl Send for Slot {}
unsafe impl Send for Queue {}
static QUEUE: Mutex<Option<Option<Queue>>> = Mutex::new(None);
static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn make_queue(device: &ID3D12Device) -> Option<Queue> {
    let made = unsafe {
        (|| -> windows::core::Result<Queue> {
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Queue {
                queue,
                fence,
                sent: 0,
                free: Vec::new(),
            })
        })()
    };
    match made {
        Ok(q) => {
            tracing::info!("LEILA_UPLOAD_QUEUE=1: independent buffer copy queue ready");
            Some(q)
        }
        Err(e) => {
            tracing::warn!(error = %e, "upload copy queue unavailable; using original uploads");
            None
        }
    }
}

pub(super) unsafe fn send(
    host: &Host,
    drawing: &ID3D12CommandQueue,
    source: &ID3D12Resource,
    total: u64,
) -> Option<Slot> {
    if total == 0 || total > 512 << 20 {
        return None;
    }
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = guard.get_or_insert_with(|| make_queue(&host.device)).as_mut()?;
    let made = unsafe {
        (|| -> windows::core::Result<Slot> {
            let mut slot = match q.free.pop() {
                Some(slot) => slot,
                None => {
                    let allocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                    let list: ID3D12GraphicsCommandList =
                        host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                    list.Close()?;
                    Slot {
                        allocator,
                        list,
                        bounce: None,
                    }
                }
            };
            if slot.bounce.as_ref().is_none_or(|b| b.1 < total) {
                slot.bounce = None;
                let size = bounce_size(total);
                let buffer = host.uav_buffer(size).ok_or_else(windows::core::Error::empty)?;
                crate::cardledger::retag(&buffer, crate::cardledger::Kind::Scratch);
                slot.bounce = Some((buffer, size));
            }
            let bounce = slot.bounce().unwrap();
            slot.allocator.Reset()?;
            slot.list.Reset(&slot.allocator, None)?;
            { let _m = crate::marks::copy(&*slot.list, "ours: upload queue"); slot.list.CopyBufferRegion(bounce, 0, source, 0, total); }
            slot.list.Close()?;
            let list = slot.list.cast()?;
            q.queue.ExecuteCommandLists(&[Some(list)]);
            q.sent += 1;
            if let Err(e) = q.queue.Signal(&q.fence, q.sent) {
                fail(format_args!("upload copy queue signal failed ({e})"));
            }
            if let Err(e) = drawing.Wait(&q.fence, q.sent) {
                tracing::warn!(error = %e, "upload queue GPU wait failed; waiting on CPU");
                if let Err(e) = q.fence.SetEventOnCompletion(q.sent, HANDLE::default()) {
                    fail(format_args!("upload copy queue CPU wait failed ({e})"));
                }
            }
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(total, Ordering::Relaxed);
            Ok(slot)
        })()
    };
    match made {
        Ok(slot) => Some(slot),
        Err(e) => {
            tracing::warn!(error = %e, "upload queue preparation failed; using original uploads");
            None
        }
    }
}

pub(super) fn give_back(slot: Slot) {
    if slot.bounce.as_ref().is_some_and(|b| b.1 > RETAINED_BYTES) {
        return;
    }
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(q)) = guard.as_mut() {
        q.free.push(slot);
        while q.free.iter().map(|s| s.bounce.as_ref().map_or(0, |b| b.1)).sum::<u64>() > RETAINED_BYTES {
            q.free.pop();
        }
    }
}

pub(super) fn fallback() {
    STATS[2].fetch_add(1, Ordering::Relaxed);
}

pub(super) fn line(frames: f64) {
    if let Some(threshold) = threshold() {
        let [sent, bytes, fallback] = [0, 1, 2].map(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        if threshold == 0 {
            tracing::info!(
                "LEILA_UPLOAD_QUEUE: {sent:.1} uploads/frame, {:.1} MB/frame, {fallback:.1} fallbacks/frame",
                bytes / 1048576.0
            );
        } else {
            tracing::info!(
                "LEILA_UPLOAD_QUEUE at {} MiB: {sent:.1} uploads/frame, {:.1} MB/frame, {fallback:.1} fallbacks/frame",
                threshold >> 20,
                bytes / 1048576.0
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_sends_only_what_clears_it() {
        assert!(!gate(None, 4096));
        assert!(!gate(Some(0), 0));
        assert!(gate(Some(0), 1));
        assert!(gate(Some(0), 4096));
        assert!(!gate(Some(4 << 20), 4096));
        assert!(gate(Some(4 << 20), 4 << 20));
        assert!(gate(Some(4 << 20), 8 << 20));
        assert!(!gate(Some(4 << 20), (512 << 20) + 1));
    }

    #[test]
    fn a_threshold_too_large_to_hold_is_not_a_threshold() {
        let from_mib = |mib: u64| match mib {
            0 => None,
            1 => Some(0),
            mib => mib.checked_mul(1 << 20),
        };
        assert_eq!(from_mib(0), None);
        assert_eq!(from_mib(1), Some(0));
        assert_eq!(from_mib(4), Some(4 << 20));
        assert_eq!(from_mib(u64::MAX), None);
        assert_eq!(from_mib(u64::MAX / (1 << 20) + 1), None);
    }

    #[test]
    fn rounding_keeps_reusable_classes() {
        assert_eq!(bounce_size(1), 4 << 20);
        assert_eq!(bounce_size(129 << 20), RETAINED_BYTES);
        assert_eq!(bounce_size(RETAINED_BYTES), RETAINED_BYTES);
        assert_eq!(bounce_size(RETAINED_BYTES + 1), RETAINED_BYTES + 1);
    }

    #[test]
    #[ignore = "native D3D12 transfer of 257 MiB; run in an isolated process"]
    fn unretainable_bounce_has_no_rounding_slack() {
        let host = host().expect("D3D12 required");
        const SIZE: usize = 257 << 20;
        unsafe {
            let (source, data) = host.upload_buffer(SIZE as u64).unwrap();
            std::ptr::write_bytes(data, 0x31, SIZE);
            std::ptr::write_bytes(data.add(SIZE - 16), 0xb7, 16);
            let slot = send(host, host.queue(), &source, SIZE as u64).unwrap();
            let bounce = slot.bounce().unwrap();
            let width = bounce.GetDesc().Width;
            let back = host.read_back_buffer(32).unwrap();
            let (alloc, list) = host.make_prelude().unwrap();
            alloc.Reset().unwrap();
            list.Reset(&alloc, None).unwrap();
            list.CopyBufferRegion(&back, 0, bounce, 0, 16);
            list.CopyBufferRegion(&back, 16, bounce, (SIZE - 16) as u64, 16);
            list.Close().unwrap();
            host.queue().ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue().Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, HANDLE::default()).unwrap();
            assert_eq!(fence.GetCompletedValue(), 1);
            let mut ptr = std::ptr::null_mut();
            back.Map(0, None, Some(&mut ptr)).unwrap();
            let got = std::slice::from_raw_parts(ptr.cast::<u8>(),32);
            assert_eq!(&got[..16], &[0x31;16]);
            assert_eq!(&got[16..], &[0xb7;16]);
            back.Unmap(0, None);
            give_back(slot);
            assert!(QUEUE.lock().unwrap().as_ref().unwrap().as_ref().unwrap().free.is_empty());
            assert_eq!(width, SIZE as u64);
        }
    }

    #[test]
    fn uploads_preserve_bytes_and_reuse_only_after_drawing() {
        let host = host().expect("D3D12 device required for upload queue test");
        unsafe {
            let (source, data) = host.upload_buffer(1024).unwrap();
            let (readback, result) = host.shared_buffer(1024).unwrap();
            let card = host.uav_buffer(1024).unwrap();
            let (allocator, list) = host.make_prelude().unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            assert!(send(host, &host.queue, &source, 0).is_none());
            assert!(send(host, &host.queue, &source, (512 << 20) + 1).is_none());
            for round in 1..=3u64 {
                let expected: Vec<u8> = (0..1024).map(|i| (i as u8).wrapping_mul(37).wrapping_add(round as u8)).collect();
                std::ptr::copy_nonoverlapping(expected.as_ptr(), data, 1024);
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                let slot = send(host, &host.queue, &source, 1024).expect("copy queue must upload");
                let bounce = slot.bounce().unwrap();
                for (dst, src, len) in [(0, 3, 13), (300, 311, 257), (600, 3, 13)] {
                    list.CopyBufferRegion(&card, dst, bounce, src, len);
                }
                crate::barstat::rb(&list, &[transition(&card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyBufferRegion(&readback, 0, &card, 0, 1024);
                list.Close().unwrap();
                host.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                host.queue.Signal(&fence, round).unwrap();
                fence.SetEventOnCompletion(round, HANDLE::default()).unwrap();
                let bytes = std::slice::from_raw_parts(result, 1024);
                assert_eq!(&bytes[..13], &expected[3..16]);
                assert_eq!(&bytes[300..557], &expected[311..568]);
                assert_eq!(&bytes[600..613], &expected[3..16]);
                give_back(slot);
            }
        }
    }
}
