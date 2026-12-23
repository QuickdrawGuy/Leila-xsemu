use object::read::archive::ArchiveFile;
use object::read::coff::{ImportFile, ImportName, ImportType};

use crate::{ImportSymbol, PeError};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibImport {
    pub dll: String,
    pub export: ImportSymbol,
    pub kind: LibImportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LibImportKind {
    Code,
    Data,
    Const,
}

#[derive(Debug, Default)]
pub struct ImportLibrary {
    pub imports: Vec<LibImport>,
    pub other_members: usize,
}

impl ImportLibrary {
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        let archive = ArchiveFile::parse(data)?;
        let mut lib = ImportLibrary::default();
        for member in archive.members() {
            let member = member?;
            match member.data(data) {
                Ok(bytes) => match ImportFile::parse(bytes) {
                    Ok(import) => lib.imports.push(LibImport {
                        dll: String::from_utf8_lossy(import.dll()).into_owned(),
                        export: match import.import() {
                            ImportName::Name(name) => ImportSymbol::Name {
                                hint: 0,
                                name: String::from_utf8_lossy(name).into_owned(),
                            },
                            ImportName::Ordinal(o) => ImportSymbol::Ordinal(o),
                        },
                        kind: match import.import_type() {
                            ImportType::Code => LibImportKind::Code,
                            ImportType::Data => LibImportKind::Data,
                            ImportType::Const => LibImportKind::Const,
                        },
                    }),
                    Err(_) => lib.other_members += 1,
                },
                Err(_) => lib.other_members += 1,
            }
        }
        lib.imports.sort();
        lib.imports.dedup();
        Ok(lib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member_header(size: usize) -> [u8; 60] {
        let mut header = [0u8; 60];
        let size_field = format!("{:<10}", size);
        header[48..58].copy_from_slice(size_field.as_bytes());
        header[58] = b'`';
        header[59] = b'\n';
        header
    }

    fn junk_archive() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(b"!<arch>\n");
        data.extend_from_slice(&member_header(4));
        data.extend_from_slice(b"junk");
        data
    }

    #[test]
    fn oversized_member_is_counted_not_fatal() {
        let mut data = junk_archive();
        data.extend_from_slice(&member_header(0x100));
        data.extend_from_slice(b"12345678");
        let lib =
            ImportLibrary::parse(&data).expect("oversized member must not fail the whole parse");
        assert!(lib.imports.is_empty());
        assert_eq!(lib.other_members, 2);
    }

    #[test]
    fn single_junk_member_unchanged() {
        let lib = ImportLibrary::parse(&junk_archive()).expect("junk member is parseable");
        assert!(lib.imports.is_empty());
        assert_eq!(lib.other_members, 1);
    }
}
