// CSS `monochrome()`'s filter passes ([`crate::view::monochrome`]). v0 =
// the ink (premultiplied), v1 = (knockout, stroke in logical px); v14 =
// (used extent in device px, device px per logical px, passes). The
// single-pass kind draws the ink; the stroked kind's pass 0 takes each
// pixel's least alpha along its row within the stroke, and pass 1 (`src` =
// those rows, `aux` = the filter's input) draws the ink, keeping it full
// where the column of row minima dips (the silhouette's edge).

// The stroke in whole device px, at most MAX_DILATE: the product rounded
// half away from zero (Rust's `f32::round`), NaN as 0.
fn mono_stroke() -> i32 {
	let x = max(fp.v[1].y * fp.v[14].z, 0.0);
	let f = floor(x);
	let r = select(f, f + 1.0, x - f >= 0.5);
	return i32(min(r, f32(MAX_DILATE)));
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let ext = vec2i(fp.v[14].xy);
	let n = mono_stroke();
	if fp.v[14].w > 1.0 && fp.n == 0 {
		// No column uses the row minima for a zero stroke or a window taller
		// than the extent. Any tap past the extent makes the minimum zero.
		if n == 0 || ext.y <= 2 * n || q.x < n || q.x >= ext.x - n || q.y < 0 || q.y >= ext.y {
			return vec4f(0.0);
		}
		var least = min(1.0, textureLoad(src, q - vec2i(n, 0), 0).a);
		if least != 0.0 {
			// Check the far end next: either end may be past the silhouette.
			// A gather at q's far corner puts q and its right neighbor in w and z.
			let inv_size = 1.0 / vec2f(textureDimensions(src));
			let uv = vec2f(q + 1) * inv_size;
			let end = textureGather(3, src, lin, uv + vec2f(f32(n - 1) * inv_size.x, 0.0));
			least = min(least, min(end.w, end.z));
			var i = 1 - n;
			while (i < n - 1 && least != 0.0) {
				let taps = textureGather(3, src, lin, uv + vec2f(f32(i) * inv_size.x, 0.0));
				least = min(least, min(taps.w, taps.z));
				i += 2;
			}
		}
		return vec4f(least);
	}
	// Coverage is alpha less knockout times the (unpremultiplied)
	// luminance, so antialiased edges keep their weight, dark parts take
	// the full ink and light ones lose that share of it; within n px of the
	// silhouette's edge (alpha above its neighborhood's least) the ink stays
	// full.
	let s = textureLoad(aux, q, 0);
	let light = select(0.0, dot(s.rgb, vec3f(0.2126, 0.7152, 0.0722)) / s.a, s.a > 0.0);
	var cover = s.a * (1.0 - fp.v[1].x * clamp(light, 0.0, 1.0));
	// A stroke cannot add to full ink.
	if fp.v[14].w > 1.0 && n > 0 && cover != s.a {
		var least = 0.0;
		// The source rows are already zero where the window crosses an x edge.
		if all(q >= vec2i(n)) && all(q < ext - vec2i(n)) && s.a != 0.0 {
			least = min(s.a, textureLoad(src, q - vec2i(0, n), 0).a);
			if least != 0.0 {
				// The same corner puts q and the texel below it in w and x.
				let inv_size = 1.0 / vec2f(textureDimensions(src));
				let uv = vec2f(q + 1) * inv_size;
				let end = textureGather(3, src, lin, uv + vec2f(0.0, f32(n - 1) * inv_size.y));
				least = min(least, min(end.w, end.x));
				var dy = 1 - n;
				while (dy < n - 1 && least != 0.0) {
					let taps = textureGather(3, src, lin, uv + vec2f(0.0, f32(dy) * inv_size.y));
					least = min(least, min(taps.w, taps.x));
					dy += 2;
				}
			}
		}
		cover = max(cover, s.a - least);
	}
	return fp.v[0] * cover;
}
