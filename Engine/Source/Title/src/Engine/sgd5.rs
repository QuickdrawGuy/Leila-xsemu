pub const MAGIC: &[u8; 4] = b"SGD5";
const MARKER: [u8; 4] = 0x000D_DCE7_u32.to_le_bytes();
const MAX_UNPACKED: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    pub offset: usize,
    pub name: Option<&'a str>,
    pub kind: u8,
    packed: &'a [u8],
    unpacked_size: usize,
}

impl Record<'_> {
    pub fn unpack(&self) -> Option<Vec<u8>> {
        let mut state = zlib_rs::Inflate::new(false, 15);
        let room = self.unpacked_size.min(self.packed.len().saturating_mul(1032).saturating_add(64));
        let mut out = Vec::with_capacity(room);
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        loop {
            if out_pos == self.unpacked_size {
                let mut extra = [0u8; 1];
                let status = state
                    .decompress(
                        &self.packed[in_pos..],
                        &mut extra,
                        zlib_rs::InflateFlush::NoFlush,
                    )
                    .ok()?;
                return (status == zlib_rs::Status::StreamEnd
                    && state.total_out() as usize == self.unpacked_size)
                    .then_some(out);
            }
            if out_pos == out.len() {
                let next_len = if out.is_empty() {
                    self.unpacked_size
                        .min(self.packed.len().saturating_mul(4).max(4096))
                } else {
                    out.len().saturating_mul(2).min(self.unpacked_size)
                };
                out.resize(next_len, 0);
            }
            let status = state
                .decompress(
                    &self.packed[in_pos..],
                    &mut out[out_pos..],
                    zlib_rs::InflateFlush::NoFlush,
                )
                .ok()?;
            let next_in = state.total_in() as usize;
            let next_out = state.total_out() as usize;
            match status {
                zlib_rs::Status::StreamEnd => {
                    out.truncate(next_out);
                    return (next_out == self.unpacked_size).then_some(out);
                }
                zlib_rs::Status::Ok if next_in != in_pos || next_out != out_pos => {
                    in_pos = next_in;
                    out_pos = next_out;
                }
                zlib_rs::Status::Ok | zlib_rs::Status::BufError => return None,
            }
        }
    }
}

pub fn is_sgd5(file: &[u8]) -> bool {
    memchr::memmem::find(file, MAGIC).is_some()
}

pub fn records(file: &[u8]) -> impl Iterator<Item = Record<'_>> {
    memchr::memmem::find_iter(file, &MARKER).filter_map(|at| record(file, at))
}

fn record(file: &[u8], at: usize) -> Option<Record<'_>> {
    let u32_at = |o: usize| {
        file.get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")) as usize)
    };
    let n = u32_at(at.checked_sub(4)?)?;
    let unpacked_size = u32_at(at + 8)?;
    if u32_at(at + 4)? != n || n < 12 || unpacked_size > MAX_UNPACKED {
        return None;
    }
    let nul = at.checked_sub(6)?;
    Some(Record {
        offset: at,
        name: (file[nul] == 0).then(|| name_before(file, nul)).flatten(),
        kind: file[at - 5],
        packed: file.get(at + 12..at + n)?,
        unpacked_size,
    })
}

fn name_before(file: &[u8], nul: usize) -> Option<&str> {
    let run = file[..nul]
        .iter()
        .rposition(|b| !b.is_ascii_graphic())
        .map_or(0, |p| p + 1);
    (run.saturating_sub(1)..nul)
        .find(|&l| usize::from(file[l]) == nul - l)
        .and_then(|l| std::str::from_utf8(&file[l + 1..nul]).ok())
}

#[cfg(test)]
mod tests {
    use super::{MAGIC, MARKER, is_sgd5, records};

    fn stored(data: &[u8]) -> Vec<u8> {
        let mut stream = Vec::new();
        if data.is_empty() {
            stream.extend_from_slice(&[0x01, 0, 0, 0xff, 0xff]);
            return stream;
        }
        let mut chunks = data.chunks(65535).peekable();
        while let Some(chunk) = chunks.next() {
            let last = chunks.peek().is_none();
            stream.push(if last { 0x01 } else { 0x00 });
            let len = chunk.len() as u16;
            stream.extend_from_slice(&len.to_le_bytes());
            stream.extend_from_slice(&(!len).to_le_bytes());
            stream.extend_from_slice(chunk);
        }
        stream
    }

    fn packed_record(name: &str, kind: u8, data: &[u8]) -> Vec<u8> {
        let stream = stored(data);
        let n = (12 + stream.len()) as u32;
        let mut file = Vec::new();
        file.push((name.len() + 1) as u8);
        file.extend_from_slice(name.as_bytes());
        file.push(0);
        file.push(kind);
        file.extend_from_slice(&n.to_le_bytes());
        file.extend_from_slice(&MARKER);
        file.extend_from_slice(&n.to_le_bytes());
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(&stream);
        file
    }

    #[test]
    fn records_are_found_by_their_marker_and_unpack_to_their_bytes() {
        let one = packed_record("PS_Foo_abc_Wrapped", 0x32, b"shader contents 1");
        let zeros = vec![0xABu8; 70_000];
        let two = packed_record("CS_Bar_def_Wrapped", 0x3c, &zeros);
        let mut file = Vec::new();
        file.extend_from_slice(MAGIC);
        file.extend_from_slice(&one);
        file.extend_from_slice(b"between records");
        file.extend_from_slice(&two);
        assert!(is_sgd5(&file));
        let found: Vec<_> = records(&file).collect();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, Some("PS_Foo_abc_Wrapped"));
        assert_eq!(found[0].kind, 0x32);
        assert_eq!(found[0].unpack().as_deref(), Some(&b"shader contents 1"[..]));
        assert_eq!(found[1].name, Some("CS_Bar_def_Wrapped"));
        assert_eq!(found[1].kind, 0x3c);
        assert_eq!(found[1].unpack().as_deref(), Some(&zeros[..]));
    }

    #[test]
    fn an_empty_container_unpacks_and_a_wrong_declared_size_is_refused() {
        let empty = packed_record("PS_Empty_Wrapped", 0x32, b"");
        let record = records(&empty).next().expect("the record");
        assert_eq!(record.unpack(), Some(Vec::new()));

        let mut wrong = packed_record("PS_Empty_Wrapped", 0x32, b"");
        let at = memchr::memmem::find(&wrong, &MARKER).expect("the marker");
        wrong[at + 8..at + 12].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(records(&wrong).next().expect("the record").unpack(), None);
    }
}
