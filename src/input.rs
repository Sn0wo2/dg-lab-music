use std::{
	collections::{HashMap, HashSet},
	str::FromStr,
	sync::Mutex,
	time::Instant,
};

use anyhow::{Result, ensure};
use clap::ValueEnum;
use inputs::{
	Button, Event, EventDisposition, EventKind, EventKinds, GrabMode, Listener, PhysicalKey,
	PressState,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Trigger {
	Key(PhysicalKey),
	Mouse(Button),
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Pulse {
	Random,
	Tap,
	Double,
	Rise,
}

impl Pulse {
	pub(crate) fn samples(self, mouse: bool, peak: u8) -> Vec<(u16, u8)> {
		let mut points: Vec<(u16, u8)> = match self {
			Self::Random if mouse => {
				let base = rand::random_range(38..=70);
				let echo = rand::random_range(22..=45);
				vec![
					(base, 100),
					(base - 6, rand::random_range(80..=98)),
					(base - 12, 65),
					(base, 25),
					(echo, rand::random_range(76..=100)),
					(echo + 8, 72),
					(echo + 16, 48),
					(echo + 26, 20),
				]
			}
			Self::Random => {
				let base = rand::random_range(20..=39);
				let sweep = rand::random_range(4..=13);
				vec![
					(base, 100),
					(base + sweep, rand::random_range(80..=98)),
					(base + 2 * sweep, rand::random_range(48..=78)),
					(base + 3 * sweep, rand::random_range(20..=42)),
				]
			}
			Self::Tap => vec![(28, 100), (36, 75), (48, 45), (60, 20)],
			Self::Double => vec![
				(30, 100),
				(38, 60),
				(45, 25),
				(50, 0),
				(50, 0),
				(30, 100),
				(38, 60),
				(45, 25),
			],
			Self::Rise => vec![
				(90, 15),
				(80, 25),
				(70, 40),
				(60, 55),
				(50, 70),
				(40, 85),
				(30, 100),
				(35, 75),
				(45, 50),
				(60, 25),
			],
		};
		for (_, level) in &mut points {
			*level = ((u16::from(*level) * u16::from(peak) + 50) / 100) as u8;
		}
		points
	}
}

#[derive(Clone, Copy)]
pub(crate) struct Binding(Trigger, Pulse);

impl FromStr for Binding {
	type Err = anyhow::Error;
	fn from_str(value: &str) -> Result<Self> {
		let (name, pulse) = value
			.split_once('=')
			.ok_or_else(|| anyhow::anyhow!("Use F8=tap or MouseLeft=double"))?;
		let trigger = if let Some(button) = name.strip_prefix("Mouse") {
			Trigger::Mouse(serde_json::from_value(button.into()).map_err(|_| {
				anyhow::anyhow!(
					"Expected MouseLeft, MouseRight, MouseMiddle, MouseBack or MouseForward"
				)
			})?)
		} else {
			Trigger::Key(PhysicalKey::Code(
				serde_json::from_value(name.into()).map_err(|_| {
					anyhow::anyhow!("Expected a physical key such as F8, Space, KeyA or Digit1")
				})?,
			))
		};
		Ok(Self(
			trigger,
			<Pulse as ValueEnum>::from_str(pulse, true).map_err(anyhow::Error::msg)?,
		))
	}
}

pub(crate) type Presses = tokio::sync::watch::Receiver<Option<(Instant, Pulse, bool)>>;

pub(crate) fn listen(args: &crate::Args) -> Result<Option<(Listener, Presses)>> {
	let mut keys = HashMap::new();
	let mut kinds = EventKinds::NONE;
	let (keyboard, mouse) = (args.keyboard, args.mouse);
	if keyboard.is_some() {
		kinds = kinds.union(EventKinds::KEY);
	}
	if mouse.is_some() {
		kinds = kinds.union(EventKinds::BUTTON);
	}
	for &Binding(key, pulse) in &args.bind {
		kinds = kinds.union(match key {
			Trigger::Key(_) => EventKinds::KEY,
			Trigger::Mouse(_) => EventKinds::BUTTON,
		});
		ensure!(keys.insert(key, pulse).is_none(), "Duplicate input binding");
	}
	if kinds.is_empty() {
		return Ok(None);
	}
	let down = Mutex::new(HashSet::with_capacity(32));
	let (tx, rx) = tokio::sync::watch::channel(None);
	let listener = Listener::builder()
		.event_kinds(kinds)
		.grab_mode(GrabMode::Never)
		.start(move |event: &Event| {
			if event.injected {
				return EventDisposition::Pass;
			}
			let (key, state, fallback) = match &event.kind {
				EventKind::Key(k) => (Trigger::Key(k.physical), k.state, keyboard),
				EventKind::Button(b) => (Trigger::Mouse(b.button), b.state, mouse),
				_ => return EventDisposition::Pass,
			};
			if let Some(pulse) = keys.get(&key).copied().or(fallback)
				&& let Ok(mut held) = down.try_lock()
			{
				if state == PressState::Released {
					held.remove(&key);
				} else if held.insert(key) {
					drop(held);
					let _ = tx.send(Some((
						Instant::now(),
						pulse,
						matches!(key, Trigger::Mouse(_)),
					)));
				}
			}
			EventDisposition::Pass
		})?;
	Ok(Some((listener, rx)))
}
