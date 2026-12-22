use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use sfxlint::analysis::{Measurements, analyse};
use sfxlint::checks::{self, options};
use sfxlint::config::{Config, Rule, Severity};
use sfxlint::report;
use sfxlint::source::ReadError;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const CONFIG_NAME: &str = "sfxlint.toml";

/// Lints game audio: clipping, loudness, silence, clicks, format policy and duplicates.
/// Reads WAV, Ogg Vorbis and FLAC and never changes a file.
#[derive(Parser)]
#[command(
    version,
    after_help = "Exit codes: 0 nothing found, 1 findings, 2 usage error or unreadable files"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check files and folders
    #[command(
        after_help = "Exit codes: 0 nothing at or above --fail-on, 1 findings, 2 usage error or unreadable files"
    )]
    Check {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
        /// Change a rule for this run, for example --rule true-peak=off
        #[arg(long = "rule", value_name = "RULE=SEVERITY", value_parser = parse_rule)]
        rules: Vec<(Rule, Severity)>,
        /// Lowest severity that makes the exit code 1
        #[arg(long, value_name = "SEVERITY", default_value = "warning")]
        fail_on: Severity,
        /// List everything instead of the first 20 findings of each rule
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        config: ConfigArg,
    },
    /// Print all measurements of single files
    Info {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long, value_enum, default_value_t = InfoFormat::Text)]
        format: InfoFormat,
        #[command(flatten)]
        config: ConfigArg,
    },
}

#[derive(Args)]
struct ConfigArg {
    /// Config file [default: sfxlint.toml in the current folder, if it exists]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
    Github,
}

#[derive(Clone, Copy, ValueEnum)]
enum InfoFormat {
    Text,
    Json,
}

fn parse_rule(s: &str) -> Result<(Rule, Severity), String> {
    let (rule, severity) = s
        .split_once('=')
        .ok_or("expected RULE=SEVERITY, for example true-peak=off")?;
    Ok((rule.parse()?, severity.parse()?))
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(e) => {
            // `sfxlint check | head` closes the pipe early. That is not an error.
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
            {
                return ExitCode::SUCCESS;
            }
            anstream::eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(command: Command) -> Result<ExitCode> {
    let mut out = io::BufWriter::new(anstream::stdout().lock());
    match command {
        Command::Check {
            paths,
            format,
            rules,
            fail_on,
            all,
            config,
        } => {
            for path in &paths {
                if !path.exists() {
                    bail!("{} does not exist", path.display());
                }
            }
            let mut config = load_config(&config)?;
            for (rule, severity) in rules {
                config.config.set(rule, severity);
            }
            let report = checks::run(&paths, &config.config, &config.base);
            match format {
                Format::Text => {
                    report::check_text(&mut out, &report, config.shown.as_deref(), all)?;
                }
                Format::Json => report::check_json(&mut out, &report)?,
                Format::Github => report::check_github(&mut out, &report, repository_path)?,
            }
            out.flush()?;
            for p in &report.problems {
                anstream::eprintln!("could not read {}: {}", p.path, p.message);
            }
            // Files of Git LFS that were not downloaded, or the wrong folder. A check that looked
            // at nothing must not pass.
            let nothing = report.files.is_empty() && report.findings.is_empty();
            if nothing && report.problems.is_empty() {
                anstream::eprintln!("error: found no WAV, Ogg Vorbis or FLAC file to check");
            }
            Ok(if nothing || !report.problems.is_empty() {
                ExitCode::from(2)
            } else {
                ExitCode::from(u8::from(report.reaches(fail_on)))
            })
        }
        Command::Info {
            files,
            format,
            config,
        } => {
            let config = load_config(&config)?;
            let mut all = Vec::new();
            for path in &files {
                let absolute = std::path::absolute(path).unwrap_or_else(|_| path.clone());
                let relative = absolute.strip_prefix(&config.base).unwrap_or(&absolute);
                let relative = relative.to_string_lossy().replace('\\', "/");
                let limits = &config.config.profile(&relative).limits;
                let measurements = analyse(path, &options(limits))
                    .map_err(|e| read_error(&e))
                    .with_context(|| path.display().to_string())?;
                all.push(FileInfo {
                    path: path.to_string_lossy().replace('\\', "/"),
                    measurements,
                });
            }
            match format {
                InfoFormat::Json => report::json(&mut out, &all)?,
                InfoFormat::Text => {
                    for (i, file) in all.iter().enumerate() {
                        if i > 0 {
                            writeln!(out)?;
                        }
                        report::info_text(&mut out, &file.path, &file.measurements)?;
                    }
                }
            }
            out.flush()?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[derive(Serialize)]
struct FileInfo {
    path: String,
    #[serde(flatten)]
    measurements: Measurements,
}

fn read_error(e: &ReadError) -> anyhow::Error {
    match e {
        ReadError::Io(e) => anyhow::anyhow!("{e}"),
        ReadError::Damaged(what) => anyhow::anyhow!("damaged file: {what}"),
        ReadError::Unsupported(what) => anyhow::anyhow!("{what} is not supported"),
        ReadError::LfsPointer => anyhow::anyhow!("a Git LFS pointer, run `git lfs pull`"),
    }
}

struct Loaded {
    config: Config,
    /// Folder of the config file. Globs are relative to it.
    base: PathBuf,
    shown: Option<String>,
}

fn load_config(arg: &ConfigArg) -> Result<Loaded> {
    let current = std::env::current_dir().context("cannot get the current folder")?;
    let path = match &arg.config {
        Some(path) => path.clone(),
        None if Path::new(CONFIG_NAME).exists() => PathBuf::from(CONFIG_NAME),
        None => {
            return Ok(Loaded {
                config: Config::default(),
                base: current,
                shown: None,
            });
        }
    };
    let text =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let config = match Config::parse(&text) {
        Ok(config) => config,
        Err(e) => bail!("{}: {e}", path.display()),
    };
    let absolute = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
    Ok(Loaded {
        config,
        base: absolute.parent().map_or(current, Path::to_path_buf),
        shown: Some(path.to_string_lossy().replace('\\', "/")),
    })
}

/// GitHub needs paths relative to the repository.
fn repository_path(path: &str) -> String {
    let Some(root) = std::env::var_os("GITHUB_WORKSPACE") else {
        return path.to_string();
    };
    // Links are resolved: the current folder is reported without them, the variable may contain them.
    let real = |p: &Path| {
        std::fs::canonicalize(p)
            .or_else(|_| std::path::absolute(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    match real(Path::new(path)).strip_prefix(real(Path::new(&root))) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string(),
    }
}
