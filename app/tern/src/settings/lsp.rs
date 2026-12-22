//! Preferences for installed language servers (Settings › Files & Editor ›
//! Language Servers).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use stencil_lsp::{LspConfig, ServerOverride};
use stencil_settings::settings;

/// The longest idle timeout Settings and `settings.json` keep, in seconds.
pub const MAX_IDLE_TIMEOUT_SECS: u32 = 60 * 60;

/// Language Server Protocol (LSP) preferences.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspSettings {
	/// Start installed language servers on the file's host when a supported file
	/// opens.
	pub enabled:         bool = true,
	/// Show inline type and parameter inlay hints when LSP is enabled.
	pub inlay_hints:     bool = true,
	/// Color code with the server's semantic tokens (types, calls, fields,
	/// constants) over the grammar's highlighting when LSP is enabled.
	pub semantic_tokens: bool = true,
	/// Show hover documentation popovers when LSP is enabled.
	pub hover:           bool = true,
	/// Show LSP autocomplete popups when LSP is enabled.
	pub completion:      bool = true,
	/// Show LSP diagnostics (squiggles, gutter dots, scrollbar ticks) when LSP
	/// is enabled.
	pub diagnostics:     bool = true,
	/// Show signature help while typing function call arguments when LSP is
	/// enabled.
	pub signature_help:  bool = true,
	/// Seconds to keep a language server running after its last file or plugin
	/// query closes (0 stops it immediately).
	pub idle_timeout_secs: u32 = 60,
	/// Quick custom server command overrides editable in Settings
	/// (semicolon-separated `lang=command [args...]`, e.g. `rust=rust-analyzer;
	/// python=basedpyright-langserver --stdio`).
	pub custom_commands: String,
	/// Structured per-language / per-server overrides in `settings.json`.
	pub servers:         BTreeMap<String, ServerOverride>,
}

impl LspSettings {
	/// Keeps the idle timeout at most [`MAX_IDLE_TIMEOUT_SECS`].
	pub fn clamp(&mut self) {
		self.idle_timeout_secs = self.idle_timeout_secs.min(MAX_IDLE_TIMEOUT_SECS);
	}

	/// Converts user preferences into the wire [`LspConfig`] sent to file hubs.
	#[must_use]
	pub fn to_lsp_config(&self) -> LspConfig {
		let mut servers = self.servers.clone();
		for entry in self.custom_commands.split([';', '\n']) {
			let entry = entry.trim();
			let Some((lang, rhs)) = entry.split_once('=') else {
				continue;
			};
			let lang = lang.trim();
			let mut parts = rhs.split_whitespace();
			let Some(cmd) = parts.next() else {
				continue;
			};
			if lang.is_empty() {
				continue;
			}
			let args: Vec<String> = parts.map(str::to_owned).collect();
			let server = servers.entry(lang.to_owned()).or_default();
			server.command = Some(cmd.to_owned());
			server.args = Some(args);
		}
		LspConfig {
			enabled: self.enabled,
			inlay_hints: self.inlay_hints,
			hover: self.hover,
			completion: self.completion,
			diagnostics: self.diagnostics,
			signature_help: self.signature_help,
			idle_timeout_secs: u64::from(self.idle_timeout_secs),
			servers,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn missing_preferences_enable_installed_servers_but_an_explicit_opt_out_survives() {
		let missing: LspSettings = serde_json::from_str("{}").unwrap();
		let off: LspSettings = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
		assert!(missing.to_lsp_config().enabled);
		assert!(!off.to_lsp_config().enabled);
	}

	#[test]
	fn language_commands_override_server_launch() {
		let custom = LspSettings {
			servers: BTreeMap::from([(String::from("rust"), ServerOverride {
				disabled: true,
				initialization_options: Some(serde_json::json!({"checkOnSave": false})),
				..ServerOverride::default()
			})]),
			custom_commands: String::from(
				"rust=/usr/local/bin/ra; python=pylsp --check-parent-process",
			),
			..LspSettings::default()
		};
		let cfg = custom.to_lsp_config();
		assert!(cfg.enabled);
		assert_eq!(cfg.servers["rust"].command.as_deref(), Some("/usr/local/bin/ra"));
		assert!(cfg.servers["rust"].args.as_ref().is_some_and(Vec::is_empty));
		assert!(cfg.servers["rust"].disabled);
		assert_eq!(
			cfg.servers["rust"].initialization_options,
			custom.servers["rust"].initialization_options
		);
		assert_eq!(cfg.servers["python"].command.as_deref(), Some("pylsp"));
		assert_eq!(cfg.servers["python"].args, Some(vec![String::from("--check-parent-process")]));
	}
}
