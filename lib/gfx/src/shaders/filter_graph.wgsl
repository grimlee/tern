// SVG filter graph. Regions are half-open in shared target texel coordinates.
// Targets store premultiplied sRGB; numerical operations use their requested
// working color space and preserve alpha in either direction of conversion.
const GRAPH_LINEAR: u32 = 1u;
const GRAPH_SRC_ALPHA: u32 = 2u;
const GRAPH_AUX_ALPHA: u32 = 4u;
const GRAPH_IMAGE_ALPHA: u32 = 8u;
const GRAPH_NEAREST: u32 = 16u;
const GRAPH_FRACTAL: u32 = 32u;
const GRAPH_STITCH: u32 = 64u;
const GRAPH_CLIP_OUTPUT: u32 = 128u;
const GRAPH_MERGE_SHADOW: u32 = 256u;

fn unpremul(c: vec4f) -> vec4f {
	return filter_unpremul(c);
}

fn premul(c: vec4f) -> vec4f {
	return vec4f(c.rgb * c.a, c.a);
}

fn to_srgb(c: vec3f) -> vec3f {
	let x = saturate(c);
	return select(1.055 * pow(x, vec3f(1.0 / 2.4)) - 0.055, x * 12.92, x <= vec3f(0.0031308));
}

fn to_linear(c: vec3f) -> vec3f {
	let x = saturate(c);
	return select(pow((x + 0.055) / 1.055, vec3f(2.4)), x / 12.92, x <= vec3f(0.04045));
}

fn graph_in(q: vec2i, region: vec4f) -> bool {
	return all(q >= vec2i(region.xy)) && all(q < vec2i(region.zw));
}

// One loader per binding: a texture passed as a function argument crashes the
// shader compiler of ARM's Mali Vulkan driver (r54p3 on a Mali-G715).
fn graph_src_texel(q: vec2i, region: vec4f) -> vec4f {
	if graph_in(q, region) {
		return textureLoad(src, q, 0);
	}
	return vec4f(0.0);
}

fn graph_aux_texel(q: vec2i, region: vec4f) -> vec4f {
	if graph_in(q, region) {
		return textureLoad(aux, q, 0);
	}
	return vec4f(0.0);
}

fn graph_decode(c: vec4f, alpha_bit: u32, linear: bool) -> vec4f {
	if (fp.flags & alpha_bit) != 0u {
		return vec4f(0.0, 0.0, 0.0, c.a);
	}
	if linear && c.a > 0.0 {
		return vec4f(to_linear(c.rgb / c.a) * c.a, c.a);
	}
	return c;
}

fn graph_linear() -> bool {
	return (fp.flags & GRAPH_LINEAR) != 0u;
}

fn graph_load_src(q: vec2i) -> vec4f {
	let linear = graph_linear() && fp.mode != 0u && fp.mode != 7u && fp.mode != 12u && fp.mode != 14u;
	return graph_decode(graph_src_texel(q, fp.v[1]), GRAPH_SRC_ALPHA, linear);
}

fn graph_load_aux(q: vec2i) -> vec4f {
	return graph_decode(graph_aux_texel(q, fp.v[2]), GRAPH_AUX_ALPHA, graph_linear());
}

fn graph_sample_src(p: vec2f) -> vec4f {
	let s = p - 0.5;
	let q = vec2i(floor(s));
	let t = fract(s);
	let a = graph_load_src(q);
	if all(t == vec2f(0.0)) {
		return a;
	}
	if t.y == 0.0 {
		return mix(a, graph_load_src(q + vec2i(1, 0)), t.x);
	}
	let c = graph_load_src(q + vec2i(0, 1));
	if t.x == 0.0 {
		return mix(a, c, t.y);
	}
	return mix(mix(a, graph_load_src(q + vec2i(1, 0)), t.x),
		mix(c, graph_load_src(q + vec2i(1, 1)), t.x), t.y);
}

fn graph_weight(i: i32) -> f32 {
	let tap = u32(abs(i));
	return data[fp.row + tap / 4u][tap % 4u];
}

fn graph_blur(p: vec2f) -> vec4f {
	let n = min(fp.n, i32(MAX_TAPS));
	let step = fp.v[3].xy;
	var sum = vec4f(0.0);
	// The sampler interpolates stored, premultiplied sRGB. Linear RGB
	// needs decoding before interpolation; alpha alone is space-independent.
	let cardinal = all(abs(step) == vec2f(1.0, 0.0)) || all(abs(step) == vec2f(0.0, 1.0));
	if cardinal && (!graph_linear() || (fp.flags & GRAPH_SRC_ALPHA) != 0u) {
		// The kernel is symmetric, so traverse either reflection forwards.
		// Clip the tap range before pairing: outside texels are transparent,
		// not repetitions of the edge or the rest of the pooled allocation.
		let q = vec2i(p);
		let axis = select(0u, 1u, step.x == 0.0);
		let other = 1u - axis;
		let lo = vec2i(fp.v[1].xy) - q;
		let hi = vec2i(fp.v[1].zw) - q;
		if lo[other] > 0 || hi[other] <= 0 {
			return sum;
		}
		let dir = abs(step);
		let dims = vec2f(textureDimensions(src));
		let end = min(n + 1, hi[axis]);
		var i = max(-n, lo[axis]);
		while (i + 1 < end) {
			let a = graph_weight(i);
			let b = graph_weight(i + 1);
			let w = a + b;
			let uv = (p + dir * (f32(i) + b / max(w, 1e-20))) / dims;
			sum += textureSampleLevel(src, lin, uv, 0.0) * w;
			i += 2;
		}
		if i < end {
			sum += textureLoad(src, q + vec2i(dir) * i, 0) * graph_weight(i);
		}
		return graph_decode(sum, GRAPH_SRC_ALPHA, false);
	}
	var i = -n;
	while (i <= n) {
		sum += graph_sample_src(p + step * f32(i)) * graph_weight(i);
		i += 1;
	}
	return sum;
}

fn graph_encode(c: vec4f) -> vec4f {
	if graph_linear() && c.a > 0.0 {
		return vec4f(to_srgb(c.rgb / c.a) * c.a, c.a);
	}
	return c;
}

// A shadow with no foreground is already sRGB. Round-tripping its tint
// through linear RGB can round a saturated channel below its alpha.
fn graph_shadow(fg: vec4f, alpha: f32) -> vec4f {
	let tint = fp.v[4];
	let a = alpha * tint.a;
	if fg.a == 0.0 {
		return vec4f(tint.rgb * a, a);
	}
	var rgb = tint.rgb;
	if graph_linear() {
		rgb = to_linear(rgb);
	}
	return graph_encode(fg + vec4f(rgb * a, a) * (1.0 - fg.a));
}

// The drop shadow needs only alpha, which is independent of working space.
fn graph_sample_shadow(p: vec2f) -> f32 {
	let s = p - 0.5;
	let q = vec2i(floor(s));
	let t = fract(s);
	let bounds = fp.v[2];
	let a = graph_aux_texel(q, bounds).a;
	if all(t == vec2f(0.0)) {
		return a;
	}
	let b = graph_aux_texel(q + vec2i(1, 0), bounds).a;
	let c = graph_aux_texel(q + vec2i(0, 1), bounds).a;
	let d = graph_aux_texel(q + vec2i(1, 1), bounds).a;
	return mix(mix(a, b, t.x), mix(c, d, t.x), t.y);
}

fn graph_composite(a: vec4f, b: vec4f) -> vec4f {
	var c: vec4f;
	switch fp.n {
		case 1: { c = a * b.a; }
		case 2: { c = a * (1.0 - b.a); }
		case 3: { c = a * b.a + b * (1.0 - a.a); }
		case 4: { c = a * (1.0 - b.a) + b * (1.0 - a.a); }
		case 5: { c = a + b; }
		case 6: {
			let k = fp.v[3];
			c = k.x * a * b + k.y * a + k.z * b + k.w;
		}
		default: { c = a + b * (1.0 - a.a); }
	}
	let alpha = saturate(c.a);
	return vec4f(clamp(c.rgb, vec3f(0.0), vec3f(alpha)), alpha);
}

fn graph_transform(basis: vec4f, p: vec2f) -> vec2f {
	return basis.xy * p.x + basis.zw * p.y;
}

fn graph_image(p: vec2f) -> vec4f {
	let uv = graph_transform(fp.v[3], p) + fp.v[4].xy;
	let end = fp.v[4].zw;
	if any(uv < vec2f(0.0)) || any(uv >= end) {
		return vec4f(0.0);
	}
	let dims = vec2f(textureDimensions(aux));
	var c: vec4f;
	if (fp.flags & GRAPH_NEAREST) != 0u {
		c = textureLoad(aux, vec2i(uv * dims), 0);
	} else {
		let half_px = 0.5 / dims;
		c = textureSampleLevel(aux, lin, clamp(uv, half_px, max(end - half_px, half_px)), 0.0);
	}
	if (fp.flags & GRAPH_IMAGE_ALPHA) != 0u {
		return vec4f(0.0, 0.0, 0.0, c.r);
	}
	return c;
}

fn noise_selector(i: u32) -> vec4u {
	return bitcast<vec4u>(data[fp.row + i]);
}

fn noise_gradient(i: u32) -> vec4u {
	return bitcast<vec4u>(data[fp.row + 16u + i]);
}

fn graph_turbulence(q: vec2i) -> vec4f {
	// The pixel center, half a user unit on, as turbulence.wgsl and the CPU
	// filter read the lattice; a stitched tile repeats from the user origin.
	let v = (graph_transform(fp.v[3], vec2f(q) + 0.5) + fp.v[5].xy + 0.5) * fp.v[4].xy;
	let stitched = (fp.flags & GRAPH_STITCH) != 0u;
	let c = noise(v, fp.v[4].zw, u32(fp.n), stitched, (fp.flags & GRAPH_FRACTAL) != 0u);
	return floor(vec4f(c.rgb * c.a, c.a) * 255.0 + 0.5) / 255.0;
}

fn graph_eval(p: vec2f, q: vec2i) -> vec4f {
	switch fp.mode {
		case 0u: { return graph_load_src(q); }
		case 1u: {
			let m = mat4x4f(fp.v[3], fp.v[4], fp.v[5], fp.v[6]);
			return premul(saturate(m * unpremul(graph_load_src(q)) + fp.v[7]));
		}
		case 2u: {
			let s = vec4u(floor(saturate(unpremul(graph_load_src(q))) * 255.0 + 0.5));
			return premul(vec4f(data[fp.row + s.x].x, data[fp.row + s.y].y,
				data[fp.row + s.z].z, data[fp.row + s.w].w));
		}
		case 3u: { return premul(fp.v[3]); }
		case 4u: { return css_blend(u32(fp.n), graph_load_src(q), graph_load_aux(q)); }
		case 5u: { return graph_composite(graph_load_src(q), graph_load_aux(q)); }
		case 6u: { return graph_image(p); }
		case 7u: {
			let map = unpremul(graph_load_aux(q));
			let channels = vec2u(fp.v[4].xy);
			return graph_sample_src(p + graph_transform(fp.v[3], vec2f(map[channels.x], map[channels.y]) - 0.5));
		}
		case 8u: { return graph_morphology(p); }
		case 9u: { return graph_convolve(p); }
		case 10u, 11u: { return graph_lighting(p); }
		case 12u: { return graph_sample_src(p - fp.v[3].xy); }
		case 13u, 18u: {
			let fused = (fp.flags & GRAPH_MERGE_SHADOW) != 0u;
			let at = select(p, p - fp.v[5].xy, fused);
			var c = vec4f(0.0);
			if !fused || graph_in(vec2i(floor(at)), fp.v[6]) {
				if fp.mode == 13u {
					c = graph_blur(at);
				} else {
					// Upsample the coarse plane, clamping at its outer texel centers.
					c = graph_sample_src(clamp(at / fp.v[3].xy, vec2f(0.5), fp.v[3].zw - 0.5));
				}
			}
			if fused {
				// Match the alpha that would have been stored in the RGBA8 target.
				return graph_shadow(graph_load_aux(q), round(saturate(c.a) * 255.0) / 255.0);
			}
			return c;
		}
		case 14u: {
			let lo = vec2i(fp.v[1].xy);
			let size = vec2i(fp.v[1].zw) - lo;
			if any(size <= vec2i(0)) {
				return vec4f(0.0);
			}
			let d = (q - lo) % size;
			return graph_load_src(lo + select(d, d + size, d < vec2i(0)));
		}
		case 15u: { return graph_turbulence(q); }
		case 16u: { return graph_shadow(graph_load_src(q), graph_sample_shadow(p - fp.v[5].xy)); }
		// Box-filters src down by two along each axis where v3 is 2 (1 keeps
		// the axis: its texel is read twice).
		case 17u: {
			let n = vec2i(fp.v[3].xy);
			let c = q * n;
			let a = graph_load_src(c) + graph_load_src(c + vec2i(n.x - 1, 0));
			let b = graph_load_src(c + vec2i(0, n.y - 1)) + graph_load_src(c + n - vec2i(1));
			return (a + b) * 0.25;
		}
		default: { return vec4f(0.0); }
	}
}

@fragment
fn fs_graph(@builtin(position) pos: vec4f) -> @location(0) vec4f {
	let q = vec2i(pos.xy);
	if !graph_in(q, fp.v[0]) {
		return vec4f(0.0);
	}
	if (fp.flags & GRAPH_CLIP_OUTPUT) != 0u {
		let local = graph_transform(fp.v[12], pos.xy) + fp.v[13].xy;
		let region = fp.v[14];
		if any(local < region.xy) || any(local >= region.zw) {
			return vec4f(0.0);
		}
	}
	let c = graph_eval(pos.xy, q);
	switch fp.mode {
		case 0u, 3u, 6u, 7u, 12u, 14u, 16u: { return c; }
		default: {
			if (fp.flags & GRAPH_MERGE_SHADOW) != 0u {
				return c;
			}
			return graph_encode(c);
		}
	}
}
