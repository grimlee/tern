//! CSS `url()` images cached by source: SVG drawing operations stay vector,
//! while raster formats upload once. The document decodes text-free `data:`
//! SVG itself; its [`UrlLoader`] receives other images with the document's
//! fonts so decoding and typesetting can run off the UI thread. Without a
//! loader, the document also decodes bounded `data:` rasters.

use std::rc::Rc;

use smallvec::SmallVec;
use stencil_encoding::data_url::DataUrl;
use stencil_hash::HashMap;
use stencil_media::{Look, Svg, SvgFonts};

use crate::{Document, NodeId, gfx, text as txt};

/// Builds without use after which an unsubscribed image is released.
const MAX_AGE: u64 = 600;

/// Largest image side and pixel count decoded for a `url()`.
const LIMITS: ImageLimits = ImageLimits { side: 4096, pixels: 16_777_216 };

/// The URL a host leaves in place of one it refused to resolve (CSS's
/// invalid URL): loads nothing, and the host already said why.
const INVALID_URL: &str = "about:invalid";

/// The largest raster a [`UrlLoader`] decodes for a `url()` image; a larger
/// one is [`UrlResource::Failed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
	/// The longest allowed width or height, in px.
	pub side:   u32,
	/// The most pixels (`width × height`) allowed.
	pub pixels: u64,
}

/// Loads the `url()` images a document does not decode itself.
///
/// Those are backgrounds, masks and filter textures other than text-free
/// `data:` SVG (a `data:` SVG with `<text>` comes here for typesetting).
/// Installed by the host with
/// [`Document::set_url_loader`] (`stencil-ui-loaders`' `FileLoader` reads
/// local files). Called on the paint path: a load that takes time answers
/// [`UrlResource::Pending`] and finishes off the UI thread.
pub trait UrlLoader: 'static {
	/// Loads the trimmed `url` within `limits`, typesetting SVG text with
	/// `fonts` via [`Svg::parse`] off the UI thread. Cache hits
	/// never reach the loader. After [`UrlResource::Pending`], the URL is
	/// requested again once [`Self::poll`] reports it.
	fn load(&self, url: &str, limits: ImageLimits, fonts: &SvgFonts) -> UrlResource;

	/// Reports each URL whose pending load finished since the last call to
	/// `loaded`; the next [`Self::load`] of it returns the result. Called
	/// before every scene build while a load is pending (the document asks
	/// for frames until then), never otherwise.
	fn poll(&self, loaded: &mut dyn FnMut(&str));
}

/// What a [`UrlLoader`] has for a URL.
pub enum UrlResource {
	/// A drawing, kept as vector operations.
	Svg(Svg),
	/// Pixels to upload, its CSS size its pixel size.
	Bitmap(gfx::ImageData),
	/// Still loading: the URL draws nothing until [`UrlLoader::poll`] reports
	/// it.
	Pending,
	/// It does not load (missing, unreadable, too large, not an image); the
	/// loader logged why. Cached: it is not asked for again.
	Failed,
}

/// A URL's retained drawing or leased raster upload.
#[derive(Clone)]
pub enum UrlImage {
	/// Scale-independent drawing operations.
	Vector(Svg),
	/// Uploaded pixels and intrinsic dimensions.
	Raster { image: gfx::ImageLease, size: gfx::Size },
}

impl UrlImage {
	/// Intrinsic dimensions in CSS pixels.
	pub fn size(&self) -> gfx::Size {
		match self {
			Self::Vector(svg) => svg.size(),
			Self::Raster { size, .. } => *size,
		}
	}

	/// Draws the source into `rect`, retaining any sampled upload.
	pub fn draw(&self, scene: &mut gfx::Scene, rect: gfx::Rect, sampling: gfx::Sampling) {
		match self {
			Self::Vector(svg) => svg.drawing().draw(scene, rect, &Look::default()),
			Self::Raster { image, .. } => {
				scene.retain_image(image);
				scene.image(rect, gfx::Radii::ZERO, image.id(), 1.0, sampling);
			},
		}
	}
}

/// Where a cached URL stands.
enum State {
	/// Decoded, or `None` for a failure, so unreadable sources warn once.
	Loaded(Option<UrlImage>),
	/// The loader is still at it; the nodes that painted it since then
	/// repaint when it lands ([`Document::url_loaded`]).
	Pending(SmallVec<[NodeId; 2]>),
}

/// A cached URL.
struct Entry {
	state:        State,
	used:         u64,
	vector_tiles: Vec<([u32; 2], gfx::ImageLease)>,
}

/// Source cache independent of device scale or destination dimensions.
#[derive(Default)]
pub struct UrlCache {
	entries: HashMap<String, Entry>,
	/// The host's loader for everything but text-free `data:` SVG.
	loader:  Option<Rc<dyn UrlLoader>>,
	/// How many entries are [`State::Pending`].
	pending: usize,
}

impl UrlCache {
	/// Reads a loaded image for geometry and hit testing without initiating
	/// decoding or a raster upload.
	pub(super) fn cached(&self, url: &str) -> Option<UrlImage> {
		match &self.entries.get(url.trim())?.state {
			State::Loaded(image) => image.clone(),
			State::Pending(_) => None,
		}
	}

	/// The image at `url`: loaded on first use, then `None` while pending
	/// or on failure. Pass a `waiter` only for consumers that don't already
	/// subscribe through the document's resource index.
	pub fn get(
		&mut self,
		url: &str,
		waiter: Option<NodeId>,
		fonts: &mut txt::FontSystem,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		frame: u64,
	) -> Option<UrlImage> {
		let url = url.trim();
		if let Some(entry) = self.entries.get_mut(url) {
			entry.used = frame;
			return match &mut entry.state {
				State::Loaded(image) => image.clone(),
				State::Pending(waiting) => {
					if let Some(node) = waiter
						&& !waiting.contains(&node)
					{
						waiting.push(node);
					}
					None
				},
			};
		}
		let state = match self.load(url, fonts) {
			UrlResource::Svg(svg) => State::Loaded(Some(UrlImage::Vector(svg))),
			UrlResource::Bitmap(data) => {
				let size = gfx::Size::new(data.width as f32, data.height as f32);
				let image = renderer.upload_mipmapped_image(gpu, &data);
				State::Loaded(Some(UrlImage::Raster {
					image: renderer.retire_image_on_drop(image),
					size,
				}))
			},
			UrlResource::Pending => {
				self.pending += 1;
				State::Pending(waiter.into_iter().collect())
			},
			UrlResource::Failed => {
				if url != INVALID_URL {
					tracing::warn!(url = url.get(..120).unwrap_or(url), "cannot load CSS image url()");
				}
				State::Loaded(None)
			},
		};
		let image = match &state {
			State::Loaded(image) => image.clone(),
			State::Pending(_) => None,
		};
		self
			.entries
			.insert(url.to_owned(), Entry { state, used: frame, vector_tiles: Vec::new() });
		image
	}

	/// A GPU-only render of one vector tile. Adjacent repeated backgrounds
	/// of the same size share it, and recorded scenes retain it after eviction.
	pub(super) fn vector_tile(
		&mut self,
		url: &str,
		size: gfx::Size,
		scale: f32,
		fonts: &mut txt::FontSystem,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
	) -> Option<gfx::ImageLease> {
		let entry = self.entries.get_mut(url.trim())?;
		let State::Loaded(Some(UrlImage::Vector(svg))) = &entry.state else {
			return None;
		};
		// Even if one tile axis is offscreen and enormous, keep this small
		// auxiliary raster bounded. The tile is stretched back to its CSS size.
		let limit = gpu.device.caps().max_texture_size.min(2048);
		let dims = [size.w, size.h].map(|d| ((d * scale).ceil() as u32).clamp(1, limit));
		if let Some(i) = entry
			.vector_tiles
			.iter()
			.position(|(size, _)| *size == dims)
		{
			let tile = entry.vector_tiles.remove(i);
			let image = tile.1.clone();
			entry.vector_tiles.push(tile);
			return Some(image);
		}
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let [w, h] = dims;
		let rect = gfx::Rect::new(0.0, 0.0, w as f32, h as f32);
		svg.drawing().draw(&mut scene, rect, &Look::default());
		let id = renderer.render_to_texture(
			gpu,
			&scene,
			fonts,
			w,
			h,
			1.0,
			stencil_color::Rgba::TRANSPARENT,
		);
		renderer.image_version(id)?;
		let image = renderer.retire_image_on_drop(id);
		if entry.vector_tiles.len() == 4 {
			entry.vector_tiles.remove(0);
		}
		entry.vector_tiles.push((dims, image.clone()));
		Some(image)
	}

	/// Text-free `data:` SVG decodes here; other URLs use the loader and
	/// document fonts when available. Without a loader, decode only embedded
	/// images, with the same raster limits as embedded images in static SVG.
	fn load(&self, url: &str, fonts: &mut txt::FontSystem) -> UrlResource {
		if url == INVALID_URL {
			return UrlResource::Failed;
		}
		if let Some(data) = DataUrl::parse(url) {
			let media_type = data.media_type();
			if stencil_filetype::FileType::from_mime(media_type)
				== Some(stencil_filetype::FileType::Svg)
			{
				let Ok(markup) = data.decode() else {
					return UrlResource::Failed;
				};
				if self.loader.is_none() || !SvgFonts::needs_fonts(&markup) {
					return parse_svg(&markup, &SvgFonts::of(fonts));
				}
			} else if self.loader.is_none() && stencil_filetype::mime::is_family(media_type, "image") {
				let Some(pixels) = data
					.decode()
					.ok()
					.and_then(|bytes| stencil_media::codec().decode(&bytes))
				else {
					return UrlResource::Failed;
				};
				return UrlResource::Bitmap(gfx::ImageData {
					width:  pixels.width,
					height: pixels.height,
					format: gfx::ImageFormat::Rgba8Premul,
					bytes:  bytemuck::cast_vec(pixels.data),
				});
			}
		}
		if let Some(loader) = &self.loader {
			loader.load(url, LIMITS, &SvgFonts::of(fonts))
		} else {
			tracing::debug!("no URL loader installed: only embedded data: images load");
			UrlResource::Failed
		}
	}

	/// Releases idle sources unless a recording still subscribes to them.
	pub fn evict(&mut self, frame: u64, subscribed: impl Fn(&str) -> bool) {
		let pending = &mut self.pending;
		self.entries.retain(|url, entry| {
			if entry.used + MAX_AGE >= frame {
				return true;
			}
			// A retained recording can keep using a URL without calling `get`.
			// Let failed loads age out so a later repaint can retry them.
			if !matches!(entry.state, State::Loaded(None)) && subscribed(url) {
				return true;
			}
			if matches!(entry.state, State::Pending(_)) {
				*pending -= 1;
			}
			false
		});
	}

	/// Whether a load is pending: the document keeps asking for frames.
	pub(super) const fn waiting(&self) -> bool {
		self.pending > 0
	}

	/// Drops `url`'s entry; the nodes that waited on it, if it was pending.
	fn forget(&mut self, url: &str) -> SmallVec<[NodeId; 2]> {
		match self.entries.remove(url).map(|entry| entry.state) {
			Some(State::Pending(waiting)) => {
				self.pending -= 1;
				waiting
			},
			_ => SmallVec::new(),
		}
	}
}

/// Hands the loads that finished to the document before a build: one
/// dynamic call per build while any is pending, nothing otherwise.
pub(super) fn poll(doc: &mut Document) {
	let urls = &doc.paint.caches.urls;
	let Some(loader) = urls
		.loader
		.as_ref()
		.filter(|_| urls.waiting())
		.map(Rc::clone)
	else {
		return;
	};
	loader.poll(&mut |url| doc.url_loaded(url));
}

impl Document {
	/// Installs the loader of CSS and SVG images except text-free `data:` SVG
	/// (which the document decodes itself). Without a loader, the document
	/// decodes embedded `data:` images only. Install it before the first
	/// paint: URLs already cached keep what they loaded as.
	pub fn set_url_loader(&mut self, loader: Rc<dyn UrlLoader>) {
		self.paint.caches.urls.loader = Some(loader);
	}

	/// The resource at `url` is ready (a [`UrlResource::Pending`] load
	/// finished) or changed: drops its cache entry and repaints subscribers
	/// and pending consumers so they ask the loader again. Called by
	/// [`UrlLoader::poll`]'s callback, or by hosts that learn of it otherwise.
	pub fn url_loaded(&mut self, url: &str) {
		// An already loaded URL may have no waiting nodes or even an image
		// handle (for vector content), so a chunk cannot track it by version.
		self.paint.lists.get_mut().clear();
		let url = url.trim();
		let waiting = self.paint.caches.urls.forget(url);
		// Subscriptions outlive cache entries, so a source change still
		// invalidates recordings even after an earlier failed load ages out.
		self.repaint_resource_url(url);
		for node in waiting {
			if self.nodes.contains_key(node) {
				self.mark_repaint(node);
			}
		}
		self.paint.dirty = true;
	}
}

/// SVG markup as a drawing in the document's fonts (`Failed` on parse errors).
fn parse_svg(markup: &[u8], fonts: &SvgFonts) -> UrlResource {
	let _span = tracing::debug_span!("svg_parse", bytes = markup.len()).entered();
	match Svg::parse(markup, Some(fonts)) {
		Ok(svg) => UrlResource::Svg(svg),
		Err(error) => {
			tracing::debug!(bytes = markup.len(), %error, "cannot parse a data: SVG image");
			UrlResource::Failed
		},
	}
}

/// The bytes of an image data URL (`data:image/…[;base64],…`): `None` for
/// another URL or undecodable base64. For [`UrlLoader`]s that decode
/// `data:` rasters and SVG as the document decodes text-free `data:` SVG.
pub fn decode_image_url(url: &str) -> Option<Vec<u8>> {
	let data = DataUrl::parse(url)?;
	if !stencil_filetype::mime::is_family(data.media_type(), "image") {
		return None;
	}
	Some(data.decode().ok()?.into_owned())
}

#[cfg(test)]
mod tests {
	use std::cell::{Cell, RefCell};

	use smallvec::smallvec;

	use super::*;

	/// A loader that answers `Pending` until [`Self::finish`], then a 2×1
	/// raster.
	#[derive(Default)]
	struct Later {
		loads:    Cell<u32>,
		finished: RefCell<Vec<String>>,
		done:     Cell<bool>,
	}

	impl Later {
		fn finish(&self, url: &str) {
			self.done.set(true);
			self.finished.borrow_mut().push(url.to_owned());
		}
	}

	impl UrlLoader for Later {
		fn load(&self, _url: &str, _limits: ImageLimits, _fonts: &SvgFonts) -> UrlResource {
			self.loads.set(self.loads.get() + 1);
			if !self.done.get() {
				return UrlResource::Pending;
			}
			UrlResource::Bitmap(gfx::ImageData {
				width:  2,
				height: 1,
				format: gfx::ImageFormat::Rgba8Premul,
				bytes:  vec![255; 8],
			})
		}

		fn poll(&self, loaded: &mut dyn FnMut(&str)) {
			for url in self.finished.take() {
				loaded(&url);
			}
		}
	}

	#[test]
	fn embedded_svg_decodes_without_a_loader_but_file_urls_need_one() {
		let svg = "DaTa:IMAGE/SVG+XML;charset=utf-8,%3Csvg xmlns='http://www.w3.org/2000/svg' \
		           width='16' height='8'/%3E";
		let mut fonts = txt::FontSystem::new();
		let cache = UrlCache::default();
		let UrlResource::Svg(drawing) = cache.load(svg, &mut fonts) else {
			panic!("a data: SVG stays vector");
		};
		assert_eq!(drawing.size(), gfx::Size::new(16.0, 8.0));
		assert!(matches!(cache.load("data:image/svg+xml,<nope", &mut fonts), UrlResource::Failed));
		assert!(matches!(cache.load("data:image/png;base64,AAAA", &mut fonts), UrlResource::Failed));
		assert!(matches!(cache.load("/tmp/a.svg", &mut fonts), UrlResource::Failed));
		assert!(matches!(cache.load(INVALID_URL, &mut fonts), UrlResource::Failed));
	}

	#[test]
	fn data_svg_with_text_goes_to_the_loader() {
		let plain =
			"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='16' height='8'/%3E";
		let text = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='16' \
		            height='8'%3E%3Ctext y='8'%3Ea%3C/text%3E%3C/svg%3E";
		let mut fonts = txt::FontSystem::new();
		let mut cache = UrlCache::default();
		assert!(
			matches!(cache.load(text, &mut fonts), UrlResource::Svg(_)),
			"without a loader, text SVG decodes here as before"
		);
		let loader = Rc::new(Later::default());
		cache.loader = Some(Rc::clone(&loader) as Rc<dyn UrlLoader>);
		assert!(matches!(cache.load(plain, &mut fonts), UrlResource::Svg(_)));
		assert_eq!(loader.loads.get(), 0, "text-free data: SVG decodes here");
		assert!(matches!(cache.load(text, &mut fonts), UrlResource::Pending));
		assert_eq!(loader.loads.get(), 1, "text goes to the loader for typesetting");
	}

	#[test]
	fn a_pending_url_repaints_its_nodes_when_the_loader_reports_it() {
		let mut doc = Document::new();
		let node = doc.create(crate::Tag::Div);
		let root = doc.root();
		doc.append(root, node);
		let loader = Rc::new(Later::default());
		doc.set_url_loader(Rc::clone(&loader) as Rc<dyn UrlLoader>);
		let urls = &mut doc.paint.caches.urls;
		urls.entries.insert("/a.png".into(), Entry {
			state:        State::Pending(smallvec![node]),
			used:         0,
			vector_tiles: Vec::new(),
		});
		urls.pending = 1;
		poll(&mut doc);
		assert!(doc.paint.caches.urls.waiting(), "nothing reported yet");
		loader.finish("/a.png");
		poll(&mut doc);
		assert!(!doc.paint.caches.urls.waiting());
		assert!(doc.paint.caches.urls.entries.is_empty(), "the next paint asks the loader again");
		assert!(doc.paint.dirty);
	}
}
