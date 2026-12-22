//! The scenario DSL every [`Harness`](crate::Harness) app speaks, shared with
//! the Chrome reference harness (`tools/ref/scenario.ts`).
//!
//! One command per line, `#` starts a comment, double-quoted strings may
//! contain spaces and `\"` / `\\` / `\n` (newline) / `\t` (tab) escapes. The
//! grammar, argument rules and error messages mirror the harness so a script
//! fails the same way on both sides.
//!
//! [`Op`]s are the harness's own commands (viewport, time, input, shots);
//! every app runs them the same way. The app's extensions add words of
//! their own ([`Extension::commands`](stencil_window::Extension::commands): the
//! `devtools [open [quiet]|close]` command). [`World`] commands are the app's
//! hooks (the harness's `window.__demo`): each app's are a [`Grammar`]
//! (usually `#[derive(Grammar)]`, see [`stencil_window::grammar`]) that runs
//! them. A line's first word says which of them reads it ([`Commands`]); no two
//! claim one word.
//!
//! `estimate-frame-costs` uses reproducible estimates in headless `DevTools`
//! snapshots. Explicit profiling (`perf on`) still measures real frames.
//!
//! Extensions the reference harness does not know (native drivers only):
//! - `size W H [scale]`: the optional third argument sets the device scale of
//!   the headless renderer (the harness always captures at 2x).
//! - Low-level input the live window's control channel needs to replay
//!   trackpad, keyboard and IME input: `dblclick`, `wheel` options (modifiers,
//!   trackpad phases, `lines`), `keydown` / `keyup`, `preedit` / `commit` (and
//!   `commit "<text>" <combo>`, an IME ending its composition on a key it
//!   passes on), `select-text ANCHOR FOCUS` (a keyboard picking the word it
//!   corrects, a selection handle dragged) and `window-focus`.
//! - Gestures, as the platform hosts deliver them (steps one 120 Hz frame
//!   apart):
//!   - `pinch X Y SCALE [steps N]` / `rotate X Y DEGREES [steps N]`: a phased
//!     trackpad pinch (rotation) anchored at `(X, Y)`: `Began`, `N` `Changed`
//!     steps (default [`GESTURE_STEPS`]) whose factors multiply to `SCALE`
//!     (whose degrees add up to `DEGREES`, positive clockwise), `Ended`.
//!   - `smart-magnify X Y`: a two-finger double tap.
//!   - `swipe left|right [X Y] [discrete]`: a two-finger trackpad scroll
//!     gesture (phased precise wheel `Began`, `Changed` steps, `Ended`) whose
//!     fingers travel [`SWIPE_TRAVEL`] of the viewport width that way (right
//!     scrolls by a negative `dx`), at `(X, Y)` or the current pointer — the
//!     document turns it into a navigation swipe when nothing scrolls;
//!     `discrete` (also `swipe up|down [X Y] discrete`) sends one three-finger
//!     `swipeWithEvent:` instead.
//!   - `swipe up|down [X Y] [to P] [hold]`, `swipe left|right [X Y] fingers [to
//!     P] [hold]`: three fingers moving together on the trackpad (`FingerSwipe`
//!     `Began`, `Changed` steps, `Ended`) over `(X, Y)` or the current pointer,
//!     traveling `P` (default 1) of the document's swipe distance, so the
//!     document's swipe reaches progress `P`; `hold` keeps the fingers down (no
//!     `Ended`) for a shot of the held gesture.
//!   - `force-click X Y | force-click SELECTOR`: move there, press, Force Touch
//!     pressure stage 1, stage 2 (pressure .5), stage 1, release.
//!   - `touch down|up ID X Y`, `touch move ID X Y [steps N]`, `touch cancel
//!     ID`: finger `ID` on a touch screen (the first finger down is the primary
//!     pointer); each move comes a frame after the last, so the document sees
//!     real velocities. A long press is `touch down 1 X Y`, `wait 600`, `touch
//!     up 1 X Y`.
//!   - `touch tap ID X Y [taps N]`: finger `ID` taps the point `N` times
//!     (default 1) in quick succession, as a finger double-taps: each press
//!     carries its tap count, as `UITouch.tapCount` does, so `taps 2` is a
//!     double tap (two `touch down`/`up` pairs are two single taps).
//! - `click` / `dblclick` options: `right` (secondary button) or `middle`
//!   (auxiliary button: a primary-selection paste on Linux, emulated headless)
//!   and held modifiers (`ctrl`, `meta`, `alt`, `shift`) after the target,
//!   which name roles as in `key` combos ([`crate::synth::parse_combo`]):
//!   `meta` is Ctrl on PCs, `ctrl` the Windows/Super key.
//! - `shot <name>`: captures the target document. While the timeline runs it
//!   first lets the motion under way finish, as waits let background work
//!   finish: virtual time advances a frame at a time (at least one) while a
//!   document has a finite CSS transition or CSS/WAAPI animation that ends
//!   within 2 s
//!   ([`Document::finishing_motion`](stencil_ui::Document::finishing_motion):
//!   kit `glide`, `.closing` exits), while an app timer comes due within 50 ms
//!   after that motion ends (the timer ending an exit; a periodic one re-arming
//!   later is not chased), and for up to 600 ms while the app's tick asks for
//!   frames (Rust-ticked motion), an element extension moves (an island morph)
//!   or a painter asks for the next frame (a figure's pen). Each of those
//!   frames paints and renders, as a window's does, so motion a drawn frame
//!   sets off starts then. Endless animations, and motion under way that ends
//!   later than 2 s (a hint fading in after seconds), are shot as they stand;
//!   motion starting meanwhile and running past 2 s is warned of. Under a
//!   stopped timeline (`freeze-anims`, `motion-at`) it shoots the exact frame
//!   held: freeze to shoot mid-motion.
//! - `compare <name> <reference.png>`: `shot <name>`, then the frame diffed
//!   against the reference (same size) printed compactly ([`crate::compare`]):
//!   the largest and mean channel difference, the pixels over 24 and a verdict
//!   (`same`, `antialiasing only` when every difference is an edge at most 2 px
//!   thick holding the same ink, `differs`), then the differing regions largest
//!   first, each named by the deepest element whose box holds it;
//!   `<name>.compare.png` shows reference, shot and difference side by side,
//!   zoomed around them.
//! - `boxes [selector]`: prints every element's box (`x,y w×h`, indented by
//!   depth) with its non-default `display`, `position`, `visibility`, `opacity`
//!   and `transform` and its text, or the selector's matches with the author
//!   rules each matches ([`crate::dump::layout_text`]).
//! - `freeze-anims`: stops the document timeline; while it stands still,
//!   animations sample every frame.
//! - `motion-at <ms>`: stops the document timeline like `freeze-anims` and puts
//!   every running animation (CSS transitions and animations, WAAPI animations,
//!   a playing screen effect) `ms` into its own run
//!   ([`Document::seek_animations`](stencil_ui::Document::seek_animations)), so
//!   the next `shot` shows that frame of each motion under way. The app's own
//!   motion, which its tick drives from the document clock (`ui.now`: Tern's
//!   peek, Mission Control, park hand), follows: headless, the app and document
//!   clocks first move to `ms` past the last input or world command, frame by
//!   frame, its timers
//!   ([`Document::after_for`](stencil_ui::Document::after_for)) firing as they
//!   come due, while style motion holds still
//!   ([`Document::hold_animations`](stencil_ui::Document::hold_animations)).
//!   The clocks only move forward: a smaller `ms` after a larger one for the
//!   same trigger puts the style motion back but leaves the app's where it is.
//!   Put a `freeze-anims` before the trigger when a command in between (a world
//!   command's settle after its shell prompt) would otherwise let the motion
//!   finish first. A live window seeks the style motion alone: its app clock is
//!   the wall clock.
//! - `advance <ms>`: stops the document timeline like `freeze-anims`, then
//!   moves the app and document clocks `ms` on, frame by frame: the app ticks,
//!   its timers fire and delayed states arrive (a skeleton shown after 120 ms,
//!   a busy indicator after 300 ms), while CSS transitions and animations and
//!   WAAPI animations stay where they stood (element extensions and registered
//!   painters run with the clock). Headless only.
//! - `record start NAME [fps N] [speed X]`, `record speed X`, `record stop`:
//!   films the target document into `NAME.mp4` beside the shots (headless only;
//!   `ffmpeg` encodes it): a frame every `X × 1000 / N` ms of app time
//!   (defaults: [`RECORD_FPS`], speed 1, real time; `speed 20` is a time-lapse,
//!   `speed 0.25` slow motion), the caret shown. Each frame shows its own
//!   moment: time advances to it, through `wait`s, typing, gestures and settles
//!   alike; a wait for background work, which otherwise holds app time still,
//!   follows real time while filming, showing the work at its pace. `record
//!   speed X` changes the pace from the next frame on, `record stop` finishes
//!   the file (so does the scenario's end). Stretches a served session passes
//!   without frames (quiet time between commands) are left out.
//! - `appearance light|dark`: the system appearance every document follows
//!   ([`Doc::preferences`](stencil_window::Doc::preferences)).
//! - `locale <tag>|auto`: the language of the documents; `auto` clears the
//!   headless override (returning to English) or follows system preferences
//!   live.
//! - `reduce-motion on|off`: the system Reduce Motion setting every document
//!   follows (animations and transitions jump to their end).
//! - `battery on|off`: the machine runs on battery (or in a power-saving mode):
//!   every document's endless animations sample at half the ambient rates
//!   (motion 30 Hz, repaint-only 15 Hz instead of 60 / 30 Hz;
//!   [`Pace`](stencil_ui::anim::Pace)). Off by default; live, it overrides the
//!   system's power state for the target window until it closes.
//! - `increase-contrast on|off`, `differentiate-without-color on|off`: document
//!   accessibility preferences. These affect only the session, never global OS
//!   settings.
//! - `target <name>`: later input and inspection commands go to another of the
//!   app's documents (e.g. `popup`); `main` is the first.
//! - `menu <id>`: choose the enabled menu action `id` of the target document
//!   ([`Doc::menus`](stencil_window::Doc::menus)): from its open context menu
//!   (which then closes), else its menu bar, Dock or tray menu. `menu-close`
//!   dismisses the open context menu.
//! - `a11y ACTION SELECTOR [VALUE]`: an assistive-technology action (AccessKit
//!   [`Action`], [`A11Y_ACTIONS`]) on the first element matching `SELECTOR`
//!   (one token: quote selectors with spaces), as a screen reader requests it:
//!   `set-scroll-offset X,Y`, `set-value TEXT`, `replace-selected-text TEXT`
//!   and `set-text-selection ANCHOR,FOCUS` (character indices in the field's
//!   value) take a value, the others none.
//! - `drop TARGET [file PATH]... [text "T"] [url U]... [copy|move|link]
//!   [hold]`: a system drag from another app carrying those files, text and
//!   URLs enters the window at `TARGET` (`X Y`, or the center of the first
//!   element matching a one-token selector), moves over it and drops; the
//!   operation word limits the source to that operation (default: any). The
//!   drop operation the document chose is the result; a target that rejects the
//!   drag gets no `Drop` (the drag leaves) and the command fails. `hold` keeps
//!   the drag hovering there instead of dropping, so a shot shows the target's
//!   drag-over highlight; the next `drop` moves it on.
//! - `drag-end [copy|move|link|none]`: the system ends the target document's
//!   drag out of the window
//!   ([`Document::start_drag`](stencil_ui::Document::start_drag)) with that
//!   operation (default `none`: canceled); fails when none is in progress.
//! - `clipboard [text "T"] [html "H"] [file PATH]... [flavor TYPE PATH]...`,
//!   `clipboard clear`: the clipboard (headless: the session's, live: the
//!   system's) holds exactly those flavors; a raw flavor `TYPE` (a UTI such as
//!   `com.apple.drawing`, a MIME type) holds the bytes of the file at `PATH`,
//!   read when the command runs. Paste it with the paste key (`key Meta+v`),
//!   which runs [`Doc::paste`](stencil_window::Doc::paste) before a text
//!   field's paste.
//!
//! The app's extensions bring words of their own (`stencil_window::system`'s
//! `dialog`, `notification-click`, …; `stencil-spelling`'s `spelling`),
//! which scenario files use like these ([`Command::Extension`]).

use std::{fmt, path::PathBuf};

use stencil_platform::{
	ClipboardData, DragData, DropOp, Modifiers, ScrollPhase, SwipeDirection, Vec2, accesskit::Action,
};
use stencil_window::grammar::{Args, Form, Grammar, Token, quoted, tokenize, word};

use crate::commands::{Commands, Owner};

/// `Changed` events of a `pinch` or `rotate` without `steps`.
pub const GESTURE_STEPS: u32 = 8;

/// Fraction of the viewport width an interactive `swipe`'s fingers travel.
pub const SWIPE_TRAVEL: f64 = 0.6;

/// What the finger of a `touch` command does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchAction {
	/// `down ID X Y`: touches down at the point.
	Down(Vec2),
	/// `move ID X Y [steps N]`: moves to the point in `steps` interpolated
	/// moves, each a frame after the last.
	Move {
		/// Where it ends.
		to:    Vec2,
		/// Interpolated moves (≥ 1).
		steps: u32,
	},
	/// `up ID X Y`: lifts at the point.
	Up(Vec2),
	/// `cancel ID`: the system takes the touch away (no `up` follows).
	Cancel,
	/// `tap ID X Y [taps N]`: touches down and lifts at the point, `taps`
	/// times in quick succession, each press counting its taps.
	Tap {
		/// Where it taps.
		at:   Vec2,
		/// Taps in a row (≥ 1): 2 is a double tap.
		taps: u32,
	},
}

/// Where `click` presses.
#[derive(Clone, Debug, PartialEq)]
pub enum ClickTarget {
	/// A viewport point.
	At(Vec2),
	/// The center of the first element matching a CSS selector.
	Selector(String),
}

/// The button a `click` presses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClickButton {
	/// The primary button (the default).
	#[default]
	Left,
	/// The secondary button (`right`).
	Right,
	/// The auxiliary button (`middle`).
	Middle,
}

/// Native `click` options: button and held modifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClickOpts {
	/// The button.
	pub button: ClickButton,
	/// Held modifiers.
	pub mods:   Modifiers,
}

/// Native `wheel` options: modifiers, trackpad phases and line deltas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelOpts {
	/// Held modifiers (`ctrl` + wheel is Chrome's pinch-zoom).
	pub mods:     Modifiers,
	/// Finger phase (`phase began|changed|ended|canceled|maybegin`).
	pub phase:    ScrollPhase,
	/// Momentum phase (`momentum began|changed|ended|canceled`).
	pub momentum: ScrollPhase,
	/// A classic mouse wheel (`lines`): not pixel-precise.
	pub lines:    bool,
}

/// The `a11y` command's actions by DSL name.
pub const A11Y_ACTIONS: [(&str, Action); 17] = [
	("click", Action::Click),
	("focus", Action::Focus),
	("blur", Action::Blur),
	("scroll-into-view", Action::ScrollIntoView),
	("scroll-up", Action::ScrollUp),
	("scroll-down", Action::ScrollDown),
	("scroll-left", Action::ScrollLeft),
	("scroll-right", Action::ScrollRight),
	("set-scroll-offset", Action::SetScrollOffset),
	("set-value", Action::SetValue),
	("replace-selected-text", Action::ReplaceSelectedText),
	("set-text-selection", Action::SetTextSelection),
	("show-context-menu", Action::ShowContextMenu),
	("expand", Action::Expand),
	("collapse", Action::Collapse),
	("increment", Action::Increment),
	("decrement", Action::Decrement),
];

/// The DSL name of an `a11y` action; `None` for actions it does not send.
pub fn a11y_name(action: Action) -> Option<&'static str> {
	A11Y_ACTIONS
		.iter()
		.find(|(_, a)| *a == action)
		.map(|(name, _)| *name)
}

/// The value an `a11y` action carries.
#[derive(Clone, Debug, PartialEq)]
pub enum A11yData {
	/// None.
	None,
	/// `set-scroll-offset X,Y`: the scroll offset in CSS px.
	Offset(stencil_math::DVec2),
	/// `set-value` / `replace-selected-text`: the text.
	Text(String),
	/// `set-text-selection ANCHOR,FOCUS`: character indices in the field's
	/// value.
	Selection(usize, usize),
}

/// A harness command: the same in every app.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
	/// `size W H [scale]`: viewport in CSS px (and device scale).
	Size {
		/// Width in CSS px.
		w:     f32,
		/// Height in CSS px.
		h:     f32,
		/// Device px per CSS px; `None` keeps the current scale.
		scale: Option<f32>,
	},
	/// `wait <ms>`: let time pass (frames at 120 Hz).
	Wait(f64),
	/// `estimate-frame-costs`: estimate diagnostic timings instead of measuring
	/// wall time.
	EstimateFrameCosts,
	/// `move x y`: pointer move.
	Move {
		/// Viewport x.
		x: f32,
		/// Viewport y.
		y: f32,
	},
	/// `down [x y]`: primary button press, after moving to `(x, y)` when
	/// given (Playwright `mouse.down`); with `move` and `up` it draws drags.
	Down(Option<Vec2>),
	/// `up [x y]`: primary button release, after moving to `(x, y)` when
	/// given (Playwright `mouse.up`).
	Up(Option<Vec2>),
	/// `click x y | click <selector>` (`dblclick`: two clicks, the second
	/// with click count 2), then [`ClickOpts`].
	Click {
		/// Where.
		target: ClickTarget,
		/// 1, or 2 for `dblclick`.
		clicks: u32,
		/// Button and modifiers.
		opts:   ClickOpts,
	},
	/// `hover <selector>`: pointer to an element's center. Its tooltip shows
	/// once the pointer rests there 500 ms (`hover .x` then `wait 700` shots
	/// it settled; `move` arms one too, presses, keys and wheels dismiss it).
	Hover(String),
	/// `wheel dx dy [ctrl|meta|alt|shift]… [phase P] [momentum P] [lines]` at
	/// the current pointer position.
	Wheel {
		/// Horizontal delta in CSS px.
		dx:   f32,
		/// Vertical delta in CSS px.
		dy:   f32,
		/// Modifiers, phases, line deltas.
		opts: WheelOpts,
	},
	/// `pinch X Y SCALE [steps N]`: a phased trackpad pinch anchored at
	/// `(X, Y)`: `Began`, `steps` `Changed` magnifications whose factors
	/// multiply to `scale`, `Ended`, one frame apart.
	Pinch {
		/// The anchor (the pointer moves there first).
		at:    Vec2,
		/// Total zoom factor (> 0; 2 zooms in 2x).
		scale: f32,
		/// `Changed` events (≥ 1; [`GESTURE_STEPS`] by default).
		steps: u32,
	},
	/// `rotate X Y DEGREES [steps N]`: a phased trackpad rotation about
	/// `(X, Y)` by `degrees` (positive clockwise), shaped like `pinch`.
	Rotate {
		/// The anchor (the pointer moves there first).
		at:      Vec2,
		/// Total rotation in degrees, positive clockwise.
		degrees: f32,
		/// `Changed` events (≥ 1; [`GESTURE_STEPS`] by default).
		steps:   u32,
	},
	/// `smart-magnify X Y`: a two-finger double tap at `(X, Y)`.
	SmartMagnify(Vec2),
	/// `swipe left|right [X Y] [discrete]`, `swipe up|down [X Y] discrete`:
	/// a navigation swipe whose fingers move `direction`, at `(X, Y)` or the
	/// current pointer. Interactive (default): a two-finger trackpad scroll
	/// gesture traveling [`SWIPE_TRAVEL`] of the viewport width, which the
	/// document may turn into a swipe; `discrete`: one `swipeWithEvent:`.
	Swipe {
		/// The way the fingers move.
		direction: SwipeDirection,
		/// Where; `None`: the current pointer.
		at:        Option<Vec2>,
		/// A discrete three-finger swipe instead of a scroll gesture.
		discrete:  bool,
	},
	/// `swipe up|down [X Y] [to P] [hold]`, `swipe left|right [X Y] fingers
	/// [to P] [hold]`: three fingers moving together on the trackpad
	/// `direction`, over `(X, Y)` or the current pointer, until the swipe's
	/// progress reaches `to`; `hold` leaves them down.
	FingerSwipe {
		/// The way the fingers move.
		direction: SwipeDirection,
		/// Where; `None`: the current pointer.
		at:        Option<Vec2>,
		/// Travel as swipe progress, `0 < to ≤ 1`.
		to:        f32,
		/// The fingers stay down.
		hold:      bool,
	},
	/// `force-click X Y | force-click <selector>`: move there, press, Force
	/// Touch pressure stage 1, stage 2, back to stage 1, release, one frame
	/// apart.
	ForceClick(ClickTarget),
	/// `touch down|move|up ID X Y`, `touch move ID X Y steps N`, `touch
	/// cancel ID`, `touch tap ID X Y [taps N]`: a finger on a touch screen.
	Touch {
		/// The touch's pointer id (the first finger down is the primary one).
		id:     u32,
		/// What it does.
		action: TouchAction,
	},
	/// `key <combo>` (`Meta+k`, `Escape`, `[`). `Meta` is the platform's
	/// shortcut key and `Ctrl` is ⌃ on Apple keyboards but the Windows/Super
	/// key on PCs ([`crate::synth::parse_combo`]): a PC's Ctrl+D is `Meta+d`.
	Key(String),
	/// `keydown <combo>`: key down only (`keydown Alt`: a modifier key
	/// alone, as `flagsChanged:` reports it, held for the pointer and key
	/// input that follows until its `keyup`).
	KeyDown(String),
	/// `keyup <combo>`: key up only (`keyup Alt` releases the modifier).
	KeyUp(String),
	/// `type "<text>"` into the focused element.
	Type(String),
	/// `preedit "<text>"`: IME composition text (empty ends it).
	Preedit(String),
	/// `commit "<text>" [<combo>]`: IME-committed text; with a key, the IME
	/// commits as that key goes down and passes the key on, as macOS Hangul
	/// input methods do with Enter, Tab, Escape and the arrows (`keyDown:`,
	/// `insertText:`, then the key binding's `doCommandBySelector:`).
	Commit {
		/// The committed text.
		text: String,
		/// The key the IME commits on and passes on.
		key:  Option<String>,
	},
	/// `select-text ANCHOR FOCUS`: the host's text system moves the focused
	/// field's selection to these byte offsets of the text it reads (a
	/// keyboard selecting the word its suggestion replaces, before the
	/// `commit`).
	SelectText {
		/// Where the selection starts.
		anchor: usize,
		/// Where it ends (the caret).
		focus:  usize,
	},
	/// `window-focus on|off`: the window becomes / stops being key.
	WindowFocus(bool),
	/// `appearance light|dark`: the system appearance (`true`: dark).
	Appearance(bool),
	/// `locale <tag>|auto`: override the locale or restore the default.
	Locale(String),
	/// `reduce-motion on|off`: the system Reduce Motion setting.
	ReduceMotion(bool),
	/// `battery on|off`: the machine runs on battery (endless animations
	/// sample at half rate).
	Battery(bool),
	/// `reduce-transparency on|off`: prefer opaque material fallbacks; available
	/// with `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	ReduceTransparency(bool),
	/// `increase-contrast on|off`: prefer higher contrast.
	IncreaseContrast(bool),
	/// `differentiate-without-color on|off`: use non-color status cues.
	DifferentiateWithoutColor(bool),
	/// `freeze-anims`: stop the document timeline.
	FreezeAnims,
	/// `thaw`: resume the stopped document timeline.
	Thaw,
	/// `motion-at <ms>`: stop the document timeline and put every running
	/// animation `ms` into its run, the app's own motion with it.
	MotionAt(f64),
	/// `advance <ms>`: stop the document timeline and move the app clock and
	/// its timers `ms` on while style motion holds still.
	Advance(f64),
	/// `shot <name>`: capture `<name>.png` + `<name>.layout.json`.
	Shot(String),
	/// `compare <name> <reference.png>`: `shot <name>`, then diff it against
	/// the reference ([`crate::compare`]) and print the report.
	Compare {
		/// The shot's name.
		name:      String,
		/// The reference PNG.
		reference: PathBuf,
	},
	/// `boxes [selector]`: print every element's box, or the selector's
	/// matches with their rules ([`crate::dump::layout_text`]).
	Boxes(Option<String>),
	/// `record start|speed|stop`: film the target document (headless).
	Record(Record),
	/// `target <name>`: send later commands to the named document.
	Target(String),
	/// `menu <id>`: choose an enabled menu action of the target document.
	Menu(String),
	/// `menu-close`: dismiss the target document's context menu.
	MenuClose,
	/// `a11y ACTION SELECTOR [VALUE]`: an assistive-technology action on the
	/// first element matching a CSS selector.
	A11y {
		/// What (one of [`A11Y_ACTIONS`]).
		action:   Action,
		/// The target element.
		selector: String,
		/// The action's value.
		data:     A11yData,
	},
	/// `drop TARGET [file PATH]... [text "T"] [url U]... [copy|move|link]
	/// [hold]`: a system drag entering, moving over and dropping on `target`.
	Drop {
		/// Where.
		target: ClickTarget,
		/// What the drag carries.
		data:   DragData,
		/// The only operation the source allows; `None`: any.
		op:     Option<DropOp>,
		/// Stay over `target` without dropping.
		hold:   bool,
	},
	/// `drag-end [copy|move|link|none]`: the system ends the drag out of the
	/// window with the operation the target performed.
	DragEnd(Option<DropOp>),
	/// `clipboard [text "T"] [html "H"] [file PATH]... [flavor TYPE PATH]...`
	/// / `clipboard clear`: the clipboard holds exactly these flavors.
	Clipboard(ClipboardFill),
}

/// Frames per second of a `record start` without `fps`.
pub const RECORD_FPS: u32 = 60;

/// Most frames per second `record start` takes.
pub const RECORD_FPS_MAX: u32 = 240;

/// What the `record` command does.
#[derive(Clone, Debug, PartialEq)]
pub enum Record {
	/// `start NAME [fps N] [speed X]`: starts filming the target document
	/// into `NAME.mp4`.
	Start {
		/// The video's file stem.
		name:  String,
		/// Frames per second of video.
		fps:   u32,
		/// App time per video time: above 1 a time-lapse, below slow motion.
		speed: f64,
	},
	/// `speed X`: films at another pace from the next frame on.
	Speed(f64),
	/// `stop`: finishes the video.
	Stop,
}

/// What the `clipboard` command puts on the clipboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardFill {
	/// Plain text.
	pub text:    Option<String>,
	/// HTML.
	pub html:    Option<String>,
	/// File paths.
	pub files:   Vec<PathBuf>,
	/// Raw flavors: each type with the file holding its bytes.
	pub flavors: Vec<(String, PathBuf)>,
}

impl ClipboardFill {
	/// The clipboard contents, reading each raw flavor's file.
	///
	/// # Errors
	/// A flavor's file cannot be read.
	pub fn data(&self) -> Result<ClipboardData, String> {
		let custom = self
			.flavors
			.iter()
			.map(|(kind, path)| {
				std::fs::read(path)
					.map(|bytes| (kind.clone(), bytes))
					.map_err(|e| {
						stencil_i18n::tr!(
							"scenario.clipboard_read",
							path = path.to_string_lossy(),
							error = e.to_string(),
						)
					})
			})
			.collect::<Result<_, _>>()?;
		Ok(ClipboardData {
			text: self.text.clone(),
			html: self.html.clone(),
			image: None,
			svg_image: None,
			files: self.files.clone(),
			custom,
		})
	}
}

impl Op {
	/// The command word.
	pub const fn name(&self) -> &'static str {
		match self {
			Self::Size { .. } => "size",
			Self::Wait(_) => "wait",
			Self::EstimateFrameCosts => "estimate-frame-costs",
			Self::Move { .. } => "move",
			Self::Down(_) => "down",
			Self::Up(_) => "up",
			Self::Click { clicks: 2, .. } => "dblclick",
			Self::Click { .. } => "click",
			Self::Hover(_) => "hover",
			Self::Wheel { .. } => "wheel",
			Self::Pinch { .. } => "pinch",
			Self::Rotate { .. } => "rotate",
			Self::SmartMagnify(_) => "smart-magnify",
			Self::Swipe { .. } | Self::FingerSwipe { .. } => "swipe",
			Self::ForceClick(_) => "force-click",
			Self::Touch { .. } => "touch",
			Self::Key(_) => "key",
			Self::KeyDown(_) => "keydown",
			Self::KeyUp(_) => "keyup",
			Self::Type(_) => "type",
			Self::Preedit(_) => "preedit",
			Self::Commit { .. } => "commit",
			Self::SelectText { .. } => "select-text",
			Self::WindowFocus(_) => "window-focus",
			Self::Appearance(_) => "appearance",
			Self::Locale(_) => "locale",
			Self::ReduceMotion(_) => "reduce-motion",
			Self::Battery(_) => "battery",
			#[cfg(feature = "reduce-transparency")]
			Self::ReduceTransparency(_) => "reduce-transparency",
			Self::IncreaseContrast(_) => "increase-contrast",
			Self::DifferentiateWithoutColor(_) => "differentiate-without-color",
			Self::FreezeAnims => "freeze-anims",
			Self::Thaw => "thaw",
			Self::MotionAt(_) => "motion-at",
			Self::Advance(_) => "advance",
			Self::Shot(_) => "shot",
			Self::Compare { .. } => "compare",
			Self::Boxes(_) => "boxes",
			Self::Record(_) => "record",
			Self::Target(_) => "target",
			Self::Menu(_) => "menu",
			Self::MenuClose => "menu-close",
			Self::A11y { .. } => "a11y",
			Self::Drop { .. } => "drop",
			Self::DragEnd(_) => "drag-end",
			Self::Clipboard(_) => "clipboard",
		}
	}

	/// Whether it is user input (a context menu open in the target document
	/// is dismissed first, like a real modal menu).
	pub const fn is_input(&self) -> bool {
		matches!(
			self,
			Self::Move { .. }
				| Self::Down(_)
				| Self::Up(_)
				| Self::Click { .. }
				| Self::Hover(_)
				| Self::Wheel { .. }
				| Self::Pinch { .. }
				| Self::Rotate { .. }
				| Self::SmartMagnify(_)
				| Self::Swipe { .. }
				| Self::FingerSwipe { .. }
				| Self::ForceClick(_)
				| Self::Touch { .. }
				| Self::Key(_)
				| Self::KeyDown(_)
				| Self::KeyUp(_)
				| Self::Type(_)
				| Self::Preedit(_)
				| Self::Commit { .. }
				| Self::SelectText { .. }
				| Self::A11y { .. }
				| Self::Drop { .. }
				| Self::DragEnd(_)
		)
	}

	/// Parses a harness command; `Ok(None)` when `a`'s word is not one.
	pub(crate) fn parse(a: &Args<'_>) -> Result<Option<Self>, String> {
		Ok(Some(match a.head {
			"size" => {
				if a.len() != 2 && a.len() != 3 {
					return Err(stencil_i18n::tr!("scenario.size_arity", count = a.len()));
				}
				let scale = if a.len() == 3 {
					Some(a.num32(2, "scale")?)
				} else {
					None
				};
				if scale.is_some_and(|s| s <= 0.0) {
					return Err(stencil_i18n::tr!("scenario.size_scale").into_owned());
				}
				Self::Size { w: a.num32(0, "W")?, h: a.num32(1, "H")?, scale }
			},
			"wait" => {
				a.arity(1)?;
				Self::Wait(a.num(0, "ms")?)
			},
			"estimate-frame-costs" => {
				a.arity(0)?;
				Self::EstimateFrameCosts
			},
			"move" => {
				a.arity(2)?;
				Self::Move { x: a.num32(0, "x")?, y: a.num32(1, "y")? }
			},
			"down" | "up" => {
				let at = match a.len() {
					0 => None,
					2 => Some(a.point(0)?),
					n => {
						return Err(stencil_i18n::tr!(
							"scenario.mouse_button_arity",
							command = a.head,
							count = n,
						));
					},
				};
				if a.head == "down" {
					Self::Down(at)
				} else {
					Self::Up(at)
				}
			},
			"click" | "dblclick" => {
				let (end, opts) = click_opts(a.args);
				let t = Args { head: a.head, args: &a.args[..end] };
				let target = if t.len() == 2 && t.is_num(0) && t.is_num(1) {
					ClickTarget::At(t.point(0)?)
				} else {
					ClickTarget::Selector(t.rest(0)?)
				};
				let clicks = if a.head == "click" { 1 } else { 2 };
				Self::Click { target, clicks, opts }
			},
			"hover" => Self::Hover(a.rest(0)?),
			"wheel" => {
				if a.len() < 2 {
					a.arity(2)?;
				}
				let opts = wheel_opts(&a.args[2..])?;
				Self::Wheel { dx: a.num32(0, "dx")?, dy: a.num32(1, "dy")?, opts }
			},
			"pinch" | "rotate" => {
				let usage = if a.head == "pinch" {
					"X Y SCALE [steps N]"
				} else {
					"X Y DEGREES [steps N]"
				};
				let steps = opt_steps(a, 3, GESTURE_STEPS, usage)?;
				let at = a.point(0)?;
				if a.head == "pinch" {
					let scale = a.num32(2, "SCALE")?;
					if scale <= 0.0 {
						return Err(stencil_i18n::tr!("scenario.pinch_scale", scale = scale.to_string()));
					}
					Self::Pinch { at, scale, steps }
				} else {
					Self::Rotate { at, degrees: a.num32(2, "DEGREES")?, steps }
				}
			},
			"smart-magnify" => {
				a.arity(2)?;
				Self::SmartMagnify(a.point(0)?)
			},
			"swipe" => parse_swipe(a)?,
			"force-click" => Self::ForceClick(if a.len() == 2 && a.is_num(0) && a.is_num(1) {
				ClickTarget::At(a.point(0)?)
			} else {
				ClickTarget::Selector(a.rest(0)?)
			}),
			"touch" => parse_touch(a)?,
			"key" => Self::Key(a.text()?),
			"keydown" => Self::KeyDown(a.text()?),
			"keyup" => Self::KeyUp(a.text()?),
			"type" => Self::Type(a.text()?),
			"preedit" => Self::Preedit(a.text()?),
			"commit" => match a.args {
				[text] => Self::Commit { text: text.text.clone(), key: None },
				[text, key] => Self::Commit { text: text.text.clone(), key: Some(key.text.clone()) },
				_ => {
					return Err(stencil_i18n::tr!("scenario.commit_arity", count = a.len()));
				},
			},
			"select-text" => {
				a.arity(2)?;
				let offset = |i, name| {
					a.num(i, name).and_then(|n| {
						(n >= 0.0 && n.fract() == 0.0)
							.then_some(n as usize)
							.ok_or_else(|| stencil_i18n::tr!("scenario.byte_offset", name = name, n = n))
					})
				};
				Self::SelectText { anchor: offset(0, "ANCHOR")?, focus: offset(1, "FOCUS")? }
			},
			"window-focus" => Self::WindowFocus(a.on_off()?),
			"appearance" => match a.text()?.as_str() {
				"light" => Self::Appearance(false),
				"dark" => Self::Appearance(true),
				v => return Err(stencil_i18n::tr!("scenario.appearance", value = format!("{v:?}"))),
			},
			"locale" => {
				let tag = a.text()?;
				locale_override(&tag).map_err(|err| err.to_string())?;
				Self::Locale(tag)
			},
			"reduce-motion" => Self::ReduceMotion(a.on_off()?),
			"battery" => Self::Battery(a.on_off()?),
			#[cfg(feature = "reduce-transparency")]
			"reduce-transparency" => Self::ReduceTransparency(a.on_off()?),
			"increase-contrast" => Self::IncreaseContrast(a.on_off()?),
			"differentiate-without-color" => Self::DifferentiateWithoutColor(a.on_off()?),
			"freeze-anims" => {
				a.arity(0)?;
				Self::FreezeAnims
			},
			"thaw" => {
				a.arity(0)?;
				Self::Thaw
			},
			"motion-at" => {
				a.arity(1)?;
				let ms = a.num(0, "ms")?;
				if ms < 0.0 {
					return Err(stencil_i18n::tr!("scenario.negative_motion").into_owned());
				}
				Self::MotionAt(ms)
			},
			"advance" => {
				a.arity(1)?;
				let ms = a.num(0, "ms")?;
				if ms < 0.0 {
					return Err(stencil_i18n::tr!("scenario.negative_advance").into_owned());
				}
				Self::Advance(ms)
			},
			"shot" => Self::Shot(file_stem("shot", a.text()?)?),
			"compare" => {
				a.arity(2)?;
				Self::Compare {
					name:      file_stem("compare", a.args[0].text.clone())?,
					reference: PathBuf::from(&a.args[1].text),
				}
			},
			"boxes" => Self::Boxes(if a.is_empty() { None } else { Some(a.rest(0)?) }),
			"record" => Self::Record(parse_record(a)?),
			"target" => Self::Target(a.text()?),
			"menu" => Self::Menu(a.text()?),
			"menu-close" => {
				a.arity(0)?;
				Self::MenuClose
			},
			"a11y" => a11y(a)?,
			"drop" => parse_drop(a)?,
			"drag-end" => match a.len() {
				0 => Self::DragEnd(None),
				1 => match a.args[0].text.as_str() {
					"none" => Self::DragEnd(None),
					word => Self::DragEnd(Some(drop_op(word).ok_or_else(|| {
						stencil_i18n::tr!("scenario.drag_end", word = format!("{word:?}"))
					})?)),
				},
				n => {
					return Err(stencil_i18n::tr!("scenario.drag_end_arity", count = n));
				},
			},
			"clipboard" => parse_clipboard(a)?,
			_ => return Ok(None),
		}))
	}
}

/// Resolves a locale command's tag, or `None` to restore the default.
pub(crate) fn locale_override(
	tag: &str,
) -> Result<Option<stencil_i18n::Locale>, crate::CommandError> {
	if tag.eq_ignore_ascii_case("auto") {
		return Ok(None);
	}
	stencil_i18n::Locale::parse(tag).map(Some).map_err(|_| {
		crate::CommandError::Failed(stencil_i18n::tr!(
			"scenario.invalid_locale",
			tag = format!("{tag:?}"),
		))
	})
}

/// Canonical DSL spelling; parses back to the same command.
impl fmt::Display for Op {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.name())?;
		match self {
			Self::Size { w, h, scale } => {
				write!(f, " {w} {h}")?;
				if let Some(s) = scale {
					write!(f, " {s}")?;
				}
				Ok(())
			},
			Self::FreezeAnims | Self::Thaw | Self::MenuClose | Self::EstimateFrameCosts => Ok(()),
			Self::Wait(ms) | Self::MotionAt(ms) | Self::Advance(ms) => write!(f, " {ms}"),
			Self::Record(Record::Start { name, fps, speed }) => {
				write!(f, " start {name}")?;
				if *fps != RECORD_FPS {
					write!(f, " fps {fps}")?;
				}
				if *speed != 1.0 {
					write!(f, " speed {speed}")?;
				}
				Ok(())
			},
			Self::Record(Record::Speed(speed)) => write!(f, " speed {speed}"),
			Self::Record(Record::Stop) => f.write_str(" stop"),
			#[cfg(feature = "reduce-transparency")]
			Self::ReduceTransparency(on) => write!(f, " {}", if *on { "on" } else { "off" }),
			Self::WindowFocus(on)
			| Self::ReduceMotion(on)
			| Self::Battery(on)
			| Self::IncreaseContrast(on)
			| Self::DifferentiateWithoutColor(on) => {
				write!(f, " {}", if *on { "on" } else { "off" })
			},
			Self::Appearance(dark) => write!(f, " {}", if *dark { "dark" } else { "light" }),
			Self::Locale(tag) => {
				f.write_str(" ")?;
				word(f, tag)
			},
			Self::Hover(query) => write!(f, " {query}"),
			Self::Move { x, y } => write!(f, " {x} {y}"),
			Self::Down(at) | Self::Up(at) => match at {
				Some(at) => write!(f, " {} {}", at.x, at.y),
				None => Ok(()),
			},
			Self::Click { target, opts, .. } => {
				match target {
					ClickTarget::At(at) => write!(f, " {} {}", at.x, at.y)?,
					ClickTarget::Selector(selector) => write!(f, " {selector}")?,
				}
				match opts.button {
					ClickButton::Left => {},
					ClickButton::Right => f.write_str(" right")?,
					ClickButton::Middle => f.write_str(" middle")?,
				}
				mod_words(f, opts.mods)
			},
			Self::Wheel { dx, dy, opts } => {
				write!(f, " {dx} {dy}")?;
				mod_words(f, opts.mods)?;
				if opts.phase != ScrollPhase::None {
					write!(f, " phase {}", phase_name(opts.phase))?;
				}
				if opts.momentum != ScrollPhase::None {
					write!(f, " momentum {}", phase_name(opts.momentum))?;
				}
				if opts.lines {
					f.write_str(" lines")?;
				}
				Ok(())
			},
			Self::Pinch { at, scale: value, steps } | Self::Rotate { at, degrees: value, steps } => {
				write!(f, " {} {} {value}", at.x, at.y)?;
				if *steps != GESTURE_STEPS {
					write!(f, " steps {steps}")?;
				}
				Ok(())
			},
			Self::SmartMagnify(at) => write!(f, " {} {}", at.x, at.y),
			Self::Swipe { direction, at, discrete } => {
				write!(f, " {}", swipe_name(*direction))?;
				if let Some(at) = at {
					write!(f, " {} {}", at.x, at.y)?;
				}
				if *discrete {
					f.write_str(" discrete")?;
				}
				Ok(())
			},
			Self::FingerSwipe { direction, at, to, hold } => {
				write!(f, " {}", swipe_name(*direction))?;
				if let Some(at) = at {
					write!(f, " {} {}", at.x, at.y)?;
				}
				if matches!(direction, SwipeDirection::Left | SwipeDirection::Right) {
					f.write_str(" fingers")?;
				}
				if (*to - 1.0).abs() > f32::EPSILON {
					write!(f, " to {to}")?;
				}
				if *hold {
					f.write_str(" hold")?;
				}
				Ok(())
			},
			Self::ForceClick(target) => match target {
				ClickTarget::At(at) => write!(f, " {} {}", at.x, at.y),
				ClickTarget::Selector(selector) => write!(f, " {selector}"),
			},
			Self::Touch { id, action } => match action {
				TouchAction::Down(at) => write!(f, " down {id} {} {}", at.x, at.y),
				TouchAction::Move { to, steps } => {
					write!(f, " move {id} {} {}", to.x, to.y)?;
					if *steps != 1 {
						write!(f, " steps {steps}")?;
					}
					Ok(())
				},
				TouchAction::Up(at) => write!(f, " up {id} {} {}", at.x, at.y),
				TouchAction::Cancel => write!(f, " cancel {id}"),
				TouchAction::Tap { at, taps } => {
					write!(f, " tap {id} {} {}", at.x, at.y)?;
					if *taps != 1 {
						write!(f, " taps {taps}")?;
					}
					Ok(())
				},
			},
			Self::Key(combo) | Self::KeyDown(combo) | Self::KeyUp(combo) => write!(f, " {combo}"),
			Self::Type(text) | Self::Preedit(text) | Self::Commit { text, key: None } => {
				f.write_str(" ")?;
				quoted(f, text)
			},
			Self::Commit { text, key: Some(key) } => {
				f.write_str(" ")?;
				quoted(f, text)?;
				write!(f, " {key}")
			},
			Self::SelectText { anchor, focus } => write!(f, " {anchor} {focus}"),
			Self::Shot(name) | Self::Target(name) => write!(f, " {name}"),
			Self::Compare { name, reference } => {
				write!(f, " {name} ")?;
				word(f, &reference.to_string_lossy())
			},
			Self::Boxes(None) => Ok(()),
			Self::Boxes(Some(selector)) => write!(f, " {selector}"),
			Self::Menu(id) => {
				f.write_str(" ")?;
				word(f, id)
			},
			Self::A11y { action, selector, data } => {
				write!(f, " {} ", a11y_name(*action).unwrap_or("?"))?;
				word(f, selector)?;
				match data {
					A11yData::None => Ok(()),
					A11yData::Offset(at) => write!(f, " {},{}", at.x, at.y),
					A11yData::Text(text) => {
						f.write_str(" ")?;
						quoted(f, text)
					},
					A11yData::Selection(anchor, focus) => write!(f, " {anchor},{focus}"),
				}
			},
			Self::Drop { target, data, op, hold } => {
				match target {
					ClickTarget::At(at) => write!(f, " {} {}", at.x, at.y)?,
					ClickTarget::Selector(selector) => {
						f.write_str(" ")?;
						word(f, selector)?;
					},
				}
				for path in &data.files {
					f.write_str(" file ")?;
					word(f, &path.to_string_lossy())?;
				}
				if let Some(text) = &data.text {
					f.write_str(" text ")?;
					quoted(f, text)?;
				}
				for url in &data.urls {
					f.write_str(" url ")?;
					word(f, url)?;
				}
				if let Some(op) = op {
					write!(f, " {}", drop_op_name(*op))?;
				}
				if *hold {
					f.write_str(" hold")?;
				}
				Ok(())
			},
			Self::DragEnd(op) => write!(f, " {}", op.map_or("none", drop_op_name)),
			Self::Clipboard(fill) if *fill == ClipboardFill::default() => f.write_str(" clear"),
			Self::Clipboard(fill) => {
				if let Some(text) = &fill.text {
					f.write_str(" text ")?;
					quoted(f, text)?;
				}
				if let Some(html) = &fill.html {
					f.write_str(" html ")?;
					quoted(f, html)?;
				}
				for path in &fill.files {
					f.write_str(" file ")?;
					word(f, &path.to_string_lossy())?;
				}
				for (kind, path) in &fill.flavors {
					f.write_str(" flavor ")?;
					word(f, kind)?;
					f.write_str(" ")?;
					word(f, &path.to_string_lossy())?;
				}
				Ok(())
			},
		}
	}
}

/// `name` when it can name an output file (`[A-Za-z0-9_.-]+`); `head` is the
/// command the error names.
fn file_stem(head: &str, name: String) -> Result<String, String> {
	let valid = !name.is_empty()
		&& name
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
	if valid {
		Ok(name)
	} else {
		Err(stencil_i18n::tr!("scenario.invalid_file_stem", head = head, name = format!("{name:?}")))
	}
}

/// Parses `record start NAME [fps N] [speed X]`, `record speed X` and
/// `record stop`.
fn parse_record(a: &Args<'_>) -> Result<Record, String> {
	let speed = |i: usize| match a.num(i, "speed")? {
		x if x > 0.0 && x.is_finite() => Ok(x),
		x => Err(stencil_i18n::tr!("scenario.record_speed", speed = x)),
	};
	let Some((word, rest)) = a.args.split_first() else {
		return Err(stencil_i18n::tr!("scenario.record_usage").into_owned());
	};
	Ok(match (word.text.as_str(), rest) {
		("stop", []) => Record::Stop,
		("speed", [_]) => Record::Speed(speed(1)?),
		("start", [name, options @ ..]) => {
			let name = file_stem("record", name.text.clone())?;
			let (mut fps, mut pace) = (RECORD_FPS, 1.0);
			for (i, option) in options.iter().enumerate().step_by(2) {
				let at = i + 3;
				match option.text.as_str() {
					"fps" => {
						let n = a.num(at, "fps")?;
						if !(1.0..=f64::from(RECORD_FPS_MAX)).contains(&n) || n.fract() != 0.0 {
							return Err(stencil_i18n::tr!(
								"scenario.record_fps",
								max = RECORD_FPS_MAX,
								fps = n,
							));
						}
						fps = n as u32;
					},
					"speed" => pace = speed(at)?,
					other => {
						return Err(stencil_i18n::tr!(
							"scenario.record_option",
							other = format!("{other:?}"),
							usage = stencil_i18n::tr!("scenario.record_usage"),
						));
					},
				}
			}
			Record::Start { name, fps, speed: pace }
		},
		_ => return Err(stencil_i18n::tr!("scenario.record_usage").into_owned()),
	})
}

/// Parses `clipboard [text "T"] [html "H"] [file PATH]... [flavor TYPE
/// PATH]...` and `clipboard clear`.
fn parse_clipboard(a: &Args<'_>) -> Result<Op, String> {
	if let [token] = a.args
		&& token.text == "clear"
		&& !token.quoted
	{
		return Ok(Op::Clipboard(ClipboardFill::default()));
	}
	if a.is_empty() {
		return Err(stencil_i18n::tr!("scenario.clipboard_usage").into_owned());
	}
	let mut fill = ClipboardFill::default();
	let mut it = a.args.iter();
	while let Some(t) = it.next() {
		let word = t.text.as_str();
		let mut value = || {
			it.next()
				.map(|v| v.text.clone())
				.ok_or_else(|| stencil_i18n::tr!("scenario.clipboard_option_value", word = word))
		};
		match word {
			"text" if fill.text.is_some() => {
				return Err(stencil_i18n::tr!("scenario.clipboard_text_twice",).into_owned());
			},
			"text" => fill.text = Some(value()?),
			"html" if fill.html.is_some() => {
				return Err(stencil_i18n::tr!("scenario.clipboard_html_twice",).into_owned());
			},
			"html" => fill.html = Some(value()?),
			"file" => fill.files.push(value()?.into()),
			"flavor" => {
				let kind = value()?;
				let path = it
					.next()
					.ok_or_else(|| stencil_i18n::tr!("scenario.clipboard_flavor", kind = &kind))?;
				fill.flavors.push((kind, path.text.clone().into()));
			},
			_ => {
				return Err(stencil_i18n::tr!(
					"scenario.clipboard_option",
					word = format!("{word:?}"),
					usage = stencil_i18n::tr!("scenario.clipboard_usage"),
				));
			},
		}
	}
	Ok(Op::Clipboard(fill))
}

/// The `swipe` command's directions by DSL name.
const SWIPE_DIRECTIONS: [(&str, SwipeDirection); 4] = [
	("left", SwipeDirection::Left),
	("right", SwipeDirection::Right),
	("up", SwipeDirection::Up),
	("down", SwipeDirection::Down),
];

/// The DSL name of a swipe direction.
fn swipe_name(direction: SwipeDirection) -> &'static str {
	SWIPE_DIRECTIONS
		.iter()
		.find(|(_, d)| *d == direction)
		.map_or("?", |(name, _)| name)
}

/// Parses the optional `steps N` after `a`'s first `fixed` arguments:
/// `default` when absent; `usage` (the arguments' grammar) names the
/// command's shape in errors.
fn opt_steps(a: &Args<'_>, fixed: usize, default: u32, usage: &str) -> Result<u32, String> {
	match a.args.get(fixed..) {
		Some([]) => Ok(default),
		_ => opt_count(a, fixed, "steps", usage),
	}
}

/// The count after the `fixed` arguments: `<name> N`, a whole number ≥ 1,
/// or 1 without one.
fn opt_count(a: &Args<'_>, fixed: usize, name: &str, usage: &str) -> Result<u32, String> {
	match a.args.get(fixed..) {
		Some([]) => Ok(1),
		Some([word, _]) if word.text == name && !word.quoted => {
			let n = a.num(fixed + 1, name)?;
			if n >= 1.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX) {
				Ok(n as u32)
			} else {
				Err(stencil_i18n::tr!(
					"scenario.positive_integer",
					command = a.head,
					name = name,
					value = n,
				))
			}
		},
		_ => Err(stencil_i18n::tr!("scenario.expected_format", command = a.head, usage = usage)),
	}
}

/// Parses `swipe left|right [X Y] [discrete]` / `swipe up|down [X Y]
/// [to P] [hold]` / `swipe left|right [X Y] fingers [to P] [hold]` /
/// `swipe up|down [X Y] discrete`.
fn parse_swipe(a: &Args<'_>) -> Result<Op, String> {
	let Some((word, rest)) = a.args.split_first() else {
		return Err(stencil_i18n::tr!("scenario.swipe_usage").into_owned());
	};
	let direction = SWIPE_DIRECTIONS
		.iter()
		.find(|(name, _)| *name == word.text)
		.map(|(_, d)| *d)
		.ok_or_else(|| {
			stencil_i18n::tr!("scenario.swipe_direction", direction = format!("{:?}", word.text),)
		})?;
	let (rest, discrete) = match rest {
		[head @ .., last] if last.text == "discrete" && !last.quoted => (head, true),
		_ => (rest, false),
	};
	let (rest, hold) = match rest {
		[head @ .., last] if last.text == "hold" && !last.quoted => (head, true),
		_ => (rest, false),
	};
	let (rest, to) = match rest {
		[head @ .., word, n] if word.text == "to" && !word.quoted => {
			let to = Args { head: a.head, args: &rest[rest.len() - 2..] }.num(1, "to")?;
			if !(to > 0.0 && to <= 1.0) {
				return Err(stencil_i18n::tr!("scenario.swipe_progress", progress = &n.text));
			}
			(head, Some(to))
		},
		_ => (rest, None),
	};
	let (rest, fingers) = match rest {
		[head @ .., last] if last.text == "fingers" && !last.quoted => (head, true),
		_ => (rest, false),
	};
	let at = match rest {
		[] => None,
		[_, _] => Some(Args { head: a.head, args: rest }.point(0)?),
		_ => return Err(stencil_i18n::tr!("scenario.swipe_usage").into_owned()),
	};
	let vertical = matches!(direction, SwipeDirection::Up | SwipeDirection::Down);
	if fingers && discrete {
		return Err(stencil_i18n::tr!("scenario.swipe_usage").into_owned());
	}
	if (vertical || fingers) && !discrete {
		#[expect(clippy::cast_possible_truncation, reason = "a progress in (0, 1]")]
		let to = to.unwrap_or(1.0) as f32;
		return Ok(Op::FingerSwipe { direction, at, to, hold });
	}
	if to.is_some() || hold {
		return Err(stencil_i18n::tr!("scenario.swipe_usage").into_owned());
	}
	Ok(Op::Swipe { direction, at, discrete })
}

/// Parses `touch down|move|up ID X Y [steps N]` / `touch cancel ID` /
/// `touch tap ID X Y [taps N]`.
fn parse_touch(a: &Args<'_>) -> Result<Op, String> {
	let Some((verb, rest)) = a.args.split_first() else {
		return Err(stencil_i18n::tr!("scenario.touch_usage").into_owned());
	};
	let b = Args { head: a.head, args: rest };
	let action = match verb.text.as_str() {
		"cancel" if b.len() == 1 => TouchAction::Cancel,
		"cancel" => return Err(stencil_i18n::tr!("scenario.touch_cancel").into_owned()),
		"down" | "up" if b.len() == 3 => {
			let at = b.point(1)?;
			if verb.text == "down" {
				TouchAction::Down(at)
			} else {
				TouchAction::Up(at)
			}
		},
		"down" | "up" => return Err(stencil_i18n::tr!("scenario.touch_position", verb = &verb.text)),
		"move" => {
			let steps = opt_steps(&b, 3, 1, "move ID X Y [steps N]")?;
			TouchAction::Move { to: b.point(1)?, steps }
		},
		"tap" => {
			let taps = opt_count(&b, 3, "taps", "tap ID X Y [taps N]")?;
			TouchAction::Tap { at: b.point(1)?, taps }
		},
		_ => return Err(stencil_i18n::tr!("scenario.touch_usage").into_owned()),
	};
	let id = b.num(0, "ID")?;
	if id < 0.0 || id.fract() != 0.0 || id > f64::from(u32::MAX) {
		return Err(stencil_i18n::tr!("scenario.touch_id", id = id));
	}
	Ok(Op::Touch { id: id as u32, action })
}

/// The DSL name of a drop operation.
pub const fn drop_op_name(op: DropOp) -> &'static str {
	match op {
		DropOp::Copy => "copy",
		DropOp::Move => "move",
		DropOp::Link => "link",
	}
}

/// The drop operation named `word`.
fn drop_op(word: &str) -> Option<DropOp> {
	[DropOp::Copy, DropOp::Move, DropOp::Link]
		.into_iter()
		.find(|&op| drop_op_name(op) == word)
}

/// Parses `drop TARGET [file PATH]... [text "T"] [url U]... [copy|move|link]
/// [hold]`.
fn parse_drop(a: &Args<'_>) -> Result<Op, String> {
	let (target, rest) = if a.len() >= 2 && a.is_num(0) && a.is_num(1) {
		(ClickTarget::At(a.point(0)?), &a.args[2..])
	} else {
		match a.args {
			[selector, rest @ ..] => (ClickTarget::Selector(selector.text.clone()), rest),
			[] => {
				return Err(stencil_i18n::tr!("scenario.drop_usage").into_owned());
			},
		}
	};
	let (mut data, mut op, mut hold) = (DragData::default(), None, false);
	let mut it = rest.iter();
	while let Some(t) = it.next() {
		let word = t.text.as_str();
		if word == "hold" && !t.quoted {
			hold = true;
			continue;
		}
		if let Some(o) = drop_op(word).filter(|_| !t.quoted) {
			if op.replace(o).is_some() {
				return Err(stencil_i18n::tr!("scenario.drop_op_twice").into_owned());
			}
			continue;
		}
		let mut value = || {
			it.next()
				.map(|v| v.text.clone())
				.ok_or_else(|| stencil_i18n::tr!("scenario.drop_option_value", word = word))
		};
		match word {
			"file" => data.files.push(value()?.into()),
			"text" if data.text.is_some() => {
				return Err(stencil_i18n::tr!("scenario.drop_text_twice",).into_owned());
			},
			"text" => data.text = Some(value()?),
			"url" => data.urls.push(value()?),
			_ => return Err(stencil_i18n::tr!("scenario.drop_option", word = format!("{word:?}"))),
		}
	}
	if data == DragData::default() {
		return Err(stencil_i18n::tr!("scenario.drop_empty").into_owned());
	}
	Ok(Op::Drop { target, data, op, hold })
}

/// Parses `a11y ACTION SELECTOR [VALUE]`.
fn a11y(a: &Args<'_>) -> Result<Op, String> {
	let [name, selector, value @ ..] = a.args else {
		return Err(stencil_i18n::tr!("scenario.a11y_usage").into_owned());
	};
	let (_, action) = A11Y_ACTIONS
		.iter()
		.find(|(n, _)| *n == name.text)
		.ok_or_else(|| {
			stencil_i18n::tr!("scenario.a11y_action", action = format!("{:?}", name.text),)
		})?;
	let name = name.text.as_str();
	let data = match action {
		Action::SetScrollOffset => {
			let (x, y) = a11y_pair(name, "X,Y", value)?;
			A11yData::Offset(stencil_math::DVec2::new(x, y))
		},
		Action::SetTextSelection => {
			let (anchor, focus) = a11y_pair(name, "ANCHOR,FOCUS", value)?;
			A11yData::Selection(anchor, focus)
		},
		Action::SetValue | Action::ReplaceSelectedText => match value {
			[] => return Err(stencil_i18n::tr!("scenario.a11y_value_missing", name = name)),
			// One token verbatim: a quoted "" clears.
			[text] => A11yData::Text(text.text.clone()),
			_ => A11yData::Text(a.rest(2)?),
		},
		_ if value.is_empty() => A11yData::None,
		_ => return Err(stencil_i18n::tr!("scenario.a11y_no_value", name = name)),
	};
	Ok(Op::A11y { action: *action, selector: selector.text.clone(), data })
}

/// Parses the `X,Y` (or `X Y`) value of `a11y` action `name`.
fn a11y_pair<T: std::str::FromStr>(
	name: &str,
	what: &str,
	value: &[Token],
) -> Result<(T, T), String> {
	let joined = value
		.iter()
		.map(|t| t.text.as_str())
		.collect::<Vec<_>>()
		.join(" ");
	let parts: Vec<&str> = joined
		.split(|c: char| c == ',' || c.is_whitespace())
		.filter(|p| !p.is_empty())
		.collect();
	let num = |s: &str| {
		s.parse().map_err(|_| {
			stencil_i18n::tr!("scenario.a11y_number", name = name, value = format!("{s:?}"),)
		})
	};
	match parts[..] {
		[x, y] => Ok((num(x)?, num(y)?)),
		_ => Err(stencil_i18n::tr!(
			"scenario.a11y_expected_value",
			name = name,
			what = what,
			joined = format!("{joined:?}"),
		)),
	}
}

/// An app's own scenario commands (the harness's `window.__demo` hooks): a
/// [`Grammar`] reads the lines starting with its words, which no other
/// command set may claim ([`Commands`]), and `help dev` lists its forms.
pub trait World: Grammar {
	/// The app they drive.
	type App;

	/// Runs the command on `app`; the settle is how long the next command
	/// waits.
	///
	/// # Errors
	/// The command is unsupported, failed, or ends what the scenario can do.
	fn run(&self, app: &mut Self::App) -> Result<crate::Settle<Self::App>, crate::CommandError>;

	/// What the command answers a control client with, beside having run:
	/// `None` for a command that only acts. Asked once [`Self::run`]
	/// returned, and sent when the command settled; an object's fields go
	/// into the reply line, another value as its `value`
	/// ([`crate::control::reply`]).
	fn answer(&self, _app: &Self::App) -> Option<serde_json::Value> {
		None
	}

	/// Imports a local session recording as timed scenario lines for `film`.
	/// Returns an error when the app cannot replay this recording.
	fn film_session(_path: &std::path::Path) -> Result<Vec<String>, String> {
		Err("this app does not import session recordings".into())
	}

	/// The file a `drop … file PATH` carries for `path` as the scenario wrote
	/// it: an app may hand out its own copy of a committed fixture (one in
	/// the session's scratch directory, so no shot shows where the checkout
	/// lies). `path` itself by default.
	fn dropped_file(_app: &mut Self::App, path: &std::path::Path) -> std::path::PathBuf {
		path.to_path_buf()
	}
}

/// The world of an app without commands of its own (`#[app]` without
/// `world`): it reads no line.
pub struct NoWorld<A>(std::marker::PhantomData<A>);

impl<A> fmt::Display for NoWorld<A> {
	fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
		Ok(())
	}
}

impl<A> Grammar for NoWorld<A> {
	const FORMS: &'static [Form] = &[];

	fn claim(_: &[Token]) -> Option<Result<Self, String>> {
		None
	}
}

impl<A> World for NoWorld<A> {
	type App = A;

	fn run(&self, _: &mut A) -> Result<crate::Settle<A>, crate::CommandError> {
		Ok(crate::Settle::NONE)
	}
}

/// One scenario command: the harness's, an extension's or the app's.
#[derive(Clone, Debug, PartialEq)]
pub enum Command<W> {
	/// A harness command.
	Op(Op),
	/// A command of the app's extension whose set is named `set`
	/// ([`Extension::command`](stencil_window::Extension::command)).
	Extension {
		/// The extension's command set.
		set:  &'static str,
		/// The line as written.
		line: String,
	},
	/// An app command.
	World(W),
}

impl<W: fmt::Display> fmt::Display for Command<W> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Op(op) => op.fmt(f),
			Self::Extension { line, .. } => f.write_str(line),
			Self::World(world) => world.fmt(f),
		}
	}
}

/// Writes held modifiers as option words (` ctrl meta alt shift`).
fn mod_words(f: &mut fmt::Formatter<'_>, m: Modifiers) -> fmt::Result {
	let words = [(m.secondary, "ctrl"), (m.primary, "meta"), (m.alt, "alt"), (m.shift, "shift")];
	for (on, name) in words {
		if on {
			write!(f, " {name}")?;
		}
	}
	Ok(())
}

/// Folds a modifier word into `mods`; false when `word` is not one.
fn modifier(word: &str, mods: &mut Modifiers) -> bool {
	match word {
		"ctrl" | "control" => mods.secondary = true,
		"meta" | "cmd" => mods.primary = true,
		"alt" | "option" => mods.alt = true,
		"shift" => mods.shift = true,
		_ => return false,
	}
	true
}

/// Splits `click`'s trailing option words off its target: the target's
/// token count and the options.
fn click_opts(args: &[Token]) -> (usize, ClickOpts) {
	let mut opts = ClickOpts::default();
	let mut end = args.len();
	while end > 1 && !args[end - 1].quoted {
		let word = args[end - 1].text.as_str();
		if word == "right" {
			opts.button = ClickButton::Right;
		} else if word == "middle" {
			opts.button = ClickButton::Middle;
		} else if !modifier(word, &mut opts.mods) {
			break;
		}
		end -= 1;
	}
	(end, opts)
}

/// The DSL name of a scroll phase.
const fn phase_name(p: ScrollPhase) -> &'static str {
	match p {
		ScrollPhase::None => "none",
		ScrollPhase::Began => "began",
		ScrollPhase::Changed => "changed",
		ScrollPhase::Ended => "ended",
		ScrollPhase::Canceled => "canceled",
	}
}

/// Parses `wheel`'s options after `dx dy`.
fn wheel_opts(args: &[Token]) -> Result<WheelOpts, String> {
	let mut opts = WheelOpts::default();
	let mut it = args.iter();
	while let Some(t) = it.next() {
		if modifier(&t.text, &mut opts.mods) {
			continue;
		}
		match t.text.as_str() {
			"lines" => opts.lines = true,
			which @ ("phase" | "momentum") => {
				let name = it.next().map_or_default(|t| t.text.as_str());
				let phase = match name {
					"none" => ScrollPhase::None,
					"began" | "maybegin" => ScrollPhase::Began,
					"changed" => ScrollPhase::Changed,
					"ended" => ScrollPhase::Ended,
					"canceled" => ScrollPhase::Canceled,
					v => {
						return Err(stencil_i18n::tr!(
							"scenario.wheel_phase",
							which = which,
							value = format!("{v:?}"),
						));
					},
				};
				if which == "phase" {
					opts.phase = phase;
				} else {
					opts.momentum = phase;
				}
			},
			v => return Err(stencil_i18n::tr!("scenario.wheel_option", value = format!("{v:?}"))),
		}
	}
	Ok(opts)
}

/// A command plus the source line it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Step<W> {
	/// 1-based source line.
	pub line: usize,
	/// The trimmed source text.
	pub src:  String,
	/// The parsed command.
	pub cmd:  Command<W>,
}

/// Parse failure with file/line context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioError {
	/// Source name.
	pub file:    String,
	/// 1-based line.
	pub line:    usize,
	/// What is wrong.
	pub message: String,
}

impl fmt::Display for ScenarioError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&stencil_i18n::tr!(
			"scenario.parse_error",
			file = &self.file,
			line = self.line,
			message = &self.message,
		))
	}
}

impl std::error::Error for ScenarioError {}

/// Parses one line of the app whose command sets are `commands` (and whose
/// world commands are `W`): the set its first word belongs to reads it.
/// `Ok(None)` for blank and comment-only lines.
///
/// # Errors
/// The line does not read, its word is no set's, or it is a control
/// command (`dump`, `stats`: control lines only).
pub fn parse_line<W: World>(commands: &Commands, raw: &str) -> Result<Option<Command<W>>, String> {
	let tokens = tokenize(raw)?;
	let Some(a) = Args::new(&tokens) else {
		return Ok(None);
	};
	match commands.owner(a.head) {
		Some(Owner::Scenario) => match Op::parse(&a)? {
			Some(op) => Ok(Some(Command::Op(op))),
			None => {
				Err(stencil_i18n::tr!("control.unknown_command", command = format!("{:?}", a.head),))
			},
		},
		Some(Owner::Extension(set)) => {
			Ok(Some(Command::Extension { set, line: raw.trim().to_owned() }))
		},
		Some(Owner::World) => match W::from_tokens(&tokens) {
			Some(world) => world.map(|w| Some(Command::World(w))),
			None => {
				Err(stencil_i18n::tr!("control.unknown_command", command = format!("{:?}", a.head),))
			},
		},
		Some(Owner::Control) => Err(stencil_i18n::tr!("scenario.control_only", command = a.head)),
		None => Err(stencil_i18n::tr!("control.unknown_command", command = format!("{:?}", a.head))),
	}
}

/// Parses one line as a harness command: `Ok(None)` for blank lines and
/// words that are not harness commands (control or app commands).
pub fn parse_op(raw: &str) -> Result<Option<Op>, String> {
	let tokens = tokenize(raw)?;
	Args::new(&tokens).map_or(Ok(None), |a| Op::parse(&a))
}

/// Whether `raw` has no command (blank or comment-only; false when it does
/// not tokenize).
pub fn is_blank(raw: &str) -> bool {
	tokenize(raw).is_ok_and(|tokens| tokens.is_empty())
}

/// Parses scenario source into steps ([`parse_line`]); fails on the first
/// bad line.
///
/// # Errors
/// A line does not read: its file and line number and why.
pub fn parse<W: World>(
	commands: &Commands,
	source: &str,
	file: &str,
) -> Result<Vec<Step<W>>, ScenarioError> {
	let mut steps = Vec::new();
	for (idx, raw) in source.split('\n').enumerate() {
		let raw = raw.strip_suffix('\r').unwrap_or(raw);
		let line = idx + 1;
		match parse_line(commands, raw) {
			Ok(Some(cmd)) => steps.push(Step { line, src: raw.trim().to_owned(), cmd }),
			Ok(None) => {},
			Err(message) => return Err(ScenarioError { file: file.to_owned(), line, message }),
		}
	}
	Ok(steps)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A world with one command, `run "<prompt>" [x y]`.
	#[derive(Clone, Debug, PartialEq)]
	struct Run(String, Option<Vec2>);

	impl fmt::Display for Run {
		fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
			f.write_str("run ")?;
			quoted(f, &self.0)?;
			if let Some(at) = self.1 {
				write!(f, " {} {}", at.x, at.y)?;
			}
			Ok(())
		}
	}

	impl Grammar for Run {
		const FORMS: &'static [Form] = &[Form::text("run", "\"<prompt>\" [x y]", "runs a prompt")];

		fn claim(tokens: &[Token]) -> Option<Result<Self, String>> {
			let a = Args::new(tokens)?;
			(a.head == "run").then(|| {
				let at = if a.len() == 3 {
					Some(a.point(1)?)
				} else {
					None
				};
				Ok(Self(a.args[0].text.clone(), at))
			})
		}
	}

	impl World for Run {
		type App = ();

		fn run(&self, (): &mut ()) -> Result<crate::Settle<()>, crate::CommandError> {
			Ok(crate::Settle::NONE)
		}
	}

	/// `line` read with [`Run`]'s command sets.
	fn read_line(line: &str) -> Result<Option<Command<Run>>, String> {
		parse_line::<Run>(&Commands::world::<Run>(), line)
	}

	/// `source` read with [`Run`]'s command sets.
	fn read_all(source: &str, file: &str) -> Result<Vec<Step<Run>>, ScenarioError> {
		parse::<Run>(&Commands::world::<Run>(), source, file)
	}

	#[test]
	fn locale_tags_round_trip_and_auto_restores_default() {
		for (tag, canonical) in [
			("ja", Some("ja")),
			("ar", Some("ar")),
			("en-XA", Some("en-XA")),
			("auto", None),
			("AUTO", None),
		] {
			let line = format!("locale {tag}");
			let op = Op::Locale(tag.to_owned());
			assert_eq!(read_line(&line).unwrap(), Some(Command::Op(op.clone())));
			assert_eq!(op.to_string(), line);
			assert_eq!(
				locale_override(tag)
					.unwrap()
					.as_ref()
					.map(stencil_i18n::Locale::tag),
				canonical
			);
		}
	}

	#[test]
	fn invalid_locale_tag_is_a_command_error() {
		stencil_i18n::with_locale(stencil_i18n::Locale::EN, || {
			let message = String::from("locale: invalid locale tag \"en--XA\"");
			assert_eq!(read_line("locale en--XA"), Err(message.clone()));
			assert_eq!(locale_override("en--XA"), Err(crate::CommandError::Failed(message)));
		});
	}

	#[test]
	fn parses_harness_grammar() {
		let src = "size 1440 900 # boot\n\nrun \"audit \\\"auth\\\"\" 10 -2.5\nclick \
		           .backlink.sm\nclick 3 4 right shift\nkey Meta+k\ndown 5 6\nmove 7 8\nup\nwheel 0 \
		           -3 ctrl phase began lines\ndblclick .icon-btn.wide middle\nappearance \
		           dark\nreduce-motion on\nbattery on\ntarget popup\nmenu view.wrap\nmenu \"open \
		           #2\"\nmenu-close\n";
		let steps = read_all(src, "t.txt").unwrap();
		let cmds: Vec<_> = steps.iter().map(|s| s.cmd.clone()).collect();
		assert_eq!(cmds, [
			Command::Op(Op::Size { w: 1440.0, h: 900.0, scale: None }),
			Command::World(Run("audit \"auth\"".to_owned(), Some(Vec2::new(10.0, -2.5)))),
			Command::Op(Op::Click {
				target: ClickTarget::Selector(".backlink.sm".to_owned()),
				clicks: 1,
				opts:   ClickOpts::default(),
			}),
			Command::Op(Op::Click {
				target: ClickTarget::At(Vec2::new(3.0, 4.0)),
				clicks: 1,
				opts:   ClickOpts {
					button: ClickButton::Right,
					mods:   Modifiers { shift: true, ..Modifiers::default() },
				},
			}),
			Command::Op(Op::Key("Meta+k".to_owned())),
			Command::Op(Op::Down(Some(Vec2::new(5.0, 6.0)))),
			Command::Op(Op::Move { x: 7.0, y: 8.0 }),
			Command::Op(Op::Up(None)),
			Command::Op(Op::Wheel {
				dx:   0.0,
				dy:   -3.0,
				opts: WheelOpts {
					mods: Modifiers { secondary: true, ..Modifiers::default() },
					phase: ScrollPhase::Began,
					lines: true,
					..WheelOpts::default()
				},
			}),
			Command::Op(Op::Click {
				target: ClickTarget::Selector(".icon-btn.wide".to_owned()),
				clicks: 2,
				opts:   ClickOpts { button: ClickButton::Middle, ..ClickOpts::default() },
			}),
			Command::Op(Op::Appearance(true)),
			Command::Op(Op::ReduceMotion(true)),
			Command::Op(Op::Battery(true)),
			Command::Op(Op::Target("popup".to_owned())),
			Command::Op(Op::Menu("view.wrap".to_owned())),
			Command::Op(Op::Menu("open #2".to_owned())),
			Command::Op(Op::MenuClose),
		]);
		assert_eq!(steps[1].line, 3);
		for cmd in cmds {
			assert_eq!(read_line(&cmd.to_string()).unwrap(), Some(cmd));
		}
	}

	#[test]
	fn errors_carry_file_and_line() {
		let err = read_all("move 1 2\nwait soon\n", "g.txt").unwrap_err();
		assert_eq!(err.to_string(), "g.txt:2: wait: expected number for ms, got \"soon\"");
		let line = |src| read_line(src).unwrap_err();
		assert_eq!(line("shot a/b"), "shot: name must match [A-Za-z0-9_.-]+, got \"a/b\"");
		assert_eq!(line("type \"open"), "unterminated string");
		assert_eq!(line("wait \"5\""), "wait: expected number for ms, got \"5\"");
		assert_eq!(line("frob"), "unknown command \"frob\"");
		assert_eq!(line("menu"), "menu: expected 1 argument(s), got 0");
		assert_eq!(line("menu-close now"), "menu-close: expected 0 argument(s), got 1");
		assert_eq!(line("stats"), "stats: a control command (ctl), not a scenario one");
	}

	#[test]
	fn an_extensions_words_read_as_its_commands() {
		use stencil_window::grammar::CommandSet;
		let devtools = CommandSet::new(
			"devtools",
			Vec::leak(vec![Form::text("devtools", "[open|close]", "the devtools")]),
		);
		let world = CommandSet::new("world", Run::FORMS);
		let commands = Commands::new([devtools], world).expect("disjoint");
		let read = |line| parse_line::<Run>(&commands, line);
		let extension = Command::Extension { set: "devtools", line: "devtools close".to_owned() };
		assert_eq!(read("  devtools close "), Ok(Some(extension)));
		assert!(matches!(read("run \"x\""), Ok(Some(Command::World(_)))));
		assert_eq!(read("devtools close").unwrap().unwrap().to_string(), "devtools close");
	}

	#[test]
	fn a11y_actions_parse_with_their_values() {
		let a11y = |action, selector: &str, data| {
			Command::Op(Op::A11y { action, selector: selector.to_owned(), data })
		};
		let src = "a11y click \"#save\"\na11y set-value .search \"\"\na11y set-value input hello \
		           world\na11y replace-selected-text \"#f\" \"a \\\"b\\\"\"\na11y set-scroll-offset \
		           .list 0,-12.5\na11y set-scroll-offset .list 3 4\na11y set-text-selection \"#f \
		           input\" 2,5\na11y expand \"[role=tree] > .row\"\n";
		let cmds: Vec<_> = read_all(src, "a.txt")
			.unwrap()
			.into_iter()
			.map(|s| s.cmd)
			.collect();
		assert_eq!(cmds, [
			a11y(Action::Click, "#save", A11yData::None),
			a11y(Action::SetValue, ".search", A11yData::Text(String::new())),
			a11y(Action::SetValue, "input", A11yData::Text("hello world".to_owned())),
			a11y(Action::ReplaceSelectedText, "#f", A11yData::Text("a \"b\"".to_owned())),
			a11y(
				Action::SetScrollOffset,
				".list",
				A11yData::Offset(stencil_math::DVec2::new(0.0, -12.5))
			),
			a11y(
				Action::SetScrollOffset,
				".list",
				A11yData::Offset(stencil_math::DVec2::new(3.0, 4.0))
			),
			a11y(Action::SetTextSelection, "#f input", A11yData::Selection(2, 5)),
			a11y(Action::Expand, "[role=tree] > .row", A11yData::None),
		]);
		for cmd in cmds {
			assert_eq!(read_line(&cmd.to_string()).unwrap(), Some(cmd));
		}
		let line = |src| read_line(src).unwrap_err();
		assert_eq!(line("a11y click"), "a11y: expected ACTION SELECTOR [VALUE]");
		assert_eq!(line("a11y press .x"), "a11y: unknown action \"press\"");
		assert_eq!(line("a11y set-value .x"), "a11y set-value: missing value");
		assert_eq!(line("a11y focus .x now"), "a11y focus: takes no value");
		assert_eq!(
			line("a11y set-text-selection .x 1"),
			"a11y set-text-selection: expected ANCHOR,FOCUS, got \"1\""
		);
		assert_eq!(
			line("a11y set-text-selection .x 1,-2"),
			"a11y set-text-selection: bad number \"-2\""
		);
	}

	#[test]
	fn drops_and_drag_ends_parse_with_their_data() {
		let src =
			"drop .zone file /tmp/a.png file \"/tmp/b c.txt\" text \"hi \\\"x\\\"\" url \
			 https://x.dev copy\ndrop 10 20.5 text move\ndrop \"#list .row\" url u hold\ndrag-end \
			 link\ndrag-end\n";
		let cmds: Vec<_> = read_all(src, "d.txt")
			.unwrap()
			.into_iter()
			.map(|s| s.cmd)
			.collect();
		let data = |files: &[&str], text: Option<&str>, urls: &[&str]| DragData {
			files: files.iter().map(Into::into).collect(),
			text: text.map(str::to_owned),
			urls: urls.iter().map(|u| (*u).to_owned()).collect(),
			..DragData::default()
		};
		assert_eq!(cmds, [
			Command::Op(Op::Drop {
				target: ClickTarget::Selector(".zone".to_owned()),
				data:   data(&["/tmp/a.png", "/tmp/b c.txt"], Some("hi \"x\""), &["https://x.dev"]),
				op:     Some(DropOp::Copy),
				hold:   false,
			}),
			Command::Op(Op::Drop {
				target: ClickTarget::At(Vec2::new(10.0, 20.5)),
				data:   data(&[], Some("move"), &[]),
				op:     None,
				hold:   false,
			}),
			Command::Op(Op::Drop {
				target: ClickTarget::Selector("#list .row".to_owned()),
				data:   data(&[], None, &["u"]),
				op:     None,
				hold:   true,
			}),
			Command::Op(Op::DragEnd(Some(DropOp::Link))),
			Command::Op(Op::DragEnd(None)),
		]);
		for cmd in cmds {
			assert_eq!(read_line(&cmd.to_string()).unwrap(), Some(cmd));
		}
		let line = |src| read_line(src).unwrap_err();
		assert_eq!(line("drop .zone"), "drop: the drag carries nothing (file, text or url)");
		assert_eq!(line("drop .zone file"), "drop: file needs a value");
		assert_eq!(line("drop .zone text a copy move"), "drop: more than one operation");
		assert_eq!(line("drop .zone text a frob"), "drop: unknown option \"frob\"");
		assert_eq!(line("drag-end maybe"), "drag-end: expected copy|move|link|none, got \"maybe\"");
	}

	#[test]
	fn gestures_parse_and_print_back() {
		let src = "pinch 100 200 1.5\npinch 10 20 0.5 steps 3\nrotate 5 6 -30\nrotate 5 6 90 steps \
		           2\nsmart-magnify 7 8\nswipe right\nswipe left 300 40\nswipe up discrete\nswipe \
		           right 1 2 discrete\nswipe down\nswipe up 10 20 to 0.5 hold\nswipe left 5 6 \
		           fingers to 0.4 hold\nswipe right fingers\nforce-click 3 4\nforce-click \".card \
		           .title\"\ntouch down 1 10 20\ntouch move 1 30 40 steps 5\ntouch move 2 1 \
		           2\ntouch up 1 30 40\ntouch cancel 2\ntouch tap 3 5 6\ntouch tap 3 5 6 taps 2\n";
		let cmds: Vec<_> = read_all(src, "g.txt")
			.unwrap()
			.into_iter()
			.map(|s| s.cmd)
			.collect();
		let op = Command::Op;
		let touch = |id, action| op(Op::Touch { id, action });
		let swipe = |direction, at, discrete| op(Op::Swipe { direction, at, discrete });
		assert_eq!(cmds, [
			op(Op::Pinch { at: Vec2::new(100.0, 200.0), scale: 1.5, steps: GESTURE_STEPS }),
			op(Op::Pinch { at: Vec2::new(10.0, 20.0), scale: 0.5, steps: 3 }),
			op(Op::Rotate { at: Vec2::new(5.0, 6.0), degrees: -30.0, steps: GESTURE_STEPS }),
			op(Op::Rotate { at: Vec2::new(5.0, 6.0), degrees: 90.0, steps: 2 }),
			op(Op::SmartMagnify(Vec2::new(7.0, 8.0))),
			swipe(SwipeDirection::Right, None, false),
			swipe(SwipeDirection::Left, Some(Vec2::new(300.0, 40.0)), false),
			swipe(SwipeDirection::Up, None, true),
			swipe(SwipeDirection::Right, Some(Vec2::new(1.0, 2.0)), true),
			op(Op::FingerSwipe {
				direction: SwipeDirection::Down,
				at:        None,
				to:        1.0,
				hold:      false,
			}),
			op(Op::FingerSwipe {
				direction: SwipeDirection::Up,
				at:        Some(Vec2::new(10.0, 20.0)),
				to:        0.5,
				hold:      true,
			}),
			op(Op::FingerSwipe {
				direction: SwipeDirection::Left,
				at:        Some(Vec2::new(5.0, 6.0)),
				to:        0.4,
				hold:      true,
			}),
			op(Op::FingerSwipe {
				direction: SwipeDirection::Right,
				at:        None,
				to:        1.0,
				hold:      false,
			}),
			op(Op::ForceClick(ClickTarget::At(Vec2::new(3.0, 4.0)))),
			op(Op::ForceClick(ClickTarget::Selector(".card .title".to_owned()))),
			touch(1, TouchAction::Down(Vec2::new(10.0, 20.0))),
			touch(1, TouchAction::Move { to: Vec2::new(30.0, 40.0), steps: 5 }),
			touch(2, TouchAction::Move { to: Vec2::new(1.0, 2.0), steps: 1 }),
			touch(1, TouchAction::Up(Vec2::new(30.0, 40.0))),
			touch(2, TouchAction::Cancel),
			touch(3, TouchAction::Tap { at: Vec2::new(5.0, 6.0), taps: 1 }),
			touch(3, TouchAction::Tap { at: Vec2::new(5.0, 6.0), taps: 2 }),
		]);
		for cmd in cmds {
			assert!(matches!(&cmd, Command::Op(op) if op.is_input()), "`{cmd}` dismisses menus");
			assert_eq!(read_line(&cmd.to_string()).unwrap(), Some(cmd));
		}
		let line = |src| read_line(src).unwrap_err();
		assert_eq!(line("pinch 0.1"), "pinch: expected X Y SCALE [steps N]");
		assert_eq!(line("pinch 1 2 0"), "pinch: SCALE must be positive, got 0");
		assert_eq!(line("rotate 1 2 3 steps 0"), "rotate: steps must be a whole number ≥ 1, got 0");
		assert_eq!(line("rotate 1 2 3 turns 4"), "rotate: expected X Y DEGREES [steps N]");
		assert_eq!(line("smart-magnify 1"), "smart-magnify: expected 2 argument(s), got 1");
		assert_eq!(line("swipe down to 0"), "swipe: to must be in (0, 1], got 0");
		assert_eq!(line("swipe back"), "swipe: expected left|right|up|down, got \"back\"");
		for bad in ["swipe left 1", "swipe left hold", "swipe left fingers discrete"] {
			assert!(read_line(bad).is_err(), "`{bad}` parsed");
		}
		assert_eq!(line("force-click"), "force-click: missing argument");
		assert_eq!(line("touch down 1 2"), "touch: expected down ID X Y");
		assert_eq!(line("touch cancel"), "touch: expected cancel ID");
		assert_eq!(
			line("touch move 1 2 3 steps 1.5"),
			"touch: steps must be a whole number ≥ 1, got 1.5"
		);
		assert_eq!(line("touch down -1 2 3"), "touch: bad touch id -1");
		assert_eq!(line("touch tap 1 2 3 taps 0"), "touch: taps must be a whole number ≥ 1, got 0");
		assert_eq!(line("touch tap 1 2"), "touch: expected tap ID X Y [taps N]");
		assert_eq!(
			line("touch press 1 2 3"),
			"touch: expected down|up ID X Y, move ID X Y [steps N], tap ID X Y [taps N] or cancel ID"
		);
	}

	#[test]
	fn clipboard_commands_parse_and_print_back() {
		let src = "clipboard text \"hi there\" flavor com.apple.drawing /tmp/d.bin flavor \"x y\" \
		           /a\nclipboard clear\nclipboard html \"<b>b</b>\" file /f.png\n";
		let cmds: Vec<_> = read_all(src, "s.txt")
			.unwrap()
			.into_iter()
			.map(|s| s.cmd)
			.collect();
		assert_eq!(cmds, [
			Command::Op(Op::Clipboard(ClipboardFill {
				text: Some("hi there".to_owned()),
				flavors: vec![
					("com.apple.drawing".to_owned(), "/tmp/d.bin".into()),
					("x y".to_owned(), "/a".into()),
				],
				..ClipboardFill::default()
			})),
			Command::Op(Op::Clipboard(ClipboardFill::default())),
			Command::Op(Op::Clipboard(ClipboardFill {
				html: Some("<b>b</b>".to_owned()),
				files: vec!["/f.png".into()],
				..ClipboardFill::default()
			})),
		]);
		for cmd in cmds {
			assert_eq!(read_line(&cmd.to_string()).unwrap(), Some(cmd));
		}
		let line = |src| read_line(src).unwrap_err();
		assert!(line("clipboard").starts_with("clipboard: expected clear"));
		assert_eq!(line("clipboard flavor a"), "clipboard: flavor a needs a PATH");
		assert_eq!(line("clipboard text a text b"), "clipboard: more than one text");
	}

	#[test]
	fn record_commands_parse_and_print_back() {
		let src = "record start demo\nrecord start lapse fps 30 speed 20\nrecord start slow speed \
		           0.25\nrecord speed 4\nrecord stop\n";
		let cmds: Vec<_> = read_all(src, "r.txt")
			.unwrap()
			.into_iter()
			.map(|s| s.cmd)
			.collect();
		let start = |name: &str, fps, speed| {
			Command::Op(Op::Record(Record::Start { name: name.to_owned(), fps, speed }))
		};
		assert_eq!(cmds, [
			start("demo", RECORD_FPS, 1.0),
			start("lapse", 30, 20.0),
			start("slow", RECORD_FPS, 0.25),
			Command::Op(Op::Record(Record::Speed(4.0))),
			Command::Op(Op::Record(Record::Stop)),
		]);
		for cmd in cmds {
			assert_eq!(read_line(&cmd.to_string()).unwrap(), Some(cmd));
		}
		let line = |src| read_line(src).unwrap_err();
		for bad in ["record", "record start", "record stop now", "record pause"] {
			assert!(line(bad).starts_with("record: expected start NAME"), "{bad}");
		}
		assert!(line("record start a/b").starts_with("record: name must match"));
		assert!(line("record speed 0").starts_with("record: speed must be positive"));
		assert!(line("record start a fps 0").starts_with("record: fps must be a whole number"));
		assert!(line("record start a fps 241").starts_with("record: fps must be a whole number"));
		assert!(line("record start a fps 2.5").starts_with("record: fps must be a whole number"));
		assert!(line("record start a fps").starts_with("record: expected number for fps"));
		assert!(line("record start a loop 1").starts_with("record: unknown option \"loop\""));
	}
}
