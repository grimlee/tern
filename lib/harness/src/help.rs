//! `<app> help` and `<app> help dev`: the app's own commands ([`Help`])
//! first, the runtime's after them, as wrapped two-column tables.
//!
//! `help` is for people running the app: its command lines and environment,
//! plus `register` / `unregister`. `help dev` is the developer tooling every
//! app shares: the control endpoint, `shot`, `serve`, `ctl`, `bundle`, and
//! the forms of every command set the app's drivers run
//! ([`Commands::of`]): the runtime's control and scenario commands, its
//! extensions' and its world commands.
//!
//! On a terminal ([`style::color`]) the pages are styled in the command
//! line's palette: titles and headers bold magenta, command literals bold,
//! flags yellow, placeholders (`DIR`, `<name>`) and `code` spans cyan,
//! grammar punctuation dim. Styles never change the layout: widths count the
//! plain text.

use stencil_window::grammar::Form;

use crate::{
	Harness,
	commands::{Commands, Owner},
	control::Endpoint,
	style::{self, ACCENT, DIM, FLAG, LITERAL, PLACEHOLDER},
};

/// What an app tells `<app> help` about itself ([`Harness::HELP`],
/// `#[app(help = …)]`); [`page`] and [`dev`] add the runtime's commands and
/// lay the rows out.
#[derive(Clone, Copy, Debug)]
pub struct Help {
	/// What the app is, as a phrase (`a multiplexing terminal`).
	pub about:       &'static str,
	/// Its command lines (`app [DIR]`), each with what it does.
	pub commands:    &'static [(&'static str, &'static str)],
	/// Environment variables it reads (`APP_AUTH_URL=ORIGIN`), each with
	/// what it changes.
	pub environment: &'static [(&'static str, &'static str)],
}

impl Help {
	/// Nothing beyond the runtime's own help.
	pub const NONE: Self = Self { about: "", commands: &[], environment: &[] };
}

/// The width help wraps to.
const WIDTH: usize = 100;
/// The widest command a table keeps beside its description; a longer one
/// gets its description on the lines below.
const COLUMN: usize = 32;

/// Looks up `text` in the app's registered `stencil-<name>` catalog, falling
/// back to `text` verbatim when the catalog is unregistered or lacks the key.
fn app_text<'a>(app: &str, text: &'a str) -> std::borrow::Cow<'a, str> {
	let domain = format!("stencil-{app}");
	let locale = stencil_i18n::active_locale();
	stencil_i18n::lookup_domain(&domain, &locale, text, &[])
		.map_or(std::borrow::Cow::Borrowed(text), std::borrow::Cow::Owned)
}

/// `<app> help`: what the app's users run, styled when `color`.
pub fn page<A: Harness>(color: bool) -> String {
	let (name, help) = (A::NAME, A::HELP);
	let mut w = Writer { out: String::new(), color };
	if !help.about.is_empty() {
		w.put(ACCENT, A::DISPLAY_NAME);
		w.put(DIM, " — ");
		w.out.push_str(&app_text(name, help.about));
		w.out.push_str("\n\n");
	}
	let usage = format!("{name} help [dev]");
	let description = stencil_i18n::tr!("help.user_help");
	let associations = (A::BUNDLE.associations)();
	let (register, unregister, handler, undo);
	let translated_cmds: Vec<(&str, std::borrow::Cow<'_, str>)> = help
		.commands
		.iter()
		.map(|&(cmd, desc)| (cmd, app_text(name, desc)))
		.collect();
	let mut rows: Vec<(&str, &str)> = translated_cmds
		.iter()
		.map(|(cmd, desc)| (*cmd, desc.as_ref()))
		.collect();
	if !associations.schemes.is_empty() || !associations.file_types.is_empty() {
		register = format!("{name} register");
		unregister = format!("{name} unregister");
		handler = stencil_i18n::tr!("help.register", app = A::DISPLAY_NAME);
		undo = stencil_i18n::tr!("help.unregister");
		rows.push((&register, &handler));
		rows.push((&unregister, &undo));
	}
	rows.push((&usage, &description));
	w.section(&stencil_i18n::tr!("help.usage"), &rows, Ink::Grammar);
	if !help.environment.is_empty() {
		w.out.push('\n');
		let translated_env: Vec<(&str, std::borrow::Cow<'_, str>)> = help
			.environment
			.iter()
			.map(|&(var, desc)| (var, app_text(name, desc)))
			.collect();
		let env_rows: Vec<(&str, &str)> = translated_env
			.iter()
			.map(|(var, desc)| (*var, desc.as_ref()))
			.collect();
		w.section(&stencil_i18n::tr!("help.environment"), &env_rows, Ink::Env);
	}
	w.out
}

/// `<app> help dev`: the runtime's developer tooling and every command set
/// of the app ([`Commands::of`]), styled when `color`.
pub fn dev<A: Harness>(color: bool) -> String {
	let name = A::NAME;
	let shots = if A::DEFAULT_SHOTS.is_empty() {
		stencil_i18n::tr!("help.all_goldens").into_owned()
	} else {
		A::DEFAULT_SHOTS.join(", ")
	};
	let commands = [
		format!("{name} --control EP [ARGS]"),
		format!("{name} --exit-after-first-frame [ARGS]"),
		format!(
			"{name} shot [SCENARIO...] [--out DIR] [--size WxH[@S]] [--scale S] [--theme \
			 light|dark|both] [--flat] [--css DIR] [--prelude FILE] [ARGS]"
		),
		format!(
			"{name} audit [SCENARIO...] [--out DIR] [--size WxH[@S]] [--scale S] [--theme \
			 light|dark|both] [--prelude FILE] [--jobs N] [ARGS]"
		),
		#[cfg(desktop)]
		format!(
			"{name} film PROJECT.lua [--out FILE] [--draft] [--still BEAT | --sheet BEATS] [--from \
			 BEAT] [--to BEAT] [--mute] [--plan FILE] [--cache DIR] [--fresh | --recut] [--data \
			 FILE] [ARGS]"
		),
		#[cfg(desktop)]
		format!("{name} film --run SCRIPT.lua [ARGS]"),
		format!("{name} serve [--control EP] [--out DIR] [--css DIR] [ARGS]"),
		format!("{name} ctl [--control EP] COMMAND..."),
		format!("{name} ctl [--control EP] --file SCENARIO"),
		format!("{name} bundle [--out DIR] [--version V] [--exe PATH] [--helper PATH] [--icns FILE]"),
	];
	let shot = stencil_i18n::tr!("help.shot", shots = shots);
	let bundle = stencil_i18n::tr!("help.bundle", app = A::DISPLAY_NAME);
	let descriptions = [
		stencil_i18n::tr!("help.window"),
		stencil_i18n::tr!("help.first_frame"),
		shot.into(),
		stencil_i18n::tr!("help.audit"),
		#[cfg(desktop)]
		stencil_i18n::tr!("help.film"),
		#[cfg(desktop)]
		stencil_i18n::tr!("help.film_run"),
		stencil_i18n::tr!("help.serve"),
		stencil_i18n::tr!("help.ctl"),
		stencil_i18n::tr!("help.ctl_file"),
		bundle.into(),
	];
	let rows: Vec<(&str, &str)> = commands
		.iter()
		.map(String::as_str)
		.zip(descriptions.iter().map(AsRef::as_ref))
		.collect();

	let mut w = Writer { out: String::new(), color };
	w.put(ACCENT, A::DISPLAY_NAME);
	w.out.push_str(&stencil_i18n::tr!("help.tooling_title"));
	w.section(&stencil_i18n::tr!("help.usage"), &rows, Ink::Grammar);
	w.out.push('\n');
	w.paragraph(&stencil_i18n::tr!(
		"help.endpoints",
		socket = Endpoint::socket(name).to_string(),
		name = name,
	));
	w.out.push('\n');
	w.paragraph(&stencil_i18n::tr!("help.scenarios"));
	w.out.push('\n');
	w.paragraph(&stencil_i18n::tr!("help.recording"));
	w.out.push('\n');
	w.paragraph(&stencil_i18n::tr!("help.timing"));
	for (owner, set) in Commands::of::<A>().sets() {
		let forms: Vec<_> = Form::lines(set.forms)
			.map(|form| (form.to_string(), form.help()))
			.collect();
		if forms.is_empty() {
			continue;
		}
		let rows: Vec<(&str, &str)> = forms
			.iter()
			.map(|(form, help)| (form.as_str(), help.as_ref()))
			.collect();
		let title = match owner {
			Owner::Control => stencil_i18n::tr!("help.control_commands"),
			Owner::Scenario => stencil_i18n::tr!("help.scenario_commands"),
			Owner::Extension(set) => stencil_i18n::tr!("help.extension_commands", set = set).into(),
			Owner::World => stencil_i18n::tr!("help.world_commands", name = name).into(),
		};
		w.out.push('\n');
		w.section(&title, &rows, Ink::Grammar);
	}
	w.out.push('\n');
	let environment = ENVIRONMENT.map(|(spec, key)| (spec, stencil_i18n::tr!(key)));
	let rows = environment
		.each_ref()
		.map(|(spec, description)| (*spec, description.as_ref()));
	w.section(&stencil_i18n::tr!("help.environment"), &rows, Ink::Env);
	w.out
}

/// The runtime's environment variables.
const ENVIRONMENT: [(&str, &str); 7] = [
	("STENCIL_GPU=high-performance|low-power|cpu", "help.env_gpu"),
	("STENCIL_GPU_API=d3d11|vulkan|gl[,...]", "help.env_gpu_api"),
	("STENCIL_PERF=1|N", "help.env_perf"),
	("STENCIL_PERF_NODES=1", "help.env_perf_nodes"),
	("STENCIL_LOG=DIRECTIVES", "help.env_log"),
	("STENCIL_TRACE=1|DIRECTIVES", "help.env_trace"),
	("STENCIL_LOG_DIR=DIR", "help.env_log_dir"),
];

/// How [`Writer::wrap`] paints a text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
	/// Command grammar (`app shot [--out DIR] <name>`).
	Grammar,
	/// `NAME=VALUE`: the name bold, the value as grammar.
	Env,
	/// Sentences, with `code` spans.
	Prose,
}

/// Where [`Writer::wrap`] is within a text.
#[derive(Default)]
struct State {
	/// Inside a `code` span ([`Ink::Prose`]).
	code:  bool,
	/// Past the `=` of `NAME=VALUE` ([`Ink::Env`]).
	value: bool,
}

/// A help page being written, styled when `color`.
struct Writer {
	/// The text so far.
	out:   String,
	/// Whether to write SGR styles.
	color: bool,
}

impl Writer {
	/// Appends `text` in style `sgr` (empty: plain).
	fn put(&mut self, sgr: &str, text: &str) {
		style::put(&mut self.out, self.color, sgr, text);
	}

	/// Appends `title:` and its rows as a table, the commands in `ink`.
	fn section(&mut self, title: &str, rows: &[(&str, &str)], ink: Ink) {
		self.put(ACCENT, &format!("{title}:"));
		self.out.push('\n');
		self.table(rows, ink);
	}

	/// Appends `rows` indented by two: descriptions start in one column
	/// after the commands up to [`COLUMN`] wide; a wider command's goes
	/// below it.
	fn table(&mut self, rows: &[(&str, &str)], ink: Ink) {
		let column = rows
			.iter()
			.map(|(command, _)| width(command))
			.filter(|&w| w <= COLUMN)
			.max()
			.unwrap_or(0);
		let indent = 2 + column + 2;
		for &(command, what) in rows {
			self.out.push_str("  ");
			let end = self.wrap(command, 2, 6, ink);
			if width(command) <= column {
				self.pad(indent - end);
			} else {
				self.out.push('\n');
				self.pad(indent);
			}
			self.wrap(what, indent, indent, Ink::Prose);
			self.out.push('\n');
		}
	}

	/// Appends a paragraph wrapped to [`WIDTH`].
	fn paragraph(&mut self, text: &str) {
		self.wrap(text, 0, 0, Ink::Prose);
		self.out.push('\n');
	}

	/// Appends `text`'s words in `ink` from column `at`, continuing lines
	/// at `indent`, within [`WIDTH`]; the column it ends at. A word wider
	/// than a whole line (`a|b|c|…` alternatives) breaks after its `|`s.
	fn wrap(&mut self, text: &str, at: usize, indent: usize, ink: Ink) -> usize {
		let mut col = at;
		let mut state = State::default();
		for (i, word) in text.split_whitespace().enumerate() {
			let w = width(word);
			if i > 0 {
				// A word no line holds starts here and breaks as it goes.
				if col + 1 + w <= WIDTH || w > WIDTH.saturating_sub(indent) {
					self.out.push(' ');
					col += 1;
				} else {
					col = self.newline(indent);
				}
			}
			if col + w <= WIDTH {
				self.paint(word, ink, &mut state);
				col += w;
				continue;
			}
			for piece in word.split_inclusive('|') {
				let w = width(piece);
				if col + w > WIDTH && col > indent {
					col = self.newline(indent);
				}
				self.paint(piece, ink, &mut state);
				col += w;
			}
		}
		col
	}

	/// Appends `text` (a word or a piece of one) in `ink`.
	fn paint(&mut self, text: &str, ink: Ink, state: &mut State) {
		match ink {
			Ink::Grammar => self.grammar(text),
			Ink::Env if state.value => self.grammar(text),
			Ink::Env => match text.split_once('=') {
				Some((name, value)) => {
					self.put(LITERAL, name);
					self.put(DIM, "=");
					state.value = true;
					self.grammar(value);
				},
				None => self.put(LITERAL, text),
			},
			Ink::Prose => {
				for (i, part) in text.split('`').enumerate() {
					if i > 0 {
						self.put(DIM, "`");
						state.code = !state.code;
					}
					self.put(if state.code { PLACEHOLDER } else { "" }, part);
				}
			},
		}
	}

	/// Appends command grammar: `<name>`s and words with capitals
	/// (`DIR`) as placeholders, `-`-words as flags, other words as
	/// literals, the rest (`[`, `|`, `"`, `...`) dim.
	fn grammar(&mut self, mut text: &str) {
		let word = |c: char| c.is_alphanumeric() || "-_/+#".contains(c);
		while let Some(c) = text.chars().next() {
			let (len, sgr) = if c == '<' {
				(text.find('>').map_or(text.len(), |end| end + 1), PLACEHOLDER)
			} else if word(c) {
				let len = text.find(|c| !word(c)).unwrap_or(text.len());
				let run = &text[..len];
				let sgr = if run.len() > 1 && run.starts_with('-') {
					FLAG
				} else if run.chars().any(|c| c.is_uppercase()) {
					PLACEHOLDER
				} else {
					LITERAL
				};
				(len, sgr)
			} else {
				(text.find(|c| c == '<' || word(c)).unwrap_or(text.len()), DIM)
			};
			self.put(sgr, &text[..len]);
			text = &text[len..];
		}
	}

	/// Starts a line at column `indent`; that column.
	fn newline(&mut self, indent: usize) -> usize {
		self.out.push('\n');
		self.pad(indent);
		indent
	}

	/// Appends `n` spaces.
	fn pad(&mut self, n: usize) {
		self.out.extend(std::iter::repeat_n(' ', n));
	}
}

/// Display width of `text` (its characters: help is ASCII but for `…`
/// and `—`).
fn width(text: &str) -> usize {
	text.chars().count()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tables_wrap_within_the_width_and_put_a_wide_commands_description_below_it() {
		let long = "word ".repeat(40);
		let wide = "app a command far wider than the column it would sit in";
		let alternatives = format!("pip {}", "choice|".repeat(30));
		let mut w = Writer { out: String::new(), color: false };
		w.table(&[("short", &long), (&alternatives, "alternatives"), (wide, "below")], Ink::Grammar);
		let out = w.out;
		let lines: Vec<&str> = out.lines().collect();
		assert!(lines.iter().all(|l| width(l) <= WIDTH), "{out}");
		assert!(out.contains("\n  pip choice|choice|"), "{out}");
		assert!(out.contains("|\n      choice|"), "{out}");
		assert!(lines[0].starts_with("  short  word"), "{out}");
		assert!(lines[1].starts_with("         word"), "{out}");
		let command = format!("  {wide}");
		assert_eq!(lines[lines.len() - 2..], [command.as_str(), "         below"]);
	}

	/// An app without commands of its own.
	struct Bare {
		/// The UI.
		ui: stencil_ui::Document,
	}

	impl stencil_window::Doc for Bare {
		fn ui(&mut self) -> &mut stencil_ui::Document {
			&mut self.ui
		}
	}

	impl stencil_window::App for Bare {
		const ID: &'static str = "com.example.bare";
		const NAME: &'static str = "bare";

		fn window() -> stencil_platform::WindowOptions {
			stencil_platform::WindowOptions::default()
		}

		fn boot(_: &[String], _: stencil_window::Mode) -> Result<Self, String> {
			Ok(Self { ui: stencil_ui::Document::new() })
		}
	}

	impl Harness for Bare {
		type World = crate::scenario::NoWorld<Self>;
	}

	#[test]
	fn help_dev_lists_every_command_sets_forms() {
		let page = dev::<Bare>(false);
		for part in [
			"control commands (ctl only):\n  dump [SEL]",
			"scenario commands:\n  size W H [SCALE]",
			"  resize W H",
			"  clipboard [text",
		] {
			assert!(page.contains(part), "{part:?} in {page}");
		}
		assert!(!page.contains("bare world commands:"), "an app without its own: {page}");
	}

	/// `text` without SGR sequences.
	fn plain(text: &str) -> String {
		let mut out = String::new();
		let mut rest = text;
		while let Some(at) = rest.find("\x1b[") {
			out.push_str(&rest[..at]);
			rest = &rest[at..];
			rest = &rest[rest.find('m').map_or(rest.len(), |m| m + 1)..];
		}
		out + rest
	}

	#[test]
	fn styles_paint_the_grammar_without_moving_anything() {
		let rows: &[(&str, &str)] = &[
			("app shot [SCENARIO...] [--out DIR] \"<name>\" a|b", "see `perf mark` here"),
			(
				"app ls|inspect|new|split|run|move|pip|dock|rename|focus|close|kill|wait|keep-open|send|\
				 capture",
				"long",
			),
		];
		let table = |color, ink| {
			let mut w = Writer { out: String::new(), color };
			w.table(rows, ink);
			w.out
		};
		let styled = table(true, Ink::Grammar);
		assert_eq!(plain(&styled), table(false, Ink::Grammar));
		for part in [
			"\x1b[1mapp\x1b[0m \x1b[1mshot\x1b[0m \
			 \x1b[2m[\x1b[0m\x1b[36mSCENARIO\x1b[0m\x1b[2m...]\x1b[0m",
			"\x1b[33m--out\x1b[0m",
			"\x1b[2m\"\x1b[0m\x1b[36m<name>\x1b[0m\x1b[2m\"\x1b[0m",
			"\x1b[2m`\x1b[0m\x1b[36mperf\x1b[0m \x1b[36mmark\x1b[0m\x1b[2m`\x1b[0m here",
		] {
			assert!(styled.contains(part), "{part:?} in {styled:?}");
		}
		let mut w = Writer { out: String::new(), color: true };
		w.table(&[("APP_X=ORIGIN|none", "x")], Ink::Env);
		assert!(
			w.out
				.starts_with("  \x1b[1mAPP_X\x1b[0m\x1b[2m=\x1b[0m\x1b[36mORIGIN\x1b[0m"),
			"{:?}",
			w.out
		);
	}
}
