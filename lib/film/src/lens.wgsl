// Aperture integration happens *after* projecting each plane but before
// placing it over the other planes. aux is the unblurred face in every pass.
fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let extent = fp.v[14].xy;
	if fp.v[14].w > 1.0 && fp.n == 0 { return reduce4(pos.xy, extent); }

	// The homogeneous divisor of the inverse plane map gives distance/depth
	// at this pixel's ray. f * |1/sharp - 1/depth| = zoom * |w0 - w|.
	let plane = fp.v[0];
	let lens = fp.v[1]; // aperture * zoom, additional softness, cap, tap budget
	let w = dot(plane.xyz, vec3f(pos.xy, 1.0));
	let radius = min(max(lens.x * abs(plane.w - w) - 0.45, 0.0) + lens.y, lens.z);
	if radius < 0.5 { return textureLoad(aux, q, 0); }

	let spin = noise(pos.xy) * 6.2831853;
	var axis = vec2f(cos(spin), sin(spin));
	// Advance by the golden angle without a sin/cos pair for every tap.
	let turn = mat2x2f(vec2f(-0.73736888, 0.67549029), vec2f(-0.67549029, -0.73736888));
	let count = min(lens.w, ceil(8.0 + 0.75 * radius * radius));
	let coarse = smoothstep(8.0, 30.0, radius);
	let reduced = ceil(extent * 0.25);
	let inv = 1.0 / vec2f(textureDimensions(aux));
	var total = vec4f(0.0);
	var i = 0;
	while (i < i32(count)) {
		let offset = axis * (radius * sqrt((f32(i) + 0.5) / count));
		let at = pos.xy + offset;
		var tap = vec4f(0.0);
		if coarse < 1.0 {
			let pixel = clamp(at, vec2f(0.5), extent - 0.5);
			tap = textureSampleLevel(aux, lin, pixel * inv, 0.0);
		}
		if coarse > 0.0 { tap = mix(tap, texel(at * 0.25, reduced), coarse); }
		total += radiance(tap);
		axis = turn * axis;
		i += 1;
	}
	return premultiplied(total / count);
}
