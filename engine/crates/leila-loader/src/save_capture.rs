use std::sync::atomic::{AtomicUsize, Ordering};

const CHUNK: usize = 0x5644da0;
const CHUNKED: usize = 0x4d936ca;
const CHUNKED_BYTES: [u8; 8] = [0x3d, 0xa4, 0xa1, 0x1b, 0x3f, 0x0f, 0x94, 0xc0];
const OK: u32 = 0x3f1b_a1a4;
const MOST: u64 = 64 << 20;

static CHUNK_AT: AtomicUsize = AtomicUsize::new(0);
static CHUNKED_AT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ARGS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

pub fn folder() -> Option<std::path::PathBuf> {
    std::env::var_os("LEILA_SAVE_CAPTURE").filter(|v| !v.is_empty() && v != "0").map(Into::into)
}

#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let points: [(usize, &[u8], &AtomicUsize); 2] =
        [(CHUNK, &[0x40, 0x56], &CHUNK_AT), (CHUNKED, &CHUNKED_BYTES, &CHUNKED_AT)];
    for (off, want, _) in points {
        if off + want.len() > size {
            return false;
        }
        if unsafe { std::slice::from_raw_parts((base + off) as *const u8, want.len()) } != want {
            tracing::warn!("save capture: the title's bytes at {off:#x} are not the ones expected (another build?); off");
            return false;
        }
    }
    for (off, _, slot) in points {
        let p = base + off;
        let mut old = 0;
        unsafe {
            if VirtualProtect(p as *const _, 1, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return false;
            }
            *(p as *mut u8) = 0xcc;
            VirtualProtect(p as *const _, 1, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), p as *const _, 1);
        }
        slot.store(p, Ordering::Relaxed);
    }
    true
}

#[cfg(windows)]
pub fn hit(ctx: &mut windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> bool {
    let chunk = CHUNK_AT.load(Ordering::Relaxed);
    if chunk != 0 && ctx.Rip == chunk as u64 {
        ARGS.with(|a| a.set((ctx.R9, ctx.R8)));
        take(ctx.Rdx, ctx.R8, "save");
        ctx.Rsp -= 8;
        unsafe { *(ctx.Rsp as *mut u64) = ctx.Rsi };
        ctx.Rip += 2;
        return true;
    }
    let chunked = CHUNKED_AT.load(Ordering::Relaxed);
    if chunked != 0 && ctx.Rip == chunked as u64 {
        let ok = ctx.Rax as u32 == OK;
        if ok {
            let (output, len) = ARGS.with(|a| a.get());
            take(output, len, "load");
        }
        ctx.Rax = (ctx.Rax & !0xff) | u64::from(ok);
        ctx.Rip += CHUNKED_BYTES.len() as u64;
        return true;
    }
    false
}

fn take(p: u64, len: u64, kind: &'static str) {
    if p == 0 || !(16..=MOST).contains(&len) {
        return;
    }
    let Some(dir) = folder() else { return };
    let mut body = vec![0u8; len as usize];
    if !read(p, &mut body) || !starts_jsav(&body) {
        return;
    }
    let _ = std::thread::Builder::new().name("leila-save".into()).spawn(move || write(&dir, kind, &body));
}

fn read(p: u64, out: &mut [u8]) -> bool {
    let mut got = 0usize;
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            p as *const _,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut got,
        )
    } != 0;
    ok && got == out.len()
}

fn starts_jsav(body: &[u8]) -> bool {
    lz4_block(body, 16).is_some_and(|out| out.starts_with(b"JSAV"))
}

pub fn lz4_block(src: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0usize;
    let byte = |i: &mut usize| -> Option<u8> {
        let b = *src.get(*i)?;
        *i += 1;
        Some(b)
    };
    while i < src.len() && out.len() < limit {
        let token = byte(&mut i)?;
        let mut lit = usize::from(token >> 4);
        if lit == 15 {
            loop {
                let Some(b) = byte(&mut i) else { return Some(out) };
                lit += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        let end = (i + lit).min(src.len());
        out.extend_from_slice(&src[i..end]);
        i = end;
        if i + 2 > src.len() {
            break;
        }
        let off = usize::from(src[i]) | usize::from(src[i + 1]) << 8;
        i += 2;
        if off == 0 || off > out.len() {
            return None;
        }
        let mut len = usize::from(token & 15) + 4;
        if token & 15 == 15 {
            loop {
                let Some(b) = byte(&mut i) else { return Some(out) };
                len += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        for _ in 0..len {
            let b = out[out.len() - off];
            out.push(b);
        }
    }
    Some(out)
}

fn write(dir: &std::path::Path, kind: &str, body: &[u8]) {
    let Some(jsav) = lz4_block(body, 64 << 20) else { return };
    let start = jsav.windows(2).position(|w| w == b"{\"").unwrap_or(0);
    let mut json = &jsav[start..];
    while let [rest @ .., 0] = json {
        json = rest;
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join(format!("{kind}-{stamp}.jsav")), &jsav);
    let _ = std::fs::write(dir.join(format!("{kind}-{stamp}.json")), json);
    tracing::info!(kind, bytes = json.len(), dir = %dir.display(), "a story save written out as JSON (LEILA_SAVE_CAPTURE)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lz4_blocks_decode() {
        let block = [0x44, b'J', b'S', b'A', b'V', 4, 0];
        assert_eq!(lz4_block(&block, 100).unwrap(), b"JSAVJSAVJSAV");
        assert!(starts_jsav(&block));
        assert!(lz4_block(&[0x10, b'x', 9, 0], 100).is_none());
    }
}
