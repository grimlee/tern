//! Generates icon sets for build scripts: an enum with one variant per SVG
//! file (the kebab-case file stem in CamelCase) implementing
//! `stencil_icons::IconSet` over a `static` of each file's name, embedded
//! source, viewBox size and paint style (a root `stroke` attribute makes a
//! stroke icon, a file that paints with `currentColor` alone a fill icon, one
//! that also paints colors of its own a mixed icon, any other file a color
//! icon that keeps its own paint), plus the `stencil-ui` component impls.
//!
//! stencil-icons generates its own `Icon` with [`generate`]; an app owning
//! glyphs generates an `Icon` naming stencil-icons' glyphs and its own with
//! [`extend`], so `<i:name/>` markup reaches both through one name:
//!
//! ```ignore
//! // build.rs
//! use std::path::Path;
//! stencil_icons_build::extend(&[Path::new("svg")], "Icon");
//! // lib.rs
//! include!(concat!(env!("OUT_DIR"), "/Icon.rs"));
//! ```

use std::{
	env,
	fmt::Write as _,
	fs,
	path::{Path, PathBuf},
};

use stencil_math::Size;

/// One icon file.
struct Entry {
	/// Kebab-case name (the file stem, `<i:name/>` in markup).
	name:    String,
	/// CamelCase variant.
	variant: String,
	/// The file, absolute.
	path:    PathBuf,
}

/// What an own file says about painting it.
struct Read {
	/// The SVG itself, emitted into the generated set.
	source: String,
	/// The `viewBox` width and height.
	size:   Size,
	/// How it paints.
	style:  Style,
}

/// How an icon paints: `stencil_icons::IconStyle`'s variants, for the
/// build script and for SVG read at run time alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
	/// A root `stroke` attribute.
	Stroke,
	/// `currentColor` alone.
	Fill,
	/// `currentColor` beside colors of its own.
	Mixed,
	/// Colors of its own only.
	Color,
}

/// What [`inspect`] reads from one SVG.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inspected {
	/// The `viewBox` width and height.
	pub size:  Size,
	/// How it paints.
	pub style: Style,
}

/// Writes `$OUT_DIR/<enum_name>.rs`: `pub enum <enum_name>` with one variant
/// per `*.svg` in `svg_dirs` (embedded), `Default` being the file named
/// `default`, for the crate to `include!`. stencil-icons' own set.
///
/// # Panics
///
/// On an unreadable directory or file, a name that is not kebab-case, a name
/// in two directories, an SVG without a root `viewBox`, a missing `default`
/// file or an unwritable `OUT_DIR`: build scripts stop with the reason.
pub fn generate(svg_dirs: &[&Path], enum_name: &str, default: &str) {
	let own = entries(svg_dirs);
	assert!(
		own.iter().any(|e| e.name == default),
		"{default}.svg (the default icon) is in none of {svg_dirs:?}"
	);
	let mut s = header(enum_name, &own, &[], Some(default));
	data(&mut s, enum_name, &own);
	s.push_str("\t\t&");
	let _ = writeln!(s, "{}[self as usize]\n\t}}\n}}\n", data_name(enum_name));
	write(enum_name, &s);
}

/// Writes `$OUT_DIR/<enum_name>.rs` for the crate to `include!`.
///
/// The generated `pub enum <enum_name>` has one variant per icon of
/// stencil-icons (the `svg/` its build script names in
/// `DEP_STENCIL_ICONS_SVG`; its icons are drawn from stencil-icons' statics,
/// not embedded again) and per `*.svg` in `svg_dirs` (embedded). Relative
/// directories start at the calling crate.
///
/// It converts `From<stencil_icons::Icon>` and its `Default`
/// is `stencil_icons::Icon::default()`. An app's set: one `Icon` for markup.
///
/// # Panics
///
/// As [`generate`]; also when one of the app's names is stencil-icons', or
/// when the calling crate does not depend on stencil-icons (cargo then sets
/// no `DEP_STENCIL_ICONS_SVG`).
pub fn extend(svg_dirs: &[&Path], enum_name: &str) {
	let framework = env::var_os("DEP_STENCIL_ICONS_SVG")
		.expect("DEP_STENCIL_ICONS_SVG: the calling crate must depend on stencil-icons");
	let base = entries(&[Path::new(&framework)]);
	let own = entries(svg_dirs);
	for e in &own {
		assert!(
			base.binary_search_by(|b| b.name.cmp(&e.name)).is_err(),
			"{}: stencil-icons already has an icon named {:?}",
			e.path.display(),
			e.name
		);
	}
	let mut s = header(enum_name, &own, &base, None);
	data(&mut s, enum_name, &own);
	s.push_str("\t\tmatch self {\n");
	for b in &base {
		let _ = writeln!(
			s,
			"\t\t\tSelf::{v} => ::stencil_icons::IconSet::data(::stencil_icons::Icon::{v}),",
			v = b.variant
		);
	}
	for (at, e) in own.iter().enumerate() {
		let _ = writeln!(s, "\t\t\tSelf::{} => &{}[{at}],", e.variant, data_name(enum_name));
	}
	s.push_str("\t\t}\n\t}\n}\n\n");
	let _ = writeln!(
		s,
		"impl Default for {enum_name} {{\n\t/// `stencil_icons::Icon::default()`.\n\tfn default() \
		 -> Self {{\n\t\tSelf::from(::stencil_icons::Icon::default())\n\t}}\n}}\n"
	);
	let _ = writeln!(
		s,
		"impl From<::stencil_icons::Icon> for {enum_name} {{\n\tfn from(icon: \
		 ::stencil_icons::Icon) -> Self {{\n\t\tmatch icon {{"
	);
	for b in &base {
		let _ = writeln!(s, "\t\t\t::stencil_icons::Icon::{v} => Self::{v},", v = b.variant);
	}
	s.push_str("\t\t}\n\t}\n}\n");
	write(enum_name, &s);
}

/// The enum, `ALL`, the inherent accessors and the component impls, for the
/// `own` icons and the `base` ones (stencil-icons'), merged in name order.
fn header(enum_name: &str, own: &[Entry], base: &[Entry], default: Option<&str>) -> String {
	let mut all: Vec<(&Entry, bool)> = own
		.iter()
		.map(|e| (e, true))
		.chain(base.iter().map(|e| (e, false)))
		.collect();
	all.sort_by(|a, b| a.0.name.cmp(&b.0.name));
	let mut s = String::from("// @generated by stencil-icons-build; do not edit.\n\n");
	s.push_str("/// Every icon, by name: one variant per SVG file. `ui!` maps `<i:chev-r/>`\n");
	s.push_str("/// style tags to the variants of the `Icon` in scope.\n");
	let derives = if default.is_some() {
		"Clone, Copy, Debug, Default, PartialEq, Eq, Hash"
	} else {
		"Clone, Copy, Debug, PartialEq, Eq, Hash"
	};
	let _ = writeln!(s, "#[derive({derives})]\npub enum {enum_name} {{");
	for (e, mine) in &all {
		if *mine {
			let file = e
				.path
				.file_name()
				.and_then(|f| f.to_str())
				.unwrap_or_default();
			let _ = writeln!(s, "\t/// `{}` (`{file}`).", e.name);
		} else {
			let _ = writeln!(s, "\t/// `{}` (stencil-icons).", e.name);
		}
		if default == Some(e.name.as_str()) {
			s.push_str("\t#[default]\n");
		}
		let _ = writeln!(s, "\t{},", e.variant);
	}
	let _ = writeln!(
		s,
		"}}\n\nimpl {enum_name} {{\n\t/// Every icon, in name order.\n\tpub const ALL: &[Self] = &["
	);
	for (e, _) in &all {
		let _ = writeln!(s, "\t\tSelf::{},", e.variant);
	}
	s.push_str("\t];\n\n");
	for (doc, name, ty) in [
		("The kebab-case name (the file stem; `<i:name/>` in markup).", "name", "&'static str"),
		("The standalone SVG document.", "source", "&'static str"),
		("The `viewBox` width and height.", "size", "::stencil_icons::Size"),
		("How it paints (`stencil_icons::IconStyle`).", "style", "::stencil_icons::IconStyle"),
		(
			"The icon as a `stencil_icons::AnyIcon`, for widgets taking any set.",
			"any",
			"::stencil_icons::AnyIcon",
		),
	] {
		let _ = writeln!(
			s,
			"\t/// {doc}\n\tpub fn {name}(self) -> {ty} \
			 {{\n\t\t::stencil_icons::IconSet::{name}(self)\n\t}}\n"
		);
	}
	s.push_str("}\n\n");
	let _ = writeln!(s, "::stencil_icons::icon_component!({enum_name});\n");
	s
}

/// The `static` of the `own` icons' data and the start of
/// `impl IconSet` (through `fn data`'s opening brace).
fn data(s: &mut String, enum_name: &str, own: &[Entry]) {
	let _ = writeln!(
		s,
		"/// The data of `{enum_name}`'s own icons, in name order.\nstatic {}: \
		 [::stencil_icons::IconData; {}] = [",
		data_name(enum_name),
		own.len()
	);
	for e in own {
		let Read { source, size: Size { w, h }, style } = read(&e.path);
		let _ = writeln!(
			s,
			"\t::stencil_icons::IconData {{\n\t\tname:   {:?},\n\t\tsource: {source:?},\n\t\tsize:   \
			 ::stencil_icons::Size::new({w:?}, {h:?}),\n\t\tstyle:  \
			 ::stencil_icons::IconStyle::{style:?},\n\t}},",
			e.name
		);
	}
	s.push_str("];\n\n");
	let _ = writeln!(
		s,
		"impl ::stencil_icons::IconSet for {enum_name} {{\n\tfn data(self) -> &'static \
		 ::stencil_icons::IconData {{"
	);
}

/// The data `static`'s name: `ICON_DATA` for `Icon`.
fn data_name(enum_name: &str) -> String {
	format!("{}_DATA", enum_name.to_ascii_uppercase())
}

/// Writes the generated source.
fn write(enum_name: &str, source: &str) {
	let out =
		Path::new(&env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join(format!("{enum_name}.rs"));
	fs::write(&out, source).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
}

/// The icon files in `dirs`, in name order, checking their names.
fn entries(dirs: &[&Path]) -> Vec<Entry> {
	let mut entries = Vec::new();
	for dir in dirs {
		println!("cargo:rerun-if-changed={}", dir.display());
		for item in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
			let path = item.expect("readable svg dir entry").path();
			if path.extension().is_some_and(|ext| ext == "svg") {
				entries.push(entry(path));
			}
		}
	}
	entries.sort_by(|a, b| a.name.cmp(&b.name));
	for pair in entries.windows(2) {
		assert!(
			pair[0].name != pair[1].name,
			"{} and {} name the same icon",
			pair[0].path.display(),
			pair[1].path.display()
		);
	}
	entries
}

/// Names one icon file.
fn entry(path: PathBuf) -> Entry {
	let name = path
		.file_stem()
		.and_then(|s| s.to_str())
		.expect("UTF-8 file name")
		.to_owned();
	assert!(
		!name.is_empty()
			&& name
				.bytes()
				.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
		"{}: icon file names are kebab-case",
		path.display()
	);
	let variant = name
		.split('-')
		.map(|part| {
			let mut chars = part.chars();
			chars
				.next()
				.map_or_default(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
		})
		.collect();
	Entry { name, variant, path }
}

/// Reads and checks one icon file.
fn read(path: &Path) -> Read {
	let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
	let Inspected { size, style } =
		inspect(&source).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
	Read { source, size, style }
}

/// The `viewBox` size and paint style of a standalone SVG, by the rules the
/// generated sets follow.
///
/// # Errors
/// Not XML, no `<svg>` root, no `viewBox` on it, or a `viewBox` that is not
/// four numbers with a positive width and height.
pub fn inspect(source: &str) -> Result<Inspected, String> {
	let options = stencil_xml::ParsingOptions { allow_dtd: true, ..Default::default() };
	let doc = stencil_xml::Document::parse_with_options(source, options)
		.map_err(|e| format!("not XML: {e}"))?;
	let root = doc.root_element();
	if !root.has_tag_name("svg") {
		return Err("no <svg> root".to_owned());
	}
	let view_box = root
		.attribute("viewBox")
		.ok_or("the root needs a viewBox")?;
	let numbers = view_box
		.split(|c: char| c.is_ascii_whitespace() || c == ',')
		.filter(|s| !s.is_empty())
		.map(str::parse)
		.collect::<Result<Vec<f32>, _>>()
		.map_err(|_| format!("bad viewBox {view_box:?}"))?;
	let [_, _, w, h] = numbers[..] else {
		return Err(format!("viewBox needs four numbers, got {view_box:?}"));
	};
	if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
		return Err(format!("viewBox needs a positive width and height, got {view_box:?}"));
	}
	let paint = Paint::of(&doc);
	let style = if root.attribute("stroke").is_some() {
		Style::Stroke
	} else if !paint.current {
		Style::Color
	} else if paint.own {
		Style::Mixed
	} else {
		Style::Fill
	};
	Ok(Inspected { size: Size { w, h }, style })
}

/// The paint an SVG's `fill`, `stroke`, `stop-color` and `flood-color`
/// attributes and declarations (`style` attributes and `<style>` sheets)
/// name.
#[derive(Default)]
struct Paint {
	/// Some are `currentColor`.
	current: bool,
	/// Some are a color of the file's own: not `currentColor`, `none`,
	/// `inherit` or `transparent`.
	own:     bool,
}

impl Paint {
	fn of(doc: &stencil_xml::Document<'_>) -> Self {
		let mut paint = Self::default();
		for node in doc.descendants().filter(stencil_xml::Node::is_element) {
			for attr in node.attributes() {
				match attr.name() {
					"style" => paint.declarations(attr.value()),
					name => paint.see(name, attr.value()),
				}
			}
			if node.has_tag_name("style") {
				for text in node.children().filter_map(|child| child.text()) {
					paint.declarations(text);
				}
			}
		}
		paint
	}

	/// The `name: value` declarations of CSS text `css`.
	fn declarations(&mut self, css: &str) {
		for declaration in css.split([';', '{', '}']) {
			if let Some((name, value)) = declaration.split_once(':') {
				self.see(name.trim(), value);
			}
		}
	}

	fn see(&mut self, name: &str, value: &str) {
		const PAINTS: [&str; 4] = ["fill", "stroke", "stop-color", "flood-color"];
		const NEUTRAL: [&str; 3] = ["none", "inherit", "transparent"];
		if !PAINTS.contains(&name) {
			return;
		}
		let value = value.trim();
		if value.eq_ignore_ascii_case("currentColor") {
			self.current = true;
		} else if !NEUTRAL.iter().any(|n| value.eq_ignore_ascii_case(n)) {
			self.own = true;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{Style, data, entry, inspect};

	#[test]
	fn generated_data_embeds_svg_text_not_the_build_input_path() {
		let path = std::path::absolute("../icons/svg/file.svg").unwrap();
		let svg = std::fs::read_to_string(&path).unwrap();
		let mut generated = String::new();
		data(&mut generated, "Icon", &[entry(path.clone())]);
		assert!(generated.contains(&format!("{svg:?}")));
		assert!(!generated.contains(path.to_str().unwrap()));
	}

	#[test]
	fn names_become_camel_case_variants() {
		assert_eq!(entry("svg/chev-r.svg".into()).variant, "ChevR");
		assert_eq!(entry("svg/heading-1.svg".into()).variant, "Heading1");
	}

	#[test]
	#[should_panic(expected = "kebab-case")]
	fn names_must_be_kebab_case() {
		entry("svg/Chev_R.svg".into());
	}

	fn style(svg: &str) -> Style {
		inspect(svg).unwrap_or_else(|e| panic!("{svg}: {e}")).style
	}

	#[test]
	fn paint_of_its_own_beside_current_color_is_mixed() {
		let v = r#"<svg viewBox="0 0 16 16">"#;
		assert_eq!(
			style(&format!(r##"{v}<path fill="currentColor"/><path fill="#c70007"/></svg>"##)),
			Style::Mixed
		);
		assert_eq!(
			style(&format!(r#"{v}<path fill="currentColor"/><path fill="none"/></svg>"#)),
			Style::Fill
		);
		assert_eq!(
			style(&format!(
				"{v}<style>.a {{ fill: currentColor }} .b {{ stop-color: #fff }}</style></svg>"
			)),
			Style::Mixed
		);
		assert_eq!(style(&format!(r#"{v}<path style="fill:#e0249a"/></svg>"#)), Style::Color);
	}

	#[test]
	fn any_well_formed_root_reads() {
		let color = inspect(
			"<?xml version='1.0'?>\n<!-- <svg viewBox='nope'> -->\n<svg \
			 xmlns='http://www.w3.org/2000/svg' viewBox = '0\t0\n16,16'><rect width='16' \
			 height='16' fill='#e0559b'/></svg>",
		)
		.unwrap();
		assert_eq!((color.style, color.size.w, color.size.h), (Style::Color, 16.0, 16.0));
		assert_eq!(
			style("<svg\n  viewBox='0 0 24 24'\n  stroke = \"currentColor\"><path d='M1 1'/></svg>"),
			Style::Stroke
		);
		assert!(
			inspect(r#"<svg viewBox="0 0 0 16"/>"#)
				.unwrap_err()
				.contains("positive")
		);
		assert!(
			inspect(r#"<svg viewBox="0 0 16"/>"#)
				.unwrap_err()
				.contains("four numbers")
		);
		assert_eq!(inspect("<path/>").unwrap_err(), "no <svg> root");
		assert!(
			inspect("<svg viewBox='0 0 1 1'>")
				.unwrap_err()
				.starts_with("not XML")
		);
	}
}
