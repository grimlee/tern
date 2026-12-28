//! The agent's release notes: the card a new chat shows once after the agent
//! was updated, and `/changelog`.
//!
//! The version whose notes were seen last is kept per agent in
//! `<state dir>/versions/<agent>`, replaced whole on every write, so chats
//! starting together leave one of their versions there. Versions and notes
//! are read on a thread; the chat takes what it found in [`App::drain_news`].

use std::{
	ffi::OsStr,
	fs,
	path::{Path, PathBuf},
};

use flume::{Receiver, TryRecvError};
use stencil_acp::{
	Dirs,
	catalog::Agent,
	news::{self, Fetch, Notes, Source, Version},
	registry,
};
use stencil_thread::{Builder, Qos};

use super::{App, CLAUDE};
use crate::{
	Start,
	model::{Entry, Tone},
};

/// Claude Code's switch for traffic beyond the conversation.
const CLAUDE_QUIET: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";

/// The release notes being read.
pub(super) struct News {
	/// How they are downloaded.
	pub(super) fetch:  Fetch,
	/// What the launch's check finds.
	pub(super) launch: Option<Receiver<Notes>>,
	/// What `/changelog` gets: `None` when the notes can't be loaded.
	pub(super) asked:  Option<Receiver<Option<Notes>>>,
	/// The launch's check was made or skipped: there is one per chat.
	checked:           bool,
}

impl News {
	/// Nothing read yet; downloads name Tern `version`.
	pub(super) fn new(version: &str) -> Self {
		Self {
			fetch:   news::http(format!("Tern/{version}")),
			launch:  None,
			asked:   None,
			checked: false,
		}
	}

	/// Another session replaces the launch's: its card no longer belongs in
	/// the transcript.
	pub(super) fn forget(&mut self) {
		self.launch = None;
	}
}

/// What reading an agent's release notes takes.
struct Reader {
	agent:    Agent,
	/// The version `initialize` reported, or empty.
	reported: String,
	source:   Source,
	dirs:     Dirs,
	fetch:    Fetch,
}

impl Reader {
	/// The notes above `seen` up to `current`, or `current`'s and those of the
	/// releases before it; an error is a failed download, already logged.
	fn notes(&self, current: &Version, seen: Option<&Version>) -> Result<Option<Notes>, ()> {
		news::notes(&self.agent.id, self.source, &self.dirs, current, seen, &self.fetch).map_err(
			|error| tracing::info!(agent = %self.agent.id, %error, "cannot load the release notes"),
		)
	}

	/// The notes of the releases since the version in the file `seen`, which
	/// moves to the installed version when that is no update (a first run, an
	/// older version). After an update it stays until notes show: the
	/// installed version's may be published later.
	fn unseen(&self, seen: &Path) -> Option<Notes> {
		let version = news::installed(&self.agent, &self.reported)?;
		let last = last_seen(seen);
		if let Some(last) = &last
			&& version > *last
		{
			return self.notes(&version, Some(last)).ok().flatten();
		}
		if last.as_ref() != Some(&version) {
			record(seen, &version);
		}
		None
	}
}

/// The version in the file `seen`.
fn last_seen(seen: &Path) -> Option<Version> {
	news::version(&fs::read_to_string(seen).ok()?)
}

/// Writes `version` to the file `seen`.
fn record(seen: &Path, version: &Version) {
	if let Err(error) = registry::write_atomic(seen, version.to_string().as_bytes()) {
		tracing::warn!(path = %seen.display(), %error, "cannot save the agent's last seen version");
	}
}

/// Whether agent `id` asked for no traffic of its own accord: Claude Code
/// with [`CLAUDE_QUIET`] set to `value`.
pub(super) fn quiet(id: &str, value: Option<&OsStr>) -> bool {
	id == CLAUDE && value.is_some_and(|value| !value.is_empty())
}

impl App {
	/// Where the agent's last seen version is kept.
	pub(super) fn seen_path(&self) -> PathBuf {
		self
			.launch
			.state_dir
			.join("versions")
			.join(&self.launch.agent.id)
	}

	/// What reads this agent's notes; `None` when it publishes none.
	fn news_reader(&self) -> Option<Reader> {
		let agent = &self.launch.agent;
		Some(Reader {
			agent:    agent.clone(),
			reported: self.agent.version.clone(),
			source:   agent.news()?,
			dirs:     self.launch.dirs.clone(),
			fetch:    self.news.fetch.clone(),
		})
	}

	/// Sends what `read` returns, if anything, from a thread of its own.
	fn read_news<T: Send + 'static>(
		&self,
		read: impl FnOnce() -> Option<T> + Send + 'static,
	) -> Option<Receiver<T>> {
		let (tx, rx) = flume::bounded(1);
		let wake = self.wake();
		Builder::new("acp-news", Qos::Utility)
			.spawn(move || {
				if let Some(found) = read() {
					let _ = tx.send(found);
					wake.wake();
				}
			})
			.map_err(|error| tracing::warn!(%error, "cannot read the release notes"))
			.ok()?;
		Some(rx)
	}

	/// Looks, once per chat and only as it launches with a new session, for
	/// notes the user hasn't seen.
	pub(super) fn check_news(&mut self) {
		if std::mem::replace(&mut self.news.checked, true)
			|| !self.launch.whats_new
			|| self.launch.start != Start::New
			|| quiet(&self.launch.agent.id, std::env::var_os(CLAUDE_QUIET).as_deref())
		{
			return;
		}
		let Some(reader) = self.news_reader() else {
			return;
		};
		let seen = self.seen_path();
		self.news.launch = self.read_news(move || reader.unseen(&seen));
	}

	/// `/changelog`: reads the installed version's notes and those of the
	/// releases before it.
	pub(super) fn ask_news(&mut self) {
		if self.news.asked.is_some() {
			return;
		}
		let Some(reader) = self.news_reader() else {
			return;
		};
		self.news.asked = self.read_news(move || {
			Some(
				news::installed(&reader.agent, &reader.reported)
					.and_then(|version| reader.notes(&version, None).ok()?),
			)
		});
	}

	/// Shows the notes that were read. While a card would move the composer
	/// under a draft they wait, unread, for the input that sends or clears it.
	pub(super) fn drain_news(&mut self) {
		if self.drafting() && self.transcript.opening() {
			return;
		}
		match self.news.launch.as_ref().map(Receiver::try_recv) {
			Some(Ok(notes)) => {
				self.news.launch = None;
				let seen = self.seen_path();
				// Only the newest version shown counts as seen: the installed one
				// may not be listed yet. It stays unseen when the card comes too
				// late, so the next new chat shows it, unless another chat did.
				let version = notes.version.clone();
				if !self.prompted()
					&& last_seen(&seen).is_none_or(|last| last < version)
					&& self.transcript.introduce(Entry::News(Some(notes)))
				{
					record(&seen, &version);
					self.screen.dirty = true;
				}
			},
			Some(Err(TryRecvError::Disconnected)) => self.news.launch = None,
			Some(Err(TryRecvError::Empty)) | None => {},
		}
		let asked = match self.news.asked.as_ref().map(Receiver::try_recv) {
			Some(Ok(notes)) => notes,
			Some(Err(TryRecvError::Disconnected)) => None,
			Some(Err(TryRecvError::Empty)) | None => return,
		};
		self.news.asked = None;
		self.screen.dirty = true;
		if let Some(notes) = asked {
			self.transcript.show_news(notes);
		} else {
			self
				.transcript
				.notice(Tone::Info, stencil_i18n::tr!("app_news.couldn_t_load", agent = self.name()));
		}
	}

	/// Whether the composer holds something unsent.
	fn drafting(&self) -> bool {
		let composer = &self.draft.composer;
		!composer.text.is_empty() || !composer.attachments().is_empty()
	}

	/// Whether the user sent a prompt that isn't in the transcript: it waits
	/// for the session, a sign-in or the launch.
	const fn prompted(&self) -> bool {
		self.launch.prompt.is_some()
			|| !self.prompts.queue.is_empty()
			|| self.sign_in.resend.is_some()
	}
}
