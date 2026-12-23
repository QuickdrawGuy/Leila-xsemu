use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Mutex;

use leila_loader::LoadedImage;

const EVENT_SLOT: u32 = 0x062f_1010;
const ENTER_RVA: u32 = 0x027d_d320;
const ENTER_PROLOGUE: [u8; 11] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8d, 0x7c, 0x24, 0x20,
];
const HASH_AT: usize = 0x20;

type Enter = unsafe extern "system" fn(*mut u8);

pub type Receiver = fn(u32) -> bool;

static ORIGINAL: OnceLock<usize> = OnceLock::new();
static INSTALLING: Mutex<()> = Mutex::new(());

struct Receivers(Vec<Receiver>);
static RECEIVERS: AtomicPtr<Receivers> = AtomicPtr::new(std::ptr::null_mut());
static REGISTERING: Mutex<()> = Mutex::new(());

pub fn register(receiver: Receiver) {
    let _registering = REGISTERING.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = unsafe {
        let current = RECEIVERS.load(Ordering::Acquire);
        if current.is_null() {
            Vec::new()
        } else {
            (*current).0.clone()
        }
    };
    list.push(receiver);
    let next = Box::into_raw(Box::new(Receivers(list)));
    RECEIVERS.store(next, Ordering::Release);
}

fn handled(hash: u32) -> bool {
    let list = unsafe { RECEIVERS.load(Ordering::Acquire).as_ref() };
    list.is_some_and(|list| list.0.iter().any(|receiver| receiver(hash)))
}

pub unsafe fn install(image: &LoadedImage) -> Result<(), &'static str> {
    let _installing = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    if ORIGINAL.get().is_some() {
        return Err("script event dispatcher already installed");
    }
    let entry = image
        .code_address(ENTER_RVA)
        .map_err(|_| "invalid script event entry")?;
    if unsafe { image.read_pointer(EVENT_SLOT) }.ok() != Some(entry) {
        return Err("unexpected script event dispatch slot");
    }
    if unsafe { std::slice::from_raw_parts(entry as *const u8, ENTER_PROLOGUE.len()) }
        != ENTER_PROLOGUE
    {
        return Err("unexpected script event dispatcher");
    }
    unsafe { image.write_pointer(EVENT_SLOT, entered as *const () as usize) }
        .map_err(|_| "failed to install script event dispatcher")?;
    ORIGINAL.get_or_init(|| entry);
    Ok(())
}

unsafe extern "system" fn entered(state: *mut u8) {
    let hash = unsafe { state.add(HASH_AT).cast::<u32>().read_unaligned() };
    if handled(hash) {
        return;
    }
    let Some(&original) = ORIGINAL.get() else {
        return;
    };
    unsafe { std::mem::transmute::<usize, Enter>(original)(state) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const EVENT: u32 = 0x0bad_f00d;

    fn takes_event(hash: u32) -> bool {
        hash == EVENT
    }

    #[test]
    fn a_receiver_takes_only_its_own_event() {
        register(takes_event);
        assert!(handled(EVENT));
        assert!(!handled(0x1234_5678));
    }

    #[test]
    fn an_unhandled_event_reaches_every_receiver() {
        static ASKED: AtomicBool = AtomicBool::new(false);
        fn counts(_: u32) -> bool {
            ASKED.store(true, Ordering::Release);
            false
        }
        register(counts);
        assert!(!handled(0x1234_5678));
        assert!(ASKED.load(Ordering::Acquire));
    }

    #[test]
    fn a_receiver_can_dispatch_another_event() {
        const REENTER: u32 = 0x5ca1_ab1e;
        const OTHER: u32 = 0x5ca1_ab1f;
        static NESTED: AtomicBool = AtomicBool::new(false);
        fn reenters(hash: u32) -> bool {
            if hash != REENTER {
                return false;
            }
            if !NESTED.swap(true, Ordering::AcqRel) {
                assert!(!handled(OTHER));
            }
            true
        }
        register(reenters);
        assert!(handled(REENTER));
        assert!(NESTED.load(Ordering::Acquire));
    }
}
