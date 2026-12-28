//! Keys: the logical [`Key`] a press means, the physical [`Code`] it came
//! from and the [`Modifiers`] held.

use std::fmt;

/// Logical key of a key event.
///
/// Hosts report [`Key::Char`] with Shift applied
/// (`charactersIgnoringModifiers`: ⇧⌘Z is `'Z'`); documents receive letters
/// lower case, Shift being in the modifiers ([`Key::lowercase`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
	/// A printable key and the character it types.
	Char(char),
	/// Return or keypad Enter.
	Enter,
	/// Escape.
	Escape,
	/// Tab.
	Tab,
	/// Delete-backward (the key labeled "delete" on a Mac).
	Backspace,
	/// Forward delete.
	Delete,
	/// Left arrow.
	Left,
	/// Right arrow.
	Right,
	/// Up arrow.
	Up,
	/// Down arrow.
	Down,
	/// Home.
	Home,
	/// End.
	End,
	/// Page Up.
	PageUp,
	/// Page Down.
	PageDown,
	/// Space bar.
	Space,
	/// Function key F1–F20, by number.
	F(u8),
	/// Any other key (bare modifiers, Caps Lock, Insert, keypad keys typing
	/// nothing, …) by its physical key; [`Code::Unidentified`] when the host
	/// cannot name it.
	Other(Code),
}

impl Key {
	/// The key with a letter in lower case (Shift is in the modifiers).
	#[must_use]
	pub fn lowercase(self) -> Self {
		match self {
			Self::Char(c) if c.is_uppercase() => Self::Char(c.to_lowercase().next().unwrap_or(c)),
			key => key,
		}
	}

	/// The modifier this key sets, for a modifier key on either side
	/// ([`Key::Other`] at its code, which hosts report by the modifier's role:
	/// a PC's Ctrl key is ⌘'s); `None` for every other key, Caps Lock and Fn
	/// among them.
	pub const fn modifier(self) -> Option<Modifiers> {
		let none = Modifiers {
			shift:     false,
			secondary: false,
			alt:       false,
			primary:   false,
			alt_right: false,
		};
		Some(match self {
			Self::Other(Code::ShiftLeft | Code::ShiftRight) => Modifiers { shift: true, ..none },
			Self::Other(Code::ControlLeft | Code::ControlRight) => {
				Modifiers { secondary: true, ..none }
			},
			Self::Other(Code::AltLeft | Code::AltRight) => Modifiers { alt: true, ..none },
			Self::Other(Code::MetaLeft | Code::MetaRight) => Modifiers { primary: true, ..none },
			_ => return None,
		})
	}

	/// The physical key and unshifted character a US ANSI keyboard reports
	/// for a press of the key: for synthesized presses, which name keys by
	/// what they type (`@` is ⇧2).
	pub fn us_physical(self) -> (Code, Option<char>) {
		let code = match self {
			Self::Char(ch) => {
				return Code::us_key(ch)
					.map_or((Code::Unidentified, None), |(code, base)| (code, Some(base)));
			},
			Self::Space => return (Code::Space, Some(' ')),
			Self::Enter => Code::Enter,
			Self::Escape => Code::Escape,
			Self::Tab => Code::Tab,
			Self::Backspace => Code::Backspace,
			Self::Delete => Code::Delete,
			Self::Left => Code::ArrowLeft,
			Self::Right => Code::ArrowRight,
			Self::Up => Code::ArrowUp,
			Self::Down => Code::ArrowDown,
			Self::Home => Code::Home,
			Self::End => Code::End,
			Self::PageUp => Code::PageUp,
			Self::PageDown => Code::PageDown,
			Self::F(n) => Code::function_key(n).unwrap_or(Code::Unidentified),
			Self::Other(code) => code,
		};
		(code, None)
	}
}

/// The key a physical key without a logical name reports: its function key
/// number for F1–F20, else [`Key::Other`].
impl From<Code> for Key {
	fn from(code: Code) -> Self {
		code.function().map_or(Self::Other(code), Self::F)
	}
}

/// Declares [`Code`] from its W3C names.
macro_rules! codes {
	($($variant:ident,)*) => {
		/// A physical key by its W3C `KeyboardEvent.code` name: the key at that
		/// position of a US keyboard, whatever the layout.
		///
		/// Hosts map their
		/// native codes (macOS `kVK_*`, USB HID usages, evdev, Windows scan
		/// codes, DOM `code`) to it on every key event.
		///
		/// On a PC keymap, where Ctrl is the shortcut key, the Ctrl and
		/// Windows/Super keys report each other's codes, as their modifiers
		/// swap ([`Modifiers::primary`]).
		#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
		#[repr(u16)]
		pub enum Code {
			$(
				#[doc = concat!("`", stringify!($variant), "`.")]
				$variant,
			)*
			/// No code names the key (W3C `Unidentified`).
			#[default]
			Unidentified,
		}

		impl Code {
			/// Every code, in discriminant order.
			pub const ALL: &[Self] = &[$(Self::$variant,)* Self::Unidentified];

			/// The W3C `KeyboardEvent.code` name (`KeyA`, `Digit1`, `ShiftLeft`).
			pub const fn name(self) -> &'static str {
				match self {
					$(Self::$variant => stringify!($variant),)*
					Self::Unidentified => "Unidentified",
				}
			}
		}
	};
}

codes! {
	KeyA,
	KeyB,
	KeyC,
	KeyD,
	KeyE,
	KeyF,
	KeyG,
	KeyH,
	KeyI,
	KeyJ,
	KeyK,
	KeyL,
	KeyM,
	KeyN,
	KeyO,
	KeyP,
	KeyQ,
	KeyR,
	KeyS,
	KeyT,
	KeyU,
	KeyV,
	KeyW,
	KeyX,
	KeyY,
	KeyZ,
	Digit1,
	Digit2,
	Digit3,
	Digit4,
	Digit5,
	Digit6,
	Digit7,
	Digit8,
	Digit9,
	Digit0,
	Enter,
	Escape,
	Backspace,
	Tab,
	Space,
	Minus,
	Equal,
	BracketLeft,
	BracketRight,
	Backslash,
	Semicolon,
	Quote,
	Backquote,
	Comma,
	Period,
	Slash,
	CapsLock,
	F1,
	F2,
	F3,
	F4,
	F5,
	F6,
	F7,
	F8,
	F9,
	F10,
	F11,
	F12,
	F13,
	F14,
	F15,
	F16,
	F17,
	F18,
	F19,
	F20,
	Insert,
	Home,
	PageUp,
	Delete,
	End,
	PageDown,
	ArrowRight,
	ArrowLeft,
	ArrowDown,
	ArrowUp,
	NumLock,
	NumpadDivide,
	NumpadMultiply,
	NumpadSubtract,
	NumpadAdd,
	NumpadEnter,
	Numpad1,
	Numpad2,
	Numpad3,
	Numpad4,
	Numpad5,
	Numpad6,
	Numpad7,
	Numpad8,
	Numpad9,
	Numpad0,
	NumpadDecimal,
	NumpadEqual,
	NumpadComma,
	IntlBackslash,
	IntlRo,
	IntlYen,
	ContextMenu,
	Lang1,
	Lang2,
	AudioVolumeMute,
	AudioVolumeUp,
	AudioVolumeDown,
	ControlLeft,
	ShiftLeft,
	AltLeft,
	MetaLeft,
	ControlRight,
	ShiftRight,
	AltRight,
	MetaRight,
	Fn,
}

/// Number of function keys [`Code`] names (F1–F20).
const FUNCTION_KEYS: u16 = 20;

/// The US ANSI layout's printable keys: the key and the character it types
/// without and with Shift.
const US: [(Code, char, char); 47] = [
	(Code::KeyA, 'a', 'A'),
	(Code::KeyB, 'b', 'B'),
	(Code::KeyC, 'c', 'C'),
	(Code::KeyD, 'd', 'D'),
	(Code::KeyE, 'e', 'E'),
	(Code::KeyF, 'f', 'F'),
	(Code::KeyG, 'g', 'G'),
	(Code::KeyH, 'h', 'H'),
	(Code::KeyI, 'i', 'I'),
	(Code::KeyJ, 'j', 'J'),
	(Code::KeyK, 'k', 'K'),
	(Code::KeyL, 'l', 'L'),
	(Code::KeyM, 'm', 'M'),
	(Code::KeyN, 'n', 'N'),
	(Code::KeyO, 'o', 'O'),
	(Code::KeyP, 'p', 'P'),
	(Code::KeyQ, 'q', 'Q'),
	(Code::KeyR, 'r', 'R'),
	(Code::KeyS, 's', 'S'),
	(Code::KeyT, 't', 'T'),
	(Code::KeyU, 'u', 'U'),
	(Code::KeyV, 'v', 'V'),
	(Code::KeyW, 'w', 'W'),
	(Code::KeyX, 'x', 'X'),
	(Code::KeyY, 'y', 'Y'),
	(Code::KeyZ, 'z', 'Z'),
	(Code::Digit1, '1', '!'),
	(Code::Digit2, '2', '@'),
	(Code::Digit3, '3', '#'),
	(Code::Digit4, '4', '$'),
	(Code::Digit5, '5', '%'),
	(Code::Digit6, '6', '^'),
	(Code::Digit7, '7', '&'),
	(Code::Digit8, '8', '*'),
	(Code::Digit9, '9', '('),
	(Code::Digit0, '0', ')'),
	(Code::Minus, '-', '_'),
	(Code::Equal, '=', '+'),
	(Code::BracketLeft, '[', '{'),
	(Code::BracketRight, ']', '}'),
	(Code::Backslash, '\\', '|'),
	(Code::Semicolon, ';', ':'),
	(Code::Quote, '\'', '"'),
	(Code::Backquote, '`', '~'),
	(Code::Comma, ',', '<'),
	(Code::Period, '.', '>'),
	(Code::Slash, '/', '?'),
];

impl Code {
	/// The code W3C `name` names (`KeyA`, `ShiftLeft`); `None` for names it
	/// does not list.
	pub fn from_name(name: &str) -> Option<Self> {
		Self::ALL.iter().copied().find(|code| code.name() == name)
	}

	/// The function key number of F1–F20.
	#[expect(clippy::cast_possible_truncation, reason = "below 20")]
	pub const fn function(self) -> Option<u8> {
		let at = (self as u16).wrapping_sub(Self::F1 as u16);
		if at < FUNCTION_KEYS {
			Some(at as u8 + 1)
		} else {
			None
		}
	}

	/// Function key `n` (F1–F20).
	pub const fn function_key(n: u8) -> Option<Self> {
		if n == 0 || n as u16 > FUNCTION_KEYS {
			return None;
		}
		Some(Self::ALL[Self::F1 as usize + n as usize - 1])
	}

	/// Whether the key is a modifier key (Shift, Control, Alt/Option,
	/// Meta/Command on either side), Caps Lock or Fn.
	pub const fn is_modifier(self) -> bool {
		matches!(
			self,
			Self::ShiftLeft
				| Self::ShiftRight
				| Self::ControlLeft
				| Self::ControlRight
				| Self::AltLeft
				| Self::AltRight
				| Self::MetaLeft
				| Self::MetaRight
				| Self::CapsLock
				| Self::Fn
		)
	}

	/// Whether the key is on the numeric keypad (`Numpad*`).
	pub const fn is_keypad(self) -> bool {
		matches!(
			self,
			Self::NumpadDivide
				| Self::NumpadMultiply
				| Self::NumpadSubtract
				| Self::NumpadAdd
				| Self::NumpadEnter
				| Self::Numpad1
				| Self::Numpad2
				| Self::Numpad3
				| Self::Numpad4
				| Self::Numpad5
				| Self::Numpad6
				| Self::Numpad7
				| Self::Numpad8
				| Self::Numpad9
				| Self::Numpad0
				| Self::NumpadDecimal
				| Self::NumpadEqual
				| Self::NumpadComma
		)
	}

	/// What the key types alone on a US ANSI keyboard (`a` for `KeyA`);
	/// `None` outside its printable keys.
	pub fn us_char(self) -> Option<char> {
		US.iter()
			.find(|&&(code, ..)| code == self)
			.map(|&(_, base, _)| base)
	}

	/// What the key types with Shift on a US ANSI keyboard (`%` for `Digit5`).
	pub fn us_shifted(self) -> Option<char> {
		US.iter()
			.find(|&&(code, ..)| code == self)
			.map(|&(_, _, shifted)| shifted)
	}

	/// The US ANSI key typing `ch`, shifted or not, and what it types alone
	/// (`@` is `(Digit2, '2')`).
	pub fn us_key(ch: char) -> Option<(Self, char)> {
		US.iter()
			.find(|&&(_, base, shifted)| base == ch || shifted == ch)
			.map(|&(code, base, _)| (code, base))
	}
}

/// The W3C name.
impl fmt::Display for Code {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.name())
	}
}

/// Keyboard modifier state attached to input events, by role rather than by
/// key: hosts map the physical keys through their [`Keymap`](crate::Keymap)
/// ([`Held::modifiers`](crate::Held::modifiers)) so one shortcut model serves
/// Apple and PC keyboards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
	/// Shift is held.
	pub shift:     bool,
	/// The other control key is held: ⌃ Control on Apple keyboards, the
	/// Windows/Super key on PC keyboards.
	pub secondary: bool,
	/// Option (Alt) is held.
	pub alt:       bool,
	/// The platform shortcut key is held: ⌘ Command on Apple keyboards,
	/// Ctrl on PC keyboards.
	pub primary:   bool,
	/// The right Option key is among the held ones (macOS
	/// `NX_DEVICERALTKEYMASK`), so a terminal can treat one side as Alt and
	/// let the other type; `false` elsewhere. Shortcuts ignore it.
	pub alt_right: bool,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn discriminants_index_every_code() {
		for (i, code) in Code::ALL.iter().enumerate() {
			assert_eq!(*code as usize, i, "{code}");
			assert_eq!(Code::from_name(code.name()), Some(*code));
		}
	}

	#[test]
	fn function_keys_number_from_one() {
		assert_eq!(Code::F1.function(), Some(1));
		assert_eq!(Code::F20.function(), Some(20));
		assert_eq!(Code::CapsLock.function(), None);
		assert_eq!(Code::Insert.function(), None);
		assert_eq!(Code::function_key(5), Some(Code::F5));
		assert_eq!(Code::function_key(0), None);
		assert_eq!(Code::function_key(21), None);
		assert_eq!(Key::from(Code::F12), Key::F(12));
		assert_eq!(Key::from(Code::ShiftLeft), Key::Other(Code::ShiftLeft));
	}

	#[test]
	fn us_keys_read_both_ways() {
		assert_eq!(Code::us_key('@'), Some((Code::Digit2, '2')));
		assert_eq!(Code::us_key('é'), None);
		assert_eq!(Code::BracketLeft.us_char(), Some('['));
		assert_eq!(Code::Numpad1.us_char(), None);
		assert_eq!(Key::Char('Z').us_physical(), (Code::KeyZ, Some('z')));
		assert_eq!(Key::Space.us_physical(), (Code::Space, Some(' ')));
		assert_eq!(Key::F(5).us_physical(), (Code::F5, None));
		assert_eq!(Key::Char('é').us_physical(), (Code::Unidentified, None));
	}
}
