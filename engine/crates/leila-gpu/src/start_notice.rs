use std::sync::Mutex;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub const BUILD: &str = env!("LEILA_BUILD");

pub fn add(lines: &[&str]) {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).extend(lines.iter().map(|l| l.to_string()));
}
