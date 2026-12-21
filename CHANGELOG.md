# Changelog

## 0.1.0

First version.

- `check` for WAV, Ogg Vorbis and FLAC: damaged and silent files, clipping, true peak, loudness,
  DC offset, silence at the ends, clicks at loops and edges, format policy, identical channels,
  duplicates. Text, JSON and GitHub annotation output.
- `info` prints every measurement of a file.
- `sfxlint.toml` with limits and rule severities per group of files.
