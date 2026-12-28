//! The Notebooks page: notebook blocks' preferences ([`NotebookSettings`]),
//! in sections: Kernel (the interpreter, starting on open), Running
//! (stopping after an error, asking before a restart), Editing (line
//! numbers, wrapping, completion), Outputs (scrolling, figures,
//! interactive HTML) and Saving (autosave, execution timing).

use std::path::PathBuf;

use stencil_kit::prefs::{self as kit, Steps, section, segmented, stepper, switch, text};
use stencil_ui::Document;

use super::TernPrefsModel;
use crate::settings::notebook::{
	FigureFormat, MAX_AUTOSAVE_SECS, MAX_SCROLL_OUTPUTS_LINES, NotebookSettings,
};

/// Builds the page.
pub fn build(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	kernel(doc, prefs, model);
	running(doc, prefs, model);
	editing(doc, prefs, model);
	outputs(doc, prefs, model);
	saving(doc, prefs, model);
}

/// `settings` without what the page's text field changes as it is typed:
/// that never rebuilds the page (the field would lose focus).
pub fn discrete(settings: &NotebookSettings) -> NotebookSettings {
	NotebookSettings { python: None, ..settings.clone() }
}

/// A count setting as the steppers take it.
fn wide(v: u32) -> i64 {
	i64::from(v)
}

/// A stepper's value as a count setting (the stepper keeps it in range).
fn narrow(v: i64) -> u32 {
	u32::try_from(v.max(0)).unwrap_or(u32::MAX)
}

/// Kernel: the interpreter kernels run and whether they start with the
/// notebook.
fn kernel(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.notebooks.kernel"));
	// A path on this machine: only where its kernels run (a browser tab
	// and iOS run every kernel on a host, with the host's own choice).
	if cfg!(desktop) {
		text(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.notebooks.python_interpreter_on_this_machine"),
			&stencil_i18n::tr!("prefs.notebooks.the_python_this_machine_s_notebooks_kernels"),
			&stencil_i18n::tr!("prefs.notebooks.automatic_the_folder_s_virtual_environment_else"),
			|s| {
				s.notebook
					.python
					.as_ref()
					.map_or_default(|p| p.to_string_lossy().into_owned())
			},
			|s, v| {
				let v = v.trim();
				s.notebook.python = (!v.is_empty()).then(|| PathBuf::from(v));
			},
		);
	}
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.start_kernel_when_a_notebook_opens"),
		&stencil_i18n::tr!("prefs.notebooks.otherwise_the_kernel_starts_on_the_first"),
		|s| s.notebook.start_on_open,
		|s, v| s.notebook.start_on_open = v,
	);
}

/// Running: what an error and a restart do.
fn running(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.notebooks.running"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.stop_after_an_error"),
		&stencil_i18n::tr!("prefs.notebooks.cells_queued_after_one_that_fails_don"),
		|s| s.notebook.stop_on_error,
		|s, v| s.notebook.stop_on_error = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.ask_before_restarting"),
		&stencil_i18n::tr!("prefs.notebooks.restarting_the_kernel_loses_every_variable_so"),
		|s| s.notebook.ask_restart,
		|s, v| s.notebook.ask_restart = v,
	);
}

/// Editing: how code cells show and complete.
fn editing(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.notebooks.editing"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.line_numbers"),
		&stencil_i18n::tr!("prefs.notebooks.code_cells_show_line_numbers_l_toggles"),
		|s| s.notebook.line_numbers,
		|s, v| s.notebook.line_numbers = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.wrap_code"),
		&stencil_i18n::tr!("prefs.notebooks.long_lines_in_code_cells_wrap_markdown"),
		|s| s.notebook.wrap_code,
		|s, v| s.notebook.wrap_code = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.complete_while_typing"),
		&stencil_i18n::tr!("prefs.notebooks.completions_show_as_you_type_not_only"),
		|s| s.notebook.complete_while_typing,
		|s, v| s.notebook.complete_while_typing = v,
	);
}

/// Outputs: long outputs, figures and interactive HTML.
fn outputs(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.notebooks.outputs"));
	stepper(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.scroll_outputs_longer_than"),
		&stencil_i18n::tr!("prefs.notebooks.longer_outputs_scroll_inside_their_cell_o"),
		|s| wide(s.notebook.scroll_outputs_lines),
		|s, v| s.notebook.scroll_outputs_lines = narrow(v),
		Steps::new(0, i64::from(MAX_SCROLL_OUTPUTS_LINES), 10)
			.unit(stencil_i18n::tr!("prefs.units.lines"))
			.zero(stencil_i18n::tr!("prefs.zero.never")),
	);
	let labels = FigureFormat::ALL.map(FigureFormat::localized_label);
	let formats = std::array::from_fn::<_, { FigureFormat::ALL.len() }, _>(|i| {
		(FigureFormat::ALL[i], labels[i].as_ref())
	});
	segmented(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.figure_format"),
		&stencil_i18n::tr!("prefs.notebooks.how_matplotlib_figures_render_png_sharp_png"),
		&formats,
		|s| s.notebook.figure_format,
		|s, v| s.notebook.figure_format = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.interactive_html_outputs"),
		&stencil_i18n::tr!("prefs.notebooks.outputs_with_scripts_plotly_bokeh_widgets_html"),
		|s| s.notebook.interactive_html,
		|s, v| s.notebook.interactive_html = v,
	);
}

/// Saving: autosave and what runs record.
fn saving(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.notebooks.saving"));
	stepper(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.autosave_every"),
		&stencil_i18n::tr!(
			"prefs.notebooks.notebooks_with_changes_save_by_themselves_s",
			shortcut = crate::view::keymap::action_label(
				&crate::view::keymap::Action::Notebook(crate::view::keymap::NotebookChord::Save),
				"cmd+s"
			)
		),
		|s| wide(s.notebook.autosave_secs),
		|s, v| s.notebook.autosave_secs = narrow(v),
		Steps::new(0, i64::from(MAX_AUTOSAVE_SECS), 30)
			.unit(stencil_i18n::tr!("prefs.units.s"))
			.zero(stencil_i18n::tr!("prefs.zero.off")),
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.notebooks.record_execution_timing"),
		&stencil_i18n::tr!("prefs.notebooks.cells_keep_when_they_started_and_finished"),
		|s| s.notebook.record_timing,
		|s, v| s.notebook.record_timing = v,
	);
}
