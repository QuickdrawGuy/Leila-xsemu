// Portions derived from gta6master (github.com/oakboat/gta6master).
// Copyright (c) 2026 gta6master contributors. MIT License.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::line::{LARGE, Line, Next, Purse};
use super::{ENTITY_FORWARD_AT, ENTITY_ID_AT, ENTITY_POSITION_AT, FRAMES, GAME, Game, Site, far_jump, near_stub, read, read_u32, read_u64};

type Said = Result<String, String>;

const SEE_LOG: &str = "the game refused it";
const OTHER_BUILD: &str = "not found in this game build";

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn say(text: impl Into<String>) {
    let text = text.into();
    tracing::info!(text, "Leila menu");
    super::tell(text);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Switch {
    KeepStats,
    Stamina,
    Focus,
    Ammo,
    Fuel,
    Tyres,
    Nitro,
    Breath,
    NoRagdoll,
    Invisible,
    PeopleFlee,
}

const SWITCHES: usize = Switch::PeopleFlee as usize + 1;
static SWITCH: [AtomicBool; SWITCHES] = [const { AtomicBool::new(false) }; SWITCHES];
static DENSITY: [AtomicI32; 2] = [const { AtomicI32::new(-1) }; 2];
static INVINCIBLE: AtomicBool = AtomicBool::new(false);
static CAR_TOUGH: AtomicBool = AtomicBool::new(false);
static FAST_RUN: AtomicU32 = AtomicU32::new(0);
static CAR_BOOST: AtomicU32 = AtomicU32::new(0);
static EVERY_FRAME: AtomicBool = AtomicBool::new(false);
static WATCHED: AtomicU64 = AtomicU64::new(0);
static CASH: AtomicI64 = AtomicI64::new(-1);

fn on(switch: Switch) -> bool {
    SWITCH[switch as usize].load(Relaxed)
}

pub(super) fn watch() {
    WATCHED.store(FRAMES.load(Relaxed) + 120, Relaxed);
    static SEARCH: std::sync::Once = std::sync::Once::new();
    if GAME.get().is_some() {
        SEARCH.call_once(|| {
            let _ = std::thread::Builder::new().name("leila-menu".into()).spawn(|| GAME.get().map(super::Game::find_scripts));
        });
    }
}

pub(super) fn watched() -> bool {
    WATCHED.load(Relaxed) > FRAMES.load(Relaxed)
}

pub(super) fn cash() -> Option<i64> {
    Some(CASH.load(Relaxed)).filter(|c| *c >= 0)
}

pub(super) fn waits(frame: u64) -> bool {
    EVERY_FRAME.load(Relaxed)
        || FAST_RUN.load(Relaxed) > 0
        || CAR_BOOST.load(Relaxed) > 0
        || (INVINCIBLE.load(Relaxed) && frame.is_multiple_of(4))
        || (CAR_TOUGH.load(Relaxed) && frame.is_multiple_of(10))
}

pub(super) fn all_off() {
    SWITCH.iter().for_each(|s| s.store(false, Relaxed));
    DENSITY.iter().for_each(|d| d.store(-1, Relaxed));
    INVINCIBLE.store(false, Relaxed);
    CAR_TOUGH.store(false, Relaxed);
    FAST_RUN.store(0, Relaxed);
    CAR_BOOST.store(0, Relaxed);
    held(&JOBS).clear();
    SPEED.store(1.0f32.to_bits(), Relaxed);
}

fn floats<const N: usize>(at: usize) -> Option<[f32; N]> {
    let mut out = [0.0f32; N];
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), N * 4) };
    read(at, bytes).then_some(out)
}

fn vector(at: usize) -> Option<[f32; 3]> {
    floats::<3>(at).filter(|v| v.iter().all(|c| c.is_finite() && c.abs() < 1.0e6))
}

fn pointer(at: usize) -> Option<usize> {
    read_u64(at).map(|p| p as usize).filter(|p| *p > 0x10000)
}

const CELL: f32 = 32.0;

pub(super) fn world_position(entity: usize) -> Option<[f32; 3]> {
    let local = vector(entity + ENTITY_POSITION_AT)?;
    let cell = read_u32(entity + ENTITY_POSITION_AT + 12)?;
    let (x, y) = (cell as i16, (cell >> 16) as i16);
    Some([local[0] + CELL * f32::from(x), local[1] + CELL * f32::from(y), local[2]])
}

fn into_cells(to: [f32; 3]) -> [f32; 4] {
    let cell = |v: f32| (v / CELL).round() as i16;
    let (x, y) = (cell(to[0]), cell(to[1]));
    let packed = u32::from(x as u16) | u32::from(y as u16) << 16;
    [to[0] - CELL * f32::from(x), to[1] - CELL * f32::from(y), to[2], f32::from_bits(packed)]
}

#[derive(Clone, Copy, Debug)]
struct VehicleCode {
    spawn: usize,
    lookup: usize,
    request: usize,
    loaded: usize,
    release: usize,
    from_id: usize,
    last: usize,
    pool: usize,
}

#[derive(Clone, Copy, Debug)]
struct HealthCode {
    blocked: Option<usize>,
    refill: usize,
    repair: Option<usize>,
    armour: Option<(usize, usize, usize)>,
}

#[derive(Clone, Copy, Debug)]
struct LawCode {
    state: usize,
    wanted: usize,
    resolve: usize,
}

impl Game {
    fn inside(&self, at: usize) -> bool {
        (self.base..self.base + self.size).contains(&at)
    }

    fn call_target(&self, at: usize) -> Option<usize> {
        self.branch_target(at, 0xe8)
    }

    fn branch_target(&self, at: usize, opcode: u8) -> Option<usize> {
        let mut code = [0u8; 5];
        if !self.inside(at) || !read(at, &mut code) || code[0] != opcode {
            return None;
        }
        let by = i32::from_le_bytes([code[1], code[2], code[3], code[4]]);
        Some((at + 5).wrapping_add_signed(by as isize)).filter(|t| self.inside(*t))
    }

    fn data_target<const N: usize>(&self, at: usize, code: [u8; N]) -> Option<usize> {
        let mut there = [0u8; N];
        if !read(at, &mut there) || there != code {
            return None;
        }
        let by = read_u32(at + N)? as i32;
        Some((at + N + 4).wrapping_add_signed(by as isize)).filter(|t| self.inside(*t))
    }

    fn cheat_code(&self, number: usize) -> Option<usize> {
        pointer(self.at(Site::CheatTable)? + number * 8).filter(|h| self.inside(*h))
    }

    fn find_vehicle_code(&self) -> Option<VehicleCode> {
        let cheat = self.cheat_code(8)?;
        let mut head = [0u8; 6];
        if !read(cheat, &mut head) || head != [0x48, 0x83, 0xec, 0x28, 0x48, 0xb9] {
            return None;
        }
        let spawn = self.call_target(cheat + 14)?;
        Some(VehicleCode {
            spawn,
            lookup: self.call_target(spawn + 0x22)?,
            request: self.call_target(spawn + 0x81)?,
            loaded: self.call_target(spawn + 0x89)?,
            release: self.call_target(spawn + 0x251)?,
            from_id: self.call_target(spawn + 0x41)?,
            last: self.data_target(spawn + 0x3b, [0x8b, 0x0d])?,
            pool: self.data_target(spawn + 0x5f, [0x48, 0x8b, 0x05])?,
        })
    }

    fn find_health_code(&self) -> Option<HealthCode> {
        let cheat = self.cheat_code(super::CHEAT_HEALTH as usize)?;
        let mut add = [0u8; 2];
        let armour = (|| {
            let of = self.call_target(cheat + 0x132)?;
            let refill = self.call_target(cheat + 0x145)?;
            (read(cheat + 0x13c, &mut add) && add == [0x48, 0x05]).then_some(())?;
            Some((of, read_u32(cheat + 0x13e)? as usize, refill))
        })();
        Some(HealthCode {
            blocked: self.call_target(cheat + 0x19),
            refill: self.call_target(cheat + 0x32)?,
            repair: self.call_target(cheat + 0xc0),
            armour,
        })
    }

    fn find_law_code(&self) -> Option<LawCode> {
        let entry = self.cheat_code(3)?;
        let cheat = self.branch_target(entry, 0xe9).unwrap_or(entry);
        let raise = self.branch_target(cheat + 0x23, 0xe9)?;
        let state = self.call_target(raise + 0x3b)?;
        Some(LawCode { state, wanted: self.call_target(raise + 0x22)?, resolve: self.branch_target(state + 0xe5, 0xe9)? })
    }

    fn vehicle_code(&self) -> Option<&'static VehicleCode> {
        static CODE: OnceLock<Option<VehicleCode>> = OnceLock::new();
        CODE.get_or_init(|| self.find_vehicle_code()).as_ref()
    }

    fn health_code(&self) -> Option<&'static HealthCode> {
        static CODE: OnceLock<Option<HealthCode>> = OnceLock::new();
        CODE.get_or_init(|| self.find_health_code()).as_ref()
    }

    fn law_code(&self) -> Option<&'static LawCode> {
        static CODE: OnceLock<Option<LawCode>> = OnceLock::new();
        CODE.get_or_init(|| self.find_law_code()).as_ref()
    }

    fn player_vehicle(&self) -> Option<usize> {
        pointer(self.at(Site::PlayerVehicle)?)
    }

    unsafe fn law_state(&self, ped: usize) -> Option<usize> {
        const STATE_HANDLE: usize = 0x56f0;
        let code = self.law_code()?;
        let state: unsafe extern "win64" fn(usize, u32) -> usize = unsafe { std::mem::transmute(code.state) };
        let found = unsafe { state(ped, 0) };
        if found > 0x10000 {
            return Some(found);
        }
        let wanted: unsafe extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(code.wanted) };
        let resolve: unsafe extern "win64" fn(u32, u8) -> usize = unsafe { std::mem::transmute(code.resolve) };
        let holder = unsafe { wanted(read_u32(ped + ENTITY_ID_AT)?) };
        let handle = read_u32(Some(holder).filter(|h| *h > 0x10000)? + STATE_HANDLE)?;
        Some(unsafe { resolve(handle, 0) }).filter(|s| *s > 0x10000)
    }

    pub(super) unsafe fn red_level(&self, ped: usize) -> Option<i32> {
        read_u32(unsafe { self.law_state(ped) }? + RED_LEVEL_AT).map(|l| l as i32)
    }

    unsafe fn forget(&self, ped: usize) -> Result<(), String> {
        let set = self.at(Site::WantedSet).ok_or(OTHER_BUILD)?;
        let set: unsafe extern "win64" fn(usize, i32, u32, u32, u32) = unsafe { std::mem::transmute(set) };
        unsafe { set(ped, 0, 1, 1, 1) };
        Ok(())
    }

    unsafe fn clear_red(&self) -> Said {
        let ped = self.ped().ok_or("no player yet")?;
        let set = self.at(Site::HeatSet).ok_or(OTHER_BUILD)?;
        let Some(state) = (unsafe { self.law_state(ped) }) else { return unsafe { self.forget(ped) }.map(|()| "red stars cleared".into()) };
        let set: unsafe extern "win64" fn(usize, i32) = unsafe { std::mem::transmute(set) };
        unsafe { set(state, 0) };
        match read_u32(state + RED_LEVEL_AT) {
            Some(0) | None => Ok("red stars cleared".into()),
            Some(left) => Err(format!("the game kept {left} red stars")),
        }
    }

    unsafe fn refill_player(&self) {
        let (Some(code), Some(ped)) = (self.health_code(), self.ped()) else { return };
        let Some(id) = read_u32(ped + ENTITY_ID_AT) else { return };
        if let Some(blocked) = code.blocked {
            let blocked: unsafe extern "win64" fn(u32) -> u8 = unsafe { std::mem::transmute(blocked) };
            if unsafe { blocked(id) } != 0 {
                return;
            }
        }
        let refill: unsafe extern "win64" fn(usize) = unsafe { std::mem::transmute(code.refill) };
        unsafe { refill(ped) };
        if let Some((of, stat, refill)) = code.armour {
            let of: unsafe extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(of) };
            let refill: unsafe extern "win64" fn(usize) = unsafe { std::mem::transmute(refill) };
            let armour = unsafe { of(id) };
            if armour > 0x10000 {
                unsafe { refill(armour + stat) };
            }
        }
    }

    unsafe fn repair_vehicle(&self) -> Said {
        let repair = self.health_code().and_then(|c| c.repair).ok_or(OTHER_BUILD)?;
        let car = self.player_vehicle().ok_or("you are not in a vehicle")?;
        let repair: unsafe extern "win64" fn(usize) = unsafe { std::mem::transmute(repair) };
        unsafe { repair(car) };
        Ok("vehicle repaired".into())
    }

    fn is_set_matrix(&self, code: usize) -> bool {
        const PLAYER: usize = 0x506_e300;
        const SHARED: usize = 0x1a_5f20;
        if code == self.base + PLAYER {
            return true;
        }
        let mut bytes = [0u8; 0x80];
        self.inside(code)
            && read(code, &mut bytes)
            && (0..=bytes.len() - 5).any(|i| {
                let by = i32::from_le_bytes([bytes[i + 1], bytes[i + 2], bytes[i + 3], bytes[i + 4]]);
                bytes[i] == 0xe8 && (code + i + 5).wrapping_add_signed(by as isize) == self.base + SHARED
            })
    }

    unsafe fn move_entity(&self, entity: usize, to: [f32; 3], rows: Option<[[f32; 3]; 3]>) -> Result<(), String> {
        const SET_MATRIX_SLOT: usize = 46;
        #[repr(C, align(32))]
        struct Matrix([f32; 16]);
        let set = pointer(entity).and_then(|table| pointer(table + SET_MATRIX_SLOT * 8)).ok_or("it could not be read")?;
        if !self.is_set_matrix(set) {
            return Err("this one cannot be moved".into());
        }
        let mut matrix = Matrix(floats::<16>(entity + 0x40).ok_or("it could not be read")?);
        for (i, row) in rows.iter().flatten().enumerate() {
            matrix.0[i * 4..i * 4 + 3].copy_from_slice(row);
        }
        matrix.0[12..].copy_from_slice(&into_cells(to));
        let set: unsafe extern "win64" fn(usize, *const f32, u8, u8, u8) = unsafe { std::mem::transmute(set) };
        unsafe { set(entity, matrix.0.as_ptr(), 1, 1, 1) };
        Ok(())
    }

    unsafe fn flip_vehicle(&self) -> Said {
        let car = self.player_vehicle().ok_or("you are not in a vehicle")?;
        let (Some(m), Some(mut at)) = (floats::<12>(car + 0x40), world_position(car)) else {
            return Err("the vehicle could not be read".into());
        };
        let rows = upright(&m).ok_or("the vehicle could not be read")?;
        at[2] += 1.5;
        unsafe { self.move_entity(car, at, Some(rows)) }?;
        Ok("vehicle back on its wheels".into())
    }

    unsafe fn boost_step(&self, work: &mut Work) {
        let (run, drive) = (FAST_RUN.load(Relaxed), CAR_BOOST.load(Relaxed));
        if run == 0 && drive == 0 || work.settling.is_some() {
            work.moved = None;
            return;
        }
        let car = self.player_vehicle();
        let Some(entity) = car.or_else(|| self.ped()) else { return work.moved = None };
        let Some(now) = world_position(entity) else { return work.moved = None };
        let mut to = now;
        if let Some((last, _)) = work.moved.filter(|(_, e)| *e == entity) {
            let by = [now[0] - last[0], now[1] - last[1], now[2] - last[2]];
            let flat = by[0].hypot(by[1]);
            let (times, moving) = if car.is_some() { (drive, 0.05..3.0) } else { (run, 0.02..1.0) };
            if times > 1 && moving.contains(&flat) {
                (0..3).for_each(|i| to[i] += by[i] * (times - 1) as f32);
                if unsafe { self.move_entity(entity, to, None) }.is_err() {
                    to = now;
                }
            }
        }
        work.moved = Some((to, entity));
    }

    unsafe fn ask_model(&self, code: &VehicleCode, hash: u64) -> Option<([u8; 16], usize)> {
        const NONE: u32 = 0x3f_ffff;
        let lookup: unsafe extern "win64" fn(u64, *mut u32, u32) -> usize = unsafe { std::mem::transmute(code.lookup) };
        let request: unsafe extern "win64" fn(*mut u8, u32) -> *mut u8 = unsafe { std::mem::transmute(code.request) };
        let mut index = NONE;
        let info = unsafe { lookup(hash, &mut index, 0) };
        if !index & NONE == 0 {
            return None;
        }
        let mut handle = [0u8; 16];
        unsafe { request(handle.as_mut_ptr(), index) };
        Some((handle, info))
    }

    unsafe fn release_model(&self, code: &VehicleCode, mut handle: [u8; 16]) {
        let release: unsafe extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(code.release) };
        unsafe { release(handle.as_mut_ptr()) };
    }

    unsafe fn spawn(&self, work: &mut Work, hash: u64, inside: bool, unlocked: bool) -> Said {
        if inside || unlocked {
            self.script_ready()?;
        }
        let code = self.vehicle_code().ok_or(OTHER_BUILD)?;
        self.ped().ok_or("no player yet")?;
        if work.loading.is_some() || work.placing.is_some() {
            return Err("the last vehicle is still on its way".into());
        }
        work.next = None;
        if work.held.is_some_and(|(looked_at, _)| looked_at != hash) {
            unsafe { self.let_go(work) };
        }
        let (handle, info) = unsafe { self.ask_model(code, hash) }.ok_or("this game build has no such vehicle")?;
        work.loading = Some(Loading { handle, info, left: 1800, options: Options { inside, unlocked } });
        Ok("loading the vehicle...".into())
    }

    unsafe fn let_go(&self, work: &mut Work) {
        if let Some((_, old)) = work.held.take()
            && let Some(code) = self.vehicle_code()
        {
            unsafe { self.release_model(code, old) };
        }
    }

    unsafe fn preload(&self, work: &mut Work, hash: u64) {
        const APART: u32 = 4;
        if work.held.is_some_and(|(h, _)| h == hash) {
            work.next = None;
            return;
        }
        unsafe { self.let_go(work) };
        work.next = (hash != 0).then_some((hash, APART));
    }

    unsafe fn preload_step(&self, work: &mut Work) {
        let Some((hash, left)) = work.next else { return };
        if work.loading.is_some() || work.placing.is_some() || work.settling.is_some() || self.ped().is_none() {
            return;
        }
        if left > 0 {
            work.next = Some((hash, left - 1));
            return;
        }
        work.next = None;
        let Some(code) = self.vehicle_code() else { return };
        let start = Instant::now();
        work.held = unsafe { self.ask_model(code, hash) }.map(|(handle, _)| (hash, handle));
        super::slow("the vehicle list", start.elapsed());
    }

    unsafe fn spawn_step(&self, work: &mut Work) {
        let Some(code) = self.vehicle_code() else { return };
        if let Some((left, options)) = work.placing {
            let id = read_u32(code.last).unwrap_or(NO_VEHICLE);
            if id & NO_VEHICLE != NO_VEHICLE {
                work.placing = None;
                self.spawned(work, id, options);
            } else if left <= 1 {
                work.placing = None;
                say("not done: no room for it here; try an open road or field");
            } else {
                work.placing = Some((left - 1, options));
            }
            return;
        }
        let Some(mut loading) = work.loading.take() else { return };
        let loaded: unsafe extern "win64" fn(*mut u8) -> u8 = unsafe { std::mem::transmute(code.loaded) };
        if unsafe { loaded(loading.handle.as_mut_ptr()) } == 0 {
            loading.left -= 1;
            if loading.left > 0 {
                work.loading = Some(loading);
            } else {
                unsafe { self.release_model(code, loading.handle) };
                say("not done: the vehicle did not load in time");
            }
            return;
        }
        let said = unsafe { self.place(work, code, &loading) };
        unsafe { self.release_model(code, loading.handle) };
        if let Err(why) = said {
            say(format!("not done: {why}"));
        }
    }

    unsafe fn place(&self, work: &mut Work, code: &VehicleCode, loading: &Loading) -> Result<(), String> {
        let ped = self.ped().ok_or("no player yet")?;
        if let Some(pool) = pointer(code.pool)
            && let (Some(size), Some(used)) = (read_u32(pool + 0xc), read_u32(pool + 0x10))
            && size.wrapping_sub(used) < 5
        {
            return Err("there are too many vehicles around; drive a little further".into());
        }
        let bounds = (loading.info > 0x10000).then(|| Some((vector(loading.info + 0x30)?, vector(loading.info + 0x40)?))).flatten();
        let (ahead, lift) = room_for(bounds);
        let (Some(forward), Some(position)) = (floats::<4>(ped + ENTITY_FORWARD_AT), floats::<4>(ped + ENTITY_POSITION_AT)) else {
            return Err("no player yet".into());
        };
        work.below = bounds.map_or(0.5, |(low, _)| if low[2] < 0.0 { -low[2] } else { 0.5 });
        work.ground = world_position(ped).map(|p| p[2] - 1.0);
        let flat = forward[0].hypot(forward[1]);
        let mut aimed = forward;
        if flat > 0.01 {
            let by = ahead / 10.0 / flat;
            aimed = [forward[0] * by, forward[1] * by, 0.0, forward[3]];
        }
        let raised = [position[0], position[1], position[2] + lift, position[3]];
        let last = code.last as *mut u32;
        let put = |forward: &[f32; 4], position: &[f32; 4]| unsafe {
            ((ped + ENTITY_FORWARD_AT) as *mut [f32; 4]).write_unaligned(*forward);
            ((ped + ENTITY_POSITION_AT) as *mut [f32; 4]).write_unaligned(*position);
        };
        let spawn: unsafe extern "win64" fn(u64) = unsafe { std::mem::transmute(code.spawn) };
        unsafe { last.write_volatile(last.read_volatile() | NO_VEHICLE) };
        put(&aimed, &raised);
        unsafe { spawn(work.hash) };
        put(&forward, &position);
        let id = unsafe { last.read_volatile() };
        if id & NO_VEHICLE != NO_VEHICLE {
            self.spawned(work, id, loading.options);
        } else {
            work.placing = Some((240, loading.options));
        }
        Ok(())
    }

    fn spawned(&self, work: &mut Work, id: u32, options: Options) {
        work.settling = Some(Settling { id, frames: 0, height: 0.0 });
        if options.inside || options.unlocked {
            *held(&SPAWNED) = Some((id, options));
        }
        say("vehicle spawned in front of you");
    }

    unsafe fn vehicle_by_id(&self, id: u32) -> Option<usize> {
        let find: unsafe extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(self.vehicle_code()?.from_id) };
        Some(unsafe { find(id) }).filter(|v| *v > 0x10000)
    }

    unsafe fn settle_step(&self, work: &mut Work) {
        let Some(mut settling) = work.settling.take() else { return };
        settling.frames += 1;
        let Some(car) = (unsafe { self.vehicle_by_id(settling.id) }) else { return };
        let Some(now) = world_position(car) else { return };
        if self.player_vehicle() == Some(car) {
            return;
        }
        if settling.frames == 2 {
            settling.height = now[2];
            let _ = unsafe { self.move_entity(car, now, None) };
        }
        if settling.frames < 14 {
            work.settling = Some(settling);
            return;
        }
        let Some(ground) = work.ground else { return };
        let rest = ground + work.below;
        if now[2] >= settling.height - 0.2 && now[2] >= rest + 0.7 {
            let _ = unsafe { self.move_entity(car, [now[0], now[1], rest + 0.3], None) };
        }
    }

    pub(super) unsafe fn feature(&self, asked: Feature) -> Said {
        let mut work = held(&WORK);
        let state = |name: &str, on: bool| Ok(format!("{name}: {}", if on { "on" } else { "off" }));
        match asked {
            Feature::ClearRed => unsafe { self.clear_red() },
            Feature::ClearAll => {
                unsafe { self.set_wanted(0) }?;
                unsafe { self.clear_red() }?;
                unsafe { self.forget(self.ped().ok_or("no player yet")?) }?;
                Ok("wanted level cleared".into())
            }
            Feature::Invincible(on) => {
                self.health_code().ok_or(OTHER_BUILD)?;
                INVINCIBLE.store(on, Relaxed);
                state("invincible", on)
            }
            Feature::CarIndestructible(on) => {
                self.health_code().and_then(|c| c.repair).ok_or(OTHER_BUILD)?;
                CAR_TOUGH.store(on, Relaxed);
                state("indestructible vehicle", on)
            }
            Feature::RepairVehicle => unsafe { self.repair_vehicle() },
            Feature::FlipVehicle => unsafe { self.flip_vehicle() },
            Feature::FastRun(times) => {
                FAST_RUN.store(times, Relaxed);
                Ok(if times > 1 { format!("fast run: x{times}") } else { "fast run: off".into() })
            }
            Feature::CarBoost(times) => {
                CAR_BOOST.store(times, Relaxed);
                Ok(if times > 1 { format!("speed boost: x{times}") } else { "speed boost: off".into() })
            }
            Feature::Spawn { hash, inside, unlocked } => {
                let said = unsafe { self.spawn(&mut work, hash, inside, unlocked) }?;
                work.hash = hash;
                Ok(said)
            }
            Feature::Preload(hash) => {
                unsafe { self.preload(&mut work, hash) };
                Ok(String::new())
            }
            Feature::Switch(switch, false) if SCRIPT_CODE.get().is_none() => {
                SWITCH[switch as usize].store(false, Relaxed);
                Ok("off".into())
            }
            Feature::Teleport(to) if to.iter().any(|v| !v.is_finite() || v.abs() > 20000.0) => Err("that spot is off the map".into()),
            Feature::AddCash(dollars) if !(1..=10_000_000).contains(&dollars) => Err("no such amount".into()),
            script => {
                self.script_ready()?;
                held(&JOBS).join(Instant::now(), script, Feature::replaces);
                Ok("asked the game...".into())
            }
        }
    }

    pub(super) unsafe fn feature_step(&self, frame: u64) {
        let mut work = held(&WORK);
        unsafe {
            self.spawn_step(&mut work);
            self.settle_step(&mut work);
            self.boost_step(&mut work);
            self.preload_step(&mut work);
        }
        let busy = work.loading.is_some() || work.placing.is_some() || work.settling.is_some() || work.next.is_some();
        EVERY_FRAME.store(busy, Relaxed);
        drop(work);
        if INVINCIBLE.load(Relaxed) && frame.is_multiple_of(4) {
            unsafe { self.refill_player() };
        }
        if CAR_TOUGH.load(Relaxed) && frame.is_multiple_of(10) {
            static LAST: Mutex<Option<Instant>> = Mutex::new(None);
            let mut last = held(&LAST);
            if repair_due(*last, Instant::now()) && unsafe { self.repair_vehicle() }.is_ok() {
                *last = Some(Instant::now());
            }
        }
    }

    pub(super) fn guard_wanted(&self) {
        static DONE: AtomicBool = AtomicBool::new(false);
        if DONE.swap(true, Relaxed) {
            return;
        }
        const WANTED: [u8; 19] =
            [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xd8, 0x01, 0x00, 0x00];
        const HEAT: [u8; 15] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0xb1, 0x24, 0xb2, 0x00, 0x00, 0x89, 0xd3];
        if let Some(at) = self.at(Site::WantedSet) {
            hook(at, &WANTED, wanted_hook as *const () as usize, &WANTED_ORIGINAL);
        }
        if let Some(at) = self.at(Site::HeatSet) {
            hook(at, &HEAT, heat_hook as *const () as usize, &HEAT_ORIGINAL);
        }
    }
}

fn repair_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1))
}

const RED_LEVEL_AT: usize = 0xb224;
const NO_VEHICLE: u32 = 0x1_ffff;

fn upright(m: &[f32; 12]) -> Option<[[f32; 3]; 3]> {
    let (mut x, mut y) = (m[4], m[5]);
    if x.hypot(y) < 0.01 {
        (x, y) = (m[1], -m[0]);
    }
    let length = x.hypot(y);
    if !(length >= 0.01) {
        return None;
    }
    let (x, y) = (x / length, y / length);
    Some([[y, -x, 0.0], [x, y, 0.0], [0.0, 0.0, 1.0]])
}

fn room_for(bounds: Option<([f32; 3], [f32; 3])>) -> (f32, f32) {
    let Some((low, high)) = bounds else { return (10.0, 0.0) };
    let (length, width) = (high[1] - low[1], high[0] - low[0]);
    if !(0.5..200.0).contains(&length) || !(0.3..200.0).contains(&width) {
        return (10.0, 0.0);
    }
    ((length.max(width) / 2.0 + 3.5).clamp(5.0, 70.0), (-low[2] - 1.5).clamp(0.0, 15.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feature {
    ClearRed,
    ClearAll,
    Invincible(bool),
    CarIndestructible(bool),
    RepairVehicle,
    FlipVehicle,
    FastRun(u32),
    CarBoost(u32),
    Spawn { hash: u64, inside: bool, unlocked: bool },
    Preload(u64),
    Teleport([f32; 3]),
    TeleportForward(i32),
    TeleportWaypoint,
    TeleportUndo,
    MaxStats(usize),
    AddCash(i64),
    Switch(Switch, bool),
    GameSpeed(i32),
    GiveWeapon(u32, u32),
    RefillAmmo,
    RemoveTracker,
    UnlockCar,
    Refuel,
    WashCar,
    CleanPlayer,
    ClearArea(i32),
    PutOutFires(i32),
    Density(usize, i32),
    Gravity(u32),
}

impl Feature {
    pub(super) fn replaces(&self, old: &Feature) -> bool {
        use Feature as F;
        let jump = |f: &F| matches!(f, F::Teleport(_) | F::TeleportForward(_) | F::TeleportWaypoint | F::TeleportUndo);
        match (self, old) {
            (F::AddCash(_), _) => false,
            (F::Switch(new, _), F::Switch(old, _)) => new == old,
            (F::Density(new, _), F::Density(old, _)) => new == old,
            (F::Invincible(_), F::Invincible(_))
            | (F::CarIndestructible(_), F::CarIndestructible(_))
            | (F::FastRun(_), F::FastRun(_))
            | (F::CarBoost(_), F::CarBoost(_))
            | (F::GameSpeed(_), F::GameSpeed(_))
            | (F::Gravity(_), F::Gravity(_))
            | (F::Spawn { .. }, F::Spawn { .. })
            | (F::Preload(_), F::Preload(_)) => true,
            (new, old) => new == old || jump(new) && jump(old),
        }
    }

    pub(super) fn stays(&self) -> bool {
        use Feature as F;
        matches!(
            self,
            F::Switch(..)
                | F::Density(..)
                | F::Invincible(_)
                | F::CarIndestructible(_)
                | F::FastRun(_)
                | F::CarBoost(_)
                | F::GameSpeed(_)
                | F::Gravity(_)
                | F::Preload(_)
        )
    }
}

#[derive(Clone, Copy)]
struct Options {
    inside: bool,
    unlocked: bool,
}

struct Loading {
    handle: [u8; 16],
    info: usize,
    left: u32,
    options: Options,
}

struct Settling {
    id: u32,
    frames: u32,
    height: f32,
}

struct Work {
    hash: u64,
    loading: Option<Loading>,
    placing: Option<(u32, Options)>,
    settling: Option<Settling>,
    held: Option<(u64, [u8; 16])>,
    next: Option<(u64, u32)>,
    moved: Option<([f32; 3], usize)>,
    below: f32,
    ground: Option<f32>,
}

static WORK: Mutex<Work> = Mutex::new(Work {
    hash: 0,
    loading: None,
    placing: None,
    settling: None,
    held: None,
    next: None,
    moved: None,
    below: 0.5,
    ground: None,
});
static SPAWNED: Mutex<Option<(u32, Options)>> = Mutex::new(None);
static JOBS: Mutex<Line<Feature>> = Mutex::new(Line::new());

fn write_code(at: usize, code: &[u8]) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
        THREAD_SUSPEND_RESUME,
    };
    #[repr(align(16))]
    struct Aligned(CONTEXT);
    let mut threads = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let (process, me) = (GetCurrentProcessId(), GetCurrentThreadId());
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry);
        while more != 0 {
            if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
                let thread = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    threads.push((thread, false));
                }
            }
            more = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        let mut old = 0;
        let mut written = false;
        if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) != 0 {
            let mut context: Aligned = std::mem::zeroed();
            for _ in 0..50 {
                let mut busy = false;
                for (thread, stopped) in &mut threads {
                    *stopped = SuspendThread(*thread) != u32::MAX;
                    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                    if *stopped && GetThreadContext(*thread, &mut context.0) != 0 {
                        let rip = context.0.Rip as usize;
                        busy |= rip > at && rip < at + code.len();
                    }
                }
                if !busy {
                    std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
                    FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
                    written = true;
                }
                for (thread, stopped) in &threads {
                    if *stopped {
                        ResumeThread(*thread);
                    }
                }
                if written {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            VirtualProtect(at as *const _, code.len(), old, &mut old);
        }
        threads.iter().for_each(|(thread, _)| {
            CloseHandle(*thread);
        });
        written
    }
}

fn hook(at: usize, start: &[u8], to: usize, original: &AtomicUsize) -> bool {
    let mut there = vec![0u8; start.len()];
    if !read(at, &mut there) || there != start {
        return false;
    }
    let Some(stub) = near_stub(at) else { return false };
    let Some(distance) = super::call_distance(at, stub) else { return false };
    let mut code = far_jump(to).to_vec();
    code.resize(32, 0xcc);
    code.extend_from_slice(start);
    code.extend_from_slice(&far_jump(at + start.len()));
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        FlushInstructionCache(GetCurrentProcess(), stub as *const _, code.len());
    }
    original.store(stub + 32, Relaxed);
    let mut jump = vec![0xe9];
    jump.extend_from_slice(&distance);
    let done = write_code(at, &jump);
    tracing::info!(done, "Leila menu: hook");
    done
}

static WANTED_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HEAT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FOCUS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static UPDATE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

unsafe extern "win64" fn wanted_hook(ped: usize, level: i32, a: usize, b: usize, c: usize, d: usize) -> usize {
    if level > 0 && super::NEVER_WANTED.load(Relaxed) && GAME.get().and_then(Game::ped) == Some(ped) {
        return 0;
    }
    let original: unsafe extern "win64" fn(usize, i32, usize, usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(WANTED_ORIGINAL.load(Relaxed)) };
    unsafe { original(ped, level, a, b, c, d) }
}

unsafe extern "win64" fn heat_hook(state: usize, level: i32, a: usize, b: usize) -> usize {
    if level > 0 && super::NEVER_WANTED.load(Relaxed) {
        return 0;
    }
    let original: unsafe extern "win64" fn(usize, i32, usize, usize) -> usize =
        unsafe { std::mem::transmute(HEAT_ORIGINAL.load(Relaxed)) };
    unsafe { original(state, level, a, b) }
}

#[repr(C, align(16))]
struct Context {
    args: *mut u64,
    back: *mut u64,
    count: i32,
    reserved: u32,
    unused: u64,
    argv: [u64; 32],
    backv: [u64; 4],
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Entity {
    low: u64,
    high: u64,
}

impl Entity {
    fn some(self) -> Option<Entity> {
        (self != Entity::default()).then_some(self)
    }
}

struct Call(Context);

impl Call {
    fn new() -> Call {
        Call(Context {
            args: std::ptr::null_mut(),
            back: std::ptr::null_mut(),
            count: 0,
            reserved: 0,
            unused: 0,
            argv: [0; 32],
            backv: [0; 4],
        })
    }

    fn raw(mut self, value: u64) -> Call {
        self.0.argv[self.0.count as usize] = value;
        self.0.count += 1;
        self
    }

    fn u(self, value: u32) -> Call {
        self.raw(u64::from(value))
    }

    fn f(self, value: f32) -> Call {
        self.raw(u64::from(value.to_bits()))
    }

    fn e(self, entity: Entity) -> Call {
        self.raw(entity.low).raw(entity.high)
    }

    fn v(self, v: [f32; 3]) -> Call {
        self.raw(u64::from(v[0].to_bits()) | u64::from(v[1].to_bits()) << 32).raw(u64::from(v[2].to_bits()))
    }

    fn run(mut self, name: u64) -> Option<Returned> {
        let at = *SCRIPT_CODE.get()?.functions.get(&name)?;
        self.0.args = self.0.argv.as_mut_ptr();
        self.0.back = self.0.backv.as_mut_ptr();
        let function: unsafe extern "win64" fn(*mut Context) = unsafe { std::mem::transmute(at) };
        unsafe { function(&mut self.0) };
        Some(Returned(self.0.backv))
    }
}

struct Returned([u64; 4]);

impl Returned {
    fn yes(&self) -> bool {
        self.0[0] & 0xff != 0
    }

    fn float(&self) -> Option<f32> {
        Some(f32::from_bits(self.0[0] as u32)).filter(|f| f.is_finite())
    }

    fn entity(&self) -> Option<Entity> {
        Entity { low: self.0[0], high: self.0[1] }.some()
    }

    fn vector(&self) -> Option<[f32; 3]> {
        let v = [self.0[0] as u32, (self.0[0] >> 32) as u32, self.0[1] as u32].map(f32::from_bits);
        v.iter().all(|c| c.is_finite()).then_some(v)
    }
}

fn is_true(call: Call, name: u64) -> bool {
    call.run(name).is_some_and(|r| r.yes())
}

fn did(call: Call, name: u64, said: &str) -> Said {
    call.run(name).map(|_| said.to_owned()).ok_or_else(|| SEE_LOG.to_owned())
}

const RANK_SET: u64 = 0xc944_1974_e6fa_0bd7;
const STAT_SET: u64 = 0x6a19_a111_5b22_0a20;
const PLAYER_PED: u64 = 0x2dfe_46c8_d8a0_daa1;
const EXISTS: u64 = 0xd1f0_e988_2bd4_2914;
const VEHICLE_IN: u64 = 0xe5d1_5782_9f6b_52fe;
const COORDS: u64 = 0x6c66_0bb2_5792_a0f9;
const TIME_SCALE: u64 = 0xaf7a_b7a9_697d_509f;
const REFILL_AMMO: u64 = 0x543f_aa0b_f5d5_4848;
const WEAPON_VALID: u64 = 0xa30c_cb4c_6c83_8ee9;
const HAS_WEAPON: u64 = 0x770b_d743_7213_4fd0;
const DOORS_LOCKED: u64 = 0xf8a2_aa26_6908_7595;
const FUEL: u64 = 0x27af_2b2c_b362_ac7b;
const TYRES_CAN_BURST: u64 = 0xcaef_901a_142f_5b16;
const PART_ADD: u64 = 0xf8d9_720a_b963_3c40;
const PART_REMOVE: u64 = 0xbaf4_5734_dd93_7c4e;
const NITRO_FILL: u64 = 0xf860_8bd9_6bb7_a1e7;
const CLEAR_AREA: u64 = 0x1588_2a4e_c477_d569;
const STOP_FIRE: u64 = 0x42bd_e8f7_24c7_0db8;
const CARS_MOVING: u64 = 0x03d8_4ecc_9f9c_8b14;
const CARS_RANDOM: u64 = 0x6f1e_15f3_e06e_2bbb;
const CARS_PARKED: u64 = 0xc729_e2b5_0120_5689;
const PEOPLE_WALKING: u64 = 0x20e1_0293_d13a_dd21;
const PEOPLE_PLACED: u64 = 0x5e3f_c767_85aa_9ebc;
const MAX_STAMINA: u64 = 0x49ec_11aa_34bd_501d;
const RESTORE_STAMINA: u64 = 0x7640_5de0_98a9_7f2f;
const INFINITE_AMMO: u64 = 0x4943_58be_0455_e1f9;
const UNDERWATER_TIME: u64 = 0xd726_1add_945b_d73a;
const CAN_RAGDOLL: u64 = 0xa95a_b1d5_4ed7_c88f;
const VISIBLE: u64 = 0x37b2_7ed0_e86b_4b03;
const PEOPLE_FLEE: u64 = 0xd0e2_14f5_2a3e_6759;
const CLEAN_BLOOD: u64 = 0x5a5b_a7e8_701d_d98a;
const CLEAN_WET: u64 = 0x255b_c181_638d_f889;
const SET_INTO_VEHICLE: u64 = 0xee3a_097b_6582_f6eb;
const HOTWIRE_A: u64 = 0xe0ef_4ffb_6a7c_23c7;
const HOTWIRE_B: u64 = 0xef71_85cf_3b34_c7c6;
const WAYPOINT_SET: u64 = 0x3954_a11b_dfd4_e440;
const WAYPOINT_COORDS: u64 = 0x3c08_78c4_d64c_f2f8;
const FORWARD: u64 = 0xa44f_6468_dbed_263f;
const SET_COORDS: u64 = 0x53e2_5c7a_dc65_ccae;
const SET_COORDS_HEADING: u64 = 0xa3df_0fc3_f6e7_1ca9;
const HEADING: u64 = 0x91d0_aaf8_3dcf_226a;
const GROUND_Z: u64 = 0x9ce6_1954_d5d6_3565;
const COLLISION_REQUEST: u64 = 0xaf2e_76b0_7c57_28e9;
const COLLISION_READY: u64 = 0xec63_ba54_9404_23b9;
const FOCUS_AT: u64 = 0x99ba_bf1d_da09_1077;
const FOCUS_CLEAR: u64 = 0x1b6c_1041_7933_5083;
const DIRT_LEVEL: u64 = 0x116e_a2f5_8a73_cb9f;
const GRAVITY_LEVEL: u64 = 0x469b_4d71_49a5_cd26;

const USED: [u64; 48] = [
    RANK_SET, STAT_SET, PLAYER_PED, EXISTS, VEHICLE_IN, COORDS, TIME_SCALE, REFILL_AMMO, WEAPON_VALID, HAS_WEAPON, DOORS_LOCKED, FUEL,
    TYRES_CAN_BURST, PART_ADD, PART_REMOVE, NITRO_FILL, CLEAR_AREA, STOP_FIRE, CARS_MOVING, CARS_RANDOM, CARS_PARKED, PEOPLE_WALKING,
    PEOPLE_PLACED, MAX_STAMINA, RESTORE_STAMINA, INFINITE_AMMO, UNDERWATER_TIME, CAN_RAGDOLL, VISIBLE, PEOPLE_FLEE, CLEAN_BLOOD,
    CLEAN_WET, SET_INTO_VEHICLE, HOTWIRE_A, HOTWIRE_B, WAYPOINT_SET, WAYPOINT_COORDS, FORWARD, SET_COORDS, SET_COORDS_HEADING, HEADING,
    GROUND_Z, COLLISION_REQUEST, COLLISION_READY, FOCUS_AT, FOCUS_CLEAR, DIRT_LEVEL, GRAVITY_LEVEL,
];

const IMAGE_SIZE: usize = 0x0b06_d000;
const INVENTORY_OWNER: usize = 0x02ed_e700;
const BALANCE: usize = 0x00b1_ef00;
const GRANT: usize = 0x01bd_fab0;
const MONEY: (usize, [u8; 18]) =
    (0x00b7_caa0, [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x85, 0xc9, 0x74, 0x51, 0x48, 0x89, 0xce, 0xe8, 0x6c, 0x00]);
const REWARD_TABLE: usize = 0x0670_ed20;
const NO_TRANSACTION: usize = 0x0ab3_cd80;
const FOCUS_APPLY: (usize, [u8; 25]) = (
    0x008d_c650,
    [
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x30, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20,
        0xc5, 0xf8, 0x57, 0xc0,
    ],
);
const FOCUS_NEGATIVE: (usize, [u8; 22]) = (
    0x008d_c6d6,
    [0xff, 0xc8, 0x0f, 0x98, 0xc1, 0xc5, 0xf8, 0x2e, 0xf0, 0x0f, 0x93, 0xc2, 0x08, 0xca, 0x75, 0xda, 0x89, 0xc0, 0xc5, 0xc0, 0x57, 0xff],
);
const FOCUS_TABLE: usize = 0x062f_8ca0;
const FOCUS_CALLBACK: usize = 0x05b5_ab80;
const TIMER_UPDATE: (usize, [u8; 26]) = (
    0x0222_6040,
    [
        0x45, 0x84, 0xc9, 0x74, 0x51, 0xc5, 0xfa, 0x10, 0x1d, 0x73, 0x3e, 0xf3, 0x03, 0x80, 0x3d, 0x6c, 0xdc, 0x22, 0x05, 0x00, 0xc5,
        0xe2, 0x5d, 0xc1, 0x74, 0x42,
    ],
);
const TIMER_UNCLAMPED: (usize, [u8; 6]) = (0x0222_6096, [0xc5, 0xea, 0x59, 0xc1, 0xeb, 0x17]);
const TIMER_CALL: (usize, [u8; 35]) = (
    0x0222_673b,
    [
        0x8b, 0x05, 0xff, 0x87, 0x99, 0x08, 0x48, 0x8d, 0x0d, 0xf8, 0x87, 0x99, 0x08, 0xc5, 0xf8, 0x28, 0xcf, 0xc5, 0x78, 0x29, 0xc2,
        0x41, 0xb1, 0x01, 0x89, 0x05, 0xef, 0x87, 0x99, 0x08, 0xe8, 0xe2, 0xf8, 0xff, 0xff,
    ],
);
const TIMER_MAX_STEP: usize = 0x0615_9ec0;
const TIMER_CLAMP_MODE: usize = 0x0745_3cc0;
const GAME_TIMERS: [usize; 4] = [0x0ab5_d010, 0x0abb_ef40, 0x074f_a558, 0x0856_c6b4];
const ENTITY_OF: usize = 0x007b_a630;
const PED_OF: usize = 0x0526_e340;
const HANDLE_OF: usize = 0x002a_6520;
const PARTS_OF: usize = 0x04e6_81d0;
const PART_IN_SLOT: usize = 0x0124_4dc0;
const WEAPONS_OF: usize = 0x004d_d470;
const WEAPON_REQUEST: usize = 0x02ee_4c60;
const WAYPOINT_FLAG: usize = 0x076c_ff60;
const WAYPOINT_AT: usize = 0x076c_ff70;
const UPDATE_START: &str = "41 57 41 56 56 57 55 53 48 83 EC 28 48 8D B1 10 07 00 00";

#[derive(Debug, Default)]
struct ScriptCode {
    functions: HashMap<u64, usize>,
    update: Option<usize>,
    stats: bool,
    cash: bool,
    money: bool,
    focus: bool,
    speed: bool,
    weapons: bool,
    parts: bool,
    handles: bool,
}

static SCRIPT_CODE: OnceLock<ScriptCode> = OnceLock::new();

fn stub_name(code: &[u8], text: &[u8], at: usize) -> Option<u64> {
    let scan = &code[..code.len().min(64)];
    let i = scan.windows(4).take(scan.len().saturating_sub(10)).position(|w| w == [0x83, 0x79, 0x10, 0x00])?;
    let end = scan.len().min(i + 16);
    let target = (i + 4..end.saturating_sub(1)).find_map(|j| match scan[j..] {
        [0x78, by, ..] => (at + j + 2).checked_add_signed(isize::from(by as i8)),
        [0x0f, 0x88, a, b, c, d, ..] => (at + j + 6).checked_add_signed(i32::from_le_bytes([a, b, c, d]) as isize),
        _ => None,
    })?;
    let error = text.get(target..target + 16)?;
    let j = (0..16).find(|&j| {
        let load = text.get(target + j..target + j + 10);
        load.is_some_and(|l| l[0] == 0x48 && (0xb8..=0xbf).contains(&l[1])) && j < error.len()
    })?;
    let name = u64::from_le_bytes(text[target + j + 2..target + j + 10].try_into().ok()?);
    (name != 0).then_some(name)
}

impl Game {
    fn is<const N: usize>(&self, (rva, bytes): (usize, [u8; N])) -> bool {
        self.function((rva, bytes)).is_some()
    }

    fn header(&self) -> Option<usize> {
        Some(self.base + read_u32(self.base + 0x3c)? as usize)
    }

    unsafe fn slice(&self, rva: usize, len: usize) -> Option<&'static [u8]> {
        (rva + len <= self.size).then(|| unsafe { std::slice::from_raw_parts((self.base + rva) as *const u8, len) })
    }

    unsafe fn find_script_code(&self) -> Option<ScriptCode> {
        if self.size != IMAGE_SIZE {
            return None;
        }
        let header = self.header()?;
        let sections = read_u32(header + 6)? & 0xffff;
        let first = header + 24 + (read_u32(header + 20)? & 0xffff) as usize;
        let (text_at, text) = (0..sections as usize).find_map(|i| {
            let mut name = [0u8; 5];
            let section = first + i * 40;
            (read(section, &mut name) && &name == b".text").then_some(())?;
            let (size, rva) = (read_u32(section + 8)? as usize, read_u32(section + 12)? as usize);
            Some((rva, unsafe { self.slice(rva, size) }?))
        })?;
        let (table, bytes) = (read_u32(header + 24 + 112 + 3 * 8)? as usize, read_u32(header + 24 + 116 + 3 * 8)? as usize);
        let (entries, _) = unsafe { self.slice(table, bytes) }?.as_chunks::<12>();
        let word = |e: &[u8; 12], at: usize| u32::from_le_bytes([e[at], e[at + 1], e[at + 2], e[at + 3]]) as usize;
        let mut functions = HashMap::new();
        for entry in entries {
            let (start, end) = (word(entry, 0), word(entry, 4));
            if start < text_at || end <= start || end > text_at + text.len() {
                continue;
            }
            let at = start - text_at;
            if let Some(name) = stub_name(&text[at..end - text_at], text, at) {
                functions.entry(name).or_insert(self.base + start);
            }
        }
        let starts = |rva: usize| {
            entries.binary_search_by_key(&rva, |e| word(e, 0)).is_ok()
                || unsafe { self.slice(rva - 1, 1) }.is_some_and(|b| b[0] == 0xcc)
        };
        let update = super::Pattern::parse(UPDATE_START)?.find(text, 2);
        let owner = self.data_target(self.base + INVENTORY_OWNER, [0x48, 0x8b, 0x05]) == self.at(Site::PlayerPed);
        let has = |names: &[u64]| names.iter().all(|n| functions.contains_key(n));
        Some(ScriptCode {
            update: (update.len() == 1).then(|| self.base + text_at + update[0]),
            stats: has(&[RANK_SET, STAT_SET]),
            cash: owner && starts(BALANCE) && starts(GRANT) && pointer(self.base + REWARD_TABLE).is_some_and(|t| self.inside(t)),
            money: self.is(MONEY),
            focus: self.is(FOCUS_APPLY) && self.is(FOCUS_NEGATIVE),
            speed: self.is(TIMER_UPDATE) && self.is(TIMER_UNCLAMPED) && self.is(TIMER_CALL),
            weapons: starts(PED_OF) && starts(WEAPONS_OF) && starts(WEAPON_REQUEST),
            parts: starts(ENTITY_OF) && starts(PARTS_OF) && starts(PART_IN_SLOT),
            handles: starts(HANDLE_OF),
            functions,
        })
    }

    pub(super) fn find_scripts(&self) {
        static SEARCH: std::sync::Once = std::sync::Once::new();
        SEARCH.call_once(|| {
            let start = Instant::now();
            let Some(code) = (unsafe { self.find_script_code() }) else { return };
            tracing::info!(
                functions = code.functions.len(),
                missing = USED.iter().filter(|n| !code.functions.contains_key(n)).count(),
                stats = code.stats,
                cash = code.cash,
                money = code.money,
                focus = code.focus,
                speed = code.speed,
                weapons = code.weapons,
                parts = code.parts,
                ms = start.elapsed().as_millis() as u64,
                "Leila menu: script functions"
            );
            let _ = SCRIPT_CODE.set(code);
        });
    }

    fn script_ready(&self) -> Result<(), String> {
        static STATE: Mutex<Option<bool>> = Mutex::new(None);
        let mut state = held(&STATE);
        let ready = *state.get_or_insert_with(|| {
            self.find_scripts();
            const START: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28];
            SCRIPT_CODE
                .get()
                .and_then(|code| code.update)
                .is_some_and(|at| hook(at, &START, update_hook as *const () as usize, &UPDATE_ORIGINAL))
        });
        if ready { Ok(()) } else { Err(OTHER_BUILD.into()) }
    }

    pub(super) fn waypoint(&self) -> Option<[f32; 3]> {
        if self.size != IMAGE_SIZE || read_u32(self.base + WAYPOINT_FLAG)? == 0 {
            return None;
        }
        vector(self.base + WAYPOINT_AT).filter(|v| v[0].abs() > 1.0 || v[1].abs() > 1.0)
    }
}

static SCRIPT_BROKEN: AtomicBool = AtomicBool::new(false);

unsafe extern "win64" fn update_hook(threads: usize) {
    let original: unsafe extern "win64" fn(usize) = unsafe { std::mem::transmute(UPDATE_ORIGINAL.load(Relaxed)) };
    unsafe { original(threads) };
    let Some(game) = GAME.get() else { return };
    if SCRIPT_BROKEN.load(Relaxed) {
        return;
    }
    let start = Instant::now();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| held(&SCRIPT).step(game))).is_err() {
        SCRIPT_BROKEN.store(true, Relaxed);
        tracing::warn!("Leila menu: its work in the game's scripts failed once; nothing more is done there");
    }
    super::slow("the scripts", start.elapsed());
}

static SPEED: AtomicU32 = AtomicU32::new(0x3f80_0000);
static GRAVITY: AtomicU32 = AtomicU32::new(0);
static TIMER_NORMAL: AtomicUsize = AtomicUsize::new(0);
static TIMER_FAST: AtomicUsize = AtomicUsize::new(0);
static FAST_STEP: AtomicU32 = AtomicU32::new(0);

unsafe extern "win64" fn timer_hook(timer: usize, delta: f32, scale: f32, clamp: u8) {
    let speed = f32::from_bits(SPEED.load(Relaxed));
    let fast = speed > 1.0 && GAME.get().is_some_and(|g| GAME_TIMERS.iter().any(|t| g.base + t == timer));
    let (to, scale) = if fast { (&TIMER_FAST, scale * speed) } else { (&TIMER_NORMAL, scale) };
    let original: unsafe extern "win64" fn(usize, f32, f32, u8) = unsafe { std::mem::transmute(to.load(Relaxed)) };
    unsafe { original(timer, delta, scale, clamp) };
}

fn timer_start(base: usize, max_step: usize) -> Vec<u8> {
    let mut code = vec![0x45, 0x84, 0xc9, 0x75, 0x0e];
    code.extend_from_slice(&far_jump(base + TIMER_UNCLAMPED.0));
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&(max_step as u64).to_le_bytes());
    code.extend_from_slice(&[0xc5, 0xfa, 0x10, 0x18, 0x48, 0xb8]);
    code.extend_from_slice(&((base + TIMER_CLAMP_MODE) as u64).to_le_bytes());
    code.extend_from_slice(&[0x80, 0x38, 0x00]);
    code.extend_from_slice(&far_jump(base + TIMER_UPDATE.0 + 20));
    code
}

fn hook_timer(game: &Game) -> bool {
    if TIMER_NORMAL.load(Relaxed) != 0 {
        return true;
    }
    let at = game.base + TIMER_UPDATE.0;
    let Some(room) = near_stub(at) else { return false };
    let normal = timer_start(game.base, game.base + TIMER_MAX_STEP);
    let fast = timer_start(game.base, FAST_STEP.as_ptr() as usize);
    unsafe {
        std::ptr::copy_nonoverlapping(normal.as_ptr(), room as *mut u8, normal.len());
        std::ptr::copy_nonoverlapping(fast.as_ptr(), (room + 0x80) as *mut u8, fast.len());
    }
    TIMER_NORMAL.store(room, Relaxed);
    TIMER_FAST.store(room + 0x80, Relaxed);
    let mut jump = far_jump(timer_hook as *const () as usize).to_vec();
    jump.resize(20, 0xcc);
    let done = write_code(at, &jump);
    if !done {
        TIMER_NORMAL.store(0, Relaxed);
    }
    done
}

unsafe extern "win64" fn focus_hook(meter: usize, delta: f32, mode: u32) {
    let kept = delta < 0.0
        && on(Switch::Focus)
        && GAME.get().is_some_and(|g| {
            read_u64(meter.wrapping_sub(8)) == Some((g.base + FOCUS_TABLE) as u64)
                && read_u64(meter + 0x18) == Some((g.base + FOCUS_CALLBACK) as u64)
        });
    let original: unsafe extern "win64" fn(usize, f32, u32) = unsafe { std::mem::transmute(FOCUS_ORIGINAL.load(Relaxed)) };
    unsafe { original(meter, if kept { 0.0 } else { delta }, mode) };
}

fn hook_focus(game: &Game) -> bool {
    static STATE: OnceLock<bool> = OnceLock::new();
    *STATE.get_or_init(|| {
        SCRIPT_CODE.get().is_some_and(|c| c.focus)
            && hook(game.base + FOCUS_APPLY.0, &FOCUS_APPLY.1[..9], focus_hook as *const () as usize, &FOCUS_ORIGINAL)
    })
}

#[repr(C)]
struct Reward {
    kind: u32,
    amount: f32,
    flags: u32,
}

#[repr(C)]
struct RewardRequest {
    table: usize,
    context: u64,
    kind: u32,
    flags: u32,
    reason: u32,
    reserved: u32,
    capacity: u32,
    count: u32,
    rewards: *const Reward,
    extra_capacity: u32,
    extra_count: u32,
    extra: usize,
}

const _: () = assert!(size_of::<Reward>() == 12 && size_of::<RewardRequest>() == 0x40);
const _: () = assert!(std::mem::offset_of!(RewardRequest, rewards) == 0x28);
const _: () = assert!(std::mem::offset_of!(Context, count) == 0x10 && std::mem::offset_of!(Context, argv) == 0x20);

#[repr(C, align(16))]
struct WeaponAsk {
    reserved: [u8; 0x28],
    slot: u64,
    context: [u8; 0x34],
    weapon: u32,
    source_context: u32,
    source_inventory: u32,
    reason: u32,
    ammo: u32,
    slot_key: u32,
    reserved_after: u32,
    flags: [u8; 8],
}

const _: () = assert!(std::mem::offset_of!(WeaponAsk, weapon) == 0x64 && std::mem::offset_of!(WeaponAsk, reason) == 0x70);
const _: () = assert!(std::mem::offset_of!(WeaponAsk, flags) == 0x80 && size_of::<WeaponAsk>() == 0x90);

struct Cash {
    owner: usize,
    player: usize,
    purse: Purse,
    sent: Instant,
}

struct Weapon {
    me: Entity,
    weapon: u32,
    had: bool,
    asked: Instant,
}

struct Tracker {
    me: Entity,
    car: Entity,
    id: u32,
    part: u32,
    tries: u32,
    started: Instant,
    sent: Instant,
    checked: Instant,
}

struct Trip {
    me: Entity,
    who: Entity,
    to: [f32; 3],
    heading: f32,
    ground: bool,
    street_checked: bool,
    undo: bool,
    from: Option<([f32; 3], f32)>,
    started: Instant,
    placed: Option<Instant>,
    ready: u32,
    focus: bool,
    search: Option<Search>,
}

struct Script {
    cash: Option<Cash>,
    weapon: Option<Weapon>,
    weapons: VecDeque<(u32, u32)>,
    tracker: Option<Tracker>,
    trip: Option<Trip>,
    undo: Option<(Entity, Entity, [f32; 3], f32)>,
    entering: Option<(Entity, Options, Instant)>,
    applied: [Option<Entity>; SWITCHES],
    nitro_tried: Option<Entity>,
    scale: f32,
    world: Option<Entity>,
    world_next: Option<Instant>,
    player_next: Option<Instant>,
    car_next: Option<Instant>,
    stats_next: Option<Instant>,
    balance_next: Option<Instant>,
}

static SCRIPT: Mutex<Script> = Mutex::new(Script {
    cash: None,
    weapon: None,
    weapons: VecDeque::new(),
    tracker: None,
    trip: None,
    undo: None,
    entering: None,
    applied: [None; SWITCHES],
    nitro_tried: None,
    scale: 1.0,
    world: None,
    world_next: None,
    player_next: None,
    car_next: None,
    stats_next: None,
    balance_next: None,
});

fn due(next: &mut Option<Instant>, every: Duration) -> bool {
    let now = Instant::now();
    if next.is_some_and(|n| now < n) {
        return false;
    }
    *next = Some(now + every);
    true
}

fn exists(entity: Entity) -> bool {
    is_true(Call::new().e(entity), EXISTS)
}

fn player() -> Option<Entity> {
    Call::new().u(0).run(PLAYER_PED)?.entity().filter(|e| exists(*e))
}

fn car_of(me: Entity) -> Option<Entity> {
    Call::new().e(me).u(0).run(VEHICLE_IN)?.entity().filter(|e| exists(*e))
}

fn place_of(entity: Entity) -> Option<[f32; 3]> {
    Call::new().e(entity).u(1).run(COORDS)?.vector()
}

fn heading_of(entity: Entity) -> f32 {
    Call::new().e(entity).run(HEADING).and_then(|r| r.float()).unwrap_or(0.0)
}

fn ground_at(x: f32, y: f32) -> Option<f32> {
    #[repr(align(16))]
    struct Normal([f32; 4]);
    let mut z = 0.0f32;
    let mut normal = Normal([0.0; 4]);
    let call = Call::new().v([x, y, 1000.0]).raw(&raw mut z as u64).raw(normal.0.as_mut_ptr() as u64);
    let found = is_true(call, GROUND_Z);
    let z = unsafe { std::ptr::read_volatile(&raw const z) };
    (found && z.is_finite()).then_some(z)
}

const DRY_LAND: f32 = 0.5;

const RAYS: usize = 16;

fn rays() -> impl Iterator<Item = (f32, f32)> {
    (0..RAYS).map(|ray| (ray as f32 * std::f32::consts::TAU / RAYS as f32).sin_cos()).map(|(sin, cos)| (cos, sin))
}

#[derive(Clone, Debug)]
struct Search {
    from: [f32; 3],
    top: Option<f32>,
    ray: usize,
    best: Option<(f32, [f32; 3])>,
}

impl Search {
    fn street(from: [f32; 3], top: f32) -> Search {
        Search { from, top: Some(top), ray: 0, best: None }
    }

    fn dry_land(from: [f32; 3]) -> Search {
        Search { from, top: None, ray: 0, best: None }
    }

    fn step(&mut self, ground: impl Fn(f32, f32) -> Option<f32>, mut time_left: impl FnMut() -> bool) -> Option<Option<[f32; 3]>> {
        for (cos, sin) in rays().skip(self.ray) {
            match self.top {
                Some(top) => self.street_ray(top, cos, sin, &ground),
                None => self.land_ray(cos, sin, &ground),
            }
            self.ray += 1;
            if !time_left() {
                break;
            }
        }
        (self.ray >= RAYS).then(|| self.best.map(|(_, at)| at))
    }

    fn street_ray(&mut self, top: f32, cos: f32, sin: f32, ground: impl Fn(f32, f32) -> Option<f32>) {
        let (mut previous, mut dropped) = (top, false);
        for i in 1..=12 {
            let r = i as f32 * 4.0;
            let (x, y) = (self.from[0] + cos * r, self.from[1] + sin * r);
            let Some(z) = ground(x, y) else { break };
            if previous - z >= 2.5 {
                dropped = true;
            } else if dropped {
                let level = (z - previous).abs() <= 2.0 && top - z >= 2.5 && z >= DRY_LAND;
                if level && self.best.is_none_or(|(d, at)| r < d || r == d && z > at[2]) {
                    self.best = Some((r, [x, y, z]));
                }
                break;
            }
            previous = z;
        }
    }

    fn land_ray(&mut self, cos: f32, sin: f32, ground: impl Fn(f32, f32) -> Option<f32>) {
        for i in 1..=24 {
            let r = i as f32 * 4.0;
            if self.best.is_some_and(|(d, _)| r >= d) {
                break;
            }
            let (x, y) = (self.from[0] + cos * r, self.from[1] + sin * r);
            let Some(z) = ground(x, y) else { break };
            if z >= DRY_LAND {
                self.best = Some((r, [x, y, z]));
                break;
            }
        }
    }
}

fn near_jumps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_MENU_NEAR_JUMP").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes")))
}

const NEAR: f32 = 100.0;

fn is_near(from: Option<[f32; 3]>, to: [f32; 3]) -> bool {
    from.is_some_and(|from| (from[0] - to[0]).hypot(from[1] - to[1]) <= NEAR)
}

fn load_place(at: [f32; 3], focus: bool) {
    if focus {
        Call::new().v(at).v([0.0; 3]).run(FOCUS_AT);
    }
    Call::new().v(at).run(COLLISION_REQUEST);
}

fn max_stats(who: usize) -> bool {
    const CHARACTERS: [u32; 2] = [0x2fe5_af54, 0x257e_5bac];
    const SCOPES: [u32; 2] = [0xb363_4b85, 0x2535_0e5c];
    const RANKS: [u32; 4] = [0x9dca_ff51, 0xbce5_4899, 0x5370_ce85, 0x3fcf_821a];
    let Some((&character, &scope)) = CHARACTERS.get(who).zip(SCOPES.get(who)) else { return false };
    RANKS.iter().enumerate().all(|(rank, &item)| {
        let set = |rank: u32| Call::new().u(character).u(rank).u(100).run(RANK_SET).is_some();
        set(rank as u32)
            && set(rank as u32 + 30)
            && [0xe118_b47eu32, 0x87f4_1b44].iter().all(|&kind| {
                let stat = [kind, item, scope, u32::MAX];
                is_true(Call::new().raw(stat.as_ptr() as u64).u(100), STAT_SET)
            })
    })
}

enum Tracked {
    Unknown,
    None,
    Removable(u32),
    Fixed,
}

impl Game {
    fn entity_id(&self, handle: Entity) -> Option<u32> {
        let find: unsafe extern "win64" fn(*const Entity) -> usize = unsafe { std::mem::transmute(self.base + ENTITY_OF) };
        let entity = Some(unsafe { find(&handle) }).filter(|e| *e > 0x10000)?;
        read_u32(entity + ENTITY_ID_AT)
    }

    fn parts(&self, id: u32) -> Option<usize> {
        let find: unsafe extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(self.base + PARTS_OF) };
        Some(unsafe { find(id) }).filter(|p| *p > 0x10000)
    }

    fn tracker_of(&self, car: Entity) -> (Option<u32>, Tracked) {
        const CATEGORY: u32 = 0x8c57_0222;
        const KNOWN: [u32; 4] = [0x8bc8_be8d, 0xbcd8_a25f, 0x3a40_2c7e, 0x6cfd_dd3e];
        let id = self.entity_id(car);
        let scan = || {
            let parts = self.parts(id?)?;
            let count = read_u32(parts + 0x304)? as usize;
            if count == 0 {
                return Some(Tracked::None);
            }
            let list = pointer(parts + 0x308).filter(|_| count <= 256)?;
            for i in 0..count {
                let entry = pointer(list + i * 8)?;
                if read_u32(pointer(entry + 0x10)? + 0xc)? != CATEGORY {
                    continue;
                }
                let part = read_u32(entry + 0x20)?;
                if KNOWN.contains(&part) {
                    let removable = read_u32(entry + 0x18)? >> 8 & 0xff == 1;
                    return Some(if removable { Tracked::Removable(part) } else { Tracked::Fixed });
                }
            }
            Some(Tracked::None)
        };
        (id, scan().unwrap_or(Tracked::Unknown))
    }

    fn part_in_slot(&self, car: Entity, category: u32) -> Option<u32> {
        let id = self.entity_id(car)?;
        self.parts(id)?;
        let find: unsafe extern "win64" fn(*mut u32, u32, u32) = unsafe { std::mem::transmute(self.base + PART_IN_SLOT) };
        let mut part = 0;
        unsafe { find(&mut part, id, category) };
        Some(part)
    }

    fn handle_of(&self, entity: usize) -> Option<Entity> {
        let find: unsafe extern "win64" fn(usize, *mut Entity, i32) = unsafe { std::mem::transmute(self.base + HANDLE_OF) };
        let mut handle = Entity::default();
        unsafe { find(entity, &mut handle, 2) };
        handle.some()
    }

    fn inventory_owner(&self) -> Option<usize> {
        let find: unsafe extern "win64" fn() -> usize = unsafe { std::mem::transmute(self.base + INVENTORY_OWNER) };
        Some(unsafe { find() }).filter(|o| *o > 0x10000)
    }

    fn balance(&self, owner: usize) -> Option<i64> {
        let find: unsafe extern "win64" fn(usize, u32, u32) -> i64 = unsafe { std::mem::transmute(self.base + BALANCE) };
        Some(unsafe { find(owner, 0x7c40_7083, 0x96f2_de61) }).filter(|b| *b >= 0)
    }

    fn money(&self, code: &ScriptCode, owner: usize) -> Option<i64> {
        if !code.money {
            return self.balance(owner);
        }
        let find: unsafe extern "win64" fn(usize) -> i64 = unsafe { std::mem::transmute(self.base + MONEY.0) };
        Some(unsafe { find(owner) }).filter(|m| *m >= 0)
    }

    fn grant(&self, owner: usize, amount: i64) -> bool {
        let reward = Reward { kind: 0x64c3_5a35, amount: amount as f32, flags: 0 };
        let request = RewardRequest {
            table: self.base + REWARD_TABLE,
            context: 0,
            kind: 0xbc94_03c8,
            flags: 0,
            reason: 0xe945_8527,
            reserved: 0,
            capacity: 1,
            count: 1,
            rewards: &reward,
            extra_capacity: 0,
            extra_count: 0,
            extra: 0,
        };
        let grant: unsafe extern "win64" fn(usize, *mut u32, *const RewardRequest, u8) = unsafe { std::mem::transmute(self.base + GRANT) };
        let mut transaction = 0;
        unsafe { grant(owner, &mut transaction, &request, 2) };
        read_u32(self.base + NO_TRANSACTION).is_some_and(|none| transaction != none)
    }

    fn ask_weapon(&self, me: Entity, weapon: u32, ammo: u32) -> bool {
        #[repr(align(16))]
        struct Callback([u64; 14]);
        let Some(none) = read_u32(self.base + NO_TRANSACTION) else { return false };
        let ped_of: unsafe extern "win64" fn(*const Entity) -> usize = unsafe { std::mem::transmute(self.base + PED_OF) };
        let weapons_of: unsafe extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(self.base + WEAPONS_OF) };
        let request: unsafe extern "win64" fn(usize, *mut u32, *mut WeaponAsk, *mut u64) =
            unsafe { std::mem::transmute(self.base + WEAPON_REQUEST) };
        let ped = unsafe { ped_of(&me) };
        let Some(id) = (ped > 0x10000).then(|| read_u32(ped + ENTITY_ID_AT)).flatten() else { return false };
        let weapons = unsafe { weapons_of(id) };
        if weapons <= 0x10000 {
            return false;
        }
        let mut ask = WeaponAsk {
            reserved: [0; 0x28],
            slot: 0x1_0000_0001,
            context: [0; 0x34],
            weapon,
            source_context: 0,
            source_inventory: 0,
            reason: 0xe519_1663,
            ammo,
            slot_key: 0xa121_2100,
            reserved_after: 0,
            flags: [0; 8],
        };
        let mut callback = Callback([0; 14]);
        let mut transaction = none;
        unsafe { request(weapons + 0x190, &mut transaction, &mut ask, callback.0.as_mut_ptr()) };
        transaction != none
    }
}

impl Script {
    fn step(&mut self, game: &Game) {
        let Some(code) = SCRIPT_CODE.get() else { return };
        if super::ONLINE.load(Relaxed) {
            (self.cash, self.weapon, self.tracker, self.entering) = (None, None, None, None);
            self.weapons.clear();
            if self.trip.take().is_some_and(|t| t.focus) {
                Call::new().run(FOCUS_CLEAR);
            }
            if self.scale != 1.0 && Call::new().f(1.0).run(TIME_SCALE).is_some() {
                self.scale = 1.0;
            }
            if GRAVITY.load(Relaxed) != 0 && Call::new().u(0).run(GRAVITY_LEVEL).is_some() {
                GRAVITY.store(0, Relaxed);
            }
            self.player_step();
            return;
        }
        let (asked, dropped) = held(&JOBS).take(Instant::now(), Feature::stays);
        if dropped > 0 {
            say("not done: the game was not ready, try again");
        }
        for job in asked {
            match self.job(game, code, job) {
                Ok(said) if said.is_empty() => {}
                Ok(said) => say(said),
                Err(why) => say(format!("not done: {why}")),
            }
        }
        self.cash_step(game, code);
        self.weapon_step(game);
        self.world_again();
        self.tracker_step(game);
        self.player_step();
        self.world_step();
        self.car_step(game, code);
        self.entering_step(game, code);
        self.trip_step();
        if on(Switch::KeepStats) && code.stats && due(&mut self.stats_next, Duration::from_secs(120)) {
            let _ = max_stats(0) && max_stats(1);
        }
        if code.cash && watched() && self.cash.is_none() && due(&mut self.balance_next, Duration::from_secs(2)) {
            let now = game.ped().and_then(|_| game.money(code, game.inventory_owner()?));
            CASH.store(now.unwrap_or(-1), Relaxed);
        }
    }

    fn job(&mut self, game: &Game, code: &ScriptCode, job: Feature) -> Said {
        match job {
            Feature::GameSpeed(percent) => return self.set_speed(game, code, percent),
            Feature::Density(what, percent) => {
                DENSITY.get(what).ok_or("no such amount")?.store(percent, Relaxed);
                return Ok(if percent < 0 { "back to normal" } else { "amount set" }.into());
            }
            Feature::Switch(switch, on) => {
                let there = match switch {
                    Switch::Focus => !on || hook_focus(game),
                    Switch::KeepStats => code.stats,
                    Switch::Nitro => code.parts,
                    _ => true,
                };
                if !there {
                    return Err(OTHER_BUILD.into());
                }
                if on {
                    self.nitro_tried = None;
                    self.stats_next = None;
                    self.player_next = None;
                    self.car_next = None;
                }
                SWITCH[switch as usize].store(on, Relaxed);
                return Ok(if on { "on" } else { "off" }.into());
            }
            Feature::Gravity(level) => {
                const NAMES: [&str; 4] = ["normal", "low", "very low", "none"];
                let name = NAMES.get(level as usize).ok_or("no such gravity")?;
                let said = did(Call::new().u(level), GRAVITY_LEVEL, &format!("gravity: {name}"))?;
                GRAVITY.store(level, Relaxed);
                return Ok(said);
            }
            _ => {}
        }
        let me = player().ok_or("no player yet")?;
        match job {
            Feature::MaxStats(_) if !code.stats => Err(OTHER_BUILD.into()),
            Feature::MaxStats(who) => {
                if max_stats(who) { Ok(format!("{}'s stats are at the top", ["Lucia", "Jason"][who.min(1)])) } else { Err(SEE_LOG.into()) }
            }
            Feature::AddCash(_) if !code.cash => Err(OTHER_BUILD.into()),
            Feature::AddCash(dollars) => self.add_cash(game, code, dollars),
            Feature::GiveWeapon(_, _) if !code.weapons => Err(OTHER_BUILD.into()),
            Feature::GiveWeapon(weapon, ammo) => self.give_weapon(game, me, weapon, ammo),
            Feature::RemoveTracker if !code.parts => Err(OTHER_BUILD.into()),
            Feature::RemoveTracker => self.remove_tracker(game, me),
            Feature::Teleport(_) | Feature::TeleportForward(_) | Feature::TeleportWaypoint | Feature::TeleportUndo => self.travel(me, job),
            Feature::CleanPlayer => {
                Call::new().e(me).run(CLEAN_BLOOD);
                did(Call::new().e(me), CLEAN_WET, "cleaned up")
            }
            Feature::RefillAmmo => did(Call::new().e(me), REFILL_AMMO, "ammo refilled"),
            Feature::ClearArea(metres) => {
                let at = place_of(me).ok_or("your position could not be read")?;
                did(Call::new().v(at).f(metres as f32).u(0x0b5c_0583), CLEAR_AREA, "area cleared")
            }
            Feature::PutOutFires(metres) => {
                let at = place_of(me).ok_or("your position could not be read")?;
                did(Call::new().v(at).f(metres as f32), STOP_FIRE, "fires put out")
            }
            _ => {
                let car = car_of(me).ok_or("get in a vehicle first")?;
                match job {
                    Feature::UnlockCar => did(Call::new().e(car).u(1), DOORS_LOCKED, "vehicle unlocked"),
                    Feature::Refuel => did(Call::new().e(car).f(1.0), FUEL, "tank filled"),
                    Feature::WashCar => did(Call::new().e(car).f(0.0), DIRT_LEVEL, "vehicle washed"),
                    _ => Err("no such thing".into()),
                }
            }
        }
    }

    fn world_again(&mut self) {
        let gravity = GRAVITY.load(Relaxed);
        if self.scale == 1.0 && gravity == 0 {
            self.world = None;
            return;
        }
        if !due(&mut self.world_next, Duration::from_secs(1)) {
            return;
        }
        let Some(me) = player() else { return };
        if self.world.replace(me).is_some_and(|before| before != me) {
            if self.scale != 1.0 {
                Call::new().f(self.scale).run(TIME_SCALE);
            }
            if gravity != 0 {
                Call::new().u(gravity).run(GRAVITY_LEVEL);
            }
        }
    }

    fn set_speed(&mut self, game: &Game, code: &ScriptCode, percent: i32) -> Said {
        let speed = percent.clamp(10, 200) as f32 / 100.0;
        if speed > 1.0 {
            if !code.speed || !hook_timer(game) {
                return Err(OTHER_BUILD.into());
            }
            let step = floats::<1>(game.base + TIMER_MAX_STEP).map_or(0.0, |s| s[0]);
            let step = if step.is_finite() && step > 0.0 { step } else { 1.0 / 15.0 };
            FAST_STEP.store((step * speed).to_bits(), Relaxed);
        }
        let scale = speed.min(1.0);
        Call::new().f(scale).run(TIME_SCALE).ok_or(SEE_LOG)?;
        self.scale = scale;
        SPEED.store(speed.max(1.0).to_bits(), Relaxed);
        Ok(format!("game speed: {speed}x"))
    }

    fn add_cash(&mut self, game: &Game, code: &ScriptCode, dollars: i64) -> Said {
        const MOST: i64 = 100_000_000;
        let (owner, player) = game.inventory_owner().zip(game.ped()).ok_or("no player yet")?;
        if let Some(cash) = self.cash.as_mut().filter(|c| c.owner == owner && c.player == player) {
            if cash.purse.want + dollars > MOST {
                return Err("wait until the last amount is there".into());
            }
            cash.purse.want += dollars;
            return Ok(format!("adding ${}...", cash.purse.want));
        }
        let mut cash = Cash { owner, player, purse: Purse::new(dollars), sent: Instant::now() };
        if !cash.send(game, code, dollars.min(LARGE)) {
            return Err(SEE_LOG.into());
        }
        self.cash = Some(cash);
        Ok(format!("adding ${dollars}..."))
    }

    fn cash_step(&mut self, game: &Game, code: &ScriptCode) {
        let Some(cash) = &mut self.cash else { return };
        let part_of = |cash: &Cash| format!("${} of ${} was added", cash.purse.got, cash.purse.want);
        let said = if game.ped() != Some(cash.player) || game.inventory_owner() != Some(cash.owner) {
            format!("stopped, the character changed: {}", part_of(cash))
        } else if let Some(total) = game.money(code, cash.owner) {
            let next = cash.purse.look(total, cash.sent.elapsed());
            if next == Next::Wait {
                return;
            }
            CASH.store(total, Relaxed);
            match next {
                Next::Send(part) if cash.send(game, code, part) => return,
                Next::Done => format!("money added, you have ${total}"),
                _ if cash.purse.got == 0 => format!("the money did not arrive, you have ${total}"),
                _ => format!("the game took no more: {}", part_of(cash)),
            }
        } else {
            format!("stopped, your money could not be read: {}", part_of(cash))
        };
        self.cash = None;
        say(said);
    }

    fn give_weapon(&mut self, game: &Game, me: Entity, weapon: u32, ammo: u32) -> Said {
        if self.weapon.is_some() {
            if !self.weapons.contains(&(weapon, ammo)) {
                self.weapons.push_back((weapon, ammo));
            }
            return Ok("asking the game...".into());
        }
        if !is_true(Call::new().u(weapon), WEAPON_VALID) {
            return Err("this game build has no such weapon".into());
        }
        let had = has_weapon(me, weapon);
        if !game.ask_weapon(me, weapon, ammo.clamp(1, 999)) {
            return Err(SEE_LOG.into());
        }
        self.weapon = Some(Weapon { me, weapon, had, asked: Instant::now() });
        Ok("asking the game...".into())
    }

    fn weapon_step(&mut self, game: &Game) {
        if self.weapon.is_none()
            && let Some((weapon, ammo)) = self.weapons.pop_front()
        {
            let said = player().ok_or_else(|| "no player yet".to_owned()).and_then(|me| self.give_weapon(game, me, weapon, ammo));
            if let Err(why) = said {
                say(format!("not done: {why}"));
            }
            return;
        }
        let Some(weapon) = &self.weapon else { return };
        let said = if player() != Some(weapon.me) {
            "not done: the character changed"
        } else if !weapon.had && has_weapon(weapon.me, weapon.weapon) {
            "you have the weapon"
        } else if weapon.asked.elapsed() < Duration::from_secs(if weapon.had { 1 } else { 5 }) {
            return;
        } else if weapon.had {
            "you already have it; more ammo was asked for"
        } else {
            "the game did not confirm the weapon"
        };
        self.weapon = None;
        say(said);
    }

    fn remove_tracker(&mut self, game: &Game, me: Entity) -> Said {
        if self.tracker.is_some() {
            return Err("still removing it".into());
        }
        let car = car_of(me).ok_or("get in a vehicle first")?;
        match game.tracker_of(car) {
            (_, Tracked::None) => Ok("this vehicle has no tracker".into()),
            (_, Tracked::Fixed) => Err("this tracker cannot be removed".into()),
            (Some(id), Tracked::Removable(part)) => {
                let now = Instant::now();
                Call::new().e(car).u(part).run(PART_REMOVE).ok_or(SEE_LOG)?;
                self.tracker = Some(Tracker { me, car, id, part, tries: 1, started: now, sent: now, checked: now });
                Ok("removing the tracker...".into())
            }
            _ => Err("the vehicle could not be read".into()),
        }
    }

    fn tracker_step(&mut self, game: &Game) {
        let Some(tracker) = &mut self.tracker else { return };
        let said = if player() != Some(tracker.me) || !exists(tracker.car) {
            "tracker: stopped, you left the vehicle"
        } else {
            if tracker.checked.elapsed() < Duration::from_millis(100) {
                return;
            }
            tracker.checked = Instant::now();
            match game.tracker_of(tracker.car) {
                (id, found) if !matches!(found, Tracked::Unknown) && id != Some(tracker.id) => "tracker: stopped, the vehicle changed",
                (_, Tracked::None) => "tracker removed",
                (_, Tracked::Fixed) => "this tracker cannot be removed",
                (_, Tracked::Unknown) if tracker.started.elapsed() < Duration::from_secs(5) => return,
                (_, Tracked::Unknown) => "the game did not confirm it",
                (_, Tracked::Removable(_)) if tracker.sent.elapsed() < Duration::from_secs(2) => return,
                (_, Tracked::Removable(_)) if tracker.tries >= 3 => "the game kept the tracker; try again",
                (_, Tracked::Removable(_)) => {
                    tracker.tries += 1;
                    tracker.sent = Instant::now();
                    Call::new().e(tracker.car).u(tracker.part).run(PART_REMOVE);
                    return;
                }
            }
        };
        self.tracker = None;
        say(said);
    }

    fn player_step(&mut self) {
        const KEPT: [(Switch, u64, u32, u32); 3] =
            [(Switch::Ammo, INFINITE_AMMO, 1, 0), (Switch::NoRagdoll, CAN_RAGDOLL, 0, 1), (Switch::Invisible, VISIBLE, 0, 1)];
        let any = [Switch::PeopleFlee, Switch::Ammo, Switch::NoRagdoll, Switch::Invisible, Switch::Stamina, Switch::Breath];
        if !any.into_iter().any(on) && KEPT.iter().all(|k| self.applied[k.0 as usize].is_none()) {
            return;
        }
        let me = player();
        if on(Switch::PeopleFlee)
            && let Some(me) = me
        {
            Call::new().e(me).run(PEOPLE_FLEE);
        }
        for (switch, name, _, normal) in KEPT {
            let was = &mut self.applied[switch as usize];
            if let Some(old) = *was
                && !(on(switch) && me == Some(old))
            {
                if exists(old) {
                    Call::new().e(old).u(normal).run(name);
                }
                *was = None;
            }
        }
        let Some(me) = me else { return };
        if !due(&mut self.player_next, Duration::from_millis(750)) {
            return;
        }
        if on(Switch::Stamina)
            && let Some(most) = Call::new().e(me).run(MAX_STAMINA).and_then(|r| r.float()).filter(|m| *m > 0.0)
        {
            Call::new().e(me).f(most).run(RESTORE_STAMINA);
        }
        if on(Switch::Breath) {
            Call::new().e(me).f(100_000.0).run(UNDERWATER_TIME);
        }
        for (switch, name, kept, _) in KEPT {
            if on(switch) {
                Call::new().e(me).u(kept).run(name);
                self.applied[switch as usize] = Some(me);
            }
        }
    }

    fn world_step(&self) {
        const NAMES: [&[u64]; 2] = [&[CARS_MOVING, CARS_RANDOM, CARS_PARKED], &[PEOPLE_WALKING, PEOPLE_PLACED]];
        for (percent, names) in DENSITY.iter().zip(NAMES) {
            let percent = percent.load(Relaxed);
            if percent >= 0 {
                names.iter().for_each(|n| {
                    Call::new().f(percent as f32 / 100.0).run(*n);
                });
            }
        }
    }

    fn car_step(&mut self, game: &Game, code: &ScriptCode) {
        const NITRO_SLOT: u32 = 0xcf23_7743;
        const NITRO_KIT: u32 = 0x587b_20f4;
        let (fuel, tyres, nitro) = (on(Switch::Fuel), on(Switch::Tyres), on(Switch::Nitro) && code.parts);
        let kept = &mut self.applied[Switch::Tyres as usize];
        if !fuel && !tyres && !nitro && kept.is_none() || !due(&mut self.car_next, Duration::from_secs(1)) {
            return;
        }
        let car = player().and_then(car_of);
        if let Some(old) = *kept
            && !(tyres && car == Some(old))
        {
            if exists(old) {
                Call::new().e(old).u(1).run(TYRES_CAN_BURST);
            }
            *kept = None;
        }
        let Some(car) = car else { return };
        if fuel {
            Call::new().e(car).f(1.0).run(FUEL);
        }
        if tyres {
            Call::new().e(car).u(0).run(TYRES_CAN_BURST);
            *kept = Some(car);
        }
        if nitro && let Some(part) = game.part_in_slot(car, NITRO_SLOT) {
            if part == NITRO_KIT {
                Call::new().e(car).f(1.0).run(NITRO_FILL);
            } else if self.nitro_tried != Some(car) {
                self.nitro_tried = Some(car);
                if part != 0 {
                    Call::new().e(car).u(part).run(PART_REMOVE);
                }
                Call::new().e(car).u(NITRO_KIT).run(PART_ADD);
            }
        }
    }

    fn entering_step(&mut self, game: &Game, code: &ScriptCode) {
        if let Some((id, options)) = held(&SPAWNED).take() {
            let car = code.handles.then(|| game.handle_of(unsafe { game.vehicle_by_id(id) }?)).flatten().filter(|c| exists(*c));
            let Some(car) = car else { return say("vehicle spawned, but it could not be opened") };
            if options.unlocked {
                Call::new().e(car).u(1).run(DOORS_LOCKED);
                Call::new().e(car).u(0).run(HOTWIRE_A);
                Call::new().e(car).u(0).run(HOTWIRE_B);
            }
            if options.inside
                && let Some(me) = player()
            {
                Call::new().e(me).e(car).u(u32::MAX).run(SET_INTO_VEHICLE);
            }
            self.entering = Some((car, options, Instant::now()));
            return;
        }
        let Some((car, options, since)) = self.entering else { return };
        let inside = options.inside && player().and_then(car_of) == Some(car);
        if inside || since.elapsed() >= Duration::from_secs(2) {
            self.entering = None;
            say(if options.inside && !inside { "vehicle spawned, but the game did not put you in" } else { "your vehicle is ready" });
        }
    }

    fn travel(&mut self, me: Entity, job: Feature) -> Said {
        let who = car_of(me).unwrap_or(me);
        let heading = heading_of(who);
        match job {
            Feature::TeleportForward(metres) => {
                let mut to = place_of(who).ok_or("your position could not be read")?;
                let forward = Call::new().e(who).run(FORWARD).and_then(|r| r.vector()).ok_or(SEE_LOG)?;
                const FLYING: f32 = 6.0;
                let flying = ground_at(to[0], to[1]).is_some_and(|ground| to[2] - ground > FLYING);
                (0..3).for_each(|i| to[i] += forward[i] * metres as f32);
                if flying {
                    return did(Call::new().e(who).v(to).u(0).u(0).u(0).u(0).f(-1.0), SET_COORDS, "jumped ahead");
                }
                self.leave(me, who, to, heading, true, false)
            }
            Feature::TeleportWaypoint => {
                if !is_true(Call::new(), WAYPOINT_SET) {
                    return Err("set a waypoint on the map first".into());
                }
                let to = Call::new().run(WAYPOINT_COORDS).and_then(|r| r.vector());
                let to = to.filter(|v| v[0] != 0.0 || v[1] != 0.0).ok_or("the waypoint could not be read")?;
                self.leave(me, who, to, heading, true, false)
            }
            Feature::TeleportUndo => {
                let undo = self.undo.filter(|u| u.0 == me && u.1 == who).ok_or("there is nothing to undo")?;
                self.leave(me, who, undo.2, undo.3, false, true)
            }
            Feature::Teleport(to) => self.leave(me, who, to, heading, false, false),
            _ => Err("no such place".into()),
        }
    }

    fn leave(&mut self, me: Entity, who: Entity, to: [f32; 3], heading: f32, ground: bool, undo: bool) -> Said {
        if self.trip.is_some() {
            return Err("still going to the last place".into());
        }
        let from = place_of(who);
        let focus = !(near_jumps() && is_near(from, to));
        self.trip = Some(Trip {
            me,
            who,
            to,
            heading,
            ground,
            street_checked: false,
            undo,
            from: from.map(|at| (at, heading_of(who))),
            started: Instant::now(),
            placed: None,
            ready: 0,
            focus,
            search: None,
        });
        load_place(to, focus);
        Ok("loading the place...".into())
    }

    fn trip_step(&mut self) {
        let Some(trip) = &mut self.trip else { return };
        let Some((arrived, said)) = trip.step() else { return };
        if arrived {
            self.undo = if trip.undo { None } else { trip.from.map(|(at, heading)| (trip.me, trip.who, at, heading)) };
        }
        if trip.focus {
            Call::new().run(FOCUS_CLEAR);
        }
        self.trip = None;
        say(said);
    }
}

impl Trip {
    fn step(&mut self) -> Option<(bool, &'static str)> {
        let same = player() == Some(self.me) && car_of(self.me).unwrap_or(self.me) == self.who;
        if !same {
            return Some((false, "teleport stopped: you changed character or vehicle"));
        }
        if self.started.elapsed() > Duration::from_secs(12) {
            return Some((false, "teleport stopped: the place did not load"));
        }
        if let Some(placed) = self.placed {
            if placed.elapsed() < Duration::from_millis(100) {
                return None;
            }
            let there = place_of(self.who).is_some_and(|at| {
                let far: f32 = at.iter().zip(self.to).map(|(a, b)| (a - b).powi(2)).sum();
                far < 25.0
            });
            return Some((there, if there { "teleported" } else { "the game put you somewhere else" }));
        }
        if !self.focus && self.started.elapsed() > Duration::from_millis(1500) {
            self.focus = true;
            load_place(self.to, true);
        }
        Call::new().v(self.to).run(COLLISION_REQUEST);
        let clearance = if self.who == self.me { 0.5 } else { 1.0 };
        let mut ground = 0.0;
        if self.ground {
            ground = ground_at(self.to[0], self.to[1])?;
            self.to[2] = ground + clearance;
        }
        if !is_true(Call::new().v(self.to), COLLISION_READY) {
            self.ready = 0;
            return None;
        }
        self.ready += 1;
        if self.ready < 3 || self.started.elapsed() < Duration::from_millis(200) {
            return None;
        }
        if self.ground && !self.street_checked {
            const TURN: Duration = Duration::from_millis(1);
            let to = self.to;
            let search = self.search.get_or_insert_with(|| if ground < DRY_LAND { Search::dry_land(to) } else { Search::street(to, ground) });
            let start = Instant::now();
            let better = search.step(ground_at, || start.elapsed() < TURN)?;
            self.street_checked = true;
            if let Some(better) = better {
                self.to = [better[0], better[1], better[2] + clearance];
                self.ready = 0;
                load_place(self.to, self.focus);
                return None;
            }
        }
        Call::new().e(self.who).v(self.to).f(self.heading).u(0).u(0).f(0.0).run(SET_COORDS_HEADING);
        self.placed = Some(Instant::now());
        None
    }
}

impl Cash {
    fn send(&mut self, game: &Game, code: &ScriptCode, part: i64) -> bool {
        let Some(total) = game.money(code, self.owner) else { return false };
        self.purse.sent(part, total);
        self.sent = Instant::now();
        let taken = game.grant(self.owner, part);
        tracing::info!(part, total, in_hand = game.balance(self.owner), taken, "Leila menu: money sent");
        taken
    }
}

fn has_weapon(me: Entity, weapon: u32) -> bool {
    is_true(Call::new().e(me).u(weapon).u(0).u(0), HAS_WEAPON)
}

#[cfg(test)]
#[path = "features_tests.rs"]
mod tests;

#[cfg(test)]
mod repair_tests {
    use super::*;

    #[test]
    fn the_car_is_repaired_once_a_second_at_most() {
        let start = Instant::now();
        assert!(repair_due(None, start));
        assert!(!repair_due(Some(start), start + Duration::from_millis(999)));
        assert!(repair_due(Some(start), start + Duration::from_secs(1)));
        assert!(!repair_due(Some(start + Duration::from_secs(5)), start));
    }
}
