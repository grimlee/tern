//! The Pragmas page on the phone (`styles/sqlite-phone-query.css`): a
//! settings stack over the desktop form, which hides.
//!
//! Each group is a heading over rows: the label in words with the pragma's
//! name under it, the value at the trailing edge, the explanation at full
//! width under the row. A yes/no pragma is a switch; a choice shows its
//! value and a chevron that pushes a picker page (checkmark rows, a
//! selection tick); a number edits inline on the number pad, the whole row
//! its field. A changed row carries the warn dot. "Find a pragma" over the
//! stack keeps the rows whose label, pragma or explanation match. Pending
//! changes collect in the change capsule over the action pill: the count,
//! Reset (it confirms, naming how many) and Save (the batch; a success
//! notification once they are read back).

use std::rc::Rc;

use stencil_i18n::tr;
use stencil_ui::{Document, NodeId, Props, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use super::{Control, GROUPS, PragmasView, pragma};
use crate::view::{
	Tern,
	block_pill::{self, Capsule, Pill},
	sqlite::{
		SqliteView,
		phone_query::{self, PageHead},
	},
	touch::{self, Haptic},
};

/// The page's phone parts.
pub struct Phone {
	/// `.sqq-pr`: the page.
	root:        NodeId,
	/// The action pill (its capsule holds the pending changes).
	pill:        Pill,
	/// The choice whose picker page shows.
	pub picking: Option<&'static str>,
	/// Save was pressed: the success tick plays once the edits are read
	/// back.
	pub saving:  bool,
}

/// Mounts block `id`'s page into an existing `.sqq-pr` node inside `area`.
pub fn mount_into(ui: &mut Document, area: NodeId, root: NodeId, id: u64) -> Phone {
	phone_query::pushable(ui, area);
	ui.on_action(root, move |doc, act: &PragmasPhoneAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			PragmasPhoneAct::SavedHaptic => touch::haptic(app, Haptic::Success),
			PragmasPhoneAct::Toggle { name, to } => {
				touch::haptic(app, Haptic::Selection);
				super::edit(app, id, name, String::from(if to { "1" } else { "0" }));
			},
			PragmasPhoneAct::OpenPicker(name) => open_picker(app, id, name),
			PragmasPhoneAct::EditNum(name, v) => {
				if v.parse::<i64>().is_ok() {
					super::edit(app, id, name, v);
				}
			},
			PragmasPhoneAct::Pick { name, value } => pick(app, id, name, value.to_owned()),
		});
		true
	});
	let pill = block_pill::mount(ui, root);
	// No actions of its own: only the change capsule shows, while edits wait.
	block_pill::set(ui, pill, Vec::new());
	Phone { root, pill, picking: None, saving: false }
}

/// Normalized search query. The input keeps the original text and caret.
struct Search(Rc<str>);

#[derive(Clone)]
enum PragmasPhoneAct {
	SavedHaptic,
	Toggle { name: &'static str, to: bool },
	OpenPicker(&'static str),
	EditNum(&'static str, String),
	Pick { name: &'static str, value: &'static str },
}

#[derive(Props)]
struct NumberProps<'a> {
	name:     &'static str,
	label:    &'a str,
	value:    &'a str,
	writable: bool,
}

struct PragmaNumber;

impl RetainedComponent for PragmaNumber {
	type Action = PragmasPhoneAct;
	type Props<'a> = NumberProps<'a>;
	// A tap anywhere in the row focuses this field.
	type State = NodeId;

	fn mount(doc: &mut Document, parent: NodeId, props: NumberProps<'_>) -> (NodeId, NodeId) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		let mut field = NodeId::default();
		Self::patch(doc, root, &mut field, props);
		(root, field)
	}

	fn patch(doc: &mut Document, root: NodeId, field: &mut NodeId, props: NumberProps<'_>) {
		let NumberProps { name, label, value, writable } = props;
		ui!(patch doc, root =>
			<div class="sqq-pr-main num"
				on:click={move |doc, _| {
					if writable && let Some(&field) = doc.component_state::<PragmaNumber>(root) {
						doc.focus(field);
					}
				}}>
				<span class="sqq-pr-l">
					<span class="sqq-pr-t"><i class="sqq-pr-dot" aria-hidden="true"/>{label}</span>
					<span class="sqq-pr-n">{name}</span>
				</span>
				<span class="sqq-pr-v">
					<input ref={&mut *field} class="sqq-pr-num" type="text" inputmode="numeric"
						aria-label={label} disabled={!writable} value:sync={value}
						on:blur={move |doc, ev| {
							let value = doc.input_value(ev.current).trim().to_owned();
							doc.emit(root, PragmasPhoneAct::EditNum(name, value));
						}}/>
				</span>
			</div>
		);
	}
}

fn page(ui: &mut Document, root: NodeId, p: &PragmasView, writable: bool, find: &str) {
	let hit = |pr: &super::Pragma| {
		find.is_empty()
			|| [(pr.label)().as_ref(), pr.name, (pr.help)().as_ref()]
				.iter()
				.any(|t| t.to_lowercase().contains(find))
	};
	let value_of = |name: &str| {
		p.edits
			.get(name)
			.or_else(|| p.loaded.get(name))
			.map_or("", String::as_str)
	};
	let mut groups = GROUPS
		.iter()
		.enumerate()
		.filter_map(|(i, (title, items))| {
			let mut rows = items.iter().filter(|pr| hit(pr)).peekable();
			rows.peek()?;
			Some((i, title(), rows))
		})
		.peekable();
	let picker = p
		.phone
		.picking
		.and_then(pragma)
		.and_then(|pr| match pr.control {
			Control::Choice(choices) => Some((pr, (pr.label)(), choices)),
			_ => None,
		});
	let page_title = tr!("sqlite.pragmas.pragmas");
	ui!(patch ui, root =>
		<div class="sqq-pr" class:picking={picker.is_some()}>
			<PageHead title={page_title.as_ref()} sub="main"/>
			<div class="sqq-pr-list">
				<label class="sqp-filter sqq-pr-find">
					<i:search/>
					<input type="search" spellcheck="false"
						placeholder={tr!("sqlite.pragmas_phone.find_a_pragma")}
						aria-label={tr!("sqlite.pragmas_phone.find_a_pragma")}
						on:input={move |doc, ev| {
							let find = doc.input_value(ev.current).trim().to_lowercase();
							doc.set_state(root, Search(find.into()));
							crate::view::defer(doc, Tern::render);
						}}/>
				</label>
				<div class="sqq-pr-rows">
					if !writable {
						<p class="sqq-pr-note">{tr!("sqlite.pragmas_phone.opened_read_only_pragmas_can_t_be")}</p>
					}
					if groups.peek().is_none() {
						<p class="sqq-pr-note">{tr!("sqlite.pragmas_phone.no_pragma_matches_find", find = stencil_i18n::Arg::display(&find))}</p>
					}
					for (i, title, rows) in groups, key = i {
						<div>
							<h3 class="sqq-pr-gt">{title.as_ref()}</h3>
							<div class="sqq-pr-g" role="group" aria-label={title.as_ref()}>
								for (pr, name, label, value, on) in rows.map(|pr| {
									let value = value_of(pr.name);
									(pr, pr.name, (pr.label)(), value, value == "1")
								}), key = name {
									<div class="sqq-pr-row" class:changed={p.edits.contains_key(name)} data-key={format!("pr-{name}")}>
										match pr.control {
											Control::Check => {
												<div class="sqq-pr-main tp-press" role="switch" tabindex="0"
													aria-checked={if on { "true" } else { "false" }}
													aria-disabled={if writable { "false" } else { "true" }}
													on:click={move |doc, _| {
														if writable {
															doc.emit(root, PragmasPhoneAct::Toggle { name, to: !on });
														}
													}}>
													<span class="sqq-pr-l">
														<span class="sqq-pr-t"><i class="sqq-pr-dot" aria-hidden="true"/>{label}</span>
														<span class="sqq-pr-n">{name}</span>
													</span>
													<span class="sqq-pr-v">
														<span class="sqq-sw" class:on={on} aria-hidden="true"><i/></span>
													</span>
												</div>
											},
											Control::Choice(choices) => {
												<div class="sqq-pr-main tp-press" role="button" tabindex="0"
													on:click={move |doc, _| {
														if writable {
															doc.emit(root, PragmasPhoneAct::OpenPicker(name));
														}
													}}>
													<span class="sqq-pr-l">
														<span class="sqq-pr-t"><i class="sqq-pr-dot" aria-hidden="true"/>{label}</span>
														<span class="sqq-pr-n">{name}</span>
													</span>
													<span class="sqq-pr-v">
														<span class="sqq-pr-val">{choices.iter().find(|(v, _)| *v == value)
															.map_or_else(|| std::borrow::Cow::Borrowed(value), |(_, l)| super::choice_label(l))}</span>
														<span class="sqq-chev" aria-hidden="true"><i:chev-r/></span>
													</span>
												</div>
											},
											Control::Number { .. } => {
												<PragmaNumber name={name} label={label.as_ref()} value={value} writable={writable}/>
											},
										}
										<p class="sqq-pr-help">{(pr.help)()}</p>
									</div>
								}
							</div>
						</div>
					}
				</div>
			</div>
			if let Some((pr, label, choices)) = picker {
				<div class="sqq-pr-pick sqq-push">
					<PageHead title={label.as_ref()} sub={pr.name}/>
					<div class="sqq-pr-g" role="radiogroup" aria-label={label.as_ref()}>
						for &(value, option) in choices, key = value {
							<button class="sqq-pr-opt tp-press" type="button" role="radio"
								aria-checked={if value == value_of(pr.name) { "true" } else { "false" }}
								data-key={format!("pick-{value}")}
								on:click={PragmasPhoneAct::Pick { name: pr.name, value }}>
								<span class="sqq-pr-ol">{super::choice_label(option)}</span>
								<span class="sqq-pr-ck" class:on={value == value_of(pr.name)} aria-hidden="true"><i:check/></span>
							</button>
						}
					</div>
					<p class="sqq-pr-help">{(pr.help)()}</p>
				</div>
			}
			{p.phone.pill.root}
		</div>
	);
}

/// Brings the page up to date with the values and edits.
pub fn sync(ui: &mut Document, view: &mut SqliteView) {
	let id = view.id;
	let writable = view.writable();
	let p = &mut view.pragmas;
	let root = p.phone.root;
	if p.phone.saving && p.edits.is_empty() && p.pending.is_none() {
		p.phone.saving = false;
		ui.after_for(root, 0.0, move |doc| {
			doc.emit(root, PragmasPhoneAct::SavedHaptic);
		});
	}
	let find = ui.state::<Search>(root).map(|s| Rc::clone(&s.0));
	let locale = stencil_i18n::revision();
	let key = (p.version, writable, p.phone.picking, find.clone(), locale);
	ui.memo::<Phone, _>(root, key, |ui, root| {
		page(ui, root, p, writable, find.as_deref().unwrap_or(""))
	});
	let n = p.edits.len();
	let busy = p.pending.is_some() && p.phone.saving;
	ui.memo::<Capsule, _>(p.phone.pill.root, (n, writable, busy, locale), |ui, _| {
		changes(ui, p.phone.pill, id, n, writable, busy);
	});
}

fn changes(ui: &mut Document, pill: Pill, id: u64, n: usize, writable: bool, busy: bool) {
	let cap = (n > 0 && writable).then(|| {
		let text = tr!("sqlite.pragmas_phone.n_pragmas_changed", count = n);
		Capsule::new(text)
			.sub(tr!("sqlite.pragmas_phone.not_saved_yet"))
			.undo(tr!("sqlite.pragmas_phone.reset"), move |doc| {
				crate::view::defer(doc, move |app| ask_reset(app, id));
			})
			.commit(tr!("sqlite.pragmas_phone.save"), move |doc| {
				crate::view::defer(doc, move |app| {
					if let Some(v) = app
						.stage
						.registered_mut::<crate::view::sqlite::SqliteView>(id)
					{
						v.pragmas.phone.saving = true;
					}
					super::save(app, id);
				});
			})
			.busy(busy)
	});
	block_pill::capsule(ui, pill, cap);
}

/// Reset: confirms with the count, then drops the edits.
fn ask_reset(app: &mut Tern, id: u64) {
	let n = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map_or(0, |v| v.pragmas.edits.len());
	let what = tr!("sqlite.pragmas_phone.reset_n_pragmas", count = n);
	let message = stencil_window::system::MessageBox {
		kind:     stencil_window::system::MessageKind::Warning,
		title:    Some(format!("{what}?")),
		message:  tr!("sqlite.pragmas_phone.the_values_go_back_to_what_the").into_owned(),
		detail:   None,
		buttons:  vec![what, tr!("sqlite.pragmas_phone.cancel").into_owned()],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	super::tools::confirm(app, message, move |app| {
		super::reset(app, id);
		touch::haptic(app, Haptic::Success);
	});
}

/// A choice row: its picker page slides in.
fn open_picker(app: &mut Tern, id: u64, name: &'static str) {
	if let Some(v) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	{
		v.pragmas.phone.picking = Some(name);
	}
	app.render();
}

/// A picker row: the value changes (selection tick); the page stays so
/// the check moves.
fn pick(app: &mut Tern, id: u64, name: &'static str, value: String) {
	touch::haptic(app, Haptic::Selection);
	super::edit(app, id, name, value);
	app.render();
}

/// Whether `view`'s picker page shows.
pub const fn picking(view: &SqliteView) -> bool {
	view.pragmas.phone.picking.is_some()
}

/// Back from the picker page; whether one showed.
pub fn pop(app: &mut Tern, id: u64) -> bool {
	let Some(v) = app
		.stage
		.registered_mut::<crate::view::sqlite::SqliteView>(id)
	else {
		return false;
	};
	if v.pragmas.phone.picking.take().is_none() {
		return false;
	}
	app.render();
	true
}
