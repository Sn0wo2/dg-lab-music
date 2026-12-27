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
use realfft::RealFftPlanner;
use resonant_analysis::{LoudnessAnalyser, pitch::YinEstimator, spectral::spectral_centroid};
use resonant_core::window;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, info, trace};

pub(crate) const HOPS: usize = 10;

#[derive(ValueEnum, Clone, Copy, Debug)]
pub(crate) enum Mode {
	Guitar,
	Piano,
	Vocal,
	Layered,
	Rhythm,
	Spatial,
}

#[expect(clippy::cast_sign_loss)]
pub(crate) fn capture(
	args: &crate::Args,
) -> Result<
	impl Stream<Item = Result<(Instant, [(PulseInterval, u8); 2], [f32; HOPS], usize)>> + Unpin + use<>,
> {
	let mode = match (args.channel, args.mode) {
		(Some(_), Mode::Spatial) => Mode::Rhythm,
		(_, mode) => mode,
	};
	let (mic, density) = (args.mic, args.density);
	#[cfg(target_os = "linux")]
	let host = cpal::host_from_id(cpal::HostId::PulseAudio)
		.context("Connect to PulseAudio or PipeWire (pipewire-pulse)")?;
	#[cfg(not(target_os = "linux"))]
	let host = cpal::default_host();
	let device = if mic {
		host.default_input_device()
			.context("No default microphone found")?
	} else {
		host.default_output_device()
			.context("No default playback device found")?
	};
	#[cfg(target_os = "linux")]
	let device = if mic {
		device
	} else {
		let monitor = format!("{}.monitor", device.id()?.id());
		host.input_devices()?
			.find(|d| d.id().is_ok_and(|id| id.id() == monitor))
			.context("Default playback monitor unavailable")?
	};
	let config = if mic || cfg!(target_os = "linux") {
		device.default_input_config()?
	} else {
		device.default_output_config()?
	};
	let description = device.description()?;
	let name = description.name();
	let rate = config.sample_rate() as usize;
	let channels = config.channels() as usize;
	ensure!(rate >= 8000 && channels > 0, "Invalid audio device format");
	info!(device = name, rate, channels, ?mode, mic, "Capturing audio");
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

	let n = capacity.next_power_of_two()
		* if matches!(mode, Mode::Guitar | Mode::Vocal | Mode::Piano) {
			2
		} else {
			1
		};
	let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
	let loudness = LoudnessAnalyser::new();
	let mut hann = vec![1_f32; n + 1];
	window::hann(&mut hann);
	hann.truncate(n);
	let mut signal = fft.make_input_vec();
	let mut spectrum = fft.make_output_vec();
	let mut scratch = fft.make_scratch_vec();
	let mut previous = [vec![0.; n], vec![0.; n]];
	let frequencies: Vec<_> = (1..spectrum.len())
		.map(|i| (i * rate) as f32 / n as f32)
		.take_while(|&hz| hz <= 15_000.)
		.collect();
	let [bass, treble] = [180., 2500.].map(|edge| frequencies.partition_point(|&hz| hz < edge));
	let ranges_hz = [0..bass, bass..treble, treble..frequencies.len()];
	debug!(
		fft_size = n,
		block_samples = capacity,
		hop_ms = PULSE_INTERVAL.as_secs_f32() * 1000. / HOPS as f32,
		density,
		pulse_ms = PULSE_INTERVAL.as_millis(),
		bass_hz = 180,
		treble_hz = 2500,
		"Audio analyzer ready"
	);
	let mut powers = vec![0.; frequencies.len()];
	let mut histories = [[(0_f32, 0_f32); 3]; 2];
	let mut references = [0.15_f32; 2];
	let layered = !matches!(mode, Mode::Rhythm | Mode::Spatial);
	let (floor, ceiling) = match mode {
		Mode::Guitar => (75., 1350.),
		Mode::Vocal => (75., 1050.),
		Mode::Piano => (40., 4200.),
		_ => (165., 1800.),
	};
	let [low, high] = [floor, ceiling].map(|f| frequencies.partition_point(|&hz| hz < f));
	let inverse = RealFftPlanner::new().plan_fft_inverse(1024);
	let mut tonal = inverse.make_input_vec();
	let mut melody = inverse.make_output_vec();
	let mut inverse_scratch = inverse.make_scratch_vec();
	let yin = YinEstimator::new(melody.len() as f32 * rate as f32 / n as f32)
		.with_frequency_range(floor, ceiling);
	let mut previous_lead = 0_f32;
	let mut last = Instant::now();
	let ranges = StereoValue::symmetric(AudioPatternRange {
		amplitude: 0.0..1.0,
		frequency: 40_f32.log2()..8000_f32.log2(),
	});

	let mut pattern = StereoPattern::default();
	Ok(ReceiverStream::new(input).map(move |input| {
		let _stream = &stream;
		let (time, chunk) = input?;
		if time.duration_since(last) > 2 * PULSE_INTERVAL {
			previous_lead = 0.;
			histories.fill([(0., 0.); 3]);
			for buf in &mut previous {
				buf.fill(0.);
			}
		}
		last = time;

		let mut bands = [[(0_f32, 0_f32); 3]; 2];
		let mut peaks = [0_f32; HOPS];
		let mut lead_power = 0.;
		let mut peak_hz = 0.;
		for ((buf, side), ch) in previous.iter_mut().zip(&mut bands).zip([0, 1]) {
			powers.fill(0.);
			let mut rms = 0_f32;
			for (i, peak) in peaks.iter_mut().enumerate() {
				let hop = chunk
					.get(i * chunk.len() / HOPS..(i + 1) * chunk.len() / HOPS)
					.context("Invalid audio hop")?;
				buf.rotate_left(hop.len());
				let tail = buf.split_at_mut(n - hop.len()).1;
				for (out, frame) in tail.iter_mut().zip(hop) {
					let x = if ch == 0 { frame[0] } else { frame[1] };
					*out = if x.is_finite() { x.clamp(-1., 1.) } else { 0. };
					*peak = peak.max(out.abs());
				}
				rms = rms.max(loudness.rms(tail));
				if rms < 0.0025 {
					continue;
				}
				signal.copy_from_slice(buf);
				window::apply(&mut signal, &hann);
				fft.process_with_scratch(&mut signal, &mut spectrum, &mut scratch)?;
				for (out, value) in powers.iter_mut().zip(spectrum.iter().skip(1)) {
					*out += value.norm_sqr();
				}
			}
			if rms < 0.0025 {
				buf.fill(0.);
				continue;
			}
			let total: f32 = powers.iter().sum();
			if total <= f32::EPSILON {
				continue;
			}
			for ((energy, moment), range) in side.iter_mut().zip(&ranges_hz) {
				let bins = powers.get(range.clone()).context("Invalid FFT band")?;
				let hz = frequencies
					.get(range.clone())
					.context("Invalid frequency band")?;
				*energy = rms.powi(2) * (bins.iter().sum::<f32>() / total);
				let centroid = spectral_centroid(bins, hz).map_err(|e| anyhow::anyhow!("{e}"))?;
				*moment = *energy * centroid.max(40.).log2();
			}
			if layered
				&& let Some((&power, &hz)) = powers
					.iter()
					.zip(&frequencies)
					.skip(low)
					.take(high - low)
					.max_by(|a, b| a.0.total_cmp(b.0))
			{
				let strength = rms.powi(2) * power / total;
				if strength > lead_power {
					lead_power = strength;
					peak_hz = hz;
					tonal.fill(realfft::num_complex::Complex::default());
					let band = low + 1..=high;
					tonal
						.get_mut(band.clone())
						.context("Invalid pitch band")?
						.copy_from_slice(spectrum.get(band).context("Missing pitch bins")?);
				}
			}
		}
		if !matches!(mode, Mode::Spatial) {
			let [left, right] = &mut bands;
			for (l, r) in left.iter_mut().zip(right) {
				*l = (l.0.midpoint(r.0), l.1.midpoint(r.1));
				*r = *l;
			}
		}
		let mut samples = [Sample::default(); 2];
		let mut bass_share = [0_f32; 2];
		let mut lead_hz = 0.;
		for (ch, (((side, history), sample), bass)) in bands
			.into_iter()
			.zip(&mut histories)
			.zip(&mut samples)
			.zip(&mut bass_share)
			.enumerate()
		{
			if layered && ch == 1 {
				let level = lead_power.sqrt();
				let attack = (level - previous_lead).max(0.);
				previous_lead = level;
				if lead_power > 0.000_004 {
					inverse.process_with_scratch(&mut tonal, &mut melody, &mut inverse_scratch)?;
					let estimate = yin.estimate(&melody).map_err(|e| anyhow::anyhow!("{e}"))?;
					lead_hz = estimate
						.frequency_hz
						.filter(|&hz| hz >= floor && hz <= ceiling)
						.unwrap_or(peak_hz);
					sample.frequency = (lead_hz / floor).log(ceiling / floor).mul_add(6., 6.);
					sample.amplitude = match mode {
						Mode::Piano => 2.5_f32.mul_add(attack, 1.4 * level),
						Mode::Vocal => level * (1.25 + estimate.confidence),
						_ => level * 2.,
					};
				}
				continue;
			}
			let mut power = 0.;
			let mut pitch = 0.;
			for (band, ((energy, moment), (last_level, accent))) in
				side.into_iter().zip(history).enumerate()
			{
				let level = energy.sqrt();
				let rise = (level - *last_level).max(0.);
				*last_level = level;
				if level < 0.001 {
					*accent = 0.;
					continue;
				}
				let (decay, sweep) = match band {
					0 => (0.86, 1.1),
					1 => (0.67, 0.7),
					_ => (0.45, 0.35),
				};
				*accent = rise.max(*accent * decay);
				let attack = (*accent / level).min(1.);
				let gain = if layered && band != 0 {
					0.85 * attack
				} else {
					attack.mul_add(0.45, 0.55)
				};
				let mut weight = energy * gain * gain;
				if band == 0 {
					weight *= 1.35_f32.powi(2);
					*bass = weight;
				}
				power += weight;
				pitch = weight.mul_add(attack.mul_add(sweep, moment / energy), pitch);
			}
			if power > 0. {
				*bass /= power;
				sample.frequency = (-0.55_f32).mul_add(*bass, pitch / power);
				sample.amplitude = power.sqrt();
			}
		}
		let common = samples[0].amplitude.max(samples[1].amplitude);
		for ((sample, bass), reference) in samples.iter_mut().zip(bass_share).zip(&mut references) {
			*reference =
				(*reference * 0.997)
					.max(0.06)
					.max(if layered { sample.amplitude } else { common });
			let level = sample.amplitude / *reference;
			sample.amplitude = (bass.mul_add(0.3, 0.5) * level).mul_add(1. - level, level);
		}
		let [a, b] = samples;
		pattern.frames.push(StereoFrame { a, b });
		pattern = std::mem::take(&mut pattern).into_relative_in(&ranges).0;
		let frame = pattern.frames.pop().context("Missing pulse sample")?;
		let mut samples = [(PulseInterval::MIN, 0); 2];
		for (out, sample) in samples.iter_mut().zip([frame.a, frame.b]) {
			let ms = (200. * 0.05_f32.powf(sample.frequency) * (100. / f32::from(density))).round()
				as u16;
			*out = (
				PulseInterval::new(ms.max(PulseInterval::MIN.get()))?,
				(100. * sample.amplitude).round() as u8,
			);
		}
		trace!(
			lead_hz,
			age_us = time.elapsed().as_micros(),
			bands_a = ?bands[0].map(|(power, _)| (power.sqrt() * 1000.).round()),
			bands_b = ?bands[1].map(|(power, _)| (power.sqrt() * 1000.).round()),
			bass_pct = ?bass_share.map(|v| (100. * v).round()),
			"Audio analysis (low/mid/high RMS x1000)"
		);
		Ok((time, samples, peaks, rate))
	}))
}
