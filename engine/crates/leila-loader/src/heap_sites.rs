pub const CELLS_LEN: usize = 56;

pub const LINE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    Record = 1,
    Other = 2,
    Freed = 3,
    Link = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insn {
    Plain(usize),
    Relative(usize, usize),
    Store(usize, Note),
}

impl Insn {
    fn len(self) -> usize {
        match self {
            Insn::Plain(n) | Insn::Relative(n, _) | Insn::Store(n, _) => n,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tls {
    pub at: u16,
    pub reg: u8,
}

fn tls_load_insn(reg: u8) -> [u8; 9] {
    [
        0x65,
        if reg >= 8 { 0x4c } else { 0x48 },
        0x8b,
        0x04 | (reg & 7) << 3,
        0x25,
        0x58,
        0,
        0,
        0,
    ]
}

#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub name: &'static str,
    pub window: usize,
    pub len: u16,
    pub digest: u64,
    pub tls: &'static [Tls],
    pub span: usize,
    pub insns: &'static [Insn],
    pub flags_live: bool,
}

impl Site {
    fn span_len(&self) -> usize {
        self.insns.iter().map(|i| i.len()).sum()
    }

    pub fn tag(bytes: &[u8]) -> u64 {
        let digest = blake3::hash(bytes);
        u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap())
    }

    pub fn window(&self, there: &[u8]) -> Option<Vec<u8>> {
        recorded(self.len, self.digest, self.tls, there)
    }
}

fn recorded(len: u16, digest: u64, tls: &[Tls], there: &[u8]) -> Option<Vec<u8>> {
    if there.len() != usize::from(len) {
        return None;
    }
    let mut bytes = there.to_vec();
    for t in tls {
        let (at, load) = (usize::from(t.at), tls_load_insn(t.reg));
        match bytes.get(at..at + load.len()) {
            Some(here) if here == load => {}
            Some(here) if tls_call(here, 0).is_some() => {
                bytes[at..at + load.len()].copy_from_slice(&load);
            }
            _ => return None,
        }
    }
    (Site::tag(&bytes) == digest).then_some(bytes)
}

const RECORD5: &[Insn] = &[Insn::Store(5, Note::Record)];
const RECORD6: &[Insn] = &[Insn::Store(6, Note::Record)];

pub fn sites() -> Vec<Site> {
    let mut all: Vec<Site> = crate::descriptor_sites::SITES
        .iter()
        .enumerate()
        .map(|(n, s)| Site {
            name: [
                "records, graphics 1",
                "records, graphics 2",
                "records, graphics 3",
                "records, compute 1",
                "records, compute 2",
                "records, compute 3",
            ][n],
            window: s.window,
            len: s.len,
            digest: s.digest,
            tls: s.tls,
            span: s.store,
            insns: if s.store_len == 5 { RECORD5 } else { RECORD6 },
            flags_live: false,
        })
        .collect();
    all.extend(OWN);
    all.extend(frame_users::sites());
    all
}

mod frame_users;

mod pool_users;

const OWN: [Site; 31] = [
    Site {
        name: "frame allocator node pushed on its page's list",
        window: 0x18848f,
        len: 33, digest: 0x3968367a553edc70, tls: &[],
        span: 4,
        insns: &[
            Insn::Store(4, Note::Other),
            Insn::Plain(5),
            Insn::Store(3, Note::Other),
            Insn::Store(5, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator node pushed on its page's list (copy)",
        window: 0x2474aef,
        len: 33, digest: 0x3968367a553edc70, tls: &[],
        span: 4,
        insns: &[
            Insn::Store(4, Note::Other),
            Insn::Plain(5),
            Insn::Store(3, Note::Other),
            Insn::Store(5, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator node: its object",
        window: 0x1884fe,
        len: 17, digest: 0xfe98c4f1cd697e6a, tls: &[],
        span: 3,
        insns: &[Insn::Plain(3), Insn::Store(4, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator node: its object (copy)",
        window: 0x2474b5e,
        len: 17, digest: 0x00f0eb99a8bee67c, tls: &[],
        span: 3,
        insns: &[Insn::Plain(3), Insn::Store(4, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator node: its value",
        window: 0x18850d,
        len: 7, digest: 0x577fd2a4ebb25fba, tls: &[],
        span: 0,
        insns: &[Insn::Store(3, Note::Other), Insn::Store(4, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator node: its value (copy)",
        window: 0x2474b6d,
        len: 7, digest: 0x577fd2a4ebb25fba, tls: &[],
        span: 0,
        insns: &[Insn::Store(3, Note::Other), Insn::Store(4, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator user noted",
        window: 0x18853e,
        len: 21, digest: 0x4fa3e2d367296710, tls: &[],
        span: 5,
        insns: &[
            Insn::Plain(3),
            Insn::Plain(3),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator user noted (copy)",
        window: 0x2474b9e,
        len: 21, digest: 0xcc2fc61c5f31d946, tls: &[],
        span: 5,
        insns: &[
            Insn::Plain(3),
            Insn::Plain(3),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator record filled",
        window: 0x188554,
        len: 29, digest: 0x332512198c13c683, tls: &[],
        span: 5,
        insns: &[
            Insn::Plain(2),
            Insn::Store(2, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(3, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator record filled (copy)",
        window: 0x2474bb4,
        len: 29, digest: 0x0beb99769d1c7117, tls: &[],
        span: 5,
        insns: &[
            Insn::Plain(2),
            Insn::Store(2, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(3, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator objects linked",
        window: 0x2474a42,
        len: 34, digest: 0x6827685c1c7c0bb1, tls: &[],
        span: 0,
        insns: &[
            Insn::Plain(3),
            Insn::Plain(3),
            Insn::Store(4, Note::Other),
            Insn::Store(3, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(3, Note::Other),
            Insn::Store(3, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator objects' list ended",
        window: 0x2474a62,
        len: 29, digest: 0x37a0f0ca42b45663, tls: &[],
        span: 0,
        insns: &[
            Insn::Relative(7, 3),
            Insn::Store(4, Note::Other),
            Insn::Relative(7, 3),
        ],
        flags_live: false,
    },
    Site {
        name: "frame allocator user's index",
        window: 0x2474c88,
        len: 9, digest: 0xee48ee3ac3926b32, tls: &[],
        span: 3,
        insns: &[Insn::Plain(3), Insn::Store(3, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator page's head handed out",
        window: 0x4e9b4cb,
        len: 18, digest: 0x6b801a11a0b92580, tls: &[],
        span: 7,
        insns: &[Insn::Store(3, Note::Other), Insn::Plain(3)],
        flags_live: false,
    },
    Site {
        name: "frame allocator page's node noted",
        window: 0x4e9b4fa,
        len: 18, digest: 0x767d5849a6c28ce9, tls: &[],
        span: 5,
        insns: &[Insn::Store(4, Note::Other), Insn::Store(3, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator object's count",
        window: 0x4e9b580,
        len: 18, digest: 0x6e701cbb1a07d9e4, tls: &[],
        span: 5,
        insns: &[Insn::Store(3, Note::Other), Insn::Plain(3)],
        flags_live: false,
    },
    Site {
        name: "persistent slot given back to its pool",
        window: 0x4fb05b5,
        len: 13, digest: 0x47803eed5cda4493, tls: &[],
        span: 3,
        insns: &[Insn::Store(2, Note::Freed), Insn::Plain(3)],
        flags_live: false,
    },
    Site {
        name: "frame allocator node filled, first two words",
        window: 0x4e9b4df,
        len: 21, digest: 0x5f1caf01e7f4926f, tls: &[],
        span: 3,
        insns: &[Insn::Store(7, Note::Other), Insn::Store(4, Note::Other)],
        flags_live: false,
    },
    Site {
        name: "frame allocator node filled, third word",
        window: 0x4e9b4f2,
        len: 10, digest: 0x249c6ee6a4c7dfc6, tls: &[],
        span: 0,
        insns: &[Insn::Plain(4), Insn::Store(4, Note::Other)],
        flags_live: true,
    },
    Site {
        name: "records, graphics, four at once",
        window: 0x4d9f258,
        len: 37, digest: 0xade59691b91ea467, tls: &[],
        span: 7,
        insns: &[
            Insn::Store(5, Note::Record),
            Insn::Store(5, Note::Record),
            Insn::Store(5, Note::Record),
            Insn::Store(4, Note::Record),
        ],
        flags_live: false,
    },
    Site {
        name: "object filled after +0x555e570",
        window: 0x1228e4,
        len: 199, digest: 0x9eec84ed96a10080, tls: &[],
        span: 5,
        insns: &[
            Insn::Relative(8, 4),
            Insn::Store(4, Note::Other),
            Insn::Relative(8, 4),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Plain(4),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Relative(8, 4),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Plain(4),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Relative(8, 4),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Plain(4),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
            Insn::Plain(5),
            Insn::Store(5, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "matrix rows",
        window: 0x325bbf3,
        len: 25, digest: 0xf4b4e569ad380912, tls: &[],
        span: 6,
        insns: &[
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
        ],
        flags_live: true,
    },
    Site {
        name: "entry of 12 bytes",
        window: 0x325bd69,
        len: 30, digest: 0x1169209db9d79132, tls: &[],
        span: 3,
        insns: &[
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(9, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "words of a loop",
        window: 0x325be0c,
        len: 22, digest: 0x5b48da1c84deec80, tls: &[],
        span: 6,
        insns: &[Insn::Store(4, Note::Other), Insn::Plain(3)],
        flags_live: false,
    },
    Site {
        name: "entries of 24 bytes",
        window: 0x325bef5,
        len: 31, digest: 0xadd54ff805561dc7, tls: &[],
        span: 2,
        insns: &[
            Insn::Store(3, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "entry at r15",
        window: 0x399c96,
        len: 34, digest: 0x8d8ee598a60be55e, tls: &[],
        span: 10,
        insns: &[
            Insn::Store(3, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "block after +0x517a440 zeroed",
        window: 0x5574df1,
        len: 25, digest: 0xafbfddef190d0202, tls: &[],
        span: 5,
        insns: &[
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "object of 48h bytes, from +0x126380",
        window: 0x12639f,
        len: 83, digest: 0x769409dc808f2a0e, tls: &[],
        span: 14,
        insns: &[
            Insn::Store(3, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Plain(4),
            Insn::Store(7, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Plain(3),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "object of 48h bytes, from +0x13b3dc0",
        window: 0x13b3def,
        len: 112, digest: 0x61119196c478e2ab, tls: &[],
        span: 4,
        insns: &[
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Plain(6),
            Insn::Plain(6),
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Store(5, Note::Other),
            Insn::Store(5, Note::Other),
        ],
        flags_live: false,
    },
    Site {
        name: "persistent slots chained into their pool",
        window: 0x555e3ad,
        len: 18, digest: 0xa30b2de104063922, tls: &[],
        span: 4,
        insns: &[Insn::Store(3, Note::Freed), Insn::Plain(3)],
        flags_live: false,
    },
    Site {
        name: "persistent slots' chain ended",
        window: 0x555e3c0,
        len: 14, digest: 0xaa666f8c4c4c1c1b, tls: &[],
        span: 2,
        insns: &[Insn::Store(6, Note::Freed)],
        flags_live: false,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Store<'a> {
    code: &'a [u8],
    rex: Option<usize>,
    vex3: Option<usize>,
    modrm: usize,
    address_end: usize,
    x: bool,
    b: bool,
    size: usize,
    source: Option<u8>,
}

fn decode(code: &[u8]) -> Option<Store<'_>> {
    let mut i = 0;
    let mut legacy = None;
    while let Some(&p @ (0x66 | 0xf2 | 0xf3)) = code.get(i) {
        if legacy.replace(p).is_some() {
            return None;
        }
        i += 1;
    }
    let (rex, vex3, x, b, size, source, modrm, constant);
    match *code.get(i)? {
        first @ (0xc4 | 0xc5) => {
            if legacy.is_some() {
                return None;
            }
            let three = first == 0xc4;
            let one = *code.get(i + 1)?;
            let last = if three { *code.get(i + 2)? } else { one };
            let map = if three { one & 0x1f } else { 1 };
            if last >> 3 & 15 != 15 {
                return None;
            }
            let op_at = i + if three { 3 } else { 2 };
            let (op, pp) = (*code.get(op_at)?, last & 3);
            let (n, imm) = match (map, op, pp) {
                (1, 0x7e, 1) => (if three && last & 0x80 != 0 { 8 } else { 4 }, 0),
                (1, 0x11, 2) | (3, 0x17, 1) => (4, usize::from(map == 3)),
                (1, 0x11, 3) | (1, 0x13, 0 | 1) | (1, 0xd6, 1) => (8, 0),
                (1, 0x11, _) | (1, 0x29, 0 | 1) | (1, 0x7f, 1 | 2) => (16 << (last >> 2 & 1), 0),
                _ => return None,
            };
            (rex, vex3) = (None, three.then_some(i));
            (x, b) = (three && one & 0x40 == 0, three && one & 0x20 == 0);
            (size, source, modrm, constant) = (n, None, op_at + 1, imm);
        }
        _ => {
            let mut prefix = 0u8;
            rex = (code.get(i)? & 0xf0 == 0x40).then_some(i);
            if rex.is_some() {
                prefix = code[i];
                i += 1;
            }
            vex3 = None;
            (x, b) = (prefix & 2 != 0, prefix & 1 != 0);
            let wide = prefix & 8 != 0;
            let reg = |at: usize| code.get(at).map(|m| m >> 3 & 7);
            let (n, register, at, imm) = match (*code.get(i)?, legacy) {
                (0x88, None) => (1, true, i + 1, 0),
                (0x89, None) => (if wide { 8 } else { 4 }, true, i + 1, 0),
                (0x89, Some(0x66)) => (2, true, i + 1, 0),
                (0xc6, None) if reg(i + 1)? == 0 => (1, false, i + 1, 1),
                (0xc7, None) if reg(i + 1)? == 0 => (if wide { 8 } else { 4 }, false, i + 1, 4),
                (0xc7, Some(0x66)) if reg(i + 1)? == 0 => (2, false, i + 1, 2),
                (0x0f, _) => match (*code.get(i + 1)?, legacy) {
                    (0x11 | 0x29, None | Some(0x66)) | (0x7f, Some(0x66 | 0xf3)) => {
                        (16, false, i + 2, 0)
                    }
                    (0x11, Some(0xf3)) => (4, false, i + 2, 0),
                    (0x11, Some(0xf2)) => (8, false, i + 2, 0),
                    _ => return None,
                },
                _ => return None,
            };
            let r = reg(at)?;
            source = register.then(|| {
                if n == 1 && rex.is_none() && r >= 4 {
                    r - 4
                } else {
                    r | (prefix & 4) << 1
                }
            });
            (size, modrm, constant) = (n, at, imm);
        }
    }
    let m = *code.get(modrm)?;
    let (mode, rm) = (m >> 6, m & 7);
    let mut end = modrm + 1;
    if mode == 3 {
        return None;
    }
    if rm == 4 {
        let sib = *code.get(end)?;
        end += 1;
        if sib & 7 == 4 && !b {
            return None;
        }
        if sib & 7 == 5 && mode == 0 {
            end += 4;
        }
    } else if rm == 5 && mode == 0 {
        return None;
    }
    end += match mode {
        1 => 1,
        2 => 4,
        _ => 0,
    };
    let code = code.get(..end + constant)?;
    Some(Store {
        code,
        rex,
        vex3,
        modrm,
        address_end: end,
        x,
        b,
        size,
        source,
    })
}

impl Store<'_> {
    fn regs(&self) -> (Option<u8>, Option<u8>) {
        let m = self.code[self.modrm];
        let (mode, rm) = (m >> 6, m & 7);
        if rm != 4 {
            return (Some(rm | u8::from(self.b) << 3), None);
        }
        let sib = self.code[self.modrm + 1];
        let base = (!(sib & 7 == 5 && mode == 0)).then_some(sib & 7 | u8::from(self.b) << 3);
        let index = sib >> 3 & 7 | u8::from(self.x) << 3;
        (base, (index != 4).then_some(index))
    }

    fn lea(&self, reg: u8) -> Vec<u8> {
        let m = self.code[self.modrm];
        let mut out = vec![
            0x48 | u8::from(self.x) << 1 | u8::from(self.b),
            0x8d,
            m & 0xc7 | reg << 3,
        ];
        out.extend(&self.code[self.modrm + 1..self.address_end]);
        out
    }

    fn to(&self, reg: u8) -> Vec<u8> {
        let mut out = self.code[..self.modrm].to_vec();
        if let Some(at) = self.rex {
            out[at] &= !3;
        }
        if let Some(at) = self.vex3 {
            out[at + 1] |= 0x60;
        }
        out.push(self.code[self.modrm] & 0x38 | reg);
        out.extend(&self.code[self.address_end..]);
        out
    }
}

struct Asm {
    at: usize,
    code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>,
}

const JAE: u8 = 3;
const JNE: u8 = 5;

impl Asm {
    fn new(at: usize) -> Asm {
        Asm {
            at,
            code: Vec::new(),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    fn put(&mut self, bytes: &[u8]) {
        self.code.extend(bytes);
    }

    fn label(&mut self) -> usize {
        self.labels.push(None);
        self.labels.len() - 1
    }

    fn here(&mut self, label: usize) {
        self.labels[label] = Some(self.code.len());
    }

    fn branch(&mut self, op: &[u8], label: usize) {
        self.code.extend(op);
        self.fixups.push((self.code.len(), label));
        self.code.extend([0; 4]);
    }

    fn jcc(&mut self, cc: u8, label: usize) {
        self.branch(&[0x0f, 0x80 | cc], label);
    }

    fn jmp(&mut self, label: usize) {
        self.branch(&[0xe9], label);
    }

    fn rip(&mut self, op: &[u8], to: usize) -> Option<()> {
        self.code.extend(op);
        let from = self.at + self.code.len() + 4;
        self.code
            .extend(i32::try_from(to as i64 - from as i64).ok()?.to_le_bytes());
        Some(())
    }

    fn rel(&mut self, op: &[u8], to: usize) -> Option<()> {
        self.code.extend(op);
        let from = self.at + self.code.len() + 4;
        self.code
            .extend(i32::try_from(to as i64 - from as i64).ok()?.to_le_bytes());
        Some(())
    }

    fn done(mut self) -> Option<Vec<u8>> {
        for (at, label) in std::mem::take(&mut self.fixups) {
            let to = self.labels[label]?;
            let rel = i32::try_from(to as i64 - (at as i64 + 4)).ok()?;
            self.code[at..at + 4].copy_from_slice(&rel.to_le_bytes());
        }
        Some(self.code)
    }
}

fn rr(op: u8, from: u8, to: u8) -> [u8; 3] {
    [0x48, op, 0xc0 | from << 3 | to]
}

fn rm(op: u8, reg: u8, base: u8, disp: u8) -> Vec<u8> {
    if disp == 0 {
        vec![0x48, op, reg << 3 | base]
    } else {
        vec![0x48, op, 0x40 | reg << 3 | base, disp]
    }
}

fn shift(kind: u8, reg: u8, n: u8) -> [u8; 4] {
    [0x48, 0xc1, 0xc0 | kind << 3 | reg, n]
}

const SHL: u8 = 4;
const SHR: u8 = 5;
const MOV: u8 = 0x89;
const MOV_LOAD: u8 = 0x8b;
const ADD: u8 = 0x01;
const ADD_LOAD: u8 = 0x03;
const SUB_LOAD: u8 = 0x2b;
const CMP_LOAD: u8 = 0x3b;
const XOR: u8 = 0x31;
const TEST: u8 = 0x85;

const BASE: u8 = 0;
const DELTAS: u8 = 16;
const SLOTS: u8 = 24;
const BLOCKS: u8 = 32;
const TOLD: u8 = 40;
const ANY: u8 = 48;

#[allow(clippy::too_many_arguments)]
fn hooked(
    asm: &mut Asm,
    store: &Store,
    note: Note,
    flags: bool,
    cells: usize,
    slow: usize,
    mirror: usize,
    link: usize,
) -> Option<()> {
    if note == Note::Link {
        return link_call(asm, store, link);
    }
    let free: Vec<u8> = [0u8, 1, 2, 3, 6, 7]
        .into_iter()
        .filter(|&r| Some(r) != store.source)
        .collect();
    let (a, c, d) = (free[0], free[1], free[2]);
    debug_assert!(a < 2);
    let (outside, have, add, end) = (asm.label(), asm.label(), asm.label(), asm.label());
    if flags {
        asm.put(&[0x9c]);
    }
    asm.put(&[0x50 | a]);
    asm.put(&store.lea(a));
    asm.rip(&[0x48, SUB_LOAD, 0x05 | a << 3], mirror)?;
    asm.rip(&[0x48, CMP_LOAD, 0x05 | a << 3], mirror + 8)?;
    asm.jcc(JAE, outside);
    asm.put(&[0x50 | c, 0x50 | d]);
    asm.put(&[0x48, 0xb8 | c]);
    asm.put(&(cells as u64).to_le_bytes());
    let pop = |asm: &mut Asm| {
        asm.put(&[0x58 | d, 0x58 | c]);
    };
    let pop_a = |asm: &mut Asm| {
        asm.put(&[0x58 | a]);
        if flags {
            asm.put(&[0x9d]);
        }
    };
    asm.put(&rr(MOV, a, d));
    asm.put(&shift(SHR, d, 16));
    asm.put(&shift(SHL, d, 3));
    asm.put(&rm(ADD_LOAD, d, c, DELTAS));
    asm.put(&rm(MOV_LOAD, d, d, 0));
    asm.put(&rr(TEST, d, d));
    asm.jcc(JNE, have);
    asm.put(&rr(MOV, a, d));
    asm.put(&shift(SHR, d, 16));
    asm.put(&[0x50 | d]);
    asm.rel(&[0xe8], slow)?;
    asm.put(&[0x58 | d]);
    asm.here(have);
    asm.put(&[0x48, 0x83, 0xf8 | d, 1]);
    asm.jcc(JNE, add);
    asm.put(&rr(XOR, d, d));
    asm.here(add);
    asm.put(&rr(ADD, a, d));
    asm.put(&rm(ADD_LOAD, d, c, BASE));
    asm.put(&store.to(d));
    for last in [0, store.size - 1] {
        asm.put(&rr(MOV, a, d));
        if last != 0 {
            asm.put(&[0x48, 0x83, 0xc0 | d, last as u8]);
        }
        asm.put(&shift(SHR, d, 5));
        asm.put(&rm(ADD_LOAD, d, c, SLOTS));
        asm.put(&[0xc6, d, note as u8]);
    }
    let told = asm.label();
    for table in [BLOCKS, TOLD] {
        asm.put(&rr(MOV, a, d));
        asm.put(&shift(SHR, d, 16));
        asm.put(&shift(SHL, d, LINE.trailing_zeros() as u8));
        asm.put(&rm(ADD_LOAD, d, c, table));
        if table == BLOCKS {
            asm.put(&[0xc6, d, 1]);
        }
    }
    asm.put(&[0xb8 | a, 1, 0, 0, 0]);
    asm.put(&[0x86, a << 3 | d]);
    asm.put(&[0x84, 0xc0 | a << 3 | a]);
    asm.jcc(JNE, told);
    asm.put(&[0xc6, 0x40 | c, ANY, 1]);
    asm.here(told);
    pop(asm);
    pop_a(asm);
    asm.jmp(end);
    asm.here(outside);
    pop_a(asm);
    asm.put(store.code);
    asm.here(end);
    Some(())
}

fn ymm_all(asm: &mut Asm, op: u8) {
    for k in 0..16u8 {
        asm.put(&[
            0xc5,
            if k < 8 { 0xfe } else { 0x7e },
            op,
            0x84 | (k & 7) << 3,
            0x24,
        ]);
        asm.put(&(32 + 32 * u32::from(k)).to_le_bytes());
    }
}

fn link_call(asm: &mut Asm, store: &Store, link: usize) -> Option<()> {
    let source = store.source?;
    let (base, index) = store.regs();
    if store.size != 4
        || link == 0
        || [base, index]
            .into_iter()
            .flatten()
            .any(|r| matches!(r, 2 | 4 | 5))
    {
        return None;
    }
    asm.put(&[0x9c]);
    asm.put(&[0x55, 0x48, 0x89, 0xe5]);
    asm.put(&[
        0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53,
    ]);
    asm.put(&[0x48, 0x83, 0xe4, 0xe0]);
    asm.put(&[0x48, 0x81, 0xec, 0x20, 0x02, 0, 0]);
    ymm_all(asm, 0x7f);
    if source == 5 {
        asm.put(&[0x8b, 0x55, 0x00]);
    } else {
        let rex = if source >= 8 { vec![0x44] } else { vec![] };
        asm.put(&rex);
        asm.put(&[0x89, 0xc0 | (source & 7) << 3 | 2]);
    }
    asm.put(&store.lea(1));
    asm.put(&[0x48, 0xb8]);
    asm.put(&(link as u64).to_le_bytes());
    asm.put(&[0xff, 0xd0]);
    ymm_all(asm, 0x6f);
    asm.put(&[0x48, 0x8d, 0x65, 0xc8]);
    asm.put(&[
        0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59, 0x58,
    ]);
    asm.put(&[0x5d, 0x9d]);
    Some(())
}

fn slow(at: usize, resolve: usize) -> Option<Vec<u8>> {
    let mut asm = Asm::new(at);
    asm.put(&[0x55]);
    asm.put(&[0x48, 0x89, 0xe5]);
    asm.put(&[
        0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53,
    ]);
    asm.put(&[0x48, 0x83, 0xe4, 0xe0]);
    asm.put(&[0x48, 0x81, 0xec, 0x20, 0x02, 0, 0]);
    let ymm = |asm: &mut Asm, op: u8| {
        for k in 0..16u8 {
            asm.put(&[
                0xc5,
                if k < 8 { 0xfe } else { 0x7e },
                op,
                0x84 | (k & 7) << 3,
                0x24,
            ]);
            asm.put(&(32 + 32 * u32::from(k)).to_le_bytes());
        }
    };
    ymm(&mut asm, 0x7f);
    asm.put(&[0x48, 0x8b, 0x4d, 0x10]);
    asm.put(&[0x48, 0xb8]);
    asm.put(&(resolve as u64).to_le_bytes());
    asm.put(&[0xff, 0xd0]);
    asm.put(&[0x48, 0x89, 0x45, 0x10]);
    ymm(&mut asm, 0x6f);
    asm.put(&[0x48, 0x8d, 0x65, 0xc8]);
    asm.put(&[
        0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59, 0x58,
    ]);
    asm.put(&[0x5d, 0xc3]);
    asm.done()
}

#[cfg(test)]
fn stub(
    site: &Site,
    window: &[u8],
    at: usize,
    to: usize,
    cells: usize,
    slow: usize,
    mirror: usize,
) -> Option<Vec<u8>> {
    stub_with(site, window, window, at, to, cells, slow, mirror, 0)
}

fn tls_load(code: &[u8]) -> Option<u8> {
    let c = code.get(..9)?;
    let reg = c[3] >> 3 & 7 | (c[1] & 4) << 1;
    (c[0] == 0x65
        && matches!(c[1], 0x48 | 0x4c)
        && c[2] == 0x8b
        && c[3] & 0xc7 == 0x04
        && c[4..] == [0x25, 0x58, 0, 0, 0]
        && reg != 4)
        .then_some(reg)
}

fn tls_call(code: &[u8], at: usize) -> Option<usize> {
    let c = code.get(..9)?;
    (c[0] == 0xe8 && c[5..] == [0x0f, 0x1f, 0x40, 0x00]).then(|| {
        (at + 5).wrapping_add_signed(i32::from_le_bytes(c[1..5].try_into().unwrap()) as isize)
    })
}

#[allow(clippy::too_many_arguments)]
fn stub_with(
    site: &Site,
    table: &[u8],
    found: &[u8],
    at: usize,
    to: usize,
    cells: usize,
    slow: usize,
    mirror: usize,
    link: usize,
) -> Option<Vec<u8>> {
    let span = table.get(site.span..site.span + site.span_len())?;
    let now = found.get(site.span..site.span + site.span_len())?;
    let mut asm = Asm::new(to);
    let mut offset = 0;
    for insn in site.insns {
        match *insn {
            Insn::Plain(n) => match (
                n,
                tls_load(&span[offset..]),
                tls_call(&now[offset..], at + offset),
            ) {
                (9, Some(reg), Some(thunk)) => {
                    asm.put(&[0x48 | reg >> 3, 0xb8 | reg & 7]);
                    asm.put(&(thunk as u64).to_le_bytes());
                    if reg >= 8 {
                        asm.put(&[0x41]);
                    }
                    asm.put(&[0xff, 0xd0 | reg & 7]);
                }
                _ => asm.put(span.get(offset..offset + n)?),
            },
            Insn::Relative(n, disp) => {
                let code = span.get(offset..offset + n)?;
                let old = i32::from_le_bytes(code.get(disp..disp + 4)?.try_into().ok()?);
                let target = (at + offset + n) as i64 + i64::from(old);
                let new = i32::try_from(target - (asm.at + asm.code.len() + n) as i64).ok()?;
                asm.put(&code[..disp]);
                asm.put(&new.to_le_bytes());
                asm.put(&code[disp + 4..]);
            }
            Insn::Store(n, note) => {
                let store = decode(span.get(offset..offset + n)?)?;
                if store.code.len() != n {
                    return None;
                }
                hooked(
                    &mut asm,
                    &store,
                    note,
                    site.flags_live,
                    cells,
                    slow,
                    mirror,
                    link,
                )?;
            }
        }
        offset += insn.len();
    }
    asm.rel(&[0xe9], at + offset)?;
    asm.done()
}

#[derive(Debug, Clone, Copy)]
pub struct Hooked {
    pub name: &'static str,
    pub span: usize,
    pub stub: usize,
    pub len: usize,
}

#[cfg(windows)]
pub unsafe fn apply(
    base: usize,
    size: usize,
    cells: usize,
    resolve: usize,
    sites: &[Site],
) -> Result<(Vec<Hooked>, usize), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut differ = Vec::new();
    for site in sites {
        let len = usize::from(site.len);
        if site.window.checked_add(len).is_none_or(|end| end > size)
            || site.span + site.span_len() > len
            || site.span_len() < 5
        {
            return Err(format!(
                "{} (title+{:#x}) is not a span of the image",
                site.name, site.window
            ));
        }
        let there = unsafe { std::slice::from_raw_parts((base + site.window) as *const u8, len) };
        if site.window(there).is_none() {
            differ.push(format!(
                "{} (title+{:#x}: {} bytes whose BLAKE3-64 is {:016x}, not the recorded {:016x})",
                site.name,
                site.window,
                len,
                Site::tag(there),
                site.digest
            ));
        }
    }
    if !differ.is_empty() {
        return Err(format!(
            "the title's bytes differ at {} of {} places (another build?): {}",
            differ.len(),
            sites.len(),
            differ.join(", ")
        ));
    }
    if !std::is_x86_feature_detected!("avx") {
        return Err("the CPU has no AVX, which the stubs keep the vector registers with".into());
    }
    let mut spans: Vec<(usize, usize, &str, usize)> = sites
        .iter()
        .map(|s| (s.window + s.span, s.window + s.span + s.span_len(), s.name, s.window))
        .collect();
    spans.sort_unstable();
    if let Some(w) = spans.windows(2).find(|w| w[1].0 < w[0].1) {
        return Err(format!(
            "{} (title+{:#x}) and {} (title+{:#x}) overlap",
            w[0].2, w[0].3, w[1].2, w[1].3
        ));
    }
    let place = room(base, AREA).ok_or("no room for code near the title's")?;
    let mirror = place;
    let slow_at = place + 64;
    let slow = slow(slow_at, resolve).ok_or("the call's code could not be made")?;
    let mut used = (64 + slow.len()).next_multiple_of(16);
    let mut made: Vec<(Hooked, Vec<u8>, [u8; 5])> = Vec::new();
    for site in sites {
        let at = base + site.window + site.span;
        let to = place + used;
        let there = unsafe {
            std::slice::from_raw_parts((base + site.window) as *const u8, usize::from(site.len))
        };
        let Some(table) = site.window(there) else {
            return Err(format!(
                "{} (title+{:#x}): the image's bytes there are not the recorded ones",
                site.name, site.window
            ));
        };
        let (Some(body), Some(jump)) = (
            stub_with(site, &table, there, at, to, cells, slow_at, mirror, 0),
            crate::console_insn::jump(at, to),
        ) else {
            return Err(format!(
                "{} (title+{:#x}): not a store the stubs take, or out of reach",
                site.name,
                site.window + site.span
            ));
        };
        if used + body.len() > AREA {
            return Err("no room for code near the title's".into());
        }
        used += body.len().next_multiple_of(16);
        made.push((
            Hooked {
                name: site.name,
                span: site.window + site.span,
                stub: to,
                len: body.len(),
            },
            body,
            jump,
        ));
    }
    unsafe { std::ptr::copy_nonoverlapping(slow.as_ptr(), slow_at as *mut u8, slow.len()) };
    for (hooked, body, _) in &made {
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), hooked.stub as *mut u8, body.len()) };
    }
    for (site, (hooked, _, jump)) in sites.iter().zip(&made) {
        let (at, len) = (base + hooked.span, site.span_len());
        let mut old = 0;
        unsafe {
            if VirtualProtect(at as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err(format!(
                    "{}: Windows would not make the title's code writable",
                    site.name
                ));
            }
            std::ptr::write_bytes(at as *mut u8, 0x90, len);
            std::ptr::copy_nonoverlapping(jump.as_ptr(), at as *mut u8, jump.len());
            VirtualProtect(at as *const _, len, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, len);
        }
    }
    tracing::info!(
        sites = made.len(),
        stores = sites
            .iter()
            .flat_map(|s| s.insns)
            .filter(|i| matches!(i, Insn::Store(..)))
            .count(),
        code = used,
        "heap hooks: the title's stores into its view heap go through our view and are noted (LEILA_HEAP_HOOKS)"
    );
    Ok((made.into_iter().map(|m| m.0).collect(), mirror))
}

#[derive(Debug, Clone)]
pub struct PoolHooked {
    pub stubs: Vec<Hooked>,
    pub mirror: usize,
}

#[cfg(windows)]
pub unsafe fn apply_pools(
    base: usize,
    size: usize,
    special: usize,
    resolve: usize,
    link: usize,
    copy: usize,
) -> Result<PoolHooked, String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let there = |at: usize, len: usize| -> Option<&[u8]> {
        (at.checked_add(len)? <= size)
            .then(|| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) })
    };
    let mut differ = Vec::new();
    let mut check = |name: &str, at: usize, len: u16, digest: u64, tls: &[Tls]| {
        match there(at, usize::from(len)) {
            Some(found) if recorded(len, digest, tls, found).is_some() => {}
            Some(found) => differ.push(format!(
                "{name} (title+{at:#x}: {len} bytes whose BLAKE3-64 is {:016x}, not the recorded {digest:016x})",
                Site::tag(found)
            )),
            None => differ.push(format!("{name} (title+{at:#x}: outside the image)")),
        }
    };
    let (copy_at, copy_len, copy_digest, copy_tls, call) = pool_users::COPY;
    check("pool copy", copy_at, copy_len, copy_digest, copy_tls);
    for s in pool_users::LINKS.iter().chain(pool_users::SPECIAL) {
        check(s.name, s.window, s.len, s.digest, s.tls);
    }
    let (table_at, table_len, table_digest) = pool_users::TABLE;
    check("pool switch table", table_at, table_len, table_digest, &[]);
    for (_, s) in pool_users::CASES {
        check(s.name, s.window, s.len, s.digest, s.tls);
    }
    if !differ.is_empty() {
        return Err(format!(
            "the title's bytes differ at {} places (another build?): {}",
            differ.len(),
            differ.join(", ")
        ));
    }
    if !std::is_x86_feature_detected!("avx") {
        return Err("the CPU has no AVX, which the stubs keep the vector registers with".into());
    }
    let place = room(base, 1 << 20).ok_or("no room for code near the title's")?;
    let mirror = place;
    let slow_at = place + 64;
    let slow = slow(slow_at, resolve).ok_or("the call's code could not be made")?;
    let tramp = (slow_at + slow.len()).next_multiple_of(16);
    let mut jump_copy = vec![0x48, 0xb8];
    jump_copy.extend((copy as u64).to_le_bytes());
    jump_copy.extend([0xff, 0xe0]);
    let mut used = (tramp - place + jump_copy.len()).next_multiple_of(16);
    let mut code: Vec<(usize, Vec<u8>)> = vec![(slow_at, slow), (tramp, jump_copy)];
    let mut stubs = Vec::new();
    let mut make =
        |s: &Site, used: &mut usize, code: &mut Vec<(usize, Vec<u8>)>| -> Result<usize, String> {
            let (at, to) = (base + s.window + s.span, place + *used);
            let here = there(s.window, usize::from(s.len)).ok_or("outside the image")?;
            let table = s.window(here).ok_or("not the recorded bytes")?;
            let body =
                stub_with(s, &table, here, at, to, special, slow_at, mirror, link).ok_or_else(|| {
                    format!(
                        "{} (title+{:#x}): not a store the stubs take",
                        s.name, s.window
                    )
                })?;
            *used += body.len().next_multiple_of(16);
            stubs.push(Hooked {
                name: s.name,
                span: s.window + s.span,
                stub: to,
                len: body.len(),
            });
            code.push((to, body));
            Ok(to)
        };
    let mut spans = Vec::new();
    for s in pool_users::LINKS.iter().chain(pool_users::SPECIAL) {
        let to = make(s, &mut used, &mut code)?;
        let jump = crate::console_insn::jump(base + s.window + s.span, to).ok_or("out of reach")?;
        spans.push((base + s.window + s.span, s.span_len(), jump));
    }
    let table = base + pool_users::TABLE.0;
    let mut entries = Vec::new();
    for (index, s) in pool_users::CASES {
        let to = make(s, &mut used, &mut code)?;
        let rel = i32::try_from(to as i64 - table as i64)
            .map_err(|_| "the switch's table cannot reach the stubs")?;
        entries.push((table + 4 * index, rel));
    }
    let call_at = base + copy_at + call;
    let rel = i32::try_from(tramp as i64 - (call_at + 5) as i64)
        .map_err(|_| "the copy's call cannot reach its stub")?;
    if used > 1 << 20 {
        return Err("no room for code near the title's".into());
    }
    for (at, body) in &code {
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), *at as *mut u8, body.len()) };
    }
    let write = |at: usize, bytes: &[u8], protect: u32| -> Result<(), String> {
        let mut old = 0;
        unsafe {
            if VirtualProtect(at as *const _, bytes.len(), protect, &mut old) == 0 {
                return Err(format!(
                    "Windows would not make title+{:#x} writable",
                    at - base
                ));
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
            VirtualProtect(at as *const _, bytes.len(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
        }
        Ok(())
    };
    for (at, len, jump) in spans {
        let mut bytes = vec![0x90; len];
        bytes[..5].copy_from_slice(&jump);
        write(at, &bytes, PAGE_EXECUTE_READWRITE)?;
    }
    for (at, rel) in entries {
        write(at, &rel.to_le_bytes(), PAGE_READWRITE)?;
    }
    let mut call_bytes = vec![0xe8];
    call_bytes.extend(rel.to_le_bytes());
    write(call_at, &call_bytes, PAGE_EXECUTE_READWRITE)?;
    tracing::info!(
        stubs = stubs.len(),
        code = used,
        "pool hooks: the pools' fill, their free lists' links and the special pool's stores are hooked (LEILA_POOL_HOOKS)"
    );
    Ok(PoolHooked { stubs, mirror })
}

#[cfg(windows)]
const AREA: usize = 4 << 20;

#[cfg(windows)]
fn room(at: usize, len: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    let at = at & !0xffff;
    (0x100_0000..0x6000_0000)
        .step_by(0x100_0000)
        .flat_map(|d| [at.checked_sub(d), at.checked_add(d)])
        .flatten()
        .find_map(|place| {
            let got = unsafe {
                VirtualAlloc(
                    place as *const _,
                    len,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            } as usize;
            (got != 0).then_some(got)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sites_hold_windows_that_fit() {
        let all = sites();
        assert_eq!(all.len(), 340, "the sites of the three tables");
        assert_eq!(
            all.iter().map(|s| usize::from(s.len)).sum::<usize>(),
            11_188,
            "the bytes of the windows they name"
        );
        let mut spans: Vec<(usize, usize, &str)> = all
            .iter()
            .map(|s| (s.window + s.span, s.window + s.span + s.span_len(), s.name))
            .collect();
        spans.sort_unstable();
        for w in spans.windows(2) {
            assert!(w[1].0 >= w[0].1, "{} and {} overlap", w[0].2, w[1].2);
        }
        let mut windows: Vec<usize> = all.iter().map(|s| s.window).collect();
        windows.sort_unstable();
        assert_eq!(
            windows.windows(2).filter(|w| w[0] == w[1]).count(),
            0,
            "one window named by two sites"
        );
        for site in &all {
            let len = usize::from(site.len);
            assert!(site.span + site.span_len() <= len, "{}", site.name);
            assert!(site.span_len() >= 5, "{}: room for the jump", site.name);
            assert_ne!(site.digest, 0, "{}", site.name);
            for t in site.tls {
                assert!(
                    usize::from(t.at) + 9 <= len,
                    "{}: a TLS load past its window",
                    site.name
                );
            }
        }
    }

    fn made(
        name: &'static str,
        window: &[u8],
        tls: &'static [Tls],
        span: usize,
        insns: &'static [Insn],
        flags_live: bool,
    ) -> Site {
        Site {
            name,
            window: 0x1000,
            len: window.len() as u16,
            digest: Site::tag(window),
            tls,
            span,
            insns,
            flags_live,
        }
    }

    pub(super) fn fixtures() -> Vec<(Site, Vec<u8>)> {
        let mut all = Vec::new();
        let mut put = |window: &[u8], tls, span, insns: &'static [Insn], flags, name| {
            all.push((made(name, window, tls, span, insns, flags), window.to_vec()));
        };
        put(
            &[
                0x81, 0xe1, 0xe0, 0x7f, 0x00, 0x00, 0xc5, 0xfc, 0x10, 0x02, 0xc5, 0xfc, 0x11,
                0x04, 0x31, 0x0f, 0xb6, 0x43, 0x10, 0x3b, 0x45, 0x00,
            ],
            &[],
            10,
            &[Insn::Store(5, Note::Record)],
            false,
            "record store",
        );
        put(
            &[
                0x48, 0x8d, 0x14, 0x01, 0x48, 0x89, 0x57, 0x10, 0x48, 0x8b, 0x54, 0x01, 0x48,
                0x48, 0x89, 0x13, 0x48, 0x89, 0x5c, 0x01, 0x48,
            ],
            &[],
            4,
            &[
                Insn::Store(4, Note::Other),
                Insn::Plain(5),
                Insn::Store(3, Note::Other),
                Insn::Store(5, Note::Other),
            ],
            false,
            "lists of the allocator",
        );
        put(
            &[0x49, 0x89, 0xd3, 0x89, 0x11, 0x48, 0x89, 0xd0, 0x4d, 0x21, 0xcb],
            &[],
            3,
            &[Insn::Store(2, Note::Freed), Insn::Plain(3)],
            false,
            "slot given back",
        );
        put(
            &[0x41, 0x89, 0x2e, 0x49, 0x8d, 0x94, 0x14, 0x00, 0x00, 0x02, 0x00],
            &[],
            0,
            &[Insn::Store(3, Note::Link), Insn::Plain(8)],
            true,
            "free list's link",
        );
        put(
            &[0x48, 0x89, 0x13, 0xe9, 0x00, 0x01, 0x00, 0x00],
            &[],
            0,
            &[Insn::Store(3, Note::Other), Insn::Relative(5, 1)],
            false,
            "store and branch",
        );
        put(
            &[
                0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x89, 0x13, 0x48,
                0x89, 0x4b, 0x08,
            ],
            &[Tls { at: 0, reg: 0 }],
            0,
            &[
                Insn::Plain(9),
                Insn::Store(3, Note::Other),
                Insn::Store(4, Note::Other),
            ],
            false,
            "tls window",
        );
        put(
            &[0x66, 0x89, 0x46, 0x02],
            &[],
            0,
            &[Insn::Store(4, Note::Record)],
            false,
            "case of the switch",
        );
        put(
            &[0x49, 0xc7, 0x06, 0x00, 0x00, 0x00, 0x00, 0x49, 0x89, 0x5e, 0x08],
            &[],
            0,
            &[Insn::Store(7, Note::Other), Insn::Store(4, Note::Other)],
            false,
            "node filled",
        );
        all
    }

    pub(super) fn title_windows() -> Option<std::collections::HashMap<usize, Vec<u8>>> {
        let text = std::fs::read_to_string(std::env::var_os("LEILA_HEAP_WINDOWS")?).ok()?;
        let mut out = std::collections::HashMap::new();
        for line in text.lines() {
            let (at, hex) = line.trim_end().split_once(' ')?;
            let at = usize::from_str_radix(at, 16).ok()?;
            let hex = hex.as_bytes();
            if hex.len() % 2 != 0 {
                return None;
            }
            let mut window = Vec::with_capacity(hex.len() / 2);
            for c in hex.chunks(2) {
                window.push(u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()?);
            }
            out.insert(at, window);
        }
        (!out.is_empty()).then_some(out)
    }

    #[test]
    fn no_row_holds_bytes_the_tls_redirect_changes() {
        let Some(windows) = title_windows() else {
            return;
        };
        let mut met = 0;
        for site in sites() {
            let Some(here) = windows.get(&site.window) else {
                continue;
            };
            let len = usize::from(site.len);
            assert_eq!(here.len(), len, "{}", site.name);
            for at in 0..len {
                if !begins_a_tls_load(&here[at..]) {
                    continue;
                }
                met += 1;
                assert!(
                    site.tls.iter().any(|t| usize::from(t.at) == at) && at + 9 <= len,
                    "{}: a TLS-array load at +{at:#x} the row neither names nor stops before",
                    site.name
                );
            }
        }
        assert!(
            met >= 1,
            "a TLS-array load among the title's windows of the tables"
        );
    }

    #[test]
    fn a_window_that_stops_before_a_load_hashes_the_title_not_the_thunk() {
        let code: Vec<u8> = [
            &[0x48, 0x89, 0x13, 0x48, 0x89, 0x4b, 0x08][..],
            &[0xe9, 0x00, 0x01, 0x00, 0x00][..],
            &tls_load_insn(0)[..],
        ]
        .concat();
        let insns: &[Insn] = &[
            Insn::Store(3, Note::Other),
            Insn::Store(4, Note::Other),
            Insn::Relative(5, 1),
        ];
        let (base, place) = (0x1_4000_0000usize, 0x1_3ff0_0000usize);
        let stops = made("stops before the load", &code[..12], &[], 0, insns, false);
        let cuts = made("cuts into the load", &code[..14], &[], 0, insns, false);
        let at = base + 0x1000;
        let mut made_stub: Option<Vec<u8>> = None;
        for thunk in [0x1_3fe0_0000usize, 0x1_1000_0000] {
            let mut image = code.clone();
            let rel = (thunk as i64 - (at + 12 + 5) as i64) as i32;
            image[12] = 0xe8;
            image[13..17].copy_from_slice(&rel.to_le_bytes());
            image[17..21].copy_from_slice(&[0x0f, 0x1f, 0x40, 0x00]);
            let there = stops
                .window(&image[..12])
                .unwrap_or_else(|| panic!("thunk {thunk:#x}: the title's bytes, stopped short"));
            assert_eq!(there, code[..12], "the same bytes either way");
            let code_of_stub = stub(
                &stops,
                &there,
                at,
                place + 0x100,
                0x7ff6_1234_5678,
                place,
                place + 0x80,
            )
            .unwrap();
            if let Some(first) = &made_stub {
                assert_eq!(first, &code_of_stub, "the stub does not reach the thunk");
            } else {
                made_stub = Some(code_of_stub);
            }
            assert_eq!(cuts.window(&code[..14]).unwrap(), code[..14]);
            assert!(cuts.window(&image[..14]).is_none(), "thunk {thunk:#x}");
        }
    }

    #[test]
    fn named_tls_loads_are_whole_instructions_of_the_span() {
        let mut met = 0;
        for site in sites() {
            let end = site.span + site.insns.iter().map(|i| i.len()).sum::<usize>();
            for t in site.tls {
                let at = usize::from(t.at);
                met += 1;
                if at < site.span || at >= end {
                    continue;
                }
                let mut offset = site.span;
                let whole = site.insns.iter().any(|insn| {
                    let here = offset == at && matches!(*insn, Insn::Plain(9));
                    offset += insn.len();
                    here
                });
                assert!(
                    whole,
                    "{}: a TLS load at +{at:#x} of its span that no Plain(9) is",
                    site.name
                );
            }
        }
        assert!(met >= 1, "the tables name TLS loads of their own");
    }

    fn begins_a_tls_load(code: &[u8]) -> bool {
        if code.len() >= 9 {
            return tls_load(code).is_some();
        }
        let nth = |i: usize| code.get(i).copied();
        if nth(0) != Some(0x65) || !matches!(nth(1), Some(0x48) | Some(0x4c)) {
            return false;
        }
        if nth(2).is_some_and(|b| b != 0x8b) {
            return false;
        }
        if let Some(m) = nth(3) {
            let reg = m >> 3 & 7 | (nth(1).unwrap_or(0x48) & 4) << 1;
            if m & 0xc7 != 0x04 || reg == 4 {
                return false;
            }
        }
        let tail = [0x25, 0x58, 0, 0, 0];
        [4, 5, 6, 7, 8]
            .into_iter()
            .all(|i| nth(i).is_none_or(|b| b == tail[i - 4]))
    }

    #[test]
    fn a_window_that_differs_is_not_the_recorded_one() {
        for (site, window) in fixtures() {
            assert_eq!(
                site.window(&window).unwrap(),
                window,
                "{}: the recorded bytes come back",
                site.name
            );
            for at in 0..window.len() {
                let mut other = window.clone();
                other[at] ^= 0x01;
                assert!(
                    site.window(&other).is_none(),
                    "{}: byte {at} changed",
                    site.name
                );
            }
            assert!(
                site.window(&window[..window.len() - 1]).is_none(),
                "{}: a byte too few",
                site.name
            );
            let mut longer = window.clone();
            longer.push(0x90);
            assert!(
                site.window(&longer).is_none(),
                "{}: a byte too many",
                site.name
            );
        }
    }

    #[test]
    fn stores_are_taken_apart_and_made_to_a_register() {
        let s = decode(&[0xc5, 0xfc, 0x11, 0x04, 0x31]).unwrap();
        assert_eq!((s.size, s.source), (32, None));
        assert_eq!(s.lea(0), [0x48, 0x8d, 0x04, 0x31]);
        assert_eq!(s.to(2), [0xc5, 0xfc, 0x11, 0x02]);
        let s = decode(&[0xc4, 0xc1, 0x7c, 0x11, 0x04, 0x31]).unwrap();
        assert_eq!(s.lea(0), [0x49, 0x8d, 0x04, 0x31]);
        assert_eq!(s.to(2), [0xc4, 0xe1, 0x7c, 0x11, 0x02]);
        let s = decode(&[0xc4, 0x81, 0x7c, 0x11, 0x04, 0x02]).unwrap();
        assert_eq!(s.lea(0), [0x4b, 0x8d, 0x04, 0x02]);
        assert_eq!(s.to(1), [0xc4, 0xe1, 0x7c, 0x11, 0x01]);
        let s = decode(&[0x48, 0x89, 0x13]).unwrap();
        assert_eq!((s.size, s.source), (8, Some(2)));
        assert_eq!(s.lea(0), [0x48, 0x8d, 0x03]);
        assert_eq!(s.to(1), [0x48, 0x89, 0x11]);
        let s = decode(&[0x89, 0x11]).unwrap();
        assert_eq!((s.size, s.source), (4, Some(2)));
        assert_eq!(s.to(3), [0x89, 0x13]);
        let s = decode(&[0x49, 0xc7, 0x06, 0, 0, 0, 0]).unwrap();
        assert_eq!((s.size, s.source), (8, None));
        assert_eq!(s.lea(0), [0x49, 0x8d, 0x06]);
        assert_eq!(s.to(2), [0x48, 0xc7, 0x02, 0, 0, 0, 0]);
        let s = decode(&[0x49, 0x89, 0x5e, 0x08]).unwrap();
        assert_eq!((s.size, s.source), (8, Some(3)));
        assert_eq!(s.lea(0), [0x49, 0x8d, 0x46, 0x08]);
        assert_eq!(s.to(2), [0x48, 0x89, 0x1a]);
        let s = decode(&[0x41, 0x89, 0x46, 0x10]).unwrap();
        assert_eq!((s.size, s.source), (4, Some(0)));
        assert_eq!(s.lea(1), [0x49, 0x8d, 0x4e, 0x10]);
        assert_eq!(s.to(2), [0x40, 0x89, 0x02]);
        let s = decode(&[0x45, 0x89, 0x8c, 0xc4, 0x00, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!((s.size, s.source), (4, Some(9)));
        assert_eq!(s.lea(0), [0x49, 0x8d, 0x84, 0xc4, 0x00, 0x01, 0x00, 0x00]);
        assert_eq!(decode(&[0x88, 0x21]).unwrap().source, Some(0));
        assert!(decode(&[0x48, 0x89, 0x04, 0x24]).is_none());
        assert!(decode(&[0x48, 0x89, 0x05, 0, 0, 0, 0]).is_none());
        assert!(decode(&[0x48, 0x8b, 0x13]).is_none());
        assert!(decode(&[0x48, 0x89, 0xd3]).is_none());
        assert!(decode(&[0xf0, 0x48, 0x89, 0x13]).is_none());
        assert!(decode(&[0xc5, 0xfc, 0x10, 0x04, 0x31]).is_none());
    }

    extern "system" fn no_link(_: u64, _: u32) {}

    #[test]
    fn every_fixture_site_has_a_stub() {
        let (base, place) = (0x1_4000_0000usize, 0x1_3ff0_0000usize);
        for (site, window) in fixtures() {
            let at = base + site.window + site.span;
            let code = stub_with(
                &site,
                &window,
                &window,
                at,
                place + 0x100,
                0x7ff6_1234_5678,
                place,
                place + 0x80,
                no_link as *const () as usize,
            )
            .unwrap_or_else(|| panic!("{}", site.name));
            let back = i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap()) as i64;
            assert_eq!(
                (place + 0x100 + code.len()) as i64 + back,
                (at + site.span_len()) as i64,
                "{}",
                site.name
            );
        }
        assert!(slow(place, 0x7ff6_0000_1000).is_some());
    }

    #[test]
    fn every_site_of_the_tables_has_a_stub() {
        let Some(windows) = title_windows() else {
            return;
        };
        let (base, place) = (0x1_4000_0000usize, 0x1_3ff0_0000usize);
        for site in sites() {
            let window = windows.get(&site.window).unwrap_or_else(|| {
                panic!("{}: no window of the title's at {:#x}", site.name, site.window)
            });
            assert_eq!(window.len(), usize::from(site.len), "{}", site.name);
            assert_eq!(&site.window(window).unwrap(), window, "{}", site.name);
            for at in 0..window.len() {
                let mut other = window.clone();
                other[at] ^= 0x01;
                assert!(site.window(&other).is_none(), "{}: byte {at}", site.name);
            }
            let at = base + site.window + site.span;
            let code = stub(&site, window, at, place + 0x100, 0x7ff6_1234_5678, place, place + 0x80)
                .unwrap_or_else(|| panic!("{}", site.name));
            let back = i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap()) as i64;
            assert_eq!(
                (place + 0x100 + code.len()) as i64 + back,
                (at + site.span_len()) as i64,
                "{}",
                site.name
            );
        }
    }

    #[test]
    fn tls_redirected_loads_are_the_titles_and_call_the_same_thunk() {
        let mut met = 0;
        for (site, window) in fixtures() {
            met += redirected(&site, &window) as usize;
        }
        for (site, window) in table_fixtures() {
            met += redirected(&site, &window) as usize;
        }
        assert!(
            met >= 1,
            "a window with a TLS-array load among the fixtures (the tables have them at +0x399cdf,
             +0x399d03 and +0x399e04)"
        );
    }

    fn table_fixtures() -> Vec<(Site, Vec<u8>)> {
        let Some(windows) = title_windows() else {
            return Vec::new();
        };
        sites()
            .into_iter()
            .filter_map(|s| windows.get(&s.window).map(|w| (s, w.clone())))
            .collect()
    }

    fn redirected(site: &Site, window: &[u8]) -> bool {
        let (base, place, thunks) = (0x1_4000_0000usize, 0x1_3ff0_0000usize, 0x1_3fe0_0000usize);
        let mut found = window.to_vec();
        let mut loads = vec![];
        let mut i = 0;
        while i + 9 <= found.len() {
            if let Some(reg) = tls_load(&found[i..]) {
                let thunk = thunks + 32 * usize::from(reg);
                let rel = (thunk as i64 - (base + site.window + i + 5) as i64) as i32;
                found[i] = 0xe8;
                found[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
                found[i + 5..i + 9].copy_from_slice(&[0x0f, 0x1f, 0x40, 0x00]);
                loads.push((i, reg, thunk));
                i += 9;
            } else {
                i += 1;
            }
        }
        if loads.is_empty() {
            return false;
        }
        assert_eq!(&site.window(&found).unwrap(), window, "{}", site.name);
        let mut other = found.clone();
        other[loads[0].0 + 5] = 0x90;
        assert!(
            site.window(&other).is_none(),
            "{}: not the redirect's nop",
            site.name
        );
        let at = base + site.window + site.span;
        let (to, cells, mirror) = (place + 0x100, 0x7ff6_1234_5678, place + 0x80);
        let plain = stub_with(site, window, window, at, to, cells, place, mirror, 0).unwrap();
        let redirected = stub_with(site, window, &found, at, to, cells, place, mirror, 0)
            .unwrap_or_else(|| panic!("{}", site.name));
        let holds = |code: &[u8], seq: &[u8]| code.windows(seq.len()).any(|w| w == seq);
        let mut longer = 0;
        for &(i, reg, thunk) in &loads {
            if !(site.span..site.span + site.span_len()).contains(&i) {
                continue;
            }
            let mut call = vec![0x48 | reg >> 3, 0xb8 | reg & 7];
            call.extend((thunk as u64).to_le_bytes());
            if reg >= 8 {
                call.push(0x41);
            }
            call.extend([0xff, 0xd0 | reg & 7]);
            assert!(
                holds(&plain, &tls_load_insn(reg)[..]),
                "{}: the plain stub holds the title's load",
                site.name
            );
            assert!(
                holds(&redirected, &call),
                "{}: the redirected stub calls the same thunk",
                site.name
            );
            assert!(
                !holds(&plain, &call),
                "{}: the plain stub does not",
                site.name
            );
            longer += call.len() - 9;
        }
        assert_eq!(redirected.len(), plain.len() + longer, "{}", site.name);
        for (code, what) in [(&plain, "as the title has it"), (&redirected, "redirected")] {
            let back = i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap()) as i64;
            assert_eq!(
                (to + code.len()) as i64 + back,
                (at + site.span_len()) as i64,
                "{}: {} jumps back",
                site.name,
                what
            );
        }
        true
    }

    #[cfg(windows)]
    #[test]
    fn hooked_stores_write_through_our_view_and_note_their_slots() {
        if title_windows().is_none() {
            return;
        }
        stub_tests::run();
    }
}

#[cfg(all(test, windows))]
mod stub_tests {
    use super::*;

    #[repr(C)]
    struct Cells {
        base: u64,
        len: u64,
        deltas: *mut u64,
        slots: *mut u8,
        blocks: *mut u8,
        told: *mut u8,
        any: u8,
        _pad: [u8; 7],
    }

    const _: () = assert!(size_of::<Cells>() == CELLS_LEN);

    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    static ANSWER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    extern "system" fn resolve(block: u64) -> u64 {
        ASKED.store(block, std::sync::atomic::Ordering::Relaxed);
        ANSWER.load(std::sync::atomic::Ordering::Relaxed)
    }

    extern "system" fn link(at: u64, value: u32) {
        unsafe { (at as *mut u32).write_unaligned(value) };
    }

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct State {
        regs: [u64; 16],
        flags: u64,
        ymm: [u8; 512],
    }

    fn alloc(len: usize, exec: bool) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc,
        };
        let at = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                if exec {
                    PAGE_EXECUTE_READWRITE
                } else {
                    PAGE_READWRITE
                },
            )
        } as usize;
        assert_ne!(at, 0);
        at
    }

    fn harness(span: &[u8]) -> (Vec<u8>, usize) {
        let mut code = vec![
            0x53, 0x56, 0x57, 0x55, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
        ];
        code.extend([0x48, 0x81, 0xec, 0xa0, 0, 0, 0]);
        for k in 6u8..16 {
            code.extend([
                0xc5,
                if k < 8 { 0xfa } else { 0x7a },
                0x7f,
                0x84 | (k & 7) << 3,
                0x24,
            ]);
            code.extend((16 * u32::from(k - 6)).to_le_bytes());
        }
        code.push(0x51);
        code.extend([0xff, 0xb1, 0x80, 0, 0, 0, 0x9d]);
        for k in 0u8..16 {
            code.extend([
                0xc5,
                if k < 8 { 0xfe } else { 0x7e },
                0x6f,
                0x81 | (k & 7) << 3,
            ]);
            code.extend((136 + 32 * u32::from(k)).to_le_bytes());
        }
        for reg in (0u8..16).filter(|&r| r != 1 && r != 4) {
            code.extend([0x48 | (reg >> 3) << 2, 0x8b, 0x81 | (reg & 7) << 3]);
            code.extend((8 * u32::from(reg)).to_le_bytes());
        }
        code.extend([0x48, 0x8b, 0x49, 0x08]);
        for _ in 0..16 {
            code.extend([0x6a, 0x00]);
        }
        let at = code.len();
        code.extend(span);
        code.extend([0x48, 0x8d, 0xa4, 0x24, 0x80, 0, 0, 0]);
        code.extend([0x51, 0x48, 0x8b, 0x4c, 0x24, 0x08]);
        for reg in (0u8..16).filter(|&r| r != 1 && r != 4) {
            code.extend([0x48 | (reg >> 3) << 2, 0x89, 0x81 | (reg & 7) << 3]);
            code.extend((8 * u32::from(reg)).to_le_bytes());
        }
        code.extend([0x9c, 0x58, 0x48, 0x89, 0x81, 0x80, 0, 0, 0]);
        code.extend([0x58, 0x48, 0x89, 0x41, 0x08]);
        for k in 0u8..16 {
            code.extend([
                0xc5,
                if k < 8 { 0xfe } else { 0x7e },
                0x7f,
                0x81 | (k & 7) << 3,
            ]);
            code.extend((136 + 32 * u32::from(k)).to_le_bytes());
        }
        code.push(0x59);
        for k in 6u8..16 {
            code.extend([
                0xc5,
                if k < 8 { 0xfa } else { 0x7a },
                0x6f,
                0x84 | (k & 7) << 3,
                0x24,
            ]);
            code.extend((16 * u32::from(k - 6)).to_le_bytes());
        }
        code.extend([0x48, 0x8d, 0xa4, 0x24, 0xa0, 0, 0, 0]);
        code.extend([
            0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5d, 0x5f, 0x5e, 0x5b,
        ]);
        code.extend([0xc5, 0xf8, 0x77, 0xc3]);
        (code, at)
    }

    struct Heap {
        title: usize,
        ours: usize,
        slots: Vec<u8>,
        blocks: Vec<u8>,
        told: Vec<u8>,
        deltas: Vec<u64>,
        cells: Box<Cells>,
        mirror: Box<[u64; 2]>,
        asked: u64,
    }

    const LEN: usize = 32 << 16;
    const PLAIN_LEN: usize = 0x80000;

    fn memory() -> (usize, usize, usize) {
        static MEMORY: std::sync::OnceLock<(usize, usize, usize)> = std::sync::OnceLock::new();
        *MEMORY.get_or_init(|| {
            (
                alloc(LEN, false),
                alloc(LEN, false),
                alloc(PLAIN_LEN, false),
            )
        })
    }

    fn generated(site: &Site) -> bool {
        site.name.starts_with("frame user")
    }

    impl Heap {
        fn new(len: u64, pointers: bool) -> Heap {
            let (title, ours, plain) = memory();
            let middle = (title + LEN / 2) as u64;
            for at in [title, ours] {
                unsafe { std::ptr::write_bytes(at as *mut u8, 0, LEN) };
                if pointers {
                    unsafe { std::slice::from_raw_parts_mut(at as *mut u64, LEN / 8) }.fill(middle);
                } else {
                    unsafe {
                        ((at + 0x10040 + 0x60 + 0x48) as *mut u64).write(0x0bad_cafe_f00d_d00d)
                    };
                }
            }
            unsafe { std::slice::from_raw_parts_mut(plain as *mut u64, PLAIN_LEN / 8) }
                .fill(middle);
            let mut heap = Heap {
                title,
                ours,
                slots: vec![0; LEN / 32 + 1],
                blocks: vec![0; (LEN / 0x10000 + 1) * LINE],
                told: vec![0; (LEN / 0x10000 + 1) * LINE],
                deltas: (0..=LEN / 0x10000)
                    .map(|b| {
                        if b % 2 == 0 {
                            ours.wrapping_sub(title) as u64
                        } else {
                            0
                        }
                    })
                    .collect(),
                cells: Box::new(Cells {
                    base: title as u64,
                    len,
                    deltas: std::ptr::null_mut(),
                    slots: std::ptr::null_mut(),
                    blocks: std::ptr::null_mut(),
                    told: std::ptr::null_mut(),
                    any: 0,
                    _pad: [0; 7],
                }),
                mirror: Box::new([0; 2]),
                asked: u64::MAX,
            };
            heap.cells.deltas = heap.deltas.as_mut_ptr();
            heap.cells.slots = heap.slots.as_mut_ptr();
            heap.cells.blocks = heap.blocks.as_mut_ptr();
            heap.cells.told = heap.told.as_mut_ptr();
            heap.mirror = Box::new([heap.cells.base, heap.cells.len]);
            heap
        }

        fn bytes(at: usize) -> Vec<u8> {
            unsafe { std::slice::from_raw_parts(at as *const u8, LEN) }.to_vec()
        }

        fn state(&self, site: &Site) -> State {
            let t = self.title as u64;
            let mut regs = [0u64; 16];
            regs[0] = 0x60;
            regs[1] = t + 0x10040;
            regs[2] = 0x1122_3344_5566_7788;
            regs[3] = t + 0x308;
            regs[5] = 0x55;
            regs[6] = 0x60;
            regs[7] = t + 0x200;
            regs[8] = 0x20;
            regs[9] = t + 0x40;
            regs[10] = t + 0x10100;
            regs[11] = 0xabcdef;
            regs[12] = 0x12;
            regs[13] = 0x13;
            regs[14] = t + 0x418;
            regs[15] = 0x1000;
            let over: &[(usize, u64)] = match site.window {
                0x1228e4 => &[(0, 0x10200)],
                0x325bbf3 => &[(6, 0x600)],
                0x325be0c => &[(0, 0x700)],
                0x399c96 => &[(15, 0x800)],
                0x5574df1 => &[(0, 0x10400)],
                0x12639f => &[(2, 0x900)],
                0x13b3def => &[(2, 0xa00)],
                0x555e3ad | 0x555e3c0 => &[(0, 0x10000)],
                0x18853e | 0x2474b9e => &[(0, 0xb00)],
                0x188554 | 0x2474bb4 => &[(0, 0xc00)],
                0x2474a42 | 0x2474a62 => &[(2, 0xd00)],
                0x4e9b4fa | 0x4e9b580 => &[(6, 0xe00)],
                _ => &[],
            };
            for &(reg, offset) in over {
                regs[reg] = t + offset;
            }
            if site.name.starts_with("special pool slot index") {
                regs[6] = t + 0x600;
            }
            if generated(site) {
                let setup = frame_users::SETUP
                    .iter()
                    .find(|s| s.0 == site.window)
                    .map_or(&[][..], |s| s.1);
                for &(reg, kind, value) in setup {
                    regs[reg as usize] = match kind {
                        1 => t + u64::from(value),
                        2 => memory().2 as u64 + u64::from(value),
                        _ => u64::from(value),
                    };
                }
            }
            State {
                regs,
                flags: 0xad7,
                ymm: std::array::from_fn(|k| (k as u8).wrapping_mul(7) ^ 0xa5),
            }
        }
    }

    type Run = unsafe extern "system" fn(*mut State);

    fn same(a: &[u8], b: &[u8], what: &str) {
        let differ: Vec<String> = (0..a.len().max(b.len()))
            .filter(|&k| a.get(k) != b.get(k))
            .take(12)
            .map(|k| format!("{k:#x}: {:02x?} / {:02x?}", a.get(k), b.get(k)))
            .collect();
        assert!(differ.is_empty(), "{what}: differ at {}", differ.join(", "));
    }

    fn retarget(site: &Site, window: &[u8], place: usize, zeros: usize) -> Vec<u8> {
        let (_, at) = harness(&window[site.span..site.span + site.span_len()]);
        let mut bytes = window.to_vec();
        let mut offset = site.span;
        for insn in site.insns {
            if let Insn::Relative(n, disp) = *insn {
                let end = place + at + (offset - site.span) + n;
                let rel = i32::try_from(zeros as i64 - end as i64).unwrap();
                bytes[offset + disp..offset + disp + 4].copy_from_slice(&rel.to_le_bytes());
            }
            offset += insn.len();
        }
        bytes
    }

    fn runs(
        site: &Site,
        window: &[u8],
        code: usize,
        slow_at: usize,
    ) -> [(State, Vec<u8>, Vec<u8>, Heap); 3] {
        std::array::from_fn(|n| {
            let mut heap = Heap::new(if n == 2 { 0 } else { LEN as u64 }, generated(site));
            let place = code + 0x8000 * (n + 1);
            let window = &retarget(site, window, place, code + 0x3f000);
            let span = &window[site.span..site.span + site.span_len()];
            let short = span.len() < 5;
            let padded: Vec<u8> = if short {
                [0x90; 5].iter().chain(span).copied().collect()
            } else {
                span.to_vec()
            };
            let (body, at) = harness(&padded);
            let at_span = at + if short { 5 } else { 0 };
            unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), place as *mut u8, body.len()) };
            if n > 0 {
                let to = place + 0x800;
                let stub = stub_with(
                    site,
                    window,
                    window,
                    place + at_span,
                    to,
                    &raw const *heap.cells as usize,
                    slow_at,
                    heap.mirror.as_ptr() as usize,
                    link as *const () as usize,
                )
                .unwrap();
                let jump = crate::console_insn::jump(place + at, to).unwrap();
                unsafe {
                    std::ptr::copy_nonoverlapping(stub.as_ptr(), to as *mut u8, stub.len());
                    std::ptr::write_bytes((place + at) as *mut u8, 0x90, padded.len());
                    std::ptr::copy_nonoverlapping(jump.as_ptr(), (place + at) as *mut u8, 5);
                }
            }
            ANSWER.store(
                heap.ours.wrapping_sub(heap.title) as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            ASKED.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
            let mut state = heap.state(site);
            unsafe { std::mem::transmute::<usize, Run>(place)(&mut state) };
            heap.asked = ASKED.load(std::sync::atomic::Ordering::Relaxed);
            let (title, ours) = (Heap::bytes(heap.title), Heap::bytes(heap.ours));
            (state, title, ours, heap)
        })
    }

    pub(super) fn run() {
        let code = alloc(0x40000, true);
        let slow_at = code + 0x20000;
        let body = slow(slow_at, resolve as *const () as usize).unwrap();
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), slow_at as *mut u8, body.len()) };
        let pools = pool_users::LINKS
            .iter()
            .chain(pool_users::SPECIAL)
            .copied()
            .chain(pool_users::CASES.iter().map(|c| c.1));
        let windows = super::tests::title_windows().expect("the title's windows, for this test");
        let mut missing = 0;
        for site in sites()
            .into_iter()
            .filter(|s| !generated(s) || frame_users::TESTED.contains(&s.window))
            .chain(pools)
        {
            let Some(window) = windows.get(&site.window) else {
                missing += 1;
                continue;
            };
            let [
                (plain, title_plain, _, before),
                (hooked, title_hooked, ours_hooked, heap),
                (off, title_off, ours_off, quiet),
            ] = runs(&site, window, code, slow_at);
            let name = site.name;
            let initial = Heap::bytes(Heap::new(0, generated(&site)).title);
            let status = |s: &State, h: &Heap| State {
                regs: s.regs.map(|r| {
                    let off = r.wrapping_sub(h.title as u64);
                    if off < 2 * LEN as u64 {
                        off | 1 << 63
                    } else {
                        r
                    }
                }),
                flags: if site.flags_live { s.flags & 0x8d5 } else { 0 },
                ..*s
            };
            assert_eq!(
                status(&hooked, &heap),
                status(&plain, &before),
                "{name}: hooked"
            );
            if site
                .insns
                .iter()
                .any(|i| matches!(i, Insn::Store(_, Note::Link)))
            {
                same(
                    &title_hooked,
                    &title_plain,
                    &format!("{name}: the link at the title's address"),
                );
                assert!(
                    heap.slots.iter().all(|&b| b == 0) && heap.cells.any == 0,
                    "{name}: nothing noted"
                );
                continue;
            }
            assert_eq!(
                status(&off, &quiet),
                status(&plain, &before),
                "{name}: hooked, no heap"
            );
            same(
                &title_hooked,
                &initial,
                &format!("{name}: the title's memory is not written"),
            );
            same(
                &ours_hooked,
                &title_plain,
                &format!("{name}: our view has what the title's would"),
            );
            same(
                &title_off,
                &title_plain,
                &format!("{name}: no heap, the title's address"),
            );
            same(&ours_off, &initial, &format!("{name}: no heap, not ours"));
            assert!(
                quiet
                    .slots
                    .iter()
                    .chain(&quiet.blocks)
                    .chain(&quiet.told)
                    .all(|&b| b == 0)
                    && quiet.cells.any == 0,
                "{name}: no heap, no notes"
            );
            for slot in (0..LEN)
                .filter(|&k| title_plain[k] != initial[k])
                .map(|k| k / 32)
            {
                assert_ne!(heap.slots[slot], 0, "{name}: slot {slot} noted");
                assert_eq!(
                    (
                        heap.blocks[((slot * 32) >> 16) * LINE],
                        heap.told[((slot * 32) >> 16) * LINE]
                    ),
                    (1, 1),
                    "{name}: its block"
                );
            }
            assert_eq!(heap.cells.any, 1, "{name}");
            let stores = site
                .insns
                .iter()
                .filter(|i| matches!(i, Insn::Store(..)))
                .count();
            let notes: Vec<u8> = site
                .insns
                .iter()
                .filter_map(|i| match *i {
                    Insn::Store(_, note) => Some(note as u8),
                    Insn::Plain(_) | Insn::Relative(..) => None,
                })
                .collect();
            let noted: Vec<u8> = heap.slots.iter().copied().filter(|&s| s != 0).collect();
            assert!(
                !noted.is_empty()
                    && noted.len() <= 2 * stores
                    && noted.iter().all(|s| notes.contains(s)),
                "{name}: {noted:?}"
            );
            let second = (0x10000..0x20000).any(|k| title_plain[k] != initial[k]);
            if !generated(&site) {
                assert_eq!(
                    heap.asked,
                    if second { 1 } else { u64::MAX },
                    "{name}: asked"
                );
            }
        }
        assert_eq!(missing, 0, "windows of the tables the private copy does not have");
    }
}
