//! Text, JSON and GitHub output.

use crate::analysis::{Measurements, Step};
use crate::checks::{
    CheckedFile, Finding, Note, Report, bytes, describe, duration, plural, timestamp,
};
use crate::config::{Rule, Severity};
use crate::source::LoopKind;
use anstyle::{AnsiColor, Style};
use serde::Serialize;
use std::io::{self, Write};

const BOLD: Style = Style::new().bold();
const DIM: Style = Style::new().dimmed();
/// Findings listed per rule, and files per list, unless `--all` is given.
const LIMIT: usize = 20;
const LIST_LIMIT: usize = 5;

fn colour(severity: Severity) -> Style {
    let c = match severity {
        Severity::Error => AnsiColor::Red,
        Severity::Warning => AnsiColor::Yellow,
        Severity::Info | Severity::Off => AnsiColor::Cyan,
    };
    c.on_default().bold()
}

pub fn check_text(
    out: &mut impl Write,
    report: &Report,
    config: Option<&str>,
    all: bool,
) -> io::Result<()> {
    for &rule in Rule::ALL {
        let group: Vec<&Finding> = report.findings.iter().filter(|f| f.rule == rule).collect();
        // Profiles can give the same rule different severities; the highest one is the title.
        let Some(severity) = group.iter().map(|f| f.severity).max() else {
            continue;
        };
        let style = colour(severity);
        writeln!(
            out,
            "{style}{}{style:#} {BOLD}{rule}{BOLD:#} ({})",
            severity.name(),
            group.len()
        )?;
        writeln!(out, "  {DIM}{}{DIM:#}", rule.explanation())?;
        let shown = if all { group.len() } else { LIMIT };
        let width = width(group.iter().take(shown).map(|f| f.path.as_str()));
        for f in group.iter().take(shown) {
            if f.other_paths.is_empty() {
                writeln!(out, "    {:width$}  {}", f.path, f.message)?;
            } else {
                writeln!(out, "    {}", f.message)?;
                for path in std::iter::once(&f.path).chain(&f.other_paths) {
                    writeln!(out, "      {path}")?;
                }
            }
        }
        more(out, group.len(), shown)?;
        writeln!(out)?;
    }

    notes(out, "not checked", &report.skipped, all)?;
    let short = report.too_short_for_loudness.len();
    if short > 0 {
        writeln!(
            out,
            "{BOLD}loudness not checked{BOLD:#} for {} under 400 ms",
            plural(short as u64, "file")
        )?;
        writeln!(
            out,
            "  {DIM}Integrated loudness is not defined for them (ITU-R BS.1770). A profile with{DIM:#}"
        )?;
        writeln!(
            out,
            "  {DIM}loudness-lufs = {{ measure = \"momentary\", ... }} can check any length.{DIM:#}"
        )?;
        writeln!(out)?;
    }

    if !report.files.is_empty() {
        memory(out, &report.files, report.memory_bytes(), all)?;
        writeln!(out)?;
    }

    let files = report.files.len() + damaged(report);
    let config = match config {
        Some(path) => format!("limits from {path}"),
        None => "built-in limits, no sfxlint.toml".to_string(),
    };
    if report.findings.is_empty() {
        writeln!(
            out,
            "no problems found in {} ({config})",
            plural(files as u64, "file")
        )
    } else {
        writeln!(
            out,
            "{BOLD}{}{BOLD:#} in {} ({config})",
            counts(report),
            plural(files as u64, "file")
        )
    }
}

/// Files that could not be decoded are not in `report.files`.
fn damaged(report: &Report) -> usize {
    report
        .findings
        .iter()
        .filter(|f| f.rule == Rule::DamagedFile && !report.files.iter().any(|x| x.path == f.path))
        .count()
}

fn counts(report: &Report) -> String {
    format!(
        "{}, {}, {} info",
        plural(report.count(Severity::Error) as u64, "error"),
        plural(report.count(Severity::Warning) as u64, "warning"),
        report.count(Severity::Info)
    )
}

/// One very long path should not push every other line to the right.
fn width<'a>(paths: impl Iterator<Item = &'a str>) -> usize {
    paths
        .map(|p| p.chars().count())
        .filter(|w| *w <= 60)
        .max()
        .unwrap_or(0)
}

fn more(out: &mut impl Write, total: usize, shown: usize) -> io::Result<()> {
    if total > shown {
        writeln!(out, "    {} more, use --all to see them", total - shown)?;
    }
    Ok(())
}

fn notes(out: &mut impl Write, title: &str, notes: &[Note], all: bool) -> io::Result<()> {
    if notes.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "{BOLD}{title}{BOLD:#} ({})",
        plural(notes.len() as u64, "file")
    )?;
    let shown = if all { notes.len() } else { LIST_LIMIT };
    let width = width(notes.iter().take(shown).map(|n| n.path.as_str()));
    for n in notes.iter().take(shown) {
        writeln!(out, "    {:width$}  {}", n.path, n.message)?;
    }
    more(out, notes.len(), shown)?;
    writeln!(out)
}

fn memory(out: &mut impl Write, files: &[CheckedFile], total: u64, all: bool) -> io::Result<()> {
    writeln!(
        out,
        "{BOLD}memory{BOLD:#} {} when everything is decoded to 16-bit PCM",
        bytes(total)
    )?;
    let mut by_size: Vec<&CheckedFile> = files.iter().collect();
    by_size.sort_by(|a, b| {
        b.measurements
            .memory_bytes
            .cmp(&a.measurements.memory_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });
    let shown = if all { files.len() } else { LIST_LIMIT };
    let width = width(by_size.iter().take(shown).map(|f| f.path.as_str()));
    for f in by_size.iter().take(shown) {
        let m = &f.measurements;
        writeln!(
            out,
            "    {:>9}  {:width$}  {}, {}",
            bytes(m.memory_bytes),
            f.path,
            duration(m.seconds),
            channels(m.format.channels)
        )?;
    }
    more(out, files.len(), shown)
}

fn channels(n: u16) -> String {
    match n {
        1 => "mono".into(),
        2 => "stereo".into(),
        n => format!("{n} channels"),
    }
}

#[derive(Serialize)]
struct CheckJson<'a> {
    schema: u32,
    summary: Summary,
    findings: &'a [Finding],
    files: &'a [CheckedFile],
    skipped: &'a [Note],
    too_short_for_loudness: &'a [String],
    problems: &'a [Note],
}

#[derive(Serialize)]
struct Summary {
    files: usize,
    memory_bytes: u64,
    errors: usize,
    warnings: usize,
    infos: usize,
}

pub fn check_json(out: &mut impl Write, report: &Report) -> io::Result<()> {
    json(
        out,
        &CheckJson {
            schema: 1,
            summary: Summary {
                files: report.files.len() + damaged(report),
                memory_bytes: report.memory_bytes(),
                errors: report.count(Severity::Error),
                warnings: report.count(Severity::Warning),
                infos: report.count(Severity::Info),
            },
            findings: &report.findings,
            files: &report.files,
            skipped: &report.skipped,
            too_short_for_loudness: &report.too_short_for_loudness,
            problems: &report.problems,
        },
    )
}

pub fn json(out: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)
}

/// Workflow commands for GitHub Actions. `relative` turns a path into one that is relative to
/// the repository.
pub fn check_github(
    out: &mut impl Write,
    report: &Report,
    relative: impl Fn(&str) -> String,
) -> io::Result<()> {
    for f in &report.findings {
        let level = match f.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info | Severity::Off => "notice",
        };
        let mut message = f.message.clone();
        if !f.other_paths.is_empty() {
            message += &format!(": {}, {}", f.path, f.other_paths.join(", "));
        }
        message += &format!("\n{}", f.rule.explanation());
        writeln!(
            out,
            "::{level} file={},title={}::{}",
            escape_property(&relative(&f.path)),
            f.rule,
            escape_data(&message)
        )?;
    }
    writeln!(out, "sfxlint: {}", counts(report))
}

fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}

pub fn info_text(out: &mut impl Write, path: &str, m: &Measurements) -> io::Result<()> {
    let f = &m.format;
    writeln!(out, "{BOLD}{path}{BOLD:#}")?;
    let mut line = |name: &str, value: String| writeln!(out, "  {name:<18}{value}");
    let bits = f
        .bit_depth
        .map(|b| format!(", {b} bits"))
        .unwrap_or_default();
    line("format", format!("{}, {}{bits}", f.container, f.codec))?;
    line(
        "layout",
        format!("{} Hz, {}", f.sample_rate, channels(f.channels)),
    )?;
    line(
        "length",
        format!("{} ({} samples)", duration(m.seconds), m.frames),
    )?;
    line("memory", format!("{} as 16-bit PCM", bytes(m.memory_bytes)))?;
    for defect in &m.defects {
        line("damaged", defect.clone())?;
    }

    let db = |v: Option<f64>, unit: &str| match v {
        Some(v) => format!("{v:.2} {unit}"),
        None => format!("-inf {unit}"),
    };
    line("sample peak", db(m.sample_peak_dbfs, "dBFS"))?;
    line("true peak", db(m.true_peak_dbtp, "dBTP"))?;
    line(
        "integrated",
        match m.loudness.integrated_lufs {
            Some(l) => format!("{l:.2} LUFS"),
            None if m.loudness.too_short_for_integrated => {
                "not defined for less than 400 ms".into()
            }
            None => "below the gate of -70 LUFS".into(),
        },
    )?;
    let padded = if m.loudness.too_short_for_integrated {
        " (filled up with silence to 400 ms)"
    } else {
        ""
    };
    line(
        "momentary maximum",
        format!("{}{padded}", db(m.loudness.momentary_max_lufs, "LUFS")),
    )?;
    line(
        "clipping",
        match m.clipping.first_at_seconds {
            None => "none".into(),
            Some(first) => format!(
                "{}, longest {} samples, first at {}",
                plural(m.clipping.runs, "peak"),
                m.clipping.longest_run,
                timestamp(first)
            ),
        },
    )?;
    let offsets: Vec<String> = m
        .dc_offset
        .iter()
        .map(|o| {
            // An average that is not an offset, see `DcOffset::constant`.
            let varies = !o.constant && o.mean.abs() >= 0.001;
            let note = if varies {
                " (average, not constant)"
            } else {
                ""
            };
            // Without this, a tiny negative average would be printed as "-0.00".
            let percent = (o.mean * 10_000.0).round() / 100.0 + 0.0;
            format!("{percent:.2} %{note}")
        })
        .collect();
    line("DC offset", offsets.join(", "))?;
    line(
        "silence",
        match (m.leading_silence_seconds, m.trailing_silence_seconds) {
            (Some(start), Some(end)) => format!(
                "{} at the start, {} at the end",
                duration(start),
                duration(end)
            ),
            _ => "everything".into(),
        },
    )?;
    if f.channels > 1 {
        line(
            "channels",
            if m.channels_identical {
                "identical".into()
            } else if m.silent_channels.is_empty() || m.is_silent() {
                "different".into()
            } else {
                let list: Vec<String> = m
                    .silent_channels
                    .iter()
                    .map(|c| (c + 1).to_string())
                    .collect();
                format!("silent: {}", list.join(", "))
            },
        )?;
    }

    let step = |s: &Step| {
        if s.jump <= 0.0 {
            "no jump".to_string()
        } else {
            describe(s)
        }
    };
    line("start", step(&m.start_step))?;
    line("end", step(&m.end_step))?;
    line("end to start", step(&m.whole_file_loop))?;
    for l in &m.loops {
        let kind = match l.points.kind {
            LoopKind::Forward => "",
            LoopKind::PingPong => " ping-pong",
            LoopKind::Backward => " backward",
            LoopKind::Other => " unknown type",
        };
        let seam = match (&l.step, l.valid) {
            (_, false) => "outside of the file".to_string(),
            (Some(s), _) => step(s),
            (None, _) => "no seam".to_string(),
        };
        line(
            "loop",
            format!("{} to {}{kind}: {seam}", l.points.start, l.points.end),
        )?;
    }
    if m.cue_points > 0 {
        line("cue points", m.cue_points.to_string())?;
    }
    Ok(())
}
