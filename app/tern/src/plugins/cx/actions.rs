//! Palette discovery and ordinary action dispatch shared with Carly.

use mlua::{UserData, UserDataMethods};
use serde_json::{Value, json};
use tern_plugins::api::json::from_json;

use super::{Shared, borrow};
use crate::{
	plugins::ops::actions::{matches, rows, run},
	view::{Tern, commands::Command, keymap},
};

/// The scoped palette and keymap context.
pub(super) struct ActionsCx<'a> {
	/// The scoped window.
	pub(super) app: Shared<'a>,
}

impl UserData for ActionsCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("list", |lua, cx, query: Option<String>| {
			let mut app = borrow(&cx.app)?;
			from_json(lua, &Value::Array(list(&mut app, query.as_deref())))
		});
		methods.add_method("describe", |lua, cx, id: String| {
			let mut app = borrow(&cx.app)?;
			let row = list(&mut app, None)
				.into_iter()
				.find(|row| row["id"] == id)
				.ok_or_else(|| {
					mlua::Error::runtime(stencil_i18n::tr!(
						"cli.plugins_cx_actions.unknown_action",
						id = stencil_i18n::Arg::display(&id),
					))
				})?;
			from_json(lua, &row)
		});
		methods.add_method("keys", |lua, _, ()| from_json(lua, &keys()));
		methods.add_method("run", |_, cx, (id, args): (String, Option<mlua::Table>)| {
			let mut app = borrow(&cx.app)?;
			run(&mut app, &id, arguments(args)?.as_ref()).map_err(mlua::Error::runtime)
		});
	}
}

/// Lists palette actions with current availability and effective bindings.
pub fn list(app: &mut Tern, query: Option<&str>) -> Vec<Value> {
	let block = crate::plugins::focused_block(app).map(str::to_owned);
	let available = crate::plugins::palette_commands(app, block.as_deref());
	let map = keymap::current();
	let query = query.unwrap_or("").to_lowercase();
	rows(app)
		.into_iter()
		.filter(|row| matches(row, &query))
		.map(|mut row| {
			let id = row["id"].as_str().unwrap_or_default().to_owned();
			let bound: Vec<_> = id
				.parse::<keymap::Action>()
				.ok()
				.map_or_default(|action| map.keys(&action).map(keymap::spelled).collect());
			row["keys"] = json!(bound);
			row["available"] = json!(Command::from_id(&id).map_or_else(
				|| available.iter().any(|command| command.action == id) || row.get("chord").is_some(),
				|command| command.available(app)
			));
			if let Some(plugin) = id.strip_prefix("plugin.").and_then(|s| s.split('.').next()) {
				row["plugin"] = json!(plugin);
			}
			row
		})
		.collect()
}

/// Returns each effective chord's actions in focus-resolution priority order.
fn keys() -> Value {
	let map = keymap::current();
	let mut rows = serde_json::Map::new();
	for (chords, actions) in map.binds() {
		rows.insert(
			keymap::spelled(chords),
			json!(actions.iter().map(ToString::to_string).collect::<Vec<_>>()),
		);
	}
	Value::Object(rows)
}

fn arguments(args: Option<mlua::Table>) -> mlua::Result<Option<Value>> {
	args
		.map(|table| tern_plugins::api::json::to_json_at(&mlua::Value::Table(table), "args"))
		.transpose()
}

/// Keeps the shortcut's named keymap actions beside shared palette dispatch.
pub fn shortcut(app: &mut Tern, name: &str, args: Option<mlua::Table>) -> mlua::Result<()> {
	if args.is_none()
		&& !name.starts_with("plugin.")
		&& Command::from_id(name).is_none()
		&& name.parse::<keymap::Action>().is_ok()
	{
		return crate::view::keys::named(app, name).map_err(mlua::Error::runtime);
	}
	run(app, name, arguments(args)?.as_ref())
		.map(|_| ())
		.map_err(mlua::Error::runtime)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn actions_list_and_exact_labels_share_dispatch() {
		let settings = crate::settings::Settings {
			confirm_close: crate::settings::ConfirmClose::Never,
			..Default::default()
		};
		let mut app = Tern::new(crate::session::Session::new(settings, std::env::temp_dir(), true));
		let rows = list(&mut app, Some("new tab"));
		assert!(rows.iter().any(|row| row["id"] == "new_tab"));
		let row = list(&mut app, None)
			.into_iter()
			.find(|row| row["id"] == "new_tab")
			.unwrap();
		assert!(row["available"].is_boolean());
		assert!(row["keys"].is_array());
		let label = row["label"].as_str().unwrap();
		assert_eq!(run(&mut app, label, None).unwrap(), format!("Ran {label}."));
		assert!(
			run(&mut app, "not_registered", None)
				.unwrap_err()
				.starts_with("Unknown action")
		);
		assert!(keys().is_object());
	}

	#[test]
	fn actions_query_matches_all_words_without_matching_other_fields() {
		let row = json!({"id": "new_tab", "label": "New Tab", "group": "Tern",
			"icon": "secret"});
		assert!(matches(&row, "new tern"));
		assert!(matches(&row, ""));
		assert!(!matches(&row, "new missing"));
		assert!(!matches(&row, "secret"));
	}
}
