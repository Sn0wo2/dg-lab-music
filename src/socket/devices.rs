use super::{Coyote, Session, Target};
use crate::Args;
use anyhow::{Context as _, Result, bail, ensure};
use pulselink_protocol::socket::v4::{
	AppEvent, AppMessage, ClearOperate, OperationEndReason, RpcRequest,
};
use serde_json::Value;
use std::{collections::HashMap, time::Instant};
use tracing::{debug, info, warn};

impl Session {
	pub(super) async fn update_devices(
		&mut self,
		client: &str,
		data: Value,
		args: &Args,
	) -> Result<()> {
		let Some(phone) = self.phones.get_mut(client) else {
			return Ok(());
		};
		match serde_json::from_value::<AppMessage>(data)? {
			AppMessage::Resp(resp) => {
				if resp.req_id.starts_with("stop-") {
					return Ok(());
				}
				if let Some(err) = resp.error {
					bail!("The app rejected the request ({err})");
				}
				if resp.req_id == "list" && !phone.snapshot {
					phone.devices = serde_json::from_value(
						resp.result
							.and_then(|mut r| r.get_mut("devices").map(Value::take))
							.context("Device list missing from app response")?,
					)?;
				} else {
					for (slot, target) in &mut phone.targets {
						if let Some(sent) = target.pending.remove(&resp.req_id) {
							let input_enabled = args.keyboard.is_some()
								|| args.mouse.is_some()
								|| !args.bind.is_empty();
							let reason = resp
								.result
								.and_then(|mut result| result.get_mut("reason").map(Value::take))
								.and_then(|reason| {
									serde_json::from_value::<OperationEndReason>(reason).ok()
								});
							debug!(
								phone = phone.number,
								slot,
								req = %resp.req_id,
								?reason,
								elapsed_ms = sent.elapsed().as_millis(),
								"Playback response"
							);
							ensure!(
								reason == Some(OperationEndReason::Completed)
									|| (reason == Some(OperationEndReason::Replaced)
										&& (target.version == Coyote::V2 || input_enabled)),
								"Playback stopped for slot {slot}"
							);
							break;
						}
					}
					return Ok(());
				}
			}
			AppMessage::Ev(AppEvent::DevicesSnapshot { devices }) => phone.devices = devices,
			AppMessage::Ev(AppEvent::DevicesPatch { added, removed }) => {
				phone.devices.retain(|d| {
					!removed.contains(&d.slot_id) && !added.iter().any(|a| a.slot_id == d.slot_id)
				});
				phone.devices.extend(added);
			}
			AppMessage::Ev(AppEvent::SlotsPatch { slots }) => {
				for change in slots {
					if let Some(device) = phone
						.devices
						.iter_mut()
						.find(|d| d.slot_id == change.slot_id)
					{
						device.slot_state.extend(change.slot_state);
					}
				}
			}
			_ => return Ok(()),
		}
		phone.snapshot = true;
		let connected = |d: &pulselink_protocol::socket::v4::RemoteDevice| {
			d.slot_state.get("hasDevice").and_then(Value::as_bool) == Some(true)
		};
		let candidates = phone
			.devices
			.iter()
			.filter(|d| {
				connected(d)
					&& (args.slot.is_empty() || args.slot.contains(&d.slot_id))
					&& !d.slot_id.is_empty()
			})
			.filter_map(|d| match d.device_type.as_str() {
				"COYOTE_020" => Some((d, Coyote::V2)),
				"COYOTE_030" => Some((d, Coyote::V3)),
				_ => None,
			})
			.collect::<Vec<_>>();
		let previous = phone.targets.len();
		for (slot, target) in &phone.targets {
			if target.sent
				&& !phone
					.devices
					.iter()
					.any(|device| device.slot_id == *slot && connected(device))
			{
				debug!(phone = phone.number, slot, "Clearing disconnected slot");
				self.net.send(client, target.clear.clone()).await?;
			}
		}
		phone.targets.retain(|slot, t| {
			candidates
				.iter()
				.any(|(d, v)| d.slot_id == *slot && t.version == *v)
		});
		let removed = previous > phone.targets.len();
		if removed {
			warn!(
				phone = phone.number,
				remaining = phone.targets.len(),
				"Device disconnected or changed"
			);
		}
		for (device, version) in candidates {
			if phone.targets.contains_key(&device.slot_id) {
				continue;
			}
			info!(
				phone = phone.number,
				name = device.name,
				slot = device.slot_id,
				?version,
				"Available device"
			);
			phone.targets.insert(
				device.slot_id.clone(),
				Target {
					clear: RpcRequest {
						req_id: format!("stop-{}", device.slot_id),
						m: "device.op.clear".into(),
						data: Some(serde_json::to_value(ClearOperate {
							slot_id: Some(device.slot_id.clone()),
							channel: args.channel.map(|ch| ch as u8),
						})?),
					},
					version,
					started: Instant::now(),
					sent: false,
					pending: HashMap::new(),
				},
			);
		}
		if !removed && phone.targets.len() == previous {
			return Ok(());
		}
		let mut selected = std::collections::HashSet::new();
		for phone in self.phones.values() {
			for slot in phone.targets.keys() {
				ensure!(
					selected.insert(slot) || args.all,
					"Duplicate slot across phones. Use --all to include both"
				);
			}
		}
		ensure!(
			args.all || !args.slot.is_empty() || selected.len() <= 1,
			"Multiple devices detected. Select with --slot or --all"
		);
		debug!(
			phones = self.phones.len(),
			targets = self.phones.values().map(|p| p.targets.len()).sum::<usize>(),
			"Device routing updated"
		);
		ensure!(
			!removed || !selected.is_empty(),
			"Selected device disconnected or changed"
		);
		Ok(())
	}
}
