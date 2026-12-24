use std::path::Path;

#[path = "support/code.rs"]
mod code;
use code::code;

#[test]
fn comments_are_left_out_and_literals_kept() {
    let text = "//! doc\nfn a<'a>() { // x\n\n    b(\"// \\\" kept\", '\"', '\\'', r#\"/* \" */\"#); /* a /* b */ c */ d('/')\n}\n";
    assert_eq!(code(text), "fn a<'a>() {\n    b(\"// \\\" kept\", '\"', '\\'', r#\"/* \" */\"#);  d('/')\n}\n");
}

#[test]
fn a_change_of_the_translator_is_decided() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let now: Vec<String> = leila_shader::sources()
        .iter()
        .chain(leila_shader::scoped_sources())
        .map(|name| {
            let text = std::fs::read_to_string(root.join("src").join(name)).unwrap();
            format!("{} {name}", &blake3::hash(code(&text).as_bytes()).to_hex()[..32])
        })
        .collect();
    let decided = std::fs::read_to_string(root.join("tests/translator.txt")).unwrap();
    let decided: Vec<&str> = decided.lines().collect();
    let changed: Vec<&String> = now.iter().filter(|l| !decided.contains(&l.as_str())).collect();
    assert!(
        changed.is_empty() && decided.len() == now.len(),
        "the translator's code changed: does any program get another translation? See `src/identity.rs`, \
         then set these lines in `tests/translator.txt`:\n{}",
        changed.iter().map(|l| format!("{l}\n")).collect::<String>()
    );
}
