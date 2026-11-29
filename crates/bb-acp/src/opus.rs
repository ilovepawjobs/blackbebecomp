
use audiopus_sys as sys;

const RESET_STATE: i32 = 4028;

pub const MAX_FRAMES: usize = 5760;

pub struct Decoder {
    state: *mut sys::OpusDecoder,
    channels: usize,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new(channels: u32) -> Option<Decoder> {
        let mut error = 0;
        let state = unsafe { sys::opus_decoder_create(48_000, channels as i32, &mut error) };
        (error == 0 && !state.is_null()).then_some(Decoder { state, channels: channels as usize })
    }

    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Option<usize> {
        out.resize(MAX_FRAMES * self.channels, 0.0);
        let n = unsafe { sys::opus_decode_float(self.state, packet.as_ptr(), packet.len() as i32, out.as_mut_ptr(), MAX_FRAMES as i32, 0) };
        if n < 0 {
            return None;
        }
        out.truncate(n as usize * self.channels);
        Some(n as usize)
    }

    pub fn reset(&mut self) {
        unsafe { sys::opus_decoder_ctl(self.state, RESET_STATE) };
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { sys::opus_decoder_destroy(self.state) };
    }
}
