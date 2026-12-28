//! What the Agent Inspector shows, read from an omp chat surface: the
//! subagents [`discover`] finds (the `agent` rows of the transcript's Task
//! cards and the agent cards of omp's tray), each with what its row's `stats`
//! and its tray card add, the tray's open closer look (`omp.tray.peek`), and
//! the done card's grouped list while that look is open.
//!
//! Pure: [`read`] copies what it needs into owned values, so a caller keeps
//! a [`Snapshot`] across frames and reads the document again only when its
//! [`stamp`] moves. Clocked ages are taken at the surface clock passed to
//! [`read`]; [`Clock::anchored`] advances a running one between reads.

use serde_json::Value;
use stencil_hash::HashMap;
use stencil_term::{
	Document, Kind, Node,
	surface::{EpochId, SurfaceId},
};
use tern_surface::fleet::Status;

pub(super) use crate::view::workplane::ring::discover::tray;
use crate::view::workplane::ring::discover::{self, Found, first, leaf_text, plain, role, str_of};

/// A tray card's role.
const CARD: &str = "omp.tray.card";
/// The tray's closer look's role.
const PEEK: &str = "omp.tray.peek";

/// What tells whether [`read`] may read anything new of a surface: the
/// surface, its `agent` rows ([`Document::agents_epoch`]: their membership,
/// order and subtrees) and its tray's subtree. Neither moves while text
/// streams into the transcript or the composer.
pub(super) type Stamp = (SurfaceId, EpochId, Option<EpochId>);

/// The stamp of the document of surface `key`: constant work, whatever the
/// transcript holds.
pub(super) fn stamp(key: SurfaceId, doc: &Document) -> Stamp {
	(key, doc.agents_epoch(), tray(doc).map(|t| doc.subtree_epoch(t)))
}

/// Everything the inspector shows of one surface.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Snapshot {
	/// omp's tray, when the dock shows one.
	pub tray:   Option<Tray>,
	/// The subagents, in [`discover`]'s order: transcript rows by first
	/// mention, then tray cards no row names.
	pub agents: Vec<Agent>,
	/// The done card, while the tray has one.
	pub done:   Option<Done>,
}

/// omp's tray (`omp.tray`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Tray {
	/// Its node: the `id` every tray action goes to.
	pub node:     String,
	/// Only a view of it: nothing may be changed through it.
	pub readonly: bool,
	/// An `agents.open` action on it opens omp's agent hub.
	pub hub:      bool,
	/// The `ref` its closer look shows, while one is open.
	pub peek:     Option<String>,
}

/// One subagent.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Agent {
	/// Its id (`A.B` for a nested one): the `ref` tray actions take.
	pub id:            String,
	/// The name it shows under.
	pub name:          String,
	/// The agent definition that took the task, not its per-run name.
	pub role:          Option<String>,
	/// The subagent that runs it, for a nested one (`A` of `A.B`).
	pub parent:        Option<String>,
	/// Its tray card's node, while it has one.
	pub card:          Option<String>,
	/// Its state; `None` at rest (an `idle` or `parked` row).
	pub status:        Option<Status>,
	/// Runs, but only waits on its own agents or jobs.
	pub waiting:       bool,
	/// What it was asked, on one line.
	pub task:          String,
	/// Its whole assignment, when the transcript or the closer look holds it.
	pub assignment:    Option<String>,
	/// Its model.
	pub model:         Option<String>,
	/// Its compact model label, without the provider or the effort.
	pub display:       String,
	/// Thinking effort, if reported by the agent row or its live tray card.
	pub thinking:      Option<String>,
	/// The tool it runs now and what for.
	pub tool:          Option<(String, String)>,
	/// Its card's call line: the call it runs or last made.
	pub call:          Option<Call>,
	/// Its latest operations, oldest first.
	pub events:        Vec<Event>,
	/// How many tools it called.
	pub tools:         Option<u64>,
	/// Tokens its run used.
	pub tokens:        Option<u64>,
	/// What its run cost (USD).
	pub cost:          Option<f64>,
	/// How full its context is, 0 to 1.
	pub context:       Option<f64>,
	/// omp's words for [`Self::context`] (`42K / 200K`).
	pub context_label: Option<String>,
	/// Its run clock.
	pub clock:         Option<Clock>,
	/// Epoch ms of its last operation.
	pub acted:         Option<f64>,
	/// Why it failed, one line.
	pub why:           Option<String>,
	/// Its card has a closer look (`tray.peek` on it does something).
	pub look:          bool,
	/// Whether `tray.open` shows its transcript; `None` until omp says
	/// (its closer look's Open button).
	pub openable:      Option<bool>,
	/// What its card offers now.
	pub acts:          Acts,
}

/// The actions an agent's tray card offers now, by omp's own buttons and
/// menu; a read-only tray offers only [`Self::thread`] and [`Self::peek`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Acts {
	/// `agent.steer`: address the composer's draft to it.
	pub steer:  bool,
	/// `tray.stop`: stop its turn (`tray.kill` held).
	pub stop:   bool,
	/// `tray.model`: switch its model for the session.
	pub model:  bool,
	/// `tray.retry`: run its failed assignment again.
	pub retry:  bool,
	/// `tray.thread`: its result or log in the conversation.
	pub thread: bool,
	/// `tray.peek`: its closer look.
	pub peek:   bool,
}

/// A card's call line (`omp.tray.doing`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Call {
	/// The call's tool as a verb (`Edit`); empty when the line is plain text.
	pub tool:    String,
	/// What the call acts on, else the plain text.
	pub text:    String,
	/// Lines the finished call added.
	pub added:   u32,
	/// Lines the finished call removed.
	pub removed: u32,
	/// The finished call failed.
	pub failed:  bool,
}

/// One operation (`omp.agent.ev`, `omp.tray.ev`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Event {
	/// `ok`, `err` or `run`.
	pub state: String,
	/// Its tool.
	pub tool:  String,
	/// What it acted on.
	pub text:  String,
}

/// A run clock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Clock {
	/// Elapsed ms when the snapshot was read.
	pub ms:      f64,
	/// Still counting.
	pub running: bool,
}

impl Clock {
	/// Advance on the document clock, just like the transcript's timers.
	pub fn anchored(self, at: f64) -> tern_surface::clock::Timer {
		use tern_surface::clock::{Format, Timer};
		Timer::new(at, self.ms, (!self.running).then_some(self.ms), Format::Clock)
	}
}

/// The done card: finished agents without a card of their own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Done {
	/// How many it stands for.
	pub count:   u64,
	/// Up to three names, then `+N`.
	pub names:   String,
	/// Its closer look's rows, newest first; empty while that look is shut.
	pub entries: Vec<DoneEntry>,
}

/// One finished agent in the done card's closer look.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DoneEntry {
	/// Its id.
	pub id:       String,
	/// Its name.
	pub name:     String,
	/// How it ended.
	pub status:   Status,
	/// `opus-4.5 · 4m 12s · 38 tools · $0.12`.
	pub meta:     String,
	/// Its last output or result line.
	pub line:     String,
	/// `tray.open` on it shows its transcript.
	pub openable: bool,
}

/// What `doc` shows at surface clock `now`.
#[must_use]
pub(super) fn read(doc: &Document, now: u64) -> Snapshot {
	read_with_clocks(doc, now, |_| None)
}

/// When the panel opens between frames, a mounted row's timer has already
/// advanced on the UI clock. Offscreen rows fall back to the wire age.
pub(super) fn read_with_clocks(
	doc: &Document,
	now: u64,
	elapsed: impl Fn(&str) -> Option<f64>,
) -> Snapshot {
	let tray_node = tray(doc);
	let peek = tray_node.and_then(|t| doc.children(t).find(|n| role(n) == Some(PEEK)));
	let peek_ref = peek
		.and_then(|p| str_of(p, "ref"))
		.filter(|r| !r.is_empty());
	let tray = tray_node.map(|t| Tray {
		node:     t.id().to_owned(),
		readonly: flag(t, "readonly"),
		hub:      flag(t, "hub"),
		peek:     peek_ref.or_else(|| str_of(t, "peek")).map(str::to_owned),
	});
	let readonly = tray.as_ref().is_some_and(|t| t.readonly);
	let mut cards = HashMap::default();
	let mut group = None;
	for card in tray_node
		.into_iter()
		.flat_map(|t| doc.children(t))
		.filter(|n| role(n) == Some(CARD))
	{
		match (str_of(card, "item"), str_of(card, "ref")) {
			(Some("agent"), Some(id)) => {
				cards.insert(id, card);
			},
			(Some("done"), _) => group = Some(card),
			_ => {},
		}
	}
	let agents = discover::discover(doc)
		.into_iter()
		.map(|found| {
			let row = doc.get(&found.node).filter(|n| n.kind() == Kind::Agent);
			let mut agent = Agent::found(found);
			if let Some(row) = row {
				agent.row(row, now);
			}
			if let Some(card) = cards.get(agent.id.as_str()) {
				agent.card(doc, card, now, readonly, &elapsed);
			}
			if let Some(clock) = &mut agent.clock
				&& clock.running
				&& let Some(ms) = row.and_then(|n| elapsed(n.id()))
			{
				clock.ms = ms;
			}
			if let Some(p) = peek.filter(|_| peek_ref == Some(agent.id.as_str())) {
				agent.peek(doc, p);
			}
			agent.resolve_model();
			agent
		})
		.collect();
	let done = group.map(|c| done(doc, c, peek.filter(|_| peek_ref == Some("done"))));
	Snapshot { tray, agents, done }
}

impl Agent {
	/// What [`discover`] found.
	fn found(found: Found) -> Self {
		Self {
			status: status_of_row(&found.status),
			events: found
				.events
				.into_iter()
				.map(|(state, tool, text)| Event { state, tool, text })
				.collect(),
			id: found.id,
			name: found.name,
			parent: found.parent,
			task: found.task,
			assignment: found.assignment,
			tool: found.tool,
			tools: found.tools,
			..Self::default()
		}
	}

	/// A live card describes the current pick, which can be newer than the
	/// last Task snapshot. The full pick (including “was …”) stays on hover.
	fn resolve_model(&mut self) {
		let Some(raw) = &self.model else { return };
		let picked = raw
			.split_once(" (was ")
			.map_or(raw.as_str(), |(pick, _)| pick);
		let (id, level) = picked
			.split_once(" · ")
			.map_or((picked, None), |(m, l)| (m, Some(l)));
		self.display = crate::agent_snapshot::normalize_model(id, "omp").1;
		if let Some(level) = level {
			self.thinking = Some(level.to_owned());
		}
		if let Some(level) = self.thinking.as_mut() {
			if let Some(value) = level.strip_prefix("thinking") {
				*level = value.to_owned();
			}
			if let Some(first) = level.get_mut(..1) {
				first.make_ascii_uppercase();
			}
		}
	}

	/// What its transcript row (`agent`) adds.
	fn row(&mut self, row: &Node, now: u64) {
		self.role = str_of(row, "agent")
			.filter(|s| !s.is_empty() && *s != self.name)
			.map(str::to_owned);
		self.model = str_of(row, "model")
			.filter(|m| !m.is_empty())
			.map(str::to_owned);
		self.thinking = str_of(row, "thinking").map(str::to_owned);
		let Some(stats) = row.prop("stats") else {
			return;
		};
		let num = |key: &str| stats.get(key).and_then(Value::as_f64);
		self.tokens = num("tokens").filter(|t| *t > 0.0).map(|t| t as u64);
		self.cost = num("cost").filter(|c| *c > 0.0);
		// omp sends a fraction, an older one a percentage.
		self.context = num("context").map(|c| if c > 1.0 { c / 100.0 } else { c }.clamp(0.0, 1.0));
		self.context_label = stats
			.get("contextLabel")
			.and_then(Value::as_str)
			.map(str::to_owned);
		let live = matches!(self.status, Some(Status::Running | Status::Queued));
		self.clock = match (live, row.nested_age_at("stats", now), num("took")) {
			(true, Some(age), _) => Some(Clock { ms: age.max(0) as f64, running: true }),
			(false, _, Some(took)) => Some(Clock { ms: took.max(0.0), running: false }),
			(false, Some(age), None) => Some(Clock { ms: age.max(0) as f64, running: false }),
			_ => None,
		};
	}

	/// What its tray card adds; the dock is live, so its state wins.
	fn card(
		&mut self,
		doc: &Document,
		card: &Node,
		now: u64,
		readonly: bool,
		elapsed: &impl Fn(&str) -> Option<f64>,
	) {
		self.card = Some(card.id().to_owned());
		if let Some(status) = str_of(card, "status").and_then(Status::known) {
			self.status = Some(status);
		}
		self.waiting = flag(card, "waiting");
		self.acted = card.prop("acted").and_then(Value::as_f64);
		self.look = card.prop("look").and_then(Value::as_bool) != Some(false);
		self.why = first(doc, card, |n| role(n) == Some("omp.tray.why"))
			.map(|n| leaf_text(doc, n))
			.filter(|t| !t.is_empty());
		self.call = first(doc, card, |n| role(n) == Some("omp.tray.doing")).map(|d| call(doc, d));
		if let Some(call) = &self.call
			&& self.task.is_empty()
			&& call.tool.is_empty()
		{
			self.task.clone_from(&call.text);
		}
		if let Some(pick) = first(doc, card, |n| role(n) == Some("omp.tray.model"))
			.map(|n| leaf_text(doc, n))
			.filter(|t| !t.is_empty())
		{
			if self.thinking.is_some()
				&& let Some(previous) = &self.model
			{
				let id = pick.split_once(" · ").map_or(pick.as_str(), |(id, _)| id);
				if previous.rsplit('/').next() != id.rsplit('/').next() {
					self.thinking = None;
				}
			}
			self.model = Some(pick);
		}
		if self.tools.is_none() {
			self.tools = first(doc, card, |n| role(n) == Some("omp.tray.tools")).and_then(|n| {
				leaf_text(doc, n)
					.trim_start_matches('/')
					.trim()
					.parse()
					.ok()
			});
		}
		if let Some(stats) = first(doc, card, |n| role(n) == Some("omp.tray.stats")) {
			self.card_stats(&leaf_text(doc, stats));
		}
		if let Some(time) = first(doc, card, |n| role(n) == Some("omp.tray.time")) {
			let stopped = time.prop("stopped").and_then(Value::as_f64);
			self.clock = match (stopped, time.age_at(now)) {
				(Some(ms), _) => Some(Clock { ms: ms.max(0.0), running: false }),
				(None, Some(age)) => Some(Clock {
					ms:      elapsed(time.id()).unwrap_or(age.max(0) as f64),
					running: true,
				}),
				(None, None) => self.clock,
			};
		}
		self.acts = acts(doc, card, self.look, readonly);
	}

	/// The figures a card's stats line (`22% · $0.12`, `12K tok`) gives where
	/// the row gave none: omp writes context fill, tokens and cost so.
	fn card_stats(&mut self, text: &str) {
		for part in text.split(" · ").map(str::trim) {
			if let Some(pct) = part.strip_suffix('%').and_then(|p| p.parse::<f64>().ok()) {
				self.context.get_or_insert((pct / 100.0).clamp(0.0, 1.0));
			} else if let Some(tokens) = part.strip_suffix(" tok").and_then(compact) {
				self.tokens.get_or_insert(tokens);
			} else if let Some(cost) = part.strip_prefix('$').and_then(|c| c.parse::<f64>().ok()) {
				self.cost.get_or_insert(cost);
			}
		}
	}

	/// What the tray's closer look on it adds.
	fn peek(&mut self, doc: &Document, peek: &Node) {
		if self.assignment.is_none() {
			self.assignment = first(doc, peek, |n| role(n) == Some("omp.tray.peek.task"))
				.map(|n| leaf_text(doc, n))
				.filter(|t| !t.is_empty());
		}
		let tail: Vec<Event> = first(doc, peek, |n| role(n) == Some("omp.tray.tail"))
			.into_iter()
			.flat_map(|t| doc.children(t))
			.filter(|ev| role(ev) == Some("omp.tray.ev"))
			.map(|ev| Event {
				state: str_of(ev, "state").unwrap_or("ok").to_owned(),
				tool:  first(doc, ev, |n| role(n) == Some("omp.tray.ev.tool"))
					.map_or_default(|n| leaf_text(doc, n)),
				text:  first(doc, ev, |n| role(n) == Some("omp.tray.ev.text"))
					.map_or_default(|n| leaf_text(doc, n)),
			})
			.collect();
		if !tail.is_empty() {
			self.events = tail;
		}
		self.openable =
			Some(first(doc, peek, |n| click(n).is_some_and(|a| a.0 == "tray.open")).is_some());
	}
}

/// A transcript row's `status` (`pending`, `aborted`, …); `None` at rest.
fn status_of_row(status: &str) -> Option<Status> {
	Status::of_agent(status).or_else(|| Status::known(status))
}

/// A card's call line: omp's strong verb span, then ` subject`, and its
/// outcome spans (`+42`, `−12` or `failed`).
fn call(doc: &Document, doing: &Node) -> Call {
	let mut out = Call::default();
	let line = first(doc, doing, |n| role(n) == Some("omp.tray.call"));
	let spans = line.and_then(|n| n.prop("spans")).and_then(Value::as_array);
	match spans.map(Vec::as_slice) {
		Some([verb, rest @ ..]) if verb.get("s").and_then(Value::as_str) == Some("strong") => {
			out.tool = verb
				.get("t")
				.and_then(Value::as_str)
				.unwrap_or_default()
				.to_owned();
			out.text = rest
				.iter()
				.filter_map(|s| s.get("t").and_then(Value::as_str))
				.collect::<String>()
				.trim()
				.to_owned();
		},
		_ => {
			out.text = line
				.unwrap_or(doing)
				.prop("spans")
				.map_or_else(|| leaf_text(doc, doing), plain)
		},
	}
	let outcome = first(doc, doing, |n| role(n) == Some("omp.tray.outcome"));
	for span in outcome
		.and_then(|n| n.prop("spans"))
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
	{
		let t = span
			.get("t")
			.and_then(Value::as_str)
			.unwrap_or_default()
			.trim();
		if t == "failed" {
			out.failed = true;
		} else if let Some(n) = t.strip_prefix('+').and_then(|n| n.parse().ok()) {
			out.added = n;
		} else if let Some(n) = t.strip_prefix(['−', '-']).and_then(|n| n.parse().ok()) {
			out.removed = n;
		}
	}
	out
}

/// What card `card` offers: its menu's (`actions.menu` ids) and its face's
/// buttons (`omp.tray.acts`).
fn acts(doc: &Document, card: &Node, look: bool, readonly: bool) -> Acts {
	let mut acts = Acts { peek: look, model: flag(card, "switchModel"), ..Acts::default() };
	let menu = card
		.prop("actions")
		.and_then(|a| a.get("menu"))
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(|item| item.get("id").and_then(Value::as_str));
	let buttons = first(doc, card, |n| role(n) == Some("omp.tray.acts"))
		.into_iter()
		.flat_map(|row| doc.children(row))
		.filter_map(|b| click(b).map(|(name, _)| name));
	for act in menu
		.map(|id| id.split_once('=').map_or(id, |(name, _)| name))
		.chain(buttons)
	{
		match act {
			"agent.steer" => acts.steer = true,
			"tray.stop" => acts.stop = true,
			"tray.model" => acts.model = true,
			"tray.retry" => acts.retry = true,
			"tray.thread" => acts.thread = true,
			_ => {},
		}
	}
	if readonly {
		Acts { thread: acts.thread, peek: acts.peek, ..Acts::default() }
	} else {
		acts
	}
}

/// The done card and, while its closer look is open, its rows.
fn done(doc: &Document, card: &Node, peek: Option<&Node>) -> Done {
	let entries: Vec<DoneEntry> = peek
		.and_then(|p| first(doc, p, |n| role(n) == Some("omp.tray.done")))
		.into_iter()
		.flat_map(|list| doc.children(list))
		.filter(|row| role(row) == Some("omp.tray.done.item"))
		.filter_map(|row| {
			let text =
				|r: &str| first(doc, row, |n| role(n) == Some(r)).map_or_default(|n| leaf_text(doc, n));
			Some(DoneEntry {
				id:       str_of(row, "ref").filter(|r| !r.is_empty())?.to_owned(),
				name:     text("omp.tray.name"),
				status:   str_of(row, "status")
					.and_then(Status::known)
					.unwrap_or(Status::Done),
				meta:     text("omp.tray.meta"),
				line:     text("omp.tray.line"),
				openable: click(row).is_some_and(|(name, _)| name == "tray.open"),
			})
		})
		.collect();
	let count = card
		.prop("count")
		.and_then(Value::as_u64)
		.unwrap_or(1)
		.max(entries.len() as u64);
	Done {
		count,
		names: first(doc, card, |n| role(n) == Some("omp.tray.doing"))
			.map_or_default(|n| leaf_text(doc, n)),
		entries,
	}
}

/// A node's click action as name and value (`tray.open`, `Map`).
fn click(node: &Node) -> Option<(&str, &str)> {
	let act = node.prop("actions")?.get("click")?.as_str()?;
	Some(act.split_once('=').unwrap_or((act, "")))
}

/// Whether bool prop `key` is set.
fn flag(node: &Node, key: &str) -> bool {
	node.prop(key).and_then(Value::as_bool) == Some(true)
}

/// A compact count (`950`, `12K`, `1.2M`).
fn compact(text: &str) -> Option<u64> {
	let text = text.trim();
	let (num, scale) = match text.chars().last()? {
		'K' | 'k' => (&text[..text.len() - 1], 1e3),
		'M' | 'm' => (&text[..text.len() - 1], 1e6),
		'B' | 'b' => (&text[..text.len() - 1], 1e9),
		_ => (text, 1.0),
	};
	let n: f64 = num.replace(',', "").parse().ok()?;
	(n >= 0.0).then(|| (n * scale).round() as u64)
}

#[cfg(test)]
mod tests {
	use serde_json::json;
	use stencil_term::{Config, Screen};

	use super::*;

	fn screen(main: Value, dock: Value) -> Screen {
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		let send = |screen: &mut Screen, verb: &str, body: Value| {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		};
		send(&mut screen, "o", json!({"id": "s1", "mode": "inline", "role": "omp.session"}));
		send(
			&mut screen,
			"f",
			json!({"sf": "s1", "s": 1, "ops": [
				["add", "main", "s1", null, {"id": "main", "k": "col", "c": main}],
				["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": dock}],
			]}),
		);
		screen
	}

	fn snapshot(main: Value, dock: Value) -> Snapshot {
		let screen = screen(main, dock);
		read(screen.surfaces().live().expect("surface").doc(), 0)
	}

	fn agent<'a>(snap: &'a Snapshot, id: &str) -> &'a Agent {
		snap.agents.iter().find(|a| a.id == id).expect("agent")
	}

	#[test]
	fn rows_and_cards_merge_by_id_with_nesting_and_row_stats() {
		let main = json!([{"id": "t", "k": "tool", "p": {"name": "task", "status": "running"}, "c": [
			{"id": "a", "k": "agent", "p": {
				"name": "Audit", "task": "Review auth", "status": "running", "model": "anthropic/opus",
				"stats": {"tools": 4, "tokens": 12000, "cost": 0.12, "context": 0.4, "contextLabel": "80K / 200K", "age": 9000}
			}},
			{"id": "n", "k": "agent", "p": {"name": "Audit>Trace", "status": "aborted", "stats": {"took": 4100}}},
			{"id": "p", "k": "agent", "p": {"name": "Idle", "status": "parked"}}
		]}]);
		let dock = json!([{"id": "tray", "k": "col", "p": {"role": "omp.tray", "hub": true}, "c": [
			{"id": "c-a", "k": "col", "p": {"role": "omp.tray.card", "item": "agent", "ref": "Audit", "status": "running", "waiting": true, "acted": 5.0,
				"actions": {"menu": [{"id": "agent.steer=Audit"}, {"id": "tray.stop=Audit"}, {"id": "tray.kill=Audit"}, {"id": "tray.model=Audit"}]}}, "c": [
				{"id": "c-a.d", "k": "row", "p": {"role": "omp.tray.doing"}, "c": [
					{"id": "c-a.call", "k": "text", "p": {"role": "omp.tray.call", "spans": [{"t": "Edit", "s": "strong"}, {"t": " tray.tsx"}]}},
					{"id": "c-a.out", "k": "text", "p": {"role": "omp.tray.outcome", "spans": [{"t": "+42", "s": "success mono"}, {"t": " "}, {"t": "−12", "s": "error mono"}]}}
				]}
			]}
		]}]);
		let snap = snapshot(main, dock);
		let ids: Vec<&str> = snap.agents.iter().map(|a| a.id.as_str()).collect();
		assert_eq!(ids, ["Audit", "Audit.Trace", "Idle"]);
		let audit = agent(&snap, "Audit");
		assert_eq!(audit.card.as_deref(), Some("c-a"));
		assert_eq!((audit.status, audit.waiting), (Some(Status::Running), true));
		assert_eq!((audit.tools, audit.tokens, audit.cost), (Some(4), Some(12000), Some(0.12)));
		assert_eq!((audit.context, audit.context_label.as_deref()), (Some(0.4), Some("80K / 200K")));
		assert_eq!(audit.clock.map(|c| c.anchored(125.).value(1125.)), Some(10_000.0));
		assert_eq!(
			audit.call,
			Some(Call {
				tool:    "Edit".into(),
				text:    "tray.tsx".into(),
				added:   42,
				removed: 12,
				failed:  false,
			})
		);
		assert_eq!(audit.acts, Acts {
			steer: true,
			stop: true,
			model: true,
			peek: true,
			..Acts::default()
		});
		assert_eq!(audit.openable, None);
		let trace = agent(&snap, "Audit.Trace");
		assert_eq!((trace.parent.as_deref(), trace.status), (Some("Audit"), Some(Status::Stopped)));
		assert_eq!(trace.clock, Some(Clock { ms: 4100.0, running: false }));
		assert_eq!(agent(&snap, "Idle").status, None);
		assert_eq!(snap.tray.as_ref().map(|t| (t.node.as_str(), t.hub)), Some(("tray", true)));
	}

	#[test]
	fn a_tray_only_failed_card_reads_its_face_and_a_readonly_tray_offers_no_changes() {
		let card = |readonly: bool| {
			json!([{"id": "tray", "k": "col", "p": {"role": "omp.tray", "readonly": readonly, "peek": "Lint"}, "c": [
				{"id": "c", "k": "col", "p": {"role": "omp.tray.card", "item": "agent", "ref": "Lint", "status": "failed", "look": false}, "c": [
					{"id": "d", "k": "row", "p": {"role": "omp.tray.doing"}, "c": [
						{"id": "dc", "k": "text", "p": {"role": "omp.tray.call", "spans": [{"t": "Rate limited"}]}}
					]},
					{"id": "h", "k": "row", "p": {"role": "omp.tray.head"}, "c": [
						{"id": "tm", "k": "elapsed", "p": {"role": "omp.tray.time", "age": 61000, "stopped": 61000}},
						{"id": "tl", "k": "row", "p": {"role": "omp.tray.tools"}, "c": [
							{"id": "tlc", "k": "text", "p": {"spans": [{"t": "/", "s": "dim"}, {"t": "38"}]}}
						]}
					]},
					{"id": "m", "k": "row", "p": {"role": "omp.tray.meta"}, "c": [
						{"id": "mm", "k": "text", "p": {"role": "omp.tray.model", "text": "opus-4.5 · high"}},
						{"id": "ms", "k": "text", "p": {"role": "omp.tray.stats", "text": "1.2M tok · $0.84"}}
					]},
					{"id": "w", "k": "text", "p": {"role": "omp.tray.why", "text": "429 quota"}},
					{"id": "acts", "k": "row", "p": {"role": "omp.tray.acts"}, "c": [
						{"id": "r", "k": "button", "p": {"text": "Retry", "actions": {"click": "tray.retry=Lint"}}},
						{"id": "l", "k": "button", "p": {"text": "Log", "actions": {"click": "tray.thread=Lint"}}}
					]}
				]}
			]}])
		};
		let snap = snapshot(json!([]), card(false));
		let lint = agent(&snap, "Lint");
		assert_eq!((lint.status, lint.look), (Some(Status::Failed), false));
		assert_eq!((lint.task.as_str(), lint.why.as_deref()), ("Rate limited", Some("429 quota")));
		assert_eq!(lint.call.as_ref().map(|c| c.tool.as_str()), Some(""));
		assert_eq!(
			(lint.tools, lint.tokens, lint.cost, lint.context),
			(Some(38), Some(1_200_000), Some(0.84), None)
		);
		assert_eq!(lint.model.as_deref(), Some("opus-4.5 · high"));
		assert_eq!(lint.display, "Opus 4.5");
		assert_eq!(lint.thinking.as_deref(), Some("High"));
		assert_eq!(lint.clock.map(|c| c.anchored(125.).value(5125.)), Some(61000.0));
		assert_eq!(lint.acts, Acts { retry: true, thread: true, ..Acts::default() });
		// The closer look named in the tray's `peek` without its node yet.
		assert_eq!(snap.tray.and_then(|t| t.peek).as_deref(), Some("Lint"));
		let readonly = snapshot(json!([]), card(true));
		assert_eq!(agent(&readonly, "Lint").acts, Acts { thread: true, ..Acts::default() });
	}

	#[test]
	fn the_done_card_lists_its_agents_only_while_its_look_is_open() {
		let dock = |open: bool| {
			let mut kids = vec![
				json!({"id": "dc", "k": "col", "p": {"role": "omp.tray.card", "item": "done", "ref": "done", "status": "done", "count": 3}, "c": [
					{"id": "dn", "k": "text", "p": {"role": "omp.tray.doing", "spans": [{"t": "Map, Lint, Audit"}]}}
				]}),
			];
			if open {
				kids.push(json!({"id": "pk", "k": "col", "p": {"role": "omp.tray.peek", "ref": "done"}, "c": [
					{"id": "dl", "k": "col", "p": {"role": "omp.tray.done"}, "c": [
						{"id": "e1", "k": "row", "p": {"role": "omp.tray.done.item", "ref": "Map", "status": "failed", "actions": {"click": "tray.open=Map"}}, "c": [
							{"id": "e1n", "k": "text", "p": {"role": "omp.tray.name", "text": "Map"}},
							{"id": "e1m", "k": "text", "p": {"role": "omp.tray.meta", "spans": [{"t": "opus · 4m 12s", "s": "dim"}]}},
							{"id": "e1l", "k": "text", "p": {"role": "omp.tray.line", "text": "Mapped 12 files"}}
						]},
						{"id": "e2", "k": "row", "p": {"role": "omp.tray.done.item", "ref": "Lint"}}
					]}
				]}));
			}
			json!([{"id": "tray", "k": "col", "p": {"role": "omp.tray"}, "c": kids}])
		};
		let shut = snapshot(json!([]), dock(false)).done.expect("done");
		assert_eq!((shut.count, shut.names.as_str(), shut.entries.len()), (3, "Map, Lint, Audit", 0));
		let open = snapshot(json!([]), dock(true)).done.expect("done");
		assert_eq!(open.count, 3);
		assert_eq!(open.entries[0], DoneEntry {
			id:       "Map".into(),
			name:     "Map".into(),
			status:   Status::Failed,
			meta:     "opus · 4m 12s".into(),
			line:     "Mapped 12 files".into(),
			openable: true,
		});
		assert_eq!((open.entries[1].status, open.entries[1].openable), (Status::Done, false));
	}

	#[test]
	fn an_open_agent_look_supplies_its_task_tail_and_openability() {
		let dock = json!([{"id": "tray", "k": "col", "p": {"role": "omp.tray"}, "c": [
			{"id": "c", "k": "col", "p": {"role": "omp.tray.card", "item": "agent", "ref": "Map", "status": "done"}},
			{"id": "pk", "k": "col", "p": {"role": "omp.tray.peek", "ref": "Map"}, "c": [
				{"id": "ph", "k": "row", "p": {"role": "omp.tray.peek.head"}, "c": [
					{"id": "b", "k": "button", "p": {"text": "Dismiss", "actions": {"click": "tray.dismiss=Map"}}}
				]},
				{"id": "pt", "k": "text", "p": {"role": "omp.tray.peek.task", "text": "Map the crate"}},
				{"id": "tail", "k": "col", "p": {"role": "omp.tray.tail"}, "c": [
					{"id": "ev", "k": "row", "p": {"role": "omp.tray.ev", "state": "err"}, "c": [
						{"id": "evt", "k": "text", "p": {"role": "omp.tray.ev.tool", "text": "Read"}},
						{"id": "evx", "k": "text", "p": {"role": "omp.tray.ev.text", "text": "lib.rs"}}
					]}
				]}
			]}
		]}]);
		let snap = snapshot(json!([]), dock);
		let map = agent(&snap, "Map");
		assert_eq!(map.assignment.as_deref(), Some("Map the crate"));
		assert_eq!(map.events, [Event {
			state: "err".into(),
			tool:  "Read".into(),
			text:  "lib.rs".into(),
		}]);
		assert_eq!(map.openable, Some(false));
		assert_eq!(snap.tray.and_then(|t| t.peek).as_deref(), Some("Map"));
	}

	#[test]
	fn a_new_pick_does_not_inherit_the_old_models_effort() {
		let main = json!([{"id":"a","k":"agent","p":{"name":"Build","model":"anthropic/claude-opus-5-5","thinking":"thinkingMedium","status":"running"}}]);
		let pick = |model: &str| {
			snapshot(
				main.clone(),
				json!([
					{"id":"tray","k":"col","p":{"role":"omp.tray"},"c":[
						{"id":"card","k":"col","p":{"role":"omp.tray.card","item":"agent","ref":"Build","status":"running"},"c":[
							{"id":"m","k":"text","p":{"role":"omp.tray.model","text":model}}
						]}
					]}
				]),
			)
		};
		let old = pick("claude-opus-5-5");
		assert_eq!(old.agents[0].thinking.as_deref(), Some("Medium"));
		let changed = pick("claude-sonnet-5-5");
		assert_eq!(changed.agents[0].thinking, None);
		let live = pick("claude-sonnet-5-5 · low (was opus-5.5)");
		assert_eq!(live.agents[0].display, "Sonnet 5.5");
		assert_eq!(live.agents[0].thinking.as_deref(), Some("Low"));
	}

	#[test]
	fn the_stamp_follows_agent_rows_and_the_tray_and_not_streaming_text() {
		let main = json!([
			{"id": "say", "k": "text", "p": {"text": "Looking"}},
			{"id": "t", "k": "tool", "p": {"name": "task"}, "c": [
				{"id": "a", "k": "agent", "p": {"name": "Audit", "status": "running"}, "c": [
					{"id": "tail", "k": "col", "p": {"role": "omp.agent.tail"}}
				]}
			]}
		]);
		let dock = json!([
			{"id": "ed", "k": "editor", "p": {"text": ""}},
			{"id": "tray", "k": "col", "p": {"role": "omp.tray"}, "c": [
				{"id": "c-a", "k": "col", "p": {"role": "omp.tray.card", "item": "agent", "ref": "Audit", "status": "running"}}
			]}
		]);
		let mut screen = screen(main, dock);
		let mut seq = 1;
		let mut seen = {
			let s = screen.surfaces().live().expect("surface");
			stamp(s.key(), s.doc())
		};
		// Applies `ops`; whether the stamp moved, and the agents read then.
		let mut step = |screen: &mut Screen, ops: Value| {
			seq += 1;
			let frame = json!({"sf": "s1", "s": seq, "ops": ops});
			screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
			let s = screen.surfaces().live().expect("surface");
			let now = stamp(s.key(), s.doc());
			let ids: Vec<String> = read(s.doc(), 0).agents.into_iter().map(|a| a.id).collect();
			(std::mem::replace(&mut seen, now) != now, ids)
		};
		let quiet = |moved: (bool, Vec<String>)| assert!(!moved.0, "{:?}", moved.1);
		quiet(step(&mut screen, json!([["text", "say", "append", " around"]])));
		quiet(step(&mut screen, json!([["text", "ed", "append", "typing"]])));
		quiet(step(&mut screen, json!([["set", "t", {"status": "running"}]])));
		quiet(step(
			&mut screen,
			json!([
				["add", "more", "main", null, {"id": "more", "k": "text", "p": {"text": "…"}}],
				["move", "more", "main", "say"],
				["del", "more"]
			]),
		));
		let audit = || (true, vec!["Audit".to_owned()]);
		assert_eq!(
			step(
				&mut screen,
				json!([["add", "ev", "tail", null,
				{"id": "ev", "k": "row", "p": {"role": "omp.agent.ev"}, "c": [{"id": "evt", "k": "text", "p": {"text": "Read"}}]}]])
			),
			audit()
		);
		assert_eq!(step(&mut screen, json!([["text", "evt", "append", " lib.rs"]])), audit());
		assert_eq!(step(&mut screen, json!([["set", "a", {"status": "done"}]])), audit());
		assert_eq!(
			step(
				&mut screen,
				json!([["add", "t2", "main", null, {"id": "t2", "k": "tool", "c": [
					{"id": "b", "k": "agent", "p": {"name": "Lint", "status": "running"}}
				]}]])
			),
			(true, vec!["Audit".to_owned(), "Lint".to_owned()])
		);
		assert_eq!(
			step(&mut screen, json!([["move", "t2", "main", "t"]])),
			(true, vec!["Lint".to_owned(), "Audit".to_owned()])
		);
		assert_eq!(step(&mut screen, json!([["del", "t2"]])), audit());
		assert_eq!(step(&mut screen, json!([["set", "c-a", {"status": "done"}]])), audit());
		assert_eq!(step(&mut screen, json!([["del", "tray"]])), audit());
		quiet(step(&mut screen, json!([["text", "ed", "append", " more"]])));

		// A snapshot replayed is another document: its stamp is new, what
		// it reads the same.
		let s = screen.surfaces().live().expect("surface");
		let before = read(s.doc(), 0);
		let config = Config { surfaces: true, ..Config::default() };
		let copy = Screen::restore(&screen.save(), config).expect("restores");
		let s = copy.surfaces().iter().last().expect("surface");
		assert_ne!(stamp(s.key(), s.doc()), seen);
		assert_eq!(read(s.doc(), 0).agents, before.agents);
	}

	#[test]
	fn a_plain_chat_reads_empty() {
		assert_eq!(snapshot(json!([]), json!([])), Snapshot::default());
	}

	#[test]
	fn compact_counts() {
		assert_eq!(compact("950"), Some(950));
		assert_eq!(compact("12K"), Some(12_000));
		assert_eq!(compact("1.2M"), Some(1_200_000));
		assert_eq!(compact("x"), None);
	}
}
