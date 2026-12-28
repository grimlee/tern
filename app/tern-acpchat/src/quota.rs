//! An optional property of a chat's dock. A retained surface carries the
//! latest reading through the normal attach and reconnect paths. No raw
//! authentication record, history or transcript needs to go with it.

use serde::{Deserialize, Serialize};

/// The private dock property shared by the chat and its window.
pub const PROP: &str = "ternQuota";

/// One agent's reading for a single account.
#[derive(Debug, Deserialize, Serialize)]
pub struct Snapshot {
	/// The existing usage widget id, without its prefix.
	pub provider: String,
	/// Agent's display name.
	pub name:     String,
	/// Unix milliseconds, pinned when the agent reported these meters.
	pub at:       u64,
	/// The email the agent disclosed at that time, if any.
	pub account:  Option<String>,
	/// The signed-in account's plan.
	pub plan:     Option<String>,
	/// The agent's measurements, never pooled across accounts.
	pub meters:   Vec<Meter>,
}

/// A limit as measured by an agent.
#[derive(Debug, Deserialize, Serialize)]
pub struct Meter {
	/// The pool's display label, for agents with several allowances.
	pub pool:      Option<String>,
	/// The measurement's own name.
	pub label:     Option<String>,
	/// An ISO 8601 duration, when this is a timed window.
	pub window:    Option<String>,
	/// Fraction spent.
	pub used:      f64,
	/// Next reset in Unix seconds.
	pub reset:     Option<i64>,
	/// Whether the agent reports a hard stop.
	pub exhausted: bool,
}
