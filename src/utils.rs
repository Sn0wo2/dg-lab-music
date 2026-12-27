use crate::Args;

pub(crate) const LABELS: [&str; 2] = ["A", "B"];
#[cfg(not(target_arch = "arm"))]
pub(crate) const LOG_CAPACITY: usize = 64 * 1024;

#[derive(clap::ValueEnum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Channel {
	A,
	B,
}

impl Args {
	pub(crate) const fn output_count(&self) -> usize {
		if self.channel.is_some() { 1 } else { 2 }
	}

	pub(crate) fn outputs<T>(&self, pair: [T; 2]) -> impl Iterator<Item = (usize, T)> + use<T> {
		let selected = self.channel;
		pair.into_iter()
			.enumerate()
			.filter(move |(index, _)| selected.is_none_or(|ch| ch as usize == *index))
	}
}
