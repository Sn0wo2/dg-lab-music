use std::{
	collections::HashMap,
	io::Write,
	net::SocketAddrV4,
	time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use dungeonctl::pattern::PULSE_INTERVAL;
use futures_util::{SinkExt, StreamExt};
use pulselink_pattern::{FRAME_DURATION, FRAME_DURATION_MS};
use pulselink_protocol::socket::v4::{ActionType, AppEvent, AppMessage, RelayFrame, RemoteDevice};
use serde_json::{Value, json};
use tokio::{
	net::{TcpListener, TcpStream},
	time::{interval, timeout},
};
use tokio_tungstenite::{
	WebSocketStream, accept_hdr_async_with_config,
	tungstenite::{
		Bytes, Message,
		handshake::server::{ErrorResponse, Request, Response},
		http::StatusCode,
		protocol::WebSocketConfig,
	},
};
use tracing::{info, warn};
use uuid::Uuid;

use crate::music::Frame;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coyote {
	V2 = 2,
	V3 = 3,
}

pub(crate) struct Session {
	ws: WebSocketStream<TcpStream>,
	tid: String,
	active: Option<(String, Coyote)>,
}

impl Session {
	pub(crate) async fn pair(addr: SocketAddrV4) -> Result<Self> {
		let listener = TcpListener::bind(addr).await?;
		let addr = listener.local_addr()?;
		let tid = Uuid::new_v4().simple().to_string();
		let path = format!("/v4?tid={tid}");
		let url = format!("ws://{addr}{path}");
		let encoded = urlencoding::encode(&url);

		info!(
			"Connect your phone and PC to the same network. Set intensity to zero, then scan the QR code in Socket Control in the DG-LAB 4 app. Increase intensity gradually. Press Ctrl+C to stop."
		);
		qr2term::print_qr(format!(
			"https://dungeon-lab.cn/s/?v=1&action=socket&url={encoded}"
		))?;
		writeln!(std::io::stdout(), "{url}")?;
		loop {
			let (tcp, _) = listener.accept().await?;
			tcp.set_nodelay(true)?;
			let config = WebSocketConfig::default()
				.max_message_size(Some(256 * 1024))
				.max_frame_size(Some(256 * 1024));
			let handshake = accept_hdr_async_with_config(
				tcp,
				|req: &Request, res: Response| {
					if req.uri() == path.as_str() {
						Ok(res)
					} else {
						let mut err = ErrorResponse::new(None);
						*err.status_mut() = StatusCode::NOT_FOUND;
						Err(err)
					}
				},
				Some(config),
			);
			if let Ok(Ok(ws)) = timeout(Duration::from_secs(3), handshake).await {
				let mut session = Self {
					ws,
					tid,
					active: None,
				};
				let id = Uuid::new_v4().simple().to_string();
				session
					.send(json!({"type":"hello","clientId":&id[..8]}))
					.await?;
				session
					.send(json!({"type":"controller_attached","clientId":session.tid}))
					.await?;
				info!("Phone paired. Waiting for a Coyote 2.0 or 3.0 device");
				return Ok(session);
			}
		}
	}

	async fn send(&mut self, frame: Value) -> Result<()> {
		timeout(
			Duration::from_millis(250),
			self.ws.send(Message::text(frame.to_string())),
		)
		.await??;
		Ok(())
	}

	pub(crate) async fn play(
		&mut self,
		music: &mut (impl futures_util::Stream<Item = Result<Frame>> + Unpin),
		slot: Option<&str>,
	) -> Result<()> {
		let mut devices = Vec::<RemoteDevice>::new();
		let mut pending = HashMap::<String, Instant>::new();
		let mut seq = 0_u64;
		let mut heartbeat = interval(Duration::from_secs(30));
		heartbeat.tick().await;
		let mut watchdog = interval(FRAME_DURATION);
		let mut last_seen = Instant::now();
		self.send(json!({"type":"message","data":{"t":"req","reqId":"list","m":"devices.get"}}))
			.await?;
		let mut snapshot = false;
		let mut started = Instant::now();
		loop {
			let msg = tokio::select! {
				_ = heartbeat.tick() => {
					self.send(json!({"type":"heartbeat"})).await?;
					timeout(Duration::from_millis(250), self.ws.send(Message::Ping(Bytes::new()))).await??;
					continue;
				}
				_ = watchdog.tick() => {
					ensure!(last_seen.elapsed() < Duration::from_secs(65), "Phone connection timed out");
					ensure!(pending.values().all(|t| t.elapsed() < Duration::from_secs(1)), "Timed out waiting for the app to confirm playback");
					continue;
				}
				msg = self.ws.next() => msg.context("Phone disconnected")??,
				block = music.next() => {
					let Frame {time, channels, complete} = block.context("Audio capture ended")??;
					let Some((_, version)) = self.active else { continue };
					let replace = version == Coyote::V2;
					let age_limit = if replace { PULSE_INTERVAL } else { FRAME_DURATION };
					if (!replace && !complete) || time.elapsed() > age_limit || pending.len() > 2 {
						continue;
					}
					let fresh = time.duration_since(started).as_millis() / PULSE_INTERVAL.as_millis();
					if fresh == 0 || (!replace && fresh < 4) { continue; }
					for (channel, frame) in channels.into_iter().enumerate() {
						let bytes = match version {
							Coyote::V2 => {
								let Some(bytes) = frame.v2(fresh.min(4) as usize) else { continue };
								json!(bytes)
							}
							Coyote::V3 => {
								let bytes = frame.v3();
								if bytes[4..] == [0; 4] { continue; }
								json!(bytes)
							}
						};
						seq += 1;
						let id = seq.to_string();
						self.send(json!({"type":"message","data":{"t":"req","reqId":id,"m":"device.op",
							"data":{"s":self.active.as_ref().map(|(id,_)| id),"t":ActionType::AppendPulseData,"c":channel,
							"d":FRAME_DURATION_MS,"ver":version as u8,"im":replace,"v":[bytes]}}})).await?;
						pending.insert(id, Instant::now());
					}
					continue;
				}
			};
			last_seen = Instant::now();
			if msg.is_close() {
				return Ok(());
			}
			if !msg.is_text() {
				continue;
			}
			let data = match serde_json::from_str::<RelayFrame>(msg.to_text()?)? {
				RelayFrame::Message { data, .. } => data,
				RelayFrame::Ping => {
					self.send(json!({"type":"pong","ts":SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_millis()})).await?;
					continue;
				}
				_ => continue,
			};
			match serde_json::from_value::<AppMessage>(data)? {
				AppMessage::Resp(resp) => {
					if let Some(err) = resp.error {
						bail!("The app rejected the request ({err})");
					}
					if resp.req_id == "list" && !snapshot {
						devices = serde_json::from_value(
							resp.result
								.and_then(|mut r| r.get_mut("devices").map(Value::take))
								.context("Device list missing from app response")?,
						)?;
					} else {
						if pending.remove(&resp.req_id).is_some()
							&& let Some(result) = resp.result
						{
							let reason = result.get("reason").and_then(Value::as_str);
							ensure!(
								reason == Some("completed")
									|| (reason == Some("replaced")
										&& matches!(self.active, Some((_, Coyote::V2)))),
								"The app stopped playback"
							);
						}
						continue;
					}
				}
				AppMessage::Ev(AppEvent::DevicesSnapshot { devices: list }) => devices = list,
				AppMessage::Ev(AppEvent::DevicesPatch { added, removed }) => {
					devices.retain(|d| {
						!removed.contains(&d.slot_id)
							&& !added.iter().any(|a| a.slot_id == d.slot_id)
					});
					devices.extend(added);
				}
				AppMessage::Ev(AppEvent::SlotsPatch { slots }) => {
					for change in slots {
						if let Some(device) =
							devices.iter_mut().find(|d| d.slot_id == change.slot_id)
						{
							device.slot_state.extend(change.slot_state);
						}
					}
				}
				_ => continue,
			}
			snapshot = true;
			let mut targets = devices
				.iter()
				.filter(|d| {
					d.slot_state.get("hasDevice").and_then(Value::as_bool) == Some(true)
						&& slot.is_none_or(|s| s == d.slot_id)
						&& !d.slot_id.is_empty()
				})
				.filter_map(|d| match d.device_type.as_str() {
					"COYOTE_020" => Some((d, Coyote::V2)),
					"COYOTE_030" => Some((d, Coyote::V3)),
					_ => None,
				});
			if let Some((active, version)) = &self.active {
				ensure!(
					targets.any(|(d, v)| &d.slot_id == active && v == *version),
					"Selected device disconnected or changed"
				);
			} else if let Some((device, version)) = targets.next() {
				if let Some(second) = targets.next() {
					for (d, v) in [(device, version), second].into_iter().chain(targets) {
						info!(name=d.name, slot=d.slot_id, version=?v, "Available device");
					}
					bail!("Multiple devices detected. Select one with --slot");
				}
				started = Instant::now();
				self.active = Some((device.slot_id.clone(), version));
				info!(
					name = device.name,
					?version,
					"Music sync started. Adjust intensity in the app"
				);
			}
		}
	}
	pub(crate) async fn close(&mut self) {
		let done = timeout(Duration::from_millis(500), async {
            if let Some((id,_)) = self.active.take() {
                self.send(json!({"type":"message","data":{"t":"req","reqId":"stop","m":"device.op.clear","data":{"s":id}}})).await?;
            }
            self.send(json!({"type":"controller_disconnected","clientId":self.tid})).await?;
            self.ws.close(None).await?;
            Ok::<_,anyhow::Error>(())
        }).await;
		if !matches!(done, Ok(Ok(()))) {
			warn!("Connection closed before cleanup could be confirmed");
		}
	}
}
