mod activity;
mod region;

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use leila_hle::vehicle::{PlayState, Seat, VehicleKind};

const UPDATE_EVERY: Duration = Duration::from_secs(15);
const RETRY_EVERY: Duration = Duration::from_secs(30);
const POSITION_EVERY: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(5);
const IN_PLAY_DRAWS: u32 = 1000;
const MAX_TEXT_CHARS: usize = 128;
const MOST_REPLY: u32 = 1 << 20;
const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Plan {
    app_id: Option<String>,
    log_pos: bool,
}

fn plan(on: bool, app_id: Option<&OsStr>, log_pos: bool) -> Option<Plan> {
    let app_id = if on {
        let id = app_id.and_then(parse_app_id);
        if id.is_none() {
            tracing::warn!(
                "discord: LEILA_DISCORD is on but LEILA_DISCORD_APP_ID is missing or not a number; the status stays off"
            );
        }
        id
    } else {
        None
    };
    (app_id.is_some() || log_pos).then_some(Plan { app_id, log_pos })
}

fn parse_app_id(raw: &OsStr) -> Option<String> {
    let s = raw.to_str()?.trim();
    let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s).trim();
    (!s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.to_owned())
}

pub fn start() {
    let Some(plan) = plan(
        leila_core::switch::on("LEILA_DISCORD"),
        std::env::var_os("LEILA_DISCORD_APP_ID").as_deref(),
        leila_core::switch::on("LEILA_DISCORD_LOG_POS"),
    ) else {
        return;
    };
    let started = std::thread::Builder::new().name("discord".into()).spawn(move || run(plan));
    if let Err(e) = started {
        tracing::warn!("discord: the status thread did not start: {e}");
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Seen {
    play: PlayState,
    seat: Seat,
    vehicle: Option<VehicleKind>,
    wanted: i32,
    region: Option<region::RegionInfo>,
    clock: Option<(i32, i32)>,
    weather: Option<String>,
    activity: Option<activity::Activity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Assets {
    large_image: &'static str,
    large_text: &'static str,
    small_image: &'static str,
    small_text: &'static str,
}

fn seen() -> (Seen, Option<[f32; 3]>) {
    let info = leila_loader::leila_actions::info();
    let draws_in_play = leila_gpu::draws_per_frame() >= IN_PLAY_DRAWS;
    let play = match leila_hle::vehicle::status_play_state() {
        Some(PlayState::Map) => PlayState::Map,
        Some(PlayState::Paused) => PlayState::Paused,
        Some(PlayState::Menu) => PlayState::Menu,
        Some(PlayState::InPlay) | None => {
            if draws_in_play {
                PlayState::InPlay
            } else {
                PlayState::Menu
            }
        }
    };
    let veh = leila_hle::vehicle::status_vehicle();
    let seen = Seen {
        play,
        seat: veh.seat,
        vehicle: veh.kind,
        wanted: info.wanted.unwrap_or(0),
        region: info.position.and_then(region::lookup),
        clock: info.clock,
        weather: info.weather,
        activity: activity::active(),
    };
    (seen, info.position)
}

fn weather_label(raw: &str) -> Option<&'static str> {
    match raw {
        "EXTRASUNNY" => Some("Sunny"),
        "CLEAR" => Some("Clear"),
        "CLOUDS" => Some("Cloudy"),
        "OVERCAST" => Some("Overcast"),
        "FOGGY" => Some("Foggy"),
        "RAIN" => Some("Rain"),
        "THUNDER" => Some("Thunderstorm"),
        "SMOG" => Some("Hazy"),
        "WINDY" => Some("Windy"),
        _ => None,
    }
}

fn time_period(hour: i32) -> &'static str {
    match hour {
        5..=7 => "Dawn",
        8..=11 => "Morning",
        12..=16 => "Afternoon",
        17..=19 => "Evening",
        _ => "Night",
    }
}

fn clamp_text(s: String) -> String {
    if s.chars().count() <= MAX_TEXT_CHARS {
        s
    } else {
        s.chars().take(MAX_TEXT_CHARS).collect()
    }
}

fn state_line(s: &Seen) -> Option<String> {
    let mut parts = Vec::with_capacity(3);
    if let Some(r) = s.region {
        parts.push(format!("in {}", r.name));
    }
    if let Some(w) = s.weather.as_deref().and_then(weather_label) {
        parts.push(w.to_owned());
    }
    if let Some((h, m)) = s.clock {
        parts.push(format!("{h:02}:{m:02} ({})", time_period(h)));
    }
    (!parts.is_empty()).then(|| clamp_text(parts.join(" · ")))
}

fn texts(s: &Seen) -> (String, Option<String>) {
    match s.play {
        PlayState::Menu => ("In the main menu".into(), None),
        PlayState::Map => ("Checking the map".into(), state_line(s)),
        PlayState::Paused => ("Paused".into(), state_line(s)),
        PlayState::InPlay => {
            let details = if s.wanted > 0 {
                format!("Evading the cops {}", "★".repeat(s.wanted.min(5) as usize))
            } else if let Some(act) = s.activity {
                act.text.to_owned()
            } else {
                match (s.seat, s.vehicle) {
                    (Seat::AircraftPilot, Some(VehicleKind::Plane)) => "Flying a plane".into(),
                    (Seat::AircraftPilot, Some(VehicleKind::Helicopter)) => "Flying a helicopter".into(),
                    (Seat::AircraftPilot, Some(VehicleKind::Blimp)) => "Flying a blimp".into(),
                    (Seat::AircraftPilot, _) => "Flying".into(),
                    (Seat::Driver, _) => "Cruising".into(),
                    (Seat::Passenger, Some(VehicleKind::Plane)) => "Riding in a plane".into(),
                    (Seat::Passenger, Some(VehicleKind::Helicopter)) => "Riding in a helicopter".into(),
                    (Seat::Passenger, Some(VehicleKind::Blimp)) => "Riding in a blimp".into(),
                    (Seat::Passenger, _) => "Riding along".into(),
                    (Seat::None, _) => "Exploring".into(),
                }
            };
            (clamp_text(details), state_line(s))
        }
    }
}

fn assets(s: &Seen) -> Assets {
    let (large_image, large_text) = if s.play == PlayState::Menu {
        ("leila", "Leila")
    } else if let Some(r) = s.region {
        (r.asset, r.name)
    } else {
        ("leila", "Leila")
    };
    let (small_image, small_text) = match s.play {
        PlayState::Menu => ("act_menu", "Main menu"),
        PlayState::Paused => ("act_paused", "Paused"),
        PlayState::Map => ("act_map", "World map"),
        PlayState::InPlay => {
            if s.wanted > 0 {
                ("act_wanted", "Wanted")
            } else if let Some(act) = s.activity {
                (act.kind.asset(), act.kind.label())
            } else if s.seat != Seat::None {
                match s.vehicle {
                    Some(VehicleKind::Plane) => ("act_plane", "Plane"),
                    Some(VehicleKind::Helicopter) => ("act_helicopter", "Helicopter"),
                    Some(VehicleKind::Blimp) => ("act_plane", "Blimp"),
                    _ => ("act_driving", "Driving"),
                }
            } else {
                ("act_on_foot", "Exploring")
            }
        }
    };
    Assets { large_image, large_text, small_image, small_text }
}

#[derive(Default)]
struct Limiter {
    last: Option<(Instant, String)>,
}

impl Limiter {
    fn due(&self, now: Instant, text: &str) -> bool {
        match &self.last {
            None => true,
            Some((at, sent)) => sent != text && now.saturating_duration_since(*at) >= UPDATE_EVERY,
        }
    }

    fn sent(&mut self, now: Instant, text: String) {
        self.last = Some((now, text));
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn handshake_json(app_id: &str) -> String {
    format!("{{\"v\":1,\"client_id\":{}}}", json_str(app_id))
}

fn activity_json(
    pid: u32,
    start: u64,
    details: &str,
    state: Option<&str>,
    assets: Assets,
    nonce: u64,
) -> String {
    let state = state.map_or(String::new(), |s| format!("\"state\":{},", json_str(s)));
    format!(
        "{{\"cmd\":\"SET_ACTIVITY\",\"args\":{{\"pid\":{pid},\"activity\":{{\"details\":{},{state}\
         \"timestamps\":{{\"start\":{start}}},\"assets\":{{\"large_image\":{},\"large_text\":{},\
         \"small_image\":{},\"small_text\":{}}}}}}},\"nonce\":\"{nonce}\"}}",
        json_str(details),
        json_str(assets.large_image),
        json_str(assets.large_text),
        json_str(assets.small_image),
        json_str(assets.small_text),
    )
}

fn frame(op: u32, json: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + json.len());
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(json.as_bytes());
    out
}

fn read_frame(r: &mut impl Read) -> io::Result<(u32, String)> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let op = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    if len > MOST_REPLY {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a reply of {len} bytes")));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    Ok((op, String::from_utf8_lossy(&body).into_owned()))
}

fn ask(pipe: &mut (impl Read + Write), op: u32, json: &str) -> io::Result<String> {
    pipe.write_all(&frame(op, json))?;
    pipe.flush()?;
    let (op, reply) = read_frame(pipe)?;
    if op == OP_CLOSE {
        return Err(io::Error::new(io::ErrorKind::ConnectionAborted, reply));
    }
    Ok(reply)
}

fn connect(app_id: &str) -> io::Result<(std::fs::File, u32)> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no Discord pipe");
    for n in 0..10 {
        let path = format!(r"\\.\pipe\discord-ipc-{n}");
        match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(mut pipe) => match ask(&mut pipe, OP_HANDSHAKE, &handshake_json(app_id)) {
                Ok(_) => return Ok((pipe, n)),
                Err(e) => last = e,
            },
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn run(plan: Plan) {
    lower_priority();
    let pid = std::process::id();
    let start = process_start_unix();
    let mut pipe: Option<std::fs::File> = None;
    let mut next_try = Instant::now();
    let mut next_position = Instant::now();
    let mut limiter = Limiter::default();
    let mut said_down = false;
    let mut said_error = false;
    let mut nonce = 0u64;
    loop {
        let now = Instant::now();
        let (seen, position) = seen();
        if plan.log_pos && now >= next_position {
            next_position = now + POSITION_EVERY;
            if let Some([x, y, z]) = position {
                let area = seen.region.map_or("unknown", |r| r.name);
                tracing::info!("discord: player position x={x:.1} y={y:.1} z={z:.1} region={area}");
            }
        }
        if let Some(app_id) = &plan.app_id {
            if pipe.is_none() && now >= next_try {
                match connect(app_id) {
                    Ok((p, n)) => {
                        tracing::info!("discord: connected (discord-ipc-{n})");
                        pipe = Some(p);
                        limiter = Limiter::default();
                        said_down = false;
                    }
                    Err(e) => {
                        next_try = now + RETRY_EVERY;
                        if !said_down {
                            tracing::info!("discord: Discord not reachable ({e}); trying every 30 s");
                            said_down = true;
                        }
                    }
                }
            }
            if let Some(p) = pipe.as_mut() {
                let (details, state) = texts(&seen);
                let art = assets(&seen);
                let key = format!(
                    "{details}\n{}\n{}\n{}",
                    state.as_deref().unwrap_or(""),
                    art.large_image,
                    art.small_image,
                );
                if limiter.due(now, &key) {
                    nonce += 1;
                    match ask(
                        p,
                        OP_FRAME,
                        &activity_json(pid, start, &details, state.as_deref(), art, nonce),
                    ) {
                        Ok(reply) => {
                            if reply.contains("\"evt\":\"ERROR\"") && !said_error {
                                tracing::warn!("discord: Discord refused the status: {reply}");
                                said_error = true;
                            }
                            limiter.sent(now, key);
                        }
                        Err(e) => {
                            tracing::info!("discord: the connection to Discord ended ({e}); trying every 30 s");
                            pipe = None;
                            next_try = now + RETRY_EVERY;
                            said_down = true;
                        }
                    }
                }
            }
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(windows)]
fn lower_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
}

#[cfg(not(windows))]
fn lower_priority() {}

fn process_start_unix() -> u64 {
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } != 0 {
            let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
            if let Some(since) = ticks.checked_sub(116_444_736_000_000_000) {
                return since / 10_000_000;
            }
        }
    }
    now()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_play() -> Seen {
        Seen { play: PlayState::InPlay, ..Seen::default() }
    }

    #[test]
    fn frames_encode_and_decode() {
        let bytes = frame(1, "{\"a\":1}");
        assert_eq!(&bytes[..8], &[1, 0, 0, 0, 7, 0, 0, 0]);
        assert_eq!(read_frame(&mut &bytes[..]).unwrap(), (1, "{\"a\":1}".to_owned()));
        let mut two = frame(2, "x");
        two.extend(frame(1, "{}"));
        let mut r = &two[..];
        assert_eq!(read_frame(&mut r).unwrap(), (2, "x".to_owned()));
        assert_eq!(read_frame(&mut r).unwrap(), (1, "{}".to_owned()));
        assert!(read_frame(&mut r).is_err(), "nothing left");
        assert!(read_frame(&mut &bytes[..10]).is_err());
        let huge = [1, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f];
        assert!(read_frame(&mut &huge[..]).is_err());
    }

    #[test]
    fn a_close_reply_is_an_error() {
        struct Pipe(io::Cursor<Vec<u8>>, Vec<u8>);
        impl Read for Pipe {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Pipe {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.1.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut ok = Pipe(io::Cursor::new(frame(OP_FRAME, "{\"evt\":\"READY\"}")), Vec::new());
        assert_eq!(ask(&mut ok, OP_HANDSHAKE, &handshake_json("123")).unwrap(), "{\"evt\":\"READY\"}");
        assert_eq!(ok.1, frame(OP_HANDSHAKE, "{\"v\":1,\"client_id\":\"123\"}"));
        let mut closed = Pipe(io::Cursor::new(frame(OP_CLOSE, "{\"code\":4000}")), Vec::new());
        assert!(ask(&mut closed, OP_HANDSHAKE, "{}").is_err());
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(json_str("a\"b\\c\nd"), "\"a\\\"b\\\\c\\u000ad\"");
        assert_eq!(json_str("in Town · 21:40 ★"), "\"in Town · 21:40 ★\"");
    }

    #[test]
    fn the_activity_carries_its_fields() {
        let art = Assets {
            large_image: "region_south_beach",
            large_text: "South Beach",
            small_image: "act_driving",
            small_text: "Driving",
        };
        let json = activity_json(42, 1_700_000_000, "Cruising", Some("in South Beach · 21:40 (Night)"), art, 7);
        assert_eq!(
            json,
            "{\"cmd\":\"SET_ACTIVITY\",\"args\":{\"pid\":42,\"activity\":{\"details\":\"Cruising\",\
             \"state\":\"in South Beach · 21:40 (Night)\",\"timestamps\":{\"start\":1700000000},\
             \"assets\":{\"large_image\":\"region_south_beach\",\"large_text\":\"South Beach\",\
             \"small_image\":\"act_driving\",\"small_text\":\"Driving\"}}},\"nonce\":\"7\"}"
        );
        let menu_art = assets(&Seen::default());
        assert!(!activity_json(1, 1, "In the main menu", None, menu_art, 1).contains("\"state\""));
    }

    #[test]
    fn menu_paused_and_map_states() {
        let menu = Seen {
            play: PlayState::Menu,
            wanted: 3,
            seat: Seat::Driver,
            clock: Some((1, 2)),
            ..Seen::default()
        };
        assert_eq!(texts(&menu), ("In the main menu".into(), None));
        assert_eq!(assets(&menu).large_image, "leila");
        assert_eq!(assets(&menu).small_image, "act_menu");

        let airport = region::RegionInfo { name: "Airport", asset: "region_airport" };
        let paused = Seen { play: PlayState::Paused, region: Some(airport), ..Seen::default() };
        assert_eq!(texts(&paused), ("Paused".into(), Some("in Airport".into())));
        assert_eq!(assets(&paused).large_image, "region_airport");
        assert_eq!(assets(&paused).small_image, "act_paused");

        let map = Seen { play: PlayState::Map, region: Some(airport), ..Seen::default() };
        assert_eq!(texts(&map), ("Checking the map".into(), Some("in Airport".into())));
        assert_eq!(assets(&map).small_image, "act_map");
    }

    #[test]
    fn on_foot_vehicles_wanted_and_activity() {
        assert_eq!(texts(&in_play()).0, "Exploring");
        assert_eq!(assets(&in_play()).small_image, "act_on_foot");

        let driving = Seen { seat: Seat::Driver, vehicle: Some(VehicleKind::Vehicle), ..in_play() };
        assert_eq!(texts(&driving).0, "Cruising");
        assert_eq!(assets(&driving).small_image, "act_driving");

        let plane = Seen { seat: Seat::AircraftPilot, vehicle: Some(VehicleKind::Plane), ..in_play() };
        assert_eq!(texts(&plane).0, "Flying a plane");
        assert_eq!(assets(&plane).small_image, "act_plane");

        let heli = Seen { seat: Seat::AircraftPilot, vehicle: Some(VehicleKind::Helicopter), ..in_play() };
        assert_eq!(texts(&heli).0, "Flying a helicopter");
        assert_eq!(assets(&heli).small_image, "act_helicopter");

        let blimp = Seen { seat: Seat::AircraftPilot, vehicle: Some(VehicleKind::Blimp), ..in_play() };
        assert_eq!(texts(&blimp).0, "Flying a blimp");

        let pax = Seen { seat: Seat::Passenger, vehicle: Some(VehicleKind::Vehicle), ..in_play() };
        assert_eq!(texts(&pax).0, "Riding along");

        let pax_heli = Seen { seat: Seat::Passenger, vehicle: Some(VehicleKind::Helicopter), ..in_play() };
        assert_eq!(texts(&pax_heli).0, "Riding in a helicopter");

        let heist = Seen { activity: activity::lookup("ban_final"), seat: Seat::Driver, ..in_play() };
        assert_eq!(texts(&heist).0, "Pulling a bank heist");
        assert_eq!(assets(&heist).small_image, "act_heist");

        let wanted = Seen { seat: Seat::Driver, wanted: 3, activity: activity::lookup("ban_final"), ..in_play() };
        assert_eq!(texts(&wanted).0, "Evading the cops ★★★");
        assert_eq!(assets(&wanted).small_image, "act_wanted");
        assert_eq!(texts(&Seen { wanted: 9, ..in_play() }).0, "Evading the cops ★★★★★");
    }

    #[test]
    fn the_state_line_from_region_weather_and_clock() {
        let downtown = region::RegionInfo { name: "Downtown", asset: "region_downtown" };
        assert_eq!(texts(&in_play()).1, None, "no region, no weather, no clock");
        assert_eq!(
            texts(&Seen { clock: Some((21, 40)), ..in_play() }).1.as_deref(),
            Some("21:40 (Night)")
        );
        assert_eq!(
            texts(&Seen { clock: Some((7, 5)), ..in_play() }).1.as_deref(),
            Some("07:05 (Dawn)")
        );
        assert_eq!(
            texts(&Seen { clock: Some((14, 15)), ..in_play() }).1.as_deref(),
            Some("14:15 (Afternoon)")
        );
        assert_eq!(
            texts(&Seen { region: Some(downtown), ..in_play() }).1.as_deref(),
            Some("in Downtown")
        );
        let full = Seen {
            region: Some(downtown),
            weather: Some("EXTRASUNNY".into()),
            clock: Some((18, 30)),
            ..in_play()
        };
        assert_eq!(texts(&full).1.as_deref(), Some("in Downtown · Sunny · 18:30 (Evening)"));
        let unknown_w = Seen { region: Some(downtown), weather: Some("type 12".into()), ..in_play() };
        assert_eq!(texts(&unknown_w).1.as_deref(), Some("in Downtown"));
        assert_eq!(clamp_text("a".repeat(200)).chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn the_limiter_sends_changes_at_most_every_15_s() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        assert!(l.due(t0, "a"), "the first is sent");
        l.sent(t0, "a".into());
        assert!(!l.due(t0 + Duration::from_secs(60), "a"), "unchanged is never sent again");
        assert!(!l.due(t0 + Duration::from_secs(14), "b"), "a change waits out the 15 s");
        assert!(l.due(t0 + Duration::from_secs(15), "b"));
        l.sent(t0 + Duration::from_secs(15), "b".into());
        assert!(!l.due(t0 + Duration::from_secs(20), "c"));
    }

    #[test]
    fn the_switches_make_the_plan() {
        let id = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(plan(false, None, false), None, "off: no thread");
        assert_eq!(plan(false, id("123").as_deref(), false), None, "an ID alone does nothing");
        assert_eq!(plan(true, None, false), None, "on without an ID stays off");
        assert_eq!(plan(true, id("abc").as_deref(), false), None, "an ID that is not a number");
        assert_eq!(plan(true, id("").as_deref(), false), None);
        assert_eq!(
            plan(true, id(" \"1234567890123456789\" ").as_deref(), false),
            Some(Plan { app_id: Some("1234567890123456789".into()), log_pos: false })
        );
        assert_eq!(plan(false, None, true), Some(Plan { app_id: None, log_pos: true }), "positions alone");
        assert_eq!(plan(true, None, true), Some(Plan { app_id: None, log_pos: true }));
        assert_eq!(parse_app_id(OsStr::new("123456789012345678901")), None, "too long");
    }
}
