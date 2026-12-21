//! Lints game audio files. See the README for what each rule means.
//!
//! Files are only read, and each one is measured in a single pass.

pub mod analysis;
pub mod checks;
pub mod config;
pub mod report;
pub mod source;
pub mod wav;
