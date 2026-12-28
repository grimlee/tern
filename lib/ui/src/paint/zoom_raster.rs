//! GPU-resident SVG zoom levels. Paint publishes viewport demand; the worker
//! prepares the overview and visible detail and wakes only the affected node.

mod grid;
#[cfg(all(test, native))]
mod tests;
mod worker;

use std::{
	cell::{OnceCell, RefCell},
	collections::hash_map::Entry,
	sync::{Arc, Weak},
};

use smallvec::SmallVec;
use stencil_color::Rgba;
use stencil_hash::HashMap;
use stencil_media::{Drawing, Look};
use stencil_thread::Wake;

use self::{
	grid::{Grid, Tile},
	worker::Client,
};
use super::PaintCx;
use crate::{
	Document, NodeId,
	gfx::{self, ImageLease, Radii, Rect, Sampling, Scene},
};

/// Up to 49 MiB of detail tiles (256 px plus gutters, RGBA8) and a 9 MiB
/// overview.
const DETAIL_LIMIT: usize = 192;

/// Each image node owns its camera demand and resident textures. A cloned DOM
/// node can share a `Painted` instance but has a different viewport and wake.
#[derive(Default)]
pub(super) struct Rasters {
	nodes:    RefCell<HashMap<NodeId, Resident>>,
	inbox:    OnceCell<(flume::Sender<NodeId>, flume::Receiver<NodeId>)>,
	notified: Vec<NodeId>,
}

struct Resident {
	source:       Weak<Drawing>,
	current:      Rgba,
	options:      gfx::RenderOptions,
	grid:         Grid,
	client:       Client,
	base:         Overview,
	detail:       HashMap<Tile, Cached>,
	used:         u64,
	last_dest:    Rect,
	last_density: f32,
	shrinking:    bool,
	wanted:       bool,
	notified:     bool,
}

enum Overview {
	Pending,
	Ready(ImageLease),
	/// An allocation or render failed. Draw the original vector rather than
	/// retrying every paint or permanently hiding the image.
	Failed,
}

struct Cached {
	/// A failed detail tile keeps its ancestor and is not requested again.
	image: Option<ImageLease>,
	used:  u64,
}

impl Rasters {
	fn wake(&self, node: NodeId, frame: Wake) -> Wake {
		let tx = self.inbox.get_or_init(flume::unbounded).0.clone();
		Wake::new(move || {
			if tx.send(node).is_ok() {
				frame.wake();
			}
		})
	}

	pub(super) fn remove(&mut self, node: NodeId) {
		let nodes = self.nodes.get_mut();
		if !nodes.is_empty() {
			nodes.remove(&node);
		}
	}

	/// The node actually painted, but not necessarily an SVG (switching to a
	/// raster image, streaming reveal or empty content releases the old work).
	pub(super) fn painted(&self, node: NodeId, frame: u64) {
		let mut nodes = self.nodes.borrow_mut();
		if !nodes.is_empty()
			&& let Entry::Occupied(entry) = nodes.entry(node)
			&& entry.get().used != frame
		{
			entry.remove();
		}
	}

	/// A result dirtied the node but the build culled it. Keep cached pixels
	/// for its return without baking the rest of an invisible viewport.
	pub(super) fn finish(&mut self, frame: u64) {
		for id in self.notified.drain(..) {
			if let Some(view) = self.nodes.get_mut().get_mut(&id) {
				view.notified = false;
				if view.used != frame {
					view.pause();
				}
			}
		}
	}
}

/// Applies worker notifications before retained lists/fragment generations
/// are considered for reuse. Removing a node also drops its client; a late
/// notification for that generational node ID does nothing.
pub(super) fn poll(doc: &mut Document) {
	while let Some(id) = doc
		.paint
		.rasters
		.inbox
		.get()
		.and_then(|(_, rx)| rx.try_recv().ok())
	{
		if let Some(view) = doc.paint.rasters.nodes.get_mut().get_mut(&id)
			&& !view.notified
		{
			view.notified = true;
			doc.paint.rasters.notified.push(id);
			doc.mark_repaint(id);
		}
	}
}

impl Document {
	/// Pauses hidden viewers and repaints on return to republish camera demand.
	pub(crate) fn pause_rasters(&mut self) {
		let paused: SmallVec<[NodeId; 4]> = self
			.paint
			.rasters
			.nodes
			.get_mut()
			.iter_mut()
			.filter_map(|(&id, view)| view.pause().then_some(id))
			.collect();
		for id in paused {
			self.mark_repaint(id);
		}
	}
}

impl PaintCx<'_> {
	/// Composites a zoomable SVG into `dest`, clipped to the painter's viewport.
	///
	/// Returns `false` when a visible image has no overview yet, so a caller
	/// with a live vector preview can keep drawing it. Resident textures cover
	/// zooms while missing detail loads; a completed texture wakes the node.
	pub fn zoom_svg(
		&mut self,
		drawing: &Arc<Drawing>,
		current: Rgba,
		dest: Rect,
		viewport: Rect,
	) -> bool {
		let bounds = dest.intersect(&viewport);
		let visible = self.view.map_or(bounds, |v| v.intersect(&bounds));
		if let Some(list) = self.list {
			list.view.set(true);
		}
		let rasters = &self.doc.paint.rasters;
		let mut nodes = rasters.nodes.borrow_mut();
		if visible.is_empty() {
			if let Some(view) = nodes.get_mut(&self.node) {
				view.used = self.frame;
				view.pause();
			}
			return true;
		}
		let density = dest.w.max(dest.h) * self.scale;
		let options = self.renderer.raster_options();
		let entry = nodes.entry(self.node);
		let view = match entry {
			Entry::Occupied(e)
				if e.get().source.as_ptr() == Arc::as_ptr(drawing)
					&& e.get().current == current
					&& e.get().options == options
					&& e.get().client.same_device(self.gpu)
					&& !matches!(&e.get().base, Overview::Ready(lease) if !self.renderer.owns_image(lease)) =>
			{
				e.into_mut()
			},
			e => {
				let Some(grid) = Grid::new(dest, self.scale, self.gpu.device.caps().max_texture_size)
				else {
					return false;
				};
				let wake = rasters.wake(self.node, Wake::Later(self.doc.work_wake.clone()));
				e.insert_entry(Resident {
					source: Arc::downgrade(drawing),
					current,
					options,
					grid,
					client: Client::new(self.gpu, drawing, current, grid, options, wake),
					base: Overview::Pending,
					detail: HashMap::default(),
					used: self.frame,
					last_dest: dest,
					last_density: density,
					shrinking: false,
					wanted: false,
					notified: false,
				})
				.into_mut()
			},
		};
		view.used = self.frame;
		if view.last_dest != dest || density != view.last_density {
			view.shrinking = density < view.last_density;
			view.last_dest = dest;
			view.last_density = density;
		}
		let mut level = view.grid.level(dest, self.scale);
		while level > 0 && view.grid.tiles(level, dest, visible).len() > DETAIL_LIMIT {
			level -= 1;
		}
		view.receive(self.gpu, self.renderer, dest, visible, level);
		view.request(dest, visible, level);
		let base = match &view.base {
			Overview::Pending => return false,
			Overview::Failed => {
				drawing.draw(self.scene, dest, &Look { current, ..Look::default() });
				return true;
			},
			Overview::Ready(base) => base,
		};
		if level == 0 {
			self.scene.retain_image(base);
			self
				.scene
				.image(dest, Radii::ZERO, base.id(), 1.0, Sampling::Linear);
			return true;
		}
		if view.shrinking {
			// Use available finer tiles on the way back through a skipped level.
			let finest = view.detail.keys().map(|t| t.level).max().unwrap_or(level);
			while level < finest && view.grid.tiles(level + 1, dest, visible).len() <= DETAIL_LIMIT {
				level += 1;
			}
		}
		view.composite(self.scene, dest, bounds, visible, level);
		true
	}
}

impl Resident {
	fn pause(&mut self) -> bool {
		if std::mem::take(&mut self.wanted) {
			self.client.want(std::iter::empty());
			return true;
		}
		false
	}

	fn receive(
		&mut self,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		dest: Rect,
		visible: Rect,
		level: u8,
	) {
		let needed = |key| self.grid.placement(key, dest).intersects(&visible);
		for (key, prepared) in self.client.take_ready() {
			if key == Tile::BASE {
				self.base = prepared
					.and_then(|image| renderer.adopt_image(gpu, image))
					.map_or(Overview::Failed, Overview::Ready);
				continue;
			}
			// A completion can race the camera change that caused this paint.
			// Don't adopt a now-hidden tile or evict the current viewport for it.
			if level == 0 || !needed(key) {
				continue;
			}
			if self.detail.len() == DETAIL_LIMIT {
				let victim = self
					.detail
					.iter()
					.filter(|(tile, _)| tile.level != level || !needed(**tile))
					.min_by_key(|(_, entry)| entry.used);
				let Some((&key, _)) = victim else { continue };
				self.detail.remove(&key);
			}
			let image = prepared.and_then(|image| renderer.adopt_image(gpu, image));
			self.detail.insert(key, Cached { image, used: self.used });
		}
	}

	fn request(&mut self, dest: Rect, visible: Rect, level: u8) {
		let base = matches!(self.base, Overview::Pending).then_some((Tile::BASE, 0.0));
		if level == 0 || self.shrinking || matches!(self.base, Overview::Failed) {
			if self.wanted || base.is_some() {
				self.client.want(base.into_iter());
			}
			self.wanted = base.is_some();
			return;
		}
		let center = visible.center();
		let detail = self
			.grid
			.tiles(level, dest, visible)
			.filter(|tile| !self.detail.contains_key(tile))
			.map(|tile| {
				(
					tile,
					self
						.grid
						.placement(tile, dest)
						.center()
						.distance_squared(center),
				)
			});
		let mut missing = base.into_iter().chain(detail).peekable();
		let wanted = missing.peek().is_some();
		if self.wanted || wanted {
			self.client.want(missing);
		}
		self.wanted = wanted;
	}

	/// Select exactly one resolution per sample. Drawing detail over the
	/// overview instead would double the alpha of translucent pixels.
	fn composite(&mut self, scene: &mut Scene, dest: Rect, bounds: Rect, visible: Rect, level: u8) {
		let Self { grid, base: Overview::Ready(base), detail, used, .. } = self else {
			return;
		};
		if bounds != visible {
			// Retained scenes can scroll into view without repainting. Cover the
			// rest of the painter's viewport with the overview, not a blank area.
			let x = bounds.x;
			let w = bounds.w;
			for strip in [
				Rect::new(x, bounds.y, w, visible.y - bounds.y),
				Rect::new(x, visible.bottom(), w, bounds.bottom() - visible.bottom()),
				Rect::new(x, visible.y, visible.x - x, visible.h),
				Rect::new(visible.right(), visible.y, bounds.right() - visible.right(), visible.h),
			] {
				if !strip.is_empty() {
					patch(scene, strip, dest, base);
				}
			}
		}
		for tile in grid.tiles(level, dest, visible) {
			let area = grid.placement(tile, dest).intersect(&visible);
			let mut key = tile;
			let image: &ImageLease = loop {
				if key == Tile::BASE {
					break base;
				}
				if let Some(cached) = detail.get_mut(&key) {
					cached.used = *used;
					if let Some(image) = &cached.image {
						break image;
					}
				}
				key = key.parent().expect("detail tile has a parent");
			};
			patch(scene, area, grid.texture_rect(key, dest), image);
		}
	}
}

fn patch(scene: &mut Scene, area: Rect, texture: Rect, image: &ImageLease) {
	let uv = Rect::new(
		(area.x - texture.x) / texture.w,
		(area.y - texture.y) / texture.h,
		area.w / texture.w,
		area.h / texture.h,
	);
	scene.retain_image(image);
	scene.image_patch(area, image.id(), uv, Sampling::Linear);
}
