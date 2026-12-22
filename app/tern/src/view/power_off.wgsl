// The power-off's filter pass ([`crate::view::power_off`]). v0 = the beam's
// (width share, height share, white, alpha) and v1.xyz its (glow, dim,
// blur sigma in logical px) (`Beam`); v14 = (used extent in device px,
// device px per logical px, passes). The captured frame shrinks about the
// middle into a rect at least a line thick, washed toward white, Gaussian
// blurred while the sigma is above zero (the quiet exit; the CRT keeps it
// at zero). Around it lies black at the dim's opacity, and a halo adds
// light (alpha 0) over whatever lies under it.

// Half the line's thickness, logical px.
const POWER_LINE: f32 = 1.0;
// The halo's core and bloom (Gaussian sigmas, logical px) and the core's share.
const POWER_CORE: f32 = 2.5;
const POWER_BLOOM: f32 = 16.0;
const POWER_CORE_SHARE: f32 = 0.6;
// Phosphor tint of the halo.
const POWER_TINT: vec3f = vec3f(0.74, 0.87, 1.0);
// Source rows averaged into a squeezed row.
const POWER_TAPS: i32 = 8;
// Blur taps on each side of the center, per axis, and their spacing in
// sigmas: a 7x7 bilinear grid out to 2.25 sigmas.
const POWER_BLUR_REACH: i32 = 3;
const POWER_BLUR_STEP: f32 = 0.75;

// Bilinear coverage at four source texels from all seven Gaussian taps.
fn power_tent(d: vec4f) -> vec4f {
	return saturate(1.0 - abs(d));
}

fn power_coverage(d: vec4f, spacing: f32, w: vec4f) -> vec4f {
	return w.x * power_tent(d)
		+ w.y * (power_tent(d - spacing) + power_tent(d + spacing))
		+ w.z * (power_tent(d - 2.0 * spacing) + power_tent(d + 2.0 * spacing))
		+ w.w * (power_tent(d - 3.0 * spacing) + power_tent(d + 3.0 * spacing));
}

// At most one texel between taps: the seven bilinear footprints span
// at most eight texels. Accumulate their tent weights, then return four
// adjacent pairs (positions, weights). The shrinking frame's phase varies
// across the picture, so merging the original taps directly isn't exact.
fn power_pairs(s: f32, spacing: f32, w: vec4f) -> mat2x4f {
	let base = floor(s - 0.5) + 0.5;
	let left = vec4f(-3.0, -1.0, 1.0, 3.0);
	let d = s - base - left;
	let a = power_coverage(d, spacing, w);
	let b = power_coverage(d - 1.0, spacing, w);
	let weights = a + b;
	return mat2x4f(base + left + b / max(weights, vec4f(1e-20)), weights);
}

// The frame at source point `s` (device px) blurred with `sigma` (device
// px), reading only the used extent.
fn power_blur(s: vec2f, sigma: f32, extent: vec2f) -> vec4f {
	let dims = vec2f(textureDimensions(src));
	let spacing = POWER_BLUR_STEP * sigma;
	let distances = vec4f(0.0, 1.0, 2.0, 3.0) * POWER_BLUR_STEP;
	let weights = exp(-0.5 * distances * distances);
	let w = weights / dot(weights, vec4f(1.0, 2.0, 2.0, 2.0));
	var sum = vec4f(0.0);
	if spacing <= 1.0 {
		let x = power_pairs(s.x, spacing, w);
		let y = power_pairs(s.y, spacing, w);
		let u = clamp(x[0], vec4f(0.5), vec4f(extent.x - 0.5)) / dims.x;
		var j = 0;
		while (j < 4) {
			let v = clamp(y[0][j], 0.5, extent.y - 0.5) / dims.y;
			let row = x[1].x * textureSampleLevel(src, lin, vec2f(u.x, v), 0.0)
				+ x[1].y * textureSampleLevel(src, lin, vec2f(u.y, v), 0.0)
				+ x[1].z * textureSampleLevel(src, lin, vec2f(u.z, v), 0.0)
				+ x[1].w * textureSampleLevel(src, lin, vec2f(u.w, v), 0.0);
			sum += row * y[1][j];
			j += 1;
		}
	} else {
		// Sparse taps can't pair. Reuse horizontal coordinates across rows
		// and issue the seven independent fetches together.
		let dx = vec4f(0.0, 1.0, 2.0, 3.0) * spacing;
		let lo = clamp(s.x - dx, vec4f(0.5), vec4f(extent.x - 0.5)) / dims.x;
		let hi = clamp(s.x + dx, vec4f(0.5), vec4f(extent.x - 0.5)) / dims.x;
		var j = -POWER_BLUR_REACH;
		while (j <= POWER_BLUR_REACH) {
			let v = clamp(s.y + f32(j) * spacing, 0.5, extent.y - 0.5) / dims.y;
			let row = w.x * textureSampleLevel(src, lin, vec2f(lo.x, v), 0.0)
				+ w.y * (textureSampleLevel(src, lin, vec2f(lo.y, v), 0.0) + textureSampleLevel(src, lin, vec2f(hi.y, v), 0.0))
				+ w.z * (textureSampleLevel(src, lin, vec2f(lo.z, v), 0.0) + textureSampleLevel(src, lin, vec2f(hi.z, v), 0.0))
				+ w.w * (textureSampleLevel(src, lin, vec2f(lo.w, v), 0.0) + textureSampleLevel(src, lin, vec2f(hi.w, v), 0.0));
			sum += row * w[abs(j)];
			j += 1;
		}
	}
	return sum;
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let extent = fp.v[14].xy;
	let scale = fp.v[14].z;
	let mid = extent * 0.5;
	let half = max(mid * fp.v[0].xy, vec2f(POWER_LINE * scale));
	let from_mid = abs(pos.xy - mid);
	// Coverage of the rect, antialiased over a device px at each edge.
	let edge = clamp(half + 0.5 - from_mid, vec2f(0.0), vec2f(1.0));
	let inside = edge.x * edge.y;
	var picture = vec4f(0.0);
	if inside > 0.0 && fp.v[0].w > 0.0 {
		// Source px per target px: a squeezed row averages the rows it
		// stands for; unsqueezed, every tap reads the same texel.
		let zoom = mid / half;
		let s = mid + (pos.xy - mid) * zoom;
		var color = vec4f(0.0);
		let sigma = fp.v[1].z * scale;
		if sigma > 0.0 {
			color = power_blur(s, sigma, extent);
		} else {
			let last = vec2i(extent) - 1;
			let x = clamp(i32(s.x), 0, last.x);
			var sum = vec4f(0.0);
			var i = 0;
			while (i < POWER_TAPS) {
				let y = s.y + zoom.y * ((f32(i) + 0.5) / f32(POWER_TAPS) - 0.5);
				sum += textureLoad(src, vec2i(x, clamp(i32(y), 0, last.y)), 0);
				i += 1;
			}
			color = sum / f32(POWER_TAPS);
		}
		let washed = mix(color, vec4f(1.0), fp.v[0].z);
		picture = washed * (fp.v[0].w * inside);
	}
	let gap = length(max(from_mid - half, vec2f(0.0))) / scale;
	let g2 = gap * gap;
	let falloff = POWER_CORE_SHARE * exp(-g2 / (POWER_CORE * POWER_CORE))
		+ (1.0 - POWER_CORE_SHARE) * exp(-g2 / (POWER_BLOOM * POWER_BLOOM));
	let outside = 1.0 - inside;
	let halo = fp.v[1].x * outside * falloff;
	return vec4f(picture.rgb + POWER_TINT * halo, picture.a + fp.v[1].y * outside);
}
