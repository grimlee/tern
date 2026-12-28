//! Dialogs: file dialogs through the xdg-desktop-portal `FileChooser`
//! ([`file_chooser`]), else, like message boxes, through the desktop's
//! dialog tools: `zenity` (GNOME and most desktops), else `kdialog` (KDE).
//! Each runs on a thread; the answer arrives as [`Event::Dialog`]. Without
//! a portal or either tool, file dialogs answer as canceled and message
//! boxes as [`DialogResult::Unshown`]. Neither exposes an API for choosing
//! an answer, so control responses explicitly report unsupported.

use std::{
	path::PathBuf,
	process::{Command, Stdio},
	sync::Arc,
};

use stencil_thread::{Builder, Qos};

use super::{
	file_chooser,
	shared::{Message, Waker},
};
use crate::{
	Contents, DialogId, DialogResult, Event, FileFilter, MessageBox, OpenDialog, Pick, SaveDialog,
};

/// What a dialog asks.
pub enum Kind {
	/// Pick files or folders.
	Open(OpenDialog),
	/// Pick where to save.
	Save(SaveDialog),
	/// Pick where to save, then write the contents there.
	SaveFile(SaveDialog, Contents),
	/// A message with buttons.
	Message(MessageBox),
}

/// Runs `kind` on a thread; its answer goes to window `window` under a
/// fresh id, which is returned. `parent` is the window's handle as the
/// portal takes it (`x11:<XID>`, empty when it has none).
pub fn show(waker: &Arc<Waker>, window: u64, parent: String, kind: Kind) -> DialogId {
	let id = DialogId::next();
	let waker = Arc::clone(waker);
	let spawned = Builder::new("stencil-dialog", Qos::User).spawn(move || {
		let result = answer(&parent, &kind);
		waker.send(Message::Event(window, Event::Dialog { id, result }));
	});
	if let Err(err) = spawned {
		tracing::warn!(error = %err, "cannot start a dialog thread");
	}
	id
}

/// Shows `kind` for the window `parent` and waits for its answer.
fn answer(parent: &str, kind: &Kind) -> DialogResult {
	match kind {
		Kind::Open(dialog) => {
			let files = file_chooser::open(parent, dialog)
				.unwrap_or_else(|| Tool::find().map_or_default(|t| t.open(dialog)));
			DialogResult::Open { files, blobs: Vec::new() }
		},
		Kind::Save(dialog) => DialogResult::Save(save(parent, dialog)),
		Kind::SaveFile(dialog, contents) => {
			let written = match save(parent, dialog) {
				Some(path) => std::fs::write(&path, &contents[..])
					.map(|()| true)
					.map_err(|err| format!("{}: {err}", path.display())),
				None => Ok(false),
			};
			DialogResult::Written(written)
		},
		Kind::Message(message) => {
			let Some(tool) = Tool::find() else {
				return DialogResult::Unshown;
			};
			let button = tool
				.message(message)
				.or(message.cancel)
				.unwrap_or(message.default);
			let checked = message
				.checkbox
				.as_ref()
				.is_some_and(|(_, checked)| *checked);
			DialogResult::Message { button, checked }
		},
	}
}

/// The chosen save path (portal, else dialog tool), with the first filter's
/// extension appended to a name typed without one (`None` when canceled).
fn save(parent: &str, dialog: &SaveDialog) -> Option<PathBuf> {
	let mut path = file_chooser::save(parent, dialog)
		.unwrap_or_else(|| Tool::find().and_then(|t| t.save(dialog)))?;
	if path.extension().is_none()
		&& let Some(ext) = dialog
			.filters
			.first()
			.and_then(|f| f.extensions.first())
			.filter(|ext| ext.as_str() != "*")
	{
		path.set_extension(ext);
	}
	Some(path)
}

/// The dialog tool found on `$PATH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
	/// GNOME's `zenity`.
	Zenity,
	/// KDE's `kdialog`.
	Kdialog,
}

impl Tool {
	/// `zenity`, else `kdialog`, when either runs.
	fn find() -> Option<Self> {
		let runs = |program: &str| {
			Command::new(program)
				.arg("--version")
				.stdin(Stdio::null())
				.stdout(Stdio::null())
				.stderr(Stdio::null())
				.status()
				.is_ok()
		};
		if runs("zenity") {
			Some(Self::Zenity)
		} else if runs("kdialog") {
			Some(Self::Kdialog)
		} else {
			tracing::warn!("no dialog tool (install zenity or kdialog)");
			None
		}
	}

	/// The program's name.
	const fn program(self) -> &'static str {
		match self {
			Self::Zenity => "zenity",
			Self::Kdialog => "kdialog",
		}
	}

	/// Runs the tool with `args`: its exit code and standard output.
	fn run(self, args: &[String]) -> Option<(i32, String)> {
		let program = self.program();
		let _span = tracing::debug_span!("dialog", program).entered();
		let started = std::time::Instant::now();
		let output = match Command::new(program)
			.args(args)
			.stdin(Stdio::null())
			.stderr(Stdio::null())
			.output()
		{
			Ok(output) => output,
			Err(err) => {
				tracing::warn!(program, error = %err, "cannot run the dialog tool");
				return None;
			},
		};
		tracing::debug!(
			program,
			status = %output.status,
			elapsed = ?started.elapsed(),
			"dialog finished"
		);
		let code = output.status.code()?;
		Some((
			code,
			String::from_utf8_lossy(&output.stdout)
				.trim_end_matches('\n')
				.to_owned(),
		))
	}

	/// The chosen files or folders (none when canceled).
	fn open(self, dialog: &OpenDialog) -> Vec<PathBuf> {
		let directories = dialog.pick == Pick::Directories;
		let start = dialog
			.directory
			.as_ref()
			.map_or_default(|dir| format!("{}/", dir.display()));
		let args = match self {
			Self::Zenity => {
				let mut args = vec![String::from("--file-selection"), String::from("--separator=\n")];
				if directories {
					args.push(String::from("--directory"));
				}
				if dialog.multiple {
					args.push(String::from("--multiple"));
				}
				if let Some(title) = &dialog.title {
					args.push(format!("--title={title}"));
				}
				if !start.is_empty() {
					args.push(format!("--filename={start}"));
				}
				args.extend(
					dialog
						.filters
						.iter()
						.map(|f| format!("--file-filter={}", zenity_filter(f))),
				);
				args
			},
			Self::Kdialog => {
				let mut args = vec![String::from(if directories {
					"--getexistingdirectory"
				} else {
					"--getopenfilename"
				})];
				args.push(if start.is_empty() {
					String::from(".")
				} else {
					start
				});
				if !directories {
					args.push(kdialog_filters(&dialog.filters));
					if dialog.multiple {
						args.extend([String::from("--multiple"), String::from("--separate-output")]);
					}
				}
				if let Some(title) = &dialog.title {
					args.extend([String::from("--title"), title.clone()]);
				}
				args
			},
		};
		match self.run(&args) {
			Some((0, out)) => out
				.lines()
				.filter(|l| !l.is_empty())
				.map(PathBuf::from)
				.collect(),
			_ => Vec::new(),
		}
	}

	/// The chosen save path (`None` when canceled).
	fn save(self, dialog: &SaveDialog) -> Option<PathBuf> {
		let dir = dialog
			.directory
			.as_ref()
			.map_or_else(|| String::from("."), |dir| dir.display().to_string());
		let start = format!("{dir}/{}", dialog.name.as_deref().unwrap_or_default());
		let args = match self {
			Self::Zenity => {
				let mut args = vec![
					String::from("--file-selection"),
					String::from("--save"),
					String::from("--confirm-overwrite"),
					format!("--filename={start}"),
				];
				if let Some(title) = &dialog.title {
					args.push(format!("--title={title}"));
				}
				args.extend(
					dialog
						.filters
						.iter()
						.map(|f| format!("--file-filter={}", zenity_filter(f))),
				);
				args
			},
			Self::Kdialog => {
				let mut args =
					vec![String::from("--getsavefilename"), start, kdialog_filters(&dialog.filters)];
				if let Some(title) = &dialog.title {
					args.extend([String::from("--title"), title.clone()]);
				}
				args
			},
		};
		let (0, out) = self.run(&args)? else {
			return None;
		};
		Some(PathBuf::from(out.lines().next()?))
	}

	/// The index of the chosen button (`None`: closed without a choice).
	fn message(self, message: &MessageBox) -> Option<usize> {
		let buttons: Vec<String> = if message.buttons.is_empty() {
			vec![stencil_i18n::tr!("dialog.ok").into_owned()]
		} else {
			message.buttons.iter().map(|b| b.replace('&', "")).collect()
		};
		let text = match &message.detail {
			Some(detail) => format!("{}\n\n{detail}", message.message),
			None => message.message.clone(),
		};
		match self {
			Self::Zenity => {
				let args = zenity_message(&text, message.title.as_deref(), &buttons, message.default);
				let (_, out) = self.run(&args)?;
				buttons.iter().position(|b| *b == out)
			},
			Self::Kdialog => {
				let swapped = kdialog_swaps(buttons.len(), message.default);
				let args = kdialog_message(text, message.title.as_deref(), &buttons, swapped);
				let (code, _) = self.run(&args)?;
				kdialog_choice(code, buttons.len(), swapped)
			},
		}
	}
}

/// `zenity`'s arguments for a message box of `buttons`.
///
/// It focuses its first button and takes no default, so the default one is
/// named first: Return then takes it, as on the other platforms. The answer
/// comes back as the button's label, whatever the order.
fn zenity_message(
	text: &str,
	title: Option<&str>,
	buttons: &[String],
	default: usize,
) -> Vec<String> {
	let mut args = vec![
		String::from("--question"),
		String::from("--switch"),
		// A file name's `&` or `<` would otherwise blank the whole text.
		String::from("--no-markup"),
		format!("--text={text}"),
	];
	if let Some(title) = title {
		args.push(format!("--title={title}"));
	}
	let default = default.min(buttons.len().saturating_sub(1));
	let rest = buttons
		.iter()
		.enumerate()
		.filter(|&(at, _)| at != default)
		.map(|(_, b)| b);
	args.extend(
		buttons
			.get(default)
			.into_iter()
			.chain(rest)
			.map(|b| format!("--extra-button={b}")),
	);
	args
}

/// Whether `kdialog` shows a box's buttons in reverse.
///
/// It focuses its first button whatever the box and takes no default, so a
/// two-button box whose default is its second shows them swapped: Return
/// then takes the default, as on the other platforms.
const fn kdialog_swaps(buttons: usize, default: usize) -> bool {
	buttons == 2 && default == 1
}

/// `kdialog`'s arguments for a message box of `buttons`; a `swapped` one is a
/// warning, its default being the answer that changes nothing.
fn kdialog_message(
	text: String,
	title: Option<&str>,
	buttons: &[String],
	swapped: bool,
) -> Vec<String> {
	let mut args = match buttons.len() {
		1 => vec![String::from("--msgbox"), text],
		2 if swapped => vec![String::from("--warningyesno"), text],
		2 => vec![String::from("--yesno"), text],
		_ => vec![String::from("--yesnocancel"), text],
	};
	if buttons.len() > 1 {
		let mut shown: Vec<&String> = buttons.iter().collect();
		if swapped {
			shown.reverse();
		}
		for (flag, label) in ["--yes-label", "--no-label", "--cancel-label"]
			.iter()
			.zip(shown)
		{
			args.extend([String::from(*flag), label.clone()]);
		}
	}
	if let Some(title) = title {
		args.extend([String::from("--title"), title.to_owned()]);
	}
	args
}

/// The button a `kdialog` exit code names among `buttons` (`None`: closed
/// without a choice, which Escape and the window's close button answer with
/// a code past the last button).
fn kdialog_choice(code: i32, buttons: usize, swapped: bool) -> Option<usize> {
	let shown = usize::try_from(code)
		.ok()
		.filter(|&shown| shown < buttons)?;
	Some(if swapped { buttons - 1 - shown } else { shown })
}

/// A filter as `zenity --file-filter` spells it: `Images | *.png *.jpg`.
fn zenity_filter(filter: &FileFilter) -> String {
	format!("{} | {}", filter.name, patterns(filter))
}

/// Filters as `kdialog` spells them: `Images (*.png *.jpg)|Text (*.txt)`.
fn kdialog_filters(filters: &[FileFilter]) -> String {
	filters
		.iter()
		.map(|f| format!("{} ({})", f.name, patterns(f)))
		.collect::<Vec<_>>()
		.join("|")
}

/// `*.ext` patterns of a filter (`*` for any file).
fn patterns(filter: &FileFilter) -> String {
	filter
		.extensions
		.iter()
		.map(|ext| {
			if ext == "*" {
				String::from("*")
			} else {
				format!("*.{ext}")
			}
		})
		.collect::<Vec<_>>()
		.join(" ")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn filters_spell_as_each_tool_expects() {
		let images =
			FileFilter { name: "Images".into(), extensions: vec!["png".into(), "jpg".into()] };
		let any = FileFilter { name: "All".into(), extensions: vec!["*".into()] };
		assert_eq!(zenity_filter(&images), "Images | *.png *.jpg");
		assert_eq!(kdialog_filters(&[images, any]), "Images (*.png *.jpg)|All (*)");
	}

	#[test]
	fn zenity_names_the_default_button_first() {
		let buttons = [String::from("Stop"), String::from("Cancel")];
		let extra = |default| -> Vec<String> {
			zenity_message("Stop 4 programs?", Some("Tern"), &buttons, default)
				.into_iter()
				.filter(|arg| arg.starts_with("--extra-button="))
				.collect()
		};
		assert_eq!(extra(1), ["--extra-button=Cancel", "--extra-button=Stop"]);
		assert_eq!(extra(0), ["--extra-button=Stop", "--extra-button=Cancel"]);
		// A default past the last button is the last one.
		assert_eq!(extra(7), ["--extra-button=Cancel", "--extra-button=Stop"]);

		let three = [String::from("Save"), String::from("Discard"), String::from("Cancel")];
		let args = zenity_message("Save?", None, &three, 2);
		assert_eq!(args, [
			"--question",
			"--switch",
			"--no-markup",
			"--text=Save?",
			"--extra-button=Cancel",
			"--extra-button=Save",
			"--extra-button=Discard"
		]);
	}

	#[test]
	fn a_second_button_default_is_the_one_kdialog_focuses() {
		let buttons = [String::from("Stop"), String::from("Cancel")];
		let swapped = kdialog_swaps(buttons.len(), 1);
		let args = kdialog_message(String::from("Stop 4 programs?"), None, &buttons, swapped);
		assert_eq!(args, [
			"--warningyesno",
			"Stop 4 programs?",
			"--yes-label",
			"Cancel",
			"--no-label",
			"Stop"
		]);
		// kdialog exits 0 for its first button, 1 for its second, 2 when closed.
		assert_eq!(kdialog_choice(0, 2, swapped), Some(1));
		assert_eq!(kdialog_choice(1, 2, swapped), Some(0));
		assert_eq!(kdialog_choice(2, 2, swapped), None);

		// A first-button default keeps its order, as does a three-button box.
		assert!(!kdialog_swaps(2, 0));
		assert!(!kdialog_swaps(3, 1));
		let plain = kdialog_message(String::from("Save?"), Some("Tern"), &buttons, false);
		assert_eq!(plain, [
			"--yesno",
			"Save?",
			"--yes-label",
			"Stop",
			"--no-label",
			"Cancel",
			"--title",
			"Tern"
		]);
		assert_eq!(kdialog_choice(1, 2, false), Some(1));
		assert_eq!(kdialog_choice(2, 2, false), None);
		assert_eq!(kdialog_choice(2, 3, false), Some(2));
	}
}
