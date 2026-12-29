//! The SQLite block's dialogs: kit dialogs scoped to the block, never windows.
//!
//! DB4S's Edit Table, Edit Index, Add Record, Import CSV, Import SQL,
//! Export CSV/JSON and Export SQL, each a glass card over a dim of the
//! block.
//!
//! One dialog is open per block at a time ([`DialogsView`] holds it, each
//! kind in its module). Their work runs on the block's connection: quick
//! checks and accepts as [`query`]s, long imports and exports as a [`job`]
//! with a progress strip and Stop. Native file dialogs and confirmations
//! they open answer through [`answer`] (their continuation);
//! [`menu_items`] gives the ⋯ Database menu its rows; [`Script`] is the
//! `sqlite dialogs …` world command.

mod add_record;
mod edit_index;
mod edit_table;
mod export_data;
mod export_sql;
mod import_csv;
mod import_sql;
mod select_items;

#[cfg(native)]
use std::num::NonZero;
use std::{fmt, path::PathBuf, str::FromStr, sync::Arc};

pub use export_data::DataKind;
pub(crate) use import_sql::Pending;
use stencil_db::sqlite::{
	ident::ObjectId,
	import::Source,
	ops::{Dest, Op, Reply, Ticket},
};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::{Dialog, DialogHandle, DialogSize, MenuItem};
use stencil_ui::{
	Document, EventKind, NodeId, RetainedComponent, Tag,
	top_layer::{InputTrap, LayerTier},
	ui,
};
use stencil_window::{
	grammar::{self, Arg, Grammar},
	system::{DialogResult, MessageBox, OpenDialog, SaveDialog},
};
use tern_icons::Icon;

use super::SqliteView;
use crate::{
	session::{Pane, sqlite::SqliteBlock},
	settings::sqlite::SqliteSettings,
	view::{Tern, keymap::sqlite::dialogs::Key as Chord, menus},
};

/// What runs on the UI thread with a [`query`]'s or [`job`]'s reply (it
/// closes the dialog, shows an error, toasts…).
type Answer = Box<dyn FnOnce(&mut Tern, u64, Reply)>;

/// The block's dialog host and what it has open.
pub struct DialogsView {
	/// `.sq-dialogs`, over the block's body (the progress strip of a job
	/// without a dialog of its own mounts here).
	pub root:  NodeId,
	/// The open dialog.
	open:      Option<Open>,
	/// The import or export running.
	job:       Option<Job>,
	/// Quick work in flight (data checks, accepts).
	queries:   Vec<(Ticket, Answer)>,
	/// A clipboard paste was asked for: it goes to Import CSV.
	clipboard: bool,
	/// The open popover (column picker, foreign key editor).
	popover:   Option<select_items::Popover>,
}

impl DialogsView {
	/// Whether a dialog is open (the block's other chords wait).
	pub const fn is_open(&self) -> bool {
		self.open.is_some()
	}

	/// Whether work runs (world commands wait for it).
	pub fn busy(&self) -> bool {
		self.job.is_some() || !self.queries.is_empty()
	}
}

/// An open dialog.
enum Open {
	/// Edit Table / Create Table.
	Table(Box<edit_table::EditTable>),
	/// Edit Index / Create Index.
	Index(Box<edit_index::EditIndex>),
	/// Add Record (Insert Values).
	Record(Box<add_record::AddRecord>),
	/// Import CSV.
	Csv(Box<import_csv::ImportCsv>),
	/// Export CSV / JSON.
	Data(Box<export_data::ExportData>),
	/// Export SQL.
	Sql(Box<export_sql::ExportSql>),
}

impl Open {
	/// The kit dialog.
	fn handle(&self) -> DialogHandle {
		match self {
			Self::Table(d) => d.handle,
			Self::Index(d) => d.handle,
			Self::Record(d) => d.handle,
			Self::Csv(d) => d.handle,
			Self::Data(d) => d.handle,
			Self::Sql(d) => d.handle,
		}
	}

	/// Its name in `state` and world commands.
	const fn code(&self) -> &'static str {
		match self {
			Self::Table(_) => "edit-table",
			Self::Index(_) => "edit-index",
			Self::Record(_) => "add-record",
			Self::Csv(_) => "import-csv",
			Self::Data(_) => "export-data",
			Self::Sql(_) => "export-sql",
		}
	}
}

/// A dialog kind [`with`] and [`get`] reach.
trait Kind: Sized {
	/// It, when `open` is one.
	fn of(open: &Open) -> Option<&Self>;
	/// It, mutably.
	fn of_mut(open: &mut Open) -> Option<&mut Self>;
}

/// Implements [`Kind`] for a dialog type held by `Open::$variant`.
macro_rules! kind {
	($ty:ty, $variant:ident) => {
		impl Kind for $ty {
			fn of(open: &Open) -> Option<&Self> {
				match open {
					Open::$variant(d) => Some(d),
					_ => None,
				}
			}

			fn of_mut(open: &mut Open) -> Option<&mut Self> {
				match open {
					Open::$variant(d) => Some(d),
					_ => None,
				}
			}
		}
	};
}

kind!(edit_table::EditTable, Table);
kind!(edit_index::EditIndex, Index);
kind!(add_record::AddRecord, Record);
kind!(import_csv::ImportCsv, Csv);
kind!(export_data::ExportData, Data);
kind!(export_sql::ExportSql, Sql);

/// Runs `f` on block `id`'s open dialog of kind `D` with the UI.
fn with<D: Kind, R>(
	app: &mut Tern,
	id: u64,
	f: impl FnOnce(&mut Document, &mut D) -> R,
) -> Option<R> {
	let Tern { ui, stage, .. } = app;
	let d = stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)?
		.dialogs
		.open
		.as_mut()
		.and_then(D::of_mut)?;
	Some(f(ui, d))
}

/// Block `id`'s open dialog of kind `D`.
fn get<D: Kind>(app: &Tern, id: u64) -> Option<&D> {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)?
		.dialogs
		.open
		.as_ref()
		.and_then(D::of)
}

/// Opens `dialog` (built by its module) as block `id`'s dialog: the one
/// open before closes without its cancel.
fn put(app: &mut Tern, id: u64, open: Open) {
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::sqlite::SqliteView>(id) else {
		open.handle().close(ui);
		return;
	};
	let sheet = match &open {
		Open::Csv(_) => Some((
			tr!("sqlite.dialogs.import_csv"),
			tr!("sqlite.dialogs.a_table_from_csv_files"),
			tr!("sqlite.dialogs.import"),
		)),
		Open::Data(_) => Some((
			tr!("sqlite.dialogs.export_data"),
			tr!("sqlite.dialogs.csv_or_json_tables_and_views"),
			tr!("sqlite.dialogs.export_2"),
		)),
		Open::Sql(_) => Some((
			tr!("sqlite.dialogs.export_sql"),
			tr!("sqlite.dialogs.the_database_as_sql_statements"),
			tr!("sqlite.dialogs.export_2"),
		)),
		Open::Table(_) | Open::Index(_) | Open::Record(_) => None,
	};
	let handle = open.handle();
	if let Some(old) = view.dialogs.open.replace(open) {
		old.handle().close(ui);
	}
	if let Some((title, sub, go)) = sheet.filter(|_| super::phone_query::on(&app.ui)) {
		super::phone_query::dialog_sheet(app, handle, &title, &sub, &go);
	}
}

/// The Back levels of block `id`'s schema pages on the phone, the
/// database first; `None` while none show.
pub fn phone_levels(app: &Tern, id: u64) -> Option<Vec<String>> {
	edit_table::phone_levels(app, id, super::phone_query::db_label(app, id))
}

/// Up one level of block `id`'s schema pages; from the table page Back
/// cancels them as Cancel would. Whether they showed.
pub fn phone_pop(app: &mut Tern, id: u64) -> bool {
	if phone_levels(app, id).is_none() {
		return false;
	}
	if !edit_table::phone_pop(app, id) {
		cancel_open(app, id);
	}
	app.render();
	true
}

/// Closes block `id`'s open dialog as its Cancel does.
fn cancel_open(app: &mut Tern, id: u64) {
	let handle = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.open.as_ref())
		.map(Open::handle);
	if let Some(handle) = handle {
		handle.close(&mut app.ui);
		cancelled(app, id);
	}
}

/// Import CSV… in the database sheet: the files first, then the options
/// in a sheet of their own.
pub fn phone_import_csv(app: &mut Tern, id: u64) {
	import_csv::ask_files(app, id);
}

/// Export data… in the database sheet: the tables and options in a sheet
/// of their own.
pub fn phone_export_data(app: &mut Tern, id: u64, kind: DataKind) {
	export_data::open(app, id, kind, export_data::Source::Tables(Vec::new()));
}

/// Export SQL… in the database sheet.
pub fn phone_export_sql(app: &mut Tern, id: u64) {
	export_sql::open(app, id, Vec::new());
}

/// The kit dialog for block `id`: `dialog` with the close that drops the
/// block's state (its kind's cancel runs, as Esc, Cancel and × do), over
/// the block's body. `None` while the block isn't open.
fn open_dialog(app: &mut Tern, id: u64, dialog: Dialog) -> Option<DialogHandle> {
	let scope = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.is_open())?
		.root;
	close_popover(app, id);
	let handle = dialog
		.on_close(move |doc: &mut Document| crate::view::defer(doc, move |app| cancelled(app, id)))
		.open(&mut app.ui, scope);
	super::skin_dialog(&mut app.ui, handle);
	Some(handle)
}

/// Closes block `id`'s dialog after it did its work.
fn close(app: &mut Tern, id: u64) {
	close_popover(app, id);
	let open = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.open.take());
	if let Some(open) = open {
		let handle = open.handle();
		handle.close(&mut app.ui);
		super::phone_query::dialog_closed(app, handle);
	}
	app.render();
}

/// The dialog closed through Esc, Cancel or ×: its kind undoes what it
/// started (Edit Table's savepoint).
fn cancelled(app: &mut Tern, id: u64) {
	close_popover(app, id);
	let open = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.open.take());
	if let Some(handle) = open.as_ref().map(Open::handle) {
		super::phone_query::dialog_closed(app, handle);
	}
	if let Some(Open::Table(d)) = open {
		edit_table::cancelled(app, id, &d);
	} else if let Some(Open::Index(d)) = open {
		edit_index::cancelled(app, id, &d);
	}
	stop(app, id);
	app.render();
}

/// Shows `error` (SQLite's message) in block `id`'s dialog, or clears it.
fn error(app: &mut Tern, id: u64, error: Option<&str>) {
	let Tern { ui, stage, .. } = app;
	if let Some(open) = stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.open.as_ref())
	{
		let handle = open.handle();
		handle.set_error(ui, error);
		handle.set_busy(ui, false);
		if error.is_some() {
			handle.shake(ui);
		}
	}
}

/// Opens the popover `popover` in block `id` (one at a time), or closes
/// both when the open one has the same anchor (its control's second
/// click). Input outside it and its anchor cancels it.
fn set_popover(app: &mut Tern, id: u64, popover: select_items::Popover) {
	let (root, anchor) = (popover.root(), popover.anchor());
	let again = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.popover.as_ref())
		.is_some_and(|p| p.anchor() == anchor);
	close_popover(app, id);
	if again {
		popover.close(&mut app.ui);
		return;
	}
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.dialogs.popover = Some(popover);
		app.ui
			.show_top_layer(root, LayerTier::Popover, InputTrap::None);
		app.ui.set_layer_light_dismiss(root, Some(anchor));
		app.ui.on(root, EventKind::Dismiss, move |doc, _| {
			crate::view::defer(doc, move |app| {
				close_popover(app, id);
				app.render();
			});
		});
	}
}

/// Closes block `id`'s popover.
fn close_popover(app: &mut Tern, id: u64) {
	let Tern { ui, stage, .. } = app;
	if let Some(p) = stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.dialogs.popover.take())
	{
		p.close(ui);
	}
}

/// Re-reads block `id`'s status and schema after a dialog changed the
/// database (shown rows fetch again), quietly.
fn refresh(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.submit("", true, Op::Refresh { schema: true });
	}
}

/// Sends `op` to block `id`'s engine; `then` runs on the UI thread with
/// its reply once it lands. Quick work: data checks, accepts.
fn query(app: &mut Tern, id: u64, op: Op, then: impl FnOnce(&mut Tern, u64, Reply) + 'static) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return;
	};
	let Some(db) = &view.db else {
		return;
	};
	let ticket = db.submit(op);
	view.dialogs.queries.push((ticket, Box::new(then)));
}

/// `done` of `total` in thousandths (unknown or empty totals: 0).
pub(super) fn permille(done: u64, total: Option<u64>) -> u16 {
	match total {
		Some(total) if total > 0 => (u128::from(done.min(total)) * 1000 / u128::from(total))
			.try_into()
			.unwrap_or(1000),
		_ => 0,
	}
}

#[derive(Clone, Copy)]
enum JobAct {
	Stop,
}

#[derive(Clone, PartialEq, Eq)]
struct JobStripProps {
	title:     String,
	permille:  Option<u16>,
	show_stop: bool,
}

struct JobStripState {
	props: JobStripProps,
	dirty: bool,
}

struct JobStrip;

impl RetainedComponent for JobStrip {
	type Action = JobAct;
	type Props<'a> = JobStripProps;
	type State = JobStripState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-job");
		doc.set_attr(root, "role", "status");
		doc.set_attr(root, "aria-live", "polite");
		doc.append(parent, root);
		(root, JobStripState { props, dirty: true })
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
		let unknown = p.permille.is_none();
		let count = p.permille.map_or_default(|v| format!("{}%", v / 10));
		let hidden = (!p.show_stop).then_some("");
		ui!(patch doc, root =>
			<div class="sq-job" class:unknown={unknown} role="status" aria-live="polite">
				<span class="sq-job-t">{p.title.clone()}</span>
				<div class="sq-job-bar" role="progressbar" aria-label={p.title.clone()}>
					<div class="sq-job-fill" style:--v={p.permille.map(|v| f32::from(v) / 1000.0)}/>
				</div>
				<span class="sq-job-n">{count}</span>
				<button class="btn sm ghost sq-job-stop" hidden={hidden}
					on:click={JobAct::Stop}>{tr!("sqlite.dialogs.stop")}</button>
			</div>
		);
	}
}

/// An import or export running.
struct Job {
	/// Its op's ticket.
	ticket: Ticket,
	/// What runs with its reply.
	then:   Answer,
	/// Title for the progress strip.
	title:  String,
	/// Units done, as last reported.
	done:   u64,
	/// Units in all, when known.
	total:  Option<u64>,
	/// `.sq-job`, the progress strip (`JobStrip`).
	strip:  NodeId,
	/// Its own small dialog, when no dialog was open to hold the strip.
	own:    Option<DialogHandle>,
	/// The permille shown.
	shown:  Option<u16>,
}

/// Stop: block `id`'s engine gives up on the job running (it answers once
/// it stopped).
fn stop(app: &Tern, id: u64) {
	if let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id)
		&& let (Some(job), Some(db)) = (&view.dialogs.job, &view.db)
	{
		db.cancel(job.ticket);
	}
}

/// Starts long `op` (`title`: `Importing albums.csv…`) on block `id`'s
/// engine with a progress strip and Stop in the open dialog (or a small
/// dialog of its own); the strip follows the op's progress, and `then`
/// runs with its reply once it lands. False when another job runs.
fn job(
	app: &mut Tern,
	id: u64,
	title: &str,
	op: Op,
	then: impl FnOnce(&mut Tern, u64, Reply) + 'static,
) -> bool {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return false;
	};
	if view.dialogs.job.is_some() {
		stencil_kit::toast(
			&mut app.ui,
			&tr!("sqlite.dialogs.another_import_or_export_runs"),
			&tr!("sqlite.dialogs.wait_for_it_or_stop_it_first"),
		);
		return false;
	}
	if view.db.is_none() {
		return false;
	}
	let holder = view.dialogs.open.as_ref().map(Open::handle);
	let (parent, own) = if let Some(handle) = holder {
		(handle.card, None)
	} else {
		let Some(handle) = open_dialog(
			app,
			id,
			Dialog::new(title)
				.icon(Icon::Database)
				.size(DialogSize::Sm)
				.cancel(tr!("sqlite.dialogs.stop"))
				.on_close(move |doc: &mut Document| crate::view::defer(doc, move |app| stop(app, id))),
		) else {
			return false;
		};
		(handle.body, Some(handle))
	};
	let Some(ticket) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.db.as_ref())
		.map(|db| db.submit(op))
	else {
		return false;
	};
	let ui = &mut app.ui;
	let show_stop = own.is_none();
	let strip = ui.mount_component::<JobStrip>(parent, JobStripProps {
		title: title.to_owned(),
		permille: None,
		show_stop,
	});
	ui.on_action(strip, move |doc, act: &JobAct| {
		let JobAct::Stop = act;
		crate::view::defer(doc, move |app| stop(app, id));
		true
	});
	if let Some(handle) = holder {
		// The strip sits above the footer.
		ui.insert_before(handle.card, strip, Some(handle.foot));
		handle.set_busy(ui, true);
	}
	let job = Job {
		ticket,
		then: Box::new(then),
		title: title.to_owned(),
		done: 0,
		total: None,
		strip,
		own,
		shown: None,
	};
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.dialogs.job = Some(job);
	}
	app.render();
	true
}

/// A finished query's continuation, run once its reply landed.
type Landed = Box<dyn FnOnce(&mut Tern, u64)>;

/// Lands block `id`'s finished work and moves its progress; whether
/// anything changed (the caller renders).
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return false;
	};
	let mut landed: Vec<Landed> = Vec::new();
	let mut i = 0;
	while i < view.dialogs.queries.len() {
		match view.inbox.take_ticket(view.dialogs.queries[i].0) {
			Some(reply) => {
				let (_, then) = view.dialogs.queries.remove(i);
				landed.push(Box::new(move |app: &mut Tern, id: u64| then(app, id, reply)));
			},
			None => i += 1,
		}
	}
	let mut moved = false;
	let reply = view
		.dialogs
		.job
		.as_ref()
		.and_then(|job| view.inbox.take_ticket(job.ticket));
	if let Some(reply) = reply {
		if let Some(job) = view.dialogs.job.take() {
			let holder = view.dialogs.open.as_ref().map(Open::handle);
			app.ui.remove(job.strip);
			if let Some(own) = job.own.filter(|h| h.is_open(&app.ui)) {
				own.close(&mut app.ui);
			}
			if let Some(handle) = holder {
				handle.set_busy(&mut app.ui, false);
			}
			let then = job.then;
			landed.push(Box::new(move |app: &mut Tern, id: u64| then(app, id, reply)));
		}
	} else if let Some(job) = &mut view.dialogs.job
		&& let Some((done, total)) = view.inbox.progress(job.ticket)
	{
		(job.done, job.total) = (done, total);
		let permille = total.map(|_| permille(done, total));
		if permille != job.shown {
			job.shown = permille;
			let show_stop = job.own.is_none();
			app.ui
				.patch_component::<JobStrip>(job.strip, JobStripProps {
					title: job.title.clone(),
					permille,
					show_stop,
				});
			moved = true;
		}
	}
	let started = import_sql::pending(app, id);
	let any = !landed.is_empty() || started;
	for landing in landed {
		landing(app, id);
	}
	any || moved
}

/// Mounts block `id`'s dialog host into the block's `root` (`.tn-sql`),
/// which also takes files dropped on the block (DB4S's main-window drop:
/// open, attach or import).
#[derive(Clone, Copy)]
struct DialogDropOpen(bool);

/// Mounts block `id`'s dialog host into the block's `root` (`.tn-sql`),
/// which also takes files dropped on the block (DB4S's main-window drop:
/// open, attach or import).
pub fn mount(ui: &mut Document, root: NodeId, id: u64) -> DialogsView {
	let host = ui!(retain ui, root => <div class="sq-dialogs"/>);
	ui.set_state(root, DialogDropOpen(false));
	for kind in [EventKind::DragEnter, EventKind::DragOver] {
		ui.on(root, kind, move |doc, ev| {
			if ev.kinds.files > 0 && doc.state::<DialogDropOpen>(root).is_some_and(|o| o.0) {
				ev.prevent();
				ev.stop();
			}
		});
	}
	ui.on(root, EventKind::Drop, move |doc, ev| {
		let (files, blobs) = ev
			.data
			.as_ref()
			.map_or_default(|d| (d.files.clone(), d.blobs.clone()));
		if (files.is_empty() && blobs.is_empty())
			|| !doc.state::<DialogDropOpen>(root).is_some_and(|o| o.0)
		{
			return;
		}
		ev.prevent();
		ev.stop();
		crate::view::defer(doc, move |app| {
			if files.is_empty() {
				// A browser tab's files can only be imported.
				let contents = blobs.into_iter().map(|b| (b.name, b.bytes));
				import_csv::open_files(app, id, ImportFile::window(&[], contents));
			} else {
				dropped(app, id, files);
			}
		});
	});
	DialogsView {
		root:      host,
		open:      None,
		job:       None,
		queries:   Vec::new(),
		clipboard: false,
		popover:   None,
	}
}

/// Files dropped on block `id`: DB4S asks whether to open the first as the
/// database (or project), attach it, or import them all as CSV.
pub fn dropped(app: &mut Tern, id: u64, files: Vec<PathBuf>) {
	let n = files.len();
	let message = MessageBox {
		kind:     stencil_window::system::MessageKind::Question,
		title:    Some(tr!("sqlite.dialogs.dropped_files").into_owned()),
		message:  if n == 1 {
			tr!("sqlite.dialogs.what_should_happen_with_the_dropped_file").into_owned()
		} else {
			tr!(
				"sqlite.dialogs.what_should_happen_with_the_n_dropped",
				n = stencil_i18n::Arg::display(&n)
			)
		},
		detail:   Some(tr!("sqlite.dialogs.only_import_takes_more_than_one_file").into_owned()),
		buttons:  [
			tr!("sqlite.dialogs.drop_import_csv"),
			tr!("sqlite.dialogs.drop_open_database"),
			tr!("sqlite.dialogs.drop_attach_database"),
			tr!("sqlite.database.cancel"),
		]
		.map(std::borrow::Cow::into_owned)
		.to_vec(),
		default:  0,
		cancel:   Some(3),
		checkbox: None,
	};
	ask_message(app, id, message, Asked::Drop(files));
}

/// Brings the open dialog up to date with the view and its block (a new
/// schema re-lists tables).
pub fn sync(
	ui: &mut Document,
	view: &mut SqliteView,
	block: &SqliteBlock,
	settings: &SqliteSettings,
) {
	let _ = (block, settings);
	ui.set_state(view.root, DialogDropOpen(view.is_open()));
	// A database that closed (or failed to reopen) takes its dialog along.
	if !view.is_open() {
		if let Some(open) = view.dialogs.open.take() {
			open.handle().close(ui);
		}
		if let Some(p) = view.dialogs.popover.take() {
			p.close(ui);
		}
		return;
	}
	let seq = view.schema_seq;
	let schema = Arc::clone(&view.schema);
	match view.dialogs.open.as_mut() {
		Some(Open::Data(d)) => export_data::sync(ui, d, &schema, seq),
		Some(Open::Sql(d)) => export_sql::sync(ui, d, &schema, seq),
		_ => {},
	}
}

/// What a native dialog a block's dialog opened asks (a file to import, a
/// path to export to, a confirmation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// Edit Table's.
	Table(edit_table::Asked),
	/// Add Record's.
	Record(add_record::Asked),
	/// Import CSV's.
	Csv(import_csv::Asked),
	/// Import SQL's.
	Sql(import_sql::Asked),
	/// Export CSV/JSON's.
	Data(export_data::Asked),
	/// Export SQL's.
	Dump(export_sql::Asked),
	/// What to do with files dropped on the block.
	Drop(Vec<PathBuf>),
	/// An export offered as a download (a browser tab).
	Saved,
}

/// A file to import: on the block's host (`tern db --import-csv`), or
/// on the window's machine, by path or (a browser tab's) by contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportFile {
	/// A path on the block's host.
	Host(PathBuf),
	/// A path on the window's machine.
	Window(PathBuf),
	/// A window file a browser tab read.
	Contents {
		/// Its name.
		name:  String,
		/// Its bytes.
		bytes: Arc<[u8]>,
	},
}

impl ImportFile {
	/// The window files a dialog chose or a drop carried: `paths`, then
	/// `contents` (name, bytes).
	pub fn window(
		paths: &[PathBuf],
		contents: impl IntoIterator<Item = (String, Arc<[u8]>)>,
	) -> Vec<Self> {
		paths
			.iter()
			.cloned()
			.map(Self::Window)
			.chain(
				contents
					.into_iter()
					.map(|(name, bytes)| Self::Contents { name, bytes }),
			)
			.collect()
	}

	/// Its path, as shown (contents: the name).
	pub fn shown(&self) -> PathBuf {
		match self {
			Self::Host(path) | Self::Window(path) => path.clone(),
			Self::Contents { name, .. } => PathBuf::from(name),
		}
	}
}

/// What block `id`'s engine reads `file` through: a path it opens, or for
/// an engine on another host the window file uploaded there (it starts
/// now).
///
/// # Errors
/// When the window file can't be opened.
fn engine_source(app: &Tern, id: u64, file: &ImportFile) -> Result<Source, String> {
	let hosted = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.hosted.as_ref());
	match (file, hosted) {
		(ImportFile::Host(path), _) | (ImportFile::Window(path), None) => {
			Ok(Source::File(path.clone()))
		},
		(ImportFile::Window(path), Some(session)) => {
			let opened = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
			Ok(Source::Staged(session.upload(opened)))
		},
		(ImportFile::Contents { bytes, .. }, Some(session)) => {
			Ok(Source::Staged(session.upload(std::io::Cursor::new(Arc::clone(bytes)))))
		},
		// No window file has contents only for an engine here.
		(ImportFile::Contents { bytes, .. }, None) => {
			Ok(Source::Text(String::from_utf8_lossy(bytes).into_owned()))
		},
	}
}

/// Where block `id`'s engine exports window file `path` to: the file
/// itself for an engine here, else a transfer back from its host (the
/// id [`deliver`] takes).
fn export_dest(app: &Tern, id: u64, path: &std::path::Path) -> (Dest, Option<u64>) {
	match app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.hosted.as_ref())
	{
		Some(session) => {
			let transfer = session.download();
			(Dest::Window(transfer), Some(transfer))
		},
		None => (Dest::File(path.to_owned()), None),
	}
}

/// Lands an export to window file `path` that went through `transfer`
/// (none: the engine wrote the file): its bytes written there, or in a
/// browser tab offered as a download of that name. `result` is the
/// engine's; a delivery that fails turns it into the failure.
#[cfg_attr(
	native,
	expect(
		clippy::needless_pass_by_ref_mut,
		reason = "a browser tab's download needs the app mutably"
	)
)]
fn deliver(
	app: &mut Tern,
	id: u64,
	transfer: Option<u64>,
	path: &std::path::Path,
	result: Result<u64, Option<String>>,
) -> Result<u64, Option<String>> {
	let Some(transfer) = transfer else {
		return result;
	};
	let Some(session) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.hosted.clone())
	else {
		return result
			.and_then(|_| Err(Some(tr!("sqlite.dialogs.the_database_closed").into_owned())));
	};
	let bytes = session.take_download(transfer);
	let rows = result?;
	let bytes = bytes.map_err(Some)?;
	#[cfg(native)]
	std::fs::write(path, bytes).map_err(|e| Some(e.to_string()))?;
	#[cfg(wasm)]
	{
		let name = path
			.file_name()
			.map_or_else(|| String::from("export"), |n| n.to_string_lossy().into_owned());
		let dialog = SaveDialog { name: Some(name), ..SaveDialog::default() };
		super::save_file_then(app, dialog, Arc::from(bytes), move |app, result| {
			answer(app, id, Asked::Saved, &result);
		});
	}
	Ok(rows)
}

/// Opens native open dialog `dialog` for block `id`; its answer goes to
/// [`answer`] as `asked`.
fn ask_open(app: &mut Tern, id: u64, mut dialog: OpenDialog, asked: Asked) {
	if dialog.directory.is_none() {
		dialog.directory = super::dialog_dir(app);
	}
	super::open_dialog_then(app, dialog, move |app, result| answer(app, id, asked, &result));
}

/// Opens native save dialog `dialog` for block `id`; its answer goes to
/// [`answer`] as `asked`.
fn ask_save(app: &mut Tern, id: u64, mut dialog: SaveDialog, asked: Asked) {
	if dialog.directory.is_none() {
		dialog.directory = super::dialog_dir(app);
	}
	super::save_dialog_then(app, dialog, move |app, result| answer(app, id, asked, &result));
}

/// Opens native message box `message` for block `id`; its answer goes to
/// [`answer`] as `asked`.
fn ask_message(app: &mut Tern, id: u64, message: MessageBox, asked: Asked) {
	super::message_box_then(app, message, move |app, result| answer(app, id, asked, &result));
}

/// Remembers `path`'s folder for the next file dialog.
fn note_dir(app: &mut Tern, path: &std::path::Path) {
	super::note_dir(app, path);
}

/// A native dialog answered for block `id`.
fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	match asked {
		Asked::Table(a) => edit_table::answer(app, id, a, result),
		Asked::Record(a) => add_record::answer(app, id, a, result),
		Asked::Csv(a) => import_csv::answer(app, id, a, result),
		Asked::Sql(a) => import_sql::answer(app, id, a, result),
		Asked::Data(a) => export_data::answer(app, id, a, result),
		Asked::Dump(a) => export_sql::answer(app, id, a, result),
		Asked::Drop(files) => {
			let DialogResult::Message { button, .. } = result else {
				return;
			};
			match button {
				0 => import_csv::open_files(app, id, ImportFile::window(&files, [])),
				1 => {
					if let Some(path) = files.first() {
						super::open_path(app, path, false, crate::session::file::Where::Default);
					}
				},
				2 => {
					if let Some(path) = files.first() {
						super::tools::attach_path(app, id, path);
					}
				},
				_ => {},
			}
		},
		Asked::Saved => {
			if let DialogResult::Written(Err(why)) = result {
				tracing::warn!(block = id, %why, "an export download failed");
				stencil_kit::toast_level(
					&mut app.ui,
					stencil_kit::ToastLevel::Error,
					&tr!("sqlite.dialogs.couldn_t_save_the_export"),
					why,
				);
			}
		},
	}
}

// Entry points other areas call.

/// Create Table… (`None`) or Modify Table… on `table` in block `id`
/// (DB4S `EditTableDialog`).
pub fn edit_table(app: &mut Tern, id: u64, table: Option<ObjectId>) {
	edit_table::open(app, id, table);
}

/// Create Index… (`None`) or Edit Index… on `index` in block `id`
/// (DB4S `EditIndexDialog`).
pub fn edit_index(app: &mut Tern, id: u64, index: Option<ObjectId>) {
	edit_index::open(app, id, index, None);
}

/// Create Index… on `table` (its context menu).
pub fn create_index_on(app: &mut Tern, id: u64, table: ObjectId) {
	edit_index::open(app, id, None, Some(table));
}

/// Insert Values… into `table` in block `id` (DB4S `AddRecordDialog`).
pub fn add_record(app: &mut Tern, id: u64, table: &ObjectId) {
	add_record::open(app, id, table);
}

/// Import ▸ Table from CSV file…: asks for the files.
pub fn import_csv_files(app: &mut Tern, id: u64) {
	import_csv::ask_files(app, id);
}

/// Import ▸ Table from CSV data in Clipboard…: the clipboard's text, once
/// the host hands it over ([`paste`]).
pub fn import_csv_clipboard(app: &mut Tern, id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		view.dialogs.clipboard = true;
		app.input.paste = Some(crate::view::Paste::Pane);
	}
}

/// Import CSV with window files `files` (a drop on the grid).
pub fn import_csv_window(app: &mut Tern, id: u64, files: Vec<ImportFile>) {
	import_csv::open_files(app, id, files);
}

/// Import CSV with `paths` on the block's host (`tern db --import-csv`).
pub fn import_csv_host(app: &mut Tern, id: u64, paths: Vec<PathBuf>) {
	import_csv::open_files(app, id, paths.into_iter().map(ImportFile::Host).collect());
}

/// Import ▸ Database from SQL file…
pub fn import_sql(app: &mut Tern, id: u64) {
	import_sql::ask_file(app, id);
}

/// Export ▸ Table(s) as CSV file… / to JSON… with `tables` preselected.
pub fn export_data(app: &mut Tern, id: u64, kind: DataKind, tables: Vec<ObjectId>) {
	export_data::open(app, id, kind, export_data::Source::Tables(tables));
}

/// Export a query's result (Browse's filtered view, Execute's results) as
/// CSV or JSON: the options, then where to.
pub fn export_query(app: &mut Tern, id: u64, sql: String, suggested_name: String, kind: DataKind) {
	export_data::open(app, id, kind, export_data::Source::Query {
		sql,
		snapshot: None,
		name: suggested_name,
	});
}

/// Export a captured result without reexecuting its original SQL.
pub fn export_snapshot(
	app: &mut Tern,
	id: u64,
	sql: String,
	snapshot: u64,
	name: String,
	kind: DataKind,
) {
	export_data::open(app, id, kind, export_data::Source::Query {
		sql,
		snapshot: Some(snapshot),
		name,
	});
}

/// Export result rows already fetched (Execute's `RETURNING` results) as
/// CSV or JSON without running anything again: the options, then where
/// to. `name` is the suggested file name without extension.
pub fn export_rows(
	app: &mut Tern,
	id: u64,
	columns: Vec<String>,
	rows: Vec<Vec<stencil_db::sqlite::Value>>,
	name: String,
	kind: DataKind,
) {
	export_data::open(app, id, kind, export_data::Source::Rows { columns, rows, name });
}

/// Export ▸ Database to SQL file… with `tables` preselected (empty: all).
pub fn export_sql(app: &mut Tern, id: u64, tables: Vec<String>) {
	export_sql::open(app, id, tables);
}

/// Clipboard text for block `id`; whether Import CSV asked for it.
pub fn paste(app: &mut Tern, id: u64, text: &str) -> bool {
	let asked = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| std::mem::take(&mut v.dialogs.clipboard));
	if asked {
		import_csv::open_text(app, id, text.to_owned());
	}
	asked
}

/// The tables of block `id` as a submenu of `label` whose rows run `f`.
fn tables_menu(app: &Tern, id: u64, label: &str, f: fn(&mut Tern, u64, ObjectId)) -> MenuItem {
	let rows = table_rows(app, id, f);
	let empty = rows.is_empty();
	MenuItem::submenu(label, rows).disabled(empty)
}

/// Block `id`'s tables (not views or virtual tables) as menu rows that
/// run `f`.
fn table_rows(app: &Tern, id: u64, f: fn(&mut Tern, u64, ObjectId)) -> Vec<MenuItem> {
	let tables: Vec<ObjectId> = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map_or_default(|v| {
			v.schema
				.browsables()
				.into_iter()
				.filter(|o| v.schema.table(o).is_some_and(|t| !t.is_virtual()))
				.collect()
		});
	tables
		.into_iter()
		.map(|t| {
			MenuItem::new(t.to_string()).on_click(move |doc: &mut Document| {
				let t = t.clone();
				crate::view::defer(doc, move |app| f(app, id, t));
			})
		})
		.collect()
}

/// A chord's menu row: its label, keycaps and action.
fn chord_item(app: &Tern, id: u64, label: &str, chord: Chord) -> MenuItem {
	let caps = crate::view::keymap::shown_caps(&crate::view::keymap::Action::Sqlite(
		crate::view::keymap::SqliteChord::Dialogs(chord),
	));
	let enabled = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| ready(v, chord));
	let item = MenuItem::new(label)
		.disabled(!enabled)
		.on_click(move |doc: &mut Document| crate::view::defer(doc, move |app| run(app, id, chord)));
	if caps.is_empty() {
		item
	} else {
		item.sub(crate::view::menus::chord(&caps))
	}
}

/// The ⋯ Database menu's rows for block `id`: Create Table, Modify
/// Table ▸, Create Index; Attach, Detach ▸; Import ▸, Export ▸, Tools ▸,
/// Project ▸.
pub fn menu_items(app: &Tern, id: u64) -> Vec<MenuItem> {
	let writable = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(SqliteView::writable);
	let mut items = vec![
		chord_item(app, id, &tr!("sqlite.dialogs.create_table"), Chord::CreateTable).lead(Icon::Plus),
		tables_menu(app, id, &tr!("sqlite.dialogs.modify_table"), |app, id, t| {
			edit_table::open(app, id, Some(t));
		})
		.disabled(!writable),
		chord_item(app, id, &tr!("sqlite.dialogs.create_index"), Chord::CreateIndex),
		MenuItem::separator(),
		super::tools::attach_item(app, id),
	];
	items.extend(super::tools::detach_item(app, id));
	items.push(MenuItem::separator());
	items.extend([
		MenuItem::submenu(tr!("sqlite.dialogs.import"), vec![
			chord_item(app, id, &tr!("sqlite.dialogs.database_from_sql_file"), Chord::ImportSql),
			chord_item(app, id, &tr!("sqlite.dialogs.table_from_csv_file"), Chord::ImportCsv),
			chord_item(
				app,
				id,
				&tr!("sqlite.dialogs.table_from_csv_data_in_clipboard"),
				Chord::ImportCsvClipboard,
			),
		]),
		MenuItem::submenu(tr!("sqlite.dialogs.export"), vec![
			chord_item(app, id, &tr!("sqlite.dialogs.database_to_sql_file"), Chord::ExportSql),
			chord_item(app, id, &tr!("sqlite.dialogs.table_s_as_csv_file"), Chord::ExportCsv),
			chord_item(app, id, &tr!("sqlite.dialogs.table_s_to_json"), Chord::ExportJson),
		]),
	]);
	items.push(super::tools::tools_menu(app, id));
	items.push(super::project::project_menu(app, id));
	items
}

/// Whether `chord` can run in `view` now.
fn ready(view: &SqliteView, chord: Chord) -> bool {
	let open = view.dialogs.open.as_ref();
	match chord {
		Chord::CreateTable | Chord::ModifyTable | Chord::CreateIndex => {
			view.writable() && open.is_none()
		},
		Chord::ImportCsv | Chord::ImportCsvClipboard => view.can_import_csv() && open.is_none(),
		Chord::ImportSql => view.is_open() && open.is_none() && view.dialogs.job.is_none(),
		Chord::ExportCsv | Chord::ExportJson | Chord::ExportSql => view.is_open() && open.is_none(),
		Chord::SetNull => matches!(open, Some(Open::Record(_))),
	}
}

/// Whether `chord` can run.
pub fn applies(app: &Tern, view: &SqliteView, chord: Chord) -> bool {
	ready(view, chord) && (chord != Chord::SetNull || add_record::value_focused(app, view.id))
}

/// Runs `chord` in block `id`.
pub fn chord(app: &mut Tern, id: u64, chord: Chord) {
	run(app, id, chord);
}

/// Runs `chord` in block `id`.
fn run(app: &mut Tern, id: u64, chord: Chord) {
	match chord {
		Chord::CreateTable => edit_table::open(app, id, None),
		Chord::ModifyTable => {
			let rows = table_rows(app, id, |app, id, t| edit_table::open(app, id, Some(t)));
			pick_menu(app, id, rows);
		},
		Chord::CreateIndex => edit_index::open(app, id, None, None),
		Chord::ImportCsv => import_csv::ask_files(app, id),
		Chord::ImportCsvClipboard => import_csv_clipboard(app, id),
		Chord::ImportSql => import_sql::ask_file(app, id),
		Chord::ExportCsv => {
			export_data::open(app, id, DataKind::Csv, export_data::Source::Tables(Vec::new()));
		},
		Chord::ExportJson => {
			export_data::open(app, id, DataKind::Json, export_data::Source::Tables(Vec::new()));
		},
		Chord::ExportSql => export_sql::open(app, id, Vec::new()),
		Chord::SetNull => add_record::set_null_focused(app, id),
	}
}

/// Opens `rows` as a menu over block `id` (a chord that picks a table).
fn pick_menu(app: &mut Tern, id: u64, rows: Vec<MenuItem>) {
	let Some(root) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.root)
	else {
		return;
	};
	let r = app.ui.rect(root).raw();
	let z = crate::view::zoom::factor(app);
	menus::open_at(app, r.center().x - 120.0 * z, r.y + 48.0 * z, rows);
}

/// The open dialog's `state`.
pub fn state(view: &SqliteView) -> serde_json::Value {
	let job = view.dialogs.job.as_ref().map(|j| {
		serde_json::json!({
			"done": j.done,
			"total": j.total,
		})
	});
	let Some(open) = &view.dialogs.open else {
		return serde_json::json!({ "open": null, "job": job });
	};
	let detail = match open {
		Open::Table(d) => edit_table::state(d),
		Open::Index(d) => edit_index::state(d),
		Open::Record(d) => add_record::state(d),
		Open::Csv(d) => import_csv::state(d),
		Open::Data(d) => export_data::state(d),
		Open::Sql(d) => export_sql::state(d),
	};
	serde_json::json!({ "open": open.code(), "dialog": detail, "job": job, "popover": view.dialogs.popover.as_ref().map(select_items::Popover::state) })
}

// World commands.

/// A `sqlite dialogs …` world command.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Opens Edit Table on a new table.
	#[op("sqlite dialogs create-table")]
	CreateTable,
	/// Opens Edit Table on a table.
	#[op("sqlite dialogs edit-table {name}")]
	EditTable(String),
	/// Opens Edit Index on a new index, on a table when one is named.
	#[op("sqlite dialogs create-index [{table}]")]
	CreateIndex(Option<String>),
	/// Opens Edit Index on an index.
	#[op("sqlite dialogs edit-index {name}")]
	EditIndex(String),
	/// Opens Add Record on a table.
	#[op("sqlite dialogs add-record {table}")]
	AddRecord(String),
	/// Opens Import CSV on files.
	#[op("sqlite dialogs import-csv {path} {more...}")]
	ImportCsv {
		/// The first file.
		path: String,
		/// The other files.
		more: Words,
	},
	/// Opens Import CSV on text, as pasted from the clipboard.
	#[op("sqlite dialogs import-csv-text {text}")]
	ImportCsvText(String),
	/// Imports a SQL script into the open database, or into a new one.
	#[op("sqlite dialogs import-sql {path} [new {new}]")]
	ImportSql {
		/// The script.
		path: String,
		/// A new database file to import into.
		new:  Option<String>,
	},
	/// Opens Export data as CSV with tables checked (none: the browsed one).
	#[op("sqlite dialogs export-csv {tables...}")]
	ExportCsv(Words),
	/// Opens Export data as JSON with tables checked (none: the browsed one).
	#[op("sqlite dialogs export-json {tables...}")]
	ExportJson(Words),
	/// Opens Export data on a query's result.
	#[op("sqlite dialogs export-query {kind} {sql}")]
	ExportQuery(DataKind, String),
	/// Opens Export SQL with tables checked (none: every one).
	#[op("sqlite dialogs export-sql {tables...}")]
	ExportSql(Words),
	/// Takes the open dialog's primary action.
	///
	/// Exports write to the path, when one is given, instead of asking; a
	/// relative one is in the database's folder.
	#[op("sqlite dialogs accept [{path}]")]
	Accept(Option<String>),
	/// Closes the open dialog, as Esc does.
	#[op("sqlite dialogs cancel")]
	Cancel,
	/// Hands words to the open dialog (`field 2 name "x"`).
	///
	/// Each dialog reads its own words (its module docs list them).
	#[op("sqlite dialogs {words...}")]
	Do(Words),
}

/// Words as a line spells them (bare or quoted), none or more: dialogs'
/// words and lists of tables or files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words(Vec<String>);

impl Words {
	/// The words read as grammar `T`'s command (a dialog's own words).
	#[cfg(native)]
	fn read<T: FromStr<Err = String>>(&self) -> Result<T, String> {
		self.to_string().parse()
	}
}

impl FromStr for Words {
	type Err = String;

	fn from_str(line: &str) -> Result<Self, String> {
		Ok(Self(
			grammar::tokenize(line)?
				.into_iter()
				.map(|t| t.text)
				.collect(),
		))
	}
}

impl fmt::Display for Words {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for (i, w) in self.0.iter().enumerate() {
			if i > 0 {
				f.write_str(" ")?;
			}
			grammar::word(f, w)?;
		}
		Ok(())
	}
}

impl Arg for Words {}

impl Script {
	/// Runs it on block `id`.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern, id: u64) -> Result<Settle<Tern>, CommandError> {
		let failed = |e: String| CommandError::Failed(e);
		let object = |app: &Tern, name: &str| -> Result<ObjectId, CommandError> {
			let view = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.ok_or_else(|| failed(tr!("sqlite.dialogs.no_sqlite_block").into_owned()))?;
			view
				.schema
				.browsables()
				.into_iter()
				.find(|o| o.to_string() == name)
				.ok_or_else(|| {
					failed(tr!(
						"sqlite.dialogs.no_table_or_view_is_called_name",
						name = format!("{:?}", name)
					))
				})
		};
		match self {
			Self::CreateTable => edit_table::open(app, id, None),
			Self::EditTable(name) => {
				let t = object(app, name)?;
				edit_table::open(app, id, Some(t));
			},
			Self::CreateIndex(table) => {
				let t = table.as_deref().map(|n| object(app, n)).transpose()?;
				edit_index::open(app, id, None, t);
			},
			Self::EditIndex(name) => {
				let view = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.ok_or_else(|| failed(tr!("sqlite.dialogs.no_sqlite_block").into_owned()))?;
				let found = view
					.schema
					.schemata
					.iter()
					.find_map(|(s, o)| {
						o.indices
							.contains_key(name)
							.then(|| ObjectId::new(s.clone(), name.clone()))
					})
					.ok_or_else(|| {
						failed(tr!(
							"sqlite.dialogs.no_index_is_called_name",
							name = format!("{:?}", name)
						))
					})?;
				edit_index::open(app, id, Some(found), None);
			},
			Self::AddRecord(name) => {
				let t = object(app, name)?;
				add_record::open(app, id, &t);
			},
			Self::ImportCsv { path, more } => {
				let files = std::iter::once(path)
					.chain(&more.0)
					.map(|p| ImportFile::Window(PathBuf::from(p)))
					.collect();
				import_csv::open_files(app, id, files);
			},
			Self::ImportCsvText(text) => import_csv::open_text(app, id, text.clone()),
			Self::ImportSql { path, new } => {
				let script = ImportFile::Window(PathBuf::from(path));
				import_sql::start(app, id, script, new.as_ref().map(PathBuf::from));
			},
			Self::ExportCsv(tables) | Self::ExportJson(tables) => {
				let kind = match self {
					Self::ExportJson(_) => DataKind::Json,
					_ => DataKind::Csv,
				};
				let tables = tables
					.0
					.iter()
					.map(|t| object(app, t))
					.collect::<Result<Vec<_>, _>>()?;
				export_data::open(app, id, kind, export_data::Source::Tables(tables));
			},
			Self::ExportQuery(kind, sql) => {
				export_data::open(app, id, *kind, export_data::Source::Query {
					snapshot: None,
					sql:      sql.clone(),
					name:     String::from("query"),
				});
			},
			Self::ExportSql(tables) => export_sql::open(app, id, tables.0.clone()),
			Self::Accept(path) => {
				// Beside the database: a fixture's folder is the session's own.
				let folder = block(app, id)
					.and_then(|b| b.target.path())
					.and_then(std::path::Path::parent)
					.map_or_default(std::path::Path::to_path_buf);
				let path = path.as_ref().map(|p| folder.join(p));
				let open = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.dialogs.open.as_ref())
					.map(Open::code);
				match open {
					Some("edit-table") => edit_table::accept(app, id),
					Some("edit-index") => edit_index::accept(app, id),
					Some("add-record") => add_record::accept(app, id),
					Some("import-csv") => import_csv::accept(app, id),
					Some("export-data") => export_data::accept(app, id, path),
					Some("export-sql") => export_sql::accept(app, id, path),
					_ => return Err(failed(tr!("sqlite.dialogs.no_dialog_is_open").into_owned())),
				}
			},
			Self::Cancel => {
				let handle = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.dialogs.open.as_ref())
					.map(Open::handle);
				let handle = handle
					.ok_or_else(|| failed(tr!("sqlite.dialogs.no_dialog_is_open").into_owned()))?;
				handle.close(&mut app.ui);
				cancelled(app, id);
			},
			Self::Do(words) => {
				let open = app
					.stage
					.registered::<crate::view::sqlite::SqliteView>(id)
					.and_then(|v| v.dialogs.open.as_ref())
					.map(Open::code);
				match open {
					Some("edit-table") => edit_table::command(app, id, words),
					Some("edit-index") => edit_index::command(app, id, words),
					Some("add-record") => add_record::command(app, id, words),
					Some("import-csv") => import_csv::command(app, id, words),
					Some("export-data") => export_data::command(app, id, words),
					Some("export-sql") => export_sql::command(app, id, words),
					_ => Err(tr!("sqlite.dialogs.no_dialog_is_open").into_owned()),
				}
				.map_err(failed)?;
			},
		}
		app.render();
		Ok(Settle::Until { done: super::settled, then: super::world::SETTLE_MS })
	}
}

/// `n` (from 1) as an index into `rows` for world commands.
#[cfg(native)]
fn row(n: NonZero<usize>, rows: usize) -> Result<usize, String> {
	(n.get() <= rows).then(|| n.get() - 1).ok_or_else(|| {
		tr!(
			"sqlite.dialogs.row_n_isn_t_there_1_rows",
			n = stencil_i18n::Arg::display(&n),
			rows = stencil_i18n::Arg::display(&(rows))
		)
	})
}

/// The pane's block, for dialogs that read the block (its project).
fn block(app: &Tern, id: u64) -> Option<&SqliteBlock> {
	app.session.pane(id).and_then(Pane::sqlite)
}

#[cfg(test)]
mod tests {
	use super::{DataKind, Script};

	#[test]
	fn dialog_world_commands_print_back_as_they_parse() {
		for text in [
			"sqlite dialogs create-table",
			"sqlite dialogs edit-table albums",
			"sqlite dialogs create-index tracks",
			"sqlite dialogs edit-index tracks_album",
			"sqlite dialogs add-record \"my table\"",
			"sqlite dialogs import-csv /tmp/a.csv /tmp/b.csv",
			"sqlite dialogs import-csv-text \"a,b 1,2\"",
			"sqlite dialogs import-sql /tmp/x.sql new /tmp/y.db",
			"sqlite dialogs export-csv albums artists",
			"sqlite dialogs export-query json \"SELECT 1\"",
			"sqlite dialogs export-sql",
			"sqlite dialogs accept /tmp/out.csv",
			"sqlite dialogs accept",
			"sqlite dialogs cancel",
			"sqlite dialogs field 2 name \"new name\"",
			"sqlite dialogs separator other \"#\"",
		] {
			let script: Script = text.parse().expect(text);
			assert_eq!(script.to_string(), text);
			assert_eq!(script.to_string().parse(), Ok(script), "{text}");
		}
	}

	#[test]
	fn dialog_lines_read_as_their_commands() {
		let read = |line: &str| line.parse::<Script>().map(|s| s.to_string());
		assert_eq!(
			"sqlite dialogs export-query csv \"SELECT 1\"".parse::<Script>(),
			Ok(Script::ExportQuery(DataKind::Csv, String::from("SELECT 1")))
		);
		assert_eq!(
			"sqlite dialogs import-sql x.sql".parse::<Script>(),
			Ok(Script::ImportSql { path: String::from("x.sql"), new: None })
		);
		// A quoted word reads as the same text.
		assert_eq!(
			read("sqlite dialogs edit-table \"albums\""),
			Ok(String::from("sqlite dialogs edit-table albums"))
		);
		// Text with a line break reads back the same.
		let text: Script = "sqlite dialogs import-csv-text \"a,b\\n1,2\""
			.parse()
			.expect("text");
		assert_eq!(text, Script::ImportCsvText(String::from("a,b\n1,2")));
		assert_eq!(text.to_string().parse(), Ok(text));
		// Words no form takes go to the open dialog.
		assert!(matches!("sqlite dialogs select albums on".parse::<Script>(), Ok(Script::Do(_))));
	}
}
