#!/usr/bin/env bun
// Checks the native stylesheets against the color grammar (the native-app-design
// skill §2): opaque surfaces are `--bg-1`…`--bg-6`, translucent washes
// `--fill-1`…`--fill-4`, text `--t1`…`--t4`, hairlines `--l1`…`--l4`, and every
// semantic hue H (accent, ok, warn, bad, live) is worn through its role tokens
// (`--H-ink`, `--H-fill`, `--H-fill-hover`, `--H-fill-press`, `--H-tint`,
// `--H-tint-strong`, `--H-border`, `--H-ring`). Only the theme layer (THEME)
// derives colors; component sheets name them.
//
//   bun tools/css/color-lint.ts [<sheet.css>…]   default: every {lib,app}/*/styles sheet
//
// Reports, and exits 1 on any of:
//   legacy-token        a deleted token (LEGACY), read or defined.
//   line-as-fill        `background`/`background-color` painted with `--l1`…`--l4`
//                       outside a gradient, unless the rule draws a ≤2px line
//                       (`width`/`height` ≤ 2px).
//   fill-as-line        a border, outline or ring (`0 0 0 <w>` box-shadow layer) in
//                       `--fill-1`…`--fill-4`.
//   raw-literal         a color literal (hex, `rgb(`/`hsl(`/`oklch(`/… of numbers,
//                       `white`/`black`) in a background, color, border, outline or
//                       custom property, except: #fff/#000 text (`color`); black or
//                       white alpha in a shadow, rim, filter or scrim (a custom
//                       property holding one, a gradient, a ≥20% black backdrop);
//                       the theme layer and fixed media sheets (MEDIA); and the
//                       definitions of fixed palettes in their own sheets (PALETTES).
//   adhoc-hue-alpha     a relative color or `color-mix()` built from a semantic hue
//                       outside the theme layer: name its role token instead.
//   adhoc-ink-alpha     a background built from text ink (`rgb(from var(--t1) …)`,
//                       `color-mix(… var(--t1) … transparent)`): use `--fill-*`.
//   dark-color-twin     a `[data-theme]` rule setting a color (background, color,
//                       border, fill, stroke, a color custom property) outside the
//                       theme layer: write `light-dark()` or a token. Adaptive glass
//                       (`:-stencil-backdrop-light`) and `color-scheme` stay.
//   contrast-base-fill  a rule painting a base hue under white text: use `--H-fill`.
//   tv-bg-leak          a UI background in the terminal grid's `--tv-bg` outside the
//                       terminal (TV_BG files, terminal previews).
//
// There is no inline allow comment: a rule that trips the lint changes, or the
// sheet joins one of the lists below.
// No dependencies: a small declaration scanner, not a full CSS parser.
import { readFileSync } from 'node:fs';
import { Glob } from 'bun';

/** The theme layer: the only sheets that derive colors or define surfaces. */
const THEME: Record<string, true> = {
	'lib/theme-geist/styles/theme.css': true,
	'lib/theme-geist/styles/motion.css': true,
	'app/tern/styles/themes.css': true,
	'app/tern/styles/dock.css': true,
	'app/tern/styles/studio.css': true,
};
/** Sheets drawing fixed physical or exported media (paper, video, QR cards). */
const MEDIA: Record<string, true> = {
	'lib/notebook/styles/export.css': true,
	'lib/editor/styles/slides.css': true,
	'lib/editor/styles/pdf.css': true,
	'lib/editor/styles/av.css': true,
	'lib/editor/styles/media.css': true,
	'app/tern/styles/pair.css': true,
	'app/tern/styles/notebook-output.css': true,
	'lib/ui/src/style/ua.css': true,
	// The web build's dialogs and menus, drawn into a browser page that carries no theme.
	'lib/platform/styles/dialog.css': true,
	'lib/platform/styles/menu.css': true,
};
/** Fixed palettes (syntax, lanes, flame hues, traffic lights, a color picker's spectrum): literals in their definitions only. */
const PALETTES: [RegExp, RegExp][] = [
	[/^lib\/highlight\/styles\/highlight\.css$/, /^--tk-/],
	[/^lib\/termview\/styles\/termview\.css$/, /^--(ansi\d+|tv-)/],
	[/^app\/tern\/styles\/git-graph\.css$/, /^--lane-/],
	[/^app\/tern\/styles\/tabs\.css$/, /^--tl(-|$)/],
	[/^app\/tern\/styles\/disasm\.css$/, /^--da-/],
	[/^lib\/devtools\/styles\/[\w-]+\.css$/, /^--(dt|perf|an)-/],
	[/^app\/tern\/styles\/profiler\.css$/, /^--fl-/],
	[/^lib\/theme-geist\/styles\/product\.css$/, /^--ink-pen/],
	[/^lib\/canvas\/styles\/canvas\.css$/, /^--cv-spectrum$/],
];
/** Where the terminal grid's background may paint. */
const TV_BG = [/^lib\/termview\/styles\//, /^app\/tern-player\/styles\//];
/** Terminals outside the grid (a theme swatch, omp's approval preview, its floating console). */
const TV_PREVIEW = /\.tn-ps-sw\b|omp\.approval\.term|\.tv-night\b/;

/** Deleted tokens: surface/control aliases, private mini-palettes and tokens nothing defines. */
const LEGACY = new RegExp(
	'--(?:' +
		[
			'page',
			'panel',
			'card',
			'raise',
			'well',
			'fld-bg',
			'fld-line',
			'well-line',
			'code-bg',
			'tbl-head',
			'chip-bg',
			'pop-face',
			'console-pane',
			'xp-bg',
			'ctl-bg(?:-hover|-press)?',
			'row-hover',
			'row-cur-idle',
			'ink[234]?',
			'tn-page',
			'tn-pop',
			'omp-panel-well',
			'(?:white|black)-alpha-\\d+',
			'cn-(?:pane|box|strip|sel|head|ring)',
			'sp-(?:panel|line)',
			'sf-(?:neutral|muted|accent|ok|warn|bad|sel|status-bg|user-bg|mark-bg|tint-[\\w-]+)',
			'ov-face',
			'term-(?:bg|fg)',
			'swipe-(?:ground|face)',
			'gr-(?:bg|head)',
			'kit-web-(?:bg|bar-bg|fld-bg|strip-bg)',
			'bd-(?:card(?:-hover|-press)?|sel)',
			'gp-(?:face|prim-ink)',
			'plat-(?:ink(?:-2)?|line|edge)',
			'good',
			'bg2',
			'glass',
			'spelling-error-color',
			'run-bg',
		].join('|') +
		')(?![\\w-])'
);
const HUE = '(?:accent|ok|warn|bad|live)';
/** A relative color or mix built from a semantic hue or one of its role tokens. */
const HUE_DERIVED = new RegExp(
	`\\b(?:rgba?|hsla?|hwb|oklch|oklab|lab|lch|color)\\(\\s*from\\s+var\\(\\s*--${HUE}(?:-[\\w-]+)?\\s*\\)`
);
const HUE_REF = new RegExp(`var\\(\\s*--${HUE}(?:-[\\w-]+)?\\s*[,)]`);
const INK_DERIVED = /\b(?:rgba?|hsla?|oklch|oklab|lab|lch|color)\(\s*from\s+var\(\s*--(?:t[1-4]|ink)\s*\)/;
const INK_REF = /var\(\s*--t[1-4]\s*\)/;
const LINE_REF = /var\(\s*--l[1-4]\s*\)/;
const FILL_REF = /var\(\s*--fill-[1-4]\s*\)/;
const GRADIENT = /\b(?:repeating-)?(?:linear|radial|conic)-gradient\(/;
const BASE_HUE = new RegExp(`^var\\(\\s*--${HUE}\\s*\\)$`);
const WHITE = /^(?:#fff|#ffffff|white)$/i;
/** Number-built color functions (`rgb(from …)` is relative, checked by what it comes from). */
const LITERAL_FN = /\b(?:rgba?|hsla?|hwb|oklch|oklab|lab|lch|color)\(\s*(?!from\b)[-\d.]/i;
const HEX = /#[0-9a-f]{3,8}(?![\w-])/i;
/** Named colors other than white and black (those are judged as black/white literals). */
const NAMED_HUES = new RegExp(
	`(?<![\\w-])(?:${'aliceblue antiquewhite aqua aquamarine azure beige bisque blanchedalmond blue blueviolet brown burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream mistyrose moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen steelblue tan teal thistle tomato turquoise violet wheat whitesmoke yellow yellowgreen'.split(' ').join('|')})(?![\\w-])`,
	'i'
);
const NAMED = /(?<![\w-])(?:white|black)(?![\w-])/i;
/** Properties whose colors the literal rule checks. */
const CHECKED = /^(?:background(?:-color|-image)?|color|border(?:-[\w-]+)?|outline(?:-color)?|--[\w-]+)$/;
/** Custom properties holding a shadow, rim, filter or scrim (black/white alpha allowed). */
const MATERIAL_VAR = /(?:shadow|drop|lift|press|rim|filter|scrim|dim|edge|glow|spec|hi|shade|veil|fade|mask|halo)(?:-[\w-]*)?$/;
const COLOR_PROPS = /^(?:background(?:-color|-image)?|color|border(?:-[\w-]+)?|fill|stroke)$/;
const NON_COLOR_VALUE =
	/^(?:-?[\d.]+(?:px|%|em|rem|ms|s|deg|vh|vw|fr|ch)?(?:\s+-?[\d.]+(?:px|%|em|rem)?)*|none|auto|inherit|initial|unset|normal)$/;

type Rule =
	| 'legacy-token'
	| 'line-as-fill'
	| 'fill-as-line'
	| 'raw-literal'
	| 'adhoc-hue-alpha'
	| 'adhoc-ink-alpha'
	| 'dark-color-twin'
	| 'contrast-base-fill'
	| 'tv-bg-leak';

interface Decl {
	prop: string;
	value: string;
	line: number;
}
interface Block {
	/** This block's prelude and every enclosing one, outermost first. */
	chain: string[];
	decls: Decl[];
}
interface Finding {
	file: string;
	line: number;
	rule: Rule;
	text: string;
}

/** Splits `s` on `sep` outside parentheses. */
function splitTop(s: string, sep: string): string[] {
	const out: string[] = [];
	let depth = 0;
	let cur = '';
	for (const ch of s) {
		if (ch === '(') depth++;
		else if (ch === ')') depth--;
		if (depth === 0 && ch === sep) {
			out.push(cur.trim());
			cur = '';
			continue;
		}
		cur += ch;
	}
	if (cur.trim()) out.push(cur.trim());
	return out;
}

/** `value` without its gradient functions' arguments. */
function outsideGradients(value: string): string {
	let out = '';
	let i = 0;
	while (i < value.length) {
		const m = GRADIENT.exec(value.slice(i));
		if (!m) {
			out += value.slice(i);
			break;
		}
		out += value.slice(i, i + m.index);
		let depth = 0;
		let j = i + m.index + m[0].length - 1;
		for (; j < value.length; j++) {
			if (value[j] === '(') depth++;
			else if (value[j] === ')' && --depth === 0) break;
		}
		i = j + 1;
	}
	return out;
}

/** The color literals in `value`, each with whether it is pure black or white (any alpha). */
function literals(value: string): { text: string; mono: boolean }[] {
	const out: { text: string; mono: boolean }[] = [];
	// `url(#id)` fragments are not hex colors.
	const v = value.replace(/url\([^)]*\)/g, 'url()');
	for (const m of v.matchAll(new RegExp(HEX.source, 'gi'))) {
		const h = m[0].slice(1).toLowerCase();
		const rgb = h.length <= 4 ? h.slice(0, 3) : h.slice(0, 6);
		out.push({ text: m[0], mono: /^(?:0+|f+)$/.test(rgb) });
	}
	for (const m of v.matchAll(new RegExp(LITERAL_FN.source, 'gi'))) {
		const start = m.index;
		let depth = 0;
		let end = start;
		for (; end < v.length; end++) {
			if (v[end] === '(') depth++;
			else if (v[end] === ')' && --depth === 0) break;
		}
		const text = v.slice(start, end + 1);
		const fn = text.slice(0, text.indexOf('(')).toLowerCase();
		const parts = text
			.slice(text.indexOf('(') + 1, -1)
			.split(/[\s,/]+/)
			.filter(Boolean);
		const n = parts.slice(0, 3).map(p => parseFloat(p));
		const mono =
			fn.startsWith('rgb') &&
			n.length === 3 &&
			((n[0] === 0 && n[1] === 0 && n[2] === 0) || (n[0] === 255 && n[1] === 255 && n[2] === 255));
		out.push({ text, mono });
	}
	for (const m of v.matchAll(new RegExp(NAMED.source, 'gi'))) out.push({ text: m[0], mono: true });
	for (const m of v.matchAll(new RegExp(NAMED_HUES.source, 'gi'))) out.push({ text: m[0], mono: false });
	return out;
}

/** The alpha (0–1) of a pure-black literal, `null` for anything else. */
function blackAlpha(text: string): number | null {
	if (/^#0{3,6}$/.test(text) || /^black$/i.test(text)) return 1;
	if (/^#0{8}$|^#0{4}$/.test(text)) return 0;
	const m = /^rgba?\(\s*0[\s,]+0[\s,]+0\s*(?:[,/]\s*([\d.]+)(%?))?\s*\)$/i.exec(text);
	if (!m) return null;
	if (m[1] === undefined) return 1;
	return m[2] ? parseFloat(m[1]) / 100 : parseFloat(m[1]);
}

function checkDecl(file: string, block: Block, d: Decl, out: Finding[]) {
	const report = (rule: Rule, text: string) =>
		out.push({ file, line: d.line, rule, text: `${d.prop}: ${text}` });
	const theme = THEME[file] === true;
	const bg = /^background(?:-color|-image)?$/.test(d.prop);
	const custom = d.prop.startsWith('--');
	const short = d.value.length > 90 ? `${d.value.slice(0, 87)}…` : d.value;

	if (LEGACY.test(d.prop) || LEGACY.test(d.value)) report('legacy-token', short);

	if (/^background(?:-color)?$/.test(d.prop) && LINE_REF.test(outsideGradients(d.value))) {
		// A ≤2px wide or tall element, or a ≤2px stroke of a shape, is a line drawn by its background.
		const line = block.decls.some(
			o =>
				/^(?:width|height|block-size|inline-size)$/.test(o.prop) &&
				/^(?:[01](?:\.\d+)?|2|\.\d+)px$/.test(o.value.trim())
		);
		const stroke = block.decls.some(
			o =>
				o.prop === '-stencil-shape-stroke' &&
				/^(?:[01](?:\.\d+)?|2|\.\d+)px(?:\s|$)/.test(o.value.trim())
		);
		if (!line && !stroke) report('line-as-fill', short);
	}

	if (/^(?:border|outline)(?:-[\w-]+)?$/.test(d.prop) && FILL_REF.test(d.value)) {
		report('fill-as-line', short);
	}
	if (d.prop === 'box-shadow') {
		for (const layer of splitTop(d.value, ',')) {
			if (/^(?:inset\s+)?0\s+0\s+0\s+[\d.]+px\s+var\(\s*--fill-[1-4]\s*\)$/.test(layer)) {
				report('fill-as-line', layer);
			}
		}
	}

	const palette = PALETTES.some(([f, name]) => f.test(file) && custom && name.test(d.prop));
	if (!theme && !MEDIA[file] && !palette && CHECKED.test(d.prop)) {
		const gradientFree = outsideGradients(d.value);
		for (const lit of literals(d.value)) {
			if (d.prop === 'color' && /^(?:#fff|#ffffff|#000|#000000|white|black)$/i.test(lit.text)) continue;
			if (lit.mono) {
				if (custom && MATERIAL_VAR.test(d.prop)) continue;
				// A gradient's black or white stop is a sheen or a scrim.
				if (bg && !literals(gradientFree).some(l => l.text === lit.text)) continue;
				// A dim over what lies under it.
				if (bg && (blackAlpha(lit.text) ?? 0) >= 0.2) continue;
			}
			report('raw-literal', `${lit.text} in ${short}`);
		}
	}

	if (!theme && (HUE_DERIVED.test(d.value) || mixes(d.value).some(m => HUE_REF.test(m)))) {
		report('adhoc-hue-alpha', short);
	}

	const inkMix = mixes(d.value).some(m => INK_REF.test(m) && /\btransparent\b/.test(m));
	if (!theme && bg && (INK_DERIVED.test(d.value) || inkMix)) report('adhoc-ink-alpha', short);

	if (!theme && bg && /var\(\s*--tv-bg\s*\)/.test(d.value)) {
		if (!TV_BG.some(f => f.test(file)) && !block.chain.some(s => TV_PREVIEW.test(s))) {
			report('tv-bg-leak', short);
		}
	}

	if (
		!theme &&
		block.chain.some(s => s.includes('[data-theme')) &&
		!block.chain.some(s => s.includes(':-stencil-backdrop-light')) &&
		(COLOR_PROPS.test(d.prop) || (custom && !NON_COLOR_VALUE.test(d.value.trim())))
	) {
		report('dark-color-twin', short);
	}
}

/** Each `color-mix()` in `value`'s arguments. */
function mixes(value: string): string[] {
	const out: string[] = [];
	for (const m of value.matchAll(/color-mix\(/g)) {
		let depth = 0;
		let end = m.index;
		for (; end < value.length; end++) {
			if (value[end] === '(') depth++;
			else if (value[end] === ')' && --depth === 0) break;
		}
		out.push(value.slice(m.index, end + 1));
	}
	return out;
}

function checkBlock(file: string, block: Block, out: Finding[]) {
	for (const d of block.decls) checkDecl(file, block, d, out);
	if (THEME[file]) return;
	const color = block.decls.find(d => d.prop === 'color');
	if (!color || !WHITE.test(color.value.trim())) return;
	for (const d of block.decls) {
		if (/^background(?:-color)?$/.test(d.prop) && BASE_HUE.test(d.value.trim())) {
			out.push({
				file,
				line: d.line,
				rule: 'contrast-base-fill',
				text: `${d.prop}: ${d.value} under color: ${color.value}`,
			});
		}
	}
}

/** Scans `text` into blocks of declarations and checks each block as it closes. */
function lint(file: string, text: string, out: Finding[]) {
	const stack: Block[] = [{ chain: [], decls: [] }];
	let seg = '';
	let segLine = 1;
	let line = 1;
	let depth = 0;
	let quote = '';
	const flush = () => {
		const s = seg.trim();
		seg = '';
		const colon = s.indexOf(':');
		if (colon <= 0) return;
		const prop = s.slice(0, colon).trim().toLowerCase();
		if (!/^-{0,2}[a-z][\w-]*$/.test(prop)) return;
		const value = s
			.slice(colon + 1)
			.replace(/!important\s*$/, '')
			.trim();
		stack[stack.length - 1].decls.push({ prop, value, line: segLine });
	};
	for (let i = 0; i < text.length; i++) {
		const ch = text[i];
		if (quote) {
			seg += ch;
			if (ch === '\\') seg += text[++i] ?? '';
			else if (ch === quote) quote = '';
			continue;
		}
		if (ch === '/' && text[i + 1] === '*') {
			const end = text.indexOf('*/', i + 2);
			const stop = end < 0 ? text.length : end + 2;
			for (let j = i; j < stop; j++) if (text[j] === '\n') line++;
			i = stop - 1;
			continue;
		}
		if (ch === '\n') line++;
		if (ch === '"' || ch === "'") {
			quote = ch;
			seg += ch;
			continue;
		}
		if (depth === 0 && !seg.trim() && !/\s/.test(ch)) segLine = line;
		if (ch === '(') depth++;
		else if (ch === ')') depth--;
		if (depth > 0) {
			seg += ch;
			continue;
		}
		if (ch === '{') {
			const prelude = seg.trim();
			seg = '';
			const parent = stack[stack.length - 1];
			stack.push({ chain: [...parent.chain, prelude], decls: [] });
		} else if (ch === ';') {
			flush();
		} else if (ch === '}') {
			flush();
			const block = stack.pop();
			if (block) checkBlock(file, block, out);
			if (!stack.length) stack.push({ chain: [], decls: [] });
		} else {
			seg += ch;
		}
	}
	flush();
	for (const block of stack) checkBlock(file, block, out);
}

const args = process.argv.slice(2);
const files = args.length
	? args
	: [...new Glob('{lib,app}/*/styles/**/*.css').scanSync({ cwd: process.cwd() })].sort();
const findings: Finding[] = [];
for (const file of files) lint(file.replace(/^\.\//, ''), readFileSync(file, 'utf8'), findings);
for (const f of findings) console.log(`${f.file}:${f.line}: ${f.rule}: ${f.text}`);
const by = new Map<Rule, number>();
for (const f of findings) by.set(f.rule, (by.get(f.rule) ?? 0) + 1);
const tally = [...by].map(([rule, n]) => `${rule} ${n}`).join(', ');
console.log(`${findings.length} color finding(s) in ${files.length} sheet(s)${tally ? ` (${tally})` : ''}`);
process.exit(findings.length ? 1 : 0);
