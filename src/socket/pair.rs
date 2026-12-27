use super::{Session, Transport};
use crate::Args;
use anyhow::{Context as _, Result, bail, ensure};
use futures_util::StreamExt as _;
use pulselink_protocol::socket::v4::RelayFrame;
use std::{collections::HashMap, io::Write as _, net::Ipv4Addr, time::Duration};
use tokio::{net::TcpListener, time::timeout};
use tokio_stream::StreamMap;
use tokio_tungstenite::{connect_async_with_config, tungstenite::protocol::WebSocketConfig};
use tracing::{debug, info};
use url::Url;
use uuid::Uuid;

impl Session {
	pub(crate) async fn pair(args: &Args) -> Result<Self> {
		let config = WebSocketConfig::default()
			.max_message_size(Some(256 * 1024))
			.max_frame_size(Some(256 * 1024));
		let mut sockets = StreamMap::new();
		let (listener, tid, mut url) = if let Some(relay) = &args.relay {
			ensure!(
				matches!(relay.scheme(), "ws" | "wss")
					&& relay.host().is_some()
					&& relay.fragment().is_none()
					&& relay.username().is_empty()
					&& relay.password().is_none()
					&& !relay
						.query_pairs()
						.any(|(k, _)| k == "tid" || k == "targetId"),
				"Provide a ws:// or wss:// controller URL without credentials or a pairing ID"
			);
			info!(host = relay.host_str(), "Connecting to Socket 4 relay");
			let (mut ws, response) = timeout(
				Duration::from_secs(10),
				connect_async_with_config(relay.clone(), Some(config), true),
			)
			.await
			.context("Relay connection timed out")??;
			debug!(status=%response.status(),"Relay WebSocket connected");
			let hello = timeout(Duration::from_secs(5), ws.next())
				.await?
				.context("Relay closed before handshake")??;
			let RelayFrame::Hello { client_id } = serde_json::from_str(hello.to_text()?)? else {
				bail!("Expected a Socket 4 relay hello")
			};
			ensure!(!client_id.is_empty(), "Relay returned an empty pairing ID");
			sockets.insert(String::new(), ws);
			(None, client_id, relay.clone())
		} else {
			let ip = match args.ip {
				Some(ip) => ip,
				None => local_ipaddress::get()
					.context("Use --ip to specify your LAN address")?
					.parse::<Ipv4Addr>()?,
			};
			ensure!(
				!ip.is_unspecified(),
				"Use --ip to specify a reachable LAN address"
			);
			let listener = TcpListener::bind((ip, args.port)).await?;
			let addr = listener.local_addr()?;
			info!(%addr,"Listening on LAN. Connect your phone to the same network");
			(
				Some(listener),
				Uuid::new_v4().simple().to_string(),
				Url::parse(&format!("ws://{addr}/v4"))?,
			)
		};
		url.query_pairs_mut().append_pair("tid", &tid);
		info!(
			"Set intensity to zero, then scan in Socket Control in DG-LAB 4. Increase gradually. Press Ctrl+C to stop."
		);
		qr2term::print_qr(format!(
			"https://dungeon-lab.cn/s/?v=1&action=socket&url={}",
			urlencoding::encode(url.as_str())
		))?;
		writeln!(std::io::stdout(), "{url}")?;
		Ok(Self {
			net: Transport {
				sockets,
				relay: listener.is_none(),
			},
			listener,
			config,
			tid,
			phones: HashMap::new(),
		})
	}
}
