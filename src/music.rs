use std::time::Instant;

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use dungeonctl::{
	core::StereoValue,
	pattern::{AudioPatternRange, PULSE_INTERVAL, Sample, StereoFrame, StereoPattern},
};
use futures_util::{Stream, StreamExt};
use pulselink_pattern::PulseInterval;
use pulselink_protocol::coyote::v3::encode_interval;
use realfft::RealFftPlanner;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::info;

#[derive(ValueEnum, Clone, Copy, Debug)]
pub(crate) enum Mode {
	Rhythm,
	Spatial,
}

pub(crate) struct Frame {
	pub(crate) time: Instant,
	pub(crate) channels: [Wave; 2],
	pub(crate) complete: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Wave {
	periods: [PulseInterval; 4],
	amplitudes: [u8; 4],
}

impl Wave {
	const SILENT: Self = Self {
		periods: [PulseInterval::MIN; 4],
		amplitudes: [0; 4],
	};

	pub(crate) fn v2(self, fresh: usize) -> Option<[u8; 3]> {
		let mut weights = self.amplitudes.map(u32::from);
		for weight in weights.iter_mut().take(4_usize.saturating_sub(fresh)) {
			*weight = 0;
		}
		let total: u32 = weights.iter().sum();
		let z = (total + 10) / 20;
		if z == 0 {
			return None;
		}
		let weighted: u32 = self
			.periods
			.into_iter()
			.zip(weights)
			.map(|(period, weight)| u32::from(period.get()) * weight)
			.sum();
		let period = (weighted + total / 2) / total;
		let x = (period * 225 / 1000).isqrt().clamp(1, period / 10);
		let y = period - x;
		let [lo, mid, hi, _] = (x | (y << 5) | (z << 15)).to_le_bytes();
		Some([lo, mid, hi])
	}

	pub(crate) fn v3(self) -> [u8; 8] {
		let [a, b, c, d] = self.periods.map(encode_interval);
		let [e, f, g, h] = self.amplitudes;
		[a, b, c, d, e, f, g, h]
	}
}

#[expect(clippy::cast_sign_loss)]
pub(crate) fn capture(
	scope: &veynu::Context,
	mode: Mode,
) -> Result<impl Stream<Item = Result<Frame>> + Unpin + use<>> {
	let device = cpal::default_host()
		.default_output_device()
		.context("No default playback device found")?;
	let description = device.description()?;
	let name = description.name();
	let config = device.default_output_config()?;
	let rate = config.sample_rate() as usize;
	let channels = config.channels() as usize;
	ensure!(
		rate >= 8000 && channels > 0,
		"Invalid playback device format"
	);
	info!(
		device = name,
		rate,
		channels,
		?mode,
		"Capturing system audio"
	);
	let per_second = 1000 / PULSE_INTERVAL.as_millis() as usize;
	let capacity = rate.div_ceil(per_second);
	let mut remainder = 0;
	let mut count = rate / per_second;
	let (tx, input) = mpsc::channel::<Result<_>>(3);
	let mut failure = Some(tx.clone().try_reserve_owned()?);
	let mut last_callback = Instant::now();
	let mut block = Vec::with_capacity(capacity);
	let stream = device.build_input_stream(
		config.into(),
		move |data: &[f32], _| {
			let now = Instant::now();
			if now.duration_since(last_callback) > 3 * PULSE_INTERVAL {
				block.clear();
			}
			last_callback = now;
			for frame in data.chunks_exact(channels) {
				let Some(&left) = frame.first() else { continue };
				block.push([left, frame.get(1).copied().unwrap_or(left)]);
				if block.len() == count {
					remainder = (remainder + rate) % per_second;
					count = (rate + remainder) / per_second;
					if let Ok(permit) = tx.try_reserve() {
						permit.send(Ok((
							now,
							std::mem::replace(&mut block, Vec::with_capacity(capacity)),
						)));
					} else {
						block.clear();
					}
				}
			}
		},
		move |error| {
			if error.kind() != cpal::ErrorKind::Xrun
				&& let Some(permit) = failure.take()
			{
				drop(permit.send(Err(error.into())));
			}
		},
		None,
	)?;
	stream.play()?;
	scope.effect(move || drop(stream))?;

	let n = capacity.next_power_of_two();
	let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
	let window: Vec<_> = apodize::hanning_iter(n + 1)
		.take(n)
		.map(|x| x as f32)
		.collect();
	let mut signal = fft.make_input_vec();
	let mut spectrum = fft.make_output_vec();
	let mut scratch = fft.make_scratch_vec();
	let mut previous = [vec![0.; n], vec![0.; n]];
	let mut envelopes = [0.; 2];
	let mut reference = 0.15_f32;
	let mut last = Instant::now();
	let ranges = StereoValue::symmetric(AudioPatternRange {
		amplitude: 0.0..1.0,
		frequency: 40_f32.log2()..8000_f32.log2(),
	});
	let mut waves = [Wave::SILENT; 2];
	let mut step = 0;
	let mut pattern = StereoPattern::default();
	Ok(ReceiverStream::new(input).map(move |input| {
		let (time, chunk) = input?;
		if time.duration_since(last) > 2 * PULSE_INTERVAL {
			waves.fill(Wave::SILENT);
			step = 0;
			envelopes.fill(0.);
			for buf in &mut previous {
				buf.fill(0.);
			}
		}
		last = time;

		let mut samples = [Sample::default(); 2];
		for ((buf, sample), ch) in previous.iter_mut().zip(&mut samples).zip([0, 1]) {
			buf.rotate_left(chunk.len());
			let mut power = 0.;
			for (out, frame) in buf.split_at_mut(n - chunk.len()).1.iter_mut().zip(&chunk) {
				let x = if ch == 0 { frame[0] } else { frame[1] };
				*out = if x.is_finite() { x.clamp(-1., 1.) } else { 0. };
				power = out.mul_add(*out, power);
			}
			let rms = (power / chunk.len() as f32).sqrt();
			if rms < 0.0025 {
				buf.fill(0.);
				continue;
			}
			for ((out, x), win) in signal.iter_mut().zip(buf).zip(&window) {
				*out = *x * win;
			}
			fft.process_with_scratch(&mut signal, &mut spectrum, &mut scratch)?;
			let mut energy = 0.;
			let mut bass = 0.;
			let mut centroid = 0.;
			for (bin, value) in spectrum.iter().enumerate().skip(1) {
				let hz = (bin * rate) as f32 / n as f32;
				if hz > 15000. {
					break;
				}
				let e = value.norm_sqr();
				energy += e;
				if hz < 180. {
					bass += e;
				}
				centroid = e.mul_add(hz, centroid);
			}
			if energy > 0. {
				let low = bass / energy;
				sample.amplitude = rms * low.mul_add(0.25, 1.);
				sample.frequency = centroid / energy;
			}
		}
		if matches!(mode, Mode::Rhythm) {
			let [a, b] = samples;
			let weight = (a.amplitude + b.amplitude).max(1e-9);
			samples.fill(Sample {
				frequency: a.frequency.mul_add(a.amplitude, b.frequency * b.amplitude) / weight,
				amplitude: a.amplitude.hypot(b.amplitude) * std::f32::consts::FRAC_1_SQRT_2,
			});
		}
		reference = (reference * 0.997)
			.max(0.06)
			.max(samples[0].amplitude)
			.max(samples[1].amplitude);
		for (sample, envelope) in samples.iter_mut().zip(&mut envelopes) {
			let level = sample.amplitude / reference;
			let onset = (level - *envelope).max(0.);
			*envelope = if level == 0. {
				0.
			} else {
				level.max(*envelope * 0.65)
			};
			sample.amplitude = envelope.mul_add(0.8, 0.2 * onset);
			sample.frequency = sample.frequency.max(40.).log2();
		}
		let [a, b] = samples;
		pattern.frames.push(StereoFrame { a, b });
		pattern = std::mem::take(&mut pattern).into_relative_in(&ranges).0;
		let frame = pattern.frames.pop().context("Missing pulse sample")?;
		for (wave, sample) in waves.iter_mut().zip([frame.a, frame.b]) {
			let ms = (200. * 0.05_f32.powf(sample.frequency)).round() as u16;
			wave.periods.rotate_left(1);
			wave.amplitudes.rotate_left(1);
			wave.periods[3] = PulseInterval::new(ms)?;
			wave.amplitudes[3] = (100. * sample.amplitude).round() as u8;
		}
		step = (step + 1) % 4;
		Ok(Frame {
			time,
			channels: waves,
			complete: step == 0,
		})
	}))
}
