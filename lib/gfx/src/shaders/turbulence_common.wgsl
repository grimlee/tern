// Skia's lattice permutation at `i` (wrapped to 0..256).
fn selector(i: i32) -> i32 {
	let k = u32(i & 255);
	return i32((noise_selector(k >> 4u)[(k >> 2u) & 3u] >> ((k & 3u) * 8u)) & 255u);
}

// Every channel's gradient word at lattice index `j` (0..256).
fn words(j: u32) -> vec4<u32> {
	let k = j >> 2u;
	let c = j & 3u;
	return vec4<u32>(noise_gradient(k)[c], noise_gradient(k + 64u)[c], noise_gradient(k + 128u)[c], noise_gradient(k + 192u)[c]);
}

struct GradientColumn {
	lo: vec4<u32>,
	hi: vec4<u32>,
}

// The vertically adjacent gradients at `j` and `(j + 1) % 256`.
// Adjacent words share a vector unless `j` is its last word.
fn adjacent_words(j: u32) -> GradientColumn {
	let k = j >> 2u;
	let c = j & 3u;
	let a0 = noise_gradient(k);
	let a1 = noise_gradient(k + 64u);
	let a2 = noise_gradient(k + 128u);
	let a3 = noise_gradient(k + 192u);
	let lo = vec4<u32>(a0[c], a1[c], a2[c], a3[c]);
	if c == 3u {
		let n = (k + 1u) & 63u;
		return GradientColumn(lo, vec4<u32>(noise_gradient(n).x, noise_gradient(n + 64u).x, noise_gradient(n + 128u).x, noise_gradient(n + 192u).x));
	}
	let b = select(vec4<u32>(a0.y, a1.y, a2.y, a3.y), vec4<u32>(a0.z, a1.z, a2.z, a3.z), c == 1u);
	return GradientColumn(lo, select(b, vec4<u32>(a0.w, a1.w, a2.w, a3.w), c == 2u));
}

// A gradient word decoded from Skia's 16-bit fixed point.
fn decode(v: u32) -> vec2<f32> {
	return vec2<f32>(f32(v & 0xffffu), f32(v >> 16u)) * (2.0 / 65535.0) - 1.0;
}

// Every channel's gradient (words `w`) dotted with `d`.
fn dots(w: vec4<u32>, d: vec2<f32>) -> vec4<f32> {
	return vec4<f32>(dot(decode(w.x), d), dot(decode(w.y), d), dot(decode(w.z), d), dot(decode(w.w), d));
}

fn lerp(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
	return a + (b - a) * t;
}

// The noise of the lattice cell at fraction `f` whose corners' gradient words
// are `w00` (low x, low y) .. `w11`.
fn cell(w00: vec4<u32>, w10: vec4<u32>, w01: vec4<u32>, w11: vec4<u32>, f: vec2<f32>) -> vec4<f32> {
	let s = f * f * (3.0 - 2.0 * f);
	let a = lerp(dots(w00, f), dots(w10, f - vec2<f32>(1.0, 0.0)), s.x);
	let b = lerp(dots(w01, f - vec2<f32>(0.0, 1.0)), dots(w11, f - 1.0), s.x);
	return lerp(a, b, s.y);
}

// SVG Perlin sum, in straight RGBA. `p` is in lattice cells.
fn noise(p: vec2f, period: vec2f, octaves: u32, stitched: bool, fractal: bool) -> vec4f {
	var v = p;
	var stitch = period;
	var sum = vec4<f32>(0.0);
	var ratio = 1.0;
	var octave = 0u;
	while (octave < min(octaves, MAX_OCTAVES)) {
		let lo = floor(v);
		let f = v - lo;
		var l = vec2<i32>(lo) & vec2<i32>(255);
		var h = l + 1;
		if stitched {
			let hi = lo + 1.0;
			l = vec2<i32>(lo - select(vec2<f32>(0.0), stitch, lo >= stitch)) & vec2<i32>(255);
			h = vec2<i32>(hi - select(vec2<f32>(0.0), stitch, hi >= stitch)) & vec2<i32>(255);
			stitch *= 2.0;
		}
		let kx = u32(l.x);
		let sx = noise_selector(kx >> 4u);
		let ix = i32((sx[(kx >> 2u) & 3u] >> ((kx & 3u) * 8u)) & 255u);
		let j00 = u32((ix + l.y) & 255);
		var left: GradientColumn;
		var right: GradientColumn;
		// On a stitch seam, the high corner need not follow the low one
		// in the permutation or gradient tables.
		if stitched && any(((h - l) & vec2<i32>(255)) != vec2<i32>(1)) {
			let iy = selector(h.x);
			left = GradientColumn(words(j00), words(u32((ix + h.y) & 255)));
			right = GradientColumn(words(u32((iy + l.y) & 255)), words(u32((iy + h.y) & 255)));
		} else {
			let ky = (kx + 1u) & 255u;
			let sy = select(sx[(ky >> 2u) & 3u], noise_selector(ky >> 4u).x, (ky & 15u) == 0u);
			let iy = i32((sy >> ((ky & 3u) * 8u)) & 255u);
			left = adjacent_words(j00);
			right = adjacent_words(u32((iy + l.y) & 255));
		}
		var c = cell(left.lo, right.lo, left.hi, right.hi, f);
		if !fractal {
			c = abs(c);
		}
		sum += c * ratio;
		v *= 2.0;
		ratio *= 0.5;
		octave += 1u;
	}
	if fractal {
		sum = sum * 0.5 + 0.5;
	}
	return saturate(sum);
}

