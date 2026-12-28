//! The browsed table's `SELECT` and `COUNT` statements (DB4S `sqlb::Query`).
//!
//! A [`Query`] is one table or view as Browse Data shows it: its columns
//! (each optionally through a display-format expression), the columns that
//! identify a row (the rowid, a `WITHOUT ROWID` table's primary key, or a
//! view's pseudo primary key), per-column filters, global filter terms and
//! a multi-column sort. [`Query::select_sql`] and [`Query::count_sql`] are
//! what the grid pages through ([`crate::sqlite::conn::Conn::fetch`]) and
//! counts; exports and "Save as view" reuse [`Query::select_sql`] without the
//! rowid.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::sqlite::{Value, filter, ident, ident::ObjectId};

/// The SQL function that packs several rowid columns into one value.
///
/// DB4S's `sqlb_make_single_value`, registered on every connection by
/// [`crate::sqlite::conn::Conn`]. Each argument as `<byte length>:<text>`,
/// concatenated.
pub const MAKE_SINGLE_VALUE: &str = "sqlb_make_single_value";

/// The rowid column name DB4S uses for tables with a rowid and for views
/// without a pseudo primary key.
pub const ROWID: &str = "_rowid_";

/// The expression identifying a row: the quoted column for one rowid
/// column, [`MAKE_SINGLE_VALUE`] over all of them for several. The browse
/// query selects it first; record edits compare it in their `WHERE`.
pub fn rowid_expr(columns: &[String]) -> String {
	match columns {
		[one] => ident::quote(one),
		many => {
			let args: Vec<String> = many.iter().map(|c| ident::quote(c)).collect();
			format!("{MAKE_SINGLE_VALUE}({})", args.join(","))
		},
	}
}

/// What [`MAKE_SINGLE_VALUE`] returns for these values, so the UI can build
/// a composite rowid (after editing a primary-key column) without asking
/// SQLite. `NULL` packs as `0:`.
pub fn rowid_value(values: &[Value]) -> String {
	let mut out = String::new();
	for value in values {
		let text = value.text();
		out.push_str(text.len().format_into(&mut std::fmt::NumBuffer::new()));
		out.push(':');
		out.push_str(&text);
	}
	out
}

/// Which way a sort column runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
	/// Smallest first.
	#[default]
	Ascending,
	/// Largest first.
	Descending,
}

impl Direction {
	/// The other way.
	#[must_use]
	pub const fn flipped(self) -> Self {
		match self {
			Self::Ascending => Self::Descending,
			Self::Descending => Self::Ascending,
		}
	}

	/// `ASC` or `DESC`.
	pub const fn sql(self) -> &'static str {
		match self {
			Self::Ascending => "ASC",
			Self::Descending => "DESC",
		}
	}
}

/// One `ORDER BY` term: a column (quoted when written) or an expression
/// (written as is). Persisted in projects as a table's sort.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OrderBy {
	/// The column name, or the expression when [`Self::is_expression`].
	pub expr:          String,
	/// Whether [`Self::expr`] is SQL rather than a column name.
	pub is_expression: bool,
	/// The direction.
	pub direction:     Direction,
}

impl OrderBy {
	/// Sorting by a column.
	pub fn column(name: impl Into<String>, direction: Direction) -> Self {
		Self { expr: name.into(), is_expression: false, direction }
	}

	/// Sorting by an SQL expression.
	pub fn expression(expr: impl Into<String>, direction: Direction) -> Self {
		Self { expr: expr.into(), is_expression: true, direction }
	}

	/// The term: `"col" ASC`, `expr DESC`.
	pub fn sql(&self) -> String {
		let expr = if self.is_expression {
			self.expr.clone()
		} else {
			ident::quote(&self.expr)
		};
		format!("{expr} {}", self.direction.sql())
	}
}

/// The sort after a click on `column`'s header.
///
/// DB4S `TableBrowser::headerClicked`. A plain click sorts by that column
/// alone, flipping it when it already was the only sort column; an
/// additive click (⌘-click) flips the column if present, else appends it
/// ascending.
pub fn click_sort(sort: &mut Vec<OrderBy>, column: &str, additive: Additive) {
	match additive {
		Additive::Yes => match sort.iter_mut().find(|o| o.expr == column) {
			Some(o) => o.direction = o.direction.flipped(),
			None => sort.push(OrderBy::column(column, Direction::Ascending)),
		},
		Additive::No => match sort.as_mut_slice() {
			[only] if only.expr == column => only.direction = only.direction.flipped(),
			_ => *sort = vec![OrderBy::column(column, Direction::Ascending)],
		},
	}
}

/// Whether a header click adds to the sort ([`click_sort`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Additive {
	/// Plain click: replace the sort.
	No,
	/// Modifier click: add to (or flip within) the sort.
	Yes,
}

/// A browsed table or view with its filters, sort and display formats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
	/// The table's text encoding (`None`: the database's own), which
	/// filter operands are written in so they compare with the bytes the
	/// table stores; set it before the filters ([`Self::apply_settings`]
	/// does).
	pub encoding: Option<&'static encoding_rs::Encoding>,
	/// The table or view.
	pub table:    ObjectId,
	/// Whether it is a view (its rowid is only real with a pseudo primary
	/// key).
	pub is_view:  bool,
	/// Its columns, in table order.
	pub columns:  Vec<String>,
	/// The columns identifying a row: `[_rowid_]`, a `WITHOUT ROWID`
	/// table's primary key, or a view's pseudo primary key.
	pub rowid:    Vec<String>,
	/// Display-format expressions by column name (only non-default ones).
	pub formats:  BTreeMap<String, String>,
	/// Per-column filter conditions (SQL, from [`filter::to_sql_condition`])
	/// by column name.
	pub filters:  BTreeMap<String, String>,
	/// Global filter conditions: each must hold for at least one column.
	pub global:   Vec<String>,
	/// The sort.
	pub order:    Vec<OrderBy>,
}

impl Query {
	/// Browsing `table` with `columns`, rowid `_rowid_`, nothing filtered.
	pub fn new(table: ObjectId, columns: Vec<String>) -> Self {
		let rowid = if table.is_duckdb() {
			Vec::new()
		} else {
			vec![ROWID.to_owned()]
		};
		Self { table, columns, rowid, ..Self::default() }
	}

	/// Browsing a table or view from the schema: its fields, view flag and
	/// rowid columns (DB4S `SqliteTableModel::setQuery`).
	pub fn for_relation(table: ObjectId, relation: crate::sqlite::schema::Relation<'_>) -> Self {
		let columns = relation.fields().iter().map(|f| f.name.clone()).collect();
		let mut query = Self::new(table, columns);
		query.is_view = relation.is_view();
		if !query.table.is_duckdb()
			&& let Some(t) = relation.as_table()
		{
			query.rowid = t.rowid_columns();
		}
		query
	}

	/// Applies a table's saved browse settings (DB4S
	/// `TableBrowser::buildQuery`): sort, column filters, global filter
	/// terms, display formats (keyed by 1-based field index) and, for
	/// views, the pseudo primary key (`unlock_view_pk`, comma-separated;
	/// empty means `_rowid_`). `escape` is the LIKE escape setting,
	/// `encoding` the table's effective text encoding (its own, else the
	/// project default; the one its rows are decoded with).
	pub fn apply_settings(
		&mut self,
		settings: &crate::sqlite::project::BrowseSettings,
		escape: Option<char>,
		encoding: Option<&'static encoding_rs::Encoding>,
	) {
		self.encoding = if self.table.is_duckdb() {
			None
		} else {
			encoding
		};
		self.order.clone_from(&settings.sort);
		if self.table.is_duckdb() {
			self
				.order
				.retain(|o| o.is_expression || self.columns.contains(&o.expr));
		}
		self.filters.clear();
		for (column, text) in &settings.filters {
			self.set_filter(column, text, escape);
		}
		self.set_global_filter(&settings.global_filters, escape);
		self.formats.clear();
		for (i, column) in self.columns.clone().iter().enumerate() {
			if let Some(expr) = settings.display_formats.get(&(i + 1)) {
				self.set_format(column, expr);
			}
		}
		if self.is_view {
			self.set_pseudo_pk(
				settings
					.unlock_view_pk
					.split(',')
					.filter(|c| !c.is_empty())
					.map(str::to_owned)
					.collect(),
			);
		}
	}

	/// Sets `column`'s filter from its filter text (empty or matching
	/// nothing removes it; DB4S `updateFilter`), its operand in
	/// [`Self::encoding`].
	pub fn set_filter(&mut self, column: &str, text: &str, escape: Option<char>) {
		if self.table.is_duckdb() && !self.columns.iter().any(|c| c == column) {
			self.filters.remove(column);
			return;
		}
		match filter::to_sql_condition(text, escape, self.encoding) {
			Some(condition) => {
				self.filters.insert(column.to_owned(), condition);
			},
			None => {
				self.filters.remove(column);
			},
		}
	}

	/// Sets the global filter from its terms ([`filter::global_terms`]);
	/// terms that filter nothing (`%`) are left out.
	pub fn set_global_filter(&mut self, terms: &[String], escape: Option<char>) {
		self.global = terms
			.iter()
			.filter_map(|t| filter::to_sql_condition(t, escape, self.encoding))
			.collect();
	}

	/// Sets `column`'s display format; an empty expression or the plain
	/// quoted column clears it.
	pub fn set_format(&mut self, column: &str, expr: &str) {
		if expr.is_empty() || expr == self.quote(column) {
			self.formats.remove(column);
		} else {
			self.formats.insert(column.to_owned(), expr.to_owned());
		}
	}

	/// Sets a view's pseudo primary key (DB4S `setPseudoPk`); empty means
	/// `_rowid_` (not editable). Ignored for tables.
	pub fn set_pseudo_pk(&mut self, columns: Vec<String>) {
		if self.is_view && !self.table.is_duckdb() {
			self.rowid = if columns.is_empty() {
				vec![ROWID.to_owned()]
			} else {
				columns
			};
		}
	}

	/// Whether the rowid columns are something other than the implicit
	/// rowid (DB4S `hasCustomRowIdColumn`): a pseudo primary key on a view,
	/// or a `WITHOUT ROWID` table's key.
	pub fn has_custom_rowid(&self) -> bool {
		!self.table.is_duckdb()
			&& !matches!(self.rowid.as_slice(), [one] if one == "rowid" || one == ROWID)
	}

	/// Whether rows can be edited through this query: tables always, views
	/// only with a pseudo primary key (DB4S `isEditable` without the
	/// per-cell checks).
	pub fn is_editable(&self) -> bool {
		!self.table.is_duckdb() && (!self.is_view || self.has_custom_rowid())
	}

	/// The rowid column's header: the rowid columns joined with commas.
	pub fn rowid_header(&self) -> String {
		self.rowid.join(",")
	}

	fn quote(&self, name: &str) -> String {
		if self.table.is_duckdb() {
			ident::quote_double(name)
		} else {
			ident::quote(name)
		}
	}

	/// The expression a column is read through: its display format, else
	/// the quoted name.
	pub fn column_expr(&self, column: &str) -> String {
		self
			.formats
			.get(column)
			.cloned()
			.unwrap_or_else(|| self.quote(column))
	}

	/// The relation every row of which the query shows (it filters none),
	/// which an engine may count without reading them
	/// ([`crate::sqlite::ops::Op::Count`]).
	pub fn whole(&self) -> Option<&ObjectId> {
		(self.filters.is_empty() && self.global.is_empty()).then_some(&self.table)
	}

	/// The `WHERE` clause (empty without filters): every column filter
	/// AND-ed, then each global term as an OR over the rowid and every
	/// column, AND-ed (DB4S `buildWherePart`). Filters compare the
	/// displayed (formatted) value.
	pub fn where_sql(&self) -> String {
		let mut parts: Vec<String> = self
			.filters
			.iter()
			.map(|(column, cond)| self.predicate(&self.column_expr(column), cond))
			.collect();
		if !self.global.is_empty() {
			let columns = self.global_columns();
			for cond in &self.global {
				let any: Vec<String> = columns.iter().map(|c| self.predicate(c, cond)).collect();
				parts.push(format!("({})", any.join(" OR ")));
			}
		}
		if parts.is_empty() {
			String::new()
		} else {
			format!("WHERE {}", parts.join(" AND "))
		}
	}

	fn predicate(&self, expr: &str, cond: &str) -> String {
		if self.table.is_duckdb() {
			if let Some(pattern) = cond.strip_prefix("REGEXP ") {
				return format!("regexp_matches(CAST(({expr}) AS VARCHAR), {pattern})");
			}
			if cond.starts_with("LIKE ")
				|| cond.starts_with("NOT LIKE ")
				|| matches!(cond, "= ''" | "<> ''")
			{
				return format!("CAST(({expr}) AS VARCHAR) {cond}");
			}
		}
		format!("{expr} {cond}")
	}

	/// The expressions the global filter searches: the real rowid columns
	/// not already shown, then every column (through its format).
	fn global_columns(&self) -> Vec<String> {
		let mut out = Vec::with_capacity(self.columns.len() + self.rowid.len());
		if !self.is_view || self.has_custom_rowid() {
			out.extend(
				self
					.rowid
					.iter()
					.filter(|r| !self.columns.contains(r))
					.map(|r| ident::quote(r)),
			);
		}
		out.extend(self.columns.iter().map(|c| self.column_expr(c)));
		out
	}

	/// The `SELECT` the grid pages through (DB4S `buildQuery`). With
	/// `rowid`, the first column is the row's identity ([`rowid_expr`];
	/// `NULL` for a view without a pseudo primary key). Columns are `*`
	/// unless a display format is set, then each column, formatted ones as
	/// `expr AS "name"`.
	pub fn select_sql(&self, rowid: bool) -> String {
		let mut select = Vec::with_capacity(self.columns.len() + 1);
		if rowid {
			select.push(if self.table.is_duckdb() {
				let mut alias = String::from("__tern_browse_row_key");
				while self.columns.iter().any(|c| c.eq_ignore_ascii_case(&alias)) {
					alias.push('_');
				}
				format!("CAST(NULL AS BIGINT) AS {}", self.quote(&alias))
			} else if self.is_view && !self.has_custom_rowid() {
				String::from("NULL")
			} else {
				rowid_expr(&self.rowid)
			});
		}
		if self.formats.is_empty() || self.columns.is_empty() {
			select.push(String::from("*"));
		} else {
			for column in &self.columns {
				select.push(match self.formats.get(column) {
					Some(expr) => format!("{expr} AS {}", self.quote(column)),
					None => self.quote(column),
				});
			}
		}
		let mut sql = format!("SELECT {} FROM {}", select.join(","), self.table.qualified());
		let filter = self.where_sql();
		if !filter.is_empty() {
			sql.push(' ');
			sql.push_str(&filter);
		}
		if !self.order.is_empty() {
			let order: Vec<String> = self
				.order
				.iter()
				.map(|o| {
					if self.table.is_duckdb() && !o.is_expression {
						format!("{} {}", self.quote(&o.expr), o.direction.sql())
					} else {
						o.sql()
					}
				})
				.collect();
			sql.push_str(" ORDER BY ");
			sql.push_str(&order.join(","));
		}
		sql
	}

	/// The filtered row count (DB4S `buildCountQuery`).
	pub fn count_sql(&self) -> String {
		let mut sql = format!("SELECT COUNT(*) FROM {}", self.table.qualified());
		let filter = self.where_sql();
		if !filter.is_empty() {
			sql.push(' ');
			sql.push_str(&filter);
		}
		sql
	}
}

#[cfg(test)]
mod tests {
	use rusqlite::Connection;

	use super::{Additive, Direction, OrderBy, Query, click_sort, rowid_expr, rowid_value};
	use crate::sqlite::{ObjectId, Value, filter};

	fn query() -> Query {
		Query::new(ObjectId::main("t"), vec!["a".into(), "b c".into()])
	}

	fn db() -> Connection {
		let db = Connection::open_in_memory().unwrap();
		db.execute_batch(
			"CREATE TABLE t(a INTEGER, \"b c\" TEXT);
			 INSERT INTO t VALUES (1,'x'),(2,'y'),(3,'xy'),(13,NULL);
			 CREATE VIEW v AS SELECT a, \"b c\" FROM t;
			 CREATE TABLE w(k1, k2, v, PRIMARY KEY(k1, k2)) WITHOUT ROWID;
			 INSERT INTO w VALUES ('p', 1, 'one'), ('q', 22, 'two');",
		)
		.unwrap();
		db.create_scalar_function(
			super::MAKE_SINGLE_VALUE,
			-1,
			rusqlite::functions::FunctionFlags::SQLITE_UTF8
				| rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
			|ctx| {
				let values: Vec<Value> = (0..ctx.len())
					.map(|i| ctx.get::<Value>(i))
					.collect::<Result<_, _>>()?;
				Ok(rowid_value(&values))
			},
		)
		.unwrap();
		db
	}

	fn rows(db: &Connection, sql: &str) -> Vec<Vec<Value>> {
		let mut stmt = db.prepare(sql).unwrap();
		let n = stmt.column_count();
		stmt
			.query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect())
			.unwrap()
			.map(Result::unwrap)
			.collect()
	}

	#[test]
	fn plain_table_selects_rowid_and_star() {
		let q = query();
		assert_eq!(q.select_sql(true), r#"SELECT "_rowid_",* FROM "main"."t""#);
		assert_eq!(q.select_sql(false), r#"SELECT * FROM "main"."t""#);
		assert_eq!(q.count_sql(), r#"SELECT COUNT(*) FROM "main"."t""#);
		assert_eq!(rows(&db(), &q.select_sql(true)).len(), 4);
	}

	#[test]
	fn filters_and_sort_shape_the_statement() {
		let mut q = query();
		q.set_filter("a", ">1", Some('\\'));
		q.set_filter("b c", "x", Some('\\'));
		q.order = vec![
			OrderBy::column("a", Direction::Descending),
			OrderBy::expression("length(\"b c\")", Direction::Ascending),
		];
		assert_eq!(
			q.select_sql(true),
			r#"SELECT "_rowid_",* FROM "main"."t" WHERE "a" > 1 AND "b c" LIKE '%x%' ESCAPE '\' ORDER BY "a" DESC,length("b c") ASC"#
		);
		assert_eq!(rows(&db(), &q.select_sql(false)), vec![vec![
			Value::Integer(3),
			Value::Text("xy".into())
		]]);
		q.set_filter("a", "", None);
		assert_eq!(q.filters.len(), 1);
		assert_eq!(
			q.count_sql(),
			r#"SELECT COUNT(*) FROM "main"."t" WHERE "b c" LIKE '%x%' ESCAPE '\'"#
		);
	}

	#[test]
	fn global_filter_ors_columns_and_ands_terms() {
		let mut q = query();
		q.set_global_filter(&filter::global_terms(" 1  x "), None);
		assert_eq!(
			q.where_sql(),
			r#"WHERE ("_rowid_" LIKE '%1%' OR "a" LIKE '%1%' OR "b c" LIKE '%1%') AND ("_rowid_" LIKE '%x%' OR "a" LIKE '%x%' OR "b c" LIKE '%x%')"#
		);
		// Rows 1 ('x') and 13 (rowid 4, a 13 contains 1, but "b c" NULL so no x).
		let got = rows(&db(), &q.select_sql(false));
		assert_eq!(got, vec![vec![Value::Integer(1), Value::Text("x".into())]]);
		q.set_global_filter(&["%".into()], None);
		assert_eq!(q.where_sql(), "");
	}

	#[test]
	fn display_formats_select_every_column_and_filter_formatted_values() {
		let mut q = query();
		q.set_format("a", "printf('0x%x', \"a\")");
		q.set_filter("a", "=0xd", None);
		assert_eq!(
			q.select_sql(true),
			r#"SELECT "_rowid_",printf('0x%x', "a") AS "a","b c" FROM "main"."t" WHERE printf('0x%x', "a") = '0xd'"#
		);
		assert_eq!(rows(&db(), &q.select_sql(false)), vec![vec![
			Value::Text("0xd".into()),
			Value::Null
		]]);
		q.set_format("a", "\"a\"");
		assert!(q.formats.is_empty());
	}

	#[test]
	fn views_select_null_until_a_pseudo_pk_is_set() {
		let mut q = Query::new(ObjectId::main("v"), vec!["a".into(), "b c".into()]);
		q.is_view = true;
		assert!(!q.is_editable());
		assert_eq!(q.select_sql(true), r#"SELECT NULL,* FROM "main"."v""#);
		q.set_global_filter(&["y".into()], None);
		assert_eq!(q.where_sql(), r#"WHERE ("a" LIKE '%y%' OR "b c" LIKE '%y%')"#);
		assert_eq!(rows(&db(), &q.select_sql(true)).len(), 2);
		q.set_pseudo_pk(vec!["a".into()]);
		assert!(q.is_editable());
		assert_eq!(q.rowid_header(), "a");
		assert_eq!(
			q.select_sql(true),
			r#"SELECT "a",* FROM "main"."v" WHERE ("a" LIKE '%y%' OR "b c" LIKE '%y%')"#
		);
		q.set_pseudo_pk(Vec::new());
		assert_eq!(q.rowid, vec!["_rowid_".to_owned()]);
	}

	#[test]
	fn composite_rowids_pack_into_one_value() {
		let mut q = Query::new(ObjectId::main("w"), vec!["k1".into(), "k2".into(), "v".into()]);
		q.rowid = vec!["k1".into(), "k2".into()];
		assert!(q.is_editable());
		assert_eq!(
			q.select_sql(true),
			r#"SELECT sqlb_make_single_value("k1","k2"),* FROM "main"."w""#
		);
		let got = rows(&db(), &q.select_sql(true));
		assert_eq!(got[1][0], Value::Text("1:q2:22".into()));
		assert_eq!(rowid_value(&[Value::Text("q".into()), Value::Integer(22)]), "1:q2:22");
		assert_eq!(rowid_value(&[Value::Null, Value::Text("é".into())]), "0:2:é");
		let edit = format!("SELECT v FROM w WHERE {} = '1:p1:1'", rowid_expr(&q.rowid));
		assert_eq!(rows(&db(), &edit), vec![vec![Value::Text("one".into())]]);
		// Key columns are shown already, so the global filter does not repeat
		// them.
		q.set_global_filter(&["o".into()], None);
		assert_eq!(q.where_sql(), r#"WHERE ("k1" LIKE '%o%' OR "k2" LIKE '%o%' OR "v" LIKE '%o%')"#);
	}

	#[test]
	fn attached_tables_are_qualified() {
		let q = Query::new(ObjectId::new("aux", "t"), vec!["a".into()]);
		assert_eq!(q.count_sql(), r#"SELECT COUNT(*) FROM "aux"."t""#);
	}

	#[test]
	fn header_clicks_build_the_sort_like_db4s() {
		let mut sort = Vec::new();
		click_sort(&mut sort, "a", Additive::No);
		assert_eq!(sort, vec![OrderBy::column("a", Direction::Ascending)]);
		click_sort(&mut sort, "a", Additive::No);
		assert_eq!(sort[0].direction, Direction::Descending);
		click_sort(&mut sort, "b", Additive::Yes);
		click_sort(&mut sort, "a", Additive::Yes);
		assert_eq!(sort, vec![
			OrderBy::column("a", Direction::Ascending),
			OrderBy::column("b", Direction::Ascending)
		]);
		click_sort(&mut sort, "a", Additive::No);
		assert_eq!(sort, vec![OrderBy::column("a", Direction::Ascending)]);
	}
	#[test]
	fn duckdb_browse_filters_and_hides_only_synthetic_key() {
		let db = duckdb::Connection::open_in_memory().unwrap();
		db.execute_batch(
			"CREATE TABLE t(a INTEGER, \"_rowid_\" INTEGER, \"__TERN_BROWSE_ROW_KEY\" VARCHAR, \"b \
			 c\" VARCHAR);
			INSERT INTO t VALUES (1,20,'K','alpha'),(2,10,'L','beta'),(13,30,'M','alpha');",
		)
		.unwrap();
		let cat: String = db
			.query_row("SELECT current_database()", [], |r| r.get(0))
			.unwrap();
		let mut id = ObjectId::main("t");
		id.duckdb =
			Some(crate::sqlite::ident::DuckNamespace { catalog: cat, schema: "main".into() });
		let mut q = Query::new(id, vec![
			"a".into(),
			"_rowid_".into(),
			"__TERN_BROWSE_ROW_KEY".into(),
			"b c".into(),
		]);
		assert!(q.rowid.is_empty());
		assert!(!q.is_editable());
		q.set_filter("a", "1", None);
		q.set_global_filter(&["/alpha/".into()], None);
		q.order = vec![OrderBy::column("_rowid_", Direction::Descending)];
		let count: i64 = db.query_row(&q.count_sql(), [], |r| r.get(0)).unwrap();
		assert_eq!(count, 2);
		let row: (Option<i64>, i64, i64, String, String) = db
			.query_row(&q.select_sql(true), [], |r| {
				Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
			})
			.unwrap();
		assert_eq!(row, (None, 13, 30, "M".into(), "alpha".into()));
		let exported: (i64, i64) = db
			.query_row(&q.select_sql(false), [], |r| Ok((r.get(0)?, r.get(1)?)))
			.unwrap();
		assert_eq!(exported, (13, 30));
		q.set_format("a", "concat('prefix WHERE \"a\" LIKE ', CAST(\"a\" AS VARCHAR))");
		q.set_filter("a", "prefix WHERE \"a\" LIKE 13", None);
		let count: i64 = db.query_row(&q.count_sql(), [], |r| r.get(0)).unwrap();
		assert_eq!(count, 1);
	}
}
