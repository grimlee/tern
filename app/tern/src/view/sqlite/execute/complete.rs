//! SQL completion in the Execute area's editor.
//!
//! DB4S `SqlUiLexer` with `QScintilla`'s autocompletion: keywords in the
//! configured case, the
//! built-in functions with their one-line documentation, the schemas, the
//! tables and views, and columns — every relation's after a bare start,
//! one relation's after `table.` or an alias (`FROM albums a … a.`),
//! one schema's tables after `schema.`.
//!
//! It opens by itself once [`THRESHOLD`] identifier characters are typed
//! (DB4S's threshold) or right after a `.` that names something, and on
//! ⌃Space with any start. The popover sits under the caret (over it near
//! the bottom of the window): ↑ ↓ move, ⏎ or ⇥ insert, Esc closes, typing
//! narrows it, a click inserts.
//!
//! [`word_at`] and [`candidates`] are the pure part (tested below); the
//! rest mounts and drives the popover.

use stencil_db::sqlite::{
	keywords::{FUNCTIONS, KEYWORDS},
	lexer::{self, Kind as TokenKind},
	schema::Schema,
};
use stencil_i18n::tr;
use stencil_kit::{Completion as CompletionList, ListboxAction, ListboxReveal, ListboxRow};
use stencil_ui::Document;
use tern_icons::Icon;

use crate::{settings::sqlite::KeywordCase, view::Tern};

/// Identifier characters typed before the list opens by itself.
pub const THRESHOLD: usize = 3;

/// What a candidate is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
	/// A column of a table or view.
	Column,
	/// A table.
	Table,
	/// A view.
	View,
	/// A schema (`main`, `temp`, an attached database).
	Schema,
	/// A built-in function.
	Function,
	/// A keyword or type name.
	Keyword,
}

impl Kind {
	/// Its icon in the list.
	const fn icon(self) -> Icon {
		match self {
			Self::Column => Icon::Columns,
			Self::Table => Icon::Grid,
			Self::View => Icon::Eye,
			Self::Schema => Icon::Database,
			Self::Function => Icon::Braces,
			Self::Keyword => Icon::Code,
		}
	}

	/// Its name in `state`.
	pub const fn code(self) -> &'static str {
		match self {
			Self::Column => "column",
			Self::Table => "table",
			Self::View => "view",
			Self::Schema => "schema",
			Self::Function => "function",
			Self::Keyword => "keyword",
		}
	}
}

/// One completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
	/// What the list shows.
	pub label:  String,
	/// What replaces the typed start.
	pub insert: String,
	/// What it is.
	pub kind:   Kind,
	/// The dim text beside it: a function's arguments and documentation,
	/// a column's relation and type.
	pub detail: String,
}

/// The word being typed at a caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
	/// Where its start is (bytes): the insert replaces from here.
	pub start:     usize,
	/// What was typed of it.
	pub prefix:    String,
	/// The name before a `.` right before it, unquoted.
	pub qualifier: Option<String>,
}

/// Whether `c` continues an identifier.
const fn ident_char(c: char) -> bool {
	c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()
}

/// The word ending at byte `at` of `text`, and the name qualifying it
/// (`albums.ti` → `ti` qualified by `albums`; quoted names unquoted).
pub fn word_at(text: &str, at: usize) -> Word {
	let at = at.min(text.len());
	let before = &text[..at];
	let start = before
		.char_indices()
		.rev()
		.take_while(|&(_, c)| ident_char(c))
		.last()
		.map_or(at, |(i, _)| i);
	let prefix = text[start..at].to_owned();
	let qualifier = before[..start].strip_suffix('.').and_then(qualifier_before);
	Word { start, prefix, qualifier }
}

/// The name ending `text` (before a `.`): bare, or quoted with `"`, `` ` ``
/// or `[…]`.
fn qualifier_before(text: &str) -> Option<String> {
	let close = text.chars().last()?;
	let open = match close {
		'"' => '"',
		'`' => '`',
		']' => '[',
		c if ident_char(c) => {
			let start = text
				.char_indices()
				.rev()
				.take_while(|&(_, c)| ident_char(c))
				.last()
				.map_or(text.len(), |(i, _)| i);
			let name = &text[start..];
			return (!name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()))
				.then(|| name.to_owned());
		},
		_ => return None,
	};
	let body = &text[..text.len() - close.len_utf8()];
	let from = body.rfind(open)?;
	Some(body[from + open.len_utf8()..].to_owned())
}

/// Whether `name` can go into SQL unquoted.
fn plain(name: &str) -> bool {
	let mut chars = name.chars();
	chars
		.next()
		.is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
		&& chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
		&& !stencil_db::sqlite::keywords::is_keyword(name)
}

/// `name` as it goes into SQL: bare when it can be, quoted (the configured
/// style) when it can't.
fn sql_name(name: &str) -> String {
	if plain(name) {
		name.to_owned()
	} else {
		stencil_db::sqlite::ident::quote(name)
	}
}

/// The relation alias `alias` stands for in `text` (`FROM albums a`,
/// `JOIN main.tracks AS t`): its schema (when written) and name.
fn alias_target(text: &str, alias: &str) -> Option<(Option<String>, String)> {
	let tokens = lexer::tokens(text);
	let name_of = |i: usize| -> Option<String> {
		let t = tokens.get(i)?;
		match t.kind {
			TokenKind::Word | TokenKind::Quoted(_) => Some(lexer::unquote(t.text(text)).into_owned()),
			_ => None,
		}
	};
	for (i, t) in tokens.iter().enumerate() {
		let opens = t.kind == TokenKind::Comma || t.is_word(text, "FROM") || t.is_word(text, "JOIN");
		if !opens {
			continue;
		}
		let Some(first) = name_of(i + 1) else {
			continue;
		};
		let (schema, name, mut next) = if tokens.get(i + 2).is_some_and(|t| t.kind == TokenKind::Dot)
		{
			let Some(second) = name_of(i + 3) else {
				continue;
			};
			(Some(first), second, i + 4)
		} else {
			(None, first, i + 2)
		};
		if tokens.get(next).is_some_and(|t| t.is_word(text, "AS")) {
			next += 1;
		}
		if name_of(next).is_some_and(|a| a.eq_ignore_ascii_case(alias)) {
			return Some((schema, name));
		}
	}
	None
}

/// The schemas of `schema`, `main` first.
fn schemas(
	schema: &Schema,
) -> impl Iterator<Item = (&String, &stencil_db::sqlite::schema::Objects)> {
	let main = schema.schemata.iter().filter(|(n, _)| n.as_str() == "main");
	main.chain(schema.schemata.iter().filter(|(n, _)| n.as_str() != "main"))
}

/// The columns of the relation `name` (in `in_schema`, else the first
/// schema holding it), as candidates.
fn columns_of(schema: &Schema, in_schema: Option<&str>, name: &str) -> Option<Vec<Candidate>> {
	for (schema_name, objects) in schemas(schema) {
		if in_schema.is_some_and(|s| !s.eq_ignore_ascii_case(schema_name)) {
			continue;
		}
		let fields = objects
			.tables
			.iter()
			.find(|(n, _)| n.eq_ignore_ascii_case(name))
			.map(|(_, t)| &t.fields)
			.or_else(|| {
				objects
					.views
					.iter()
					.find(|(n, _)| n.eq_ignore_ascii_case(name))
					.map(|(_, v)| &v.fields)
			});
		if let Some(fields) = fields {
			return Some(
				fields
					.iter()
					.map(|f| Candidate {
						label:  f.name.clone(),
						insert: sql_name(&f.name),
						kind:   Kind::Column,
						detail: if f.ty.is_empty() {
							name.to_owned()
						} else {
							format!("{name} · {}", f.ty)
						},
					})
					.collect(),
			);
		}
	}
	None
}

/// Every candidate for `word` in `text` against `schema`, those starting
/// with what was typed (case-insensitively), sorted by label.
pub fn candidates(schema: &Schema, text: &str, word: &Word, case: KeywordCase) -> Vec<Candidate> {
	let _span =
		tracing::trace_span!("sql_completion", qualified = word.qualifier.is_some()).entered();
	let mut all = Vec::new();
	if let Some(q) = &word.qualifier {
		if !schema.duck_namespaces.is_empty() {
			return all;
		}
		if let Some((_, objects)) = schema
			.schemata
			.iter()
			.find(|(n, _)| n.eq_ignore_ascii_case(q))
		{
			for name in objects.tables.keys() {
				all.push(Candidate {
					label:  name.clone(),
					insert: sql_name(name),
					kind:   Kind::Table,
					detail: q.clone(),
				});
			}
			for name in objects.views.keys() {
				all.push(Candidate {
					label:  name.clone(),
					insert: sql_name(name),
					kind:   Kind::View,
					detail: q.clone(),
				});
			}
		} else if let Some(columns) = columns_of(schema, None, q) {
			all = columns;
		} else if let Some((in_schema, table)) = alias_target(text, q) {
			all = columns_of(schema, in_schema.as_deref(), &table).unwrap_or_default();
		}
	} else {
		for keyword in KEYWORDS {
			let label = match case {
				KeywordCase::Upper => (*keyword).to_owned(),
				KeywordCase::Lower => keyword.to_ascii_lowercase(),
			};
			all.push(Candidate {
				insert: label.clone(),
				label,
				kind: Kind::Keyword,
				detail: String::new(),
			});
		}
		let mut seen: Vec<&str> = Vec::new();
		for f in FUNCTIONS {
			if seen.contains(&f.name) {
				continue;
			}
			seen.push(f.name);
			all.push(Candidate {
				label:  f.name.to_owned(),
				insert: f.name.to_owned(),
				kind:   Kind::Function,
				detail: format!("{}{} {}", f.name, f.args, f.doc()),
			});
		}
		let mut columns: Vec<Candidate> = Vec::new();
		for (schema_name, objects) in schemas(schema) {
			all.push(Candidate {
				label:  schema_name.clone(),
				insert: schema.duck_namespaces.get(schema_name).map_or_else(
					|| sql_name(schema_name),
					|ns| {
						format!(
							"{}.{}",
							stencil_db::sqlite::ident::quote_double(&ns.catalog),
							stencil_db::sqlite::ident::quote_double(&ns.schema)
						)
					},
				),
				kind:   Kind::Schema,
				detail: tr!("sqlite.execute_complete.schema").into_owned(),
			});
			let qualify = |name: &str| {
				if !schema.duck_namespaces.is_empty() {
					return schema.object_id(schema_name, name).qualified();
				}
				if schema_name == "main" {
					sql_name(name)
				} else {
					format!("{}.{}", sql_name(schema_name), sql_name(name))
				}
			};
			for (name, table) in &objects.tables {
				all.push(Candidate {
					label:  name.clone(),
					insert: qualify(name),
					kind:   Kind::Table,
					detail: schema_name.clone(),
				});
				for f in &table.fields {
					push_column(&mut columns, &f.name, name);
				}
			}
			for (name, view) in &objects.views {
				all.push(Candidate {
					label:  name.clone(),
					insert: qualify(name),
					kind:   Kind::View,
					detail: schema_name.clone(),
				});
				for f in &view.fields {
					push_column(&mut columns, &f.name, name);
				}
			}
		}
		all.extend(columns);
	}
	let prefix = word.prefix.to_lowercase();
	let mut hits: Vec<Candidate> = all
		.into_iter()
		.filter(|c| {
			c.label.to_lowercase().starts_with(&prefix)
				&& !(c.label.len() == word.prefix.len()
					&& c.kind == Kind::Keyword
					&& c.label.eq_ignore_ascii_case(&word.prefix))
		})
		.collect();
	hits.sort_by(|a, b| {
		a.label
			.to_lowercase()
			.cmp(&b.label.to_lowercase())
			.then(a.kind.cmp(&b.kind))
	});
	hits.dedup_by(|a, b| {
		a.label == b.label
			&& a.kind == b.kind
			&& (schema.duck_namespaces.is_empty() || a.insert == b.insert)
	});
	hits
}

/// Adds column `name` of relation `of`, or names `of` among the
/// relations an already listed column of that name belongs to.
fn push_column(columns: &mut Vec<Candidate>, name: &str, of: &str) {
	if let Some(c) = columns.iter_mut().find(|c| c.label == name) {
		if c.detail.split(", ").count() < 3 {
			c.detail = format!("{}, {of}", c.detail);
		} else if !c.detail.ends_with('…') {
			c.detail.push_str(", …");
		}
		return;
	}
	columns.push(Candidate {
		label:  name.to_owned(),
		insert: sql_name(name),
		kind:   Kind::Column,
		detail: of.to_owned(),
	});
}

/// The open completion list.
pub struct Completion {
	/// The SQL tab it completes in.
	pub tab:   u32,
	/// The word it completes.
	pub word:  Word,
	/// What matches it.
	pub hits:  Vec<Candidate>,
	/// Opened with ⌃Space (stays open for an empty start).
	pub asked: bool,
	/// The popover, its rows parallel to `hits` (`None` on the phone: the
	/// hits show as chips over the SQL key row).
	list:      Option<CompletionList>,
}

impl Completion {
	/// The candidate chosen now.
	pub fn chosen(&self, doc: &Document) -> Option<&Candidate> {
		self.hits.get(self.sel(doc))
	}

	/// The chosen row (the best match without a popover).
	fn sel(&self, doc: &Document) -> usize {
		self.list.map_or(0, |list| list.sel(doc))
	}
}

/// Opens (or refreshes) block `id`'s completion list for `word` in tab
/// `tab` with `hits`, under the viewport box `caret`; closes it when
/// nothing matches.
pub fn show(
	app: &mut Tern,
	id: u64,
	tab: u32,
	word: Word,
	hits: Vec<Candidate>,
	asked: bool,
	caret: stencil_ui::gfx::Rect,
) {
	close(app, id);
	if hits.is_empty() {
		return;
	}
	if crate::view::phone::on(app) {
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::sqlite::SqliteView>(id)
		{
			view.execute.completion = Some(Completion { tab, word, hits, asked, list: None });
			let eds = view.execute.eds;
			app.ui.set_state(eds, super::CompletionOpen(true));
		}
		app.render();
		return;
	}
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let typed = word.prefix.chars().count();
	let rows: Vec<ListboxRow> = hits
		.iter()
		.map(|hit| ListboxRow {
			icon: Some(hit.kind.icon().any()),
			label: hit.label.clone(),
			marks: Some((0..typed).collect()),
			detail: short_detail(hit),
			..Default::default()
		})
		.collect();
	let list = CompletionList::mount(ui, "sq-cmp", "SQL completions", &rows, caret);
	ui.on_action(list.root(), move |doc, action: &ListboxAction| {
		let action = action.clone();
		crate::view::defer(doc, move |app| match action {
			ListboxAction::Select(_) => selected(app, id),
			ListboxAction::Activate(i, _) => accept(app, id, Some(i)),
		});
		true
	});
	let completion = Completion { tab, word, hits, asked, list: Some(list) };
	sync_doc(ui, &completion);
	view.execute.completion = Some(completion);
	let eds = view.execute.eds;
	ui.set_state(eds, super::CompletionOpen(true));
}

/// The first line of a candidate's detail for its row.
fn short_detail(c: &Candidate) -> String {
	match c.kind {
		Kind::Function => c.detail.split_whitespace().next().unwrap_or("").to_owned(),
		_ => c.detail.clone(),
	}
}

/// The highlight of block `id`'s list moved (keys or the pointer): the
/// documentation follows.
fn selected(app: &mut Tern, id: u64) {
	let Tern { ui, stage, .. } = app;
	if let Some(c) = stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.execute.completion.as_ref())
	{
		sync_doc(ui, c);
	}
}

/// Shows the selected function's documentation under the list.
fn sync_doc(ui: &mut Document, c: &Completion) {
	let doc = c.chosen(ui).filter(|c| c.kind == Kind::Function);
	if let Some(list) = &c.list {
		list.set_doc(ui, doc.map(|c| c.detail.as_str()));
	}
}

/// Release the editor's keys together with the list, including on focus loss.
pub(super) fn remove(ui: &mut Document, execute: &mut super::ExecuteView) {
	let Some(c) = execute.completion.take() else {
		return;
	};
	ui.set_state(execute.eds, super::CompletionOpen(false));
	if let Some(list) = c.list {
		list.remove(ui);
	}
}

/// Closes block `id`'s completion list.
pub fn close(app: &mut Tern, id: u64) {
	let Tern { ui, stage, .. } = app;
	if let Some(view) = stage.registered_mut::<crate::view::sqlite::SqliteView>(id) {
		remove(ui, &mut view.execute);
	}
}

/// Selects row `i` (`reveal`: scrolls it into view).
pub fn select(app: &mut Tern, id: u64, i: usize, reveal: bool) {
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let Some(c) = view.execute.completion.as_mut() else {
		return;
	};
	let reveal = if reveal {
		ListboxReveal::Nearest
	} else {
		ListboxReveal::None
	};
	if c.list.is_some_and(|l| l.select(ui, i, reveal)) {
		sync_doc(ui, c);
	}
}

/// Moves the selection by `by` rows (one row wraps around the ends).
pub fn step(app: &mut Tern, id: u64, by: isize) {
	let Some(to) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.execute.completion.as_ref())
		.and_then(|c| c.list)
		.map(|l| l.step_to(&app.ui, by))
	else {
		return;
	};
	select(app, id, to, true);
}

/// Inserts candidate `i` (`None`: the selected one) over the typed start.
pub fn accept(app: &mut Tern, id: u64, i: Option<usize>) {
	let Some((tab, start, insert)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| {
			let c = v.execute.completion.as_ref()?;
			let hit = c.hits.get(i.unwrap_or_else(|| c.sel(&app.ui)))?;
			Some((c.tab, c.word.start, hit.insert.clone()))
		})
	else {
		close(app, id);
		return;
	};
	close(app, id);
	super::tabs::replace_word(app, id, tab, start, &insert);
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::schema::{MasterRow, Schema};

	use super::*;

	fn row(kind: &str, name: &str, sql: &str) -> MasterRow {
		MasterRow {
			schema: String::from("main"),
			kind:   kind.to_owned(),
			name:   name.to_owned(),
			table:  name.to_owned(),
			sql:    Some(sql.to_owned()),
		}
	}

	fn shop() -> Schema {
		let mut s = Schema::build([
			row(
				"table",
				"albums",
				"CREATE TABLE albums (id INTEGER PRIMARY KEY, title TEXT, artist_id INTEGER)",
			),
			row("table", "artists", "CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT)"),
			row("table", "order items", "CREATE TABLE \"order items\" (qty INTEGER)"),
		]);
		s.add_schema("temp");
		s
	}

	fn labels(c: &[Candidate]) -> Vec<&str> {
		c.iter().map(|c| c.label.as_str()).collect()
	}

	#[test]
	fn the_word_and_its_qualifier_end_at_the_caret() {
		let text = "SELECT a.ti FROM albums a";
		assert_eq!(word_at(text, 11), Word {
			start:     9,
			prefix:    String::from("ti"),
			qualifier: Some(String::from("a")),
		});
		assert_eq!(word_at("SELECT \"order items\".q", 22).qualifier.as_deref(), Some("order items"));
		assert_eq!(word_at("SELECT [x y].", 13), Word {
			start:     13,
			prefix:    String::new(),
			qualifier: Some(String::from("x y")),
		});
		assert_eq!(word_at("SEL", 3).qualifier, None);
		assert_eq!(word_at("1.5", 3).qualifier, None, "a number's dot qualifies nothing");
	}

	#[test]
	fn a_bare_start_lists_keywords_functions_relations_and_columns() {
		let s = shop();
		let hits = candidates(&s, "sel", &word_at("sel", 3), KeywordCase::Upper);
		assert_eq!(labels(&hits), ["SELECT"]);
		let hits = candidates(&s, "ar", &word_at("ar", 2), KeywordCase::Lower);
		assert_eq!(labels(&hits), ["artist_id", "artists"]);
		assert_eq!(hits[1].kind, Kind::Table);
		let hits = candidates(&s, "ab", &word_at("ab", 2), KeywordCase::Upper);
		assert_eq!(labels(&hits), ["ABORT", "abs"], "keywords in the set case, functions once");
		assert!(hits[1].detail.starts_with("abs(X) The abs(X) function"));
	}

	#[test]
	fn keyword_case_follows_the_setting() {
		let s = shop();
		let hits = candidates(&s, "whe", &word_at("whe", 3), KeywordCase::Lower);
		assert_eq!(labels(&hits), ["when", "where"]);
		assert_eq!(hits[1].insert, "where");
	}

	#[test]
	fn a_table_or_alias_qualifier_lists_its_columns() {
		let s = shop();
		let text = "SELECT albums.";
		assert_eq!(labels(&candidates(&s, text, &word_at(text, text.len()), KeywordCase::Upper)), [
			"artist_id",
			"id",
			"title"
		]);
		let text = "SELECT a. FROM albums AS a JOIN artists r ON r.id = a.artist_id";
		let hits = candidates(&s, text, &word_at(text, 9), KeywordCase::Upper);
		assert_eq!(labels(&hits), ["artist_id", "id", "title"]);
		let text = "SELECT r.n FROM albums a JOIN main.artists r";
		assert_eq!(labels(&candidates(&s, text, &word_at(text, 10), KeywordCase::Upper)), ["name"]);
		let text = "SELECT x. FROM albums";
		assert!(candidates(&s, text, &word_at(text, 9), KeywordCase::Upper).is_empty());
	}

	#[test]
	fn a_schema_qualifier_lists_its_relations_and_odd_names_get_quoted() {
		let s = shop();
		let text = "SELECT * FROM main.";
		let hits = candidates(&s, text, &word_at(text, text.len()), KeywordCase::Upper);
		assert_eq!(labels(&hits), ["albums", "artists", "order items"]);
		assert_eq!(hits[2].insert, "\"order items\"");
		let text = "SELECT * FROM te";
		let hits = candidates(&s, text, &word_at(text, text.len()), KeywordCase::Upper);
		assert!(
			hits
				.iter()
				.any(|c| c.kind == Kind::Schema && c.label == "temp")
		);
	}
}
