mod music;
mod socket;

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddrV4};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use futures_util::StreamExt;
use music::Mode;
use tracing::info;

#[derive(Parser)]
#[command(
	version,
	about = "Stream Windows system audio to Coyote 2.0 or 3.0 through the DG-LAB 4 app"
)]
struct Args {
	#[arg(long, value_enum, default_value_t = Mode::Rhythm, help = "Use rhythm to sync both channels or spatial to map left and right to A and B")]
	mode: Mode,
	#[arg(
		long,
		help = "Local IPv4 address reachable from your phone (auto-detected by default)"
	)]
	ip: Option<Ipv4Addr>,
	#[arg(long, default_value_t = 9998, help = "Socket 4 listening port")]
	port: u16,
	#[arg(
		long,
		help = "Select a Coyote by its app slot ID when multiple devices are connected"
	)]
	slot: Option<String>,
	#[arg(
		long,
		help = "Show V3 frequency codes and amplitudes every 100 ms without opening a network connection"
	)]
	preview: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
	let args = Args::parse();
	let _log = acta::init(acta::Config::builder().build())?;
	let mut session = if args.preview {
		None
	} else {
		let ip = if let Some(ip) = args.ip {
			ip
		} else {
			local_ipaddress::get()
				.context("Could not detect a local address. Specify one with --ip")?
				.parse()?
		};
		ensure!(
			!ip.is_unspecified(),
			"Use --ip to specify a local address your phone can reach"
		);
		tokio::select! {
			stop = tokio::signal::ctrl_c() => return Ok(stop?),
			session = socket::Session::pair(SocketAddrV4::new(ip, args.port)) => Some(session?),
		}
	};
	let scope = veynu::Context::new();
	let run = async {
		let mut music = music::capture(&scope, args.mode)?;
		if let Some(session) = &mut session {
			return session.play(&mut music, args.slot.as_deref()).await;
		}
		while let Some(frame) = music.next().await {
			let frame = frame?;
			if !frame.complete {
				continue;
			}
			let [a, b] = frame.channels.map(music::Wave::v3);
			let (af, ai) = a.split_at(4);
			let (bf, bi) = b.split_at(4);
			#[expect(clippy::use_debug)]
			writeln!(std::io::stdout(), "A {af:?} {ai:?}   B {bf:?} {bi:?}")?;
		}
		anyhow::bail!("Audio capture ended")
	};
	let result = tokio::select! {
		stop = tokio::signal::ctrl_c() => stop.map_err(Into::into),
		result = run => result,
	};
	let disposed = scope.dispose();
	if let Some(mut session) = session {
		session.close().await;
	}
	disposed?;
	info!("Stopped");
	result
}
