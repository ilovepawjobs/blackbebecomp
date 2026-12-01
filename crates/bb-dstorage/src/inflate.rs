use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};

const RETAINED: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Inflater {
    state: Option<Box<DecompressorOxide>>,
    output: Vec<u8>,
}

impl Inflater {
    pub(super) fn decompress(&mut self, input: &[u8], expected: usize) -> Result<&[u8], crate::HRESULT> {
        if expected > RETAINED {
            self.output = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(input, expected).map_err(|_| crate::E_FAIL)?;
            if self.output.len() != expected {
                return Err(crate::E_FAIL);
            }
            return Ok(&self.output);
        }
        let state = self.state.get_or_insert_with(Default::default);
        state.init();
        self.output.resize(expected, 0);
        let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
        let (status, _, written) = decompress(state, input, &mut self.output, 0, flags);
        if status != TINFLStatus::Done || written != expected {
            return Err(crate::E_FAIL);
        }
        Ok(&self.output)
    }

    pub(super) fn trim(&mut self) {
        if self.output.capacity() > RETAINED {
            self.output = Vec::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_streams_reset_state_and_validate_sizes_and_checksum() {
        let mut inflater = Inflater::default();
        for plain in [Vec::new(), vec![0x31; 1 << 20], vec![0x53; RETAINED + 17], (0..4097).map(|k| (k * 17) as u8).collect(), vec![0x97; 13]] {
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
            let baseline = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&packed, plain.len()).unwrap();
            assert_eq!(inflater.decompress(&packed, plain.len()).unwrap(), baseline);
            assert!(inflater.decompress(&packed, plain.len() + 1).is_err());
            if !plain.is_empty() {
                assert!(inflater.decompress(&packed, plain.len() - 1).is_err());
            }
            let mut damaged = packed.clone();
            let last = damaged.len() - 1;
            damaged[last] ^= 1;
            assert!(inflater.decompress(&damaged, plain.len()).is_err());
            assert!(inflater.decompress(&packed[..packed.len() - 1], plain.len()).is_err());
            assert_eq!(inflater.decompress(&packed, plain.len()).unwrap(), plain);
            inflater.trim();
        }
    }
}
