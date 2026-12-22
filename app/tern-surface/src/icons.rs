//! The shared icon table (`docs/src/elements/data.md`): icon names and
//! roles to Tern's icons.
//!
//! Names and roles resolve to Tern's icon set (`stencil-tern-icons`: the
//! framework's glyphs and `app/tern-icons/svg`); `provider:<id>` names a
//! model provider's logo by omp's provider id ([`named`]). Icon glyphs inside
//! text arrive as Nerd Font codepoints in `icon` spans and render in the
//! Nerd-patched mono face instead ([`crate::text`]). A plugin package's own
//! icons resolve ([`resolve`]) while an owner holds them ([`PackageIcons`]).

use std::{
	collections::HashMap,
	fmt,
	sync::{
		LazyLock,
		atomic::{AtomicU64, Ordering},
	},
};

use parking_lot::Mutex;
use stencil_icons::AnyIcon;
use tern_icons::Icon;

/// The prefix of a package icon's name ([`package_key`]).
const PACKAGE: &str = "package:";
/// Most package icons one owner holds: a host's 64 plugins with 8 each fit.
const OWNER_MAX: usize = 1024;
/// Most bytes of icon files one process keeps. A file's data stays once
/// drawn (`AnyIcon` is a `'static` reference), so only a stream of distinct
/// files, such as a host sending new ones without end, reaches this.
const FILES_MAX: usize = 64 << 20;

/// Package icons by [`package_key`], held by their owners. Std `HashMap`:
/// the keys come from remote hosts' catalogs.
static PACKAGES: LazyLock<Mutex<Packages>> = LazyLock::new(Mutex::default);
/// The next [`PackageIcons`] owner.
static NEXT_OWNER: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Packages {
	/// Every icon file made drawable, by the hash of its SVG: one copy per
	/// file, whichever plugins name it.
	files:  HashMap<u64, AnyIcon>,
	/// Bytes of SVG in [`Self::files`].
	bytes:  usize,
	/// The icons some owner holds, by key, with how many owners do.
	live:   HashMap<String, (AnyIcon, usize)>,
	/// Each owner's keys.
	owners: HashMap<u64, Vec<String>>,
}

impl Packages {
	/// Holds `key` for one more owner; false when `svg` cannot be an icon.
	fn hold(&mut self, key: &str, svg: &str) -> bool {
		if let Some((_, owners)) = self.live.get_mut(key) {
			*owners += 1;
			return true;
		}
		let hash = stencil_hash::stable_hash(svg.as_bytes());
		let icon = if let Some(icon) = self.files.get(&hash) {
			*icon
		} else {
			if self.bytes + svg.len() > FILES_MAX {
				tracing::warn!(%key, "too many plugin icon files; this one draws as a puzzle");
				return false;
			}
			match AnyIcon::leak(format!("{PACKAGE}{hash:016x}"), svg.to_owned()) {
				Ok(icon) => {
					self.bytes += svg.len();
					self.files.insert(hash, icon);
					icon
				},
				Err(error) => {
					tracing::warn!(%key, %error, "unusable plugin icon");
					return false;
				},
			}
		};
		self.live.insert(key.to_owned(), (icon, 1));
		true
	}

	/// Lets go of `key` for one owner; the last drops its parsed drawing.
	fn release(&mut self, key: &str) {
		let Some((icon, owners)) = self.live.get_mut(key) else {
			return;
		};
		*owners -= 1;
		if *owners > 0 {
			return;
		}
		let icon = *icon;
		self.live.remove(key);
		if !self.live.values().any(|(other, _)| *other == icon) {
			stencil_icons::forget(icon);
		}
	}
}

/// The package icons one owner draws (a host's catalog, a window's
/// plugin): they [`resolve`] while some owner holds them, and dropping the
/// owner lets its icons go.
pub struct PackageIcons(u64);

impl Default for PackageIcons {
	fn default() -> Self {
		Self(NEXT_OWNER.fetch_add(1, Ordering::Relaxed))
	}
}

impl fmt::Debug for PackageIcons {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_tuple("PackageIcons").field(&self.0).finish()
	}
}

impl PackageIcons {
	/// Holds exactly `icons`, each `(plugin, name, svg)`, letting go of the
	/// rest. An SVG that is not an icon draws as a puzzle.
	pub fn set<'a>(&mut self, icons: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) {
		let mut packages = PACKAGES.lock();
		let mut keys: Vec<String> = Vec::new();
		for (plugin, name, svg) in icons {
			if keys.len() == OWNER_MAX {
				tracing::warn!(plugin, "too many plugin icons; the rest draw as puzzles");
				break;
			}
			let key = package_key(plugin, name, svg);
			if !keys.contains(&key) && packages.hold(&key, svg) {
				keys.push(key);
			}
		}
		// Released after the new ones are held, so an unchanged icon keeps its
		// parse.
		for key in packages.owners.insert(self.0, keys).unwrap_or_default() {
			packages.release(&key);
		}
	}
}

impl Drop for PackageIcons {
	fn drop(&mut self) {
		let mut packages = PACKAGES.lock();
		for key in packages.owners.remove(&self.0).unwrap_or_default() {
			packages.release(&key);
		}
	}
}

/// The name plugin `plugin`'s own icon `name` with SVG `svg` goes by:
/// `package:<plugin>/<name>/<hash of svg>`, so an edited file is a new name.
#[must_use]
pub fn package_key(plugin: &str, name: &str, svg: &str) -> String {
	format!("{PACKAGE}{plugin}/{name}/{:016x}", stencil_hash::stable_hash(svg.as_bytes()))
}

/// The icon `name` draws: a held package icon for a `package:` name
/// ([`PackageIcons`]), else Tern's ([`named`]).
#[must_use]
pub fn resolve(name: &str) -> Option<AnyIcon> {
	if name.starts_with(PACKAGE) {
		return PACKAGES.lock().live.get(name).map(|(icon, _)| *icon);
	}
	named(name).map(Icon::any)
}

/// omp's icon names (its `symbols.ts` keys without the `icon.`/`status.`
/// prefix, and common aliases) that differ from Tern's.
const ALIASES: &[(&str, Icon)] = &[
	("success", Icon::Check),
	("done", Icon::Check),
	("error", Icon::X),
	("failed", Icon::X),
	("warning", Icon::Warn),
	("pending", Icon::Clock),
	("running", Icon::Activity),
	("aborted", Icon::Stop),
	("cancelled", Icon::Stop),
	("disabled", Icon::Minus),
	("model", Icon::Sparkle),
	("plan", Icon::List),
	("goal", Icon::Pin),
	("precise", Icon::Crosshair),
	("loop", Icon::Redo),
	("git", Icon::Branch),
	("pr", Icon::Merge),
	("tokens", Icon::Hash),
	// The context meter's boundaries (`context.speculation`,
	// `context.compaction`).
	("speculation", Icon::Selection),
	("compaction", Icon::Wand),
	("context", Icon::Layers),
	("cost", Icon::Hash),
	("time", Icon::Clock),
	("omp", Icon::AppOmp),
	("hermes", Icon::AppHermes),
	("claude", Icon::AppClaude),
	("codex", Icon::AppCodex),
	("agents", Icon::User),
	("agent", Icon::User),
	("job", Icon::Run),
	("cache", Icon::Database),
	("input", Icon::Download),
	("output", Icon::Send),
	("host", Icon::Laptop),
	("session", Icon::History),
	("worktree", Icon::Tree),
	("bash", Icon::Terminal),
	("shell", Icon::Terminal),
	("python", Icon::AppPython),
	("edit", Icon::Pen),
	("write", Icon::Pen),
	("read", Icon::Doc),
	("web", Icon::Globe),
	("url", Icon::Link),
	("todo", Icon::List),
	("task", Icon::Layers),
	("thinking", Icon::Sparkle),
	("settings", Icon::Sliders),
	// Settings pages (omp's `tab.*` symbols).
	("appearance", Icon::Ink),
	("interaction", Icon::Keyboard),
	("memory", Icon::Brain),
	("tools", Icon::Wand),
	("tasks", Icon::List),
	("providers", Icon::Server),
	("plugins", Icon::Box),
	("advisor", Icon::Sparkle),
	// Picker heads and scopes.
	("git-branch", Icon::Branch),
	("git-commit", Icon::Commit),
	("git-pull-request", Icon::Merge),
	("circle-dot", Icon::Info),
	("sessions", Icon::Message),
	("sparkles", Icon::Sparkle),
	// Slash-command icons (omp's `SlashCommandIconName`) not named after a
	// Tern icon.
	("action", Icon::Terminal),
	("extension", Icon::Puzzle),
	("computer", Icon::Monitor),
	("stats", Icon::Chart),
	("news", Icon::Newspaper),
	("export", Icon::Open),
	("restart", Icon::Revert),
	("compress", Icon::Shrink),
	("handoff", Icon::Forward),
	("question", Icon::Help),
	("pencil", Icon::Pen),
	("folderMove", Icon::FolderGo),
	("folderPlus", Icon::FolderPlus),
	("folderMinus", Icon::FolderMinus),
	("hammer", Icon::AppHammer),
	("prewalk", Icon::Footprints),
	("jobs", Icon::Run),
	// Plan review's tools (an `omp.btn`'s click).
	("copyPlan", Icon::Copy),
	("externalEditor", Icon::Pen),
	("signIn", Icon::LogIn),
	("signOut", Icon::LogOut),
	("fast", Icon::Bolt),
	("voice", Icon::Mic),
	("rule", Icon::Scale),
	("skill", Icon::Lightbulb),
	("mcp", Icon::Plug),
	// The generic tool glyph (`icon.extensionTool`), as an unknown tool role.
	("extensionTool", Icon::Plug),
	// Status segments (`omp.status.<id>`) without an explicit icon.
	("path", Icon::Folder),
	("token_total", Icon::Hash),
	("time_spent", Icon::Clock),
];

/// omp provider ids without a logo of their own, and the logo of the same
/// brand they show.
const PROVIDERS: &[(&str, Icon)] = &[
	("apple", Icon::ProviderAppleIntelligence),
	("bedrock-mantle", Icon::ProviderAmazonBedrock),
	("cloudflare-workers-ai", Icon::ProviderCloudflareAiGateway),
	// Google's branding rules group the AI Ultra plan's models under the Gemini
	// spark.
	("google-ai-ultra", Icon::ProviderGemini),
	("opencode-go", Icon::ProviderOpencode),
];

/// Role suffixes (the segment after `omp.tool.`, else the second segment) and
/// their icons.
const ROLES: &[(&str, Icon)] = &[
	("bash", Icon::Terminal),
	("shell", Icon::Terminal),
	("eval", Icon::Code),
	("python", Icon::AppPython),
	("edit", Icon::Pen),
	("write", Icon::FilePlus),
	("changes", Icon::FilesPen),
	("apply_patch", Icon::Diff),
	("ast-edit", Icon::Wand),
	("ast_edit", Icon::Wand),
	("read", Icon::Doc),
	("grep", Icon::Search),
	("search", Icon::Search),
	("find", Icon::Sparkle),
	("glob", Icon::Search),
	("ls", Icon::Folder),
	("web", Icon::Globe),
	("web_search", Icon::Globe),
	("fetch", Icon::Globe),
	("browser", Icon::Globe),
	("todo", Icon::ListChecks),
	("task", Icon::Users),
	("agent_control", Icon::Send),
	("ask", Icon::Message),
	("plan_mode", Icon::Clipboard),
	("review", Icon::Shield),
	("compaction", Icon::Minimize),
	("memory", Icon::Brain),
	("proc", Icon::Activity),
	("wait", Icon::Timer),
	("lsp", Icon::Braces),
	("irc", Icon::Message),
	("notebook", Icon::Doc),
	("image", Icon::Image),
	("user", Icon::User),
	("assistant", Icon::Sparkle),
	("thinking", Icon::Sparkle),
	("think", Icon::Sparkle),
	("welcome", Icon::AppOmp),
	("skill", Icon::Bolt),
	("summary", Icon::History),
	("context", Icon::Layers),
	("jobs", Icon::Run),
	// Transcript: the error frame, custom/hook messages. Advisor notes bring
	// their severity's icon in their head row.
	("error", Icon::XCircle),
	("custom", Icon::Box),
	("hook", Icon::Link),
];

/// The icon for a displayed tool name in the compact agent tray.
pub(crate) fn for_tool_label(label: &str) -> Icon {
	fn letters(name: &str) -> impl Iterator<Item = u8> {
		name
			.bytes()
			.filter(|b| !matches!(b, b' ' | b'-' | b'_'))
			.map(|b| b.to_ascii_lowercase())
	}

	ROLES
		.iter()
		.find(|(role, _)| letters(role).eq(letters(label)))
		.map_or(Icon::Plug, |(_, icon)| *icon)
}

/// Command lens families (the segment after `lens.` in a block's role) and
/// their icons.
const LENSES: &[(&str, Icon)] = &[
	("git", Icon::Branch),
	("gh", Icon::Merge),
	("jj", Icon::Commit),
	("files", Icon::Folder),
	("view", Icon::File),
	("search", Icon::Search),
	("rust", Icon::AppHammer),
	("build", Icon::AppHammer),
	("js", Icon::AppNode),
	("py", Icon::AppPython),
	("go", Icon::AppGo),
	("sys", Icon::Cpu),
	("net", Icon::Globe),
	("docker", Icon::AppDocker),
	("k8s", Icon::Box),
	("tf", Icon::Layers),
	("cloud", Icon::Server),
	("docs", Icon::Doc),
];

/// The icon named `name`.
///
/// Tern's own name (`terminal`, `chev-r`), a provider's logo
/// (`provider:anthropic`, `provider:llama.cpp`), an omp alias (`success`,
/// `icon.folder`, `status.error`), else, for omp's tool symbols
/// (`tool.webSearch`), the icon of that tool's role ([`for_role`]).
pub fn named(name: &str) -> Option<Icon> {
	if let Some(id) = name.strip_prefix("provider:") {
		return provider(id);
	}
	let short = name.rsplit('.').next().unwrap_or(name);
	catalog(|file| file.cmp(short))
		.or_else(|| {
			ALIASES
				.iter()
				.find(|(alias, _)| *alias == short)
				.map(|(_, icon)| *icon)
		})
		.or_else(|| {
			let tool = name.strip_prefix("tool.")?;
			Some(
				ROLES
					.iter()
					.find(|(role, _)| camel_names(tool, role))
					.map_or(Icon::Plug, |(_, icon)| *icon),
			)
		})
}

/// Whether omp's camel-case symbol name `camel` (`webSearch`) is the
/// snake-case role `snake` (`web_search`).
fn camel_names(camel: &str, snake: &str) -> bool {
	let mut rest = snake.bytes();
	camel.bytes().all(|b| {
		if b.is_ascii_uppercase() {
			rest.next() == Some(b'_') && rest.next() == Some(b.to_ascii_lowercase())
		} else {
			rest.next() == Some(b)
		}
	}) && rest.next().is_none()
}

/// The generated catalog is in file-name order. Compare against its names
/// directly, including when a provider id needs normalization.
fn catalog(mut compare: impl FnMut(&str) -> std::cmp::Ordering) -> Option<Icon> {
	let index = Icon::ALL
		.binary_search_by(|icon| compare(icon.name()))
		.ok()?;
	Some(Icon::ALL[index])
}

/// The logo of the model provider omp calls `id`: `provider-<id>` with every
/// character but a letter or digit as `-` (`llama.cpp` → `provider-llama-cpp`),
/// else the logo [`PROVIDERS`] lends it.
fn provider(id: &str) -> Option<Icon> {
	let kebab = |b: u8| {
		if b.is_ascii_alphanumeric() {
			b.to_ascii_lowercase()
		} else {
			b'-'
		}
	};
	catalog(|file| match file.strip_prefix("provider-") {
		Some(slug) => slug.bytes().cmp(id.bytes().map(kebab)),
		None => file.cmp("provider-"),
	})
	.or_else(|| {
		PROVIDERS
			.iter()
			.find(|(p, _)| *p == id)
			.map(|(_, icon)| *icon)
	})
}

/// The icon a node's `role` implies (`omp.tool.bash` → terminal,
/// `lens.git.log` → branch), if any. Every lens role has one: an unknown
/// family reads as a terminal command.
pub fn for_role(role: &str) -> Option<Icon> {
	if let Some(lens) = role.strip_prefix("lens.") {
		let family = lens.split('.').next().unwrap_or(lens);
		return Some(
			LENSES
				.iter()
				.find(|(f, _)| *f == family)
				.map_or(Icon::Terminal, |(_, icon)| *icon),
		);
	}
	let mut parts = role.split('.').skip(1);
	let tool = if role.starts_with("omp.tool.") {
		parts.nth(1)
	} else {
		parts.next()
	};
	tool
		.and_then(|t| ROLES.iter().find(|(r, _)| *r == t).map(|(_, icon)| *icon))
		.or_else(|| role.starts_with("omp.tool").then_some(Icon::Plug))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn package_icons_resolve_while_an_owner_holds_them() {
		const OLD: &str = "<svg viewBox='0 0 16 16' stroke='currentColor'><path d='M2 8h12'/></svg>";
		const NEW: &str = "<svg viewBox='0 0 16 16' stroke='currentColor'><path d='M8 2v12'/></svg>";
		const OTHER: &str =
			"<svg viewBox='0 0 16 16'><rect width='16' height='16' fill='red'/></svg>";
		let (old, new, other) = (
			package_key("owned-a", "mark", OLD),
			package_key("owned-a", "mark", NEW),
			package_key("owned-b", "logo", OTHER),
		);
		let mut window = PackageIcons::default();
		let mut host = PackageIcons::default();
		window.set([("owned-a", "mark", OLD)]);
		host.set([("owned-a", "mark", OLD), ("owned-b", "logo", OTHER)]);
		assert!(resolve(&old).is_some());

		host.set([("owned-a", "mark", NEW), ("owned-b", "logo", OTHER)]);
		assert!(resolve(&old).is_some(), "the window still holds the old file");
		assert!(resolve(&new).is_some());
		drop(window);
		assert_eq!(resolve(&old), None, "the last owner let it go");
		assert!(resolve(&other).is_some(), "another owner's reload leaves this one's icons");

		let mut broken = PackageIcons::default();
		broken.set([("owned-c", "x", "<svg/>")]);
		assert_eq!(resolve(&package_key("owned-c", "x", "<svg/>")), None);
		drop(host);
		assert_eq!(resolve(&other), None);
		assert_eq!(resolve("folder"), Some(Icon::Folder.any()));
	}

	#[test]
	fn roles_resolve_by_tool_then_fall_back_to_the_generic_tool_icon() {
		assert_eq!(for_role("omp.tool.bash"), Some(Icon::Terminal));
		assert_eq!(for_role("omp.tool.bash.output"), Some(Icon::Terminal));
		assert_eq!(for_role("omp.tool.mystery"), Some(Icon::Plug));
		assert_eq!(for_role("omp.user"), Some(Icon::User));
		assert_eq!(for_role("omp.status.model"), None);
	}

	#[test]
	fn lens_roles_resolve_by_family_and_fall_back_to_the_terminal() {
		assert_eq!(for_role("lens.git.log"), Some(Icon::Branch));
		assert_eq!(for_role("lens.sys.ps"), Some(Icon::Cpu));
		assert_eq!(for_role("lens.jj"), Some(Icon::Commit));
		assert_eq!(for_role("lens.mystery.thing"), Some(Icon::Terminal));
		assert_eq!(for_role("lens."), Some(Icon::Terminal));
	}

	#[test]
	fn every_alias_applies() {
		let dead: Vec<_> = ALIASES
			.iter()
			.filter(|(alias, icon)| {
				Icon::ALL.iter().any(|i| i.name() == *alias) || named(alias) != Some(*icon)
			})
			.map(|(alias, _)| *alias)
			.collect();
		assert!(dead.is_empty(), "aliases shadowed by an icon name or an earlier alias: {dead:?}");
	}

	#[test]
	fn omp_tool_symbols_fall_back_to_their_role_then_the_generic_tool() {
		// An alias still wins.
		assert_eq!(named("tool.bash"), Some(Icon::Terminal));
		assert_eq!(named("tool.webSearch"), Some(Icon::Globe));
		assert_eq!(named("tool.lsp"), Some(Icon::Braces));
		assert_eq!(named("tool.gl"), Some(Icon::Plug));
		// Only tool symbols fall back.
		assert_eq!(named("icon.mystery"), None);
		assert!(!camel_names("webSearchX", "web_search"));
		assert!(!camel_names("web", "web_search"));
	}

	#[test]
	fn providers_resolve_by_omp_id_then_by_brand() {
		assert_eq!(named("provider:anthropic"), Some(Icon::ProviderAnthropic));
		// Dots in omp's id are dashes in the file name, not icon prefixes.
		assert_eq!(named("provider:llama.cpp"), Some(Icon::ProviderLlamaCpp));
		assert_eq!(named("provider:LLAMA_CPP"), Some(Icon::ProviderLlamaCpp));
		assert_eq!(named("provider:apple"), Some(Icon::ProviderAppleIntelligence));
		assert_eq!(named("provider:google-ai-ultra"), Some(Icon::ProviderGemini));
		assert_eq!(named("provider:opencode-go"), Some(Icon::ProviderOpencode));
		assert_eq!(named("provider:opencode-zen"), Some(Icon::ProviderOpencodeZen));
		// No logo: the mark draws its initials.
		assert_eq!(named("provider:g0i"), None);
		assert_eq!(named("provider:"), None);
	}

	#[test]
	fn every_provider_alias_applies() {
		let dead: Vec<_> = PROVIDERS
			.iter()
			.filter(|(id, _)| {
				Icon::ALL
					.iter()
					.any(|i| i.name() == format!("provider-{id}"))
			})
			.map(|(id, _)| *id)
			.collect();
		assert!(dead.is_empty(), "provider aliases shadowed by a logo of their own: {dead:?}");
	}

	#[test]
	fn names_accept_tern_names_and_omp_aliases() {
		assert_eq!(named("chev-r"), Some(Icon::ChevR));
		assert_eq!(named("lock"), Some(Icon::Lock));
		assert_eq!(named("package"), Some(Icon::Package));
		assert_eq!(named("status.error"), Some(Icon::X));
		assert_eq!(named("icon.folder"), Some(Icon::Folder));
		assert_eq!(named("nope"), None);
	}

	/// Every icon of omp's `/debug` menu (`DEBUG_TOOLS` in
	/// `packages/coding-agent/src/debug/menu.ts`): its rows send these names.
	#[test]
	fn every_omp_debug_menu_icon_resolves() {
		const NAMES: &[&str] = &[
			"folder",
			"gauge",
			"flame",
			"package",
			"ram",
			"list",
			"computer",
			"terminal",
			"stethoscope",
			"broadcast",
			"wave",
			"bug",
			"export",
			"eraser",
		];
		let missing: Vec<_> = NAMES.iter().filter(|n| named(n).is_none()).collect();
		assert!(missing.is_empty(), "unresolved debug menu icons: {missing:?}");
	}

	/// Every name in omp's `SlashCommandIconName`
	/// (`packages/tui/src/theme/symbols.ts`): each slash command sends one
	/// (default `action`) for its autocomplete row.
	#[test]
	fn every_omp_slash_command_icon_resolves() {
		const NAMES: &[&str] = &[
			"action",
			"prompt",
			"extension",
			"settings",
			"gear",
			"shield",
			"wave",
			"compass",
			"inbox",
			"swap",
			"expand",
			"computer",
			"eye",
			"todo",
			"stats",
			"news",
			"keyboard",
			"export",
			"clipboard",
			"share",
			"broadcast",
			"globe",
			"copy",
			"plus",
			"restart",
			"eraser",
			"trash",
			"compress",
			"vibrate",
			"handoff",
			"history",
			"question",
			"rocket",
			"stethoscope",
			"redo",
			"bug",
			"memory",
			"pencil",
			"folderMove",
			"folderPlus",
			"folderMinus",
			"hammer",
			"power",
			"cart",
			"model",
			"plan",
			"prewalk",
			"goal",
			"precise",
			"pause",
			"loop",
			"session",
			"jobs",
			"gauge",
			"context",
			"agents",
			"branch",
			"tree",
			"signIn",
			"signOut",
			"advisor",
			"host",
			"package",
			"fast",
			"voice",
			"tools",
			"rule",
			"skill",
			"mcp",
			"pin",
		];
		let missing: Vec<_> = NAMES.iter().filter(|n| named(n).is_none()).collect();
		assert!(missing.is_empty(), "unresolved slash-command icons: {missing:?}");
	}
}
