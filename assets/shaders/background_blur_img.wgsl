// Native GPU compute shaders for frame preprocess, temporal mask smoothing,
// separable downscaled Gaussian blur, and foreground/background composition.

struct ImgParams {
    frame_w: u32,
    frame_h: u32,
    blur_w: u32,
    blur_h: u32,
    mask_w: u32,
    mask_h: u32,
    nn_in_off: u32,
    nn_out_off: u32,
    // blur_radius in blur-buffer pixels (e.g. 4 for Standard, 7 for Strong)
    radius: u32,
    // 0 = first frame (no temporal blend), 1 = blend with previous mask
    has_prev: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<storage, read> src_rgba: array<u32>;
@group(0) @binding(1) var<storage, read_write> dst_rgba: array<u32>;
@group(0) @binding(2) var<storage, read_write> blur_a: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> blur_b: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> mask_curr: array<f32>;
@group(0) @binding(5) var<storage, read_write> mask_prev: array<f32>;
@group(0) @binding(6) var<storage, read_write> nn_arena: array<f32>;
@group(0) @binding(7) var<uniform> p: ImgParams;

fn unpack_rgb(packed: u32) -> vec3<f32> {
    let r = f32(packed & 255u) * (1.0 / 255.0);
    let g = f32((packed >> 8u) & 255u) * (1.0 / 255.0);
    let b = f32((packed >> 16u) & 255u) * (1.0 / 255.0);
    return vec3<f32>(r, g, b);
}

fn pack_rgba(rgb: vec3<f32>) -> u32 {
    let r = u32(clamp(rgb.x * 255.0 + 0.5, 0.0, 255.0));
    let g = u32(clamp(rgb.y * 255.0 + 0.5, 0.0, 255.0));
    let b = u32(clamp(rgb.z * 255.0 + 0.5, 0.0, 255.0));
    return r | (g << 8u) | (b << 16u) | (255u << 24u);
}

fn sample_src_bilinear(u: f32, v: f32) -> vec3<f32> {
    let x = u * f32(p.frame_w) - 0.5;
    let y = v * f32(p.frame_h) - 0.5;
    let fx = floor(x);
    let fy = floor(y);
    let wx = x - fx;
    let wy = y - fy;
    let mx = i32(p.frame_w) - 1;
    let my = i32(p.frame_h) - 1;
    let x0 = u32(clamp(i32(fx), 0, mx));
    let x1 = u32(clamp(i32(fx) + 1, 0, mx));
    let y0 = u32(clamp(i32(fy), 0, my));
    let y1 = u32(clamp(i32(fy) + 1, 0, my));

    let c00 = unpack_rgb(src_rgba[y0 * p.frame_w + x0]);
    let c01 = unpack_rgb(src_rgba[y0 * p.frame_w + x1]);
    let c10 = unpack_rgb(src_rgba[y1 * p.frame_w + x0]);
    let c11 = unpack_rgb(src_rgba[y1 * p.frame_w + x1]);
    return mix(mix(c00, c01, wx), mix(c10, c11, wx), wy);
}

// Bilinear resize from camera RGBA (640x480) to NN input NHWC RGB [0, 1] (144x256x3).
@compute @workgroup_size(64)
fn img_preprocess(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = p.mask_w * p.mask_h;
    if (idx >= total) {
        return;
    }
    let mx = idx % p.mask_w;
    let my = idx / p.mask_w;
    let u = (f32(mx) + 0.5) / f32(p.mask_w);
    let v = (f32(my) + 0.5) / f32(p.mask_h);
    let rgb = sample_src_bilinear(u, v);
    let base = p.nn_in_off + idx * 3u;
    nn_arena[base] = rgb.x;
    nn_arena[base + 1u] = rgb.y;
    nn_arena[base + 2u] = rgb.z;
}

// Spatial 3x3 smoothing + adaptive temporal EMA + clean soft-edge curve.
@compute @workgroup_size(64)
fn img_mask_refine(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = p.mask_w * p.mask_h;
    if (idx >= total) {
        return;
    }
    let mx = i32(idx % p.mask_w);
    let my = i32(idx / p.mask_w);
    let max_x = i32(p.mask_w) - 1;
    let max_y = i32(p.mask_h) - 1;

    // 3x3 binomial filter [1,2,1]x[1,2,1] / 16 to suppress checkerboard noise
    var sum = 0.0;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        let sy = u32(clamp(my + dy, 0, max_y));
        let wy = select(1.0, 2.0, dy == 0);
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let sx = u32(clamp(mx + dx, 0, max_x));
            let wx = select(1.0, 2.0, dx == 0);
            let s_idx = sy * p.mask_w + sx;
            let raw = nn_arena[p.nn_out_off + s_idx];
            sum = sum + raw * (wx * wy);
        }
    }
    var m = clamp(sum * (1.0 / 16.0), 0.0, 1.0);

    // Adaptive temporal smoothing: steady edges stay rock solid while fast hand/head motion responds quickly.
    if (p.has_prev != 0u) {
        let prev = mask_prev[idx];
        let diff = abs(m - prev);
        let alpha = clamp(0.35 + diff * 1.4, 0.35, 0.92);
        m = mix(prev, m, alpha);
    }
    mask_prev[idx] = m;

    // Crisp foreground/background separation with soft anti-aliased edge feathering.
    let refined = smoothstep(0.26, 0.74, m);
    mask_curr[idx] = refined;
}

// 4x4 box downsample from 640x480 to 160x120 for clean, alias-free bokeh blur.
@compute @workgroup_size(64)
fn img_downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = p.blur_w * p.blur_h;
    if (idx >= total) {
        return;
    }
    let bx = idx % p.blur_w;
    let by = idx / p.blur_w;
    let scale_x = p.frame_w / p.blur_w;
    let scale_y = p.frame_h / p.blur_h;
    let start_x = bx * scale_x;
    let start_y = by * scale_y;

    var acc = vec3<f32>(0.0);
    for (var dy = 0u; dy < scale_y; dy = dy + 1u) {
        let row = (start_y + dy) * p.frame_w;
        for (var dx = 0u; dx < scale_x; dx = dx + 1u) {
            acc = acc + unpack_rgb(src_rgba[row + start_x + dx]);
        }
    }
    let inv = 1.0 / f32(scale_x * scale_y);
    blur_a[idx] = vec4<f32>(acc * inv, 1.0);
}

// Separable Gaussian horizontal pass: blur_a -> blur_b
@compute @workgroup_size(64)
fn img_blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = p.blur_w * p.blur_h;
    if (idx >= total) {
        return;
    }
    let bx = i32(idx % p.blur_w);
    let by = idx / p.blur_w;
    let max_x = i32(p.blur_w) - 1;
    let r = i32(p.radius);
    let sigma = max(f32(r) * 0.45, 1.0);
    let inv_two_sigma2 = 1.0 / (2.0 * sigma * sigma);
    let row = by * p.blur_w;

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var dx = -r; dx <= r; dx = dx + 1) {
        let sx = u32(clamp(bx + dx, 0, max_x));
        let w = exp(-f32(dx * dx) * inv_two_sigma2);
        acc = acc + blur_a[row + sx].xyz * w;
        wsum = wsum + w;
    }
    blur_b[idx] = vec4<f32>(acc / wsum, 1.0);
}

// Separable Gaussian vertical pass: blur_b -> blur_a
@compute @workgroup_size(64)
fn img_blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = p.blur_w * p.blur_h;
    if (idx >= total) {
        return;
    }
    let bx = idx % p.blur_w;
    let by = i32(idx / p.blur_w);
    let max_y = i32(p.blur_h) - 1;
    let r = i32(p.radius);
    let sigma = max(f32(r) * 0.45, 1.0);
    let inv_two_sigma2 = 1.0 / (2.0 * sigma * sigma);

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var dy = -r; dy <= r; dy = dy + 1) {
        let sy = u32(clamp(by + dy, 0, max_y));
        let w = exp(-f32(dy * dy) * inv_two_sigma2);
        acc = acc + blur_b[sy * p.blur_w + bx].xyz * w;
        wsum = wsum + w;
    }
    blur_a[idx] = vec4<f32>(acc / wsum, 1.0);
}

fn sample_mask_bilinear(u: f32, v: f32) -> f32 {
    let x = u * f32(p.mask_w) - 0.5;
    let y = v * f32(p.mask_h) - 0.5;
    let fx = floor(x);
    let fy = floor(y);
    let wx = x - fx;
    let wy = y - fy;
    let mx = i32(p.mask_w) - 1;
    let my = i32(p.mask_h) - 1;
    let x0 = u32(clamp(i32(fx), 0, mx));
    let x1 = u32(clamp(i32(fx) + 1, 0, mx));
    let y0 = u32(clamp(i32(fy), 0, my));
    let y1 = u32(clamp(i32(fy) + 1, 0, my));

    let m00 = mask_curr[y0 * p.mask_w + x0];
    let m01 = mask_curr[y0 * p.mask_w + x1];
    let m10 = mask_curr[y1 * p.mask_w + x0];
    let m11 = mask_curr[y1 * p.mask_w + x1];
    return mix(mix(m00, m01, wx), mix(m10, m11, wx), wy);
}

fn sample_blur_bilinear(u: f32, v: f32) -> vec3<f32> {
    let x = u * f32(p.blur_w) - 0.5;
    let y = v * f32(p.blur_h) - 0.5;
    let fx = floor(x);
    let fy = floor(y);
    let wx = x - fx;
    let wy = y - fy;
    let mx = i32(p.blur_w) - 1;
    let my = i32(p.blur_h) - 1;
    let x0 = u32(clamp(i32(fx), 0, mx));
    let x1 = u32(clamp(i32(fx) + 1, 0, mx));
    let y0 = u32(clamp(i32(fy), 0, my));
    let y1 = u32(clamp(i32(fy) + 1, 0, my));

    let b00 = blur_a[y0 * p.blur_w + x0].xyz;
    let b01 = blur_a[y0 * p.blur_w + x1].xyz;
    let b10 = blur_a[y1 * p.blur_w + x0].xyz;
    let b11 = blur_a[y1 * p.blur_w + x1].xyz;
    return mix(mix(b00, b01, wx), mix(b10, b11, wx), wy);
}

// Final full-resolution composition: mix(blurred, sharp, mask)
@compute @workgroup_size(64)
fn img_composite(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = p.frame_w * p.frame_h;
    if (idx >= total) {
        return;
    }
    let px = idx % p.frame_w;
    let py = idx / p.frame_w;
    let u = (f32(px) + 0.5) / f32(p.frame_w);
    let v = (f32(py) + 0.5) / f32(p.frame_h);

    let sharp = unpack_rgb(src_rgba[idx]);
    let blurred = sample_blur_bilinear(u, v);
    let mask = sample_mask_bilinear(u, v);
    let out_rgb = mix(blurred, sharp, mask);
    dst_rgba[idx] = pack_rgba(out_rgb);
}
