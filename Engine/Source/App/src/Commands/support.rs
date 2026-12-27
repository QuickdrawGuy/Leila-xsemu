use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const LOGS: usize = 8;
const HEAD: u64 = 8 << 20;
const TAIL: u64 = 16 << 20;

pub(crate) fn names() -> Vec<String> {
    ["USERNAME", "COMPUTERNAME", "USERDOMAIN"].iter().filter_map(|v| std::env::var(v).ok()).filter(|n| telling(n)).collect()
}

fn telling(name: &str) -> bool {
    const PLAIN: [&str; 14] = [
        "user", "users", "admin", "administrator", "game", "games", "gamer", "player", "windows", "desktop", "default", "home", "test", "leila",
    ];
    let name = name.trim();
    name.chars().count() >= 3 && !PLAIN.iter().any(|p| p.eq_ignore_ascii_case(name))
}

pub(crate) fn clean(text: &str, names: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let line = without_colours(line);
        let line = leila_core::redact::text(&line);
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
    if let Some((who, domain)) = word.split_once('@')
        && !who.is_empty()
        && domain.split('.').count() >= 2
        && domain.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '-'))
        && domain.rsplit('.').next().is_some_and(|p| p.len() >= 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
    {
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
    if let Some((host, port)) = word.split_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && host.split('.').count() == 4
        && host.split('.').all(|p| p.parse::<u8>().is_ok())
        && !matches!(host, "127.0.0.1" | "0.0.0.0")
    {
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

pub(crate) fn newest(mut logs: Vec<PathBuf>) -> Vec<PathBuf> {
    logs.sort_by_key(|p| std::cmp::Reverse(fs::metadata(p).and_then(|m| m.modified()).ok()));
    logs.truncate(LOGS);
    logs
}

pub(crate) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    read_ends(path, HEAD, TAIL)
}

fn read_ends(path: &Path, head: u64, tail: u64) -> std::io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut bytes = Vec::new();
    if len <= head + tail {
        file.read_to_end(&mut bytes)?;
        return Ok(bytes);
    }
    (&mut file).take(head).read_to_end(&mut bytes)?;
    let from = (len - tail) & !1;
    let wide = bytes.starts_with(&[0xFF, 0xFE]);
    let note = format!("\n[... {} MB left out here ...]\n", (from - head) >> 20);
    if wide {
        bytes.extend(note.encode_utf16().flat_map(u16::to_le_bytes));
    } else {
        bytes.extend(note.bytes());
    }
    file.seek(SeekFrom::Start(from))?;
    file.take(tail + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_long_log_keeps_its_two_ends() {
        let path = std::env::temp_dir().join(format!("leila-support-{}.log", std::process::id()));
        std::fs::write(&path, b"startXXXXXXXXXXend").unwrap();
        assert_eq!(read_ends(&path, 5, 13).unwrap(), b"startXXXXXXXXXXend");
        let text = String::from_utf8(read_ends(&path, 5, 4).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(text.starts_with("start\n[...") && text.ends_with("]\nXend"), "{text}");
    }
}
