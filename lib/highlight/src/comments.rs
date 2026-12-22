//! Comment delimiters per language, for comment toggling: a table keyed by
//! language token and file extension. Syntect's grammar dumps omit the
//! `.tmPreferences` metadata that carries these delimiters.

use super::{Grammar, isa::Isa};

/// A language's comment delimiters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comments {
	/// What starts a line comment.
	pub line:  Option<&'static str>,
	/// What starts and ends a block comment.
	pub block: Option<(&'static str, &'static str)>,
}

impl Comments {
	/// No comment syntax (JSON, plain text).
	pub const NONE: Self = Self { line: None, block: None };
}

/// `//` and `/* */`.
const C: Comments = Comments { line: Some("//"), block: Some(("/*", "*/")) };
/// `#`.
const HASH: Comments = Comments { line: Some("#"), block: None };
/// `;`.
const SEMICOLON: Comments = Comments { line: Some(";"), block: None };

/// GNU as's on `isa`: `#` on x86, `//` on ARM64, `/* */` on both.
const fn gas(isa: Isa) -> Comments {
	match isa {
		Isa::X86 => Comments { line: Some("#"), block: Some(("/*", "*/")) },
		Isa::Arm64 => C,
	}
}

/// (tokens and extensions, delimiters), matched case-insensitively.
const TABLE: &[(&[&str], Comments)] = &[
	(
		&[
			"rs",
			"rust",
			"c",
			"h",
			"cpp",
			"cc",
			"cxx",
			"c++",
			"hpp",
			"hxx",
			"hh",
			"cs",
			"csharp",
			"java",
			"kt",
			"kotlin",
			"swift",
			"go",
			"golang",
			"js",
			"jsx",
			"mjs",
			"cjs",
			"javascript",
			"ts",
			"mts",
			"cts",
			"tsx",
			"typescript",
			"scala",
			"php",
			"groovy",
			"d",
			"m",
			"mm",
			"scss",
			"less",
			"sass",
			"astro",
			"dart",
			"zig",
			"wgsl",
			"hlsl",
			"hlsli",
			"fx",
			"fxh",
			"usf",
			"ush",
			"metal",
			"msl",
			"cu",
			"cuh",
			"cuda",
			"ptx",
			"arm64",
			"aarch64",
		],
		C,
	),
	// NASM, MASM and Windows' ARM64 assembler use `;`, as does LLVM IR.
	(&["asm", "assembly", "nasm", "masm", "x86asm", "ll", "llvm", "llvm-ir"], SEMICOLON),
	(&["gas"], gas(Isa::HOST)),
	(&["proto", "protobuf", "gleam"], Comments { line: Some("//"), block: None }),
	(&["css"], Comments { line: None, block: Some(("/*", "*/")) }),
	(
		&[
			"py",
			"python",
			"rb",
			"ruby",
			"sh",
			"bash",
			"zsh",
			"fish",
			"shell",
			"yaml",
			"yml",
			"toml",
			"pl",
			"perl",
			"r",
			"makefile",
			"make",
			"mk",
			"just",
			"justfile",
			"dockerfile",
			"docker",
			"containerfile",
			"cmake",
			"cmakelists",
			"gitignore",
			"gitattributes",
			"gitmodules",
			"graphql",
			"gql",
			"ex",
			"exs",
			"elixir",
			"conf",
			"properties",
		],
		HASH,
	),
	(&["nix", "tf", "hcl", "terraform"], Comments { line: Some("#"), block: Some(("/*", "*/")) }),
	(&["jl", "julia"], Comments { line: Some("#"), block: Some(("#=", "=#")) }),
	(&["ps1", "powershell"], Comments { line: Some("#"), block: Some(("<#", "#>")) }),
	(&["lua", "luau"], Comments { line: Some("--"), block: Some(("--[[", "]]")) }),
	(&["sql"], Comments { line: Some("--"), block: Some(("/*", "*/")) }),
	(&["hs", "haskell"], Comments { line: Some("--"), block: Some(("{-", "-}")) }),
	(&["erl", "erlang", "tex", "latex", "tikz"], Comments { line: Some("%"), block: None }),
	(&["mermaid", "mmd"], Comments { line: Some("%%"), block: None }),
	(&["tla", "tlaplus", "tla+"], Comments { line: Some("\\*"), block: Some(("(*", "*)")) }),
	(&["el", "elisp", "emacs-lisp", "lisp", "clj", "cljs", "clojure", "ini", "cfg"], Comments {
		line:  Some(";"),
		block: None,
	}),
	(&["ml", "mli", "ocaml"], Comments { line: None, block: Some(("(*", "*)")) }),
	(&["vim"], Comments { line: Some("\""), block: None }),
	(&["html", "htm", "xml", "svg", "vue", "svelte", "md", "markdown"], Comments {
		line:  None,
		block: Some(("<!--", "-->")),
	}),
];

/// The comment delimiters of `grammar`: a language name or token, or a
/// path (special file names, GNU as's for `.s` by its instruction set, else
/// its extension). Unknown: [`Comments::NONE`].
pub fn comments(grammar: &Grammar) -> Comments {
	let token = token(grammar);
	if let Grammar::Path(path) = grammar
		&& token.eq_ignore_ascii_case("s")
	{
		return gas(Isa::named(path).unwrap_or(Isa::HOST));
	}
	TABLE
		.iter()
		.find(|(tokens, _)| tokens.iter().any(|t| token.eq_ignore_ascii_case(t)))
		.map(|(_, c)| *c)
		.or_else(|| {
			(stencil_filetype::FileType::from_extension(token)
				== Some(stencil_filetype::FileType::Cpp))
			.then_some(C)
		})
		.unwrap_or(Comments::NONE)
}

/// The token the language tables key `grammar` by: its name, or a path's
/// extension (the whole file name when it has none, as `Makefile`).
pub fn token(grammar: &Grammar) -> &str {
	match grammar {
		Grammar::Name(name) => name,
		Grammar::Path(path) => {
			let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
			base.rsplit_once('.').map_or(base, |(_, ext)| ext)
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn of(path: &str) -> Comments {
		comments(&Grammar::Path(String::from(path)))
	}

	#[test]
	fn delimiters_follow_the_language() {
		assert_eq!(of("src/main.rs"), C);
		assert_eq!(of("App.TSX").line, Some("//"));
		for cpp_mod in [
			"src/math.cppm",
			"src/math.ixx",
			"src/math.mxx",
			"src/math.ccm",
			"src/math.cxxm",
			"src/Math.Ixx",
			"MOD.CPPM",
		] {
			assert_eq!(of(cpp_mod), C, "{cpp_mod}");
		}
		for hash in ["a.py", "b.sh", "c.toml", "Makefile", "Dockerfile", ".gitignore", "flake.nix"] {
			assert_eq!(of(hash).line, Some("#"), "{hash}");
		}
		assert_eq!(of("s.css"), Comments { line: None, block: Some(("/*", "*/")) });
		assert_eq!(of("i.html").block, Some(("<!--", "-->")));
		assert_eq!(comments(&Grammar::Name(String::from("lua"))).line, Some("--"));
		assert_eq!(of("example.d.luau").line, Some("--"));
		assert_eq!(of("boot.asm").line, Some(";"));
		assert_eq!(of("a.ll").line, Some(";"));
		assert_eq!(of("arch/x86/kernel/head_64.S").line, Some("#"));
		assert_eq!(of("arch/arm64/kernel/head.S").line, Some("//"));
		assert_eq!(of("data.json"), Comments::NONE);
		assert_eq!(of("README"), Comments::NONE);
	}
}
