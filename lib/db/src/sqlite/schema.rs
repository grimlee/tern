//! The database schema: tables, fields, constraints, indices, views, triggers.
//!
//! Every object keeps the `CREATE` statement SQLite stored for it
//! ([`Table::original_sql`]), what [`crate::sqlite::parse`] understood of it,
//! and generates its statement back ([`Table::sql`], [`Index::sql`]) the way
//! DB4S lays it out, so a table edited in the Edit Table dialog is rebuilt
//! from [`Table::sql`].
//!
//! Column-level `PRIMARY KEY` and `REFERENCES` constraints are lifted to
//! table constraints when parsed, as DB4S does: a table has one list of
//! [`Constraint`]s, and a [`Field`] keeps only what belongs to the column
//! alone (`NOT NULL`, `DEFAULT`, `CHECK`, `UNIQUE`, `COLLATE`,
//! `GENERATED`).
//!
//! [`Schema`] holds the objects of every attached database. The connection
//! fills it from `sqlite_master` ([`Schema::insert`]) and from `PRAGMA
//! table_info` where the statement alone does not tell the columns
//! ([`Schema::fill_columns`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::sqlite::{ObjectId, ident::quote};

/// The types the Edit Table dialog offers for columns of ordinary tables.
pub const DATATYPES: [&str; 5] = ["INTEGER", "TEXT", "BLOB", "REAL", "NUMERIC"];

/// The types the Edit Table dialog offers for columns of `STRICT` tables
/// (the only ones SQLite accepts there).
pub const DATATYPES_STRICT: [&str; 6] = ["INT", "INTEGER", "TEXT", "BLOB", "REAL", "ANY"];

/// Whether generated `CREATE` statements say `IF NOT EXISTS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Create {
	/// `CREATE TABLE "t" …`.
	#[default]
	Plain,
	/// `CREATE TABLE IF NOT EXISTS "t" …` (SQL dumps may ask for it).
	IfNotExists,
}

impl Create {
	const fn clause(self) -> &'static str {
		match self {
			Self::Plain => "",
			Self::IfNotExists => "IF NOT EXISTS ",
		}
	}
}

/// What SQLite does when a constraint fails (`ON CONFLICT …`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Conflict {
	/// `ROLLBACK`.
	Rollback,
	/// `ABORT` (SQLite's default).
	Abort,
	/// `FAIL`.
	Fail,
	/// `IGNORE`.
	Ignore,
	/// `REPLACE`.
	Replace,
}

impl Conflict {
	/// Every action, in the order the Edit Table dialog lists them.
	pub const ALL: [Self; 5] =
		[Self::Rollback, Self::Abort, Self::Fail, Self::Ignore, Self::Replace];

	/// The keyword.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Rollback => "ROLLBACK",
			Self::Abort => "ABORT",
			Self::Fail => "FAIL",
			Self::Ignore => "IGNORE",
			Self::Replace => "REPLACE",
		}
	}

	/// The action a keyword names, case-insensitively.
	pub fn parse(word: &str) -> Option<Self> {
		Self::ALL
			.into_iter()
			.find(|c| c.as_str().eq_ignore_ascii_case(word))
	}
}

/// ` ON CONFLICT X` when there is an action.
fn conflict_sql(conflict: Option<Conflict>) -> String {
	conflict.map_or_default(|c| format!(" ON CONFLICT {}", c.as_str()))
}

/// `CONSTRAINT "name" ` when the constraint is named.
fn name_sql(name: &str) -> String {
	if name.is_empty() {
		String::new()
	} else {
		format!("CONSTRAINT {} ", quote(name))
	}
}

/// A name as written after `COLLATE` or `USING`: bare when it is a plain
/// identifier (as DB4S writes it), quoted otherwise.
fn bare_name(name: &str) -> String {
	let plain = name
		.bytes()
		.next()
		.is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
		&& name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
	if plain { name.to_owned() } else { quote(name) }
}

/// A sort direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Order {
	/// `ASC`.
	Asc,
	/// `DESC`.
	Desc,
}

impl Order {
	/// The keyword.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Asc => "ASC",
			Self::Desc => "DESC",
		}
	}
}

/// How a generated column is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Storage {
	/// Computed when read (SQLite's default).
	#[default]
	Virtual,
	/// Computed when written and stored.
	Stored,
}

impl Storage {
	/// The keyword.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Virtual => "VIRTUAL",
			Self::Stored => "STORED",
		}
	}
}

/// A column's `NOT NULL` constraint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NotNull {
	/// The constraint's name (`CONSTRAINT name`), empty when unnamed.
	pub name:     String,
	/// Its `ON CONFLICT` action.
	pub conflict: Option<Conflict>,
}

impl NotNull {
	/// The constraint as SQL: `NOT NULL ON CONFLICT IGNORE`.
	pub fn sql(&self) -> String {
		format!("{}NOT NULL{}", name_sql(&self.name), conflict_sql(self.conflict))
	}
}

/// A column's own `UNIQUE` constraint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Unique {
	/// The constraint's name, empty when unnamed.
	pub name:     String,
	/// Its `ON CONFLICT` action.
	pub conflict: Option<Conflict>,
}

impl Unique {
	/// The constraint as SQL: `UNIQUE ON CONFLICT REPLACE`.
	pub fn sql(&self) -> String {
		format!("{}UNIQUE{}", name_sql(&self.name), conflict_sql(self.conflict))
	}
}

/// A column's `DEFAULT` value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DefaultValue {
	/// The constraint's name, empty when unnamed.
	pub name:  String,
	/// The value as SQL text: `-1`, `'x'`, `(1 + 2)`, `CURRENT_TIMESTAMP`.
	pub value: String,
}

impl DefaultValue {
	/// The constraint as SQL: `DEFAULT 'x'`.
	pub fn sql(&self) -> String {
		format!("{}DEFAULT {}", name_sql(&self.name), self.value)
	}
}

/// A `CHECK` constraint, on a column or the table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Check {
	/// The constraint's name, empty when unnamed.
	pub name: String,
	/// The checked expression as written, without its parentheses.
	pub expr: String,
}

impl Check {
	/// The constraint as SQL: `CHECK(a > 0)`.
	pub fn sql(&self) -> String {
		format!("{}CHECK({})", name_sql(&self.name), self.expr)
	}
}

/// A column's `COLLATE` constraint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Collate {
	/// The constraint's name, empty when unnamed.
	pub name:      String,
	/// The collation: `NOCASE`, `RTRIM`, `BINARY` or a custom one.
	pub collation: String,
}

impl Collate {
	/// The constraint as SQL: `COLLATE NOCASE`.
	pub fn sql(&self) -> String {
		format!("{}COLLATE {}", name_sql(&self.name), bare_name(&self.collation))
	}
}

/// A generated column's definition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Generated {
	/// The constraint's name, empty when unnamed.
	pub name:    String,
	/// The generating expression as written, without its parentheses.
	pub expr:    String,
	/// Virtual or stored.
	pub storage: Storage,
}

impl Generated {
	/// The constraint as SQL: `GENERATED ALWAYS AS (a * 2) VIRTUAL`.
	pub fn sql(&self) -> String {
		format!(
			"{}GENERATED ALWAYS AS ({}) {}",
			name_sql(&self.name),
			self.expr,
			self.storage.as_str()
		)
	}
}

/// A column's type affinity, by SQLite's rules on its declared type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Affinity {
	/// The type contains `INT`.
	Integer,
	/// The type contains `CHAR`, `CLOB` or `TEXT`.
	Text,
	/// The type contains `BLOB`, or there is none.
	Blob,
	/// The type contains `REAL`, `FLOA` or `DOUB`.
	Real,
	/// Any other type.
	Numeric,
}

impl Affinity {
	/// The affinity of a declared type (SQLite's "Determination Of Column
	/// Affinity", rules applied in order).
	pub fn of(ty: &str) -> Self {
		let upper = ty.to_ascii_uppercase();
		if upper.contains("INT") {
			Self::Integer
		} else if ["CHAR", "CLOB", "TEXT"].iter().any(|k| upper.contains(k)) {
			Self::Text
		} else if upper.trim().is_empty() || upper.contains("BLOB") {
			Self::Blob
		} else if ["REAL", "FLOA", "DOUB"].iter().any(|k| upper.contains(k)) {
			Self::Real
		} else {
			Self::Numeric
		}
	}
}

/// Whether `text` starts with `prefix`, ASCII case-insensitively.
fn starts_with_ci(text: &str, prefix: &str) -> bool {
	text.len() >= prefix.len()
		&& text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// One column of a table or view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Field {
	/// The column name.
	pub name:      String,
	/// The declared type as written (`VARCHAR(10)`, `UNSIGNED BIG INT`),
	/// empty when there is none.
	pub ty:        String,
	/// `NOT NULL`.
	pub not_null:  Option<NotNull>,
	/// `DEFAULT …`.
	pub default:   Option<DefaultValue>,
	/// The column's `CHECK (…)`.
	pub check:     Option<Check>,
	/// The column's own `UNIQUE`.
	pub unique:    Option<Unique>,
	/// `COLLATE …`.
	pub collate:   Option<Collate>,
	/// `GENERATED ALWAYS AS (…)`.
	pub generated: Option<Generated>,
}

impl Field {
	/// A column with a name and a type and no constraints (what `PRAGMA
	/// table_info` tells about columns the parser could not read, and what
	/// CSV import creates).
	pub fn new(name: impl Into<String>, ty: impl Into<String>) -> Self {
		Self { name: name.into(), ty: ty.into(), ..Self::default() }
	}

	/// The column definition as it appears in [`Table::sql`]: a tab, the
	/// quoted name, a tab, the type and the constraints (DB4S
	/// `Field::toString()`).
	pub fn sql(&self) -> String {
		self.sql_with("\t", "\t")
	}

	/// The column definition with `indent` before it and `sep` between
	/// name and type (`ALTER TABLE … ADD COLUMN` uses `("", " ")`).
	pub fn sql_with(&self, indent: &str, sep: &str) -> String {
		let mut out = format!("{indent}{}{sep}{}", quote(&self.name), self.ty);
		let parts = [
			self.not_null.as_ref().map(NotNull::sql),
			self.default.as_ref().map(DefaultValue::sql),
			self.check.as_ref().map(Check::sql),
			self.unique.as_ref().map(Unique::sql),
			self.collate.as_ref().map(Collate::sql),
			self.generated.as_ref().map(Generated::sql),
		];
		for part in parts.into_iter().flatten() {
			out.push(' ');
			out.push_str(&part);
		}
		out
	}

	/// Whether the column is `NOT NULL`.
	pub const fn is_not_null(&self) -> bool {
		self.not_null.is_some()
	}

	/// Whether the column has its own `UNIQUE` constraint.
	pub const fn is_unique(&self) -> bool {
		self.unique.is_some()
	}

	/// The `DEFAULT` value's SQL text.
	pub fn default_value(&self) -> Option<&str> {
		self.default.as_ref().map(|d| d.value.as_str())
	}

	/// The column `CHECK` expression.
	pub fn check_expr(&self) -> Option<&str> {
		self.check.as_ref().map(|c| c.expr.as_str())
	}

	/// The column collation.
	pub fn collation(&self) -> Option<&str> {
		self.collate.as_ref().map(|c| c.collation.as_str())
	}

	/// The column's type affinity by SQLite's rules.
	pub fn affinity(&self) -> Affinity {
		Affinity::of(&self.ty)
	}

	/// Whether the type is one of the integer type names SQLite's
	/// documentation lists (DB4S `Field::isInteger`).
	pub fn is_integer(&self) -> bool {
		[
			"int",
			"integer",
			"tinyint",
			"smallint",
			"mediumint",
			"bigint",
			"unsigned big int",
			"int2",
			"int8",
		]
		.iter()
		.any(|t| self.ty.eq_ignore_ascii_case(t))
	}

	/// Whether the type is one of the text type names (DB4S
	/// `Field::isText`).
	pub fn is_text(&self) -> bool {
		["character", "varchar", "varying character", "nchar", "native character", "nvarchar"]
			.iter()
			.any(|t| starts_with_ci(&self.ty, t))
			|| ["text", "clob"]
				.iter()
				.any(|t| self.ty.eq_ignore_ascii_case(t))
	}

	/// Whether the type is one of the floating-point type names (DB4S
	/// `Field::isReal`).
	pub fn is_real(&self) -> bool {
		["real", "double", "double precision", "float"]
			.iter()
			.any(|t| self.ty.eq_ignore_ascii_case(t))
	}

	/// Whether the type is one of the numeric type names (DB4S
	/// `Field::isNumeric`).
	pub fn is_numeric(&self) -> bool {
		starts_with_ci(&self.ty, "decimal")
			|| ["numeric", "boolean", "date", "datetime"]
				.iter()
				.any(|t| self.ty.eq_ignore_ascii_case(t))
	}

	/// Whether the type is `BLOB` or missing (DB4S `Field::isBlob`).
	pub fn is_blob(&self) -> bool {
		self.ty.is_empty() || self.ty.eq_ignore_ascii_case("blob")
	}
}

/// One column of an index or of a `PRIMARY KEY`/`UNIQUE` constraint: a
/// column name or an expression, with its collation and order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IndexedColumn {
	/// The column name (unquoted), or the expression as written.
	pub name_or_expr: String,
	/// Whether [`Self::name_or_expr`] is an expression.
	pub is_expr:      bool,
	/// `COLLATE …`.
	pub collate:      Option<String>,
	/// `ASC`/`DESC`.
	pub order:        Option<Order>,
}

impl IndexedColumn {
	/// The plain column `name`.
	pub fn column(name: impl Into<String>) -> Self {
		Self { name_or_expr: name.into(), ..Self::default() }
	}

	/// Whether this is the column `name` (not an expression),
	/// case-insensitively as SQLite compares names.
	pub fn is_column(&self, name: &str) -> bool {
		!self.is_expr && self.name_or_expr.eq_ignore_ascii_case(name)
	}

	/// The column as SQL: `"a"`, `lower(b)`, `"c" COLLATE NOCASE DESC`.
	pub fn sql(&self) -> String {
		let mut out = if self.is_expr {
			self.name_or_expr.clone()
		} else {
			quote(&self.name_or_expr)
		};
		if let Some(collate) = &self.collate {
			out.push_str(" COLLATE ");
			out.push_str(&bare_name(collate));
		}
		if let Some(order) = self.order {
			out.push(' ');
			out.push_str(order.as_str());
		}
		out
	}
}

fn columns_sql(columns: &[IndexedColumn]) -> String {
	columns
		.iter()
		.map(IndexedColumn::sql)
		.collect::<Vec<_>>()
		.join(",")
}

/// A table's `PRIMARY KEY`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PrimaryKey {
	/// The constraint's name, empty when unnamed.
	pub name:          String,
	/// The key's columns.
	pub columns:       Vec<IndexedColumn>,
	/// Its `ON CONFLICT` action.
	pub conflict:      Option<Conflict>,
	/// `AUTOINCREMENT` (only valid on a single `INTEGER` column).
	pub autoincrement: bool,
}

/// A table's `UNIQUE (…)` constraint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UniqueKey {
	/// The constraint's name, empty when unnamed.
	pub name:     String,
	/// The unique columns.
	pub columns:  Vec<IndexedColumn>,
	/// Its `ON CONFLICT` action.
	pub conflict: Option<Conflict>,
}

/// A foreign key: `FOREIGN KEY (columns) REFERENCES table (target) …`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ForeignKey {
	/// The constraint's name, empty when unnamed.
	pub name:           String,
	/// The referencing columns of this table.
	pub columns:        Vec<String>,
	/// The referenced table.
	pub table:          String,
	/// The referenced columns; empty means the referenced table's primary
	/// key.
	pub target_columns: Vec<String>,
	/// The clauses after the reference as written, single-spaced:
	/// `ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED`.
	pub clauses:        String,
}

impl ForeignKey {
	/// What the key references, as SQL: `"t"("id") ON DELETE CASCADE`
	/// (DB4S `ForeignKeyClause::toString`, shown in the Edit Table
	/// dialog's foreign key column).
	pub fn target_sql(&self) -> String {
		let mut out = quote(&self.table);
		if !self.target_columns.is_empty() {
			out.push('(');
			out.push_str(
				&self
					.target_columns
					.iter()
					.map(|c| quote(c))
					.collect::<Vec<_>>()
					.join(","),
			);
			out.push(')');
		}
		if !self.clauses.is_empty() {
			out.push(' ');
			out.push_str(&self.clauses);
		}
		out
	}
}

/// A table constraint.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Constraint {
	/// `PRIMARY KEY (…)`.
	PrimaryKey(PrimaryKey),
	/// `UNIQUE (…)`.
	Unique(UniqueKey),
	/// `FOREIGN KEY (…) REFERENCES …`.
	ForeignKey(ForeignKey),
	/// `CHECK (…)`.
	Check(Check),
}

impl Constraint {
	/// The constraint's name, empty when unnamed.
	pub fn name(&self) -> &str {
		match self {
			Self::PrimaryKey(c) => &c.name,
			Self::Unique(c) => &c.name,
			Self::ForeignKey(c) => &c.name,
			Self::Check(c) => &c.name,
		}
	}

	/// The columns it is on (expressions included as written; none for
	/// `CHECK`).
	pub fn columns(&self) -> Vec<&str> {
		match self {
			Self::PrimaryKey(PrimaryKey { columns, .. }) | Self::Unique(UniqueKey { columns, .. }) => {
				columns.iter().map(|c| c.name_or_expr.as_str()).collect()
			},
			Self::ForeignKey(fk) => fk.columns.iter().map(String::as_str).collect(),
			Self::Check(_) => Vec::new(),
		}
	}

	/// The constraint as it appears in [`Table::sql`] (DB4S `toSql`).
	pub fn sql(&self) -> String {
		match self {
			Self::PrimaryKey(pk) => format!(
				"{}PRIMARY KEY({}{}){}",
				name_sql(&pk.name),
				columns_sql(&pk.columns),
				if pk.autoincrement {
					" AUTOINCREMENT"
				} else {
					""
				},
				conflict_sql(pk.conflict),
			),
			Self::Unique(u) => {
				let columns = if u.columns.is_empty() {
					String::new()
				} else {
					format!("({})", columns_sql(&u.columns))
				};
				format!("{}UNIQUE{columns}{}", name_sql(&u.name), conflict_sql(u.conflict))
			},
			Self::ForeignKey(fk) => format!(
				"{}FOREIGN KEY({}) REFERENCES {}",
				name_sql(&fk.name),
				fk.columns
					.iter()
					.map(|c| quote(c))
					.collect::<Vec<_>>()
					.join(","),
				fk.target_sql(),
			),
			Self::Check(c) => c.sql(),
		}
	}

	/// Where DB4S writes it among the table constraints: keys first, then
	/// foreign keys, then checks.
	const fn rank(&self) -> u8 {
		match self {
			Self::PrimaryKey(_) | Self::Unique(_) => 0,
			Self::ForeignKey(_) => 1,
			Self::Check(_) => 2,
		}
	}
}

/// A virtual table's module: `USING fts5(title, body)`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Module {
	/// The module name (`fts5`, `rtree`, …).
	pub name: String,
	/// The arguments between its parentheses as written, if it has any.
	pub args: Option<String>,
}

/// A table: its columns, constraints and options.
#[derive(Clone, Debug, Default, Eq, Serialize, Deserialize)]
pub struct Table {
	/// The table name.
	pub name:          String,
	/// The columns, in order.
	pub fields:        Vec<Field>,
	/// The table constraints (column `PRIMARY KEY`/`REFERENCES`
	/// included), in the order they were declared.
	pub constraints:   Vec<Constraint>,
	/// `WITHOUT ROWID`.
	pub without_rowid: bool,
	/// `STRICT`.
	pub strict:        bool,
	/// The module of a virtual table.
	pub module:        Option<Module>,
	/// The statement SQLite stored for it (empty for a new table).
	pub original_sql:  String,
	/// Whether the parser understood the whole statement; when not, the
	/// table must not be rebuilt from [`Self::sql`] (it would lose what
	/// was not understood).
	pub fully_parsed:  bool,
}

impl PartialEq for Table {
	/// Equal definitions; the stored statement is not compared (DB4S
	/// `Table::operator==`, which tells the Edit Table dialog whether
	/// anything changed).
	fn eq(&self, other: &Self) -> bool {
		self.name == other.name
			&& self.fully_parsed == other.fully_parsed
			&& self.fields == other.fields
			&& self.constraints == other.constraints
			&& self.without_rowid == other.without_rowid
			&& self.strict == other.strict
			&& self.module == other.module
	}
}

impl Table {
	/// An empty table named `name` (the start of Create Table).
	pub fn new(name: impl Into<String>) -> Self {
		Self { name: name.into(), fully_parsed: true, ..Self::default() }
	}

	/// The table's `CREATE` statement in `schema`, laid out as DB4S does:
	/// one column per line, tab-indented, constraints after the columns,
	/// options after the closing parenthesis, ending in `;` (DB4S
	/// `Table::sql`).
	pub fn sql(&self, schema: &str, create: Create) -> String {
		let id = ObjectId::new(schema, self.name.clone()).sql();
		if let Some(module) = &self.module {
			let args = module.args.as_ref().map_or_default(|a| format!("({a})"));
			return format!(
				"CREATE VIRTUAL TABLE {}{id} USING {}{args};",
				create.clause(),
				bare_name(&module.name)
			);
		}
		let mut sql = format!("CREATE TABLE {}{id} (\n", create.clause());
		sql.push_str(
			&self
				.fields
				.iter()
				.map(Field::sql)
				.collect::<Vec<_>>()
				.join(",\n"),
		);
		let mut constraints: Vec<&Constraint> = self.constraints.iter().collect();
		constraints.sort_by_key(|c| c.rank());
		for constraint in constraints {
			sql.push_str(",\n\t");
			sql.push_str(&constraint.sql());
		}
		sql.push_str("\n)");
		let options: Vec<&str> = [(self.without_rowid, "WITHOUT ROWID"), (self.strict, "STRICT")]
			.into_iter()
			.filter_map(|(on, option)| on.then_some(option))
			.collect();
		if !options.is_empty() {
			sql.push(' ');
			sql.push_str(&options.join(","));
		}
		sql.push(';');
		sql
	}

	/// The column names, in order.
	pub fn field_names(&self) -> Vec<&str> {
		self.fields.iter().map(|f| f.name.as_str()).collect()
	}

	/// The position of the column `name`, case-insensitively.
	pub fn field_index(&self, name: &str) -> Option<usize> {
		self
			.fields
			.iter()
			.position(|f| f.name.eq_ignore_ascii_case(name))
	}

	/// The column `name`, case-insensitively (DB4S `findField`).
	pub fn find_field(&self, name: &str) -> Option<&Field> {
		self
			.fields
			.iter()
			.find(|f| f.name.eq_ignore_ascii_case(name))
	}

	/// The column `name` to change, case-insensitively.
	pub fn find_field_mut(&mut self, name: &str) -> Option<&mut Field> {
		self
			.fields
			.iter_mut()
			.find(|f| f.name.eq_ignore_ascii_case(name))
	}

	/// Whether this is a virtual table.
	pub const fn is_virtual(&self) -> bool {
		self.module.is_some()
	}

	/// Whether the statement alone does not tell the columns, so they come
	/// from `PRAGMA table_info`: virtual tables and tables whose statement
	/// could not be parsed (DB4S `updateSchema`).
	pub const fn needs_columns(&self) -> bool {
		(!self.fully_parsed && self.fields.is_empty()) || self.is_virtual()
	}

	/// The primary key.
	pub fn primary_key(&self) -> Option<&PrimaryKey> {
		self.constraints.iter().find_map(|c| match c {
			Constraint::PrimaryKey(pk) => Some(pk),
			_ => None,
		})
	}

	/// The primary key, to change.
	pub fn primary_key_mut(&mut self) -> Option<&mut PrimaryKey> {
		self.constraints.iter_mut().find_map(|c| match c {
			Constraint::PrimaryKey(pk) => Some(pk),
			_ => None,
		})
	}

	/// The primary key's columns (none without a primary key).
	pub fn primary_key_columns(&self) -> &[IndexedColumn] {
		self
			.primary_key()
			.map_or_default(|pk| pk.columns.as_slice())
	}

	/// Whether the column `name` is part of the primary key.
	pub fn is_pk(&self, column: &str) -> bool {
		self
			.primary_key_columns()
			.iter()
			.any(|c| c.is_column(column))
	}

	/// Whether the column `name` is the table's `AUTOINCREMENT` key.
	pub fn is_autoincrement(&self, column: &str) -> bool {
		self
			.primary_key()
			.is_some_and(|pk| pk.autoincrement && pk.columns.iter().any(|c| c.is_column(column)))
	}

	/// The columns that identify a row: the primary key's columns for a
	/// `WITHOUT ROWID` table, else `_rowid_` (DB4S `rowidColumns`).
	pub fn rowid_columns(&self) -> Vec<String> {
		if self.without_rowid {
			self
				.primary_key_columns()
				.iter()
				.map(|c| c.name_or_expr.clone())
				.collect()
		} else {
			vec![String::from("_rowid_")]
		}
	}

	/// The foreign keys.
	pub fn foreign_keys(&self) -> impl Iterator<Item = &ForeignKey> {
		self.constraints.iter().filter_map(|c| match c {
			Constraint::ForeignKey(fk) => Some(fk),
			_ => None,
		})
	}

	/// The first foreign key on exactly the column `column` (DB4S
	/// `foreignKey({column})`: what the browser follows from a cell and
	/// the structure tree marks).
	pub fn foreign_key_for(&self, column: &str) -> Option<&ForeignKey> {
		self
			.foreign_keys()
			.find(|fk| fk.columns.len() == 1 && fk.columns[0].eq_ignore_ascii_case(column))
	}

	/// The first foreign key on exactly the column `column`, to change.
	pub fn foreign_key_for_mut(&mut self, column: &str) -> Option<&mut ForeignKey> {
		self.constraints.iter_mut().find_map(|c| match c {
			Constraint::ForeignKey(fk)
				if fk.columns.len() == 1 && fk.columns[0].eq_ignore_ascii_case(column) =>
			{
				Some(fk)
			},
			_ => None,
		})
	}

	/// The table `CHECK` constraints.
	pub fn checks(&self) -> impl Iterator<Item = &Check> {
		self.constraints.iter().filter_map(|c| match c {
			Constraint::Check(check) => Some(check),
			_ => None,
		})
	}

	/// The table `UNIQUE` constraints.
	pub fn unique_keys(&self) -> impl Iterator<Item = &UniqueKey> {
		self.constraints.iter().filter_map(|c| match c {
			Constraint::Unique(u) => Some(u),
			_ => None,
		})
	}

	/// Adds the column `column` to the primary key, creating a primary key
	/// on it when there is none (the Edit Table dialog's PK checkbox).
	pub fn add_to_primary_key(&mut self, column: &str) {
		if let Some(pk) = self.primary_key_mut() {
			if !pk.columns.iter().any(|c| c.is_column(column)) {
				pk.columns.push(IndexedColumn::column(column));
			}
		} else {
			self.constraints.push(Constraint::PrimaryKey(PrimaryKey {
				columns: vec![IndexedColumn::column(column)],
				..PrimaryKey::default()
			}));
		}
	}

	/// Takes the column `column` out of the primary key, dropping the key
	/// when no column is left (DB4S `removeKeyFromConstraint`).
	pub fn remove_from_primary_key(&mut self, column: &str) {
		if let Some(pk) = self.primary_key_mut() {
			pk.columns.retain(|c| !c.is_column(column));
		}
		self
			.constraints
			.retain(|c| !matches!(c, Constraint::PrimaryKey(pk) if pk.columns.is_empty()));
	}

	/// Takes the column `column` out of every key and foreign key, dropping
	/// those left without columns (DB4S `removeKeyFromAllConstraints`, when
	/// a column is removed).
	pub fn remove_column_from_constraints(&mut self, column: &str) {
		self.constraints.retain_mut(|c| match c {
			Constraint::PrimaryKey(PrimaryKey { columns, .. })
			| Constraint::Unique(UniqueKey { columns, .. }) => {
				let had = columns.len();
				columns.retain(|c| !c.is_column(column));
				!columns.is_empty() || had == 0
			},
			Constraint::ForeignKey(fk) => {
				let had = fk.columns.len();
				fk.columns.retain(|c| !c.eq_ignore_ascii_case(column));
				!fk.columns.is_empty() || had == 0
			},
			Constraint::Check(_) => true,
		});
	}

	/// Renames the column `from` to `to` in every key and foreign key
	/// (DB4S `renameKeyInAllConstraints`, when a column is renamed). A
	/// foreign key of the table on itself also follows in its target.
	pub fn rename_column_in_constraints(&mut self, from: &str, to: &str) {
		if from == to {
			return;
		}
		let table = self.name.clone();
		for constraint in &mut self.constraints {
			match constraint {
				Constraint::PrimaryKey(PrimaryKey { columns, .. })
				| Constraint::Unique(UniqueKey { columns, .. }) => {
					for c in columns.iter_mut().filter(|c| c.is_column(from)) {
						to.clone_into(&mut c.name_or_expr);
					}
				},
				Constraint::ForeignKey(fk) => {
					for c in fk
						.columns
						.iter_mut()
						.filter(|c| c.eq_ignore_ascii_case(from))
					{
						to.clone_into(c);
					}
					if fk.table.eq_ignore_ascii_case(&table) {
						for c in fk
							.target_columns
							.iter_mut()
							.filter(|c| c.eq_ignore_ascii_case(from))
						{
							to.clone_into(c);
						}
					}
				},
				Constraint::Check(_) => {},
			}
		}
	}
}

/// An index.
#[derive(Clone, Debug, Default, Eq, Serialize, Deserialize)]
pub struct Index {
	/// The index name.
	pub name:         String,
	/// The indexed table.
	pub table:        String,
	/// `UNIQUE`.
	pub unique:       bool,
	/// The indexed columns and expressions.
	pub columns:      Vec<IndexedColumn>,
	/// A partial index's `WHERE` expression as written.
	pub where_expr:   Option<String>,
	/// The statement SQLite stored for it.
	pub original_sql: String,
	/// Whether the parser understood the whole statement.
	pub fully_parsed: bool,
}

impl PartialEq for Index {
	/// Equal definitions; the stored statement is not compared.
	fn eq(&self, other: &Self) -> bool {
		self.name == other.name
			&& self.table == other.table
			&& self.unique == other.unique
			&& self.columns == other.columns
			&& self.where_expr == other.where_expr
			&& self.fully_parsed == other.fully_parsed
	}
}

impl Index {
	/// An index named `name` on `table` without columns yet (the start of
	/// Create Index).
	pub fn new(name: impl Into<String>, table: impl Into<String>) -> Self {
		Self { name: name.into(), table: table.into(), fully_parsed: true, ..Self::default() }
	}

	/// Drops the column `name` from the index; whether it was there.
	pub fn remove_column(&mut self, name: &str) -> bool {
		let had = self.columns.len();
		self.columns.retain(|c| !c.is_column(name));
		self.columns.len() != had
	}

	/// The index's `CREATE` statement in `schema` as DB4S lays it out (DB4S
	/// `Index::sql`): one column per line, the `WHERE` after them.
	pub fn sql(&self, schema: &str, create: Create) -> String {
		let mut sql = format!(
			"CREATE {}INDEX {}{} ON {} (\n",
			if self.unique { "UNIQUE " } else { "" },
			create.clause(),
			ObjectId::new(schema, self.name.clone()).sql(),
			quote(&self.table),
		);
		sql.push_str(
			&self
				.columns
				.iter()
				.map(|c| format!("\t{}", c.sql()))
				.collect::<Vec<_>>()
				.join(",\n"),
		);
		sql.push_str("\n)");
		if let Some(expr) = &self.where_expr {
			sql.push_str(" WHERE ");
			sql.push_str(expr);
		}
		sql.push(';');
		sql
	}
}

/// A view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct View {
	/// The view name.
	pub name:         String,
	/// Its columns (from `PRAGMA table_info`; types as SQLite reports them).
	pub fields:       Vec<Field>,
	/// The statement SQLite stored for it.
	pub original_sql: String,
}

impl View {
	/// The view's `CREATE VIEW` statement: the stored one (DB4S does not
	/// generate views).
	pub fn sql(&self) -> &str {
		&self.original_sql
	}
}

/// A trigger.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Trigger {
	/// The trigger name.
	pub name:         String,
	/// The table (or view) it fires on.
	pub table:        String,
	/// The statement SQLite stored for it.
	pub original_sql: String,
}

impl Trigger {
	/// The trigger's `CREATE TRIGGER` statement: the stored one.
	pub fn sql(&self) -> &str {
		&self.original_sql
	}
}

/// A table or a view: what can be browsed (DB4S keeps both as tables).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation<'a> {
	/// A table.
	Table(&'a Table),
	/// A view.
	View(&'a View),
}

impl<'a> Relation<'a> {
	/// Its name.
	pub fn name(&self) -> &'a str {
		match self {
			Self::Table(t) => &t.name,
			Self::View(v) => &v.name,
		}
	}

	/// Its columns.
	pub fn fields(&self) -> &'a [Field] {
		match self {
			Self::Table(t) => &t.fields,
			Self::View(v) => &v.fields,
		}
	}

	/// The statement SQLite stored for it.
	pub fn original_sql(&self) -> &'a str {
		match self {
			Self::Table(t) => &t.original_sql,
			Self::View(v) => &v.original_sql,
		}
	}

	/// Whether it is a view.
	pub const fn is_view(&self) -> bool {
		matches!(self, Self::View(_))
	}

	/// The table, unless it is a view.
	pub const fn as_table(&self) -> Option<&'a Table> {
		match self {
			Self::Table(t) => Some(t),
			Self::View(_) => None,
		}
	}
}

/// The objects of one schema (`main`, `temp` or an attached database),
/// each kind by name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Objects {
	/// Tables (virtual ones included).
	pub tables:   BTreeMap<String, Table>,
	/// Views.
	pub views:    BTreeMap<String, View>,
	/// Indices (automatic ones, which have no statement, excluded).
	pub indices:  BTreeMap<String, Index>,
	/// Triggers.
	pub triggers: BTreeMap<String, Trigger>,
}

impl Objects {
	/// Whether the schema has no objects.
	pub const fn is_empty(&self) -> bool {
		self.tables.is_empty()
			&& self.views.is_empty()
			&& self.indices.is_empty()
			&& self.triggers.is_empty()
	}

	/// The indices on `table`.
	pub fn indices_of<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a Index> {
		self
			.indices
			.values()
			.filter(move |i| i.table.eq_ignore_ascii_case(table))
	}

	/// The triggers on `table`.
	pub fn triggers_of<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a Trigger> {
		self
			.triggers
			.values()
			.filter(move |t| t.table.eq_ignore_ascii_case(table))
	}
}

/// One row of `sqlite_master`, what [`Schema::insert`] reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MasterRow {
	/// The schema it was read from.
	pub schema: String,
	/// `type`: `table`, `view`, `index` or `trigger`.
	pub kind:   String,
	/// `name`.
	pub name:   String,
	/// `tbl_name`: the table an index or trigger belongs to.
	pub table:  String,
	/// `sql`; `NULL` for automatic indices.
	pub sql:    Option<String>,
}

/// The objects of every database open on a connection, by schema name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
	/// Schema name (`main`, `temp`, attached aliases) to its objects.
	pub schemata: BTreeMap<String, Objects>,
	/// DuckDB namespace metadata keyed by the stable schema-map key.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub duck_namespaces: BTreeMap<String, crate::sqlite::ident::DuckNamespace>,
}

/// The value under `key`, else under the first key equal to it
/// case-insensitively (DB4S `findCaseInsensitive`).
fn lookup<'a, T>(map: &'a BTreeMap<String, T>, key: &str) -> Option<&'a T> {
	map.get(key).or_else(|| {
		map.iter()
			.find(|(k, _)| k.eq_ignore_ascii_case(key))
			.map(|(_, v)| v)
	})
}

/// The key under which [`lookup`] finds `key`.
fn lookup_key<T>(map: &BTreeMap<String, T>, key: &str) -> Option<String> {
	if map.contains_key(key) {
		Some(key.to_owned())
	} else {
		map.keys().find(|k| k.eq_ignore_ascii_case(key)).cloned()
	}
}

impl Schema {
	/// No databases.
	pub fn new() -> Self {
		Self::default()
	}

	/// A schema read from `sqlite_master` rows.
	pub fn build(rows: impl IntoIterator<Item = MasterRow>) -> Self {
		let mut schema = Self::new();
		for row in rows {
			schema.insert(row);
		}
		schema
	}

	/// The objects of `name`, added empty if it is new (every database of
	/// `PRAGMA database_list` is listed, objects or not).
	pub fn add_schema(&mut self, name: &str) -> &mut Objects {
		self.schemata.entry(name.to_owned()).or_default()
	}

	/// Adds the object a `sqlite_master` row describes, parsing its
	/// statement. Rows without a statement (automatic indices) are skipped
	/// and carriage returns dropped from statements, as DB4S does; the
	/// object is named by the row, and a trigger's table is the row's
	/// `tbl_name`.
	pub fn insert(&mut self, row: MasterRow) {
		let MasterRow { schema, kind, name, table, sql } = row;
		let objects = self.add_schema(&schema);
		let Some(sql) = sql.filter(|s| !s.is_empty()) else {
			return;
		};
		let sql = sql.replace('\r', "");
		match kind.as_str() {
			"table" => {
				let mut t = crate::sqlite::parse::table(&sql);
				t.name.clone_from(&name);
				objects.tables.insert(name, t);
			},
			"view" => {
				let mut v = crate::sqlite::parse::view(&sql);
				v.name.clone_from(&name);
				objects.views.insert(name, v);
			},
			"index" => {
				let mut i = crate::sqlite::parse::index(&sql);
				i.name.clone_from(&name);
				if i.table.is_empty() {
					i.table = table;
				}
				objects.indices.insert(name, i);
			},
			"trigger" => {
				let mut t = crate::sqlite::parse::trigger(&sql);
				t.name.clone_from(&name);
				t.table = table;
				objects.triggers.insert(name, t);
			},
			_ => {},
		}
	}

	/// Sets the columns of every table the parser could not tell the
	/// columns of ([`Table::needs_columns`]) and of every view from
	/// `columns`, which answers `(name, type)` pairs from `PRAGMA
	/// table_info` for an object.
	pub fn fill_columns(&mut self, mut columns: impl FnMut(&ObjectId) -> Vec<(String, String)>) {
		let to_field = |(name, ty): (String, String)| Field::new(name, ty);
		for (schema, objects) in &mut self.schemata {
			for table in objects.tables.values_mut().filter(|t| t.needs_columns()) {
				table.fields = columns(&ObjectId::new(schema.clone(), table.name.clone()))
					.into_iter()
					.map(to_field)
					.collect();
			}
			for view in objects.views.values_mut() {
				view.fields = columns(&ObjectId::new(schema.clone(), view.name.clone()))
					.into_iter()
					.map(to_field)
					.collect();
			}
		}
	}

	/// Whether no database is listed.
	pub const fn is_empty(&self) -> bool {
		self.schemata.is_empty()
	}

	/// The objects of the schema `name` (case-insensitive).
	pub fn objects(&self, name: &str) -> Option<&Objects> {
		lookup(&self.schemata, name)
	}

	/// An object id carrying the actual namespace of its schema-map key.
	pub fn object_id(&self, schema: &str, name: &str) -> ObjectId {
		let mut id = ObjectId::new(schema, name);
		id.duckdb = self.duck_namespaces.get(schema).cloned();
		id
	}

	fn objects_of(&self, id: &ObjectId) -> Option<&Objects> {
		if id.name.is_empty() {
			return None;
		}
		let schema = if id.schema.is_empty() { "main" } else { &id.schema };
		// Never reinterpret a saved SQLite-style or stale DuckDB id in the
		// active catalog. Existing SQLite ids retain their original lookup.
		if self.duck_namespaces.get(schema) != id.duckdb.as_ref()
			|| (!self.duck_namespaces.is_empty() && !id.is_duckdb())
		{
			return None;
		}
		self.objects(schema)
	}

	/// The table `id` (not a view), matched exactly, else
	/// case-insensitively (DB4S `getTableByName`).
	pub fn table(&self, id: &ObjectId) -> Option<&Table> {
		lookup(&self.objects_of(id)?.tables, &id.name)
	}

	/// The table `id`, to change.
	pub fn table_mut(&mut self, id: &ObjectId) -> Option<&mut Table> {
		self.objects_of(id)?;
		let schema = lookup_key(
			&self.schemata,
			if id.schema.is_empty() {
				"main"
			} else {
				&id.schema
			},
		)?;
		let objects = self.schemata.get_mut(&schema)?;
		let name = lookup_key(&objects.tables, &id.name)?;
		objects.tables.get_mut(&name)
	}

	/// The view `id`.
	pub fn view(&self, id: &ObjectId) -> Option<&View> {
		lookup(&self.objects_of(id)?.views, &id.name)
	}

	/// The table or view `id`: what the browser shows.
	pub fn relation(&self, id: &ObjectId) -> Option<Relation<'_>> {
		self
			.table(id)
			.map(Relation::Table)
			.or_else(|| self.view(id).map(Relation::View))
	}

	/// The index `id`.
	pub fn index(&self, id: &ObjectId) -> Option<&Index> {
		lookup(&self.objects_of(id)?.indices, &id.name)
	}

	/// The trigger `id`.
	pub fn trigger(&self, id: &ObjectId) -> Option<&Trigger> {
		lookup(&self.objects_of(id)?.triggers, &id.name)
	}

	/// Every table and view of every schema, the browser's table list:
	/// `main` first, then the other schemas by name, each by object name.
	pub fn browsables(&self) -> Vec<ObjectId> {
		let mut schemas: Vec<&String> = self.schemata.keys().collect();
		schemas.sort_by_key(|s| (s.as_str() != "main", s.as_str()));
		let mut out = Vec::new();
		for schema in schemas {
			let objects = &self.schemata[schema];
			let mut names: Vec<&String> = objects.tables.keys().chain(objects.views.keys()).collect();
			names.sort();
			out.extend(
				names
					.into_iter()
					.map(|name| self.object_id(schema, name)),
			);
		}
		out
	}
}

#[cfg(test)]
mod tests {
	use super::{Affinity, Field, MasterRow, Schema, Table};
	use crate::sqlite::ObjectId;

	#[test]
	fn schemas_round_trip_through_json() {
		let mut schema = Schema::new();
		for (kind, name, table, sql) in [
			(
				"table",
				"t",
				"t",
				"CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'x' COLLATE \
				 NOCASE, parent INTEGER REFERENCES t(id) ON DELETE CASCADE, CHECK(length(name) > 0))",
			),
			(
				"index",
				"t_name",
				"t",
				"CREATE UNIQUE INDEX t_name ON t(name DESC) WHERE parent IS NULL",
			),
			("view", "v", "v", "CREATE VIEW v AS SELECT name FROM t"),
			("trigger", "tr", "t", "CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END"),
		] {
			schema.insert(MasterRow {
				schema: "main".to_owned(),
				kind:   kind.to_owned(),
				name:   name.to_owned(),
				table:  table.to_owned(),
				sql:    Some(sql.to_owned()),
			});
		}
		let json = serde_json::to_string(&schema).unwrap();
		let back: Schema = serde_json::from_str(&json).unwrap();
		assert_eq!(back, schema);
		let table = back.table(&ObjectId::new("main", "t")).unwrap();
		assert_eq!(
			table.original_sql,
			schema
				.table(&ObjectId::new("main", "t"))
				.unwrap()
				.original_sql
		);
	}

	#[test]
	fn affinity_follows_sqlite_rule_order() {
		let cases = [
			("INTEGER", Affinity::Integer),
			("unsigned big int", Affinity::Integer),
			("FLOATING POINT", Affinity::Integer), // "INT" wins over "FLOA"
			("VARCHAR(255)", Affinity::Text),
			("CHARINT", Affinity::Integer),
			("nclob", Affinity::Text),
			("", Affinity::Blob),
			("BLOB", Affinity::Blob),
			("DOUBLE PRECISION", Affinity::Real),
			("float", Affinity::Real),
			("DECIMAL(10,5)", Affinity::Numeric),
			("BOOLEAN", Affinity::Numeric),
			("DATETIME", Affinity::Numeric),
			("STRING", Affinity::Numeric),
		];
		for (ty, affinity) in cases {
			assert_eq!(Field::new("c", ty).affinity(), affinity, "{ty}");
		}
	}

	#[test]
	fn db4s_type_classes() {
		assert!(Field::new("c", "BIGINT").is_integer());
		assert!(!Field::new("c", "INTEGER(8)").is_integer());
		assert!(Field::new("c", "varchar(20)").is_text());
		assert!(Field::new("c", "Decimal(10,2)").is_numeric());
		assert!(Field::new("c", "").is_blob());
		assert!(Field::new("c", "double precision").is_real());
	}

	fn row(schema: &str, kind: &str, name: &str, table: &str, sql: Option<&str>) -> MasterRow {
		MasterRow {
			schema: schema.into(),
			kind:   kind.into(),
			name:   name.into(),
			table:  table.into(),
			sql:    sql.map(Into::into),
		}
	}

	#[test]
	fn schema_lookups_fall_back_to_case_insensitive() {
		let mut schema = Schema::build([
			row(
				"main",
				"table",
				"Items",
				"Items",
				Some("CREATE TABLE Items(id INTEGER PRIMARY KEY, name TEXT)"),
			),
			row("main", "index", "sqlite_autoindex_Items_1", "Items", None),
			row("main", "index", "ix", "Items", Some("CREATE INDEX ix ON Items(name)")),
			row("main", "view", "v", "v", Some("CREATE VIEW v AS SELECT * FROM Items")),
			row("aux", "table", "b", "b", Some("CREATE VIRTUAL TABLE b USING fts5(x)")),
			row(
				"main",
				"trigger",
				"tr",
				"Items",
				Some("CREATE TRIGGER tr AFTER INSERT ON Items BEGIN SELECT 1; END"),
			),
		]);
		schema.add_schema("temp");
		assert!(schema.table(&ObjectId::main("items")).is_some());
		assert!(schema.table(&ObjectId::new("MAIN", "ITEMS")).is_some());
		assert!(schema.table(&ObjectId::main("v")).is_none());
		assert!(
			schema
				.relation(&ObjectId::main("V"))
				.is_some_and(|r| r.is_view())
		);
		assert_eq!(schema.objects("main").unwrap().indices.len(), 1);
		assert_eq!(schema.trigger(&ObjectId::main("tr")).unwrap().table, "Items");
		assert!(schema.objects("temp").unwrap().is_empty());

		let mut asked = Vec::new();
		schema.fill_columns(|id| {
			asked.push(id.to_string());
			vec![(String::from("x"), String::new())]
		});
		asked.sort();
		assert_eq!(asked, ["aux.b", "v"]);
		assert_eq!(schema.view(&ObjectId::main("v")).unwrap().fields[0].name, "x");

		let names: Vec<String> = schema
			.browsables()
			.iter()
			.map(ToString::to_string)
			.collect();
		assert_eq!(names, ["Items", "v", "aux.b"]);
	}

	#[test]
	fn rowid_columns_and_pk_edits() {
		let mut t = Table::new("t");
		t.fields = vec![Field::new("a", "INTEGER"), Field::new("b", "TEXT")];
		assert_eq!(t.rowid_columns(), ["_rowid_"]);
		t.add_to_primary_key("a");
		t.add_to_primary_key("b");
		t.without_rowid = true;
		assert_eq!(t.rowid_columns(), ["a", "b"]);
		t.rename_column_in_constraints("b", "c");
		assert_eq!(t.rowid_columns(), ["a", "c"]);
		t.remove_column_from_constraints("A");
		t.remove_from_primary_key("c");
		assert!(t.primary_key().is_none());
	}
}
