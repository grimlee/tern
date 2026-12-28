//! What a document asks its URL loader for when a scoped sheet styles it:
//! the end of the path the style tests cover up to the computed value.

use std::{cell::RefCell, rc::Rc};

use stencil_media::SvgFonts;
use stencil_ui::{Document, ImageLimits, SCOPE_ATTR, Tag, UrlLoader, UrlResource, gfx};

/// Records every URL the document asks for and loads none.
#[derive(Default)]
struct Asked(RefCell<Vec<String>>);

impl UrlLoader for Asked {
	fn load(&self, url: &str, _limits: ImageLimits, _fonts: &SvgFonts) -> UrlResource {
		self.0.borrow_mut().push(url.to_owned());
		UrlResource::Failed
	}

	fn poll(&self, _loaded: &mut dyn FnMut(&str)) {}
}

/// The URLs a document asks its loader for while it builds a scene of one
/// `.x` box under a scope root, styled by `host` and by `program`: scoped to
/// that root, or trusted as well.
fn asked(gpu: &gfx::Gpu, host: &str, program: &str, scoped: bool) -> Vec<String> {
	let mut renderer = gfx::Renderer::new(gpu);
	let mut doc = Document::new();
	let loader = Rc::new(Asked::default());
	doc.set_url_loader(loader.clone());
	if scoped {
		doc.add_sheet("host.css", host);
		doc.replace_scoped_sheet("p", program, "s1");
	} else {
		doc.add_sheet("host.css", &format!("{host}{program}"));
	}
	doc.set_viewport(64.0, 64.0, 1.0);
	let root = doc.create(Tag::Div);
	doc.set_attr(root, SCOPE_ATTR, "s1");
	doc.append(doc.body(), root);
	let x = doc.create(Tag::Div);
	doc.add_class(x, "x");
	doc.append(root, x);
	doc.update(doc.now);
	let _ = doc.scene(gpu, &mut renderer);
	loader.0.take()
}

#[test]
fn a_scoped_sheet_makes_the_document_load_nothing() {
	let Ok(gpu) = gfx::Gpu::new() else {
		return;
	};
	const BOX: &str = "body{margin:0} .x{width:16px;height:16px;background-color:red}";
	for (host, program) in [
		// The scoped sheet's own rule, assembled from its variables.
		("", ".x{--a:ur;--b:l(/evil.png);background-image:var(--a)var(--b)}"),
		("", ".x{--a:ur;--b:l(/evil.png);mask-image:var(--a)var(--b)}"),
		// The host's rule, reading the scoped sheet's variable.
		(".x{background-image:var(--bg)}", ".x{--a:ur;--b:l(/evil.png);--bg:var(--a)var(--b)}"),
	] {
		let host = format!("{BOX}{host}");
		// As a trusted sheet it paints, and painting asks for the image.
		assert_eq!(asked(&gpu, &host, program, false), ["/evil.png"], "trusted: {program}");
		let asked = asked(&gpu, &host, program, true);
		assert!(asked.is_empty(), "{program} asked the loader for {asked:?}");
	}
}
