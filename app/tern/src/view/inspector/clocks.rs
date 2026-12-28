//! One document wake for the visible running clocks. A quiet agent must
//! advance without a program frame, a transcript read or a list render.

use stencil_ui::{Document, NodeId, TimerId};
use tern_surface::clock::Timer;

use super::{Mounted, State};

#[derive(Default)]
pub(super) struct Clocks {
	labels: Vec<(NodeId, Timer)>,
	wake:   Option<TimerId>,
}

impl Clocks {
	fn cancel(&mut self, ui: &mut Document, root: NodeId) {
		if let Some(wake) = self.wake.take() {
			ui.cancel_timer_for(root, wake);
		}
	}

	fn advance(&mut self, ui: &mut Document, root: NodeId) {
		let now = ui.now;
		let mut next = f64::INFINITY;
		for &(el, timer) in &self.labels {
			ui.set_frame_text(el, &timer.text(now));
			if let Some(due) = timer.due(now) {
				next = next.min(due);
			}
		}
		if next.is_finite() {
			self.wake = Some(ui.after_for(root, (next - now).max(1.0), move |ui| {
				if let Some(mut clocks) = ui.take_state::<Self>(root) {
					clocks.wake = None;
					clocks.advance(ui, root);
					ui.set_state(root, clocks);
				}
			}));
		}
	}
}

/// A new keyed patch can move, replace or filter any of the labels.
pub(super) fn bind(ui: &mut Document, root: NodeId, s: &State) {
	let mut clocks = ui.take_state::<Clocks>(root).unwrap_or_default();
	clocks.cancel(ui, root);
	clocks.labels.clear();
	for (row, &label) in s.rows.iter().zip(&s.labels) {
		if let Some(clock) = s.input.data.agents[row.index].clock {
			let timer = clock.anchored(s.input.at);
			if clock.running {
				clocks.labels.push((label, timer));
			} else {
				ui.set_frame_text(label, &timer.text(ui.now));
			}
		}
	}
	clocks.advance(ui, root);
	ui.set_state(root, clocks);
}

/// The host is retained while folded. Removing its clock state also
/// signals the next sync to bind the labels again on return.
pub(super) fn hide(ui: &mut Document, host: NodeId) {
	if let Some(&Mounted(root)) = ui.state::<Mounted>(host)
		&& let Some(mut clocks) = ui.take_state::<Clocks>(root)
	{
		clocks.cancel(ui, root);
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::Tag;
	use tern_surface::clock::Format;

	use super::*;

	#[test]
	fn one_quiet_clock_ticks_to_the_boundary_then_sleeps_when_folded() {
		let mut ui = Document::new();
		let host = ui.body();
		let root = ui.create(Tag::Div);
		let label = ui.create(Tag::Span);
		ui.append(host, root);
		ui.append(root, label);
		ui.set_state(host, Mounted(root));
		let mut clocks = Clocks {
			labels: vec![(label, Timer::new(ui.now, 9300., None, Format::Clock))],
			wake:   None,
		};
		clocks.advance(&mut ui, root);
		ui.set_state(root, clocks);
		assert_eq!(ui.text_content(label), "0:09");
		ui.update(1800.);
		ui.run_callbacks();
		assert_eq!(ui.text_content(label), "0:11");
		hide(&mut ui, host);
		ui.update(3800.);
		ui.run_callbacks();
		assert_eq!(ui.text_content(label), "0:11");
	}
}
