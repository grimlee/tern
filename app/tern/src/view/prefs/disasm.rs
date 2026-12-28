//! The Disassembler page: preferences for Tern's binary analysis workspace
//! (`Settings › Disassembler`, [`DisasmSettings`]).

use stencil_disasm::BackendChoice;
#[cfg(native)]
use stencil_disasm::{BackendConfig, BackendId, BackendProbe};
use stencil_i18n::tr;
use stencil_kit::prefs::{self as kit, section, segmented, switch, text};
#[cfg(native)]
use stencil_kit::prefs::{PrefsAction, row};
use stencil_ui::Document;
#[cfg(native)]
use stencil_ui::{NodeId, Tag};

use super::TernPrefsModel;
use crate::settings::disasm::{DefaultDisasmView, DisasmSettings};

/// Builds the `Settings › Disassembler` preferences page.
pub fn build(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	general(doc, prefs, model);
	storage(doc, prefs, model);
	backends(doc, prefs, model);
	display(doc, prefs, model);
}

/// `settings` without text fields edited live while typing so keystrokes never
/// rebuild the page and drop focus.
pub fn discrete(settings: &DisasmSettings) -> DisasmSettings {
	DisasmSettings {
		ida_install_dir: String::new(),
		ida_python: String::new(),
		ghidra_install_dir: String::new(),
		binja_install_dir: String::new(),
		binja_python: String::new(),
		store_dir: String::new(),
		..settings.clone()
	}
}

/// General: opening behavior, backend selection, and live detected backends.
fn general(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &tr!("prefs.disasm.general"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.open_executables_in_disassembler_workspace"),
		&tr!("prefs.disasm.open_executables_hint"),
		|s| s.disasm.open_executables,
		|s, v| s.disasm.open_executables = v,
	);
	segmented(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.active_backend"),
		&tr!("prefs.disasm.active_backend_hint"),
		&[
			(BackendChoice::Auto, &tr!("prefs.disasm.auto")),
			(BackendChoice::Ida, "IDA Pro"),
			(BackendChoice::Ghidra, "Ghidra"),
			(BackendChoice::Binja, "Binary Ninja"),
			(BackendChoice::StaticOnly, &tr!("prefs.disasm.static")),
		],
		|s| s.disasm.backend,
		|s, v| s.disasm.backend = v,
	);

	#[cfg(native)]
	probe_rows(doc, prefs, model, sec);
}

/// Backend probe results kept on the prefs root, and the rows showing them:
/// page builds (a search builds every page) read these instead of probing
/// the filesystem, and a probe on a pool thread fills them in.
#[cfg(native)]
struct Probes {
	/// The sheet whose root holds this state.
	prefs:      kit::Prefs,
	/// Latest results and the config they were probed with.
	results:    Option<(BackendConfig, Vec<BackendProbe>)>,
	/// Whether `results` predate this opening of Settings (a backend may
	/// have been installed since).
	stale:      bool,
	/// Config of the probe in flight.
	running:    Option<BackendConfig>,
	/// Generation of the latest probe started; older ones' results are dropped.
	generation: u64,
	/// Rows built so far, patched in place as results arrive.
	rows:       Vec<ProbeRow>,
}

#[cfg(native)]
impl Probes {
	/// Whether a probe for `config` must start: no current results for it and
	/// none on the way.
	fn wants(&self, config: &BackendConfig) -> bool {
		let current = !self.stale && self.results.as_ref().is_some_and(|(c, _)| c == config);
		!current && self.running.as_ref() != Some(config)
	}
}

/// One backend's row on a built page.
#[cfg(native)]
struct ProbeRow {
	backend: BackendId,
	/// The `.pf-row` carrying the search text.
	line:    NodeId,
	/// Its help line under the title.
	hint:    Option<NodeId>,
	/// The status pill.
	pill:    NodeId,
}

/// What a backend's row says.
#[cfg(native)]
struct Status {
	hint: String,
	pill: String,
	/// Pill tone class; none is the neutral pill.
	tone: Option<&'static str>,
}

/// Every pill tone class.
#[cfg(native)]
const TONES: [&str; 3] = ["is-ok", "is-warn", "is-off"];

#[cfg(native)]
impl Status {
	/// Shown until the first probe answers.
	fn checking() -> Self {
		Self {
			hint: tr!("prefs.disasm.looking_for_an_installation").into_owned(),
			pill: tr!("prefs.disasm.checking").into_owned(),
			tone: None,
		}
	}

	fn of(probe: &BackendProbe) -> Self {
		let hint = if let Some(dir) = &probe.install_dir {
			format!("{} — {}", probe.detail, dir.display())
		} else {
			probe.detail.clone()
		};
		let (pill, tone) = if probe.available {
			let label = match &probe.version {
				Some(ver) if !ver.is_empty() => tr!("prefs.disasm.ready_version", ver = ver.as_str()),
				_ => tr!("prefs.disasm.ready").into_owned(),
			};
			(label, "is-ok")
		} else if probe.provisionable {
			(tr!("prefs.disasm.auto_provision").into_owned(), "is-warn")
		} else {
			(tr!("prefs.disasm.not_found").into_owned(), "is-off")
		};
		Self { hint, pill, tone: Some(tone) }
	}
}

/// The detected backends' rows, from cached results (a neutral checking
/// state until there are some); starts a probe when they are missing, stale
/// or for another config.
#[cfg(native)]
fn probe_rows(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel, sec: NodeId) {
	let root = prefs.root();
	let config = model.settings.disasm.backend_config();
	if doc.state::<Probes>(root).is_none() {
		doc.set_state(root, Probes {
			prefs,
			results: None,
			stale: false,
			running: None,
			generation: 0,
			rows: Vec::new(),
		});
		doc.receive_action(root, closed);
	}
	let statuses = {
		let results = doc
			.state::<Probes>(root)
			.and_then(|p| p.results.as_ref())
			.filter(|(c, _)| *c == config)
			.map(|(_, r)| r.as_slice())
			.unwrap_or_default();
		BackendId::ALL.map(|b| {
			results
				.iter()
				.find(|p| p.backend == b)
				.map_or_else(Status::checking, Status::of)
		})
	};
	let mut built = Vec::with_capacity(statuses.len());
	for (backend, status) in BackendId::ALL.into_iter().zip(statuses) {
		let ctl = row(doc, prefs, sec, backend.label(), &status.hint);
		let pill = doc.create(Tag::Span);
		doc.append(ctl, pill);
		doc.add_class(pill, "da-probe-pill");
		paint(doc, pill, &status);
		let line = doc.parent(ctl).unwrap_or(ctl);
		let hint = doc.children(line).first().and_then(|&lbl| {
			doc.children(lbl)
				.iter()
				.copied()
				.find(|&n| doc.has_class(n, "h"))
		});
		built.push(ProbeRow { backend, line, hint, pill });
	}
	let Some(p) = doc.state_mut::<Probes>(root) else {
		return;
	};
	let mut rows = std::mem::take(&mut p.rows);
	rows.retain(|r| doc.contains(r.line));
	rows.extend(built);
	let Some(p) = doc.state_mut::<Probes>(root) else {
		return;
	};
	p.rows = rows;
	if p.wants(&config) {
		spawn(doc, root, config);
	}
}

/// Closing Settings makes the results stale: the next opening probes again.
#[cfg(native)]
fn closed(doc: &mut Document, root: NodeId, action: &PrefsAction) -> bool {
	if matches!(action, PrefsAction::Closed)
		&& let Some(p) = doc.state_mut::<Probes>(root)
	{
		p.stale = true;
		p.running = None;
	}
	false
}

/// Probes every backend for `config` on a pool thread; [`arrived`] takes the
/// results on the UI thread.
#[cfg(native)]
fn spawn(doc: &mut Document, root: NodeId, config: BackendConfig) {
	let Some(p) = doc.state_mut::<Probes>(root) else {
		return;
	};
	p.generation += 1;
	p.running = Some(config.clone());
	p.stale = false;
	let generation = p.generation;
	let (tx, rx) = flume::bounded::<(BackendConfig, Vec<BackendProbe>)>(1);
	let wake = doc.receive(root, rx, move |doc, (config, probes)| {
		arrived(doc, root, generation, config, probes);
	});
	stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
		let _span = tracing::debug_span!("disasm_probe").entered();
		let probes = stencil_disasm::supervisor::probe_all(&config);
		if tx.send((config, probes)).is_ok() {
			wake.wake();
		}
	});
}

/// Keeps the latest probe's results, patches the built rows in place and
/// hands the results to the app.
#[cfg(native)]
fn arrived(
	doc: &mut Document,
	root: NodeId,
	generation: u64,
	config: BackendConfig,
	probes: Vec<BackendProbe>,
) {
	let Some(p) = doc.state_mut::<Probes>(root) else {
		return;
	};
	if p.generation != generation {
		return;
	}
	p.running = None;
	let prefs = p.prefs;
	let mut rows = std::mem::take(&mut p.rows);
	p.results = Some((config, probes.clone()));
	rows.retain(|r| doc.contains(r.line));
	for r in &rows {
		if let Some(probe) = probes.iter().find(|p| p.backend == r.backend) {
			show(doc, r, &Status::of(probe));
		}
	}
	if let Some(p) = doc.state_mut::<Probes>(root) {
		p.rows = rows;
	}
	// The rows' search text changed: filter the results again.
	if prefs.is_open(doc) && !prefs.query(doc).is_empty() {
		kit::sync(doc, prefs);
	}
	crate::view::defer_tracked(doc, move |app| app.disasm.probes = probes);
}

/// Rewrites a built row for `status`, as [`row`] builds it.
#[cfg(native)]
fn show(doc: &mut Document, r: &ProbeRow, status: &Status) {
	let q = stencil_i18n::search_key(&format!("{} {}", r.backend.label(), status.hint));
	doc.set_attr(r.line, "data-q", q);
	if let Some(hint) = r.hint {
		doc.set_text(hint, &status.hint);
	}
	paint(doc, r.pill, status);
}

/// Sets a pill's text and tone.
#[cfg(native)]
fn paint(doc: &mut Document, pill: NodeId, status: &Status) {
	doc.set_text(pill, &status.pill);
	for tone in TONES {
		doc.toggle_class(pill, tone, status.tone == Some(tone));
	}
}

/// Storage: shared database store with `omp`/`pi` or custom store location.
fn storage(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &tr!("prefs.disasm.storage"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.share_database_store_with_omp_pi_omp_agent"),
		&tr!("prefs.disasm.shared_store_hint"),
		|s| s.disasm.share_agent_store,
		|s, v| s.disasm.share_agent_store = v,
	);
	text(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.custom_store_directory"),
		&tr!("prefs.disasm.custom_store_hint"),
		&tr!("prefs.disasm.omp_agent_default"),
		|s| s.disasm.store_dir.clone(),
		|s, v| s.disasm.store_dir = v,
	);
}

/// Backends: explicit install directories and Python interpreters.
fn backends(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &tr!("prefs.disasm.backends"));
	text(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.ida_install_directory"),
		&tr!("prefs.disasm.ida_install_dir_hint"),
		&tr!("prefs.disasm.auto_detect"),
		|s| s.disasm.ida_install_dir.clone(),
		|s, v| s.disasm.ida_install_dir = v,
	);
	text(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.ida_python"),
		&tr!("prefs.disasm.ida_python_hint"),
		&tr!("prefs.disasm.auto_detect"),
		|s| s.disasm.ida_python.clone(),
		|s, v| s.disasm.ida_python = v,
	);
	text(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.ghidra_install_directory"),
		&tr!("prefs.disasm.ghidra_install_dir_hint"),
		&tr!("prefs.disasm.auto_detect"),
		|s| s.disasm.ghidra_install_dir.clone(),
		|s, v| s.disasm.ghidra_install_dir = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.auto_provision_ghidra_12_jdk"),
		&tr!("prefs.disasm.auto_provision_hint"),
		|s| s.disasm.auto_provision_ghidra,
		|s, v| s.disasm.auto_provision_ghidra = v,
	);
	text(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.binary_ninja_install_directory"),
		&tr!("prefs.disasm.binja_install_dir_hint"),
		&tr!("prefs.disasm.auto_detect"),
		|s| s.disasm.binja_install_dir.clone(),
		|s, v| s.disasm.binja_install_dir = v,
	);
	text(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.binary_ninja_python"),
		&tr!("prefs.disasm.binja_python_hint"),
		&tr!("prefs.disasm.auto_detect"),
		|s| s.disasm.binja_python.clone(),
		|s, v| s.disasm.binja_python = v,
	);
}

/// Display: default workspace surface, split pseudocode, opcode bytes, and
/// demangling.
fn display(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &tr!("prefs.disasm.display"));
	segmented(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.default_view"),
		&tr!("prefs.disasm.default_view_hint"),
		&[
			(DefaultDisasmView::Linear, &tr!("prefs.disasm.linear")),
			(DefaultDisasmView::Graph, &tr!("prefs.disasm.graph")),
		],
		|s| s.disasm.default_view,
		|s, v| s.disasm.default_view = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.open_pseudocode_split_by_default"),
		&tr!("prefs.disasm.pseudocode_split_hint"),
		|s| s.disasm.split_pseudocode,
		|s, v| s.disasm.split_pseudocode = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.show_raw_opcode_bytes"),
		&tr!("prefs.disasm.show_raw_opcode_bytes_hint"),
		|s| s.disasm.show_bytes,
		|s, v| s.disasm.show_bytes = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&tr!("prefs.disasm.demangle_symbol_names"),
		&tr!("prefs.disasm.demangle_hint"),
		|s| s.disasm.demangle_names,
		|s, v| s.disasm.demangle_names = v,
	);
}
