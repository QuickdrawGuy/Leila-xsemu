use super::*;
use std::collections::HashMap;
use std::path::Path;

const COATED: [u32; 6] = [1, 13, 14, 15, 16, 29];

#[derive(Clone)]
struct Picture {
    size: [u32; 2],
    format: u32,
    bytes: Vec<u8>,
}

impl Picture {
    fn words(&self) -> Vec<u32> {
        self.bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    fn halves(&self) -> Vec<[f32; 2]> {
        let texel = self.bytes.len() / (self.size[0] * self.size[1]) as usize;
        let at = |b: &[u8], i: usize| half(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]));
        self.bytes.chunks_exact(texel).map(|b| [at(b, 0), at(b, 1)]).collect()
    }

    fn colours(&self) -> Option<Vec<V>> {
        match self.format {
            26 => Some(self.words().into_iter().map(unpack).collect()),
            9 | 10 => Some(
                self.bytes
                    .chunks_exact(8)
                    .map(|b| std::array::from_fn(|i| half(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]))))
                    .collect(),
            ),
            _ => None,
        }
    }
}

fn half(h: u16) -> f32 {
    let (e, m) = (u32::from(h >> 10 & 31), f32::from(h & 1023) / 1024.0);
    let v = match e {
        0 => m * 2f32.powi(-14),
        31 => 65504.0,
        _ => (1.0 + m) * 2f32.powi(e as i32 - 15),
    };
    if h & 0x8000 == 0 { v } else { -v }
}

#[derive(Default)]
struct Recorded {
    pictures: HashMap<(String, String, String), Picture>,
    constants: HashMap<(String, String), Vec<u32>>,
}

impl Recorded {
    fn picture(&self, programs: &[&str], role: &str, place: &str) -> Option<&Picture> {
        programs.iter().find_map(|p| self.pictures.get(&((*p).to_owned(), role.to_owned(), place.to_owned())))
    }
}

fn after<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {name} "))? + name.len() + 2;
    line[at..].split_whitespace().next()
}

fn place_of(line: &str) -> Option<String> {
    let at = line.find(" place ")? + 7;
    let words: Vec<&str> = line[at..].split_whitespace().take(2).collect();
    match words[..] {
        ["target", n] => Some(format!("target {n}")),
        [_, entry] => entry.strip_prefix('t').map(str::to_owned),
        _ => None,
    }
}

fn read(folder: &Path) -> Result<Vec<Recorded>, String> {
    let text = |name: &str| std::fs::read_to_string(folder.join(name)).map_err(|e| format!("{name}: {e}"));
    let packs = text("packs.txt")?;
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    let mut names: HashMap<&str, Vec<&str>> = HashMap::new();
    for line in packs.lines() {
        let mut words = line.split_whitespace();
        if let Some(name) = words.next() {
            names.insert(name, words.collect());
        }
    }
    let mut bytes = |name: &str| -> Option<(Vec<u8>, Vec<u32>)> {
        let words = names.get(name)?;
        let numbers: Vec<u32> = words[1..].iter().filter_map(|w| w.parse().ok()).collect();
        if !files.contains_key(words[0]) {
            files.insert(words[0].to_owned(), std::fs::read(folder.join(words[0])).ok()?);
        }
        let (first, len) = (*numbers.first()? as usize, *numbers.get(1)? as usize);
        Some((files[words[0]].get(first..first + len)?.to_vec(), numbers[2..].to_vec()))
    };
    let mut frames: std::collections::BTreeMap<u64, Recorded> = std::collections::BTreeMap::new();
    let (mut now, mut program) = (0u64, String::new());
    for line in text("index.txt")?.lines() {
        if line.starts_with("exec ") {
            now = after(line, "frame").and_then(|f| f.parse().ok()).unwrap_or(0);
            let stages = after(line, "program").unwrap_or("");
            program = stages.rsplit(',').next().unwrap_or("").rsplit(':').next().unwrap_or("").to_owned();
        } else if let Some(place) = place_of(line) {
            let frame = frames.entry(now).or_default();
            if line.starts_with("  copy file ") {
                let (Some(name), Some(role)) = (after(line, "file"), after(line, "role")) else { continue };
                let Some((data, shape)) = bytes(name) else { continue };
                let [w, h, _, pitch, _] = shape[..] else { continue };
                let whole = after(line, "box").is_some_and(|b| b == format!("0,0,{w},{h}"))
                    && after(line, "size").is_some_and(|s| s.starts_with(&format!("{w}x{h}x")));
                if !whole {
                    return Err("the textures are cropped; the cleaner needs them whole".to_owned());
                }
                let format = after(line, "format").and_then(|f| f.parse().ok()).unwrap_or(0);
                let row = (w * texel_of(format).ok_or(format!("format {format} at {place}"))?) as usize;
                let tight = data.chunks(pitch as usize).take(h as usize).flat_map(|r| &r[..row]).copied().collect();
                frame
                    .pictures
                    .insert((program.clone(), role.to_owned(), place), Picture { size: [w, h], format, bytes: tight });
            } else if line.starts_with("  constants ") {
                let name = ["submission", "bind"].iter().find_map(|k| after(line, k).filter(|n| *n != "-"));
                let Some((data, _)) = name.and_then(&mut bytes) else { continue };
                let words = data.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
                frame.constants.insert((program.clone(), place), words);
            }
        }
    }
    Ok(frames.into_values().collect())
}

fn texel_of(format: u32) -> Option<u32> {
    match format {
        1..=4 => Some(16),
        9..=14 | 15..=18 => Some(8),
        19..=47 => Some(4),
        48..=59 => Some(2),
        60..=66 => Some(1),
        87..=93 => Some(4),
        _ => None,
    }
}

const FIRST: [&str; 2] = ["ff6fdf23ce0b9048", "63381c3250b287fa"];
const SECOND: [&str; 1] = ["71883e40620a567a"];
const RAYS: [&str; 2] = ["7168dd781ca7efb9", "fd8393c7f4e0e3da"];

fn frame_of(r: &Recorded, before: Option<&Scene>) -> Result<(Frame, Vec<u32>, [u32; 2]), String> {
    let of = |programs: &[&str], place: &str| {
        r.picture(programs, "in", place).ok_or(format!("no {place} of {} in a frame", programs[0]))
    };
    let (hit, mask) = (of(&FIRST, "1+2")?, of(&FIRST, "1+4")?);
    let radiance = of(&FIRST, "1+8")?;
    let (normals, depth) = (of(&RAYS, "1+8")?, of(&SECOND, "0+86")?);
    let vectors = of(&SECOND, "0+66")?;
    let size = hit.size;
    let full = size.map(|n| n * 2);
    for (p, want, what) in [(mask, size, "mask"), (radiance, size, "radiance"), (normals, full, "normals")]
        .into_iter()
        .chain([(depth, full, "depth"), (vectors, full, "motion vectors")])
    {
        if p.size != want {
            return Err(format!("the {what} is {:?} of format {}, not {want:?}", p.size, p.format));
        }
    }
    let camera = FIRST.iter().find_map(|p| r.constants.get(&((*p).to_owned(), "1+11".to_owned())));
    let scene = Scene { camera: camera_of(camera.ok_or("no camera in a frame")?)?, car: 0.0 };
    let depth: Vec<f32> = depth.words().into_iter().map(f32::from_bits).collect();
    let mut vectors = vectors.halves();
    if let Some(before) = before {
        let scale = scale_of(&scene, before, &depth, &vectors, full);
        for v in &mut vectors {
            *v = [v[0] * scale[0], v[1] * scale[1]];
        }
    }
    let material = r
        .picture(&FIRST, "in", "0+71")
        .map(|a| a.words().into_iter().map(|w| w >> 24 & 31).collect())
        .unwrap_or_default();
    let f = Frame {
        scene,
        hit: hit.halves(),
        radiance: radiance.words(),
        mask: mask.words(),
        normals: normals.words(),
        depth,
        vectors,
    };
    Ok((f, material, size))
}

fn scale_of(now: &Scene, was: &Scene, depth: &[f32], vectors: &[[f32; 2]], full: [u32; 2]) -> [f32; 2] {
    let (p, w) = (&now.camera.projection, &now.camera.to_world);
    let eye = now.camera.position();
    let mut ratios = [Vec::new(), Vec::new()];
    for y in (4..full[1]).step_by(16) {
        for x in (4..full[0]).step_by(16) {
            let i = (y * full[0] + x) as usize;
            let z = (p[3][2] - depth[i] * p[3][3]) / (depth[i] * p[2][3] - p[2][2]);
            if !z.is_finite() || z >= -0.1 || z < -2000.0 {
                continue;
            }
            let uv = [(x as f32 + 0.5) / full[0] as f32, (y as f32 + 0.5) / full[1] as f32];
            let v = [(uv[0] * 2.0 - 1.0) * -z / p[0][0], (1.0 - uv[1] * 2.0) * -z / p[1][1], z];
            let at: V = std::array::from_fn(|c| eye[c] + v[0] * w[0][c] + v[1] * w[1][c] + v[2] * w[2][c]);
            let there = seen_at(&was.camera, at).0;
            for c in 0..2 {
                let moved = there[c] - uv[c];
                if moved.abs() * full[c] as f32 > 1.0 && vectors[i][c].abs() > 1e-6 {
                    ratios[c].push(moved / vectors[i][c]);
                }
            }
        }
    }
    let mut middle = |c: usize| {
        let all: &mut Vec<f32> = &mut ratios[c];
        all.sort_by(f32::total_cmp);
        all.get(all.len() / 2).copied().unwrap_or(0.0)
    };
    [middle(0), middle(1)]
}

fn grain(image: &[V], picked: &[bool], size: [u32; 2]) -> f32 {
    let shown = |i: usize| f64::from(light(image[i]) / (1.0 + light(image[i])));
    let (mut sum, mut n) = (0f64, 0f64);
    for y in 1..size[1].saturating_sub(1) {
        for x in 1..size[0].saturating_sub(1) {
            let i = (y * size[0] + x) as usize;
            let beside = [i - 1, i + 1, i - size[0] as usize, i + size[0] as usize];
            if picked[i] && beside.iter().all(|&k| picked[k]) {
                sum += (shown(i) - beside.iter().map(|&k| shown(k)).sum::<f64>() / 4.0).powi(2);
                n += 1.0;
            }
        }
    }
    (sum / f64::from(n as f32).max(1.0)).sqrt() as f32
}

fn direction(word: u32) -> V {
    let e = [word & 4095, word >> 12 & 4095].map(|v| v as f32 / 2047.5 - 1.0);
    let z = 1.0 - e[0].abs() - e[1].abs();
    let t = (-z).clamp(0.0, 1.0);
    let bent = e.map(|v| if v >= 0.0 { v - t } else { v + t });
    unit([bent[0], bent[1], z])
}

fn surfaces(r: &Recorded, f: &Frame, material: &[u32]) -> [[f32; 3]; 2] {
    let coat = r.picture(&FIRST, "in", "0+121").map(Picture::words).unwrap_or_default();
    let mut rough = Vec::new();
    let mut apart = Vec::new();
    for (i, _) in material.iter().enumerate().filter(|(_, m)| COATED.contains(m)) {
        rough.push((f.normals[i] >> 24) as f32 / 255.0);
        if let Some(c) = coat.get(i) {
            apart.push(dot(direction(f.normals[i]), direction(c >> 8)).clamp(-1.0, 1.0).acos().to_degrees());
        }
    }
    [rough, apart].map(|mut all| {
        all.sort_by(f32::total_cmp);
        [10, 50, 90].map(|k| all.get(all.len() * k / 100).copied().unwrap_or(f32::NAN))
    })
}

#[test]
fn recorded_frames_go_through_the_cleaner() {
    let Ok(folder) = std::env::var("SMOOTH_FRAMES") else { return };
    let frames = read(Path::new(&folder)).unwrap();
    println!("{} frames", frames.len());
    let mut rig: Option<Rig> = None;
    let mut before: Option<Scene> = None;
    let mut sums = [0f32; 4];
    let mut counted = 0;
    for (k, r) in frames.iter().enumerate() {
        let (f, material, size) = match frame_of(r, before.as_ref()) {
            Ok(f) => f,
            Err(why) => {
                println!("frame {k}: {why}");
                before = None;
                continue;
            }
        };
        if rig.is_none() {
            rig = Rig::new(size);
        }
        let Some(rig) = &rig else { return };
        let (ours, ms) = rig.run(&f, before.as_ref(), 1);
        let raw: Vec<V> = f.radiance.iter().map(|&c| unpack(c)).collect();
        let full = size.map(|n| n * 2);
        let paint: Vec<bool> = material.iter().map(|m| COATED.contains(m)).collect();
        let small: Vec<bool> = (0..size[0] * size[1])
            .map(|i| {
                let at = (i / size[0] * 2 * full[0] + i % size[0] * 2) as usize;
                paint.get(at).is_some_and(|&p| p) && f.mask[i as usize] & 0x2000_0000 == 0
            })
            .collect();
        let steps = [(&FIRST[..], "1+9"), (&SECOND[..], "1+16")]
            .map(|(p, place)| r.picture(p, "out", place).filter(|p| p.size == full).and_then(Picture::colours));
        let mut line = [grain(&raw, &small, size), grain(&ours, &small, size), f32::NAN, f32::NAN];
        for (out, step) in line[2..].iter_mut().zip(&steps) {
            if let Some(image) = step {
                *out = grain(image, &paint, full);
            }
        }
        let share = paint.iter().filter(|p| **p).count() as f32 / paint.len().max(1) as f32;
        let [rough, apart] = surfaces(r, &f, &material);
        println!(
            "frame {k}: car paint {:.1} % of the picture, roughness {rough:.3?}, off the coat {apart:.1?} degrees; \
             grain on it: traced {:.4}, ours {:.4}, the title's first step {:.4}, its second {:.4}; {ms:.3} ms",
            share * 100.0,
            line[0],
            line[1],
            line[2],
            line[3],
        );
        if before.is_some() {
            sums = std::array::from_fn(|i| sums[i] + line[i]);
            counted += 1;
        }
        save(&format!("{k:02}-traced"), &raw, size);
        save(&format!("{k:02}-ours"), &ours, size);
        for (name, step) in ["first", "second"].iter().zip(steps) {
            if let Some(image) = step {
                save(&format!("{k:02}-{name}"), &image, full);
            }
        }
        before = Some(f.scene);
    }
    println!("mean of {counted}: traced, ours, first, second {:.4?}", sums.map(|s| s / counted.max(1) as f32));
}

#[test]
fn a_record_is_read_back() {
    let size = [48u32, 32u32];
    let full = size.map(|n| n * 2);
    let folder = std::env::temp_dir().join(format!("smooth-recorded-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut pack: Vec<u8> = Vec::new();
    let (mut index, mut packs) = ("# files\n".to_owned(), String::new());
    let made: Vec<Frame> = (3..5).map(|k| frame("turn", k, 0, size, 0.2)).collect();
    let short = |v: f32| -> u16 {
        let b = v.abs().to_bits();
        let e = (b >> 23) as i32 - 112;
        let m = if e <= 0 { 0 } else { (e as u16) << 10 | (b >> 13 & 1023) as u16 };
        m | if v < 0.0 { 0x8000 } else { 0 }
    };
    let pair = |v: &[[f32; 2]], k: [f32; 2]| -> Vec<u32> {
        v.iter().map(|v| u32::from(short(v[0] / k[0])) | u32::from(short(v[1] / k[1])) << 16).collect()
    };
    for (k, f) in made.iter().enumerate() {
        let mut put = |name: &str, words: &[u32], shape: Option<([u32; 2], u32)>| {
            let row = shape.map_or(words.len(), |s| s.0[0] as usize);
            let pitch = if shape.is_some() { (row * 4).next_multiple_of(256) } else { row * 4 };
            let first = pack.len();
            for r in words.chunks(row) {
                pack.extend(r.iter().flat_map(|w| w.to_le_bytes()));
                pack.resize(pack.len().next_multiple_of(pitch.max(1)), 0);
            }
            packs += &format!("{name} pack-0.bin {first} {}", pack.len() - first);
            if let Some((s, format)) = shape {
                packs += &format!(" {} {} {format} {pitch} {}", s[0], s[1], s[1]);
            }
            packs.push('\n');
            pack.resize(pack.len().next_multiple_of(512), 0);
        };
        let head = |hash: &str| format!("exec 1 frame {k} submission 1 list 1 program cs:{hash} what a b\n");
        for (hash, all) in [
            ("7168dd781ca7efb9", vec![("cs t1+8 srv", f.normals.clone(), full, 28u32)]),
            (
                "ff6fdf23ce0b9048",
                vec![
                    ("cs t1+2 srv", pair(&f.hit, [1.0; 2]), size, 34),
                    ("cs t1+4 srv", f.mask.clone(), size, 42),
                    ("cs t1+8 srv", f.radiance.clone(), size, 26),
                    ("cs t0+71 srv", vec![13 << 24; f.normals.len()], full, 28),
                ],
            ),
            (
                "71883e40620a567a",
                vec![
                    ("cs t0+66 srv", pair(&f.vectors, [0.5, -0.5]), full, 34),
                    ("cs t0+86 srv", f.depth.iter().map(|d| d.to_bits()).collect(), full, 39),
                ],
            ),
        ] {
            let mut lines = head(hash);
            for (n, (place, words, s, format)) in all.into_iter().enumerate() {
                let name = format!("f{k}-{hash}-{n}.prb");
                put(&name, &words, Some((s, format)));
                lines += &format!(
                    "  copy file {name} role in place {place} resource 0x1 host 0x2 format {format} footprint {format} \
                     size {}x{}x1 box 0,0,{},{} pitch 0 rows 0 state 0x1\n",
                    s[0], s[1], s[0], s[1]
                );
            }
            if hash.starts_with("ff6f") {
                put(&format!("f{k}-c.bin"), &words_of(&f.scene.camera), None);
                lines += &format!(
                    "  constants place cs t1+11 cbv address 0x1 bytes 208 view 208 bind - submission f{k}-c.bin card - no\n"
                );
            }
            index += &lines;
        }
    }
    std::fs::write(folder.join("index.txt"), index).unwrap();
    std::fs::write(folder.join("packs.txt"), packs).unwrap();
    std::fs::write(folder.join("pack-0.bin"), pack).unwrap();
    let back = read(&folder);
    for name in ["index.txt", "packs.txt", "pack-0.bin"] {
        std::fs::remove_file(folder.join(name)).unwrap();
    }
    std::fs::remove_dir(&folder).unwrap();
    let back = back.unwrap();
    assert_eq!(back.len(), 2);
    let (first, material, found) = frame_of(&back[0], None).unwrap();
    assert_eq!((found, material[5]), (size, 13));
    let (second, _, _) = frame_of(&back[1], Some(&first.scene)).unwrap();
    assert!(second.radiance == made[1].radiance && second.mask == made[1].mask && second.normals == made[1].normals);
    assert!(second.depth == made[1].depth);
    let off = |a: &[[f32; 2]], b: &[[f32; 2]]| {
        a.iter().zip(b).map(|(a, b)| (a[0] - b[0]).abs().max((a[1] - b[1]).abs())).fold(0f32, f32::max)
    };
    assert!(off(&second.vectors, &made[1].vectors) < 0.01, "{}", off(&second.vectors, &made[1].vectors));
    let [rough, _] = surfaces(&back[1], &second, &material);
    assert!(rough[1] > 0.0);
}

fn words_of(c: &Camera) -> Vec<u32> {
    let mut words = vec![0u32; ray_regen::CAMERA_BYTES / 4];
    for r in 0..4 {
        for k in 0..4 {
            let (rotation, inverse) = if r < 3 { (c.to_view[r][k], c.to_world[r][k]) } else { (0.0, 0.0) };
            words[r * 4 + k] = if r == 3 && k == 3 { 1.0 } else { rotation }.to_bits();
            words[32 + r * 4 + k] = if r == 3 && k == 3 { 1.0 } else { inverse }.to_bits();
            words[16 + r * 4 + k] = c.projection[r][k].to_bits();
        }
    }
    for (k, p) in c.position().into_iter().enumerate() {
        words[48 + k] = p.to_bits();
    }
    words
}
