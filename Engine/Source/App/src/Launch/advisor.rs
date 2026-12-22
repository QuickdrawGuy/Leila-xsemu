#[cfg(windows)]
pub fn check(
    heap: Option<Option<u32>>,
    title_exe: Option<&std::path::Path>,
    cli_series_s: Option<bool>,
    resolution_chosen: Option<bool>,
) {
    if std::env::var("LEILA_NO_ADVISOR").is_ok_and(|v| v.trim() == "1") {
        return;
    }

    if let Some(heap_mb) = heap {
        if heap_mb.is_none_or(|mb| mb < 1024) {
            let recommended = nv_heap_recommend_mb(leila_gpu::high_performance_adapter_vram_mb());
            eprintln!("{}", leila_core::i18n::text("advisor.nv_heap_warn"));
            eprintln!("{}", nv_heap_fix(std::env::current_exe().ok().as_deref(), recommended));
        }
    }

    if let Some((configured, rated)) = check_ram_below_rated() {
        eprintln!("{}", leila_core::i18n::format("advisor.ram_below_rated", &[&configured, &rated]));
    }

    if let Some(exe) = title_exe {
        let chosen = resolution_chosen.unwrap_or_else(|| resolution_chosen_now(exe));
        let settings_path = crate::run::title_settings_path(exe);
        let menu_series_s = || settings_path.as_deref().and_then(leila_hle::settings::chosen_console);
        if let Some(gb) = low_vram_warning_gb(cli_series_s, menu_series_s, chosen, low_vram_gb) {
            eprintln!("{}", leila_core::i18n::format("advisor.low_vram_4k", &[&gb]));
        }
    }
}

pub(crate) fn resolution_chosen_now(exe: &std::path::Path) -> bool {
    let settings = crate::run::title_settings_path(exe).and_then(|p| std::fs::read_to_string(p).ok());
    resolution_chosen_in(|key| std::env::var(key).ok(), settings.as_deref())
}

fn low_vram_warning_gb(
    command_line: Option<bool>,
    menu: impl FnOnce() -> Option<bool>,
    resolution_chosen: bool,
    low_vram_gb: impl FnOnce() -> Option<u64>,
) -> Option<u64> {
    if defaults_to_4k(command_line, menu) && !resolution_chosen {
        low_vram_gb()
    } else {
        None
    }
}

#[cfg(windows)]
fn low_vram_gb() -> Option<u64> {
    is_low_vram(main_adapter_vram()?)
}

#[cfg(windows)]
fn main_adapter_vram() -> Option<u64> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
        IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
    };
    use windows::core::Interface;
    let mut adapters: Vec<(bool, u64)> = Vec::new();
    let mut add = |a: &IDXGIAdapter1| {
        if let Ok(d) = unsafe { a.GetDesc1() } {
            let software = d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            adapters.push((software, d.DedicatedVideoMemory as u64));
        }
    };
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };
    if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
        let mut i = 0;
        while let Ok(a) = unsafe {
            f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        } {
            add(&a);
            i += 1;
        }
        pick_vram(&adapters, true)
    } else {
        let mut i = 0;
        while let Ok(a) = unsafe {
            factory.EnumAdapters1(i)
        } {
            add(&a);
            i += 1;
        }
        pick_vram(&adapters, false)
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
const MIN_CARD_BYTES: u64 = 3 << 29;

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn pick_vram(adapters: &[(bool, u64)], in_preference_order: bool) -> Option<u64> {
    let mut cards = adapters
        .iter()
        .filter(|&&(software, bytes)| !software && bytes >= MIN_CARD_BYTES)
        .map(|&(_, bytes)| bytes);
    if in_preference_order { cards.next() } else { cards.max() }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
const LOW_VRAM_GIB: u64 = 8;

#[cfg_attr(not(windows), allow(dead_code))]
fn is_low_vram(bytes: u64) -> Option<u64> {
    const GIB: u64 = 1 << 30;
    let gib = bytes.saturating_add(GIB / 2) / GIB;
    (2..=LOW_VRAM_GIB).contains(&gib).then_some(gib)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn defaults_to_4k(command_line: Option<bool>, menu: impl FnOnce() -> Option<bool>) -> bool {
    !command_line.or_else(menu).unwrap_or(false)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn valid_output_size(value: &str) -> bool {
    let value = value.trim();
    let value = if value.eq_ignore_ascii_case("4k") || value.eq_ignore_ascii_case("2160p") {
        "3840x2160"
    } else if value.eq_ignore_ascii_case("1440p") {
        "2560x1440"
    } else if value.eq_ignore_ascii_case("1080p") {
        "1920x1080"
    } else if value.eq_ignore_ascii_case("936p") {
        "1664x936"
    } else if value.eq_ignore_ascii_case("720p") {
        "1280x720"
    } else {
        value
    };
    leila_game::settings::SETTINGS
        .iter()
        .find(|setting| setting.env == Some("LEILA_RESOLUTION"))
        .is_some_and(|setting| setting.choices.iter().any(|choice| choice.text.eq_ignore_ascii_case(value)))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn resolution_chosen_in(
    env: impl Fn(&str) -> Option<String>,
    settings: Option<&str>,
) -> bool {
    ["LEILA_NATIVE_OUTPUT", "LEILA_NATIVE_SIZE", "LEILA_RESOLUTION"]
        .iter()
        .any(|key| env(key).is_some_and(|value| valid_output_size(&value)))
        || settings.is_some_and(ini_resolution_set)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn ini_resolution_set(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.split([';', '#']).next().unwrap_or("").trim();
        line.split_once('=')
            .is_some_and(|(key, value)| key.trim().eq_ignore_ascii_case("resolution") && valid_output_size(value))
    })
}

#[cfg(any(windows, test))]
fn nv_heap_recommend_mb(vram_mb: Option<u64>) -> u32 {
    match vram_mb {
        Some(mb) if mb > 0 && mb <= 10 * 1024 => 1024,
        _ => 2048,
    }
}

#[cfg(any(windows, test))]
fn nv_heap_fix(exe: Option<&std::path::Path>, mb: u32) -> String {
    let exe = exe.map_or_else(|| "leila.exe".to_owned(), |path| path.display().to_string());
    leila_core::i18n::format("advisor.nv_heap_fix", &[&nv_heap_command(&exe, mb)])
}

#[cfg(any(windows, test))]
fn nv_heap_command(exe: &str, mb: u32) -> String {
    let bare = exe
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '\\' | ':' | '.' | '_' | '-'));
    if bare {
        return format!("{exe} nv-profile --mb {mb}");
    }
    let mut quoted = String::with_capacity(exe.len() + 2);
    for c in exe.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    format!("& '{quoted}' nv-profile --mb {mb}")
}

#[cfg(not(windows))]
pub fn check(
    _heap: Option<Option<u32>>,
    _title_exe: Option<&std::path::Path>,
    _cli_series_s: Option<bool>,
    _resolution_chosen: Option<bool>,
) {
}

#[cfg(windows)]
fn check_ram_below_rated() -> Option<(u16, u16)> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    unsafe extern "system" {
        fn GetSystemFirmwareTable(
            provider: u32,
            id: u32,
            buf: *mut u8,
            size: u32,
        ) -> u32;
    }
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if !(16..=4 * 1024 * 1024).contains(&size) {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr(), size) };
    if got < 16 || got > size {
        return None;
    }
    parse_smbios_ram_below_rated(&buf[8..got as usize])
}

fn parse_smbios_ram_below_rated(data: &[u8]) -> Option<(u16, u16)> {
    let mut i = 0usize;
    let mut worst: Option<(u16, u16)> = None;
    while i + 4 <= data.len() {
        let kind = data[i];
        let len = data[i + 1] as usize;
        if len < 4 || i + len > data.len() {
            break;
        }
        if kind == 17 && len >= 0x22 {
            let mem_size = u16::from_le_bytes([data[i + 0x0C], data[i + 0x0D]]);
            let rated = u16::from_le_bytes([data[i + 0x15], data[i + 0x16]]);
            let configured = u16::from_le_bytes([data[i + 0x20], data[i + 0x21]]);
            if mem_size != 0
                && mem_size != 0xFFFF
                && (2400..20000).contains(&rated)
                && configured >= 1600
                && configured.saturating_add(200) < rated
            {
                worst = Some(match worst {
                    Some((c, r)) if c <= configured => (c, r),
                    _ => (configured, rated),
                });
            }
        }
        let mut j = i + len;
        let mut terminated = false;
        while j + 1 < data.len() {
            if data[j] == 0 && data[j + 1] == 0 {
                j += 2;
                terminated = true;
                break;
            }
            j += 1;
        }
        if !terminated {
            break;
        }
        i = j;
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::parse_smbios_ram_below_rated;

    use super::{nv_heap_command, nv_heap_recommend_mb};

    #[test]
    fn heap_command_is_the_bare_path_when_no_quoting_is_needed() {
        assert_eq!(
            nv_heap_command(r"D:\Games\Leila\bin\leila.exe", 2048),
            r"D:\Games\Leila\bin\leila.exe nv-profile --mb 2048"
        );
        assert_eq!(
            nv_heap_command(r"D:\Games\Leila\bin\leila.exe", 1024),
            r"D:\Games\Leila\bin\leila.exe nv-profile --mb 1024"
        );
    }

    #[test]
    fn heap_command_single_quotes_a_path_with_a_space() {
        assert_eq!(
            nv_heap_command(r"C:\Games\My Leila\Leila\bin\leila.exe", 2048),
            r"& 'C:\Games\My Leila\Leila\bin\leila.exe' nv-profile --mb 2048"
        );
    }

    #[test]
    fn heap_command_keeps_dollar_literal_and_doubles_single_quotes() {
        assert_eq!(
            nv_heap_command(r"D:\$old\O'Neil\leila.exe", 2048),
            r"& 'D:\$old\O''Neil\leila.exe' nv-profile --mb 2048"
        );
        assert_eq!(
            nv_heap_command("D:\\a`b\\O\u{2019}s\\leila.exe", 2048),
            "& 'D:\\a`b\\O\u{2019}\u{2019}s\\leila.exe' nv-profile --mb 2048"
        );
    }

    #[test]
    fn heap_fix_without_a_path_still_gives_a_command() {
        assert!(super::nv_heap_fix(None, 2048).ends_with("leila.exe nv-profile --mb 2048"));
        assert!(super::nv_heap_fix(None, 1024).ends_with("leila.exe nv-profile --mb 1024"));
    }

    #[test]
    fn the_shader_heap_recommendation_sizes_itself_to_a_low_vram_card() {
        assert_eq!(nv_heap_recommend_mb(Some(6 * 1024)), 1024);
        assert_eq!(nv_heap_recommend_mb(Some(8 * 1024)), 1024);
        assert_eq!(nv_heap_recommend_mb(Some(10 * 1024)), 1024);
        assert_eq!(nv_heap_recommend_mb(Some(12 * 1024)), 2048);
        assert_eq!(nv_heap_recommend_mb(Some(16 * 1024)), 2048);
        assert_eq!(nv_heap_recommend_mb(None), 2048);
        assert_eq!(nv_heap_recommend_mb(Some(0)), 2048);
    }

    fn type17(mem_size: u16, rated: u16, configured: u16, strings: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 0x28];
        t[0] = 17;
        t[1] = t.len() as u8;
        t[0x0C..0x0E].copy_from_slice(&mem_size.to_le_bytes());
        t[0x15..0x17].copy_from_slice(&rated.to_le_bytes());
        t[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        if strings.is_empty() {
            t.extend_from_slice(&[0, 0]);
        } else {
            t.extend_from_slice(strings);
            t.push(0);
        }
        t
    }

    #[test]
    fn detects_xmp_off_and_picks_slowest_populated_dimm() {
        let mut table = Vec::new();
        table.extend_from_slice(&[0, 8, 0, 0, 0, 0, 0, 0]);
        table.extend_from_slice(b"BIOS\0\0");
        table.extend_from_slice(&type17(16384, 3200, 3200, b"DIMM_A1\0"));
        assert_eq!(parse_smbios_ram_below_rated(&table), None);

        table.extend_from_slice(&type17(16384, 3600, 2666, b"DIMM_A2\0"));
        table.extend_from_slice(&type17(16384, 3200, 2133, b"DIMM_B2\0"));
        assert_eq!(parse_smbios_ram_below_rated(&table), Some((2133, 3200)));
    }

    #[test]
    fn ignores_empty_and_unknown_size_slots() {
        let mut table = Vec::new();
        table.extend_from_slice(&type17(0, 3200, 2133, &[]));
        table.extend_from_slice(&type17(0xFFFF, 3200, 2133, &[]));
        assert_eq!(parse_smbios_ram_below_rated(&table), None);
    }

    #[test]
    fn ignores_out_of_range_configured_speeds_without_overflowing() {
        for configured in [u16::MAX - 100, u16::MAX] {
            let table = type17(16384, 3200, configured, &[]);
            assert_eq!(parse_smbios_ram_below_rated(&table), None);
        }
    }

    #[test]
    fn handles_truncated_and_malformed_tables_without_panicking() {
        assert_eq!(parse_smbios_ram_below_rated(&[]), None);
        assert_eq!(parse_smbios_ram_below_rated(&[17, 2, 0, 0]), None);
        assert_eq!(parse_smbios_ram_below_rated(&[17, 0x28, 0, 0, 0, 0]), None);
        let mut unterminated = type17(16384, 3200, 2133, &[]);
        unterminated.pop();
        assert_eq!(parse_smbios_ram_below_rated(&unterminated), Some((2133, 3200)));
    }
}

#[cfg(test)]
mod low_vram_tests {
    use super::{
        defaults_to_4k, ini_resolution_set, is_low_vram, low_vram_warning_gb, pick_vram,
        resolution_chosen_in, valid_output_size,
    };

    const GIB: u64 = 1 << 30;

    #[test]
    fn low_vram_thresholds() {
        assert_eq!(is_low_vram(6 * GIB), Some(6));
        assert_eq!(is_low_vram(8 * GIB), Some(8));
        assert_eq!(is_low_vram(12 * GIB), None);
        assert_eq!(is_low_vram(512 << 20), None);
        assert_eq!(is_low_vram(u64::MAX), None);
    }

    #[test]
    fn ini_resolution_ignores_defaults_and_comments() {
        assert!(!ini_resolution_set("resolution = default\n"));
        assert!(!ini_resolution_set("; resolution = 1920x1080\n"));
        assert!(!ini_resolution_set("frame_rate = 60\n"));
        assert!(ini_resolution_set("[picture]\nresolution = 1920x1080 ; mine\n"));
        assert!(ini_resolution_set("Resolution=2560x1440"));
        assert!(ini_resolution_set("resolution = 3840x2160"));
        assert!(ini_resolution_set("resolution = 1080p"));
        assert!(!ini_resolution_set("resolution = invalid"));
    }

    #[test]
    fn output_sizes_offered_by_the_title_are_recognized() {
        for ok in ["1920x1080", "1080p", "720p", "1664x936", "2560x1440", "3440x1440", "3840x2160", "4k"] {
            assert!(valid_output_size(ok), "{ok}");
        }
        for bad in ["", "default", "junk", "123x456", "  "] {
            assert!(!valid_output_size(bad), "{bad:?}");
        }
    }

    #[test]
    fn hybrid_laptop_picks_a_discrete_adapter() {
        let igpu = (false, 512 << 20);
        let rtx = (false, 6 * GIB);
        let warp = (true, 0);
        assert_eq!(pick_vram(&[rtx, igpu, warp], true), Some(6 * GIB));
        assert_eq!(pick_vram(&[igpu, rtx, warp], false), Some(6 * GIB));
        assert_eq!(pick_vram(&[igpu, rtx, warp], true), Some(6 * GIB));
        assert_eq!(pick_vram(&[warp], true), None);
        assert_eq!(pick_vram(&[igpu, warp], true), None);
        assert_eq!(pick_vram(&[warp, igpu], false), None);
        assert_eq!(pick_vram(&[], true), None);
    }

    #[test]
    fn only_the_series_x_defaults_to_4k() {
        assert!(defaults_to_4k(None, || None));
        assert!(defaults_to_4k(None, || Some(false)));
        assert!(!defaults_to_4k(None, || Some(true)));
        assert!(defaults_to_4k(Some(false), || Some(true)));
        assert!(!defaults_to_4k(Some(true), || Some(false)));
    }

    #[test]
    fn resolution_is_chosen_from_environment_or_title_settings() {
        let none = |_: &str| None;
        assert!(!resolution_chosen_in(none, None));
        assert!(!resolution_chosen_in(none, Some("resolution = default\n")));
        assert!(resolution_chosen_in(none, Some("resolution = 1920x1080\n")));
        for var in ["LEILA_RESOLUTION", "LEILA_NATIVE_OUTPUT", "LEILA_NATIVE_SIZE"] {
            let env = |key: &str| (key == var).then(|| "1920x1080".to_string());
            assert!(resolution_chosen_in(env, None), "{var}");
            let alias = |key: &str| (key == var).then(|| "1080p".to_string());
            assert!(resolution_chosen_in(alias, None), "{var} alias");
            let blank = |key: &str| (key == var).then(|| " ".to_string());
            assert!(!resolution_chosen_in(blank, None), "{var} blank");
            let invalid = |key: &str| (key == var).then(|| "junk".to_string());
            assert!(!resolution_chosen_in(invalid, None), "{var} invalid");
        }
    }

    #[test]
    fn dxgi_probe_is_skipped_when_series_s_or_a_resolution_is_selected() {
        assert_eq!(
            low_vram_warning_gb(
                Some(true),
                || panic!("menu should not be read when the CLI selects Series S"),
                false,
                || panic!("DXGI must not run for Series S"),
            ),
            None,
        );
        assert_eq!(
            low_vram_warning_gb(None, || Some(true), false, || panic!("DXGI must not run for menu-selected Series S")),
            None,
        );
        assert_eq!(
            low_vram_warning_gb(None, || None, true, || panic!("DXGI must not run when a resolution is already selected")),
            None,
        );
    }

    #[test]
    fn dxgi_probe_runs_only_when_a_default_4k_warning_is_needed() {
        let mut probes = 0;
        assert_eq!(
            low_vram_warning_gb(None, || None, false, || {
                probes += 1;
                Some(6)
            }),
            Some(6),
        );
        assert_eq!(probes, 1);
    }

    #[test]
    fn eight_gib_series_x_warning_disappears_after_the_recommended_1080p_choice() {
        let before = low_vram_warning_gb(None, || None, false, || is_low_vram(8 * GIB));
        assert_eq!(before, Some(8));

        let accepted_recommendation = "resolution = 1080p\n";
        let resolution_chosen = resolution_chosen_in(|_| None, Some(accepted_recommendation));
        let after = low_vram_warning_gb(
            None,
            || None,
            resolution_chosen,
            || panic!("DXGI must not run after accepting the 1080p recommendation"),
        );
        assert_eq!(after, None);
    }
}
