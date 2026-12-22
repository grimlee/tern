//! The parsed model: shared vertex arrays, index runs per (primitive,
//! material), materials and statistics, a scene's own environment (lights,
//! fog, background), cameras and the frames its geometry hangs from, plus
//! the helpers every parser shares (part merging, smooth normals).

use std::{ops::Range, sync::Arc};

use stencil_color::Rgba8;
use stencil_hash::{HashMap, HashSet};
use stencil_math::{DVec3, Mat3, Mat4, Vec2, Vec3, Vec4};

use crate::obj;

/// Triangles, lines and points over shared vertex arrays; what [`crate::parse`]
/// returns and the kit turns into a GPU model.
#[derive(Clone, Debug, Default)]
pub struct Mesh {
	/// Vertex positions. OBJ corners are de-indexed per distinct (v, vt, vn,
	/// smoothing) combination.
	pub positions:     Vec<Vec3>,
	/// One per vertex. Unit length, or `[0.0; 3]`: shade flat (face normal) —
	/// OBJ faces without `vn` outside a smoothing group (`s off`/`s 0`/none) —
	/// and for points/lines. OBJ faces without `vn` inside a smoothing group
	/// and PLY meshes without `nx/ny/nz` get smooth area-weighted normals.
	pub normals:       Vec<Vec3>,
	/// One per vertex when the file has any (PLY red/green/blue[/alpha] as
	/// uchar or float, OBJ `v x y z r g b`); straight sRGB; vertices without
	/// one are opaque white.
	pub colors:        Option<Vec<Rgba8>>,
	/// One per vertex when the file has any (OBJ `vt`, PLY s/t, u/v,
	/// `texture_u`/`texture_v`, glTF `TEXCOORD_0`, USD `st`); origin
	/// bottom-left (formats whose origin is top-left, like glTF, flip v).
	pub uvs:           Option<Vec<Vec2>>,
	/// A second texture coordinate set (glTF `TEXCOORD_1`, FBX and USD
	/// second UV sets), origin bottom-left: maps with [`Map::uv_set`] 1 read
	/// it.
	pub uvs1:          Option<Vec<Vec2>>,
	/// One per vertex when the file has them (glTF `TANGENT`): unit xyz along
	/// +u, w ±1 the bitangent's handedness. None: the build derives them
	/// where a normal or bump map needs them.
	pub tangents:      Option<Vec<Vec4>>,
	/// Indices into the vertex arrays, grouped into `parts`.
	pub indices:       Vec<u32>,
	/// Runs of `indices`, merged per (primitive, material) — few draw calls
	/// even when `usemtl` alternates.
	pub parts:         Vec<Part>,
	/// Materials in first-use order (`usemtl`), defined by inline `newmtl`
	/// blocks or by [`Mesh::apply_library`].
	pub materials:     Vec<Material>,
	/// OBJ `mtllib` names as written (relative paths), in order,
	/// deduplicated. A line naming several libraries is split at spaces only
	/// when every word ends in `.mtl`; otherwise the rest of the line is one
	/// name (names may contain spaces).
	pub libraries:     Vec<String>,
	/// The author's camera, where the viewer's orbit starts: the VRML
	/// `Viewpoint` bound at load (the spec's default viewpoint when the file
	/// has none), a glTF, FBX, USD or 3DS camera; None for OBJ and PLY.
	pub viewpoint:     Option<Viewpoint>,
	/// Every VRML `Viewpoint` in read order, the bound one included: the
	/// viewer lists them and binds them by index.
	pub viewpoints:    Vec<Viewpoint>,
	/// How the viewer moves: the VRML `NavigationInfo` bound at load (the
	/// spec's default when the file has none); None for other formats.
	pub navigation:    Option<Navigation>,
	/// The VRML `WorldInfo` read first: the scene's title and notes.
	pub info:          Option<WorldInfo>,
	/// What a VRML scene asks for that the viewer does not do (remote urls,
	/// scripts, movies, sounds), attached inlines' included: the viewer
	/// says so.
	pub unsupported:   Unsupported,
	/// The scene's own lights, fog and background.
	pub environment:   Environment,
	/// The panorama faces (front, back, left, right, top, bottom) of every
	/// VRML `Background` in the scene graph, read order, as
	/// [`Background::faces`] gives them: the viewer loads them up front, so a
	/// `Background` bound later shows its faces at once.
	pub backgrounds:   Vec<[Option<Map>; 6]>,
	/// Per vertex: the index into `rig` of the frame its position, normal
	/// and tangent are in. None: every vertex is in node 0, the model frame.
	pub nodes:         Option<Vec<u32>>,
	/// The frames geometry hangs from (VRML transforms, billboards, switch
	/// choices and LOD levels that change at runtime); node 0 is the model
	/// frame. Empty for static meshes.
	pub rig:           Vec<RigNode>,
	/// Per [`Part::scope`]: the scoped lights (indices into
	/// `environment.lighting.lights`) that light its parts. Entry 0 is `[]`
	/// (parts no scoped light reaches); empty when nothing is scoped.
	pub scopes:        Vec<Vec<u32>>,
	/// A VRML `Text` drew nothing for want of a font (none given, or none
	/// with its characters): the viewer says why the text is missing.
	pub fonts_missing: bool,
	/// Where model space's origin sits in the file's coordinates: positions
	/// are relative to it, so far-off coordinates (georeferenced scans in
	/// doubles) keep their precision as f32. Zero unless a parser rebased.
	pub origin:        DVec3,
	/// Scene files VRML `Inline` nodes pull in, for the viewer to load and
	/// attach to the scene's `World`; empty for other formats.
	pub inlines:       Vec<Inline>,
	/// Files the parse needed that its [`Files`] did not answer for (glTF
	/// buffers, USD sublayers, references and payloads), as [`resolve`]d
	/// paths relative to the model's folder, deduplicated: the viewer fetches
	/// them and parses again with them. What they hold is missing until then.
	pub requires:      Vec<String>,
	/// What was read and skipped.
	pub stats:         Stats,
}

/// Files a model names beside itself (glTF buffers, USD layers, a package's
/// entries), by [`resolve`]d path relative to the model's folder: what the
/// viewer found, and what it looked for and could not read.
///
/// Parsers look a file up with [`Files::get`]: [`Lookup::Unknown`] lists it
/// in [`Mesh::requires`], so the viewer fetches it and parses again.
///
/// It also carries the host's fonts ([`Files::set_fonts`]): VRML `Text`
/// draws glyph outlines from them, and draws nothing without them.
#[derive(Clone, Default)]
pub struct Files {
	/// Files read, by path.
	found:  HashMap<String, Arc<[u8]>>,
	/// Files looked for that could not be read.
	absent: HashSet<String>,
	/// Where text glyphs come from; None: text draws nothing.
	fonts:  Option<Arc<dyn FontSource>>,
}

impl std::fmt::Debug for Files {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Files")
			.field("found", &self.found.keys().collect::<Vec<_>>())
			.field("absent", &self.absent)
			.field("fonts", &self.fonts.is_some())
			.finish()
	}
}

/// The host's fonts, for text in models (VRML97 `Text`, §6.47).
///
/// The mesh crate has no font discovery of its own: the viewer answers from
/// its text stack, so models draw with the faces the rest of the app uses.
pub trait FontSource: Send + Sync {
	/// The face that draws `ch` for `query`: the first of `query.families`
	/// that the host supports and that maps `ch`, else the host's fallback
	/// for `ch` (any face that maps it). None when no face maps `ch`; the
	/// character then takes no room.
	fn face(&self, query: &FontQuery<'_>, ch: char) -> Option<Face>;
}

/// What a text node asks the [`FontSource`] for (VRML97 `FontStyle`, §6.20.2
/// and §6.20.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontQuery<'a> {
	/// Families in preference order, as the file names them; ends with
	/// [`FontFamily::Serif`] when the file names no generic family (the
	/// spec's fallback for unmatched names).
	pub families: &'a [FontFamily],
	/// A bold face (`BOLD`, `BOLDITALIC`).
	pub bold:     bool,
	/// An italic face (`ITALIC`, `BOLDITALIC`); a face without one may be
	/// slanted ([`Face::oblique`]).
	pub italic:   bool,
	/// The text's language (RFC 1766 `language[_territory]`, e.g. `zh_TW`);
	/// empty: the host's own. Picks among faces for the same characters.
	pub language: &'a str,
}

/// A font family a [`FontQuery`] names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontFamily {
	/// A family by name (case-sensitive, as written).
	Named(String),
	/// `SERIF`: a serif face such as Times Roman.
	Serif,
	/// `SANS`: a sans-serif face such as Helvetica.
	Sans,
	/// `TYPEWRITER`: a fixed-pitch face such as Courier.
	Typewriter,
}

/// A font face a [`FontSource`] answers with: sfnt bytes (TrueType or
/// OpenType, collections too) and how to instance them.
#[derive(Clone)]
pub struct Face {
	/// The font file's bytes (shared, not copied per query).
	pub data:       Arc<dyn AsRef<[u8]> + Send + Sync>,
	/// The face's index inside a collection (0 for a single face).
	pub index:      u32,
	/// Variation axis positions in user units (tag, value), e.g. `wght`
	/// 700 for bold from a variable face; empty: the default instance.
	pub variations: Vec<([u8; 4], f32)>,
	/// Slant the outlines (a synthetic italic: the family has no italic
	/// face).
	pub oblique:    bool,
}

impl std::fmt::Debug for Face {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Face")
			.field("bytes", &(*self.data).as_ref().len())
			.field("index", &self.index)
			.field("variations", &self.variations)
			.field("oblique", &self.oblique)
			.finish()
	}
}

/// What [`Files::get`] knows of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup<'a> {
	/// The file's bytes.
	Found(&'a [u8]),
	/// The viewer looked and could not read it: draw without it.
	Absent,
	/// Not looked for yet: list it in [`Mesh::requires`].
	Unknown,
}

impl Files {
	/// Adds the bytes of `path` (relative to the model's folder).
	pub fn insert(&mut self, path: &str, bytes: Arc<[u8]>) {
		let key = resolve("", path);
		self.absent.remove(&key);
		self.found.insert(key, bytes);
	}

	/// Records that `path` could not be read.
	pub fn mark_absent(&mut self, path: &str) {
		let key = resolve("", path);
		if !self.found.contains_key(&key) {
			self.absent.insert(key);
		}
	}

	/// What is known of `path` (relative to the model's folder).
	pub fn get(&self, path: &str) -> Lookup<'_> {
		let key = resolve("", path);
		if let Some(bytes) = self.found.get(&key) {
			Lookup::Found(bytes)
		} else if self.absent.contains(&key) {
			Lookup::Absent
		} else {
			Lookup::Unknown
		}
	}

	/// Sets the fonts text in models draws with.
	pub fn set_fonts(&mut self, fonts: Arc<dyn FontSource>) {
		self.fonts = Some(fonts);
	}

	/// The fonts text in models draws with; None: text draws nothing.
	pub fn fonts(&self) -> Option<&dyn FontSource> {
		self.fonts.as_deref()
	}

	/// The paths read, with their bytes (USDZ packages hand their entries
	/// to the layers inside).
	pub fn iter(&self) -> impl Iterator<Item = (&str, &Arc<[u8]>)> {
		self
			.found
			.iter()
			.map(|(path, bytes)| (path.as_str(), bytes))
	}
}

/// `path` as a file in folder `dir` names it, relative to the model's folder.
///
/// `dir` is relative to the model's folder (empty: the model's own).
/// Backslashes become `/`, `.` and `..` fold, a leading `./` and `file:`
/// scheme drop. Absolute paths (`/x`, `C:/x`, `//host/x`) and URLs with
/// another scheme (`http:`, `data:`) are only normalized, not joined.
///
/// ```
/// use stencil_mesh::resolve;
/// assert_eq!(resolve("parts", "../tex\\wood.png"), "tex/wood.png");
/// assert_eq!(resolve("a/b", "./c.bin"), "a/b/c.bin");
/// assert_eq!(resolve("a", "C:\\models\\x.png"), "C:/models/x.png");
/// assert_eq!(resolve("a", "data:image/png;base64,AA"), "data:image/png;base64,AA");
/// ```
pub fn resolve(dir: &str, path: &str) -> String {
	let path = path.trim();
	let path = path
		.strip_prefix("file://")
		.or_else(|| path.strip_prefix("file:"))
		.unwrap_or(path);
	let scheme = path.split_once(':').is_some_and(|(s, _)| {
		s.len() > 1 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+')
	});
	if scheme {
		return path.to_owned();
	}
	let path = path.replace('\\', "/");
	let drive = path.as_bytes().get(1) == Some(&b':');
	let absolute = path.starts_with('/') || drive;
	let joined = if absolute || dir.is_empty() {
		path
	} else {
		format!("{}/{path}", dir.replace('\\', "/").trim_end_matches('/'))
	};
	let (root, rest) = if let Some(rest) = joined.strip_prefix("//") {
		("//", rest)
	} else if let Some(rest) = joined.strip_prefix('/') {
		("/", rest)
	} else if drive {
		(&joined[..3.min(joined.len())], joined.get(3..).unwrap_or(""))
	} else {
		("", joined.as_str())
	};
	let mut parts: Vec<&str> = Vec::new();
	for part in rest.split('/') {
		match part {
			"" | "." => {},
			".." if parts.last().is_some_and(|p| *p != "..") => {
				parts.pop();
			},
			".." if !root.is_empty() => {},
			_ => parts.push(part),
		}
	}
	format!("{root}{}", parts.join("/"))
}

/// A scene file a VRML `Inline` pulls in; the viewer loads it and attaches
/// it to the scene's `World` (`World::attach`) under the `Inline` node.
#[derive(Clone, Debug, PartialEq)]
pub struct Inline {
	/// Candidate URLs relative to the model's folder (rebased from the file
	/// naming them), in preference order; remote (`http:`, `https:`) ones
	/// are not listed.
	pub urls:      Vec<String>,
	/// Model-space transform of the inlined scene where it first appears.
	pub transform: Mat4,
}

/// A camera the file defines (VRML `Viewpoint`, glTF/FBX/USD/3DS cameras),
/// in model space; the [`crate::Orbit`] home pose reproduces it.
#[derive(Clone, Debug, PartialEq)]
pub struct Viewpoint {
	/// Where the eye is.
	pub position:    Vec3,
	/// Unit vector the eye looks along (the orientation applied to −Z).
	pub direction:   Vec3,
	/// Unit up vector (the orientation applied to +Y).
	pub up:          Vec3,
	/// Field of view in radians across the viewport's smaller dimension
	/// (perspective cameras).
	pub fov:         f32,
	/// An orthographic camera: half the extent of the viewport's smaller
	/// dimension, in model units (glTF `ymag`/`xmag`, USD aperture, FBX
	/// `OrthoZoom`); `fov` is unused then.
	pub ortho:       Option<f32>,
	/// The VRML `DEF` name: `Anchor` urls (`#name`) bind it by name.
	pub name:        Option<String>,
	/// The VRML `description` the viewer lists it by; empty: not listed.
	pub description: String,
	/// Binding it moves the view there (VRML `jump`); false keeps the view
	/// where it is.
	pub jump:        bool,
}

impl Default for Viewpoint {
	/// VRML97's default viewpoint (§6.53): at (0, 0, 10) looking along −Z,
	/// +Y up, a quarter turn wide.
	fn default() -> Self {
		Self {
			position:    Vec3::new(0.0, 0.0, 10.0),
			direction:   Vec3::new(0.0, 0.0, -1.0),
			up:          Vec3::Y,
			fov:         std::f32::consts::FRAC_PI_4,
			ortho:       None,
			name:        None,
			description: String::new(),
			jump:        true,
		}
	}
}

/// How a VRML scene lets the viewer move (`NavigationInfo`, §6.29); sizes
/// are in model units (scaled by the bound viewpoint's ancestors).
#[derive(Clone, Debug, PartialEq)]
pub struct Navigation {
	/// Navigation types in preference order (`EXAMINE`, `WALK`, `FLY`,
	/// `NONE`, `ANY` lets the user switch; others are the browser's own).
	pub types:            Vec<String>,
	/// Travel speed, model units per second; 0 stands still.
	pub speed:            f32,
	/// The avatar: collision distance, height above the terrain, highest
	/// step it climbs.
	pub avatar:           Vec3,
	/// Geometry farther than this need not draw (the far clip); 0: no
	/// limit.
	pub visibility_limit: f32,
	/// A white light at the eye shines along the view.
	pub headlight:        bool,
}

impl Default for Navigation {
	/// The spec's defaults: WALK (any type allowed), 1 unit per second, a
	/// 0.25 × 1.6 × 0.75 avatar, no visibility limit, headlight on.
	fn default() -> Self {
		Self {
			types:            vec!["WALK".to_owned(), "ANY".to_owned()],
			speed:            1.0,
			avatar:           Vec3::new(0.25, 1.6, 0.75),
			visibility_limit: 0.0,
			headlight:        true,
		}
	}
}

/// A VRML `WorldInfo`: what the scene calls itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorldInfo {
	/// The scene's name (the viewer's title).
	pub title: String,
	/// Notes: author, copyright, anything else.
	pub info:  Vec<String>,
}

/// What a VRML scene asks of the viewer that it does not do, for the viewer
/// to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unsupported {
	/// Per url list with no local url (`ImageTexture` and `MovieTexture`
	/// `url`, `Inline` `url`, a `Background` face, an `EXTERNPROTO`'s urls,
	/// `Anchor` `url`): its first url and what named it; read order,
	/// deduplicated.
	pub remote:  Vec<(Resource, String)>,
	/// `Script` nodes (never run).
	pub scripts: usize,
	/// `MovieTexture` nodes (not decoded).
	pub movies:  usize,
	/// `Sound` nodes (no audio).
	pub sounds:  usize,
}

/// What named a remote url ([`Unsupported::remote`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Resource {
	/// An `ImageTexture` or `MovieTexture`.
	Texture,
	/// An `Inline` scene.
	Scene,
	/// An `EXTERNPROTO` implementation.
	Prototype,
	/// An `Anchor` link.
	Anchor,
	/// A `Background` panorama face.
	Background,
}

/// A frame geometry hangs from ([`Mesh::rig`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigNode {
	/// Model space ← the node's frame at load; None: hidden at load.
	pub matrix: Option<Mat4>,
}

/// What surrounds a scene: its lights, fog and background. Every field
/// None: the viewer's own (studio lights, no fog, its backdrop).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Environment {
	/// The scene's own lights (VRML); None: the viewer's studio.
	pub lighting:   Option<Lighting>,
	/// The bound VRML `Fog`.
	pub fog:        Option<Fog>,
	/// The bound VRML `Background`.
	pub background: Option<Background>,
}

/// How a scene lights itself ([`Environment::lighting`]) with VRML97's
/// lighting model (§4.14.4): its lights replace the viewer's.
#[derive(Clone, Debug, PartialEq)]
pub struct Lighting {
	/// In walk order. A light that can switch on at runtime is listed while
	/// off, with no intensity, so indices stay put.
	pub lights:    Vec<Light>,
	/// A white light at the eye also shines along the view (VRML
	/// `NavigationInfo.headlight`).
	pub headlight: bool,
}

impl Default for Lighting {
	/// No lights, the headlight on (VRML's defaults).
	fn default() -> Self {
		Self { lights: Vec::new(), headlight: true }
	}
}

/// A light a scene places (VRML `DirectionalLight`, `PointLight`,
/// `SpotLight`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
	/// RGB 0..=1, as written.
	pub color:     [f32; 3],
	/// Strength of its direct light (diffuse and highlights), 0..=1.
	pub intensity: f32,
	/// Strength of the light it gives every surface it reaches whichever way
	/// they face, 0..=1; each surface reflects its [`Material::ambient`]
	/// share.
	pub ambient:   f32,
	/// Where it shines from, in its own frame (`frame`).
	pub kind:      LightKind,
	/// It lights only the parts whose [`Mesh::scopes`] entry lists it (a
	/// VRML `DirectionalLight` lights its parent group's descendants); false
	/// lights every part.
	pub scoped:    bool,
	/// Model space ← the light's own frame, where its position, direction,
	/// reach and falloff are measured (exact under non-uniform scale);
	/// identity for directional lights, whose direction is in model space.
	pub frame:     Mat4,
}

/// Where a [`Light`] shines from, in its own frame ([`Light::frame`]).
///
/// Point and spot lights reach surfaces within `radius`; at distance d
/// their light divides by max(a₀ + a₁·d + a₂·d², 1), `[a₀, a₁, a₂]` the
/// `attenuation`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightKind {
	/// Parallel rays reaching everything.
	Directional {
		/// Unit vector the rays travel along.
		direction: Vec3,
	},
	/// Rays from a point every way.
	Point {
		/// Where it sits.
		position:    Vec3,
		/// Farthest surface it lights.
		radius:      f32,
		/// Falloff with distance.
		attenuation: [f32; 3],
	},
	/// Rays from a point within a cone.
	Spot {
		/// Where it sits.
		position:    Vec3,
		/// Farthest surface it lights.
		radius:      f32,
		/// Falloff with distance.
		attenuation: [f32; 3],
		/// Unit vector of the cone's axis, the way it shines.
		direction:   Vec3,
		/// Angle from the axis lit at full strength, radians.
		beam:        f32,
		/// Angle from the axis where the light fades to none, radians.
		cutoff:      f32,
	},
}

/// A VRML `Fog` (§6.19): what lies farther blends into its color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
	/// The color geometry fades to, RGB 0..=1.
	pub color:       [f32; 3],
	/// `EXPONENTIAL` (else `LINEAR`) fading.
	pub exponential: bool,
	/// Distance at which everything is fog color (`visibilityRange`), in
	/// the fog's own frame; positive.
	pub range:       f32,
	/// Model space ← the fog's own frame, where distance from the viewer
	/// is measured.
	pub frame:       Mat4,
}

/// A VRML `Background` (§6.5): sky and ground gradients and a panorama on
/// a cube around the viewer, turned by its ancestors' rotations only.
#[derive(Clone, Debug, PartialEq)]
pub struct Background {
	/// Sky colors from the zenith down, RGB 0..=1; one more than
	/// `sky_angles` (a single color fills the sky).
	pub sky_colors:    Vec<[f32; 3]>,
	/// Angles from the zenith, radians, non-decreasing up to π, where each
	/// next sky color is reached.
	pub sky_angles:    Vec<f32>,
	/// Ground colors from the nadir up; none: no ground.
	pub ground_colors: Vec<[f32; 3]>,
	/// Angles from the nadir, radians, non-decreasing up to π/2.
	pub ground_angles: Vec<f32>,
	/// Panorama faces: front (−Z), back (+Z), left (−X), right (+X), top
	/// (+Y), bottom (−Y), each from local image files; alpha shows the
	/// gradients behind.
	pub faces:         [Option<Map>; 6],
	/// Model space ← the background's frame, rotation only.
	pub rotation:      Mat3,
}

/// A run of [`Mesh::indices`] drawn with one primitive and material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
	/// How the indices are assembled.
	pub primitive: Primitive,
	/// The run in [`Mesh::indices`]; a multiple of the primitive's index
	/// count.
	pub range:     Range<u32>,
	/// Index into [`Mesh::materials`], None before any `usemtl`.
	pub material:  Option<usize>,
	/// Its vertices carry texture coordinates. False (OBJ faces without
	/// `vt`) draws the material without its map.
	pub mapped:    bool,
	/// Index into [`Mesh::scopes`]: which scoped lights light it (0: none).
	pub scope:     u32,
}

/// How a [`Part`]'s indices are assembled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Primitive {
	/// Three indices per triangle.
	Triangles,
	/// Two indices per segment.
	Lines,
	/// One index per point.
	Points,
}

/// A surface description: named by OBJ `usemtl` and defined by an MTL
/// `newmtl` block, or read from a VRML `Shape`'s `Appearance`, a glTF or
/// FBX material, a USD `UsdPreviewSurface` or a 3DS material block.
///
/// Blinn-Phong (`specular`, `shininess`) unless `pbr` is set; every map is
/// optional and the build draws without the ones that do not load.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
	/// The name `usemtl` and `newmtl` use.
	pub name: String,
	/// A definition was read (MTL file or inline `newmtl`); `usemtl` alone
	/// only names it.
	pub defined: bool,
	/// `Kd`, sRGB 0..=1.
	pub diffuse: Option<[f32; 3]>,
	/// `Ks`, sRGB 0..=1.
	pub specular: Option<[f32; 3]>,
	/// `Ns`, the specular exponent.
	pub shininess: Option<f32>,
	/// Share of the scene's own lights' [`Light::ambient`] light it
	/// reflects (VRML `ambientIntensity`), 0..=1; 1 for formats without
	/// one.
	pub ambient: f32,
	/// `d`, or 1 − `Tr`; default 1.
	pub opacity: f32,
	/// Light the surface gives off (MTL `Ke`, VRML `emissiveColor`, glTF
	/// `emissiveFactor`), sRGB; channels may exceed 1
	/// (`KHR_materials_emissive_strength`); None when black.
	pub emissive: Option<[f32; 3]>,
	/// Drawn in its colors as written, without lighting: MTL `illum 0`, and
	/// VRML shapes without a `Material` (lighting off per VRML97) as well as
	/// VRML lines and points. Baked lighting and flat palettes show as
	/// authored.
	pub unlit: bool,
	/// Back faces are not drawn (VRML `solid TRUE`); false draws both sides
	/// (OBJ, PLY).
	pub one_sided: bool,
	/// Its values change at runtime (a VRML `Material` or `TextureTransform`
	/// an event reaches): never shared with a material that looks the same,
	/// and drawn translucent from the start when its transparency can
	/// change.
	pub dynamic: bool,
	/// The diffuse (base color) texture (MTL `map_Kd`, PLY `TextureFile`,
	/// VRML `ImageTexture`/`PixelTexture`, glTF `baseColorTexture`).
	pub diffuse_map: Option<Map>,
	/// How alpha (opacity, maps, vertex colors) decides what shows.
	pub alpha_mode: AlphaMode,
	/// Metallic-roughness shading (glTF, USD `UsdPreviewSurface`, FBX PBR
	/// materials); None shades Blinn-Phong.
	pub pbr: Option<Pbr>,
	/// Tangent-space normal map (RGB, +y up in tangent space as glTF).
	pub normal_map: Option<Map>,
	/// Scales the normal map's tangent-space x and y after decoding (glTF
	/// `normalTexture.scale` on both); a negative axis flips it (USD
	/// `UsdUVTexture` scale/bias authoring a DirectX-style −y map).
	pub normal_scale: Vec2,
	/// Height map perturbing the normal (MTL `bump`, FBX `Bump`, 3DS bump
	/// map); [`Map::channel`] or luminance.
	pub bump_map: Option<Map>,
	/// Height of the bump map's full range, in texture-space units.
	pub bump_scale: f32,
	/// Emission texture multiplied by `emissive` (white when `emissive` is
	/// None).
	pub emissive_map: Option<Map>,
	/// Ambient occlusion (glTF `occlusionTexture`: red channel unless
	/// [`Map::channel`] says otherwise).
	pub occlusion_map: Option<Map>,
	/// How much of the occlusion map applies, 0..=1.
	pub occlusion_strength: f32,
	/// Metalness (glTF: blue channel of `metallicRoughnessTexture`) times
	/// `pbr.metallic`.
	pub metallic_map: Option<Map>,
	/// Roughness (glTF: green channel of `metallicRoughnessTexture`) times
	/// `pbr.roughness`.
	pub roughness_map: Option<Map>,
	/// Specular color (MTL `map_Ks`, FBX `SpecularColor`, 3DS specular map,
	/// glTF `specularColorTexture`): multiplies `specular` (Blinn-Phong) or
	/// `pbr.specular_color`.
	pub specular_map: Option<Map>,
	/// Opacity multiplied into the alpha (MTL `map_d`, FBX
	/// `TransparentColor`, 3DS opacity map, USD `opacity` texture);
	/// [`Map::channel`], else alpha when the image has it, else luminance.
	pub opacity_map: Option<Map>,
	/// Dielectric specular strength times `pbr.specular` (glTF
	/// `specularTexture`: alpha channel by default).
	pub specular_strength_map: Option<Map>,
	/// Clear coat strength times `pbr.clearcoat` (glTF `clearcoatTexture`:
	/// red by default).
	pub clearcoat_map: Option<Map>,
	/// Clear coat roughness times `pbr.clearcoat_roughness` (glTF
	/// `clearcoatRoughnessTexture`: green by default).
	pub clearcoat_roughness_map: Option<Map>,
	/// Tangent-space normal of the clear coat layer (glTF
	/// `clearcoatNormalTexture`); the base normal when None.
	pub clearcoat_normal_map: Option<Map>,
	/// Scales the clear coat normal map's x and y, like `normal_scale`.
	pub clearcoat_normal_scale: Vec2,
	/// Sheen color times `pbr.sheen_color` (glTF `sheenColorTexture`: RGB).
	pub sheen_color_map: Option<Map>,
	/// Sheen roughness times `pbr.sheen_roughness` (glTF
	/// `sheenRoughnessTexture`: alpha by default).
	pub sheen_roughness_map: Option<Map>,
	/// Transmission times `pbr.transmission` (glTF `transmissionTexture`:
	/// red by default).
	pub transmission_map: Option<Map>,
	/// Volume thickness times `pbr.thickness` (glTF `thicknessTexture`:
	/// green by default).
	pub thickness_map: Option<Map>,
	/// Anisotropy direction (RG, −1..=1 encoded 0..=1) and strength (B)
	/// (glTF `anisotropyTexture`), combined with `pbr.anisotropy_*`.
	pub anisotropy_map: Option<Map>,
	/// Iridescence strength times `pbr.iridescence` (glTF
	/// `iridescenceTexture`: red by default).
	pub iridescence_map: Option<Map>,
	/// Iridescence film thickness between `pbr.iridescence_thickness[0]`
	/// and `[1]` (glTF `iridescenceThicknessTexture`: green by default).
	pub iridescence_thickness_map: Option<Map>,
	/// Diffuse transmission times `pbr.diffuse_transmission` (glTF
	/// `diffuseTransmissionTexture`: alpha by default).
	pub diffuse_transmission_map: Option<Map>,
	/// Diffuse transmission color times `pbr.diffuse_transmission_color`
	/// (glTF `diffuseTransmissionColorTexture`: RGB).
	pub diffuse_transmission_color_map: Option<Map>,
}

/// Which texture of a [`Material`] a [`Map`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
	/// [`Material::diffuse_map`].
	Diffuse,
	/// [`Material::normal_map`].
	Normal,
	/// [`Material::bump_map`].
	Bump,
	/// [`Material::emissive_map`].
	Emissive,
	/// [`Material::occlusion_map`].
	Occlusion,
	/// [`Material::metallic_map`].
	Metallic,
	/// [`Material::roughness_map`].
	Roughness,
	/// [`Material::specular_map`].
	Specular,
	/// [`Material::opacity_map`].
	Opacity,
	/// [`Material::specular_strength_map`].
	SpecularStrength,
	/// [`Material::clearcoat_map`].
	Clearcoat,
	/// [`Material::clearcoat_roughness_map`].
	ClearcoatRoughness,
	/// [`Material::clearcoat_normal_map`].
	ClearcoatNormal,
	/// [`Material::sheen_color_map`].
	SheenColor,
	/// [`Material::sheen_roughness_map`].
	SheenRoughness,
	/// [`Material::transmission_map`].
	Transmission,
	/// [`Material::thickness_map`].
	Thickness,
	/// [`Material::anisotropy_map`].
	Anisotropy,
	/// [`Material::iridescence_map`].
	Iridescence,
	/// [`Material::iridescence_thickness_map`].
	IridescenceThickness,
	/// [`Material::diffuse_transmission_map`].
	DiffuseTransmission,
	/// [`Material::diffuse_transmission_color_map`].
	DiffuseTransmissionColor,
}

impl Slot {
	/// Every slot, in the order [`Material::maps`] lists them.
	pub const ALL: [Self; 22] = [
		Self::Diffuse,
		Self::Normal,
		Self::Bump,
		Self::Emissive,
		Self::Occlusion,
		Self::Metallic,
		Self::Roughness,
		Self::Specular,
		Self::Opacity,
		Self::SpecularStrength,
		Self::Clearcoat,
		Self::ClearcoatRoughness,
		Self::ClearcoatNormal,
		Self::SheenColor,
		Self::SheenRoughness,
		Self::Transmission,
		Self::Thickness,
		Self::Anisotropy,
		Self::Iridescence,
		Self::IridescenceThickness,
		Self::DiffuseTransmission,
		Self::DiffuseTransmissionColor,
	];
}

/// How alpha decides what of a surface shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AlphaMode {
	/// Opacity below 1, or alpha below 1 in a map or the vertex colors,
	/// blends over what is behind (OBJ, PLY, VRML, 3DS).
	#[default]
	Auto,
	/// Alpha is ignored: fully opaque (glTF `OPAQUE`).
	Opaque,
	/// Fragments with alpha below the cutoff are discarded, the rest are
	/// opaque (glTF `MASK` with `alphaCutoff`, USD `opacityThreshold`).
	Mask(f32),
	/// Alpha blends (glTF `BLEND`).
	Blend,
}

/// Metallic-roughness parameters of a physically based [`Material`]; the
/// diffuse color is the base color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pbr {
	/// 0 dielectric … 1 metal.
	pub metallic: f32,
	/// 0 mirror … 1 fully rough (perceptual roughness).
	pub roughness: f32,
	/// Index of refraction of the dielectric (`KHR_materials_ior`, USD
	/// `ior`): 1.5 reflects 4% head-on.
	pub ior: f32,
	/// Strength of the dielectric specular reflection
	/// (`KHR_materials_specular`), 1 by default.
	pub specular: f32,
	/// Tint of the dielectric specular reflection, sRGB 0..=1
	/// (`KHR_materials_specular`, USD `specularColor` in the specular
	/// workflow), white by default.
	pub specular_color: [f32; 3],
	/// Clear coat layer strength (`KHR_materials_clearcoat`, USD
	/// `clearcoat`), 0 none.
	pub clearcoat: f32,
	/// Clear coat roughness.
	pub clearcoat_roughness: f32,
	/// Light passing through (`KHR_materials_transmission`), 0 opaque … 1
	/// clear glass; drawn as blending tinted by the base color.
	pub transmission: f32,
	/// Sheen color (`KHR_materials_sheen`), black: none.
	pub sheen_color: [f32; 3],
	/// Sheen roughness.
	pub sheen_roughness: f32,
	/// Volume thickness in model units at which `attenuation_color` is
	/// reached (`KHR_materials_volume` `thicknessFactor`), 0: thin-walled.
	pub thickness: f32,
	/// Color white light turns after `attenuation_distance` inside the
	/// volume, sRGB 0..=1.
	pub attenuation_color: [f32; 3],
	/// Distance for `attenuation_color`; infinite: no absorption.
	pub attenuation_distance: f32,
	/// Anisotropic highlight stretch, 0 none … 1
	/// (`KHR_materials_anisotropy`, USD/MaterialX `specular_anisotropy`).
	pub anisotropy_strength: f32,
	/// Radians the anisotropy direction turns counterclockwise from the
	/// tangent (+u).
	pub anisotropy_rotation: f32,
	/// Thin-film iridescence strength (`KHR_materials_iridescence`), 0 none.
	pub iridescence: f32,
	/// Index of refraction of the iridescent film.
	pub iridescence_ior: f32,
	/// Film thickness range in nanometers: the iridescence thickness map
	/// interpolates between them (only the maximum without a map).
	pub iridescence_thickness: [f32; 2],
	/// Light scattered diffusely through the surface
	/// (`KHR_materials_diffuse_transmission`), 0 none.
	pub diffuse_transmission: f32,
	/// Tint of the diffusely transmitted light, sRGB 0..=1.
	pub diffuse_transmission_color: [f32; 3],
}

impl Default for Pbr {
	fn default() -> Self {
		Self {
			metallic: 1.0,
			roughness: 1.0,
			ior: 1.5,
			specular: 1.0,
			specular_color: [1.0; 3],
			clearcoat: 0.0,
			clearcoat_roughness: 0.0,
			transmission: 0.0,
			sheen_color: [0.0; 3],
			sheen_roughness: 0.0,
			thickness: 0.0,
			attenuation_color: [1.0; 3],
			attenuation_distance: f32::INFINITY,
			anisotropy_strength: 0.0,
			anisotropy_rotation: 0.0,
			iridescence: 0.0,
			iridescence_ior: 1.3,
			iridescence_thickness: [100.0, 400.0],
			diffuse_transmission: 0.0,
			diffuse_transmission_color: [1.0; 3],
		}
	}
}

/// One of a material's textures: where its image comes from and how it maps
/// onto the surface. The kit's model build applies it.
///
/// Texture coordinates (origin bottom-left) are transformed before
/// sampling: `uv' = R(rotation) · (uv ∘ scale) + offset`.
#[derive(Clone, Debug, PartialEq)]
pub struct Map {
	/// Where the image comes from.
	pub source:   MapSource,
	/// Multiplies the texture coordinates first (MTL `-s`, glTF
	/// `KHR_texture_transform` scale, 3DS tiling).
	pub scale:    Vec2,
	/// Radians counterclockwise, applied after `scale`, about the origin.
	pub rotation: f32,
	/// Added last (MTL `-o`, `KHR_texture_transform` offset).
	pub offset:   Vec2,
	/// Addressing outside 0..=1 along u and v.
	pub wrap:     [Wrap; 2],
	/// How the texels combine with the diffuse and vertex colors.
	pub blend:    Blend,
	/// Which texture coordinates it reads: 0 [`Mesh::uvs`], 1
	/// [`Mesh::uvs1`].
	pub uv_set:   u8,
	/// The channel a single-value map (occlusion, metallic, roughness,
	/// opacity, bump) reads; None: the slot's default.
	pub channel:  Option<Channel>,
	/// A single-value map reads 1 − the channel (glossiness maps feeding
	/// roughness: FBX `ShininessExponent`, glTF spec-gloss, USD/MaterialX
	/// `specular_roughness` from gloss).
	pub invert:   bool,
	/// How texels are filtered (glTF sampler `magFilter`/`minFilter`).
	pub filter:   Filter,
}

/// Texture filtering of a [`Map`]: magnification, minification and
/// between mip levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Filter {
	/// Up close (glTF `magFilter`).
	pub mag: Sampling,
	/// Far away within a mip level (glTF `minFilter`'s first part).
	pub min: Sampling,
	/// Between mip levels; None: no mipmaps, the full-size image only (glTF
	/// `NEAREST`/`LINEAR` `minFilter`).
	pub mip: Option<Sampling>,
}

impl Filter {
	/// Trilinear: what every format but glTF implies.
	pub const LINEAR: Self =
		Self { mag: Sampling::Linear, min: Sampling::Linear, mip: Some(Sampling::Linear) };
}

impl Default for Filter {
	fn default() -> Self {
		Self::LINEAR
	}
}

/// Nearest texel or linear interpolation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sampling {
	/// The nearest texel (or mip level): crisp pixel art.
	Nearest,
	/// Interpolated.
	Linear,
}

/// One channel of a texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
	/// Red.
	R,
	/// Green.
	G,
	/// Blue.
	B,
	/// Alpha.
	A,
	/// Luminance of the color.
	Luminance,
}

impl Map {
	/// A map of `source`: untransformed, repeating, modulating, first
	/// texture coordinates, default channel.
	pub const fn new(source: MapSource) -> Self {
		Self {
			source,
			scale: Vec2::ONE,
			rotation: 0.0,
			offset: Vec2::ZERO,
			wrap: [Wrap::Repeat; 2],
			blend: Blend::Modulate,
			uv_set: 0,
			channel: None,
			invert: false,
			filter: Filter::LINEAR,
		}
	}

	/// A map of the image file `path` names.
	pub fn file(path: String) -> Self {
		Self::new(MapSource::Files(vec![path]))
	}
}

/// Where a [`Map`]'s image comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapSource {
	/// Paths or URLs as written, relative to the file naming them (OBJ: its
	/// MTL library), in preference order: the viewer uses the first that
	/// loads. VRML `url` lists alternatives; OBJ and PLY name one. Formats
	/// with nested files (glTF, FBX, USD, 3DS) give [`resolve`]d paths
	/// relative to the model's folder.
	Files(Vec<String>),
	/// An image the file embeds (VRML `PixelTexture`).
	Pixels(Arc<Pixels>),
	/// An image file's bytes the model carries (GLB and data-URI images,
	/// FBX embedded `Video` content, USDZ entries), decoded by the viewer
	/// like a file.
	Encoded {
		/// Its name (path or URI as written, or the MIME type), for the
		/// viewer's facts.
		name:  String,
		/// The encoded image (PNG, JPEG, TGA, DDS, KTX2, WebP …).
		bytes: Arc<[u8]>,
	},
}

/// An image a model file embeds: straight sRGB, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
	/// Width in pixels.
	pub width:      u32,
	/// Height in pixels.
	pub height:     u32,
	/// `width × height` pixels, row by row.
	pub rgba:       Vec<Rgba8>,
	/// Channels the file stored: 1 intensity, 2 intensity and alpha, 3 RGB,
	/// 4 RGBA ([`Blend::Vrml`] depends on it).
	pub components: u8,
}

/// Texture addressing outside 0..=1 along one axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Wrap {
	/// The image tiles.
	#[default]
	Repeat,
	/// The edge texels stretch out (VRML `repeatS`/`repeatT` FALSE).
	Clamp,
	/// One copy; outside it the surface shows untextured (MTL `-clamp on`).
	Once,
	/// The image tiles, every other copy mirrored (glTF `MIRRORED_REPEAT`,
	/// 3DS mirror tiling).
	Mirror,
}

/// How a [`Map`]'s texels combine with the material's diffuse and the
/// vertex colors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Blend {
	/// Texel × diffuse × vertex color (MTL: `Kd` tints `map_Kd`).
	#[default]
	Modulate,
	/// VRML97 (Tables 4.5–4.6): an RGB(A) image replaces the diffuse and
	/// `Color` colors, an intensity image (one or two channels) modulates
	/// them, and an image with alpha replaces `transparency`. A map that
	/// cannot load leaves the material as if untextured.
	Vrml,
}

impl Material {
	/// A material only named, not defined yet.
	pub(crate) const fn named(name: String) -> Self {
		Self {
			name,
			defined: false,
			diffuse: None,
			specular: None,
			shininess: None,
			ambient: 1.0,
			opacity: 1.0,
			emissive: None,
			unlit: false,
			one_sided: false,
			dynamic: false,
			diffuse_map: None,
			alpha_mode: AlphaMode::Auto,
			pbr: None,
			normal_map: None,
			normal_scale: Vec2::ONE,
			bump_map: None,
			bump_scale: 1.0,
			emissive_map: None,
			occlusion_map: None,
			occlusion_strength: 1.0,
			metallic_map: None,
			roughness_map: None,
			specular_map: None,
			opacity_map: None,
			specular_strength_map: None,
			clearcoat_map: None,
			clearcoat_roughness_map: None,
			clearcoat_normal_map: None,
			clearcoat_normal_scale: Vec2::ONE,
			sheen_color_map: None,
			sheen_roughness_map: None,
			transmission_map: None,
			thickness_map: None,
			anisotropy_map: None,
			iridescence_map: None,
			iridescence_thickness_map: None,
			diffuse_transmission_map: None,
			diffuse_transmission_color_map: None,
		}
	}

	/// A defined material named `name` with every default (no diffuse: the
	/// viewer's base color); the formats that define materials in full start
	/// from it.
	pub const fn defined(name: String) -> Self {
		let mut m = Self::named(name);
		m.defined = true;
		m
	}

	/// Takes `def`'s properties (keeping the name) and marks it defined.
	pub(crate) fn define_from(&mut self, def: &Self) {
		let name = std::mem::take(&mut self.name);
		self.clone_from(def);
		self.name = name;
		self.defined = true;
	}

	/// Whether `other` looks the same (every property but the name): VRML
	/// shapes sharing a look share one material, so their parts merge.
	pub(crate) fn same_look(&self, other: &Self) -> bool {
		let Self {
			name: _,
			defined,
			diffuse,
			specular,
			shininess,
			ambient,
			opacity,
			emissive,
			unlit,
			one_sided,
			dynamic,
			diffuse_map,
			alpha_mode,
			pbr,
			normal_map,
			normal_scale,
			bump_map,
			bump_scale,
			emissive_map,
			occlusion_map,
			occlusion_strength,
			metallic_map,
			roughness_map,
			specular_map,
			opacity_map,
			specular_strength_map,
			clearcoat_map,
			clearcoat_roughness_map,
			clearcoat_normal_map,
			clearcoat_normal_scale,
			sheen_color_map,
			sheen_roughness_map,
			transmission_map,
			thickness_map,
			anisotropy_map,
			iridescence_map,
			iridescence_thickness_map,
			diffuse_transmission_map,
			diffuse_transmission_color_map,
		} = self;
		*defined == other.defined
			&& *diffuse == other.diffuse
			&& *specular == other.specular
			&& *shininess == other.shininess
			&& *ambient == other.ambient
			&& *opacity == other.opacity
			&& *emissive == other.emissive
			&& *unlit == other.unlit
			&& *one_sided == other.one_sided
			&& *dynamic == other.dynamic
			&& *diffuse_map == other.diffuse_map
			&& *alpha_mode == other.alpha_mode
			&& *pbr == other.pbr
			&& *normal_map == other.normal_map
			&& *normal_scale == other.normal_scale
			&& *bump_map == other.bump_map
			&& *bump_scale == other.bump_scale
			&& *emissive_map == other.emissive_map
			&& *occlusion_map == other.occlusion_map
			&& *occlusion_strength == other.occlusion_strength
			&& *metallic_map == other.metallic_map
			&& *roughness_map == other.roughness_map
			&& *specular_map == other.specular_map
			&& *opacity_map == other.opacity_map
			&& *specular_strength_map == other.specular_strength_map
			&& *clearcoat_map == other.clearcoat_map
			&& *clearcoat_roughness_map == other.clearcoat_roughness_map
			&& *clearcoat_normal_map == other.clearcoat_normal_map
			&& *clearcoat_normal_scale == other.clearcoat_normal_scale
			&& *sheen_color_map == other.sheen_color_map
			&& *sheen_roughness_map == other.sheen_roughness_map
			&& *transmission_map == other.transmission_map
			&& *thickness_map == other.thickness_map
			&& *anisotropy_map == other.anisotropy_map
			&& *iridescence_map == other.iridescence_map
			&& *iridescence_thickness_map == other.iridescence_thickness_map
			&& *diffuse_transmission_map == other.diffuse_transmission_map
			&& *diffuse_transmission_color_map == other.diffuse_transmission_color_map
	}

	/// The map in `slot`.
	pub const fn map(&self, slot: Slot) -> Option<&Map> {
		match slot {
			Slot::Diffuse => self.diffuse_map.as_ref(),
			Slot::Normal => self.normal_map.as_ref(),
			Slot::Bump => self.bump_map.as_ref(),
			Slot::Emissive => self.emissive_map.as_ref(),
			Slot::Occlusion => self.occlusion_map.as_ref(),
			Slot::Metallic => self.metallic_map.as_ref(),
			Slot::Roughness => self.roughness_map.as_ref(),
			Slot::Specular => self.specular_map.as_ref(),
			Slot::Opacity => self.opacity_map.as_ref(),
			Slot::SpecularStrength => self.specular_strength_map.as_ref(),
			Slot::Clearcoat => self.clearcoat_map.as_ref(),
			Slot::ClearcoatRoughness => self.clearcoat_roughness_map.as_ref(),
			Slot::ClearcoatNormal => self.clearcoat_normal_map.as_ref(),
			Slot::SheenColor => self.sheen_color_map.as_ref(),
			Slot::SheenRoughness => self.sheen_roughness_map.as_ref(),
			Slot::Transmission => self.transmission_map.as_ref(),
			Slot::Thickness => self.thickness_map.as_ref(),
			Slot::Anisotropy => self.anisotropy_map.as_ref(),
			Slot::Iridescence => self.iridescence_map.as_ref(),
			Slot::IridescenceThickness => self.iridescence_thickness_map.as_ref(),
			Slot::DiffuseTransmission => self.diffuse_transmission_map.as_ref(),
			Slot::DiffuseTransmissionColor => self.diffuse_transmission_color_map.as_ref(),
		}
	}

	/// The map in `slot`, to set or change.
	pub const fn map_mut(&mut self, slot: Slot) -> &mut Option<Map> {
		match slot {
			Slot::Diffuse => &mut self.diffuse_map,
			Slot::Normal => &mut self.normal_map,
			Slot::Bump => &mut self.bump_map,
			Slot::Emissive => &mut self.emissive_map,
			Slot::Occlusion => &mut self.occlusion_map,
			Slot::Metallic => &mut self.metallic_map,
			Slot::Roughness => &mut self.roughness_map,
			Slot::Specular => &mut self.specular_map,
			Slot::Opacity => &mut self.opacity_map,
			Slot::SpecularStrength => &mut self.specular_strength_map,
			Slot::Clearcoat => &mut self.clearcoat_map,
			Slot::ClearcoatRoughness => &mut self.clearcoat_roughness_map,
			Slot::ClearcoatNormal => &mut self.clearcoat_normal_map,
			Slot::SheenColor => &mut self.sheen_color_map,
			Slot::SheenRoughness => &mut self.sheen_roughness_map,
			Slot::Transmission => &mut self.transmission_map,
			Slot::Thickness => &mut self.thickness_map,
			Slot::Anisotropy => &mut self.anisotropy_map,
			Slot::Iridescence => &mut self.iridescence_map,
			Slot::IridescenceThickness => &mut self.iridescence_thickness_map,
			Slot::DiffuseTransmission => &mut self.diffuse_transmission_map,
			Slot::DiffuseTransmissionColor => &mut self.diffuse_transmission_color_map,
		}
	}

	/// Every map it has, by slot: the viewer loads each image once.
	pub fn maps(&self) -> impl Iterator<Item = (Slot, &Map)> {
		Slot::ALL
			.into_iter()
			.filter_map(|slot| self.map(slot).map(|map| (slot, map)))
	}
}

/// Counts of what a parse read and skipped, for the viewer's status line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
	/// Vertices in the mesh (after OBJ de-indexing).
	pub vertices:  usize,
	/// Faces read (before triangulation).
	pub faces:     usize,
	/// Triangles after fan triangulation.
	pub triangles: usize,
	/// Line segments.
	pub lines:     usize,
	/// Points.
	pub points:    usize,
	/// Statements or records skipped: malformed, unsupported, or naming
	/// missing vertices.
	pub skipped:   usize,
}

/// An axis-aligned box in model space; the orbit camera frames it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
	/// Smallest coordinates.
	pub min: Vec3,
	/// Largest coordinates.
	pub max: Vec3,
}

impl Bounds {
	/// The middle of the box: where the camera looks.
	pub fn center(&self) -> Vec3 {
		self.min.midpoint(self.max)
	}

	/// Half the diagonal: the radius of the sphere the camera fits.
	pub fn radius(&self) -> f32 {
		(self.max - self.min).length() * 0.5
	}
}

impl Mesh {
	/// Bounds of every vertex an index uses; None when empty. The viewer
	/// frames the camera on them.
	pub fn bounds(&self) -> Option<Bounds> {
		let mut bounds: Option<Bounds> = None;
		for &i in &self.indices {
			let Some(&p) = self.positions.get(i as usize) else {
				continue;
			};
			match &mut bounds {
				Some(b) => {
					b.min = b.min.min(p);
					b.max = b.max.max(p);
				},
				None => bounds = Some(Bounds { min: p, max: p }),
			}
		}
		bounds
	}

	/// Whether it has no primitive; the viewer shows an empty state instead.
	pub const fn is_empty(&self) -> bool {
		self.indices.is_empty()
	}

	/// Defines this mesh's materials from MTL `text` (one of `libraries`):
	/// names it uses get the library's properties and `defined = true`; the
	/// first definition of a name wins across libraries (and over none of the
	/// inline `newmtl` blocks, which were applied first). The viewer calls it
	/// once per library it could read.
	pub fn apply_library(&mut self, text: &str) {
		let defs = obj::read_library(text.as_bytes());
		self.apply_definitions(&defs);
	}

	/// Defines the not yet defined materials `defs` name (the first
	/// definition of a name wins).
	pub(crate) fn apply_definitions(&mut self, defs: &[Material]) {
		if defs.is_empty() {
			return;
		}
		let mut by_name: HashMap<&str, &Material> = HashMap::default();
		for def in defs {
			by_name.entry(def.name.as_str()).or_insert(def);
		}
		for material in self.materials.iter_mut().filter(|m| !m.defined) {
			if let Some(def) = by_name.get(material.name.as_str()) {
				material.define_from(def);
			}
		}
	}
}

/// Index runs collected per (primitive, material) while parsing, concatenated
/// in first-appearance order by [`Groups::finish`].
#[derive(Default)]
pub struct Groups {
	/// Groups in first-appearance order.
	runs:  Vec<Group>,
	/// The group the last push went to: alternation is rare, so most pushes
	/// skip the lookup.
	last:  Option<usize>,
	/// Group position by key.
	index: HashMap<Key, usize>,
}

/// What a [`Group`] collects: a part's primitive, material, whether its
/// vertices carry texture coordinates, and its light scope.
type Key = (Primitive, Option<usize>, bool, u32);

/// One (primitive, material) run being collected.
struct Group {
	/// Its primitive, material and mapping.
	key:     Key,
	/// The indices.
	indices: Vec<u32>,
}

impl Groups {
	/// The index list for (`primitive`, `material`) with texture
	/// coordinates, created on first use.
	pub fn target(&mut self, primitive: Primitive, material: Option<usize>) -> &mut Vec<u32> {
		self.group((primitive, material, true, 0))
	}

	/// [`Groups::target`] for primitives lit by the scoped lights of
	/// [`Mesh::scopes`] entry `scope` (VRML `DirectionalLight`s).
	pub fn target_scoped(
		&mut self,
		primitive: Primitive,
		material: Option<usize>,
		scope: u32,
	) -> &mut Vec<u32> {
		self.group((primitive, material, true, scope))
	}

	/// [`Groups::target`] for primitives without texture coordinates (OBJ
	/// faces without `vt`): their part draws without the material's map.
	pub fn target_unmapped(
		&mut self,
		primitive: Primitive,
		material: Option<usize>,
	) -> &mut Vec<u32> {
		self.group((primitive, material, false, 0))
	}

	/// The index list of `key`, created on first use.
	fn group(&mut self, key: Key) -> &mut Vec<u32> {
		let found = match self.last {
			Some(i) if self.runs[i].key == key => i,
			_ => {
				let next = self.runs.len();
				let at = *self.index.entry(key).or_insert(next);
				if at == next {
					self.runs.push(Group { key, indices: Vec::new() });
				}
				at
			},
		};
		self.last = Some(found);
		&mut self.runs[found].indices
	}

	/// Every triangle index list, for normal smoothing before the merge.
	pub fn triangles(&self) -> impl Iterator<Item = &[u32]> {
		self
			.runs
			.iter()
			.filter(|g| g.key.0 == Primitive::Triangles)
			.map(|g| g.indices.as_slice())
	}

	/// Drops every index for which `keep` is false along with the rest of its
	/// primitive (a whole triangle or segment); returns how many primitives
	/// went.
	pub fn retain(&mut self, keep: impl Fn(u32) -> bool) -> usize {
		let mut dropped = 0;
		for group in &mut self.runs {
			let n = match group.key.0 {
				Primitive::Triangles => 3,
				Primitive::Lines => 2,
				Primitive::Points => 1,
			};
			let mut write = 0;
			for read in (0..group.indices.len() / n).map(|k| k * n) {
				if group.indices[read..read + n].iter().all(|&i| keep(i)) {
					group.indices.copy_within(read..read + n, write);
					write += n;
				} else {
					dropped += 1;
				}
			}
			group.indices.truncate(write);
		}
		dropped
	}

	/// The concatenated indices and their parts (empty groups dropped).
	pub fn finish(self) -> (Vec<u32>, Vec<Part>) {
		let mut groups: Vec<Group> = self
			.runs
			.into_iter()
			.filter(|g| !g.indices.is_empty())
			.collect();
		if groups.len() == 1 {
			let group = groups.pop().unwrap_or_else(|| unreachable!());
			let (primitive, material, mapped, scope) = group.key;
			let range = 0..group.indices.len() as u32;
			let part = Part { primitive, range, material, mapped, scope };
			return (group.indices, vec![part]);
		}
		let total = groups.iter().map(|g| g.indices.len()).sum();
		let mut indices = Vec::with_capacity(total);
		let mut parts = Vec::with_capacity(groups.len());
		for group in groups {
			let start = indices.len() as u32;
			indices.extend_from_slice(&group.indices);
			let (primitive, material, mapped, scope) = group.key;
			let range = start..indices.len() as u32;
			parts.push(Part { primitive, range, material, mapped, scope });
		}
		(indices, parts)
	}
}

/// Adds each triangle's area-weighted normal (the unnormalized cross product)
/// into `acc[slot(corner)]` for every corner that has a slot.
pub fn accumulate_normals<'a>(
	positions: &[Vec3],
	triangles: impl Iterator<Item = &'a [u32]>,
	acc: &mut [Vec3],
	slot: impl Fn(u32) -> Option<u32>,
) {
	for list in triangles {
		for tri in list.as_chunks::<3>().0 {
			let slots = tri.map(&slot);
			if slots.iter().all(Option::is_none) {
				continue;
			}
			let [a, b, c] = tri.map(|i| positions[i as usize]);
			let n = (b - a).cross(c - a);
			for s in slots.into_iter().flatten() {
				acc[s as usize] += n;
			}
		}
	}
}

/// A 16-bit color channel (0..=65535) as a byte.
pub fn byte16(value: f64) -> u8 {
	(value.clamp(0.0, 65_535.0) / 257.0).round() as u8
}

/// `n` scaled to unit length, or zero (flat shading) when it has none.
pub fn unit(n: Vec3) -> Vec3 {
	n.normalize_or_zero()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn groups_merge_in_first_appearance_order() {
		let mut groups = Groups::default();
		groups
			.target(Primitive::Triangles, Some(0))
			.extend([0, 1, 2]);
		groups
			.target(Primitive::Triangles, Some(1))
			.extend([3, 4, 5]);
		groups.target(Primitive::Lines, Some(1)).extend([0, 1]);
		groups
			.target(Primitive::Triangles, Some(0))
			.extend([6, 7, 8]);
		let (indices, parts) = groups.finish();
		assert_eq!(indices, [0, 1, 2, 6, 7, 8, 3, 4, 5, 0, 1]);
		assert_eq!(parts.len(), 3);
		assert_eq!(parts[0].range, 0..6);
		assert_eq!(parts[1].range, 6..9);
		assert_eq!(parts[2], Part {
			primitive: Primitive::Lines,
			range:     9..11,
			material:  Some(1),
			mapped:    true,
			scope:     0,
		});
	}

	#[test]
	fn unmapped_primitives_get_their_own_part() {
		let mut groups = Groups::default();
		groups
			.target(Primitive::Triangles, Some(0))
			.extend([0, 1, 2]);
		groups
			.target_unmapped(Primitive::Triangles, Some(0))
			.extend([3, 4, 5]);
		groups
			.target(Primitive::Triangles, Some(0))
			.extend([6, 7, 8]);
		let (indices, parts) = groups.finish();
		assert_eq!(indices, [0, 1, 2, 6, 7, 8, 3, 4, 5]);
		assert_eq!(parts.iter().map(|p| p.mapped).collect::<Vec<_>>(), [true, false]);
	}

	#[test]
	fn bounds_cover_only_indexed_vertices() {
		let mesh = Mesh {
			positions: vec![Vec3::new(0.0, 0.0, 0.0), Vec3::splat(2.0), Vec3::new(100.0, 0.0, 0.0)],
			indices: vec![0, 1],
			..Mesh::default()
		};
		let b = mesh.bounds().expect("indexed vertices");
		assert_eq!(b, Bounds { min: Vec3::ZERO, max: Vec3::splat(2.0) });
		assert_eq!(b.center(), Vec3::ONE);
		assert!((b.radius() - 3f32.sqrt()).abs() < 1e-6);
		assert_eq!(Mesh::default().bounds(), None);
	}
}
