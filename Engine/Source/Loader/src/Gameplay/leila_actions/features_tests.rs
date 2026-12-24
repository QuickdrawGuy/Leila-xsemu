use super::*;

#[test]
fn a_place_goes_into_cells_and_comes_back() {
    for to in [[100.0f32, -2500.5, 30.0], [0.0, 0.0, 0.0], [-15.9, 16.1, -3.0], [9000.0, -9000.0, 500.0]] {
        let entity = [[0.0f32; 4], [0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4], into_cells(to)];
        let back = world_position(entity.as_ptr() as usize).unwrap();
        assert!(back.iter().zip(to).all(|(a, b)| (a - b).abs() < 0.01), "{to:?} {back:?}");
        assert!(entity[7][0].abs() <= 16.01 && entity[7][1].abs() <= 16.01);
    }
}

#[test]
fn a_vehicle_on_its_roof_is_turned_upright() {
    let rows = upright(&[-1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0]).unwrap();
    assert_eq!(rows, [[1.0, -0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    assert!(upright(&[0.0; 12]).is_none());
}

#[test]
fn big_vehicles_get_more_room() {
    assert_eq!(room_for(None), (10.0, 0.0));
    let (ahead, lift) = room_for(Some(([-1.0, -2.5, -0.6], [1.0, 2.5, 0.9])));
    assert_eq!((ahead, lift), (6.0, 0.0));
    let (ahead, lift) = room_for(Some(([-30.0, -35.0, -4.0], [30.0, 35.0, 12.0])));
    assert_eq!((ahead, lift), (38.5, 2.5));
}

#[test]
fn a_roof_leads_to_the_street_and_water_to_land() {
    let block = |x: f32, y: f32| Some(if x.abs() < 10.0 && y.abs() < 10.0 { 40.0 } else { 5.0 });
    let whole = |mut search: Search, ground: &dyn Fn(f32, f32) -> Option<f32>| search.step(ground, || true).unwrap();
    let street = whole(Search::street([0.0, 0.0, 40.0], 40.0), &block).unwrap();
    assert_eq!(street[2], 5.0);
    assert!(whole(Search::street([0.0, 0.0, 5.0], 5.0), &|_, _| Some(5.0)).is_none());
    let coast = |x: f32, _: f32| Some(if x > 30.0 { 2.0 } else { -8.0 });
    let shore = whole(Search::dry_land([0.0, 0.0, -8.0]), &coast).unwrap();
    assert!(shore[0] > 30.0 && shore[2] == 2.0);
    assert!(whole(Search::dry_land([0.0; 3]), &|_, _| Some(-8.0)).is_none());
    for (search, ground) in [
        (Search::street([0.0, 0.0, 40.0], 40.0), &block as &dyn Fn(f32, f32) -> Option<f32>),
        (Search::dry_land([0.0, 0.0, -8.0]), &coast),
    ] {
        let mut slowly = search.clone();
        let mut turns = 1;
        let found = loop {
            if let Some(found) = slowly.step(ground, || false) {
                break found;
            }
            turns += 1;
        };
        assert_eq!((turns, found), (RAYS, whole(search, ground)), "one ray a turn finds the same place");
    }
}

#[test]
fn a_short_jump_is_near() {
    assert!(is_near(Some([0.0, 0.0, 0.0]), [50.0, 0.0, 400.0]));
    assert!(!is_near(Some([0.0, 0.0, 0.0]), [200.0, 0.0, 0.0]) && !is_near(None, [0.0; 3]));
}

#[test]
fn values_pass_as_the_game_reads_them() {
    let call = Call::new().u(7).f(1.0).v([1.0, 2.0, 3.0]).e(Entity { low: 5, high: 6 });
    assert_eq!(call.0.count, 6);
    assert_eq!(call.0.argv[..6], [7, 0x3f80_0000, 0x4000_0000_3f80_0000, 0x4040_0000, 5, 6]);
    assert_eq!(Returned([0x4000_0000_3f80_0000, 0x4040_0000, 0, 0]).vector(), Some([1.0, 2.0, 3.0]));
}

unsafe extern "win64" fn replaced(a: u64) -> u64 {
    let original: unsafe extern "win64" fn(u64) -> u64 = unsafe { std::mem::transmute(TEST_ORIGINAL.load(Relaxed)) };
    unsafe { original(a) * 10 }
}

static TEST_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[test]
fn a_hooked_function_still_runs_its_own_code() {
    const CODE: [u8; 9] = [0x48, 0x89, 0xc8, 0x48, 0x83, 0xc0, 0x01, 0x90, 0xc3];
    let at = near_stub(replaced as *const () as usize).unwrap();
    unsafe { std::ptr::copy_nonoverlapping(CODE.as_ptr(), at as *mut u8, CODE.len()) };
    let function: unsafe extern "win64" fn(u64) -> u64 = unsafe { std::mem::transmute(at) };
    assert_eq!(unsafe { function(4) }, 5);
    assert!(!hook(at, &[0x90; 8], replaced as *const () as usize, &TEST_ORIGINAL), "another start is left alone");
    assert!(hook(at, &CODE[..8], replaced as *const () as usize, &TEST_ORIGINAL));
    assert_eq!(unsafe { function(4) }, 50);
}

#[test]
fn every_place_is_found_in_the_game_itself() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    let Some(exe) = std::env::var_os("LEILA_GAME_EXE") else { return };
    let file = std::fs::read(exe).unwrap();
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let header = u32_at(0x3c);
    let sections = u32_at(header + 6) & 0xffff;
    let first = header + 24 + (u32_at(header + 20) & 0xffff);
    let base = u32_at(header + 48) | u32_at(header + 52) << 32;
    let size = u32_at(header + 80);
    let place = unsafe { VirtualAlloc(base as *const _, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_eq!(place, base, "the preferred address is free");
    let put = |rva: usize, from: usize, len: usize| unsafe {
        std::ptr::copy_nonoverlapping(file[from..from + len].as_ptr(), (base + rva) as *mut u8, len);
    };
    put(0, 0, u32_at(header + 84));
    let mut code: Vec<(usize, &[u8])> = Vec::new();
    for i in 0..sections {
        let s = first + i * 40;
        let (len, rva, raw, from) = (u32_at(s + 8), u32_at(s + 12), u32_at(s + 16), u32_at(s + 20));
        put(rva, from, raw.min(len));
        if u32_at(s + 36) as u32 & super::super::SCN_MEM_EXECUTE != 0 {
            code.push((rva, unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }));
        }
    }
    let sites = super::super::resolve_some(&code, size, None);
    println!("{} places, missing {:?}", sites.count(), sites.missing);
    assert!(sites.missing.is_empty());
    unsafe extern "win64" fn nothing() {}
    unsafe extern "win64" fn no_defer(_: u32, _: *const super::super::Closure) {}
    let game = Game { base, size, sites, cheats_update: nothing, defer: no_defer };
    let rva = |at: Option<usize>| at.map(|a| format!("{:x}", a - base));
    println!("vehicles {:x?}", game.find_vehicle_code());
    println!("health {:x?}", game.find_health_code());
    println!("law {:x?}", game.find_law_code());
    println!("wanted {:?} heat {:?}", rva(game.at(Site::WantedSet)), rva(game.at(Site::HeatSet)));
    assert!(game.find_vehicle_code().is_some() && game.find_law_code().is_some());
    let health = game.find_health_code().unwrap();
    assert!(health.blocked.is_some() && health.repair.is_some() && health.armour.is_some());
    let mut start = [0u8; 19];
    assert!(read(game.at(Site::WantedSet).unwrap(), &mut start));
    assert_eq!(start[..12], [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53]);
    assert_eq!(start[12..], [0x48, 0x81, 0xec, 0xd8, 0x01, 0x00, 0x00]);
    let script = unsafe { game.find_script_code() }.unwrap();
    let missing: Vec<_> = USED.iter().filter(|n| !script.functions.contains_key(n)).map(|n| format!("{n:x}")).collect();
    println!("{} script functions, missing {missing:?}, update {:?}", script.functions.len(), rva(script.update));
    println!(
        "stats {} cash {} focus {} speed {} weapons {} parts {} handles {}",
        script.stats, script.cash, script.focus, script.speed, script.weapons, script.parts, script.handles
    );
    assert!(missing.is_empty() && script.update.is_some());
    assert!(script.money && script.stats && script.cash && script.focus && script.speed && script.weapons && script.parts && script.handles);
    assert!(game.is_set_matrix(base + 0x506_e300));
}
