// Native GPU compute shaders for background segmentation (MediaPipe Selfie
// Segmenter Landscape) and real-time background blur composition.
//
// Group 0 for neural-network ops:
//   binding 0: weights (f32, read-only)
//   binding 1: arena   (f32, read_write, static liveness-allocated offsets)
//   binding 2: op      (OpParams uniform, dynamic offset per layer)

struct OpParams {
    in0_off: u32,
    in1_off: u32,
    out_off: u32,
    w_off: u32,
    b_off: u32,
    in_h: u32,
    in_w: u32,
    in_c: u32,
    out_h: u32,
    out_w: u32,
    out_c: u32,
    kh: u32,
    kw: u32,
    sh: u32,
    sw: u32,
    // packed: bit 0 = pad_same, bits 1..3 = act (0=none, 1=relu, 2=hard_swish, 3=sigmoid)
    flags: u32,
};

@group(0) @binding(0) var<storage, read> weights: array<f32>;
@group(0) @binding(1) var<storage, read_write> arena: array<f32>;
@group(0) @binding(2) var<uniform> op: OpParams;

fn apply_act(v: f32, act: u32) -> f32 {
    if (act == 1u) {
        return max(v, 0.0);
    } else if (act == 2u) {
        return v * clamp(v + 3.0, 0.0, 6.0) * (1.0 / 6.0);
    } else if (act == 3u) {
        return 1.0 / (1.0 + exp(-v));
    }
    return v;
}

fn same_pad_start(in_dim: u32, out_dim: u32, k: u32, s: u32) -> i32 {
    let needed = i32((out_dim - 1u) * s + k) - i32(in_dim);
    return max(needed, 0) / 2;
}

@compute @workgroup_size(64)
fn nn_conv2d(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    let oc = idx % op.out_c;
    let tmp = idx / op.out_c;
    let ox = tmp % op.out_w;
    let oy = tmp / op.out_w;

    var acc = weights[op.b_off + oc];
    let in_c = op.in_c;

    if (op.kh == 1u && op.kw == 1u && op.sh == 1u && op.sw == 1u) {
        let in_base = op.in0_off + (oy * op.in_w + ox) * in_c;
        let w_base = op.w_off + oc * in_c;
        for (var ic = 0u; ic < in_c; ic = ic + 1u) {
            acc = fma(arena[in_base + ic], weights[w_base + ic], acc);
        }
    } else {
        let pad_same = (op.flags & 1u) != 0u;
        let pad_t = select(0, same_pad_start(op.in_h, op.out_h, op.kh, op.sh), pad_same);
        let pad_l = select(0, same_pad_start(op.in_w, op.out_w, op.kw, op.sw), pad_same);
        let in_h_i = i32(op.in_h);
        let in_w_i = i32(op.in_w);
        let w_oc_base = op.w_off + oc * op.kh * op.kw * in_c;

        for (var ky = 0u; ky < op.kh; ky = ky + 1u) {
            let iy = i32(oy * op.sh + ky) - pad_t;
            if (iy < 0 || iy >= in_h_i) {
                continue;
            }
            for (var kx = 0u; kx < op.kw; kx = kx + 1u) {
                let ix = i32(ox * op.sw + kx) - pad_l;
                if (ix < 0 || ix >= in_w_i) {
                    continue;
                }
                let in_base = op.in0_off + (u32(iy) * op.in_w + u32(ix)) * in_c;
                let w_base = w_oc_base + (ky * op.kw + kx) * in_c;
                for (var ic = 0u; ic < in_c; ic = ic + 1u) {
                    acc = fma(arena[in_base + ic], weights[w_base + ic], acc);
                }
            }
        }
    }

    let act = (op.flags >> 1u) & 3u;
    arena[op.out_off + idx] = apply_act(acc, act);
}

@compute @workgroup_size(64)
fn nn_depthwise_conv2d(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    let c = idx % op.out_c;
    let tmp = idx / op.out_c;
    let ox = tmp % op.out_w;
    let oy = tmp / op.out_w;

    let pad_same = (op.flags & 1u) != 0u;
    let pad_t = select(0, same_pad_start(op.in_h, op.out_h, op.kh, op.sh), pad_same);
    let pad_l = select(0, same_pad_start(op.in_w, op.out_w, op.kw, op.sw), pad_same);
    let in_h_i = i32(op.in_h);
    let in_w_i = i32(op.in_w);

    var acc = weights[op.b_off + c];
    for (var ky = 0u; ky < op.kh; ky = ky + 1u) {
        let iy = i32(oy * op.sh + ky) - pad_t;
        if (iy < 0 || iy >= in_h_i) {
            continue;
        }
        for (var kx = 0u; kx < op.kw; kx = kx + 1u) {
            let ix = i32(ox * op.sw + kx) - pad_l;
            if (ix < 0 || ix >= in_w_i) {
                continue;
            }
            let in_idx = op.in0_off + (u32(iy) * op.in_w + u32(ix)) * op.in_c + c;
            let w_idx = op.w_off + (ky * op.kw + kx) * op.out_c + c;
            acc = fma(arena[in_idx], weights[w_idx], acc);
        }
    }

    let act = (op.flags >> 1u) & 3u;
    arena[op.out_off + idx] = apply_act(acc, act);
}

@compute @workgroup_size(64)
fn nn_global_avg_pool(@builtin(global_invocation_id) gid: vec3<u32>) {
    let c = gid.x;
    if (c >= op.out_c) {
        return;
    }
    let hw = op.in_h * op.in_w;
    var sum = 0.0;
    for (var i = 0u; i < hw; i = i + 1u) {
        sum = sum + arena[op.in0_off + i * op.in_c + c];
    }
    arena[op.out_off + c] = sum / f32(hw);
}

@compute @workgroup_size(64)
fn nn_mul_channel(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    let c = idx % op.out_c;
    arena[op.out_off + idx] = arena[op.in0_off + idx] * arena[op.in1_off + c];
}

@compute @workgroup_size(64)
fn nn_add(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    arena[op.out_off + idx] = arena[op.in0_off + idx] + arena[op.in1_off + idx];
}

@compute @workgroup_size(64)
fn nn_resize_bilinear(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    let c = idx % op.out_c;
    let tmp = idx / op.out_c;
    let ox = tmp % op.out_w;
    let oy = tmp / op.out_w;

    let src_y = (f32(oy) + 0.5) * (f32(op.in_h) / f32(op.out_h)) - 0.5;
    let src_x = (f32(ox) + 0.5) * (f32(op.in_w) / f32(op.out_w)) - 0.5;
    let fy = floor(src_y);
    let fx = floor(src_x);
    let wy = src_y - fy;
    let wx = src_x - fx;

    let max_y = i32(op.in_h) - 1;
    let max_x = i32(op.in_w) - 1;
    let y0 = u32(clamp(i32(fy), 0, max_y));
    let y1 = u32(clamp(i32(fy) + 1, 0, max_y));
    let x0 = u32(clamp(i32(fx), 0, max_x));
    let x1 = u32(clamp(i32(fx) + 1, 0, max_x));

    let v00 = arena[op.in0_off + (y0 * op.in_w + x0) * op.in_c + c];
    let v01 = arena[op.in0_off + (y0 * op.in_w + x1) * op.in_c + c];
    let v10 = arena[op.in0_off + (y1 * op.in_w + x0) * op.in_c + c];
    let v11 = arena[op.in0_off + (y1 * op.in_w + x1) * op.in_c + c];

    let top = mix(v00, v01, wx);
    let bot = mix(v10, v11, wx);
    arena[op.out_off + idx] = mix(top, bot, wy);
}

@compute @workgroup_size(64)
fn nn_conv_transpose2x2(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    let oc = idx % op.out_c;
    let tmp = idx / op.out_c;
    let ox = tmp % op.out_w;
    let oy = tmp / op.out_w;

    let iy = oy >> 1u;
    let ix = ox >> 1u;
    let ky = oy & 1u;
    let kx = ox & 1u;

    let in_base = op.in0_off + (iy * op.in_w + ix) * op.in_c;
    let w_base = op.w_off + ((oc * 2u + ky) * 2u + kx) * op.in_c;
    var acc = weights[op.b_off + oc];
    for (var ic = 0u; ic < op.in_c; ic = ic + 1u) {
        acc = fma(arena[in_base + ic], weights[w_base + ic], acc);
    }

    let act = (op.flags >> 1u) & 3u;
    arena[op.out_off + idx] = apply_act(acc, act);
}

@compute @workgroup_size(64)
fn nn_activation(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total = op.out_h * op.out_w * op.out_c;
    if (idx >= total) {
        return;
    }
    let act = (op.flags >> 1u) & 3u;
    arena[op.out_off + idx] = apply_act(arena[op.in0_off + idx], act);
}
