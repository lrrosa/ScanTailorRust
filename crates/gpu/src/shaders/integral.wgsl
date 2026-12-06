// Integral images of a gray image (sum and sum of squares) in u32 with wrapping arithmetic.
// Window sums computed from four corners are exact as long as the true window sum fits in
// 32 bits (always for sums; for squares when the window area is <= 66051 pixels).
//
// Entry point `rows`: one workgroup per image row, inclusive prefix sums along x. The row is
// scanned in tiles of 256 pixels: coalesced loads and stores, and a parallel prefix sum of
// each tile in workgroup memory.
// Entry point `cols`: one invocation per column, accumulates the row prefixes along y.

@group(0) @binding(0) var<storage, read> params: array<u32>;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> sum1: array<u32>;
@group(0) @binding(3) var<storage, read_write> sum2: array<u32>;

// params: 0 w, 1 h, 2 stride (words of the packed gray image)

const TILE: u32 = 256u;

var<workgroup> scan1: array<u32, 256>;
var<workgroup> scan2: array<u32, 256>;
var<workgroup> row_width: u32;

@compute @workgroup_size(256)
fn rows(@builtin(workgroup_id) wid: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    // Barriers need uniform control flow: the loop bound goes through workgroup memory.
    if (lid.x == 0u) {
        row_width = params[0];
    }
    let w = workgroupUniformLoad(&row_width);
    let h = params[1];
    let stride = params[2];
    let y = wid.x;
    let i = lid.x;
    var carry1: u32 = 0u;
    var carry2: u32 = 0u;
    let tiles = (w + TILE - 1u) / TILE;
    for (var t: u32 = 0u; t < tiles; t = t + 1u) {
        let x = t * TILE + i;
        let inside = y < h && x < w;
        var v: u32 = 0u;
        if (inside) {
            v = (src[y * stride + (x >> 2u)] >> ((x & 3u) * 8u)) & 0xffu;
        }
        // Everyone has read the carries of the previous tile.
        workgroupBarrier();
        scan1[i] = v;
        scan2[i] = v * v;
        for (var off: u32 = 1u; off < TILE; off = off << 1u) {
            workgroupBarrier();
            var a1: u32 = 0u;
            var a2: u32 = 0u;
            if (i >= off) {
                a1 = scan1[i - off];
                a2 = scan2[i - off];
            }
            workgroupBarrier();
            scan1[i] = scan1[i] + a1;
            scan2[i] = scan2[i] + a2;
        }
        workgroupBarrier();
        if (inside) {
            sum1[y * w + x] = carry1 + scan1[i];
            sum2[y * w + x] = carry2 + scan2[i];
        }
        carry1 = carry1 + scan1[TILE - 1u];
        carry2 = carry2 + scan2[TILE - 1u];
    }
}

@compute @workgroup_size(64)
fn cols(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = params[0];
    let h = params[1];
    let x = gid.x;
    if (x >= w) {
        return;
    }
    var s1: u32 = 0u;
    var s2: u32 = 0u;
    for (var y: u32 = 0u; y < h; y = y + 1u) {
        let i = y * w + x;
        s1 = s1 + sum1[i];
        s2 = s2 + sum2[i];
        sum1[i] = s1;
        sum2[i] = s2;
    }
}
