// The sticker outline's filter pass ([`crate::render::outline`]): the
// input's alpha dilated by a square max filter, separably (pass 0 the rows,
// pass 1 the columns), filled with the color and drawn under the input.
// v0.x = radius in logical px, v1 = color (premultiplied); v14 = (used
// extent in device px, device px per logical px, passes). Taps past the
// extent are transparent. Without a whole device px of radius, or with a
// clear color, the input stays as it is.

// The radius in whole device px: rounded half away from zero, at most
// `MAX_DILATE`.
fn outline_px(radius: f32) -> i32 {
	let x = radius * fp.v[14].z;
	if !(x >= 0.0) {
		return 0;
	}
	let t = trunc(x);
	let r = select(t, t + 1.0, x - t >= 0.5);
	return i32(min(r, f32(MAX_DILATE)));
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let n = outline_px(fp.v[0].x);
	if n == 0 || fp.v[1].a <= 0.0 {
		return textureLoad(aux, q, 0);
	}
	let vertical = fp.n == 1;
	var s = vec4f(0.0);
	if vertical {
		s = textureLoad(aux, q, 0);
		if s.a == 1.0 {
			return s;
		}
	}
	let dir = select(vec2i(1, 0), vec2i(0, 1), vertical);
	let ext = vec2i(fp.v[14].xy);
	let at = select(q.x, q.y, vertical);
	let size = select(ext.x, ext.y, vertical);
	// The viewport is the used extent; only the taps along this axis
	// can fall outside it.
	let first = max(-n, -at);
	let last = min(n, size - 1 - at);
	var p = q + dir * first;
	var left = last - first + 1;
	var m = 0.0;
	while (left >= 4) {
		let a = textureLoad(src, p, 0).a;
		let b = textureLoad(src, p + dir, 0).a;
		let c = textureLoad(src, p + dir * 2, 0).a;
		let d = textureLoad(src, p + dir * 3, 0).a;
		m = max(m, max(max(a, b), max(c, d)));
		// Normalized alpha cannot increase beyond one.
		if m == 1.0 {
			break;
		}
		p += dir * 4;
		left -= 4;
	}
	while (m < 1.0 && left > 0) {
		m = max(m, textureLoad(src, p, 0).a);
		p += dir;
		left -= 1;
	}
	if !vertical {
		return vec4f(m);
	}
	return s + fp.v[1] * m * (1.0 - s.a);
}
