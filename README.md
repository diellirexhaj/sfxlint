# sfxlint

Checks game audio files for clipping, wrong loudness, silence, loop clicks, wrong formats and
duplicates, and says how much memory they take when decoded. It reads WAV, Ogg Vorbis and FLAC and
never changes a file.

```console
$ sfxlint check .
error clipping (1)
  Several samples in a row at full scale: the top of the wave is cut off, which distorts.
    Sfx/Gunshot.wav  15 clipped peaks, longest 219 samples, first at 0:00.000

error loop-click (2)
  The end of the loop does not fit its start. The jump is heard as a click on every repeat.
    Sfx/Engine_loop.wav  whole file as a loop: jump of -8.0 dBFS, 108 times the movement around it
    Sfx/Siren.wav        loop from sample 4800 to 9720: jump of -8.0 dBFS, 76 times the movement around it

warning edge-click (1)
  The sound starts or ends away from zero, which clicks. A fade of a few milliseconds fixes it.
    Sfx/Gunshot.wav  end: jump of -26.7 dBFS, 48 times the movement around it

warning true-peak (1)
  The wave between the samples goes above the limit. It can clip in the converter or after lossy compression.
    Sfx/Gunshot.wav  +0.13 dBTP, limit +0.00

warning loudness (2)
  Louder or quieter than the range in the config.
    Music/Theme.ogg    -13.4 LUFS integrated, allowed -20 to -14
    Voice/Line_02.wav  -12.4 LUFS integrated, allowed -24 to -16

warning leading-silence (1)
  The sound comes later than the event that plays it.
    Sfx/Jump.wav  420 ms before the sound starts, limit 10 ms

warning sample-rate (1)
  Not one of the allowed sample rates.
    Voice/Line_02.wav  22050 Hz, allowed: 44100, 48000

warning channels (1)
  Not one of the allowed channel counts.
    Voice/Line_02.wav  2 channels, allowed: 1

warning fake-stereo (1)
  A mono file sounds the same and needs half the memory.
    Voice/Line_02.wav  all 2 channels are identical, mono saves 86.1 KiB

warning duplicate (1)
  The same audio under several names is loaded several times.
    2 files with the same audio, 16.9 KiB too much when all are loaded
      Sfx/Footstep_01.wav
      Sfx/Footstep_03_final.wav

not checked (1 file)
    Sfx/Adpcm.wav  ADPCM-compressed WAV is not supported

loudness not checked for 3 files under 400 ms
  Integrated loudness is not defined for them (ITU-R BS.1770). A profile with
  loudness-lufs = { measure = "momentary", ... } can check any length.

memory 4.5 MiB when everything is decoded to 16-bit PCM
      3.7 MiB  Music/Theme.ogg         20.00 s, stereo
    281.2 KiB  Sfx/Siren.wav           3.00 s, mono
    172.3 KiB  Voice/Line_02.wav       2.00 s, stereo
     94.1 KiB  Sfx/Engine_loop.wav     1.00 s, mono
     93.8 KiB  Sfx/Generator_loop.wav  1.00 s, mono
    5 more, use --all to see them

3 errors, 9 warnings, 0 info in 10 files (limits from sfxlint.toml)
$ echo $?
1
```

That is the real output for a folder of synthesised sounds, most of them broken on purpose, with the
config file shown [below](#configuration).

## Install

Download a program for Linux, Windows or macOS from the
[latest release](https://github.com/diellirexhaj/sfxlint/releases/latest), or build it with a
[Rust toolchain](https://rustup.rs) (1.88 or newer):

```
cargo install --git https://github.com/diellirexhaj/sfxlint
```

## Use

```
sfxlint check <PATHS...>     # files or folders; --format json or github
sfxlint info <FILES...>      # every measurement of single files; --format json
```

| Exit code | Meaning |
|---|---|
| 0 | nothing found, or nothing at or above `--fail-on` (default `warning`) |
| 1 | findings |
| 2 | wrong usage, a file could not be read, or there was no audio file to check |

`info` is for looking at one sound:

```console
$ sfxlint info Sfx/Siren.wav
Sfx/Siren.wav
  format            WAV, PCM, 16 bits
  layout            48000 Hz, mono
  length            3.00 s (144000 samples)
  memory            281.2 KiB as 16-bit PCM
  sample peak       -7.96 dBFS
  true peak         -7.95 dBTP
  integrated        -12.80 LUFS
  momentary maximum -12.79 LUFS
  clipping          none
  DC offset         0.00 %
  silence           0 ms at the start, 0 ms at the end
  start             no jump
  end               no jump
  end to start      no jump
  loop              4800 to 9599: jump of -45.6 dBFS, not more than the signal moves anyway
  loop              4800 to 9720: jump of -8.0 dBFS, 76 times the movement around it
```

## What it checks

| Rule | Default | Limit without a config | What it means |
|---|---|---|---|
| `damaged-file` | error | | Cut off, contradictory header, blocks that cannot be decoded, NaN samples, or content that does not match the file name. |
| `all-silent` | error | -60 dBFS | Nothing in the file is above the silence threshold. |
| `clipping` | error | 4 samples | A run of samples at full scale. A single sample at full scale is only a normalised file. |
| `loop-points` | error | | A loop in the `smpl` chunk is not inside the file. |
| `loop-click` | error | see below | The end of the loop does not fit its start. |
| `edge-click` | warning | see below | The file starts or ends away from zero, without a fade. |
| `true-peak` | warning | 0 dBTP | The wave between the samples is above the limit. |
| `loudness` | warning | none | Outside of the range in the config. There is no range that suits every game. |
| `dc-offset` | warning | 0.5 % | The wave is shifted away from zero, all through the file. |
| `leading-silence` | warning | 50 ms | Delay before the sound is heard. |
| `trailing-silence` | warning | 500 ms | Memory for nothing. |
| `sample-rate` | warning | 44100, 48000 | |
| `bit-depth` | warning | 16, 24 | Not checked for Vorbis, which has none. |
| `channels` | warning | 1, 2 | |
| `fake-stereo` | warning | -80 dBFS | All channels are identical, or one of two is silent. |
| `duplicate` | warning | | The same samples in two files, also in different formats. |

### Clicks

A jump between two samples is only a click when it stands out. In noise or a loud high tone,
neighbouring samples are always far apart. sfxlint compares the jump with the largest step between
neighbours in the 5 ms around it, and reports it when it is more than twice as large
(`click-ratio`) and above -34 dBFS (`click-min-jump-db`).

`loop-click` uses the loops of the `smpl` chunk of a WAV file. Without a `smpl` chunk, the whole file
is taken as a loop if its path matches `loops` in the config. Loop files do not get an `edge-click`
for their ends.

### Loudness

Integrated loudness follows ITU-R BS.1770, through the [`ebur128`](https://crates.io/crates/ebur128)
crate. The standard works with blocks of 400 ms, so for a shorter file there is no value. sfxlint
does not make one up: it says how many files were not checked. For short sounds, use
`measure = "momentary"`, the loudest 400 ms. If the file is shorter, the rest of the 400 ms counts as
silence, so a 100 ms sound reads 6 LU lower than the same tone at full length.

A mono file is measured as one channel. The same signal in both channels of a stereo file reads 3 LU
higher.

### Memory

Samples × channels × 2 bytes, which is 16-bit PCM. That is what a sound takes when the engine decodes
it at load time. Streamed music and sounds that stay compressed in memory take less.

## Configuration

`sfxlint.toml` in the current folder, or `--config FILE`. Paths are relative to the folder of the
config file, `*` stays inside a folder, `**` crosses folders. All parts are optional.

```toml
loops = ["**/*_loop.wav"]

[[profile]]
name = "music"
files = ["Music/**"]
limits = { loudness-lufs = { min = -20, max = -14 }, true-peak-max-dbtp = -1.0 }

[[profile]]
name = "voice"
files = ["Voice/**"]
limits = { channels = [1], loudness-lufs = { min = -24, max = -16 } }

[[profile]]
name = "sfx"
files = ["Sfx/**"]
limits = { leading-silence-max-ms = 10, loudness-lufs = { max = -12 } }
```

The first profile that matches a file is used. It starts from `[limits]` and `[rules]`, which apply
to all files:

```toml
ignore = ["Raw/**"]

[rules]                      # error, warning, info or off
true-peak = "info"

[limits]
silence-threshold-db = -60
leading-silence-max-ms = 50
trailing-silence-max-ms = 500
true-peak-max-dbtp = 0
dc-offset-max-percent = 0.5
clipping-min-run = 4
click-min-jump-db = -34
click-ratio = 2
sample-rates = [44100, 48000]
bit-depths = [16, 24]
channels = [1, 2]
# loudness-lufs = { min = -20, max = -14, measure = "integrated" }

[[profile]]
name = "ambience"
files = ["Ambience/**"]
limits = { sample-rates = [48000] }
rules = { fake-stereo = "off" }
```

`--rule true-peak=off` changes a rule for one run.

## GitHub Actions

```yaml
jobs:
  audio:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          lfs: true   # without this, LFS files are only pointers and are not checked
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo install --git https://github.com/diellirexhaj/sfxlint
      - run: sfxlint check Assets/Audio --format github
```

GitHub shows at most 10 error and 10 warning annotations per step. The log has all of them.

## How the measurements were tested

- The unit tests synthesise signals whose result is known from theory. BS.1770-5 says that a 997 Hz
  sine at 0 dBFS in one channel reads -3.01 LKFS, so one with a peak of -20 dBFS has to read -23.01
  in mono and -20.0 in stereo. A sine at a quarter of the sample rate, sampled 45° off its peaks, has
  a true peak 3.01 dB above the highest sample. DC offsets and loop jumps are built in with a known
  size.
- 15 synthesised files were compared with independent programs: integrated loudness with
  [pyloudnorm](https://github.com/csteinmetz1/pyloudnorm) (largest difference 0.09 LU), true peak
  with 16x oversampling in SciPy (largest difference 0.33 dB, for white noise; under 0.25 dB for the
  others).
- 10,000 damaged variants each of a WAV, an Ogg and a FLAC file (cut off, wrong bytes, extreme length
  fields) were read without a crash. The test suite repeats this with 400 of each.

## Speed

1012 synthetic files with 55 minutes of audio (1000 short mono WAVs and 12 stereo files of 3 minutes
as WAV, FLAC and Ogg, 311 MiB): 11.9 s of CPU time for `check`, median of 5 runs, on a Ryzen 5 5500
(6 cores) with an SSD and Windows 11. The files are spread over all cores. The machine was fully busy
with other programs at the time, so the elapsed time (12 to 25 s) says little about an idle one.

## Limits

- No MP3, Opus, AIFF, ADPCM or RF64. Such files are listed as not checked.
- True peak is measured with 4x oversampling below 96 kHz, as in the standard. It can read a few
  tenths of a dB too low for noise-like sound.
- Loop points are read from the WAV `smpl` chunk only. `cue` points are counted by `info`, and
  Vorbis comments such as `LOOPSTART` are not read.
- `loop-click` compares levels. A loop with a wrong rhythm or a jump in pitch is not noticed.
- Clipping that was turned down afterwards is not at full scale any more, and is not found.
- `duplicate` needs identical samples. A second export with dither or another codec is a new file.
- The rules were tested on synthesised sounds and on the 80 sounds that come with Windows 11 (no
  false clicks or clipping there), not yet on the sounds of a finished game. Please report false
  alarms.

## Related tools

- [aqc](https://github.com/schtschenok/aqc) (Python) checks sets of audio files against rules in a
  TOML file and writes JSON. It has peaks, RMS, LUFS, length and silence, but no loops or duplicates.
- [rsgain](https://github.com/complexlogic/rsgain) and
  [ffmpeg's `ebur128` filter](https://ffmpeg.org/ffmpeg-filters.html#ebur128-1) measure loudness.

The decoding of FLAC and Vorbis is done by [symphonia](https://github.com/pdeljanov/Symphonia), which
is licensed under the MPL-2.0.

## Licence

[MIT](LICENSE)
