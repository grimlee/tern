//! An agent's release notes, as omp's "What's New" card (`omp.changelog`).

use stencil_acp::news::{Notes, OTHER};
use tern_sdk::ui::{self, Node, Span};

use super::Action;
use crate::{msg::Msg, transcript::Transcript};

/// The card of `notes`, entry `entry`, keyed `key`: a folded section per
/// group (fold key `news-<entry>/<its index>`), or the notes as written.
pub fn node(transcript: &Transcript, notes: &Notes, entry: u64, key: &str) -> Node<Msg> {
	let mut meta = format!("v{}", notes.version);
	if notes.releases > 1 {
		meta.push_str(" · ");
		meta.push_str(&stencil_i18n::tr!("view_news.releases", count = notes.releases));
	}
	let card = ui::card()
		.key(key)
		.role("omp.changelog")
		.icon("newspaper")
		.head(stencil_i18n::tr!("view_news.whats_new").into_owned())
		.meta(meta);
	if notes.groups.is_empty() {
		return card.child(ui::md(notes.text.as_str()).key("body")).into();
	}
	card
		.children(notes.groups.iter().enumerate().map(|(at, group)| {
			let fold = format!("news-{entry}/{at}");
			let name = if group.name == OTHER {
				stencil_i18n::tr!("view_news.other").into_owned()
			} else {
				group.name.clone()
			};
			ui::section()
				.key(format!("g{at}"))
				.head([Span::new(name), Span::new(format!(" {}", group.items.len())).style("dim")])
				.collapsible(true)
				.collapsed(transcript.fold(&fold).unwrap_or(true))
				.on_toggle(move |collapsed| {
					Msg::Transcript(Action::Toggle { key: fold.clone(), collapsed })
				})
				.child(ui::md(group.items.join("\n")).key("items"))
		}))
		.into()
}

#[cfg(test)]
mod tests {
	use stencil_acp::news::{Group, version};

	use super::*;

	fn notes(releases: usize, groups: Vec<Group>, text: &str) -> Notes {
		Notes { version: version("1.6.2").unwrap(), releases, groups, text: text.to_owned() }
	}

	#[test]
	fn a_card_folds_each_group_and_counts_releases() {
		let transcript = Transcript::new();
		let items = vec!["- One".to_owned(), "- Two\n  more".to_owned()];
		let several = notes(3, vec![Group { name: "Fixed".to_owned(), items }], "");
		let card = node(&transcript, &several, 7, "e7");
		assert_eq!(card.props()["role"], "omp.changelog");
		assert_eq!(card.props()["icon"], "newspaper");
		assert_eq!(card.props()["meta"], "v1.6.2 · 3 releases");
		let [section] = card.child_nodes() else {
			panic!("one section");
		};
		assert_eq!(section.props()["collapsed"], true);
		assert_eq!(section.child_nodes()[0].props()["text"], "- One\n- Two\n  more");
	}

	#[test]
	fn notes_without_groups_show_as_written() {
		let card = node(&Transcript::new(), &notes(1, Vec::new(), "Release 1.6.2"), 7, "e7");
		assert_eq!(card.props()["meta"], "v1.6.2");
		assert_eq!(card.child_nodes()[0].props()["text"], "Release 1.6.2");
	}
}
