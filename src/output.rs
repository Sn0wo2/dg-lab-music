use crate::music::{self, HOPS};
use anyhow::Result;
use dungeonctl::pattern::PULSE_INTERVAL;
use futures_util::{Stream, StreamExt as _, future::Either};
use pulselink_pattern::PulseInterval;
use pulselink_protocol::coyote::v3::encode_interval;
use std::time::Instant;
use tracing::trace;
pub(crate) struct Frame {
	pub(crate) time: Instant,
	pub(crate) channels: [Wave; 2],
	pub(crate) complete: bool,
	pub(crate) burst: Vec<Wave>,
	pub(crate) preview_only: bool,
	pub(crate) immediate: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Wave([(PulseInterval, u8); 4]);

impl Wave {
	const SILENT: Self = Self([(PulseInterval::MIN, 0); 4]);

	pub(crate) fn v2(self, fresh: usize) -> Option<[u8; 3]> {
		let mut weights = self.0.map(|(_, amp)| u32::from(amp));
		for weight in weights.iter_mut().take(4_usize.saturating_sub(fresh)) {
			*weight = 0;
		}
		let total: u32 = weights.iter().sum();
		let z = (total + 10) / 20;
		if z == 0 {
			return None;
		}
		let weighted: u32 = self
			.0
			.into_iter()
			.zip(weights)
			.map(|((period, _), weight)| u32::from(period.get()) * weight)
			.sum();
		let period = (weighted + total / 2) / total;
		let x = (period * 225 / 1000).isqrt().clamp(1, period / 10);
		let y = period - x;
		let [lo, mid, hi, _] = (x | (y << 5) | (z << 15)).to_le_bytes();
		Some([lo, mid, hi])
	}

	pub(crate) fn v3(self) -> [u8; 8] {
		let [a, b, c, d] = self.0.map(|(p, _)| encode_interval(p));
		let [e, f, g, h] = self.0.map(|(_, amp)| amp);
		[a, b, c, d, e, f, g, h]
	}
}

pub(crate) fn frames<'a>(
	args: &'a crate::Args,
	triggers: Option<&'a mut crate::input::Presses>,
	#[cfg(not(target_arch = "arm"))] mut screen: Option<crate::screen::Scope<'a>>,
) -> Result<impl Stream<Item = Result<Frame>> + Unpin + 'a> {
	let audio = if args.keys_only {
		futures_util::stream::pending().left_stream()
	} else {
		music::capture(args)?.right_stream()
	};
	let hooked = triggers.is_some();
	let clock = futures_util::stream::unfold(
		(audio, args.keys_only),
		move |(mut audio, idle)| async move {
			let delay = if idle {
				PULSE_INTERVAL
			} else {
				PULSE_INTERVAL * 2
			};
			tokio::select! {
				item = audio.next() => Some((item?, (audio, false))),
				() = tokio::time::sleep(delay), if hooked || args.visual => Some((
					Ok((Instant::now(), [(PulseInterval::MIN, 0); 2], [0.; HOPS], 0)),
					(audio, true),
				)),
			}
		},
	);
	let presses = futures_util::stream::unfold(triggers, |rx| async move {
		let rx = rx?;
		rx.changed().await.ok()?;
		let press = (*rx.borrow_and_update())?;
		Some((press, Some(rx)))
	})
	.filter(|(at, ..)| futures_util::future::ready(at.elapsed() < 2 * PULSE_INTERVAL));

	let mix = |(period, amp): (PulseInterval, u8),
	           (ms, level): (u16, u8)|
	 -> Result<(PulseInterval, u8)> {
		let accent = u32::from(level);
		if accent == 0 {
			return Ok((period, amp));
		}
		let music = u32::from(amp);
		let total = music + accent;
		let interval =
			(music * u32::from(period.get()) + accent * u32::from(ms) + total / 2) / total;
		let amplitude = music + ((100 - music) * accent + 50) / 100;
		Ok((
			PulseInterval::new(interval.try_into()?)?,
			amplitude.try_into()?,
		))
	};
	let blend = move |mut channels: [Wave; 2], points: &[(u16, u8)]| -> Result<[Wave; 2]> {
		for (_, channel) in args.outputs(channels.each_mut()) {
			for (sample, &point) in channel.0.iter_mut().zip(points) {
				*sample = mix(*sample, point)?;
			}
		}
		Ok(channels)
	};

	let mut waves = [Wave::SILENT; 2];
	let mut overlay = Vec::new().into_iter();
	let mut step = 0;
	let mut last = Instant::now();
	let mapped = futures_util::stream::select(clock.map(Either::Left), presses.map(Either::Right))
		.map(move |event| {
			let (time, mut samples, _peaks, _rate) = match event {
				Either::Left(item) => item?,
				Either::Right((time, pulse, mouse)) => {
					let mut points = pulse.samples(mouse, args.pulse_level);
					if args.keys_only || time.duration_since(last) > 2 * PULSE_INTERVAL {
						waves.fill(Wave::SILENT);
					}
					step = 0;
					last = time;
					let mut burst = Vec::new();
					if args.keys_only {
						points.resize(
							points.len().next_multiple_of(4),
							(PulseInterval::MIN.get(), 0),
						);

						for chunk in points.chunks(4) {
							let mut wave = Wave::SILENT;
							for (sample, &(ms, level)) in wave.0.iter_mut().zip(chunk) {
								*sample = (PulseInterval::new(ms)?, level);
							}
							burst.push(wave);
						}
					}
					overlay = points.into_iter();
					return Ok(Frame {
						time,
						channels: if args.keys_only {
							waves
						} else {
							blend(waves, overlay.as_slice())?
						},
						complete: !args.keys_only,
						burst,
						preview_only: false,
						immediate: true,
					});
				}
			};
			if time.duration_since(last) > 2 * PULSE_INTERVAL {
				waves.fill(Wave::SILENT);
				overlay = Vec::new().into_iter();
				step = 0;
			}
			last = time;
			let preview_only = args.keys_only && overlay.len() != 0;
			if preview_only && let Some((ms, amp)) = overlay.next() {
				samples.fill((PulseInterval::new(ms)?, amp));
			}
			if args.channel.is_some() {
				let [(beat, a), (lead, b)] = samples;
				samples.fill((PulseInterval::MIN, 0));
				for (_, sample) in args.outputs(samples.each_mut()) {
					*sample = (if b > 0 { lead } else { beat }, a.max(b));
				}
			}
			for (wave, sample) in waves.iter_mut().zip(samples) {
				wave.0.rotate_left(1);
				wave.0[3] = sample;
			}
			if !preview_only && let Some(point) = overlay.next() {
				for (_, sample) in args.outputs(samples.each_mut()) {
					*sample = mix(*sample, point)?;
				}
			}
			trace!(
				period_ms = ?samples.map(|(period,_)|period.get()),
				amplitude = ?samples.map(|(_,amp)|amp),
				"Output samples"
			);
			#[cfg(not(target_arch = "arm"))]
			if let Some(view) = &mut screen {
				view.update(samples, _peaks, _rate)?;
			}
			step = (step + 1) % 4;
			let channels = if preview_only || overlay.len() == 0 {
				waves
			} else {
				blend(waves, overlay.as_slice())?
			};
			if preview_only && overlay.len() == 0 {
				waves.fill(Wave::SILENT);
			}
			Ok(Frame {
				time,
				channels,
				complete: step == 0,
				burst: Vec::new(),
				preview_only,
				immediate: false,
			})
		});
	Ok(Box::pin(mapped))
}
