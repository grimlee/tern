// `color-field()` paint (field.rs): compiled into the primitive shader after
// the `MAX_FIELD_ANCHORS` const field.rs prepends.

// Header: kind, anchor count, bins row, tiled. Anchors are center and radius
// rows followed by a premultiplied color row; a fragment weighs only those
// its bin lists.
fn color_field(base: u32, p: vec2f) -> vec4f {
	let header = data[base];
	let tile = paint_tile_local(p, data[base + 1u], data[base + 2u], header.w > 0.5);
	if tile.z <= 0.0 {
		return vec4f(0.0);
	}
	let local = tile.xy;
	let list = bin_list(u32(header.z), local, MAX_FIELD_ANCHORS);
	var color = vec4f(0.0);
	var weights = 0.0;
	var i = 0u;
	while (i < list.y) {
		// Reuse each packed bin row without variable-component storage reads.
		let rows = data[list.x + i / 4u];
		let count = min(4u, list.y - i);
		var lane = 0u;
		while (lane < count) {
			let pair = select(rows.xy, rows.zw, lane >= 2u);
			let at = u32(select(pair.x, pair.y, (lane & 1u) != 0u));
			let anchor = data[at];
			// The encoder admits only positive finite radii and resolves animation.
			let center = anchor.xy;
			let w = smoothstep(0.0, 1.0, clamp(1.0 - length(local - center) / anchor.z, 0.0, 1.0));
			color += data[at + 1u] * w;
			weights += w;
			lane += 1u;
		}
		i += 4u;
	}
	// Normalize overlapping colors; retain smooth finite-support coverage.
	return color / max(weights, 1.0);
}

// The field's rows follow the registered record's header row.
fn paint_main(pr: Prim, p: vec2f, fp: vec2f) -> vec4f {
	let base = pr.paint + 1u;
	if u32(data[base].y) == 0u {
		return vec4f(0.0);
	}
	return paint_dither(color_field(base, p), fp);
}
