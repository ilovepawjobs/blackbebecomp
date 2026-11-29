
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Truncated(&'static str),
    Bad(&'static str),
    Rva(u32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated(what) => write!(f, "the image ends inside {what}"),
            Error::Bad(what) => write!(f, "not a PE32+ image: {what}"),
            Error::Rva(rva) => write!(f, "RVA {rva:#x} lies in no section"),
        }
    }
}

impl std::error::Error for Error {}

fn u16_at(b: &[u8], at: usize, what: &'static str) -> Result<u16, Error> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or(Error::Truncated(what))
}

fn u32_at(b: &[u8], at: usize, what: &'static str) -> Result<u32, Error> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or(Error::Truncated(what))
}

fn u64_at(b: &[u8], at: usize, what: &'static str) -> Result<u64, Error> {
    b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).ok_or(Error::Truncated(what))
}

pub mod dir {
    pub const EXPORT: usize = 0;
    pub const IMPORT: usize = 1;
    pub const EXCEPTION: usize = 3;
    pub const BASE_RELOC: usize = 5;
    pub const TLS: usize = 9;
    pub const LOAD_CONFIG: usize = 10;
    pub const IAT: usize = 12;
    pub const DELAY_IMPORT: usize = 13;
}

pub mod scn {
    pub const CNT_UNINITIALIZED_DATA: u32 = 0x0000_0080;
    pub const MEM_EXECUTE: u32 = 0x2000_0000;
    pub const MEM_READ: u32 = 0x4000_0000;
    pub const MEM_WRITE: u32 = 0x8000_0000;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_offset: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Directory {
    pub rva: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportName {
    Name { hint: u16, name: String },
    Ordinal(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub name: ImportName,
    pub iat_rva: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedDll {
    pub dll: String,
    pub functions: Vec<Import>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub name: Option<String>,
    pub ordinal: u32,
    pub target: ExportTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportTarget {
    Rva(u32),
    Forwarder(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tls {
    pub raw_data_start: u64,
    pub raw_data_end: u64,
    pub index_address: u64,
    pub callbacks_address: u64,
    pub zero_fill: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone)]
pub struct Image {
    pub machine: u16,
    pub characteristics: u16,
    pub entry_rva: u32,
    pub image_base: u64,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub subsystem: u16,
    pub dll_characteristics: u16,
    pub directories: Vec<Directory>,
    pub sections: Vec<Section>,
}

pub const MACHINE_AMD64: u16 = 0x8664;

impl Image {
    pub fn parse(file: &[u8]) -> Result<Image, Error> {
        if file.get(0..2) != Some(b"MZ") {
            return Err(Error::Bad("no MZ signature"));
        }
        let pe = u32_at(file, 0x3C, "the MS-DOS header")? as usize;
        if file.get(pe..pe + 4) != Some(b"PE\0\0") {
            return Err(Error::Bad("no PE signature"));
        }
        let coff = pe + 4;
        let machine = u16_at(file, coff, "the COFF header")?;
        let sections_count = u16_at(file, coff + 2, "the COFF header")? as usize;
        let optional_size = u16_at(file, coff + 16, "the COFF header")? as usize;
        let characteristics = u16_at(file, coff + 18, "the COFF header")?;
        let opt = coff + 20;
        let table = opt.checked_add(optional_size).ok_or(Error::Truncated("the optional header"))?;
        let header = file.get(opt..table).ok_or(Error::Truncated("the optional header"))?;
        if u16_at(header, 0, "the optional header")? != 0x20B {
            return Err(Error::Bad("the optional header is not PE32+ (magic 0x20B)"));
        }
        let o = |off: usize| u32_at(header, off, "the optional header");
        let entry_rva = o(16)?;
        let image_base = u64_at(header, 24, "the optional header")?;
        let section_alignment = o(32)?;
        let file_alignment = o(36)?;
        let size_of_image = o(56)?;
        let size_of_headers = o(60)?;
        let subsystem = u16_at(header, 68, "the optional header")?;
        let dll_characteristics = u16_at(header, 70, "the optional header")?;
        let directory_count = o(108)? as usize;
        let entries = &header[112..]; // The count at offset 108 occupies four bytes.
        if directory_count > entries.len() / 8 {
            return Err(Error::Bad("directory count exceeds the optional header"));
        }
        let mut directories = Vec::with_capacity(directory_count.min(16));
        for entry in entries.chunks_exact(8).take(directory_count.min(16)) {
            directories.push(Directory {
                rva: u32_at(entry, 0, "a data directory")?,
                size: u32_at(entry, 4, "a data directory")?,
            });
        }
        let mut sections = Vec::with_capacity(sections_count);
        for i in 0..sections_count {
            let at = table + i * 40;
            let raw_name = file.get(at..at + 8).ok_or(Error::Truncated("the section table"))?;
            let end = raw_name.iter().position(|&c| c == 0).unwrap_or(8);
            sections.push(Section {
                name: String::from_utf8_lossy(&raw_name[..end]).into_owned(),
                virtual_size: u32_at(file, at + 8, "the section table")?,
                virtual_address: u32_at(file, at + 12, "the section table")?,
                raw_size: u32_at(file, at + 16, "the section table")?,
                raw_offset: u32_at(file, at + 20, "the section table")?,
                characteristics: u32_at(file, at + 36, "the section table")?,
            });
        }
        Ok(Image {
            machine,
            characteristics,
            entry_rva,
            image_base,
            section_alignment,
            file_alignment,
            size_of_image,
            size_of_headers,
            subsystem,
            dll_characteristics,
            directories,
            sections,
        })
    }

    pub fn directory(&self, index: usize) -> Directory {
        self.directories.get(index).copied().unwrap_or_default()
    }

    pub fn file_offset(&self, rva: u32) -> Result<usize, Error> {
        if rva < self.size_of_headers {
            return Ok(rva as usize);
        }
        for s in &self.sections {
            let size = s.virtual_size.max(s.raw_size);
            if rva >= s.virtual_address && rva < s.virtual_address.saturating_add(size) {
                let within = rva - s.virtual_address;
                if within >= s.raw_size {
                    return Err(Error::Rva(rva));
                }
                return Ok((s.raw_offset + within) as usize);
            }
        }
        Err(Error::Rva(rva))
    }

    fn c_string(&self, file: &[u8], rva: u32) -> Result<String, Error> {
        let at = self.file_offset(rva)?;
        let rest = file.get(at..).ok_or(Error::Truncated("a name"))?;
        let end = rest.iter().position(|&c| c == 0).ok_or(Error::Truncated("a name"))?;
        Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
    }

    pub fn imports(&self, file: &[u8]) -> Result<Vec<ImportedDll>, Error> {
        let d = self.directory(dir::IMPORT);
        if d.rva == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut at = self.file_offset(d.rva)?;
        loop {
            let lookup = u32_at(file, at, "the import directory table")?;
            let name_rva = u32_at(file, at + 12, "the import directory table")?;
            let iat = u32_at(file, at + 16, "the import directory table")?;
            if lookup == 0 && name_rva == 0 && iat == 0 {
                break;
            }
            let dll = self.c_string(file, name_rva)?;
            let table = if lookup != 0 { lookup } else { iat };
            let mut functions = Vec::new();
            let mut entry = self.file_offset(table)?;
            let mut slot = iat;
            loop {
                let v = u64_at(file, entry, "an import lookup table")?;
                if v == 0 {
                    break;
                }
                let name = if v & (1 << 63) != 0 {
                    ImportName::Ordinal((v & 0xFFFF) as u16)
                } else {
                    let hint_rva = (v & 0x7FFF_FFFF) as u32;
                    let hint_at = self.file_offset(hint_rva)?;
                    ImportName::Name { hint: u16_at(file, hint_at, "a hint/name entry")?, name: self.c_string(file, hint_rva + 2)? }
                };
                functions.push(Import { name, iat_rva: slot });
                entry += 8;
                slot += 8;
            }
            out.push(ImportedDll { dll, functions });
            at += 20;
        }
        Ok(out)
    }

    pub fn exports(&self, file: &[u8]) -> Result<Vec<Export>, Error> {
        let d = self.directory(dir::EXPORT);
        if d.rva == 0 {
            return Ok(Vec::new());
        }
        let at = self.file_offset(d.rva)?;
        let base = u32_at(file, at + 16, "the export directory")?;
        let functions = u32_at(file, at + 20, "the export directory")? as usize;
        let names = u32_at(file, at + 24, "the export directory")? as usize;
        let address_table = self.file_offset(u32_at(file, at + 28, "the export directory")?)?;
        let name_table = u32_at(file, at + 32, "the export directory")?;
        let ordinal_table = u32_at(file, at + 36, "the export directory")?;
        let mut named = vec![None; functions];
        if names > 0 {
            let name_at = self.file_offset(name_table)?;
            let ordinal_at = self.file_offset(ordinal_table)?;
            for i in 0..names {
                let index = u16_at(file, ordinal_at + 2 * i, "the export ordinal table")? as usize;
                let name = self.c_string(file, u32_at(file, name_at + 4 * i, "the export name table")?)?;
                if let Some(slot) = named.get_mut(index) {
                    *slot = Some(name);
                }
            }
        }
        let mut out = Vec::new();
        for (i, name) in named.into_iter().enumerate() {
            let rva = u32_at(file, address_table + 4 * i, "the export address table")?;
            if rva == 0 {
                continue;
            }
            let target = if rva >= d.rva && rva < d.rva + d.size {
                ExportTarget::Forwarder(self.c_string(file, rva)?)
            } else {
                ExportTarget::Rva(rva)
            };
            out.push(Export { name, ordinal: base + i as u32, target });
        }
        Ok(out)
    }

    pub fn relocations(&self, file: &[u8]) -> Result<Vec<u32>, Error> {
        let d = self.directory(dir::BASE_RELOC);
        let mut out = Vec::new();
        if d.rva == 0 {
            return Ok(out);
        }
        let start = self.file_offset(d.rva)?;
        let mut at = start;
        while at < start + d.size as usize {
            let page = u32_at(file, at, "a base relocation block")?;
            let block = u32_at(file, at + 4, "a base relocation block")? as usize;
            if block < 8 {
                return Err(Error::Bad("a base relocation block shorter than its header"));
            }
            for i in 0..(block - 8) / 2 {
                let e = u16_at(file, at + 8 + 2 * i, "a base relocation entry")?;
                match e >> 12 {
                    0 => {}
                    10 => out.push(page + u32::from(e & 0x0FFF)),
                    _ => return Err(Error::Bad("a base relocation type other than DIR64 or ABSOLUTE")),
                }
            }
            at += block;
        }
        Ok(out)
    }

    pub fn tls(&self, file: &[u8]) -> Result<Option<Tls>, Error> {
        let d = self.directory(dir::TLS);
        if d.rva == 0 {
            return Ok(None);
        }
        let at = self.file_offset(d.rva)?;
        Ok(Some(Tls {
            raw_data_start: u64_at(file, at, "the TLS directory")?,
            raw_data_end: u64_at(file, at + 8, "the TLS directory")?,
            index_address: u64_at(file, at + 16, "the TLS directory")?,
            callbacks_address: u64_at(file, at + 24, "the TLS directory")?,
            zero_fill: u32_at(file, at + 32, "the TLS directory")?,
            characteristics: u32_at(file, at + 36, "the TLS directory")?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: &str = "title.exe";

    // Minimal PE32+ header followed by the requested number of section headers.
    fn headers(optional_size: u16, directories: u32, sections: u16) -> Vec<u8> {
        let pe = 0x40;
        let coff = pe + 4;
        let opt = coff + 20;
        let mut file = vec![0; opt + usize::from(optional_size) + usize::from(sections) * 40];
        file[..2].copy_from_slice(b"MZ");
        file[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        file[pe..coff].copy_from_slice(b"PE\0\0");
        file[coff..coff + 2].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
        file[coff + 2..coff + 4].copy_from_slice(&sections.to_le_bytes());
        file[coff + 16..coff + 18].copy_from_slice(&optional_size.to_le_bytes());
        file[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        file[opt + 108..opt + 112].copy_from_slice(&directories.to_le_bytes());
        file
    }

    // Original audit fixture: trailing file bytes must not extend the declared header.
    fn audit_headers(optional_size: u16, directories: u32) -> Vec<u8> {
        let mut file = vec![0; 512];
        file[..2].copy_from_slice(b"MZ");
        file[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        file[0x80..0x84].copy_from_slice(b"PE\0\0");
        file[0x84..0x86].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
        file[0x94..0x96].copy_from_slice(&optional_size.to_le_bytes());
        file[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        file[0x98 + 108..0x98 + 112].copy_from_slice(&directories.to_le_bytes());
        file
    }

    #[test]
    fn short_declared_optional_headers_cannot_read_trailing_file_bytes() {
        assert!(Image::parse(&audit_headers(112, 0)).is_ok());
        for size in [2, 111, 0, 1] {
            assert_eq!(
                Image::parse(&audit_headers(size, 0)).unwrap_err(),
                Error::Truncated("the optional header"),
                "declared size {size}",
            );
        }
    }

    #[test]
    fn declared_directories_cannot_read_trailing_file_bytes() {
        assert_eq!(
            Image::parse(&audit_headers(112, 1)).unwrap_err(),
            Error::Bad("directory count exceeds the optional header"),
        );
    }

    #[test]
    fn the_entire_declared_optional_header_must_be_present() {
        let mut file = headers(120, 0, 0);
        assert!(Image::parse(&file).is_ok());
        file.pop();
        assert!(matches!(Image::parse(&file), Err(Error::Truncated(_))));
    }

    #[test]
    fn all_declared_directories_must_fit_even_if_only_sixteen_are_exposed() {
        for count in [17, u32::MAX] {
            let file = headers(112 + 16 * 8, count, 0);
            assert!(matches!(Image::parse(&file), Err(Error::Bad(_))));
        }
    }

    #[test]
    fn sections_follow_the_declared_optional_header() {
        for (count, padding) in [(0, 0), (1, 0), (1, 8), (17, 0)] {
            let size = 112 + count as u16 * 8 + padding;
            let mut file = headers(size, count, 1);
            let table = file.len() - 40;
            if count > 0 {
                let first = table - usize::from(size) + 112;
                file[first..first + 4].copy_from_slice(&0x2000u32.to_le_bytes());
                file[first + 4..first + 8].copy_from_slice(&32u32.to_le_bytes());
            }
            file[table..table + 5].copy_from_slice(b".text");
            let image = Image::parse(&file).unwrap();
            assert_eq!(image.directories.len(), count.min(16) as usize);
            if count > 0 {
                assert_eq!(image.directories[0], Directory { rva: 0x2000, size: 32 });
            }
            assert_eq!(image.sections[0].name, ".text");
        }
    }

    #[test]
    fn the_games_headers_read_as_dumpbin_reads_them() {
        let Ok(file) = std::fs::read(GAME) else { return };
        let image = Image::parse(&file).unwrap();
        assert_eq!(image.machine, MACHINE_AMD64);
        assert_eq!(image.image_base, 0x1_4000_0000);
        assert_eq!(image.entry_rva, 0x56A_1EC8);
        assert_eq!(image.size_of_image, 0xB06_D000);
        assert_eq!(image.section_alignment, 0x1000);
        assert_eq!(image.file_alignment, 0x200);
        assert_eq!(image.sections.len(), 10);
        assert_eq!(image.directory(dir::IMPORT), Directory { rva: 0x679_1AB4, size: 0x564 });
        assert_eq!(image.directory(dir::EXCEPTION), Directory { rva: 0xABC_F000, size: 0x36_CBAC });
        assert_eq!(image.directory(dir::BASE_RELOC), Directory { rva: 0xAF4_1000, size: 0x12_A350 });
        assert_eq!(image.directory(dir::TLS), Directory { rva: 0x677_1DD0, size: 0x28 });
    }

    #[test]
    fn the_games_imports_are_the_ones_dumpbin_lists() {
        let Ok(file) = std::fs::read(GAME) else { return };
        let image = Image::parse(&file).unwrap();
        let imports = image.imports(&file).unwrap();
        assert_eq!(imports.len(), 68, "DLLs");
        let functions: usize = imports.iter().map(|d| d.functions.len()).sum();
        assert_eq!(functions, 587, "functions (dumpbin: 563 by name, 24 by ordinal)");
        let xmem = imports.iter().find(|d| d.dll.eq_ignore_ascii_case("xmem.dll")).unwrap();
        assert_eq!(xmem.functions.len(), 12);
        let relocations = image.relocations(&file).unwrap();
        assert!(!relocations.is_empty());
        assert!(image.tls(&file).unwrap().is_some());
    }

    #[test]
    fn bytes_that_are_not_an_image_are_refused() {
        assert_eq!(Image::parse(b"not an image").unwrap_err(), Error::Bad("no MZ signature"));
        let mut b = vec![0u8; 0x100];
        b[0] = b'M';
        b[1] = b'Z';
        b[0x3C] = 0x80;
        assert_eq!(Image::parse(&b).unwrap_err(), Error::Bad("no PE signature"));
    }
}
