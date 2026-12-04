use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const SHADERS: &str = "known-shaders.bin";
const PIPELINES: &str = "known-pipelines.bin";
const EARLY: &str = "early-pipelines.txt";

fn folder() -> Result<PathBuf> {
    let cfg = leila_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

fn entries(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(head) = bytes.get(at..at + 4) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(entry) = bytes.get(at + 4..at + 4 + size) else { break };
        out.push(entry);
        at += 4 + size;
    }
    out
}

fn shaders_of(entry: &[u8]) -> Option<Vec<(u8, [u8; 32])>> {
    let (&count, mut rest) = entry.get(16..)?.split_first()?;
    let mut out = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let (head, after) = rest.split_first_chunk::<33>()?;
        rest = after;
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..]);
        out.push((head[0], hash));
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn known_shaders(path: &Path) -> HashSet<[u8; 32]> {
    let data = std::fs::read(path).unwrap_or_default();
    let mut out = HashSet::new();
    let mut at = 0;
    while let Some(head) = data.get(at..at + 37) {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
        if at + 37 + size > data.len() {
            break;
        }
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..33]);
        out.insert(hash);
        at += 37 + size;
    }
    out
}

pub fn seed(paths: Vec<PathBuf>, starter: &Path) -> Result<()> {
    let list = std::fs::read(starter).with_context(|| format!("reading {}", starter.display()))?;
    let dir = folder()?;
    std::fs::create_dir_all(&dir)?;
    let have = std::fs::read(dir.join(PIPELINES)).unwrap_or_default();
    let have_keys: HashSet<&[u8]> = entries(&have).into_iter().filter_map(|e| e.get(..16)).collect();
    let mut have_shaders = known_shaders(&dir.join(SHADERS));
    let wanted: Vec<&[u8]> = entries(&list).into_iter().filter(|e| e.get(..16).is_some_and(|k| !have_keys.contains(k))).collect();
    let mut need: HashMap<[u8; 32], u8> = HashMap::new();
    for e in &wanted {
        for (stage, hash) in shaders_of(e).unwrap_or_default() {
            if !have_shaders.contains(&hash) {
                need.insert(hash, stage);
            }
        }
    }
    let mut found = 0;
    if !need.is_empty() {
        let mut out = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(SHADERS))?;
        for root in &crate::default_paths(paths)? {
            for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
                if need.is_empty() {
                    break;
                }
                if !entry.file_type().is_file()
                    || entry.metadata().map_or(0, |m| m.len()) > crate::shader::MAX_FILE
                    || !crate::translate::may_hold_shaders(entry.path())
                {
                    continue;
                }
                let Ok(data) = std::fs::read(entry.path()) else { continue };
                for job in crate::shader::sources(&data) {
                    let Some(bytes) = job.bytes() else { continue };
                    let hash = *blake3::hash(&bytes).as_bytes();
                    let Some(stage) = need.remove(&hash) else { continue };
                    let mut record = Vec::with_capacity(37 + bytes.len());
                    record.push(stage);
                    record.extend_from_slice(&hash);
                    record.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    record.extend_from_slice(&bytes);
                    out.write_all(&record)?;
                    have_shaders.insert(hash);
                    found += 1;
                }
            }
        }
        out.flush()?;
    }
    let mut added = 0;
    let mut early = std::fs::read_to_string(dir.join(EARLY)).unwrap_or_default();
    let early_keys: HashSet<String> = early.lines().map(str::to_owned).collect();
    let mut pipelines = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(PIPELINES))?;
    for e in entries(&list) {
        let Some(key) = e.get(..16) else { continue };
        let complete = shaders_of(e).is_some_and(|s| s.iter().all(|(_, h)| have_shaders.contains(h)));
        if !complete {
            continue;
        }
        if !have_keys.contains(key) {
            pipelines.write_all(&(e.len() as u32).to_le_bytes())?;
            pipelines.write_all(e)?;
            added += 1;
        }
        let key = hex(key);
        if !early_keys.contains(&key) {
            if !early.is_empty() && !early.ends_with('\n') {
                early.push('\n');
            }
            early.push_str(&key);
            early.push('\n');
        }
    }
    pipelines.flush()?;
    std::fs::write(dir.join(EARLY), early)?;
    println!("starter pipelines: {added} added, {found} shaders taken from the game's files, {} not found", need.len());
    Ok(())
}
