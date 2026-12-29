//! Runs the real binary on files that are built in a temporary folder.
//!
//! WAV files are written with `hound`, so that the reader of this crate is tested against an
//! independent writer.

use hound::{SampleFormat, WavSpec, WavWriter};
use serde_json::Value;
use std::f64::consts::TAU;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const RATE: u32 = 48_000;

struct Folder(TempDir);

impl Folder {
    fn new() -> Folder {
        Folder(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn wav(&self, name: &str, channels: u16, samples: &[f64]) {
        self.wav_as(name, spec(channels, 16), samples);
    }

    fn wav_as(&self, name: &str, spec: WavSpec, samples: &[f64]) {
        let path = self.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut w = WavWriter::create(path, spec).unwrap();
        let scale = 2f64.powi(i32::from(spec.bits_per_sample) - 1);
        for s in samples {
            match spec.sample_format {
                SampleFormat::Float => w.write_sample(*s as f32).unwrap(),
                SampleFormat::Int => {
                    let v = (s * scale).round().clamp(-scale, scale - 1.0);
                    w.write_sample(v as i32).unwrap();
                }
            }
        }
        w.finalize().unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_sfxlint"))
            .args(args)
            .current_dir(self.path())
            .env_remove("GITHUB_WORKSPACE")
            .output()
            .unwrap()
    }

    fn check(&self, args: &[&str]) -> (i32, Value) {
        let out = self.run(&[&["check", ".", "--format", "json"], args].concat());
        let json =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out)));
        (out.status.code().unwrap(), json)
    }

    /// `rule path` of every finding.
    fn findings(&self) -> Vec<String> {
        let (_, json) = self.check(&[]);
        let findings = json["findings"].as_array().unwrap();
        findings
            .iter()
            .map(|f| format!("{} {}", str(&f["rule"]), str(&f["path"])))
            .collect()
    }

    fn info(&self, name: &str) -> Value {
        let out = self.run(&["info", name, "--format", "json"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        json[0].clone()
    }
}

fn str(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn spec(channels: u16, bits: u16) -> WavSpec {
    WavSpec {
        channels,
        sample_rate: RATE,
        bits_per_sample: bits,
        sample_format: if bits == 32 {
            SampleFormat::Float
        } else {
            SampleFormat::Int
        },
    }
}

fn sine(hz: f64, peak: f64, seconds: f64) -> Vec<f64> {
    (0..(seconds * f64::from(RATE)).round() as usize)
        .map(|i| peak * (TAU * hz * i as f64 / f64::from(RATE)).sin())
        .collect()
}

/// One second of a tone that starts and ends at zero. Nothing is wrong with it.
fn good() -> Vec<f64> {
    sine(100.0, 0.3, 1.0)
}

/// Appends a `smpl` chunk with one forward loop and corrects the RIFF size.
fn add_loop(path: &Path, start: u32, end: u32) {
    let mut bytes = fs::read(path).unwrap();
    let fields = [0, 0, 20833, 60, 0, 0, 0, 1, 0, 0, 0, start, end, 0, 0];
    bytes.extend(b"smpl");
    bytes.extend((fields.len() as u32 * 4).to_le_bytes());
    bytes.extend(fields.iter().flat_map(|f: &u32| f.to_le_bytes()));
    let size = bytes.len() as u32 - 8;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    fs::write(path, bytes).unwrap();
}

#[track_caller]
fn near(v: &Value, expected: f64, tolerance: f64) {
    let v = v.as_f64().unwrap_or_else(|| panic!("{v} is not a number"));
    assert!((v - expected).abs() <= tolerance, "{v} is not {expected}");
}

#[test]
fn a_good_file_is_clean() {
    let f = Folder::new();
    f.wav("a.wav", 1, &good());
    let out = f.run(&["check", "a.wav"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("no problems found in 1 file"));
}

#[test]
fn every_wav_encoding_gives_the_same_measurements() {
    let f = Folder::new();
    for bits in [8, 16, 24, 32] {
        let name = format!("{bits}.wav");
        f.wav_as(&name, spec(1, bits), &sine(997.0, 0.5, 1.0));
        let m = f.info(&name);
        assert_eq!(m["format"]["bit_depth"], bits);
        near(&m["sample_peak_dbfs"], -6.02, 0.05);
        near(&m["loudness"]["integrated_lufs"], -9.03, 0.1);
        assert_eq!(m["frames"], RATE);
        assert_eq!(m["memory_bytes"], RATE * 2);
    }
}

/// The fixtures are a 997 Hz sine with a peak of -12 dBFS, encoded with libsndfile.
#[test]
fn ogg_and_flac() {
    let f = Folder::new();
    f.write("tone.ogg", include_bytes!("fixtures/tone.ogg"));
    f.write("tone.flac", include_bytes!("fixtures/tone.flac"));
    let ogg = f.info("tone.ogg");
    assert_eq!(ogg["format"]["codec"], "Vorbis");
    assert_eq!(ogg["format"]["bit_depth"], Value::Null);
    assert_eq!(ogg["frames"], 22_050);
    near(&ogg["loudness"]["integrated_lufs"], -15.01, 0.1);
    let flac = f.info("tone.flac");
    assert_eq!(flac["format"]["codec"], "FLAC");
    assert_eq!(flac["format"]["bit_depth"], 16);
    assert_eq!(flac["frames"], 24_000);
    near(&flac["loudness"]["integrated_lufs"], -12.0, 0.1);
    near(&flac["true_peak_dbtp"], -12.0, 0.05);
    assert_eq!(f.findings(), ["fake-stereo tone.flac"]);
}

#[test]
fn problems_in_the_signal() {
    let f = Folder::new();
    let clipped: Vec<f64> = sine(100.0, 2.0, 1.0)
        .iter()
        .map(|s| s.clamp(-1.0, 1.0))
        .collect();
    f.wav("clipped.wav", 1, &clipped);
    let offset: Vec<f64> = good().iter().map(|s| s + 0.01).collect();
    f.wav("offset.wav", 1, &offset);
    f.wav("silent.wav", 1, &[0.0; 4800]);
    f.wav("late.wav", 1, &[vec![0.0; 9600], good()].concat());
    f.wav("long.wav", 1, &[good(), vec![0.0; 48_000]].concat());
    f.wav("cut.wav", 1, &good()[..RATE as usize - 120]);
    assert_eq!(
        f.findings(),
        [
            "all-silent silent.wav",
            "clipping clipped.wav",
            "edge-click cut.wav",
            "true-peak clipped.wav",
            "dc-offset offset.wav",
            "leading-silence late.wav",
            "trailing-silence long.wav",
        ]
    );
}

#[test]
fn format_policy() {
    let f = Folder::new();
    f.write(
        "sfxlint.toml",
        "[limits]\nsample-rates = [44100]\nbit-depths = [24]\nchannels = [1]\n",
    );
    let left = good();
    let right = sine(150.0, 0.3, 1.0);
    let both: Vec<f64> = left
        .iter()
        .zip(&right)
        .flat_map(|(l, r)| [*l, *r])
        .collect();
    f.wav("a.wav", 2, &both);
    assert_eq!(
        f.findings(),
        ["sample-rate a.wav", "bit-depth a.wav", "channels a.wav"]
    );
}

#[test]
fn stereo_that_could_be_mono() {
    let f = Folder::new();
    let same: Vec<f64> = good().iter().flat_map(|s| [*s, *s]).collect();
    let half: Vec<f64> = sine(200.0, 0.3, 1.0)
        .iter()
        .flat_map(|s| [*s, 0.0])
        .collect();
    f.wav("same.wav", 2, &same);
    f.wav("half.wav", 2, &half);
    assert_eq!(
        f.findings(),
        ["fake-stereo half.wav", "fake-stereo same.wav"]
    );
    let text = text(&f.run(&["check", "."]));
    assert!(text.contains("the right channel is silent"), "{text}");
}

#[test]
fn loop_points_from_the_file() {
    let f = Folder::new();
    // 100 Hz has 480 samples per cycle.
    for (name, end) in [
        ("fits.wav", 9599),
        ("quarter.wav", 9719),
        ("outside.wav", 99_999),
    ] {
        // Different levels, so that they are not duplicates.
        f.wav(name, 1, &sine(100.0, 0.3 + f64::from(end) / 1e6, 1.0));
        add_loop(&f.path().join(name), 4800, end);
    }
    assert_eq!(
        f.findings(),
        ["loop-points outside.wav", "loop-click quarter.wav"]
    );
}

#[test]
fn whole_file_loops_need_a_glob() {
    let f = Folder::new();
    // Starts at zero and ends at the top of the wave.
    f.wav("engine_loop.wav", 1, &sine(100.0, 0.3, 1.0 + 0.25 / 100.0));
    assert_eq!(f.findings(), ["edge-click engine_loop.wav"]);
    f.write("sfxlint.toml", "loops = [\"**/*_loop.wav\"]\n");
    assert_eq!(f.findings(), ["loop-click engine_loop.wav"]);
    // Not at zero at either end, but the ends fit together.
    let shifted: Vec<f64> = sine(100.0, 0.3, 1.1)[120..48_120].to_vec();
    f.wav("engine_loop.wav", 1, &shifted);
    assert_eq!(f.findings(), [""; 0]);
}

#[test]
fn duplicates_are_found_by_content() {
    let f = Folder::new();
    f.wav("a.wav", 1, &good());
    // Same samples, other container size.
    let rounded: Vec<f64> = good()
        .iter()
        .map(|s| (s * 32768.0).round() / 32768.0)
        .collect();
    f.wav_as("deep/b.wav", spec(1, 24), &rounded);
    f.wav("c.wav", 1, &sine(100.0, 0.31, 1.0));
    let (code, json) = f.check(&[]);
    assert_eq!(code, 1);
    assert_eq!(json["findings"].as_array().unwrap().len(), 1);
    assert_eq!(json["findings"][0]["path"], "a.wav");
    assert_eq!(json["findings"][0]["other_paths"][0], "deep/b.wav");
    // The same file given twice is not a duplicate of itself.
    let out = f.run(&["check", "a.wav", "./a.wav"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn overlapping_absolute_and_relative_paths() {
    let f = Folder::new();
    f.wav("a.wav", 1, &good());
    f.wav("b.wav", 1, &sine(200.0, 0.3, 1.0));
    let (code, json) = f.check(&[f.path().to_str().unwrap()]);
    assert_eq!(code, 0, "{json}");
    assert_eq!(json["files"].as_array().unwrap().len(), 2);
    assert_eq!(json["summary"]["memory_bytes"], RATE * 4);
    assert_eq!(json["findings"].as_array().unwrap().len(), 0);
}

#[test]
fn loudness_by_profile() {
    let f = Folder::new();
    f.wav("music/a.wav", 1, &sine(997.0, 0.5, 1.0));
    f.wav("sfx/short.wav", 1, &sine(1000.0, 0.5, 0.1));
    let config = |measure| {
        format!(
            "[[profile]]\nname = \"music\"\nfiles = [\"music/**\"]\nlimits = {{ loudness-lufs = {{ min = -23, max = -14 }} }}\n[[profile]]\nname = \"sfx\"\nfiles = [\"sfx/**\"]\nlimits = {{ loudness-lufs = {{ max = -20, measure = \"{measure}\" }} }}\n"
        )
    };
    f.write("sfxlint.toml", config("integrated"));
    let (_, json) = f.check(&[]);
    assert_eq!(json["findings"].as_array().unwrap().len(), 1);
    assert_eq!(json["findings"][0]["path"], "music/a.wav");
    assert_eq!(json["too_short_for_loudness"][0], "sfx/short.wav");
    assert_eq!(json["files"][0]["profile"], "music");
    let shown = text(&f.run(&["check", "."]));
    assert!(
        shown.contains("-9.0 LUFS integrated, allowed -23 to -14"),
        "{shown}"
    );
    assert!(shown.contains("not defined"), "{shown}");

    // -9.03 LUFS for a quarter of the window: -15.05.
    f.write("sfxlint.toml", config("momentary"));
    assert_eq!(
        f.findings(),
        ["loudness music/a.wav", "loudness sfx/short.wav"]
    );
}

#[test]
fn damaged_files_are_findings() {
    let f = Folder::new();
    f.wav("a.wav", 1, &good());
    let whole = fs::read(f.path().join("a.wav")).unwrap();
    fs::remove_file(f.path().join("a.wav")).unwrap();
    f.write("cut.wav", &whole[..20_000]);
    f.write("empty.wav", "");
    f.write("noise.wav", "this is not audio");
    f.write("header.wav", &whole[..30]);
    let mut contradiction = whole.clone();
    contradiction[32] = 7; // block size
    f.write("contradiction.wav", &contradiction);
    let mut renamed = include_bytes!("fixtures/tone.ogg").to_vec();
    f.write("renamed.wav", &renamed);
    renamed.truncate(3000);
    f.write("cut.ogg", &renamed);
    let findings = f.findings();
    let damaged: Vec<&str> = findings
        .iter()
        .filter_map(|x| x.strip_prefix("damaged-file "))
        .collect();
    assert_eq!(
        damaged,
        [
            "contradiction.wav",
            "cut.ogg",
            "cut.wav",
            "empty.wav",
            "header.wav",
            "noise.wav",
            "renamed.wav"
        ]
    );
    let out = f.run(&["info", "header.wav"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("damaged file"), "{}", text(&out));
}

#[test]
fn chunks_are_found_after_odd_sizes() {
    let f = Folder::new();
    f.wav("a.wav", 1, &good());
    let wav = fs::read(f.path().join("a.wav")).unwrap();
    // A chunk of 3 bytes between `fmt ` and `data`, with and without the padding byte.
    for (name, padding) in [("padded.wav", &b"\0"[..]), ("unpadded.wav", &b""[..])] {
        let bytes = [&wav[..36], b"note\x03\0\0\0abc", padding, &wav[36..]].concat();
        f.write(name, bytes);
        assert_eq!(f.info(name)["frames"], RATE, "{name}");
        assert_eq!(f.info(name)["defects"].as_array().unwrap().len(), 0);
    }
}

#[test]
fn what_is_not_checked_is_said() {
    let f = Folder::new();
    f.wav("a.wav", 1, &good());
    f.write("b.mp3", "ID3");
    f.write(
        "c.wav",
        "version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n",
    );
    f.write(".hidden/d.wav", "");
    f.write("readme.txt", "");
    let (code, json) = f.check(&[]);
    assert_eq!(code, 0);
    let skipped = json["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    // Nothing left to check is not a success.
    fs::remove_file(f.path().join("a.wav")).unwrap();
    let out = f.run(&["check", "."]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("found no WAV"), "{}", text(&out));
}

#[test]
fn severities_and_exit_codes() {
    let f = Folder::new();
    f.wav("late.wav", 1, &[vec![0.0; 9600], good()].concat());
    assert_eq!(f.check(&[]).0, 1);
    assert_eq!(f.check(&["--fail-on", "error"]).0, 0);
    assert_eq!(f.check(&["--rule", "leading-silence=off"]).0, 0);
    assert_eq!(f.check(&["--rule", "leading-silence=info"]).0, 0);
    f.write("sfxlint.toml", "[rules]\nleading-silense = \"off\"\n");
    let out = f.run(&["check", "."]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out).contains("unknown rule `leading-silense`"),
        "{}",
        text(&out)
    );
    assert_eq!(f.run(&["check", "nowhere"]).status.code(), Some(2));
}

#[test]
fn github_annotations_use_repository_paths() {
    let f = Folder::new();
    f.wav("game/a,b.wav", 1, &[0.0; 4800]);
    let out = Command::new(env!("CARGO_BIN_EXE_sfxlint"))
        .args(["check", ".", "--format", "github"])
        .current_dir(f.path().join("game"))
        .env("GITHUB_WORKSPACE", f.path())
        .output()
        .unwrap();
    let text = text(&out);
    assert!(
        text.starts_with("::error file=game/a%2Cb.wav,title=all-silent::"),
        "{text}"
    );
}

/// The tool promises to only read.
#[test]
fn nothing_is_written() {
    let f = Folder::new();
    f.wav("a.wav", 1, &[0.0; 4800]);
    let before = fs::read(f.path().join("a.wav")).unwrap();
    f.run(&["check", "."]);
    f.run(&["info", "a.wav"]);
    assert_eq!(fs::read(f.path().join("a.wav")).unwrap(), before);
    assert_eq!(fs::read_dir(f.path()).unwrap().count(), 1);
}
