//! SQLite on the phone, asking and reshaping (`styles/sqlite-phone-query.css`).
//!
//! The SQL page and its results sheet, the SQL log page, the plot page, the
//! schema pages, the pragmas page and the database sheet.
//!
//! Each is a full-width page over the database page ([`super::phone`]), the
//! desktop's area, sheet, drawer or dialog restyled and given its phone
//! parts by its own module:
//!
//! - **SQL** (the Execute area, [`super::execute`]): query tabs as chips, the
//!   editor, a results sheet resting at Medium or a peek bar, the SQL key row
//!   and completion chips over the keyboard while typing, Run SQL in the action
//!   pill. Its clock pushes the **SQL log** (the log drawer as a page).
//! - **Plot** (the Plot sheet, [`super::plot`]): axis and series chips, the
//!   chart type, a label X plotted sideways with a press-and-hold readout.
//! - **Modify table / Create table** (the Edit Table dialog,
//!   [`super::dialogs`]): Columns · Keys · Options, a column page, a foreign
//!   key page, Save previewing the rebuild.
//! - **Pragmas** (the Pragmas area, [`super::pragmas`]): a settings stack,
//!   pending changes in the change capsule.
//! - **The database sheet** ([`open_db_sheet`]): every database-wide action as
//!   a row; a `…` row swaps in its own sheet ([`dialog_sheet`]).
//!
//! The pages draw their own header ([`PageHead`]): the shell's top bar shows
//! Back named for the level above ([`crumbs`], [`pop`]). Each pushed page
//! slides in from the right on a smooth spring ([`push_in`]).

use stencil_db::sqlite::ident::ObjectId;
use stencil_i18n::tr;
use stencil_kit::DialogHandle;
use stencil_ui::{Document, EventKind, NodeId, Props, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use super::super::{
	Tern,
	phone_nav::Crumb,
	phone_sheet::{self, Detent, Dismiss, Row, Spec},
	touch::{self, Haptic},
};
use crate::session::{
	Pane,
	sqlite::{Area, MEMORY_TITLE, Sheet},
};

/// Whether the phone shell shows (`html.tn-phone`), for the syncs that get
/// the UI alone.
pub fn on(ui: &Document) -> bool {
	ui.has_class(ui.root(), "tn-phone")
}

/// What block `id`'s database is called in Back: its file's name.
pub fn db_label(app: &Tern, id: u64) -> String {
	app.session
		.pane(id)
		.and_then(Pane::sqlite)
		.and_then(|b| b.target.path())
		.and_then(|p| p.file_name())
		.map_or_else(|| String::from(MEMORY_TITLE), |n| n.to_string_lossy().into_owned())
}

/// A page title, its subtitle and optional trailing tools.
pub(super) struct PageHead;

#[derive(Props)]
pub(super) struct HeadProps<'a> {
	title: &'a str,
	sub:   &'a str,
	log:   bool,
	menu:  Option<&'a str>,
}

#[derive(Clone, Copy)]
pub(super) enum HeadAction {
	Log,
	Menu(NodeId),
}

impl RetainedComponent for PageHead {
	type Action = HeadAction;
	type Props<'a> = HeadProps<'a>;
	type State = ();

	fn mount(doc: &mut Document, parent: NodeId, props: HeadProps<'_>) -> (NodeId, ()) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		Self::patch(doc, root, &mut (), props);
		(root, ())
	}

	fn patch(doc: &mut Document, root: NodeId, _: &mut (), props: HeadProps<'_>) {
		ui!(patch doc, root =>
			<div class="sqq-head">
				<span class="sqq-hb-w lead"/>
				<div class="sqq-ht-w">
					<div class="sqq-ht" role="heading" aria-level="2">{props.title}</div>
					<div class="sqq-hs">{props.sub}</div>
				</div>
				<span class="sqq-hb-w">
					if props.log {
						<button class="sqq-hb tp-press tp-btn" type="button" aria-label={tr!("sqlite.phone_query.sql_log")}
							on:click={HeadAction::Log}><i:history aria-hidden="true"/></button>
					}
					if let Some(label) = props.menu {
						<button class="sqq-hb tp-press tp-btn" type="button" aria-label={label}
							on:click={move |doc, ev| doc.emit(root, HeadAction::Menu(ev.current))}>
							<i:more aria-hidden="true"/>
						</button>
					}
				</span>
			</div>
		);
	}
}

/// Lets `page` slide in when pushed ([`push_in`]): the class goes once the
/// slide ends.
pub fn pushable(ui: &mut Document, page: NodeId) {
	ui.on(page, EventKind::AnimationEnd, |doc, ev| {
		if ev.target == ev.current
			&& ev
				.animation
				.as_deref()
				.is_some_and(|a| a.starts_with("sqqPush"))
		{
			doc.remove_class(ev.current, "sqq-push");
		}
	});
}

/// `page` arrives as a pushed page: from the right on a smooth spring
/// (`.sqq-push`).
pub fn push_in(ui: &mut Document, page: NodeId) {
	ui.add_class(page, "sqq-push");
}

/// The levels above SQLite block `id` while it shows one of this module's
/// pages, root first; `None` on the other pages ([`super::phone`]).
pub fn crumbs(app: &Tern, id: u64) -> Option<Vec<Crumb>> {
	if !super::super::phone::on(app) {
		return None;
	}
	let block = app.session.pane(id).and_then(Pane::sqlite)?;
	let crumb = |label: String| Crumb { label };
	let db = db_label(app, id);
	if let Some(levels) = super::dialogs::phone_levels(app, id) {
		return Some(levels.into_iter().map(crumb).collect());
	}
	if block.log_open {
		let mut levels = vec![crumb(db)];
		if block.area == Area::Execute {
			levels.push(crumb(String::from("SQL")));
		}
		return Some(levels);
	}
	if block.sheet == Some(Sheet::Plot) {
		let over = match block.area {
			Area::Execute => String::from("SQL"),
			_ => super::plot::phone_source(app, id),
		};
		return Some(vec![crumb(db), crumb(over)]);
	}
	match block.area {
		Area::Execute => Some(vec![crumb(db)]),
		Area::Pragmas => {
			let mut levels = vec![crumb(db)];
			if super::pragmas::phone_picking(app, id) {
				levels.push(crumb(tr!("sqlite.phone_query.pragmas").into_owned()));
			}
			Some(levels)
		},
		Area::Structure | Area::Browse => None,
	}
}

/// Goes up `levels` from one of this module's pages; false when block `id`
/// shows none of them. Levels above them go to the database page's own
/// ([`super::phone::phone_pop`]).
pub fn pop(app: &mut Tern, id: u64, levels: usize) -> bool {
	if crumbs(app, id).is_none() {
		return false;
	}
	let mut left = levels;
	while left > 0 && crumbs(app, id).is_some() {
		if !pop_one(app, id) {
			break;
		}
		left -= 1;
	}
	if left > 0 && crumbs(app, id).is_none() {
		super::phone::phone_pop(app, id, left);
	}
	true
}

/// Goes up one level from this module's top page; whether it did.
fn pop_one(app: &mut Tern, id: u64) -> bool {
	if super::dialogs::phone_pop(app, id) {
		return true;
	}
	let Some(block) = app.session.pane(id).and_then(Pane::sqlite) else {
		return false;
	};
	let (area, sheet, log) = (block.area, block.sheet, block.log_open);
	if log {
		app.session.set_sqlite_log(id, false);
		app.render();
		return true;
	}
	if sheet == Some(Sheet::Plot) {
		super::set_sheet(app, id, None);
		return true;
	}
	match area {
		Area::Pragmas if super::pragmas::phone_pop(app, id) => true,
		Area::Execute | Area::Pragmas => {
			super::show_area(app, id, Area::Structure);
			true
		},
		Area::Structure | Area::Browse => false,
	}
}

/// Run SQL (the database page's primary pill): the SQL page.
pub fn open_sql(app: &mut Tern, id: u64) {
	app.session.set_sqlite_log(id, false);
	super::show_area(app, id, Area::Execute);
	if let Some(root) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.execute.root)
	{
		push_in(&mut app.ui, root);
	}
}

/// The SQL log page, over the SQL page when that shows.
pub fn open_log(app: &mut Tern, id: u64) {
	app.session.set_sqlite_log(id, true);
	app.render();
	if let Some(root) = app
		.stage
		.registered::<super::SqliteView>(id)
		.map(|v| v.pane(&app.ui).drawer)
	{
		push_in(&mut app.ui, root);
	}
}

/// Plot on the table page: the plot page of the browsed rows.
pub fn open_plot(app: &mut Tern, id: u64) {
	super::set_sheet(app, id, Some(Sheet::Plot));
	if let Some(root) = app
		.stage
		.registered::<super::SqliteView>(id)
		.map(|v| v.pane(&app.ui).sheet)
	{
		push_in(&mut app.ui, root);
	}
}

/// Modify table `table`, or Create table (`None`): the schema pages.
pub fn open_schema(app: &mut Tern, id: u64, table: Option<ObjectId>) {
	super::dialogs::edit_table(app, id, table);
}

/// Pragmas: the settings stack page.
pub fn open_pragmas(app: &mut Tern, id: u64) {
	app.session.set_sqlite_log(id, false);
	super::show_area(app, id, Area::Pragmas);
	if let Some(root) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.pragmas.root)
	{
		push_in(&mut app.ui, root);
	}
}

/// ⋯ on the database page: the database sheet. `›` rows push their page
/// (Pragmas, the SQL log); `…` rows swap in their own sheet (Import CSV,
/// Export data, Export SQL, Attach database, Compact).
pub fn open_db_sheet(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<crate::view::sqlite::SqliteView>(id) else {
		return;
	};
	let writable = view.writable();
	let open = view.is_open();
	let pending = view.status.dirty;
	let pragmas = super::pragmas::phone_pending(view);
	let logged = view.db.as_ref().map_or(0, |db| {
		db.log()
			.entries(stencil_db::sqlite::conn::Source::User)
			.len()
	});
	let sub = db_sub(app, id);
	let title = db_label(app, id);
	phone_sheet::open(
		app,
		Spec::new(title)
			.skins(super::PHONE_SKINS)
			.sub(sub)
			.at(Detent::Medium)
			.class("sqq-dbs"),
		move |app, parts| {
			let ui = &mut app.ui;
			let g = phone_sheet::group(ui, parts.page, &tr!("sqlite.phone_query.database"));
			let changed = match pragmas {
				0 => String::new(),
				n => tr!("sqlite.phone_query.n_changed", n = stencil_i18n::Arg::display(&n)),
			};
			Row::new(tr!("sqlite.phone_query.pragmas"))
				.icon(Icon::Sliders)
				.value(changed)
				.chevron()
				.key("pragmas")
				.disabled(!open)
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						open_pragmas(app, id);
					});
				})
				.mount(ui, g);
			Row::new(tr!("sqlite.phone_query.sql_log"))
				.icon(Icon::History)
				.value(if logged == 0 {
					String::new()
				} else {
					logged.to_string()
				})
				.chevron()
				.key("log")
				.disabled(!open)
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						open_log(app, id);
					});
				})
				.mount(ui, g);
			let g = phone_sheet::group(ui, parts.page, &tr!("sqlite.phone_query.import_and_export"));
			Row::new(tr!("sqlite.phone_query.import_csv"))
				.icon(Icon::Download)
				.key("import-csv")
				.disabled(!writable)
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| super::dialogs::phone_import_csv(app, id));
				})
				.mount(ui, g);
			Row::new(tr!("sqlite.phone_query.export_data"))
				.icon(Icon::Share)
				.key("export-data")
				.disabled(!open)
				.title(tr!("sqlite.phone_query.csv_or_json_tables_and_views"))
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| {
						super::dialogs::phone_export_data(app, id, super::dialogs::DataKind::Csv);
					});
				})
				.mount(ui, g);
			Row::new(tr!("sqlite.phone_query.export_sql"))
				.icon(Icon::Code)
				.key("export-sql")
				.disabled(!open)
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| super::dialogs::phone_export_sql(app, id));
				})
				.mount(ui, g);
			let g = phone_sheet::group(ui, parts.page, &tr!("sqlite.phone_query.file"));
			Row::new(tr!("sqlite.phone_query.attach_database"))
				.icon(Icon::Link)
				.key("attach")
				.disabled(!open)
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						super::tools::ask_attach(app, id);
					});
				})
				.mount(ui, g);
			Row::new(tr!("sqlite.phone_query.compact"))
				.icon(Icon::Database)
				.value(if pending {
					tr!("sqlite.phone_query.writes_changes")
				} else {
					std::borrow::Cow::Borrowed("")
				})
				.key("compact")
				.disabled(!writable)
				.title(tr!("sqlite.phone_query.vacuum_rebuilds_main_and_scratch"))
				.on_click(move |doc| crate::view::defer(doc, move |app| compact_sheet(app, id)))
				.mount(ui, g);
		},
	);
}

/// The database sheet's line: where the file is and what it holds.
fn db_sub(app: &Tern, id: u64) -> String {
	let Some(block) = app.session.pane(id).and_then(Pane::sqlite) else {
		return String::new();
	};
	let dir = block
		.target
		.path()
		.and_then(|p| p.parent())
		.and_then(|p| p.file_name())
		.map(|n| n.to_string_lossy().into_owned());
	let schemata = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map_or_default(|v| {
			let mut names: Vec<_> = v.schema.schemata.keys().map(String::as_str).collect();
			names.sort_by(|a, b| (*a != "main", a).cmp(&(*b != "main", b)));
			names.join(" · ")
		});
	match dir {
		Some(dir) => format!("{dir} · {schemata}"),
		None => schemata,
	}
}

/// Compact…: the schemas to `VACUUM` as switches, its real scope spelled
/// out (pending changes are written first), Cancel and Compact.
fn compact_sheet(app: &mut Tern, id: u64) {
	let Some(view) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	let mut names: Vec<String> = view
		.schema
		.schemata
		.keys()
		.filter(|n| n.as_str() != "temp")
		.cloned()
		.collect();
	names.sort_by(|a, b| (a != "main", a).cmp(&(b != "main", b)));
	let pending = view.status.dirty;
	phone_sheet::open(
		app,
		Spec::new(tr!("sqlite.phone_query.compact_database"))
			.skins(super::PHONE_SKINS)
			.sub(tr!("sqlite.phone_query.vacuum_rebuilds_each_file_reclaiming_free_space"))
			.dismiss(Dismiss::Cancel)
			.at(Detent::Medium)
			.class("sqq-compact"),
		move |app, parts| {
			let ui = &mut app.ui;
			phone_sheet::section(ui, parts.page, &tr!("sqlite.phone_query.databases_to_compact"));
			let g =
				phone_sheet::group(ui, parts.page, &tr!("sqlite.phone_query.databases_to_compact"));
			let page = parts.page;
			let say = move |ui: &mut Document, picks: &[String]| {
				let what = match picks {
					[] => tr!("sqlite.phone_query.choose_a_database_to_compact").into_owned(),
					[one] => {
						tr!("sqlite.phone_query.compact_one", one = stencil_i18n::Arg::display(&(one)))
					},
					many => tr!(
						"sqlite.phone_query.compact_value",
						value = stencil_i18n::Arg::display(&(many.join(" and ")))
					),
				};
				let text = if pending && !picks.is_empty() {
					tr!(
						"sqlite.phone_query.what_your_pending_changes_are_written_first",
						what = stencil_i18n::Arg::display(&(what))
					)
				} else {
					what
				};
				ui!(retain ui, page => <p class="sqq-note" role="status">{text}</p>);
			};
			struct Selected(Vec<String>);
			let picks = vec![String::from("main")];
			say(ui, &picks);
			ui.set_state(page, Selected(picks));
			for name in names {
				let on = name == "main";
				Row::new(name.clone())
					.switch(on, move |doc, on| {
						let Some(Selected(mut picks)) = doc.take_state::<Selected>(page) else {
							return;
						};
						picks.retain(|x| *x != name);
						if on {
							picks.push(name.clone());
						}
						say(doc, &picks);
						doc.set_state(page, Selected(picks));
					})
					.mount(ui, g);
			}
			phone_sheet::primary(ui, parts.foot, &tr!("sqlite.tools.compact"), move |doc| {
				let Some(Selected(picks)) = doc.state::<Selected>(page) else {
					return;
				};
				let schemas = picks.clone();
				crate::view::defer(doc, move |app| {
					if schemas.is_empty() {
						touch::haptic(app, Haptic::Warning);
						return;
					}
					phone_sheet::close(app);
					if let Some(view) = app
						.stage
						.registered_mut::<crate::view::sqlite::SqliteView>(id)
						.filter(|v| v.writable())
					{
						super::tools::run(
							view,
							tr!("sqlite.phone_query.compacted_the_database").into_owned(),
							tr!("sqlite.phone_query.couldn_t_compact_the_database").into_owned(),
							super::Reload::Schema,
							stencil_db::sqlite::ops::Op::Vacuum { schemas },
							super::tools::Then::Nothing,
						);
					}
					app.render();
				});
			});
		},
	);
}

/// A dialog shown as a phone sheet.
///
/// Kit dialog `handle`'s card moves into
/// the sheet (its header and buttons hide, its body and error banner stay),
/// the dim it left hides, the sheet's white pill saying `go` presses the
/// dialog's primary button and closing the sheet cancels it. The sheet goes
/// when the dialog closes ([`dialog_closed`]).
pub fn dialog_sheet(app: &mut Tern, handle: DialogHandle, title: &str, sub: &str, go: &str) {
	app.ui.add_class(handle.layer, "sqq-held");
	let go = go.to_owned();
	phone_sheet::open(
		app,
		Spec::new(title)
			.skins(super::PHONE_SKINS)
			.sub(sub)
			.dismiss(Dismiss::Cancel)
			.large_only()
			.class("sqq-dlg")
			.on_close(move |app| {
				// Closed from the sheet (Cancel, a swipe, the scrim): the dialog
				// cancels as its own Cancel would.
				handle.dismiss(&mut app.ui);
			}),
		move |app, parts| {
			let ui = &mut app.ui;
			ui.append(parts.page, handle.card);
			if let Some(primary) = handle.primary {
				let pill = phone_sheet::primary(ui, parts.foot, &go, move |doc| {
					doc.click(primary);
				});
				ui.set_attr(pill, "data-key", "go");
			}
		},
	);
}

/// A dialog closed by itself (it did its work): the phone sheet
/// showing it goes too.
pub fn dialog_closed(app: &mut Tern, handle: DialogHandle) {
	if phone_sheet::is_open(app) && app.ui.contains(handle.card) && !handle.is_open(&app.ui) {
		phone_sheet::close(app);
	}
}
