//! Command blocks over the cells ([`Options::command_blocks`]): each shell
//! command reads with its output as one block, a hairline above its prompt
//! dividing it from the one before. The cells never change: output, its
//! selection, finding and folding stay the terminal's, and a program drawing
//! over the main screen runs as it would without them.
//!
//! Under the pointer, a block shows a toolbar at the right end of its
//! prompt's row, where a lens block has its own (which it keeps, this one
//! staying away): how the command ended and how long it ran, Copy command,
//! Copy output and, for output longer than the screen, Fold. What the shell
//! didn't report ([`stencil_term::CommandBlock`]) has no control there. While
//! the prompt is above the view, the toolbar stays at the view's top until
//! the next prompt pushes it out. Hosts reach the same actions without the
//! pointer ([`Grid::copy_command`], [`Grid::toggle_fold`]).
//!
//! DOM: `.tv-grid > div.tv-cmds > div.tv-cmd(.first)(.bare)(.gone) >
//! div.tv-cmd-bar > span.tv-cmd-meta(.failed) + button.tv-cmd-btn × 3`.

use stencil_icons::{Icon, IconHandle};
use stencil_term::{CommandBlock, OutputFold, Screen};
use stencil_ui::{Document, EventKind, NodeId, Tag, css::Property as P};

use crate::{Grid, Length, Terminal, gfx, inline::duration, lend, px};

/// What [`Grid::copy_command`] copies of a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandPart {
	/// The command line.
	Line,
	/// The whole text it printed, folded lines included.
	Output,
}

/// What a block's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
	/// Copies the command line.
	CopyCommand,
	/// Copies the output's whole text, folded lines included.
	CopyOutput,
	/// Folds the output, or unfolds it.
	Fold,
}

/// Where a block is drawn (px, viewport).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
	/// The top of its prompt, bar included, or the view's if that is lower.
	top:    f32,
	/// Its height, down to the next prompt or the view's end.
	height: f32,
	/// How far below `top` its toolbar's row starts: its prompt's, or the
	/// view's top one once the prompt is above it.
	row:    f32,
}

/// What a block's toolbar shows; nothing of it for a bare prompt.
#[derive(Clone, Debug, Default, PartialEq)]
struct Bar {
	/// A command ran at the prompt, and there is something to show of it.
	ran:    bool,
	/// How it ended.
	meta:   String,
	/// It failed.
	failed: bool,
	/// Its command line can be copied.
	line:   bool,
	/// It printed something to copy.
	output: bool,
	/// Its output's fold, if it has or can have one.
	fold:   Option<OutputFold>,
}

impl Bar {
	/// The toolbar for `command`, or for a prompt no command ran at.
	fn of(command: Option<CommandBlock<'_>>) -> Self {
		let Some(command) = command else {
			return Self::default();
		};
		let took = command.duration_ms.map(duration);
		let (meta, failed) = match command.status {
			Some(status) if status != 0 => {
				let status = status.to_string();
				let ended = match took {
					Some(took) => {
						stencil_i18n::tr!("prompt.status_duration", status = status, duration = took)
					},
					None => status,
				};
				(format!("✕ {ended}"), true)
			},
			_ => (took.unwrap_or_default(), false),
		};
		Self {
			ran: !meta.is_empty() || command.line.is_some() || command.output.is_some(),
			meta,
			failed,
			line: command.line.is_some(),
			output: command.output.is_some(),
			fold: command.fold,
		}
	}
}

/// One block's elements, shown or kept for reuse.
struct Block {
	/// `.tv-cmd`.
	el:     NodeId,
	/// `.tv-cmd-meta`.
	meta:   NodeId,
	/// The Copy command button.
	line:   NodeId,
	/// The Copy output button.
	output: NodeId,
	/// The Fold button.
	fold:   NodeId,
	/// The Fold button's icon.
	icon:   IconHandle,
	/// The absolute line of the prompt it stands for, `None` while hidden:
	/// a block keeps its elements, and the pointer over them, as it scrolls.
	prompt: Option<u64>,
	/// Where it was last placed.
	place:  Option<Place>,
	/// The toolbar as last shown.
	bar:    Bar,
	/// Nothing to divide it from shows (`.first`): it is the content's first
	/// or starts above the view.
	first:  bool,
}

impl Block {
	/// Mounts a hidden block of grid `root` in `host`.
	fn mount(ui: &mut Document, host: NodeId, root: NodeId) -> Self {
		let el = ui.create(Tag::Div);
		ui.add_class(el, "tv-cmd");
		ui.add_class(el, "bare");
		ui.add_class(el, "gone");
		ui.append(host, el);
		let bar = ui.create(Tag::Div);
		ui.add_class(bar, "tv-cmd-bar");
		ui.set_attr(bar, "role", "toolbar");
		ui.set_attr(bar, "aria-label", stencil_i18n::tr!("command.toolbar"));
		// Tips open above the floating bar, never over the output below it.
		ui.set_attr(bar, "data-tip-clear", "bar");
		ui.set_attr(bar, "data-tip-side", "above");
		ui.append(el, bar);
		// The bar's presses are its own: none selects cells or takes the keys
		// off the grid.
		ui.on_event(bar, EventKind::PointerDown, |_, ev| {
			ev.stop();
			ev.keep_focus();
		});
		let meta = ui.create(Tag::Span);
		ui.add_class(meta, "tv-cmd-meta");
		ui.add_class(meta, "gone");
		ui.append(bar, meta);
		let button = |ui: &mut Document, icon: Icon, action: Action| {
			let button = ui.create(Tag::Button);
			ui.add_class(button, "tv-cmd-btn");
			ui.add_class(button, "gone");
			ui.append(bar, button);
			ui.on_event(button, EventKind::Click, move |doc, ev| {
				ev.stop();
				act(doc, root, el, action);
			});
			(button, IconHandle::mount(icon, ui, button))
		};
		let (line, _) = button(ui, Icon::Terminal, Action::CopyCommand);
		name(ui, line, &stencil_i18n::tr!("command.copy_command"));
		let (output, _) = button(ui, Icon::Copy, Action::CopyOutput);
		name(ui, output, &stencil_i18n::tr!("command.copy_output"));
		let (fold, icon) = button(ui, Icon::ValignMiddle, Action::Fold);
		Self {
			el,
			meta,
			line,
			output,
			fold,
			icon,
			prompt: None,
			place: None,
			bar: Bar::default(),
			first: false,
		}
	}

	/// Draws the block at `place` with toolbar `bar`.
	fn show(&mut self, ui: &mut Document, place: Place, bar: Bar, first: bool) {
		if self.place != Some(place) {
			if self.place.is_none() {
				ui.remove_class(self.el, "gone");
			}
			ui.style(self.el)
				.set(P::Top, place.top)
				.set(P::Height, place.height)
				.var("--tv-cmd-row", Length::Px(place.row));
			self.place = Some(place);
		}
		if self.first != first {
			ui.toggle_class(self.el, "first", first);
			self.first = first;
		}
		if self.bar == bar {
			return;
		}
		ui.toggle_class(self.el, "bare", !bar.ran);
		if self.bar.meta != bar.meta {
			ui.set_text(self.meta, &bar.meta);
		}
		ui.toggle_class(self.meta, "failed", bar.failed);
		for (el, shown) in [
			(self.meta, !bar.meta.is_empty()),
			(self.line, bar.line),
			(self.output, bar.output),
			(self.fold, bar.fold.is_some()),
		] {
			ui.toggle_class(el, "gone", !shown);
		}
		if let Some(fold) = bar.fold
			&& self.bar.fold != Some(fold)
		{
			let (icon, label) = match fold {
				OutputFold::Open => (Icon::ValignMiddle, stencil_i18n::tr!("command.fold")),
				OutputFold::Folded => (Icon::Unfold, stencil_i18n::tr!("command.unfold")),
			};
			self.icon.show(ui, icon);
			name(ui, self.fold, &label);
		}
		self.bar = bar;
	}

	/// Hides the block, its elements free for another.
	fn hide(&mut self, ui: &mut Document) {
		self.prompt = None;
		if self.place.take().is_some() {
			ui.add_class(self.el, "gone");
		}
	}
}

/// Names icon button `el`, for its tooltip and assistive technology.
fn name(ui: &mut Document, el: NodeId, label: &str) {
	ui.set_attr(el, "title", label.to_owned());
	ui.set_attr(el, "aria-label", label.to_owned());
}

/// A block a draw wants.
struct Want {
	/// The absolute line of its prompt.
	prompt: u64,
	/// Where it goes.
	place:  Place,
	/// What its toolbar shows.
	bar:    Bar,
	/// No divider shows above it.
	first:  bool,
}

/// The newest prompt above a view, kept between draws: a long output is
/// searched for its prompt once, then only the lines that scrolled in.
#[derive(Clone, Copy, Debug)]
struct Above {
	/// [`Screen::history_generation`] when it was searched.
	generation: u64,
	/// The absolute line searched up from.
	top:        u64,
	/// The absolute line of the newest prompt above `top`.
	prompt:     Option<u64>,
}

/// The command blocks of one grid (see the module docs).
pub struct Commands {
	/// `.tv-cmds`, the blocks' host in `.tv-grid`.
	host:   NodeId,
	/// The blocks.
	blocks: Vec<Block>,
	/// The host's clip height as last applied (px).
	clip:   Option<f32>,
	/// The prompt last found above the view.
	above:  Option<Above>,
}

impl Commands {
	/// Mounts the host in `.tv-grid` (`body`), under the surface blocks
	/// (`surfaces`).
	pub fn mount(ui: &mut Document, body: NodeId, surfaces: NodeId) -> Self {
		let host = ui.create(Tag::Div);
		ui.add_class(host, "tv-cmds");
		ui.insert_before(body, host, Some(surfaces));
		Self { host, blocks: Vec::new(), clip: None, above: None }
	}

	/// Unmounts the blocks.
	pub fn unmount(self, ui: &mut Document) {
		ui.remove(self.host);
	}

	/// Hides every block (a reset grid), another screen's rows to come.
	pub fn hide(&mut self, ui: &mut Document) {
		self.above = None;
		for block in &mut self.blocks {
			block.hide(ui);
		}
	}

	/// The range row of the newest prompt above range row `top`: that of the
	/// command whose output is there.
	fn above(&mut self, screen: &Screen, top: i64) -> Option<i64> {
		// The grid's rows change in place: read each time.
		if top > 0
			&& let Some(row) = screen.last_prompt(0..top)
		{
			return Some(row);
		}
		if screen.alt_screen() {
			return None;
		}
		let top = top.min(0);
		let pushed = screen.lines_pushed();
		let row = |abs: u64| abs.wrapping_sub(pushed).cast_signed();
		let end = screen.abs_row_at_range(top);
		// Still so when no line above either end was renumbered since and the
		// prompt is there, above this end too.
		let known = self.above.filter(|known| {
			screen.history_numbered_below(known.generation, known.top.min(end))
				&& known.prompt.is_none_or(|prompt| {
					let at = row(prompt);
					prompt < end && screen.prompt_rows(at..at + 1).next().is_some()
				})
		});
		let (from, older) = known.map_or((i64::MIN, None), |known| (row(known.top), known.prompt));
		let prompt = screen
			.last_prompt(from..top)
			.map(|row| screen.abs_row_at_range(row))
			.or(older);
		// Lines a resize left to rewrap later aren't searched yet.
		self.above = (!screen.has_deferred_reflow()).then_some(Above {
			generation: screen.history_generation(),
			top: end,
			prompt,
		});
		prompt.map(row)
	}

	/// Shows `wants`, each in the elements it had, else in free ones.
	fn place(&mut self, ui: &mut Document, root: NodeId, wants: Vec<Want>) {
		for block in &mut self.blocks {
			if !wants.iter().any(|want| Some(want.prompt) == block.prompt) {
				block.hide(ui);
			}
		}
		for want in wants {
			let i = self
				.blocks
				.iter()
				.position(|block| block.prompt == Some(want.prompt))
				.or_else(|| self.blocks.iter().position(|block| block.prompt.is_none()))
				.unwrap_or_else(|| {
					self.blocks.push(Block::mount(ui, self.host, root));
					self.blocks.len() - 1
				});
			let block = &mut self.blocks[i];
			block.prompt = Some(want.prompt);
			block.show(ui, want.place, want.bar, want.first);
		}
	}
}

/// Places `grid`'s command blocks for the frame just drawn from `screen`.
pub fn sync(grid: &mut Grid, ui: &mut Document, screen: &Screen) {
	let Some(mut commands) = grid.commands.take() else {
		return;
	};
	let (layout, scroll, view_h) = (&grid.view.layout, grid.view.scroll, grid.view.view_h);
	let clip = px(view_h);
	if commands.clip.map(f32::to_bits) != Some(clip.to_bits()) {
		commands.clip = Some(clip);
		ui.style(commands.host).set(P::Height, clip);
	}
	let mut wants: Vec<Want> = Vec::new();
	// A surface owning the pane shows no shell rows.
	if screen.owning_anchor().is_none() {
		let (top, _) = layout.at(scroll);
		let (last, _) = layout.at(scroll + view_h);
		let mut shown = screen
			.prompt_rows(top..last + 1)
			.filter(|&row| !layout.hidden(row))
			.peekable();
		// The command whose output the view starts in, unless it starts on a
		// prompt.
		let above = if shown.peek() == Some(&top) {
			None
		} else {
			commands
				.above(screen, top)
				.filter(|&row| !layout.hidden(row))
		};
		for row in above.into_iter().chain(shown) {
			let at = layout.top(row) - scroll;
			if at >= view_h {
				break;
			}
			// A prompt above the view leaves its block at the view's top.
			let from = at.max(0.0);
			if let Some(above) = wants.last_mut() {
				above.place.height = px(from) - above.place.top;
			}
			wants.push(Want {
				prompt: screen.abs_row_at_range(row),
				place:  Place {
					top:    px(from),
					height: px(layout.total() - scroll).min(clip) - px(from),
					row:    px((layout.y(row) - scroll - from).max(0.0)),
				},
				bar:    Bar::of(screen.command_at(row)),
				first:  at < 0.0 || row == layout.first || (screen.cleared() && row == 0),
			});
		}
		// The next prompt coming up takes the toolbar out of the view.
		if let Some(top) = wants.first_mut()
			&& top.place.top <= 0.0
		{
			top.place.row = top.place.row.min(top.place.height - px(layout.row_h));
		}
	}
	commands.place(ui, grid.root, wants);
	grid.commands = Some(commands);
}

/// A press of `action`'s button on block `el` of grid `root`.
fn act(doc: &mut Document, root: NodeId, el: NodeId, action: Action) {
	lend(doc, root, |grid, ui, term| {
		let prompt = grid
			.commands
			.as_ref()
			.and_then(|commands| commands.blocks.iter().find(|block| block.el == el)?.prompt);
		if let (Some(term), Some(prompt)) = (term, prompt) {
			grid.command_action(ui, term, prompt, action);
		}
	});
}

impl Grid {
	/// The block host commands act on: the last command in view at the live
	/// end, else the one at the view's top (where "previous prompt" puts it).
	/// `None` with [`Options::command_blocks`] off or no command in view.
	///
	/// [`Options::command_blocks`]: crate::Options::command_blocks
	fn command_block(&self) -> Option<&Block> {
		let ran = self
			.commands
			.as_ref()?
			.blocks
			.iter()
			.filter(|block| block.prompt.is_some() && block.bar.ran);
		if self.view.scroll >= self.tail() - 0.5 {
			ran.max_by_key(|block| block.prompt)
		} else {
			ran.min_by_key(|block| block.prompt)
		}
	}

	/// Whether [`Grid::copy_command`] has `part` of a command to copy.
	pub fn has_command(&self, part: CommandPart) -> bool {
		self.command_block().is_some_and(|block| match part {
			CommandPart::Line => block.bar.line,
			CommandPart::Output => block.bar.output,
		})
	}

	/// Copies `part` of the command its block's toolbar would: the last one
	/// in view at the live end, the one at the view's top while scrolled
	/// back. False when there is none
	/// ([`Options::command_blocks`](crate::Options::command_blocks) off
	/// included).
	pub fn copy_command(
		&mut self,
		ui: &mut Document,
		term: &mut Terminal,
		part: CommandPart,
	) -> bool {
		let action = match part {
			CommandPart::Line => Action::CopyCommand,
			CommandPart::Output => Action::CopyOutput,
		};
		self
			.command_block()
			.and_then(|block| block.prompt)
			.is_some_and(|prompt| self.command_action(ui, term, prompt, action))
	}

	/// Folds or unfolds the output of the command [`Grid::copy_command`]
	/// copies; false when it can't fold.
	pub(super) fn fold_command(&mut self, ui: &mut Document, term: &mut Terminal) -> bool {
		self
			.command_block()
			.filter(|block| block.bar.fold.is_some())
			.and_then(|block| block.prompt)
			.is_some_and(|prompt| self.command_action(ui, term, prompt, Action::Fold))
	}

	/// Does `action` to the command run at the prompt on absolute line
	/// `prompt`; false when there was nothing to do.
	fn command_action(
		&mut self,
		ui: &mut Document,
		term: &mut Terminal,
		prompt: u64,
		action: Action,
	) -> bool {
		let screen = term.screen();
		let row = prompt.wrapping_sub(screen.lines_pushed()).cast_signed();
		let Some(command) = screen.command_at(row) else {
			return false;
		};
		let output = command.output.unwrap_or(row + 1);
		let text = match action {
			Action::CopyCommand => command.line.map(str::to_owned),
			Action::CopyOutput => screen.command_text(row),
			Action::Fold => {
				let folded = term.screen_mut().toggle_command_fold(row).is_some();
				if folded {
					self.draw(ui, term);
				}
				return folded;
			},
		};
		let Some(text) = text else {
			return false;
		};
		ui.copy(text);
		self.flash_command(ui, prompt, (row, output), action);
		true
	}

	/// Flashes what `action` copied of the command at `prompt`, its prompt
	/// and output starting on range rows `rows`: the prompt's rows or the
	/// output's, or the view's edge they are past.
	fn flash_command(
		&mut self,
		ui: &mut Document,
		prompt: u64,
		(row, output): (i64, i64),
		action: Action,
	) {
		let Some(commands) = &self.commands else {
			return;
		};
		let Some(place) = commands
			.blocks
			.iter()
			.find(|block| block.prompt == Some(prompt))
			.and_then(|block| block.place)
		else {
			return;
		};
		let view = &self.view;
		let y = |row| px((view.layout.y(row) - view.scroll).clamp(0.0, view.view_h));
		let (from, to) = match action {
			Action::CopyCommand => (y(row), y(output)),
			_ => (y(output), place.top + place.height),
		};
		let from = from.min(px(view.view_h) - 1.0);
		let to = to.max(from + 1.0);
		let (host, zoom) = (ui.rect(commands.host).raw(), self.zoom(ui));
		let rect = gfx::Rect::new(host.x, host.y + from * zoom, host.w, (to - from) * zoom);
		self.flash_copied_at(ui, rect);
	}
}
