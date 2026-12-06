// Local thresholding from integral images (Sauvola, Wolf, Bradley), with the same formulas and
// window clipping as scantailor_imageproc::binarize. Output is a packed binary image in
// ScanTailor's layout: 32 pixels per word, MSB first, set bit = black.
//
// Entry point `max_dev` computes the maximum local deviation (needed by Wolf) with an atomic max
// over the bit patterns of non-negative floats (which order like unsigned integers).
// Entry point `threshold` writes the binary image.

@group(0) @binding(0) var<storage, read> params: array<u32>;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read> sum1: array<u32>;
@group(0) @binding(3) var<storage, read> sum2: array<u32>;
@group(0) @binding(4) var<storage, read_write> out: array<atomic<u32>>;

// params: 0 w, 1 h, 2 stride (gray words), 3 wpl (binary words per line), 4 win_w, 5 win_h,
//         6 method (0 sauvola, 1 wolf, 2 bradley), 7 k (f32), 8 delta (i32),
//         9 lower_bound, 10 upper_bound, 11 min_gray, 12 max_dev (f32)

fn corner(arr_id: u32, x: i32, y: i32) -> u32 {
    if (x < 0 || y < 0) {
        return 0u;
    }
    let i = u32(y) * params[0] + u32(x);
    if (arr_id == 0u) {
        return sum1[i];
    }
    return sum2[i];
}

// Returns (mean, deviation) of the clipped window around (x, y).
fn stats(x: u32, y: u32) -> vec2<f32> {
    let w = params[0];
    let h = params[1];
    let win_w = params[4];
    let win_h = params[5];
    let lw = win_w >> 1u;
    let lh = win_h >> 1u;
    let left = select(0u, x - lw, x >= lw);
    let right = min(w, x + (win_w - lw));
    let top = select(0u, y - lh, y >= lh);
    let bottom = min(h, y + (win_h - lh));
    let l = i32(left) - 1;
    let r = i32(right) - 1;
    let t = i32(top) - 1;
    let b = i32(bottom) - 1;
    let s1 = corner(0u, r, b) - corner(0u, l, b) - corner(0u, r, t) + corner(0u, l, t);
    let s2 = corner(1u, r, b) - corner(1u, l, b) - corner(1u, r, t) + corner(1u, l, t);
    let area = f32((right - left) * (bottom - top));
    let mean = f32(s1) / area;
    let sqmean = f32(s2) / area;
    let dev = sqrt(abs(sqmean - mean * mean));
    return vec2<f32>(mean, dev);
}

fn gray_at(x: u32, y: u32) -> u32 {
    return (src[y * params[2] + (x >> 2u)] >> ((x & 3u) * 8u)) & 0xffu;
}

var<workgroup> wg_max: atomic<u32>;
var<workgroup> wg_bits: array<atomic<u32>, 8>;

// One invocation per pixel, workgroups of 256 pixels of a row (coalesced reads of the integral
// images); the maximum goes through workgroup memory first.
@compute @workgroup_size(256)
fn max_dev(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (lid.x == 0u) {
        atomicStore(&wg_max, 0u);
    }
    workgroupBarrier();
    if (gid.x < params[0] && gid.y < params[1]) {
        let s = stats(gid.x, gid.y);
        atomicMax(&wg_max, bitcast<u32>(max(s.y, 0.0)));
    }
    workgroupBarrier();
    if (lid.x == 0u) {
        atomicMax(&out[0], atomicLoad(&wg_max));
    }
}

fn is_black(x: u32, y: u32) -> bool {
    let method = params[6];
    let k = bitcast<f32>(params[7]);
    let delta = f32(bitcast<i32>(params[8]));
    let v = gray_at(x, y);
    let s = stats(x, y);
    if (method == 0u) {
        let t = s.x * (1.0 - k * (1.0 - (s.y / 128.0 + delta / 128.0)));
        return f32(v) < t;
    }
    if (method == 1u) {
        let min_gray = f32(params[11]);
        let max_dev = bitcast<f32>(params[12]);
        let t = (s.x - min_gray) * (1.0 - k * (1.0 - (s.y / max_dev + delta / 128.0))) + min_gray;
        return v < params[9] || (v <= params[10] && f32(v) < t);
    }
    var t: f32 = 0.0;
    if (k < 1.0) {
        t = s.x * (1.0 - k);
    }
    return f32(v) < t + delta;
}

// One invocation per pixel, workgroups of 256 pixels of a row = 8 output words, assembled in
// workgroup memory.
@compute @workgroup_size(256)
fn threshold(@builtin(workgroup_id) wid: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let i = lid.x;
    if (i < 8u) {
        atomicStore(&wg_bits[i], 0u);
    }
    workgroupBarrier();
    let x = wid.x * 256u + i;
    let y = wid.y;
    if (x < params[0] && y < params[1] && is_black(x, y)) {
        atomicOr(&wg_bits[i >> 5u], 0x80000000u >> (i & 31u));
    }
    workgroupBarrier();
    let wpl = params[3];
    let word = wid.x * 8u + i;
    if (i < 8u && word < wpl && y < params[1]) {
        atomicStore(&out[y * wpl + word], atomicLoad(&wg_bits[i]));
    }
}
