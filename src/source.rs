//! Opens an audio file and delivers its samples in blocks, whatever the container is.

use crate::wav::Wav;
use serde::Serialize;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    /// The file is broken. That is a finding.
    Damaged(String),
    /// A valid file that this tool cannot decode. That is not the file's fault.
    Unsupported(String),
    /// Git LFS left a pointer file, the audio is not on this machine.
    LfsPointer,
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        ReadError::Io(e)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Format {
    pub container: &'static str,
    pub codec: &'static str,
    pub sample_rate: u32,
    pub channels: u16,
    /// `None` for lossy codecs, which have no bit depth.
    pub bit_depth: Option<u16>,
}

impl Format {
    /// Refuses values that only a damaged header has, so that nothing later has to worry about
    /// a rate of 0 Hz or 4 GHz.
    pub fn new(
        container: &'static str,
        codec: &'static str,
        sample_rate: u32,
        channels: u16,
        bit_depth: Option<u16>,
    ) -> Result<Format, ReadError> {
        if !(1_000..=768_000).contains(&sample_rate) {
            return Err(ReadError::Damaged(format!(
                "a sample rate of {sample_rate} Hz"
            )));
        }
        if !(1..=64).contains(&channels) {
            return Err(ReadError::Damaged(format!("{channels} channels")));
        }
        Ok(Format {
            container,
            codec,
            sample_rate,
            channels,
            bit_depth,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoopKind {
    Forward,
    PingPong,
    Backward,
    Other,
}

/// A loop from a `smpl` chunk, in frames. The frame at `end` is played, too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LoopPoint {
    pub kind: LoopKind,
    pub start: u64,
    pub end: u64,
}

pub trait Source {
    fn format(&self) -> &Format;
    fn loops(&self) -> &[LoopPoint] {
        &[]
    }
    fn cue_points(&self) -> usize {
        0
    }
    /// Things that are wrong with the file although it can be decoded. Complete only after the
    /// last block.
    fn take_defects(&mut self) -> Vec<String>;
    /// Replaces `out` with the next interleaved samples. Returns false at the end.
    fn next_block(&mut self, out: &mut Vec<f32>) -> Result<bool, ReadError>;
}

/// Looks at the content, not at the file name, to choose the decoder.
pub fn open(path: &Path) -> Result<Box<dyn Source>, ReadError> {
    let mut head = Vec::new();
    File::open(path)?.take(64).read_to_end(&mut head)?;
    if head.is_empty() {
        return Err(ReadError::Damaged("the file is empty".into()));
    }
    if head.starts_with(b"version https://git-lfs.github.com/spec/") {
        return Err(ReadError::LfsPointer);
    }
    let mut source: Box<dyn Source> = match &head {
        h if h.starts_with(b"RIFF") || h.starts_with(b"RIFX") => Box::new(Wav::open(path)?),
        h if h.starts_with(b"RF64") || h.starts_with(b"BW64") => Box::new(Wav::open(path)?),
        h if h.starts_with(b"OggS") => Box::new(Compressed::open(path, "Ogg", "ogg")?),
        h if h.starts_with(b"fLaC") => Box::new(Compressed::open(path, "FLAC", "flac")?),
        h if h.starts_with(b"ID3") || h.starts_with(&[0xFF, 0xFB]) => {
            return Err(ReadError::Unsupported("MP3".into()));
        }
        h if h.starts_with(b"FORM") => return Err(ReadError::Unsupported("AIFF".into())),
        _ => {
            return Err(ReadError::Damaged(
                "the content is not WAV, Ogg or FLAC".into(),
            ));
        }
    };
    let mismatch = name_mismatch(path, source.format().container);
    if let Some(defect) = mismatch {
        source = Box::new(WithDefect {
            inner: source,
            defect: Some(defect),
        });
    }
    Ok(source)
}

fn name_mismatch(path: &Path, container: &str) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let expected = match ext.as_str() {
        "wav" | "wave" => "WAV",
        "ogg" | "oga" => "Ogg",
        "flac" => "FLAC",
        _ => return None,
    };
    (expected != container)
        .then(|| format!("the name ends in .{ext}, but the content is {container}"))
}

struct WithDefect {
    inner: Box<dyn Source>,
    defect: Option<String>,
}

impl Source for WithDefect {
    fn format(&self) -> &Format {
        self.inner.format()
    }
    fn loops(&self) -> &[LoopPoint] {
        self.inner.loops()
    }
    fn cue_points(&self) -> usize {
        self.inner.cue_points()
    }
    fn take_defects(&mut self) -> Vec<String> {
        let mut all = self.inner.take_defects();
        all.extend(self.defect.take());
        all
    }
    fn next_block(&mut self, out: &mut Vec<f32>) -> Result<bool, ReadError> {
        self.inner.next_block(out)
    }
}

/// FLAC and Ogg Vorbis through symphonia.
struct Compressed {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    format: Format,
    bad_packets: usize,
    /// Frames according to the header, and frames decoded.
    expected: Option<u64>,
    frames: u64,
    defects: Vec<String>,
}

impl Compressed {
    fn open(path: &Path, container: &'static str, extension: &str) -> Result<Self, ReadError> {
        let stream = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
        let mut hint = Hint::new();
        hint.with_extension(extension);
        let reader = symphonia::default::get_probe()
            .probe(
                &hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(from_symphonia)?;
        let Some(track) = reader.default_track(TrackType::Audio) else {
            return Err(ReadError::Unsupported(format!(
                "{container} without a FLAC or Vorbis stream (Opus, for example)"
            )));
        };
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| ReadError::Damaged("no codec parameters".into()))?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(from_symphonia)?;
        let lossy = container == "Ogg" && params.bits_per_sample.is_none();
        let format = Format::new(
            container,
            if lossy { "Vorbis" } else { "FLAC" },
            params.sample_rate.unwrap_or(0),
            params
                .channels
                .as_ref()
                .and_then(|c| u16::try_from(c.count()).ok())
                .unwrap_or(0),
            params.bits_per_sample.and_then(|b| u16::try_from(b).ok()),
        )?;
        Ok(Compressed {
            track: track.id,
            expected: track.num_frames,
            decoder,
            format,
            bad_packets: 0,
            frames: 0,
            defects: Vec::new(),
            reader,
        })
    }

    fn finish(&mut self) {
        if self.bad_packets > 0 {
            self.defects
                .push(format!("{} blocks could not be decoded", self.bad_packets));
        }
        if let Some(expected) = self.expected
            && expected > self.frames
        {
            self.defects.push(format!(
                "cut off: the header announces {expected} samples per channel, {} could be decoded",
                self.frames
            ));
        }
        self.bad_packets = 0;
        self.expected = None;
    }
}

impl Source for Compressed {
    fn format(&self) -> &Format {
        &self.format
    }

    fn take_defects(&mut self) -> Vec<String> {
        std::mem::take(&mut self.defects)
    }

    fn next_block(&mut self, out: &mut Vec<f32>) -> Result<bool, ReadError> {
        out.clear();
        loop {
            let packet = match self.reader.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                // The end of a cut-off file. `finish` reports it.
                Err(SymphoniaError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    break;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.defects.push(
                        "contains several streams one after the other, only the first was checked"
                            .into(),
                    );
                    self.expected = None;
                    break;
                }
                Err(SymphoniaError::IoError(e)) => return Err(ReadError::Io(e)),
                Err(e) => {
                    self.defects.push(e.to_string());
                    break;
                }
            };
            if packet.track_id != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(block) => {
                    if block.frames() == 0 {
                        continue;
                    }
                    if block.spec().channels().count() != usize::from(self.format.channels) {
                        self.defects
                            .push("the number of channels changes inside the file".into());
                        break;
                    }
                    self.frames += block.frames() as u64;
                    block.copy_to_vec_interleaved(out);
                    return Ok(true);
                }
                Err(SymphoniaError::DecodeError(_) | SymphoniaError::IoError(_)) => {
                    self.bad_packets += 1;
                }
                Err(e) => {
                    self.defects.push(e.to_string());
                    break;
                }
            }
        }
        self.finish();
        Ok(false)
    }
}

fn from_symphonia(e: SymphoniaError) -> ReadError {
    match e {
        SymphoniaError::IoError(e) if e.kind() != io::ErrorKind::UnexpectedEof => ReadError::Io(e),
        SymphoniaError::Unsupported(what) => ReadError::Unsupported(what.to_string()),
        other => ReadError::Damaged(other.to_string()),
    }
}
