use leila_shader::emit::{self, promote};
use leila_shader::{Container, FourCC, gfx10, native_programs};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [what, file, index, to, only @ ..] = &args[..] else { panic!("text|keys|find|made <file> <index> <to>") };
    let wave = std::env::var("PROGRAMS_WAVE").ok().and_then(|v| v.parse().ok()).unwrap_or(32);
    let maker = std::env::var("PROGRAMS_MAKER").unwrap_or_else(|_| "nvidia".into());
    emit::set_host_max_wave(wave);
    emit::set_host_nvidia(maker == "nvidia");
    emit::set_host_amd(maker == "amd");
    emit::set_host_intel(maker == "intel");
    emit::set_host_barycentrics(true);
    emit::set_view_heap_limit(999_999);
    emit::set_view_title_limit(606_782);
    let data = std::fs::read(file).unwrap();
    let index = std::fs::read_to_string(index).unwrap();
    let rows: Vec<(&str, &[u8])> = index
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .filter(|f| only.is_empty() || only.iter().any(|o| o == f[0]))
        .map(|f| {
            let (at, len): (usize, usize) = (f[1].parse().unwrap(), f[2].parse().unwrap());
            (f[0], &data[at..at + len])
        })
        .collect();
    let next = AtomicUsize::new(0);
    let out = std::sync::Mutex::new(Vec::new());
    let threads = std::env::var("PROGRAMS_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let path = emit::validator::Validator::default_path();
                let mut check = emit::validator::Validator::load(path.as_deref()).ok();
                while let Some(&(name, code)) = rows.get(next.fetch_add(1, Relaxed)) {
                    let key = blake3::Hash::from_bytes(emit::rules_for(code)).to_hex()[..16].to_owned();
                    if what == "find" {
                        let found = found(name, code);
                        if !found.is_empty() {
                            out.lock().unwrap().push(found);
                        }
                        continue;
                    }
                    if what == "keys" {
                        out.lock().unwrap().push(format!("{name} {key}"));
                        continue;
                    }
                    let made = std::panic::catch_unwind(|| promote::planned(|| emit::translate(code)));
                    let half = emit::half_wave_results();
                    let made = match made {
                        Ok(Ok(mut h)) => {
                            let valid = match &mut check {
                                Some(v) if !only.is_empty() => format!("{:?}", v.validate(&mut h.dxil)),
                                _ => "-".to_owned(),
                            };
                            if what == "lab" {
                                let name = format!("{to}/{name}.{}", stage(code));
                                std::fs::write(format!("{name}.dxil"), &h.dxil).unwrap();
                                std::fs::write(format!("{name}.layout"), layout(&h)).unwrap();
                                println!("{name} {} {valid}", &blake3::hash(&h.dxil).to_hex()[..16]);
                            }
                            if what == "text" {
                                std::fs::write(format!("{to}/{name}.dxil"), &h.dxil).unwrap();
                            }
                            format!("{} {} half {half:x?} valid {valid}", &blake3::hash(&h.dxil).to_hex()[..16], h.dxil.len())
                        }
                        Ok(Err(e)) => format!("refused {e:?}"),
                        Err(_) => "panic".to_owned(),
                    };
                    if what == "text" {
                        std::fs::write(format!("{to}/{name}.txt"), text(name, code)).unwrap();
                        println!("{name} {key} {made}");
                    }
                    out.lock().unwrap().push(format!("{name} {key} {made}"));
                }
            });
        }
    });
    if what != "text" && what != "lab" {
        let mut out = out.into_inner().unwrap();
        out.sort();
        std::fs::write(to, out.join("\n")).unwrap();
    }
}

fn stage(code: &[u8]) -> &'static str {
    use leila_shader::native::HwStage;
    let c = Container::parse(code).unwrap();
    match native_programs(c.part(FourCC::DXIL).unwrap().data).unwrap()[0].stage {
        HwStage::Ps => "pixel",
        HwStage::Cs => "compute",
        HwStage::Ms => "mesh",
        _ => "vertex",
    }
}

fn layout(h: &emit::HostShader) -> String {
    let bare = emit::HostShader {
        dxil: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        ..h.clone()
    };
    blake3::hash(format!("{bare:?}").as_bytes()).to_hex()[..16].to_owned()
}

fn found(name: &str, code: &[u8]) -> String {
    let what = std::env::var("PROGRAMS_FIND").unwrap();
    let more = std::env::var("PROGRAMS_LINES").ok().and_then(|v| v.parse().ok()).unwrap_or(12);
    let Ok(text) = std::panic::catch_unwind(|| text(name, code)) else { return String::new() };
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    for (at, _) in lines.iter().enumerate().filter(|(_, l)| l.contains(&what)) {
        out += &format!("== {name} {}\n", lines[1]);
        for l in lines.iter().skip(at).take(more + 1) {
            out += &format!("{l}\n");
        }
    }
    out
}

fn text(name: &str, code: &[u8]) -> String {
    let c = Container::parse(code).unwrap();
    let mut out = format!("{name}\n");
    for p in native_programs(c.part(FourCC::DXIL).unwrap().data).unwrap() {
        let key = emit::code_key(&p.code);
        out += &format!("wave64={} code={} fnv={key:#018x} io={:?}\n", p.wave64, p.code.len(), p.io);
        for x in &p.layout {
            out += &format!("  {x:?}\n");
        }
        for x in &p.used {
            out += &format!("  {x:?}\n");
        }
        for i in gfx10::decode(&p.code).unwrap() {
            let words = p.code[i.offset..].chunks_exact(4).take(1).map(|w| format!("{:08x}", u32::from_le_bytes(w.try_into().unwrap())));
            out += &format!("{:5x}: {} {}\n", i.offset, words.collect::<String>(), i.text(p.wave64));
        }
    }
    out
}
