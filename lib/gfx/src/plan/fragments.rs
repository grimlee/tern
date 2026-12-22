//! Fragment reference analysis, slot packing and projected fragment tiles.

use smallvec::{SmallVec, smallvec};

use super::*;

/// One visible reference, in recording order. The size is that of the
/// recording actually referenced, not necessarily the version scheduled.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VisibleFragment {
	/// Canvas the reference draws.
	pub(crate) id:      FragmentId,
	/// Logical size of the referenced recording.
	pub(crate) size:    Size,
	/// Device density this reference asks for.
	pub(crate) scale:   f32,
	/// Bounds of the enclosing clips, in fragment-local px.
	pub(crate) visible: Rect,
	/// Reaches the parent canvas without resampling or filtering.
	#[cfg(windows)]
	pub(crate) lcd:     bool,
}

/// Exact bits of the effective opacity and transform of a layer.
pub(super) type LayerValues = (u32, [u32; 16]);

pub(super) fn layer_values((opacity, transform): (f32, &Mat4)) -> LayerValues {
	(opacity.to_bits(), transform.to_cols_array().map(f32::to_bits))
}

/// What a walk read besides the immutable scene and found.
#[derive(Debug, Default)]
pub(super) struct Walked {
	/// Layer commands that resolved slots, and the effective values they read.
	slots:           SmallVec<[(u32, LayerValues); 1]>,
	/// Reports in the original walk's order; no command lookup on a hit.
	pub(super) refs: SmallVec<[VisibleFragment; 4]>,
	/// A registered custom filter can compute bounds through app callbacks.
	uncacheable:     bool,
}

/// Bits of a walk's `bounds`, `base`, `device` and `max`.
pub(super) type RefParams = [u32; 7];

/// The immutable inputs of a walk and its result.
type Found = (RefParams, Rc<Walked>);

/// Last root walk and the last walk of each retained recording on the
/// scheduling thread. A weak reference keeps a scene's address from being
/// reused without keeping its recording (or its children) alive.
#[derive(Debug, Default)]
pub(super) struct Analyses {
	root:     Option<(u64, Found)>,
	by_scene: HashMap<usize, (Weak<Fragment>, Found)>,
	/// Number of entries at which to sweep dropped fragments next.
	sweep:    usize,
}

impl Analyses {
	/// What the last walk reported if the scene, parameters and every
	/// consulted slot still match. Unvisited subtrees can't affect a walk.
	pub(super) fn recall(
		&self,
		scene: &Scene,
		owner: Option<&Arc<Fragment>>,
		params: &RefParams,
		slots: &Slots,
	) -> Option<Rc<Walked>> {
		let (was, walked) = if let Some(fragment) = owner {
			&self.by_scene.get(&ptr::from_ref(&fragment.scene).addr())?.1
		} else {
			let (stamp, found) = self.root.as_ref()?;
			if *stamp != scene.stamp() {
				return None;
			}
			found
		};
		if was != params {
			return None;
		}
		let mut read = scene.reader();
		walked
			.slots
			.iter()
			.all(|(at, values)| {
				let (owner, Cmd::PushLayer(layer)) = read(*at as usize) else {
					unreachable!("slot reads index layer commands");
				};
				layer_values(slots.values(owner.data.layer(*layer))) == *values
			})
			.then(|| Rc::clone(walked))
	}

	/// Saves a walk of the actual scheduled recording, including a published
	/// replacement or a realization never named by a parent reference.
	pub(super) fn keep(
		&mut self,
		scene: &Scene,
		owner: Option<&Arc<Fragment>>,
		params: RefParams,
		walked: Walked,
	) {
		if walked.uncacheable {
			return;
		}
		let found = (params, Rc::new(walked));
		let Some(fragment) = owner else {
			self.root = Some((scene.stamp(), found));
			return;
		};
		let at = ptr::from_ref(&fragment.scene).addr();
		if let Some((_, old)) = self.by_scene.get_mut(&at) {
			*old = found;
			return;
		}
		if self.by_scene.len() >= self.sweep {
			self.by_scene.retain(|_, (pin, _)| pin.strong_count() > 0);
			self.sweep = (self.by_scene.len() * 2).max(16);
		}
		self.by_scene.insert(at, (Arc::downgrade(fragment), found));
	}
}

thread_local! {
	/// What [`fragment_refs`] found on this thread (the one scheduling
	/// fragment canvases).
	pub(super) static ANALYSED: RefCell<Analyses> = RefCell::new(Analyses::default());
}

#[cfg(test)]
thread_local! {
	/// Walks [`walk_refs`] made on this thread.
	pub(super) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`fragment_refs`] by walking only layers, clips and references up to the
/// last reference, recording the slot values read and each visible reference.
pub(super) fn walk_refs(
	scene: &Scene,
	structure: &[u32],
	bounds: Rect,
	base: f32,
	device: f32,
	max: f32,
	slots: &Slots,
	walked: &mut Walked,
	f: &mut dyn FnMut(VisibleFragment),
) {
	/// A surface of the walk: its density and where its visible rects start
	/// in the walk's stack of them (the first is the surface's own).
	struct Level {
		scale:      f32,
		clips:      usize,
		#[cfg(windows)]
		lcd_offset: Option<Vec2>,
	}
	#[cfg(test)]
	WALKS.set(WALKS.get() + 1);
	let mut levels: SmallVec<[Level; 8]> = smallvec![Level {
		scale: base,
		clips: 0,
		#[cfg(windows)]
		lcd_offset: Some(Vec2::ZERO),
	}];
	// The visible rect of every clip open on a surface being walked: the
	// last is the one around the next command.
	let mut clips: SmallVec<[Rect; 16]> = smallvec![bounds];
	// Depth of nested layers inside a skipped one.
	let mut skipped = 0_usize;
	let mut read = scene.reader();
	let mut refs = scene.fragment_commands().peekable();
	let mut structure = structure.iter().copied();
	while let Some(at) = structure.next() {
		let (scene, cmd) = read(at as usize);
		if skipped > 0 {
			match cmd {
				Cmd::PushLayer(_) => skipped += 1,
				Cmd::PopLayer => skipped -= 1,
				_ => {},
			}
			continue;
		}
		match cmd {
			Cmd::PushLayer(layer) => {
				// Only a layer indexed as a reference can draw a filter source.
				// A closed layer before the next reference needs no geometry.
				while refs.next_if(|&cmd| cmd < at).is_some() {}
				let source = refs.peek() == Some(&at);
				if !source
					&& let Some(next) = structure.clone().next()
					&& matches!(read(next as usize).1, Cmd::PopLayer)
				{
					structure.next();
					continue;
				}
				let layer = scene.data.layer(*layer);
				let (Some(level), Some(visible)) = (levels.last(), clips.last()) else {
					return;
				};
				let values = slots.values(layer);
				if layer.slot.is_some() {
					walked.slots.push((at, layer_values(values)));
				}
				walked.uncacheable |= layer
					.filters
					.iter()
					.any(|f| matches!(f, Filter::Custom { .. }));
				let mut report = |(fragment, placement): (&Arc<Fragment>, Rect), scale: f32| {
					let k = (placement.w / fragment.size.w).max(placement.h / fragment.size.h);
					if !k.is_finite() || k <= 0.0 {
						return;
					}
					// Nonlocal primitives may sample any of the image's texels.
					let seen = VisibleFragment {
						id:                  fragment.id,
						size:                fragment.size,
						scale:               scale * k,
						visible:             Rect::from_origin_size(Vec2::ZERO, fragment.size),
						#[cfg(windows)]
						lcd:                 false,
					};
					walked.refs.push(seen);
					f(seen);
				};
				// Backdrop graphs run in the parent's texel plane even when
				// the foreground uses another density or cannot show at all.
				if source
					&& values.0 > 0.0
					&& !layer.backdrop.is_empty()
					&& let Some((shape, _)) = layer.backdrop_coverage()
					&& !shape.is_empty()
				{
					let coverage = if layer.vibrancy.is_some() {
						shape
					} else {
						layer.clipped_backdrop_bounds(shape)
					};
					if !coverage.is_empty()
						&& project_bounds(values.1, &coverage)
							.is_none_or(|b| b.outset(1.0).intersects(visible))
					{
						let scale = level.scale * transform_scale(values.1, &shape);
						for source in layer.backdrop.iter().flat_map(Filter::contents) {
							report(source, scale);
						}
					}
				}
				let Some(g) = layer_geometry(
					layer,
					values.1,
					values,
					visible,
					(level.scale, Vec2::ZERO),
					device,
					max,
				) else {
					skipped = 1;
					continue;
				};
				let rect = expand(g.need, g.full, max);
				let origin = g.origin_of(rect);
				let mut clip =
					Rect::from_origin_size(origin, Size::new(rect[2] as f32, rect[3] as f32) / g.scale);
				if let Some((r, _)) = &layer.clip {
					clip = clip.intersect(r);
				}
				if let Some(shape) = &layer.shape {
					clip = clip.intersect(&shape.bounds());
				}
				if source {
					for source in layer.filters.iter().flat_map(Filter::contents) {
						report(source, g.scale);
					}
				}
				#[cfg(windows)]
				let lcd_offset = level.lcd_offset.and_then(|origin| {
					let (sx, sy, x, y) = axis_aligned(values.1)?;
					(sx == 1.0
						&& sy == 1.0
						&& values.0 == 1.0
						&& g.scale == level.scale
						&& layer.raster_offset.is_none()
						&& layer.mask.is_none()
						&& layer.blend == BlendMode::Normal
						&& layer.filters.is_empty()
						&& !layer.reads_backdrop())
					.then(|| origin + Vec2::new(x, y))
				});
				levels.push(Level {
					scale: g.scale,
					clips: clips.len(),
					#[cfg(windows)]
					lcd_offset,
				});
				clips.push(clip);
			},
			Cmd::PopLayer => {
				if levels.len() > 1
					&& let Some(level) = levels.pop()
				{
					clips.truncate(level.clips);
				}
			},
			Cmd::PushClip(rect, _) => {
				if let Some(visible) = clips.last() {
					let clip = visible.intersect(rect);
					clips.push(clip);
				}
			},
			// Curved clips keep what is visible (a superset).
			Cmd::PushPathClip { .. } => {
				if let Some(&visible) = clips.last() {
					clips.push(visible);
				}
			},
			Cmd::PopClip => {
				if levels
					.last()
					.is_some_and(|level| clips.len() > level.clips + 1)
				{
					clips.pop();
				}
			},
			Cmd::Fragment { rect, fragment } => {
				let fragment = scene.data.fragment(*fragment);
				let (Some(level), Some(visible)) = (levels.last(), clips.last()) else {
					return;
				};
				let (w, h) = (fragment.size.w, fragment.size.h);
				let k = (rect.w / w).abs().max((rect.h / h).abs());
				if k.is_finite() && k > 0.0 && fragment_shows(rect, visible) {
					let seen = VisibleFragment {
						id:                  fragment.id,
						size:                fragment.size,
						scale:               level.scale * k,
						visible:             local_visible(rect, fragment.size, visible),
						#[cfg(windows)]
						lcd:                 rect.size() == fragment.size
							&& level.scale == device
							&& level.lcd_offset.is_some_and(|offset| {
								let at = (rect.origin() + offset) * device;
								(at - at.round()).abs().max_element() < 1e-3
							}),
					};
					walked.refs.push(seen);
					f(seen);
				}
			},
			_ => {},
		}
	}
}

/// Whether a fragment drawn over `rect` meets the `visible` rect around it.
pub(super) fn fragment_shows(rect: &Rect, visible: &Rect) -> bool {
	!rect.is_empty() && rect.intersects(visible)
}

/// The `visible` rect around a fragment of `size` drawn over `rect` (not
/// empty), in the fragment's local px.
pub(super) fn local_visible(rect: &Rect, size: crate::Size, visible: &Rect) -> Rect {
	let (sx, sy) = (size.w / rect.w, size.h / rect.h);
	let x = [(visible.x - rect.x) * sx, (visible.right() - rect.x) * sx];
	let y = [(visible.y - rect.y) * sy, (visible.bottom() - rect.y) * sy];
	Rect::new(x[0].min(x[1]), y[0].min(y[1]), (x[1] - x[0]).abs(), (y[1] - y[0]).abs())
}

/// Points the last op at `to` when it is a filter pass writing `from` (so a
/// result lands in its cache entry without a copy); false otherwise.
pub(super) fn retarget_last(ops: &mut [Op], from: Tex, to: Tex) -> bool {
	if let Some(
		Op::Filter { target, .. }
		| Op::Graph { target, .. }
		| Op::Extract { target, .. }
		| Op::Glass { target, .. },
	) = ops.last_mut()
		&& *target == from
	{
		*target = to;
		return true;
	}
	false
}

/// Slot alignment and guard band (texels) of a backdrop atlas filtered by
/// `filters` at `scale`: slots start on multiples of the blurs' deepest
/// downsampling factor, so every level's texel grid is the one a lone
/// region gets, and keep [`SLOT_GUARD`] texels of that level around them.
pub(super) fn slot_spacing(filters: &[Filter], scale: f32) -> (u32, u32) {
	let mut align = 1_u32;
	for f in filters {
		let sigma = match f {
			Filter::Blur(s) => *s,
			Filter::Displacement { pre_blur, .. } => *pre_blur,
			Filter::Glass(glass) => glass.sigma(),
			_ => continue,
		};
		// The halvings `Canvas::blur` does (it stops at sigma 4).
		let mut s = sigma * scale;
		let mut factor = 1_u32;
		while s > 4.0 && factor < 4096 {
			s *= 0.5;
			factor *= 2;
		}
		align = align.max(factor);
	}
	(align, SLOT_GUARD * align)
}

/// Shelf-packs `cells` (`[w, h]`, multiples of a common alignment), tallest
/// first, into rows about as wide as the atlas ends up tall. Returns each
/// cell's origin and the used extent.
pub(super) fn pack(cells: &[[u32; 2]], max: u32) -> (Vec<[u32; 2]>, [u32; 2]) {
	let area: u64 = cells
		.iter()
		.map(|c| u64::from(c[0]) * u64::from(c[1]))
		.sum();
	let widest = cells.iter().map(|c| c[0]).max().unwrap_or(1);
	let side = ((area as f64 * 1.2).sqrt().ceil() as u32).div_ceil(128) * 128;
	let width = side.max(widest).min(max);
	let mut order: Vec<usize> = (0..cells.len()).collect();
	order.sort_by_key(|&i| std::cmp::Reverse(cells[i][1]));
	let mut at = vec![[0, 0]; cells.len()];
	let (mut x, mut y, mut row, mut used) = (0, 0, 0, 0);
	for i in order {
		let [w, h] = cells[i];
		if x > 0 && x + w > width {
			y += row;
			x = 0;
			row = 0;
		}
		at[i] = [x, y];
		x += w;
		row = row.max(h);
		used = used.max(x);
	}
	(at, [used, y + row])
}

/// Texel rect `r` moved by `by` texels.
pub(super) const fn shift(r: [i64; 4], by: [i64; 2]) -> [i64; 4] {
	[r[0] + by[0], r[1] + by[1], r[2], r[3]]
}

/// Whether texel rect `outer` covers `inner`.
pub(super) const fn contains(outer: [i64; 4], inner: [i64; 4]) -> bool {
	let (outer_right, outer_bottom) = (outer[0] + outer[2], outer[1] + outer[3]);
	let (inner_right, inner_bottom) = (inner[0] + inner[2], inner[1] + inner[3]);
	outer[0] <= inner[0]
		&& outer[1] <= inner[1]
		&& outer_right >= inner_right
		&& outer_bottom >= inner_bottom
}

/// Bounds of `r` (local) mapped through `m` into parent px; `None` when a
/// corner falls behind the eye.
pub(super) fn project_bounds(m: &Mat4, r: &Rect) -> Option<Rect> {
	// Most composites only move or scale along the axes: two corners decide.
	if let Some((sx, sy, tx, ty)) = axis_aligned(m) {
		let (x0, x1) = (r.x * sx + tx, r.right() * sx + tx);
		let (y0, y1) = (r.y * sy + ty, r.bottom() * sy + ty);
		return Some(Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()));
	}
	let mut out: Option<Rect> = None;
	for c in r.corners() {
		let h = *m * c.extend(0.0).extend(1.0);
		if h.w <= 1e-6 {
			return None;
		}
		let p = Rect::from_origin_size(h.project().truncate(), Size::ZERO);
		out = Some(out.map_or(p, |o| o.union(&p)));
	}
	out
}

/// Fragment damage items keep their previous projection when only what the
/// child shows changed. A new transform, raster window, filter reach or
/// fallback surface bounds gets its own projection.
#[derive(Debug, Default)]
pub struct FragmentTiles {
	pub(super) frame:     u64,
	pub(super) bounds:    HashMap<TileProjection, ProjectedTiles>,
	#[cfg(test)]
	pub(super) projected: usize,
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct TileProjection {
	pub(super) matrix:   [u32; 16],
	pub(super) origin:   [u32; 2],
	pub(super) src:      [u32; 4],
	pub(super) fallback: [u32; 4],
	pub(super) scale:    u32,
	pub(super) spread:   u32,
	pub(super) columns:  u32,
	pub(super) count:    usize,
}

#[derive(Debug)]
pub(super) struct ProjectedTiles {
	pub(super) used:  u64,
	pub(super) rects: Box<[Option<Rect>]>,
}

pub(super) fn project_fragment_tile(
	matrix: &Mat4,
	origin: Vec2,
	src: Rect,
	fallback: Rect,
	(tile, spread, columns): (f32, f32, u32),
	i: usize,
) -> Option<Rect> {
	let (x, y) = ((i as u32 % columns) as f32, (i as u32 / columns) as f32);
	let local = Rect::from_origin_size(origin + Vec2::new(x, y) * tile, Size::new(tile, tile))
		.outset(spread)
		.intersect(&src);
	(!local.is_empty()).then(|| project_bounds(matrix, &local).unwrap_or(fallback))
}

impl FragmentTiles {
	pub(super) fn items(
		&mut self,
		frame: u64,
		matrix: &Mat4,
		origin: Vec2,
		src: Rect,
		fallback: Rect,
		(scale, spread, columns): (f32, f32, u32),
		hashes: &[u64],
	) -> impl Iterator<Item = (usize, Rect, u64)> {
		if self.frame != frame {
			let before = std::mem::replace(&mut self.frame, frame);
			self.bounds.retain(|_, p| p.used == before);
		}
		let key = TileProjection {
			matrix: matrix.to_cols_array().map(f32::to_bits),
			origin: origin.to_array().map(f32::to_bits),
			src: src.to_array().map(f32::to_bits),
			fallback: fallback.to_array().map(f32::to_bits),
			scale: scale.to_bits(),
			spread: spread.to_bits(),
			columns,
			count: hashes.len(),
		};
		let tiles = self.bounds.entry(key).or_insert_with(|| {
			#[cfg(test)]
			{
				self.projected += hashes.len();
			}
			let t = crate::damage::TILE as f32 / scale;
			let rects = (0..hashes.len())
				.map(|i| project_fragment_tile(matrix, origin, src, fallback, (t, spread, columns), i))
				.collect();
			ProjectedTiles { used: frame, rects }
		});
		tiles.used = frame;
		tiles
			.rects
			.iter()
			.zip(hashes.iter().copied())
			.enumerate()
			.filter_map(|(i, (bounds, hash))| bounds.map(|r| (i, r, hash)))
	}
}

/// Tag of a registered paint kind's record (`Self::push_paint`): `[tag,
/// kind, origin.xy]`, its data rows after it. No built-in paint record
/// starts with a negative tag.
pub(super) const CUSTOM_PAINT: f32 = -1.0;

/// Conservative spatial sampling margin in local px. Filters with an output
/// target ([`crate::Spatial::target`]) also require the union of the source
/// and target rectangles (not a scalar margin).
pub fn filter_margin(filters: &[Filter]) -> f32 {
	filters
		.iter()
		.map(|f| match f {
			Filter::Blur(s) => 3.0 * s.max(0.0),
			Filter::DropShadow { offset, sigma, .. } => {
				3.0 * sigma.max(0.0) + offset[0].abs().max(offset[1].abs())
			},
			Filter::Displacement { scale, pre_blur, .. } => {
				3.0 * pre_blur.max(0.0) + scale.iter().fold(0.0_f32, |m, s| m.max(s.abs())) * 0.5
			},
			Filter::Custom { kind, params, .. } => kind.margin(params).max(0.0),
			Filter::Glass(glass) => glass.margin(),
			Filter::Graph(_)
			| Filter::ColorMatrix(_)
			| Filter::LuminanceToAlpha
			| Filter::Saturate(_)
			| Filter::Brightness(_)
			| Filter::Opacity(_) => 0.0,
		})
		.sum()
}
