fn rounded(p: vec2f, rect: vec4f, radius: f32) -> f32 {
	let h = rect.zw * 0.5;
	let r = clamp(radius, 0.0, min(h.x, h.y));
	let q = abs(p - rect.xy - h) - h + r;
	return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let film = mat3x3f(fp.v[0].xyz, fp.v[1].xyz, fp.v[2].xyz) * vec3f(pos.xy, 1.0);
	let p = film.xy / max(film.z, 1e-6);
	let rect = fp.v[3];
	let material = fp.v[4]; // radius, tint, reveal, gain
	let edge = rounded(p, rect, material.x);
	let px = max(fwidth(edge), 1e-4);
	let c = textureLoad(src, q, 0);
	if c.a <= 0.0 || film.z <= 0.0 { return vec4f(0.0); }

	let light = vec2f(0.22, 0.62);
	var shade = 1.0;
	var i = 0;
	while (i < i32(fp.v[0].w)) {
		let caster = fp.v[6 + 2 * i];
		let shape = fp.v[7 + 2 * i]; // radius, height over this face, opacity
		let lift = shape.y;
		let soft = lift * 0.42 + 1.5;
		let thrown = 1.0 - smoothstep(-soft, soft, rounded(p - light * lift, caster, shape.x));
		let contact = 1.0 - smoothstep(0.0, 10.0 + lift * 0.12, rounded(p - light * lift * 0.25, caster, shape.x));
		shade *= 1.0 - (0.62 * thrown + 0.22 * contact) * min(lift / 12.0, 1.0) * shape.z;
		i += 1;
	}
	let color = decoded(c.rgb / c.a);
	if fp.v[2].w == 0.0 { return vec4f(encoded(color * shade) * c.a, c.a); }

	let lamp = fp.v[5];
	let away = (p - lamp.xy) * lamp.z;
	let lit = mix(exp(-dot(away, away)), 1.0, lamp.w);
	var rim = 0.0;
	if edge > -1.6 * px && edge <= 0.0 && fp.v[1].w > 0.0 {
		let dx = vec2f(0.5, 0.0);
		let dy = dx.yx;
		let slope = vec2f(
			rounded(p + dx, rect, material.x) - rounded(p - dx, rect, material.x),
			rounded(p + dy, rect, material.x) - rounded(p - dy, rect, material.x));
		let facing = 0.35 + 0.65 * max(dot(normalize(slope + 1e-6), -normalize(light)), 0.0);
		rim = smoothstep(-1.6 * px, 0.0, edge) * facing * fp.v[1].w;
	}
	let face = ((color + material.y * material.y) * shade * material.w + rim) * lit;
	let written = select(smoothstep(0.0, 0.06, material.z - (p.x - rect.x) / rect.z), 1.0, material.z >= 1.0);
	return vec4f(encoded(clamp(face, vec3f(0.0), vec3f(1.0))), 1.0) * (c.a * written);
}
