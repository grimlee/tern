//! Key decoder tests for modifyOtherKeys, cursor reports and Alt+Escape.

use tern_sdk::keys::{Decoder, Key};

fn decode_all(bytes: &[u8]) -> Vec<Key> {
	let mut d = Decoder::new();
	let mut out = d.feed(bytes);
	out.extend(d.flush());
	out
}

fn assert_splits(bytes: &[u8], want: &[Key]) {
	assert_eq!(decode_all(bytes), want, "whole buffer {bytes:?}");
	for split in 1..bytes.len() {
		let mut d = Decoder::new();
		let mut got = d.feed(&bytes[..split]);
		got.extend(d.feed(&bytes[split..]));
		got.extend(d.flush());
		assert_eq!(got, want, "split {split} of {bytes:?}");
	}
}

#[test]
fn modify_other_keys_sequences_decode() {
	let cases: &[(&[u8], &str)] = &[
		(b"\x1b[27;5;13~", "ctrl+enter"),
		(b"\x1b[27;2;13~", "shift+enter"),
		(b"\x1b[27;3;13~", "alt+enter"),
		(b"\x1b[27;5;9~", "ctrl+tab"),
		(b"\x1b[27;5;127~", "ctrl+backspace"),
		(b"\x1b[27;5;27~", "ctrl+escape"),
		(b"\x1b[27;5;49~", "ctrl+1"),
		(b"\x1b[27;6;65~", "ctrl+shift+a"),
		(b"\x1b[27;5;97~", "ctrl+a"),
		(b"\x1b[27;3;233~", "alt+é"),
		(b"\x1b[27;5;32~", "ctrl+space"),
		(b"\x1b[27;2;97~", "shift+a"),
	];
	for &(seq, chord) in cases {
		let mut d = Decoder::new();
		let mut got = d.feed(seq);
		got.extend(d.flush());
		assert_eq!(got.len(), 1, "{seq:?}");
		assert!(got[0].is(chord), "{seq:?} gave {got:?}, wanted {chord}");
	}
}

#[test]
fn modify_other_keys_text_and_releases() {
	let shift_a = decode_all(b"\x1b[27;2;97~");
	assert_eq!(shift_a[0].text.as_deref(), Some("A"));
	let ctrl_space = decode_all(b"\x1b[27;5;32~");
	assert_eq!(ctrl_space[0].text, None);

	for seq in [
		&b"\x1b[27;5:3;13~"[..],
		b"\x1b[27;5~",
		b"\x1b[27;5;0~",
		b"\x1b[27;5;55296~",
		b"\x1b[27;5;1114112~",
		b"\x1b[27;5;57358~",
	] {
		assert_splits(seq, &[]);
	}
}

#[test]
fn cursor_position_reports_are_dropped_but_f3_is_kept() {
	for seq in [&b"\x1b[R"[..], b"\x1b[1;1R", b"\x1b[12;40R", b"\x1b[12;2R", b"\x1b[1;40R"] {
		assert_splits(seq, &[]);
	}
	assert_eq!(decode_all(b"a\x1b[12;40Rb"), vec![
		Key { text: Some("a".into()), ..Key::named("a") },
		Key { text: Some("b".into()), ..Key::named("b") }
	]);
	assert!(decode_all(b"\x1bOR")[0].is("f3"));
	assert!(decode_all(b"\x1b[13;5~")[0].is("ctrl+f3"));
	// tmux sends F3 with modifiers in the form of a report from row 1.
	assert!(decode_all(b"\x1b[1;2R")[0].is("shift+f3"));
	assert!(decode_all(b"\x1b[1;5R")[0].is("ctrl+f3"));
}

#[test]
fn alt_escape_keeps_escape_and_next_key() {
	for (seq, chords) in [
		(&b"\x1b\x1b"[..], &["alt+escape"][..]),
		(b"\x1b\x1ba", &["alt+escape", "a"]),
		(b"\x1b\x1b\r", &["alt+escape", "enter"]),
		(b"\x1b\x1b[A", &["alt+up"]),
		(b"\x1b\x1bOP", &["alt+f1"]),
		(b"\x1b\x1b[Z", &["alt+shift+tab"]),
	] {
		let mut d = Decoder::new();
		let mut got = d.feed(seq);
		got.extend(d.flush());
		assert_eq!(got.len(), chords.len(), "{seq:?} gave {got:?}");
		for (k, chord) in got.iter().zip(chords) {
			assert!(k.is(chord), "{seq:?} gave {k}, wanted {chord}");
		}
	}

	// Chunk-split Alt+Escape followed by a plain key (held ESC ESC until 3rd
	// byte).
	let mut d = Decoder::new();
	assert!(d.feed(b"\x1b").is_empty());
	assert!(d.feed(b"\x1b").is_empty());
	let got = d.feed(b"a");
	assert_eq!(got.len(), 2);
	assert!(got[0].is("alt+escape"));
	assert!(got[1].is("a"));
}
