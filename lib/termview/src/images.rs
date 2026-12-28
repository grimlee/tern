//! Kitty graphics on the grid: the screen's placements
//! ([`stencil_term::Screen::layers`]) as [`Picture`]s the cell painter draws,
//! their pixels uploaded once per image frame.

use std::sync::Arc;

use stencil_hash::HashMap;
use stencil_term::{CellSize, PlacementView};
use stencil_ui::{
	Document, ImageKey, NodeId,
	color::{PremulRgba8, Rgba8},
	gfx::{self, ImageData, ImageFormat},
};

use crate::Metrics;

/// One placement as painted: the whole image stretched over `rect` and
/// clipped to `clip`, the placement's source rectangle on screen (px from
/// the cells' origin).
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
	/// The uploaded pixels.
	pub key:   ImageKey,
	/// Where the whole image lands.
	pub rect:  gfx::Rect,
	/// The part of it shown.
	pub clip:  gfx::Rect,
	/// What it is drawn between.
	pub layer: Layer,
}

/// Where a placement's z-index stacks it among the cells, as kitty does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
	/// Under the cells' backgrounds (a z-index below `i32::MIN / 2`).
	UnderCells,
	/// Over the cells' backgrounds, under their text (any other negative
	/// z-index, a Unicode placeholder's included).
	UnderText,
	/// Over the text.
	OverText,
}

impl Layer {
	const fn of(z_index: i32) -> Self {
		if z_index < i32::MIN / 2 {
			Self::UnderCells
		} else if z_index < 0 {
			Self::UnderText
		} else {
			Self::OverText
		}
	}
}

/// One image frame on the GPU.
struct Upload {
	/// The frame's pixels; held so the allocation's address stays unique
	/// while uploaded.
	_pixels: Arc<Vec<u8>>,
	/// Its upload.
	key:     ImageKey,
}

/// The uploads of the image frames a grid shows, keyed by
/// `(image_internal_id, Arc::as_ptr(&pixels).addr())`.
#[derive(Default)]
pub struct Uploads(HashMap<(u64, usize), Upload>);

impl Uploads {
	/// The pictures for `layers` on cells of `m` (the screen counts in
	/// `cell` pixels), row `r` drawn `tops[r]` px down. Uploads frames not
	/// shown before and releases the ones no longer shown.
	pub fn pictures(
		&mut self,
		doc: &mut Document,
		owner: NodeId,
		layers: &[PlacementView],
		cell: CellSize,
		m: Metrics,
		tops: &[f32],
	) -> Vec<Picture> {
		if layers.is_empty() && self.0.is_empty() {
			return Vec::new();
		}
		let _span = tracing::trace_span!("grid_images", count = layers.len()).entered();
		let mut kept: HashMap<(u64, usize), Upload> = HashMap::default();
		kept.reserve(layers.len());
		let mut pictures = Vec::with_capacity(layers.len());
		for view in layers {
			if view.image_width == 0
				|| view.image_height == 0
				|| view.src_width <= 0.0
				|| view.src_height <= 0.0
			{
				continue;
			}
			let id = (view.image_internal_id, Arc::as_ptr(&view.pixels).addr());
			let key = if let Some(entry) = kept.get(&id) {
				entry.key
			} else if let Some(entry) = self.0.remove(&id) {
				let key = entry.key;
				kept.insert(id, entry);
				key
			} else {
				let key = upload(doc, owner, view);
				kept.insert(id, Upload { _pixels: Arc::clone(&view.pixels), key });
				key
			};
			pictures.push(picture(view, key, cell, m, tops));
		}
		let evicted = self.0.len();
		if evicted != 0 {
			tracing::debug!(count = evicted, "terminal image uploads evicted");
			for (_, old) in self.0.drain() {
				doc.release_image_for(owner, old.key);
			}
		}
		self.0 = kept;
		pictures
	}
}

/// Uploads the current frame of `view`'s image, premultiplied.
fn upload(doc: &mut Document, owner: NodeId, view: &PlacementView) -> ImageKey {
	let _span = tracing::debug_span!("grid_image_upload", bytes = view.pixels.len()).entered();
	tracing::debug!(
		id = view.image_internal_id,
		bytes = view.pixels.len(),
		width = view.image_width,
		height = view.image_height,
		"uploading terminal image"
	);
	let pixels: Vec<PremulRgba8> = view
		.pixels
		.as_chunks::<4>()
		.0
		.iter()
		.map(|&p| Rgba8(p).premultiply())
		.collect();
	doc.add_image_for(owner, ImageData {
		width:  view.image_width,
		height: view.image_height,
		format: ImageFormat::Rgba8Premul,
		bytes:  bytemuck::cast_vec(pixels),
	})
}

/// Where `view` paints: its kitty geometry in screen pixels scaled to the
/// measured cell, its rows placed by the rows' tops.
fn picture(
	view: &PlacementView,
	key: ImageKey,
	cell: CellSize,
	m: Metrics,
	tops: &[f32],
) -> Picture {
	#[expect(clippy::cast_precision_loss, reason = "cell sizes are small pixel counts")]
	let (sx, sy) = (m.w / cell.width.max(1) as f32, m.h / cell.height.max(1) as f32);
	let rect = view.dest_rect(cell);
	let (left, top, right, bottom) = (rect.x, rect.y, rect.right(), rect.bottom());
	// The first row's top as laid out; rows above the viewport extend the
	// first shown row's spacing upward.
	#[expect(clippy::cast_precision_loss, reason = "a row index near the viewport")]
	let row_top = usize::try_from(view.row)
		.ok()
		.and_then(|r| tops.get(r).copied())
		.unwrap_or_else(|| tops.first().copied().unwrap_or(0.0) + view.row as f32 * m.h);
	#[expect(clippy::cast_precision_loss, reason = "a row index near the viewport")]
	let y0 = row_top - view.row as f32 * m.h;
	let clip = gfx::Rect::new(left * sx, y0 + top * sy, (right - left) * sx, (bottom - top) * sy);
	// Scale from source pixels to the clip, applied to the whole image.
	let (kx, ky) = (clip.w / view.src_width, clip.h / view.src_height);
	#[expect(clippy::cast_precision_loss, reason = "image sizes are capped at 10 000 px")]
	let rect = gfx::Rect::new(
		clip.x - view.src_x * kx,
		clip.y - view.src_y * ky,
		view.image_width as f32 * kx,
		view.image_height as f32 * ky,
	);
	Picture { key, rect, clip, layer: Layer::of(view.z_index) }
}
