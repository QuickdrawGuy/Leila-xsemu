use crate::title_guards::{Code, as_known};

const STORE: Code = (0x8_FBD8, &[0x89, 0x87, 0xF4, 0, 0, 0, 0xEB, 0x05]);
const ABSURD: u32 = 21 << 27;

fn stub() -> Vec<u8> {
    let mut code = vec![0x83, 0x7E, 0x30, 0, 0x75, 12, 0x83, 0x7E, 0x34, 0, 0x75, 6, 0x83, 0x7E, 0x38, 0, 0x74, 7, 0x3D];
    code.extend(ABSURD.to_le_bytes());
    code.extend([0x72, 2, 0x31, 0xC0, 0x89, 0x87, 0xF4, 0, 0, 0, 0xC3]);
    code
}

pub fn install(hash: &str, base: usize) {
    if !leila_core::switch::on("LEILA_FIRST_MOVE") || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    unsafe {
        if !as_known("first movement", base, &[STORE]) {
            return;
        }
        match leila_loader::call_stub(base + STORE.0, &STORE.1[..6], &stub()) {
            Ok(()) => tracing::info!("first movement: none for objects just made"),
            Err(e) => tracing::warn!("first movement: left as the title has it ({e})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_old_place_and_absurd_ones_are_no_movement() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualAlloc(at: *const u8, bytes: usize, how: u32, protect: u32) -> *mut u8;
        }
        let mut code = vec![0x56, 0x57, 0x48, 0x89, 0xCF, 0x48, 0x89, 0xD6, 0x44, 0x89, 0xC0, 0xE8, 3, 0, 0, 0, 0x5F, 0x5E, 0xC3];
        code.extend(stub());
        let run: extern "system" fn(*mut u32, *const u32, u32) = unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, 0x3000, 0x40);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            std::mem::transmute(page)
        };
        let stored = |old: [f32; 3], movement: u32| {
            let mut object = [7u32; 64];
            let mut place = [0u32; 16];
            (0..3).for_each(|i| place[12 + i] = old[i].to_bits());
            run(object.as_mut_ptr(), place.as_ptr(), movement);
            assert!(object.iter().enumerate().all(|(i, v)| i == 0xF4 / 4 || *v == 7));
            object[0xF4 / 4]
        };
        let small = (16 << 27) | 0x1234;
        for old in [[1.0, 0.0, 0.0], [0.0, -5.0, 0.0], [0.0, 0.0, 30.0], [900.0, -700.0, 12.0]] {
            assert_eq!(stored(old, small), small);
            assert_eq!(stored(old, ABSURD - 1), ABSURD - 1);
            assert_eq!([stored(old, ABSURD), stored(old, u32::MAX)], [0; 2]);
        }
        assert_eq!([stored([0.0; 3], small), stored([0.0; 3], u32::MAX)], [0; 2]);
    }
}
