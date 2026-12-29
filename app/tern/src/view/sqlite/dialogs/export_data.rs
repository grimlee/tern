//! Export data as CSV / JSON (DB4S `ExportDataDialog`): tables and views
//! of every schema, or one query's result (Browse's filtered view,
//! Execute's results), written by `stencil_db::sqlite::export`.
//!
//! The tables are a checkable list (main's first, then each attached
//! schema's, each sorted; a tri-state head selects all or none) beside
//! the format's options: CSV's header line, field separator, quote
//! character and line break (each with DB4S's presets and an Other
//! field), JSON's pretty printing. One table or a query asks where to
//! save the file (`<name>.csv|.json` proposed); several ask for a folder
//! and each goes to `<folder>/<name>.<ext>`. The export runs as the
//! block's job (progress strip, Stop); the options are remembered
//! (`DialogMemory.export_*`, `json_pretty`) once it starts.
//!
//! World words (`sqlite dialogs …` while it is open) are `Verb`'s, the
//! table list's `Check`'s among them; `sqlite dialogs accept PATH`
//! exports to PATH (the folder when several tables are selected) without
//! asking.

use std::{
	path::{Path, PathBuf},
	sync::Arc,
};

use stencil_db::{
	csv::CsvOptions,
	sqlite::{
		Value,
		export::{self, DataFormat},
		ident::ObjectId,
		ops::{self, Op, Reply},
		schema::Schema,
	},
};
use stencil_i18n::tr;
#[cfg(native)]
use stencil_kit::CheckboxHandle;
use stencil_kit::{
	CheckAction, CheckState, Checkbox, Dialog, DialogHandle, DialogSize, FieldAction, Select,
	SelectAction, SelectOption, TextField, ToastLevel,
	form::{self, Form},
	toast_level,
};
use stencil_ui::{Document, NodeId, RetainedComponent, Signal, Tag, ui};
#[cfg(native)]
use stencil_window::grammar::OnOff;
use stencil_window::{
	grammar::Grammar,
	system::{DialogResult, FileFilter, OpenDialog, Pick, SaveDialog},
};
use tern_icons::Icon;

#[cfg(native)]
use super::Words;
use super::{Kind, Open};
use crate::{settings::sqlite::DialogMemory, view::Tern};

/// CSV or JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum DataKind {
	/// Comma-separated values (DB4S `ExportFormatCsv`).
	#[op("csv")]
	Csv,
	/// An array of objects (DB4S `ExportFormatJson`).
	#[op("json")]
	Json,
}

impl DataKind {
	/// Its name in `state`.
	const fn code(self) -> &'static str {
		match self {
			Self::Csv => "csv",
			Self::Json => "json",
		}
	}

	/// The default file extension, with its dot.
	const fn extension(self) -> &'static str {
		match self {
			Self::Csv => ".csv",
			Self::Json => ".json",
		}
	}
}

/// What is exported: tables and views (preselected; empty: the browsed
/// table, else the first), or a query's result under a suggested name.
pub(super) enum Source {
	/// Tables and views to preselect.
	Tables(Vec<ObjectId>),
	/// A query and the file name it suggests (without extension).
	Query {
		/// The `SELECT`.
		sql:      String,
		/// Captured result to export without reexecuting SQL.
		snapshot: Option<u64>,
		/// The suggested file name.
		name:     String,
	},
	/// Rows already fetched (Execute's `RETURNING` results, which running
	/// again would change the data), written as they are.
	Rows {
		/// The columns' names.
		columns: Vec<String>,
		/// The rows.
		rows:    Vec<Vec<Value>>,
		/// The suggested file name.
		name:    String,
	},
}

/// One result exported as is: a query run again, or rows held.
#[derive(Clone)]
enum Given {
	/// The `SELECT` to run.
	Sql(String, Option<u64>),
	/// The columns' names and the rows.
	Rows(Arc<(Vec<String>, Vec<Vec<Value>>)>),
}

// The options as the dialog holds them.

/// DB4S's Field separator presets, as world words name them (by
/// [`Sep::code`] or the character).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Sep {
	/// `,`.
	#[op("comma")]
	#[op(",")]
	Comma,
	/// `;`.
	#[op("semicolon")]
	#[op(";")]
	Semicolon,
	/// A tab.
	#[op("tab")]
	Tab,
	/// `|`.
	#[op("pipe")]
	#[op("|")]
	Pipe,
	/// The Other field's first character (none while empty).
	#[op("other")]
	Other,
}

impl Sep {
	/// The preset's character (`None` for Other).
	const fn char(self) -> Option<char> {
		match self {
			Self::Comma => Some(','),
			Self::Semicolon => Some(';'),
			Self::Tab => Some('\t'),
			Self::Pipe => Some('|'),
			Self::Other => None,
		}
	}

	/// Its name in `state` and world words.
	const fn code(self) -> &'static str {
		match self {
			Self::Comma => "comma",
			Self::Semicolon => "semicolon",
			Self::Tab => "tab",
			Self::Pipe => "pipe",
			Self::Other => "other",
		}
	}

	/// The Select's choices.
	fn options() -> Vec<SelectOption<String>> {
		vec![
			SelectOption::new("comma".into(), tr!("sqlite.dialogs_export_data.comma")).detail(","),
			SelectOption::new("semicolon".into(), tr!("sqlite.dialogs_export_data.semicolon"))
				.detail(";"),
			SelectOption::new("tab".into(), tr!("sqlite.dialogs_export_data.tab")).detail("\\t"),
			SelectOption::new("pipe".into(), tr!("sqlite.dialogs_export_data.pipe")).detail("|"),
			SelectOption::new("other".into(), tr!("sqlite.dialogs_export_data.other")),
		]
	}

	fn from_code(s: &str) -> Self {
		match s {
			"semicolon" => Self::Semicolon,
			"tab" => Self::Tab,
			"pipe" => Self::Pipe,
			"other" => Self::Other,
			_ => Self::Comma,
		}
	}
}

/// DB4S's Quote character presets, as world words name them (by
/// [`Quote::code`] or the character).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Quote {
	/// `"`.
	#[op("double")]
	#[op("\"")]
	Double,
	/// `'`.
	#[op("single")]
	#[op("'")]
	Single,
	/// No quoting.
	#[op("none")]
	None,
	/// The Other field's first character (none while empty).
	#[op("other")]
	Other,
}

impl Quote {
	/// Its name in `state` and world words.
	const fn code(self) -> &'static str {
		match self {
			Self::Double => "double",
			Self::Single => "single",
			Self::None => "none",
			Self::Other => "other",
		}
	}

	/// The Select's choices.
	fn options() -> Vec<SelectOption<String>> {
		vec![
			SelectOption::new("double".into(), tr!("sqlite.dialogs_export_data.double_quote"))
				.detail("\""),
			SelectOption::new("single".into(), tr!("sqlite.dialogs_export_data.single_quote"))
				.detail("'"),
			SelectOption::new("none".into(), tr!("sqlite.dialogs_export_data.none")),
			SelectOption::new("other".into(), tr!("sqlite.dialogs_export_data.other")),
		]
	}

	fn from_code(s: &str) -> Self {
		match s {
			"single" => Self::Single,
			"none" => Self::None,
			"other" => Self::Other,
			_ => Self::Double,
		}
	}
}

/// DB4S's New line characters presets, as world words name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Newline {
	/// `\r\n`.
	#[op("crlf")]
	Crlf,
	/// `\n`.
	#[op("lf")]
	Lf,
	/// The Other field's text, as typed.
	#[op("other")]
	Other,
}

impl Newline {
	/// Its name in `state` and world words.
	const fn code(self) -> &'static str {
		match self {
			Self::Crlf => "crlf",
			Self::Lf => "lf",
			Self::Other => "other",
		}
	}

	/// The Select's choices.
	fn options() -> Vec<SelectOption<String>> {
		vec![
			SelectOption::new("crlf".into(), tr!("sqlite.dialogs_export_data.windows_cr_lf"))
				.detail("\\r\\n"),
			SelectOption::new("lf".into(), tr!("sqlite.dialogs_export_data.unix_lf")).detail("\\n"),
			SelectOption::new("other".into(), tr!("sqlite.dialogs_export_data.other")),
		]
	}

	fn from_code(s: &str) -> Self {
		match s {
			"lf" => Self::Lf,
			"other" => Self::Other,
			_ => Self::Crlf,
		}
	}
}

/// The CSV options as chosen: each preset with its Other text (kept
/// while another preset is chosen, as DB4S's fields are).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CsvChoices {
	/// Column names in the first line.
	pub(super) header:        bool,
	/// The field separator preset.
	pub(super) sep:           Sep,
	/// The Other separator's text.
	pub(super) sep_other:     String,
	/// The quote preset.
	pub(super) quote:         Quote,
	/// The Other quote's text.
	pub(super) quote_other:   String,
	/// The line break preset.
	pub(super) newline:       Newline,
	/// The Other line break's text.
	pub(super) newline_other: String,
}

impl CsvChoices {
	/// The choices DB4S's `setSeparatorChar`/`setQuoteChar`/
	/// `setNewLineString` show for the remembered options: a preset when
	/// the value is one, else Other holding it.
	pub(super) fn remembered(memory: &DialogMemory) -> Self {
		let (sep, sep_other) = match memory.export_separator {
			Some(',') => (Sep::Comma, String::new()),
			Some(';') => (Sep::Semicolon, String::new()),
			Some('\t') => (Sep::Tab, String::new()),
			Some('|') => (Sep::Pipe, String::new()),
			Some(c) => (Sep::Other, c.to_string()),
			None => (Sep::Other, String::new()),
		};
		let (quote, quote_other) = match memory.export_quote {
			Some('"') => (Quote::Double, String::new()),
			Some('\'') => (Quote::Single, String::new()),
			Some(c) => (Quote::Other, c.to_string()),
			None => (Quote::None, String::new()),
		};
		let (newline, newline_other) = match memory.export_newline.as_str() {
			"\r\n" => (Newline::Crlf, String::new()),
			"\n" => (Newline::Lf, String::new()),
			other => (Newline::Other, other.to_owned()),
		};
		Self {
			header: memory.export_header,
			sep,
			sep_other,
			quote,
			quote_other,
			newline,
			newline_other,
		}
	}

	/// The separator written (DB4S `currentSeparatorChar`: Other's first
	/// character, none while it is empty).
	pub(super) fn separator(&self) -> Option<char> {
		match self.sep {
			Sep::Other => self.sep_other.chars().next(),
			preset => preset.char(),
		}
	}

	/// The quote written (DB4S `currentQuoteChar`).
	pub(super) fn quote_char(&self) -> Option<char> {
		match self.quote {
			Quote::Double => Some('"'),
			Quote::Single => Some('\''),
			Quote::None => None,
			Quote::Other => self.quote_other.chars().next(),
		}
	}

	/// The line break written (DB4S `currentNewLineString`).
	pub(super) fn line_break(&self) -> String {
		match self.newline {
			Newline::Crlf => String::from("\r\n"),
			Newline::Lf => String::from("\n"),
			Newline::Other => self.newline_other.clone(),
		}
	}

	/// The engine's options.
	pub(super) fn options(&self) -> CsvOptions {
		CsvOptions {
			header:    self.header,
			separator: self.separator(),
			quote:     self.quote_char(),
			newline:   self.line_break(),
		}
	}

	/// Writes them to the dialogs' memory (DB4S `exportcsv/*`).
	pub(super) fn remember(&self, memory: &mut DialogMemory) {
		memory.export_header = self.header;
		memory.export_separator = self.separator();
		memory.export_quote = self.quote_char();
		memory.export_newline = self.line_break();
	}
}

/// The engine's format for `kind` with the options chosen.
pub(super) fn format(kind: DataKind, csv: &CsvChoices, pretty: bool) -> DataFormat {
	match kind {
		DataKind::Csv => DataFormat::Csv(csv.options()),
		DataKind::Json => DataFormat::Json { pretty },
	}
}

/// Each table's file in `dir` (DB4S: `<dir>/<display name>.<ext>`).
pub(super) fn files(
	dir: &Path,
	tables: &[ObjectId],
	format: &DataFormat,
) -> Vec<(ObjectId, PathBuf)> {
	tables
		.iter()
		.map(|t| (t.clone(), dir.join(export::file_name(t, format))))
		.collect()
}

/// `n rows` (`1 row`).
pub(super) fn rows_text(n: u64) -> String {
	if n == 1 {
		String::from("1 row")
	} else {
		tr!("sqlite.dialogs_export_data.n_rows", n = stencil_i18n::Arg::display(&n))
	}
}

/// What held rows show where a query would: their count and columns.
fn held_text(columns: &[String], rows: usize) -> String {
	tr!(
		"sqlite.dialogs_export_data.rows_row_value_1_as_fetched_value",
		rows = stencil_i18n::Arg::display(&(rows)),
		value_1 = stencil_i18n::Arg::display(&(if rows == 1 { "" } else { "s" })),
		value_2 = stencil_i18n::Arg::display(&(columns.join(", ")))
	)
}

/// The destination line under the options for `names` (the files the
/// export writes).
fn destination(names: &[String]) -> String {
	match names {
		[] => tr!("sqlite.dialogs_export_data.select_at_least_one_table_to_export").into_owned(),
		[one] => tr!(
			"sqlite.dialogs_export_data.saves_one_where_you_choose",
			one = stencil_i18n::Arg::display(&(one))
		),
		[a, b] => tr!(
			"sqlite.dialogs_export_data.saves_a_and_b_into_the_folder",
			a = stencil_i18n::Arg::display(&(a)),
			b = stencil_i18n::Arg::display(&(b))
		),
		[a, b, rest @ ..] => {
			tr!(
				"sqlite.dialogs_export_data.saves_a_b_and_value_more_into",
				a = stencil_i18n::Arg::display(&(a)),
				b = stencil_i18n::Arg::display(&(b)),
				value = stencil_i18n::Arg::display(&(rest.len()))
			)
		},
	}
}

// The table list both exports share.

#[derive(Clone)]
enum PickerAct {
	All(bool),
	Row(ObjectId, bool),
}

/// One table or view in a [`Picker`].
#[derive(Clone, PartialEq, Eq)]
struct Entry {
	/// The object.
	oid:      ObjectId,
	/// A view (else a table).
	view:     bool,
	/// Checked.
	selected: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct PickerProps {
	label:   String,
	empty:   String,
	entries: Vec<Entry>,
}

struct PickerPaneState {
	props: PickerProps,
	dirty: bool,
}

struct PickerPane;

impl RetainedComponent for PickerPane {
	type Action = PickerAct;
	type Props<'a> = PickerProps;
	type State = PickerPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-ex-pick");
		doc.append(parent, root);
		(root, PickerPaneState { props, dirty: true })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.props != props {
			state.props = props;
			state.dirty = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.dirty {
			return;
		}
		state.dirty = false;
		let p = &state.props;
		let n = p.entries.iter().filter(|e| e.selected).count();
		let all = p.entries.len();
		let check_state = if n == 0 {
			CheckState::Off
		} else if n == all {
			CheckState::On
		} else {
			CheckState::Mixed
		};
		let all_cb = Checkbox::<()>::default()
			.label(p.label.clone())
			.title(tr!("sqlite.dialogs_export_data.select_all_or_none"))
			.state(check_state)
			.disabled(all == 0);
		let count_text = tr!(
			"sqlite.dialogs_export_data.n_of_all",
			n = stencil_i18n::Arg::display(&n),
			all = stencil_i18n::Arg::display(&all)
		);
		ui!(patch doc, root =>
			<div class="sq-ex-pick">
				<div class="sq-ex-pick-head">
					<Checkbox props={all_cb} on:action={move |doc, node, act: &CheckAction| {
						let CheckAction::Changed(on) = act;
						doc.emit(node, PickerAct::All(*on));
						true
					}}/>
					<span class="sq-ex-pick-n">{count_text}</span>
				</div>
				<div class="sq-ex-pick-list" role="group" aria-label={p.label.clone()}>
					if p.entries.is_empty() {
						<div class="sq-lt-empty"><div class="sq-lt-empty-b">{p.empty.clone()}</div></div>
					} else {
						for (i, entry) in p.entries.iter().enumerate(), key = entry.oid.clone() {
							<PickerRow props={(i, entry.clone())}/>
						}
					}
				</div>
			</div>
		);
	}
}

struct PickerRow;

impl RetainedComponent for PickerRow {
	type Action = std::convert::Infallible;
	type Props<'a> = (usize, Entry);
	type State = (usize, Entry);

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-ex-it");
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, (i, entry): &mut Self::State) {
		let oid = entry.oid.clone();
		let cb = Checkbox::<()>::default()
			.label(oid.to_string())
			.checked(entry.selected);
		let view = entry.view;
		ui!(patch doc, root =>
			<div class="sq-ex-it" style:--i={(*i).min(12)}>
				<Checkbox props={cb} on:action={move |doc, node, act: &CheckAction| {
					let CheckAction::Changed(on) = act;
					doc.emit(node, PickerAct::Row(oid.clone(), *on));
					true
				}}/>
				<span class="k" aria-hidden="true">
					if view {
						<i:eye/>
						{tr!("sqlite.dialogs_export_data.view")}
					} else {
						<i:grid/>
					}
				</span>
			</div>
		);
	}
}

/// The checkable list of tables an export starts from (DB4S's
/// `listTables` with Select All / Deselect All, here a tri-state head).
pub(super) struct Picker {
	/// `.sq-ex-pick` (`PickerPane`).
	root:    NodeId,
	/// List label.
	label:   String,
	/// Shown while there is nothing to pick.
	empty:   String,
	/// The rows.
	entries: Vec<Entry>,
}

/// A dialog holding a [`Picker`]: the picker's rows reach it through
/// [`super::with`].
pub(super) trait Picks: Kind {
	/// The kit dialog.
	fn handle(&self) -> DialogHandle;
	/// Its picker.
	fn picker(&mut self) -> Option<&mut Picker>;
	/// The selection changed: counts, previews and file names follow.
	fn picked(ui: &mut Document, d: &mut Self);
}

/// Runs `f` on block `id`'s picker of dialog `D`, then `D::picked`.
fn pick<D: Picks>(app: &mut Tern, id: u64, f: impl FnOnce(&mut Document, &mut Picker)) {
	super::with::<D, _>(app, id, |ui, d| {
		if let Some(p) = d.picker() {
			f(ui, p);
		}
		d.handle().set_error(ui, None);
		D::picked(ui, d);
	});
	app.render();
}

impl Picker {
	/// Mounts the list into `parent` (`label` names it) with `items`
	/// (object, whether a view), those `selected` checked.
	pub(super) fn mount<D: Picks>(
		ui: &mut Document,
		parent: NodeId,
		id: u64,
		label: &str,
		items: Vec<(ObjectId, bool)>,
		selected: &dyn Fn(&ObjectId) -> bool,
		empty: std::borrow::Cow<'static, str>,
	) -> Self {
		let entries: Vec<Entry> = items
			.into_iter()
			.map(|(oid, view)| {
				let selected = selected(&oid);
				Entry { oid, view, selected }
			})
			.collect();
		let empty = empty.into_owned();
		let root = ui.mount_component::<PickerPane>(parent, PickerProps {
			label:   label.to_owned(),
			empty:   empty.clone(),
			entries: entries.clone(),
		});
		ui.on_action(root, move |doc, act: &PickerAct| {
			let act = act.clone();
			crate::view::defer(doc, move |app| match act {
				PickerAct::All(on) => pick::<D>(app, id, |ui, p| p.set_all(ui, on)),
				PickerAct::Row(oid, on) => {
					pick::<D>(app, id, |ui, p| {
						p.set(ui, &oid, on);
					});
				},
			});
			true
		});
		Self { root, label: label.to_owned(), empty, entries }
	}

	fn sync(&self, ui: &mut Document) {
		ui.patch_component::<PickerPane>(self.root, PickerProps {
			label:   self.label.clone(),
			empty:   self.empty.clone(),
			entries: self.entries.clone(),
		});
	}

	/// Rebuilds the rows for `items`, `selected` checked.
	fn fill(
		&mut self,
		ui: &mut Document,
		items: Vec<(ObjectId, bool)>,
		selected: &dyn Fn(&ObjectId) -> bool,
	) {
		self.entries = items
			.into_iter()
			.map(|(oid, view)| {
				let selected = selected(&oid);
				Entry { oid, view, selected }
			})
			.collect();
		self.sync(ui);
	}

	/// Re-lists `items` after the schema changed, keeping what stayed
	/// checked.
	pub(super) fn relist<D: Picks>(
		&mut self,
		ui: &mut Document,
		_id: u64,
		items: Vec<(ObjectId, bool)>,
	) {
		let kept: Vec<ObjectId> = self.selected();
		self.fill(ui, items, &|o| kept.contains(o));
	}

	/// Checks or unchecks `oid`; false when it isn't listed.
	pub(super) fn set(&mut self, ui: &mut Document, oid: &ObjectId, on: bool) -> bool {
		let Some(e) = self.entries.iter_mut().find(|e| e.oid == *oid) else {
			return false;
		};
		e.selected = on;
		self.sync(ui);
		true
	}

	/// Checks or unchecks every row (Select All / Deselect All).
	pub(super) fn set_all(&mut self, ui: &mut Document, on: bool) {
		for e in &mut self.entries {
			e.selected = on;
		}
		self.sync(ui);
	}

	/// The checked objects, in list order.
	pub(super) fn selected(&self) -> Vec<ObjectId> {
		self
			.entries
			.iter()
			.filter(|e| e.selected)
			.map(|e| e.oid.clone())
			.collect()
	}

	/// How many rows it lists.
	pub(super) const fn len(&self) -> usize {
		self.entries.len()
	}

	/// The listed object shown as `name` (`t`, `aux.t`).
	#[cfg(native)]
	pub(super) fn find(&self, name: &str) -> Option<ObjectId> {
		self
			.entries
			.iter()
			.find(|e| e.oid.to_string() == name)
			.map(|e| e.oid.clone())
	}

	/// The rows for `state`.
	pub(super) fn state(&self) -> serde_json::Value {
		self
			.entries
			.iter()
			.map(|e| {
				serde_json::json!({
					"name": e.oid.to_string(),
					"schema": e.oid.schema,
					"kind": if e.view { "view" } else { "table" },
					"selected": e.selected,
				})
			})
			.collect()
	}

	/// Runs the list's world words.
	#[cfg(native)]
	pub(super) fn check(&mut self, ui: &mut Document, check: &Check) -> Result<(), String> {
		match check {
			Check::All => self.set_all(ui, true),
			Check::None => self.set_all(ui, false),
			Check::Select { name, on } => {
				let oid = self.find(name).ok_or_else(|| {
					tr!("sqlite.dialogs_export_data.name_isn_t_listed", name = format!("{:?}", name))
				})?;
				self.set(ui, &oid, on.on());
			},
		}
		Ok(())
	}
}

/// The table list's world words (both export dialogs').
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Check {
	/// Checks or unchecks a listed table or view (`aux.t` outside main).
	#[op("select {name} {on}")]
	Select {
		/// The table or view as listed.
		name: String,
		/// Checked or not.
		on:   OnOff,
	},
	/// Checks every listed table and view.
	#[op("all")]
	All,
	/// Unchecks every listed table and view.
	#[op("none")]
	None,
}

// The dialog.

/// Which preset owns an Other edit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CsvField {
	Separator,
	Quote,
	Newline,
}

/// The format's controls.
enum Controls {
	/// Root of the retained CSV form.
	Csv(NodeId),
	/// JSON's Pretty print.
	Json(#[cfg(native)] CheckboxHandle),
}

/// The open Export CSV / JSON dialog.
pub(super) struct ExportData {
	/// The kit dialog.
	pub(super) handle: DialogHandle,
	/// The block.
	id:                u64,
	/// CSV or JSON.
	kind:              DataKind,
	/// The result and its suggested name, when exporting one.
	query:             Option<(Given, String)>,
	/// The table list (none for a query).
	picker:            Option<Picker>,
	/// CSV options.
	csv:               CsvChoices,
	/// JSON: indented.
	pretty:            bool,
	/// The format's controls.
	controls:          Controls,
	/// The destination line's text.
	dest:              Signal<String>,
	/// The schema version the list shows.
	seq:               u64,
}

impl Picks for ExportData {
	fn handle(&self) -> DialogHandle {
		self.handle
	}

	fn picker(&mut self) -> Option<&mut Picker> {
		self.picker.as_mut()
	}

	fn picked(ui: &mut Document, d: &mut Self) {
		d.show_dest(ui);
	}
}

impl ExportData {
	/// The engine's format with the options chosen.
	fn format(&self) -> DataFormat {
		format(self.kind, &self.csv, self.pretty)
	}

	/// The tables checked (empty for a query).
	fn tables(&self) -> Vec<ObjectId> {
		self.picker.as_ref().map_or_default(Picker::selected)
	}

	/// The file names the export writes (the query's suggested one).
	fn names(&self) -> Vec<String> {
		let format = self.format();
		match &self.query {
			Some((_, name)) => vec![format!("{name}{}", self.kind.extension())],
			None => self
				.tables()
				.iter()
				.map(|t| export::file_name(t, &format))
				.collect(),
		}
	}

	/// Updates the destination line.
	fn show_dest(&self, ui: &mut Document) {
		self.dest.set(ui, destination(&self.names()));
	}

	/// Reflects the choices without replacing any active text fields.
	fn show_csv(&self, ui: &mut Document, focus: Option<CsvField>) {
		let Controls::Csv(rows) = &self.controls else {
			return;
		};
		let id = self.id;
		let mut header = NodeId::default();
		let mut sep = NodeId::default();
		let mut quote = NodeId::default();
		let mut newline = NodeId::default();
		ui!(patch ui, *rows =>
			<div class="fm-rows">
				<Form ref={&mut header} class="bare" label=""/>
				<Form ref={&mut sep} label={tr!("sqlite.dialogs_export_data.field_separator")}/>
				<Form ref={&mut quote} label={tr!("sqlite.dialogs_export_data.quote_character")}/>
				<Form ref={&mut newline} label={tr!("sqlite.dialogs_export_data.new_lines")}/>
			</div>
		);
		let control = form_control(ui, header);
		ui!(patch ui, control =>
			<div class="fm-ctl">
				<Checkbox label={tr!("sqlite.dialogs_export_data.column_names_in_first_line")}
					checked={self.csv.header}
					on:action={move |doc, _, act: &CheckAction| {
						let CheckAction::Changed(on) = *act;
						crate::view::defer(doc, move |app| edit(app, id, |_, d| d.csv.header = on));
						true
					}}/>
			</div>
		);
		self.show_preset(ui, sep, CsvField::Separator, focus);
		self.show_preset(ui, quote, CsvField::Quote, focus);
		self.show_preset(ui, newline, CsvField::Newline, focus);
	}

	fn show_preset(&self, ui: &mut Document, row: NodeId, field: CsvField, focus: Option<CsvField>) {
		let id = self.id;
		let csv = &self.csv;
		let (label, other_label, options, value, text) = match field {
			CsvField::Separator => (
				tr!("sqlite.dialogs_export_data.field_separator"),
				tr!("sqlite.dialogs_export_data.other_field_separator"),
				Sep::options(),
				csv.sep.code(),
				&csv.sep_other,
			),
			CsvField::Quote => (
				tr!("sqlite.dialogs_export_data.quote_character"),
				tr!("sqlite.dialogs_export_data.other_quote_character"),
				Quote::options(),
				csv.quote.code(),
				&csv.quote_other,
			),
			CsvField::Newline => (
				tr!("sqlite.dialogs_export_data.new_line_characters"),
				tr!("sqlite.dialogs_export_data.other_new_line_characters"),
				Newline::options(),
				csv.newline.code(),
				&csv.newline_other,
			),
		};
		let line_break = field == CsvField::Newline;
		let placeholder = if line_break {
			tr!("sqlite.dialogs_export_data.text")
		} else {
			tr!("sqlite.dialogs_export_data.char")
		};
		let control = form_control(ui, row);
		let mut other = NodeId::default();
		ui!(patch ui, control =>
			<div class="fm-ctl">
				<Select label={label} options={options} value={value.to_owned()}
					on:action={move |doc, _, act: &SelectAction| {
						let SelectAction::Change(next) = act;
						let focus = (value != "other" && next == "other").then_some(field);
						let next = next.clone();
						crate::view::defer(doc, move |app| edit(app, id, |ui, d| {
							match field {
								CsvField::Separator => d.csv.sep = Sep::from_code(&next),
								CsvField::Quote => d.csv.quote = Quote::from_code(&next),
								CsvField::Newline => d.csv.newline = Newline::from_code(&next),
							}
							d.show_csv(ui, focus);
						}));
						true
					}}/>
				<TextField ref={&mut other} sm class={if line_break { "sq-ex-text" } else { "sq-ex-char" }}
					label={other_label} placeholder={placeholder} value={text.as_str()}
					on:action={move |doc, _, act: &FieldAction| {
						if let FieldAction::Input(text) = act {
							let text = text.clone();
							crate::view::defer(doc, move |app| edit(app, id, |_, d| {
								match field {
									CsvField::Separator => d.csv.sep_other = text,
									CsvField::Quote => d.csv.quote_other = text,
									CsvField::Newline => d.csv.newline_other = text,
								}
							}));
						}
						true
					}}/>
			</div>
		);
		ui.patch_attr(other, "hidden", (value != "other").then_some(""));
		let input = ui
			.component_state::<TextField>(other)
			.expect("mounted Other field")
			.field();
		input.sync_value(ui, None, text);
		if focus == Some(field) {
			input.focus(ui);
		}
	}
}

fn form_control(ui: &Document, row: NodeId) -> NodeId {
	ui.component_state::<Form>(row)
		.expect("mounted form row")
		.control
}

/// Changes block `id`'s Export data dialog with `f`, then its destination
/// line.
fn edit(app: &mut Tern, id: u64, f: impl FnOnce(&mut Document, &mut ExportData)) {
	super::with::<ExportData, _>(app, id, |ui, d| {
		f(ui, d);
		d.show_dest(ui);
	});
	app.render();
}

/// The objects Export data lists: every schema's tables and views (main
/// first, each schema sorted), whether each is a view.
fn listed(schema: &Schema) -> Vec<(ObjectId, bool)> {
	schema
		.browsables()
		.into_iter()
		.map(|o| {
			let view = schema.view(&o).is_some();
			(o, view)
		})
		.collect()
}

/// Opens Export data as `kind` for `source` in block `id`.
pub(super) fn open(app: &mut Tern, id: u64, kind: DataKind, source: Source) {
	let Some(view) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.is_open())
	else {
		return;
	};
	let schema = std::sync::Arc::clone(&view.schema);
	let seq = view.schema_seq;
	let memory = &app.session.settings.sqlite.dialogs;
	let csv = CsvChoices::remembered(memory);
	let pretty = memory.json_pretty;
	let browsed = super::block(app, id)
		.and_then(|b| b.project.browse_tabs.get(b.project.current_browse_tab))
		.map(|t| t.table.clone());
	let database = super::block(app, id).map_or_default(|b| b.name().to_owned());
	let title = match kind {
		DataKind::Csv => tr!("sqlite.dialogs_export_data.export_data_as_csv"),
		DataKind::Json => tr!("sqlite.dialogs_export_data.export_data_as_json"),
	};
	let (items, query) = match source {
		Source::Tables(tables) => (Some((listed(&schema), tables)), None),
		Source::Query { sql, snapshot, name } => (None, Some((Given::Sql(sql, snapshot), name))),
		Source::Rows { columns, rows, name } => {
			(None, Some((Given::Rows(Arc::new((columns, rows))), name)))
		},
	};
	// The query itself shows in full above the options.
	let subtitle = if query.is_some() {
		tr!(
			"sqlite.dialogs_export_data.query_result_database",
			database = stencil_i18n::Arg::display(&(database))
		)
	} else {
		database
	};
	let dialog = Dialog::new(title)
		.subtitle(subtitle)
		.icon(Icon::Download)
		.size(if query.is_some() {
			DialogSize::Md
		} else {
			DialogSize::Lg
		})
		.primary(tr!("sqlite.dialogs_export_data.export"), move |doc: &mut Document| {
			crate::view::defer(doc, move |app| accept(app, id, None));
		});
	let Some(handle) = super::open_dialog(app, id, dialog) else {
		return;
	};
	let ui = &mut app.ui;
	let root = ui!(retain ui, handle.body => <div class="sq-ex"/>);
	let picker = items.map(|(items, given)| {
		let preselect: Vec<ObjectId> = if given.is_empty() {
			browsed
				.filter(|b| items.iter().any(|(o, _)| o == b))
				.or_else(|| items.first().map(|(o, _)| o.clone()))
				.into_iter()
				.collect()
		} else {
			given
		};
		Picker::mount::<ExportData>(
			ui,
			root,
			id,
			&tr!("sqlite.dialogs_export_data.tables_and_views"),
			items,
			&|o| preselect.contains(o),
			tr!("sqlite.dialogs_export_data.no_tables_or_views_to_export"),
		)
	});
	let opts = ui!(retain ui, root => <div class="sq-ex-opts"/>);
	match &query {
		Some((Given::Sql(sql, _), _)) => {
			let q = ui.create(Tag::Div);
			ui.append(opts, q);
			let sql_s = sql.clone();
			ui!(patch ui, q =>
				<div class="sq-ex-q">
					<span class="sq-sql-label">{tr!("sqlite.dialogs_export_data.query")}</span>
					<pre class="sq-sql">{sql_s}</pre>
				</div>
			);
			ui.add_class(root, "query");
		},
		Some((Given::Rows(held), _)) => {
			let (columns, rows) = &**held;
			let q = ui.create(Tag::Div);
			ui.append(opts, q);
			ui!(patch ui, q =>
				<div class="sq-ex-q">
					<span class="sq-sql-label">{tr!("sqlite.dialogs_export_data.result")}</span>
					<pre class="sq-sql">{held_text(columns, rows.len())}</pre>
				</div>
			);
			ui.add_class(root, "query");
		},
		None => {},
	}
	let rows = form::section(
		ui,
		opts,
		Some(match kind {
			DataKind::Csv => "CSV",
			DataKind::Json => "JSON",
		}),
	);
	let controls = match kind {
		DataKind::Csv => Controls::Csv(rows),
		DataKind::Json => {
			let row = form::bare(ui, rows);
			let check = Checkbox::<()>::default()
				.label(tr!("sqlite.dialogs_export_data.pretty_print"))
				.checked(pretty)
				.title(tr!("sqlite.dialogs_export_data.indent_by_four_spaces_off_writes_one"))
				.render(ui, row.control);
			ui.on_action(check.root, move |doc, act: &CheckAction| {
				let CheckAction::Changed(on) = *act;
				crate::view::defer(doc, move |app| edit(app, id, |_, d| d.pretty = on));
				true
			});
			form::help(
				ui,
				rows,
				&tr!("sqlite.dialogs_export_data.integers_and_reals_as_numbers_text_as"),
			);
			#[cfg(wasm)]
			let _ = check;
			Controls::Json(
				#[cfg(native)]
				check,
			)
		},
	};
	let dest = Signal::new(String::new());
	let _ =
		ui!(retain ui, opts => <div class="sq-ex-dest"><i:folder/><span bind:text={dest}/></div>);
	let d = ExportData { handle, id, kind, query, picker, csv, pretty, controls, dest, seq };
	d.show_csv(ui, None);
	d.show_dest(ui);
	handle.focus_first(ui);
	super::put(app, id, Open::Data(Box::new(d)));
	app.render();
}

/// Re-lists the tables when the schema changed (`seq` is the view's).
pub(super) fn sync(ui: &mut Document, d: &mut ExportData, schema: &Schema, seq: u64) {
	if d.seq == seq {
		return;
	}
	d.seq = seq;
	let id = d.id;
	if let Some(p) = d.picker.as_mut() {
		p.relist::<ExportData>(ui, id, listed(schema));
	}
	d.show_dest(ui);
}

/// Where a native dialog's answer goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// The file for one table or the query.
	File,
	/// The folder for several tables.
	Folder,
}

/// Export…: checks the selection, then asks where to (or exports to
/// `path`, the file or with several tables the folder).
pub(super) fn accept(app: &mut Tern, id: u64, path: Option<PathBuf>) {
	let Some(d) = super::get::<ExportData>(app, id) else {
		return;
	};
	let names = d.names();
	let kind = d.kind;
	if names.is_empty() {
		super::error(
			app,
			id,
			Some(&tr!("sqlite.dialogs_export_data.please_select_at_least_1_table")),
		);
		return;
	}
	let many = names.len() > 1;
	if let Some(path) = path {
		start(app, id, path);
		return;
	}
	// A browser tab downloads each file under its name.
	if cfg!(wasm) {
		let path = if many {
			PathBuf::new()
		} else {
			names.into_iter().next().map_or_default(PathBuf::from)
		};
		start(app, id, path);
		return;
	}
	if many {
		let dialog = OpenDialog {
			title: Some(tr!("sqlite.dialogs_export_data.choose_a_directory").into_owned()),
			message: Some(tr!(
				"sqlite.dialogs_export_data.each_of_the_value_tables_goes_to",
				value = stencil_i18n::Arg::display(&(names.len()))
			)),
			button: Some(tr!("sqlite.dialogs_export_data.export_2").into_owned()),
			pick: Pick::Directories,
			..OpenDialog::default()
		};
		super::ask_open(app, id, dialog, super::Asked::Data(Asked::Folder));
	} else {
		let filter = |name: &str, ext: &[&str]| FileFilter {
			name:       name.to_owned(),
			extensions: ext.iter().map(|e| (*e).to_owned()).collect(),
		};
		let filters = match kind {
			DataKind::Csv => vec![
				filter(&tr!("sqlite.dialogs_export_data.comma_separated_values_files"), &["csv"]),
				filter(&tr!("sqlite.dialogs_export_data.tab_separated_values_files"), &["tsv"]),
				filter(&tr!("sqlite.dialogs_export_data.delimiter_separated_values_files"), &["dsv"]),
				filter(&tr!("sqlite.dialogs_export_data.text_files"), &["txt"]),
				filter(&tr!("sqlite.dialogs_export_data.all_files"), &["*"]),
			],
			DataKind::Json => vec![
				filter(&tr!("sqlite.dialogs_export_data.json_files"), &["json", "js"]),
				filter(&tr!("sqlite.dialogs_export_data.text_files"), &["txt"]),
				filter(&tr!("sqlite.dialogs_export_data.all_files"), &["*"]),
			],
		};
		let dialog = SaveDialog {
			title: Some(
				tr!("sqlite.dialogs_export_data.choose_a_filename_to_export_data").into_owned(),
			),
			button: Some(tr!("sqlite.dialogs_export_data.export_2").into_owned()),
			name: names.into_iter().next(),
			filters,
			..SaveDialog::default()
		};
		super::ask_save(app, id, dialog, super::Asked::Data(Asked::File));
	}
}

/// The native dialog answered: the export starts (a cancel keeps the
/// dialog open to change the options).
pub(super) fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	if super::get::<ExportData>(app, id).is_none() {
		return;
	}
	let folder = asked == Asked::Folder;
	let path = match (asked, result) {
		(Asked::File, DialogResult::Save(Some(path))) => path.clone(),
		(Asked::Folder, DialogResult::Open { files, .. }) if let Some(dir) = files.first() => {
			dir.clone()
		},
		_ => return,
	};
	super::note_dir(
		app,
		if folder {
			&path
		} else {
			path.parent().unwrap_or(&path)
		},
	);
	start(app, id, path);
}

/// Remembers the options and runs the export to `path` (the folder when
/// several tables are checked).
fn start(app: &mut Tern, id: u64, path: PathBuf) {
	let Some(d) = super::get::<ExportData>(app, id) else {
		return;
	};
	let format = d.format();
	let tables = d.tables();
	let query = d.query.clone();
	let kind = d.kind;
	let (csv, pretty) = (d.csv.clone(), d.pretty);
	let memory = &mut app.session.settings.sqlite.dialogs;
	match kind {
		DataKind::Csv => csv.remember(memory),
		DataKind::Json => memory.json_pretty = pretty,
	}
	app.session.save_settings();
	super::error(app, id, None);
	let one = match (query, tables.as_slice()) {
		(Some((given, _)), _) => Some(given),
		(None, [table]) => Some(Given::Sql(export::table_query(table), None)),
		_ => None,
	};
	if let Some(given) = one {
		let file = path
			.file_name()
			.map_or_default(|n| n.to_string_lossy().into_owned());
		let title = tr!(
			"sqlite.dialogs_export_data.exporting_file",
			file = stencil_i18n::Arg::display(&(file))
		);
		let given = match given {
			Given::Sql(sql, None) => ops::Given::Sql(sql),
			Given::Sql(_, Some(id)) => ops::Given::Snapshot(id),
			Given::Rows(held) => {
				let (columns, rows) = Arc::unwrap_or_clone(held);
				ops::Given::Rows { columns, rows }
			},
		};
		let (dest, transfer) = super::export_dest(app, id, &path);
		let op = Op::Export { given, format, dest };
		super::job(app, id, &title, op, move |app: &mut Tern, id: u64, reply: Reply| {
			let result = match reply {
				Reply::Exported(results) => results.into_iter().next(),
				_ => None,
			};
			let result = result.unwrap_or_else(|| {
				Err(Some(tr!("sqlite.dialogs_export_data.the_export_didn_t_run").into_owned()))
			});
			let result = super::deliver(app, id, transfer, &path, result);
			landed_one(app, id, &path, result);
		});
	} else {
		let files = files(&path, &tables, &format);
		let title = tr!(
			"sqlite.dialogs_export_data.exporting_value_tables",
			value = stencil_i18n::Arg::display(&(files.len()))
		);
		let (dests, delivers): (Vec<_>, Vec<_>) = files
			.into_iter()
			.map(|(table, file)| {
				let (dest, transfer) = super::export_dest(app, id, &file);
				((table, dest), (transfer, file))
			})
			.unzip();
		let op = Op::ExportTables { files: dests, format };
		super::job(app, id, &title, op, move |app: &mut Tern, id: u64, reply: Reply| {
			let results = match reply {
				Reply::Exported(results) => results,
				_ => Vec::new(),
			};
			// One file (a browser tab: one download) per table.
			let mut results = results.into_iter();
			let mut delivered = Vec::with_capacity(delivers.len());
			for (transfer, file) in &delivers {
				match results.next() {
					Some(result) => delivered.push(super::deliver(app, id, *transfer, file, result)),
					// Not reached before the stop: nothing came back.
					None => drop(super::deliver(app, id, *transfer, file, Err(None))),
				}
			}
			landed_many(app, id, &path, &tables, &delivered);
		});
	}
}

/// One file's export finished (`Err(None)`: stopped).
fn landed_one(app: &mut Tern, id: u64, path: &Path, result: Result<u64, Option<String>>) {
	let file = path
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	let shown = crate::session::display_path(path);
	match result {
		Ok(rows) => {
			super::close(app, id);
			toast_level(
				&mut app.ui,
				ToastLevel::Success,
				&tr!(
					"sqlite.dialogs_export_data.exported_value_to_file",
					value = stencil_i18n::Arg::display(&(rows_text(rows))),
					file = stencil_i18n::Arg::display(&(file))
				),
				&shown,
			);
		},
		Err(None) => {
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				&tr!("sqlite.dialogs_export_data.export_stopped"),
				&tr!("sqlite.dialogs_export_data.nothing_was_written"),
			);
		},
		Err(Some(message)) => {
			tracing::warn!(path = %path.display(), "data export failed");
			if super::get::<ExportData>(app, id).is_some() {
				super::error(app, id, Some(&message));
			} else {
				toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!(
						"sqlite.dialogs_export_data.couldn_t_export_file",
						file = stencil_i18n::Arg::display(&(file))
					),
					&message,
				);
			}
		},
	}
	app.render();
}

/// Several tables' exports finished: `results` in the order of `tables`
/// (the ones to go), up to a stop (`Err(None)`).
fn landed_many(
	app: &mut Tern,
	id: u64,
	dir: &Path,
	tables: &[ObjectId],
	results: &[Result<u64, Option<String>>],
) {
	let asked = tables.len();
	let done = results.iter().filter(|r| r.is_ok()).count();
	let rows: u64 = results.iter().filter_map(|r| r.as_ref().ok()).sum();
	let stopped = results.iter().any(|r| matches!(r, Err(None)));
	let failed: Vec<String> = tables
		.iter()
		.zip(results)
		.filter_map(|(table, r)| match r {
			Err(Some(e)) => Some(format!("{table}: {e}")),
			Err(None) | Ok(_) => None,
		})
		.collect();
	let shown = crate::session::display_path(dir);
	if stopped {
		let detail = tr!(
			"sqlite.dialogs_export_data.exported_done_of_asked_tables_before_the",
			done = stencil_i18n::Arg::display(&done),
			asked = stencil_i18n::Arg::display(&asked)
		);
		toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.dialogs_export_data.export_stopped"),
			&detail,
		);
	} else if failed.is_empty() {
		super::close(app, id);
		let title = tr!(
			"sqlite.dialogs_export_data.exported_done_tables_value",
			done = stencil_i18n::Arg::display(&done),
			value = stencil_i18n::Arg::display(&(rows_text(rows)))
		);
		toast_level(&mut app.ui, ToastLevel::Success, &title, &shown);
	} else {
		super::close(app, id);
		toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_export_data.export_finished_with_errors"),
			&failed.join(" · "),
		);
	}
	app.render();
}

/// The dialog's world words (see the module docs).
#[cfg(native)]
pub(super) fn command(app: &mut Tern, id: u64, words: &Words) -> Result<(), String> {
	let verb: Verb = words.read()?;
	let done = super::with::<ExportData, _>(app, id, |ui, d| d.run(ui, verb))
		.ok_or_else(|| tr!("sqlite.dialogs_export_data.export_data_isn_t_open").into_owned())?;
	app.render();
	done
}

/// The dialog's world words: the words after `sqlite dialogs` while it is
/// open.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum Verb {
	/// The table list's words.
	#[op(flatten)]
	Check(Check),
	/// Turns CSV's column names in the first line on or off.
	#[op("header {on}")]
	Header(OnOff),
	/// Picks the Other field separator, setting its text (none: empty).
	#[op("separator other [{text}]")]
	SepOther(Option<String>),
	/// Picks a field separator preset.
	#[op("separator {sep}")]
	Sep(Sep),
	/// Picks the Other quote character, setting its text (none: empty).
	#[op("quote other [{text}]")]
	QuoteOther(Option<String>),
	/// Picks a quote character preset.
	#[op("quote {quote}")]
	Quote(Quote),
	/// Picks the Other line break, setting its text (none: empty).
	///
	/// A quoted text takes `\n` and `\t` escapes.
	#[op("newline other [{text}]")]
	NewlineOther(Option<String>),
	/// Picks a line break preset.
	#[op("newline {newline}")]
	Newline(Newline),
	/// Turns JSON's pretty printing on or off.
	#[op("pretty {on}")]
	Pretty(OnOff),
}

#[cfg(native)]
impl ExportData {
	/// Runs `verb`.
	fn run(&mut self, ui: &mut Document, verb: Verb) -> Result<(), String> {
		let csv_only = |what: &str| {
			tr!(
				"sqlite.dialogs_export_data.the_json_export_has_no_what",
				what = stencil_i18n::Arg::display(&(what))
			)
		};
		match verb {
			Verb::Check(check) => {
				let picker = self
					.picker
					.as_mut()
					.ok_or_else(|| String::from("a query export lists no tables"))?;
				picker.check(ui, &check)?;
				self.handle.set_error(ui, None);
			},
			Verb::Pretty(on) => {
				let Controls::Json(check) = &self.controls else {
					return Err(
						tr!("sqlite.dialogs_export_data.the_csv_export_has_no_pretty_printing")
							.into_owned(),
					);
				};
				check.set_state(ui, on.on());
				self.pretty = on.on();
			},
			Verb::Header(_) if self.kind == DataKind::Json => return Err(csv_only("header line")),
			Verb::Sep(_) | Verb::SepOther(_) if self.kind == DataKind::Json => {
				return Err(csv_only("field separator"));
			},
			Verb::Quote(_) | Verb::QuoteOther(_) if self.kind == DataKind::Json => {
				return Err(csv_only("quote character"));
			},
			Verb::Newline(_) | Verb::NewlineOther(_) if self.kind == DataKind::Json => {
				return Err(csv_only("line break"));
			},
			Verb::Header(on) => self.csv.header = on.on(),
			Verb::Sep(sep) => self.csv.sep = sep,
			Verb::SepOther(text) => {
				self.csv.sep = Sep::Other;
				self.csv.sep_other = text.unwrap_or_default();
			},
			Verb::Quote(quote) => self.csv.quote = quote,
			Verb::QuoteOther(text) => {
				self.csv.quote = Quote::Other;
				self.csv.quote_other = text.unwrap_or_default();
			},
			Verb::Newline(newline) => self.csv.newline = newline,
			Verb::NewlineOther(text) => {
				self.csv.newline = Newline::Other;
				self.csv.newline_other = text.unwrap_or_default();
			},
		}
		self.show_csv(ui, None);
		self.show_dest(ui);
		Ok(())
	}
}

/// What `state` shows of the open dialog.
pub(super) fn state(d: &ExportData) -> serde_json::Value {
	let options = d.csv.options();
	serde_json::json!({
		"kind": d.kind.code(),
		"source": match &d.query {
			Some((Given::Sql(_, _), _)) => "query",
			Some((Given::Rows(_), _)) => "rows",
			None => "tables",
		},
		"query": match &d.query {
			Some((Given::Sql(sql, _), _)) => Some(sql.as_str()),
			_ => None,
		},
		"held_rows": match &d.query {
			Some((Given::Rows(held), _)) => Some(held.1.len()),
			_ => None,
		},
		"tables": d.picker.as_ref().map(Picker::state),
		"selected": d.tables().iter().map(ToString::to_string).collect::<Vec<_>>(),
		"files": d.names(),
		"header": d.csv.header,
		"separator_choice": d.csv.sep.code(),
		"separator": options.separator.map(String::from),
		"quote_choice": d.csv.quote.code(),
		"quote": options.quote.map(String::from),
		"newline_choice": d.csv.newline.code(),
		"newline": options.newline,
		"pretty": d.pretty,
	})
}

#[cfg(test)]
mod tests {
	use std::fs;

	use stencil_db::{
		csv::CsvOptions,
		sqlite::{
			conn::{Conn, OpenOptions, Source, Target},
			export::{self, DataFormat},
			ident::ObjectId,
		},
	};
	use stencil_window::grammar::OnOff;

	use super::{
		Check, CsvChoices, DataKind, Newline, Quote, Sep, Verb, destination, files, format,
	};
	use crate::settings::sqlite::DialogMemory;

	/// A memory database with values every option touches: separators,
	/// quotes and line breaks inside text, reals, blobs and NULL.
	fn db() -> Conn {
		let mut conn = Conn::new();
		conn.open(Target::Memory, &OpenOptions::default()).unwrap();
		conn
			.execute_clean(
				"CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT, score REAL, data BLOB);
			INSERT INTO t VALUES(1, 'a;b|c', 1.5, NULL);
			INSERT INTO t VALUES(2, 'it''s \"q\"', 2.0, X'00FF');
			INSERT INTO t VALUES(3, 'two
lines', 1e300 * 1e300, 'x');",
				Source::App,
			)
			.unwrap();
		conn.reload_schema().unwrap();
		conn
	}

	fn memory(separator: Option<char>, quote: Option<char>, newline: &str) -> DialogMemory {
		DialogMemory {
			export_header: false,
			export_separator: separator,
			export_quote: quote,
			export_newline: newline.to_owned(),
			..DialogMemory::default()
		}
	}

	#[test]
	fn remembered_options_show_as_db4s_presets_or_other() {
		let c = CsvChoices::remembered(&memory(Some('\t'), Some('\''), "\r\n"));
		assert_eq!((c.sep, c.quote, c.newline), (Sep::Tab, Quote::Single, Newline::Crlf));
		let c = CsvChoices::remembered(&memory(Some('#'), Some('`'), "\r"));
		assert_eq!((c.sep, c.sep_other.as_str()), (Sep::Other, "#"));
		assert_eq!((c.quote, c.quote_other.as_str()), (Quote::Other, "`"));
		assert_eq!((c.newline, c.newline_other.as_str()), (Newline::Other, "\r"));
		// No separator is Other left empty; no quote is the None preset.
		let c = CsvChoices::remembered(&memory(None, None, "\n"));
		assert_eq!(
			(c.sep, c.sep_other.as_str(), c.quote, c.newline),
			(Sep::Other, "", Quote::None, Newline::Lf)
		);
	}

	#[test]
	fn choices_map_to_engine_options_and_back_to_memory() {
		for (sep, quote, newline) in [
			(Some(','), Some('"'), "\n"),
			(None, None, "\r\n"),
			(Some('#'), Some('`'), "||"),
			(Some('|'), Some('\''), ""),
		] {
			let remembered = memory(sep, quote, newline);
			let choices = CsvChoices::remembered(&remembered);
			assert_eq!(choices.options(), CsvOptions {
				header: false,
				separator: sep,
				quote,
				newline: newline.to_owned(),
			});
			let mut back = DialogMemory::default();
			choices.remember(&mut back);
			assert_eq!(
				(back.export_header, back.export_separator, back.export_quote, back.export_newline),
				(false, sep, quote, newline.to_owned())
			);
		}
		// Other takes its field's first character (DB4S currentSeparatorChar).
		let mut c = CsvChoices::remembered(&DialogMemory::default());
		c.sep = Sep::Other;
		c.sep_other = String::from("::");
		c.quote = Quote::Other;
		c.quote_other = String::new();
		assert_eq!((c.separator(), c.quote_char()), (Some(':'), None));
	}

	/// The dialog's mapping writes exactly what the engine writes with
	/// the same options spelled out.
	#[test]
	fn exported_files_match_the_engine_byte_for_byte() {
		let conn = db();
		let dir = tempfile::tempdir().unwrap();
		let mut c = CsvChoices::remembered(&DialogMemory::default());
		(c.sep, c.quote, c.newline, c.header) = (Sep::Semicolon, Quote::Single, Newline::Crlf, true);
		let cases = [
			(
				format(DataKind::Csv, &c, true),
				DataFormat::Csv(CsvOptions {
					header:    true,
					separator: Some(';'),
					quote:     Some('\''),
					newline:   String::from("\r\n"),
				}),
			),
			(format(DataKind::Json, &c, false), DataFormat::Json { pretty: false }),
			(format(DataKind::Json, &c, true), DataFormat::Json { pretty: true }),
		];
		let table = ObjectId::main("t");
		for (mapped, spelled) in cases {
			let plan = files(dir.path(), std::slice::from_ref(&table), &mapped);
			let results = export::export_tables(&conn, &plan, &mapped, &mut |_| true);
			assert_eq!(results.len(), 1);
			assert_eq!(*results[0].result.as_ref().unwrap(), 3);
			let mut expected = Vec::new();
			match &spelled {
				DataFormat::Csv(o) => export::export_csv(
					&conn,
					&export::table_query(&table),
					&mut expected,
					o,
					&mut |_| true,
				),
				DataFormat::Json { pretty } => export::export_json(
					&conn,
					&export::table_query(&table),
					&mut expected,
					*pretty,
					&mut |_| true,
				),
			}
			.unwrap();
			assert_eq!(fs::read(&plan[0].1).unwrap(), expected, "{spelled:?}");
		}
	}

	#[test]
	fn several_tables_go_to_their_display_names_in_the_folder() {
		let dir = std::path::Path::new("/out");
		let tables = [ObjectId::main("albums"), ObjectId::new("aux", "t")];
		let plan = files(dir, &tables, &DataFormat::Json { pretty: true });
		let names: Vec<_> = plan.iter().map(|(_, p)| p.display().to_string()).collect();
		assert_eq!(names, ["/out/albums.json", "/out/aux.t.json"]);
	}

	#[test]
	fn destination_line_counts_files() {
		let names = |n: &[&str]| n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
		assert_eq!(destination(&[]), "Select at least one table to export.");
		assert_eq!(destination(&names(&["a.csv"])), "Saves a.csv where you choose.");
		assert_eq!(
			destination(&names(&["a.csv", "b.csv", "c.csv", "d.csv"])),
			"Saves a.csv, b.csv and 2 more into the folder you choose."
		);
	}

	#[test]
	fn world_words_parse_every_option() {
		let p = |line: &str| line.parse::<Verb>();
		assert_eq!(p("separator tab"), Ok(Verb::Sep(Sep::Tab)));
		assert_eq!(p("separator ;"), Ok(Verb::Sep(Sep::Semicolon)));
		assert_eq!(p("separator other \"#\""), Ok(Verb::SepOther(Some(String::from("#")))));
		assert_eq!(p("separator other"), Ok(Verb::SepOther(None)));
		assert_eq!(p("quote none"), Ok(Verb::Quote(Quote::None)));
		assert_eq!(p("quote \"\\\"\""), Ok(Verb::Quote(Quote::Double)));
		assert_eq!(p("newline other ||"), Ok(Verb::NewlineOther(Some(String::from("||")))));
		assert_eq!(p("newline crlf"), Ok(Verb::Newline(Newline::Crlf)));
		assert_eq!(p("header off"), Ok(Verb::Header(OnOff::Off)));
		assert_eq!(p("pretty on"), Ok(Verb::Pretty(OnOff::On)));
		assert_eq!(
			p("select scratch.notes on"),
			Ok(Verb::Check(Check::Select { name: String::from("scratch.notes"), on: OnOff::On }))
		);
		assert_eq!(p("none"), Ok(Verb::Check(Check::None)));
		assert!(p("separator x").is_err());
		assert!(p("header maybe").is_err());
		for line in ["separator ;", "separator other \"#\"", "quote \"\\\"\"", "select a on", "all"] {
			let verb = p(line).expect(line);
			assert_eq!(p(&verb.to_string()), Ok(verb), "{line}");
		}
	}
}
