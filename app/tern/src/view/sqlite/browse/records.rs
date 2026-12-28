//! Records: New, Insert Values, Delete and Duplicate.
//!
//! New Record (defaults, falling back to Insert Values when the
//! table's constraints refuse a blank row), Insert Values, Delete
//! Record(s) and Duplicate Record(s) (DB4S `TableBrowser::addRecord`,
//! `deleteRecord`, `duplicateRecord`; `SqliteTableModel::insertRows`,
//! `removeRows`, `dittoRecord`).
//!
//! Deleting asks nothing: every record job sets an undo point first, so
//! ⌘Z brings the rows back.

use stencil_db::sqlite::{
	ObjectId, Value,
	ops::{Op, Reply, Ticket},
};
use stencil_i18n::tr;
use stencil_kit::{MenuItem, ToastLevel};
use stencil_ui::NodeId;
use tern_icons::Icon;

use super::{Chord, chord_item, tab, tab_mut};
use crate::view::{Tern, keymap, menus};

/// What happens once a record job lands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Then {
	/// Select the record it made (its rowid comes back).
	select:   bool,
	/// When SQLite refuses it, open Insert Values for this table instead
	/// of reporting the error (a blank row its constraints reject).
	fallback: Option<ObjectId>,
}

/// A record job in flight.
pub struct Job {
	/// The success toast.
	done:   String,
	/// What follows.
	then:   Then,
	/// Its op, answered with the rowid of the record it made (if any) or
	/// SQLite's message.
	ticket: Ticket,
}

/// Takes landed record jobs of block `id`; whether any landed.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let landed_edit = super::edit::poll(app, id);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return landed_edit;
	};
	let mut landed = Vec::new();
	let mut i = 0;
	while i < view.browse.jobs.len() {
		let result = match view.inbox.take_ticket(view.browse.jobs[i].ticket) {
			Some(Reply::Record(result)) => result,
			Some(other) => {
				tracing::warn!(id, ?other, "a record job got an unexpected reply");
				Err(tr!("sqlite.browse_records.the_engine_answered_something_else").into_owned())
			},
			None => {
				i += 1;
				continue;
			},
		};
		landed.push((view.browse.jobs.remove(i), result));
	}
	if landed.is_empty() {
		return landed_edit;
	}
	// Dirty, undo and the rows follow the change.
	view.submit("", true, Op::Refresh { schema: false });
	let phone = view.phone.on;
	for (job, result) in landed {
		match (result, job.then) {
			(Ok(rowid), then) => {
				// The phone names the change in its capsule instead.
				if phone {
					if let Some(view) = app
						.stage
						.registered_mut::<crate::view::sqlite::SqliteView>(id)
						&& let Some(table) = view.browse.tab().map(|t| t.table.clone())
					{
						super::super::phone::noted_change(view, &table, job.done.clone());
					}
				} else {
					stencil_kit::toast_level(
						&mut app.ui,
						ToastLevel::Success,
						&job.done,
						&tr!(
							"sqlite.browse_records.z_undoes_it",
							shortcut = keymap::action_label(
								&keymap::Action::Sqlite(keymap::SqliteChord::Undo),
								"cmd+z"
							)
						),
					);
				}
				if then.select
					&& let Some(mut tab) = app
						.stage
						.registered_mut::<crate::view::sqlite::SqliteView>(id)
						.and_then(tab_mut)
				{
					tab.focus = rowid;
				}
			},
			(Err(_), Then { fallback: Some(table), .. }) => {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Info,
					&tr!("sqlite.browse_records.the_table_needs_values_for_a_new"),
					&tr!("sqlite.browse_records.fill_them_in_then_save"),
				);
				super::dialogs::add_record(app, id, &table);
			},
			(Err(message), _) => {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!(
						"sqlite.browse_records.couldn_t_value",
						value = stencil_i18n::Arg::display(&(job.done.to_lowercase()))
					),
					&message,
				);
			},
		}
	}
	app.render();
	true
}

/// Sends record `op` (answered with [`Reply::Record`]) to block `id`'s
/// engine.
fn queue(app: &mut Tern, id: u64, done: String, then: Then, op: Op) {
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
	view.browse.jobs.push(Job { done, then, ticket });
	app.render();
}

/// New Record (defaults): a blank row with the columns' defaults (DB4S
/// `addRecord`); views with a pseudo key, and tables whose constraints
/// refuse it, open Insert Values instead.
pub fn new_record(app: &mut Tern, id: u64) {
	let Some((table, is_view)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.map(|tab| (tab.table.clone(), tab.meta.is_view))
	else {
		return;
	};
	if is_view {
		super::dialogs::add_record(app, id, &table);
		return;
	}
	let then = Then { select: true, fallback: Some(table.clone()) };
	queue(app, id, tr!("sqlite.browse_records.added_a_record").into_owned(), then, Op::AddRecord {
		table,
	});
}

/// Insert Values…: the Add Record dialog for the current table.
pub fn insert_values(app: &mut Tern, id: u64) {
	if let Some(table) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.map(|t| t.table.clone())
	{
		super::dialogs::add_record(app, id, &table);
	}
}

/// Tab past the last cell: a new record, like New Record (DB4S).
pub fn insert_after_last(app: &mut Tern, id: u64) {
	let can = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| {
			v.browse
				.tab()
				.is_some_and(|t| super::editable(v.writable(), &t))
		});
	if can {
		new_record(app, id);
	}
}

/// Delete Record(s): the records touched by the selection (DB4S deletes
/// the rows of the selected cells); undoable.
pub fn delete(app: &mut Tern, id: u64) {
	let (rows, rowids, table, pseudo, encoding, col) = {
		let Some(tab) = app
			.stage
			.registered::<crate::view::sqlite::SqliteView>(id)
			.and_then(tab)
		else {
			return;
		};
		let grid = tab.grid.get(&app.ui);
		let rows: Vec<usize> = grid
			.map(|g| g.selection().touched_rows().into_iter().flatten().collect())
			.unwrap_or_default();
		let col = grid
			.and_then(stencil_kit::Grid::current)
			.map_or(1, |p| p.col);
		let rowids: Vec<Value> = rows
			.iter()
			.filter_map(|&r| tab.model.lead(r, 0).cloned())
			.collect();
		(rows, rowids, tab.table.clone(), tab.meta.pseudo_pk.clone(), tab.query.encoding, col)
	};
	if rows.is_empty() {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.browse_records.select_a_record_first"),
			&tr!("sqlite.browse_records.click_a_row_number_to_select_records"),
		);
		return;
	}
	if rowids.len() < rows.len() {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("sqlite.browse_records.some_rows_are_still_loading"),
			&tr!("sqlite.browse_records.try_again_once_they_show"),
		);
		return;
	}
	let n = rowids.len();
	let done =
		tr!("sqlite.browse_records.deleted_value_records", count = n, shown = super::thousands(n));
	let erased = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab_mut)
		.map(|mut tab| {
			for &row in rows.iter().rev() {
				tab.model.erase_row(row);
			}
			let mut sel = stencil_kit::grid::GridSelection::new();
			if let Some(&first) = rows.first() {
				sel.select(stencil_kit::grid::Pos::new(
					first.min(tab.model.rows().saturating_sub(1)),
					col,
				));
			}
			(tab.grid, sel)
		});
	if let Some((grid, sel)) = erased {
		grid.with(&mut app.ui, |grid, ui, _| grid.set_selection(ui, sel));
	}
	queue(app, id, done, Then::default(), Op::DeleteRecords {
		table,
		rowids,
		pseudo,
		encoding: encoding.map(|e| e.name().to_owned()),
	});
}

/// Duplicate Record(s) (⇧⌘"): each selected record copied into a new one
/// (its key columns new); the last copy is selected.
pub fn duplicate(app: &mut Tern, id: u64) {
	let Some((rowids, table, pseudo, encoding)) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(tab)
		.and_then(|tab| {
			let rowids: Vec<Value> = tab
				.grid
				.get(&app.ui)?
				.selection()
				.touched_rows()
				.into_iter()
				.flatten()
				.filter_map(|r| tab.model.lead(r, 0).cloned())
				.collect();
			Some((rowids, tab.table.clone(), tab.meta.pseudo_pk.clone(), tab.query.encoding))
		})
	else {
		return;
	};
	if rowids.is_empty() {
		return;
	}
	let n = rowids.len();
	let done = if n == 1 {
		tr!("sqlite.browse_records.duplicated_a_record").into_owned()
	} else {
		tr!("sqlite.browse_records.duplicated_n_records", n = stencil_i18n::Arg::display(&n))
	};
	// A view (through its INSTEAD OF trigger) can't name the new record:
	// nothing is selected then.
	queue(app, id, done, Then { select: true, fallback: None }, Op::DuplicateRecords {
		table,
		rowids,
		pseudo,
		encoding: encoding.map(|e| e.name().to_owned()),
	});
}

/// The New Record button's ▾ menu under `anchor`: New Record, Insert
/// Values….
pub fn new_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	let can = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.is_some_and(|v| {
			v.browse
				.tab()
				.is_some_and(|t| super::editable(v.writable(), &t))
		});
	let items: Vec<MenuItem> = vec![
		chord_item(id, Chord::NewRecord, Some(Icon::FilePlus), !can),
		chord_item(id, Chord::InsertValues, Some(Icon::List), !can),
	];
	menus::toggle_below(app, anchor, items);
}
