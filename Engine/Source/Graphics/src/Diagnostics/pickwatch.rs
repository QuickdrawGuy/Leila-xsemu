use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub(crate) type Named = (u8, u32);

pub(crate) struct Watch {
    pub(crate) hash: String,
    pub(crate) user: u32,
    pub(crate) heap_view: Named,
    pub(crate) offsets: Vec<u32>,
    pub(crate) constants: Option<(Named, u32)>,
}

fn named(text: &str) -> Option<Named> {
    let (slot, dword) = text.strip_prefix('s')?.split_once('+')?;
    Some((slot.parse().ok()?, dword.parse().ok()?))
}

fn parse(text: &str) -> Option<Watch> {
    let mut parts = text.split(':');
    let hash = parts.next().filter(|h| !h.is_empty())?.to_ascii_lowercase();
    let user = parts.next()?.strip_prefix('u')?.parse().ok()?;
    let heap_view = named(parts.next()?)?;
    let offsets = parts.next()?.split(',').map(|o| o.parse().ok()).collect::<Option<Vec<u32>>>()?;
    let constants = match parts.next() {
        Some(c) => {
            let (view, byte) = c.split_once('@')?;
            Some((named(view)?, byte.parse().ok()?))
        }
        None => None,
    };
    (!offsets.is_empty() && parts.next().is_none()).then_some(Watch { hash, user, heap_view, offsets, constants })
}

pub(crate) fn wanted() -> Option<&'static Watch> {
    static WANTED: OnceLock<Option<Watch>> = OnceLock::new();
    WANTED
        .get_or_init(|| {
            let text = std::env::var("LEILA_WATCH_PICKS").ok()?;
            let watch = parse(text.trim());
            match &watch {
                Some(w) => tracing::debug!(
                    program = %w.hash,
                    user = w.user,
                    offsets = ?w.offsets,
                    "picks watch (LEILA_WATCH_PICKS): the slots this program's draws pick by index, and what each \
                     holds at the draw's recording, are logged when they change"
                ),
                None => tracing::warn!(
                    text,
                    "LEILA_WATCH_PICKS: is <hash>:u<n>:s<slot>+<dword>:<offset>[,<offset>...][:s<slot>+<dword>@<byte>] \
                     (numbers decimal): not watched"
                ),
            }
            watch
        })
        .as_ref()
}

pub(crate) fn peek<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(at as *const u8, bytes).then_some(v)
}

type Seen = (u32, (u64, usize, u64, u8));

static PICKS: Mutex<Option<HashMap<(u64, u32), Seen>>> = Mutex::new(None);
static FLOATS: Mutex<Option<HashMap<u64, [u32; 4]>>> = Mutex::new(None);

static SAID: AtomicU64 = AtomicU64::new(0);
const MOST: u64 = 20_000;

fn may_say() -> bool {
    let n = SAID.fetch_add(1, Relaxed);
    if n == MOST {
        tracing::debug!("picks watch: {MOST} lines said, no more");
    }
    n < MOST
}

pub(crate) fn pick_changed(table: u64, offset: u32, slot: u32, key: (u64, usize, u64, u8)) -> bool {
    let mut picks = PICKS.lock().unwrap_or_else(|e| e.into_inner());
    picks.get_or_insert_with(HashMap::new).insert((table, offset), (slot, key)) != Some((slot, key))
}

pub(crate) fn say_pick(program: &str, table: u64, offset: u32, slot: u32, holds: &str) {
    if may_say() {
        tracing::debug!(
            frame = crate::frame::current(),
            presented = crate::queue::presented(),
            program,
            table = format_args!("{table:#x}"),
            offset,
            slot,
            "picks watch: {holds}"
        );
    }
}

pub(crate) fn floats(program: &str, table: u64, values: [f32; 4]) {
    let bits = values.map(f32::to_bits);
    let below = values.iter().any(|v| !(*v >= 1.0));
    let mut said = FLOATS.lock().unwrap_or_else(|e| e.into_inner());
    let said = said.get_or_insert_with(HashMap::new);
    let changed = match (below, said.get(&table)) {
        (true, was) => was != Some(&bits),
        (false, was) => was.is_some(),
    };
    if !changed {
        return;
    }
    if below {
        said.insert(table, bits);
    } else {
        said.remove(&table);
    }
    if may_say() {
        tracing::debug!(
            frame = crate::frame::current(),
            presented = crate::queue::presented(),
            program,
            table = format_args!("{table:#x}"),
            "picks watch: the draw's four floats are {values:?}{}",
            if below { " (one below 1)" } else { " (all 1 or more again)" }
        );
    }
}
