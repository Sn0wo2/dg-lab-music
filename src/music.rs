use std::time::Instant;

use anyhow::{Context as _, Result, ensure};
use clap::ValueEnum;
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use dasp_signal::Signal as _;
use dungeonctl::{
	core::StereoValue,
	pattern::{AudioPatternRange, PULSE_INTERVAL, Sample, StereoFrame, StereoPattern},
};
use futures_util::{Stream, StreamExt as _};
use pitch_detection::detector::{PitchDetector as _, mcleod::McLeodDetector};
use pulselink_pattern::{PulseIntensity, PulseInterval};
use resonant_analysis::{LoudnessAnalyser, onset::OnsetDetector};
use spectrum_analyzer::{FrequencyLimit, samples_fft_to_spectrum, windows::hann_window};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, info, trace};

// 每块分成 10 段，分别记录峰值，避免漏掉短促的鼓点。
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

#[derive(ValueEnum, Clone, Copy, Debug)]
pub(crate) enum Waveform {
	Direct,
	Sine,
	Triangle,
	Square,
	Rise,
	Fall,
	Ripple,
	Alternate,
	Noise,
}

// 采集音频 → 分析节奏和音高 → 生成 A、B 两路脉冲。
// 每块返回采集时间、两路（间隔、强度）、分段峰值和采样率。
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
	let sample_rate = config.sample_rate();
	let rate = usize::try_from(sample_rate)?;
	#[expect(clippy::cast_precision_loss)]
	let rate_hz = sample_rate as f32;
	let channels = config.channels() as usize;
	ensure!(rate >= 8000 && channels > 0, "Invalid audio device format");
	info!(
		device = description.name(),
		rate,
		channels,
		?mode,
		mic,
		"Capturing audio"
	);

	// 每个脉冲周期收集一块音频。
	let per_second = 1000 / usize::try_from(PULSE_INTERVAL.as_millis())?;
	// 每块帧数 = 采样率 ÷ 每秒块数。容量向上取整，实际帧数按余数调整。
	let capacity = rate.div_ceil(per_second);
	let mut remainder = 0;
	let mut count = rate / per_second;

	let (tx, input) = mpsc::channel::<Result<_>>(3);
	// 预留一个错误通知的位置，音频排满也能报错。
	let mut failure = Some(tx.clone().try_reserve_owned()?);
	let mut last_callback = Instant::now();
	let mut block = Vec::with_capacity(capacity);
	let stream = device.build_input_stream(
		config.into(),
		move |data: &[f32], _| {
			let now = Instant::now();
			// 停顿超过 3 个周期就丢掉半块，避免拼接不连续的音频。
			if now.duration_since(last_callback) > 3 * PULSE_INTERVAL {
				block.clear();
			}
			last_callback = now;
			for frame in data.chunks_exact(channels) {
				let Some(&left) = frame.first() else { continue };
				// 单声道没有右声道，直接复制左声道。
				block.push([left, frame.get(1).copied().unwrap_or(left)]);
				if block.len() == count {
					// 累积除不尽的余数，够一帧时补上。
					remainder = (remainder + rate) % per_second;
					count = (rate + remainder) / per_second;
					// 队列满就丢掉这块，采集回调不能等分析结束。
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

	let waveform = args.waveform;
	let oscillator = || {
		dasp_signal::rate(PULSE_INTERVAL.as_secs_f64().recip()).const_hz(f64::from(args.wave_rate))
	};
	let mut sine = oscillator().sine();
	let mut saw = oscillator().saw();
	let mut square = oscillator().square();
	let mut noise = oscillator().noise_simplex();

	let layered = !matches!(mode, Mode::Rhythm | Mode::Spatial);
	// 至少保留两个周期，才能识别音域下限的音符。
	let (floor, ceiling) = match mode {
		Mode::Guitar => (75_u16, 1350_f32),
		Mode::Vocal => (75, 1050.),
		Mode::Piano => (40, 4200.),
		_ => (165, 1800.),
	};
	let size = (2 * capacity)
		.max((2 * rate).div_ceil(usize::from(floor)))
		.next_power_of_two();
	ensure!(size <= 32768, "Sample rate exceeds FFT size limit");
	let floor = f32::from(floor);
	let mut history = [vec![0.; size], vec![0.; size]];
	let mut pitch = layered.then(|| McLeodDetector::new(size, size / 2));
	let loudness = LoudnessAnalyser::new();
	// 短窗找鼓点，长窗分辨音高。
	let window = capacity.next_power_of_two() / 2;
	let hop = window / 4;
	let window_samples = f32::from(u16::try_from(window)?);
	let detector = OnsetDetector::new(rate_hz)
		.with_window_size(window)
		.with_hop_size(hop);
	let mut last = Instant::now();
	let mut reference = 0.15_f32;
	// 峰值约 6 秒衰减一半。
	let decay = 0.5_f32.powf(PULSE_INTERVAL.as_secs_f32() / 6.);
	let range = AudioPatternRange {
		amplitude: 0.0..1.0,
		frequency: 40_f32.log2()..8000_f32.log2(),
	};
	let mut ranges = StereoValue::symmetric(range);
	if layered {
		ranges.b.frequency = floor.log2()..ceiling.log2();
	}
	let mut pattern = StereoPattern::default();
	debug!(
		size,
		window,
		hop,
		density,
		?waveform,
		"Audio analyzer ready"
	);

	Ok(ReceiverStream::new(input).map(move |input| {
		// 持有采集流，直到接收端退出。
		let _stream = &stream;
		let (time, chunk) = input?;
		let mut peaks = [0_f32; HOPS];
		let mut samples = [Sample::default(); 2];
		let mut lead = Sample::default();
		let mut peak_rms = 0_f32;
		for ((buf, sample), ch) in history.iter_mut().zip(&mut samples).zip([0, 1]) {
			if time.duration_since(last) > 2 * PULSE_INTERVAL {
				buf.fill(0.);
			}
			buf.rotate_left(chunk.len());
			let tail = buf.split_at_mut(size - chunk.len()).1;
			for (out, frame) in tail.iter_mut().zip(&chunk) {
				let x = if ch == 0 { frame[0] } else { frame[1] };
				*out = if x.is_finite() { x.clamp(-1., 1.) } else { 0. };
			}
			for (i, peak) in peaks.iter_mut().enumerate() {
				let part = tail
					.get(i * tail.len() / HOPS..(i + 1) * tail.len() / HOPS)
					.context("Invalid audio hop")?;
				*peak = peak.max(loudness.peak(part));
			}
			let rms = loudness.rms(tail);
			peak_rms = peak_rms.max(rms);
			if rms < 0.0025 {
				continue;
			}

			// 只取本块刚能确认的起音，避免重复触发同一个鼓点。
			let onset = detector
				.detect(buf)
				.map_err(|e| anyhow::anyhow!("{e}"))?
				.iter()
				.any(|event| {
					// 忽略稳态长音的微小频谱波动。
					event.sample_index + window + hop > size - chunk.len()
						&& event.strength > window_samples * rms * 0.1
				});
			let spectrum = samples_fft_to_spectrum(
				&hann_window(buf),
				sample_rate,
				FrequencyLimit::range(40., 8000_f32.min(rate_hz / 2.)),
				None,
			)?;
			let dominant = spectrum.max().0.val();
			sample.frequency = dominant.log2();
			sample.amplitude = if onset { rms } else { rms / 2. };

			if let Some(pitch) = &mut pitch {
				// 从两边选更清晰响亮的主音，识别失败时用音域内最强的频率。
				let note = pitch
					.get_pitch(buf, rate, 0., 0.7)
					.filter(|p| (floor..=ceiling).contains(&p.frequency));
				let fallback = || {
					spectrum
						.data()
						.iter()
						.filter(|(hz, _)| (floor..=ceiling).contains(&hz.val()))
						.max_by_key(|(_, level)| *level)
						.map(|(hz, _)| hz.val())
				};
				let Some(hz) = note.as_ref().map(|p| p.frequency).or_else(fallback) else {
					continue;
				};
				let clarity = note.map_or(0.5, |p| p.clarity.clamp(0., 1.));
				let amplitude = match mode {
					Mode::Piano if onset => rms,
					Mode::Vocal => rms * clarity.powi(2),
					_ => rms * clarity,
				};
				if amplitude > lead.amplitude {
					lead = Sample {
						amplitude,
						frequency: hz.log2(),
					};
				}
			}
		}
		last = time;
		if !matches!(mode, Mode::Spatial) {
			let rhythm = if samples[0].amplitude >= samples[1].amplitude {
				samples[0]
			} else {
				samples[1]
			};
			samples = [rhythm, if layered { lead } else { rhythm }];
		}

		// 波形只衰减音乐强度。左右交替时，两路使用互补的包络。
		#[expect(clippy::cast_possible_truncation)]
		let envelope = match waveform {
			Waveform::Direct => 1.,
			Waveform::Sine | Waveform::Alternate => 1_f64.midpoint(sine.next()),
			Waveform::Square => 1_f64.midpoint(square.next()),
			Waveform::Fall => 1_f64.midpoint(saw.next()),
			Waveform::Rise => 1_f64.midpoint(-saw.next()),
			Waveform::Triangle => 1. - saw.next().abs(),
			Waveform::Ripple => sine.next().powi(2),
			Waveform::Noise => 1_f64.midpoint(noise.next()),
		}
		.clamp(0., 1.) as f32;
		let [mut a, mut b] = samples;
		// 参照峰值缓慢回落，保留两路的相对响度。
		reference = (reference * decay).max(0.06).max(peak_rms);
		a.amplitude *= envelope / reference;
		b.amplitude *= if matches!(waveform, Waveform::Alternate) {
			1. - envelope
		} else {
			envelope
		} / reference;
		pattern.frames.push(StereoFrame { a, b });
		pattern = std::mem::take(&mut pattern).into_relative_in(&ranges).0;
		let frame = pattern.frames.pop().context("Missing pulse sample")?;
		let mut output = [(PulseInterval::MIN, 0); 2];
		for (out, sample) in output.iter_mut().zip([frame.a, frame.b]) {
			// 音域映射到 5～100 Hz，密度调高时仍受设备上限约束。
			let max_hz = PulseInterval::MIN.to_hz();
			let hz =
				5. * (max_hz / 5.).powf(f64::from(sample.frequency)) * f64::from(density) / 100.;
			#[expect(clippy::cast_possible_truncation)]
			let intensity = (100. * sample.amplitude).round() as u8;
			*out = (
				PulseInterval::from_hz(hz.min(max_hz))?,
				PulseIntensity::new(intensity)?.get(),
			);
		}
		trace!(?output, age_us = time.elapsed().as_micros(), "Audio pulses");
		Ok((time, output, peaks, rate))
	}))
}
