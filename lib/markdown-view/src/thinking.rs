//! The turning thinking face of an inline tag's pill (`.md-pill i`).
//!
//! Its painter turns it rather than a CSS animation, which would go on while
//! the pill is scrolled out of view.

use stencil_ui::{Document, ImageKey, NodeId, PaintCx, Painted, gfx};

/// One turn of the face: 15 square frames of 42 px side by side, without a
/// background. Made from Twemoji's art (`THIRD-PARTY-NOTICES.txt`).
const TURN: &[u8] = include_bytes!("../images/thinking.webp");

/// How long a turn takes (ms of document time).
const TURN_MS: f64 = 1000.0;

/// [`TURN`] in a document, uploaded once for all its pills.
#[derive(Clone, Copy)]
struct Turn {
	/// The pixels, owned by the document's body.
	image:  ImageKey,
	/// How many frames they hold.
	frames: u32,
}

impl Turn {
	/// The one `doc` holds, decoded for its first pill.
	fn of(doc: &mut Document) -> Self {
		let body = doc.body();
		if let Some(turn) = doc.state::<Self>(body) {
			return *turn;
		}
		let pixels = stencil_media::codec()
			.decode(TURN)
			.expect("the compiled-in face decodes");
		let frames = pixels.width / pixels.height;
		let image = doc.add_mipmapped_image_for(body, gfx::ImageData {
			width:  pixels.width,
			height: pixels.height,
			format: gfx::ImageFormat::Rgba8Premul,
			bytes:  bytemuck::cast_vec(pixels.data),
		});
		let turn = Self { image, frames };
		doc.set_state(body, turn);
		turn
	}
}

impl Painted for Turn {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let Some(image) = cx.image(self.image) else {
			return;
		};
		let step = TURN_MS / f64::from(self.frames);
		let shown = if cx.doc.reduced_motion {
			0.0
		} else {
			// The slack keeps a wake a rounding short of its step on it.
			let shown = (cx.now / step + 1e-6).floor();
			if cx.in_view(cx.content) {
				cx.request_frame_at((shown + 1.0) * step);
			}
			shown
		};
		let frame = (shown % f64::from(self.frames)) as f32;
		let cell = cx.content.raw();
		let turn = gfx::Rect::new(
			frame.mul_add(-cell.w, cell.x),
			cell.y,
			cell.w * self.frames as f32,
			cell.h,
		);
		cx.scene.push_clip(cell, gfx::Radii::ZERO);
		cx.scene
			.image(turn, gfx::Radii::ZERO, image, 1.0, cx.image_sampling());
		cx.scene.pop_clip();
	}
}

/// Draws the face in `el`, turning while it is in view; still under reduced
/// motion.
pub fn attach(doc: &mut Document, el: NodeId) {
	let turn = Turn::of(doc);
	doc.set_painted(el, turn);
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Document, Tag, gfx};

	use super::attach;

	/// A frame is due for the face only while it can be seen turning.
	#[test]
	fn the_face_rests_out_of_view_and_under_reduced_motion() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			".pane{width:100px;height:100px;overflow:auto}.face{width:14px;height:14px}.tall{height:\
			 1000px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(200.0, 200.0, 1.0);
		let [pane, face, tall] = ["pane", "face", "tall"].map(|class| {
			let el = doc.create(Tag::Div);
			doc.add_class(el, class);
			el
		});
		let body = doc.body();
		doc.append(body, pane);
		doc.append(pane, face);
		doc.append(pane, tall);
		attach(&mut doc, face);
		// When the next frame is due after everything due by `now` ran.
		let mut due = |doc: &mut Document, now: f64| {
			for _ in 0..3 {
				doc.update(now);
				doc.scene(&gpu, &mut renderer);
			}
			doc.next_timer_due().map(f64::round)
		};
		assert_eq!(due(&mut doc, 0.0), Some(67.0), "a turn a second in 15 steps");
		assert_eq!(due(&mut doc, 1000.0), Some(1067.0));
		doc.set_scroll(pane, 0.0, 500.0);
		assert_eq!(due(&mut doc, 1200.0), None, "scrolled out of view");
		doc.set_scroll(pane, 0.0, 0.0);
		assert_eq!(due(&mut doc, 5000.0), Some(5067.0), "back in view");
		doc.set_reduced_motion(true);
		assert_eq!(due(&mut doc, 6000.0), None, "reduced motion");
		doc.set_reduced_motion(false);
		assert_eq!(due(&mut doc, 7000.0), Some(7067.0), "motion allowed again");
	}
}
