// Shared storage-buffer ShapeSet decoder. `data` is declared by the caller.
// Header = count, smoothness, outline width (zero: the interior; negative:
// a band outside the contour); each shape
// = rect, TL/TR radii, BR/BL radii, exponent. Work scales with this set's
// retained shape count, which the CPU keeps within MAX_SHAPES, omitting
// invalid/empty geometry.
fn shape_sample(base: u32, p: vec2f) -> vec3f {
	let header = data[base];
	let count = min(u32(header.x), MAX_SHAPES);
	if count == 0u {
		return vec3f(0.0, 0.0, 1e9);
	}
	var result = shape_rrect_sample(p, data[base + 1u], data[base + 2u], data[base + 3u], data[base + 4u].x);
	// One loop per union kind: the set's smoothness is the same for every
	// pixel, and each loop's copy of the union folds its branch away.
	let smoothness = header.y;
	if smoothness <= 1e-6 {
		var i = 1u;
		while (i < count) {
			let index = base + 1u + i * 4u;
			let sample = shape_rrect_sample(p, data[index], data[index + 1u], data[index + 2u], data[index + 3u].x);
			result = shape_smooth_union(result, sample, smoothness);
			i += 1u;
		}
	} else {
		var i = 1u;
		while (i < count) {
			let index = base + 1u + i * 4u;
			let sample = shape_rrect_sample(p, data[index], data[index + 1u], data[index + 2u], data[index + 3u].x);
			result = shape_smooth_union(result, sample, smoothness);
			i += 1u;
		}
	}
	return shape_outline(result, header.z);
}
