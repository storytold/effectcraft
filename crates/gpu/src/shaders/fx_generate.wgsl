// GPU effects (generate family): see src/fx_generate.rs. Each entry point mirrors the CPU effect in
// effectcraft-effects operation for operation; parameter layouts are documented per entry.
//
// Hard edges (wipes) take per-column and per-row terms computed in f64 on the CPU and uploaded
// as (hi, lo) f32 pairs in `data`: near an edge the hi parts cancel exactly, so the edge sits
// where the CPU's f64 arithmetic puts it.

const GEN_DEG: f32 = 57.29577951308232;

// util::unpremul: (straight colour, alpha).
fn gen_unpremul(p: vec4<f32>) -> vec4<f32> {
    if (p.w > 1e-6) {
        return vec4<f32>(unpremul_rgb(p.xyz, p.w), p.w);
    }
    return vec4<f32>(0.0, 0.0, 0.0, max(p.w, 0.0));
}

// util::smoothstep.
fn gen_smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if (abs(e1 - e0) < 1e-9) {
        return select(1.0, 0.0, x < e0);
    }
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// generate::gen_blend: mode = index into BlendMode::ALL, 255 = None (replace).
fn gen_blend(o: vec4<f32>, g: vec4<f32>, mode: u32) -> vec4<f32> {
    if (mode == 255u) {
        return g;
    }
    return blend_pixel(mode, o, g, 0.5);
}

// generate::gen_alpha: with None (mode 255) the generated alpha `a` is scaled by the layer's
// alpha, so the pattern stays inside the layer and its masks; other modes keep `a`.
fn gen_alpha(a: f32, layer_a: f32, mode: u32) -> f32 {
    return select(a, a * layer_a, mode == 255u);
}

// A (hi, lo) pair from `data`.
fn gen_hl(i: u32) -> vec2<f32> {
    return vec2<f32>(data[i], data[i + 1u]);
}

// (a + b) for (hi, lo) pairs whose hi parts cancel near zero.
fn gen_sum(a: vec2<f32>, b: vec2<f32>) -> f32 {
    return (a.x + b.x) + (a.y + b.y);
}

// Standard normal CDF (Abramowitz & Stegun 7.1.26 erf; effects::misc::norm_cdf).
fn gen_norm_cdf(z: f32) -> f32 {
    let x = abs(z) * 0.70710678;
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let poly = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let erf = 1.0 - poly * exp(-x * x);
    return select(0.5 * (1.0 - erf), 0.5 * (1.0 + erf), z >= 0.0);
}

// ---------------------------------------------------------------- Radial Blur (raster::radial_blur)

// u[0] = (zoom, samples); f[0] = (cx, cy); data = per sample (sin, cos) (spin) or k (zoom).
@compute @workgroup_size(16, 16)
fn gen_radial_blur(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let zoom = P.u[0].x != 0u;
    let n = P.u[0].y;
    let c = P.f[0].xy;
    let v = vec2<f32>(f32(p.x) + 0.5 - c.x, f32(p.y) + 0.5 - c.y);
    var acc = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        var s: vec2<f32>;
        if (zoom) {
            let k = data[i];
            s = vec2<f32>(c.x + v.x * k, c.y + v.y * k);
        } else {
            let sn = data[2u * i];
            let cs = data[2u * i + 1u];
            s = vec2<f32>(c.x + v.x * cs - v.y * sn, c.y + v.x * sn + v.y * cs);
        }
        // Edge samples repeat (raster::radial_blur).
        let hi = vec2<f32>(f32(dims.x), f32(dims.y)) - vec2<f32>(0.5);
        let sc = clamp(s, vec2<f32>(0.5), max(hi, vec2<f32>(0.5)));
        acc += sample_bilinear(src, sc.x, sc.y);
    }
    textureStore(out, p, acc / f32(n));
}

// ---------------------------------------------------------------- CC Radial Fast Blur

// u[0].x = zoom mode (0 standard, 1 brightest, 2 darkest); f[0] = (cx, cy, s).
@compute @workgroup_size(16, 16)
fn gen_ccradialfast(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let mode = P.u[0].x;
    let c = P.f[0].xy;
    let s = P.f[0].z;
    let d = vec2<f32>(f32(p.x) + 0.5 - c.x, f32(p.y) + 0.5 - c.y);
    let len = sqrt(d.x * d.x + d.y * d.y) * s;
    let n = clamp(u32(ceil(len)), 2u, 64u);
    var acc = vec4<f32>(0.0);
    if (mode == 1u) {
        acc = vec4<f32>(-3.0e38);
    } else if (mode == 2u) {
        acc = vec4<f32>(3.0e38);
    }
    for (var i = 0u; i < n; i++) {
        let k = 1.0 - s * f32(i) / f32(n - 1u);
        let q = sample_bilinear(src, c.x + d.x * k, c.y + d.y * k);
        if (mode == 1u) {
            acc = max(acc, q);
        } else if (mode == 2u) {
            acc = min(acc, q);
        } else {
            acc += q / f32(n);
        }
    }
    let a = acc.w;
    textureStore(out, p, vec4<f32>(max(min(acc.xyz, vec3<f32>(a)), vec3<f32>(0.0)), clamp(a, 0.0, 1.0)));
}

// ---------------------------------------------------------------- Camera Lens Blur

// Linear working space and highlight boost before the blur.
// u[0] = (linear, boost); f[0] = (threshold, boost, saturation).
@compute @workgroup_size(16, 16)
fn gen_lens_pre(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    var px = textureLoad(src, p, 0);
    if (P.u[0].x != 0u) {
        let u = gen_unpremul(px);
        px = vec4<f32>(srgb_to_linear(u.x) * u.w, srgb_to_linear(u.y) * u.w, srgb_to_linear(u.z) * u.w, u.w);
    }
    if (P.u[0].y != 0u) {
        let u = gen_unpremul(px);
        let c = u.xyz;
        let a = u.w;
        if (a > 0.0 && luminance(c) >= P.f[0].x) {
            let boost = P.f[0].y;
            let sat = P.f[0].z;
            let m = max(max(c.x, c.y), c.z);
            let tinted = c + (m - c) * (1.0 - sat);
            px = vec4<f32>((c + tinted * (boost - 1.0)) * a, px.w);
        }
    }
    textureStore(out, p, px);
}

// Per-row prefix sums: out(x + 1, y) = sum of src(0..=x, y), out(0, y) = 0. One thread per row.
@compute @workgroup_size(64, 1)
fn gen_row_prefix(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = vec2<i32>(textureDimensions(src));
    let y = i32(gid.x);
    if (y >= dims.y) {
        return;
    }
    var acc = vec4<f32>(0.0);
    textureStore(out, vec2<i32>(0, y), acc);
    for (var x = 0; x < dims.x; x++) {
        acc += textureLoad(src, vec2<i32>(x, y), 0);
        textureStore(out, vec2<i32>(x + 1, y), acc);
    }
}

// The iris sum. data = spans (dy, left, right); aux = row prefix sums (when u[0].w).
// u[0] = (spans, repeat, linear, prefix); f[0].x = 1 / pixel count.
@compute @workgroup_size(16, 16)
fn gen_lens_blur(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let n = P.u[0].x;
    let repeat = P.u[0].y != 0u;
    let prefix = P.u[0].w != 0u;
    let w = dims.x;
    let h = dims.y;
    var acc = vec4<f32>(0.0);
    for (var s = 0u; s < n; s++) {
        var yy = p.y + i32(data[3u * s]);
        if (yy < 0 || yy >= h) {
            if (!repeat) {
                continue;
            }
            yy = clamp(yy, 0, h - 1);
        }
        var a = p.x + i32(data[3u * s + 1u]);
        var bnd = p.x + i32(data[3u * s + 2u]);
        if (!prefix) {
            for (var i = a; i <= bnd; i++) {
                if (repeat) {
                    acc += textureLoad(src, vec2<i32>(clamp(i, 0, w - 1), yy), 0);
                } else if (i >= 0 && i < w) {
                    acc += textureLoad(src, vec2<i32>(i, yy), 0);
                }
            }
            continue;
        }
        if (repeat) {
            if (a < 0) {
                let k = min(-a, bnd - a + 1);
                acc += textureLoad(src, vec2<i32>(0, yy), 0) * f32(k);
                a = 0;
            }
            if (bnd >= w) {
                let k = min(bnd - (w - 1), bnd - a + 1);
                acc += textureLoad(src, vec2<i32>(w - 1, yy), 0) * f32(k);
                bnd = w - 1;
            }
        } else {
            a = max(a, 0);
            bnd = min(bnd, w - 1);
        }
        if (a <= bnd) {
            acc += textureLoad(aux, vec2<i32>(bnd + 1, yy), 0) - textureLoad(aux, vec2<i32>(a, yy), 0);
        }
    }
    var px = acc * P.f[0].x;
    px.w = clamp(px.w, 0.0, 1.0);
    if (P.u[0].z != 0u) {
        let u = gen_unpremul(px);
        px = vec4<f32>(linear_to_srgb(max(u.x, 0.0)) * u.w, linear_to_srgb(max(u.y, 0.0)) * u.w, linear_to_srgb(max(u.z, 0.0)) * u.w, u.w);
    }
    textureStore(out, p, px);
}

// ---------------------------------------------------------------- wipes

// Linear Wipe. data = per column ((x + 0.5)·dx − edge) (hi, lo), then per row ((y + 0.5)·dy)
// (hi, lo); u[0] = (row table offset, mode); f[0].x = ramp width (the legacy feather, 1 = pixel
// coverage). Mode 0 multiplies the layer by the ramp, 1 writes the ramp itself (the hard matte
// Feather blurs), 2 multiplies the layer by aux's alpha (the blurred matte).
@compute @workgroup_size(16, 16)
fn gen_linear_wipe(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    if (P.u[0].y == 2u) {
        let m = clamp(textureLoad(aux, p, 0).w, 0.0, 1.0);
        textureStore(out, p, textureLoad(src, p, 0) * m);
        return;
    }
    let d = gen_sum(gen_hl(2u * u32(p.x)), gen_hl(P.u[0].x + 2u * u32(p.y)));
    let k = clamp(d / P.f[0].x + 0.5, 0.0, 1.0);
    if (P.u[0].y == 1u) {
        textureStore(out, p, vec4<f32>(k));
        return;
    }
    textureStore(out, p, textureLoad(src, p, 0) * k);
}

// Venetian Blinds (effects::venetian_cover). Per column (4 floats): cx, (cx − w) as (hi, lo),
// with cx = ((x + 0.5 − ox)·dx) mod w; per row (2 floats): ((y + 0.5 − oy)·dy) mod w.
// u[0] = (row table offset, Gaussian terms per side, 0 = hard edge); f[0] = (w, band, σ).
@compute @workgroup_size(16, 16)
fn gen_venetian(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let col = 4u * u32(p.x);
    let row = gen_hl(P.u[0].x + 2u * u32(p.y));
    // (d mod w) wraps once the column and row terms reach w.
    var d = gen_sum(gen_hl(col), row);
    if (gen_sum(gen_hl(col + 2u), row) >= 0.0) {
        d = gen_sum(gen_hl(col + 2u), row);
    }
    let w = P.f[0].x;
    let band = P.f[0].y;
    let sigma = P.f[0].z;
    let n = i32(P.u[0].y);
    var t = 0.0;
    if (n == 0) {
        t = select(0.0, 1.0, d < band);
    } else {
        for (var k = -n; k <= n; k++) {
            let u = d + f32(k) * w;
            t += gen_norm_cdf(u / sigma) - gen_norm_cdf((u - band) / sigma);
        }
    }
    let cover = clamp(t, 0.0, 1.0);
    textureStore(out, p, textureLoad(src, p, 0) * (1.0 - cover));
}

// Radial Wipe (effects::misc::radial_wipe_alpha). u[0] = (fully wiped, hard edge);
// f[0] = (centre x, centre y, σ, first ray in degrees); f[1] = (sin, cos) of both rays;
// f[2].x = span in degrees.
@compute @workgroup_size(16, 16)
fn gen_radial_wipe(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    var k = 0.0;
    if (P.u[0].x == 0u) {
        let ux = f32(p.x) + 0.5 - P.f[0].x;
        let uy = f32(p.y) + 0.5 - P.f[0].y;
        var a = atan2(ux, -uy) * GEN_DEG - P.f[0].w;
        a = a - 360.0 * floor(a / 360.0);
        let wiped = a < P.f[2].x;
        let d = min(gen_ray_dist(ux, uy, P.f[1].x, P.f[1].y), gen_ray_dist(ux, uy, P.f[1].z, P.f[1].w));
        if (P.u[0].y != 0u) {
            k = select(1.0, 0.0, wiped);
        } else {
            k = gen_norm_cdf(select(d, -d, wiped) / P.f[0].z);
        }
    }
    textureStore(out, p, textureLoad(src, p, 0) * k);
}

// Distance from (ux, uy) to the ray from the centre in direction (s, −c) (y down).
fn gen_ray_dist(ux: f32, uy: f32, s: f32, c: f32) -> f32 {
    if (ux * s - uy * c > 0.0) {
        return abs(ux * c + uy * s);
    }
    return length(vec2<f32>(ux, uy));
}

// Gradient Wipe: aux = the placed gradient layer. u[0].x = invert; f[0] = (done, softness).
@compute @workgroup_size(16, 16)
fn gen_gradient_wipe(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let done = P.f[0].x;
    let soft = P.f[0].y;
    let g = gen_unpremul(textureLoad(aux, p, 0));
    var t = clamp(luminance(g.xyz), 0.0, 1.0);
    if (P.u[0].x != 0u) {
        t = 1.0 - t;
    }
    var k = 0.0;
    if (done >= 1.0) {
        k = 0.0;
    } else if (soft > 0.0) {
        k = clamp((t - (done * (1.0 + soft) - soft)) / soft, 0.0, 1.0);
    } else if (t >= done) {
        k = 1.0;
    }
    textureStore(out, p, textureLoad(src, p, 0) * k);
}

// ---------------------------------------------------------------- Cell Pattern (generate2)

// generate2::Cell: squared distances to the two nearest cell points, Pillow's borders and Tubular's
// distance; the cell's random number and its point.
struct GenCell {
    near: vec2<f32>,
    borders: f32,
    tube: f32,
    id: f32,
    at: vec2<f32>,
}

fn gen_cell_at(u: f32, v: f32, pattern: u32, disperse: f32, evo: f32, seed: u32) -> GenCell {
    let tile = P.u[1].x != 0u;
    let nx = i32(P.u[1].y);
    let ny = i32(P.u[1].z);
    let cx = i32(floor(u));
    let cy = i32(floor(v));
    let here = vec2<f32>(u, v);
    var points: array<vec2<f32>, 9>;
    var c = GenCell(vec2<f32>(3.0e38), 0.0, 3.0e38, 0.0, vec2<f32>(0.0));
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let gx = cx + i;
            let gy = cy + j;
            var tx = gx;
            var ty = gy;
            if (tile) {
                tx = imod(gx, nx);
                ty = imod(gy, ny);
            }
            let hx = bitcast<u32>(tx);
            let hy = bitcast<u32>(ty);
            let h1 = hash_noise(hx, hy, seed);
            let h2 = hash_noise(hx, hy, seed + 1u);
            let h3 = hash_noise(hx, hy, seed + 2u);
            let ang = 6.283185307179586 * (h3 + evo);
            let q = vec2<f32>(
                f32(gx) + 0.5 + (0.7 * (h1 - 0.5) + 0.15 * cos(ang)) * disperse,
                f32(gy) + 0.5 + (0.7 * (h2 - 0.5) + 0.15 * sin(ang)) * disperse,
            );
            let d = dot(q - here, q - here);
            points[(j + 1) * 3 + i + 1] = q;
            if (d < c.near.x) {
                c.near = vec2<f32>(d, c.near.x);
                c.id = hash_noise(hx, hy, seed + 3u);
                c.at = q;
            } else if (d < c.near.y) {
                c.near.y = d;
            }
        }
    }
    if (pattern == 5u) {
        c.borders = -1.0;
        for (var i = 0; i < 9; i++) {
            let d = dot(points[i] - here, points[i] - here);
            c.borders += pow(max(1.0 - (d - c.near.x), 0.0), 10.0);
        }
    }
    if (pattern == 8u) {
        c.tube = c.near.x;
        for (var i = 0; i < 9; i++) {
            for (var j = i + 1; j < 9; j++) {
                let along = points[j] - points[i];
                let len = dot(along, along);
                if (len < 1.0) {
                    let q = points[i] + along * clamp(dot(here - points[i], along) / max(len, 1e-9), 0.0, 1.0) - here;
                    c.tube = min(c.tube, dot(q, q));
                }
            }
        }
    }
    return c;
}

fn gen_cell_value(pattern: u32, c: GenCell, evo: f32, contrast: f32) -> f32 {
    let k = 0.75 * contrast;
    let border = c.near.y - c.near.x;
    let waves = abs(2.0 * fract(vec2<f32>(c.id, fract(c.id * 57.31)) + evo) - 1.0);
    let shade = mix(waves.x, waves.y, fract(c.id * 911.7));
    switch pattern {
        case 0u: { return 1.0 - k * c.near.x; }
        case 1u: { return k * border; }
        case 2u: { return shade; }
        case 3u, 4u: { return c.id; }
        case 5u: { return 1.0 - k * c.borders; }
        case 6u: { return 0.5 + 0.75 * contrast * border * (shade - 0.5); }
        default: { return 1.0 - 2.0 * k * c.tube; }
    }
}

fn gen_overflow(v: f32, mode: u32, base: f32) -> f32 {
    if (mode == 1u) {
        let d = v - base;
        return base + d / (1.0 + abs(d) * select(1.0, 2.0, base == 0.5));
    }
    if (mode == 2u) {
        let t = v - 2.0 * floor(v * 0.5);
        return select(t, 2.0 - t, t > 1.0);
    }
    return clamp(v, 0.0, 1.0);
}

// u[0] = (pattern kind, overflow, invert, seed); u[1] = (tile, columns, rows);
// f[0] = (contrast, disperse, size, evolution mod 1); f[1] = (0.5 − offset x, 0.5 − offset y).
@compute @workgroup_size(16, 16)
fn gen_cell_pattern(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let size = P.f[0].z;
    let u = (f32(p.x) + P.f[1].x) / size;
    let v = (f32(p.y) + P.f[1].y) / size;
    let cell = gen_cell_at(u, v, P.u[0].x, P.f[0].y, P.f[0].w, P.u[0].w);
    if (P.u[0].x == 4u) {
        let at = floor(cell.at * size - vec2<f32>(P.f[1].x, P.f[1].y) + 0.5);
        var c = textureLoad(src, vec2<i32>(clamp(at, vec2<f32>(0.0), vec2<f32>(dims - 1))), 0);
        if (P.u[0].z != 0u) {
            c = vec4<f32>(c.a - c.rgb, c.a);
        }
        textureStore(out, p, c);
        return;
    }
    let kind = P.u[0].x;
    let base = select(select(0.0, 0.5, kind == 6u), 1.0, kind == 0u || kind == 5u || kind == 8u);
    var val = gen_overflow(gen_cell_value(kind, cell, P.f[0].w, P.f[0].x), P.u[0].y, base);
    if (P.u[0].z != 0u) {
        val = 1.0 - val;
    }
    textureStore(out, p, vec4<f32>(val, val, val, 1.0));
}

// ---------------------------------------------------------------- Checkerboard / Grid / 4-Color

// Signed distance (in feather units) to the nearest cell edge, positive in even cells.
fn gen_axis(q: f32, size: f32, f: f32) -> f32 {
    let u = q / size;
    let fl = floor(u);
    let fr = u - fl;
    let d = min(fr, 1.0 - fr) * size;
    let n = i32(fl);
    let s = select(-1.0, 1.0, imod(n, 2) == 0);
    return s * min(d / (f * 0.5), 1.0);
}

// u[0].x = mode; f[0] = (0.5 − anchor x, 0.5 − anchor y, cell w, cell h);
// f[1] = (feather w, feather h, opacity); f[2] = colour.
@compute @workgroup_size(16, 16)
fn gen_checker(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let sx = gen_axis(f32(p.x) + P.f[0].x, P.f[0].z, P.f[1].x);
    let sy = gen_axis(f32(p.y) + P.f[0].y, P.f[0].w, P.f[1].y);
    let o = textureLoad(src, p, 0);
    let a = gen_alpha(clamp(0.5 + 0.5 * sx * sy, 0.0, 1.0) * P.f[1].z, o.w, P.u[0].x);
    let c = P.f[2].xyz;
    textureStore(out, p, gen_blend(o, vec4<f32>(c * a, a), P.u[0].x));
}

// f32::rem_euclid.
fn gen_rem(x: f32, m: f32) -> f32 {
    let r = x - m * trunc(x / m);
    return select(r, r + m, r < 0.0);
}

// u[0] = (mode, invert); f[0] = (0.5 − anchor x, 0.5 − anchor y, cell w, cell h);
// f[1] = (feather w, feather h, opacity, border); f[2] = colour.
@compute @workgroup_size(16, 16)
fn gen_grid(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let w = P.f[0].z;
    let h = P.f[0].w;
    let border = P.f[1].w;
    let gx = gen_rem(f32(p.x) + P.f[0].x, w);
    let gy = gen_rem(f32(p.y) + P.f[0].y, h);
    let dx = min(gx, w - gx);
    let dy = min(gy, h - gy);
    let cx = clamp((border / 2.0 - dx) / P.f[1].x + 0.5, 0.0, 1.0);
    let cy = clamp((border / 2.0 - dy) / P.f[1].y + 0.5, 0.0, 1.0);
    var cov = 0.0;
    if (border > 0.0) {
        cov = max(cx, cy);
    }
    if (P.u[0].y != 0u) {
        cov = 1.0 - cov;
    }
    let o = textureLoad(src, p, 0);
    let a = gen_alpha(cov * P.f[1].z, o.w, P.u[0].x);
    textureStore(out, p, gen_blend(o, vec4<f32>(P.f[2].xyz * a, a), P.u[0].x));
}

// u[0] = (mode, seed); f[0..4] = points (x, y); f[4..8] = colours;
// f[8] = (blend · 100, jitter, opacity).
@compute @workgroup_size(16, 16)
fn gen_fourcolor(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let bl = P.f[8].x;
    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var i = 0; i < 4; i++) {
        let q = P.f[i].xy;
        let dx = f32(p.x) + 0.5 - q.x;
        let dy = f32(p.y) + 0.5 - q.y;
        let d2 = dx * dx + dy * dy;
        let w = 1.0 / (d2 + bl);
        acc += P.f[4 + i].xyz * w;
        wsum += w;
    }
    var c = acc / wsum;
    let jitter = P.f[8].y;
    if (jitter > 0.0) {
        let n = (hash_noise(u32(p.x), u32(p.y), P.u[0].y) - 0.5) * jitter * (8.0 / 255.0);
        c += vec3<f32>(n);
    }
    let o = textureLoad(src, p, 0);
    // None keeps the layer's alpha, as the CPU path does (#1381).
    let op = gen_alpha(P.f[8].z, o.w, P.u[0].x);
    textureStore(out, p, gen_blend(o, vec4<f32>(c * op, op), P.u[0].x));
}

// ---------------------------------------------------------------- Noise / Add Grain

// Noise (misc::noise). u[0] = (frame seed, colour, clip, width); f[0].x = amount.
@compute @workgroup_size(16, 16)
fn gen_noise(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    var px = textureLoad(src, p, 0);
    let a = px.w;
    if (a <= 0.0) {
        textureStore(out, p, px);
        return;
    }
    let seed = P.u[0].x;
    let w = P.u[0].w;
    let amt = P.f[0].x;
    let x = u32(p.x);
    let y = u32(p.y);
    var n = vec3<f32>((hash_noise(x, y, seed) - 0.5) * amt);
    if (P.u[0].y != 0u) {
        n.y = (hash_noise(x + w, y, seed) - 0.5) * amt;
        n.z = (hash_noise(x + 2u * w, y, seed) - 0.5) * amt;
    }
    if (P.u[0].z != 0u) {
        px = vec4<f32>(clamp(px.xyz + n * a, vec3<f32>(0.0), vec3<f32>(a)), a);
    } else {
        // Unclipped: values past black / white wrap around.
        let rgb = unpremul_rgb(px.xyz, a);
        px = vec4<f32>(fract_euclid(rgb.x + n.x) * a, fract_euclid(rgb.y + n.y) * a, fract_euclid(rgb.z + n.z) * a, a);
    }
    textureStore(out, p, px);
}

// Add Grain's noise planes (GrainLook::planes before Softness): rgb = per-channel zero-mean
// value noise. u[0] = (mono, seed, salt); f[0].xyz = x divisors (size · aspect), f[0].w = frame;
// f[1].xyz = y divisors (size).
@compute @workgroup_size(16, 16)
fn gen_grain_planes(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let x = f32(p.x);
    let y = f32(p.y);
    let frame = P.f[0].w;
    let seed = P.u[0].y;
    let salt = P.u[0].z;
    let n0 = value_noise(x / P.f[0].x, y / P.f[1].x, frame, seed) - 0.5;
    var g = vec3<f32>(n0);
    if (P.u[0].x == 0u) {
        g.y = value_noise(x / P.f[0].y, y / P.f[1].y, frame, seed + salt) - 0.5;
        g.z = value_noise(x / P.f[0].z, y / P.f[1].z, frame, seed + 2u * salt) - 0.5;
    }
    textureStore(out, p, vec4<f32>(g, 0.0));
}

// GrainLook::blend.
fn gen_grain_blend(mode: u32, c: f32, n: f32) -> f32 {
    var v: f32;
    switch mode {
        case 1u: { v = c * (1.0 + n); }
        case 2u: { v = c + n; }
        case 3u: { v = 1.0 - (1.0 - c) * (1.0 - abs(n)); }
        case 4u: { v = c + n * 4.0 * c * (1.0 - c); }
        default: { v = c + n * (1.0 - 0.5 * c); }
    }
    return max(v, 0.0);
}

// Add Grain applied: aux = noise planes. u[0] = (mono, mode, tint); f[0] = (amp, saturation,
// midpoint); f[1].xyz = tint factors; f[2].xyz = channel intensities; f[3].xyz = tone weights.
@compute @workgroup_size(16, 16)
fn gen_grain_apply(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let px = textureLoad(src, p, 0);
    let u = gen_unpremul(px);
    let a = u.w;
    if (a <= 0.0) {
        textureStore(out, p, px);
        return;
    }
    let c = u.xyz;
    var g = textureLoad(aux, p, 0).xyz;
    if (P.u[0].x != 0u) {
        g = vec3<f32>(g.x);
    } else {
        let gm = (g.x + g.y + g.z) / 3.0;
        g = gm + (g - gm) * P.f[0].y;
    }
    if (P.u[0].z != 0u) {
        g = g * P.f[1].xyz;
    }
    let mid = P.f[0].z;
    let l = clamp(luminance(c), 0.0, 1.0);
    let s = 1.0 - gen_smoothstep(0.0, mid, l);
    let hi = gen_smoothstep(mid, 1.0, l);
    let tones = P.f[3].xyz;
    let weight = tones.x * s + tones.y * (1.0 - s - hi) + tones.z * hi;
    let amp = P.f[0].x;
    let ci = P.f[2].xyz;
    let mode = P.u[0].y;
    let o = vec3<f32>(
        gen_grain_blend(mode, c.x, g.x * amp * ci.x * weight),
        gen_grain_blend(mode, c.y, g.y * amp * ci.y * weight),
        gen_grain_blend(mode, c.z, g.z * amp * ci.z * weight),
    );
    textureStore(out, p, vec4<f32>(o * a, a));
}
