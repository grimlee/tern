//! Test helpers for the tool renderers: feed ACP updates (JSON shaped like
//! the agents send them) through the reducer and render the transcript.

use std::path::Path;

use serde_json::Value;
use stencil_acp::acp;
use tern_sdk::ui::Node;

use crate::{
	msg::Msg,
	transcript::{End, Transcript},
	view::{Context, Main},
};

/// The working directory every test renders against.
pub const CWD: &str = "/work/app";

/// A transcript with one live turn (prompt `hi`) at t=1000.
pub fn live() -> Transcript {
	let mut t = Transcript::new();
	t.submit("hi", 0, 1_000);
	t
}

/// Applies each `session/update` `update` (JSON) at 1100, 1200, ….
pub fn apply(t: &mut Transcript, updates: &[Value]) {
	for (now, update) in (1_100..).step_by(100).zip(updates) {
		let update: acp::SessionUpdate = serde_json::from_value(update.clone())
			.unwrap_or_else(|e| panic!("bad update {update}: {e}"));
		t.apply(update, now, &mut |_, _| None);
	}
}

/// Ends the live turn normally at t=5000.
pub fn end(t: &mut Transcript) {
	t.end_turn(End::Response(serde_json::json!({"stopReason": "end_turn"})), 5_000);
}

/// The transcript's `main` nodes at t=6000 in [`CWD`] (no client terminals).
pub fn render(t: &Transcript) -> Vec<Node<Msg>> {
	render_in(&mut Main::new(), t)
}

/// [`render`] through `main`, which reuses the entries it built before.
pub fn render_in(main: &mut Main, t: &Transcript) -> Vec<Node<Msg>> {
	let lookup = |_: &str| None;
	let cx = Context {
		cwd:      Path::new(CWD),
		now:      6_000,
		terminal: &lookup,
		name:     "Agent",
		version:  "",
		logo:     None,
	};
	main.nodes(t, &cx).child_nodes().to_vec()
}

/// Every node of `kind` in `node`'s subtree, depth first.
pub fn all<'a>(node: &'a Node<Msg>, kind: &str) -> Vec<&'a Node<Msg>> {
	let mut out = Vec::new();
	let mut stack = vec![node];
	while let Some(n) = stack.pop() {
		if n.kind() == kind {
			out.push(n);
		}
		stack.extend(n.child_nodes().iter().rev());
	}
	out
}

/// The `tool` node of call `id` among `nodes` (keyed [`super::key`]).
pub fn tool<'a>(nodes: &'a [Node<Msg>], id: &str) -> &'a Node<Msg> {
	let key = super::key(id);
	nodes
		.iter()
		.flat_map(|n| all(n, "tool"))
		.find(|n| n.props().get("key").and_then(Value::as_str) == Some(key.as_str()))
		.unwrap_or_else(|| panic!("no tool node {id}"))
}

/// The roles of `node`'s direct children.
pub fn child_roles(node: &Node<Msg>) -> Vec<String> {
	node
		.child_nodes()
		.iter()
		.map(|c| {
			c.props()
				.get("role")
				.and_then(Value::as_str)
				.unwrap_or("")
				.to_owned()
		})
		.collect()
}
