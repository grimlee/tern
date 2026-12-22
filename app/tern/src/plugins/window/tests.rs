use super::*;
use crate::{session::Session, settings::Settings};

/// A Files pane button registered again under its id keeps its place
/// with the new title and run; an unknown icon reads as `puzzle`; a
/// click hands the handler the pane's folder, host, tab and selection
/// and a `cx`, and what it registers meanwhile shows once it returns.
#[test]
fn files_buttons_replace_by_id_and_run_with_the_panes_folder_and_selection() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		local function noop() end
		local ok, err = pcall(tern.files.button, { id = "bad id", title = "x", run = noop })
		assert(not ok and string.find(tostring(err), "bad id", 1, true))
		tern.files.button({ id = "probe", title = "First", run = noop })
		tern.files.button({ id = "plain", title = "Plain", icon = "no-such-icon", run = noop })
		tern.files.button({
			id = "probe",
			title = "Probe",
			icon = "sparkle",
			run = function(files, cx)
				assert(cx ~= nil, "a cx follows the pane")
				tern.files.button({
					id = "probe",
					title = string.format("%s|%s|%s|%s", files.root, files.host, files.tab,
						table.concat(files.selection, ",")),
					icon = "sparkle",
					run = noop,
				})
			end,
		})
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("probe"),
			name: String::from("Probe"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		"window.luau",
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	let button = |id: &str, title: &str, icon: &str| PaneButton {
		plugin: String::from("probe"),
		id:     id.to_owned(),
		title:  title.to_owned(),
		icon:   icon.to_owned(),
	};
	assert_eq!(app.plugins.files_buttons(), [
		button("probe", "Probe", "sparkle"),
		button("plain", "Plain", "puzzle"),
	]);

	let files = FilesInput {
		root:      Some(String::from("/work")),
		host:      String::from("box"),
		selection: vec![String::from("/work/a.rs"), String::from("/work/docs")],
		tab:       "files",
	};
	assert!(files_button(&mut app, "probe", "probe", &files));
	assert_eq!(
		app.plugins.files_buttons()[0].title,
		"/work|box|files|/work/a.rs,/work/docs",
		"the handler saw the pane, and its registration took effect when it returned"
	);
	assert!(!files_button(&mut app, "probe", "missing", &files), "no such button");
	assert!(!files_button(&mut app, "nobody", "probe", &files), "no such plugin");
}

/// Locale callbacks get a fresh context and can replace localized
/// registrations; the next formatter call uses the new locale even if nothing
/// re-registered.
#[test]
fn locale_change_updates_lua_and_invalidates_cached_chrome() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let entry = r#"
		local tern = require("tern")
		tern.i18n.load({
			en = {label = "Hello"},
			ar = {label = "مرحبا"},
			fr = {label = "Bonjour"},
		})
		local function noop() end
		local function register(keys)
			local title = tern.i18n.t("label")
			tern.command({id = "probe", title = title, description = title .. "!", keys = keys, run = noop})
			tern.files.button({id = "probe", title = title, run = noop})
		end
		register({"Alt+1"})
		tern.bind("Alt+2", "plugin.probe.probe")
		local reported = ""
		tern.chrome.window_title(function() return tern.i18n.t("label") .. reported end)
		local last
		tern.on("locale", function(ev, cx)
			assert(cx ~= nil and cx ~= last)
			last = cx
			assert(ev.locale == tern.i18n.locale() and ev.dir == tern.i18n.dir())
			if ev.locale == "ar" then
				assert(ev.prev == "en" and ev.dir == "rtl")
				register({"Alt+3"})
			else
				assert(ev.prev == "ar" and ev.locale == "fr" and ev.dir == "ltr")
			end
			reported = "/" .. ev.locale
		end)
	"#;
	with_locale(Locale::EN, || {
		load_entry(&mut app, dir.path(), "probe", entry);
		let win = WinInput::of(&app.session);
		assert_eq!(app.plugins.window_title(&win).as_deref(), Some("Hello"));
		assert_eq!(app.plugins.commands()[0].title, "Hello");
		assert_eq!(app.plugins.files_buttons()[0].title, "Hello");

		let ar = Locale::parse("ar").expect("Arabic locale");
		locale_changed(&mut app, &Locale::EN, &ar);
		assert_eq!(app.plugins.window_title(&win).as_deref(), Some("مرحبا/ar"));
		assert_eq!(app.plugins.commands().len(), 1);
		assert_eq!(app.plugins.commands()[0].title, "مرحبا");
		assert_eq!(app.plugins.commands()[0].description.as_deref(), Some("مرحبا!"));
		assert_eq!(app.plugins.files_buttons().len(), 1);
		assert_eq!(app.plugins.files_buttons()[0].title, "مرحبا");
		let chords = app
			.plugins
			.keys()
			.binds
			.iter()
			.map(|(chord, _)| chord.as_str());
		assert!(chords.eq(["Alt+2", "Alt+3"]));

		let fr = Locale::parse("fr").expect("French locale");
		locale_changed(&mut app, &ar, &fr);
		assert!(app.plugins.chrome.redraw);
		assert_eq!(app.plugins.window_title(&win).as_deref(), Some("Bonjour/fr"));
	});
}

/// The vertical sidebar's rows take their titles from
/// `tern.chrome.tab_title`, as the horizontal tabs do.
#[test]
fn the_tab_title_formatter_titles_the_vertical_sidebar() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		tern.chrome.tab_title(function(tab) return "Formatted" end)
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("titles"),
			name: String::from("Titles"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		"window.luau",
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let settings =
		Settings { tabs: crate::settings::TabOrientation::Vertical, ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	app.render();
	let labels: Vec<String> = app
		.ui
		.query_all(".tn-vt [aria-label]")
		.expect("parses")
		.into_iter()
		.filter_map(|n| app.ui.attr(n, "aria-label")?.text().map(|t| t.into_owned()))
		.collect();
	assert!(
		labels.iter().any(|l| l.starts_with("Formatted")),
		"a sidebar row shows the formatted title: {labels:?}"
	);
}

fn start(dir: &std::path::Path, id: &str, entry: &str) -> WindowPlugin {
	let root = dir.join(id);
	std::fs::create_dir_all(&root).expect("dir");
	std::fs::write(root.join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: root.clone(),
		manifest: manifest::Manifest {
			schema: 1,
			id: id.to_owned(),
			name: id.to_owned(),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.to_path_buf(), data: root.join("data") };
	WindowPlugin::start(
		&package,
		"window.luau",
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::manual(),
		&Children::default(),
	)
	.expect("the entry loads")
}

#[test]
fn timer_bursts_yield_to_other_plugins_and_resume_in_order() {
	let dir = tempfile::tempdir().unwrap();
	let alpha = start(
		dir.path(),
		"alpha",
		&format!(
			r#"
		local tern = require("tern")
		results = {{}}
		for i = 1, {} do
			tern.timer(0, function(cx)
				table.insert(results, i)
				if i == 1 then
					tern.timer(0, function() table.insert(results, -1) end)
				end
			end)
		end
	"#,
			2 * READY_BATCH + 1
		),
	);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		tern.timer(0, function() fired = true end)
	"#,
	);
	let results: Table = alpha.vm.lua().globals().get("results").unwrap();
	let other = beta.vm.lua().globals();
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins.registry.plugins = vec![alpha, beta];
	app.plugins.registry.live = true;

	assert!(poll(&mut app).is_some());
	assert!(results.raw_len() > 0 && results.raw_len() < 2 * READY_BATCH + 1);
	assert!(poll(&mut app).is_some());
	assert!(other.get::<bool>("fired").unwrap(), "a busy plugin must not starve its neighbour");
	for _ in 0..5 {
		if poll(&mut app).is_none() {
			break;
		}
	}
	let mut expected: Vec<i64> = (1..=2 * READY_BATCH as i64 + 1).collect();
	expected.push(-1);
	assert_eq!(
		results
			.sequence_values::<i64>()
			.collect::<mlua::Result<Vec<_>>>()
			.unwrap(),
		expected
	);
}

/// A burst of session events (busy panes retitling) is handed out a turn per
/// poll, each poll asking for the next at once, and every event reaches its
/// handler, in order.
#[test]
fn event_bursts_yield_between_polls_and_arrive_in_order() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev, cx) table.insert(heard, ev.title) end)
	"#,
	);
	let heard: Table = probe.vm.lua().globals().get("heard").unwrap();
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins.registry.plugins = vec![probe];
	app.plugins.registry.live = true;
	let pane = app.session.focus_id().expect("a pane");
	// A new session's own events (its first pane and tab) go out first, so
	// the burst starts a turn of its own.
	for _ in 0..5 {
		if poll(&mut app).is_none() {
			break;
		}
	}
	assert_eq!(heard.raw_len(), 0);
	let titles: Vec<String> = (0..=2 * READY_BATCH).map(|n| n.to_string()).collect();
	app.session.plugin.events.extend(
		titles
			.iter()
			.map(|title| Event::Title { pane, title: title.clone() }),
	);

	assert!(poll(&mut app).is_some(), "the rest asks for the next poll at once");
	assert_eq!(heard.raw_len(), READY_BATCH, "one turn of events per poll");
	for _ in 0..5 {
		if poll(&mut app).is_none() {
			break;
		}
	}
	assert_eq!(
		heard
			.sequence_values::<String>()
			.collect::<mlua::Result<Vec<_>>>()
			.unwrap(),
		titles
	);
}

/// Start with an empty batch, without firing the plugins' first timers.
fn event_app(plugins: Vec<WindowPlugin>) -> Tern {
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.session.plugin.events.clear();
	app.plugins.registry.plugins = plugins;
	app.plugins.registry.live = true;
	app
}

fn titles(count: usize) -> impl Iterator<Item = Event> {
	(0..count).map(|n| Event::Title { pane: 1, title: n.to_string() })
}

fn heard(plugin: &WindowPlugin) -> Vec<String> {
	plugin
		.vm
		.lua()
		.globals()
		.get::<Table>("heard")
		.unwrap()
		.sequence_values::<String>()
		.collect::<mlua::Result<_>>()
		.unwrap()
}

#[test]
fn unsubscribed_titles_do_not_delay_focus() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("focus", function(ev) table.insert(heard, tostring(ev.pane)) end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.plugin.events.extend(titles(2 * EVENT_LIMIT));
	app.session
		.plugin
		.events
		.push(Event::Focus { pane: 42, tab: 1 });
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["42"]);
}

#[test]
fn event_pressure_keeps_the_latest_state_per_pane_in_place() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev) table.insert(heard, ev.title) end)
		tern.on("cwd", function(ev) table.insert(heard, ev.path) end)
		tern.on("focus", function() table.insert(heard, "focus") end)
		tern.on("pane_closed", function() table.insert(heard, "closed") end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.plugin.events.extend(titles(3 * EVENT_LIMIT));
	app.session.plugin.events.extend([
		Event::Cwd { pane: 1, path: "old".into() },
		Event::Title { pane: 2, title: "other".into() },
		Event::Focus { pane: 1, tab: 1 },
		Event::Cwd { pane: 1, path: "new".into() },
		Event::Title { pane: 1, title: "last".into() },
		Event::PaneClosed { pane: 1 },
	]);
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["other", "focus", "new", "last", "closed"]);
}

#[test]
fn command_flood_is_bounded_and_yields_to_timers_and_lifecycle() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("command_started", function(ev) table.insert(heard, ev.line) end)
		tern.on("tab_closed", function() table.insert(heard, "tab") end)
		tern.on("pane_closed", function() table.insert(heard, "pane") end)
		tern.timer(0, function() fired = #heard end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session
		.plugin
		.events
		.extend((0..3 * EVENT_LIMIT).map(|n| Event::CommandStarted { pane: 1, line: n.to_string() }));
	app.session
		.plugin
		.events
		.extend([Event::TabClosed { tab: 1 }, Event::PaneClosed { pane: 1 }]);
	assert!(poll(&mut app).is_some());
	let globals = app.plugins.registry.plugins[0].vm.lua().globals();
	assert_eq!(globals.get::<usize>("fired").unwrap(), READY_BATCH);
	for _ in 1..EVENT_LIMIT / READY_BATCH {
		let _ = poll(&mut app);
	}
	let mut expected: Vec<_> = (0..EVENT_LIMIT - 2).map(|n| n.to_string()).collect();
	expected.extend([String::from("tab"), String::from("pane")]);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), expected);
}

#[test]
fn paused_listener_does_not_inherit_the_other_listeners_backlog() {
	let dir = tempfile::tempdir().unwrap();
	let entry = r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev) table.insert(heard, ev.title) end)
		tern.on("focus", function() table.insert(heard, "focus") end)
	"#;
	let alpha = start(dir.path(), "alpha", entry);
	let beta = start(dir.path(), "beta", entry);
	let mut app = event_app(vec![alpha, beta]);
	let failure = app.plugins.registry.plugins[0]
		.vm
		.call("title", Duration::ZERO, |lua| lua.load("while true do end").exec())
		.unwrap_err();
	assert!(failure.tripped);
	app.session.plugin.events.extend(titles(3 * READY_BATCH));
	assert!(poll(&mut app).is_some());
	assert_eq!(heard(&app.plugins.registry.plugins[1]).len(), READY_BATCH);
	// Remove the only eligible listener. Even before the pause expires,
	// stale titles queued for alpha would cost it the next two turns.
	app.plugins.registry.plugins.remove(1);
	app.plugins.after_reload(Some("beta"), 0);
	app.session
		.plugin
		.events
		.push(Event::Focus { pane: 2, tab: 1 });
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["focus"]);
}

#[test]
fn deferred_events_belong_to_original_handlers_across_partial_reload() {
	let dir = tempfile::tempdir().unwrap();
	let entry = r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev) table.insert(heard, ev.title) end)
		tern.on("pane_closed", function() table.insert(heard, "closed") end)
	"#;
	let alpha = start(dir.path(), "alpha", entry);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev)
			if ev.title == "0" then
				tern.on("title", function(next) table.insert(heard, "late " .. next.title) end)
			else
				table.insert(heard, ev.title)
			end
		end)
	"#,
	);
	let mut app = event_app(vec![alpha, beta]);
	app.session.plugin.events.extend(titles(READY_BATCH));
	app.session
		.plugin
		.events
		.push(Event::Title { pane: 1, title: "deferred".into() });
	app.session
		.plugin
		.events
		.extend(std::iter::repeat_n(Event::PaneClosed { pane: 1 }, READY_BATCH));
	assert!(poll(&mut app).is_some());
	app.session
		.plugin
		.events
		.push(Event::Title { pane: 1, title: "between".into() });
	app.plugins.registry.plugins[0] = start(dir.path(), "alpha", entry);
	app.plugins
		.after_reload(Some("alpha"), app.session.plugin.events.len());
	app.session
		.plugin
		.events
		.push(Event::Title { pane: 1, title: "after".into() });
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["after"]);
	let mut expected: Vec<_> = (1..READY_BATCH).map(|n| n.to_string()).collect();
	expected
		.extend(["deferred", "between", "late between", "after", "late after"].map(String::from));
	assert_eq!(heard(&app.plugins.registry.plugins[1]), expected);
}

/// `tern.chrome.program_icon` choices reach the session once read, the
/// first plugin's (in id order) for a program winning; nil takes one
/// back, and an unknown icon or an empty program raises.
#[test]
fn program_icons_reach_the_session_first_plugin_first() {
	let dir = tempfile::tempdir().expect("tmp");
	let alpha = start(
		dir.path(),
		"alpha",
		r#"
		local tern = require("tern")
		local ok, err = pcall(tern.chrome.program_icon, "codex", "no-such-icon")
		assert(not ok and string.find(tostring(err), "unknown icon", 1, true))
		ok, err = pcall(tern.chrome.program_icon, " ", "sparkle")
		assert(not ok and string.find(tostring(err), "empty program", 1, true))
		tern.chrome.program_icon("Codex", "provider:openai")
		tern.chrome.program_icon("vim", "sparkle")
		tern.chrome.program_icon("vim", nil)
	"#,
	);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		tern.chrome.program_icon("codex", "sparkle")
		tern.chrome.program_icon("npm", "box")
	"#,
	);
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![alpha, beta], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	settle(&mut app);
	assert_eq!(app.session.plugin.icons, [
		(String::from("codex"), tern_icons::Icon::ProviderOpenai),
		(String::from("npm"), tern_icons::Icon::Box),
	]);
}

#[test]
fn canvas_drag_actions_tell_the_owner_which_child_moved() {
	use serde_json::{Value as Json, json};

	let dir = tempfile::tempdir().unwrap();
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local ui = tern.ui
		tern.command({id = "open", title = "Open", run = function(cx)
			assert(cx.canvas:open({title = "Layers", how = "tab", view = ui.col({
				ui.node("col", {key = "list", drag = "reorder"}, {
					ui.node("text", {key = "a", text = "A"}),
					ui.node("text", {key = "b", text = "B"}),
				}),
				ui.node("text", {key = "target", text = "Drop here", drop = "drop"}),
			})}))
		end})
		heard = {}
		tern.on("canvas_action", function(ev)
			table.insert(heard, tern.json.encode({node = ev.node, item = ev.item, value = ev.value}))
			return true
		end)
		"#,
	);
	assert!(run_action(&mut app, "plugin.probe.open"));
	let pane = app.session.focus_id().expect("the canvas pane");
	for action in [
		json!({"ev": "action", "id": "main.1.list", "act": "reorder", "item": "main.1.list.b", "value": 0}),
		json!({"ev": "action", "id": "main.1.target", "act": "drop", "item": "main.1.list.a", "value": "after"}),
		json!({"ev": "action", "id": "main.1.target", "act": "open"}),
	] {
		crate::plugins::canvas_event(&mut app, pane, action);
	}
	let heard: Table = app.plugins.registry.plugins[0]
		.vm
		.lua()
		.globals()
		.get("heard")
		.unwrap();
	let heard: Vec<Json> = heard
		.sequence_values::<String>()
		.map(|event| serde_json::from_str(&event.unwrap()).unwrap())
		.collect();
	assert_eq!(heard, [
		json!({"node": "main.1.list", "item": "main.1.list.b", "value": 0}),
		json!({"node": "main.1.target", "item": "main.1.list.a", "value": "after"}),
		json!({"node": "main.1.target"}),
	]);
}

/// A canvas split the user let go of keeps its shares as its `sizes`
/// (what `cx.canvas:get` reads and a recreated canvas draws), and every
/// `canvas_resized` handler of its owner hears of it with them.
#[test]
fn a_canvas_split_let_go_of_keeps_its_shares_and_tells_its_owner() {
	use serde_json::json;
	use tern_plugins::{
		block::canvas::{self, Change},
		catalog::CANVAS,
	};

	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		local seen
		tern.on("canvas_resized", function(ev, cx)
			local kept = cx.canvas:get(ev.pane).view.p.sizes
			seen = string.format("%s %s %s %s %s", ev.owner, ev.node, ev.sizes[1],
				ev.sizes[2], kept[1])
		end)
		tern.on("canvas_resized", function(ev, cx)
			cx:toast("info", seen .. ", also heard")
		end)
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("probe"),
			name: String::from("Probe"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		"window.luau",
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	let pane = app
		.session
		.new_plugin_block(
			crate::session::hosts::LOCAL,
			CANVAS,
			Vec::new(),
			None,
			crate::session::file::Where::Beside,
		)
		.expect("a canvas");
	let open = Change::from_value(&json!({
		"owner": "probe", "title": "Tasks",
		"view": {"k": "split", "p": {"key": "regions", "dir": "col", "sizes": [0.4, 0.6]},
			"c": [{"k": "col"}, {"k": "col"}]},
	}))
	.expect("a canvas change");
	app.session.write_canvas(pane, canvas::envelope(&open));
	// Handlers' toasts as the window shows them (rendering takes them out
	// of the session's queue).
	let shown = |app: &Tern| -> Vec<String> {
		let ui = &app.ui;
		ui.children(ui.body())
			.iter()
			.copied()
			.filter(|&node| ui.has_class(node, "toast"))
			.map(|node| ui.text_content(node))
			.collect()
	};
	let before = shown(&app).len();
	// What the split sends as the user lets go of its handle.
	let release = json!({"ev": "change", "id": "main.regions", "value": [0.55, 0.45]});
	crate::plugins::canvas_event(&mut app, pane, release);
	let kept = crate::plugins::cx::canvas::get(&app.session, pane)
		.and_then(|c| c.view)
		.expect("the canvas's view");
	assert_eq!(kept["p"]["sizes"], json!([0.55, 0.45]));
	assert_eq!(kept["p"]["dir"], "col", "the rest of the split as it was");
	assert_eq!(shown(&app)[before..], ["probe main.regions 0.55 0.45 0.55, also heard"]);
	// A `change` of a node that is no split: nothing kept, nobody told.
	let other = json!({"ev": "change", "id": "main.regions.0", "value": [1.0]});
	crate::plugins::canvas_event(&mut app, pane, other);
	assert_eq!(shown(&app).len(), before + 1);
}

#[test]
fn a_command_can_only_name_its_own_plugins_blocks() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		for _, block in {"other.view", "probe.", "probe.bad.id"} do
			local ok, err = pcall(tern.command, {
				id = "next", title = "Next", block = block, run = function() end,
			})
			assert(not ok and string.find(tostring(err), block, 1, true))
		end
	"#,
	);
	assert!(app.plugins.commands().is_empty());
}

#[test]
fn a_scoped_command_is_available_and_runs_only_in_its_block() {
	use stencil_ui::{Key, KeyPress, Modifiers};

	use crate::view::{keymap, keys};

	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local ran = "idle"
		tern.chrome.window_title(function() return ran end)
		tern.command({id = "next", title = "Next", block = "probe.view", run = function()
			ran = "ran"
			tern.chrome.refresh()
		end})
		tern.bind("j", "plugin.probe.next")
	"#,
	);
	let name = "plugin.probe.next";
	assert_eq!(app.plugins.scope(name), Some("probe.view"));
	let _ = keymap::apply(&app.session.settings, app.plugins.keys());
	let j = KeyPress::new(Key::Char('j'), Modifiers::default());
	assert_eq!(keys::resolve(&app, &j), None);
	assert!(palette_commands(&mut app, None).is_empty());
	assert_eq!(palette_commands(&mut app, Some("probe.view"))[0].action, name);
	let available = |app: &mut Tern| {
		cx::actions::list(app, None)
			.into_iter()
			.find(|row| row["id"] == name)
			.expect("command")["available"]
			== true
	};
	assert!(!available(&mut app));
	assert!(!run_action(&mut app, name));
	let win = WinInput::of(&app.session);
	assert_eq!(app.plugins.window_title(&win).as_deref(), Some("idle"));

	let pane = app.session.focus_id().expect("focused pane");
	app.session.pane_mut(pane).expect("pane").plugin = Some(crate::session::PluginPane {
		kind:       "probe.view".into(),
		args:       Vec::new(),
		title:      "Probe".into(),
		icon:       "puzzle".into(),
		fullscreen: false,
	});
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let input = app.stage.grid(&app.ui, pane).expect("pane grid").input();
	app.ui.focus(input);
	assert!(available(&mut app));
	assert_eq!(
		keys::resolve(&app, &j),
		Some(keys::Resolved::Run(keymap::Action::Plugin(name.into())))
	);
	assert!(run_action(&mut app, name));
	assert_eq!(app.plugins.window_title(&win).as_deref(), Some("ran"));

	crate::view::tabbar::focus_tabs(&mut app);
	assert_eq!(app.session.focus_id(), Some(pane));
	assert_eq!(keys::resolve(&app, &j), None);
	assert!(!run_action(&mut app, name));
	let block = focused_block(&app).map(str::to_owned);
	assert!(palette_commands(&mut app, block.as_deref()).is_empty());
	let _ = keymap::apply(&app.session.settings, &PluginKeys::default());
}

#[test]
fn a_handler_cannot_queue_a_scoped_command_outside_its_block() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local result = "not attempted"
		tern.chrome.window_title(function() return result end)
		tern.command({id = "next", title = "Next", block = "probe.view", run = function()
			result = "ran"
		end})
		tern.command({id = "call", title = "Call", run = function(cx)
			local ok = pcall(function() cx.actions:run("plugin.probe.next") end)
			result = tostring(ok)
		end})
	"#,
	);
	assert!(run_action(&mut app, "plugin.probe.call"));
	assert_eq!(
		app.plugins
			.window_title(&WinInput::of(&app.session))
			.as_deref(),
		Some("false")
	);
}

#[test]
fn scoped_plugin_commands_remain_discoverable_inside_a_plugin_handler() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local result = "not queried"
		tern.chrome.window_title(function() return result end)
		tern.command({id = "next", title = "Next", block = "probe.view", run = function() end})
		tern.command({id = "inspect", title = "Inspect", run = function(cx)
			result = tostring(cx.actions:describe("plugin.probe.next").available)
			tern.chrome.refresh()
		end})
	"#,
	);
	assert!(run_action(&mut app, "plugin.probe.inspect"));
	assert_eq!(
		app.plugins
			.window_title(&WinInput::of(&app.session))
			.as_deref(),
		Some("false")
	);
}

/// A plugin handler runs plugin actions, its own included (#548): they run
/// once the handler hands the runtime back, in the order it asked for them.
#[test]
fn a_plugin_handler_runs_plugin_actions() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let entry = r#"
		local tern = require("tern")
		local ran = ""
		tern.chrome.window_title(function() return ran end)
		tern.command({id = "own", title = "Own", run = function() ran ..= "own;" end})
		tern.command({id = "again", title = "Again", run = function() ran ..= "again;" end})
		tern.command({id = "call", title = "Call", run = function(cx)
			cx:action("plugin.probe.own")
			cx.actions:run("plugin.probe.again")
			ran ..= "call;"
			tern.chrome.refresh()
		end})
	"#;
	load_entry(&mut app, dir.path(), "probe", entry);
	assert!(run_action(&mut app, "plugin.probe.call"));
	let win = WinInput::of(&app.session);
	assert_eq!(app.plugins.window_title(&win).as_deref(), Some("call;own;again;"));
}

/// An `editor_hover` handler hears the word under the pointer with its
/// position in UTF-16 units, reads the unsaved text and answers once; after
/// an edit the hover is stale: no text to read and no reply taken.
#[test]
fn editor_hover_reports_the_word_and_takes_one_reply_until_the_text_changes() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		tern.on("editor_hover", function(ev, cx)
			local text = ev:read()
			local first = ev:reply("**" .. ev.word .. "**")
			local again = ev:reply("again")
			cx:toast("info", string.format("%s %d:%d %d-%d %s %s %s %s", ev.word, ev.position.line,
				ev.position.character, ev.range.start.character, ev.range["end"].character,
				tostring(text ~= nil and string.find(text, "crab", 1, true) ~= nil), tostring(first),
				tostring(again), ev.path))
		end)
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("probe"),
			name: String::from("Probe"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		"window.luau",
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	assert!(app.plugins.editor_hover(), "file editors report the pointer");
	let shown = |app: &Tern| -> Vec<String> {
		let ui = &app.ui;
		ui.children(ui.body())
			.iter()
			.copied()
			.filter(|&node| ui.has_class(node, "toast"))
			.map(|node| ui.text_content(node))
			.collect()
	};
	let before = shown(&app).len();
	// "🦀" is two UTF-16 units and four bytes: `crab` starts at character 3.
	let source = "let a = 1;\n🦀 crab = 2;\n";
	let meta = stencil_code::FileMeta::new(
		"/src/main.rs",
		stencil_code::Kind::Code,
		source.len() as u64,
		stencil_textbuf::encoding::Meta::default(),
		false,
	);
	let text = Rc::new(RefCell::new(stencil_code::Document::new(
		stencil_textbuf::Rope::from(source),
		meta,
		&stencil_thread::Wake::Noop,
	)));
	let sink = super::super::HoverSink::default();
	let hover = |seq: u64, text: &Rc<RefCell<stencil_code::Document>>| EditorHover {
		pane: 7,
		host: String::from("local"),
		path: String::from("/src/main.rs"),
		uri: String::from("file:///src/main.rs"),
		language: Some("rust"),
		revision: text.borrow().version,
		byte: 11 + 4 + 1 + 2,
		position: (1, 5),
		range: ((1, 3), (1, 7)),
		word: String::from("crab"),
		text: Rc::clone(text),
		seq,
		sink: sink.clone(),
	};
	sink.open(1);
	let first = hover(1, &text);
	editor_hover(&mut app, &first);
	assert!(!sink.waits(1), "the reply closed the round");
	assert_eq!(shown(&app)[before..], ["crab 1:5 3-7 true true false /src/main.rs"]);
	// The text changes while the next round is open: the hover is stale.
	sink.open(2);
	let second = hover(2, &text);
	text.borrow_mut().version += 1;
	editor_hover(&mut app, &second);
	assert!(sink.waits(2), "a stale reply leaves the round open");
	// The plugin's toast replaces its last one.
	assert_eq!(
		shown(&app).last().map(String::as_str),
		Some("crab 1:5 3-7 false false false /src/main.rs")
	);
}

/// A package's `[ui.<name>] styles` reach the native window's sheet with
/// its top-level `styles`, as the web tab installs them from the catalog.
#[test]
fn ui_entry_styles_install_with_the_package_sheet() {
	let dir = tempfile::tempdir().expect("tmp");
	let scoped = "\n@scope (.plugin-mount[data-plugin=\"styled\"][data-ui=\"main\"]) {\np { color: \
	              rgb(0, 200, 0); }\n}\n";
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("styled"),
			name: String::from("Styled"),
			version: String::from("0.1.0"),
			..manifest::Manifest::default()
		},
		ui: vec![
			tern_plugins::catalog::UiBundle {
				name: String::from("main"),
				source: String::from("return {}"),
				styles: String::from(scoped),
				..tern_plugins::catalog::UiBundle::default()
			}
			.sealed(),
		],
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let mut window = Window::default();
	let mut toasts = Vec::new();
	start_package(
		&mut app,
		&mut window,
		&package,
		&paths,
		&manifest::Switches::default(),
		&stencil_thread::Wake::Noop,
		&mut toasts,
	);
	let sheets = app.ui.sheets();
	let sheet = sheets
		.iter()
		.find(|s| s.name == "plugin:local:styled:styles")
		.expect("the entry's styles install without top-level styles");
	assert!(sheet.source.contains("rgb(0, 200, 0)"), "{}", sheet.source);
	assert!(sheet.rules > 0, "the scoped rule parses");
}

/// Zoom on, then off, tells `zoom_changed` each time with the tab; a
/// toggle that leaves the zoom as it was (a tab of one block) tells
/// nothing.
#[test]
fn zoom_changed_tells_each_turn_on_and_off_and_nothing_else() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("zoom_changed", function(ev)
			table.insert(heard, string.format("%d %s", ev.tab, tostring(ev.zoomed)))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.split(crate::layout::Axis::Row);
	let tab = app.session.tab().expect("a tab").id;
	// An idle window's frame: the plugins hear only what woke delivery.
	let mut t = 0.0;
	let mut frame = |app: &mut Tern| {
		t += 16.0;
		let _ = stencil_window::Doc::tick(app, t);
		stencil_window::update(app, t);
	};
	frame(&mut app);
	app.session.toggle_zoom();
	frame(&mut app);
	app.session.toggle_zoom();
	frame(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [
		format!("{tab} true"),
		format!("{tab} false")
	]);
	app.session.new_tab();
	app.session.toggle_zoom();
	frame(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]).len(), 2, "a lone block never zooms");
}

/// Dragging a tab's divider tells `split_resized` once, on release, with
/// the split's id and share as `cx.session:layout` reads them; the
/// plugin's own `set_ratio` and `even` that follow tell nothing.
#[test]
fn a_divider_drag_tells_split_resized_once_and_plugin_moves_never() {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev, cx)
			local root = cx.session:layout(ev.tab).root
			table.insert(heard, string.format("%s %s %.4f",
				tostring(ev.split == root.id), tostring(ev.ratio == root.ratio), ev.ratio))
			assert(cx.layout:set_ratio(ev.tab, ev.split, 0.3))
			cx.layout:even(ev.tab)
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.settings.shell = String::from("/bin/sh");
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.split(crate::layout::Axis::Row);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	app.ui.dispatch_pending();
	app.drain_deferred();
	let _ = poll(&mut app);
	assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "nothing before the drag");
	let grip = app.ui.query_all(".tn-div.row").expect("divider selector")[0];
	let r = app.ui.rect_now(grip).raw();
	let (x, y) = (r.center().x, r.center().y);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
	app.drain_deferred();
	for step in 1..=3 {
		let x = x - 40.0 * step as f32;
		app.ui
			.handle_input(InputEvent::PointerMove { x, y, pointer, mods });
		app.drain_deferred();
		// A frame lands the move; the plugins hear nothing while it drags.
		let t = 16.0 * f64::from(step);
		let _ = stencil_window::Doc::tick(&mut app, t);
		stencil_window::update(&mut app, t);
		let _ = poll(&mut app);
		assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "heard mid-drag at step {step}");
	}
	app.ui
		.handle_input(InputEvent::PointerUp { x: x - 120.0, y, button, pointer, mods });
	app.drain_deferred();
	let tab = app.session.tab().expect("a tab").id;
	let crate::session::TabTree::Split { ratio: dragged, .. } =
		app.session.tree(tab).expect("a tree").root
	else {
		panic!("a split root");
	};
	assert!(dragged < 0.45, "the drag moved the divider: {dragged}");
	for _ in 0..3 {
		let _ = poll(&mut app);
	}
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [format!("true true {dragged:.4}")]);
	let crate::session::TabTree::Split { ratio: evened, .. } =
		app.session.tree(tab).expect("a tree").root
	else {
		panic!("a split root");
	};
	assert!((evened - 0.5).abs() < 1e-4, "the plugin's moves landed: {evened}");
}

/// A resize chord and the Even command tell `split_resized` for each split
/// they moved, with its share after the move; one they left alone tells
/// nothing.
#[test]
fn resize_chords_and_even_tell_each_split_they_moved() {
	use crate::{layout::Axis, view::commands};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev)
			table.insert(heard, string.format("%d %d %.4f", ev.tab, ev.split, ev.ratio))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	// `A | (B / C)`, both splits off even.
	app.session.split(Axis::Row);
	app.session.split(Axis::Column);
	let tab = app.session.tab().expect("a tab").id;
	let floor = crate::view::stage::floor(&app);
	let [(outer, _), (inner, _)] = app.session.split_ratios(tab)[..] else {
		panic!("two splits");
	};
	assert!(app.session.set_tab_ratio(tab, outer, 0.3, floor));
	assert!(app.session.set_tab_ratio(tab, inner, 0.7, floor));
	let told = |app: &Tern, splits: &[u64]| -> Vec<String> {
		let now = app.session.split_ratios(tab);
		splits
			.iter()
			.map(|s| {
				let ratio = now.iter().find(|(id, _)| id == s).expect("split").1;
				format!("{tab} {s} {:.4}", f64::from(ratio))
			})
			.collect()
	};
	let _ = poll(&mut app);
	assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "set_ratio tells nothing");
	// The focused pane (`C`) grows up: only the inner split moves.
	commands::resize(&mut app, crate::layout::Dir::Up);
	let _ = poll(&mut app);
	let mut expected = told(&app, &[inner]);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), expected);
	commands::Command::Equalize.run(&mut app);
	let _ = poll(&mut app);
	expected.extend(told(&app, &[outer, inner]));
	assert_eq!(heard(&app.plugins.registry.plugins[0]), expected);
	// Even again: every split already even, nothing to tell.
	commands::Command::Equalize.run(&mut app);
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]).len(), expected.len());
}

/// A double click whose second press slips tells the slip's drag first,
/// with the share it dragged to, then the double click's even share.
#[test]
fn a_slipping_double_click_tells_the_drag_then_the_even_share() {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev)
			table.insert(heard, string.format("%d %.4f", ev.split, ev.ratio))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.settings.shell = String::from("/bin/sh");
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.split(crate::layout::Axis::Row);
	let tab = app.session.tab().expect("a tab").id;
	let split = app.session.split_ratios(tab)[0].0;
	let floor = crate::view::stage::floor(&app);
	assert!(app.session.set_tab_ratio(tab, split, 0.6, floor));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	app.ui.dispatch_pending();
	app.drain_deferred();
	let grip = app.ui.query_all(".tn-div.row").expect("divider selector")[0];
	let r = app.ui.rect_now(grip).raw();
	let (x, y) = (r.center().x, r.center().y);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	let slip = x - 6.0;
	// A still first click, then a second press that slips before it lets go.
	for (clicks, to) in [(1, None), (2, Some(slip))] {
		app.ui
			.handle_input(InputEvent::PointerDown { x, y, button, clicks, pointer, mods });
		app.drain_deferred();
		if let Some(x) = to {
			app.ui
				.handle_input(InputEvent::PointerMove { x, y, pointer, mods });
			app.drain_deferred();
		}
		let to = to.unwrap_or(x);
		app.ui
			.handle_input(InputEvent::PointerUp { x: to, y, button, pointer, mods });
		app.ui.dispatch_pending();
		app.drain_deferred();
	}
	let _ = poll(&mut app);
	let heard = heard(&app.plugins.registry.plugins[0]);
	let [dragged, evened] = &heard[..] else {
		panic!("a drag then a double click: {heard:?}");
	};
	let ratio = |line: &str| -> f64 { line.rsplit(' ').next().unwrap().parse().unwrap() };
	assert!(dragged.starts_with(&format!("{split} ")) && evened.starts_with(&format!("{split} ")));
	assert!(ratio(dragged) < 0.6 && ratio(dragged) > 0.55, "the slip's share: {dragged}");
	assert_eq!(evened, &format!("{split} 0.5000"));
}

/// `A | (B / C)` with the outer divider held and moved one frame, then
/// `write` (what `cx.layout:set_ratio` does) given the tab and its outer
/// and inner split; `more` moves the pointer once more before the release.
/// The splits heard, and the tab's ratios after.
fn held_drag(
	write: impl FnOnce(&mut Tern, u64, u64, u64),
	more: bool,
) -> (Vec<String>, u64, u64, Vec<(u64, f32)>) {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev)
			table.insert(heard, string.format("%d", ev.split))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.settings.shell = String::from("/bin/sh");
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.split(crate::layout::Axis::Row);
	app.session.split(crate::layout::Axis::Column);
	let tab = app.session.tab().expect("a tab").id;
	let [(outer, _), (inner, _)] = app.session.split_ratios(tab)[..] else {
		panic!("two splits");
	};
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	app.ui.dispatch_pending();
	app.drain_deferred();
	let grip = app.ui.query_all(".tn-div.row").expect("divider selector")[0];
	let r = app.ui.rect_now(grip).raw();
	// Above where the inner divider meets it.
	let (x, y) = (r.center().x, r.y + r.h * 0.25);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
	app.drain_deferred();
	app.ui
		.handle_input(InputEvent::PointerMove { x: x - 40.0, y, pointer, mods });
	app.drain_deferred();
	let _ = stencil_window::Doc::tick(&mut app, 16.0);
	stencil_window::update(&mut app, 16.0);
	write(&mut app, tab, outer, inner);
	let x = if more {
		app.ui
			.handle_input(InputEvent::PointerMove { x: x - 80.0, y, pointer, mods });
		app.drain_deferred();
		x - 80.0
	} else {
		x - 40.0
	};
	app.ui
		.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
	app.drain_deferred();
	let _ = poll(&mut app);
	let heard = heard(&app.plugins.registry.plugins[0]);
	(heard, outer, inner, app.session.split_ratios(tab))
}

/// A divider held while a plugin moves another split of the tab tells
/// only the split the drag moved.
#[test]
fn a_drag_tells_only_its_own_split_when_a_plugin_moves_another_meanwhile() {
	let set = |app: &mut Tern, tab, _, inner| {
		let floor = crate::view::stage::floor(app);
		assert!(app.session.set_tab_ratio(tab, inner, 0.3, floor));
	};
	let (heard, outer, _, ratios) = held_drag(set, true);
	assert_eq!(heard, [outer.to_string()]);
	assert!((ratios[1].1 - 0.3).abs() < 1e-4, "the plugin's move stands: {ratios:?}");
}

/// A plugin that sets the held split itself after the drag's last move
/// owns that ratio: the release tells nothing.
#[test]
fn a_drag_tells_nothing_when_a_plugin_sets_the_held_split_after_its_last_move() {
	let set = |app: &mut Tern, tab, outer, _| {
		let floor = crate::view::stage::floor(app);
		assert!(app.session.set_tab_ratio(tab, outer, 0.7, floor));
	};
	let (heard, _, _, ratios) = held_drag(set, false);
	assert_eq!(heard, Vec::<String>::new());
	assert!((ratios[0].1 - 0.7).abs() < 1e-4, "the plugin's move stands: {ratios:?}");
}

/// An edit that leaves the shown tab as it was (`{focus=false}`) unzooms
/// and rezooms it unheard; a real unzoom after it is heard once.
#[test]
fn a_non_revealing_edit_of_a_zoomed_tab_tells_no_zoom_change() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("zoom_changed", function(ev) table.insert(heard, tostring(ev.zoomed)) end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.split(crate::layout::Axis::Row);
	app.session.toggle_zoom();
	let _ = poll(&mut app);
	// What `cx.layout:split(..., {focus=false})` does: the split unzooms
	// the tab, the restore zooms it back.
	let shown = crate::session::Shown::capture(&app.session);
	let target = app.session.focus_id().expect("a focused pane");
	let _ =
		app.session
			.split_at(target, crate::layout::Dir::Right, crate::session::Launch::default());
	shown.restore(&mut app.session);
	assert!(app.session.tab().is_some_and(|t| t.zoomed), "the tab is zoomed again");
	let _ = poll(&mut app);
	app.session.toggle_zoom();
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["true", "false"]);
}
