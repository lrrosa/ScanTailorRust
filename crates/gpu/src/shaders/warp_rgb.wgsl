// Affine resampling of a 24-bit RGB image (supersampled bilinear), see warp_gray.wgsl.
// RGB rows are packed bytes (3 per pixel) padded to whole u32 words.
// Each invocation produces 4 pixels = 12 bytes = 3 output words.

@group(0) @binding(0) var<storage, read> params: array<u32>;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<u32>;

// params: 0 src_w, 1 src_h, 2 src_stride (bytes), 3 dst_w, 4 dst_h, 5 dst_stride (bytes),
//         6 n, 7 outside rgb (0x00BBGGRR), 8..13 affine a b c d e f (f32 bits)

fn fetch(x: i32, y: i32, ch: u32) -> f32 {
    let w = i32(params[0]);
    let h = i32(params[1]);
    if (x < 0 || y < 0 || x >= w || y >= h) {
        return 0.0;
    }
    let byte_idx = u32(y) * params[2] + u32(x) * 3u + ch;
    return f32((src[byte_idx >> 2u] >> ((byte_idx & 3u) * 8u)) & 0xffu);
}

fn sample(px: f32, py: f32, ch: u32, outside: f32) -> f32 {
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
    let top = fetch(ix, iy, ch) * (1.0 - ax) + fetch(ix + 1, iy, ch) * ax;
    let bottom = fetch(ix, iy + 1, ch) * (1.0 - ax) + fetch(ix + 1, iy + 1, ch) * ax;
    return top * (1.0 - ay) + bottom * ay;
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_w = params[3];
    let dst_h = params[4];
    let dst_stride = params[5];
    let groups_per_row = (dst_w + 3u) / 4u;
    if (gid.x >= groups_per_row || gid.y >= dst_h) {
        return;
    }
    let n = params[6];
    let a = bitcast<f32>(params[8]);
    let b = bitcast<f32>(params[9]);
    let c = bitcast<f32>(params[10]);
    let d = bitcast<f32>(params[11]);
    let e = bitcast<f32>(params[12]);
    let f = bitcast<f32>(params[13]);
    let y = gid.y;
    var bytes: array<u32, 12>;
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let x = gid.x * 4u + k;
        for (var ch: u32 = 0u; ch < 3u; ch = ch + 1u) {
            let outside = f32((params[7] >> (ch * 8u)) & 0xffu);
            var v: f32 = outside;
            if (x < dst_w) {
                var acc: f32 = 0.0;
                for (var sy: u32 = 0u; sy < n; sy = sy + 1u) {
                    for (var sx: u32 = 0u; sx < n; sx = sx + 1u) {
                        let dx = f32(x) + (f32(sx) + 0.5) / f32(n);
                        let dy = f32(y) + (f32(sy) + 0.5) / f32(n);
                        acc = acc + sample(a * dx + b * dy + c, d * dx + e * dy + f, ch, outside);
                    }
                }
                v = acc / f32(n * n);
            }
            bytes[k * 3u + ch] = u32(clamp(floor(v + 0.5), 0.0, 255.0));
        }
    }
    // The 12 bytes start at a multiple of 12 within the row, i.e. word aligned, because rows are
    // padded to multiples of 4 bytes and 12 = 3 words.
    let base = (y * dst_stride + gid.x * 12u) >> 2u;
    let row_end_word = (y * dst_stride + dst_stride) >> 2u;
    for (var wi: u32 = 0u; wi < 3u; wi = wi + 1u) {
        if (base + wi < row_end_word) {
            let word = bytes[wi * 4u] | (bytes[wi * 4u + 1u] << 8u) | (bytes[wi * 4u + 2u] << 16u) | (bytes[wi * 4u + 3u] << 24u);
            dst[base + wi] = word;
        }
    }
}
