// Illumination normalization: renders the background polynomial surface (Legendre basis in
// normalized coordinates, as scantailor_imageproc::polynomial::PolynomialSurface) and applies
// RaiseAboveBackground to every pixel, fused in one pass.

@group(0) @binding(0) var<storage, read> params: array<u32>;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<u32>;

// params: 0 w, 1 h, 2 stride (words), 3 hor_degree (<= 8), 4 vert_degree (<= 5),
//         5.. coefficients (f32 bits), row-major (vert_degree + 1) x (hor_degree + 1)

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = params[0];
    let h = params[1];
    let stride = params[2];
    if (gid.x >= stride || gid.y >= h) {
        return;
    }
    let hd = params[3];
    let vd = params[4];
    let y = gid.y;
    let ty = 2.0 * (f32(y) + 0.5) / f32(h) - 1.0;
    var py: array<f32, 6>;
    py[0] = 1.0;
    if (vd >= 1u) { py[1] = ty; }
    for (var n: u32 = 1u; n < vd; n = n + 1u) {
        py[n + 1u] = (f32(2u * n + 1u) * ty * py[n] - f32(n) * py[n - 1u]) / f32(n + 1u);
    }
    // Row coefficients r_i = sum_j c[j][i] * P_j(ty).
    var r: array<f32, 9>;
    for (var i: u32 = 0u; i <= hd; i = i + 1u) {
        var s: f32 = 0.0;
        for (var j: u32 = 0u; j <= vd; j = j + 1u) {
            s = s + bitcast<f32>(params[5u + j * (hd + 1u) + i]) * py[j];
        }
        r[i] = s;
    }
    let in_word = src[y * stride + gid.x];
    var out_word: u32 = 0u;
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let x = gid.x * 4u + k;
        let orig = (in_word >> (k * 8u)) & 0xffu;
        var res: u32 = orig;
        if (x < w) {
            let tx = 2.0 * (f32(x) + 0.5) / f32(w) - 1.0;
            var px: array<f32, 9>;
            px[0] = 1.0;
            if (hd >= 1u) { px[1] = tx; }
            for (var n: u32 = 1u; n < hd; n = n + 1u) {
                px[n + 1u] = (f32(2u * n + 1u) * tx * px[n] - f32(n) * px[n - 1u]) / f32(n + 1u);
            }
            var bg: f32 = 0.0;
            for (var i: u32 = 0u; i <= hd; i = i + 1u) {
                bg = bg + r[i] * px[i];
            }
            let b = u32(clamp(floor(bg + 0.5), 0.0, 255.0));
            if (i32(b) - i32(orig) < 1) {
                res = 255u;
            } else {
                res = (orig * 255u + b / 2u) / b;
            }
        }
        out_word = out_word | ((res & 0xffu) << (k * 8u));
    }
    dst[y * stride + gid.x] = out_word;
}
