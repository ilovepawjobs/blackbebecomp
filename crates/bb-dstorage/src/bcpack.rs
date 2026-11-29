
use std::ffi::c_void;
use std::sync::OnceLock;

const CANDIDATES: &[&str] = &[
    r"C:\Program Files (x86)\Microsoft GDK\261000\GXDK\bin\Scarlett\BCPack.dll",
];

type Decompress = unsafe extern "C" fn(usize, *mut c_void, usize, *const c_void, usize) -> i32;
type Compress = unsafe extern "C" fn(usize, *mut usize, *mut c_void, usize, *const c_void, usize) -> i32;

struct Codec {
    decompress: Option<Decompress>,
    compress: Option<Compress>,
}

fn codec() -> &'static Codec {
    static C: OnceLock<Codec> = OnceLock::new();
    C.get_or_init(|| {
        let mut paths: Vec<String> = std::env::var("BLACKBEBE_BCPACK_DLL").ok().into_iter().collect();
        paths.extend(CANDIDATES.iter().map(|s| s.to_string()));
        for p in paths {
            let wide: Vec<u16> = p.encode_utf16().chain([0]).collect();
            let m = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
            if m.is_null() {
                continue;
            }
            let (d, c) = unsafe {
                (
                    windows_sys::Win32::System::LibraryLoader::GetProcAddress(m, c"BCPackDecompress".as_ptr().cast()),
                    windows_sys::Win32::System::LibraryLoader::GetProcAddress(m, c"BCPackCompress".as_ptr().cast()),
                )
            };
            crate::trace(format_args!("BCPack: the GDK's BCPack.dll from {p}"));
            return unsafe { Codec { decompress: d.map(|f| std::mem::transmute::<_, Decompress>(f)), compress: c.map(|f| std::mem::transmute::<_, Compress>(f)) } };
        }
        eprintln!("Blackbebe: the GDK's BCPack.dll was not found (set BLACKBEBE_BCPACK_DLL): BCPack requests fail");
        Codec { decompress: None, compress: None }
    })
}

pub fn decompress(bc: usize, packed: &[u8], out_size: usize) -> Result<Vec<u8>, i32> {
    let f = codec().decompress.ok_or(crate::E_NOTIMPL)?;
    let mut out = vec![0u8; out_size];
    let hr = unsafe { f(bc, out.as_mut_ptr().cast(), out_size, packed.as_ptr().cast(), packed.len()) };
    if hr < 0 { Err(hr) } else { Ok(out) }
}

pub fn compress(bc: usize, blocks: &[u8]) -> Result<Vec<u8>, i32> {
    let f = codec().compress.ok_or(crate::E_NOTIMPL)?;
    let mut out = vec![0u8; blocks.len() * 2 + 4096];
    let mut size = 0usize;
    let hr = unsafe { f(bc, &mut size, out.as_mut_ptr().cast(), out.len(), blocks.as_ptr().cast(), blocks.len()) };
    if hr < 0 {
        return Err(hr);
    }
    out.truncate(size);
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip() {
        if super::codec().decompress.is_none() {
            return;
        }
        for (bc, block) in [(1usize, 8usize), (5, 16), (7, 16)] {
            let mut blocks: Vec<u8> = (0..4096 * block).map(|i| ((i * 2654435761usize) >> 13) as u8 & if i % 7 == 0 { 0xFF } else { 0x0F }).collect();
            if bc == 7 {
                for b in blocks.chunks_mut(16) {
                    b[0] = 0x40 | (b[0] & 0x80);
                }
            }
            let packed = super::compress(bc, &blocks).unwrap_or_else(|e| panic!("BC{bc} compress {e:#x}"));
            let back = super::decompress(bc, &packed, blocks.len()).unwrap_or_else(|e| panic!("BC{bc} decompress {e:#x}"));
            assert_eq!(back, blocks, "BC{bc}");
            eprintln!("BC{bc}: {} -> {} bytes and back", blocks.len(), packed.len());
        }
    }
}
