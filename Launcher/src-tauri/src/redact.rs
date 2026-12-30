use std::borrow::Cow;

fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    let sep = ['/', '\\'];
    for (i, _) in input.match_indices(sep) {
        if i < copied {
            continue;
        }
        if in_word(&input[..i]) || input[..i].ends_with(['_', '-', '.', '/', '\\']) {
            continue;
        }
        if input[i..].starts_with("//")
            && (input[..i].ends_with("http:") || input[..i].ends_with("https:"))
        {
            continue;
        }
        let path = input[i..].trim_start_matches(sep);
        let Some(end) = path.find(sep) else { continue };
        let root = &path[..end];
        if !root.eq_ignore_ascii_case("Users") && !root.eq_ignore_ascii_case("home") {
            continue;
        }
        let rest = path[end..].trim_start_matches(sep);
        let user = rest
            .split(['/', '\\', '"', '\r', '\n', '\t', '\0', '\x1b'])
            .next()
            .unwrap_or_default();
        let user = user.split_once(": ").map_or(user, |(name, _)| name);
        if user.is_empty() || matches!(user, "." | ".." | "<user>") {
            continue;
        }
        let start = input.len() - rest.len();
        out.push_str(&input[copied..start]);
        out.push_str("<user>");
        copied = start + user.len();
    }
    out.push_str(&input[copied..]);
    out
}

fn in_word(before: &str) -> bool {
    let colour = || {
        before
            .strip_suffix('m')
            .is_some_and(|b| b.trim_end_matches(|c: char| c.is_ascii_digit() || c == ';').ends_with("\x1b["))
    };
    before.ends_with(char::is_alphanumeric) && !colour()
}

fn profile_components(profile: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = profile
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    (parts.len() >= 2).then_some(parts)
}

fn component_end(text: &str, component: &str) -> Option<usize> {
    let mut rest = text.char_indices();
    let mut end = 0;
    for wanted in component.chars() {
        let (at, found) = rest.next()?;
        if !found.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
        end = at + found.len_utf8();
    }
    Some(end)
}

fn ends_component(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('.') => chars.next().is_none_or(char::is_whitespace),
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    '/' | '\\' | '"' | '\'' | '\0' | ':' | ',' | ';' | ')' | ']' | '}' | '<' | '>' | '|' | '?' | '*' | '\x1b'
                )
        }
    }
}

fn redact_profile(input: &str, profile: &str) -> String {
    let Some(parts) = profile_components(profile) else {
        return input.to_owned();
    };
    let sep = ['/', '\\'];
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    for (start, _) in input.char_indices() {
        if start < copied {
            continue;
        }
        if in_word(&input[..start]) {
            continue;
        }
        let mut at = start;
        let mut name = start;
        let mut matched = true;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                let after = input[at..].trim_start_matches(sep);
                if after.len() == input.len() - at {
                    matched = false;
                    break;
                }
                at = input.len() - after.len();
            }
            name = at;
            match component_end(&input[at..], part) {
                Some(len) => at += len,
                None => {
                    matched = false;
                    break;
                }
            }
        }
        if matched && ends_component(&input[at..]) {
            out.push_str(&input[copied..name]);
            out.push_str("<user>");
            copied = at;
        }
    }
    out.push_str(&input[copied..]);
    out
}

fn own_profile() -> Option<&'static str> {
    static PROFILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROFILE
        .get_or_init(|| std::env::var("USERPROFILE").ok().filter(|p| !p.trim().is_empty()))
        .as_deref()
}

fn redact(input: &str, profile: Option<&str>) -> String {
    match profile {
        Some(profile) => sanitize_text(&redact_profile(input, profile)),
        None => sanitize_text(input),
    }
}

pub fn text(input: &str) -> Cow<'_, str> {
    if input.contains(['/', '\\']) {
        Cow::Owned(redact(input, own_profile()))
    } else {
        Cow::Borrowed(input)
    }
}

pub fn names() -> Vec<String> {
    ["USERNAME", "COMPUTERNAME", "USERDOMAIN"].iter().filter_map(|v| std::env::var(v).ok()).filter(|n| telling(n)).collect()
}

pub fn telling(name: &str) -> bool {
    const PLAIN: [&str; 14] = [
        "user", "users", "admin", "administrator", "game", "games", "gamer", "player", "windows", "desktop", "default", "home", "test", "leila",
    ];
    let name = name.trim();
    name.chars().count() >= 3 && !PLAIN.iter().any(|p| p.eq_ignore_ascii_case(name))
}

pub fn clean(text: &str, names: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let line = without_colours(line);
        let line = self::text(&line);
        let line = without_folders(&line);
        let line = without_values(&line);
        out.push_str(&without_words(&line, names));
    }
    out
}

fn without_colours(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("\x1b[") {
        out.push_str(&rest[..at]);
        let code = &rest[at + 2..];
        let end = code.find(|c: char| !c.is_ascii_digit() && c != ';').map_or(code.len(), |i| {
            i + code[i..].chars().next().map_or(0, char::len_utf8)
        });
        rest = &code[end..];
    }
    out.push_str(rest);
    out
}

const SEPARATORS: [char; 2] = ['/', '\\'];

fn drive(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

fn file_like(component: &str) -> bool {
    const KINDS: [&str; 44] = [
        "a8", "asi", "bak", "bin", "bmp", "cache", "cfg", "config", "cso", "csv", "dat", "db", "dds", "dll", "dmp", "dxbc", "dxil", "exe",
        "hlsl", "idx", "ini", "jpg", "json", "lib", "lock", "log", "lua", "old", "pak", "part", "pdb", "png", "pso", "rgba", "rpf", "sys",
        "tmp", "toml", "ttf", "txt", "wav", "xml", "zip", "msixvc",
    ];
    component.rsplit_once('.').is_some_and(|(name, kind)| !name.is_empty() && KINDS.iter().any(|k| k.eq_ignore_ascii_case(kind)))
}

fn without_folders(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let fresh = !line[..at].ends_with(|c: char| c.is_alphanumeric() || SEPARATORS.contains(&c));
        if fresh && (rest.starts_with(r"\\?\") || rest.starts_with(r"\\.\") || rest.starts_with(r"\\\\?\\")) && !drive(rest.trim_start_matches(['\\', '?', '.'])) {
            let device = rest.trim_start_matches(['\\', '?', '.']);
            let end = device.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')')).unwrap_or(device.len());
            let kind: Vec<&str> = device[..end].split('#').take(2).collect();
            out.push_str("<device> ");
            out.push_str(&kind.join("#"));
            at = line.len() - device.len() + end;
            continue;
        }
        let share = rest.starts_with(r"\\") && rest.trim_start_matches('\\').starts_with(|c: char| c.is_alphanumeric() || c == '?');
        if fresh && (drive(rest) || share) {
            at += path(rest, &mut out);
            continue;
        }
        let c = rest.chars().next().unwrap_or(' ');
        out.push(c);
        at += c.len_utf8();
    }
    out
}

fn path(text: &str, out: &mut String) -> usize {
    let lead = text.len() - text.trim_start_matches(['\\', '?', '.']).len();
    let first = if drive(&text[lead..]) { lead + 2 } else { 0 };
    let mut last = first;
    let mut end = text.len();
    let mut skip = 0;
    for (i, c) in text.char_indices().skip_while(|&(i, _)| i < first) {
        if i < skip {
            continue;
        }
        let rest = &text[i..];
        if rest.starts_with("<user>") {
            skip = i + "<user>".len();
            continue;
        }
        if SEPARATORS.contains(&c) {
            last = i + 1;
            continue;
        }
        let further = || rest[c.len_utf8()..].split(['"', '<', '>', '|', '*', ':', '\r', '\n', '\t']).next().unwrap_or("").contains(SEPARATORS);
        let over = match c {
            '\'' => !rest[1..].starts_with(char::is_alphanumeric) || !further(),
            '"' | '<' | '>' | '|' | '*' | ':' => true,
            c if c.is_control() => true,
            ' ' | ',' | ';' | ')' | ']' | '}' => {
                file_like(&text[last..i])
                    || drive(rest.trim_start_matches([' ', ',', ';', ')', ']', '}']))
                    || !further()
            }
            _ => false,
        };
        if over {
            end = i;
            break;
        }
    }
    let name = &text[last..end];
    out.push_str("<folder>");
    if file_like(name) {
        out.push('\\');
        out.push_str(name);
    }
    end
}

fn without_values(line: &str) -> String {
    const SECRETS: [&str; 13] = [
        "token", "password", "passwd", "secret", "apikey", "api_key", "authorization", "bearer", "cookie", "gamertag", "xuid", "email", "webhook",
    ];
    let lower = line.to_ascii_lowercase();
    if !SECRETS.iter().any(|s| lower.contains(s)) {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        let hit = SECRETS.iter().filter_map(|s| lower[at..].find(s).map(|i| (at + i, at + i + s.len()))).min();
        let Some((_, word)) = hit else { break };
        let after = &line[word..];
        let gap = after.len() - after.trim_start_matches(['"', '\'', ' ']).len();
        let sign = after[gap..].starts_with(['=', ':']);
        let bearer = lower[..word].ends_with("bearer") && gap > 0;
        if !sign && !bearer {
            out.push_str(&line[at..word]);
            at = word;
            continue;
        }
        let from = word + gap + usize::from(sign);
        let from = line.len() - line[from..].trim_start_matches(' ').len();
        let quote = line[from..].chars().next().filter(|c| matches!(c, '"' | '\''));
        let from = from + quote.map_or(0, char::len_utf8);
        let to = match quote {
            Some(quote) => line[from..].find([quote, '\r', '\n']),
            None => line[from..].find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}')),
        }
        .map_or(line.len(), |i| from + i);
        out.push_str(&line[at..from]);
        let value = &line[from..to];
        if value.eq_ignore_ascii_case("bearer") {
            at = from;
            continue;
        }
        if matches!(value, "" | "true" | "false" | "on" | "off" | "0" | "1") {
            out.push_str(value);
        } else {
            out.push_str("<hidden>");
        }
        at = to.max(word);
    }
    out.push_str(&line[at..]);
    out
}

fn without_words(line: &str, names: &[String]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let fresh = !line[..at].ends_with(char::is_alphanumeric);
        if fresh {
            if let Some(name) = names.iter().find(|n| starts_with_word(rest, n)) {
                out.push_str("<name>");
                at += name.len();
                continue;
            }
            let word = rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '@' | ':'))).unwrap_or(rest.len());
            let word = rest[..word].trim_end_matches(['.', ':', '-']);
            if let Some(hidden) = address(word).or_else(|| internet(word, &line[..at])) {
                out.push_str(hidden);
                at += word.len();
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        out.push(c);
        at += c.len_utf8();
    }
    out
}

fn starts_with_word(text: &str, name: &str) -> bool {
    text.get(..name.len()).is_some_and(|t| t.to_lowercase() == name.to_lowercase())
        && !text[name.len()..].starts_with(char::is_alphanumeric)
}

fn address(word: &str) -> Option<&'static str> {
    if word.split_once('@').is_some_and(|(who, domain)| {
        !who.is_empty()
        && domain.split('.').count() >= 2
        && domain.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '-'))
        && domain.rsplit('.').next().is_some_and(|p| p.len() >= 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
    }) {
        return Some("<mail>");
    }
    if word.len() == 17
        && [":", "-"].iter().any(|sign| {
            let pairs: Vec<&str> = word.split(sign).collect();
            pairs.len() == 6 && pairs.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        return Some("<address>");
    }
    if word.split_once(':').is_some_and(|(host, port)| {
        !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && host.split('.').count() == 4
        && host.split('.').all(|p| p.parse::<u8>().is_ok())
            && !matches!(host, "127.0.0.1" | "0.0.0.0")
    }) {
        return Some("<address>");
    }
    let account = word.len() == 16 && word.starts_with("253") && word.bytes().all(|b| b.is_ascii_digit());
    let hex = word.trim_start_matches("0x").trim_start_matches('0');
    let as_hex = matches!(word.len(), 13 | 15 | 16 | 18) && hex.len() == 13 && hex.starts_with('9') && hex.bytes().all(|b| b.is_ascii_hexdigit());
    (account || as_hex && (word.starts_with("0x") || word.starts_with("0009"))).then_some("<account>")
}

fn internet(word: &str, before: &str) -> Option<&'static str> {
    let numbers: Option<Vec<u8>> = word.split('.').map(|p| p.parse().ok().filter(|_| p.len() == 1 || !p.starts_with('0'))).collect();
    if let Some(n) = numbers.filter(|n| n.len() == 4) {
        let mut from = before.len().saturating_sub(24);
        while !before.is_char_boundary(from) {
            from += 1;
        }
        let said = before[from..].to_ascii_lowercase();
        let version = n[0] < 10 && n.iter().all(|&p| p < 32) || ["version", "build", "driver", "runtime"].iter().any(|w| said.contains(w));
        return (!version && !matches!(n[0], 0 | 127)).then_some("<address>");
    }
    let groups: Vec<&str> = word.split(':').collect();
    let hex = groups.iter().all(|g| g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit()));
    let short = word.contains("::") && groups.iter().filter(|g| !g.is_empty()).count() >= 2;
    (hex && (groups.len() == 8 || (3..8).contains(&groups.len()) && short)).then_some("<address>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn cleaned(line: &str) -> String {
        clean(line, &["Anna.Example".to_owned(), "ANNAS-PC".to_owned()])
    }

    #[test]
    fn folders_go_and_file_names_stay() {
        for (line, kept) in [
            (r"loaded D:\My Games\Anna, private\bin\leila.exe at +0x10", r"loaded <folder>\leila.exe at +0x10"),
            (r#"path="C:\Users\Anna Example\a b\play.log" ok"#, r#"path="<folder>\play.log" ok"#),
            (r"data C:\kern\play data\7952987A is used", r"data <folder> is used"),
            (r"C:\Users\Anna Example", "<folder>"),
            (r"a=C:\x\a.dll, b=E:/y/b.dll; 3/4 done", r"a=<folder>\a.dll, b=<folder>\b.dll; 3/4 done"),
            (r#"{"p":"D:\\Anna\\c.json"}"#, r#"{"p":"<folder>\c.json"}"#),
            (r"on \\NAS\anna\saves\x.bin: denied", r"on <folder>\x.bin: denied"),
            (r"\\?\C:\Anna\y.txt", r"<folder>\y.txt"),
            (r"from D:\Anna.Smith v2\old saves\x.bin now", r"from <folder>\x.bin now"),
            (r"in C:\Users\Anna.Smith", "in <folder>"),
            (r"'C:\Pat O'Neil\a\b.txt' is read, 3/4", r"'<folder>\b.txt' is read, 3/4"),
            (r"pad \\?\hid#vid_054c&pid_0ce6&mi_03#7&2f3a&0&0000#{4d1e55b2} open", r"pad <device> hid#vid_054c&pid_0ce6&mi_03 open"),
        ] {
            assert_eq!(cleaned(line), kept, "{line}");
        }
    }

    #[test]
    fn names_addresses_and_values_go() {
        for (line, kept) in [
            ("host annas-pc, user ANNA.EXAMPLE.", "host <name>, user <name>."),
            ("mail to anna_x@mail.example.com now", "mail to <mail> now"),
            ("pad A0:B1:c2:D3:e4:F5 paired", "pad <address> paired"),
            ("connect 203.0.113.7:443 and 127.0.0.1:80", "connect <address> and 127.0.0.1:80"),
            ("account 2533274812345678 signed in", "account <account> signed in"),
            (r#"{"access_token": "abc.def", "n": 1}"#, r#"{"access_token": "<hidden>", "n": 1}"#),
            ("Authorization: Bearer abcdef", "Authorization: Bearer <hidden>"),
            ("NEXUS_APIKEY=zzz end", "NEXUS_APIKEY=<hidden> end"),
            (r#"password = "two words, one's own" end"#, r#"password = "<hidden>" end"#),
            ("gamertag: 'Anna the \"Great\"' joined", "gamertag: '<hidden>' joined"),
            ("ping 192.168.1.20 and 84.115.33.7.", "ping <address> and <address>."),
            ("listens on fe80::1c2d:33ff:fe44:5566 and 2001:db8:0:1:1:1:1:1", "listens on <address> and <address>"),
            ("user 0x9000001234567 and 00090000abcdef12", "user <account> and <account>"),
        ] {
            assert_eq!(cleaned(line), kept, "{line}");
        }
    }

    #[test]
    fn what_a_report_needs_stays() {
        for line in [
            "2026-12-26T06:28:23.920479Z  INFO leila_gpu::perf_flags: perf: heap hold (LEILA_HEAP_HOLD) on=true\r\n",
            "version 1.0.2.1, 58.2 ms/frame, 6469 draws/frame, card about 99% busy",
            "shader 71883e40620a567a cs_6_6 at title+0x19f4f58",
            "https://example.org/a/b data/users/mesh 12/30 token budget 50",
            "secret = off",
            "FSR 3.1.4.0 loaded, driver 32.0.15.6094, runtime version 12.8.0.1, at 12:30:45",
            "leila_gpu::perf_flags ab::x face::",
        ] {
            assert_eq!(cleaned(line), line);
        }
        assert_eq!(cleaned("\x1b[2m12:00\x1b[0m \x1b[33m WARN\x1b[0m x\n"), "12:00  WARN x\n");
    }

    #[test]
    fn everyday_names_make_no_holes() {
        assert!(telling("Anna.Example") && telling("DESKTOP-4F2A1"));
        assert!(!telling("user") && !telling("Player") && !telling("PC") && !telling(""));
    }

    #[test]
    fn profile_folders_are_masked_by_place_and_by_path() {
        assert_eq!(sanitize_text(r"D:\uSeRs\Example Name\logs"), r"D:\uSeRs\<user>\logs");
        assert_eq!(sanitize_text(r"C:\Users\Example Name: access denied"), r"C:\Users\<user>: access denied");
        assert_eq!(sanitize_text("https://users/example/log"), "https://users/example/log");
        let line = r"C:\Users\Bob\x and D:\Profiles\Alice\y";
        assert_eq!(redact(line, Some(r"D:\Profiles\Alice")), r"C:\Users\<user>\x and D:\Profiles\<user>\y");
        assert_eq!(redact_profile(r"D:\Profiles\Alice2\file", r"D:\Profiles\Alice"), r"D:\Profiles\Alice2\file");
    }

    fn part(source: &str, name: &str) -> String {
        let lines: Vec<&str> = source.lines().map(str::trim_end).collect();
        let head = |l: &str| ["", "pub ", "pub(crate) "].iter().any(|p| ["fn", "const"].iter().any(|k| {
            l.strip_prefix(&format!("{p}{k} {name}")).is_some_and(|r| r.starts_with(['(', '<', ':']))
        }));
        let from = lines.iter().position(|l| head(l)).unwrap_or_else(|| panic!("{name} is gone"));
        let to = if lines[from].ends_with(';') { from } else { from + lines[from..].iter().position(|l| *l == "}").unwrap() };
        let kept: String = lines[from..=to].iter().filter(|l| !l.trim().starts_with("//")).flat_map(|l| l.split_whitespace()).collect();
        kept.trim_start_matches("pub(crate)").trim_start_matches("pub").replace("leila_core::redact::text(", "self::text(")
    }

    #[test]
    fn the_engine_cleans_its_lines_the_same_way() {
        let Some(engine) = std::env::var_os("LEILA_ENGINE_SRC").map(std::path::PathBuf::from) else { return };
        let read = |file: &str| std::fs::read_to_string(engine.join(file)).unwrap();
        let theirs = read("crates/leila-core/src/redact.rs") + "\n" + &read("apps/leila/src/support.rs");
        let ours = include_str!("redact.rs");
        for name in PARTS {
            assert_eq!(part(ours, name), part(&theirs, name), "{name}");
        }
        assert_eq!(format!("{:x}", Sha256::digest(part(&theirs, "address"))), ADDRESS);
    }

    const PARTS: &[&str] = &["sanitize_text", "in_word", "profile_components", "component_end", "ends_component", "redact_profile", "own_profile", "redact", "text", "names", "telling", "clean", "without_colours", "SEPARATORS", "drive", "file_like", "without_folders", "path", "without_values", "without_words", "starts_with_word", "internet"];
    const ADDRESS: &str = "bbcd8b4f590971b11975b117cae0561a354ad0d7d745ccd9aecb6793b22d7b12";
}
