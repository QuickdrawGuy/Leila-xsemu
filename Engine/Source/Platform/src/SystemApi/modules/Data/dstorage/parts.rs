use super::{HRESULT, INVALID_DATA, Instance, Request, ZLIB};
use leila_gpu::storagelean::{self as lean, Spared};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LEAST: u32 = 128 << 10;
const AGAIN: Duration = Duration::from_secs(60);
const REMEMBERED: usize = 4096;
const FROM: usize = 256 << 10;
const TO: usize = 128 << 10;
const FROM_DRIVE: usize = 4 << 20;
const DRIVE: Duration = Duration::from_millis(4);
const WAITED_MOST: u32 = 2;

fn next_read(waited: u32) -> usize {
    if waited >= WAITED_MOST { FROM_DRIVE } else { FROM }
}

type Key = (u64, u64, u32, u32);

#[derive(Default)]
struct Asked(HashMap<Key, Instant>);

impl Asked {
    fn again(&mut self, key: Key, now: Instant) -> bool {
        let recent = |last: Instant| now.saturating_duration_since(last) <= AGAIN;
        if self.0.len() >= REMEMBERED && !self.0.contains_key(&key) {
            self.0.retain(|_, last| recent(*last));
            if self.0.len() >= REMEMBERED {
                self.0.clear();
            }
        }
        self.0.insert(key, now).is_some_and(recent)
    }
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

fn key(request: &Request) -> Key {
    let file = unsafe { &*request.source.cast::<Instance<super::File>>() };
    (file.state.generation, request.offset, request.source_size, request.destination_size)
}

pub(super) fn serve(request: &Request, into: Option<&super::Destination>) -> Result<bool, HRESULT> {
    let size = request.destination_size as usize;
    let at = request.destination as usize;
    let held = matches!(into, Some(super::Destination::Title)) && lean::held::on();
    if !held {
        lean::held::forget(at, size);
    }
    let (mut there, mut whole) = (false, false);
    super::into_destination(request, into, size, |out| {
        there = held && lean::held::there(at, size, key(request));
        if there {
            return Ok(size);
        }
        let wrote = leila_gpu::rank::low(|| decode(request, out))?;
        whole = wrote == size;
        Ok(wrote)
    })?;
    if held && whole {
        lean::held::decoded(at, size, key(request));
    }
    Ok(!there)
}

pub(super) fn takes(request: &Request) -> bool {
    if request.options != ZLIB
        || request.destination_size < LEAST
        || request.source_size == 0
        || request.source.is_null()
        || !lean::on()
    {
        return false;
    }
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Asked::default).again(key(request), Instant::now())
}

pub(super) fn decode(request: &Request, out: &mut [u8]) -> Result<usize, HRESULT> {
    use super::stats::{Phase, timed};
    use zlib_rs::{Inflate, InflateFlush, Status};
    thread_local! {
        static STATE: std::cell::RefCell<(Inflate, Vec<u8>, Vec<u8>)> =
            std::cell::RefCell::new((Inflate::new(true, 15), Vec::new(), Vec::new()));
    }
    let fail = |hr: HRESULT, why: &str| super::fail(request, hr, why);
    super::source_inside(request).map_err(|hr| fail(hr, "reading the source"))?;
    STATE.with_borrow_mut(|(state, from, to)| {
        state.reset(true);
        let mut waited = 0;
        to.resize(TO, 0);
        let source = request.source_size as usize;
        let (mut read, mut at, mut end) = (0, 0, 0);
        let (mut written, mut full) = (0, 0);
        loop {
            if at == end && read < source {
                let n = next_read(waited).min(source - read);
                from.resize(from.len().max(n), 0);
                let began = Instant::now();
                let part = Request { offset: request.offset + read as u64, source_size: n as u32, ..*request };
                super::read_into(&part, &mut from[..n]).map_err(|hr| fail(hr, "reading the source"))?;
                waited += u32::from(began.elapsed() > DRIVE);
                (read, at, end) = (read + n, 0, n);
            }
            let (was_in, was_out) = (state.total_in(), state.total_out());
            let status = timed(Phase::Inflate, || state.decompress(&from[at..end], &mut to[full..], InflateFlush::NoFlush));
            let (took, gave) = ((state.total_in() - was_in) as usize, (state.total_out() - was_out) as usize);
            at += took;
            full += gave;
            let stuck = took == 0 && gave == 0 && !(at == end && read < source);
            let over = stuck || !matches!(status, Ok(Status::Ok | Status::BufError));
            if full == TO || over {
                let n = full.min(out.len() - written);
                unsafe { lean::copy_past(&to[..n], out[written..].as_mut_ptr()) };
                written += n;
                if n < full {
                    return Err(fail(INVALID_DATA, "zlib"));
                }
                full = 0;
            }
            if matches!(status, Ok(Status::StreamEnd)) {
                if from.len() > FROM {
                    *from = Vec::new();
                }
                lean::spared(Spared::Pieces, written);
                return Ok(written);
            }
            if over {
                return Err(fail(INVALID_DATA, "zlib"));
            }
        }
    })
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
