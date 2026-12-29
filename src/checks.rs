//! Turns measurements into findings.

use crate::analysis::{Measurements, Options, Step, analyse, decibels, linear};
use crate::config::{Config, Limits, Measure, Profile, Rule, Severity};
use crate::source::ReadError;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const EXTENSIONS: [&str; 5] = ["wav", "wave", "ogg", "oga", "flac"];
/// Audio formats that are not checked. They are counted, so that nobody thinks they were.
const OTHER_AUDIO: [&str; 9] = [
    "mp3", "aif", "aiff", "opus", "m4a", "aac", "wma", "caf", "xm",
];

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub rule: Rule,
    pub severity: Severity,
    pub path: String,
    pub message: String,
    /// The other files of a duplicate.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_paths: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct CheckedFile {
    pub path: String,
    pub profile: String,
    pub measurements: Measurements,
}

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub files: Vec<CheckedFile>,
    pub findings: Vec<Finding>,
    /// Valid files that this tool cannot decode.
    pub skipped: Vec<Note>,
    /// Files with a loudness range, but shorter than 400 ms.
    pub too_short_for_loudness: Vec<String>,
    /// Files that could not be read at all.
    pub problems: Vec<Note>,
}

impl Report {
    pub fn count(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == severity)
            .count()
    }

    pub fn memory_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.measurements.memory_bytes).sum()
    }

    /// Whether something at or above `threshold` was found.
    pub fn reaches(&self, threshold: Severity) -> bool {
        threshold != Severity::Off && self.findings.iter().any(|f| f.severity >= threshold)
    }
}

/// A file to check: where it is, how it is shown, and how globs see it.
#[derive(Debug, Clone)]
struct Input {
    path: PathBuf,
    shown: String,
    matched: String,
}

/// Checks all audio files in `paths`. Globs in the config are relative to `base`.
pub fn run(paths: &[PathBuf], config: &Config, base: &Path) -> Report {
    let mut report = Report::default();
    let inputs = collect(paths, config, base, &mut report);

    let results: Vec<(&Input, Result<Measurements, ReadError>)> = inputs
        .par_iter()
        .map(|input| {
            let limits = &config.profile(&input.matched).limits;
            (input, analyse(&input.path, &options(limits)))
        })
        .collect();

    // Files by content, as indexes into `report.files`, with the severity that their profile has
    // for duplicates.
    let mut same: HashMap<(u64, u64), Vec<(usize, Severity)>> = HashMap::new();
    for (input, result) in results {
        let profile = config.profile(&input.matched);
        let mut add = |rule: Rule, message: String| {
            let severity = profile.severity(rule);
            if severity != Severity::Off {
                report.findings.push(Finding {
                    rule,
                    severity,
                    path: input.shown.clone(),
                    message,
                    other_paths: Vec::new(),
                });
            }
        };
        let skipped = |message: String| Note {
            path: input.shown.clone(),
            message,
        };
        match result {
            Ok(m) => {
                let too_short = check(&m, profile, config.is_loop(&input.matched), &mut add);
                if too_short && profile.severity(Rule::LoudnessRange) != Severity::Off {
                    report.too_short_for_loudness.push(input.shown.clone());
                }
                if !m.is_silent() {
                    same.entry((m.fingerprint, m.frames))
                        .or_default()
                        .push((report.files.len(), profile.severity(Rule::Duplicate)));
                }
                report.files.push(CheckedFile {
                    path: input.shown.clone(),
                    profile: profile.name.clone(),
                    measurements: m,
                });
            }
            Err(ReadError::Damaged(what)) => add(Rule::DamagedFile, what),
            Err(ReadError::Unsupported(what)) => {
                report
                    .skipped
                    .push(skipped(format!("{what} is not supported")));
            }
            Err(ReadError::LfsPointer) => {
                report
                    .skipped
                    .push(skipped("Git LFS pointer, run `git lfs pull`".into()));
            }
            Err(ReadError::Io(e)) => report.problems.push(skipped(e.to_string())),
        }
    }

    for mut group in same.into_values() {
        group.retain(|(_, severity)| *severity != Severity::Off);
        group.sort_unstable();
        let Some(severity) = group.iter().map(|(_, s)| *s).max() else {
            continue;
        };
        if group.len() < 2 {
            continue;
        }
        let paths: Vec<String> = group
            .iter()
            .map(|&(i, _)| report.files[i].path.clone())
            .collect();
        let wasted = report.files[group[0].0].measurements.memory_bytes * (group.len() as u64 - 1);
        report.findings.push(Finding {
            rule: Rule::Duplicate,
            severity,
            path: paths[0].clone(),
            message: format!(
                "{} files with the same audio, {} too much when all are loaded",
                paths.len(),
                bytes(wasted)
            ),
            other_paths: paths[1..].to_vec(),
        });
    }

    report.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    report
        .findings
        .sort_by(|a, b| (a.rule, &a.path).cmp(&(b.rule, &b.path)));
    report
}

pub fn options(limits: &Limits) -> Options {
    Options {
        silence: linear(limits.silence_threshold_db) as f32,
        clip_run: limits.clipping_min_run,
    }
}

fn collect(paths: &[PathBuf], config: &Config, base: &Path, report: &mut Report) -> Vec<Input> {
    let base = std::path::absolute(base).unwrap_or_else(|_| base.to_path_buf());
    let mut inputs = Vec::new();
    for root in paths {
        let named_directly = root.is_file();
        let walk = WalkDir::new(root)
            .follow_links(true)
            .sort_by_file_name()
            .into_iter()
            // `.git` and the like. The folder that was asked for may have any name.
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'));
        for entry in walk {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    let path = e.path().unwrap_or(root).to_path_buf();
                    let message = if e.loop_ancestor().is_some() {
                        "link to a folder that contains it, not followed".to_string()
                    } else {
                        e.io_error()
                            .map_or_else(|| e.to_string(), io::Error::to_string)
                    };
                    report.problems.push(Note {
                        path: shown(&path),
                        message,
                    });
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let absolute = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
            let matched = shown(absolute.strip_prefix(&base).unwrap_or(&absolute));
            if config.ignores(&matched) {
                continue;
            }
            if named_directly || EXTENSIONS.contains(&ext.as_str()) {
                inputs.push(Input {
                    shown: shown(&path),
                    path,
                    matched,
                });
            } else if OTHER_AUDIO.contains(&ext.as_str()) {
                report.skipped.push(Note {
                    path: shown(&path),
                    message: format!(".{ext} is not supported"),
                });
            }
        }
    }
    // `sfxlint check a a/b.wav` names a file twice.
    inputs.sort_by(|a, b| a.shown.cmp(&b.shown));
    let mut seen = HashSet::new();
    inputs.retain(|input| seen.insert(input.matched.clone()));
    inputs
}

fn shown(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    s.strip_prefix("./").unwrap_or(&s).to_string()
}

/// Reports what is wrong with one file. Returns true if its loudness should have been checked
/// and could not.
fn check(
    m: &Measurements,
    profile: &Profile,
    whole_file_is_loop: bool,
    add: &mut impl FnMut(Rule, String),
) -> bool {
    let limits = &profile.limits;
    let f = &m.format;

    for defect in &m.defects {
        add(Rule::DamagedFile, defect.clone());
    }
    if m.non_finite_samples > 0 {
        add(
            Rule::DamagedFile,
            format!("{} samples are NaN or infinite", m.non_finite_samples),
        );
    }
    if !limits.sample_rates.contains(&f.sample_rate) {
        add(
            Rule::SampleRate,
            format!(
                "{} Hz, allowed: {}",
                f.sample_rate,
                list(&limits.sample_rates)
            ),
        );
    }
    if let Some(bits) = f.bit_depth
        && !limits.bit_depths.contains(&bits)
    {
        add(
            Rule::BitDepth,
            format!(
                "{bits} bits{}, allowed: {}",
                if f.codec == "PCM float" {
                    " (float)"
                } else {
                    ""
                },
                list(&limits.bit_depths)
            ),
        );
    }
    if !limits.channels.contains(&f.channels) {
        add(
            Rule::Channels,
            format!(
                "{}, allowed: {}",
                plural(f.channels.into(), "channel"),
                list(&limits.channels)
            ),
        );
    }

    if m.is_silent() {
        let message = match (m.frames, m.sample_peak_dbfs) {
            (0, _) => "no audio at all, only a header".to_string(),
            (_, None) => format!("{} of digital silence", duration(m.seconds)),
            (_, Some(peak)) => format!(
                "{} that never get louder than {peak:.1} dBFS (threshold {} dBFS)",
                duration(m.seconds),
                limits.silence_threshold_db
            ),
        };
        add(Rule::AllSilent, message);
        // Everything else would only repeat this.
        return false;
    }

    let c = &m.clipping;
    if c.runs > 0 {
        add(
            Rule::Clipping,
            format!(
                "{}, longest {} samples, first at {}",
                plural(c.runs, "clipped peak"),
                c.longest_run,
                timestamp(c.first_at_seconds.unwrap_or(0.0))
            ),
        );
    }
    if let Some(peak) = m.true_peak_dbtp
        && peak > limits.true_peak_max_dbtp
    {
        add(
            Rule::TruePeak,
            format!("{peak:+.2} dBTP, limit {:+.2}", limits.true_peak_max_dbtp),
        );
    }
    let too_short = loudness(m, limits, add);

    let offset = m
        .dc_offset
        .iter()
        .filter(|o| o.constant)
        .map(|o| o.mean)
        .max_by(|a, b| a.abs().total_cmp(&b.abs()))
        .unwrap_or(0.0)
        * 100.0;
    if offset.abs() > limits.dc_offset_max_percent {
        add(
            Rule::DcOffset,
            format!(
                "{offset:+.1} % of full scale, limit {} %",
                limits.dc_offset_max_percent
            ),
        );
    }

    let leading = m.leading_silence_seconds.unwrap_or(0.0);
    if leading * 1000.0 > limits.leading_silence_max_ms {
        add(
            Rule::LeadingSilence,
            format!(
                "{} before the sound starts, limit {}",
                duration(leading),
                duration(limits.leading_silence_max_ms / 1000.0)
            ),
        );
    }
    let trailing = m.trailing_silence_seconds.unwrap_or(0.0);
    if trailing * 1000.0 > limits.trailing_silence_max_ms {
        let share = trailing / m.seconds.max(f64::MIN_POSITIVE);
        add(
            Rule::TrailingSilence,
            format!(
                "{} after the sound ends, limit {}, {} of memory",
                duration(trailing),
                duration(limits.trailing_silence_max_ms / 1000.0),
                bytes((m.memory_bytes as f64 * share) as u64)
            ),
        );
    }

    clicks(m, limits, whole_file_is_loop, add);

    if m.channels_identical {
        add(
            Rule::FakeStereo,
            format!(
                "all {} channels are identical, mono saves {}",
                f.channels,
                bytes(m.memory_bytes - m.memory_bytes / u64::from(f.channels))
            ),
        );
    } else if f.channels == 2 && m.silent_channels.len() == 1 {
        let side = if m.silent_channels[0] == 0 {
            "left"
        } else {
            "right"
        };
        add(
            Rule::FakeStereo,
            format!(
                "the {side} channel is silent, mono saves {}",
                bytes(m.memory_bytes / 2)
            ),
        );
    }
    too_short
}

fn loudness(m: &Measurements, limits: &Limits, add: &mut impl FnMut(Rule, String)) -> bool {
    let Some(range) = limits.loudness_lufs else {
        return false;
    };
    let (value, unit) = match range.measure {
        Measure::Integrated if m.loudness.too_short_for_integrated => return true,
        Measure::Integrated => (m.loudness.integrated_lufs, "LUFS integrated"),
        Measure::Momentary => (m.loudness.momentary_max_lufs, "LUFS momentary maximum"),
    };
    let allowed = match (range.min, range.max) {
        (Some(min), Some(max)) => format!("allowed {min} to {max}"),
        (Some(min), None) => format!("at least {min}"),
        (None, Some(max)) => format!("at most {max}"),
        (None, None) => return false,
    };
    match value {
        Some(v) => {
            if range.min.is_some_and(|min| v < min) || range.max.is_some_and(|max| v > max) {
                add(Rule::LoudnessRange, format!("{v:.1} {unit}, {allowed}"));
            }
        }
        // Below the absolute gate, so the standard gives no number.
        None if range.min.is_some() => add(
            Rule::LoudnessRange,
            format!("too quiet to measure (below -70 LUFS), {allowed}"),
        ),
        None => {}
    }
    false
}

fn clicks(
    m: &Measurements,
    limits: &Limits,
    whole_file_is_loop: bool,
    add: &mut impl FnMut(Rule, String),
) {
    let min_jump = linear(limits.click_min_jump_db) as f32;
    let ratio = limits.click_ratio as f32;
    let is_click = |s: &Step| s.is_click(min_jump, ratio);

    for l in &m.loops {
        let (start, end) = (l.points.start, l.points.end);
        if !l.valid {
            add(
                Rule::LoopPoints,
                format!(
                    "loop from sample {start} to {end}, the file has {} samples",
                    m.frames
                ),
            );
        } else if let Some(step) = l.step.filter(is_click) {
            add(
                Rule::LoopClick,
                format!("loop from sample {start} to {end}: {}", describe(&step)),
            );
        }
    }
    if m.loops.is_empty() && whole_file_is_loop {
        if is_click(&m.whole_file_loop) {
            add(
                Rule::LoopClick,
                format!("whole file as a loop: {}", describe(&m.whole_file_loop)),
            );
        }
        // Start and end of a loop are not heard as edges.
        return;
    }
    if is_click(&m.start_step) {
        add(
            Rule::EdgeClick,
            format!("start: {}", describe(&m.start_step)),
        );
    }
    // With loop points, playback normally never gets to the end of the file.
    if m.loops.is_empty() && is_click(&m.end_step) {
        add(Rule::EdgeClick, format!("end: {}", describe(&m.end_step)));
    }
}

/// Size of a jump, and how it compares with what the signal does around it.
pub fn describe(step: &Step) -> String {
    let jump = decibels(f64::from(step.jump)).unwrap_or(f64::NEG_INFINITY);
    if step.movement <= 0.0 {
        return format!("jump of {jump:.1} dBFS in a flat signal");
    }
    let times = step.jump / step.movement;
    if times <= 1.0 {
        format!("jump of {jump:.1} dBFS, not more than the signal moves anyway")
    } else if times < 10.0 {
        format!("jump of {jump:.1} dBFS, {times:.1} times the movement around it")
    } else {
        format!("jump of {jump:.1} dBFS, {times:.0} times the movement around it")
    }
}

fn list<T: ToString>(values: &[T]) -> String {
    let all: Vec<String> = values.iter().map(T::to_string).collect();
    all.join(", ")
}

pub fn plural(n: u64, singular: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {singular}s")
    }
}

/// `350 ms`, `12.50 s` or `3:05 min`.
pub fn duration(seconds: f64) -> String {
    if seconds < 0.9995 {
        format!("{:.0} ms", seconds * 1000.0)
    } else if seconds < 60.0 {
        format!("{seconds:.2} s")
    } else {
        let whole = seconds.round() as u64;
        format!("{}:{:02} min", whole / 60, whole % 60)
    }
}

/// A position in a file, as audio editors show it.
pub fn timestamp(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round() as u64;
    format!("{}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units() {
        assert_eq!(duration(0.35), "350 ms");
        assert_eq!(duration(0.9996), "1.00 s");
        assert_eq!(duration(12.5), "12.50 s");
        assert_eq!(duration(185.0), "3:05 min");
        assert_eq!(timestamp(61.0345), "1:01.035");
        assert_eq!(bytes(96_000), "93.8 KiB");
        assert_eq!(bytes(1024 * 1024 - 1), "1.0 MiB");
    }
}
