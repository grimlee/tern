//! Tests of file blocks: opening, loading, editing, saving and closing through
//! a real file hub.

use std::{
	thread,
	time::{Duration, Instant},
};

use super::{
	paths::{file_url_text, fold_posix, linked_path},
	*,
};
use crate::{
	daemon::client::Update,
	session::{Session, hosts::LOCAL},
	settings::Settings,
};

#[cfg(desktop)]
#[test]
fn dropping_a_path_query_cancels_its_outstanding_rpc() {
	let dir = tempfile::tempdir().unwrap();
	let root = dir.path();
	std::fs::write(root.join("Cargo.toml"), "").unwrap();
	let file = root.join("query.rs");
	std::fs::write(&file, "fn main() {}").unwrap();
	let hub = hub();
	let mut app = Tern::new(Session::new(Settings::default(), root.to_owned(), true));
	app.files.client.in_process(LOCAL, &hub);
	app.files
		.client
		.set_lsp_config(crate::files::tests::mock_lsp());
	let query = app.files.lsp_query(
		file.display().to_string(),
		"hover",
		serde_json::json!({"line":1,"col":1}),
	);
	let wait_for = |app: &mut Tern, marker: &str| {
		let deadline = Instant::now() + Duration::from_secs(5);
		while !root.join(marker).exists() {
			assert!(Instant::now() < deadline, "no {marker}");
			poll(app);
			thread::sleep(Duration::from_millis(2));
		}
	};
	wait_for(&mut app, "hovering");
	drop(query);
	wait_for(&mut app, "canceled");
}

#[test]
fn markdown_images_resolve_against_the_file() {
	let tmp = tempfile::tempdir().expect("a temporary folder");
	let repo = tmp.path().join("repo");
	std::fs::create_dir_all(repo.join(".git")).expect("a repository");
	std::fs::create_dir_all(repo.join("docs")).expect("a folder in it");
	std::fs::create_dir_all(repo.join("img")).expect("an image folder");
	std::fs::write(repo.join("img/a.png"), b"png").expect("an image");
	let shot = tmp.path().join("shot.png");
	std::fs::write(&shot, b"png").expect("an image outside the repository");
	let readme = FileRef { host: LOCAL, path: repo.join("docs/README.md") };
	// `/`-rooted: the repository's, as GitHub reads it, when it is there.
	assert_eq!(asset_path(&readme, "/img/a.png"), repo.join("img/a.png"));
	// Else the file system's: an absolute path written in a repository.
	assert_eq!(asset_path(&readme, &shot.to_string_lossy()), shot);
	assert_eq!(asset_path(&readme, "b.png"), repo.join("docs/b.png"));
	assert_eq!(asset_path(&readme, "./pics/my%20b.png?raw=1"), repo.join("docs/pics/my b.png"));
	assert_eq!(asset_path(&readme, "../img/a.png#gh-dark-mode-only"), repo.join("img/a.png"));
	let url = format!("file://{}", shot.to_string_lossy().replace(' ', "%20"));
	assert_eq!(asset_path(&readme, &url), shot);
	let outside = FileRef { host: LOCAL, path: tmp.path().join("notes.md") };
	assert_eq!(asset_path(&outside, "/img/a.png"), PathBuf::from("/img/a.png"));
	assert_eq!(asset_path(&outside, "~/a.png"), crate::session::home_dir().join("a.png"));
}

/// A rendered Markdown file draws its images from disk through the file
/// hub (relative, absolute, `file://`, `data:`), a wide one scaled to the
/// column keeping its ratio, and a missing one as a chip with its alt text.
#[test]
fn a_rendered_markdown_file_shows_its_images() {
	let dir = tempfile::tempdir().expect("tmp");
	let dir = dir.path().canonicalize().expect("canonical");
	let png = |w: u32, h: u32| {
		let mut bytes = Vec::new();
		let pixel = stencil_color::Rgba8::new(40, 120, 220, 255);
		let pixels = vec![pixel; (w * h) as usize];
		stencil_image::encode_png(w, h, &pixels, &mut bytes).expect("encodes");
		bytes
	};
	std::fs::create_dir_all(dir.join("img")).expect("a folder");
	std::fs::write(dir.join("img/red box.png"), png(40, 30)).expect("an image");
	std::fs::write(dir.join("wide.png"), png(4000, 400)).expect("a wide image");
	let abs = dir.join("abs.png");
	std::fs::write(&abs, png(20, 20)).expect("an image");
	let data = {
		use stencil_encoding::base64::{Engine as _, STANDARD};
		STANDARD.encode(png(8, 8))
	};
	let text = format!(
		"![relative](img/red%20box.png)\n\n![wide](./wide.png)\n\n![gone](nope.png)\n\n\
		 ![absolute]({abs})\n\n![url](file://{abs})\n\n![inline](data:image/png;base64,{data})\n\n\
		 <img src=\"img/red%20box.png\" alt=\"html\">\n",
		abs = abs.display(),
	);
	let hub = hub();
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.clone(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.files.client.in_process(LOCAL, &hub);
	app.files.linked.push((LOCAL, None));
	app.files.local = true;
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let file = file_in(&dir, "doc.md", &text);
	open(&mut app, Open::new(file, Where::Default)).expect("a block");

	fn images(ui: &stencil_ui::Document, id: NodeId, out: &mut Vec<NodeId>) {
		if ui.has_class(id, "md-img") {
			out.push(id);
		}
		for &c in ui.children(id) {
			images(ui, c, out);
		}
	}
	let shown = |app: &Tern| {
		let mut found = Vec::new();
		images(&app.ui, app.ui.body(), &mut found);
		found
			.into_iter()
			.map(|el| {
				let alt = app
					.ui
					.attr(el, "aria-label")
					.and_then(|a| a.text())
					.map_or_default(|a| a.into_owned());
				let state = if app.ui.has_class(el, "framed") {
					"drawn"
				} else if app.ui.has_class(el, "missing") {
					"missing"
				} else {
					"loading"
				};
				(alt, state)
			})
			.collect::<Vec<_>>()
	};
	let want = [
		("relative", "drawn"),
		("wide", "drawn"),
		("gone", "missing"),
		("absolute", "drawn"),
		("url", "drawn"),
		("inline", "drawn"),
		("html", "drawn"),
	]
	.map(|(alt, state)| (alt.to_owned(), state));
	let deadline = Instant::now() + Duration::from_secs(10);
	while shown(&app) != want {
		assert!(Instant::now() < deadline, "the images never landed: {:?}", shown(&app));
		// A frame: the hub's answers, the views' ticks (asking for images,
		// landing decodes) and the callbacks they queue.
		poll(&mut app);
		app.render();
		crate::view::stage::tick(&mut app);
		app.ui.run_callbacks();
		app.drain_deferred();
		app.ui.update(0.0);
		thread::sleep(Duration::from_millis(5));
	}

	let mut found = Vec::new();
	images(&app.ui, app.ui.body(), &mut found);
	let wide = app.ui.rect(found[1]).raw();
	let column = app
		.ui
		.parent(found[1])
		.map(|p| app.ui.rect(p).raw())
		.expect("its paragraph");
	assert!(wide.w > 0.0 && wide.w <= column.w, "fits the column: {wide:?} in {column:?}");
	assert!((wide.w / wide.h - 10.0).abs() < 0.2, "keeps its ratio: {wide:?}");
	let gone = found[2];
	let label: String = app
		.ui
		.children(gone)
		.iter()
		.filter(|&&c| app.ui.has_class(c, "md-img-alt"))
		.map(|&c| app.ui.text_content(c))
		.collect();
	assert_eq!(label, "gone", "a missing image shows its alt text");
}

#[test]
fn a_system_open_reveals_the_existing_file_without_replacing_another() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, first) = window_on(&hub, dir.path());
	let other = file_in(dir.path(), "two.txt", "two");
	open_files(&mut app, std::slice::from_ref(&other.path));
	let second = app.session.focus_id().expect("new tab");
	assert_ne!(first, second);
	let tabs = app.session.tabs.len();
	open_files(&mut app, &[dir.path().join("block.md")]);
	assert_eq!(app.session.focus_id(), Some(first));
	assert_eq!(app.session.tabs.len(), tabs);
	assert_eq!(app.session.blocks_showing(&other), [second]);
}

#[test]
fn cpu_profiles_open_as_profiles_and_source_opens_as_a_file() {
	let dir = tempfile::tempdir().expect("tmp");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.session.set_wake(stencil_thread::Wake::Noop);
	let path = dir.path().join("capture.CPUPROFILE");
	let file = FileRef::local(&path);
	let id = open(&mut app, Open::new(file.clone(), Where::Tab)).expect("profile");
	until(&mut app, "profile block", |app| app.session.pane(id).and_then(Pane::profile).is_some());
	assert_eq!(
		app.session
			.pane(id)
			.and_then(Pane::profile)
			.map(|b| &b.path),
		Some(&path)
	);
	let source = open_source(&mut app, Open::new(file, Where::Tab)).expect("source");
	assert!(app.session.pane(source).and_then(Pane::file).is_some());
	assert_ne!(source, id);
	assert!(
		associations()
			.file_types
			.iter()
			.any(|f| f.extensions.iter().any(|e| e == "cpuprofile"))
	);
}

#[test]
fn a_local_page_from_the_files_pane_opens_in_a_browser_block() {
	let dir = tempfile::tempdir().expect("tmp");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	// Opens resolve this machine's paths to canonical ones (macOS's
	// `/var` is `/private/var`).
	let path = dir.path().canonicalize().expect("dir").join("index.html");
	std::fs::write(&path, "<h1>hi</h1>").expect("write");
	let url = stencil_os::path::file_url(&path).expect("url");
	app.session.set_wake(stencil_thread::Wake::Noop);
	let file = FileRef::local(&path);
	let page = open_from(&mut app, Open::new(file.clone(), Where::Tab), plugins::Origin::Files)
		.block()
		.expect("page");
	until(&mut app, "browser block", |app| app.session.browser_showing(&url) == Some(page));
	assert_eq!(app.session.browser_showing(&url), Some(page));
	assert!(app.session.pane(page).and_then(Pane::file).is_none());
	// A line asks for the source.
	let mut source = Open::new(file, Where::Tab);
	source.line = Some(1);
	let source = open_from(&mut app, source, plugins::Origin::Files)
		.block()
		.expect("source");
	assert!(app.session.pane(source).and_then(Pane::file).is_some());
}

#[test]
fn owning_hub_routes_the_contents_not_the_suffix_and_never_promotes_markup() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(
		dir.path(),
		"report.sqlite",
		r#"{"cells":[],"nbformat":4,"nbformat_minor":5,"metadata":{}}"#,
	);
	let nb = open(&mut app, Open::new(file, Where::Tab)).expect("block");
	until(&mut app, "renamed notebook", |app| {
		app.stage
			.registered::<crate::view::notebook::NotebookView>(nb)
			.is_some()
	});

	let database = dir.path().join("report.ipynb");
	stencil_db::sqlite::conn::Conn::new()
		.open(stencil_db::sqlite::conn::Target::Create(database.clone()), &Default::default())
		.expect("create database");
	let file = FileRef::local(database.canonicalize().expect("canonical"));
	let db = open(&mut app, Open::new(file.clone(), Where::Tab)).expect("block");
	until(&mut app, "renamed database", |app| {
		app.stage
			.registered::<crate::view::sqlite::SqliteView>(db)
			.is_some()
			&& app
				.session
				.pane(db)
				.and_then(Pane::sqlite)
				.is_some_and(|b| b.target.path() == Some(&file.path))
	});

	for (name, text) in [
		("plain.txt", "<html><title>not a page</title></html>"),
		("vector.html", "<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
	] {
		let file = file_in(dir.path(), name, text);
		let id = open_from(&mut app, Open::new(file, Where::Tab), plugins::Origin::Files)
			.block()
			.expect("block");
		until(&mut app, "markup stays in a file block", |app| app.files.doc_of_block(id).is_some());
		assert!(app.session.pane(id).and_then(Pane::file).is_some());
	}
}

/// A file dropped on a document links relative to the document's folder
/// when they share more than the root.
#[test]
fn dropped_files_link_relative_to_the_document() {
	let dir = Path::new("/Users/me/notes");
	let link = |p: &str| relative_link(dir, Path::new(p));
	assert_eq!(link("/Users/me/notes/img/cat photo.png").as_deref(), Some("img/cat photo.png"));
	assert_eq!(link("/Users/me/Desktop/a.pdf").as_deref(), Some("../Desktop/a.pdf"));
	assert_eq!(link("/Users/you/a.pdf").as_deref(), Some("../../you/a.pdf"));
	assert_eq!(link("/tmp/a.png"), None, "only the root in common");
	assert_eq!(relative_link(dir, Path::new("rel/a.png")), None);
}

/// The web client never reads a video or audio file from a disk or
/// copies it to one: it has neither (`std::env::temp_dir` panics there). A
/// native client reads its own files from disk and copies the rest.
#[test]
fn the_browser_reads_no_host_file_from_disk_nor_copies_it() {
	let remote = LOCAL + 1;
	for (host, revision) in [(LOCAL, false), (LOCAL, true), (remote, false), (remote, true)] {
		assert_eq!(ReadFrom::of(host, revision, true), ReadFrom::Nowhere, "{host} {revision}");
	}
	assert_eq!(ReadFrom::of(LOCAL, false, false), ReadFrom::Disk);
	assert_eq!(ReadFrom::of(LOCAL, true, false), ReadFrom::Copy, "a revision is not on disk");
	assert_eq!(ReadFrom::of(remote, false, false), ReadFrom::Copy);
}

/// A Windows client opens the drive path every way tools write it, not a
/// path on the current drive that does not exist.
#[test]
fn windows_file_urls_keep_their_drive() {
	let text = |url: &str| file_url_text(url, true, |_| true).map(|(path, ..)| path);
	let memo = "C:/Users/山田/メモ.txt";
	for url in [
		"file:///C:/Users/%E5%B1%B1%E7%94%B0/%E3%83%A1%E3%83%A2.txt",
		"file://host/C:/Users/山田/メモ.txt",
		"file://C:/Users/山田/メモ.txt",
	] {
		assert_eq!(text(url).as_deref(), Some(memo), "{url}");
	}
	let eza = r"file://C:\Users\山田\メモ.txt";
	assert_eq!(text(eza).as_deref(), Some(r"C:\Users\山田\メモ.txt"));
	assert_eq!(text(r"file://host/C:\x").as_deref(), Some(r"C:\x"));
	let at = file_url_text("file:///C:/a.rs#L3C9", true, |_| true);
	assert_eq!(at, Some((String::from("C:/a.rs"), Some(3), Some(9))));
	// Elsewhere the first segment is the host.
	let unix = file_url_text("file://C:/x", false, |_| true);
	assert_eq!(unix.map(|(path, ..)| path).as_deref(), Some("/x"));
}

/// The links Lens writes for Windows paths (`file_url_of`) open those
/// paths: a drive path, and a UNC share on its server rather than
/// `\share\…` on the current drive, escapes and all.
#[test]
fn windows_file_urls_round_trip_from_lens() {
	// `me` is this machine; any other name is a server.
	let open = |url: &str| file_url_text(url, true, |server| server != "me");
	let path = |p: &str| {
		let url = stencil_os::path::file_url_of(p.as_bytes(), stencil_os::path::PathStyle::Windows)?;
		open(&url).map(|(path, ..)| path)
	};
	let memo = "C:/Users/山田/メモ #1.txt";
	assert_eq!(path(memo).as_deref(), Some(memo));
	let share = path("//server/share/山田/メモ.txt");
	assert_eq!(share.as_deref(), Some(r"\\server\share\山田\メモ.txt"));
	assert_eq!(path("//サーバ/共有/a.txt").as_deref(), Some(r"\\サーバ\共有\a.txt"));
	let at = open("file://server/share/a.rs#L3");
	assert_eq!(at, Some((String::from(r"\\server\share\a.rs"), Some(3), None)));
	// This machine's own name, `localhost` or none: a path here.
	for url in ["file://me/Users/x", "file://localhost/Users/x", "file:///Users/x"] {
		assert_eq!(open(url).map(|(path, ..)| path).as_deref(), Some("/Users/x"), "{url}");
	}
	// A remote host's pane on a Windows client: the name is that host.
	let remote = file_url_text("file://box/home/me/x", true, |_| false);
	assert_eq!(remote.map(|(path, ..)| path).as_deref(), Some("/home/me/x"));
}

/// A remote document's `~` link is the remote home, not this machine's,
/// and a `..` above it stays for the host's hub to resolve.
#[test]
fn remote_document_links_keep_the_hosts_home() {
	let (host, dir) = (3, Path::new("/home/me/docs"));
	assert_eq!(linked_path(host, dir, "~/notes.md"), Path::new("~/notes.md"));
	assert_eq!(linked_path(host, dir, "~/../file"), Path::new("~/../file"));
	assert_eq!(linked_path(host, dir, "~/a/../../file"), Path::new("~/../file"));
	assert_eq!(linked_path(host, dir, "../a.md"), Path::new("/home/me/a.md"));
	assert_eq!(linked_path(host, dir, "/etc/hosts"), Path::new("/etc/hosts"));
	// On this machine `~` is its home.
	let home = crate::session::home_dir();
	assert_eq!(linked_path(LOCAL, dir, "~/notes.md"), home.join("notes.md"));
}

/// A remote Windows host's path stays whole on a Mac, whose rules call
/// it relative, rather than going under the pane's directory.
#[test]
fn remote_windows_paths_are_absolute_on_any_client() {
	let (host, dir) = (3, Path::new(r"C:\Users\me\proj"));
	let shot = r"C:\Users\me\.cache\tern\attachments\00ab\shot.png";
	assert_eq!(linked_path(host, dir, shot), Path::new(shot));
	// omp's and `file:` URLs' form of a drive path.
	assert_eq!(linked_path(host, dir, "/C:/Users/me/a.png"), Path::new("C:/Users/me/a.png"));
	let unc = r"\\server\share\a.md";
	assert_eq!(linked_path(host, Path::new("/home/me"), unc), Path::new(unc));
	let link = file_url("file:///C:/Users/me/a.rs#L3", host, dir);
	assert_eq!(link, Some((PathBuf::from("C:/Users/me/a.rs"), Some(3), None)));
	let eza = file_url(r"file://C:\Users\me\a.rs", host, dir).map(|(path, ..)| path);
	assert_eq!(eza, Some(PathBuf::from(r"C:\Users\me\a.rs")));
}

/// A window whose daemon attaches after its first frames (one boot
/// started, a stale one replaced) shows the daemon's notes, not empty
/// ones of its own in-process hub.
#[test]
fn a_daemon_attaching_after_the_first_frames_serves_its_notes() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = crate::daemon::private_socket(dir.path());
	// The daemon's notes: `<socket>.state` → `<socket>.buffers` →
	// `<socket>.notes`.
	let journals = socket.with_added_extension("buffers");
	let notes = crate::files::hub::notes_dir(&journals);
	std::fs::create_dir_all(&notes).expect("notes dir");
	let id = "0123456789abcdef0123456789abcdef";
	std::fs::write(notes.join(format!("{id}.md")), "kept by the daemon\n").expect("note");
	let served = socket.clone();
	stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
		.spawn(move || crate::daemon::serve(&served))
		.expect("daemon thread");

	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let deadline = Instant::now() + Duration::from_secs(5);
	let (client, welcome) = loop {
		match Client::connect_to(&socket) {
			Ok(attached) => break attached,
			Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
		}
		thread::sleep(Duration::from_millis(5));
	};
	app.session.attach(client, welcome);
	app.session.set_wake(stencil_thread::Wake::Noop);
	let block = open(&mut app, Open::new(FileRef::note(LOCAL, id), Where::Default))
		.expect("the note's block");

	let deadline = Instant::now() + Duration::from_secs(10);
	let text = loop {
		poll(&mut app);
		app.render();
		let doc = app.files.doc_of_block(block);
		if let Some(text) = doc
			.filter(|d| d.load == Load::Ready)
			.and_then(|d| d.text.clone())
		{
			break text.borrow().text.to_string();
		}
		assert!(Instant::now() < deadline, "the note never loaded");
		thread::sleep(Duration::from_millis(10));
	};
	assert_eq!(text, "kept by the daemon\n");
}

/// A window whose daemon connection was replaced (Restart session
/// daemon, a reattach) opens files through the new one, though the old
/// connection's loss reaches the file link only after.
#[test]
fn files_open_through_a_replaced_daemon_connection() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = crate::daemon::private_socket(dir.path());
	let served = socket.clone();
	stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
		.spawn(move || crate::daemon::serve(&served))
		.expect("daemon thread");
	let path = dir.path().join("CHANGELOG.md");
	std::fs::write(&path, "# Changelog\n").expect("file");
	let connect = || {
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			match Client::connect_to(&socket) {
				Ok(attached) => break attached,
				Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
			}
			thread::sleep(Duration::from_millis(5));
		}
	};

	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let (old, welcome) = connect();
	app.session.attach(old.clone(), welcome);
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	// The new connection takes over and the old one closes; its loss is
	// queued for the file link (it hears before the session does).
	let (new, welcome) = connect();
	app.session.attach(new, welcome);
	let deadline = Instant::now() + Duration::from_secs(5);
	while !old.updates().contains(&Update::Lost) {
		assert!(Instant::now() < deadline, "the old connection never closed");
		thread::sleep(Duration::from_millis(5));
	}
	app.render();
	poll(&mut app);

	let block = open(&mut app, Open::new(FileRef::local(&path), Where::Default)).expect("the block");
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		app.render();
		match app.files.doc_of_block(block).map(|d| &d.load) {
			Some(Load::Ready) => break,
			Some(Load::Failed(failure)) => panic!("the file did not open: {failure:?}"),
			_ => assert!(Instant::now() < deadline, "the file never loaded"),
		}
		thread::sleep(Duration::from_millis(10));
	}
}

/// Every block on a file shows it the one way its content settled: a
/// second block on a binary `.obj` (a compiler's object file) shows
/// hex as the first does, not the 3D view the name suggests.
#[test]
fn a_block_opened_on_an_open_file_shows_its_settled_kind() {
	let dir = tempfile::tempdir().expect("tmp");
	let path = dir.path().join("main.obj");
	std::fs::write(&path, b"\x64\x86\x01\0\0\0\0\0\0\0\0\0\0\0\0\0.text\0\0\0").expect("file");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let shown = |app: &Tern, id: u64| {
		app.session
			.pane(id)
			.and_then(Pane::file)
			.map(|b| (b.kind, b.mode))
	};
	let file = FileRef::local(&path);
	let first = open(&mut app, Open::new(file.clone(), Where::Default)).expect("the block");
	let deadline = Instant::now() + Duration::from_secs(10);
	while shown(&app, first) != Some((Kind::Hex, Mode::Hex)) {
		assert!(Instant::now() < deadline, "never settled: {:?}", shown(&app, first));
		poll(&mut app);
		app.render();
		thread::sleep(Duration::from_millis(10));
	}

	let second = open(&mut app, Open::new(file, Where::Beside)).expect("a second block");
	app.render();
	assert_ne!(second, first);
	assert_eq!(shown(&app, second), Some((Kind::Hex, Mode::Hex)));
}

#[test]
fn a_text_named_mesh_uses_the_model_renderer_unless_source_was_chosen() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let ply = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float \
	           y\nproperty float z\nend_header\n0 0 0\n";
	for (name, source) in [("model.txt", false), ("source.txt", true)] {
		let file = file_in(dir.path(), name, ply);
		let req = Open::new(file, Where::Beside);
		let id = if source {
			open_source(&mut app, req)
		} else {
			open(&mut app, req)
		}
		.expect("block");
		until(&mut app, "mesh detection", |app| {
			app.session
				.pane(id)
				.and_then(Pane::file)
				.is_some_and(|b| b.kind == Kind::Model)
		});
		let view = super::views::file_handle(&app, id)
			.and_then(|h| h.view(&app.ui))
			.expect("file view");
		assert_eq!(view.mode(), if source { Mode::Text } else { Mode::Model });
	}
}

/// An image without any NUL is still bytes, not the Markdown buffer its
/// name and a text decoder might suggest.
#[test]
fn a_text_named_image_reaches_the_file_blocks_image_renderer() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "notes.md", "P3\n2 1\n255\n255 0 0 0 0 255\n");
	let id = open(&mut app, Open::new(file, Where::Beside)).expect("image block");
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		app.render();
		views::tick(&mut app, &[id], true);
		if let Some(view) = super::views::file_handle(&app, id).and_then(|h| h.view(&app.ui))
			&& view.mode() == Mode::Image
			&& view
				.image_facts(&app.ui)
				.is_some_and(|f| (f.width, f.height) == (2, 1))
		{
			break;
		}
		assert!(Instant::now() < deadline, "the image renderer did not receive the pixels");
		thread::sleep(Duration::from_millis(5));
	}
}

/// The mounted peek reads past the signature window only after inspecting
/// it: even a local movie name or a remote text name can hold a picture.
#[test]
fn a_peek_renders_the_inspected_image_on_its_own_host() {
	use stencil_ui::gfx::Rect;

	use crate::view::quicklook;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let remote = 7;
	app.files.client.in_process(remote, &hub);
	let row = Rect::new(20.0, 120.0, 200.0, 22.0);
	let side = Rect::new(0.0, 0.0, 240.0, 800.0);
	let mut pixels = b"P6\n128 64\n255\n".to_vec();
	pixels.resize(pixels.len() + 128 * 64 * 3, 0x7f);
	for (host, name) in [(LOCAL, "movie.mp4"), (remote, "report.md")] {
		let path = dir.path().join(name);
		std::fs::write(&path, &pixels).expect("picture");
		let file = FileRef { host, path };
		assert!(quicklook::open_row(&mut app, &file, row, side, false));
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			poll(&mut app);
			quicklook::tick(&mut app, true);
			if let Some(view) = quicklook::editor(&app).and_then(|h| h.view(&app.ui))
				&& view.mode() == Mode::Image
				&& view
					.image_facts(&app.ui)
					.is_some_and(|f| (f.width, f.height, f.bytes) == (128, 64, pixels.len() as u64))
			{
				break;
			}
			assert!(Instant::now() < deadline, "{name} did not render as the complete image");
			thread::sleep(Duration::from_millis(5));
		}
	}
}

#[test]
fn a_utf16_peek_shows_decoded_text_instead_of_hex() {
	use stencil_ui::gfx::Rect;

	use crate::view::quicklook;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let host = 7;
	app.files.client.in_process(host, &hub);
	let path = dir.path().join("notes.txt");
	let text = "雪と𐐷\r\nété";
	let mut bytes = vec![0xff, 0xfe];
	bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
	std::fs::write(&path, bytes).expect("UTF-16LE fixture");
	assert!(quicklook::open_row(
		&mut app,
		&FileRef { host, path },
		Rect::new(20.0, 120.0, 200.0, 22.0),
		Rect::new(0.0, 0.0, 240.0, 800.0),
		false,
	));
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		quicklook::tick(&mut app, true);
		if let Some(editor) = quicklook::editor(&app)
			&& editor.with(&mut app.ui, |_, view, doc| {
				let Some(doc) = doc else {
					return false;
				};
				assert_eq!(view.mode(), Mode::Text);
				assert_eq!(doc.text.text(0..doc.text.len()).as_ref(), text);
				true
			}) == Some(true)
		{
			break;
		}
		assert!(Instant::now() < deadline, "the preview never decoded UTF-16 text");
		thread::sleep(Duration::from_millis(5));
	}
}

#[test]
fn the_explorer_inspector_reads_a_text_named_picture_beyond_the_text_limit() {
	use crate::view::explorer;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let gallery = dir.path().join("gallery");
	std::fs::create_dir(&gallery).expect("fixture directory");
	let path = gallery.join("drawing.txt");
	let mut bytes = b"P6\n640 600\n255\n".to_vec();
	bytes.resize(bytes.len() + 640 * 600 * 3, 0x7f);
	std::fs::write(&path, &bytes).expect("picture");

	let id = app.session.open_explorer(Some(gallery), Where::Beside);
	app.session
		.update_explorer(id, |block| block.preview_open = true);
	app.render();
	app.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(id)
		.expect("Files pane")
		.pending_select = Some(path);
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		explorer::poll(&mut app);
		explorer::sync(&mut app, id);
		if let Some(view) = explorer::editor(&app, id)
			&& view.mode() == Mode::Image
			&& view
				.image_facts(&app.ui)
				.is_some_and(|f| (f.width, f.height, f.bytes) == (640, 600, bytes.len() as u64))
		{
			break;
		}
		assert!(Instant::now() < deadline, "the inspector did not render the complete picture");
		thread::sleep(Duration::from_millis(5));
	}
}

#[test]
fn a_disconnected_thumbnail_wakes_files_and_completes_without_a_pane() {
	let dir = tempfile::tempdir().unwrap();
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
	let (wake, woke) = flume::bounded(1);
	app.files.set_wake(stencil_thread::Wake::new(move || {
		let _ = wake.try_send(());
	}));
	let file = FileRef { host: 1, path: PathBuf::from("/photos/portrait.jpg") };
	for connected in [false, true] {
		if connected {
			app.files
				.client
				.connect(file.host, &Client::replaying(crate::daemon::wire::VERSION));
		}
		let (reply, result) = flume::bounded(1);
		fetch_thumbnail(&mut app, &file, move |_, png| reply.send(png).unwrap());
		if connected {
			app.files.client.disconnect(file.host);
		}
		woke
			.try_recv()
			.expect("a failed request wakes Files even without a hub reply");
		poll(&mut app);
		assert!(result.try_recv().expect("callback delivered").is_none());
	}
}

/// A file `name` holding `text` in `dir`, by its canonical path.
fn file_in(dir: &Path, name: &str, text: &str) -> FileRef {
	let path = dir.join(name);
	std::fs::write(&path, text).expect("fixture");
	FileRef::local(path.canonicalize().expect("canonical"))
}

/// A window whose files on this machine go to `hub` in process, and a
/// file block in it (on `block.md`) for documents to belong to.
fn window_on(hub: &Arc<crate::files::hub::Hub>, dir: &Path) -> (Tern, u64) {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.files.client.in_process(LOCAL, hub);
	app.files.linked.push((LOCAL, None));
	app.files.local = true;
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let file = file_in(dir, "block.md", "");
	let block = open(&mut app, Open::new(file, Where::Default)).expect("a block");
	until(&mut app, "bound document", |app| app.files.doc_of_block(block).is_some());
	(app, block)
}

/// A hub without journals.
fn hub() -> Arc<crate::files::hub::Hub> {
	Arc::new(crate::files::hub::Hub::start(None).expect("hub"))
}

/// Polls `app` until `done` holds.
fn until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(10);
	while !done(app) {
		assert!(Instant::now() < deadline, "gave up waiting for {what}");
		poll(app);
		app.render();
		thread::sleep(Duration::from_millis(5));
	}
}

/// Polls another window's `files` until it hears an event `done` accepts.
fn hear(files: &mut client::Files, what: &str, done: impl Fn(&FileEvent) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let heard: Vec<FileEvent> = files.poll().collect();
		if heard.iter().any(&done) {
			return;
		}
		assert!(Instant::now() < deadline, "gave up waiting for {what}");
		thread::sleep(Duration::from_millis(5));
	}
}

/// Whether handle `h`'s document loaded.
fn loaded(app: &Tern, h: DocHandle) -> bool {
	document(app, h).is_some_and(|s| s.load == Load::Ready)
}

/// Handle `h`'s text.
fn text_of(app: &Tern, h: DocHandle) -> Option<String> {
	document(app, h)?.text.map(|t| t.to_string())
}

#[test]
fn language_server_follows_the_focused_source_not_its_neighbours() {
	use lsp::{Status, focused_server};
	use stencil_lsp::ServerStatus;

	let dir = tempfile::tempdir().unwrap();
	let (mut app, left) = window_on(&hub(), dir.path());
	app.session.set_file_mode(left, Mode::Rendered);
	assert!(focused_server(&app).is_none());
	app.session.set_file_mode(left, Mode::Source);
	let doc = app.files.doc_of_block(left).unwrap().id;
	lsp::on_status(
		&mut app,
		doc,
		"marksman".into(),
		"markdown".into(),
		"/project".into(),
		ServerStatus::Error("server exited".into()),
		None,
	);

	// Focus moves before the second document is bound. Same language, same
	// host, but no report for this file yet.
	let other = FileRef::local(dir.path().join("two.MD"));
	let right = app
		.session
		.open_file(&Open::new(other, Where::Beside))
		.unwrap()
		.id;
	app.session.set_file_mode(right, Mode::Source);
	let waiting = focused_server(&app).unwrap();
	assert_eq!((waiting.block, waiting.state, waiting.server), (right, Status::Waiting, None));
	app.session.focus(left);
	let failed = focused_server(&app).unwrap();
	assert_eq!((failed.block, failed.host, failed.language), (left, LOCAL, "markdown"));
	assert_eq!(
		(failed.state, failed.server, failed.workspace, failed.error),
		(Status::Error, Some("marksman"), Some("/project"), Some("server exited"))
	);
	app.files.client.disconnect(LOCAL);
	let disconnected = focused_server(&app).unwrap();
	assert!(!disconnected.online);
	assert_eq!((disconnected.state, disconnected.error), (Status::Waiting, None));

	let unsupported = FileRef::local(dir.path().join("plain.txt"));
	app.session
		.open_file(&Open::new(unsupported, Where::Replace(left)))
		.unwrap();
	assert!(focused_server(&app).is_none());
}

#[test]
fn lsp_definition_lands_on_the_symbol_in_loaded_and_unopened_files() {
	use stencil_lsp::{
		types::{Location, Position, Range},
		uri::path_to_uri,
	};

	let dir = tempfile::tempdir().unwrap();
	let (mut app, origin) = window_on(&hub(), dir.path());
	let source = "\t/*🦀*/ int answer;\n\tint other;\n";
	let file = file_in(dir.path(), "symbols.txt", source);
	let location = |line, character| {
		let pos = Position::new(line, character);
		Location { uri: path_to_uri(&file.path), range: Range::new(pos, pos) }
	};
	let head = |app: &Tern, id| {
		super::views::code_handle(app, id)?
			.view(&app.ui)
			.map(|code| code.primary_head())
	};

	lsp::jump_to_location(&mut app, origin, LOCAL, &location(0, 12), false);
	let target = focused(&app).unwrap();
	until(&mut app, "definition in newly opened source", |app| {
		head(app, target) == source.find("answer")
	});
	assert_eq!(app.files.doc_of_block(target).unwrap().file, file);

	lsp::jump_to_location(&mut app, target, LOCAL, &location(1, 5), false);
	assert_eq!(head(&app, target), source.find("other"));
	lsp::jump_to_location(&mut app, target, LOCAL, &location(0, 12), true);
	let beside = focused(&app).unwrap();
	assert_ne!(beside, target);
	assert_eq!(head(&app, beside), source.find("answer"));
	assert_eq!(head(&app, target), source.find("other"));
}

/// The palette's Search scope finds a line through the hub, marks the
/// match and opens the file at it.
#[test]
fn project_search_lists_matching_lines_and_opens_the_file_at_one() {
	use super::super::palette::{self, Scope};

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(dir.path(), "notes.txt", "alpha\nbeta needle\n");
	palette::open_scope(&mut app, Scope::Search);
	palette::set_query(&mut app, "needle");
	let deadline = Instant::now() + Duration::from_secs(10);
	let rows = loop {
		poll(&mut app);
		let rows = palette::find(&mut app, Scope::Search, "needle");
		if !rows.is_empty() {
			break rows;
		}
		assert!(Instant::now() < deadline, "gave up waiting for the search");
		thread::sleep(Duration::from_millis(5));
	};
	let row = &rows[0];
	assert_eq!(rows.len(), 1);
	assert_eq!((row.group.as_str(), row.label.as_str()), ("notes.txt", "beta needle"));
	assert_eq!((row.sub.as_str(), &row.marks[..]), ("line 2", &[5, 6, 7, 8, 9, 10][..]));
	palette::run_found(&mut app, row, "needle");
	let opened = app
		.session
		.panes
		.iter()
		.filter_map(Pane::file)
		.find(|b| b.file.name() == "notes.txt")
		.expect("the file opened");
	assert_eq!(opened.goto, Some((1, 5)));
}

/// Typing on in the palette's Search scope keeps the last rows listed
/// while the new search runs, then lists its own.
#[test]
fn palette_search_keeps_the_last_rows_until_the_next_search_ends() {
	use super::super::palette::{self, Scope};

	fn labels(app: &mut Tern) -> Vec<String> {
		palette::find(app, Scope::Search, "")
			.into_iter()
			.map(|row| row.label)
			.collect()
	}
	fn listed(app: &mut Tern, want: &[&str]) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while labels(app) != want {
			assert!(Instant::now() < deadline, "gave up waiting for {want:?}");
			poll(app);
			thread::sleep(Duration::from_millis(5));
		}
	}

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(dir.path(), "engine.rs", "QuantumCore\nQuantumCell\n");
	palette::open_scope(&mut app, Scope::Search);
	palette::set_query(&mut app, "Quantum");
	listed(&mut app, &["QuantumCore", "QuantumCell"]);

	palette::set_query(&mut app, "QuantumCo");
	assert_eq!(labels(&mut app), ["QuantumCore", "QuantumCell"], "the last rows stay listed");
	listed(&mut app, &["QuantumCore"]);
}

/// The project search's Tab moves between the fields that show, wrapping
/// past the hidden filters, and each field's edits reach what it asks,
/// after the redraws its edits caused too.
#[test]
fn project_search_tab_cycles_the_shown_fields_and_routes_their_edits() {
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::super::search as search_view;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	search_view::open(&mut app, Some("needle".into()));
	search_view::open_replace(&mut app);
	let replace = app.ui.focused().expect("Replace on a seeded search");
	app.ui.handle_input(InputEvent::Text("thread".into()));
	app.drain_deferred();
	let state = search_view::state(&app).expect("open");
	assert_eq!(state["replacement"], "thread");
	assert_eq!(state["query"], "needle");

	let tab = |app: &mut Tern, mods| {
		app.ui.handle_input(InputEvent::KeyDown {
			key: Key::Tab,
			mods,
			repeat: false,
			physical: Default::default(),
		});
		app.drain_deferred();
	};
	tab(&mut app, Modifiers::default());
	let query = app
		.ui
		.focused()
		.expect("Tab wraps past the closed glob fields");
	assert_eq!(app.ui.input_value(query), "needle");
	tab(&mut app, Modifiers { shift: true, ..Modifiers::default() });
	assert_eq!(app.ui.focused(), Some(replace));
	// Tab selects the field's text, so typing replaces it.
	app.ui.handle_input(InputEvent::Text("s".into()));
	app.drain_deferred();
	assert_eq!(search_view::state(&app).expect("open")["replacement"], "s");
}

/// The project search streams the matches in; ⏎ in the query opens the
/// first one at its line and puts the bar away.
#[test]
fn project_search_streams_matches_and_enter_opens_the_first() {
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::super::search as search_view;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(
		dir.path(),
		"engine.rs",
		"pub struct QuantumCore {}\nimpl QuantumCore {\n\tpub fn ignite_core(&self) {}\n}\n",
	);
	search_view::open(&mut app, Some(String::from("QuantumCore")));
	until(&mut app, "project search results", |app| {
		search_view::state(app).is_some_and(|s| s["done"] == true)
	});
	let state = search_view::state(&app).expect("open");
	assert_eq!(state["query"], "QuantumCore");
	assert_eq!(state["matches"], 2);
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	app.drain_deferred();
	assert!(!search_view::is_open(&app), "opening a match puts the bar away");
	let opened = app
		.session
		.panes
		.iter()
		.filter_map(Pane::file)
		.find(|b| b.file.name() == "engine.rs")
		.expect("engine.rs opened");
	assert_eq!(opened.goto, Some((0, 11)), "at the first match");
}

/// Typing on in the project search keeps the last matches listed while
/// the new search runs, then lists its own, none included.
#[test]
fn project_search_keeps_the_last_matches_until_the_next_search_ends() {
	use super::super::search as search_view;

	let matches = |app: &Tern| search_view::state(app).expect("open")["matches"].as_u64();
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(dir.path(), "engine.rs", "QuantumCore\nQuantumCell\n");
	search_view::open(&mut app, Some(String::from("Quantum")));
	until(&mut app, "the first search", search_view::settled);
	assert_eq!(matches(&app), Some(2));

	search_view::open(&mut app, Some(String::from("QuantumCo")));
	assert!(!search_view::settled(&app));
	assert_eq!(matches(&app), Some(2), "the last matches stay listed");
	until(&mut app, "the second search", search_view::settled);
	assert_eq!(matches(&app), Some(1));

	search_view::open(&mut app, Some(String::from("QuantumX")));
	assert_eq!(matches(&app), Some(1), "the last matches stay listed");
	until(&mut app, "a search matching nothing", search_view::settled);
	assert_eq!(matches(&app), Some(0));
}

/// The palette's Workspace Symbols scope indexes symbols and opens the
/// file at the symbol.
#[test]
fn workspace_symbols_jump_to_the_symbol() {
	use super::super::palette::{self, Scope};

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(
		dir.path(),
		"engine.rs",
		"pub struct QuantumCore {}\nimpl QuantumCore {\n\tpub fn ignite_core(&self) {}\n}\n",
	);
	palette::open_scope(&mut app, Scope::WorkspaceSymbols);
	palette::set_query(&mut app, "ignite");
	let deadline = Instant::now() + Duration::from_secs(10);
	let rows = loop {
		poll(&mut app);
		let rows = palette::find(&mut app, Scope::WorkspaceSymbols, "ignite");
		if !rows.is_empty() {
			break rows;
		}
		assert!(Instant::now() < deadline, "gave up waiting for workspace symbols");
		thread::sleep(Duration::from_millis(5));
	};
	assert_eq!(rows[0].label, "ignite_core");
	palette::run_found(&mut app, &rows[0], "ignite");
	let opened = app
		.session
		.panes
		.iter()
		.filter_map(Pane::file)
		.find(|b| b.file.name() == "engine.rs")
		.expect("engine.rs opened");
	assert_eq!(opened.goto.map(|(line, _)| line), Some(2));
}

/// One block holds a document on each of two files, each saving its
/// own file.
#[test]
fn a_block_holds_documents_on_two_files() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let a = file_in(dir.path(), "a.md", "alpha\n");
	let b = file_in(dir.path(), "b.md", "beta\n");
	let ha = open_document(&mut app, block, &a, false);
	let hb = open_document(&mut app, block, &b, false);
	assert_ne!(ha, hb);
	assert_eq!(open_document(&mut app, block, &a, false), ha);
	until(&mut app, "both loads", |app| loaded(app, ha) && loaded(app, hb));
	assert_eq!(text_of(&app, ha).as_deref(), Some("alpha\n"));
	assert_eq!(text_of(&app, hb).as_deref(), Some("beta\n"));

	replace_document(&mut app, ha, "alpha 2\n");
	save_document(&mut app, ha, None, None, false);
	until(&mut app, "the save", |app| {
		document_save_state(app, ha) == SaveState::Saved { created: false }
	});
	assert_eq!(std::fs::read_to_string(&a.path).expect("a"), "alpha 2\n");
	assert_eq!(std::fs::read_to_string(&b.path).expect("b"), "beta\n");
	assert_eq!(document_save_state(&app, hb), SaveState::Idle);
	assert!(document(&app, ha).is_some_and(|s| s.clean));
}

/// A handle and a file block on one file share its document: the
/// handle's change shows in the block, without an undo entry there.
#[test]
fn a_handle_and_a_file_block_share_one_document() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "shared.md", "one\n");
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, block, &file, true);
	until(&mut app, "the load", |app| loaded(app, h));
	let doc = app.files.doc_of_handle(h).map(|d| d.id);
	assert!(doc.is_some());
	assert_eq!(app.files.doc_of_block(shown).map(|d| d.id), doc);

	let state = document(&app, h).expect("open");
	let changes = ChangeSet::insert(state.text.as_ref().map_or_default(Rope::len), 0, "zero\n");
	change_document(&mut app, h, state.version, &changes).expect("the change");
	assert!(
		change_document(&mut app, h, state.version, &changes).is_err(),
		"a change against an old version is refused"
	);
	let text = app
		.files
		.doc_of_block(shown)
		.and_then(|d| d.text.clone())
		.expect("the block's text");
	assert_eq!(text.borrow().text.to_string(), "zero\none\n");
	assert!(text.borrow_mut().undo().is_none(), "no undo entry in the block");
	assert!(!document(&app, h).expect("open").clean);
	assert!(
		app.session
			.pane(shown)
			.and_then(Pane::file)
			.is_some_and(|b| b.dirty)
	);
}

/// A handle's save over a change on disk reports `Changed` to the
/// handle alone (no Overwrite? box), and overwrites with its hash.
#[test]
fn a_save_over_an_outside_change_reports_changed() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "c.md", "x\n");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	replace_document(&mut app, h, "mine\nx\n");
	std::fs::write(&file.path, "theirs\n").expect("outside write");
	save_document(&mut app, h, None, None, false);
	assert_eq!(document_save_state(&app, h), SaveState::Saving);
	until(&mut app, "the save's answer", |app| document_save_state(app, h) != SaveState::Saving);
	let SaveState::Changed(disk) = document_save_state(&app, h) else {
		panic!("not a conflict: {:?}", document_save_state(&app, h));
	};
	assert!(app.files.asking.is_empty(), "no Overwrite? box for a handle's save");
	assert!(
		app.files
			.doc_of_handle(h)
			.is_some_and(|d| d.save_failed.is_none())
	);

	save_document(&mut app, h, None, Some(disk.hash), false);
	until(&mut app, "the overwrite", |app| {
		matches!(document_save_state(app, h), SaveState::Saved { .. })
	});
	assert_eq!(std::fs::read_to_string(&file.path).expect("read"), "mine\nx\n");
}

/// Another window's save reaches a handle as a disk change.
#[test]
fn another_windows_save_moves_the_disk_sequence() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "notes.md", "one\n");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	let seq = document(&app, h).expect("open").disk_seq;

	let mut other = client::Files::new();
	other.in_process(LOCAL, &hub);
	let doc = other.open(&file, false);
	hear(&mut other, "the other window's load", |e| matches!(e, FileEvent::Loaded { .. }));
	other.edit(doc, &ChangeSet::insert(4, 4, "two\n"));
	other.save(doc, None, None);
	hear(&mut other, "the other window's save", |e| matches!(e, FileEvent::Saved { .. }));

	until(&mut app, "the save here", |app| document(app, h).is_some_and(|s| s.disk_seq > seq));
	let state = document(&app, h).expect("open");
	assert_eq!(state.text.map(|t| t.to_string()).as_deref(), Some("one\ntwo\n"));
	assert!(state.clean);
	assert_eq!(document_save_state(&app, h), SaveState::Idle);
}

/// A hub that lost its buffers (a restart) reopens each file: the bar
/// shows only where the window's unsaved text and the disk both changed.
#[test]
fn a_reopened_file_raises_the_bar_only_over_a_real_conflict() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, block) = window_on(&hub(), dir.path());
	let names = ["same.md", "theirs.md", "mine.md", "both.md"];
	let files: Vec<FileRef> = names
		.iter()
		.map(|n| file_in(dir.path(), n, "x\n"))
		.collect();
	let handles: Vec<DocHandle> = files
		.iter()
		.map(|f| open_document(&mut app, block, f, false))
		.collect();
	until(&mut app, "the loads", |app| handles.iter().all(|&h| loaded(app, h)));
	replace_document(&mut app, handles[2], "mine\nx\n");
	replace_document(&mut app, handles[3], "mine\nx\n");
	let seqs: Vec<u64> = handles
		.iter()
		.map(|&h| document(&app, h).expect("open").disk_seq)
		.collect();
	app.files.client.disconnect(LOCAL);
	std::fs::write(&files[1].path, "theirs\n").expect("outside write");
	std::fs::write(&files[3].path, "theirs\n").expect("outside write");
	app.files.client.in_process(LOCAL, &hub());
	until(&mut app, "the reopens", |app| {
		handles.iter().zip(&seqs).all(|(&h, &seq)| {
			app.files
				.doc_of_handle(h)
				.is_some_and(|d| d.disk_seq > seq && d.mine.is_none() && d.load == Load::Ready)
		})
	});
	let seen: Vec<(String, Bar, bool, bool)> = handles
		.iter()
		.map(|&h| {
			let d = app.files.doc_of_handle(h).expect("open");
			let state = document(&app, h).expect("open");
			(text_of(&app, h).expect("text"), d.bar, state.clean, d.updated.is_some())
		})
		.collect();
	let expected = [
		(String::from("x\n"), Bar::None, true, false),
		(String::from("theirs\n"), Bar::None, true, true),
		(String::from("mine\nx\n"), Bar::None, false, false),
		(String::from("mine\nx\n"), Bar::Conflict, false, false),
	];
	assert_eq!(seen, expected, "{names:?}");
}

/// A document stays open while a file block or a handle binds it, and
/// closes with the last; a handle goes with its block.
#[test]
fn closing_the_last_binder_closes_the_document() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "kept.md", "kept\n");
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	// A block that stays, so the window keeps a pane.
	let rest = file_in(dir.path(), "rest.md", "");
	open(&mut app, Open::new(rest, Where::Beside)).expect("another block");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	let doc = app.files.doc_of_handle(h).map(|d| d.id).expect("bound");
	assert_eq!(app.files.doc_of_block(shown).map(|d| d.id), Some(doc));
	let open_doc = |app: &Tern| app.files.docs.iter().any(|d| d.id == doc);

	app.session.close_pane(shown);
	app.render();
	assert!(open_doc(&app), "the handle keeps it open");
	close_document(&mut app, h);
	assert!(!open_doc(&app), "closed with its last binder");
	assert!(document(&app, h).is_none());

	let again = open_document(&mut app, block, &file, false);
	until(&mut app, "the load again", |app| loaded(app, again));
	app.session.close_pane(block);
	app.render();
	assert!(document(&app, again).is_none(), "gone with its block");
	assert!(app.files.docs.iter().all(|d| d.file != file));
}

/// Closing a tab whose blocks hold unsaved text asks once about all of
/// them; Save writes each file, and the tab closes once they are written.
#[test]
fn closing_a_tab_writes_each_unsaved_file_before_it_closes() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	app.session.settings.confirm_close = crate::settings::ConfirmClose::Never;
	app.session.new_tab();
	let files = [file_in(dir.path(), "a.md", "alpha\n"), file_in(dir.path(), "b.md", "beta\n")];
	let mut handles = Vec::new();
	for file in &files {
		let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
		handles.push(open_document(&mut app, shown, file, false));
	}
	until(&mut app, "the loads", |app| handles.iter().all(|&h| loaded(app, h)));
	for &h in &handles {
		replace_document(&mut app, h, "edited\n");
	}
	let tab = app.session.tab().map(|t| t.id).expect("the new tab");
	let open_tab = |app: &Tern| app.session.tabs.iter().any(|t| t.id == tab);

	assert_eq!(guard::close(&mut app, guard::Target::Tab(tab)), guard::Closing::Asking);
	let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one question about both files");
	};
	assert!(open_tab(&app), "nothing closes before the answer");
	let save = DialogResult::Message { button: 0, checked: false };
	stencil_window::system::answer_dialog(&mut app, id, save);
	until(&mut app, "the tab closing once its files are written", |app| !open_tab(app));
	for file in &files {
		assert_eq!(std::fs::read_to_string(&file.path).expect("the file"), "edited\n");
	}
}

/// Save in a block's close question writes a file that does not exist
/// yet before the block closes.
#[test]
fn saving_a_new_file_on_close_writes_it_before_the_block_closes() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let path = dir.path().canonicalize().expect("canonical").join("new.md");
	let file = FileRef::local(&path);
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, shown, &file, true);
	// The handle's load and the block's own document arrive apart.
	until(&mut app, "the load of a file not on disk yet", |app| {
		loaded(app, h) && app.files.doc_of_block(shown).is_some_and(|d| d.new_file)
	});
	replace_document(&mut app, h, "fresh\n");

	assert!(!close_pane(&mut app, shown), "unsaved text asks first");
	let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one close question");
	};
	let save = DialogResult::Message { button: 0, checked: false };
	stencil_window::system::answer_dialog(&mut app, id, save);
	until(&mut app, "the block closing once written", |app| app.session.pane(shown).is_none());
	assert_eq!(std::fs::read_to_string(&path).expect("the new file"), "fresh\n");
}

/// A note's `note:` name has no extension to sniff: it stays Markdown,
/// rendered, once its text loads.
#[test]
fn a_new_note_shows_rendered_markdown_once_loaded() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let note = app.session.new_note().expect("a note block");
	until(&mut app, "the note loading", |app| {
		app.files
			.doc_of_block(note)
			.is_some_and(|d| d.load == Load::Ready)
	});
	app.render();
	let shown = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| (b.kind, b.mode));
	assert_eq!(shown, Some((Kind::Markdown, Mode::Rendered)));
	let view = super::views::file_handle(&app, note)
		.and_then(|h| h.view(&app.ui))
		.expect("file view");
	assert_eq!(view.mode(), Mode::Rendered);
}

/// Closing a session's note keeps its file: no Undo runs out on it, and
/// the note comes back with its saved text.
#[test]
fn a_closed_session_note_reopens_with_its_text() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let note = app.session.session_note().expect("the session's note");
	app.render();
	let file = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
		.expect("a note block");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading", |app| loaded(app, h));
	replace_document(&mut app, h, "Saleh Test\n");
	save_document(&mut app, h, None, None, false);
	until(&mut app, "the save", |app| {
		matches!(document_save_state(app, h), SaveState::Saved { .. })
	});
	close_document(&mut app, h);

	assert!(close_pane(&mut app, note));
	assert!(app.session.pane(note).is_none());
	assert!(app.files.closing.is_empty(), "no Undo deletes it later");
	// Quitting deletes the closed notes whose Undo is still up.
	quit(&mut app);
	let again = app.session.session_note().expect("the note again");
	app.render();
	assert_eq!(
		app.session
			.pane(again)
			.and_then(Pane::file)
			.map(|b| &b.file),
		Some(&file)
	);
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading again", |app| loaded(app, h));
	assert_eq!(text_of(&app, h).as_deref(), Some("Saleh Test\n"));
}

/// An empty session note closed leaves no file behind, and its command
/// brings the same note back, empty.
#[test]
fn a_closed_empty_session_note_leaves_no_file() {
	let dir = tempfile::tempdir().expect("tmp");
	let journals = dir.path().join("buffers");
	let hub = Arc::new(crate::files::hub::Hub::start(Some(journals.clone())).expect("hub"));
	let (mut app, block) = window_on(&hub, dir.path());
	let note = app.session.session_note().expect("the session's note");
	app.render();
	let file = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
		.expect("a note block");
	let id = file
		.path
		.to_str()
		.and_then(|p| p.strip_prefix("note:"))
		.expect("a note id");
	let on_disk = crate::files::hub::notes_dir(&journals).join(format!("{id}.md"));
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading", |app| loaded(app, h));
	until(&mut app, "the note's file", |_| on_disk.exists());
	close_document(&mut app, h);

	assert!(close_pane(&mut app, note));
	until(&mut app, "the empty note's file going", |_| !on_disk.exists());
	let again = app.session.session_note().expect("the note again");
	app.render();
	assert_eq!(
		app.session
			.pane(again)
			.and_then(Pane::file)
			.map(|b| &b.file),
		Some(&file)
	);
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading again", |app| loaded(app, h));
	assert_eq!(text_of(&app, h).as_deref(), Some(""));
}

/// A Linux host's path a Windows client folded keeps `/`, so the host
/// opens that file rather than a new, empty one named with `\`.
#[test]
fn remote_paths_fold_with_slashes() {
	assert_eq!(fold_posix(r"/home/me/proj\src\main.rs"), "/home/me/proj/src/main.rs");
	assert_eq!(fold_posix(r"\home\me\proj\..\notes.md"), "/home/me/notes.md");
	assert_eq!(fold_posix("/home/me/./a/../../.."), "/");
	assert_eq!(fold_posix("~/src/../notes.md"), "~/notes.md");
	// Above the host's home: its hub expands `~` first.
	assert_eq!(fold_posix("~/../file"), "~/../file");
	assert_eq!(fold_posix(r"~\a\..\..\file"), "~/../file");
	assert_eq!(fold_posix("/~/../file"), "/file");
}
