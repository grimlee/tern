//! A keyed tab button, shared by the horizontal strip and vertical list.
//! Events carry a tab id: neither a reorder nor a move to another session
//! invalidates the listeners on a retained button.

use std::{borrow::Borrow, rc::Rc};

use stencil_kit::Kbd;
use stencil_ui::{Document, Event, EventKind, Key, Modifiers, NodeId, PointerButton, Tag, ui};
use tern_icons::Icon;

use super::{
	deck::{self, Card, Deck},
	keymap, panedrag, tabbar, tabcard,
	tabdrag::{self, List},
};
use crate::{limits::Limits, session::TabColor};

/// Inputs small enough to compare and replace together. The keymap and
/// locale can change shortcuts and accessible text without a session edit.
#[derive(Default, PartialEq, Eq)]
struct Props {
	tab:    u64,
	nth:    Option<usize>,
	named:  bool,
	color:  Option<TabColor>,
	limits: Limits,
	on:     bool,
	picked: bool,
	bar:    bool,
	post:   bool,
	peer:   u32,
	headed: bool,
	locale: u64,
	/// Its second line is its agent's activity, which its label speaks.
	speaks: bool,
}

/// The last projection on this particular button, not its position in the
/// list. Keep the buffers across patches, including moves between groups.
#[derive(Default)]
struct Target {
	props:  Props,
	keymap: Option<Rc<keymap::Keymap>>,
	title:  String,
	labels: Vec<String>,
	deck:   Deck,
	faces:  Vec<Card>,
	sub:    String,
	hits:   Vec<usize>,
}

fn remember<T: PartialEq + ToOwned + ?Sized>(stored: &mut T::Owned, value: &T) -> bool {
	let old: &T = (*stored).borrow();
	if old == value {
		return false;
	}
	value.clone_into(stored);
	true
}

pub(super) fn id(doc: &Document, root: NodeId) -> Option<u64> {
	doc.state::<Target>(root).map(|target| target.props.tab)
}

pub(super) fn number(doc: &Document, root: NodeId) -> Option<usize> {
	doc.state::<Target>(root)?.props.nth
}

pub(super) fn keys(doc: &Document, root: NodeId) -> String {
	number(doc, root).map_or_default(tabbar::hint)
}

enum Action {
	Click(u64, Modifiers, u32),
	Activate(u64),
	Close(u64),
}

pub(super) fn listen(doc: &mut Document, owner: NodeId) {
	doc.on_action::<Action>(owner, |doc, action| {
		match *action {
			Action::Click(tab, mods, clicks) => super::defer(doc, move |app| {
				if let Some(index) = app.session.tab_index(tab) {
					tabbar::click(app, index, mods, clicks);
				}
			}),
			Action::Activate(tab) => super::defer(doc, move |app| {
				if let Some(index) = app.session.tab_index(tab) {
					app.session.select_tab(index);
					app.render();
					super::stage::focus_grid(app);
				}
			}),
			Action::Close(tab) => super::defer(doc, move |app| tabbar::close_tab(app, tab)),
		}
		true
	});
}

fn press(doc: &mut Document, ev: &mut Event, tab: u64, list: List) {
	if ev.button == PointerButton::Auxiliary {
		ev.prevent();
		ev.stop();
	} else if ev.button == PointerButton::Secondary
		|| (cfg!(target_os = "macos") && ev.mods.secondary)
	{
		ev.stop();
	}
	let mut event = ev.clone();
	super::defer(doc, move |app| {
		if let Some(index) = app.session.tab_index(tab) {
			tabbar::tab_press(app, index, &mut event);
			if list == List::Vertical {
				tabdrag::arm(app, list, tab, &event);
			}
		}
	});
}

pub(super) fn mount(doc: &mut Document, parent: NodeId, tab: u64, list: List) -> NodeId {
	let root = doc.create(Tag::Button);
	doc.append(parent, root);
	doc.set_state(root, Target { props: Props { tab, ..Props::default() }, ..Target::default() });
	if list == List::Vertical {
		doc.on_event(root, EventKind::KeyDown, move |doc, ev| {
			let m = ev.mods;
			if matches!(ev.key, Some(Key::Enter | Key::Space)) && !(m.primary || m.secondary || m.alt)
			{
				ev.prevent();
				ev.stop();
				doc.emit(root, Action::Activate(tab));
			}
		});
	}
	doc.on_event(root, EventKind::PointerDown, move |doc, ev| {
		if list == List::Bar
			&& ev.button == PointerButton::Primary
			&& !(cfg!(target_os = "macos") && ev.mods.secondary)
		{
			// The strip selects on click, unless the press becomes a drag.
			let event = ev.clone();
			super::defer(doc, move |app| tabdrag::arm(app, list, tab, &event));
		} else if !doc.direct(ev.pointer) || ev.button != PointerButton::Primary {
			// A finger on the vertical list may be starting a pan.
			press(doc, ev, tab, list);
		}
	});
	doc.on_event(root, EventKind::Click, move |doc, ev| {
		if list == List::Bar {
			doc.emit(root, Action::Click(tab, ev.mods, ev.clicks));
		} else if doc.direct(ev.pointer) {
			press(doc, ev, tab, list);
		}
	});
	tabcard::watch(doc, root, tab, list);
	panedrag::attach_tab(doc, root, tab);
	root
}

pub(super) enum Content<'a> {
	/// `headed`: its panes' headers name them ([`tabbar::TabRow::headed`]),
	/// so the title shows only to the screen reader. `activity`: `sub` is
	/// its agent's activity ([`tabbar::TabRow::activity`]).
	Bar {
		faces:    &'a [Card],
		sub:      &'a str,
		activity: bool,
		post:     bool,
		peer:     u32,
		headed:   bool,
	},
	/// `activity`: what the tab's agent says it is doing, a second line
	/// under the title (empty: none; [`Settings::tab_activity`](crate::settings::Settings)).
	Vertical { hits: &'a [usize], activity: &'a str },
}

pub(super) struct Row<'a> {
	pub tab:     u64,
	pub title:   &'a str,
	pub named:   bool,
	pub labels:  &'a [String],
	pub color:   Option<TabColor>,
	pub limits:  &'a Limits,
	pub deck:    &'a Deck,
	pub on:      bool,
	pub picked:  bool,
	pub nth:     Option<usize>,
	pub content: Content<'a>,
}

/// Updates a mounted button, returning whether its projection changed.
pub(super) fn patch(doc: &mut Document, root: NodeId, row: Row<'_>) -> bool {
	let (tab, nth) = (row.tab, row.nth);
	let (bar, faces, sub, speaks, post, peer, headed, hits) = match row.content {
		Content::Bar { faces, sub, activity, post, peer, headed } => {
			(true, faces, sub, activity, post, peer, headed, &[][..])
		},
		Content::Vertical { hits, activity } => {
			(false, &[][..], activity, !activity.is_empty(), false, 0, false, hits)
		},
	};
	let props = Props {
		tab,
		nth,
		named: row.named,
		color: row.color,
		limits: *row.limits,
		on: row.on,
		picked: row.picked,
		bar,
		post,
		peer,
		headed,
		locale: stencil_i18n::revision(),
		speaks,
	};
	let map = keymap::current();
	let last = doc.state_mut::<Target>(root).expect("mounted tab");
	let faces_changed = remember(&mut last.faces, faces);
	let mut changed = faces_changed || last.props != props;
	changed |= remember(&mut last.title, row.title);
	changed |= remember(&mut last.labels, row.labels);
	changed |= remember(&mut last.deck, row.deck);
	changed |= remember(&mut last.sub, sub);
	changed |= remember(&mut last.hits, hits);
	if !changed
		&& last
			.keymap
			.as_ref()
			.is_some_and(|old| Rc::ptr_eq(old, &map))
	{
		return false;
	}
	last.props = props;
	last.keymap = Some(map);

	let keys = keys(doc, root);
	let limited = tabbar::limits_text(row.limits);
	let title = tabbar::tooltip(row.named.then_some(row.title), &keys, row.labels, row.deck.mark());
	let cards = if faces.is_empty() {
		&row.deck.cards[..]
	} else {
		faces
	};
	let mut spoken =
		format!("{}{}{}", row.title, deck::spoken(cards), tabbar::spoken_limits(limited.as_deref()));
	// The label replaces the row's text for a screen reader, so it carries the
	// activity line.
	if speaks {
		spoken.push_str(", ");
		spoken.push_str(sub);
	}
	let mut fc = None;
	let mut cap = None;
	ui!(patch doc, root =>
		<button class={if bar { "tt kit-tab" } else { "nav-row" }} class:on={row.on}
			class:picked={row.picked} class:working={row.deck.working()} class:post={post}
			class:headed={headed} class:act-on={!bar && !sub.is_empty()}
			class:tn-pc={peer > 0} class:odd={peer % 2 == 1} data-tc={row.color.map(TabColor::key)}
			role={bar.then_some("tab")} aria-current={(!bar && row.on).then_some("page")}
			aria-selected={bar.then_some(if row.on { "true" } else { "false" })}
			title={title} aria-label={spoken}>
			{deck::IconStack(row.deck)}
			if bar {
				<span ref={&mut fc} class="fc" aria-hidden="true"/>
				<span class="tx"><span class="nm">{row.title}</span><span class="sub">{sub}</span></span>
			} else {
				<span class="vtx">
					<span class="lbl">
						if hits.is_empty() {
							{row.title}
						} else {
							for (start, run, hit) in runs(row.title, hits), key = start {
								<span>if hit { <mark>{run}</mark> } else { {run} }</span>
							}
						}
					</span>
					if !sub.is_empty() {
						<span class="act">{sub}</span>
					}
				</span>
			}
			if bar || limited.is_some() {
				<span class="tn-lim" aria-hidden="true" hidden={limited.is_none().then_some(true)}
					title={limited.as_deref().map(tabbar::gauge_title)}><i:gauge/></span>
			}
			if let Some(n) = nth.filter(|&n| n < 9) {
				<Kbd ref={&mut cap} props={Kbd::default().key((n + 1).to_string())} class="tn-num"/>
			}
			<span class={if bar { "mk" } else { "meta" }} class:keys={!keys.is_empty()}>
				if !keys.is_empty() { <span class="hint">{&keys}</span> }
			</span>
			<span class="tn-tc" aria-hidden="true"/>
			<button class="tn-tx" tabindex="-1" title={stencil_i18n::tr!("core.tabbar.close_tab")}
				aria-label={stencil_i18n::tr!("core.tabbar.close_tab")} on:pointerdown={|_, ev| ev.stop()}
				on:click={move |doc, ev| { ev.stop(); doc.emit(root, Action::Close(tab)); }}><i:x/></button>
		</button>
	);
	if let Some(cap) = cap {
		doc.patch_attr(cap, "aria-hidden", "true");
	}
	if faces_changed && let Some(fc) = fc {
		doc.reconcile_children(
			fc,
			faces
				.iter()
				.enumerate()
				.map(|(i, card)| (fc, card.pane, (card, faces.len() - i - 1))),
			|doc, parent, _, &(card, ahead)| {
				let node = deck::face(doc, parent, card);
				wave(doc, node, ahead);
				node
			},
			|doc, node, _, &(card, ahead)| {
				deck::paint_face(doc, node, card, false);
				wave(doc, node, ahead);
			},
		);
	}
	true
}

fn wave(doc: &mut Document, node: NodeId, ahead: usize) {
	doc.toggle_class(node, "lead", ahead == 0);
	if ahead == 0 {
		doc.style(node).clear_var("--ahead");
	} else {
		doc.style(node).var("--ahead", ahead);
	}
}

/// The filter returns character indices, while Rust slices use byte offsets.
fn runs<'a>(title: &'a str, hits: &'a [usize]) -> impl Iterator<Item = (usize, &'a str, bool)> {
	let mut chars = title.char_indices().enumerate().peekable();
	std::iter::from_fn(move || {
		let (i, (start, _)) = chars.next()?;
		let hit = hits.contains(&i);
		while chars.next_if(|(i, _)| hits.contains(i) == hit).is_some() {}
		let end = chars.peek().map_or(title.len(), |(_, (byte, _))| *byte);
		Some((start, &title[start..end], hit))
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::program::Program;

	#[test]
	fn retained_icons_and_spoken_state_follow_independent_marks() {
		let mut doc = Document::new();
		let body = doc.body();
		let root = mount(&mut doc, body, 1, List::Bar);
		let card = Card {
			pane:    2,
			program: Program::Shell,
			icon:    None,
			glyph:   None,
			mark:    None,
			still:   false,
		};
		let mut deck = Deck { cards: vec![card], ..Deck::default() };
		let mut faces = [card];
		let paint = |doc: &mut Document, deck: &Deck, faces: &[Card]| {
			patch(doc, root, Row {
				tab: 1,
				title: "build",
				named: true,
				labels: &[],
				color: None,
				limits: &Limits::NONE,
				deck,
				on: true,
				picked: false,
				nth: Some(0),
				content: Content::Bar {
					faces,
					sub: "",
					activity: false,
					post: false,
					peer: 0,
					headed: false,
				},
			})
		};
		assert!(paint(&mut doc, &deck, &faces));
		let face = doc.query_all_in(root, ".tn-face").unwrap()[0];
		let tile = doc.query_all_in(root, ".tn-dk-c").unwrap()[0];
		assert!(!paint(&mut doc, &deck, &faces));

		deck.cards[0].mark = Some(deck::Mark::Working);
		paint(&mut doc, &deck, &faces);
		assert!(doc.has_class(root, "working"));
		assert!(doc.matches(tile, r#"[data-st="working"]"#));
		assert!(doc.attr(tile, "data-still").is_none());
		assert!(doc.attr(face, "data-st").is_none());

		// A command its program says nothing about (an editor, a server)
		// keeps the working mark but nothing on the tab moves.
		deck.cards[0].still = true;
		paint(&mut doc, &deck, &faces);
		assert!(!doc.has_class(root, "working"));
		assert!(doc.matches(tile, r#"[data-st="working"][data-still]"#));
		deck.cards[0].still = false;
		paint(&mut doc, &deck, &faces);
		assert!(doc.has_class(root, "working"));
		assert!(doc.attr(tile, "data-still").is_none());

		faces[0].mark = Some(deck::Mark::Waiting);
		paint(&mut doc, &deck, &faces);
		assert!(doc.matches(face, r#"[data-st="waiting"]"#));
		let spoken = format!("build{}", deck::spoken(&faces));
		assert!(doc.attr(root, "aria-label").unwrap().text().unwrap() == spoken.as_str());
		faces[0].mark = None;
		paint(&mut doc, &deck, &faces);
		assert!(doc.attr(face, "data-st").is_none());
		assert!(doc.matches(root, r#"[aria-label="build"]"#));
	}
}
