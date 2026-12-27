mod cli;
mod input;
mod music;
mod output;
#[cfg(not(target_arch = "arm"))]
mod screen;
mod socket;
mod utils;

use anyhow::Result;
use cli::Args;
use futures_util::StreamExt as _;
use std::io::Write as _;
use tracing::{Level, debug, info};
use tracing_subscriber::EnvFilter;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
	let args = Args::load()?;
	#[cfg(not(target_arch = "arm"))]
	let buffer = args
		.visual
		.then(|| acta::BufferedWriter::new(utils::LOG_CAPACITY));
	let mut config = acta::Config::builder();
	if let Some(level) = args.log.or(match args.verbose {
		0 => None,
		1 => Some(Level::DEBUG),
		_ => Some(Level::TRACE),
	}) {
		config = config.with_filter(EnvFilter::try_new(format!("off,dg_lab_music={level}"))?);
	}
	#[cfg(not(target_arch = "arm"))]
	if let Some(writer) = buffer.clone() {
		config = config.with_writers([acta::Writer::custom(writer)]);
	}
	let _log = acta::init(config.build())?;
	debug!(
		mode = ?args.mode,
		relay = args.relay.is_some(),
		all = args.all,
		selected = args.slot.len(),
		preview = args.preview,
		"Startup settings"
	);
	if args.visual && !args.preview {
		writeln!(
			std::io::stdout(),
			"Set intensity to zero before pairing. Scan in DG-LAB 4 Socket Control. Ctrl+C to stop."
		)?;
	}
	let mut session = if args.preview {
		None
	} else {
		tokio::select! {
			stop=tokio::signal::ctrl_c()=>return Ok(stop?),
			session=socket::Session::pair(&args)=>Some(session?),
		}
	};
	let quit = tokio::sync::Notify::new();

	let run = async {
		let mut hook = input::listen(&args)?;
		let mut music = output::frames(
			&args,
			hook.as_mut().map(|(_, rx)| rx),
			#[cfg(not(target_arch = "arm"))]
			buffer.map(|b| screen::Scope::new(b, &args, &quit)),
		)?;
		if let Some(session) = &mut session {
			return session.play(&mut music, &args).await;
		}
		while let Some(frame) = music.next().await {
			let frame = frame?;
			if args.visual || !frame.complete {
				continue;
			}
			let mut out = std::io::stdout().lock();
			let mut gap = "";
			let [a, b] = frame.channels;
			let [left, right] = utils::LABELS;
			for (_, (name, wave)) in args.outputs([(left, a), (right, b)]) {
				let bytes = wave.v3();
				let (periods, levels) = bytes.split_at(4);

				#[expect(clippy::use_debug)]
				write!(out, "{gap}{name} {periods:?} {levels:?}")?;
				gap = "   ";
			}
			writeln!(out)?;
		}
		anyhow::bail!("Audio capture ended")
	};
	let result = tokio::select! {
		() = quit.notified() => Ok(()),
		stop = tokio::signal::ctrl_c() => stop.map_err(Into::into),
		result = run => result,
	};

	if let Some(mut session) = session {
		session.close().await;
	}

	info!("Stopped");
	result
}
