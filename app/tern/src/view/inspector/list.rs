//! The filtered forest is a projection of the current snapshot, never another
//! registry. Sorting moves siblings together with their descendants.

use std::{borrow::Cow, fmt::Write as _};

use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use tern_surface::fleet::Status;

use super::model::{Agent, Done, DoneEntry, Snapshot};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
	#[default]
	All,
	Live,
	Failed,
	Done,
}

impl Filter {
	pub const ALL: [Self; 4] = [Self::All, Self::Live, Self::Failed, Self::Done];

	pub fn label(self) -> Cow<'static, str> {
		match self {
			Self::All => tr!("stage.inspector.filter_all"),
			Self::Live => tr!("stage.inspector.filter_live"),
			Self::Failed => tr!("stage.inspector.filter_failed"),
			Self::Done => tr!("stage.inspector.filter_done"),
		}
	}

	pub fn of(agent: &Agent) -> Self {
		Self::status(agent.status)
	}

	fn status(status: Option<Status>) -> Self {
		match status {
			Some(Status::Running | Status::Queued) => Self::Live,
			Some(Status::Failed) => Self::Failed,
			_ => Self::Done,
		}
	}
}

/// History can also name agents already in the transcript. Count those
/// once, and don't assign hidden outcomes to a bucket we haven't seen.
#[derive(Default)]
pub(super) struct History<'a> {
	pub counts:  [usize; 4],
	/// The done card, while it holds or may hold what the filter asks for.
	pub group:   Option<&'a Done>,
	/// How many agents [`Self::group`]'s row stands for.
	pub count:   u64,
	pub entries: Vec<&'a DoneEntry>,
}

pub(super) fn history<'a>(data: &'a Snapshot, options: &Options) -> History<'a> {
	let mut out = History::default();
	for a in &data.agents {
		out.counts[Filter::of(a) as usize] += 1;
	}
	let Some(group) = data.done.as_ref() else {
		return out;
	};
	if group.entries.is_empty() {
		// Shut, it names its agents but not how each ended: opening it is
		// the way to the finished and failed ones it holds.
		if options.filter != Filter::Live {
			out.group = Some(group);
			out.count = group.count;
		}
		return out;
	}
	let mut known: HashSet<_> = data.agents.iter().map(|a| a.id.as_str()).collect();
	let query = options.query.trim().to_lowercase();
	for entry in &group.entries {
		if !known.insert(&entry.id) {
			continue;
		}
		let state = Filter::status(Some(entry.status));
		out.counts[state as usize] += 1;
		if options.filter != Filter::All && options.filter != state {
			continue;
		}
		if !query.is_empty() {
			let text =
				format!("{} {} {} {}", entry.id, entry.name, entry.line, entry.meta).to_lowercase();
			if !query.split_whitespace().all(|word| text.contains(word)) {
				continue;
			}
		}
		out.entries.push(entry);
	}
	if options.filter == Filter::All && query.is_empty() {
		out.group = Some(group);
		out.count = group.count;
	} else if !out.entries.is_empty() {
		out.group = Some(group);
		out.count = out.entries.len() as u64;
	}
	out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Sort {
	#[default]
	Status,
	Recent,
	Name,
}

impl Sort {
	pub fn label(self) -> Cow<'static, str> {
		match self {
			Self::Status => tr!("stage.inspector.sort_status"),
			Self::Recent => tr!("stage.inspector.sort_recent"),
			Self::Name => tr!("stage.inspector.sort_name"),
		}
	}

	/// The whole "Sort by …" phrase, so each language words it as a unit.
	pub fn title(self) -> Cow<'static, str> {
		match self {
			Self::Status => tr!("stage.inspector.sort_by_status"),
			Self::Recent => tr!("stage.inspector.sort_by_recent"),
			Self::Name => tr!("stage.inspector.sort_by_name"),
		}
	}
}

#[derive(Default)]
pub(super) struct Options {
	pub filter: Filter,
	pub query:  String,
	pub sort:   Sort,
	pub folded: HashSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Row {
	pub index:  usize,
	pub depth:  usize,
	pub branch: bool,
}

fn matches(a: &Agent, query: &str) -> bool {
	if query.is_empty() {
		return true;
	}
	let mut text = format!(
		"{} {} {} {} {}",
		a.id,
		a.name,
		a.task,
		a.model.as_deref().unwrap_or_default(),
		a.role.as_deref().unwrap_or_default()
	);
	for s in
		[a.assignment.as_deref(), a.why.as_deref(), Some(a.display.as_str()), a.thinking.as_deref()]
			.into_iter()
			.flatten()
	{
		text.push(' ');
		text.push_str(s);
	}
	if let Some(c) = &a.call {
		let _ = write!(text, " {} {}", c.tool, c.text);
	}
	if let Some((tool, target)) = &a.tool {
		let _ = write!(text, " {tool} {target}");
	}
	for event in &a.events {
		let _ = write!(text, " {} {}", event.tool, event.text);
	}
	let text = text.to_lowercase();
	query.split_whitespace().all(|word| text.contains(word))
}

/// A search shows matching agents even beneath a collapsed or filtered-out
/// parent. A missing parent never makes a live child unreachable.
pub(super) fn rows(agents: &[Agent], options: &Options) -> Vec<Row> {
	let query = options.query.trim().to_lowercase();
	let mut order: Vec<_> = agents
		.iter()
		.enumerate()
		.filter_map(|(i, a)| {
			((options.filter == Filter::All || Filter::of(a) == options.filter) && matches(a, &query))
				.then_some(i)
		})
		.collect();
	match options.sort {
		Sort::Status => order.sort_by_key(|&i| match Filter::of(&agents[i]) {
			Filter::Live => 0,
			Filter::Failed => 1,
			_ => 2,
		}),
		Sort::Recent => order.sort_by(|&i, &j| {
			agents[j]
				.acted
				.partial_cmp(&agents[i].acted)
				.unwrap_or(std::cmp::Ordering::Equal)
		}),
		Sort::Name => order.sort_by_cached_key(|&i| agents[i].name.to_lowercase()),
	}
	let index: HashMap<_, _> = order.iter().map(|&i| (agents[i].id.as_str(), i)).collect();
	let mut children = HashMap::<usize, Vec<usize>>::default();
	let mut stack = Vec::new();
	for i in order.into_iter().rev() {
		// Parents are strict dotted prefixes, so even a deeply nested tree
		// terminates without recursive descent or dependence on row order.
		if let Some(parent) = agents[i].parent.as_deref().and_then(|p| index.get(p)) {
			children.entry(*parent).or_default().push(i);
		} else {
			stack.push((i, 0));
		}
	}
	let mut out = Vec::with_capacity(index.len());
	while let Some((i, depth)) = stack.pop() {
		let kids = children.get(&i);
		out.push(Row { index: i, depth, branch: kids.is_some() && query.is_empty() });
		if let Some(kids) = kids
			&& (!query.is_empty() || !options.folded.contains(&agents[i].id))
		{
			stack.extend(kids.iter().map(|&child| (child, depth + 1)));
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn agent(id: &str, status: Status) -> Agent {
		Agent {
			id: id.to_owned(),
			name: id.to_owned(),
			status: Some(status),
			parent: id.rsplit_once('.').map(|(p, _)| p.to_owned()),
			..Agent::default()
		}
	}

	#[test]
	fn search_and_status_keep_children_reachable_and_restore_folds() {
		let mut agents = [
			agent("api.tests", Status::Failed),
			agent("web", Status::Queued),
			agent("api", Status::Running),
		];
		agents[0].tool = Some(("read".into(), "lib/Parser.rs".into()));
		let mut opts = Options { sort: Sort::Name, ..Options::default() };
		let visible = |opts: &Options| {
			rows(&agents, opts)
				.into_iter()
				.map(|r| (r.index, r.depth))
				.collect::<Vec<_>>()
		};
		assert_eq!(visible(&opts), [(2, 0), (0, 1), (1, 0)]);
		opts.folded.insert("api".into());
		assert_eq!(visible(&opts), [(2, 0), (1, 0)]);
		opts.query = "TEST parser".into();
		assert_eq!(visible(&opts), [(0, 0)]);
		opts.query.clear();
		opts.filter = Filter::Failed;
		assert_eq!(visible(&opts), [(0, 0)]);
		opts.filter = Filter::All;
		assert_eq!(visible(&opts), [(2, 0), (1, 0)]);
	}
}
