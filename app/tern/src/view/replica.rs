//! Direct plugin panes. The daemon owns the model; every window mounts its own
//! document instance and routes only that pane's events back to the service.
//! A pane's bundle mounts in its own pane's slots (body or header actions);
//! the window's slots and command lens blocks take a window entry's mounts
//! ([`mount`]), which need no pane.

use stencil_math::Size;
use stencil_ui::{Document, NodeId, Tag, ui};
use tern_plugins::{
	catalog::UiBundle,
	replica::{
		Model,
		slots::{self, Slot},
	},
};

use crate::session::Session;

#[cfg(native)]
pub(crate) mod mount;
mod providers;
pub(super) use providers::metrics;
#[cfg(native)]
pub(crate) use providers::{Resource, attach_from_window, attach_mount_from_window};

use super::block::{Factory, MountCx};

#[cfg(native)]
type Instance = tern_plugins::replica::Instance;
#[cfg(wasm)]
type Instance = tern_plugins::replica::Tree;

/// The script of a package's `bundle`. Unit tests run it without its time
/// limit ([`tern_plugins::replica::Source::builtin`]): that one is wall time,
/// which a machine holding the process for 50 ms uses up.
#[cfg(native)]
fn source(bundle: &UiBundle) -> tern_plugins::replica::Source {
	tern_plugins::replica::Source { builtin: cfg!(test), ..bundle.into() }
}

const MOUNT_SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/plugin-mount.css");

/// Each instance owns its host, even in a window slot with no plugin pane.
fn mount_host(doc: &mut Document) -> NodeId {
	let parent = doc.create(Tag::Div);
	doc.add_class(parent, "plugin-mount");
	doc.attach_component_sheets(parent, "tn-plugin-mount", &[MOUNT_SHEET]);
	parent
}

/// The lease for `plugin`'s UI entry `bundle` mounted for `pane` (or a
/// window slot) on host `host`: the names the user approved of what the
/// entry declares ([`tern_plugins::replica::cap::authorize`]), the same
/// rule the daemon's browser VMs follow.
pub(crate) fn lease(
	session: &Session,
	plugin: &str,
	bundle: &UiBundle,
	host: crate::session::hosts::HostId,
	pane: Option<u64>,
) -> std::rc::Rc<tern_plugins::replica::cap::Access> {
	let approved = session.plugin_approvals(host, plugin, &bundle.name);
	let names = tern_plugins::replica::cap::authorize(&bundle.capabilities, approved);
	tern_plugins::replica::cap::Access::new(
		plugin,
		bundle.name.clone(),
		u64::from(host),
		pane,
		names,
	)
}

/// What a pane instance may reach: its granted leaves, its leased
/// capabilities, and Tern's icon names.
pub(crate) fn host(
	leases: tern_plugins::replica::NativeLeases,
	caps: tern_plugins::replica::cap::Caps,
	feel: &std::rc::Rc<std::cell::Cell<bool>>,
) -> tern_plugins::replica::cap::Host {
	let feel = feel.clone();
	tern_plugins::replica::cap::Host {
		leases,
		caps,
		icons: Some(icon),
		feel: Some(std::rc::Rc::new(move || feel.set(true))),
	}
}

/// The most a declared UI image may decode to.
const IMAGE_LIMITS: stencil_image::Limits =
	stencil_image::Limits { side: 4_096, pixels: 4 * 1024 * 1024 };

/// The PNGs the UI entry declares (`[ui.<name>] images`), decoded into the
/// document under `owner`, which releases them when it goes, and granted to
/// the instance mounting with `leases` under their file stems: the only
/// images its canvases may draw. Returns the handles, for the caller to
/// release when the instance goes before `owner` does. A picture that does
/// not decode is not granted, so a canvas naming it faults.
pub(crate) fn grant_images(
	doc: &mut Document,
	owner: NodeId,
	bundle: &UiBundle,
	leases: &mut tern_plugins::replica::NativeLeases,
) -> Vec<stencil_ui::ImageKey> {
	use stencil_encoding::base64::{Engine as _, STANDARD};
	let mut keys = Vec::new();
	for (stem, data) in &bundle.images {
		let bitmap = STANDARD
			.decode(data)
			.ok()
			.filter(|bytes| stencil_image::Format::sniff(bytes) == Some(stencil_image::Format::Png))
			.and_then(|bytes| {
				stencil_image::decode(stencil_image::Format::Png, &bytes, IMAGE_LIMITS).ok()
			});
		let Some(bitmap) = bitmap else {
			tracing::warn!(image = %stem, "plugin UI image does not decode");
			continue;
		};
		let premul = bitmap.premultiply();
		let key = doc.add_image_for(owner, stencil_ui::gfx::ImageData {
			width:  premul.width,
			height: premul.height,
			format: stencil_ui::gfx::ImageFormat::Rgba8Premul,
			bytes:  premul.pixels.iter().flat_map(|px| px.0).collect(),
		});
		if leases.grant_image(stem.clone(), key).is_ok() {
			keys.push(key);
		} else {
			doc.release_image_for(owner, key);
		}
	}
	keys
}

/// Tern's glyphs by name: every stencil glyph plus the app tiles and marks.
pub(crate) fn icon(name: &str) -> Option<stencil_icons::AnyIcon> {
	let all = tern_icons::Icon::ALL;
	all.binary_search_by(|i| i.name().cmp(name))
		.ok()
		.map(|i| all[i].any())
}

pub(super) struct View {
	owner:      NodeId,
	parent:     NodeId,
	pane:       u64,
	leaves:     providers::Leaves,
	policy:     tern_plugins::catalog::NativeResources,
	connection: Option<u64>,
	slot:       Option<Slot>,
	instance:   Option<Instance>,
	hash:       String,
	revision:   Option<u64>,
	epoch:      u64,
	/// The instance's capability lease (revoked with the instance) and the
	/// names it was authorized for.
	lease:      Option<std::rc::Rc<tern_plugins::replica::cap::Access>>,
	granted:    Vec<String>,
	/// The bundle's images granted to the instance, owned by `parent` and
	/// released with the instance ([`grant_images`]).
	images:     Vec<stencil_ui::ImageKey>,
}

impl View {
	/// The host owns only its error label; the instance owns its own subtree.
	fn show_error(&self, doc: &mut Document, message: Option<&str>) {
		ui!(patch doc, self.parent =>
			<div>
				if let Some(message) = message { <span>{message}</span> }
			</div>
		);
	}

	fn unmount(&mut self, doc: &mut Document) {
		if let Some(lease) = self.lease.take() {
			lease.revoke();
		}
		if let Some(instance) = self.instance.take() {
			#[cfg(native)]
			if let Err(error) = instance.unmount(doc) {
				tracing::warn!(%error, "plugin UI unmount failed");
			}
			#[cfg(wasm)]
			instance.unmount(doc);
		}
		for key in self.images.drain(..) {
			doc.release_image_for(self.parent, key);
		}
		self.leaves.clear(doc);
	}

	fn retire(&mut self, doc: &mut Document) {
		self.unmount(doc);
		doc.remove(self.parent);
	}

	#[allow(clippy::too_many_arguments)]
	fn show(
		&mut self,
		doc: &mut Document,
		session: &Session,
		caps: &tern_plugins::replica::cap::Caps,
		feel: &std::rc::Rc<std::cell::Cell<bool>>,
		cell: Option<Size>,
		bundle: &UiBundle,
		model: &Model,
		sink: impl FnOnce() -> Option<tern_plugins::replica::ServiceSink>,
	) {
		let connection = providers::incarnation(session, self.pane);
		let on = crate::session::hosts::host_of(self.pane);
		let granted = tern_plugins::replica::cap::authorize(
			&bundle.capabilities,
			session.plugin_approvals(on, &model.plugin, &bundle.name),
		);
		// A reload, a reconnect or a changed approval ends the lease with the
		// instance; the next one leases anew.
		let replaced = self.epoch != model.epoch
			|| self.hash != bundle.hash
			|| self.slot != Some(bundle.slot)
			|| self.policy != bundle.native_resources
			|| self.connection != connection
			|| self.granted != granted;
		self.policy = bundle.native_resources;
		self.connection = connection;
		self.granted = granted;
		if self.slot != Some(bundle.slot) {
			// The stage registers both pane slots on every pane's root
			// (`FACTORY.accepts` takes only pane-scoped bundles).
			let target = slots::resolve(doc, self.owner, bundle.slot).expect("pane slot");
			doc.append(target, self.parent);
			self.slot = Some(bundle.slot);
			self.revision = None;
		}
		let active = !doc.has_class(self.owner, "off");
		ui!(patch doc, self.parent => <div hidden={(!active).then_some(true)}/>);
		if replaced {
			self.unmount(doc);
			self.revision = None;
			self.hash.clone_from(&bundle.hash);
			self.epoch = model.epoch;
			doc.set_attr(self.parent, "data-plugin", model.plugin.clone());
			doc.set_attr(self.parent, "data-ui", bundle.name.clone());
		}
		#[cfg(native)]
		if self
			.instance
			.as_ref()
			.is_some_and(|instance| !instance.enabled())
		{
			self.leaves.stop_sharing(doc);
			return;
		}
		if self.policy.terminal || self.policy.web {
			self.leaves.refresh(doc, session, on, active, cell);
		}
		if !active || self.revision == Some(model.revision) {
			return;
		}
		#[cfg(wasm)]
		let before = self.revision;
		self.revision = Some(model.revision);
		let look = providers::TextLook {
			cell: cell.unwrap_or_else(|| providers::metrics(session)),
			font: session.settings.font_size,
			tab:  session.settings.surface_tab_width,
		};
		let grants = match self.leaves.sync(
			doc,
			&providers::Recipient::Pane(self.pane),
			&model.data,
			self.policy,
			look,
			self.instance.as_mut(),
		) {
			Ok(grants) => grants,
			Err(error) => {
				self.unmount(doc);
				self.show_error(doc, Some(&error));
				tracing::warn!(%error, "plugin native provider rejected");
				return;
			},
		};
		let result = if let Some(instance) = &mut self.instance {
			#[cfg(native)]
			let result = instance.update(doc, model.data.clone());
			#[cfg(wasm)]
			let result = if before == Some(model.base) {
				instance.patch(doc, &model.delta)
			} else {
				instance.apply(doc, model.image())
			};
			result
		} else {
			self.show_error(doc, None);
			if let Some(old) = self.lease.take() {
				old.revoke();
			}
			let access = lease(session, &model.plugin, bundle, on, Some(self.pane));
			self.lease = Some(access.clone());
			// A mount that failed left its images: this one grants afresh.
			for key in self.images.drain(..) {
				doc.release_image_for(self.parent, key);
			}
			let mut grants = grants;
			self.images = grant_images(doc, self.parent, bundle, &mut grants);
			// A browser's VM runs on the daemon, leased there by the same rule
			// on the daemon's own providers; the tree here reaches none.
			#[cfg(native)]
			let mounted = Instance::mount_with(
				source(bundle),
				doc,
				self.parent,
				model.data.clone(),
				host(grants, caps.lease(access), feel),
			);
			#[cfg(wasm)]
			let mounted =
				Instance::mount_with(doc, self.parent, host(grants, caps.lease(access), feel))
					.and_then(|mut instance| {
						if let Err(error) = instance.apply(doc, model.image()) {
							instance.unmount(doc);
							return Err(error);
						}
						Ok(instance)
					});
			mounted.map(|instance| {
				if let Some(send) = sink() {
					instance.set_service_sink(send);
				}
				self.instance = Some(instance);
			})
		};
		if let Err(error) = result {
			// A fault never keeps a currently shared page active behind its error
			// card.
			#[cfg(native)]
			if self.instance.is_some() {
				self.leaves.stop_sharing(doc);
			} else {
				self.leaves.clear(doc);
				self.show_error(doc, Some(&error));
			}
			// Native instances already show their reload/disable card.
			#[cfg(wasm)]
			{
				self.unmount(doc);
				self.show_error(doc, Some(&error));
			}
			tracing::warn!(%error, "plugin UI failed");
		}
	}
}

pub(super) static FACTORY: Factory = Factory {
	accepts: |session, pane| {
		pane.plugin.is_some()
			&& session
				.plugin_ui(pane.id)
				.is_some_and(|(bundle, _)| bundle.slot.pane_scoped())
	},
	prepare: None,
	mount:   |cx| {
		let MountCx { ui, slots, session, pane, caps, feel, .. } = cx;
		let (bundle, model) = session.plugin_ui(pane.id).expect("direct pane bundle");
		let parent = mount_host(ui);
		let mut view = View {
			owner: slots.root,
			parent,
			pane: pane.id,
			leaves: Default::default(),
			policy: Default::default(),
			connection: None,
			slot: None,
			instance: None,
			hash: String::new(),
			revision: None,
			epoch: 0,
			lease: None,
			granted: Vec::new(),
			images: Vec::new(),
		};
		view.show(ui, session, caps, feel, None, bundle, model, || session.plugin_ui_sink(pane.id));
		Box::new(view)
	},
	sync:    Some(|app, id| {
		let cell = super::stage::cell(app);
		if let Some(view) = app.stage.registered_mut::<View>(id) {
			if let Some((bundle, model)) = app.session.plugin_ui(id) {
				view.show(
					&mut app.ui,
					&app.session,
					&app.capabilities,
					&app.replica_feel,
					cell,
					bundle,
					model,
					|| app.session.plugin_ui_sink(id),
				);
			} else {
				view.unmount(&mut app.ui);
				view.revision = None;
			}
		}
	}),
	detach:  Some(|app, id| {
		if let Some(view) = app.stage.registered_mut::<View>(id) {
			view.retire(&mut app.ui);
		}
	}),
	focus:   None,
	fit:     None,
	head:    None,
	phone:   None,
};
