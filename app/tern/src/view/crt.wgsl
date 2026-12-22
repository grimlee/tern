// CSS `crt()`'s filter pass ([`crate::view::retro`]). v0 = (curvature,
// mask, glow), each 0–1; v14 = (used extent in device px, device px per
// logical px, passes). The content bulges onto a curved tube with rounded
// corners (black glass past them), the red and blue beams converge a little
// off toward the edges, the tube darkens toward its rim, an aperture grille
// splits each device column triad into red, green and blue, and light bleeds
// into a glow around bright parts.

const TAU: f32 = 6.2831853;

// The input at `uv` (0–1 over the used extent).
fn crt_at(uv: vec2f) -> vec4f {
	let ext = vec2f(fp.v[14].xy);
	let texel = clamp(uv * ext, vec2f(0.5), ext - 0.5);
	return textureSampleLevel(src, lin, texel / vec2f(textureDimensions(src)), 0.0);
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let ext = vec2f(fp.v[14].xy);
	let scale = fp.v[14].z;
	let curve = clamp(fp.v[0].x, 0.0, 1.0);
	let mask = clamp(fp.v[0].y, 0.0, 1.0);
	let glow = clamp(fp.v[0].z, 0.0, 1.0);

	// Barrel warp: each axis stretches with the square of the other, so the
	// picture bulges toward the viewer.
	var c = (vec2f(q) + 0.5) / ext * 2.0 - 1.0;
	c *= 1.0 + c.yx * c.yx * vec2f(0.08, 0.11) * curve;
	let uv = c * 0.5 + 0.5;

	// The screen's edge: a rounded rectangle (device px), antialiased over
	// one pixel; past it the tube's black glass keeps the input's coverage.
	let half = 0.5 * ext;
	let radius = 0.06 * curve * min(ext.x, ext.y);
	let k = abs((uv - 0.5) * ext) - half + radius;
	let edge = length(max(k, vec2f(0.0))) + min(max(k.x, k.y), 0.0) - radius;
	let screen = clamp(0.5 - edge, 0.0, 1.0);

	// Convergence error: red lands a hair outward, blue a hair inward.
	let spread = (uv - 0.5) * 0.004 * curve;
	let base = crt_at(uv);
	var rgb = vec3f(crt_at(uv + spread).r, base.g, crt_at(uv - spread).b);
	var a = base.a;

	// Halation: two rings of taps, 2 and 5 logical px out.
	if glow > 0.0 {
		var bloom = vec4f(0.0);
		var i = 0;
		while (i < 6) {
			let angle = TAU * f32(i) / 6.0;
			let dir = vec2f(cos(angle), sin(angle)) * scale / ext;
			bloom += crt_at(uv + dir * 2.0);
			bloom += crt_at(uv + dir.yx * vec2f(-1.0, 1.0) * 5.0);
			i += 1;
		}
		bloom /= 12.0;
		rgb += bloom.rgb * glow * 0.6;
		a = min(1.0, a + bloom.a * glow * 0.6 * (1.0 - a));
	}

	// The rim darkens.
	let rim = uv * (1.0 - uv);
	rgb *= pow(clamp(16.0 * rim.x * rim.y, 1e-4, 1.0), 0.35 * curve);

	// Aperture grille: one of each triad's columns per beam, the others dimmed,
	// the triad's mean light kept. Built with `select` rather than writing a
	// dynamic vector component index, which FXC (`ps_5_0`) rejects (X3500).
	let dim = 1.0 - 0.5 * mask;
	let beam = u32(max(q.x, 0)) % 3u;
	let grille = select(vec3f(dim), vec3f(1.0), vec3u(beam) == vec3u(0u, 1u, 2u));
	rgb *= grille * 3.0 / (1.0 + 2.0 * dim);

	let tube = vec4f(0.0, 0.0, 0.0, crt_at(clamp(uv, vec2f(0.0), vec2f(1.0))).a);
	return mix(tube, vec4f(min(rgb, vec3f(a)), a), screen);
}
