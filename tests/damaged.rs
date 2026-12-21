//! Feeds damaged files to the decoders. The result does not matter, only that there is one:
//! no panic, no endless loop, no huge allocation.

use sfxlint::analysis::{Options, analyse};
use std::fs;
use std::io::Cursor;

const OPTIONS: Options = Options {
    silence: 0.001,
    clip_run: 4,
};

fn xorshift(state: &mut u32) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state as usize
}

fn torture(name: &str, original: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, original).unwrap();
    assert!(analyse(&path, &OPTIONS).is_ok(), "the original is fine");

    let mut state = 0x9E37_79B9;
    let mut decoded = 0;
    for round in 0..400 {
        let mut bytes = original.to_vec();
        match round % 4 {
            // Cut off somewhere.
            0 => bytes.truncate(xorshift(&mut state) % bytes.len()),
            // A few wrong bytes in the header.
            1 => {
                for _ in 0..3 {
                    let at = xorshift(&mut state) % bytes.len().min(200);
                    bytes[at] = xorshift(&mut state) as u8;
                }
            }
            // Wrong bytes anywhere.
            2 => {
                for _ in 0..8 {
                    let at = xorshift(&mut state) % bytes.len();
                    bytes[at] = xorshift(&mut state) as u8;
                }
            }
            // A length field with an extreme value.
            _ => {
                let at = xorshift(&mut state) % (bytes.len().min(200) - 4);
                bytes[at..at + 4].fill(if round % 8 == 3 { 0xFF } else { 0 });
            }
        }
        fs::write(&path, &bytes).unwrap();
        if let Ok(m) = analyse(&path, &OPTIONS) {
            decoded += 1;
            assert!(m.frames < 10_000_000, "round {round}: {} frames", m.frames);
        }
    }
    assert!(decoded > 0, "some damage is survivable");
}

#[test]
fn damaged_wav() {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut file = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut file, spec).unwrap();
    for i in 0..4000 {
        writer.write_sample(i * 1000).unwrap();
    }
    writer.finalize().unwrap();
    torture("a.wav", &file.into_inner());
}

#[test]
fn damaged_ogg() {
    torture("a.ogg", include_bytes!("fixtures/tone.ogg"));
}

#[test]
fn damaged_flac() {
    torture("a.flac", include_bytes!("fixtures/tone.flac"));
}
