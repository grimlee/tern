//! Retained manifest sections. A patch refreshes the keyboard order and
//! editor bindings while keeping the fields and keyed rows in place.

use stencil_deps::{
	cargo, npm,
	semver::{self, Jump, Style, Version},
};
use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_ui::{Document, Event, EventKind, NodeId, Tag, ui};

use super::{
	Chip, FormView, Sel, Target, activate, add_dep, bump_latest, dep_menu, edit, editor_input,
	editor_key, enable_menu, install, model,
	model::{Group, Manifest, Origin, Preview, Recipe, Row},
	run_script, set_range, short, submit, version_menu, with,
};
use crate::{data::ScriptState, host::EditorAction};

/// An element of `tag` with `class` (space-separated) appended to `parent`.
pub(in crate::data) fn el(doc: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let node = doc.create(tag);
	for c in class.split_whitespace() {
		doc.add_class(node, c);
	}
	doc.append(parent, node);
	node
}

/// A `span` of `class` reading `text`.
pub(in crate::data) fn text(doc: &mut Document, parent: NodeId, class: &str, text: &str) -> NodeId {
	let node = el(doc, parent, Tag::Span, class);
	doc.set_text(node, text);
	node
}

/// A button of `class` reading `label` that runs `f` on a click (the click
/// goes no further).
pub(in crate::data) fn button(
	doc: &mut Document,
	parent: NodeId,
	class: &str,
	label: &str,
	f: impl Fn(&mut Document, NodeId) + 'static,
) -> NodeId {
	let node = el(doc, parent, Tag::Button, class);
	doc.add_class(node, "tp-press");
	doc.set_attr(node, "type", "button");
	if !label.is_empty() {
		doc.set_text(node, label);
	}
	doc.on(node, EventKind::Click, move |doc, ev| {
		ev.stop();
		f(doc, ev.current);
	});
	node
}

/// A tab's label.
pub(super) fn group_label(group: &Group) -> String {
	match group {
		Group::Npm(npm::Group::Prod) => tr!("data_form.group_prod").into_owned(),
		Group::Npm(npm::Group::Dev) => tr!("data_form.group_dev").into_owned(),
		Group::Npm(npm::Group::Peer) => tr!("data_form.group_peer").into_owned(),
		Group::Npm(npm::Group::Optional) => tr!("data_form.group_optional").into_owned(),
		Group::Cargo(kind, None) => kind_label(*kind),
		Group::Cargo(kind, Some(target)) => {
			let target = cargo::target_label(target);
			if *kind == cargo::DepKind::Normal {
				target
			} else {
				tr!("data_form.group_target_kind", target = target, kind = kind_label(*kind))
			}
		},
	}
}

/// A Cargo table's tab label.
fn kind_label(kind: cargo::DepKind) -> String {
	match kind {
		cargo::DepKind::Normal => tr!("data_form.group_normal"),
		cargo::DepKind::Dev => tr!("data_form.group_dev"),
		cargo::DepKind::Build => tr!("data_form.group_build"),
	}
	.into_owned()
}

/// A jump's chip label.
fn jump_label(jump: Jump) -> Option<String> {
	Some(
		match jump {
			Jump::None => return None,
			Jump::Patch => tr!("data_form.jump_patch"),
			Jump::Minor => tr!("data_form.jump_minor"),
			Jump::Major => tr!("data_form.jump_major"),
		}
		.into_owned(),
	)
}

/// Output slots in display order. Kept apart from the model so the templates
/// can iterate the manifest and dependencies by reference.
#[derive(Default)]
struct Bindings {
	marks:  Vec<(Sel, NodeId)>,
	clocks: Vec<(f64, NodeId)>,
	inputs: Vec<NodeId>,
	texts:  Vec<String>,
	pop:    Option<NodeId>,
}

impl Bindings {
	fn mark(&mut self, sel: Sel) -> &mut NodeId {
		self.marks.push((sel, NodeId::default()));
		&mut self.marks.last_mut().unwrap().1
	}

	fn clock(&mut self, since: f64) -> &mut NodeId {
		self.clocks.push((since, NodeId::default()));
		&mut self.clocks.last_mut().unwrap().1
	}

	fn input(&mut self, initial: &str) -> &mut NodeId {
		if self.inputs.len() == self.texts.len() {
			self.texts.push(initial.to_owned());
		}
		self.inputs.push(NodeId::default());
		self.inputs.last_mut().unwrap()
	}
}

/// A row's own binding, even when the target was a nested icon or label.
fn clicked(doc: &mut Document, root: NodeId, ev: &Event, double: bool) {
	let Some(sel) = with(doc, root, |doc, f| {
		let sel = f.marks.iter().find(|(_, n)| *n == ev.current)?.0.clone();
		if !double {
			// A click elsewhere leaves an open editor unwritten.
			if f.editing.take().is_some() {
				f.pop = None;
				f.sel = Some(sel.clone());
				f.render(doc);
			} else {
				f.set_sel(doc, Some(sel.clone()));
			}
			doc.focus(f.root);
		}
		Some(sel)
	})
	.flatten() else {
		return;
	};
	if double || ev.mods.primary {
		activate(doc, root, &sel);
	}
}

fn activate_button(doc: &mut Document, root: NodeId, ev: &mut Event, sel: Sel) {
	ev.stop();
	with(doc, root, |doc, f| f.set_sel(doc, Some(sel.clone())));
	activate(doc, root, &sel);
}

impl FormView {
	pub(super) fn render(&mut self, doc: &mut Document) {
		let mut b = Bindings {
			marks: std::mem::take(&mut self.marks),
			clocks: std::mem::take(&mut self.clocks),
			..Bindings::default()
		};
		b.marks.clear();
		b.clocks.clear();
		if let Some(e) = &mut self.editing {
			let focused = doc.focused();
			if let Some(i) = e.inputs.iter().position(|&n| Some(n) == focused) {
				e.at = i;
			}
			for (&n, text) in e.inputs.iter().zip(&mut e.texts) {
				let value = doc.input_value(n);
				if value != text.as_str() {
					value.clone_into(text);
				}
			}
			b.inputs = std::mem::take(&mut e.inputs);
			b.inputs.clear();
			b.texts = std::mem::take(&mut e.texts);
		}
		doc.toggle_class(self.root, "npm", self.recipe == Some(Recipe::Npm));
		doc.toggle_class(self.root, "cargo", self.recipe == Some(Recipe::Cargo));
		doc.toggle_class(self.root, "broken", self.manifest.is_none());
		self.render_head(doc, &mut b);
		self.render_side(doc, &mut b);
		self.render_deps(doc, &mut b);
		self.marks = b.marks;
		self.clocks = b.clocks;
		self.tick(doc);
		self.paint_sel(doc);
		if let Some(e) = &mut self.editing {
			e.inputs = b.inputs;
			e.texts = b.texts;
			let root = self.root;
			for (field, &n) in e.inputs.iter().enumerate() {
				ui!(patch doc, n =>
					<input type="text" spellcheck="false" autocomplete="off"
						on:keydown={move |doc, ev| editor_key(doc, root, field, ev)}
						on:input={move |doc, _| editor_input(doc, root)}
						on:click={|_, ev| ev.stop()}/>
				);
				if doc.input_value(n) != e.texts[field].as_str() {
					doc.set_input_value(n, &e.texts[field]);
				}
			}
			if let Some(&n) = e.inputs.get(e.at).or_else(|| e.inputs.first()) {
				doc.focus(n);
			}
		}
		if let Some(pop) = &mut self.pop {
			pop.el = b.pop;
			self.render_pop(doc);
		}
	}

	/// Whether the inline editor writes `target`.
	fn editing(&self, target: &Target) -> bool {
		self.editing.as_ref().is_some_and(|e| e.target == *target)
	}

	/// The head: icon, name, version, description and chips.
	fn render_head(&self, doc: &mut Document, b: &mut Bindings) {
		let root = self.root;
		let (name, version, description) = match &self.manifest {
			Some(Manifest::Npm(m)) => (
				m.name.clone(),
				m.version.clone().map(|v| (v, false)),
				m.description.clone().map(|d| (d, false)),
			),
			Some(Manifest::Cargo(m)) => {
				let pkg = m.package.as_ref();
				let field = |f: Option<&cargo::Field<String>>, key: &str| match f {
					Some(cargo::Field::Set(v)) => Some((v.clone(), false)),
					Some(cargo::Field::Inherited) => {
						Some((self.inherited(key).unwrap_or_default().to_owned(), true))
					},
					_ => None,
				};
				(
					pkg.and_then(|p| p.name.clone()),
					field(pkg.map(|p| &p.version), "version"),
					field(pkg.map(|p| &p.description), "description"),
				)
			},
			None => (None, None, None),
		};
		let mut chips = Vec::new();
		let mut rust = None;
		let mut license = None;
		match &self.manifest {
			Some(Manifest::Npm(m)) => {
				let private = if m.private {
					tr!("data_form.private")
				} else {
					tr!("data_form.public")
				};
				chips.push((Chip::Private, "", private.into_owned(), false));
				let module = if m.module.as_deref() == Some("module") {
					tr!("data_form.esm")
				} else {
					tr!("data_form.commonjs")
				};
				chips.push((Chip::Module, "", module.into_owned(), false));
				if let Some(pm) = &m.package_manager {
					chips.push((Chip::Manager, "", super::manager_label(pm), false));
				}
				for (name, range) in &m.engines {
					chips.push((Chip::Engines, name.as_str(), super::engine_label(name, range), false));
				}
			},
			Some(Manifest::Cargo(m)) => {
				let pkg = m.package.as_ref();
				let resolve = |f: Option<&cargo::Field<String>>, key: &str| match f {
					Some(cargo::Field::Set(v)) => Some((v.clone(), false)),
					Some(cargo::Field::Inherited) => {
						Some((self.inherited(key).unwrap_or("…").to_owned(), true))
					},
					_ => None,
				};
				if let Some((e, linked)) = resolve(pkg.map(|p| &p.edition), "edition") {
					chips.push((
						Chip::Edition,
						"",
						tr!("data_form.edition", edition = e.as_str()),
						linked,
					));
				}
				rust = resolve(pkg.map(|p| &p.rust_version), "rust-version");
				license = resolve(pkg.map(|p| &p.license), "license");
			},
			None => {},
		}
		let private = matches!(&self.manifest, Some(Manifest::Npm(m)) if m.private);
		// The workspace a member belongs to, named by its root package or
		// folder.
		let ws_name = self.ws_member().map(|ws| {
			ws.members
				.iter()
				.find(|m| m.dir.is_empty())
				.and_then(|m| m.name.clone())
				.or_else(|| {
					ws.root
						.file_name()
						.map(|n| n.to_string_lossy().into_owned())
				})
				.unwrap_or_default()
		});
		ui!(patch doc, self.head =>
			<div class="ed-df-head">
				if self.manifest.is_some() {
					<div class="ed-df-icon"><i:cube/></div>
					<div class="ed-df-id">
						<div class="ed-df-line">
							if self.editing(&Target::Field(Sel::Name)) {
								<input ref={b.input(name.as_deref().unwrap_or_default())} class="ed-df-in ed-df-name-in"
									placeholder={tr!("data_form.name_hint")} aria-label={tr!("data_form.name_hint")}/>
							} else {
								<span ref={b.mark(Sel::Name)} class="ed-df-name" class:none={name.is_none()}
									on:click={move |doc, ev| clicked(doc, root, ev, false)}
									on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
									if let Some(name) = &name { {name} } else { {tr!("data_form.unnamed")} }
								</span>
							}
							if self.editing(&Target::Field(Sel::Version)) {
								<input ref={b.input(version.as_ref().map_or("", |(v, _)| v.as_str()))}
									class="ed-df-in ed-df-ver-in mono" placeholder={tr!("data_form.version_hint")}
									aria-label={tr!("data_form.version_hint")}/>
							} else if let Some((v, linked)) = &version {
								<button ref={b.mark(Sel::Version)} class="ed-df-ver tp-press" type="button"
									on:click={move |doc, ev| {
										ev.stop();
										let inherited = with(doc, root, |doc, f| {
											f.set_sel(doc, Some(Sel::Version));
											f.beside(&Sel::Version)
										}).flatten();
										if let Some((path, key)) = inherited {
											doc.emit(root, EditorAction::OpenBeside { path, key });
										} else {
											version_menu(doc, root, ev.current);
										}
									}}>
									<span class="mono">{v}</span>
									if *linked { <i:link/><span class="ed-df-ws">{tr!("data_form.workspace")}</span> }
									else { <i:chev/> }
								</button>
							}
						</div>
						if self.editing(&Target::Field(Sel::Description)) {
							<input ref={b.input(description.as_ref().map_or("", |(d, _)| d.as_str()))}
								class="ed-df-in ed-df-desc-in" placeholder={tr!("data_form.description_hint")}
								aria-label={tr!("data_form.description_hint")}/>
						} else {
							<div ref={b.mark(Sel::Description)} class="ed-df-desc" class:none={description.is_none()}
								on:click={move |doc, ev| clicked(doc, root, ev, false)}
								on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
								if let Some((d, linked)) = &description {
									<span>{d}</span>
									if *linked { <i:link/> }
								} else { <span>{tr!("data_form.description_hint")}</span> }
							</div>
						}
					</div>
					<div class="ed-df-chips">
						for (chip, key, label, linked) in chips, key = (chip, key.to_owned()) {
							<button ref={b.mark(Sel::Chip(chip))} class="ed-df-chip tp-press" type="button"
								class:off={chip == Chip::Private && !private} class:linked={linked}
								on:click={move |doc, ev| activate_button(doc, root, ev, Sel::Chip(chip))}>
								if chip == Chip::Private && private { <i:lock/> }
								<span>{label}</span>
								if linked { <i:link/> }
							</button>
						}
						if self.editing(&Target::Field(Sel::Chip(Chip::Rust))) {
							<input ref={b.input(rust.as_ref().map_or("", |(v, _)| v.as_str()))}
								class="ed-df-in ed-df-chip-in mono" placeholder={tr!("data_form.rust_hint")}
								aria-label={tr!("data_form.rust_hint")}/>
						} else if let Some((v, linked)) = rust {
							<button ref={b.mark(Sel::Chip(Chip::Rust))} class="ed-df-chip tp-press" type="button"
								class:linked={linked} on:click={move |doc, ev| activate_button(doc, root, ev, Sel::Chip(Chip::Rust))}>
								<span>{tr!("data_form.rust", version = v.as_str())}</span>
								if linked { <i:link/> }
							</button>
						}
						if self.editing(&Target::Field(Sel::Chip(Chip::License))) {
							<input ref={b.input(license.as_ref().map_or("", |(v, _)| v.as_str()))}
								class="ed-df-in ed-df-chip-in" placeholder={tr!("data_form.license_hint")}
								aria-label={tr!("data_form.license_hint")}/>
						} else if let Some((v, linked)) = license {
							<button ref={b.mark(Sel::Chip(Chip::License))} class="ed-df-chip tp-press" type="button"
								class:linked={linked} on:click={move |doc, ev| activate_button(doc, root, ev, Sel::Chip(Chip::License))}>
								<span>{v}</span>
								if linked { <i:link/> }
							</button>
						}
						if let Some(name) = ws_name {
							<button ref={b.mark(Sel::Chip(Chip::Root))} class="ed-df-chip tp-press linked root" type="button"
								on:click={move |doc, ev| activate_button(doc, root, ev, Sel::Chip(Chip::Root))}>
								<span>{tr!("data_form.member_of", name = name.as_str())}</span><i:link/>
							</button>
						}
					</div>
				}
			</div>
		);
	}

	fn render_side(&self, doc: &mut Document, b: &mut Bindings) {
		let root = self.root;
		let selected = match &self.sel {
			Some(Sel::Feature(f)) => Some(f),
			_ => None,
		};
		let npm = self.recipe == Some(Recipe::Npm);
		let state = |name: &String| {
			let state = self.scripts.get(name).copied().unwrap_or(ScriptState::Idle);
			match state {
				ScriptState::Idle => ("", String::new(), None),
				ScriptState::Running { since } => ("ok", String::new(), Some(since)),
				ScriptState::Passed { elapsed } => {
					("", tr!("data_form.passed", time = short(elapsed)), None)
				},
				ScriptState::Failed { elapsed } => {
					("bad", tr!("data_form.failed", time = short(elapsed)), None)
				},
			}
		};
		let members = self
			.ws_root()
			.map(|ws| ws.members.iter().filter(|m| !m.dir.is_empty()));
		ui!(patch doc, self.side =>
			<div class="ed-df-side">
				if let Some(Manifest::Npm(m)) = &self.manifest {
					<section class="ed-df-sec">
						<div class="ed-df-sec-head">
							<span class="ed-df-sec-title">{tr!("data_form.scripts")}</span>
							<button ref={b.mark(Sel::AddScript)} type="button" class="ed-df-plus tp-press"
								aria-label={tr!("data_form.scripts")}
								on:click={move |doc, ev| activate_button(doc, root, ev, Sel::AddScript)}><i:plus/></button>
						</div>
						for ((name, command), (class, label, since), run_name) in m.scripts.iter().map(|pair| (pair, state(&pair.0), pair.0.clone())), key = name.clone() {
							<div ref={b.mark(Sel::Script(name.clone()))} class="ed-df-script" class:running={class == "ok"}
								on:click={move |doc, ev| clicked(doc, root, ev, false)}
								on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
								<button class="ed-df-run tp-press" type="button" aria-label={tr!("data_form.run", name = name.as_str())}
									on:click={move |doc, ev| { ev.stop(); run_script(doc, root, &run_name); }}>
									if class == "ok" { <i:stop/> } else { <i:play/> }
								</button>
								<span class="ed-df-sname">{name}</span>
								if self.editing(&Target::Field(Sel::Script(name.clone()))) {
									<input ref={b.input(command)} class="ed-df-in ed-df-cmd-in mono"
										placeholder={tr!("data_form.command_hint")} aria-label={tr!("data_form.command_hint")}/>
								} else {
									<span class="ed-df-cmd mono" title={command}>{command}</span>
									if let Some(start) = since {
										<span ref={b.clock(start)} class="ed-df-state ok"/>
									} else if !label.is_empty() {
										<span class={format!("ed-df-state {class}")}>{label}</span>
									}
								}
							</div>
						}
						if self.editing(&Target::Script) {
							<div class="ed-df-script new">
								<span class="ed-df-run-gap"/>
								<input ref={b.input("")} class="ed-df-in ed-df-sname-in"
									placeholder={tr!("data_form.name_hint")} aria-label={tr!("data_form.name_hint")}/>
								<input ref={b.input("")} class="ed-df-in ed-df-cmd-in mono"
									placeholder={tr!("data_form.command_hint")} aria-label={tr!("data_form.command_hint")}/>
							</div>
						}
					</section>
				}
				if let Some(Manifest::Cargo(m)) = &self.manifest {
					<section class="ed-df-sec">
						<div class="ed-df-sec-head">
							<span class="ed-df-sec-title">{tr!("data_form.features")}</span>
							<button ref={b.mark(Sel::AddFeature)} type="button" class="ed-df-plus tp-press"
								aria-label={tr!("data_form.features")}
								on:click={move |doc, ev| activate_button(doc, root, ev, Sel::AddFeature)}><i:plus/></button>
						</div>
						for feature in &m.features, key = feature.name.clone() {
							<div ref={b.mark(Sel::Feature(feature.name.clone()))} class="ed-df-feat"
								on:click={move |doc, ev| clicked(doc, root, ev, false)}
								on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
								<span class="ed-df-fname mono">{&feature.name}</span>
								<div class="ed-df-enables">
									if feature.enables.is_empty() && selected != Some(&feature.name) {
										<span class="ed-df-nothing">{tr!("data_form.nothing_else")}</span>
									}
									for (i, e, name, label) in feature.enables.iter().enumerate().map(|(i, e)| (i, e, feature.name.clone(), model::enable_text(e))), key = i {
										<button type="button" class="ed-df-en mono tp-press"
											class:feature={matches!(e, cargo::Enable::Feature(_))}
											class:dep={matches!(e, cargo::Enable::Dep(_))}
											class:depf={matches!(e, cargo::Enable::DepFeature { .. })}
											on:click={move |doc, ev| {
												ev.stop();
												enable_menu(doc, root, name.clone(), i, label.clone(), ev.current);
											}}>{model::enable_text(e)}</button>
									}
									if self.editing(&Target::Enable(feature.name.clone())) {
										<input ref={b.input("")} class="ed-df-in ed-df-en-in mono"
											placeholder={tr!("data_form.enable_hint")} aria-label={tr!("data_form.enable_hint")}/>
									} else if let Some(name) = selected.filter(|n| *n == &feature.name).cloned() {
										<button class="ed-df-en-add tp-press" type="button" aria-label={tr!("data_form.enable_hint")}
											on:click={move |doc, ev| { ev.stop(); edit(doc, root, Target::Enable(name.clone())); }}><i:plus/></button>
									}
								</div>
							</div>
						}
						if self.editing(&Target::Feature) {
							<div class="ed-df-feat new">
								<input ref={b.input("")} class="ed-df-in ed-df-fname-in mono"
									placeholder={tr!("data_form.feature_hint")} aria-label={tr!("data_form.feature_hint")}/>
							</div>
						}
						if let Some(f) = selected { {|doc, parent| self.render_pulls(doc, parent, m, f)} }
					</section>
				}
				if self.manifest.is_some() {
					if let Some(members) = members {
						<section class="ed-df-sec">
							<div class="ed-df-sec-head">
								<span class="ed-df-sec-title">{tr!("data_form.members")}</span>
								<span class="ed-df-sec-n">{members.clone().count()}</span>
							</div>
							if members.clone().next().is_none() {
								<span class="ed-df-nomember">{tr!("data_form.no_members")}</span>
							}
							for m in members, key = m.dir.clone() {
								<div ref={b.mark(Sel::Member(m.dir.clone()))} class="ed-df-member"
									on:click={move |doc, ev| clicked(doc, root, ev, false)}
									on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
									<i:cube/>
									<span class="ed-df-mname" class:none={m.name.is_none()}>
										if let Some(name) = &m.name { {name} } else { {tr!("data_form.unnamed")} }
									</span>
									if let Some(v) = &m.version { <span class="ed-df-mver mono">{v}</span> }
									<span class="ed-df-mdir mono" title={&m.dir}>{&m.dir}</span><i:chev-r/>
								</div>
							}
						</section>
					}
					if npm || !self.more.is_empty() {
						<section class="ed-df-sec ed-df-moresec">
							<div class="ed-df-sec-head">
								<span class="ed-df-sec-title">{if npm { tr!("data_form.more_fields") } else { tr!("data_form.more") }}</span>
							</div>
							for (i, (path, label, preview)) in self.more.iter().enumerate(), key = path.clone() {
								<div ref={b.mark(Sel::More(i))} class="ed-df-more"
									on:click={move |doc, ev| clicked(doc, root, ev, false)}
									on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
									<i:chev-r/><span class="ed-df-mkey">{label}</span>
									if let Preview::Text(t) = preview { <span class="ed-df-mval mono">{t}</span> }
									else { <span class="ed-df-mval ws"><i:link/><span>{tr!("data_form.workspace")}</span></span> }
								</div>
							}
							if npm {
								if self.editing(&Target::NewField) {
									<div class="ed-df-more new">
										<input ref={b.input("")} class="ed-df-in ed-df-mkey-in"
											placeholder={tr!("data_form.field_hint")} aria-label={tr!("data_form.field_hint")}/>
									</div>
								} else {
									<div ref={b.mark(Sel::AddField)} class="ed-df-addline"
										on:click={move |doc, ev| clicked(doc, root, ev, false)}
										on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}>
										<i:plus/><span>{tr!("data_form.add_field")}</span>
									</div>
								}
							}
						</section>
					}
				}
			</div>
		);
	}

	/// "Pulls in a, b and N crates under them" for feature `name`.
	fn render_pulls(
		&self,
		doc: &mut Document,
		parent: NodeId,
		m: &cargo::Manifest,
		name: &str,
	) -> NodeId {
		let deps = model::enabled_deps(&m.features, name);
		let under = self
			.lock
			.as_ref()
			.filter(|_| !deps.is_empty())
			.map_or(0, |lock| {
				let direct: Vec<usize> = deps
					.iter()
					.filter_map(|d| self.rows.iter().find(|r| &r.name == d))
					.filter_map(|r| self.locked(r))
					.filter_map(|p| lock.find(&p.name, &p.version))
					.collect();
				lock
					.closure(&direct)
					.iter()
					.filter(|i| !direct.contains(i))
					.count()
			});
		// The names stand out: split the sentence around them.
		let sentence = tr!("data_form.pulls", deps = "\u{1}", n = under);
		let (prefix, suffix) = sentence.split_once('\u{1}').unwrap_or((&sentence, ""));
		ui!(retain doc, parent =>
			<p class="ed-df-pulls">
				if deps.is_empty() { <span>{tr!("data_form.pulls_nothing")}</span> }
				else {
					<span>{prefix}</span>
					for (i, d) in deps.iter().enumerate(), key = d.clone() {
						<span>
							if i > 0 { ", " }
							<span class="ed-df-pull">{d}</span>
						</span>
					}
					<span>{suffix}</span>
				}
			</p>
		)
	}

	/// The dependency tables: tabs, lock state, rows, "Add package…".
	fn render_deps(&self, doc: &mut Document, b: &mut Bindings) {
		let root = self.root;
		let online = self.net.cache.is_some() && self.recipe == Some(Recipe::Npm);
		let columns = |recipe| -> &'static [&'static str] {
			match (recipe, online) {
				(Recipe::Npm, true) => &[
					"data_form.col_package",
					"data_form.col_range",
					"data_form.col_locked",
					"data_form.col_latest",
				],
				(Recipe::Npm, false) => {
					&["data_form.col_package", "data_form.col_range", "data_form.col_locked"]
				},
				(Recipe::Cargo, _) => &[
					"data_form.col_crate",
					"data_form.col_requires",
					"data_form.col_locked",
					"data_form.col_features",
				],
			}
		};
		let first_row = b.marks.len();
		let rows = || {
			self
				.rows
				.iter()
				.filter(|r| self.group.as_ref() == Some(&r.group))
		};
		ui!(patch doc, self.main =>
			<div class="ed-df-main">
				if self.manifest.is_none() {
					<div class="ed-df-broken"><i:warn/><span>{tr!("data_form.broken")}</span></div>
				} else if let Some(recipe) = self.recipe {
					<div class="ed-df-bar">
						<div class="ed-df-tabs" role="tablist">
							for (group, n, on, g) in self.groups.iter().map(|(g, n)| (g, *n, self.group.as_ref() == Some(g), g.clone())), key = group.clone() {
								<button class="ed-df-tab tp-press" class:on={on} role="tab" aria-selected={on} type="button"
									on:click={move |doc, ev| {
										ev.stop();
										with(doc, root, |doc, f| f.show_group(doc, g.clone()));
									}}>
									<span>{group_label(group)}</span><span class="n">{n}</span>
								</button>
							}
						</div>
						<span class="ed-df-gap"/>
						if let Some((state, label)) = self.lock_state(recipe) {
							<span class={format!("ed-df-lock {state}")}>
								if state == "ok" { <i:check/> } else { <span class="dot"/> }
								<span>{label}</span>
							</span>
							if state == "warn" && recipe == Recipe::Npm {
								<button class="ed-df-install tp-press" type="button"
									on:click={move |doc, ev| { ev.stop(); install(doc, root); }}>{tr!("data_form.install")}</button>
							}
						}
					</div>
					<div class="ed-df-table" class:latest={online} role="table">
						<div class="ed-df-thead" role="row">
							for &c in columns(recipe), key = c {
								<span class="ed-df-c" role="columnheader">{tr!(c)}</span>
							}
							<span class="ed-df-c acts"/>
						</div>
						for row in rows(), key = (row.group.clone(), row.name.clone()) {
							<div ref={b.mark(Sel::Dep(row.group.clone(), row.name.clone()))} class="ed-df-row" role="row"
								on:click={move |doc, ev| clicked(doc, root, ev, false)}
								on:dblclick={move |doc, ev| clicked(doc, root, ev, true)}/>
						}
						if self.group.is_some() {
							if self.editing(&Target::Dep) {
								<div class="ed-df-addrow open">
									<i:search/>
									<input ref={b.input("")} class="ed-df-in ed-df-add-in"
										placeholder={if recipe == Recipe::Npm { tr!("data_form.package_hint") } else { tr!("data_form.crate_hint") }}
										aria-label={if recipe == Recipe::Npm { tr!("data_form.package_hint") } else { tr!("data_form.crate_hint") }}/>
									if !self.hits.is_empty() {
										<div class="ed-df-hits">
											for (i, hit) in self.hits.iter().enumerate(), key = hit.name.clone() {
												<div class="ed-df-hit tp-press" class:on={self.hit == Some(i)}
													on:click={move |doc, ev| {
														ev.stop();
														with(doc, root, |_, f| f.hit = Some(i));
														submit(doc, root);
													}}>
													<span class="ed-df-hname">{&hit.name}</span>
													<span class="ed-df-hver mono">{&hit.version}</span>
													if let Some(d) = &hit.description { <span class="ed-df-hdesc">{d}</span> }
												</div>
											}
										</div>
									}
								</div>
							} else {
								<div ref={b.mark(Sel::AddDep)} class="ed-df-addrow" on:click={move |doc, _| add_dep(doc, root)}>
									<i:plus/>
									<span class="ed-df-add-label">{if recipe == Recipe::Npm { tr!("data_form.add_package") } else { tr!("data_form.add_crate") }}</span>
									<span class="ed-df-kbd">{stencil_kit::primary_chord("N")}</span>
								</div>
							}
						}
					</div>
				}
			</div>
		);
		let (Some(manifest), Some(recipe)) = (&self.manifest, self.recipe) else {
			return;
		};
		let highlight = match (&self.sel, manifest) {
			(Some(Sel::Feature(f)), Manifest::Cargo(m)) => {
				Some((f, model::enabled_deps(&m.features, f)))
			},
			_ => None,
		};
		for (i, row) in rows().enumerate() {
			let lit = highlight
				.as_ref()
				.filter(|(_, deps)| deps.contains(&row.name))
				.map(|(f, _)| f.as_str());
			self.render_row(doc, b.marks[first_row + i].1, recipe, row, lit, b);
		}
	}

	/// The lockfile's state beside the tabs.
	fn lock_state(&self, recipe: Recipe) -> Option<(&'static str, String)> {
		if self.lock_job.is_some() && self.lock.is_none() {
			return None;
		}
		let name = self
			.lock_path
			.as_deref()
			.and_then(|p| p.file_name())
			.and_then(|n| n.to_str())
			.map(str::to_owned)
			.or_else(|| match &self.manifest {
				Some(Manifest::Npm(m)) => {
					Some(npm::Manager::detect(m, &self.dir).lockfile().to_owned())
				},
				Some(Manifest::Cargo(_)) => Some(String::from("Cargo.lock")),
				None => None,
			})
			.unwrap_or_default();
		let (state, label) = match &self.lock {
			None if self.rows.is_empty() => return None,
			None => ("warn", tr!("data_form.lock_missing", lock = name.as_str())),
			Some(lock) if !model::stale(recipe, &self.rows, lock, self.owner).is_empty() => {
				("warn", tr!("data_form.lock_stale", lock = name.as_str()))
			},
			Some(_) => ("ok", tr!("data_form.lock_sync", lock = name.as_str())),
		};
		Some((state, label))
	}

	/// A dependency row; `lit`: the selected feature turns it on.
	fn render_row(
		&self,
		doc: &mut Document,
		tr_: NodeId,
		recipe: Recipe,
		row: &Row,
		lit: Option<&str>,
		b: &mut Bindings,
	) {
		let root = self.root;
		let online = recipe == Recipe::Npm && self.net.cache.is_some();
		let flavor = recipe.flavor();
		let sel = Sel::Dep(row.group.clone(), row.name.clone());
		let edited = self.edited.contains(&(row.group.clone(), row.name.clone()));
		let locked = self.locked(row).map(|p| p.version.clone());
		let locked_v = locked.as_deref().and_then(Version::parse);
		let info = self.info(&row.package).cloned();
		let latest = info
			.as_ref()
			.and_then(|i| i.latest())
			.map(|r| r.version.clone());
		// Range or requirement.
		let editing = self.editing(&Target::Field(sel.clone()));
		let behind = locked
			.as_deref()
			.is_some_and(|v| model::outside(row, flavor, v));
		let matches = latest
			.as_ref()
			.and_then(|l| semver::Range::parse(row.range.as_deref()?, flavor).map(|r| r.matches(l)));
		let allowed =
			model::tag(row.req.as_deref().unwrap_or_default()).is_some() || matches == Some(true);
		let update = match recipe {
			Recipe::Npm => online && latest.is_some() && !allowed,
			Recipe::Cargo => matches == Some(false),
		};
		let unify = || {
			let also = model::also(self.lock.as_ref()?, &row.package, locked.as_deref()?);
			let other = *also.first()?;
			let req = model::unify(row.range.as_deref()?, flavor, other)?;
			Some((
				tr!("data_form.also", versions = other, req = req.as_str()),
				req,
				row.group.clone(),
				row.name.clone(),
			))
		};
		let (g, n) = (row.group.clone(), row.name.clone());
		ui!(patch doc, tr_ =>
			<div class:edited={edited} class:hl={lit.is_some()}>
				<span class="ed-df-c ed-df-pkg" title={(row.package != row.name).then_some(&row.package)}>{&row.name}</span>
				if !row.origin.registry() {
					{|doc, parent| self.render_origin(doc, parent, row, &row.origin, &sel)}
				} else if editing {
					<span class="ed-df-c ed-df-req open">
						<input ref={b.input(row.req.as_deref().unwrap_or_default())} class="ed-df-in ed-df-range-in mono"
							placeholder={tr!("data_form.range_hint")} aria-label={tr!("data_form.range_hint")}/>
						if self.pop.is_some() { <div ref={&mut b.pop} class="ed-df-pop" on:click={|_, ev| ev.stop()}/> }
					</span>
				} else {
					<span class="ed-df-c ed-df-req mono" class:edited={edited}
						on:click={move |doc, ev| {
							ev.stop();
							with(doc, root, |doc, f| f.set_sel(doc, Some(sel.clone())));
							edit(doc, root, Target::Field(sel.clone()));
						}}>{row.req.as_deref().unwrap_or("*")}</span>
				}
				<span class="ed-df-c ed-df-locked mono" class:warn={behind} class:none={locked.is_none()}>
					{locked.as_deref().unwrap_or("—")}
				</span>
				if online {
					<span class="ed-df-c ed-df-latest mono" class:newer={row.origin.registry() && allowed && latest.is_some() && locked_v != latest}>
						if let Some(l) = latest.as_ref().filter(|_| row.origin.registry()) {
							if locked_v.as_ref() == Some(l) { <i:check/> }
							else {
								<span>{l.to_string()}</span>
								if allowed { <i:arrow-up/> }
								else if let Some(j) = locked_v.or_else(|| row.range.as_deref().and_then(model::floor)).and_then(|f| jump_label(semver::jump(&f, l))) {
									<span class="ed-df-jump">{j}</span>
								}
							}
						}
					</span>
				} else if recipe == Recipe::Cargo {
					<span class="ed-df-c ed-df-feats">
						for (i, f) in row.features.iter().enumerate(), key = i {
							<span class="ed-df-fchip mono">{f}</span>
						}
						<span class="ed-df-gap"/>
						if let Some(feature) = lit { <span class="ed-df-lit">{feature}</span> }
						else if let Some((label, req, group, name)) = unify() {
							<button class="ed-df-also tp-press" type="button" on:click={move |doc, ev| {
								ev.stop();
								set_range(doc, root, &group, &name, &req);
							}}>{label}</button>
						} else if row.optional { <span class="ed-df-note">{tr!("data_form.optional")}</span> }
						else if !row.defaults { <span class="ed-df-note">{tr!("data_form.no_defaults")}</span> }
					</span>
				}
				<span class="ed-df-c acts">
					if update && row.origin.registry() && row.range.is_some() {
						{|doc, parent| {
							let label = tr!("data_form.bump_latest", version = latest.as_ref().map_or_else(String::new, ToString::to_string));
							let (group, name) = (row.group.clone(), row.name.clone());
							ui!(retain doc, parent =>
								<button class="ed-df-act up tp-press" type="button" aria-label={&label} title={&label}
									on:click={move |doc, ev| {
										ev.stop();
										bump_latest(doc, root, &group, &name);
									}}><i:arrow-up/></button>
							)
						}}
					}
					<button class="ed-df-act tp-press" type="button" aria-label={tr!("data_form.actions")}
						on:click={move |doc, ev| {
							ev.stop();
							dep_menu(doc, root, g.clone(), n.clone(), ev.current);
						}}><i:more/></button>
				</span>
			</div>
		);
	}

	/// The read-only cell of a dependency no registry range governs: where
	/// it comes from. Workspace and catalog cells open the manifest setting
	/// them beside; the rest are edited in the outline.
	fn render_origin(
		&self,
		doc: &mut Document,
		tr_: NodeId,
		row: &Row,
		origin: &Origin,
		sel: &Sel,
	) -> NodeId {
		let root = self.root;
		let written = row.req.as_deref().unwrap_or_default();
		let (class, label, detail) = match origin {
			Origin::Workspace => {
				// What a `workspace:` value or a linked range asks of the
				// member, unless it takes any version.
				let asks = match npm::Spec::parse(written) {
					npm::Spec::Workspace { range, .. } => range,
					npm::Spec::Range(range) => range,
					_ => String::new(),
				};
				let asks = (self.recipe == Some(Recipe::Npm) && !matches!(asks.as_str(), "" | "*"))
					.then_some(asks);
				("ws link", Some(tr!("data_form.workspace").into_owned()), asks)
			},
			Origin::Catalog(name) => {
				let label = if name == "default" {
					tr!("data_form.catalog").into_owned()
				} else {
					tr!("data_form.catalog_named", name = name.as_str())
				};
				let range = row.range.clone().unwrap_or_else(|| String::from("?"));
				("catalog link", Some(label), Some(range))
			},
			Origin::Path(path) => ("path", None, Some(path.clone())),
			Origin::Git { repo, at } => ("git", None, Some(model::git_label(repo, at.as_deref()))),
			Origin::Url(url) => {
				let file = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
				("url", None, Some(file.to_owned()))
			},
			Origin::Jsr => ("jsr", Some(String::from("jsr")), row.range.clone()),
			Origin::Registry | Origin::Other => ("other", None, Some(written.to_owned())),
		};
		let icon = match origin {
			Origin::Workspace => Icon::Link,
			Origin::Catalog(_) => Icon::Layers,
			Origin::Path(_) => Icon::Folder,
			Origin::Git { .. } => Icon::Branch,
			Origin::Url(_) => Icon::Download,
			Origin::Jsr => Icon::Package,
			Origin::Registry | Origin::Other => Icon::Help,
		};
		let title = match origin {
			Origin::Git { repo, at: Some(at) } => format!("{repo}#{at}"),
			Origin::Git { repo, at: None } => repo.clone(),
			_ if !written.is_empty() => written.to_owned(),
			_ => label
				.as_ref()
				.or(detail.as_ref())
				.cloned()
				.unwrap_or_default(),
		};
		let on = sel.clone();
		ui!(retain doc, tr_ =>
			<span class={format!("ed-df-c ed-df-req chip {class}")} title={title}
				on:click={move |doc, ev| {
					if class.ends_with("link") {
						ev.stop();
						with(doc, root, |doc, f| f.set_sel(doc, Some(on.clone())));
						activate(doc, root, &on);
					}
				}}>
				<Icon props={icon}/>
				if let Some(label) = &label { <span class="lbl">{label}</span> }
				if let Some(detail) = &detail { <span class="mono" class:dim={label.is_some()}>{detail}</span> }
			</span>
		)
	}

	/// Fills the version popover: style segments, releases, the line ⏎
	/// writes.
	pub(super) fn render_pop(&self, doc: &mut Document) {
		let root = self.root;
		let Some(recipe) = self.recipe else { return };
		let Some(name) = self.editing.as_ref().and_then(|e| match &e.target {
			Target::Field(Sel::Dep(_, n)) => Some(n.clone()),
			_ => None,
		}) else {
			return;
		};
		let typed = self.editing_text(doc, 0).unwrap_or_default();
		let writes = self.pop_writes(&typed).unwrap_or_default();
		let Some(pop) = &self.pop else { return };
		let Some(pop_el) = pop.el else { return };
		let base = pop
			.choices
			.iter()
			.find(|c| c.locked)
			.or_else(|| pop.choices.iter().find(|c| c.latest))
			.map(|c| &c.version);
		let styles = [(Style::Caret, "^"), (Style::Tilde, "~"), (Style::Exact, "=")];
		ui!(patch doc, pop_el =>
			<div class="ed-df-pop">
				<div class="ed-df-pop-top">
					<div class="ed-df-seg">
						for (style, mark) in styles, key = style {
							<button type="button" class="ed-df-segb mono tp-press" class:on={pop.style == style && !pop.typed}
								on:click={move |doc, ev| {
									ev.stop();
									with(doc, root, |doc, f| {
										if let Some(pop) = &mut f.pop {
											pop.style = style;
											pop.typed = false;
										}
										f.render_pop(doc);
										if let Some(&n) = f.editing.as_ref().and_then(|e| e.inputs.first()) {
											doc.focus(n);
										}
									});
								}}>{mark}</button>
						}
					</div>
					<span class="ed-df-pop-hint">{tr!("data_form.cycles", shortcut = stencil_kit::named_chord(&["tab"]))}</span>
				</div>
				for (i, c) in pop.choices.iter().enumerate(), key = (c.version.clone(), c.tag.clone()) {
					<div class="ed-df-choice tp-press" class:on={pop.pick == Some(i)}
						on:click={move |doc, ev| {
							ev.stop();
							with(doc, root, |_, f| {
								if let Some(pop) = &mut f.pop {
									pop.pick = Some(i);
									pop.typed = false;
								}
							});
							submit(doc, root);
						}}>
						<span class="mono">{c.version.to_string()}</span>
						<span class="ed-df-ctags">
							if let Some(tag) = &c.tag { <span class="ed-df-tag">{tag}</span> }
							if c.latest { <span class="ed-df-tag latest">{tr!("data_form.latest")}</span> }
							if c.locked { <span class="ed-df-lockd"><i:check/><span>{tr!("data_form.locked")}</span></span> }
						</span>
						<span class="ed-df-cright">
							if let (Some(_), Some(v)) = (&c.tag, base) {
								if let Some(j) = jump_label(semver::jump(v, &c.version)) { <span class="ed-df-jumpt">{j}</span> }
							} else if let Some(w) = c.when { <span>{super::age(w)}</span> }
						</span>
					</div>
				}
				if !pop.older.is_empty() {
					<div class="ed-df-older mono">
						for (i, version, label) in pop.older.iter().enumerate().map(|(i, v)| (i, v.clone(), v.to_string())), key = version.clone() {
							<span>
								if i > 0 { <span class="sep">" · "</span> }
								<button class="ed-df-oldv tp-press" type="button"
									on:click={move |doc, ev| {
										ev.stop();
										with(doc, root, |_, f| {
											if let Some(pop) = &mut f.pop {
												pop.choices.push(super::Choice {
													version: version.clone(),
													tag: None,
													latest: false,
													locked: false,
													when: None,
												});
												pop.pick = Some(pop.choices.len() - 1);
												pop.typed = false;
											}
										});
										submit(doc, root);
									}}>{label}</button>
							</span>
						}
						<span class="sep">" …"</span>
					</div>
				}
				<div class="ed-df-pop-foot">
					<span>{tr!("data_form.writes", shortcut = stencil_kit::named_chord(&["enter"]))}</span>
					<span class="mono">{model::writes(recipe, &name, &writes)}</span>
				</div>
			</div>
		);
	}
}
