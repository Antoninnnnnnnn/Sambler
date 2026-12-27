use super::decode::{AudioError, check_duration, sample};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Integer,
    Float,
    ALaw,
    MuLaw,
}

pub(super) struct Wav {
    input: BufReader<File>,
    remaining: u64,
    pub rate: u32,
    bytes_per_sample: usize,
    bytes_per_frame: usize,
    encoding: Encoding,
    buffer: Vec<u8>,
}

fn u16le(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes[..2].try_into().unwrap())
}
fn u32le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

/// ITU-T G.711 A-law, to 16-bit linear.
fn a_law(byte: u8) -> i16 {
    let byte = byte ^ 0x55;
    let exponent = (byte >> 4) & 7;
    let mantissa = i16::from(byte & 0x0f) << 4;
    let magnitude = match exponent {
        0 => mantissa + 8,
        _ => (mantissa + 0x108) << (exponent - 1),
    };
    if byte & 0x80 != 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// ITU-T G.711 mu-law, to 16-bit linear.
fn mu_law(byte: u8) -> i16 {
    const BIAS: i16 = 0x84;
    let byte = !byte;
    let magnitude = (((i16::from(byte & 0x0f) << 3) + BIAS) << ((byte >> 4) & 7)) - BIAS;
    if byte & 0x80 != 0 {
        -magnitude
    } else {
        magnitude
    }
}

impl Wav {
    pub fn open(file: File, size: u64, stop: &CancellationToken) -> Result<Self, AudioError> {
        let mut input = BufReader::new(file);
        let mut riff = [0; 12];
        input
            .read_exact(&mut riff)
            .map_err(|_| AudioError::Invalid)?;
        if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
            return Err(AudioError::Unsupported);
        }
        // A program that writes to a pipe (`ffmpeg -f wav -`) cannot come back to
        // fill in the sizes: it leaves 0xFFFFFFFF or 0. An interrupted recording
        // states more than it holds. In all cases the file itself is right.
        let stated = 8 + u64::from(u32le(&riff[4..]));
        let streamed = stated == 8 || stated > size;
        let end = if streamed { size } else { stated };
        let mut format = None;
        let mut data = None;
        let mut offset = 12;
        while offset + 8 <= end {
            if stop.is_cancelled() {
                return Err(AudioError::Stopped);
            }
            let mut header = [0; 8];
            input
                .read_exact(&mut header)
                .map_err(|_| AudioError::Invalid)?;
            let len = u64::from(u32le(&header[4..]));
            let start = offset + 8;
            if &header[..4] == b"data" {
                if data.is_none() {
                    let rest = size - start;
                    let len = if streamed && len == 0 { rest } else { len };
                    data = Some((start, len.min(rest)));
                }
            } else if start + len > end {
                return Err(AudioError::Invalid);
            }
            match &header[..4] {
                b"fmt " if format.is_none() => {
                    if len < 16 {
                        return Err(AudioError::Invalid);
                    }
                    let mut fmt = [0; 40];
                    input
                        .read_exact(&mut fmt[..len.min(40) as usize])
                        .map_err(|_| AudioError::Invalid)?;
                    let mut tag = u16le(&fmt);
                    if tag == 0xfffe {
                        // KSDATAFORMAT_SUBTYPE_{PCM,IEEE_FLOAT,ALAW,MULAW}: only
                        // Data1 varies.
                        if len < 40
                            || u16le(&fmt[16..]) < 22
                            || &fmt[26..] != b"\0\0\0\0\x10\0\x80\0\0\xaa\0\x38\x9b\x71"
                        {
                            return Err(AudioError::Unsupported);
                        }
                        tag = u16le(&fmt[24..]);
                        if u16le(&fmt[18..]) > u16le(&fmt[14..]) {
                            return Err(AudioError::Invalid);
                        }
                    }
                    let channels = usize::from(u16le(&fmt[2..]));
                    let rate = u32le(&fmt[4..]);
                    let bits = u16le(&fmt[14..]);
                    let encoding = match (tag, bits) {
                        (1, 8 | 16 | 24 | 32) => Encoding::Integer,
                        (3, 32 | 64) => Encoding::Float,
                        (6, 8) => Encoding::ALaw,
                        (7, 8) => Encoding::MuLaw,
                        _ => return Err(AudioError::Unsupported),
                    };
                    let width = usize::from(bits / 8);
                    let frame = channels * width;
                    if rate == 0 || frame == 0 || frame != usize::from(u16le(&fmt[12..])) {
                        return Err(AudioError::Invalid);
                    }
                    format = Some((rate, width, frame, encoding));
                }
                _ => (),
            }
            if format.is_some() && data.is_some() {
                break;
            }
            offset = start + len + (len & 1);
            input
                .seek(SeekFrom::Start(offset))
                .map_err(|_| AudioError::Read)?;
        }
        let (rate, bytes_per_sample, bytes_per_frame, encoding) =
            format.ok_or(AudioError::Invalid)?;
        let (start, len) = data.ok_or(AudioError::Invalid)?;
        let remaining = len - len % bytes_per_frame as u64; // Whole frames only.
        check_duration(remaining / bytes_per_frame as u64, rate)?;
        input
            .seek(SeekFrom::Start(start))
            .map_err(|_| AudioError::Read)?;
        Ok(Self {
            input,
            remaining,
            rate,
            bytes_per_sample,
            bytes_per_frame,
            encoding,
            buffer: vec![0; (64 * 1024 / bytes_per_frame).min(1024) * bytes_per_frame],
        })
    }

    pub fn duration_ms(&self) -> u64 {
        self.remaining / self.bytes_per_frame as u64 * 1000 / u64::from(self.rate)
    }

    pub fn read(&mut self, mono: &mut Vec<f32>) -> Result<bool, AudioError> {
        let n = self.remaining.min(self.buffer.len() as u64) as usize;
        if n == 0 {
            return Ok(false);
        }
        self.input
            .read_exact(&mut self.buffer[..n])
            .map_err(|_| AudioError::Read)?;
        self.remaining -= n as u64;
        let channels = (self.bytes_per_frame / self.bytes_per_sample) as f32;
        let encoding = self.encoding;
        mono.extend(
            self.buffer[..n]
                .chunks_exact(self.bytes_per_frame)
                .map(|frame| {
                    frame
                        .chunks_exact(self.bytes_per_sample)
                        .map(|bytes| match bytes {
                            [b] => match encoding {
                                Encoding::ALaw => f32::from(a_law(*b)) / 32768.0,
                                Encoding::MuLaw => f32::from(mu_law(*b)) / 32768.0,
                                _ => (f32::from(*b) - 128.0) / 128.0,
                            },
                            [a, b] => f32::from(i16::from_le_bytes([*a, *b])) / 32768.0,
                            [a, b, c] => i32::from_le_bytes([0, *a, *b, *c]) as f32 / 2147483648.0,
                            [a, b, c, d] if encoding == Encoding::Float => {
                                sample(f32::from_le_bytes([*a, *b, *c, *d]))
                            }
                            [a, b, c, d] => {
                                i32::from_le_bytes([*a, *b, *c, *d]) as f32 / 2147483648.0
                            }
                            bytes => sample(f64::from_le_bytes(
                                bytes.try_into().expect("validated sample width"),
                            ) as f32),
                        })
                        .sum::<f32>()
                        / channels
                }),
        );
        Ok(true)
    }
}
