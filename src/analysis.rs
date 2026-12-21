//! Measures one file in a single pass, without keeping the samples in memory.

use crate::source::{Format, LoopKind, LoopPoint, ReadError, open};
use ebur128::{EbuR128, Mode};
use serde::Serialize;
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::path::Path;

/// Integrated loudness is defined on blocks of this length, and incomplete blocks are not used
/// (ITU-R BS.1770-5, Annex 1). So it does not exist for a shorter file.
const GATING_BLOCK_MS: u64 = 400;
/// How far around a seam the normal movement of the signal is measured.
const NEIGHBOURHOOD_MS: u32 = 5;
/// Two channels closer than this are the same. Lossy codecs do not reproduce them bit by bit.
const SAME_CHANNEL_PEAK: f32 = 0.0001; // -80 dBFS
/// Shortest file for which the average says something about a DC offset. In a short thump the
/// average of a few low-frequency cycles is far from zero, and that is not an offset.
const DC_MIN_WINDOWS: usize = 2;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Samples below this level (linear) are silence.
    pub silence: f32,
    /// Shortest run of full-scale samples that counts as clipping.
    pub clip_run: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct Measurements {
    pub format: Format,
    pub frames: u64,
    pub seconds: f64,
    /// Decoded to 16-bit PCM, which is what most engines keep in memory.
    pub memory_bytes: u64,
    pub sample_peak_dbfs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub loudness: Loudness,
    pub clipping: Clipping,
    pub dc_offset: Vec<DcOffset>,
    /// Before the first and after the last sample above the silence threshold. `None` if there
    /// is no such sample.
    pub leading_silence_seconds: Option<f64>,
    pub trailing_silence_seconds: Option<f64>,
    pub channels_identical: bool,
    /// Channels without a sample above the silence threshold.
    pub silent_channels: Vec<u16>,
    /// The step from silence to the first sample, and from the last sample to silence.
    pub start_step: Step,
    pub end_step: Step,
    /// The step from the last to the first sample, if the whole file is played as a loop.
    pub whole_file_loop: Step,
    pub loops: Vec<LoopSeam>,
    pub cue_points: usize,
    pub non_finite_samples: u64,
    pub defects: Vec<String>,
    /// Equal for files with the same samples, sample rate and channels.
    #[serde(skip)]
    pub fingerprint: u64,
}

impl Measurements {
    pub fn is_silent(&self) -> bool {
        self.leading_silence_seconds.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Loudness {
    /// `None` when the file is shorter than 400 ms, or when everything is below the gate of
    /// -70 LUFS.
    pub integrated_lufs: Option<f64>,
    /// Loudest 400 ms. For a shorter file the rest of the 400 ms is silence.
    pub momentary_max_lufs: Option<f64>,
    pub too_short_for_integrated: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Clipping {
    pub runs: u64,
    pub longest_run: u32,
    pub first_at_seconds: Option<f64>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct DcOffset {
    /// Average of the channel, 1.0 is full scale.
    pub mean: f64,
    /// Whether the average is about the same in all parts of the file, as a real offset is.
    pub constant: bool,
}

/// A jump between two samples that are not neighbours in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Step {
    /// Size of the jump, 1.0 is full scale.
    pub jump: f32,
    /// Largest difference between neighbouring samples in the 5 ms around it.
    pub movement: f32,
}

impl Step {
    /// A jump is audible as a click when it is much larger than what the signal does anyway.
    /// Without this comparison, noise and bright sounds would look like a click at any point.
    pub fn is_click(&self, min_jump: f32, ratio: f32) -> bool {
        self.jump > min_jump && self.jump > ratio * self.movement
    }

    /// The channel where the seam stands out most.
    fn worst(steps: impl Iterator<Item = Step>) -> Step {
        let excess = |s: &Step| s.jump / s.movement.max(1e-4);
        steps
            .max_by(|a, b| excess(a).total_cmp(&excess(b)))
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct LoopSeam {
    #[serde(flatten)]
    pub points: LoopPoint,
    /// False when the points are outside of the file or in the wrong order.
    pub valid: bool,
    /// `None` for invalid loops and for ping-pong loops, which have no seam.
    pub step: Option<Step>,
}

pub fn analyse(path: &Path, options: &Options) -> Result<Measurements, ReadError> {
    let mut source = open(path)?;
    let mut analyser = Analyser::new(source.format().clone(), source.loops(), *options);
    let mut block = Vec::new();
    while source.next_block(&mut block)? {
        analyser.push(&mut block);
    }
    let mut result = analyser.finish();
    result.cue_points = source.cue_points();
    result.defects = source.take_defects();
    Ok(result)
}

/// Copies the frames from `from` up to, not including, `to` while they pass by.
struct Grab {
    from: u64,
    to: u64,
    samples: Vec<f32>,
}

impl Grab {
    fn new(from: u64, to: u64) -> Grab {
        Grab {
            from,
            to,
            samples: Vec::new(),
        }
    }

    fn push(&mut self, block: &[f32], first_frame: u64, channels: usize) {
        let last_frame = first_frame + (block.len() / channels) as u64;
        let from = self.from.max(first_frame);
        let to = self.to.min(last_frame);
        if from < to {
            let index = |frame: u64| (frame - first_frame) as usize * channels;
            self.samples.extend(&block[index(from)..index(to)]);
        }
    }
}

struct PendingLoop {
    points: LoopPoint,
    before: Grab,
    after: Grab,
}

#[derive(Clone, Default)]
struct Channel {
    sum: f64,
    peak: f32,
    clip_run: u32,
    window_sum: f64,
    window_means: Vec<f32>,
}

pub struct Analyser {
    format: Format,
    options: Options,
    channels: Vec<Channel>,
    frames: u64,
    full_scale: f32,
    clipping: Clipping,
    first_clip_frame: Option<u64>,
    first_loud: Option<u64>,
    last_loud: u64,
    largest_difference: f32,
    window: u32,
    window_filled: u32,
    neighbourhood: usize,
    head: Grab,
    tail: VecDeque<f32>,
    loops: Vec<PendingLoop>,
    loudness: Option<EbuR128>,
    momentary_max: f64,
    true_peak: Option<EbuR128>,
    hasher: DefaultHasher,
    non_finite: u64,
}

impl Analyser {
    pub fn new(format: Format, loops: &[LoopPoint], options: Options) -> Analyser {
        let rate = format.sample_rate;
        let channels = u32::from(format.channels);
        let neighbourhood = (rate * NEIGHBOURHOOD_MS / 1000).max(8) as usize;
        let near = neighbourhood as u64;
        let pending = loops
            .iter()
            .map(|&points| {
                // Do not look past the other end of a loop that is shorter than 5 ms.
                let end = points.end.max(points.start);
                PendingLoop {
                    points,
                    before: Grab::new(end.saturating_sub(near).max(points.start), end + 1),
                    after: Grab::new(points.start, (points.start + near).min(end) + 1),
                }
            })
            .collect();
        let mut hasher = DefaultHasher::new();
        hasher.write_u32(rate);
        hasher.write_u32(channels);
        Analyser {
            channels: vec![Channel::default(); usize::from(format.channels)],
            frames: 0,
            // One 16-bit step below 1.0, because that is the highest value of 16-bit audio, also
            // after a conversion to 24 bits.
            full_scale: match format.bit_depth {
                Some(bits) if bits < 16 => 1.0 - 0.5f32.powi(i32::from(bits) - 1),
                _ => 32767.0 / 32768.0,
            },
            clipping: Clipping::default(),
            first_clip_frame: None,
            first_loud: None,
            last_loud: 0,
            largest_difference: 0.0,
            window: (rate / 10).max(1),
            window_filled: 0,
            neighbourhood,
            head: Grab::new(0, near + 1),
            tail: VecDeque::new(),
            loops: pending,
            loudness: EbuR128::new(channels, rate, Mode::I | Mode::M).ok(),
            momentary_max: f64::NEG_INFINITY,
            true_peak: EbuR128::new(channels, rate, Mode::TRUE_PEAK).ok(),
            hasher,
            non_finite: 0,
            format,
            options,
        }
    }

    /// Takes whole frames of interleaved samples. Samples that are not a number are set to zero.
    pub fn push(&mut self, block: &mut [f32]) {
        let n = self.channels.len();
        for s in block.iter_mut().filter(|s| !s.is_finite()) {
            *s = 0.0;
            self.non_finite += 1;
        }
        let block = &*block;

        self.head.push(block, self.frames, n);
        for l in &mut self.loops {
            l.before.push(block, self.frames, n);
            l.after.push(block, self.frames, n);
        }
        let keep = (self.neighbourhood + 1) * n;
        let recent = &block[block.len().saturating_sub(keep)..];
        self.tail.extend(recent);
        self.tail.drain(..self.tail.len().saturating_sub(keep));

        for frame in block.chunks_exact(n) {
            self.frame(frame);
            self.frames += 1;
        }
        if let Some(meter) = &mut self.true_peak {
            // Only fails for a wrong number of samples, and `chunks_exact` has the same rule.
            let _ = meter.add_frames_f32(block);
        }
        self.measure_loudness(block);
    }

    fn frame(&mut self, frame: &[f32]) {
        let mut loud = false;
        for (channel, &s) in self.channels.iter_mut().zip(frame) {
            let level = s.abs();
            loud |= level > self.options.silence;
            channel.peak = channel.peak.max(level);
            channel.sum += f64::from(s);
            channel.window_sum += f64::from(s);
            self.hasher.write_u32(s.to_bits());
            if level >= self.full_scale {
                channel.clip_run += 1;
                self.clipping.longest_run = self.clipping.longest_run.max(channel.clip_run);
                if channel.clip_run == self.options.clip_run {
                    self.clipping.runs += 1;
                    let start = (self.frames + 1).saturating_sub(u64::from(channel.clip_run));
                    let first = self.first_clip_frame.unwrap_or(u64::MAX).min(start);
                    self.first_clip_frame = Some(first);
                }
            } else {
                channel.clip_run = 0;
            }
        }
        for &s in &frame[1..] {
            self.largest_difference = self.largest_difference.max((s - frame[0]).abs());
        }
        if loud {
            self.first_loud.get_or_insert(self.frames);
            self.last_loud = self.frames;
        }
        self.window_filled += 1;
        if self.window_filled == self.window {
            self.window_filled = 0;
            for channel in &mut self.channels {
                let mean = channel.window_sum / f64::from(self.window);
                channel.window_means.push(mean as f32);
                channel.window_sum = 0.0;
            }
        }
    }

    /// Feeds the meter in steps of 100 ms and reads the momentary loudness after each, which is
    /// the update rate that EBU Tech 3341 asks for.
    fn measure_loudness(&mut self, block: &[f32]) {
        let Some(meter) = &mut self.loudness else {
            return;
        };
        let n = self.channels.len();
        let step = u64::from(self.window);
        let mut position = self.frames - (block.len() / n) as u64;
        let mut rest = block;
        while !rest.is_empty() {
            let until_step = (step - position % step) as usize;
            let (now, later) = rest.split_at((until_step * n).min(rest.len()));
            let _ = meter.add_frames_f32(now);
            position += (now.len() / n) as u64;
            if position.is_multiple_of(step)
                && let Ok(l) = meter.loudness_momentary()
            {
                self.momentary_max = self.momentary_max.max(l);
            }
            rest = later;
        }
    }

    pub fn finish(mut self) -> Measurements {
        let n = self.channels.len();
        let rate = f64::from(self.format.sample_rate);
        let too_short = self.frames * 1000 < GATING_BLOCK_MS * u64::from(self.format.sample_rate);

        let mut integrated = None;
        if let Some(meter) = &self.loudness {
            if let Ok(l) = meter.loudness_momentary() {
                self.momentary_max = self.momentary_max.max(l);
            }
            if !too_short {
                integrated = meter.loudness_global().ok().filter(|l| l.is_finite());
            }
        }

        let peak = self.channels.iter().fold(0.0f32, |p, c| p.max(c.peak));
        let mut true_peak = f64::from(peak);
        if let Some(meter) = &mut self.true_peak {
            // The filter that computes the values between samples lags behind. Some silence
            // pushes the last samples through.
            let _ = meter.add_frames_f32(&vec![0.0; 64 * n]);
            for c in 0..u32::from(self.format.channels) {
                true_peak = true_peak.max(meter.true_peak(c).unwrap_or(0.0));
            }
        }

        let tail: Vec<f32> = self.tail.iter().copied().collect();
        let head = &self.head.samples;
        let seconds = |frames: u64| frames as f64 / rate;
        self.clipping.first_at_seconds = self.first_clip_frame.map(seconds);
        if self.clipping.runs == 0 {
            // A short run is not clipping, so its length would only confuse.
            self.clipping.longest_run = 0;
        }
        let silence = self.options.silence;
        Measurements {
            frames: self.frames,
            seconds: seconds(self.frames),
            memory_bytes: self.frames * n as u64 * 2,
            sample_peak_dbfs: decibels(f64::from(peak)),
            true_peak_dbtp: decibels(true_peak),
            loudness: Loudness {
                integrated_lufs: integrated,
                momentary_max_lufs: Some(self.momentary_max).filter(|l| l.is_finite()),
                too_short_for_integrated: too_short,
            },
            clipping: self.clipping,
            dc_offset: self
                .channels
                .iter()
                .map(|c| dc_offset(c, self.frames))
                .collect(),
            leading_silence_seconds: self.first_loud.map(seconds),
            trailing_silence_seconds: self
                .first_loud
                .map(|_| seconds(self.frames - 1 - self.last_loud)),
            channels_identical: n > 1
                && self.frames > 0
                && self.largest_difference < SAME_CHANNEL_PEAK,
            silent_channels: (0u16..)
                .zip(&self.channels)
                .filter(|(_, c)| c.peak <= silence)
                .map(|(i, _)| i)
                .collect(),
            start_step: Step::worst((0..n).map(|c| seam(&[], head, n, c))),
            end_step: Step::worst((0..n).map(|c| seam(&tail, &[], n, c))),
            whole_file_loop: Step::worst((0..n).map(|c| seam(&tail, head, n, c))),
            loops: self
                .loops
                .iter()
                .map(|l| l.finish(self.frames, n))
                .collect(),
            cue_points: 0,
            non_finite_samples: self.non_finite,
            defects: Vec::new(),
            fingerprint: self.hasher.finish(),
            format: self.format,
        }
    }
}

impl PendingLoop {
    fn finish(&self, frames: u64, channels: usize) -> LoopSeam {
        let LoopPoint { kind, start, end } = self.points;
        // The end is inclusive. Some programs write the first frame after the loop instead, and
        // at the end of the file that is one too many. That is not worth an error.
        let valid = start < end && end <= frames && start < frames;
        let has_seam = matches!(kind, LoopKind::Forward | LoopKind::Backward);
        LoopSeam {
            points: self.points,
            valid,
            step: (valid && has_seam).then(|| {
                Step::worst(
                    (0..channels)
                        .map(|c| seam(&self.before.samples, &self.after.samples, channels, c)),
                )
            }),
        }
    }
}

/// The step from the last frame of `before` to the first frame of `after`. An empty side stands
/// for silence.
fn seam(before: &[f32], after: &[f32], channels: usize, channel: usize) -> Step {
    let pick =
        |s: &[f32]| -> Vec<f32> { s.iter().skip(channel).step_by(channels).copied().collect() };
    let (before, after) = (pick(before), pick(after));
    let movement = |s: &[f32]| s.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
    let last = before.last().copied().unwrap_or(0.0);
    let first = after.first().copied().unwrap_or(0.0);
    Step {
        jump: (first - last).abs(),
        movement: movement(&before).max(movement(&after)),
    }
}

fn dc_offset(channel: &Channel, frames: u64) -> DcOffset {
    let mean = channel.sum / frames.max(1) as f64;
    let windows = &channel.window_means;
    let similar = windows
        .iter()
        .filter(|&&w| f64::from(w) * mean > 0.0 && f64::from(w).abs() > mean.abs() / 2.0)
        .count();
    DcOffset {
        mean,
        constant: windows.len() >= DC_MIN_WINDOWS && similar * 4 >= windows.len() * 3,
    }
}

/// `None` stands for minus infinity.
pub fn decibels(linear: f64) -> Option<f64> {
    (linear > 0.0).then(|| 20.0 * linear.log10())
}

pub fn linear(decibels: f64) -> f64 {
    10f64.powf(decibels / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const RATE: u32 = 48_000;

    fn measure_with(rate: u32, channels: u16, loops: &[LoopPoint], x: &[f32]) -> Measurements {
        let format = Format::new("WAV", "PCM float", rate, channels, Some(32)).unwrap();
        let options = Options {
            silence: 0.001,
            clip_run: 4,
        };
        let mut a = Analyser::new(format, loops, options);
        // An odd block size, to run into the borders inside of `push`.
        for block in x.to_vec().chunks_mut(1013 * usize::from(channels)) {
            a.push(block);
        }
        a.finish()
    }

    fn measure(x: &[f32]) -> Measurements {
        measure_with(RATE, 1, &[], x)
    }

    fn sine(hz: f64, peak: f64, phase: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (peak * (2.0 * PI * hz * i as f64 / f64::from(RATE) + phase).sin()) as f32)
            .collect()
    }

    fn noise(peak: f32, frames: usize) -> Vec<f32> {
        let mut state = 0x2545_F491_u32;
        (0..frames)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state as f32 / u32::MAX as f32 * 2.0 - 1.0) * peak
            })
            .collect()
    }

    fn stereo(l: &[f32], r: &[f32]) -> Vec<f32> {
        l.iter().zip(r).flat_map(|(&l, &r)| [l, r]).collect()
    }

    #[track_caller]
    fn near(actual: Option<f64>, expected: f64, tolerance: f64) {
        let actual = actual.expect("a value");
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} is not {expected} +- {tolerance}"
        );
    }

    /// ITU-R BS.1770-5, Annex 1: a 997 Hz sine at 0 dB FS in the left, centre or right channel
    /// has to read -3.01 LKFS.
    ///
    /// That follows from the formula: the mean square of a full-scale sine is 1/2 = -3.01 dB,
    /// and the constant of -0.691 cancels the gain of the K filter at 997 Hz (Note 1 there). So
    /// a sine with a peak of P dBFS measures P - 3.01 in one channel, and twice the energy, P,
    /// in two.
    #[test]
    fn loudness_of_a_997_hz_sine() {
        for level in [-6.0, -20.0, -33.0] {
            let x = sine(997.0, linear(level), 0.0, RATE as usize * 5);
            let mono = measure(&x);
            near(mono.loudness.integrated_lufs, level - 3.01, 0.05);
            near(mono.loudness.momentary_max_lufs, level - 3.01, 0.05);
            near(mono.sample_peak_dbfs, level, 0.01);
            near(mono.true_peak_dbtp, level, 0.05);
            let both = measure_with(RATE, 2, &[], &stereo(&x, &x));
            near(both.loudness.integrated_lufs, level, 0.05);
        }
    }

    /// Quiet parts more than 10 LU below the rest do not count (relative gate). Without gating
    /// half silence would cost 3 LU.
    #[test]
    fn silence_does_not_lower_integrated_loudness() {
        let mut x = sine(997.0, 0.1, 0.0, RATE as usize * 10);
        x.resize(RATE as usize * 20, 0.0);
        near(measure(&x).loudness.integrated_lufs, -23.01, 0.1);
    }

    /// 100 ms of tone in a 400 ms window is a quarter of the energy: -6.02 LU.
    #[test]
    fn short_files_have_momentary_loudness_only() {
        let m = measure(&sine(997.0, 0.1, 0.0, RATE as usize / 10));
        assert!(m.loudness.too_short_for_integrated);
        assert_eq!(m.loudness.integrated_lufs, None);
        near(m.loudness.momentary_max_lufs, -23.01 - 6.02, 0.1);

        let just_enough = measure(&sine(997.0, 0.1, 0.0, RATE as usize * 4 / 10));
        near(just_enough.loudness.integrated_lufs, -23.01, 0.1);
    }

    /// A sine at a quarter of the sample rate, sampled 45 degrees off its peaks: every sample is
    /// at 1/sqrt(2) of the real peak, which lies between the samples.
    #[test]
    fn true_peak_lies_between_samples() {
        let m = measure(&sine(12_000.0, 1.0, PI / 4.0, RATE as usize));
        near(m.sample_peak_dbfs, -3.01, 0.01);
        near(m.true_peak_dbtp, 0.0, 0.3);
    }

    #[test]
    fn true_peak_sees_the_last_sample() {
        let mut x = vec![0.0; 1000];
        x.push(0.5);
        near(measure(&x).true_peak_dbtp, -6.02, 0.3);
    }

    #[test]
    fn dc_offset_is_measured_and_constant() {
        let x: Vec<f32> = sine(440.0, 0.3, 0.0, RATE as usize)
            .iter()
            .map(|s| s + 0.05)
            .collect();
        let m = measure(&x);
        near(Some(m.dc_offset[0].mean), 0.05, 0.0005);
        assert!(m.dc_offset[0].constant);
    }

    /// Half a cycle of 40 Hz has a large average and no offset.
    #[test]
    fn a_thump_has_no_dc_offset() {
        let mut x = sine(40.0, 0.8, 0.0, RATE as usize / 80);
        let m = measure(&x);
        assert!(m.dc_offset[0].mean > 0.4);
        assert!(!m.dc_offset[0].constant);
        x.resize(RATE as usize, 0.0);
        assert!(!measure(&x).dc_offset[0].constant);
    }

    #[test]
    fn clipping_counts_runs() {
        let mut x = vec![0.0f32; 3000];
        x[1010..1015].fill(1.0); // over the border of two blocks
        x[2000..2003].fill(-1.0); // too short
        x[2500..2510].fill(-1.0);
        let m = measure(&x);
        assert_eq!(m.clipping.runs, 2);
        assert_eq!(m.clipping.longest_run, 10);
        near(m.clipping.first_at_seconds, 1010.0 / 48_000.0, 1e-9);
    }

    /// Normalising to 0 dBFS is common and is not clipping, also not for a deep tone, whose
    /// peak is flat.
    #[test]
    fn a_normalised_bass_tone_is_not_clipped() {
        for hz in [30.0, 50.0, 100.0, 997.0] {
            let x: Vec<f32> = sine(hz, 1.0, 0.0, RATE as usize)
                .iter()
                .map(|s| (s * 32767.0).round() / 32768.0)
                .collect();
            assert_eq!(measure(&x).clipping.runs, 0, "{hz} Hz");
        }
    }

    #[test]
    fn silence_at_both_ends() {
        let mut x = vec![0.0; 4800];
        x.extend(sine(997.0, 0.5, 0.5, 4800));
        x.extend(vec![0.0002; 9600]);
        let m = measure(&x);
        near(m.leading_silence_seconds, 0.1, 1e-9);
        near(m.trailing_silence_seconds, 0.2, 1e-4);
        assert!(!m.is_silent());
        assert!(measure(&[0.0; 100]).is_silent());
        assert!(measure(&[]).is_silent());
    }

    fn whole_loop_clicks(x: &[f32]) -> bool {
        measure(x).whole_file_loop.is_click(0.02, 2.0)
    }

    #[test]
    fn loops_that_fit_are_quiet() {
        // 440 Hz: 4800 frames are exactly 44 cycles.
        assert!(!whole_loop_clicks(&sine(440.0, 0.9, 0.3, 4800)));
        // Any cut through noise is as good as any other.
        assert!(!whole_loop_clicks(&noise(0.9, 10_007)));
        // A loud 9 kHz tone jumps by almost full scale between neighbours.
        assert!(!whole_loop_clicks(&sine(9000.0, 0.9, 0.0, 4801)));
    }

    #[test]
    fn loops_that_do_not_fit_click() {
        // A quarter cycle too long: from the peak back to zero. The jump is known.
        let x = sine(100.0, 0.5, 0.0, 4800 + 121);
        let step = measure(&x).whole_file_loop;
        assert!((step.jump - 0.5).abs() < 0.001, "{step:?}");
        // The steepest a 100 Hz sine gets: 2 pi f / rate * peak.
        assert!((step.movement - 0.00654).abs() < 0.0001, "{step:?}");
        assert!(whole_loop_clicks(&x));
    }

    #[test]
    fn loop_points_are_used() {
        let x = sine(100.0, 0.5, 0.0, 48_000);
        let at = |kind, start, end| {
            let points = LoopPoint { kind, start, end };
            measure_with(RATE, 1, &[points], &x).loops[0]
        };
        // One cycle is 480 frames. The end is played, so 480..=959 is one cycle.
        let good = at(LoopKind::Forward, 480, 959).step.unwrap();
        assert!(!good.is_click(0.02, 2.0), "{good:?}");
        let bad = at(LoopKind::Forward, 480, 959 + 121).step.unwrap();
        assert!((bad.jump - 0.5).abs() < 0.01, "{bad:?}");
        assert!(bad.is_click(0.02, 2.0));
        assert_eq!(at(LoopKind::PingPong, 480, 1080).step, None);
        assert!(at(LoopKind::Forward, 480, 48_000).valid);
        assert!(!at(LoopKind::Forward, 480, 48_001).valid);
        assert!(!at(LoopKind::Forward, 500, 400).valid);
        assert!(!at(LoopKind::Forward, u64::from(u32::MAX), u64::from(u32::MAX)).valid);
    }

    #[test]
    fn edges() {
        // Starts at the top of a slow wave.
        let m = measure(&sine(100.0, 0.5, PI / 2.0, 4800));
        assert!(m.start_step.is_click(0.02, 2.0));
        // Ends one frame before the top, too.
        assert!(m.end_step.is_click(0.02, 2.0));
        // Starts and ends at zero.
        let m = measure(&sine(100.0, 0.5, 0.0, 4800));
        assert!(!m.start_step.is_click(0.02, 2.0));
        assert!(!m.end_step.is_click(0.02, 2.0));
        // A burst of noise starts loud, and that is the sound.
        assert!(!measure(&noise(0.9, 4800)).start_step.is_click(0.02, 2.0));
    }

    #[test]
    fn identical_and_silent_channels() {
        let x = sine(997.0, 0.5, 0.0, 4800);
        let y = sine(500.0, 0.5, 0.0, 4800);
        let m = |l: &[f32], r: &[f32]| measure_with(RATE, 2, &[], &stereo(l, r));
        assert!(m(&x, &x).channels_identical);
        assert!(!m(&x, &y).channels_identical);
        assert_eq!(m(&x, &vec![0.0; 4800]).silent_channels, [1]);
        assert!(!measure(&x).channels_identical, "mono has one channel");
    }

    #[test]
    fn fingerprint_depends_on_samples_and_format() {
        let x = sine(997.0, 0.5, 0.0, 4800);
        let mut y = x.clone();
        assert_eq!(measure(&x).fingerprint, measure(&y).fingerprint);
        y[2000] += 0.001;
        assert_ne!(measure(&x).fingerprint, measure(&y).fingerprint);
        assert_ne!(
            measure(&x).fingerprint,
            measure_with(44_100, 1, &[], &x).fingerprint
        );
    }

    #[test]
    fn broken_floats_are_counted() {
        let m = measure(&[0.1, f32::NAN, f32::INFINITY, 0.2]);
        assert_eq!(m.non_finite_samples, 2);
        near(m.sample_peak_dbfs, -13.98, 0.01);
    }
}
