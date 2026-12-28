//! The keyboard cursor must not paint over the contents of either kind of
//! changed row.

use std::fs;

use serde::Deserialize;
use stencil_harness::{Session, Viewport};
use stencil_image::{Bitmap, Format, Limits, decode};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

#[test]
fn git_review_cursor_keeps_code_numbers_and_signs_visible() {
	let shots = tempfile::tempdir().unwrap();
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1440.0, height: 900.0, scale: 1.0 };
	for (dark, suffix) in [(false, ""), (true, "-dark")] {
		session
			.open("git-review-cursor", shots.path().to_owned(), viewport, dark, suffix)
			.expect("tern boots");
		for line in ["git open fixture", "git wait", "git review wip", "git wait", "key j", "key j"] {
			run(&mut session, line);
		}
		// k steps back onto the added line, then onto the removed one above it.
		for (kind, gutter) in [("add", ".kd-g.n"), ("del", ".kd-g.o")] {
			run(&mut session, "key k");
			run(&mut session, "wait 300");
			let shot = run(&mut session, &format!("shot cursor-{kind}")).expect("shot replies");
			let png = fs::read(shot["png"].as_str().expect("png path")).unwrap();
			let image = decode(Format::Png, &png, Limits::EMBEDDED).unwrap();
			for cell in [gutter, ".kd-pm", ".kd-c"] {
				let selector = format!(".gb.review .kd-r.kc.{kind} {cell}");
				let dump = run(&mut session, &format!("dump {selector}")).expect("dump");
				let bounds = <[f64; 4]>::deserialize(&dump["elements"][0]["rect"])
					.unwrap_or_else(|e| panic!("no {selector} box: {e}"));
				assert!(has_ink(&image, bounds), "{selector}{suffix} is covered by the cursor");
			}
		}
	}
}

/// Looks for ink against the cell's face, away from the border and the trailing
/// controls.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "visible pixel bounds")]
fn has_ink(image: &Bitmap, [x, y, w, h]: [f64; 4]) -> bool {
	let left = x.ceil() as u32 + 2;
	let top = y.ceil() as u32 + 2;
	let right = ((x + w).floor() as u32).min(left + 100).min(image.width);
	let bottom = (y + h).floor() as u32 - 2;
	let face = image.pixel(left, top).rgb();
	(top..bottom).any(|y| (left..right).any(|x| image.pixel(x, y).rgb().contrast(face) >= 1.5))
}
