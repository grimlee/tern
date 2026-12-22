// The source and destination store their outlines in four A8 rows each.
fn ordinate(x: f32, row: f32) -> f32 {
	let high = textureSampleLevel(aux, lin, vec2f(x, (row + 0.5) / 8.0), 0.0).r;
	let low = textureSampleLevel(aux, lin, vec2f(x, (row + 1.5) / 8.0), 0.0).r;
	return (high * 256.0 + low) / 257.0;
}

fn coverage(point: vec2f, phase: f32) -> f32 {
	let p = clamp(phase, 0.0, 1.0);
	let t = min(p, 1.0 - p);
	let ease = 4.0 * t * t * t;
	let turn = select(1.0 - ease, ease, p < 0.5);
	let span = mix(fp.v[0].xy, fp.v[0].zw, turn);
	let u = (point.x - span.x) / span.y;
	if u < 0.0 || u > 1.0 { return 0.0; }
	let width = f32(textureDimensions(aux).x);
	let x = (0.5 + u * (width - 1.0)) / width;
	let a = vec2f(ordinate(x, 0.0), ordinate(x, 2.0));
	let b = vec2f(ordinate(x, 4.0), ordinate(x, 6.0));
	let edges = mix(a, b, turn) * fp.v[14].y;
	return clamp(min(point.y - edges.x, edges.y - point.y) + 0.5, 0.0, 1.0);
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let color = textureLoad(src, q, 0).rgb;
	let timing = fp.v[1];
	let white = vec3f(244.0 / 255.0);
	if timing.x < 0.0 {
		return vec4f(mix(color, white * coverage(pos.xy, 0.0), timing.z), 1.0);
	}
	var sum = 0.0;
	var i = 0;
	while (i < 12) {
		sum += coverage(pos.xy, timing.x + timing.y * (f32(i) + 0.5) / 12.0);
		i += 1;
	}
	return vec4f(mix(color, white, timing.w * sum / 12.0), 1.0);
}
