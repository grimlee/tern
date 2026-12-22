//! Read-only code queries on local files, independent of editor panes.

use std::{
	path::Path,
	rc::Rc,
	time::{Duration, Instant},
};

use mlua::{AnyUserData, Lua, UserData, UserDataMethods, Value};
use serde_json::json;
use tern_plugins::replica::cap::authorize;

use super::{Caller, Shared, borrow, cap::Grants};
use crate::{plugins::pending, session::hosts::LOCAL};

pub(super) struct LspCx<'a> {
	pub(super) app:    Shared<'a>,
	pub(super) caller: Rc<Caller>,
}

fn coordinate(value: Value) -> mlua::Result<usize> {
	match value {
		Value::Integer(n) if n >= 1 => Ok(n as usize),
		Value::Number(n) if n >= 1.0 && n.fract() == 0.0 => Ok(n as usize),
		_ => Err(mlua::Error::runtime(stencil_i18n::tr!("cli.plugins_cx_lsp.position").into_owned())),
	}
}

impl LspCx<'_> {
	fn query(
		&self,
		lua: &Lua,
		method: &str,
		path: String,
		line: Value,
		col: Value,
		include_declaration: bool,
	) -> mlua::Result<AnyUserData> {
		let mut app = borrow(&self.app)?;
		if let Caller::Plugin(plugin) = self.caller.as_ref() {
			let approved = app.session.plugin_approvals(LOCAL, plugin, "window");
			let granted = lua.app_data_ref::<Grants>().is_some_and(|declared| {
				authorize(&declared.0, approved)
					.iter()
					.any(|name| name == "lsp")
			});
			if !granted {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_lsp.not_granted").into_owned(),
				));
			}
		}
		if !Path::new(&path).is_absolute() {
			return Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_lsp.absolute_path").into_owned(),
			));
		}
		let params = json!({"line": coordinate(line)?, "col": coordinate(col)?, "include_declaration": include_declaration});
		let query = app.files.lsp_query(path, method, params);
		let deadline = Instant::now() + Duration::from_secs(30);
		pending::hold(lua, &mut app, "lsp", Some(deadline), move |_, now| {
			if now >= deadline {
				return Some(Err(stencil_i18n::tr!("cli.plugins_cx_lsp.timeout").into_owned()));
			}
			let (ok, payload) = query.take()?;
			Some(if ok {
				serde_json::from_str(&payload).map_err(|e| format!("io: {e}"))
			} else {
				Err(serde_json::from_str(&payload).unwrap_or_else(|e| format!("io: {e}")))
			})
		})
	}
}

impl UserData for LspCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		for method in ["definition", "hover"] {
			methods.add_method(method, move |lua, cx, (path, line, col): (String, Value, Value)| {
				cx.query(lua, method, path, line, col, true)
			});
		}
		methods.add_method(
			"references",
			|lua, cx, (path, line, col, include): (String, Value, Value, Option<bool>)| {
				cx.query(lua, "references", path, line, col, include.unwrap_or(true))
			},
		);
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::*;
	use crate::{
		plugins::cx::{
			scoped,
			tests::{Dir, window_vm},
		},
		session::Session,
		settings::Settings,
		view::Tern,
	};

	#[test]
	fn queries_require_an_approved_declaration_and_valid_coordinates() {
		let dir = Dir(std::env::temp_dir().join(format!("tern-cx-lsp-{}", std::process::id())));
		let vm = window_vm(&dir);
		let mut app = Tern::new(Session::new(Settings::default(), dir.0.clone(), true));
		let caller = Caller::Plugin("test".into());
		let error = |app: &mut Tern, code: &str| {
			vm.call("lsp", Duration::from_secs(10), |lua| {
				scoped(lua, app, &caller, |cx| {
					lua.globals().set("cx", cx)?;
					lua.load(code).exec()
				})
			})
			.unwrap_err()
			.message
		};
		let hover = "cx.lsp:hover('/tmp/test.rs', 1, 1)";
		assert!(error(&mut app, hover).contains("not granted"));
		vm.lua().set_app_data(Grants(vec!["lsp".into()]));
		assert!(error(&mut app, hover).contains("not granted"));
		app.session
			.settings
			.plugin_grants
			.insert("test/window".into(), vec!["lsp".into()]);
		assert!(error(&mut app, "cx.lsp:definition('file.rs', 1, 1)").contains("absolute path"));
		assert!(
			error(&mut app, "cx.lsp:references('/tmp/test.rs', 0, 1)")
				.contains("integers starting at 1")
		);
		assert!(
			error(&mut app, "cx.lsp:hover('/tmp/test.rs', 1, 1.5)").contains("integers starting at 1")
		);
	}
}
