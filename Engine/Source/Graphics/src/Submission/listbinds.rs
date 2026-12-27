use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_LISTS_BINDS");
        if on {
            tracing::info!("binds: tables forgotten by bits, programs' plans in one block each (LEILA_LISTS_BINDS)");
        }
        on
    })
}

#[inline]
pub(crate) fn on() -> bool {
    configured() != crate::flip::on(crate::flip::LISTS_BINDS)
}

pub(crate) fn ever() -> bool {
    configured() || crate::flip::switches(crate::flip::LISTS_BINDS)
}

static BORROWED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn borrowed() {
    if BORROWED.load(Relaxed) == 0 {
        BORROWED.store(1, Relaxed);
    }
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    (arm & crate::flip::LISTS_BINDS != 0 && BORROWED.load(Relaxed) == 0)
        .then_some("no list was opened that could borrow its thread's tables")
}

pub(crate) struct Few<T: Copy> {
    at: NonNull<T>,
    len: u32,
    of: PhantomData<T>,
}

impl<T: Copy> Clone for Few<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: Copy> Copy for Few<T> {}

unsafe impl<T: Copy + Sync> Send for Few<T> {}
unsafe impl<T: Copy + Sync> Sync for Few<T> {}

impl<T: Copy> Default for Few<T> {
    fn default() -> Self {
        Self { at: NonNull::dangling(), len: 0, of: PhantomData }
    }
}

impl<T: Copy> std::ops::Deref for Few<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        unsafe { std::slice::from_raw_parts(self.at.as_ptr(), self.len as usize) }
    }
}

impl<'a, T: Copy> IntoIterator for &'a Few<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: Copy + std::fmt::Debug> std::fmt::Debug for Few<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: Copy + PartialEq> PartialEq for Few<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Line([std::mem::MaybeUninit<u8>; 64]);

const NO_LINE: Line = Line([std::mem::MaybeUninit::uninit(); 64]);

#[derive(Default)]
pub(crate) struct Room {
    blocks: Vec<Box<[Line]>>,
    used: Option<usize>,
}

impl Room {
    pub(crate) fn together(bytes: usize) -> Room {
        Room { blocks: vec![vec![NO_LINE; bytes.div_ceil(64)].into_boxed_slice()], used: Some(0) }
    }

    pub(crate) fn needs<T>(at: usize, count: usize) -> usize {
        at.next_multiple_of(align_of::<T>()) + size_of::<T>() * count
    }

    pub(crate) fn put<T: Copy>(&mut self, values: &[T]) -> Few<T> {
        const { assert!(align_of::<T>() <= 64) };
        if values.is_empty() {
            return Few::default();
        }
        let bytes = size_of_val(values);
        let (block, start) = match &mut self.used {
            Some(used) => {
                let end = Self::needs::<T>(*used, values.len());
                *used = end;
                (0, end - bytes)
            }
            None => {
                self.blocks.push(vec![NO_LINE; bytes.div_ceil(64)].into_boxed_slice());
                (self.blocks.len() - 1, 0)
            }
        };
        let block = &mut self.blocks[block];
        assert!(start + bytes <= size_of_val::<[Line]>(block), "a room too small for what is put in");
        let at = unsafe {
            let at = block.as_mut_ptr().cast::<u8>().add(start).cast::<T>();
            std::ptr::copy_nonoverlapping(values.as_ptr(), at, values.len());
            NonNull::new_unchecked(at)
        };
        Few { at, len: values.len() as u32, of: PhantomData }
    }

    pub(crate) fn hold<T: Copy>(&mut self, values: &[T]) -> Few<T> {
        self.put(values)
    }

    pub(crate) fn fill<T: Copy>(&mut self, held: Few<T>, values: &[T]) -> Few<T> {
        assert_eq!(held.len(), values.len());
        unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), held.at.as_ptr(), values.len()) };
        held
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_put_together_lies_in_one_block_in_order() {
        let (a, b, c) = ([1u8, 2, 3], [7u64, 8], [5u32; 9]);
        let bytes = Room::needs::<u32>(Room::needs::<u64>(Room::needs::<u8>(0, 3), 2), 9);
        assert_eq!(bytes, 8 + 16 + 36);
        let mut room = Room::together(bytes);
        let (fa, fb, fc) = (room.put(&a), room.put(&b), room.put(&c));
        assert_eq!((&*fa, &*fb, &*fc), (&a[..], &b[..], &c[..]));
        assert_eq!(fb.as_ptr() as usize - fa.as_ptr() as usize, 8);
        assert_eq!(fc.as_ptr() as usize - fb.as_ptr() as usize, 16);
        assert_eq!(fa.as_ptr() as usize % 64, 0);
        assert_eq!(room.blocks.len(), 1);
        let moved = room;
        assert_eq!(&*fc, &c[..]);
        drop(moved);
        assert!(Few::<u64>::default().is_empty());
    }

    #[test]
    fn a_block_each_holds_the_same() {
        let mut room = Room::default();
        let (a, none, b) = (room.put(&[1u64, 2]), room.put::<u32>(&[]), room.put(&[Some(3u8), None]));
        assert_eq!((&a[..], none.len(), &b[..]), (&[1, 2][..], 0, &[Some(3), None][..]));
        assert_eq!(room.blocks.len(), 2);
    }

    #[test]
    #[should_panic(expected = "a room too small")]
    fn more_than_its_room_is_refused() {
        Room::together(64).put(&[0u64; 9]);
    }

    #[test]
    fn turned_off_it_changes_nothing() {
        crate::host::alone_in_process::alone(module_path!(), "turned_off_it_changes_nothing", &[("LEILA_LISTS_BINDS", "0")], turned_off_it_changes_nothing_body);
    }

    fn turned_off_it_changes_nothing_body() {
        assert!(!on() && !ever());
        assert_eq!(flip_idle(0), None);
        assert!(flip_idle(crate::flip::LISTS_BINDS).is_some_and(|why| !why.contains(';')));
    }
}
