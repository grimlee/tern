//! Active locale, catalog registration, and runtime overlays.

use std::{
	cell::RefCell,
	collections::BTreeSet,
	sync::{
		Arc, LazyLock,
		atomic::{AtomicU64, Ordering},
	},
};

use parking_lot::RwLock;
use stencil_hash::HashMap;

use crate::{
	Arg, Catalog, Direction, LanguagePref, Locale, fmt::NumberSeparators, format_message,
	pseudo_localize,
};

thread_local! {
	static THREAD_LOCALE: RefCell<Option<Locale>> = const { RefCell::new(None) };
}

static STATE: LazyLock<RwLock<State>> = LazyLock::new(|| RwLock::new(State::default()));
static REVISION: AtomicU64 = AtomicU64::new(0);

type Overlay = HashMap<String, HashMap<Locale, HashMap<String, String>>>;
type Callback = Arc<dyn Fn(&Locale) + Send + Sync>;

#[derive(Default)]
pub(crate) struct State {
	process:       Locale,
	harness:       Option<Locale>,
	pinned:        Option<Locale>,
	system:        Vec<Locale>,
	separators:    Option<NumberSeparators>,
	catalogs:      Vec<&'static Catalog>,
	overlays:      Overlay,
	callbacks:     Vec<(u64, Callback)>,
	next_callback: u64,
}

impl State {
	fn active(&self) -> &Locale {
		self
			.harness
			.as_ref()
			.or(self.pinned.as_ref())
			.unwrap_or(&self.process)
	}

	pub(crate) fn overlay(&self, domain: &str, locale: &Locale, key: &str) -> Option<&str> {
		let domain = self.overlays.get(domain)?;
		locale
			.fallback_tags()
			.find_map(|tag| domain.get(tag)?.get(key).map(String::as_str))
	}
}

pub(crate) fn with_active<R>(f: impl FnOnce(&Locale, &State) -> R) -> R {
	THREAD_LOCALE.with(|local| {
		let state = STATE.read();
		let local = local.borrow();
		f(local.as_ref().unwrap_or_else(|| state.active()), &state)
	})
}

/// Returns the active translation locale after thread and process overrides.
pub fn active_locale() -> Locale {
	with_active(|locale, _| locale.clone())
}

/// Returns the active locale every thread shares, whatever [`with_locale`]
/// scope the caller runs in. It changes only along with [`revision`], so
/// values cached by that revision may depend on it.
pub fn process_locale() -> Locale {
	STATE.read().active().clone()
}

/// Returns the reading direction of the active locale.
pub fn direction() -> Direction {
	with_active(|locale, _| locale.direction())
}

/// Returns whether the active locale reads right to left.
pub fn is_rtl() -> bool {
	direction().is_rtl()
}

/// Returns the process-wide generation of localization state.
pub fn revision() -> u64 {
	REVISION.load(Ordering::Acquire)
}

fn bump_revision() {
	REVISION.fetch_add(1, Ordering::Release);
}

fn change_locale(update: impl FnOnce(&mut State) -> bool) {
	let notice = {
		let mut state = STATE.write();
		let before = (!state.callbacks.is_empty()).then(|| state.active().clone());
		if !update(&mut state) {
			return;
		}
		bump_revision();
		before.filter(|before| before != state.active()).map(|_| {
			(
				state.active().clone(),
				state
					.callbacks
					.iter()
					.map(|(_, cb)| cb.clone())
					.collect::<Vec<_>>(),
			)
		})
	};
	if let Some((locale, callbacks)) = notice {
		for callback in callbacks {
			callback(&locale);
		}
	}
}

fn replace<T: PartialEq>(current: &mut T, value: T) -> bool {
	if *current == value {
		false
	} else {
		*current = value;
		true
	}
}

/// Sets the process locale, below harness and pinned overrides in priority.
pub fn set_locale(locale: Locale) {
	change_locale(|state| replace(&mut state.process, locale));
}

/// Stores ordered OS language preferences, ignoring invalid and duplicate tags.
pub fn set_system_locales<I, S>(tags: I)
where
	I: IntoIterator<Item = S>,
	S: AsRef<str>,
{
	let mut locales = Vec::new();
	for tag in tags {
		if let Ok(locale) = Locale::parse(tag.as_ref())
			&& !locales.contains(&locale)
		{
			locales.push(locale);
		}
	}
	if replace(&mut STATE.write().system, locales) {
		bump_revision();
	}
}

/// Returns the current ordered OS language preferences.
pub fn system_locales() -> Vec<Locale> {
	STATE.read().system.clone()
}

/// Resolves a language preference and sets the process locale to the result.
pub fn apply_preference(pref: &LanguagePref) -> Locale {
	let locale = pref.resolve(&system_locales(), &available_locales());
	set_locale(locale.clone());
	locale
}

/// Pins a locale above process preferences and below the harness override.
pub fn pin(locale: Locale) {
	change_locale(|state| replace(&mut state.pinned, Some(locale)));
}

/// Returns the pinned locale, if any.
pub fn pinned() -> Option<Locale> {
	STATE.read().pinned.clone()
}

/// Sets or clears the harness override, which takes precedence over a pin.
pub fn set_harness_locale(locale: Option<Locale>) {
	change_locale(|state| replace(&mut state.harness, locale));
}

/// Runs a closure with a thread-local locale, restoring it even during
/// unwinding. This temporary setting does not change the process revision or
/// notify observers.
pub fn with_locale<R>(locale: Locale, f: impl FnOnce() -> R) -> R {
	struct Restore(Option<Locale>);
	impl Drop for Restore {
		fn drop(&mut self) {
			THREAD_LOCALE.with(|local| {
				local.replace(self.0.take());
			});
		}
	}
	let _restore = Restore(THREAD_LOCALE.with(|local| local.replace(Some(locale))));
	f()
}

/// Sets or clears the system punctuation override for the active locale.
pub fn set_system_separators(sep: Option<NumberSeparators>) {
	if replace(&mut STATE.write().separators, sep) {
		bump_revision();
	}
}

/// Returns the configured system punctuation override.
pub fn system_separators() -> Option<NumberSeparators> {
	STATE.read().separators
}

pub(crate) fn separators_for(locale: &Locale) -> Option<NumberSeparators> {
	with_active(|active, state| state.separators.filter(|_| active == locale))
}

/// Registers a compiled catalog for translation lookup by domain.
pub fn register_catalog(catalog: &'static Catalog) {
	let mut state = STATE.write();
	if !state
		.catalogs
		.iter()
		.any(|&known| std::ptr::eq(known, catalog))
	{
		state.catalogs.push(catalog);
	}
}

/// Returns the compiled catalogs that have been registered.
pub fn registered_catalogs() -> Vec<&'static Catalog> {
	STATE.read().catalogs.clone()
}

/// Lists locales present in registered catalogs and disk overlays, plus
/// English.
pub fn available_locales() -> Vec<Locale> {
	let (mut locales, catalogs) = {
		let state = STATE.read();
		let locales = state
			.overlays
			.values()
			.flat_map(|domain| domain.keys())
			.cloned()
			.collect::<BTreeSet<_>>();
		(locales, state.catalogs.clone())
	};
	locales.insert(Locale::EN);
	for catalog in catalogs {
		locales.extend(catalog.locales());
	}
	locales.into_iter().collect()
}

/// Looks up and formats a known message in a named catalog or its overlay.
pub fn lookup_domain(
	domain: &str,
	locale: &Locale,
	key: &str,
	args: &[(&str, Arg<'_>)],
) -> Option<String> {
	let (overlay, catalogs) = {
		let state = STATE.read();
		let overlay = state.overlay(domain, locale, key).map(str::to_owned);
		let catalogs = if overlay.is_none() {
			state
				.catalogs
				.iter()
				.copied()
				.filter(|catalog| catalog.domain() == domain)
				.collect::<Vec<_>>()
		} else {
			Vec::new()
		};
		(overlay, catalogs)
	};
	// A catalog can initialize and register itself here, after dropping
	// STATE.read().
	let pattern = overlay.as_deref().or_else(|| {
		catalogs
			.into_iter()
			.find_map(|catalog| catalog.compiled(locale, key))
	})?;
	Some(if locale.is_pseudo() {
		format_message(locale, &pseudo_localize(pattern, locale.is_rtl()), args)
	} else {
		format_message(locale, pattern, args)
	})
}

/// Merges native disk overlays and returns the number of entries read.
///
/// Accepts `<dir>/<locale>.toml` with top-level domain tables, or
/// `<dir>/<locale>/<domain>.toml` with keys relative to the domain.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_overlay_dir(dir: &std::path::Path) -> std::io::Result<usize> {
	use std::{ffi::OsStr, fs};

	use crate::{bundle::disk, parse::parse_toml_catalog};

	let mut overlays = Overlay::default();
	let mut count = 0;
	let mut dirs = Vec::new();
	for entry in disk::entries(dir)? {
		let path = entry.path();
		let kind = entry.file_type()?;
		if kind.is_dir() {
			dirs.push(path);
		} else if kind.is_file() && path.extension() == Some(OsStr::new("toml")) {
			let Some(locale) = disk::locale(&path, path.file_stem()) else {
				continue;
			};
			let text = fs::read_to_string(&path)?;
			let messages =
				parse_toml_catalog(&text).map_err(|error| disk::invalid_data(&path, error))?;
			for (path, message) in messages {
				if let Some((domain, key)) = path.split_once('.') {
					overlays
						.entry(domain.to_owned())
						.or_default()
						.entry(locale.clone())
						.or_default()
						.insert(key.to_owned(), message);
					count += 1;
				}
			}
		}
	}
	for path in dirs {
		let Some(locale) = disk::locale(&path, path.file_name()) else {
			continue;
		};
		for entry in disk::entries(&path)? {
			let path = entry.path();
			if !entry.file_type()?.is_file() || path.extension() != Some(OsStr::new("toml")) {
				continue;
			}
			let Some(domain) = path.file_stem().and_then(OsStr::to_str) else {
				tracing::warn!(path = %path.display(), "ignoring invalid catalog domain name");
				continue;
			};
			let text = fs::read_to_string(&path)?;
			let messages =
				parse_toml_catalog(&text).map_err(|error| disk::invalid_data(&path, error))?;
			count += messages.len();
			if !messages.is_empty() {
				overlays
					.entry(domain.to_owned())
					.or_default()
					.entry(locale.clone())
					.or_default()
					.extend(messages);
			}
		}
	}
	if count != 0 {
		let mut state = STATE.write();
		for (domain, locales) in overlays {
			let target = state.overlays.entry(domain).or_default();
			for (locale, messages) in locales {
				target.entry(locale).or_default().extend(messages);
			}
		}
		bump_revision();
	}
	Ok(count)
}

/// Removes all disk overlays.
pub fn clear_overlays() {
	let mut state = STATE.write();
	if !state.overlays.is_empty() {
		state.overlays.clear();
		bump_revision();
	}
}

/// A change subscription that disconnects when dropped.
#[must_use = "dropping the guard disconnects the locale change callback"]
pub struct ChangeGuard(u64);

impl Drop for ChangeGuard {
	fn drop(&mut self) {
		let mut state = STATE.write();
		if let Some(index) = state.callbacks.iter().position(|(id, _)| *id == self.0) {
			let (_, removed) = state.callbacks.remove(index);
			drop(state);
			drop(removed);
		}
	}
}

/// Subscribes to changes of the process-wide effective locale.
/// Callbacks are invoked outside the state lock and may access localization
/// state.
pub fn on_change(cb: impl Fn(&Locale) + Send + Sync + 'static) -> ChangeGuard {
	let mut state = STATE.write();
	let id = state.next_callback;
	state.next_callback += 1;
	state.callbacks.push((id, Arc::new(cb)));
	ChangeGuard(id)
}

#[cfg(test)]
mod tests {
	use parking_lot::Mutex;

	use super::*;

	#[test]
	fn global_priority_subscriptions_generations_and_overlays() {
		static CATALOG: Catalog = Catalog::new("state-test", "item.label\0title\0", &[
			("en", "Label\0Title\0"),
			("es-MX", "\u{1}\0Título\0"),
		]);
		let pinned = Locale::parse("es-MX").unwrap();
		let events = Arc::new(Mutex::new(Vec::new()));
		let shared = events.clone();
		let guard = on_change(move |locale| {
			assert_eq!(active_locale(), *locale);
			shared.lock().push(locale.clone());
		});
		register_catalog(&CATALOG);
		let before = revision();
		set_system_locales(["!invalid", "es_MX.UTF-8", "es-MX", "en"]);
		assert_eq!(system_locales(), [pinned.clone(), Locale::EN]);
		assert_eq!(apply_preference(&LanguagePref::Auto), pinned);
		pin(pinned.clone());
		assert!(revision() > before);
		assert_eq!(self::pinned(), Some(pinned.clone()));
		set_locale(Locale::EN);
		assert_eq!(active_locale(), pinned);
		set_harness_locale(Some(Locale::AR_XB));
		assert!(is_rtl());
		let scoped = revision();
		with_locale(Locale::EN_XA, || {
			assert_eq!(active_locale(), Locale::EN_XA);
			let panic =
				std::panic::catch_unwind(|| with_locale(Locale::EN, || panic!("restore on unwind")));
			assert!(panic.is_err());
			assert_eq!(active_locale(), Locale::EN_XA);
			assert_eq!(process_locale(), Locale::AR_XB);
		});
		assert_eq!(revision(), scoped);
		assert_eq!(active_locale(), Locale::AR_XB);
		set_harness_locale(None);
		assert_eq!(*events.lock(), [pinned.clone(), Locale::AR_XB, pinned.clone()]);
		drop(guard);
		set_harness_locale(Some(Locale::EN_XA));
		set_harness_locale(None);
		assert_eq!(events.lock().len(), 3);

		let sep = NumberSeparators { decimal: '/', group: None };
		set_system_separators(Some(sep));
		assert_eq!(system_separators(), Some(sep));
		assert_eq!(crate::fmt::format_float(&pinned, 1234.5, None), "1234/5");
		set_system_separators(None);

		#[cfg(not(target_arch = "wasm32"))]
		{
			let root = tempfile::tempdir().unwrap();
			std::fs::write(root.path().join("es-MX.toml"), "[state-test.item]\nlabel = 'Flat'")
				.unwrap();
			let nested = root.path().join("es-MX");
			std::fs::create_dir(&nested).unwrap();
			std::fs::write(nested.join("state-test.toml"), "[item]\nlabel = 'Anidado {name}'")
				.unwrap();
			let generation = revision();
			assert_eq!(load_overlay_dir(root.path()).unwrap(), 2);
			assert!(revision() > generation);
			assert_eq!(CATALOG.get("item.label"), "Anidado {name}");
			assert_eq!(
				lookup_domain("state-test", &pinned, "item.label", &[("name", "Ada".into())])
					.as_deref(),
				Some("Anidado Ada")
			);
			clear_overlays();
			assert_eq!(CATALOG.get("item.label"), "Label");
		}
	}
}
