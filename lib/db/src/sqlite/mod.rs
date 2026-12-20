//! The database engine behind Tern's SQLite block: everything the block does
//! to a database, without a UI.
//!
//! - [`conn::Conn`] owns one SQLite connection: opening (read-only, new, in
//!   memory, or a Parquet file as a [`parquet`](crate::parquet) table in
//!   memory, a module every connection has), attaching, the savepoints every
//!   edit happens in (write, revert, undo), pragmas, record edits, extensions,
//!   the `REGEXP` function and the log of every statement it runs.
//! - [`ops`] is what a view asks of its engine, as data: [`ops::Op`]s in,
//!   [`ops::Event`]s out, under tickets, through an [`ops::Engine`]; it builds
//!   on every target, the engine itself natively.
//! - [`engine::Session`] runs ops on a connection; [`worker::Db`] runs one on
//!   its own thread: the UI hands it ops and takes their events once the
//!   window's wake fires; a running statement can be interrupted.
//! - [`schema`] models tables, fields, constraints, indices, views and
//!   triggers, parsed from their `CREATE` statements ([`parse`] over [`lexer`])
//!   and generating them back; [`alter`] rebuilds a table into a new definition
//!   the way SQLite's documentation prescribes.
//! - [`run`] executes scripts statement by statement (Execute SQL); [`query`]
//!   and [`filter`] build the browsed table's filtered, sorted `SELECT`;
//!   [`regex`](crate::sqlite::regex) is the PCRE-style dialect `REGEXP`,
//!   filters and Find and Replace ([`find`]) share; [`rows`] caches its pages;
//!   [`data`] tells text, JSON, XML, images and binary apart; [`format`] holds
//!   display and conditional formats.
//! - [`import`] and [`export`] move data in and out (CSV through
//!   [`crate::csv`], JSON, SQL dumps); [`project`] is the state DB4S keeps in
//!   `.sqbpro` files.
//!
//! Generated SQL quotes names through [`ident`].

pub mod alter;
pub mod conn;
pub mod data;
#[cfg(native)]
mod duckdb;
#[cfg(native)]
pub mod engine;
mod error;
pub mod export;
pub mod filter;
pub mod find;
pub mod format;
pub mod ident;
pub mod import;
pub mod keywords;
pub mod lexer;
pub mod ops;
pub mod parse;
pub mod project;
pub mod query;
#[cfg(native)]
pub mod regex;
pub mod rows;
pub mod run;
pub mod schema;
pub mod value;
#[cfg(native)]
pub mod worker;

pub use error::{Error, Result};
pub use ident::ObjectId;
pub use value::{Class, Value};
#[cfg(native)]
pub use worker::Db;
