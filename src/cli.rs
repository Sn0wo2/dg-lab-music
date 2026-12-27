use crate::{
	input,
	music::{Mode, Waveform},
	utils::Channel,
};
use clap::Parser;
use std::{io::IsTerminal as _, net::Ipv4Addr};
use tracing::Level;
use url::Url;

#[derive(Parser)]
#[command(version, about = "DG-LAB Music Controller for Coyote 2.0 & 3.0")]
pub(crate) struct Args {
	#[arg(
		short = 'p',
		long,
		conflicts_with_all = ["lan", "relay", "ip", "port", "all", "slot"],
		help = "Preview locally without connecting to a phone"
	)]
	pub(crate) preview: bool,

	#[arg(
		short = 'm',
		long,
		value_enum,
		default_value_t = Mode::Layered,
		help_heading = "Music",
		help = "Choose the audio mapping"
	)]
	pub(crate) mode: Mode,

	#[arg(long,value_enum,default_value_t=Waveform::Direct,help_heading="Music",help="Shape the music amplitude on both channels")]
	pub(crate) waveform: Waveform,

	#[arg(long,default_value_t=2,value_parser=clap::value_parser!(u8).range(1..=10),help_heading="Music",help="Wave oscillator rate in Hz (1-10)")]
	pub(crate) wave_rate: u8,

	#[arg(
		long,
		help_heading = "Music",
		help = "Use the default microphone instead of system audio"
	)]
	pub(crate) mic: bool,

	#[arg(
		long,
		default_value_t = 100,
		value_name = "PERCENT",
		value_parser = clap::value_parser!(u16).range(100..=200),
		help_heading = "Music",
		help = "Audio pulse rate, 100-200% (up to 100 Hz)"
	)]
	pub(crate) density: u16,

	#[arg(
		long,
		value_enum,
		num_args = 0..=1,
		default_missing_value = "random",
		value_name = "PULSE",
		help_heading = "Input overlays",
		help = "Add all keyboard and mouse presses to the music (default: random)"
	)]
	hook: Option<input::Pulse>,

	#[arg(
		short = 'k',
		long,
		value_enum,
		num_args = 0..=1,
		default_missing_value = "random",
		value_name = "PULSE",
		help_heading = "Input overlays",
		help = "Add or override keyboard presses"
	)]
	pub(crate) keyboard: Option<input::Pulse>,

	#[arg(
		long,
		value_enum,
		num_args = 0..=1,
		default_missing_value = "random",
		value_name = "PULSE",
		help_heading = "Input overlays",
		help = "Add or override mouse button presses"
	)]
	pub(crate) mouse: Option<input::Pulse>,

	#[arg(
		long,
		value_name = "KEY=PULSE",
		help_heading = "Input overlays",
		help = "Bind or override one key or button, e.g. F8=tap or MouseLeft=rise (repeatable)"
	)]
	pub(crate) bind: Vec<input::Binding>,
	#[arg(
		long,
		default_value_t = 75,
		value_parser = clap::value_parser!(u8).range(1..=100),
		help_heading = "Input overlays",
		help = "Peak accent amplitude, 1-100. Device intensity stays under phone control"
	)]
	pub(crate) pulse_level: u8,
	#[arg(
		long = "no-audio",
		alias = "keys-only",
		conflicts_with_all = ["mic", "mode", "density", "waveform", "wave_rate"],
		help_heading = "Input overlays",
		help = "Disable music and use inputs alone (default: all keys and buttons)"
	)]
	pub(crate) keys_only: bool,

	#[arg(
		short = 'c',
		long,
		value_enum,
		ignore_case = true,
		help_heading = "Devices",
		help = "Mix down to one channel (default: both)"
	)]
	pub(crate) channel: Option<Channel>,
	#[arg(
		long,
		conflicts_with = "slot",
		help_heading = "Devices",
		help = "Include all supported devices, including later connections"
	)]
	pub(crate) all: bool,
	#[arg(
		long,
		value_delimiter = ',',
		help_heading = "Devices",
		help = "Select slots by ID, comma separated or repeatable"
	)]
	pub(crate) slot: Vec<String>,

	#[arg(
		short = 'r',
		long,
		value_name = "URL",
		num_args = 0..=1,
		default_missing_value = "wss://trex.dungeon-lab.cn/v4",
		conflicts_with_all = ["lan", "ip", "port"],
		help_heading = "Connection",
		help = "Use the official relay or supply a custom ws:// or wss:// URL"
	)]
	pub(crate) relay: Option<Url>,
	#[arg(long, help_heading = "Connection", help = "Listen on LAN (default)")]
	lan: bool,
	#[arg(
		long,
		help_heading = "Connection",
		help = "Override the auto-detected LAN IPv4 address"
	)]
	pub(crate) ip: Option<Ipv4Addr>,
	#[arg(
		long,
		default_value_t = 9998,
		help_heading = "Connection",
		help = "LAN listening port"
	)]
	pub(crate) port: u16,

	#[arg(
		long,
		help_heading = "Display",
		help = "Use the live OpenTUI dashboard (automatic in a terminal)"
	)]
	pub(crate) visual: bool,
	#[arg(
		long,
		conflicts_with = "visual",
		help_heading = "Display",
		help = "Use plain text and print raw V3 frames in preview"
	)]
	plain: bool,
	#[arg(
		short = 'v',
		long,
		action = clap::ArgAction::Count,
		conflicts_with = "log",
		help_heading = "Display",
		help = "Show debug details (-vv for live analysis)"
	)]
	pub(crate) verbose: u8,
	#[arg(
		long,
		alias = "log-level",
		value_name = "LEVEL",
		help_heading = "Display",
		help = "Set error, warn, info, debug or trace"
	)]
	pub(crate) log: Option<Level>,
}

impl Args {
	pub(crate) fn load() -> anyhow::Result<Self> {
		let mut args = Self::parse();
		if args.keys_only && args.bind.is_empty() && args.keyboard.is_none() && args.mouse.is_none()
		{
			args.hook.get_or_insert(input::Pulse::Random);
		}
		args.keyboard = args.keyboard.or(args.hook);
		args.mouse = args.mouse.or(args.hook);
		anyhow::ensure!(
			!args.visual || !cfg!(target_arch = "arm"),
			"OpenTUI is unavailable on 32-bit ARM. Use --plain"
		);
		let interactive = !cfg!(target_arch = "arm") && std::io::stdout().is_terminal();
		anyhow::ensure!(
			!args.visual || interactive,
			"--visual needs an interactive terminal"
		);
		args.visual = interactive && !args.plain;

		Ok(args)
	}
}
