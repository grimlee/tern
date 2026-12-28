//! URL schemes and file types through freedesktop desktop entries: one
//! entry per app in `$XDG_DATA_HOME/applications` (`~/.local/share/…`),
//! listing the schemes as `x-scheme-handler/<scheme>` and the file types'
//! media types. Launching it runs this executable with [`OPEN_URL_FLAG`] or
//! [`OPEN_FILE_FLAG`]; `xdg-mime` makes it the default for each scheme, and
//! `update-desktop-database` refreshes the handler cache when present.
//!
//! The launcher entry declares the app's
//! [categories](crate::DesktopEntry::categories). A terminal emulator's
//! (one with a [command flag](crate::DesktopEntry::command_flag)) runs the
//! executable alone (KDE runs the chosen terminal's `Exec` as a shell
//! command line, field codes and all) and declares the flag
//! (`X-TerminalArgExec`), which KDE's and Cinnamon's default-terminal
//! settings and `xdg-terminal-exec` read; its file types and folders move to
//! a hidden entry. An XFCE helper (`$XDG_DATA_HOME/xfce4/helpers`) lists it
//! among XFCE's preferred terminals. File managers start the chosen terminal
//! in the folder.
//!
//! [Folders](crate::Associations::folders) add [`FOLDER_MIME`] to the file
//! entry, which file managers list under "Open With", but only while the
//! desktop names the default application for folders
//! ([`folders_have_default`]): with none named, the first entry declaring them
//! opens every folder (`xdg-open`, a browser's "Show in folder"), and the
//! user's entries come first.
//!
//! The app's icon goes into the user's `hicolor` theme under the app id,
//! which the entries name as `Icon=`. The launcher alone names it as
//! `StartupWMClass=` (the Wayland app id and X11 `WM_CLASS`): docks match a
//! window to the one entry claiming its class, which must be the launcher
//! users pin, not a hidden handler.

#[cfg(feature = "associations")]
use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
	process::{Command, Stdio},
};

#[cfg(feature = "associations")]
use stencil_os::user::Env;

#[cfg(feature = "associations")]
use crate::{AppIdentity, Associations, HostError, OPEN_FILE_FLAG, OPEN_URL_FLAG};

/// The media type of folders.
#[cfg(feature = "associations")]
const FOLDER_MIME: &str = stencil_filetype::mime::INODE_DIRECTORY;

/// Sizes of the `hicolor` theme's fixed-size app icon directories the
/// app's PNGs fill.
#[cfg(any(feature = "associations", feature = "notifications"))]
const THEME_SIZES: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

/// Whether `size` matches one of the `hicolor` theme's fixed-size app
/// icon directories installed on Linux.
#[cfg(any(feature = "associations", feature = "notifications"))]
pub(super) fn is_theme_icon_size(size: u32) -> bool {
	THEME_SIZES.contains(&size)
}

/// `$XDG_DATA_HOME`.
#[cfg(feature = "associations")]
fn data_home() -> Result<PathBuf, HostError> {
	stencil_os::user::Env::current()
		.data_home()
		.ok_or_else(|| HostError::Failed(stencil_i18n::tr!("association_error.no_home").into_owned()))
}

/// `$XDG_DATA_HOME/applications`.
#[cfg(feature = "associations")]
fn applications() -> Result<PathBuf, HostError> {
	Ok(data_home()?.join("applications"))
}

/// Where the `size`-pixel icon of `app` goes in the `hicolor` theme at
/// `theme`.
#[cfg(feature = "associations")]
fn icon_path(theme: &Path, app: &AppIdentity, size: u32) -> PathBuf {
	theme
		.join(format!("{size}x{size}"))
		.join("apps")
		.join(format!("{}.png", app.id))
}

/// Writes the app's PNGs into the user's `hicolor` theme and refreshes
/// the icon caches (when their tools exist).
#[cfg(feature = "associations")]
fn install_icons(app: &AppIdentity) -> Result<(), HostError> {
	let Some(icon) = app.icon else {
		return Ok(());
	};
	let theme = data_home()?.join("icons/hicolor");
	for &(size, png) in icon.png {
		if !is_theme_icon_size(size) {
			continue;
		}
		let path = icon_path(&theme, app, size);
		if let Some(dir) = path.parent() {
			std::fs::create_dir_all(dir).map_err(|err| HostError::Failed(err.to_string()))?;
		}
		std::fs::write(&path, png).map_err(|err| HostError::Failed(err.to_string()))?;
	}
	refresh_icons(&theme);
	Ok(())
}

/// Removes the app's PNGs from the user's `hicolor` theme.
#[cfg(feature = "associations")]
fn remove_icons(app: &AppIdentity) -> Result<(), HostError> {
	let theme = data_home()?.join("icons/hicolor");
	let mut removed = false;
	for size in THEME_SIZES {
		match std::fs::remove_file(icon_path(&theme, app, size)) {
			Ok(()) => removed = true,
			Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
				return Err(HostError::Failed(err.to_string()));
			},
			Err(_) => {},
		}
	}
	if removed {
		refresh_icons(&theme);
	}
	Ok(())
}

/// Best effort: rebuilds the GTK icon cache of `theme` and tells the
/// desktop the icons changed. A failing or missing tool leaves the old
/// cache, which GTK ignores once the theme directory is newer.
#[cfg(feature = "associations")]
fn refresh_icons(theme: &Path) {
	if let Err(err) = tool("gtk-update-icon-cache", &["-f", "-t", &theme.to_string_lossy()]) {
		tracing::warn!(error = %err, "cannot refresh the GTK icon cache");
	}
	if let Err(err) = tool("xdg-icon-resource", &["forceupdate"]) {
		tracing::warn!(error = %err, "cannot refresh the icon resources");
	}
}

/// The desktop entry names of `app`, as each runs one command line: for
/// URLs, the launcher (which opens files too, unless the app is a
/// terminal), and a terminal's hidden one for files.
#[cfg(feature = "associations")]
fn entries(app: &AppIdentity) -> [String; 3] {
	[
		format!("{}.url.desktop", app.id),
		format!("{}.desktop", app.id),
		format!("{}.open.desktop", app.id),
	]
}

/// Where a terminal's XFCE helper goes under data directory `data`
/// (`$XDG_DATA_HOME`): `xfce4/helpers/<app id>.desktop`.
#[cfg(feature = "associations")]
fn xfce_helper(data: &Path, app: &AppIdentity) -> PathBuf {
	data
		.join("xfce4/helpers")
		.join(format!("{}.desktop", app.id))
}

/// A value for a desktop entry's `Exec` key: quoted, with the characters
/// the specification reserves escaped.
pub(super) fn quoted(arg: &str) -> String {
	let mut out = String::from("\"");
	for ch in arg.chars() {
		if matches!(ch, '"' | '`' | '$' | '\\') {
			out.push('\\');
		}
		if ch == '%' {
			out.push('%');
		}
		out.push(ch);
	}
	out.push('"');
	out
}

/// `arg` single-quoted for a POSIX shell (`'it'\''s'`).
#[cfg(feature = "associations")]
fn shell_quoted(arg: &str) -> String {
	format!("'{}'", arg.replace('\'', r"'\''"))
}

/// A desktop entry for `app` running `exec` for `mime_types` (each
/// followed by `;`; none: no `MimeType`); `hidden` keeps it out of
/// launchers and leaves the window class to the launcher.
#[cfg(feature = "associations")]
fn desktop_entry(app: &AppIdentity, exec: &str, mime_types: &str, hidden: bool) -> String {
	let mut entry = format!("[Desktop Entry]\nType=Application\nName={}\nExec={exec}\n", app.name);
	if !mime_types.is_empty() {
		let _ = writeln!(entry, "MimeType={mime_types}");
	}
	if app.icon.is_some() {
		let _ = writeln!(entry, "Icon={}", app.id);
	}
	if hidden {
		entry.push_str("NoDisplay=true\n");
	} else {
		let _ = writeln!(entry, "StartupWMClass={}", app.id);
	}
	entry.push_str("Terminal=false\n");
	entry
}

/// Runs `program` with `args`, ignoring a missing tool; the tool's
/// complaint when it fails.
#[cfg(feature = "associations")]
fn tool(program: &str, args: &[&str]) -> Result<(), HostError> {
	let started = std::time::Instant::now();
	match Command::new(program)
		.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.output()
	{
		Ok(output) if output.status.success() => {
			tracing::debug!(
				program,
				status = %output.status,
				elapsed = ?started.elapsed(),
				"program finished"
			);
			Ok(())
		},
		Ok(output) => {
			tracing::debug!(
				program,
				status = %output.status,
				elapsed = ?started.elapsed(),
				"program failed"
			);
			Err(HostError::Failed(format!(
				"{program}: {}",
				String::from_utf8_lossy(&output.stderr).trim()
			)))
		},
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
			tracing::debug!(program, "program is not installed");
			Ok(())
		},
		Err(err) => {
			tracing::debug!(program, error = %err, "cannot run a program");
			Err(HostError::Failed(format!("{program}: {err}")))
		},
	}
}

/// Appends the launcher keys of `app`'s desktop entry to `entry`: its
/// categories and, for a terminal emulator, its command flag.
#[cfg(feature = "associations")]
fn launcher_keys(entry: &mut String, app: &AppIdentity) {
	let desktop = &app.bundle.desktop;
	if !desktop.categories.is_empty() {
		entry.push_str("Categories=");
		for category in desktop.categories {
			entry.push_str(category);
			entry.push(';');
		}
		entry.push('\n');
	}
	if let Some(flag) = desktop.command_flag {
		let _ = writeln!(entry, "X-TerminalArgExec={flag}");
	}
}

/// The XFCE helper listing terminal `app` (run as `exe`, shell-quoted)
/// among XFCE's preferred terminals: Thunar's "Open Terminal Here" runs
/// it in the folder, and a command goes after `flag` as one argument.
#[cfg(feature = "associations")]
fn xfce_helper_entry(app: &AppIdentity, exe: &str, flag: &str) -> String {
	let name = &app.name;
	let mut entry = [
		String::from("[Desktop Entry]\nType=X-XFCE-Helper\n"),
		format!("Name={name}\nX-XFCE-Category=TerminalEmulator\n"),
		format!("X-XFCE-Commands={exe};\n"),
		format!("X-XFCE-CommandsWithParameter={exe} {flag} \"%s\";\n"),
	]
	.concat();
	if app.icon.is_some() {
		let _ = writeln!(entry, "Icon={}", app.id);
	}
	entry.push_str("NoDisplay=true\n");
	entry
}

/// The files [`register`] writes for `associations` run from this
/// executable ([`files`]).
#[cfg(feature = "associations")]
fn written(
	app: &AppIdentity,
	associations: &Associations,
) -> Result<Vec<(PathBuf, String)>, HostError> {
	let exe = std::env::current_exe().map_err(|err| HostError::Failed(err.to_string()))?;
	let folders = associations.folders && folders_have_default(Env::current());
	Ok(files(app, associations, &exe.to_string_lossy(), folders, &data_home()?))
}

/// The files registering `associations` writes under data directory `data`
/// for `app` run as `exe`, folders included when `folders`, as (path,
/// contents): the URL entry for schemes; the launcher opening file types and
/// folders, or for a terminal the launcher, a hidden entry opening them and
/// the XFCE helper.
#[cfg(feature = "associations")]
fn files(
	app: &AppIdentity,
	associations: &Associations,
	exe: &str,
	folders: bool,
	data: &Path,
) -> Vec<(PathBuf, String)> {
	let exec = quoted(exe);
	let dir = data.join("applications");
	let [url_entry, app_entry, open_entry] = entries(app);
	let mut written = Vec::new();
	if !associations.schemes.is_empty() {
		let mimes: String = associations
			.schemes
			.iter()
			.flat_map(|s| ["x-scheme-handler/", s.scheme.as_str(), ";"])
			.collect();
		let entry = desktop_entry(app, &format!("{exec} {OPEN_URL_FLAG} %u"), &mimes, true);
		written.push((dir.join(url_entry), entry));
	}
	let mimes: String = associations
		.file_types
		.iter()
		.flat_map(|t| t.mime_types.iter().map(String::as_str))
		.chain(folders.then_some(FOLDER_MIME))
		.flat_map(|mime| [mime, ";"])
		.collect();
	let opens = !associations.file_types.is_empty() || folders;
	let open_exec = format!("{exec} {OPEN_FILE_FLAG} %f");
	if let Some(flag) = app.bundle.desktop.command_flag {
		let mut launcher = desktop_entry(app, &exec, "", false);
		launcher_keys(&mut launcher, app);
		written.push((dir.join(app_entry), launcher));
		if opens {
			written.push((dir.join(open_entry), desktop_entry(app, &open_exec, &mimes, true)));
		}
		written.push((xfce_helper(data, app), xfce_helper_entry(app, &shell_quoted(exe), flag)));
	} else if opens {
		let mut launcher = desktop_entry(app, &open_exec, &mimes, false);
		launcher_keys(&mut launcher, app);
		written.push((dir.join(app_entry), launcher));
	}
	written
}

/// Whether the desktop names the application that opens folders: a
/// `[Default Applications]` entry for [`FOLDER_MIME`] naming an installed
/// desktop entry, in any `mimeapps.list` (or legacy `defaults.list`) of the
/// configuration and data directories, desktop-specific ones
/// (`<desktop>-mimeapps.list`) included.
#[cfg(feature = "associations")]
fn folders_have_default(env: Env) -> bool {
	let dirs = |var: &str, default: &str| -> Vec<PathBuf> {
		let list = env.var(var).unwrap_or_else(|| default.into());
		std::env::split_paths(&list)
			.filter(|dir| dir.is_absolute())
			.collect()
	};
	let data: Vec<PathBuf> = env
		.data_home()
		.into_iter()
		.chain(dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share"))
		.map(|dir| dir.join("applications"))
		.collect();
	let config_home = env
		.path("XDG_CONFIG_HOME")
		.filter(|dir| dir.is_absolute())
		.or_else(|| env.home().map(|home| home.join(".config")));
	let desktops: Vec<String> = env.var("XDG_CURRENT_DESKTOP").map_or_default(|names| {
		names
			.to_string_lossy()
			.split(':')
			.map(str::to_lowercase)
			.collect()
	});
	let lists = config_home
		.into_iter()
		.chain(dirs("XDG_CONFIG_DIRS", "/etc/xdg"))
		.chain(data.iter().cloned())
		.flat_map(|dir| {
			desktops
				.iter()
				.map(|desktop| format!("{desktop}-mimeapps.list"))
				.chain(["mimeapps.list".to_owned(), "defaults.list".to_owned()])
				.map(move |name| dir.join(name))
				.collect::<Vec<_>>()
		});
	let installed = |id: &str| data.iter().any(|dir| dir.join(id).is_file());
	lists
		.filter_map(|list| std::fs::read_to_string(list).ok())
		.any(|text| defaults(&text, FOLDER_MIME).into_iter().any(installed))
}

/// The desktop entry ids `text` (a `mimeapps.list`) names as `mime`'s
/// default applications, in order.
#[cfg(feature = "associations")]
fn defaults<'a>(text: &'a str, mime: &str) -> Vec<&'a str> {
	let mut section = "";
	for line in text.lines().map(str::trim) {
		if let Some(name) = line.strip_circumfix('[', ']') {
			section = name;
		} else if section == "Default Applications"
			&& let Some((key, ids)) = line.split_once('=')
			&& key.trim() == mime
		{
			return ids
				.split(';')
				.map(str::trim)
				.filter(|id| !id.is_empty())
				.collect();
		}
	}
	Vec::new()
}

/// See [`crate::associations::is_current`]: every file [`register`] would
/// write is there with the same contents.
#[cfg(feature = "associations")]
pub fn is_current(app: &AppIdentity, associations: &Associations) -> bool {
	written(app, associations).is_ok_and(|written| {
		written
			.iter()
			.all(|(path, entry)| std::fs::read_to_string(path).is_ok_and(|text| text == *entry))
	})
}

/// Installs the app's icon, writes its desktop entries (and a terminal's
/// XFCE helper) and makes it the default handler of its schemes.
#[cfg(feature = "associations")]
pub fn register(app: &AppIdentity, associations: &Associations) -> Result<(), HostError> {
	install_icons(app)?;
	let failed = |err: std::io::Error| HostError::Failed(err.to_string());
	for (path, entry) in written(app, associations)? {
		if let Some(dir) = path.parent() {
			std::fs::create_dir_all(dir).map_err(failed)?;
		}
		std::fs::write(&path, entry).map_err(failed)?;
	}
	let dir = applications()?;
	let [url_entry, ..] = entries(app);
	for scheme in &associations.schemes {
		tool("xdg-mime", &["default", &url_entry, &format!("x-scheme-handler/{}", scheme.scheme)])?;
	}
	tool("update-desktop-database", &[&dir.to_string_lossy()])
}

/// Removes the app's desktop entries (the schemes' defaults fall back to
/// the desktop's choice), its XFCE helper and its icon.
#[cfg(feature = "associations")]
pub fn unregister(app: &AppIdentity, _associations: &Associations) -> Result<(), HostError> {
	remove_icons(app)?;
	let dir = applications()?;
	let paths = entries(app).map(|entry| dir.join(entry));
	for path in paths.into_iter().chain([xfce_helper(&data_home()?, app)]) {
		match std::fs::remove_file(path) {
			Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
				return Err(HostError::Failed(err.to_string()));
			},
			_ => {},
		}
	}
	tool("update-desktop-database", &[&dir.to_string_lossy()])
}

/// Whether `xdg-mime` names the app's URL entry as `scheme`'s handler.
#[cfg(feature = "associations")]
pub fn is_default_for_scheme(app: &AppIdentity, scheme: &str) -> bool {
	let [url_entry, ..] = entries(app);
	Command::new("xdg-mime")
		.args(["query", "default", &format!("x-scheme-handler/{scheme}")])
		.stdin(Stdio::null())
		.stderr(Stdio::null())
		.output()
		.is_ok_and(|output| String::from_utf8_lossy(&output.stdout).trim() == url_entry)
}

#[cfg(all(test, feature = "associations"))]
mod tests {
	use super::*;

	#[test]
	fn exec_arguments_escape_reserved_characters() {
		assert_eq!(quoted("/opt/my app/bin"), "\"/opt/my app/bin\"");
		assert_eq!(quoted("a\"b$c%d"), "\"a\\\"b\\$c%%d\"");
	}

	#[test]
	fn entries_name_the_themed_icon_and_window_class() {
		static ICON: crate::AppIcon = crate::AppIcon { png: &[], icns: &[], ico: &[] };
		let mut app = AppIdentity {
			id:     String::from("com.example.app"),
			name:   String::from("Example"),
			icon:   Some(&ICON),
			bundle: crate::BundleConfig::DEFAULT,
		};
		assert_eq!(
			desktop_entry(&app, "\"/bin/example\" --open-url %u", "x-scheme-handler/example;", true),
			concat!(
				"[Desktop Entry]\nType=Application\nName=Example\n",
				"Exec=\"/bin/example\" --open-url %u\nMimeType=x-scheme-handler/example;\n",
				"Icon=com.example.app\nNoDisplay=true\nTerminal=false\n",
			)
		);
		app.icon = None;
		let entry = desktop_entry(&app, "\"/bin/example\" --open-file %f", "text/plain;", false);
		assert!(!entry.contains("Icon="), "{entry}");
		assert!(!entry.contains("NoDisplay"), "{entry}");
		assert!(entry.contains("\nStartupWMClass=com.example.app\n"), "{entry}");
	}

	#[test]
	fn a_terminal_launches_bare_and_opens_files_from_a_hidden_entry() {
		let terminal = crate::BundleConfig {
			desktop: crate::DesktopEntry {
				categories:   &["System", "TerminalEmulator"],
				command_flag: Some("-e"),
			},
			..crate::BundleConfig::DEFAULT
		};
		let mut app = AppIdentity {
			id:     String::from("com.example.app"),
			name:   String::from("Example"),
			icon:   None,
			bundle: terminal,
		};
		let associations = Associations {
			file_types: vec![crate::FileType {
				name:       String::from("Markdown"),
				extensions: vec![String::from("md")],
				mime_types: vec![String::from("text/markdown")],
				role:       crate::FileRole::Editor,
				uti:        None,
				icon:       None,
			}],
			schemes:    vec![crate::UrlScheme {
				scheme: String::from("example"),
				name:   String::from("Example link"),
			}],
			folders:    true,
		};
		let data = Path::new("/home/me/.local/share");
		let layout = |app: &AppIdentity, associations: &Associations, folders: bool| {
			files(app, associations, "/opt/example/example", folders, data)
		};
		let text = |files: &[(PathBuf, String)], name: &str| {
			files
				.iter()
				.find(|(path, _)| path.ends_with(name))
				.map_or_else(|| panic!("no {name}"), |(_, text)| text.clone())
		};
		let terminal = layout(&app, &associations, true);
		assert_eq!(terminal.len(), 4, "URL entry, launcher, file entry, XFCE helper");
		// Docks match a window's class to the one entry claiming it: the
		// launcher users pin, never a hidden handler.
		let claims: Vec<&PathBuf> = terminal
			.iter()
			.filter(|(_, text)| text.contains("\nStartupWMClass=com.example.app\n"))
			.map(|(path, _)| path)
			.collect();
		assert_eq!(claims, [&data.join("applications/com.example.app.desktop")]);
		// KDE runs a terminal's Exec as a shell line: no field codes in it.
		let launcher = text(&terminal, "applications/com.example.app.desktop");
		assert!(launcher.contains("\nExec=\"/opt/example/example\"\n"), "{launcher}");
		assert!(launcher.contains("\nCategories=System;TerminalEmulator;\n"), "{launcher}");
		assert!(!launcher.contains("MimeType") && !launcher.contains("NoDisplay"), "{launcher}");
		let open = text(&terminal, "applications/com.example.app.open.desktop");
		assert!(open.contains("\nExec=\"/opt/example/example\" --open-file %f\n"), "{open}");
		assert!(open.contains("\nMimeType=text/markdown;inode/directory;\n"), "{open}");
		assert!(open.contains("\nNoDisplay=true\n"), "{open}");
		let helper = text(&terminal, "xfce4/helpers/com.example.app.desktop");
		let lines: Vec<&str> = helper.lines().collect();
		assert!(lines.contains(&"X-XFCE-Category=TerminalEmulator"), "{helper}");
		assert!(lines.contains(&"X-XFCE-Commands='/opt/example/example';"), "{helper}");
		assert!(
			lines.contains(&"X-XFCE-CommandsWithParameter='/opt/example/example' -e \"%s\";"),
			"{helper}"
		);
		// Without folders' default, folders stay out of the file entry.
		let open = text(&layout(&app, &associations, false), "com.example.app.open.desktop");
		assert!(open.contains("\nMimeType=text/markdown;\n"), "{open}");
		// Any other app's launcher opens its files itself, declaring its own
		// categories.
		app.bundle.desktop = crate::DesktopEntry { categories: &["Office"], command_flag: None };
		let plain = layout(&app, &associations, true);
		assert_eq!(plain.len(), 2, "URL entry, launcher");
		let url = text(&plain, "applications/com.example.app.url.desktop");
		assert!(!url.contains("StartupWMClass"), "{url}");
		let launcher = text(&plain, "applications/com.example.app.desktop");
		assert!(launcher.contains("\nStartupWMClass=com.example.app\n"), "{launcher}");
		assert!(launcher.contains("--open-file %f\nMimeType=text/markdown;inode/directory;\n"));
		assert!(launcher.contains("\nCategories=Office;\n"), "{launcher}");
		assert!(!launcher.contains("TerminalEmulator"), "{launcher}");
		assert!(!launcher.contains("X-TerminalArgExec"), "{launcher}");
	}

	#[test]
	fn folders_count_as_defaulted_only_by_an_installed_named_entry() {
		let tmp = std::env::temp_dir().join(format!("stencil-mimeapps-{}", std::process::id()));
		let (config, data) = (tmp.join("config"), tmp.join("data"));
		std::fs::create_dir_all(data.join("applications")).expect("data");
		let vars = |key: &str| -> Option<std::ffi::OsString> {
			match key {
				"HOME" => Some(tmp.join("home").into()),
				"XDG_CONFIG_HOME" => Some(config.clone().into()),
				"XDG_CONFIG_DIRS" => Some(tmp.join("etc").into()),
				"XDG_DATA_HOME" => Some(tmp.join("home-data").into()),
				"XDG_DATA_DIRS" => Some(data.clone().into()),
				"XDG_CURRENT_DESKTOP" => Some("ubuntu:GNOME".into()),
				_ => None,
			}
		};
		let env = Env::new(&vars);
		assert!(!folders_have_default(env), "nothing names a default");
		let list = data.join("applications/gnome-mimeapps.list");
		std::fs::write(
			&list,
			"[Added Associations]\ninode/directory=files.desktop;\n[Default \
			 Applications]\ntext/plain=edit.desktop\ninode/directory = gone.desktop; files.desktop;\n",
		)
		.expect("list");
		assert!(!folders_have_default(env), "neither named entry is installed");
		std::fs::write(data.join("applications/files.desktop"), "[Desktop Entry]\n").expect("entry");
		assert!(folders_have_default(env), "the desktop's own list names an installed one");
		std::fs::remove_file(&list).expect("rm");
		std::fs::create_dir_all(&config).expect("config");
		std::fs::write(
			config.join("mimeapps.list"),
			"[Added Associations]\ninode/directory=files.desktop;\n",
		)
		.expect("added only");
		let added_only = folders_have_default(env);
		std::fs::remove_dir_all(&tmp).expect("cleanup");
		assert!(!added_only, "an added association is no default");
	}
}
