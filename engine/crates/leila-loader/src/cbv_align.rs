use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect},
    Threading::GetCurrentProcess,
};

#[derive(Clone, Copy, Debug)]
pub struct Swap<'a> {
    pub name: &'a str,
    pub rva: usize,
    pub expect: &'a [u8],
    pub write: &'a [u8],
}

#[derive(Clone, Copy, Debug)]
pub struct Detour<'a> {
    pub name: &'a str,
    pub rva: usize,
    pub expect: &'a [u8],
    pub body: &'a [u8],
}

#[derive(Clone, Debug, Default)]
pub struct Plan<'a> {
    pub pool: Vec<Swap<'a>>,
    pub view_block: Option<Swap<'a>>,
    pub heap_shifts: Vec<Swap<'a>>,
    pub heap_rounds: Vec<Detour<'a>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Installed {
    pub pool: usize,
    pub view_block: bool,
    pub heap: bool,
}

fn fits(size: usize, rva: usize, len: usize) -> bool {
    rva.checked_add(len).is_some_and(|end| end <= size)
}

fn there(read: &dyn Fn(usize, usize) -> Option<Vec<u8>>, rva: usize, expect: &[u8]) -> bool {
    read(rva, expect.len()).is_some_and(|b| b == expect)
}

fn heap_there(read: &dyn Fn(usize, usize) -> Option<Vec<u8>>, plan: &Plan) -> bool {
    !plan.heap_shifts.is_empty()
        && plan.heap_shifts.iter().all(|s| s.expect.len() == s.write.len() && there(read, s.rva, s.expect))
        && plan.heap_rounds.iter().all(|d| d.expect.len() >= 5 && there(read, d.rva, d.expect))
}

fn stub_code(body: &[u8], stub: usize, back: usize) -> Option<Vec<u8>> {
    let mut code = body.to_vec();
    code.extend(crate::console_insn::jump(stub + body.len(), back)?);
    Some(code)
}

fn entry_code(at: usize, stub: usize, len: usize) -> Option<Vec<u8>> {
    let mut code = crate::console_insn::jump(at, stub)?.to_vec();
    if code.len() > len {
        return None;
    }
    code.resize(len, 0x90);
    Some(code)
}

unsafe fn put(at: usize, bytes: &[u8]) -> bool {
    let mut old = 0;
    unsafe {
        if VirtualProtect(at as *const _, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        let mut ignored = 0;
        VirtualProtect(at as *const _, bytes.len(), old, &mut ignored);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
    }
    true
}

unsafe fn install_heap(base: usize, read: &dyn Fn(usize, usize) -> Option<Vec<u8>>, plan: &Plan) -> bool {
    if !heap_there(read, plan) {
        return false;
    }
    let Some(first) = plan.heap_rounds.first() else {
        return false;
    };
    let Some(stubs) = crate::console_insn::near(base + first.rva) else {
        return false;
    };
    let mut entries = Vec::new();
    for (k, d) in plan.heap_rounds.iter().enumerate() {
        let at = base + d.rva;
        let stub = stubs + k * 64;
        let (Some(code), Some(entry)) = (stub_code(d.body, stub, at + d.expect.len()), entry_code(at, stub, d.expect.len())) else {
            return false;
        };
        if code.len() > 64 {
            return false;
        }
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len()) };
        entries.push((at, entry));
    }
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), stubs as *const _, 64 * plan.heap_rounds.len());
        for s in &plan.heap_shifts {
            put(base + s.rva, s.write);
        }
        for (at, entry) in entries {
            put(at, &entry);
        }
    }
    true
}

pub unsafe fn install(base: usize, size: usize, level: u32, plan: &Plan) -> Installed {
    let mut done = Installed::default();
    if level == 0 {
        return done;
    }
    let read = |rva: usize, len: usize| fits(size, rva, len).then(|| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }.to_vec());
    if level >= 2 {
        done.heap = unsafe { install_heap(base, &read, plan) };
        if !done.heap {
            tracing::warn!("constant buffer alignment: the material constant heap's code differs or no room for ours, left as it is");
        }
        if let Some(v) = plan.view_block.filter(|v| v.expect.len() == v.write.len() && there(&read, v.rva, v.expect)) {
            done.view_block = unsafe { put(base + v.rva, v.write) };
        }
    }
    for s in &plan.pool {
        if s.expect.len() != s.write.len() || !there(&read, s.rva, s.expect) {
            tracing::warn!(place = s.name, rva = format_args!("{:#x}", s.rva), "constant buffer alignment: bytes differ, left as they are");
            continue;
        }
        if unsafe { put(base + s.rva, s.write) } {
            done.pool += 1;
        }
    }
    tracing::info!(level, pool = done.pool, view_block = done.view_block, heap = done.heap, "the title's constant buffers at 256 bytes (LEILA_CBV_ALIGN)");
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(size: usize, put: &[(usize, &[u8])]) -> Vec<u8> {
        let mut image = vec![0u8; size];
        for &(at, bytes) in put {
            image[at..at + bytes.len()].copy_from_slice(bytes);
        }
        image
    }

    fn reader(image: &[u8]) -> impl Fn(usize, usize) -> Option<Vec<u8>> + '_ {
        |rva, len| fits(image.len(), rva, len).then(|| image[rva..rva + len].to_vec())
    }

    const MOV16: &[u8] = &[0x41, 0xb8, 0x10, 0, 0, 0];
    const MOV256: &[u8] = &[0x41, 0xb8, 0, 1, 0, 0];

    #[test]
    fn places_in_bounds_only() {
        assert!(fits(100, 94, 6));
        assert!(!fits(100, 95, 6));
        assert!(!fits(100, usize::MAX, 2));
        let im = image(100, &[(10, MOV16)]);
        let read = reader(&im);
        assert!(there(&read, 10, MOV16));
        assert!(!there(&read, 11, MOV16));
        assert!(!there(&read, 97, MOV16));
    }

    #[test]
    fn the_heap_is_all_or_none() {
        let shift = (0x40, &[0x48u8, 0xc1, 0xea, 0x04][..]);
        let round = (0x80, &[0x48u8, 0x83, 0xc2, 0x0f, 0x48, 0xc1, 0xea, 0x04][..]);
        let plan = Plan {
            heap_shifts: vec![Swap { name: "s", rva: shift.0, expect: shift.1, write: &[0x48, 0xc1, 0xea, 0x08] }],
            heap_rounds: vec![Detour { name: "r", rva: round.0, expect: round.1, body: &[0x48, 0x81, 0xc2, 0xff, 0, 0, 0, 0x48, 0xc1, 0xea, 0x08] }],
            ..Plan::default()
        };
        let both = image(0x100, &[shift, round]);
        assert!(heap_there(&reader(&both), &plan));
        let one = image(0x100, &[shift]);
        assert!(!heap_there(&reader(&one), &plan));
        assert!(!heap_there(&reader(&both), &Plan::default()));
    }

    #[test]
    fn detour_code_jumps_there_and_back() {
        let at = 0x1_4000_1000usize;
        let stub = 0x1_4100_0000usize;
        let body = [0x48, 0x81, 0xc2, 0xff, 0, 0, 0, 0x48, 0xc1, 0xea, 0x08];
        let code = stub_code(&body, stub, at + 8).unwrap();
        assert_eq!(&code[..body.len()], &body);
        assert_eq!(code[body.len()], 0xe9);
        let rel = i32::from_le_bytes(code[body.len() + 1..].try_into().unwrap());
        assert_eq!((stub + body.len() + 5) as i64 + i64::from(rel), (at + 8) as i64);
        let entry = entry_code(at, stub, 8).unwrap();
        assert_eq!(entry.len(), 8);
        assert_eq!(entry[0], 0xe9);
        assert_eq!(&entry[5..], &[0x90, 0x90, 0x90]);
        let rel = i32::from_le_bytes(entry[1..5].try_into().unwrap());
        assert_eq!((at + 5) as i64 + i64::from(rel), stub as i64);
        assert!(entry_code(at, stub, 4).is_none());
        assert!(entry_code(at, at + (4usize << 30), 8).is_none());
    }

    #[test]
    fn the_pool_places_change_one_by_one() {
        let mut im = image(0x100, &[(0x10, MOV16), (0x30, MOV16), (0x50, &[0x41, 0xb8, 0x20, 0, 0, 0])]);
        let plan = Plan {
            pool: [0x10, 0x30, 0x50].iter().map(|&rva| Swap { name: "p", rva, expect: MOV16, write: MOV256 }).collect(),
            ..Plan::default()
        };
        let base = im.as_mut_ptr() as usize;
        let done = unsafe { install(base, im.len(), 1, &plan) };
        assert_eq!(done, Installed { pool: 2, view_block: false, heap: false });
        assert_eq!(&im[0x10..0x16], MOV256);
        assert_eq!(&im[0x30..0x36], MOV256);
        assert_eq!(&im[0x50..0x56], &[0x41, 0xb8, 0x20, 0, 0, 0]);
        let mut im = image(0x100, &[(0x10, MOV16)]);
        let base = im.as_mut_ptr() as usize;
        assert_eq!(unsafe { install(base, im.len(), 0, &plan) }, Installed::default());
        assert_eq!(&im[0x10..0x16], MOV16);
    }
}
