// Affine resampling of an 8-bit gray image with supersampled bilinear interpolation.
// Same sampling scheme as scantailor_imageproc::transform::warp_gray().
// Gray images are packed 4 pixels per u32 (little-endian bytes), rows padded to whole words.
// Each invocation produces one output word (4 pixels).

@group(0) @binding(0) var<storage, read> params: array<u32>;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<u32>;

// params: 0 src_w, 1 src_h, 2 src_stride (words), 3 dst_w, 4 dst_h, 5 dst_stride (words),
//         6 n (samples per axis), 7 outside value, 8..13 dst->src affine a b c d e f (f32 bits)

fn fetch(x: i32, y: i32) -> f32 {
    let w = i32(params[0]);
    let h = i32(params[1]);
    if (x < 0 || y < 0 || x >= w || y >= h) {
        return 0.0;
    }
    let stride = params[2];
    let word = src[u32(y) * stride + (u32(x) >> 2u)];
    return f32((word >> ((u32(x) & 3u) * 8u)) & 0xffu);
}

fn sample(px: f32, py: f32, outside: f32) -> f32 {
    let w = f32(params[0]);
    let h = f32(params[1]);
    if (!(px >= 0.0 && py >= 0.0 && px <= w && py <= h)) {
        return outside;
    }
    let fx = clamp(px, 0.5, w - 0.5) - 0.5;
    let fy = clamp(py, 0.5, h - 0.5) - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let ax = fx - x0;
    let ay = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let top = fetch(ix, iy) * (1.0 - ax) + fetch(ix + 1, iy) * ax;
    let bottom = fetch(ix, iy + 1) * (1.0 - ax) + fetch(ix + 1, iy + 1) * ax;
    return top * (1.0 - ay) + bottom * ay;
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_w = params[3];
    let dst_h = params[4];
    let dst_stride = params[5];
    if (gid.x >= dst_stride || gid.y >= dst_h) {
        return;
    }
    let n = params[6];
    let outside = f32(params[7]);
    let a = bitcast<f32>(params[8]);
    let b = bitcast<f32>(params[9]);
    let c = bitcast<f32>(params[10]);
    let d = bitcast<f32>(params[11]);
    let e = bitcast<f32>(params[12]);
    let f = bitcast<f32>(params[13]);
    let y = gid.y;
    var word: u32 = 0u;
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let x = gid.x * 4u + k;
        var v: f32 = outside;
        if (x < dst_w) {
            var acc: f32 = 0.0;
            for (var sy: u32 = 0u; sy < n; sy = sy + 1u) {
                for (var sx: u32 = 0u; sx < n; sx = sx + 1u) {
                    let dx = f32(x) + (f32(sx) + 0.5) / f32(n);
                    let dy = f32(y) + (f32(sy) + 0.5) / f32(n);
                    acc = acc + sample(a * dx + b * dy + c, d * dx + e * dy + f, outside);
                }
            }
            v = acc / f32(n * n);
        }
        let q = u32(clamp(floor(v + 0.5), 0.0, 255.0));
        word = word | (q << (k * 8u));
    }
    dst[y * dst_stride + gid.x] = word;
}
