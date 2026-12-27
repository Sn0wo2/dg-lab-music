use std::{collections::VecDeque, time::Instant};

use crate::{Args, music::HOPS};
use acta::BufferedWriter;
use opentui::{
	host::{Host, HostOptions},
	input::Event,
	layout::LayoutProperty,
	native::{Node, NodeKind, TextOptions, WrapMode},
	style::{Color, Span, Style},
};
use pulselink_pattern::PulseInterval;
use tokio::sync::Notify;

const POINTS: usize = 100;
const PAPER: Color = Color::rgb(250, 249, 245);
const SAGE: Color = Color::rgb(138, 171, 147);
const TEAL: Color = Color::rgb(57, 197, 187);

pub(crate) struct Scope<'a> {
	terminal: Option<(Node, Node, Host)>,
	quit: &'a Notify,
	args: &'a Args,
	buffer: BufferedWriter,
	logs: VecDeque<String>,
	history: VecDeque<([(u16, u8); 2], [f32; HOPS])>,
	tick: usize,
	details: bool,
	footer: String,
	warning: String,
	rate: usize,
	title: String,
}

impl<'a> Scope<'a> {
	pub(crate) fn new(buffer: BufferedWriter, args: &'a Args, quit: &'a Notify) -> Self {
		let route = if args.preview {
			"Preview"
		} else if args.relay.is_some() {
			"Relay"
		} else {
			"LAN"
		};
		let source = if args.keys_only {
			"Input".to_owned()
		} else {
			let device = if args.mic { "Mic" } else { "Loopback" };
			format!("{device}  /  {:?}", args.mode)
		};
		let hook = match (args.keyboard, args.mouse) {
			(Some(_), Some(_)) => "Keys + mouse",
			(Some(_), _) => "Keys",
			(_, Some(_)) => "Mouse",
			_ if !args.bind.is_empty() => "Bound keys",
			_ => "",
		};
		Self {
			terminal: None,
			quit,
			args,
			buffer,
			logs: VecDeque::with_capacity(64),
			history: VecDeque::with_capacity(POINTS),
			tick: 0,
			rate: 0,
			details: tracing::enabled!(tracing::Level::DEBUG),
			title: format!("{route}  /  {source}"),
			footer: if hook.is_empty() {
				"Ctrl+C  Stop".into()
			} else {
				format!("Ctrl+C  Stop      {hook}")
			},
			warning: String::new(),
		}
	}

	pub(crate) fn update(
		&mut self,
		samples: [(PulseInterval, u8); 2],
		peaks: [f32; HOPS],
		rate: usize,
	) -> anyhow::Result<()> {
		let point = samples.map(|(interval, amp)| (interval.get(), amp));
		if self.history.len() == POINTS {
			self.history.pop_front();
		}
		self.history.push_back((point, peaks));
		self.tick = (self.tick + 1) % POINTS;
		if rate > 0 {
			self.rate = rate;
		}
		let (surface, _, host) = match &mut self.terminal {
			Some(t) => t,
			None => {
				let host = Host::start(HostOptions::default())?;
				let root = Node::new(host.session(), NodeKind::Root, 1)?;
				let surface = Node::new(host.session(), NodeKind::Text, 2)?;
				surface.set_layout(LayoutProperty::FlexGrow(1.))?;
				surface.insert_into(&root, 0)?;
				surface.set_text_options(&TextOptions {
					wrap: WrapMode::None,
					truncate: true,
					..Default::default()
				})?;
				self.terminal.insert((surface, root, host))
			}
		};
		let mut events = Vec::new();
		host.poll(Some(Instant::now()), &mut events)?;
		for event in events {
			if matches!(event, Event::Terminate)
				|| matches!(&event,Event::Key(key) if key.matches("ctrl+c"))
			{
				self.quit.notify_one();
				return Ok(());
			}
		}
		if !host.can_render()? {
			return Ok(());
		}
		for event in String::from_utf8_lossy(&self.buffer.drain(crate::utils::LOG_CAPACITY)).lines()
		{
			if self.details {
				if self.logs.len() == 64 {
					self.logs.pop_front();
				}
				self.logs.push_back(event.to_owned());
			} else if event.contains("WARN") || event.contains("ERROR") {
				event.clone_into(&mut self.warning);
			}
		}
		let (cols, rows) = host.size();
		let (width, height) = (usize::from(cols).saturating_sub(2), usize::from(rows));
		if width < 2 || height < 5 {
			return Ok(());
		}
		let text = Style::new().fg(PAPER);
		let accent = text.fg(TEAL).bold();
		let muted = text.fg(SAGE);
		let details = self.details && height >= 18;
		let logs = if details {
			if height >= 32 { 5 } else { 3 }
		} else {
			0
		};
		let outputs = self.args.outputs(crate::utils::LABELS);
		let count = self.args.output_count();
		let audio = if details && !self.args.keys_only && height >= 21 {
			5
		} else {
			0
		};
		let gap = usize::from(height >= 12);
		let footer = usize::from(height >= 6);
		let available = height - 1 - footer - logs - usize::from(details) - audio;
		let track = (available / count - gap).min(10);
		let margin = (available - (track + gap) * count) / 2;
		let width = width
			.saturating_sub(if width >= 40 { 6 } else { 0 })
			.min(108);
		let pad = " ".repeat((usize::from(cols) - width) / 2);
		let mut spans = vec![
			Span::styled(format!("{}{pad}DG-LAB    ", "\n".repeat(margin)), accent),
			Span::styled(self.title.as_str(), text),
		];
		let pixels = width * 2;
		let mut levels = vec![0_f32; pixels];

		let end = (POINTS + self.tick) * pixels / POINTS;
		let outputs = outputs.map(|(i, name)| (Some(i), name));
		for (index, name) in std::iter::once((None, "Audio peaks")).chain(outputs) {
			let panel = if index.is_some() { track } else { audio };
			if panel == 0 {
				continue;
			}
			levels.fill(0.);

			for (age, (pair, peaks)) in self.history.iter().rev().enumerate() {
				let start = POINTS + self.tick - age - 1;
				let x0 = start * pixels / POINTS + pixels - end;
				let x1 = ((start + 1) * pixels / POINTS + pixels - end).max(x0 + 1);
				if let Some(&(_, v)) = index.and_then(|i| pair.get(i)) {
					for level in levels.iter_mut().take(x1).skip(x0) {
						*level = level.max(f32::from(v) / 100.);
					}
				} else {
					for (i, level) in levels.iter_mut().take(x1).skip(x0).enumerate() {
						let n = x1 - x0;
						*level = level.max(
							peaks
								.get(i * HOPS / n..((i + 1) * HOPS).div_ceil(n))
								.unwrap_or_default()
								.iter()
								.copied()
								.fold(0., f32::max)
								.sqrt(),
						);
					}
				}
			}
			if index.is_some() && gap > 0 {
				spans.push(Span::raw("\n"));
			}
			spans.push(Span::styled(format!("\n{pad}{name}   "), accent));
			spans.push(Span::styled(
				if let Some(&(period, amp)) = index.and_then(|i| point.get(i)) {
					if details {
						format!(
							"{amp:>3}%   {period:>3} ms   {:5.1} Hz",
							1000. / f64::from(period)
						)
					} else if amp == 0 {
						format!("{amp:>3}%     —")
					} else {
						format!("{amp:>3}%    {:5.1} Hz", 1000. / f64::from(period))
					}
				} else {
					format!("{} Hz", self.rate)
				},
				muted,
			));
			if panel < 2 {
				continue;
			}
			let top = (panel - 1) * 4 - 1;
			let mut previous = None;
			let mut paths = Vec::with_capacity(pixels);
			for (x, &value) in levels.iter().enumerate() {
				let left = levels.get(x.wrapping_sub(1)).copied().unwrap_or(value);
				let right = levels.get(x + 1).copied().unwrap_or(value);
				let level = (value.mul_add(2., left) + right) * 0.25;
				#[expect(clippy::cast_sign_loss)]
				let y = top - (level.clamp(0., 1.) * top as f32).round() as usize;
				let last = previous.replace(y).unwrap_or(y);
				paths.push(last.min(y)..=last.max(y));
			}
			let ink = match index {
				Some(0) => TEAL,
				Some(_) => PAPER,
				None => SAGE,
			};
			for row in 0..panel - 1 {
				let mut line = format!("\n{pad}");
				for pair in paths.as_chunks::<2>().0 {
					let mut dots = 0;
					for (path, bits) in pair.iter().zip([[1, 2, 4, 64], [8, 16, 32, 128]]) {
						for (dy, bit) in bits.into_iter().enumerate() {
							if path.contains(&(row * 4 + dy)) {
								dots |= bit;
							}
						}
					}
					line.push(if dots == 0 {
						' '
					} else {
						char::from_u32(0x2800 + dots).unwrap_or(' ')
					});
				}
				spans.push(Span::styled(line, text.fg(ink)));
			}
		}
		if logs > 0 {
			spans.push(Span::styled(format!("\n{pad}Events"), accent));
			for line in self.logs.iter().skip(self.logs.len().saturating_sub(logs)) {
				spans.push(Span::styled(format!("\n{pad}{line}"), text));
			}
		}
		if footer > 0 {
			let used = margin
				+ 1
				+ audio
				+ (track + gap) * count
				+ usize::from(details)
				+ logs.min(self.logs.len());
			spans.push(Span::raw("\n".repeat(height.saturating_sub(used).min(2))));
			spans.push(Span::styled(format!("{pad}{}", self.footer), muted));
			if !self.warning.is_empty() {
				spans.push(Span::styled(
					format!("    {}", self.warning),
					text.fg(Color::rgb(231, 180, 98)),
				));
			}
		}
		surface.set_spans(&spans)?;
		host.present(host.session().paint(Color::TRANSPARENT, false, 0)?)?;
		Ok(())
	}
}

impl Drop for Scope<'_> {
	fn drop(&mut self) {
		if let Some((surface, root, host)) = self.terminal.take() {
			drop((surface, root));
			drop(host.shutdown());
		}
	}
}
