pub(super) fn code(text: &str) -> String {
    let text = text.replace('\r', "");
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let len = if rest.starts_with(b"//") {
            at += rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            continue;
        } else if rest.starts_with(b"/*") {
            let (mut depth, mut end) = (1, 2);
            while depth > 0 {
                match &rest[end..] {
                    [b'/', b'*', ..] => (depth, end) = (depth + 1, end + 2),
                    [b'*', b'/', ..] => (depth, end) = (depth - 1, end + 2),
                    _ => end += 1,
                }
            }
            at += end;
            continue;
        } else if rest[0] == b'"' {
            1 + quoted(&rest[1..], b'"')
        } else if rest[0] == b'r' && !(at > 0 && word(bytes[at - 1]) && !matches!(bytes[at - 1], b'b' | b'c')) {
            raw(rest).unwrap_or(1)
        } else if rest.starts_with(b"'\\") {
            1 + quoted(&rest[1..], b'\'')
        } else if rest[0] == b'\'' {
            let len = std::str::from_utf8(&rest[1..]).ok().and_then(|s| s.chars().next()).map_or(1, char::len_utf8);
            if rest.get(1 + len) == Some(&b'\'') { len + 2 } else { 1 }
        } else {
            1
        };
        out.extend_from_slice(&rest[..len]);
        at += len;
    }
    let out = String::from_utf8(out).unwrap();
    out.lines().map(str::trim_end).filter(|l| !l.is_empty()).map(|l| format!("{l}\n")).collect()
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn quoted(rest: &[u8], end: u8) -> usize {
    let mut at = 0;
    while rest[at] != end {
        at += if rest[at] == b'\\' { 2 } else { 1 };
    }
    at + 1
}

fn raw(rest: &[u8]) -> Option<usize> {
    let marks = rest[1..].iter().take_while(|&&b| b == b'#').count();
    if rest.get(1 + marks) != Some(&b'"') {
        return None;
    }
    let end = [&b"\""[..], &vec![b'#'; marks]].concat();
    let from = marks + 2;
    Some(from + rest[from..].windows(end.len()).position(|w| w == end)? + end.len())
}
