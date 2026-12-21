//! A small RIFF/WAVE reader.
//!
//! `hound` decodes samples well but does not give access to the `smpl` and `cue ` chunks, and it
//! refuses files whose header is slightly off. A linter needs both: the loop points, and a
//! description of what is wrong with the header.

use crate::source::{Format, LoopKind, LoopPoint, ReadError, Source};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Chunks other than `data` are small. A larger size is a damaged header.
const MAX_CHUNK: u64 = 1 << 20;
/// More loops than any sampler uses; keeps a hostile file from costing time.
const MAX_LOOPS: usize = 64;
const FRAMES_PER_BLOCK: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Encoding {
    fn bytes(self) -> usize {
        match self {
            Encoding::U8 => 1,
            Encoding::I16 => 2,
            Encoding::I24 => 3,
            Encoding::I32 | Encoding::F32 => 4,
            Encoding::F64 => 8,
        }
    }

    /// Full scale is 1.0. Integer formats reach -1.0 exactly and one step less than +1.0.
    fn decode(self, bytes: &[u8], out: &mut Vec<f32>) {
        match self {
            Encoding::U8 => out.extend(bytes.iter().map(|&b| (f32::from(b) - 128.0) / 128.0)),
            Encoding::I16 => out.extend(
                bytes
                    .as_chunks()
                    .0
                    .iter()
                    .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0),
            ),
            Encoding::I24 => out.extend(bytes.as_chunks::<3>().0.iter().map(|b| {
                // Shifted up so that the sign bit ends up in the right place.
                let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                v as f32 / 8_388_608.0
            })),
            Encoding::I32 => out.extend(
                bytes
                    .as_chunks()
                    .0
                    .iter()
                    .map(|b| (f64::from(i32::from_le_bytes(*b)) / 2_147_483_648.0) as f32),
            ),
            Encoding::F32 => {
                out.extend(bytes.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)));
            }
            Encoding::F64 => out.extend(
                bytes
                    .as_chunks()
                    .0
                    .iter()
                    .map(|b| f64::from_le_bytes(*b) as f32),
            ),
        }
    }
}

pub struct Wav {
    reader: BufReader<File>,
    format: Format,
    encoding: Encoding,
    loops: Vec<LoopPoint>,
    cues: usize,
    defects: Vec<String>,
    /// Bytes of audio that have not been read yet.
    left: u64,
    raw: Vec<u8>,
}

impl Wav {
    pub fn open(path: &Path) -> Result<Wav, ReadError> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let mut reader = BufReader::with_capacity(1 << 16, file);
        let mut head = [0u8; 12];
        reader
            .read_exact(&mut head)
            .map_err(|_| damaged("shorter than a WAV header"))?;
        match &head[..4] {
            b"RIFF" => {}
            b"RF64" | b"BW64" => {
                return Err(unsupported(
                    "RF64/BW64, the WAV variant for files over 4 GB",
                ));
            }
            b"RIFX" => return Err(unsupported("big-endian WAV (RIFX)")),
            _ => return Err(damaged("no RIFF header")),
        }
        if &head[8..12] != b"WAVE" {
            return Err(damaged("a RIFF file, but not a WAVE file"));
        }

        let mut fmt: Option<Vec<u8>> = None;
        let mut data: Option<(u64, u64)> = None;
        let mut smpl = Vec::new();
        let mut cues = 0;
        let mut defects = Vec::new();
        let mut pos: u64 = 12;
        while pos + 8 <= file_len {
            reader.seek(SeekFrom::Start(pos))?;
            let mut chunk = [0u8; 8];
            reader.read_exact(&mut chunk)?;
            let size = u64::from(u32_at(&chunk, 4).unwrap_or(0));
            let start = pos + 8;
            let available = file_len - start;
            match &chunk[..4] {
                b"data" if data.is_none() => {
                    if size == u64::from(u32::MAX) {
                        defects.push(
                            "the length in the header is not filled in (0xFFFFFFFF), as written by tools that stream to a pipe".to_string(),
                        );
                    } else if size > available {
                        defects.push(format!(
                            "cut off: the header announces {size} bytes of audio, the file has {available}"
                        ));
                    }
                    data = Some((start, size.min(available)));
                }
                id @ (b"fmt " | b"smpl" | b"cue ") => {
                    let mut body = Vec::new();
                    reader
                        .by_ref()
                        .take(size.min(MAX_CHUNK))
                        .read_to_end(&mut body)?;
                    match id {
                        b"fmt " if fmt.is_none() => fmt = Some(body),
                        b"smpl" => smpl = parse_loops(&body),
                        b"cue " => cues = u32_at(&body, 0).unwrap_or(0) as usize,
                        _ => {}
                    }
                }
                _ => {}
            }
            pos = start + size;
            // Chunks of odd size are followed by a padding byte, but some writers forget it.
            if size % 2 == 1 && !chunk_id_at(&mut reader, pos) {
                pos += 1;
            }
        }

        let fmt = fmt.ok_or_else(|| damaged("no fmt chunk"))?;
        let (format, encoding) = parse_fmt(&fmt)?;
        let (start, mut left) = data.ok_or_else(|| damaged("no data chunk"))?;
        let frame = (encoding.bytes() * usize::from(format.channels)) as u64;
        if left % frame != 0 {
            defects.push(format!(
                "the audio data ends in the middle of a frame ({} extra bytes)",
                left % frame
            ));
            left -= left % frame;
        }
        reader.seek(SeekFrom::Start(start))?;
        Ok(Wav {
            reader,
            format,
            encoding,
            loops: smpl,
            cues,
            defects,
            left,
            raw: Vec::new(),
        })
    }
}

impl Source for Wav {
    fn format(&self) -> &Format {
        &self.format
    }

    fn loops(&self) -> &[LoopPoint] {
        &self.loops
    }

    fn cue_points(&self) -> usize {
        self.cues
    }

    fn take_defects(&mut self) -> Vec<String> {
        std::mem::take(&mut self.defects)
    }

    fn next_block(&mut self, out: &mut Vec<f32>) -> Result<bool, ReadError> {
        out.clear();
        if self.left == 0 {
            return Ok(false);
        }
        let frame = self.encoding.bytes() * usize::from(self.format.channels);
        let want = self.left.min((frame * FRAMES_PER_BLOCK) as u64);
        self.raw.clear();
        let got = self.reader.by_ref().take(want).read_to_end(&mut self.raw)?;
        // The size came from the file system, so a short read means the file changed meanwhile.
        self.left = if (got as u64) < want {
            0
        } else {
            self.left - want
        };
        let whole = got - got % frame;
        self.encoding.decode(&self.raw[..whole], out);
        Ok(!out.is_empty())
    }
}

/// Whether a plausible chunk name starts here.
fn chunk_id_at(reader: &mut BufReader<File>, pos: u64) -> bool {
    let mut id = [0u8; 4];
    reader.seek(SeekFrom::Start(pos)).is_ok()
        && reader.read_exact(&mut id).is_ok()
        && id.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
}

fn parse_fmt(b: &[u8]) -> Result<(Format, Encoding), ReadError> {
    let too_short = || damaged("the fmt chunk is too short");
    let mut tag = u16_at(b, 0).ok_or_else(too_short)?;
    let channels = u16_at(b, 2).ok_or_else(too_short)?;
    let sample_rate = u32_at(b, 4).ok_or_else(too_short)?;
    let block_align = u16_at(b, 12).ok_or_else(too_short)?;
    let bits = u16_at(b, 14).ok_or_else(too_short)?;
    if tag == 0xFFFE {
        // WAVE_FORMAT_EXTENSIBLE: the real tag is the start of the sub-format GUID.
        tag = u16_at(b, 24).ok_or_else(too_short)?;
    }
    // Containers are whole bytes; 20 bits, for example, are stored in 3.
    let encoding = match (tag, bits) {
        (1, 1..=8) => Encoding::U8,
        (1, 9..=16) => Encoding::I16,
        (1, 17..=24) => Encoding::I24,
        (1, 25..=32) => Encoding::I32,
        (3, 32) => Encoding::F32,
        (3, 64) => Encoding::F64,
        (1 | 3, _) => return Err(damaged(&format!("{bits} bits per sample"))),
        (2 | 0x11, _) => return Err(unsupported("ADPCM-compressed WAV")),
        (6 | 7, _) => return Err(unsupported("A-law or mu-law WAV")),
        (0x55, _) => return Err(unsupported("MP3 inside a WAV file")),
        _ => return Err(unsupported(&format!("WAV with codec 0x{tag:04X}"))),
    };
    if channels == 0 {
        return Err(damaged("0 channels"));
    }
    if usize::from(block_align) != encoding.bytes() * usize::from(channels) {
        return Err(damaged(&format!(
            "the header contradicts itself: {channels} channels with {bits} bits do not fit a block size of {block_align} bytes"
        )));
    }
    let codec = match encoding {
        Encoding::F32 | Encoding::F64 => "PCM float",
        _ => "PCM",
    };
    let format = Format::new("WAV", codec, sample_rate, channels, Some(bits))?;
    Ok((format, encoding))
}

/// Layout of the `smpl` payload: nine 32-bit fields, of which the eighth is the number of loops,
/// then 24 bytes for each loop.
fn parse_loops(b: &[u8]) -> Vec<LoopPoint> {
    let count = u32_at(b, 28).unwrap_or(0) as usize;
    b.get(36..)
        .unwrap_or_default()
        .as_chunks::<24>()
        .0
        .iter()
        .take(count.min(MAX_LOOPS))
        .filter_map(|l| {
            Some(LoopPoint {
                kind: match u32_at(l, 4)? {
                    0 => LoopKind::Forward,
                    1 => LoopKind::PingPong,
                    2 => LoopKind::Backward,
                    _ => LoopKind::Other,
                },
                start: u64::from(u32_at(l, 8)?),
                end: u64::from(u32_at(l, 12)?),
            })
        })
        .collect()
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn damaged(what: &str) -> ReadError {
    ReadError::Damaged(what.to_string())
}

fn unsupported(what: &str) -> ReadError {
    ReadError::Unsupported(what.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(e: Encoding, bytes: &[u8]) -> Vec<f32> {
        let mut out = Vec::new();
        e.decode(bytes, &mut out);
        out
    }

    #[test]
    fn full_scale_of_every_encoding() {
        assert_eq!(decode(Encoding::U8, &[0, 128]), [-1.0, 0.0]);
        assert_eq!(
            decode(Encoding::I16, &[0, 0x80, 0xFF, 0x7F]),
            [-1.0, 32767.0 / 32768.0]
        );
        assert_eq!(
            decode(Encoding::I24, &[0, 0, 0x80, 0xFF, 0xFF, 0xFF, 0, 0, 0x40]),
            [-1.0, -1.0 / 8_388_608.0, 0.5]
        );
        assert_eq!(decode(Encoding::I32, &[0, 0, 0, 0x80]), [-1.0]);
        assert_eq!(decode(Encoding::F32, &1.5f32.to_le_bytes()), [1.5]);
        assert_eq!(decode(Encoding::F64, &(-0.25f64).to_le_bytes()), [-0.25]);
    }

    #[test]
    fn loops_are_limited_by_the_chunk() {
        let mut b = vec![0u8; 36 + 24];
        b[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        b[44..48].copy_from_slice(&7u32.to_le_bytes());
        b[48..52].copy_from_slice(&9u32.to_le_bytes());
        let loops = parse_loops(&b);
        assert_eq!(loops.len(), 1);
        assert_eq!((loops[0].start, loops[0].end), (7, 9));
        assert!(parse_loops(&b[..20]).is_empty());
    }
}
