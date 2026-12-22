// Tier 2 filter-graph primitives. fp.v[3] holds the device vectors for
// one tap along each primitive-space axis. Texture positions are texel centers.
fn graph_spatial_basis(row: vec4f) -> mat2x2f {
	return mat2x2f(row.xy, row.zw);
}

fn graph_spatial_inside(p: vec2f, region: vec4f) -> bool {
	return all(p >= region.xy) && all(p < region.zw);
}

fn graph_morphology_color(c: vec4f) -> vec4f {
	let linear = fp.v[4].z != 0.0;
	let color = graph_decode(c, GRAPH_SRC_ALPHA, linear);
	// Put all taps on the CPU's 8-bit working grid before reducing. Min
	// and max select existing byte values, so later passes are lossless.
	if linear {
		return floor(color * 255.0 + vec4f(0.5)) / 255.0;
	}
	return color;
}

fn graph_morphology(p: vec2f) -> vec4f {
	if fp.n == 1 {
		// Resample before or after the primitive-local lattice, never between
		// the two nonlinear reductions. For imports the sample is still sRGB.
		let q = graph_spatial_basis(fp.v[3]) * p + fp.v[5].xy;
		let c = graph_sample_src(q);
		return graph_morphology_color(c);
	}
	let q = vec2i(p);
	let center = graph_morphology_color(graph_src_texel(q, fp.v[1]));
	let step = vec2i(fp.v[3].xy);
	if all(step == vec2i(0)) {
		return center;
	}
	let erode = fp.v[4].x != 0.0;
	var left = q - step;
	var right = q + step;
	if !erode {
		// The represented plane already contains all possible nonzero
		// source ink. Clamp dilation's window *centers* to that plane;
		// any omitted center's useful taps are still covered by its clamp.
		let last = vec2i(fp.v[5].xy) - vec2i(1);
		left = clamp(left, vec2i(0), last);
		right = clamp(right, vec2i(0), last);
	}
	let lo = graph_morphology_color(graph_src_texel(left, fp.v[1]));
	let hi = graph_morphology_color(graph_src_texel(right, fp.v[1]));
	return select(max(center, max(lo, hi)), min(center, min(lo, hi)), erode);
}

fn graph_convolve_edge(q: vec2i, lo: vec2i, hi: vec2i, mode: u32) -> vec2i {
	if mode == 0u || (all(q >= lo) && all(q < hi)) {
		return q;
	}
	if mode == 1u {
		return clamp(q, lo, hi - vec2i(1));
	}
	let width = hi - lo;
	if mode == 2u {
		return lo + ((q % width - lo) % width + width) % width;
	}
	let period = 2 * width;
	let i = ((q % period - lo) % period + period) % period;
	return lo + min(i, period - vec2i(1) - i);
}

fn graph_convolve_tap(p: vec2f, lo: vec2i, hi: vec2i, mode: u32) -> vec4f {
	let base = p - vec2f(0.5);
	let at = vec2i(floor(base));
	let f = fract(base);
	let a = graph_load_src(graph_convolve_edge(at, lo, hi, mode));
	if f.x == 0.0 && f.y == 0.0 {
		return a;
	}
	var top = a;
	if f.x != 0.0 {
		let b = graph_load_src(graph_convolve_edge(at + vec2i(1, 0), lo, hi, mode));
		top = mix(a, b, f.x);
	}
	if f.y == 0.0 {
		return top;
	}
	var bottom = graph_load_src(graph_convolve_edge(at + vec2i(0, 1), lo, hi, mode));
	if f.x != 0.0 {
		let d = graph_load_src(graph_convolve_edge(at + vec2i(1, 1), lo, hi, mode));
		bottom = mix(bottom, d, f.x);
	}
	return mix(top, bottom, f.y);
}

fn graph_convolve(p: vec2f) -> vec4f {
	let order = vec2u(fp.v[4].xy);
	let origin = fp.v[4].zw;
	let basis = graph_spatial_basis(fp.v[3]);
	let lo = vec2i(fp.v[1].xy);
	let hi = vec2i(fp.v[1].zw);
	let mode = u32(fp.v[5].z);
	let preserve_alpha = fp.v[5].w != 0.0;
	var sum = vec4f(0.0);
	if all(hi > lo) {
		let count = order.x * order.y;
		// At most MAX_KERNEL taps, whatever the parameters hold.
		let cols = min(order.x, MAX_KERNEL);
		let rows = min(order.y, MAX_KERNEL / max(cols, 1u));
		var y = 0u;
		while (y < rows) {
			var x = 0u;
			while (x < cols) {
				// SVG convolution rotates the coefficient matrix by 180 degrees.
				let i = count - 1u - y * order.x - x;
				let weight = data[fp.row + i / 4u][i % 4u];
				if weight != 0.0 {
					let q = p + basis * (vec2f(f32(x), f32(y)) - origin);
					var tap = graph_convolve_tap(q, lo, hi, mode);
					if preserve_alpha {
						tap = unpremul(tap);
					}
					sum += weight * tap;
				}
				x += 1u;
			}
			y += 1u;
		}
	}
	let divisor = fp.v[5].x;
	let bias = fp.v[5].y;
	if preserve_alpha {
		let a = graph_load_src(vec2i(p)).a;
		let rgb = saturate(sum.rgb / divisor + vec3f(bias * a));
		return vec4f(rgb * a, a);
	}
	let alpha = sum.a / divisor + bias;
	let a = saturate(alpha);
	let rgb = clamp(sum.rgb / divisor + vec3f(bias * alpha), vec3f(0.0), vec3f(a));
	return vec4f(rgb, a);
}

fn graph_lighting_normal(p: vec2f, center: f32, surface: f32) -> vec3f {
	let region = fp.v[8];
	let x = fp.v[3].xy;
	let y = fp.v[3].zw;
	let aligned = all(fp.v[3] == round(fp.v[3]));
	let dl = select(0.0, 1.0, graph_spatial_inside(p - x, region));
	let dr = select(0.0, 1.0, graph_spatial_inside(p + x, region));
	let dt = select(0.0, 1.0, graph_spatial_inside(p - y, region));
	let db = select(0.0, 1.0, graph_spatial_inside(p + y, region));
	let l = -dl * x;
	let r = dr * x;
	let t = -dt * y;
	let b = db * y;
	let al = graph_lighting_alpha(p + l, dl != 0.0, center, aligned);
	let ar = graph_lighting_alpha(p + r, dr != 0.0, center, aligned);
	let at = graph_lighting_alpha(p + t, dt != 0.0, center, aligned);
	let ab = graph_lighting_alpha(p + b, db != 0.0, center, aligned);
	var gx = 2.0 * (ar - al);
	var gy = 2.0 * (ab - at);
	// Omit the unavailable smoothing taps and use one-sided differences
	// along the affected axes, including 1-pixel-wide or tall regions.
	if dt != 0.0 {
		let atl = graph_lighting_alpha(p + t + l, dl != 0.0, at, aligned);
		let atr = graph_lighting_alpha(p + t + r, dr != 0.0, at, aligned);
		gx += atr - atl;
		gy -= dl * atl + dr * atr;
	}
	if db != 0.0 {
		let abl = graph_lighting_alpha(p + b + l, dl != 0.0, ab, aligned);
		let abr = graph_lighting_alpha(p + b + r, dr != 0.0, ab, aligned);
		gx += abr - abl;
		gy += dl * abl + dr * abr;
	}
	// For Gy the lateral taps use the center row for a missing endpoint.
	gy += (dt - db) * (dl * al + dr * ar);
	let span = vec2f(dl + dr, dt + db);
	let gradient = 2.0 * vec2f(gx, gy) / ((span.yx + vec2f(2.0)) * max(span, vec2f(1.0)) * fp.v[10].zw);
	return normalize(vec3f(-surface * gradient, 1.0));
}

fn graph_lighting_alpha(p: vec2f, valid: bool, fallback: f32, aligned: bool) -> f32 {
	if !valid {
		return fallback;
	}
	if aligned {
		return graph_load_src(vec2i(floor(p))).a;
	}
	return graph_sample_src(p).a;
}

fn graph_lighting_normalize(v: vec3f) -> vec3f {
	let len = length(v);
	if len > 0.0 {
		return v / len;
	}
	return vec3f(0.0);
}

fn graph_lighting(p: vec2f) -> vec4f {
	let surface = fp.v[4].x;
	let constant = fp.v[4].y;
	let exponent = fp.v[4].z;
	let kind = fp.v[4].w;
	let specular = fp.mode == 11u;
	var rgb = fp.v[5].rgb;
	if graph_linear() {
		rgb = to_linear(rgb);
	}
	let zero = vec4f(0.0, 0.0, 0.0, select(1.0, 0.0, specular));
	if constant == 0.0 || all(rgb == vec3f(0.0)) {
		return zero;
	}
	let z_axis = vec3f(0.0, 0.0, 1.0);
	let unfocused = specular && exponent == 0.0;
	var attenuation = 1.0;
	var light = fp.v[6].xyz;
	var center = 0.0;
	if surface != 0.0 && (!unfocused || kind == 2.0) {
		center = graph_load_src(vec2i(p)).a;
	}
	if kind != 0.0 && (!unfocused || kind == 2.0) {
		let inverse = graph_spatial_basis(fp.v[9]);
		// SVG positions index the scaled local raster at integer pixel coordinates.
		let local = inverse * (p - fp.v[10].xy) - vec2f(0.5);
		light = graph_lighting_normalize(light - vec3f(local, surface * center));
		if kind == 2.0 {
			let cosine = -dot(light, fp.v[7].xyz);
			if cosine <= 0.0 || cosine < fp.v[6].w {
				return zero;
			}
			attenuation = pow(min(cosine, 1.0), fp.v[5].w);
		}
	}
	var intensity: f32;
	if unfocused {
		intensity = min(constant, 1.0) * attenuation;
	} else {
		var normal = z_axis;
		if surface != 0.0 {
			normal = graph_lighting_normal(p, center, surface);
		}
		if specular {
			if kind != 0.0 && all(light == vec3f(0.0)) {
				return zero;
			}
			let half_vector = graph_lighting_normalize(light + z_axis);
			let cosine = clamp(dot(normal, half_vector), 0.0, 1.0);
			intensity = pow(cosine, exponent) * constant * attenuation;
		} else {
			intensity = max(dot(normal, light), 0.0) * constant * attenuation;
		}
	}
	rgb = saturate(rgb * intensity);
	return vec4f(rgb, select(1.0, max(rgb.r, max(rgb.g, rgb.b)), specular));
}
