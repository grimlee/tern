//! The text encoding macOS and iOS `WKWebView`s read a page in when the page
//! names none (no BOM, no `<meta charset>`, no Content-Type charset): UTF-8 for
//! a local file, which carries no Content-Type, else the system's default. In
//! that default (windows-1252 under Western locales) an HTML file saved as
//! UTF-8 without `<meta charset>` shows `·` as `Â·`.
//!
//! WebKit reads the default from the view's preferences as a page's bytes
//! arrive. A view sets it before each load the app starts and again as each
//! page commits, for the reloads and links that follow; a driven view sets it
//! as it decides each navigation.

use objc2::{
	msg_send,
	rc::Retained,
	runtime::{AnyClass, AnyObject},
	sel,
};
use objc2_foundation::NSString;

thread_local! {
	/// UTF-8 and the system's default, as fresh preferences hold it; `None`
	/// where WebKit lacks `_setDefaultTextEncodingName:`.
	static ENCODINGS: Option<(Retained<NSString>, Retained<NSString>)> = system_default()
		.map(|system| (NSString::from_str("UTF-8"), system));
}

/// Has `web` (a `WKWebView`, on the main thread) read the pages it loads next
/// that name no encoding in UTF-8 when they are `local` files, else in the
/// system's default.
pub fn read_unnamed_as_utf8(web: &AnyObject, local: bool) {
	ENCODINGS.with(|encodings| {
		let Some((utf8, system)) = encodings else {
			return;
		};
		let name = if local { utf8 } else { system };
		// SAFETY: `configuration` and `preferences` are a `WKWebView`'s; the
		// copy shares the view's preferences, which answer the encoding SPI
		// (`ENCODINGS` exists only where they do).
		unsafe {
			let configuration: Retained<AnyObject> = msg_send![web, configuration];
			let preferences: Retained<AnyObject> = msg_send![&*configuration, preferences];
			let current: Option<Retained<NSString>> =
				msg_send![&*preferences, _defaultTextEncodingName];
			if current.as_deref() != Some(&**name) {
				let () = msg_send![&*preferences, _setDefaultTextEncodingName: &**name];
			}
		}
	});
}

/// The default encoding of preferences nobody changed: the system's.
fn system_default() -> Option<Retained<NSString>> {
	let class = AnyClass::get(c"WKPreferences")?;
	if !class.responds_to(sel!(_setDefaultTextEncodingName:)) {
		return None;
	}
	// SAFETY: `new` makes default preferences, on the main thread as every
	// caller is; the getter exists beside the setter checked above.
	unsafe {
		let preferences: Retained<AnyObject> = msg_send![class, new];
		msg_send![&*preferences, _defaultTextEncodingName]
	}
}
