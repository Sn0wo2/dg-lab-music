mod devices;
mod pair;
use std::{
	collections::HashMap,
	time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result, bail, ensure};
use dungeonctl::pattern::PULSE_INTERVAL;
use futures_util::{SinkExt as _, Stream, StreamExt as _, stream};
use pulselink_pattern::{FRAME_DURATION, FRAME_DURATION_MS};
use pulselink_protocol::socket::v4::{
	ActionType, AppMessage, DeviceOperate, OperateValue, PulseFrameWire, RelayFrame, RemoteDevice,
	RpcRequest,
};
use serde_json::{Value, to_string, to_value};
use tokio::{
	net::{TcpListener, TcpStream},
	time::{interval, timeout},
};
use tokio_stream::{StreamMap, wrappers::TcpListenerStream};
use tokio_tungstenite::{
	MaybeTlsStream, WebSocketStream, accept_hdr_async_with_config,
	tungstenite::{
		Bytes, Message,
		handshake::server::{ErrorResponse, Request, Response},
		http::StatusCode,
		protocol::WebSocketConfig,
	},
};
use tracing::{debug, info, trace, warn};

use uuid::Uuid;

use crate::{Args, output::Frame};

struct Target {
	clear: RpcRequest,
	version: Coyote,
	started: Instant,
	sent: bool,
	pending: HashMap<String, Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coyote {
	V2 = 2,
	V3 = 3,
}

#[derive(Default)]
struct Phone {
	number: u64,
	devices: Vec<RemoteDevice>,
	snapshot: bool,
	targets: HashMap<String, Target>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Transport {
	sockets: StreamMap<String, Socket>,
	relay: bool,
}

impl Transport {
	async fn send(&mut self, client: &str, mut request: RpcRequest) -> Result<()> {
		let (_, ws) = self
			.sockets
			.iter_mut()
			.find(|(id, _)| id == if self.relay { "" } else { client })
			.context("Connection closed")?;
		if let Some(Value::Object(data)) = &mut request.data {
			data.retain(|_, value| !value.is_null());
		}
		let mut frame = to_value(RelayFrame::Message {
			client_id: self.relay.then(|| client.to_owned()),
			data: to_value(AppMessage::Req(request))?,
		})?;
		if let Value::Object(fields) = &mut frame {
			fields.retain(|_, value| !value.is_null());
		}
		timeout(
			Duration::from_millis(250),
			ws.send(Message::text(to_string(&frame)?)),
		)
		.await??;
		Ok(())
	}
}

pub(crate) struct Session {
	net: Transport,
	listener: Option<TcpListener>,
	config: WebSocketConfig,
	tid: String,
	phones: HashMap<String, Phone>,
}

impl Session {
	pub(crate) async fn play(
		&mut self,
		music: &mut (impl Stream<Item = Result<Frame>> + Unpin),
		args: &Args,
	) -> Result<()> {
		let path = format!("/v4?tid={}", self.tid);
		let config = self.config;
		let incoming = stream::iter(self.listener.take().map(TcpListenerStream::new))
			.flatten()
			.then(|tcp| async {
				let tcp = tcp?;
				tcp.set_nodelay(true)?;
				let handshake = accept_hdr_async_with_config(
					MaybeTlsStream::Plain(tcp),
					|req: &Request, res: Response| {
						if req.uri() == path.as_str() {
							Ok(res)
						} else {
							let mut error = ErrorResponse::new(None);
							*error.status_mut() = StatusCode::NOT_FOUND;
							Err(error)
						}
					},
					Some(config),
				);
				Ok::<_, anyhow::Error>(timeout(Duration::from_secs(3), handshake).await??)
			});
		tokio::pin!(incoming);

		let mut heartbeat = interval(Duration::from_secs(30));
		heartbeat.tick().await;
		let mut watchdog = interval(FRAME_DURATION);

		let mut number = 0_u64;
		let mut seen = HashMap::new();
		if self.net.relay {
			seen.insert(String::new(), Instant::now());
		}

		let mut next_trigger = Instant::now();
		let mut tick = 0_u64;
		let mut cycle = 0_usize;

		let mut seq = 0_u64;
		let mut report = Instant::now();
		let mut sent_count = 0_u64;
		let mut dropped = 0_u64;

		loop {
			let (link, msg) = tokio::select! {
				Some(result) = incoming.next() => {
					let Ok(mut ws) = result else {
						debug!("Rejected LAN handshake");
						continue;
					};
					let id = format!("{:08x}", Uuid::new_v4().as_fields().0);
					for frame in [
						RelayFrame::Hello { client_id: id.clone() },
						RelayFrame::ControllerAttached { client_id: self.tid.clone() },
					] {
						ws.send(Message::text(to_string(&frame)?)).await?;
					}
					self.net.sockets.insert(id.clone(), ws);
					(id, None)
				}
				_ = heartbeat.tick() => {
					for (_, ws) in self.net.sockets.iter_mut() {
						if !self.net.relay {
							ws.send(Message::text(to_string(&RelayFrame::Heartbeat)?)).await?;
						}
						timeout(
							Duration::from_millis(250),
							ws.send(Message::Ping(Bytes::new())),
						)
						.await??;
					}
					debug!(phones = self.phones.len(), "Heartbeat sent");
					continue;
				}
				_ = watchdog.tick() => {
					if report.elapsed() >= Duration::from_secs(2) {
						let active = self.phones.values().flat_map(|p| p.targets.values());
						debug!(
							phones = self.phones.len(),
							devices = active.clone().count(),
							pending = active.map(|t| t.pending.len()).sum::<usize>(),
							sent = seq - sent_count,
							dropped,
							span_ms = report.elapsed().as_millis(),
							"Stream counters"
						);
						sent_count = seq;
						dropped = 0;
						report = Instant::now();
					}
					ensure!(
						seen.values().all(|t| t.elapsed() < Duration::from_secs(65)),
						"Connection timed out"
					);
					for phone in self.phones.values() {
						for (slot, target) in &phone.targets {
							ensure!(
								target
									.pending
									.values()
									.all(|t| t.elapsed() < Duration::from_secs(1)),
								"Playback confirmation timed out for slot {slot}"
							);
						}
					}
					continue;
				}
				Some((link, msg)) = self.net.sockets.next(), if !self.net.sockets.is_empty() => {
					(link, Some(msg))
				}
				block = music.next(), if self.phones.values().any(|p| !p.targets.is_empty()) => {
					let Frame {
						time,
						channels,
						complete,
						burst,
						preview_only,
						immediate,
					} = block.context("Audio capture ended")??;
					if preview_only {
						continue;
					}

					tick = tick.wrapping_add(1);
					if complete {
						cycle = cycle.wrapping_add(1);
					}

					let stride = if self.net.relay {
						let outputs = args.output_count();
						let devices = self.phones.values().flat_map(|p| p.targets.values());
						let total = devices.clone().count();
						if immediate {
							if time < next_trigger {
								continue;
							}
							next_trigger = Instant::now()
								+ Duration::from_millis((10 * outputs * total) as u64);
							1
						} else if total * outputs > 10 {
							if !complete || !cycle.is_multiple_of((total * outputs).div_ceil(10)) {
								continue;
							}
							1
						} else {
							let v2 = devices.filter(|t| t.version == Coyote::V2).count();
							let budget = 100 - (total - v2) * 10 * outputs;
							(40 * v2 * outputs).div_ceil(budget.max(1)).max(1) as u64
						}
					} else {
						1
					};

					for (client, phone) in &mut self.phones {
						for (slot, target) in &mut phone.targets {
							let replace = immediate || target.version == Coyote::V2;
							if (replace && !tick.is_multiple_of(stride)) || (!replace && !complete) {
								continue;
							}
							let age_limit = if replace && !immediate {
								PULSE_INTERVAL
							} else {
								FRAME_DURATION
							};
							if time.elapsed() > age_limit || target.pending.len() > 2 {
								dropped += 1;
								debug!(
									phone = phone.number,
									slot,
									pending = target.pending.len(),
									age_ms = time.elapsed().as_millis(),
									"Dropped stale or backlogged frame"
								);
								continue;
							}
							let fresh = time.duration_since(target.started).as_millis()
								/ PULSE_INTERVAL.as_millis();
							if time < target.started
								|| (!immediate && (fresh == 0 || (!replace && fresh < 4)))
							{
								continue;
							}
							for (channel, frame) in args.outputs(channels) {
								let frames = if burst.is_empty() {
									std::slice::from_ref(&frame)
								} else {
									burst.as_slice()
								};
								let bytes: Vec<PulseFrameWire> = match target.version {
									Coyote::V2 => frames
										.iter()
										.filter_map(|w| {
											w.v2(if immediate { 4 } else { fresh.min(4) as usize })
										})
										.map(|w| PulseFrameWire::Numbers(w.into()))
										.collect(),
									Coyote::V3 => frames
										.iter()
										.map(|w| w.v3())
										.filter(|w| immediate || w[4..] != [0; 4])
										.map(|w| PulseFrameWire::Numbers(w.into()))
										.collect(),
								};
								if bytes.is_empty() {
									continue;
								}
								seq += 1;
								let id = seq.to_string();
								let operation = DeviceOperate {
									slot_id: slot.clone(),
									action: ActionType::AppendPulseData,
									channel: u8::try_from(channel)?,
									priority: None,
									duration_ms: Some(FRAME_DURATION_MS * bytes.len() as u64),
									value: OperateValue::PulseFrames(bytes),
									immediate: Some(replace),
									ver: Some(target.version as u8),
									seq: None,
								};
								self.net.send(client, RpcRequest {
									req_id: id.clone(),
									m: "device.op".into(),
									data: Some(to_value(&operation)?),
								}).await?;
								trace!(
									phone = phone.number,
									slot,
									channel,
									seq,
									bytes = ?operation.value,
									"Pulse sent"
								);
								target.sent = true;
								target.pending.insert(id, Instant::now());
							}
						}
					}
					continue;
				}
			};
			seen.insert(link.clone(), Instant::now());
			let frame = if let Some(msg) = msg {
				match msg {
					Ok(Message::Text(text)) => match serde_json::from_str::<RelayFrame>(&text)? {
						RelayFrame::ClientAttached { .. } if !self.net.relay => continue,
						frame => frame,
					},
					Ok(Message::Close(_)) | Err(_) if !self.net.relay => {
						self.net.sockets.remove(&link);
						seen.remove(&link);
						RelayFrame::ClientDisconnected {
							client_id: link.clone(),
						}
					}
					Ok(Message::Close(_)) => bail!("Relay disconnected"),
					Err(error) => return Err(error.into()),
					_ => continue,
				}
			} else {
				RelayFrame::ClientAttached {
					client_id: link.clone(),
				}
			};
			let (client, data) = match frame {
				RelayFrame::ClientAttached { client_id } => {
					let phone = self
						.phones
						.entry(client_id.clone())
						.or_insert_with(|| {
							number += 1;
							Phone {
								number,
								..Phone::default()
							}
						})
						.number;
					self.net
						.send(
							&client_id,
							RpcRequest {
								req_id: "list".into(),
								m: "devices.get".into(),
								data: None,
							},
						)
						.await?;
					info!(
						phone,
						phones = self.phones.len(),
						relay = self.net.relay,
						"Phone paired. Waiting for Coyote devices"
					);
					continue;
				}
				RelayFrame::ClientDisconnected { client_id }
					if self.net.relay || client_id == link =>
				{
					let Some(phone) = self.phones.remove(&client_id) else {
						continue;
					};
					info!(
						phone = phone.number,
						remaining = self.phones.len(),
						"Phone disconnected"
					);
					if self.phones.is_empty() {
						return Ok(());
					}
					continue;
				}
				RelayFrame::Message { client_id, data } => {
					let id = if self.net.relay {
						client_id.context("Missing relay client ID")?
					} else {
						link
					};
					(id, data)
				}
				RelayFrame::Ping => {
					let pong = RelayFrame::Pong {
						ts: Some(
							SystemTime::now()
								.duration_since(SystemTime::UNIX_EPOCH)?
								.as_millis()
								.try_into()?,
						),
					};
					if let Some((_, ws)) = self.net.sockets.iter_mut().find(|(key, _)| key == &link)
					{
						ws.send(Message::text(to_string(&pong)?)).await?;
					}
					continue;
				}
				RelayFrame::IdleTimeout => bail!("Relay pairing expired"),
				RelayFrame::Error { code, .. } => {
					bail!("Socket 4 error ({})", code.as_deref().unwrap_or("unknown"))
				}
				_ => continue,
			};
			self.update_devices(&client, data, args).await?;
		}
	}

	pub(crate) async fn close(&mut self) {
		let done = timeout(Duration::from_millis(750), async {
			for (client, phone) in &self.phones {
				for (slot, target) in &phone.targets {
					if !target.sent {
						continue;
					}
					self.net.send(client, target.clear.clone()).await?;
					debug!(phone = phone.number, slot, "Cleanup sent");
				}
			}
			for (_, ws) in self.net.sockets.iter_mut() {
				if !self.net.relay {
					ws.send(Message::text(to_string(
						&RelayFrame::ControllerDisconnected {
							client_id: self.tid.clone(),
						},
					)?))
					.await?;
				}
				ws.close(None).await?;
			}
			Ok::<_, anyhow::Error>(())
		})
		.await;
		if !matches!(done, Ok(Ok(()))) {
			warn!("Connection closed before cleanup could be confirmed");
		}
	}
}
