//! Locale negotiation, compiled and runtime catalogs, and localized formatting.

/// Runtime-loadable translation bundles.
pub mod bundle;
/// Statically compiled translation catalogs.
pub mod catalog;
pub mod fmt;
pub mod format;
/// Language tags, preferences, and display metadata.
pub mod locale;
pub mod parse;
pub mod plural;
pub mod state;

pub use bundle::Bundle;
pub use catalog::Catalog;
pub use fmt::{
	ListStyle, NumberSeparators, format_bytes, format_float, format_int, format_list,
	format_percent, format_uint, separators,
};
pub use format::{
	Arg, FormatError, MessageSchema, VarKind, format_message, format_message_cow, pseudo_localize,
	validate_message,
};
pub use locale::{
	Direction, LanguagePref, Locale, LocaleMeta, ParseLocaleError, known_locales, negotiate,
};
pub use parse::{
	CatalogEntries, ParseCatalogError, parse_json_catalog, parse_json_entries, parse_toml_catalog,
	parse_toml_entries,
};
pub use plural::{PluralCategory, PluralOperands, cardinal, ordinal};
#[cfg(not(target_arch = "wasm32"))]
pub use state::load_overlay_dir;
pub use state::{
	ChangeGuard, active_locale, apply_preference, available_locales, clear_overlays, direction,
	is_rtl, lookup_domain, on_change, pin, pinned, process_locale, register_catalog,
	registered_catalogs, revision, set_harness_locale, set_locale, set_system_locales,
	set_system_separators, system_locales, system_separators, with_locale,
};

/// A case-insensitive key for filtering UI labels. Turkish searches also
/// accept an ASCII i for both dotted and dotless I, so English shortcuts
/// and aliases still match. Never use this for display or identity.
pub fn search_key(text: &str) -> String {
	if !text.contains(['ı', 'İ']) || !state::with_active(|locale, _| locale.language() == "tr") {
		return text.to_lowercase();
	}
	text.replace(['ı', 'İ'], "i").to_lowercase()
}

/// The per-character form for finders that retain source indices for
/// highlighting. Unicode lowercasing alone expands İ to i plus a dot.
#[inline]
pub fn search_lowercase(c: char) -> std::char::ToLowercase {
	if matches!(c, 'ı' | 'İ') && state::with_active(|locale, _| locale.language() == "tr") {
		'i'.to_lowercase()
	} else {
		c.to_lowercase()
	}
}

/// Defines a static catalog and translation helpers in the invoking module.
///
/// `files` lists locale files relative to the invoking crate's manifest
/// directory. Each gives every message a `[key]` table with one line per
/// language, so a new string touches one file:
///
/// ```toml
/// [menu.edit]
/// en = "&Edit"
/// fr = "&Édition"
/// ```
///
/// The files compile into the [`Catalog`]'s columns; a malformed file, or a key
/// or translation given twice, fails the build.
///
/// ```ignore
/// stencil_i18n::catalog! {
/// 	domain: "stencil-editor",
/// 	files: ["locales/data.toml", "locales/media.toml"],
/// }
/// ```
#[macro_export]
macro_rules! catalog {
	(domain: $domain:expr, files: [$($file:literal),+ $(,)?] $(,)?) => {
		/// The compiled translations for this domain.
		pub static CATALOG: $crate::Catalog = $crate::__compile!($crate, $domain, [$($file),+]);

		/// Registers the catalog eagerly, without requiring a translation lookup.
		pub fn init() {
			$crate::register_catalog(&CATALOG);
		}

		/// Looks up a message for the active locale.
		pub fn t(key: &str) -> ::std::borrow::Cow<'static, str> {
			CATALOG.get(key)
		}

		/// Formats a message with named arguments for the active locale.
		pub fn tf(key: &str, args: &[(&str, $crate::Arg<'_>)]) -> ::std::string::String {
			CATALOG.format(key, args)
		}

		/// Looks up a message for the given locale, without substituting arguments.
		pub fn t_for(locale: &$crate::Locale, key: &str) -> ::std::borrow::Cow<'static, str> {
			CATALOG.get_for(locale, key)
		}

		/// Formats a message with named arguments for the given locale.
		pub fn tf_for(locale: &$crate::Locale, key: &str, args: &[(&str, $crate::Arg<'_>)]) -> ::std::string::String {
			CATALOG.format_for(locale, key, args)
		}

		/// Returns whether the active locale or a fallback contains the key.
		pub fn has(key: &str) -> bool {
			CATALOG.has(key)
		}
	};
}

/// Translates through the calling crate's `i18n` module, or through `@module`.
///
/// Use `tr!("key")` for a borrowed lookup or `tr!("key", name = value)` to
/// format.
#[allow(clippy::crate_in_macro_def, reason = "the caller supplies its own i18n module")]
#[macro_export]
macro_rules! tr {
	(@$module:path, $key:expr, $($name:ident = $value:expr),+ $(,)?) => {{
		use $module as __stencil_i18n;
		__stencil_i18n::tf($key, &[$((stringify!($name), $crate::Arg::from($value))),+])
	}};
	(@$module:path, $key:expr $(,)?) => {{
		use $module as __stencil_i18n;
		__stencil_i18n::t($key)
	}};
	($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
		$crate::tr!(@crate::i18n, $key, $($name = $value),+)
	};
	($key:expr $(,)?) => {
		$crate::tr!(@crate::i18n, $key)
	};
}

#[doc(hidden)]
pub use stencil_i18n_macros::compile as __compile;

#[cfg(test)]
mod i18n {
	crate::catalog! {
		domain: "i18n-macro-test",
		files: ["fixtures/catalog.toml"],
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn catalog_and_translation_macros_in_default_and_explicit_modules() {
		use crate::i18n as translations;
		translations::init();
		assert!(
			registered_catalogs()
				.iter()
				.any(|&catalog| std::ptr::eq(catalog, &translations::CATALOG))
		);
		let de = Locale::parse("de").unwrap();
		with_locale(de.clone(), || {
			assert!(matches!(tr!("title"), std::borrow::Cow::Borrowed("Titel")));
			assert_eq!(tr!("hello", name = "Ada", count = 2), "Hallo Ada, 2!");
			assert_eq!(tr!(@translations, "title",), "Titel");
			assert_eq!(tr!(@crate::i18n, "hello", name = "Ada", count = 3,), "Hallo Ada, 3!");
			assert!(translations::has("title"));
			assert!(!translations::has("unknown"));
		});
		assert_eq!(translations::t_for(&Locale::EN, "title"), "Title");
		assert_eq!(
			translations::tf_for(&de, "hello", &[("name", "Ada".into()), ("count", 1.into())]),
			"Hallo Ada, 1!"
		);
		assert!(translations::CATALOG.validate().is_ok());
	}
}
