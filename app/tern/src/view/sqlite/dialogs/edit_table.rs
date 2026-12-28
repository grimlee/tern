//! Edit Table / Create Table (DB4S `EditTableDialog`, with its foreign key
//! editor and column picker in [`super::select_items`]).
//!
//! The dialog edits a copy of the table's definition ([`Model`]): name,
//! schema, WITHOUT ROWID, STRICT, the primary key's ON CONFLICT, the
//! fields (name, type, NOT NULL, PRIMARY KEY, AUTOINCREMENT, UNIQUE,
//! default, check, collation, foreign key) and the table constraints
//! (primary key / unique keys, foreign keys, checks), with DB4S's rules
//! for each change and a live `CREATE TABLE` preview. Accept creates the
//! table, or rebuilds it with `stencil_db::sqlite::alter::alter_table` and the
//! column tracking the edits built (renamed columns keep their data).
//!
//! As in DB4S, a savepoint is set when the dialog opens and Cancel reverts
//! to it; with foreign keys on, Modify first writes pending changes (after
//! asking), turns them off for the rebuild, checks them afterwards
//! (reverting on violations) and turns them back on.
//!
//! World words (`sqlite dialogs …` while it is open) are `Verb`'s.

mod phone;

#[cfg(native)]
use std::{convert::Infallible, fmt, num::NonZero, str::FromStr};

use stencil_db::sqlite::{
	alter::{Altered, Track},
	conn::generate_savepoint_name,
	ident::{self, ObjectId},
	ops::{DataFlag, Op, Reply, TableCommit, TableReply},
	schema::{
		Check, Collate, Conflict, Constraint, Create, DATATYPES, DATATYPES_STRICT, DefaultValue,
		Field, ForeignKey, IndexedColumn, NotNull, PrimaryKey, Schema, Table, Unique, UniqueKey,
	},
};
use stencil_i18n::tr;
use stencil_kit::{
	CheckAction, Checkbox, Combo, ComboAction, Dialog, DialogHandle, DialogSize, Empty, EmptySize,
	EmptySkin, FieldAction, Select, SelectAction, SelectOption, TextField, ToastLevel, Toolbar,
};
use stencil_ui::{Document, EventKind, Key, NodeId, RetainedComponent, Tag, ui};
#[cfg(native)]
use stencil_window::grammar::{Arg, OnOff};
use stencil_window::{
	grammar::Grammar,
	system::{DialogResult, MessageBox, MessageKind},
};
use tern_icons::Icon;

#[cfg(native)]
use super::Words;
use super::select_items;
use crate::view::Tern;

// The model: DB4S's rules, without UI.

/// How a field moves (DB4S's Move Up/Down/Top/Bottom), as world words name
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Move {
	/// One up.
	#[op("up")]
	Up,
	/// One down.
	#[op("down")]
	Down,
	/// First.
	#[op("top")]
	Top,
	/// Last.
	#[op("bottom")]
	Bottom,
}

/// A field's checkbox column, as world words name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Flag {
	/// NOT NULL.
	#[op("nn")]
	NotNull,
	/// PRIMARY KEY.
	#[op("pk")]
	PrimaryKey,
	/// AUTOINCREMENT.
	#[op("ai")]
	AutoIncrement,
	/// UNIQUE.
	#[op("unique")]
	Unique,
}

/// A field's text column, as world words name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub(super) enum Text {
	/// Its name.
	#[op("name")]
	Name,
	/// Its type.
	#[op("type")]
	Type,
	/// Its default (as typed: `'x'`, `5`, `=(expr)`, plain text gets quoted).
	#[op("default")]
	Default,
	/// Its CHECK expression.
	#[op("check")]
	Check,
	/// Its collation.
	#[op("collation")]
	Collation,
}

/// Edit Table's working copy of a table and what it knows around it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Model {
	/// The table as edited.
	pub table:      Table,
	/// The schema it goes into.
	pub schema:     String,
	/// Whether it is a new table (Create Table).
	pub new:        bool,
	/// Old column → new column, for the rebuild (existing tables).
	pub track:      Vec<Track>,
	/// Other tables of its schema whose foreign keys reference it: their
	/// names and those keys' columns (DB4S's rename check).
	pub referenced: Vec<(String, Vec<String>)>,
}

/// DB4S's message when a field name is taken.
const NAME_TAKEN: &str = "There already is a field with that name. Please rename it first or \
                          choose a different name for this field.";
/// DB4S's message when a second primary key is asked for.
const ONE_PK: &str = "There can only be one primary key for each table. Please modify the \
                      existing primary key instead.";
/// DB4S's message for WITHOUT ROWID without a fitting key.
const NEEDS_PK_NO_AI: &str = "Please add a field which meets the following criteria before \
                              setting the without rowid flag:\n - Primary key flag set\n - Auto \
                              increment disabled";
/// DB4S's message for ON CONFLICT without a primary key.
const NEEDS_PK: &str = "Please add a field which meets the following criteria before setting the \
                        on conflict action:\n - Primary key flag set";

/// The default as DB4S's Default column shows `stored`: an expression in
/// parentheses gets a leading `=`.
pub(super) fn default_shown(stored: &str) -> String {
	if stored.len() >= 2 && stored.starts_with('(') && stored.ends_with(')') {
		format!("={stored}")
	} else {
		stored.to_owned()
	}
}

/// What DB4S stores for a default typed as `typed` (`fieldItemChanged`,
/// `kDefault`): SQL keywords (`NULL`, `CURRENT_TIME`, `CURRENT_DATE`,
/// `CURRENT_TIMESTAMP`), numbers and quoted text as typed; `=(expr)` →
/// `(expr)`; `(expr)` as is; anything else quoted as a string. Empty:
/// no default.
pub(super) fn default_stored(typed: &str) -> String {
	const KEYWORDS: [&str; 4] = ["null", "current_time", "current_date", "current_timestamp"];
	if typed.is_empty() || KEYWORDS.iter().any(|k| typed.eq_ignore_ascii_case(k)) {
		return typed.to_owned();
	}
	let trimmed = typed.trim();
	let Some(first) = trimmed.chars().next() else {
		return ident::string(typed);
	};
	if (first == '\'' || first == '"') && trimmed.len() >= 2 && trimmed.ends_with(first) {
		return typed.to_owned();
	}
	if trimmed.parse::<f64>().is_ok() {
		return typed.to_owned();
	}
	if trimmed.starts_with("=(") && trimmed.ends_with(')') {
		return trimmed[1..].to_owned();
	}
	if typed.starts_with('(') && typed.ends_with(')') {
		return typed.to_owned();
	}
	ident::string(typed)
}

/// The type a field keeps when STRICT turns on (DB4S `setStrict`): its own
/// when STRICT allows it (case-insensitively), else `ANY`.
pub(super) fn strict_type(ty: &str) -> String {
	DATATYPES_STRICT
		.iter()
		.find(|t| t.eq_ignore_ascii_case(ty))
		.map_or_else(|| String::from("ANY"), |t| (*t).to_owned())
}

/// The type a field keeps when STRICT turns off: the plain list's spelling
/// when it has it, else as it was.
fn plain_type(ty: &str) -> String {
	DATATYPES
		.iter()
		.find(|t| t.eq_ignore_ascii_case(ty))
		.map_or_else(|| ty.to_owned(), |t| (*t).to_owned())
}

impl Model {
	/// A model of existing `table` (in `schema`) or, with `new`, of a new
	/// one; `schema_of` gives the other tables' foreign keys.
	pub fn new(table: Table, schema: &str, new: bool, schema_of: Option<&Schema>) -> Self {
		let track = if new {
			Vec::new()
		} else {
			table
				.fields
				.iter()
				.map(|f| Track::rename(f.name.clone(), f.name.clone()))
				.collect()
		};
		let referenced = schema_of
			.and_then(|s| s.objects(schema))
			.map_or_default(|o| {
				o.tables
					.values()
					.flat_map(|t| {
						t.foreign_keys()
							.filter(|fk| fk.table == table.name)
							.map(|fk| (t.name.clone(), fk.columns.clone()))
							.collect::<Vec<_>>()
					})
					.collect()
			});
		Self { table, schema: schema.to_owned(), new, track, referenced }
	}

	/// The `CREATE TABLE` statement the preview shows and Create runs.
	pub fn sql(&self) -> String {
		self.table.sql(&self.schema, Create::Plain)
	}

	/// Whether Accept may run (a name and at least one field).
	pub fn valid(&self) -> bool {
		!self.table.name.trim().is_empty() && !self.table.fields.is_empty()
	}

	/// The tracking list for the rebuild (dropped additions left out).
	pub fn tracking(&self) -> Vec<Track> {
		self
			.track
			.iter()
			.filter(|t| t.old.is_some() || t.new.is_some())
			.cloned()
			.collect()
	}

	/// Renames the table; its foreign keys on itself follow (DB4S
	/// `checkInput`).
	pub fn set_name(&mut self, name: &str) {
		let old = std::mem::replace(&mut self.table.name, name.to_owned());
		for c in &mut self.table.constraints {
			if let Constraint::ForeignKey(fk) = c
				&& fk.table == old
			{
				name.clone_into(&mut fk.table);
			}
		}
	}

	/// Renames field `i` to `name` (DB4S's rules: no duplicate, no rename of
	/// a column another table's foreign key or this table's primary key
	/// pins while others reference it); constraints and tracking follow.
	pub fn rename_field(&mut self, i: usize, name: &str) -> Result<(), String> {
		let Some(old) = self.table.fields.get(i).map(|f| f.name.clone()) else {
			return Err(tr!("sqlite.dialogs_edit_table.that_field_isn_t_there").into_owned());
		};
		if name == old {
			return Ok(());
		}
		if name.trim().is_empty() {
			return Err(String::from("A field needs a name."));
		}
		if self.table.field_index(name).is_some_and(|at| at != i) {
			return Err(String::from(NAME_TAKEN));
		}
		if !self.new {
			let in_pk = self.table.is_pk(&old);
			if let Some((table, _)) = self
				.referenced
				.iter()
				.find(|(_, columns)| columns.contains(&old) || in_pk)
			{
				return Err(format!(
					"This column is referenced in a foreign key in table {table} and thus its name \
					 cannot be changed."
				));
			}
		}
		name.clone_into(&mut self.table.fields[i].name);
		self.table.rename_column_in_constraints(&old, name);
		for t in &mut self.track {
			if t.new.as_deref() == Some(old.as_str()) {
				t.new = Some(name.to_owned());
			}
		}
		Ok(())
	}

	/// Sets text column `what` of field `i` to `value`; returns what the
	/// field shows afterwards (a default may get quotes or a `=`).
	pub fn set_text(&mut self, i: usize, what: Text, value: &str) -> Result<String, String> {
		if what == Text::Name {
			self.rename_field(i, value)?;
			return Ok(value.to_owned());
		}
		let strict = self.table.strict;
		let Some(f) = self.table.fields.get_mut(i) else {
			return Err(tr!("sqlite.dialogs_edit_table.that_field_isn_t_there").into_owned());
		};
		Ok(match what {
			Text::Name => unreachable_name(),
			Text::Type => {
				f.ty = if strict {
					strict_type(value)
				} else {
					value.trim().to_owned()
				};
				f.ty.clone()
			},
			Text::Default => {
				let stored = default_stored(value);
				let name = f.default.take().map_or_default(|d| d.name);
				f.default = (!stored.is_empty()).then(|| DefaultValue { name, value: stored.clone() });
				default_shown(&stored)
			},
			Text::Check => {
				let name = f.check.take().map_or_default(|c| c.name);
				f.check = (!value.is_empty()).then(|| Check { name, expr: value.to_owned() });
				value.to_owned()
			},
			Text::Collation => {
				let name = f.collate.take().map_or_default(|c| c.name);
				f.collate = (!value.is_empty()).then(|| Collate { name, collation: value.to_owned() });
				value.to_owned()
			},
		})
	}

	/// Sets checkbox `flag` of field `i` (data checks already done by the
	/// caller for existing tables): PRIMARY KEY joins or leaves the one key
	/// and clears AUTOINCREMENT; AUTOINCREMENT makes the field INTEGER and
	/// the only key column.
	pub fn set_flag(&mut self, i: usize, flag: Flag, on: bool) {
		let Some(name) = self.table.fields.get(i).map(|f| f.name.clone()) else {
			return;
		};
		match flag {
			Flag::NotNull => {
				let f = &mut self.table.fields[i];
				f.not_null = on.then(|| {
					f.not_null
						.take()
						.unwrap_or(NotNull { name: String::new(), conflict: None })
				});
			},
			Flag::Unique => {
				let f = &mut self.table.fields[i];
				f.unique = on.then(|| {
					f.unique
						.take()
						.unwrap_or(Unique { name: String::new(), conflict: None })
				});
			},
			Flag::PrimaryKey => {
				if on {
					self.table.add_to_primary_key(&name);
				} else {
					self.table.remove_from_primary_key(&name);
				}
				if let Some(pk) = self.table.primary_key_mut() {
					pk.autoincrement = false;
				}
			},
			Flag::AutoIncrement => {
				if on {
					let ty = if self.table.strict {
						"INTEGER"
					} else {
						DATATYPES[0]
					};
					ty.clone_into(&mut self.table.fields[i].ty);
					self.table.add_to_primary_key(&name);
					if let Some(pk) = self.table.primary_key_mut() {
						pk.columns.retain(|c| c.is_column(&name));
					}
				}
				if let Some(pk) = self.table.primary_key_mut() {
					pk.autoincrement = on;
				}
			},
		}
	}

	/// Whether checkbox `flag` of field `i` is on.
	pub fn flag(&self, i: usize, flag: Flag) -> bool {
		let Some(f) = self.table.fields.get(i) else {
			return false;
		};
		match flag {
			Flag::NotNull => f.is_not_null(),
			Flag::Unique => f.is_unique(),
			Flag::PrimaryKey => self.table.is_pk(&f.name),
			Flag::AutoIncrement => self.table.is_autoincrement(&f.name),
		}
	}

	/// Adds a field `Field<N>` (the first free number from the field count
	/// with it, as DB4S counts) of type `ty`; returns its row.
	pub fn add_field(&mut self, ty: &str) -> usize {
		let mut n = self.table.fields.len() + 1;
		let name = loop {
			let name = format!("Field{n}");
			if self.table.find_field(&name).is_none() {
				break name;
			}
			n += 1;
		};
		let ty = if self.table.strict {
			strict_type(ty)
		} else {
			ty.to_owned()
		};
		self.table.fields.push(Field::new(name.clone(), ty));
		if !self.new {
			self.track.push(Track::added(name));
		}
		self.table.fields.len() - 1
	}

	/// Removes field `i` and its column from every constraint; its data
	/// goes with the rebuild.
	pub fn remove_field(&mut self, i: usize) {
		if i >= self.table.fields.len() {
			return;
		}
		let field = self.table.fields.remove(i);
		self.table.remove_column_from_constraints(&field.name);
		for t in &mut self.track {
			if t.new.as_deref() == Some(field.name.as_str()) {
				t.new = None;
			}
		}
		self.track.retain(|t| t.old.is_some() || t.new.is_some());
	}

	/// Moves field `i`; returns its new row.
	pub fn move_field(&mut self, i: usize, to: Move) -> usize {
		let n = self.table.fields.len();
		if i >= n {
			return i;
		}
		let at = match to {
			Move::Up => i.saturating_sub(1),
			Move::Down => (i + 1).min(n - 1),
			Move::Top => 0,
			Move::Bottom => n - 1,
		};
		let field = self.table.fields.remove(i);
		self.table.fields.insert(at, field);
		at
	}

	/// WITHOUT ROWID on or off (DB4S: needs a primary key without
	/// AUTOINCREMENT).
	pub fn set_without_rowid(&mut self, on: bool) -> Result<(), String> {
		if on && self.table.primary_key().is_none_or(|pk| pk.autoincrement) {
			return Err(String::from(NEEDS_PK_NO_AI));
		}
		self.table.without_rowid = on;
		Ok(())
	}

	/// STRICT on or off: the types switch lists (DB4S `setStrict`).
	pub fn set_strict(&mut self, on: bool) {
		self.table.strict = on;
		for f in &mut self.table.fields {
			f.ty = if on {
				strict_type(&f.ty)
			} else {
				plain_type(&f.ty)
			};
		}
	}

	/// The primary key's ON CONFLICT (DB4S: needs a primary key).
	pub fn set_conflict(&mut self, conflict: Option<Conflict>) -> Result<(), String> {
		match self.table.primary_key_mut() {
			Some(pk) => {
				pk.conflict = conflict;
				Ok(())
			},
			None if conflict.is_none() => Ok(()),
			None => Err(String::from(NEEDS_PK)),
		}
	}

	/// The constraints' indices of `kind` (0 keys, 1 foreign keys, 2
	/// checks), in order.
	pub fn of_kind(&self, kind: usize) -> Vec<usize> {
		self
			.table
			.constraints
			.iter()
			.enumerate()
			.filter(|(_, c)| {
				matches!(
					(kind, c),
					(0, Constraint::PrimaryKey(_) | Constraint::Unique(_))
						| (1, Constraint::ForeignKey(_))
						| (2, Constraint::Check(_))
				)
			})
			.map(|(i, _)| i)
			.collect()
	}

	/// Adds a primary key (`pk`) or unique key without columns.
	pub fn add_key(&mut self, pk: bool) -> Result<usize, String> {
		if pk && self.table.primary_key().is_some() {
			return Err(String::from(ONE_PK));
		}
		self.table.constraints.push(if pk {
			Constraint::PrimaryKey(PrimaryKey::default())
		} else {
			Constraint::Unique(UniqueKey::default())
		});
		Ok(self.table.constraints.len() - 1)
	}

	/// Turns key `ci` into a primary key (`pk`) or a unique key, keeping its
	/// name and columns.
	pub fn set_key_kind(&mut self, ci: usize, pk: bool) -> Result<(), String> {
		let Some(c) = self.table.constraints.get(ci) else {
			return Err(tr!("sqlite.dialogs_edit_table.that_key_isn_t_there").into_owned());
		};
		let (name, columns, is_pk) = match c {
			Constraint::PrimaryKey(k) => (k.name.clone(), k.columns.clone(), true),
			Constraint::Unique(k) => (k.name.clone(), k.columns.clone(), false),
			_ => return Err(tr!("sqlite.dialogs_edit_table.that_isn_t_a_key").into_owned()),
		};
		if is_pk == pk {
			return Ok(());
		}
		if pk && self.table.primary_key().is_some() {
			return Err(String::from(ONE_PK));
		}
		self.table.constraints[ci] = if pk {
			Constraint::PrimaryKey(PrimaryKey { name, columns, ..PrimaryKey::default() })
		} else {
			Constraint::Unique(UniqueKey { name, columns, conflict: None })
		};
		Ok(())
	}

	/// Sets the columns of key or foreign key `ci` (a key keeps the order
	/// and collation of columns it had).
	pub fn set_columns(&mut self, ci: usize, columns: &[String]) {
		let keep = |old: &[IndexedColumn]| -> Vec<IndexedColumn> {
			columns
				.iter()
				.map(|c| {
					old.iter()
						.find(|o| o.is_column(c))
						.cloned()
						.unwrap_or_else(|| IndexedColumn::column(c.clone()))
				})
				.collect()
		};
		match self.table.constraints.get_mut(ci) {
			Some(Constraint::PrimaryKey(k)) => k.columns = keep(&k.columns),
			Some(Constraint::Unique(k)) => k.columns = keep(&k.columns),
			Some(Constraint::ForeignKey(fk)) => fk.columns = columns.to_vec(),
			_ => {},
		}
	}

	/// Names constraint `ci`.
	pub fn set_constraint_name(&mut self, ci: usize, name: &str) {
		let slot = match self.table.constraints.get_mut(ci) {
			Some(Constraint::PrimaryKey(k)) => &mut k.name,
			Some(Constraint::Unique(k)) => &mut k.name,
			Some(Constraint::ForeignKey(k)) => &mut k.name,
			Some(Constraint::Check(k)) => &mut k.name,
			None => return,
		};
		name.clone_into(slot);
	}

	/// Removes constraint `ci`.
	pub fn remove_constraint(&mut self, ci: usize) {
		if ci < self.table.constraints.len() {
			self.table.constraints.remove(ci);
		}
	}

	/// Adds a foreign key without columns.
	pub fn add_fk(&mut self) -> usize {
		self
			.table
			.constraints
			.push(Constraint::ForeignKey(ForeignKey::default()));
		self.table.constraints.len() - 1
	}

	/// Points foreign key `ci` at `table` (`column` empty: its primary key)
	/// with `clauses`; `None` removes it (DB4S: an empty table removes the
	/// key).
	pub fn set_fk_target(&mut self, ci: usize, target: Option<(String, String, String)>) {
		match target {
			None => self.remove_constraint(ci),
			Some((table, column, clauses)) => {
				if let Some(Constraint::ForeignKey(fk)) = self.table.constraints.get_mut(ci) {
					fk.table = table;
					fk.target_columns = if column.is_empty() {
						Vec::new()
					} else {
						vec![column]
					};
					fk.clauses = clauses;
				}
			},
		}
	}

	/// Field `i`'s foreign key (the one on exactly that column) set to
	/// `target`, or removed with `None`.
	pub fn set_field_fk(&mut self, i: usize, target: Option<(String, String, String)>) {
		let Some(name) = self.table.fields.get(i).map(|f| f.name.clone()) else {
			return;
		};
		let at = self.table.constraints.iter().position(
			|c| matches!(c, Constraint::ForeignKey(fk) if fk.columns.len() == 1 && fk.columns[0].eq_ignore_ascii_case(&name)),
		);
		match (at, target) {
			(Some(ci), target) => self.set_fk_target(ci, target),
			(None, Some((table, column, clauses))) => {
				self
					.table
					.constraints
					.push(Constraint::ForeignKey(ForeignKey {
						columns: vec![name],
						table,
						target_columns: if column.is_empty() {
							Vec::new()
						} else {
							vec![column]
						},
						clauses,
						..ForeignKey::default()
					}));
			},
			(None, None) => {},
		}
	}

	/// Adds a check `Check<N>` (DB4S's numbering: the first free number
	/// from the count of checks plus one).
	pub fn add_check(&mut self) -> usize {
		let names: Vec<String> = self.table.checks().map(|c| c.name.clone()).collect();
		let mut n = names.len() + 1;
		let name = loop {
			let name = format!("Check{n}");
			if !names.contains(&name) {
				break name;
			}
			n += 1;
		};
		self
			.table
			.constraints
			.push(Constraint::Check(Check { name, expr: String::new() }));
		self.table.constraints.len() - 1
	}

	/// Sets check `ci`'s expression.
	pub fn set_check_expr(&mut self, ci: usize, expr: &str) {
		if let Some(Constraint::Check(c)) = self.table.constraints.get_mut(ci) {
			expr.clone_into(&mut c.expr);
		}
	}
}

/// Text columns other than the name never reach the name arm.
const fn unreachable_name() -> String {
	String::new()
}

// The dialog.

/// What Edit Table asks natively.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
	/// Foreign keys are on and changes wait: write them first?
	SaveFirst(ObjectId),
	/// Remove field `.0` (named `.1`, its data goes)?
	RemoveField(usize, String),
	/// A notice to read (no answer needed).
	Notice,
}

/// Which tab shows, as world words name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
enum Tab {
	/// The fields.
	#[op("fields")]
	Fields,
	/// Keys, foreign keys and checks.
	#[op("constraints")]
	Constraints,
}

/// What a popover's result is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
	/// Field `.0`'s foreign key.
	FieldFk(usize),
	/// Constraint `.0`'s columns.
	Columns(usize),
	/// Foreign key constraint `.0`'s reference.
	FkRef(usize),
}

/// A popover's result.
pub(super) enum Picked {
	/// Chosen columns.
	Columns(Vec<String>),
	/// A foreign key's table, column and clauses, or none.
	Fk(Option<(String, String, String)>),
}

/// An open Edit Table dialog.
pub(super) struct EditTable {
	/// The kit dialog.
	pub(super) handle: DialogHandle,
	/// The block.
	pub(super) id:     u64,
	/// The edited definition.
	model:             Model,
	/// The table edited (`None`: Create Table).
	original:          Option<ObjectId>,
	/// The savepoint Cancel reverts to.
	savepoint:         String,
	/// Foreign keys were on and turned off for the dialog.
	fk_restore:        bool,
	/// Schemata to choose from.
	schemata:          Vec<String>,
	/// Collations (`PRAGMA collation_list`, with none).
	collations:        Vec<String>,
	/// Other tables of the schema and their columns (foreign key editor).
	tables:            Vec<(String, Vec<String>)>,
	/// The new field type (settings).
	default_type:      String,
	/// The selected field.
	selected:          Option<usize>,
	/// The selected constraint row of each list.
	chosen:            [Option<usize>; 3],
	/// The shown tab.
	tab:               Tab,
	/// Monotonic sequence forcing cell inputs to re-sync on revert/canonicalize.
	sync_seq:          u64,
	/// Monotonic sequence for focusing a newly added field name input.
	focus_seq:         u64,
	/// Newly added field index and sequence to focus.
	focus_field_name:  Option<(usize, u64)>,
	/// The notice shown.
	notice:            Option<String>,
	/// The phone's pages.
	ph:                phone::Ph,
}

/// The Back levels of block `id`'s schema pages (the phone), the database
/// `db` first; `None` while none show.
pub(super) fn phone_levels(app: &Tern, id: u64, db: String) -> Option<Vec<String>> {
	super::get::<EditTable>(app, id)
		.filter(|d| d.ph.root.is_some())
		.map(|d| phone::levels(db, d))
}

/// Up one of block `id`'s schema pages; false at the table page.
pub(super) fn phone_pop(app: &mut Tern, id: u64) -> bool {
	phone::pop(app, id)
}

/// Opens Create Table (`None`) or Modify Table for `table` on block `id`:
/// DB4S's foreign-key preparation first for an existing table.
pub(super) fn open(app: &mut Tern, id: u64, table: Option<ObjectId>) {
	let Some(view) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.filter(|v| v.writable())
	else {
		return;
	};
	let Some(obj) = table else {
		prepare(app, id, None, false);
		return;
	};
	if view.schema.table(&obj).is_none() {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("sqlite.dialogs_edit_table.can_t_modify"),
			&tr!(
				"sqlite.dialogs_edit_table.no_table_is_called_obj",
				obj = stencil_i18n::Arg::display(&(obj))
			),
		);
		return;
	}
	super::query(app, id, Op::TableProbe, move |app: &mut Tern, id: u64, reply| {
		let (fk_on, dirty) = match reply {
			Reply::Table(TableReply::Probed { fk_on, dirty }) => (fk_on, dirty),
			other => {
				tracing::warn!(id, ?other, "the table probe got an unexpected reply");
				(false, false)
			},
		};
		if fk_on && dirty {
			super::ask_message(
				app,
				id,
				MessageBox {
					kind:     stencil_window::system::MessageKind::Question,
					title:    Some(tr!("sqlite.dialogs_edit_table.modify_table").into_owned()),
					message:  tr!("sqlite.dialogs_edit_table.editing_the_table_requires_to_save_all")
						.into_owned(),
					detail:   Some(
						tr!("sqlite.dialogs_edit_table.are_you_sure_you_want_to_save").into_owned(),
					),
					buttons:  vec![
						tr!("sqlite.dialogs_edit_table.save").into_owned(),
						tr!("sqlite.dialogs_edit_table.cancel").into_owned(),
					],
					default:  0,
					cancel:   Some(1),
					checkbox: None,
				},
				super::Asked::Table(Asked::SaveFirst(obj)),
			);
		} else {
			prepare(app, id, Some(obj), fk_on);
		}
	});
}

/// Sets the dialog's savepoint (writing pending changes and turning
/// foreign keys off first when `fk_on`), reads the collations, then opens
/// it.
fn prepare(app: &mut Tern, id: u64, table: Option<ObjectId>, fk_on: bool) {
	let savepoint = generate_savepoint_name("edittable");
	let op = Op::TableBegin { fk_on, savepoint: savepoint.clone() };
	super::query(app, id, op, move |app: &mut Tern, id: u64, reply| {
		let (failed, collations, schema) = match reply {
			Reply::Table(TableReply::Begun { failed, collations, schema }) => {
				(failed, collations, schema)
			},
			other => (
				Some(tr!(
					"sqlite.dialogs_edit_table.unexpected_reply_other",
					other = format!("{:?}", other)
				)),
				Vec::new(),
				Box::default(),
			),
		};
		if let Some(e) = failed {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("sqlite.dialogs_edit_table.can_t_edit_the_table"),
				&e,
			);
			return;
		}
		build(app, id, table, &schema, savepoint, fk_on, collations);
		super::refresh(app, id);
	});
}

/// The tables of `schema` in `objects` with their columns, `first` (the
/// edited table) leading.
fn fk_tables(schema: &Schema, in_schema: &str, first: &str) -> Vec<(String, Vec<String>)> {
	let mut out: Vec<(String, Vec<String>)> = schema.objects(in_schema).map_or_default(|o| {
		o.tables
			.values()
			.filter(|t| t.name != first)
			.map(|t| (t.name.clone(), t.fields.iter().map(|f| f.name.clone()).collect()))
			.collect()
	});
	out.sort_by_key(|(t, _)| t.to_lowercase());
	out
}

/// Builds and opens the dialog.
fn build(
	app: &mut Tern,
	id: u64,
	original: Option<ObjectId>,
	schema: &Schema,
	savepoint: String,
	fk_restore: bool,
	collations: Vec<String>,
) {
	let new = original.is_none();
	let in_schema = original
		.as_ref()
		.map_or_else(|| String::from("main"), |o| o.schema.clone());
	let table = original
		.as_ref()
		.and_then(|o| schema.table(o))
		.cloned()
		.unwrap_or_else(|| Table::new(""));
	let model = Model::new(table, &in_schema, new, Some(schema));
	let mut schemata: Vec<String> = schema.schemata.keys().cloned().collect();
	schemata.sort_by_key(|n| (n != "main", n != "temp", n.to_lowercase()));
	let tables = fk_tables(schema, &in_schema, &model.table.name);
	let title = match &original {
		Some(o) => {
			tr!("sqlite.dialogs_edit_table.edit_table_o", o = stencil_i18n::Arg::display(&(o)))
		},
		None => tr!("sqlite.dialogs_edit_table.create_table").into_owned(),
	};
	let tabs = vec![
		(String::from("fields"), tr!("sqlite.dialogs_edit_table.fields").into_owned()),
		(String::from("constraints"), tr!("sqlite.dialogs_edit_table.constraints").into_owned()),
	];
	let dialog = Dialog::new(title)
		.subtitle(if new {
			tr!("sqlite.dialogs_edit_table.create_subtitle")
		} else {
			tr!("sqlite.dialogs_edit_table.edit_subtitle")
		})
		.icon(Icon::Grid)
		.size(DialogSize::Lg)
		.tabs(tabs, "fields", move |doc: &mut Document, tab: &str| {
			let tab = if tab == "constraints" {
				Tab::Constraints
			} else {
				Tab::Fields
			};
			crate::view::defer(doc, move |app| set_tab(app, id, tab));
		})
		.primary(
			if new {
				tr!("sqlite.dialogs_edit_table.create")
			} else {
				tr!("sqlite.dialogs_edit_table.save")
			},
			move |doc: &mut Document| crate::view::defer(doc, move |app| accept(app, id)),
		);
	let Some(handle) = super::open_dialog(app, id, dialog) else {
		return;
	};
	let default_type = app.session.settings.sqlite.default_field_type.clone();
	let from = original.as_ref().filter(|_| {
		app.session
			.pane(id)
			.and_then(crate::session::Pane::sqlite)
			.is_some_and(|b| b.area == crate::session::sqlite::Area::Browse)
	});
	let from = from.map(|o| o.name.clone());
	let ui = &mut app.ui;
	ui.add_class(handle.card, "sq-wide");
	ui.add_class(handle.card, "sq-et");
	let mut d = EditTable {
		handle,
		id,
		model,
		original,
		savepoint,
		fk_restore,
		schemata,
		collations,
		tables,
		default_type,
		selected: None,
		chosen: [None; 3],
		tab: Tab::Fields,
		sync_seq: 0,
		focus_seq: 0,
		focus_field_name: None,
		notice: None,
		ph: phone::Ph::default(),
	};
	let fully_parsed = d.model.table.fully_parsed || new;
	if !fully_parsed {
		let callout = ui.create(Tag::Div);
		let first = ui.children(handle.body).first().copied();
		ui.insert_before(handle.body, callout, first);
		ui!(patch ui, callout =>
			<div class="sq-callout"><i:warn/>
				<span>{tr!("sqlite.dialogs_edit_table.this_table_s_create_statement_couldn_t")}</span>
			</div>
		);
	}
	if crate::view::sqlite::phone_query::on(ui) {
		phone::mount(ui, &mut d, from);
	}
	render(ui, id, &d);
	if d.ph.root.is_none() {
		handle.focus_first(ui);
	}
	super::put(app, id, super::Open::Table(Box::new(d)));
	app.render();
}

#[derive(Clone, PartialEq, Eq)]
struct FieldRowItem {
	idx:           usize,
	selected:      bool,
	strict:        bool,
	name:          String,
	ty:            String,
	types:         Vec<String>,
	nn:            bool,
	pk:            bool,
	ai:            bool,
	unique:        bool,
	default_shown: String,
	check_expr:    String,
	collation:     String,
	collations:    Vec<String>,
	fk:            Option<String>,
	sync_seq:      u64,
	name_focus:    u64,
}

#[derive(Clone, PartialEq, Eq)]
struct KeyRowItem {
	row:      usize,
	ci:       usize,
	selected: bool,
	columns:  String,
	pk:       bool,
	name:     String,
	sql:      String,
	sync_seq: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct FkRowItem {
	row:      usize,
	ci:       usize,
	selected: bool,
	columns:  String,
	name:     String,
	target:   Option<String>,
	sql:      String,
	sync_seq: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct CheckRowItem {
	row:      usize,
	ci:       usize,
	selected: bool,
	expr:     String,
	name:     String,
	sql:      String,
	sync_seq: u64,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct FieldsGridProps {
	selected: Option<usize>,
	rows:     Vec<FieldRowItem>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct KeysGridProps {
	rows: Vec<KeyRowItem>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct FksGridProps {
	rows: Vec<FkRowItem>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct ChecksGridProps {
	rows: Vec<CheckRowItem>,
}

#[derive(Clone, PartialEq, Eq)]
struct EditTablePanesProps {
	tab:       Tab,
	notice:    Option<String>,
	selected:  Option<usize>,
	field_len: usize,
	chosen:    [Option<usize>; 3],
	fields:    FieldsGridProps,
	keys:      KeysGridProps,
	fks:       FksGridProps,
	checks:    ChecksGridProps,
	sql:       String,
}

impl Default for EditTablePanesProps {
	fn default() -> Self {
		Self {
			tab:       Tab::Fields,
			notice:    None,
			selected:  None,
			field_len: 0,
			chosen:    [None; 3],
			fields:    FieldsGridProps::default(),
			keys:      KeysGridProps::default(),
			fks:       FksGridProps::default(),
			checks:    ChecksGridProps::default(),
			sql:       String::new(),
		}
	}
}

#[derive(Clone)]
enum EditTableAct {
	DismissNotice,
	AddField,
	RemoveField,
	MoveField(Move),
	SelectField(usize),
	CommitFieldText(usize, Text, String),
	SetFieldText(usize, Text, String),
	SetFieldFlag(usize, Flag, bool),
	OpenFieldFk(usize, NodeId),
	AddKey(bool),
	AddFk,
	AddCheck,
	RemoveChosen(usize),
	ChooseConstraint(usize, usize),
	OpenColumns(Target, NodeId),
	SetKeyKind(usize, bool),
	OpenFkTarget(usize, NodeId),
	CommitConstraintName(usize, String, bool),
	CommitCheckExpr(usize, String, bool),
}

struct EditTablePanesState {
	props:       EditTablePanesProps,
	dirty:       bool,
	wired_tools: bool,
}

struct EditTablePanes;

impl RetainedComponent for EditTablePanes {
	type Action = EditTableAct;
	type Props<'a> = EditTablePanesProps;
	type State = EditTablePanesState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-et-panes");
		doc.append(parent, root);
		(root, EditTablePanesState { props, dirty: true, wired_tools: false })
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
		let p = state.props.clone();
		let sel = p.selected.filter(|&s| s < p.field_len);
		let at_start = sel.is_none_or(|s| s == 0);
		let at_end = sel.is_none_or(|s| s + 1 >= p.field_len);
		let mut field_tools = NodeId::default();
		let mut key_tools = NodeId::default();
		let mut fk_tools = NodeId::default();
		let mut check_tools = NodeId::default();
		ui!(patch doc, root =>
			<div class="sq-et-panes">
				<div class="sq-callout sq-et-notice" role="alert" hidden={p.notice.is_none()}>
					<i:info/><span>{p.notice.unwrap_or_default()}</span>
					<span class="acts">
						<button class="btn sm ghost" on:click={move |doc, _| doc.emit(root, EditTableAct::DismissNotice)}>{tr!("sqlite.dialogs_edit_table.ok")}</button>
					</span>
				</div>
				<section class="sq-et-pane" aria-label={tr!("sqlite.dialogs_edit_table.fields")} hidden={p.tab != Tab::Fields}>
					<div ref={&mut field_tools} class="sq-tools" aria-label={tr!("sqlite.dialogs_edit_table.fields")}>
						<button class="btn sm" title={tr!("sqlite.dialogs_edit_table.add_field")}
							on:click={move |doc, _| doc.emit(root, EditTableAct::AddField)}><i:plus/>{tr!("sqlite.dialogs_edit_table.add")}</button>
						<button class="btn sm ghost" class:dis={sel.is_none()} title={tr!("sqlite.dialogs_edit_table.remove_the_selected_field")}
							on:click={move |doc, _| doc.emit(root, EditTableAct::RemoveField)}><i:minus/>{tr!("sqlite.dialogs_edit_table.remove")}</button>
						<span class="sq-tool-div"/>
						<button class="icon-btn" class:dis={at_start} title={tr!("sqlite.dialogs_edit_table.move_to_top")} aria-label={tr!("sqlite.dialogs_edit_table.move_to_top")}
							on:click={move |doc, _| doc.emit(root, EditTableAct::MoveField(Move::Top))}><i:arrow-down class="flip"/></button>
						<button class="icon-btn" class:dis={at_start} title={tr!("sqlite.dialogs_edit_table.move_up")} aria-label={tr!("sqlite.dialogs_edit_table.move_up")}
							on:click={move |doc, _| doc.emit(root, EditTableAct::MoveField(Move::Up))}><i:chev-up/></button>
						<button class="icon-btn" class:dis={at_end} title={tr!("sqlite.dialogs_edit_table.move_down")} aria-label={tr!("sqlite.dialogs_edit_table.move_down")}
							on:click={move |doc, _| doc.emit(root, EditTableAct::MoveField(Move::Down))}><i:chev/></button>
						<button class="icon-btn" class:dis={at_end} title={tr!("sqlite.dialogs_edit_table.move_to_bottom")} aria-label={tr!("sqlite.dialogs_edit_table.move_to_bottom")}
							on:click={move |doc, _| doc.emit(root, EditTableAct::MoveField(Move::Bottom))}><i:arrow-down/></button>
						<span class="sq-sp"/>
						<span class="sq-hint">{tr!("sqlite.dialogs_edit_table.nn_not_null_pk_primary_key_ai")}</span>
					</div>
					<FieldsGrid props={p.fields} on:action={move |doc, _, act: &EditTableAct| {
						doc.emit(root, act.clone());
						true
					}}/>
				</section>
				<section class="sq-et-pane" aria-label={tr!("sqlite.dialogs_edit_table.constraints")} hidden={p.tab != Tab::Constraints}>
					<div class="sq-et-group">
						<div ref={&mut key_tools} class="sq-tools" aria-label={tr!("sqlite.dialogs_edit_table.keys")}>
							<span class="sq-et-gt">{tr!("sqlite.dialogs_edit_table.keys")}</span>
							<span class="sq-sp"/>
							<button class="btn sm ghost" on:click={move |doc, _| doc.emit(root, EditTableAct::AddKey(true))}><i:key/>{tr!("sqlite.dialogs_edit_table.primary_key")}</button>
							<button class="btn sm ghost" on:click={move |doc, _| doc.emit(root, EditTableAct::AddKey(false))}><i:plus/>{tr!("sqlite.dialogs_edit_table.unique")}</button>
							<button class="btn sm ghost" class:dis={p.chosen[0].is_none()} on:click={move |doc, _| doc.emit(root, EditTableAct::RemoveChosen(0))}><i:minus/>{tr!("sqlite.dialogs_edit_table.remove")}</button>
						</div>
						<KeysGrid props={p.keys} on:action={move |doc, _, act: &EditTableAct| {
							doc.emit(root, act.clone());
							true
						}}/>
					</div>
					<div class="sq-et-group">
						<div ref={&mut fk_tools} class="sq-tools" aria-label={tr!("sqlite.dialogs_edit_table.foreign_keys")}>
							<span class="sq-et-gt">{tr!("sqlite.dialogs_edit_table.foreign_keys")}</span>
							<span class="sq-sp"/>
							<button class="btn sm ghost" on:click={move |doc, _| doc.emit(root, EditTableAct::AddFk)}><i:link/>{tr!("sqlite.dialogs_edit_table.foreign_key")}</button>
							<button class="btn sm ghost" class:dis={p.chosen[1].is_none()} on:click={move |doc, _| doc.emit(root, EditTableAct::RemoveChosen(1))}><i:minus/>{tr!("sqlite.dialogs_edit_table.remove")}</button>
						</div>
						<FksGrid props={p.fks} on:action={move |doc, _, act: &EditTableAct| {
							doc.emit(root, act.clone());
							true
						}}/>
					</div>
					<div class="sq-et-group">
						<div ref={&mut check_tools} class="sq-tools" aria-label={tr!("sqlite.dialogs_edit_table.checks")}>
							<span class="sq-et-gt">{tr!("sqlite.dialogs_edit_table.checks")}</span>
							<span class="sq-sp"/>
							<button class="btn sm ghost" on:click={move |doc, _| doc.emit(root, EditTableAct::AddCheck)}><i:check/>{tr!("sqlite.dialogs_edit_table.check")}</button>
							<button class="btn sm ghost" class:dis={p.chosen[2].is_none()} on:click={move |doc, _| doc.emit(root, EditTableAct::RemoveChosen(2))}><i:minus/>{tr!("sqlite.dialogs_edit_table.remove")}</button>
						</div>
						<ChecksGrid props={p.checks} on:action={move |doc, _, act: &EditTableAct| {
							doc.emit(root, act.clone());
							true
						}}/>
					</div>
				</section>
				<div class="sq-sql-label">"SQL"</div>
				<pre class="sq-sql" aria-label={tr!("sqlite.dialogs_edit_table.create_statement")}>{p.sql}</pre>
			</div>
		);
		if !state.wired_tools {
			state.wired_tools = true;
			for t in [field_tools, key_tools, fk_tools, check_tools] {
				Toolbar::attach(doc, t);
			}
		}
	}
}

impl FieldRowItem {
	fn input(
		&self,
		label: &str,
		value: &str,
		placeholder: &str,
		mono: bool,
		focus_seq: u64,
	) -> CellInputProps {
		CellInputProps {
			data_key: format!("f{}.{label}", self.idx),
			value: value.to_owned(),
			placeholder: placeholder.to_owned(),
			aria_label: label.to_owned(),
			mono,
			sync_seq: self.sync_seq,
			focus_seq,
		}
	}

	fn collation_options(&self) -> Vec<SelectOption<String>> {
		let mut options: Vec<_> = self
			.collations
			.iter()
			.map(|c| SelectOption::new(c.clone(), if c.is_empty() { "—" } else { c.as_str() }))
			.collect();
		if !self.collations.contains(&self.collation) {
			options.push(
				SelectOption::new(self.collation.clone(), self.collation.clone())
					.detail(tr!("sqlite.dialogs_edit_table.not_registered")),
			);
		}
		options
	}
}

fn field_action(
	root: NodeId,
	i: usize,
	text: Text,
) -> impl Fn(&mut Document, NodeId, &CellInputAct) -> bool {
	move |doc, _, act| {
		let action = match act {
			CellInputAct::Commit(v) | CellInputAct::Blur(v) => {
				EditTableAct::CommitFieldText(i, text, v.clone())
			},
			CellInputAct::Focus => EditTableAct::SelectField(i),
		};
		doc.emit(root, action);
		true
	}
}

fn constraint_action(
	root: NodeId,
	ci: usize,
	commit: fn(usize, String, bool) -> EditTableAct,
) -> impl Fn(&mut Document, NodeId, &CellInputAct) -> bool {
	move |doc, _, act| {
		if let CellInputAct::Commit(v) | CellInputAct::Blur(v) = act {
			doc.emit(root, commit(ci, v.clone(), matches!(act, CellInputAct::Commit(_))));
		}
		true
	}
}

fn constraint_name(key: String, name: &str, sync_seq: u64) -> CellInputProps {
	CellInputProps {
		data_key: key,
		value: name.to_owned(),
		placeholder: tr!("sqlite.dialogs_edit_table.unnamed").into_owned(),
		aria_label: tr!("sqlite.dialogs_edit_table.constraint_name").into_owned(),
		sync_seq,
		..CellInputProps::default()
	}
}

struct FieldsGrid;

impl RetainedComponent for FieldsGrid {
	type Action = EditTableAct;
	type Props<'a> = FieldsGridProps;
	type State = (FieldsGridProps, bool);

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-lt");
		doc.add_class(root, "sq-et-fields");
		doc.set_attr(root, "role", "grid");
		doc.set_attr(root, "aria-label", tr!("sqlite.dialogs_edit_table.fields"));
		doc.style(root).var("--sq-cols", FIELD_COLS);
		doc.append(parent, root);
		(root, (props, true))
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.0 != props {
			state.0 = props;
			state.1 = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.1 {
			return;
		}
		state.1 = false;
		let p = &state.0;
		let empty_props = Empty::default()
			.size(EmptySize::Inline)
			.skin(EmptySkin { root: "sq-lt-empty", ..Default::default() })
			.body(tr!("sqlite.dialogs_edit_table.no_fields_yet_add_one_to_start"));
		ui!(patch doc, root =>
			<div class="sq-lt sq-et-fields" role="grid" aria-label={tr!("sqlite.dialogs_edit_table.fields")} style:--sq-cols={FIELD_COLS}>
				<div class="sq-lt-head" role="row">
					<span>{tr!("sqlite.dialogs_edit_table.name")}</span><span>{tr!("sqlite.dialogs_edit_table.type")}</span>
					<span class="c" title={tr!("sqlite.dialogs_edit_table.not_null")}>"NN"</span><span class="c" title={tr!("sqlite.dialogs_edit_table.primary_key")}>"PK"</span>
					<span class="c" title={tr!("sqlite.dialogs_edit_table.autoincrement")}>"AI"</span><span class="c" title={tr!("sqlite.dialogs_edit_table.unique")}>"U"</span>
					<span>{tr!("sqlite.dialogs_edit_table.default")}</span><span>{tr!("sqlite.dialogs_edit_table.check")}</span><span>{tr!("sqlite.dialogs_edit_table.collation")}</span><span>{tr!("sqlite.dialogs_edit_table.foreign_key")}</span>
				</div>
				if p.rows.is_empty() {
					<Empty props={empty_props}/>
				} else {
					for (i, f) in p.rows.iter().map(|f| (f.idx, f)), key = i {
						<div class="sq-lt-row" class:on={f.selected} role="row"
							aria-selected={if f.selected { "true" } else { "false" }}
							on:pointerdown={move |doc, _| doc.emit(root, EditTableAct::SelectField(i))}>
							<CellInput props={f.input("Name", &f.name, "name", false, f.name_focus)}
								on:action={field_action(root, i, Text::Name)}/>
							<div class="sq-et-ty" data-k={format!("f{i}.type")}>
								if f.strict {
									<Select sm options={DATATYPES_STRICT.iter()
										.map(|t| SelectOption::new((*t).to_owned(), *t)).collect()}
										value={strict_type(&f.ty)} on:action={move |doc, _, act: &SelectAction| {
										let SelectAction::Change(t) = act;
										doc.emit(root, EditTableAct::SetFieldText(i, Text::Type, t.clone()));
										true
									}}/>
								} else {
									<Combo sm value={f.ty.as_str()} suggestions={f.types.clone()}
										placeholder={tr!("sqlite.dialogs_edit_table.none")}
										on:action={move |doc, _, act: &ComboAction| {
										let ComboAction::Change(t) = act;
										doc.emit(root, EditTableAct::SetFieldText(i, Text::Type, t.clone()));
										true
									}}/>
								}
							</div>
							for (flag, key, label, on) in [
								(Flag::NotNull, "Not null", tr!("sqlite.dialogs_edit_table.not_null"), f.nn),
								(Flag::PrimaryKey, "Primary key", tr!("sqlite.dialogs_edit_table.primary_key"), f.pk),
								(Flag::AutoIncrement, "Autoincrement", tr!("sqlite.dialogs_edit_table.autoincrement"), f.ai),
								(Flag::Unique, "Unique", tr!("sqlite.dialogs_edit_table.unique"), f.unique),
							], key = key {
								<div class="c" data-k={format!("f{i}.{key}")}>
									<Checkbox props={Checkbox::<()>::default()
										.aria_label(tr!("sqlite.dialogs_edit_table.label_name", label = &label, name = &f.name))
										.title(label).checked(on)} on:action={move |doc, _, act: &CheckAction| {
										let CheckAction::Changed(checked) = *act;
										doc.emit(root, EditTableAct::SetFieldFlag(i, flag, checked));
										true
									}}/>
								</div>
							}
							<CellInput props={f.input("Default", &f.default_shown, "NULL", true, 0)}
								on:action={field_action(root, i, Text::Default)}/>
							<CellInput props={f.input("Check", &f.check_expr, "", true, 0)}
								on:action={field_action(root, i, Text::Check)}/>
							<div class="sq-et-coll" data-k={format!("f{i}.coll")}>
								<Select sm options={f.collation_options()} value={f.collation.clone()}
									on:action={move |doc, _, act: &SelectAction| {
									let SelectAction::Change(c) = act;
									doc.emit(root, EditTableAct::SetFieldText(i, Text::Collation, c.clone()));
									true
								}}/>
							</div>
							<button class="sq-pick" class:empty={f.fk.is_none()} data-k={format!("f{i}.fk")}
								title={tr!("sqlite.dialogs_edit_table.choose_the_referenced_table_and_column")}
								on:click={move |doc, ev| doc.emit(root, EditTableAct::OpenFieldFk(i, ev.current))}>
								<i:link/><span>{match &f.fk {
									Some(label) => std::borrow::Cow::Borrowed(label.as_str()),
									None => tr!("sqlite.dialogs_edit_table.none_2"),
								}}</span>
							</button>
						</div>
					}
				}
			</div>
		);
	}
}

struct KeysGrid;

impl RetainedComponent for KeysGrid {
	type Action = EditTableAct;
	type Props<'a> = KeysGridProps;
	type State = (KeysGridProps, bool);

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-lt");
		doc.add_class(root, "sq-et-keys");
		doc.set_attr(root, "role", "grid");
		doc.set_attr(root, "aria-label", tr!("sqlite.dialogs_edit_table.keys"));
		doc.style(root)
			.var("--sq-cols", "minmax(150px,1.2fr) 140px minmax(110px,1fr) minmax(200px,2fr)");
		doc.append(parent, root);
		(root, (props, true))
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.0 != props {
			state.0 = props;
			state.1 = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.1 {
			return;
		}
		state.1 = false;
		let p = &state.0;
		let empty_props = Empty::default()
			.size(EmptySize::Inline)
			.skin(EmptySkin { root: "sq-lt-empty", ..Default::default() })
			.body(tr!("sqlite.dialogs_edit_table.no_primary_key_or_unique_keys_over"));
		ui!(patch doc, root =>
			<div class="sq-lt sq-et-keys" role="grid" aria-label={tr!("sqlite.dialogs_edit_table.keys")}
				style="--sq-cols:minmax(150px,1.2fr) 140px minmax(110px,1fr) minmax(200px,2fr)">
				<div class="sq-lt-head" role="row"><span>{tr!("sqlite.dialogs_edit_table.columns")}</span><span>{tr!("sqlite.dialogs_edit_table.type")}</span><span>{tr!("sqlite.dialogs_edit_table.name")}</span><span>"SQL"</span></div>
				if p.rows.is_empty() {
					<Empty props={empty_props}/>
				} else {
					for (k, row, ci, cols_empty) in p.rows.iter().map(|k| (k, k.row, k.ci, k.columns.is_empty())), key = row {
						<div class="sq-lt-row" class:on={k.selected} role="row"
							aria-selected={if k.selected { "true" } else { "false" }}
							on:pointerdown={move |doc, _| doc.emit(root, EditTableAct::ChooseConstraint(0, row))}>
							<button class="sq-pick" class:empty={cols_empty} data-k={format!("k{row}.cols")}
								title={tr!("sqlite.dialogs_edit_table.choose_the_columns")}
								on:click={move |doc, ev| doc.emit(root, EditTableAct::OpenColumns(Target::Columns(ci), ev.current))}>
								<i:columns/><span>{if cols_empty { tr!("sqlite.dialogs_edit_table.choose").into_owned() } else { k.columns.clone() }}</span>
							</button>
							<div data-k={format!("k{row}.type")}>
								<Select sm options={vec![
									SelectOption::new("pk".to_owned(), tr!("sqlite.dialogs_edit_table.primary_key")),
									SelectOption::new("unique".to_owned(), tr!("sqlite.dialogs_edit_table.unique")),
								]} value={if k.pk { "pk" } else { "unique" }.to_owned()}
									on:action={move |doc, _, act: &SelectAction| {
									let SelectAction::Change(v) = act;
									doc.emit(root, EditTableAct::SetKeyKind(ci, v == "pk"));
									true
								}}/>
							</div>
							<CellInput props={constraint_name(format!("k{row}.name"), &k.name, k.sync_seq)}
								on:action={constraint_action(root, ci, EditTableAct::CommitConstraintName)}/>
							<span class="sq-sqlcell" title={k.sql.as_str()}>{k.sql.as_str()}</span>
						</div>
					}
				}
			</div>
		);
	}
}

struct FksGrid;

impl RetainedComponent for FksGrid {
	type Action = EditTableAct;
	type Props<'a> = FksGridProps;
	type State = (FksGridProps, bool);

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-lt");
		doc.add_class(root, "sq-et-fks");
		doc.set_attr(root, "role", "grid");
		doc.set_attr(root, "aria-label", tr!("sqlite.dialogs_edit_table.foreign_keys"));
		doc.style(root).var(
			"--sq-cols",
			"minmax(140px,1fr) minmax(100px,.8fr) minmax(180px,1.6fr) minmax(200px,2fr)",
		);
		doc.append(parent, root);
		(root, (props, true))
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.0 != props {
			state.0 = props;
			state.1 = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.1 {
			return;
		}
		state.1 = false;
		let p = &state.0;
		let empty_props = Empty::default()
			.size(EmptySize::Inline)
			.skin(EmptySkin { root: "sq-lt-empty", ..Default::default() })
			.body(tr!("sqlite.dialogs_edit_table.no_foreign_keys"));
		ui!(patch doc, root =>
			<div class="sq-lt sq-et-fks" role="grid" aria-label={tr!("sqlite.dialogs_edit_table.foreign_keys")}
				style="--sq-cols:minmax(140px,1fr) minmax(100px,.8fr) minmax(180px,1.6fr) minmax(200px,2fr)">
				<div class="sq-lt-head" role="row"><span>{tr!("sqlite.dialogs_edit_table.columns")}</span><span>{tr!("sqlite.dialogs_edit_table.name")}</span><span>{tr!("sqlite.dialogs_edit_table.references")}</span><span>"SQL"</span></div>
				if p.rows.is_empty() {
					<Empty props={empty_props}/>
				} else {
					for (fk, row, ci, cols_empty) in p.rows.iter().map(|fk| (fk, fk.row, fk.ci, fk.columns.is_empty())), key = row {
						<div class="sq-lt-row" class:on={fk.selected} role="row"
							aria-selected={if fk.selected { "true" } else { "false" }}
							on:pointerdown={move |doc, _| doc.emit(root, EditTableAct::ChooseConstraint(1, row))}>
							<button class="sq-pick" class:empty={cols_empty} data-k={format!("fk{row}.cols")}
								title={tr!("sqlite.dialogs_edit_table.choose_the_columns")}
								on:click={move |doc, ev| doc.emit(root, EditTableAct::OpenColumns(Target::Columns(ci), ev.current))}>
								<i:columns/><span>{if cols_empty { tr!("sqlite.dialogs_edit_table.choose").into_owned() } else { fk.columns.clone() }}</span>
							</button>
							<CellInput props={constraint_name(format!("fk{row}.name"), &fk.name, fk.sync_seq)}
								on:action={constraint_action(root, ci, EditTableAct::CommitConstraintName)}/>
							<button class="sq-pick" class:empty={fk.target.is_none()} data-k={format!("fk{row}.ref")}
								on:click={move |doc, ev| doc.emit(root, EditTableAct::OpenFkTarget(ci, ev.current))}>
								<i:link/><span>{match &fk.target {
									Some(label) => std::borrow::Cow::Borrowed(label.as_str()),
									None => tr!("sqlite.dialogs_edit_table.choose"),
								}}</span>
							</button>
							<span class="sq-sqlcell" title={fk.sql.clone()}>{fk.sql.clone()}</span>
						</div>
					}
				}
			</div>
		);
	}
}

struct ChecksGrid;

impl RetainedComponent for ChecksGrid {
	type Action = EditTableAct;
	type Props<'a> = ChecksGridProps;
	type State = (ChecksGridProps, bool);

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Div);
		doc.add_class(root, "sq-lt");
		doc.add_class(root, "sq-et-checks");
		doc.set_attr(root, "role", "grid");
		doc.set_attr(root, "aria-label", tr!("sqlite.dialogs_edit_table.checks"));
		doc.style(root)
			.var("--sq-cols", "minmax(220px,2fr) minmax(100px,.8fr) minmax(200px,2fr)");
		doc.append(parent, root);
		(root, (props, true))
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		if state.0 != props {
			state.0 = props;
			state.1 = true;
		}
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		if !state.1 {
			return;
		}
		state.1 = false;
		let p = &state.0;
		let empty_props = Empty::default()
			.size(EmptySize::Inline)
			.skin(EmptySkin { root: "sq-lt-empty", ..Default::default() })
			.body(tr!("sqlite.dialogs_edit_table.no_table_checks"));
		ui!(patch doc, root =>
			<div class="sq-lt sq-et-checks" role="grid" aria-label={tr!("sqlite.dialogs_edit_table.checks")}
				style="--sq-cols:minmax(220px,2fr) minmax(100px,.8fr) minmax(200px,2fr)">
				<div class="sq-lt-head" role="row"><span>{tr!("sqlite.dialogs_edit_table.check")}</span><span>{tr!("sqlite.dialogs_edit_table.name")}</span><span>"SQL"</span></div>
				if p.rows.is_empty() {
					<Empty props={empty_props}/>
				} else {
					for (chk, row, ci) in p.rows.iter().map(|chk| (chk, chk.row, chk.ci)), key = row {
						<div class="sq-lt-row" class:on={chk.selected} role="row"
							aria-selected={if chk.selected { "true" } else { "false" }}
							on:pointerdown={move |doc, _| doc.emit(root, EditTableAct::ChooseConstraint(2, row))}>
							<CellInput props={CellInputProps {
								data_key: format!("c{row}.expr"),
								value: chk.expr.clone(),
								placeholder: tr!("sqlite.dialogs_edit_table.expression").into_owned(),
								aria_label: tr!("sqlite.dialogs_edit_table.check_expression").into_owned(),
								mono: true,
								sync_seq: chk.sync_seq,
								focus_seq: 0,
							}} on:action={constraint_action(root, ci, EditTableAct::CommitCheckExpr)}/>
							<CellInput props={constraint_name(format!("c{row}.name"), &chk.name, chk.sync_seq)}
								on:action={constraint_action(root, ci, EditTableAct::CommitConstraintName)}/>
							<span class="sq-sqlcell" title={chk.sql.as_str()}>{chk.sql.as_str()}</span>
						</div>
					}
				}
			</div>
		);
	}
}

#[derive(Clone, Default, PartialEq, Eq)]
struct CellInputProps {
	data_key:    String,
	value:       String,
	placeholder: String,
	aria_label:  String,
	mono:        bool,
	sync_seq:    u64,
	focus_seq:   u64,
}

#[derive(Clone)]
enum CellInputAct {
	Commit(String),
	Blur(String),
	Focus,
}

struct CellInputState {
	props:          CellInputProps,
	dirty:          bool,
	last_sync_seq:  u64,
	last_focus_seq: u64,
}

struct CellInput;

impl RetainedComponent for CellInput {
	type Action = CellInputAct;
	type Props<'a> = CellInputProps;
	type State = CellInputState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let input = doc.create(Tag::Input);
		doc.add_class(input, "sq-in");
		doc.toggle_class(input, "mono", props.mono);
		doc.set_attr(input, "data-k", props.data_key.clone());
		doc.set_attr(input, "spellcheck", "false");
		doc.set_attr(input, "autocomplete", "off");
		doc.set_attr(input, "placeholder", props.placeholder.clone());
		doc.set_attr(input, "aria-label", props.aria_label.clone());
		doc.set_input_value(input, &props.value);
		let last_sync_seq = props.sync_seq;
		let last_focus_seq = props.focus_seq;
		doc.append(parent, input);
		if last_focus_seq != 0 {
			doc.focus(input);
			doc.select_input(input);
		}
		doc.on(input, EventKind::KeyDown, move |doc, ev| {
			if ev.key == Some(Key::Enter) {
				let v = doc.input_value(input).to_owned();
				ev.stop();
				ev.prevent();
				doc.emit(input, CellInputAct::Commit(v));
			}
		});
		doc.on(input, EventKind::Blur, move |doc, _| {
			let v = doc.input_value(input).to_owned();
			doc.emit(input, CellInputAct::Blur(v));
		});
		doc.on(input, EventKind::Focus, move |doc, _| {
			doc.emit(input, CellInputAct::Focus);
		});
		(input, CellInputState { props, dirty: false, last_sync_seq, last_focus_seq })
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
		doc.toggle_class(root, "mono", p.mono);
		doc.set_attr(root, "data-k", p.data_key.clone());
		doc.set_attr(root, "placeholder", p.placeholder.clone());
		doc.set_attr(root, "aria-label", p.aria_label.clone());
		if state.last_sync_seq != p.sync_seq
			|| (doc.focused() != Some(root) && doc.input_value(root) != p.value)
		{
			state.last_sync_seq = p.sync_seq;
			doc.set_input_value(root, &p.value);
		}
		if state.last_focus_seq != p.focus_seq {
			state.last_focus_seq = p.focus_seq;
			if p.focus_seq != 0 {
				doc.focus(root);
				doc.select_input(root);
			}
		}
	}
}

/// Handles actions emitted by [`EditTablePanes`].
fn handle_panes_action(app: &mut Tern, id: u64, act: EditTableAct) {
	match act {
		EditTableAct::DismissNotice => notify(app, id, None),
		EditTableAct::AddField => add_field(app, id),
		EditTableAct::RemoveField => ask_remove(app, id),
		EditTableAct::MoveField(to) => move_selected(app, id, to),
		EditTableAct::SelectField(i) => select_quiet(app, id, i),
		EditTableAct::CommitFieldText(i, what, v) => commit_text(app, id, i, what, &v),
		EditTableAct::SetFieldText(i, what, v) => set_text(app, id, i, what, &v),
		EditTableAct::SetFieldFlag(i, flag, on) => set_flag(app, id, i, flag, on),
		EditTableAct::OpenFieldFk(i, anchor) => open_field_fk(app, id, i, anchor),
		EditTableAct::AddKey(pk) => add_key(app, id, pk),
		EditTableAct::AddFk => add_fk(app, id),
		EditTableAct::AddCheck => add_check(app, id),
		EditTableAct::RemoveChosen(kind) => remove_chosen(app, id, kind),
		EditTableAct::ChooseConstraint(kind, row) => choose(app, id, kind, row),
		EditTableAct::OpenColumns(target, anchor) => open_columns(app, id, target, anchor),
		EditTableAct::SetKeyKind(ci, pk) => {
			update(app, id, move |d| d.model.set_key_kind(ci, pk));
		},
		EditTableAct::OpenFkTarget(ci, anchor) => open_fk_target(app, id, ci, anchor),
		EditTableAct::CommitConstraintName(ci, v, enter) => {
			if enter {
				update(app, id, move |d| {
					d.model.set_constraint_name(ci, v.trim());
					Ok(())
				});
			} else {
				update_light(app, id, move |d| d.model.set_constraint_name(ci, v.trim()));
			}
		},
		EditTableAct::CommitCheckExpr(ci, v, enter) => {
			if enter {
				update(app, id, move |d| {
					d.model.set_check_expr(ci, &v);
					Ok(())
				});
			} else {
				update_light(app, id, move |d| d.model.set_check_expr(ci, &v));
			}
		},
	}
}

/// The grid columns of the field rows.
const FIELD_COLS: &str = "minmax(132px,1.3fr) 128px 30px 30px 30px 30px minmax(96px,1fr) \
                          minmax(96px,1fr) 118px minmax(150px,1.4fr)";

/// Redraws everything from the model.
fn render(ui: &mut Document, id: u64, d: &EditTable) {
	render_head(ui, id, d);
	let strict = d.model.table.strict;
	let fields = d
		.model
		.table
		.fields
		.iter()
		.enumerate()
		.map(|(i, f)| {
			let mut types: Vec<String> = DATATYPES.iter().map(|t| (*t).to_owned()).collect();
			if !f.ty.is_empty() && !types.iter().any(|t| t.eq_ignore_ascii_case(&f.ty)) {
				types.push(f.ty.clone());
			}
			FieldRowItem {
				idx: i,
				selected: d.selected == Some(i),
				strict,
				name: f.name.clone(),
				ty: f.ty.clone(),
				types,
				nn: d.model.flag(i, Flag::NotNull),
				pk: d.model.flag(i, Flag::PrimaryKey),
				ai: d.model.flag(i, Flag::AutoIncrement),
				unique: d.model.flag(i, Flag::Unique),
				default_shown: f.default_value().map_or_default(default_shown),
				check_expr: f.check_expr().unwrap_or_default().to_owned(),
				collation: f.collation().unwrap_or_default().to_owned(),
				collations: d.collations.clone(),
				fk: d
					.model
					.table
					.foreign_key_for(&f.name)
					.map(ForeignKey::target_sql),
				sync_seq: d.sync_seq,
				name_focus: d
					.focus_field_name
					.filter(|(idx, _)| *idx == i)
					.map_or(0, |(_, s)| s),
			}
		})
		.collect();
	let keys = d
		.model
		.of_kind(0)
		.into_iter()
		.enumerate()
		.map(|(row, ci)| {
			let c = &d.model.table.constraints[ci];
			KeyRowItem {
				row,
				ci,
				selected: d.chosen[0] == Some(row),
				columns: c.columns().join(","),
				pk: matches!(c, Constraint::PrimaryKey(_)),
				name: c.name().to_owned(),
				sql: c.sql(),
				sync_seq: d.sync_seq,
			}
		})
		.collect();
	let fks = d
		.model
		.of_kind(1)
		.into_iter()
		.enumerate()
		.filter_map(|(row, ci)| {
			let c = &d.model.table.constraints[ci];
			let Constraint::ForeignKey(fk) = c else {
				return None;
			};
			Some(FkRowItem {
				row,
				ci,
				selected: d.chosen[1] == Some(row),
				columns: fk.columns.join(","),
				name: fk.name.clone(),
				target: (!fk.table.is_empty()).then(|| fk.target_sql()),
				sql: c.sql(),
				sync_seq: d.sync_seq,
			})
		})
		.collect();
	let checks = d
		.model
		.of_kind(2)
		.into_iter()
		.enumerate()
		.filter_map(|(row, ci)| {
			let c = &d.model.table.constraints[ci];
			let Constraint::Check(check) = c else {
				return None;
			};
			Some(CheckRowItem {
				row,
				ci,
				selected: d.chosen[2] == Some(row),
				expr: check.expr.clone(),
				name: check.name.clone(),
				sql: c.sql(),
				sync_seq: d.sync_seq,
			})
		})
		.collect();
	let panes_props = EditTablePanesProps {
		tab:       d.tab,
		notice:    d.notice.clone(),
		selected:  d.selected,
		field_len: d.model.table.fields.len(),
		chosen:    d.chosen,
		fields:    FieldsGridProps { selected: d.selected, rows: fields },
		keys:      KeysGridProps { rows: keys },
		fks:       FksGridProps { rows: fks },
		checks:    ChecksGridProps { rows: checks },
		sql:       d.model.sql(),
	};
	ui!(retain ui, d.handle.body =>
		<EditTablePanes props={panes_props} on:action={move |doc, _, act: &EditTableAct| {
			let act = act.clone();
			crate::view::defer(doc, move |app| handle_panes_action(app, id, act));
			true
		}}/>
	);
	phone::render(ui, id, d);
}

/// The head controls and primary button.
fn render_head(ui: &mut Document, id: u64, d: &EditTable) {
	let schemata: Vec<SelectOption<String>> = d
		.schemata
		.iter()
		.map(|s| SelectOption::new(s.clone(), s.clone()))
		.collect();
	let mut conflicts = vec![
		SelectOption::new(String::new(), tr!("sqlite.dialogs_edit_table.default")).detail("ABORT"),
	];
	conflicts.extend(
		Conflict::ALL
			.iter()
			.map(|c| SelectOption::new(c.as_str().to_owned(), c.as_str())),
	);
	let conflict = d
		.model
		.table
		.primary_key()
		.and_then(|pk| pk.conflict)
		.map_or_default(|c| c.as_str().to_owned());
	ui!(retain ui, d.handle.body =>
		<div class="sq-et-head">
			<div class="fm-cols">
				<div class="fm-rows">
					<div class="fm-row">
						<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_edit_table.name")}</label>
						<div class="fm-cell">
							<div class="fm-ctl" part="control">
								<TextField value={d.model.table.name.as_str()}
									placeholder={tr!("sqlite.dialogs_edit_table.table_name")}
									on:action={move |doc, _, act: &FieldAction| {
										if let FieldAction::Input(v) = act {
											let v = v.clone();
											crate::view::defer(doc, move |app| set_table_name(app, id, &v));
										}
										true
									}}/>
							</div>
							<p class="fm-note" part="note" hidden/>
						</div>
					</div>
					<div class="fm-row">
						<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_edit_table.schema")}</label>
						<div class="fm-cell">
							<div class="fm-ctl" part="control">
								<Select options={schemata} value={d.model.schema.clone()}
									on:action={move |doc, _, act: &SelectAction| {
										let SelectAction::Change(s) = act;
										let s = s.clone();
										crate::view::defer(doc, move |app| {
											update(app, id, move |d| {
												d.model.schema = s;
												Ok(())
											});
										});
										true
									}}/>
							</div>
							<p class="fm-note" part="note" hidden/>
						</div>
					</div>
				</div>
				<div class="fm-rows">
					<div class="fm-row">
						<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_edit_table.options")}</label>
						<div class="fm-cell">
							<div class="fm-ctl" part="control">
								<Checkbox label={tr!("sqlite.dialogs_edit_table.without_rowid")}
									checked={d.model.table.without_rowid}
									title={tr!("sqlite.dialogs_edit_table.without_rowid_hint")}
									on:action={move |doc, _, act: &CheckAction| {
										let CheckAction::Changed(on) = *act;
										crate::view::defer(doc, move |app| update(app, id, move |d| d.model.set_without_rowid(on)));
										true
									}}/>
								<Checkbox label={tr!("sqlite.dialogs_edit_table.strict")}
									checked={d.model.table.strict}
									title={tr!("sqlite.dialogs_edit_table.strict_values_must_match_the_column_types")}
									on:action={move |doc, _, act: &CheckAction| {
										let CheckAction::Changed(on) = *act;
										crate::view::defer(doc, move |app| {
											update(app, id, move |d| {
												d.model.set_strict(on);
												Ok(())
											});
										});
										true
									}}/>
							</div>
							<p class="fm-note" part="note" hidden/>
						</div>
					</div>
					<div class="fm-row">
						<label class="fm-lbl" part="label">{tr!("sqlite.dialogs_edit_table.on_conflict")}</label>
						<div class="fm-cell">
							<div class="fm-ctl" part="control">
								<Select options={conflicts} value={conflict}
									on:action={move |doc, _, act: &SelectAction| {
										let SelectAction::Change(c) = act;
										let c = Conflict::parse(c);
										crate::view::defer(doc, move |app| update(app, id, move |d| d.model.set_conflict(c)));
										true
									}}/>
							</div>
							<p class="fm-note" part="note">{tr!("sqlite.dialogs_edit_table.primary_key_on_conflict")}</p>
						</div>
					</div>
				</div>
			</div>
		</div>
	);
	d.handle.set_primary_enabled(ui, d.model.valid());
}

/// `node`'s `data-k`.
#[cfg(native)]
fn data_key(ui: &Document, node: NodeId) -> Option<String> {
	ui.attr(node, "data-k")
		.and_then(|v| v.text().map(std::borrow::Cow::into_owned))
}

// Changes.

/// Applies `change` to block `id`'s dialog and redraws it; an `Err` shows
/// as the notice (the change didn't happen).
fn update(app: &mut Tern, id: u64, change: impl FnOnce(&mut EditTable) -> Result<(), String>) {
	super::with::<EditTable, _>(app, id, |ui, d| {
		d.notice = change(d).err();
		render(ui, id, d);
	});
	app.render();
}

/// Applies `change` without dropping focused text edits: the preview and
/// constraint SQL follow.
fn update_light(app: &mut Tern, id: u64, change: impl FnOnce(&mut EditTable)) {
	super::with::<EditTable, _>(app, id, |ui, d| {
		change(d);
		d.notice = None;
		render(ui, id, d);
	});
	app.render();
}

/// Shows `text` as the dialog's notice (DB4S's information boxes), or
/// hides it.
fn notify(app: &mut Tern, id: u64, text: Option<String>) {
	super::with::<EditTable, _>(app, id, |ui, d| {
		d.notice = text;
		render(ui, id, d);
	});
	app.render();
}

/// The name typed.
fn set_table_name(app: &mut Tern, id: u64, name: &str) {
	let name = name.to_owned();
	update_light(app, id, move |d| d.model.set_name(&name));
}

/// Shows tab `tab`.
fn set_tab(app: &mut Tern, id: u64, tab: Tab) {
	super::close_popover(app, id);
	super::with::<EditTable, _>(app, id, |ui, d| {
		d.tab = tab;
		if let Some(tabs) = &d.handle.tabs {
			tabs.set_value(
				ui,
				if tab == Tab::Constraints {
					"constraints"
				} else {
					"fields"
				},
			);
		}
		render(ui, id, d);
	});
	app.render();
}

/// Selects field row `i` (a press in it, focus moving into it).
fn select_quiet(app: &mut Tern, id: u64, i: usize) {
	super::with::<EditTable, _>(app, id, |ui, d| {
		if d.selected == Some(i) {
			return;
		}
		d.selected = Some(i);
		render(ui, id, d);
	});
	app.render();
}

/// Chooses row `row` of constraint list `kind`.
fn choose(app: &mut Tern, id: u64, kind: usize, row: usize) {
	super::with::<EditTable, _>(app, id, |ui, d| {
		if d.chosen[kind] == Some(row) {
			return;
		}
		d.chosen[kind] = Some(row);
		render(ui, id, d);
	});
	app.render();
}

/// A text cell committed: applies it, or puts the old text back with the
/// rule's message.
fn commit_text(app: &mut Tern, id: u64, i: usize, what: Text, value: &str) {
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	let Some(f) = d.model.table.fields.get(i) else {
		return;
	};
	let before = match what {
		Text::Name => f.name.clone(),
		Text::Type => f.ty.clone(),
		Text::Default => f.default_value().map_or_default(default_shown),
		Text::Check => f.check_expr().unwrap_or_default().to_owned(),
		Text::Collation => f.collation().unwrap_or_default().to_owned(),
	};
	if before == value {
		return;
	}
	let value = value.to_owned();
	super::with::<EditTable, _>(app, id, |ui, d| {
		match d.model.set_text(i, what, &value) {
			Ok(shown) => {
				d.notice = None;
				if shown != value {
					d.sync_seq += 1;
				}
			},
			Err(message) => {
				d.notice = Some(message);
				d.sync_seq += 1;
			},
		}
		render(ui, id, d);
	});
	app.render();
}

/// A type or collation picked (no redraw: the control shows it).
fn set_text(app: &mut Tern, id: u64, i: usize, what: Text, value: &str) {
	let value = value.to_owned();
	update_light(app, id, move |d| {
		let _ = d.model.set_text(i, what, &value);
	});
}

/// A checkbox of field `i` changed: for an existing table, NOT NULL,
/// AUTOINCREMENT and UNIQUE first check the data (DB4S's queries).
fn set_flag(app: &mut Tern, id: u64, i: usize, flag: Flag, on: bool) {
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	let Some(field) = d.model.table.fields.get(i).map(|f| f.name.clone()) else {
		return;
	};
	let data_flag = match flag {
		Flag::NotNull => Some(DataFlag::NotNull),
		Flag::AutoIncrement => Some(DataFlag::AutoIncrement),
		Flag::Unique => Some(DataFlag::Unique),
		Flag::PrimaryKey => None,
	};
	let check = match (&d.original, on, data_flag) {
		(Some(table), true, Some(data_flag)) => {
			// Only columns the table had before carry data.
			let old = d
				.model
				.track
				.iter()
				.find(|t| t.new.as_deref() == Some(field.as_str()))
				.and_then(|t| t.old.clone());
			let rowid = app
				.stage
				.registered::<crate::view::sqlite::SqliteView>(id)
				.and_then(|v| v.schema.table(table).map(Table::rowid_columns))
				.and_then(|c| c.into_iter().next())
				.unwrap_or_else(|| String::from("_rowid_"));
			old.map(|old| (table.clone(), old, rowid, data_flag))
		},
		_ => None,
	};
	let Some((table, column, rowid, data_flag)) = check else {
		update(app, id, move |d| {
			d.model.set_flag(i, flag, on);
			Ok(())
		});
		return;
	};
	let op = Op::DataCheck { table, column, rowid, flag: data_flag };
	super::query(app, id, op, move |app: &mut Tern, id: u64, reply| {
		let verdict = match reply {
			Reply::Table(TableReply::Checked(verdict)) => verdict,
			other => Err(tr!(
				"sqlite.dialogs_edit_table.unexpected_reply_other",
				other = format!("{:?}", other)
			)),
		};
		update(app, id, move |d| {
			verdict?;
			d.model.set_flag(i, flag, on);
			Ok(())
		});
	});
}

/// Add field: `Field<N>` of the settings' default type, selected, its
/// name ready to type.
fn add_field(app: &mut Tern, id: u64) {
	update(app, id, |d| {
		let ty = d.default_type.clone();
		let i = d.model.add_field(&ty);
		d.selected = Some(i);
		d.tab = Tab::Fields;
		d.focus_seq += 1;
		d.focus_field_name = Some((i, d.focus_seq));
		Ok(())
	});
}

/// Remove field: for an existing table asks first (its data goes).
fn ask_remove(app: &mut Tern, id: u64) {
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	let Some(i) = d.selected.filter(|&i| i < d.model.table.fields.len()) else {
		return;
	};
	let name = d.model.table.fields[i].name.clone();
	if d.model.new {
		remove_field(app, id, i);
		return;
	}
	super::ask_message(
		app,
		id,
		MessageBox {
			kind:     stencil_window::system::MessageKind::Warning,
			title:    Some(tr!("sqlite.dialogs_edit_table.remove_field").into_owned()),
			message:  tr!(
				"sqlite.dialogs_edit_table.are_you_sure_you_want_to_delete",
				name = stencil_i18n::Arg::display(&(name))
			),
			detail:   Some(
				tr!("sqlite.dialogs_edit_table.all_data_currently_stored_in_this_field").into_owned(),
			),
			buttons:  vec![
				tr!("sqlite.dialogs_edit_table.delete").into_owned(),
				tr!("sqlite.dialogs_edit_table.cancel").into_owned(),
			],
			default:  1,
			cancel:   Some(1),
			checkbox: None,
		},
		super::Asked::Table(Asked::RemoveField(i, name)),
	);
}

/// Removes field `i`.
fn remove_field(app: &mut Tern, id: u64, i: usize) {
	update(app, id, |d| {
		d.model.remove_field(i);
		let n = d.model.table.fields.len();
		d.selected = (n > 0).then(|| i.min(n - 1));
		Ok(())
	});
}

/// Moves the selected field.
fn move_selected(app: &mut Tern, id: u64, to: Move) {
	update(app, id, |d| {
		if let Some(i) = d.selected {
			d.selected = Some(d.model.move_field(i, to));
		}
		Ok(())
	});
}

/// Adds a primary key (`pk`) or unique key.
fn add_key(app: &mut Tern, id: u64, pk: bool) {
	update(app, id, |d| {
		d.model.add_key(pk)?;
		d.chosen[0] = Some(d.model.of_kind(0).len() - 1);
		Ok(())
	});
}

/// Adds a foreign key.
fn add_fk(app: &mut Tern, id: u64) {
	update(app, id, |d| {
		d.model.add_fk();
		d.chosen[1] = Some(d.model.of_kind(1).len() - 1);
		Ok(())
	});
}

/// Adds a check.
fn add_check(app: &mut Tern, id: u64) {
	update(app, id, |d| {
		d.model.add_check();
		d.chosen[2] = Some(d.model.of_kind(2).len() - 1);
		Ok(())
	});
}

/// Removes the chosen row of constraint list `kind`.
fn remove_chosen(app: &mut Tern, id: u64, kind: usize) {
	update(app, id, |d| {
		let rows = d.model.of_kind(kind);
		if let Some(&ci) = d.chosen[kind].and_then(|r| rows.get(r)) {
			d.model.remove_constraint(ci);
			let left = rows.len() - 1;
			d.chosen[kind] = d.chosen[kind].filter(|_| left > 0).map(|r| r.min(left - 1));
		}
		Ok(())
	});
}

/// Opens the column picker for `target` under `anchor`.
fn open_columns(app: &mut Tern, id: u64, target: Target, anchor: NodeId) {
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	let Target::Columns(ci) = target else {
		return;
	};
	let all: Vec<String> = d
		.model
		.table
		.fields
		.iter()
		.map(|f| f.name.clone())
		.collect();
	let selected: Vec<String> = d
		.model
		.table
		.constraints
		.get(ci)
		.map_or_default(|c| c.columns().into_iter().map(str::to_owned).collect());
	let card = d.handle.card;
	select_items::open_items(app, id, card, anchor, all, selected, target);
}

/// The tables the foreign key editor offers: the edited table (as it is
/// now) first, then the schema's others.
fn editor_tables(d: &EditTable) -> Vec<(String, Vec<String>)> {
	let mut tables = vec![(
		d.model.table.name.clone(),
		d.model
			.table
			.fields
			.iter()
			.map(|f| f.name.clone())
			.collect(),
	)];
	tables.extend(
		d.tables
			.iter()
			.filter(|(t, _)| *t != d.model.table.name)
			.cloned(),
	);
	tables
}

/// A foreign key's table, column and clauses for the editor.
fn current_of(fk: Option<&ForeignKey>) -> (String, String, String) {
	fk.map_or_default(|fk| {
		(fk.table.clone(), fk.target_columns.first().cloned().unwrap_or_default(), fk.clauses.clone())
	})
}

/// Opens the foreign key editor for field `i`.
fn open_field_fk(app: &mut Tern, id: u64, i: usize, anchor: NodeId) {
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	let Some(f) = d.model.table.fields.get(i) else {
		return;
	};
	let current = current_of(d.model.table.foreign_key_for(&f.name));
	let (card, tables) = (d.handle.card, editor_tables(d));
	select_items::open_fk(app, id, card, anchor, tables, current, Target::FieldFk(i));
}

/// Opens the foreign key editor for foreign key constraint `ci`.
fn open_fk_target(app: &mut Tern, id: u64, ci: usize, anchor: NodeId) {
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	let fk = match d.model.table.constraints.get(ci) {
		Some(Constraint::ForeignKey(fk)) => Some(fk),
		_ => None,
	};
	let current = current_of(fk);
	let (card, tables) = (d.handle.card, editor_tables(d));
	select_items::open_fk(app, id, card, anchor, tables, current, Target::FkRef(ci));
}

/// A popover's result.
pub(super) fn picked(app: &mut Tern, id: u64, target: Target, picked: Picked) {
	update(app, id, move |d| {
		match (target, picked) {
			(Target::Columns(ci), Picked::Columns(columns)) => d.model.set_columns(ci, &columns),
			(Target::FieldFk(i), Picked::Fk(key)) => d.model.set_field_fk(i, key),
			(Target::FkRef(ci), Picked::Fk(key)) => {
				d.model.set_fk_target(ci, key);
				d.chosen[1] = None;
			},
			_ => {},
		}
		Ok(())
	});
}

// Accept and cancel.

/// Save / Create: creates the table, or rebuilds it with the tracking.
pub(super) fn accept(app: &mut Tern, id: u64) {
	super::close_popover(app, id);
	let Some(d) = super::get::<EditTable>(app, id) else {
		return;
	};
	if !d.model.valid() {
		let text = if d.model.table.name.trim().is_empty() {
			tr!("sqlite.dialogs_edit_table.needs_name")
		} else {
			tr!("sqlite.dialogs_edit_table.needs_fields")
		};
		notify(app, id, Some(String::from(text)));
		return;
	}
	let model = &d.model;
	let name = ObjectId::new(model.schema.clone(), model.table.name.clone());
	let commit = TableCommit {
		original:   d.original.clone(),
		create:     model.sql(),
		schema:     model.schema.clone(),
		table:      model.table.clone(),
		tracking:   model.tracking(),
		fk_restore: d.fk_restore,
	};
	let handle = d.handle;
	handle.set_busy(&mut app.ui, true);
	handle.set_error(&mut app.ui, None);
	let op = Op::TableCommit(Box::new(commit));
	super::query(app, id, op, move |app: &mut Tern, id: u64, reply| {
		let (result, warning) = match reply {
			Reply::Table(TableReply::Committed { result, warning }) => (result, warning),
			other => (
				Err(tr!(
					"sqlite.dialogs_edit_table.unexpected_reply_other",
					other = format!("{:?}", other)
				)),
				None,
			),
		};
		match result {
			Ok(altered) => {
				super::close(app, id);
				let (title, detail) = match &altered {
					None => (tr!("sqlite.dialogs_edit_table.created_table"), name.to_string()),
					Some(_) => (tr!("sqlite.dialogs_edit_table.modified_table"), name.to_string()),
				};
				stencil_kit::toast_level(&mut app.ui, ToastLevel::Success, &title, &detail);
				if let Some(text) = altered.as_ref().and_then(Altered::message) {
					notice_box(app, id, MessageKind::Warning, &text);
				}
				if let Some(text) = warning {
					notice_box(app, id, MessageKind::Warning, &text);
				}
				super::refresh(app, id);
			},
			Err(message) => super::error(app, id, Some(&message)),
		}
	});
}

/// Shows `text` in a native message box (DB4S's warnings after the
/// dialog).
fn notice_box(app: &mut Tern, id: u64, kind: stencil_window::system::MessageKind, text: &str) {
	super::ask_message(
		app,
		id,
		MessageBox {
			kind,
			title: Some(tr!("sqlite.dialogs_edit_table.edit_table").into_owned()),
			message: text.to_owned(),
			detail: None,
			buttons: vec![tr!("sqlite.dialogs_edit_table.ok").into_owned()],
			default: 0,
			cancel: Some(0),
			checkbox: None,
		},
		super::Asked::Table(Asked::Notice),
	);
}

/// Cancel: back to the savepoint the dialog set (and DB4S's foreign key
/// check when it turned them off).
pub(super) fn cancelled(app: &mut Tern, id: u64, d: &EditTable) {
	let op = Op::TableCancel {
		savepoint:  d.savepoint.clone(),
		schema:     d.model.schema.clone(),
		fk_restore: d.fk_restore,
	};
	super::query(app, id, op, |app: &mut Tern, id: u64, reply| {
		let warning = match reply {
			Reply::Table(TableReply::Cancelled(warning)) => warning,
			other => Some(tr!(
				"sqlite.dialogs_edit_table.unexpected_reply_other",
				other = format!("{:?}", other)
			)),
		};
		if let Some(text) = warning {
			notice_box(app, id, MessageKind::Warning, &text);
		}
		super::refresh(app, id);
	});
}

/// A native question Edit Table asked, answered.
pub(super) fn answer(app: &mut Tern, id: u64, asked: Asked, result: &DialogResult) {
	let DialogResult::Message { button, .. } = result else {
		return;
	};
	match asked {
		Asked::SaveFirst(table) if *button == 0 => prepare(app, id, Some(table), true),
		Asked::RemoveField(i, name) if *button == 0 => {
			let same = super::get::<EditTable>(app, id)
				.is_some_and(|d| d.model.table.fields.get(i).is_some_and(|f| f.name == name));
			if same {
				remove_field(app, id, i);
			}
		},
		_ => {},
	}
}

/// The dialog's `state`.
pub(super) fn state(d: &EditTable) -> serde_json::Value {
	let t = &d.model.table;
	serde_json::json!({
		"table": d.original.as_ref().map(ToString::to_string),
		"new": d.model.new,
		"name": t.name,
		"schema": d.model.schema,
		"without_rowid": t.without_rowid,
		"strict": t.strict,
		"conflict": t.primary_key().and_then(|pk| pk.conflict).map(Conflict::as_str),
		"tab": if d.tab == Tab::Constraints { "constraints" } else { "fields" },
		"selected": d.selected,
		"fields": t.fields.iter().enumerate().map(|(i, f)| serde_json::json!({
			"name": f.name,
			"type": f.ty,
			"not_null": d.model.flag(i, Flag::NotNull),
			"pk": d.model.flag(i, Flag::PrimaryKey),
			"ai": d.model.flag(i, Flag::AutoIncrement),
			"unique": d.model.flag(i, Flag::Unique),
			"default": f.default_value(),
			"check": f.check_expr(),
			"collation": f.collation(),
			"fk": t.foreign_key_for(&f.name).map(ForeignKey::target_sql),
		})).collect::<Vec<_>>(),
		"constraints": t.constraints.iter().map(Constraint::sql).collect::<Vec<_>>(),
		"track": d.model.tracking().iter().map(|t| serde_json::json!([t.old, t.new])).collect::<Vec<_>>(),
		"notice": d.notice,
		"valid": d.model.valid(),
		"sql": d.model.sql(),
		"fk_restore": d.fk_restore,
	})
}

/// Column names as one comma-separated word (`a,b`); empty names are left
/// out.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Columns(Vec<String>);

#[cfg(native)]
impl FromStr for Columns {
	type Err = Infallible;

	fn from_str(word: &str) -> Result<Self, Infallible> {
		Ok(Self(
			word
				.split(',')
				.filter(|c| !c.is_empty())
				.map(str::to_owned)
				.collect(),
		))
	}
}

#[cfg(native)]
impl fmt::Display for Columns {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0.join(","))
	}
}

#[cfg(native)]
impl Arg for Columns {}

/// A foreign key's target as world words name it.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum FkTarget {
	/// No foreign key.
	#[op("none")]
	None,
	/// A table (its primary key).
	#[op("{table}")]
	Table(String),
	/// A table's column, then clauses (`ON DELETE CASCADE`).
	#[op("{table} {column} {clauses...}")]
	Column {
		/// The table.
		table:   String,
		/// Its column.
		column:  String,
		/// The clauses after it (the rest of the line).
		clauses: String,
	},
}

#[cfg(native)]
impl FkTarget {
	/// The table, column and clauses it names, or none.
	fn key(self) -> Option<(String, String, String)> {
		match self {
			Self::None => None,
			Self::Table(table) => Some((table, String::new(), String::new())),
			Self::Column { table, column, clauses } => Some((table, column, clauses)),
		}
	}
}

/// A primary key's `ON CONFLICT` action as world words name it.
#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
enum Resolution {
	/// None given.
	#[op("none")]
	None,
	/// `ROLLBACK`.
	#[op("rollback")]
	Rollback,
	/// `ABORT`.
	#[op("abort")]
	Abort,
	/// `FAIL`.
	#[op("fail")]
	Fail,
	/// `IGNORE`.
	#[op("ignore")]
	Ignore,
	/// `REPLACE`.
	#[op("replace")]
	Replace,
}

#[cfg(native)]
impl Resolution {
	/// The action it names.
	const fn conflict(self) -> Option<Conflict> {
		match self {
			Self::None => None,
			Self::Rollback => Some(Conflict::Rollback),
			Self::Abort => Some(Conflict::Abort),
			Self::Fail => Some(Conflict::Fail),
			Self::Ignore => Some(Conflict::Ignore),
			Self::Replace => Some(Conflict::Replace),
		}
	}
}

/// The dialog's world words: the words after `sqlite dialogs` while it is
/// open. Fields, keys, foreign keys and checks are numbered from 1, each in
/// its own list.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
enum Verb {
	/// Names the table (the rest of the line).
	#[op("name {name...}")]
	Name(String),
	/// Picks the schema the table goes into.
	#[op("schema {schema}")]
	Schema(String),
	/// Turns WITHOUT ROWID on or off.
	#[op("without-rowid {on}")]
	WithoutRowid(OnOff),
	/// Turns STRICT on or off.
	#[op("strict {on}")]
	Strict(OnOff),
	/// Sets the primary key's `ON CONFLICT` action.
	#[op("conflict {action}")]
	Conflict(Resolution),
	/// Shows a tab.
	#[op("tab {tab}")]
	Tab(Tab),
	/// Adds a field.
	#[op("add-field")]
	AddField,
	/// Removes a field.
	#[op("remove-field {row}")]
	RemoveField(NonZero<usize>),
	/// Moves a field.
	#[op("move-field {row} {to}")]
	MoveField(NonZero<usize>, Move),
	/// Selects a field.
	#[op("select {row}")]
	Select(NonZero<usize>),
	/// Turns a field's checkbox on or off.
	#[op("field {row} {flag} {on}")]
	FieldFlag(NonZero<usize>, Flag, OnOff),
	/// Sets a field's foreign key (the rest of the line).
	#[op("field {row} fk {target...}")]
	FieldFk(NonZero<usize>, FkTarget),
	/// Types a field's text column (the rest of the line).
	#[op("field {row} {column} {value...}")]
	FieldText(NonZero<usize>, Text, String),
	/// Adds a primary key.
	#[op("add-pk")]
	AddPk,
	/// Adds a unique key.
	#[op("add-unique")]
	AddUnique,
	/// Adds a foreign key.
	#[op("add-fk")]
	AddFk,
	/// Adds a check.
	#[op("add-check")]
	AddCheck,
	/// Sets a key's columns.
	#[op("key {row} columns {columns}")]
	KeyColumns(NonZero<usize>, Columns),
	/// Makes a key the primary key.
	#[op("key {row} kind pk")]
	KeyPk(NonZero<usize>),
	/// Makes a key a unique key.
	#[op("key {row} kind unique")]
	KeyUnique(NonZero<usize>),
	/// Names a key (the rest of the line).
	#[op("key {row} name {name...}")]
	KeyName(NonZero<usize>, String),
	/// Removes a key.
	#[op("remove-key {row}")]
	RemoveKey(NonZero<usize>),
	/// Sets a foreign key's columns.
	#[op("fk {row} columns {columns}")]
	FkColumns(NonZero<usize>, Columns),
	/// Sets what a foreign key references (the rest of the line).
	#[op("fk {row} references {target...}")]
	FkReferences(NonZero<usize>, FkTarget),
	/// Names a foreign key (the rest of the line).
	#[op("fk {row} name {name...}")]
	FkName(NonZero<usize>, String),
	/// Removes a foreign key.
	#[op("remove-fk {row}")]
	RemoveFk(NonZero<usize>),
	/// Sets a check's expression (the rest of the line).
	#[op("check {row} expr {expr...}")]
	CheckExpr(NonZero<usize>, String),
	/// Names a check (the rest of the line).
	#[op("check {row} name {name...}")]
	CheckName(NonZero<usize>, String),
	/// Removes a check.
	#[op("remove-check {row}")]
	RemoveCheck(NonZero<usize>),
	/// Opens a key's column picker.
	#[op("popover key {row}")]
	PopoverKey(NonZero<usize>),
	/// Opens a foreign key's column picker.
	#[op("popover fk-columns {row}")]
	PopoverFkColumns(NonZero<usize>),
	/// Opens a foreign key's target editor.
	#[op("popover fk {row}")]
	PopoverFk(NonZero<usize>),
	/// Opens a field's foreign key editor.
	#[op("popover field-fk {row}")]
	PopoverFieldFk(NonZero<usize>),
	/// Applies the open column picker with these columns checked.
	#[op("columns {columns}")]
	Columns(Columns),
}

/// A `sqlite dialogs …` command while Edit Table is open.
#[cfg(native)]
pub(super) fn command(app: &mut Tern, id: u64, words: &Words) -> Result<(), String> {
	let verb: Verb = words.read()?;
	let d = super::get::<EditTable>(app, id)
		.ok_or_else(|| tr!("sqlite.dialogs_edit_table.edit_table_isn_t_open").into_owned())?;
	let fields = d.model.table.fields.len();
	let kinds = [d.model.of_kind(0), d.model.of_kind(1), d.model.of_kind(2)];
	let card = d.handle.card;
	let schemata = d.schemata.clone();
	let field = |n| super::row(n, fields);
	// Row `n` of list `kind` (0 keys, 1 foreign keys, 2 checks), and the
	// constraint it shows.
	let row = |kind: usize, n| super::row(n, kinds[kind].len());
	let nth = |kind: usize, n| row(kind, n).map(|r| kinds[kind][r]);
	let name_constraint = |app: &mut Tern, ci: usize, name: String| {
		update(app, id, move |d| {
			d.model.set_constraint_name(ci, &name);
			Ok(())
		});
	};
	let remove = |app: &mut Tern, kind: usize, n| -> Result<(), String> {
		let r = row(kind, n)?;
		super::with::<EditTable, _>(app, id, |_, d| d.chosen[kind] = Some(r));
		remove_chosen(app, id, kind);
		Ok(())
	};
	let pick_columns = |app: &mut Tern, kind: usize, n| -> Result<(), String> {
		let ci = nth(kind, n)?;
		let key = format!("{}{}.cols", if kind == 0 { "k" } else { "fk" }, row(kind, n)?);
		let anchor = find_key(&app.ui, card, &key)
			.ok_or_else(|| tr!("sqlite.dialogs_edit_table.that_row_isn_t_shown").into_owned())?;
		open_columns(app, id, Target::Columns(ci), anchor);
		Ok(())
	};
	match verb {
		Verb::Name(name) => set_table_name(app, id, &name),
		Verb::Schema(s) => {
			if !schemata.contains(&s) {
				return Err(tr!(
					"sqlite.dialogs_edit_table.no_schema_is_called_s",
					s = stencil_i18n::Arg::display(&(s))
				));
			}
			update(app, id, move |d| {
				d.model.schema = s;
				Ok(())
			});
		},
		Verb::WithoutRowid(on) => update(app, id, move |d| d.model.set_without_rowid(on.on())),
		Verb::Strict(on) => update(app, id, move |d| {
			d.model.set_strict(on.on());
			Ok(())
		}),
		Verb::Conflict(action) => {
			let c = action.conflict();
			update(app, id, move |d| d.model.set_conflict(c));
		},
		Verb::Tab(tab) => set_tab(app, id, tab),
		Verb::AddField => add_field(app, id),
		Verb::RemoveField(n) => remove_field(app, id, field(n)?),
		Verb::MoveField(n, to) => {
			let i = field(n)?;
			update(app, id, move |d| {
				d.selected = Some(d.model.move_field(i, to));
				Ok(())
			});
		},
		Verb::Select(n) => select_quiet(app, id, field(n)?),
		Verb::FieldFlag(n, flag, on) => set_flag(app, id, field(n)?, flag, on.on()),
		Verb::FieldFk(n, target) => {
			picked(app, id, Target::FieldFk(field(n)?), Picked::Fk(target.key()));
		},
		Verb::FieldText(n, text, value) => {
			let i = field(n)?;
			let mut failed = None;
			super::with::<EditTable, _>(app, id, |ui, d| {
				match d.model.set_text(i, text, &value) {
					Ok(_) => d.notice = None,
					Err(e) => {
						d.notice = Some(e.clone());
						failed = Some(e);
					},
				}
				render(ui, id, d);
			});
			app.render();
			if let Some(e) = failed {
				return Err(e);
			}
		},
		Verb::AddPk => add_key(app, id, true),
		Verb::AddUnique => add_key(app, id, false),
		Verb::AddFk => add_fk(app, id),
		Verb::AddCheck => add_check(app, id),
		Verb::KeyColumns(n, columns) => {
			picked(app, id, Target::Columns(nth(0, n)?), Picked::Columns(columns.0));
		},
		Verb::KeyPk(n) => {
			let ci = nth(0, n)?;
			update(app, id, move |d| d.model.set_key_kind(ci, true));
		},
		Verb::KeyUnique(n) => {
			let ci = nth(0, n)?;
			update(app, id, move |d| d.model.set_key_kind(ci, false));
		},
		Verb::KeyName(n, name) => name_constraint(app, nth(0, n)?, name),
		Verb::FkName(n, name) => name_constraint(app, nth(1, n)?, name),
		Verb::CheckName(n, name) => name_constraint(app, nth(2, n)?, name),
		Verb::FkColumns(n, columns) => {
			picked(app, id, Target::Columns(nth(1, n)?), Picked::Columns(columns.0));
		},
		Verb::FkReferences(n, target) => {
			picked(app, id, Target::FkRef(nth(1, n)?), Picked::Fk(target.key()));
		},
		Verb::CheckExpr(n, expr) => {
			let ci = nth(2, n)?;
			update(app, id, move |d| {
				d.model.set_check_expr(ci, &expr);
				Ok(())
			});
		},
		Verb::RemoveKey(n) => remove(app, 0, n)?,
		Verb::RemoveFk(n) => remove(app, 1, n)?,
		Verb::RemoveCheck(n) => remove(app, 2, n)?,
		Verb::PopoverKey(n) => pick_columns(app, 0, n)?,
		Verb::PopoverFkColumns(n) => pick_columns(app, 1, n)?,
		Verb::PopoverFk(n) => {
			let ci = nth(1, n)?;
			let key = format!("fk{}.ref", row(1, n)?);
			let anchor = find_key(&app.ui, card, &key)
				.ok_or_else(|| tr!("sqlite.dialogs_edit_table.that_row_isn_t_shown").into_owned())?;
			open_fk_target(app, id, ci, anchor);
		},
		Verb::PopoverFieldFk(n) => {
			let i = field(n)?;
			let anchor = find_key(&app.ui, card, &format!("f{i}.fk"))
				.ok_or_else(|| tr!("sqlite.dialogs_edit_table.that_row_isn_t_shown").into_owned())?;
			open_field_fk(app, id, i, anchor);
		},
		Verb::Columns(columns) => {
			if !select_items::apply_columns(app, id, columns.0) {
				return Err(tr!("sqlite.dialogs_edit_table.no_column_picker_is_open").into_owned());
			}
		},
	}
	Ok(())
}

/// The node marked `data-k=key` under `root`.
#[cfg(native)]
fn find_key(ui: &Document, root: NodeId, key: &str) -> Option<NodeId> {
	let mut stack = vec![root];
	while let Some(n) = stack.pop() {
		if data_key(ui, n).as_deref() == Some(key) {
			return Some(n);
		}
		stack.extend(ui.children(n).iter().copied());
	}
	None
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{
		alter::Track,
		parse,
		schema::{Conflict, Constraint},
	};

	use super::{Flag, Model, Move, Text, Verb, default_shown, default_stored, strict_type};

	/// A model of `sql` as an existing table in `main`.
	fn existing(sql: &str) -> Model {
		Model::new(parse::table(sql), "main", false, None)
	}

	#[test]
	fn world_words_read_back_as_they_spell() {
		for line in [
			"field 4 name release_date",
			"field 2 nn on",
			"field 2 default untitled",
			"field 3 fk artists id ON DELETE CASCADE",
			"key 2 columns artist_id,title",
			"check 1 expr \"length(title) > 0\"",
			"popover field-fk 2",
			"move-field 1 top",
			"conflict replace",
			"tab constraints",
		] {
			let verb: Verb = line.parse().unwrap_or_else(|e| panic!("{line}: {e}"));
			assert_eq!(verb.to_string().parse(), Ok(verb), "{line}");
		}
		assert!(matches!("field 2 nn on".parse::<Verb>(), Ok(Verb::FieldFlag(_, Flag::NotNull, _))));
		assert!(matches!("field 2 name x".parse::<Verb>(), Ok(Verb::FieldText(_, Text::Name, _))));
		assert!("field 0 nn on".parse::<Verb>().is_err());
	}

	#[test]
	fn defaults_get_quotes_unless_they_are_numbers_keywords_quoted_or_expressions() {
		assert_eq!(default_stored("abc"), "'abc'");
		assert_eq!(default_stored("it's"), "'it''s'");
		assert_eq!(default_stored("42"), "42");
		assert_eq!(default_stored("-1.5e3"), "-1.5e3");
		assert_eq!(default_stored("CURRENT_TIMESTAMP"), "CURRENT_TIMESTAMP");
		assert_eq!(default_stored("null"), "null");
		assert_eq!(default_stored("'x'"), "'x'");
		assert_eq!(default_stored("\"x\""), "\"x\"");
		assert_eq!(default_stored("=(date('now'))"), "(date('now'))");
		assert_eq!(default_stored("(1 + 2)"), "(1 + 2)");
		assert_eq!(default_stored(""), "");
		assert_eq!(default_shown("(date('now'))"), "=(date('now'))");
		assert_eq!(default_shown("'x'"), "'x'");
	}

	#[test]
	fn strict_keeps_allowed_types_and_turns_others_into_any() {
		assert_eq!(strict_type("integer"), "INTEGER");
		assert_eq!(strict_type("VARCHAR(10)"), "ANY");
		let mut m = existing("CREATE TABLE t (a varchar(3), b int, c NUMERIC)");
		m.set_strict(true);
		let types: Vec<&str> = m.table.fields.iter().map(|f| f.ty.as_str()).collect();
		assert_eq!(types, ["ANY", "INT", "ANY"]);
		assert!(m.sql().ends_with(") STRICT;"), "{}", m.sql());
	}

	#[test]
	fn renames_track_old_columns_and_reject_duplicates() {
		let mut m = existing("CREATE TABLE t (a INTEGER PRIMARY KEY, b TEXT, UNIQUE(b))");
		assert!(m.rename_field(1, "A").is_err(), "case-insensitive duplicate");
		m.rename_field(1, "c").unwrap();
		m.rename_field(1, "d").unwrap();
		let added = m.add_field("TEXT");
		m.rename_field(added, "e").unwrap();
		m.remove_field(0);
		assert_eq!(m.tracking(), vec![
			Track::dropped("a"),
			Track::rename("b", "d"),
			Track::added("e")
		]);
		assert!(m.sql().contains("UNIQUE(\"d\")"), "{}", m.sql());
	}

	#[test]
	fn renaming_a_column_another_table_references_is_refused() {
		let mut m = existing("CREATE TABLE p (id INTEGER PRIMARY KEY, name TEXT)");
		m.referenced = vec![(String::from("c"), vec![String::from("pid")])];
		let refused = m.rename_field(0, "pid2").unwrap_err();
		assert!(refused.contains("table c"), "{refused}");
		// DB4S checks the referencing key's own columns too.
		m.referenced = vec![(String::from("c"), vec![String::from("name")])];
		assert!(m.rename_field(1, "title").is_err());
	}

	#[test]
	fn autoincrement_makes_the_only_integer_key_and_pk_clears_it() {
		let mut m = existing("CREATE TABLE t (a TEXT, b TEXT, PRIMARY KEY(a, b))");
		m.set_flag(1, Flag::AutoIncrement, true);
		assert_eq!(m.table.fields[1].ty, "INTEGER");
		assert!(
			m.flag(1, Flag::AutoIncrement)
				&& m.flag(1, Flag::PrimaryKey)
				&& !m.flag(0, Flag::PrimaryKey)
		);
		assert!(m.set_without_rowid(true).is_err(), "WITHOUT ROWID refuses AUTOINCREMENT");
		m.set_flag(0, Flag::PrimaryKey, true);
		assert!(!m.flag(1, Flag::AutoIncrement));
		m.set_without_rowid(true).unwrap();
		m.set_flag(0, Flag::PrimaryKey, false);
		m.set_flag(1, Flag::PrimaryKey, false);
		assert!(m.table.primary_key().is_none());
		assert!(m.set_conflict(Some(Conflict::Replace)).is_err());
	}

	#[test]
	fn one_primary_key_and_numbered_checks() {
		let mut m = existing("CREATE TABLE t (a INTEGER PRIMARY KEY, b TEXT)");
		assert!(m.add_key(true).is_err());
		let u = m.add_key(false).unwrap();
		m.set_columns(u, &[String::from("b")]);
		assert!(m.set_key_kind(u, true).is_err());
		let c1 = m.add_check();
		m.set_check_expr(c1, "b <> ''");
		m.add_check();
		let names: Vec<&str> = m.table.checks().map(|c| c.name.as_str()).collect();
		assert_eq!(names, ["Check1", "Check2"]);
		assert!(m.sql().contains("CONSTRAINT \"Check1\" CHECK(b <> '')"), "{}", m.sql());
	}

	#[test]
	fn field_foreign_keys_follow_the_editor_and_table_renames() {
		let mut m = Model::new(
			parse::table("CREATE TABLE t (id INTEGER PRIMARY KEY, parent INTEGER)"),
			"main",
			true,
			None,
		);
		m.set_field_fk(
			1,
			Some((String::from("t"), String::from("id"), String::from("ON DELETE CASCADE"))),
		);
		m.set_name("node");
		let fk = m.table.foreign_key_for("parent").unwrap();
		assert_eq!(fk.target_sql(), "\"node\"(\"id\") ON DELETE CASCADE");
		m.set_field_fk(1, None);
		assert!(
			!m.table
				.constraints
				.iter()
				.any(|c| matches!(c, Constraint::ForeignKey(_)))
		);
	}

	#[test]
	fn new_fields_take_the_first_free_number_and_move() {
		let mut m = Model::new(parse::table("CREATE TABLE t (Field1 TEXT)"), "main", true, None);
		let i = m.add_field("INTEGER");
		assert_eq!(m.table.fields[i].name, "Field2");
		assert_eq!(m.move_field(i, Move::Top), 0);
		assert_eq!(m.table.fields[0].name, "Field2");
		assert!(m.tracking().is_empty(), "new tables don't track");
		assert_eq!(m.set_text(0, Text::Default, "=(1+1)").unwrap(), "=(1+1)");
		assert_eq!(m.table.fields[0].default_value(), Some("(1+1)"));
	}
}
