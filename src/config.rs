//! `sfxlint.toml`: rules, limits and profiles.

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Off,
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Off => "off",
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

impl FromStr for Severity {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s {
            "off" => Severity::Off,
            "info" => Severity::Info,
            "warning" => Severity::Warning,
            "error" => Severity::Error,
            _ => {
                return Err(format!(
                    "unknown severity `{s}` (use error, warning, info or off)"
                ));
            }
        })
    }
}

macro_rules! rules {
    ($($variant:ident $id:literal $severity:ident $text:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Rule { $($variant),* }

        impl Rule {
            /// In the order of the report.
            pub const ALL: &[Rule] = &[$(Rule::$variant),*];

            pub fn id(self) -> &'static str {
                match self { $(Rule::$variant => $id),* }
            }

            pub fn default_severity(self) -> Severity {
                match self { $(Rule::$variant => Severity::$severity),* }
            }

            /// Why it matters. Shown once above the findings.
            pub fn explanation(self) -> &'static str {
                match self { $(Rule::$variant => $text),* }
            }
        }
    };
}

rules! {
    DamagedFile "damaged-file" Error
        "The file cannot be decoded, or not completely. Engines differ in what they do then.",
    AllSilent "all-silent" Error
        "There is nothing to hear in the file.",
    Clipping "clipping" Error
        "Several samples in a row at full scale: the top of the wave is cut off, which distorts.",
    LoopPoints "loop-points" Error
        "The loop in the smpl chunk is not inside the file.",
    LoopClick "loop-click" Error
        "The end of the loop does not fit its start. The jump is heard as a click on every repeat.",
    EdgeClick "edge-click" Warning
        "The sound starts or ends away from zero, which clicks. A fade of a few milliseconds fixes it.",
    TruePeak "true-peak" Warning
        "The wave between the samples goes above the limit. It can clip in the converter or after lossy compression.",
    LoudnessRange "loudness" Warning
        "Louder or quieter than the range in the config.",
    DcOffset "dc-offset" Warning
        "The whole wave is shifted away from zero. That costs headroom and clicks at start and stop.",
    LeadingSilence "leading-silence" Warning
        "The sound comes later than the event that plays it.",
    TrailingSilence "trailing-silence" Warning
        "Silence at the end takes memory and keeps a voice busy.",
    SampleRate "sample-rate" Warning
        "Not one of the allowed sample rates.",
    BitDepth "bit-depth" Warning
        "Not one of the allowed bit depths.",
    Channels "channels" Warning
        "Not one of the allowed channel counts.",
    FakeStereo "fake-stereo" Warning
        "A mono file sounds the same and needs half the memory.",
    Duplicate "duplicate" Warning
        "The same audio under several names is loaded several times.",
}

impl FromStr for Rule {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Rule::ALL
            .iter()
            .copied()
            .find(|r| r.id() == s)
            .ok_or_else(|| {
                let all: Vec<_> = Rule::ALL.iter().map(|r| r.id()).collect();
                format!("unknown rule `{s}` (rules: {})", all.join(", "))
            })
    }
}

impl Serialize for Rule {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    /// Over the whole file, gated. Not defined below 400 ms.
    #[default]
    Integrated,
    /// The loudest 400 ms. Works for files of any length.
    Momentary,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoudnessLimit {
    pub min: Option<f64>,
    pub max: Option<f64>,
    #[serde(default)]
    pub measure: Measure,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub silence_threshold_db: f64,
    pub leading_silence_max_ms: f64,
    pub trailing_silence_max_ms: f64,
    pub true_peak_max_dbtp: f64,
    /// There is no range that suits every game, so there is no default.
    pub loudness_lufs: Option<LoudnessLimit>,
    pub dc_offset_max_percent: f64,
    pub clipping_min_run: u32,
    pub click_min_jump_db: f64,
    pub click_ratio: f64,
    pub sample_rates: Vec<u32>,
    pub bit_depths: Vec<u16>,
    pub channels: Vec<u16>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            silence_threshold_db: -60.0,
            leading_silence_max_ms: 50.0,
            trailing_silence_max_ms: 500.0,
            true_peak_max_dbtp: 0.0,
            loudness_lufs: None,
            dc_offset_max_percent: 0.5,
            clipping_min_run: 4,
            click_min_jump_db: -34.0,
            click_ratio: 2.0,
            sample_rates: vec![44_100, 48_000],
            bit_depths: vec![16, 24],
            channels: vec![1, 2],
        }
    }
}

/// The limits that one section of the file sets.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct LimitsSection {
    silence_threshold_db: Option<f64>,
    leading_silence_max_ms: Option<f64>,
    trailing_silence_max_ms: Option<f64>,
    true_peak_max_dbtp: Option<f64>,
    loudness_lufs: Option<LoudnessLimit>,
    dc_offset_max_percent: Option<f64>,
    clipping_min_run: Option<u32>,
    click_min_jump_db: Option<f64>,
    click_ratio: Option<f64>,
    sample_rates: Option<Vec<u32>>,
    bit_depths: Option<Vec<u16>>,
    channels: Option<Vec<u16>>,
}

impl LimitsSection {
    fn over(self, base: &Limits) -> Result<Limits, String> {
        let b = base.clone();
        let limits = Limits {
            silence_threshold_db: self.silence_threshold_db.unwrap_or(b.silence_threshold_db),
            leading_silence_max_ms: self
                .leading_silence_max_ms
                .unwrap_or(b.leading_silence_max_ms),
            trailing_silence_max_ms: self
                .trailing_silence_max_ms
                .unwrap_or(b.trailing_silence_max_ms),
            true_peak_max_dbtp: self.true_peak_max_dbtp.unwrap_or(b.true_peak_max_dbtp),
            loudness_lufs: self.loudness_lufs.or(b.loudness_lufs),
            dc_offset_max_percent: self
                .dc_offset_max_percent
                .unwrap_or(b.dc_offset_max_percent),
            clipping_min_run: self.clipping_min_run.unwrap_or(b.clipping_min_run),
            click_min_jump_db: self.click_min_jump_db.unwrap_or(b.click_min_jump_db),
            click_ratio: self.click_ratio.unwrap_or(b.click_ratio),
            sample_rates: self.sample_rates.unwrap_or(b.sample_rates),
            bit_depths: self.bit_depths.unwrap_or(b.bit_depths),
            channels: self.channels.unwrap_or(b.channels),
        };
        // Values that would make a rule silently useless, mostly from a forgotten minus sign.
        if limits.silence_threshold_db >= 0.0 {
            return Err("silence-threshold-db must be below 0".into());
        }
        if limits.click_min_jump_db >= 0.0 {
            return Err("click-min-jump-db must be below 0".into());
        }
        if limits.clipping_min_run == 0 {
            return Err("clipping-min-run must be at least 1".into());
        }
        if let Some(l) = limits.loudness_lufs {
            match (l.min, l.max) {
                (None, None) => return Err("loudness-lufs needs min, max or both".into()),
                (Some(min), Some(max)) if min > max => {
                    return Err(format!("loudness-lufs: min {min} is above max {max}"));
                }
                (min, max) if min.into_iter().chain(max).any(|v| v > 0.0) => {
                    return Err("loudness-lufs: values above 0 LUFS are not plausible".into());
                }
                _ => {}
            }
        }
        Ok(limits)
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    ignore: Vec<String>,
    #[serde(default)]
    loops: Vec<String>,
    #[serde(default)]
    rules: BTreeMap<String, String>,
    #[serde(default)]
    limits: LimitsSection,
    #[serde(default)]
    profile: Vec<ProfileSection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileSection {
    name: String,
    files: Vec<String>,
    #[serde(default)]
    rules: BTreeMap<String, String>,
    #[serde(default)]
    limits: LimitsSection,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub name: String,
    files: GlobSet,
    pub limits: Limits,
    severities: BTreeMap<Rule, Severity>,
}

impl Profile {
    fn default_profile() -> Profile {
        Profile {
            name: "default".into(),
            files: GlobSet::empty(),
            limits: Limits::default(),
            severities: BTreeMap::new(),
        }
    }

    pub fn severity(&self, rule: Rule) -> Severity {
        self.severities
            .get(&rule)
            .copied()
            .unwrap_or(rule.default_severity())
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    ignore: GlobSet,
    loops: GlobSet,
    base: Profile,
    profiles: Vec<Profile>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            ignore: GlobSet::empty(),
            loops: GlobSet::empty(),
            base: Profile::default_profile(),
            profiles: Vec::new(),
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
        let base = Profile {
            limits: file.limits.over(&Limits::default())?,
            severities: severities(&file.rules)?,
            ..Profile::default_profile()
        };
        let mut profiles = Vec::new();
        for section in file.profile {
            let in_profile = |e: String| format!("profile `{}`: {e}", section.name);
            if section.files.is_empty() {
                return Err(in_profile("files is empty, so it matches nothing".into()));
            }
            let mut merged = base.severities.clone();
            merged.extend(severities(&section.rules).map_err(in_profile)?);
            profiles.push(Profile {
                files: globs(&section.files).map_err(in_profile)?,
                limits: section.limits.over(&base.limits).map_err(in_profile)?,
                severities: merged,
                name: section.name,
            });
        }
        Ok(Config {
            ignore: globs(&file.ignore)?,
            loops: globs(&file.loops)?,
            base,
            profiles,
        })
    }

    /// Overrides a rule everywhere, for the command line.
    pub fn set(&mut self, rule: Rule, severity: Severity) {
        for profile in self.profiles.iter_mut().chain([&mut self.base]) {
            profile.severities.insert(rule, severity);
        }
    }

    pub fn ignores(&self, path: &str) -> bool {
        self.ignore.is_match(path)
    }

    pub fn is_loop(&self, path: &str) -> bool {
        self.loops.is_match(path)
    }

    /// The first profile that matches, or the settings outside of the profiles.
    pub fn profile(&self, path: &str) -> &Profile {
        self.profiles
            .iter()
            .find(|p| p.files.is_match(path))
            .unwrap_or(&self.base)
    }
}

fn severities(rules: &BTreeMap<String, String>) -> Result<BTreeMap<Rule, Severity>, String> {
    rules
        .iter()
        .map(|(rule, severity)| Ok((rule.parse()?, severity.parse()?)))
        .collect()
}

fn globs(patterns: &[String]) -> Result<GlobSet, String> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern)
            // `*` stays inside one folder, `**` crosses folders, as in .gitignore.
            .literal_separator(true)
            .build()
            .map_err(|e| e.to_string())?;
        set.add(glob);
    }
    set.build().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
loops = ["**/*_loop.wav"]

[rules]
fake-stereo = "error"

[limits]
true-peak-max-dbtp = -1.0

[[profile]]
name = "music"
files = ["Music/**"]
limits = { loudness-lufs = { min = -18, max = -14 }, bit-depths = [24] }
rules = { edge-click = "off" }

[[profile]]
name = "everything"
files = ["**"]
"#;

    #[test]
    fn profiles_build_on_the_general_settings() {
        let c = Config::parse(EXAMPLE).unwrap();
        let music = c.profile("Music/deep/theme.ogg");
        assert_eq!(music.name, "music");
        assert_eq!(music.limits.true_peak_max_dbtp, -1.0);
        assert_eq!(music.limits.bit_depths, [24]);
        assert_eq!(music.limits.loudness_lufs.unwrap().max, Some(-14.0));
        assert_eq!(music.severity(Rule::EdgeClick), Severity::Off);
        assert_eq!(music.severity(Rule::FakeStereo), Severity::Error);
        assert_eq!(c.profile("Sfx/a.wav").name, "everything");
        assert!(c.is_loop("Sfx/engine_loop.wav"));
        assert!(!c.is_loop("Sfx/engine.wav"));
        assert_eq!(Config::default().profile("a.wav").name, "default");
    }

    #[test]
    fn the_command_line_wins() {
        let mut c = Config::parse(EXAMPLE).unwrap();
        c.set(Rule::EdgeClick, Severity::Error);
        assert_eq!(
            c.profile("Music/a.wav").severity(Rule::EdgeClick),
            Severity::Error
        );
    }

    #[test]
    fn mistakes_are_errors() {
        for text in [
            "loop = []",
            "[rules]\nclick = \"off\"",
            "[rules]\nclipping = \"bad\"",
            "[limits]\ntrue-peak = 1",
            "[limits]\nsilence-threshold-db = 60",
            "[limits]\nclipping-min-run = 0",
            "[limits]\nloudness-lufs = {}",
            "[limits]\nloudness-lufs = { min = -10, max = -20 }",
            "[limits]\nloudness-lufs = { max = 16 }",
            "[limits]\nloudness-lufs = { max = -16, measure = \"peak\" }",
            "[[profile]]\nname = \"a\"\nfiles = []",
            "[[profile]]\nname = \"a\"",
            "ignore = [\"a[\"]",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
    }

    /// The examples in the README have to work.
    #[test]
    fn readme_examples_are_valid() {
        let readme = include_str!("../README.md");
        let blocks: Vec<&str> = readme
            .split("```toml\n")
            .skip(1)
            .filter_map(|b| b.split("```").next())
            .collect();
        assert!(!blocks.is_empty());
        for block in blocks {
            Config::parse(block).unwrap_or_else(|e| panic!("{e}\n{block}"));
        }
    }
}
