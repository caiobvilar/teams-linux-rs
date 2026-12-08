//! Real-time camera background blur with hybrid NPU (OpenVINO via libloading),
//! native GPU (wgpu compute shaders), and CPU fallback.
//!
//! Model: Google MediaPipe Selfie Segmenter Landscape (144x256, Apache-2.0).
//! No frames, pixels or user data ever leave the local device.

use crate::i18n::tr;
use iced::wgpu;
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

pub const FRAME_WIDTH: u32 = crate::video::WIDTH;
pub const FRAME_HEIGHT: u32 = crate::video::HEIGHT;
pub const MASK_WIDTH: u32 = 256;
pub const MASK_HEIGHT: u32 = 144;
const BLUR_WIDTH: u32 = FRAME_WIDTH / 4;
const BLUR_HEIGHT: u32 = FRAME_HEIGHT / 4;

const SSEG_MODEL_BYTES: &[u8] = include_bytes!("../assets/models/selfie_segmenter_landscape.sseg");
const ONNX_MODEL_BYTES: &[u8] = include_bytes!("../assets/models/selfie_segmenter_landscape.onnx");
const WGSL_NN: &str = include_str!("../assets/shaders/background_blur_nn.wgsl");
const WGSL_IMG: &str = include_str!("../assets/shaders/background_blur_img.wgsl");

const MAGIC: &[u8; 8] = b"SSEG0001";

const OP_CONV2D: u8 = 1;
const OP_DEPTHWISE_CONV2D: u8 = 2;
const OP_GLOBAL_AVG_POOL: u8 = 3;
const OP_MUL_CHANNEL: u8 = 4;
const OP_ADD: u8 = 5;
const OP_RESIZE_BILINEAR: u8 = 6;
const OP_CONV_TRANSPOSE2X2: u8 = 7;
const OP_ACTIVATION: u8 = 8;

const ACT_RELU: u8 = 1;
const ACT_HARD_SWISH: u8 = 2;
const ACT_SIGMOID: u8 = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundBlur {
    Standard,
    Strong,
    #[default]
    #[serde(other)]
    Off,
}

impl BackgroundBlur {
    pub const ALL: [Self; 3] = [Self::Off, Self::Standard, Self::Strong];

    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => tr("Off"),
            Self::Standard => tr("Standard blur"),
            Self::Strong => tr("Strong blur"),
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => tr("Off"),
            Self::Standard => tr("Standard"),
            Self::Strong => tr("Strong"),
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Standard => 1,
            Self::Strong => 2,
        }
    }

    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Standard,
            2 => Self::Strong,
            _ => Self::Off,
        }
    }

    fn blur_radius(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Standard => 4,
            Self::Strong => 7,
        }
    }

    fn blur_passes(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Standard => 1,
            Self::Strong => 2,
        }
    }
}

impl std::fmt::Display for BackgroundBlur {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlurBackend {
    Npu,
    Gpu,
    Cpu,
}

impl BlurBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Npu => "NPU",
            Self::Gpu => "GPU",
            Self::Cpu => "CPU",
        }
    }

    pub fn trace_code(self) -> usize {
        match self {
            Self::Npu => 0,
            Self::Gpu => 1,
            Self::Cpu => 2,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Npu => 1,
            Self::Gpu => 2,
            Self::Cpu => 3,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Npu),
            2 => Some(Self::Gpu),
            3 => Some(Self::Cpu),
            _ => None,
        }
    }
}

#[derive(Default)]
struct BlurControlState {
    mode: AtomicU8,
    backend: AtomicU8,
}

/// Lock-free shared handle between the UI and camera capture workers so the
/// user can toggle or change blur intensity live without restarting the camera.
#[derive(Clone, Default)]
pub struct BlurControl(Arc<BlurControlState>);

impl BlurControl {
    pub fn new(mode: BackgroundBlur) -> Self {
        let control = Self::default();
        control.set_mode(mode);
        control
    }

    pub fn mode(&self) -> BackgroundBlur {
        BackgroundBlur::from_u8(self.0.mode.load(Ordering::Acquire))
    }

    pub fn set_mode(&self, mode: BackgroundBlur) {
        self.0.mode.store(mode.as_u8(), Ordering::Release);
    }

    pub fn active_backend(&self) -> Option<BlurBackend> {
        BlurBackend::from_u8(self.0.backend.load(Ordering::Acquire))
    }

    fn set_active_backend(&self, backend: Option<BlurBackend>) {
        self.0
            .backend
            .store(backend.map_or(0, BlurBackend::to_u8), Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Compact .sseg model loader & static liveness-based arena planner
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct TensorSpec {
    h: u32,
    w: u32,
    c: u32,
    offset: usize,
}

impl TensorSpec {
    fn len(self) -> usize {
        self.h as usize * self.w as usize * self.c as usize
    }
}

#[derive(Clone, Copy, Debug)]
struct OpSpec {
    kind: u8,
    act: u8,
    pad_same: u8,
    in0: usize,
    in1: usize,
    out: usize,
    kh: u32,
    kw: u32,
    sh: u32,
    sw: u32,
    w_off: usize,
    b_off: usize,
}

struct ModelGraph {
    input_idx: usize,
    output_idx: usize,
    tensors: Vec<TensorSpec>,
    ops: Vec<OpSpec>,
    weights: Vec<f32>,
    arena_len: usize,
}

impl ModelGraph {
    fn load_embedded() -> Result<Self, &'static str> {
        Self::parse(SSEG_MODEL_BYTES)
    }

    fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < 36 || &bytes[0..8] != MAGIC {
            return Err("Invalid segmentation model header.");
        }
        let read_u32 = |off: usize| -> Result<u32, &'static str> {
            let slice: [u8; 4] = bytes
                .get(off..off + 4)
                .ok_or("Truncated model header.")?
                .try_into()
                .map_err(|_| "Truncated model header.")?;
            Ok(u32::from_le_bytes(slice))
        };
        let read_u16 = |off: usize| -> Result<u16, &'static str> {
            let slice: [u8; 2] = bytes
                .get(off..off + 2)
                .ok_or("Truncated model data.")?
                .try_into()
                .map_err(|_| "Truncated model data.")?;
            Ok(u16::from_le_bytes(slice))
        };

        let in_w = read_u32(8)?;
        let in_h = read_u32(12)?;
        let num_tensors = read_u32(16)? as usize;
        let input_idx = read_u32(20)? as usize;
        let output_idx = read_u32(24)? as usize;
        let num_ops = read_u32(28)? as usize;
        let num_weights = read_u32(32)? as usize;

        if in_w != MASK_WIDTH
            || in_h != MASK_HEIGHT
            || num_tensors == 0
            || num_tensors > 2048
            || num_ops == 0
            || num_ops > 2048
            || input_idx >= num_tensors
            || output_idx >= num_tensors
        {
            return Err("Unsupported segmentation model dimensions.");
        }

        let mut cursor = 36usize;
        let mut tensors = Vec::with_capacity(num_tensors);
        for _ in 0..num_tensors {
            let h = read_u32(cursor)?;
            let w = read_u32(cursor + 4)?;
            let c = read_u32(cursor + 8)?;
            cursor += 12;
            if h == 0 || w == 0 || c == 0 || h > 1024 || w > 1024 || c > 1024 {
                return Err("Invalid tensor shape.");
            }
            tensors.push(TensorSpec { h, w, c, offset: 0 });
        }

        let mut ops = Vec::with_capacity(num_ops);
        for _ in 0..num_ops {
            if cursor + 24 > bytes.len() {
                return Err("Truncated op table.");
            }
            let kind = bytes[cursor];
            let act = bytes[cursor + 1];
            let pad_same = bytes[cursor + 2];
            let in0 = read_u16(cursor + 4)? as usize;
            let in1 = read_u16(cursor + 6)? as usize;
            let out = read_u16(cursor + 8)? as usize;
            let kh = bytes[cursor + 10] as u32;
            let kw = bytes[cursor + 11] as u32;
            let sh = bytes[cursor + 12] as u32;
            let sw = bytes[cursor + 13] as u32;
            let w_off = read_u32(cursor + 16)? as usize;
            let b_off = read_u32(cursor + 20)? as usize;
            cursor += 24;

            if in0 >= num_tensors || in1 >= num_tensors || out >= num_tensors {
                return Err("Op tensor index out of bounds.");
            }
            ops.push(OpSpec {
                kind,
                act,
                pad_same,
                in0,
                in1,
                out,
                kh,
                kw,
                sh,
                sw,
                w_off,
                b_off,
            });
        }

        let weights_bytes = num_weights.checked_mul(2).ok_or("Weight size overflow.")?;
        let raw_weights = bytes
            .get(cursor..cursor + weights_bytes)
            .ok_or("Truncated model weights.")?;
        let mut weights = Vec::with_capacity(num_weights);
        for chunk in raw_weights.chunks_exact(2) {
            weights.push(f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]])));
        }

        // Validate weight/bias slices for every parameterized op.
        for op in &ops {
            match op.kind {
                OP_CONV2D | OP_CONV_TRANSPOSE2X2 => {
                    let ic = tensors[op.in0].c as usize;
                    let oc = tensors[op.out].c as usize;
                    let wlen = oc * op.kh as usize * op.kw as usize * ic;
                    if op.w_off + wlen > weights.len() || op.b_off + oc > weights.len() {
                        return Err("Conv weights out of bounds.");
                    }
                }
                OP_DEPTHWISE_CONV2D => {
                    let c = tensors[op.out].c as usize;
                    let wlen = op.kh as usize * op.kw as usize * c;
                    if op.w_off + wlen > weights.len() || op.b_off + c > weights.len() {
                        return Err("Depthwise weights out of bounds.");
                    }
                }
                OP_GLOBAL_AVG_POOL | OP_MUL_CHANNEL | OP_ADD | OP_RESIZE_BILINEAR
                | OP_ACTIVATION => {}
                _ => return Err("Unknown op kind in model."),
            }
        }

        let arena_len = plan_arena(&mut tensors, &ops, input_idx, output_idx);
        Ok(Self {
            input_idx,
            output_idx,
            tensors,
            ops,
            weights,
            arena_len,
        })
    }

    fn input_offset(&self) -> usize {
        self.tensors[self.input_idx].offset
    }

    fn output_offset(&self) -> usize {
        self.tensors[self.output_idx].offset
    }
}

fn plan_arena(
    tensors: &mut [TensorSpec],
    ops: &[OpSpec],
    input_idx: usize,
    output_idx: usize,
) -> usize {
    let n = tensors.len();
    let mut first = vec![usize::MAX; n];
    let mut last = vec![0usize; n];
    first[input_idx] = 0;
    for (step, op) in ops.iter().enumerate() {
        let s = step + 1;
        first[op.out] = first[op.out].min(s);
        last[op.out] = last[op.out].max(s);
        last[op.in0] = last[op.in0].max(s);
        if matches!(op.kind, OP_ADD | OP_MUL_CHANNEL) {
            last[op.in1] = last[op.in1].max(s);
        }
    }
    last[output_idx] = ops.len() + 1;

    // Greedy interval coloring with 16-float alignment.
    let mut order: Vec<usize> = (0..n).filter(|&i| first[i] != usize::MAX).collect();
    order.sort_by_key(|&i| (first[i], std::cmp::Reverse(tensors[i].len())));

    let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new(); // (start, end, first_step, last_step)
    let mut peak = 0usize;

    for tid in order {
        let size = align16(tensors[tid].len());
        let f = first[tid];
        let l = last[tid];
        let mut candidate = 0usize;
        loop {
            let mut conflict = None;
            for &(s, e, pf, pl) in &placed {
                let time_overlap = !(l < pf || f > pl);
                let mem_overlap = !(candidate + size <= s || candidate >= e);
                if time_overlap && mem_overlap {
                    conflict = Some(e);
                    break;
                }
            }
            if let Some(next) = conflict {
                candidate = align16(next);
            } else {
                break;
            }
        }
        tensors[tid].offset = candidate;
        placed.push((candidate, candidate + size, f, l));
        peak = peak.max(candidate + size);
    }
    peak.max(16)
}

fn align16(v: usize) -> usize {
    (v + 15) & !15
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits as u32) & 0x8000) << 16;
    let exp = ((bits as u32) >> 10) & 0x1f;
    let frac = (bits as u32) & 0x03ff;
    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        let mut e = 127 - 14;
        let mut m = frac;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03ff;
        return f32::from_bits(sign | (e << 23) | (m << 13));
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7f80_0000 | (frac << 13));
    }
    f32::from_bits(sign | ((exp + (127 - 15)) << 23) | (frac << 13))
}

#[inline]
fn apply_act_f32(v: f32, act: u8) -> f32 {
    match act {
        ACT_RELU => v.max(0.0),
        ACT_HARD_SWISH => v * (v + 3.0).clamp(0.0, 6.0) * (1.0 / 6.0),
        ACT_SIGMOID => 1.0 / (1.0 + (-v).exp()),
        _ => v,
    }
}

#[inline]
fn same_pad_start(in_dim: u32, out_dim: u32, k: u32, s: u32) -> i32 {
    let needed = ((out_dim - 1) * s + k) as i32 - in_dim as i32;
    needed.max(0) / 2
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------------------
// CPU fallback (exact numerical reference for GPU + functional fallback)
// ---------------------------------------------------------------------------

struct CpuBlurPipeline {
    arena: Vec<f32>,
    mask_curr: Vec<f32>,
    mask_prev: Vec<f32>,
    blur_a: Vec<[f32; 3]>,
    blur_b: Vec<[f32; 3]>,
    has_prev: bool,
}

impl CpuBlurPipeline {
    fn new(graph: &ModelGraph) -> Self {
        let mask_len = (MASK_WIDTH * MASK_HEIGHT) as usize;
        let blur_len = (BLUR_WIDTH * BLUR_HEIGHT) as usize;
        Self {
            arena: vec![0.0; graph.arena_len],
            mask_curr: vec![0.0; mask_len],
            mask_prev: vec![0.0; mask_len],
            blur_a: vec![[0.0; 3]; blur_len],
            blur_b: vec![[0.0; 3]; blur_len],
            has_prev: false,
        }
    }

    fn reset_temporal(&mut self) {
        self.has_prev = false;
    }

    fn preprocess_rgba(&mut self, graph: &ModelGraph, rgba: &[u8]) {
        let in_off = graph.input_offset();
        let fw = FRAME_WIDTH as usize;
        let fh = FRAME_HEIGHT as usize;
        let mw = MASK_WIDTH as usize;
        let mh = MASK_HEIGHT as usize;
        for my in 0..mh {
            let v = (my as f32 + 0.5) / mh as f32;
            let sy = v * fh as f32 - 0.5;
            let fy = sy.floor();
            let wy = sy - fy;
            let y0 = (fy as i32).clamp(0, fh as i32 - 1) as usize;
            let y1 = (fy as i32 + 1).clamp(0, fh as i32 - 1) as usize;
            for mx in 0..mw {
                let u = (mx as f32 + 0.5) / mw as f32;
                let sx = u * fw as f32 - 0.5;
                let fx = sx.floor();
                let wx = sx - fx;
                let x0 = (fx as i32).clamp(0, fw as i32 - 1) as usize;
                let x1 = (fx as i32 + 1).clamp(0, fw as i32 - 1) as usize;

                let p00 = (y0 * fw + x0) * 4;
                let p01 = (y0 * fw + x1) * 4;
                let p10 = (y1 * fw + x0) * 4;
                let p11 = (y1 * fw + x1) * 4;
                let base = in_off + (my * mw + mx) * 3;
                for c in 0..3 {
                    let top = rgba[p00 + c] as f32 * (1.0 - wx) + rgba[p01 + c] as f32 * wx;
                    let bot = rgba[p10 + c] as f32 * (1.0 - wx) + rgba[p11 + c] as f32 * wx;
                    self.arena[base + c] = (top * (1.0 - wy) + bot * wy) * (1.0 / 255.0);
                }
            }
        }
    }

    fn run_network(&mut self, graph: &ModelGraph) {
        let w = &graph.weights;
        for op in &graph.ops {
            let in0 = graph.tensors[op.in0];
            let out = graph.tensors[op.out];
            match op.kind {
                OP_CONV2D => {
                    let in_c = in0.c as usize;
                    let out_c = out.c as usize;
                    let in_w = in0.w as usize;
                    let out_w = out.w as usize;
                    let out_h = out.h as usize;
                    if op.kh == 1 && op.kw == 1 && op.sh == 1 && op.sw == 1 {
                        for oy in 0..out_h {
                            for ox in 0..out_w {
                                let in_base = in0.offset + (oy * in_w + ox) * in_c;
                                let out_base = out.offset + (oy * out_w + ox) * out_c;
                                for oc in 0..out_c {
                                    let w_base = op.w_off + oc * in_c;
                                    let mut acc = w[op.b_off + oc];
                                    for ic in 0..in_c {
                                        acc += self.arena[in_base + ic] * w[w_base + ic];
                                    }
                                    self.arena[out_base + oc] = apply_act_f32(acc, op.act);
                                }
                            }
                        }
                    } else {
                        let pad_t = if op.pad_same != 0 {
                            same_pad_start(in0.h, out.h, op.kh, op.sh)
                        } else {
                            0
                        };
                        let pad_l = if op.pad_same != 0 {
                            same_pad_start(in0.w, out.w, op.kw, op.sw)
                        } else {
                            0
                        };
                        let kh = op.kh as usize;
                        let kw = op.kw as usize;
                        let sh = op.sh as usize;
                        let sw = op.sw as usize;
                        let in_h_i = in0.h as i32;
                        let in_w_i = in0.w as i32;
                        for oy in 0..out_h {
                            for ox in 0..out_w {
                                let out_base = out.offset + (oy * out_w + ox) * out_c;
                                for oc in 0..out_c {
                                    let mut acc = w[op.b_off + oc];
                                    let w_oc = op.w_off + oc * kh * kw * in_c;
                                    for ky in 0..kh {
                                        let iy = (oy * sh + ky) as i32 - pad_t;
                                        if iy < 0 || iy >= in_h_i {
                                            continue;
                                        }
                                        for kx in 0..kw {
                                            let ix = (ox * sw + kx) as i32 - pad_l;
                                            if ix < 0 || ix >= in_w_i {
                                                continue;
                                            }
                                            let in_base = in0.offset
                                                + (iy as usize * in_w + ix as usize) * in_c;
                                            let w_base = w_oc + (ky * kw + kx) * in_c;
                                            for ic in 0..in_c {
                                                acc += self.arena[in_base + ic] * w[w_base + ic];
                                            }
                                        }
                                    }
                                    self.arena[out_base + oc] = apply_act_f32(acc, op.act);
                                }
                            }
                        }
                    }
                }
                OP_DEPTHWISE_CONV2D => {
                    let c = out.c as usize;
                    let in_w = in0.w as usize;
                    let out_w = out.w as usize;
                    let out_h = out.h as usize;
                    let kh = op.kh as usize;
                    let kw = op.kw as usize;
                    let sh = op.sh as usize;
                    let sw = op.sw as usize;
                    let pad_t = if op.pad_same != 0 {
                        same_pad_start(in0.h, out.h, op.kh, op.sh)
                    } else {
                        0
                    };
                    let pad_l = if op.pad_same != 0 {
                        same_pad_start(in0.w, out.w, op.kw, op.sw)
                    } else {
                        0
                    };
                    let in_h_i = in0.h as i32;
                    let in_w_i = in0.w as i32;
                    for oy in 0..out_h {
                        for ox in 0..out_w {
                            let out_base = out.offset + (oy * out_w + ox) * c;
                            for ch in 0..c {
                                let mut acc = w[op.b_off + ch];
                                for ky in 0..kh {
                                    let iy = (oy * sh + ky) as i32 - pad_t;
                                    if iy < 0 || iy >= in_h_i {
                                        continue;
                                    }
                                    for kx in 0..kw {
                                        let ix = (ox * sw + kx) as i32 - pad_l;
                                        if ix < 0 || ix >= in_w_i {
                                            continue;
                                        }
                                        let in_idx = in0.offset
                                            + (iy as usize * in_w + ix as usize) * c
                                            + ch;
                                        let w_idx = op.w_off + (ky * kw + kx) * c + ch;
                                        acc += self.arena[in_idx] * w[w_idx];
                                    }
                                }
                                self.arena[out_base + ch] = apply_act_f32(acc, op.act);
                            }
                        }
                    }
                }
                OP_GLOBAL_AVG_POOL => {
                    let hw = (in0.h * in0.w) as usize;
                    let c = out.c as usize;
                    let inv = 1.0 / hw as f32;
                    for ch in 0..c {
                        let mut sum = 0.0f32;
                        for i in 0..hw {
                            sum += self.arena[in0.offset + i * c + ch];
                        }
                        self.arena[out.offset + ch] = sum * inv;
                    }
                }
                OP_MUL_CHANNEL => {
                    let in1 = graph.tensors[op.in1];
                    let total = out.len();
                    let c = out.c as usize;
                    for idx in 0..total {
                        let ch = idx % c;
                        self.arena[out.offset + idx] =
                            self.arena[in0.offset + idx] * self.arena[in1.offset + ch];
                    }
                }
                OP_ADD => {
                    let in1 = graph.tensors[op.in1];
                    let total = out.len();
                    for idx in 0..total {
                        self.arena[out.offset + idx] =
                            self.arena[in0.offset + idx] + self.arena[in1.offset + idx];
                    }
                }
                OP_RESIZE_BILINEAR => {
                    let c = out.c as usize;
                    let in_h = in0.h as f32;
                    let in_w = in0.w as f32;
                    let out_h = out.h as usize;
                    let out_w = out.w as usize;
                    let max_y = in0.h as i32 - 1;
                    let max_x = in0.w as i32 - 1;
                    for oy in 0..out_h {
                        let sy = (oy as f32 + 0.5) * (in_h / out.h as f32) - 0.5;
                        let fy = sy.floor();
                        let wy = sy - fy;
                        let y0 = (fy as i32).clamp(0, max_y) as usize;
                        let y1 = (fy as i32 + 1).clamp(0, max_y) as usize;
                        for ox in 0..out_w {
                            let sx = (ox as f32 + 0.5) * (in_w / out.w as f32) - 0.5;
                            let fx = sx.floor();
                            let wx = sx - fx;
                            let x0 = (fx as i32).clamp(0, max_x) as usize;
                            let x1 = (fx as i32 + 1).clamp(0, max_x) as usize;
                            let b00 = in0.offset + (y0 * in0.w as usize + x0) * c;
                            let b01 = in0.offset + (y0 * in0.w as usize + x1) * c;
                            let b10 = in0.offset + (y1 * in0.w as usize + x0) * c;
                            let b11 = in0.offset + (y1 * in0.w as usize + x1) * c;
                            let ob = out.offset + (oy * out_w + ox) * c;
                            for ch in 0..c {
                                let top = self.arena[b00 + ch] * (1.0 - wx)
                                    + self.arena[b01 + ch] * wx;
                                let bot = self.arena[b10 + ch] * (1.0 - wx)
                                    + self.arena[b11 + ch] * wx;
                                self.arena[ob + ch] = top * (1.0 - wy) + bot * wy;
                            }
                        }
                    }
                }
                OP_CONV_TRANSPOSE2X2 => {
                    let in_c = in0.c as usize;
                    let out_c = out.c as usize;
                    let out_h = out.h as usize;
                    let out_w = out.w as usize;
                    let in_w = in0.w as usize;
                    for oy in 0..out_h {
                        let iy = oy >> 1;
                        let ky = oy & 1;
                        for ox in 0..out_w {
                            let ix = ox >> 1;
                            let kx = ox & 1;
                            let in_base = in0.offset + (iy * in_w + ix) * in_c;
                            let out_base = out.offset + (oy * out_w + ox) * out_c;
                            for oc in 0..out_c {
                                let w_base = op.w_off + ((oc * 2 + ky) * 2 + kx) * in_c;
                                let mut acc = w[op.b_off + oc];
                                for ic in 0..in_c {
                                    acc += self.arena[in_base + ic] * w[w_base + ic];
                                }
                                self.arena[out_base + oc] = apply_act_f32(acc, op.act);
                            }
                        }
                    }
                }
                OP_ACTIVATION => {
                    let total = out.len();
                    for idx in 0..total {
                        self.arena[out.offset + idx] =
                            apply_act_f32(self.arena[in0.offset + idx], op.act);
                    }
                }
                _ => {}
            }
        }
    }

    fn compose_with_raw_mask(&mut self, rgba: &mut [u8], raw_mask: &[f32], mode: BackgroundBlur) {
        let mw = MASK_WIDTH as usize;
        let mh = MASK_HEIGHT as usize;
        for my in 0..mh {
            for mx in 0..mw {
                let mut sum = 0.0f32;
                for dy in -1i32..=1 {
                    let sy = (my as i32 + dy).clamp(0, mh as i32 - 1) as usize;
                    let wy = if dy == 0 { 2.0 } else { 1.0 };
                    for dx in -1i32..=1 {
                        let sx = (mx as i32 + dx).clamp(0, mw as i32 - 1) as usize;
                        let wx = if dx == 0 { 2.0 } else { 1.0 };
                        sum += raw_mask[sy * mw + sx] * (wx * wy);
                    }
                }
                let mut m = (sum * (1.0 / 16.0)).clamp(0.0, 1.0);
                let idx = my * mw + mx;
                if self.has_prev {
                    let prev = self.mask_prev[idx];
                    let alpha = (0.35 + (m - prev).abs() * 1.4).clamp(0.35, 0.92);
                    m = prev * (1.0 - alpha) + m * alpha;
                }
                self.mask_prev[idx] = m;
                self.mask_curr[idx] = smoothstep(0.26, 0.74, m);
            }
        }
        self.has_prev = true;

        // 4x4 box downsample to 160x120
        let fw = FRAME_WIDTH as usize;
        let fh = FRAME_HEIGHT as usize;
        let bw = BLUR_WIDTH as usize;
        let bh = BLUR_HEIGHT as usize;
        let sx = fw / bw;
        let sy = fh / bh;
        let inv_box = 1.0 / ((sx * sy) as f32 * 255.0);
        for by in 0..bh {
            for bx in 0..bw {
                let mut acc = [0.0f32; 3];
                for dy in 0..sy {
                    let row = (by * sy + dy) * fw;
                    for dx in 0..sx {
                        let p = (row + bx * sx + dx) * 4;
                        acc[0] += rgba[p] as f32;
                        acc[1] += rgba[p + 1] as f32;
                        acc[2] += rgba[p + 2] as f32;
                    }
                }
                self.blur_a[by * bw + bx] = [acc[0] * inv_box, acc[1] * inv_box, acc[2] * inv_box];
            }
        }

        // Separable Gaussian blur passes
        let r = mode.blur_radius() as i32;
        let sigma = (r as f32 * 0.45).max(1.0);
        let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
        let kernel: Vec<f32> = (-r..=r)
            .map(|d| (-(d * d) as f32 * inv_2s2).exp())
            .collect();
        let wsum: f32 = kernel.iter().sum();

        for _ in 0..mode.blur_passes() {
            for by in 0..bh {
                let row = by * bw;
                for bx in 0..bw {
                    let mut acc = [0.0f32; 3];
                    for (ki, dx) in (-r..=r).enumerate() {
                        let s = (bx as i32 + dx).clamp(0, bw as i32 - 1) as usize;
                        let k = kernel[ki];
                        let px = self.blur_a[row + s];
                        acc[0] += px[0] * k;
                        acc[1] += px[1] * k;
                        acc[2] += px[2] * k;
                    }
                    self.blur_b[row + bx] = [acc[0] / wsum, acc[1] / wsum, acc[2] / wsum];
                }
            }
            for by in 0..bh {
                for bx in 0..bw {
                    let mut acc = [0.0f32; 3];
                    for (ki, dy) in (-r..=r).enumerate() {
                        let s = (by as i32 + dy).clamp(0, bh as i32 - 1) as usize;
                        let k = kernel[ki];
                        let px = self.blur_b[s * bw + bx];
                        acc[0] += px[0] * k;
                        acc[1] += px[1] * k;
                        acc[2] += px[2] * k;
                    }
                    self.blur_a[by * bw + bx] = [acc[0] / wsum, acc[1] / wsum, acc[2] / wsum];
                }
            }
        }

        // Full-resolution bilinear composite
        for py in 0..fh {
            let v = (py as f32 + 0.5) / fh as f32;
            let my = v * mh as f32 - 0.5;
            let myf = my.floor();
            let mwy = my - myf;
            let my0 = (myf as i32).clamp(0, mh as i32 - 1) as usize;
            let my1 = (myf as i32 + 1).clamp(0, mh as i32 - 1) as usize;

            let by = v * bh as f32 - 0.5;
            let byf = by.floor();
            let bwy = by - byf;
            let by0 = (byf as i32).clamp(0, bh as i32 - 1) as usize;
            let by1 = (byf as i32 + 1).clamp(0, bh as i32 - 1) as usize;

            for px in 0..fw {
                let u = (px as f32 + 0.5) / fw as f32;
                let mx = u * mw as f32 - 0.5;
                let mxf = mx.floor();
                let mwx = mx - mxf;
                let mx0 = (mxf as i32).clamp(0, mw as i32 - 1) as usize;
                let mx1 = (mxf as i32 + 1).clamp(0, mw as i32 - 1) as usize;
                let m00 = self.mask_curr[my0 * mw + mx0];
                let m01 = self.mask_curr[my0 * mw + mx1];
                let m10 = self.mask_curr[my1 * mw + mx0];
                let m11 = self.mask_curr[my1 * mw + mx1];
                let mask = (m00 * (1.0 - mwx) + m01 * mwx) * (1.0 - mwy)
                    + (m10 * (1.0 - mwx) + m11 * mwx) * mwy;

                let bx = u * bw as f32 - 0.5;
                let bxf = bx.floor();
                let bwx = bx - bxf;
                let bx0 = (bxf as i32).clamp(0, bw as i32 - 1) as usize;
                let bx1 = (bxf as i32 + 1).clamp(0, bw as i32 - 1) as usize;
                let b00 = self.blur_a[by0 * bw + bx0];
                let b01 = self.blur_a[by0 * bw + bx1];
                let b10 = self.blur_a[by1 * bw + bx0];
                let b11 = self.blur_a[by1 * bw + bx1];

                let p = (py * fw + px) * 4;
                for c in 0..3 {
                    let blur = (b00[c] * (1.0 - bwx) + b01[c] * bwx) * (1.0 - bwy)
                        + (b10[c] * (1.0 - bwx) + b11[c] * bwx) * bwy;
                    let sharp = rgba[p + c] as f32 * (1.0 / 255.0);
                    let mixed = blur * (1.0 - mask) + sharp * mask;
                    rgba[p + c] = (mixed * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
                rgba[p + 3] = 255;
            }
        }
    }

    fn process(&mut self, graph: &ModelGraph, rgba: &mut [u8], mode: BackgroundBlur) {
        self.preprocess_rgba(graph, rgba);
        self.run_network(graph);
        let out_off = graph.output_offset();
        let mask_len = (MASK_WIDTH * MASK_HEIGHT) as usize;
        // Clone only 144 KB slice of mask out of arena before borrowing self mutably.
        let raw_mask = self.arena[out_off..out_off + mask_len].to_vec();
        self.compose_with_raw_mask(rgba, &raw_mask, mode);
    }
}

// ---------------------------------------------------------------------------
// Native GPU compute backend (wgpu / Vulkan)
// ---------------------------------------------------------------------------

struct NnDispatch {
    kind: u8,
    workgroups: u32,
    dynamic_offset: u32,
}

struct WgpuBlurPipeline {
    device: wgpu::Device,
    queue: wgpu::Queue,
    nn_bind: wgpu::BindGroup,
    img_bind: wgpu::BindGroup,
    p_conv2d: wgpu::ComputePipeline,
    p_depthwise: wgpu::ComputePipeline,
    p_gap: wgpu::ComputePipeline,
    p_mul: wgpu::ComputePipeline,
    p_add: wgpu::ComputePipeline,
    p_resize: wgpu::ComputePipeline,
    p_transpose: wgpu::ComputePipeline,
    p_act: wgpu::ComputePipeline,
    p_preprocess: wgpu::ComputePipeline,
    p_mask_refine: wgpu::ComputePipeline,
    p_downsample: wgpu::ComputePipeline,
    p_blur_h: wgpu::ComputePipeline,
    p_blur_v: wgpu::ComputePipeline,
    p_composite: wgpu::ComputePipeline,
    dispatches: Vec<NnDispatch>,
    nn_arena_buf: wgpu::Buffer,
    src_rgba_buf: wgpu::Buffer,
    dst_rgba_buf: wgpu::Buffer,
    staging_buf: wgpu::Buffer,
    img_params_buf: wgpu::Buffer,
    nn_in_off: u32,
    nn_out_off: u32,
    has_prev: bool,
    adapter_name: String,
}

impl WgpuBlurPipeline {
    fn init(graph: &ModelGraph) -> Result<Self, &'static str> {
        let instance = wgpu::Instance::default();
        let adapter = iced::futures::executor::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            },
        ))
        .map_err(|_| "No GPU adapter found.")?;

        let info = adapter.get_info();
        if matches!(info.device_type, wgpu::DeviceType::Cpu) {
            return Err("Adapter is software CPU; falling back to native CPU pipeline.");
        }

        let (device, queue) = iced::futures::executor::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("teams-blur-gpu"),
                ..Default::default()
            }),
        )
        .map_err(|_| "Failed to create wgpu compute device.")?;

        let align = device
            .limits()
            .min_uniform_buffer_offset_alignment
            .max(64) as usize;
        let mut op_param_bytes = vec![0u8; graph.ops.len() * align];
        let mut dispatches = Vec::with_capacity(graph.ops.len());

        for (i, op) in graph.ops.iter().enumerate() {
            let in0 = graph.tensors[op.in0];
            let in1 = graph.tensors[op.in1];
            let out = graph.tensors[op.out];
            let flags = (op.pad_same as u32 & 1) | (((op.act as u32) & 3) << 1);
            let words: [u32; 16] = [
                in0.offset as u32,
                in1.offset as u32,
                out.offset as u32,
                op.w_off as u32,
                op.b_off as u32,
                in0.h,
                in0.w,
                in0.c,
                out.h,
                out.w,
                out.c,
                op.kh,
                op.kw,
                op.sh,
                op.sw,
                flags,
            ];
            let dst = &mut op_param_bytes[i * align..i * align + 64];
            for (wi, word) in words.iter().enumerate() {
                dst[wi * 4..wi * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            let work_items = if op.kind == OP_GLOBAL_AVG_POOL {
                out.c
            } else {
                out.len() as u32
            };
            dispatches.push(NnDispatch {
                kind: op.kind,
                workgroups: work_items.div_ceil(64),
                dynamic_offset: (i * align) as u32,
            });
        }

        let weights_bytes: Vec<u8> = graph
            .weights
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let weights_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-nn-weights"),
            size: (weights_bytes.len().max(16)) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&weights_buf, 0, &weights_bytes);

        let nn_arena_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-nn-arena"),
            size: (graph.arena_len * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let op_params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-nn-op-params"),
            size: op_param_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&op_params_buf, 0, &op_param_bytes);

        let frame_bytes = (FRAME_WIDTH * FRAME_HEIGHT * 4) as u64;
        let blur_bytes = (BLUR_WIDTH * BLUR_HEIGHT * 16) as u64;
        let mask_bytes = (MASK_WIDTH * MASK_HEIGHT * 4) as u64;

        let src_rgba_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-src-rgba"),
            size: frame_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dst_rgba_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-dst-rgba"),
            size: frame_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-staging"),
            size: frame_bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let blur_a_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-a"),
            size: blur_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let blur_b_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-b"),
            size: blur_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let mask_curr_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-mask-curr"),
            size: mask_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let mask_prev_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-mask-prev"),
            size: mask_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let img_params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-img-params"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Neural network bind group layout & pipelines
        let nn_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blur-nn-bgl"),
            entries: &[
                storage_entry(0, true),
                storage_entry(1, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: std::num::NonZeroU64::new(64),
                    },
                    count: None,
                },
            ],
        });
        let nn_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blur-nn-bg"),
            layout: &nn_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: weights_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: nn_arena_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &op_params_buf,
                        offset: 0,
                        size: std::num::NonZeroU64::new(64),
                    }),
                },
            ],
        });
        let nn_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blur-nn-wgsl"),
            source: wgpu::ShaderSource::Wgsl(WGSL_NN.into()),
        });
        let nn_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur-nn-pl"),
            bind_group_layouts: &[&nn_layout],
            push_constant_ranges: &[],
        });

        let make_cp = |module: &wgpu::ShaderModule,
                       pl: &wgpu::PipelineLayout,
                       entry: &'static str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(pl),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        let p_conv2d = make_cp(&nn_shader, &nn_pl, "nn_conv2d");
        let p_depthwise = make_cp(&nn_shader, &nn_pl, "nn_depthwise_conv2d");
        let p_gap = make_cp(&nn_shader, &nn_pl, "nn_global_avg_pool");
        let p_mul = make_cp(&nn_shader, &nn_pl, "nn_mul_channel");
        let p_add = make_cp(&nn_shader, &nn_pl, "nn_add");
        let p_resize = make_cp(&nn_shader, &nn_pl, "nn_resize_bilinear");
        let p_transpose = make_cp(&nn_shader, &nn_pl, "nn_conv_transpose2x2");
        let p_act = make_cp(&nn_shader, &nn_pl, "nn_activation");

        // Image preprocessing, mask refinement, blur & composite pipelines
        let img_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blur-img-bgl"),
            entries: &[
                storage_entry(0, true),
                storage_entry(1, false),
                storage_entry(2, false),
                storage_entry(3, false),
                storage_entry(4, false),
                storage_entry(5, false),
                storage_entry(6, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(48),
                    },
                    count: None,
                },
            ],
        });
        let img_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blur-img-bg"),
            layout: &img_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: src_rgba_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: dst_rgba_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: blur_a_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: blur_b_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: mask_curr_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: mask_prev_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: nn_arena_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: img_params_buf.as_entire_binding(),
                },
            ],
        });
        let img_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blur-img-wgsl"),
            source: wgpu::ShaderSource::Wgsl(WGSL_IMG.into()),
        });
        let img_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur-img-pl"),
            bind_group_layouts: &[&img_layout],
            push_constant_ranges: &[],
        });

        let p_preprocess = make_cp(&img_shader, &img_pl, "img_preprocess");
        let p_mask_refine = make_cp(&img_shader, &img_pl, "img_mask_refine");
        let p_downsample = make_cp(&img_shader, &img_pl, "img_downsample");
        let p_blur_h = make_cp(&img_shader, &img_pl, "img_blur_h");
        let p_blur_v = make_cp(&img_shader, &img_pl, "img_blur_v");
        let p_composite = make_cp(&img_shader, &img_pl, "img_composite");

        let mut pipeline = Self {
            device,
            queue,
            nn_bind,
            img_bind,
            p_conv2d,
            p_depthwise,
            p_gap,
            p_mul,
            p_add,
            p_resize,
            p_transpose,
            p_act,
            p_preprocess,
            p_mask_refine,
            p_downsample,
            p_blur_h,
            p_blur_v,
            p_composite,
            dispatches,
            nn_arena_buf,
            src_rgba_buf,
            dst_rgba_buf,
            staging_buf,
            img_params_buf,
            nn_in_off: graph.input_offset() as u32,
            nn_out_off: graph.output_offset() as u32,
            has_prev: false,
            adapter_name: info.name,
        };

        // Synthetic smoke probe before declaring GPU acceleration ready.
        let mut synthetic = vec![128u8; (FRAME_WIDTH * FRAME_HEIGHT * 4) as usize];
        pipeline.process_full_gpu(&mut synthetic, BackgroundBlur::Standard)?;
        pipeline.reset_temporal();
        Ok(pipeline)
    }

    fn reset_temporal(&mut self) {
        self.has_prev = false;
    }

    fn write_img_params(&self, mode: BackgroundBlur) {
        let words: [u32; 12] = [
            FRAME_WIDTH,
            FRAME_HEIGHT,
            BLUR_WIDTH,
            BLUR_HEIGHT,
            MASK_WIDTH,
            MASK_HEIGHT,
            self.nn_in_off,
            self.nn_out_off,
            mode.blur_radius(),
            u32::from(self.has_prev),
            0,
            0,
        ];
        let mut bytes = [0u8; 48];
        for (i, word) in words.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        self.queue.write_buffer(&self.img_params_buf, 0, &bytes);
    }

    fn encode_img_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::ComputePipeline,
        workgroups: u32,
    ) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.img_bind, &[]);
        pass.dispatch_workgroups(workgroups, 1, 1);
    }

    fn encode_nn(&self, encoder: &mut wgpu::CommandEncoder) {
        for d in &self.dispatches {
            let pipeline = match d.kind {
                OP_CONV2D => &self.p_conv2d,
                OP_DEPTHWISE_CONV2D => &self.p_depthwise,
                OP_GLOBAL_AVG_POOL => &self.p_gap,
                OP_MUL_CHANNEL => &self.p_mul,
                OP_ADD => &self.p_add,
                OP_RESIZE_BILINEAR => &self.p_resize,
                OP_CONV_TRANSPOSE2X2 => &self.p_transpose,
                _ => &self.p_act,
            };
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.nn_bind, &[d.dynamic_offset]);
            pass.dispatch_workgroups(d.workgroups, 1, 1);
        }
    }

    fn encode_blur_and_composite(&self, encoder: &mut wgpu::CommandEncoder, mode: BackgroundBlur) {
        let mask_wg = (MASK_WIDTH * MASK_HEIGHT).div_ceil(64);
        let blur_wg = (BLUR_WIDTH * BLUR_HEIGHT).div_ceil(64);
        let frame_wg = (FRAME_WIDTH * FRAME_HEIGHT).div_ceil(64);

        self.encode_img_pass(encoder, &self.p_mask_refine, mask_wg);
        self.encode_img_pass(encoder, &self.p_downsample, blur_wg);
        for _ in 0..mode.blur_passes() {
            self.encode_img_pass(encoder, &self.p_blur_h, blur_wg);
            self.encode_img_pass(encoder, &self.p_blur_v, blur_wg);
        }
        self.encode_img_pass(encoder, &self.p_composite, frame_wg);
        encoder.copy_buffer_to_buffer(
            &self.dst_rgba_buf,
            0,
            &self.staging_buf,
            0,
            (FRAME_WIDTH * FRAME_HEIGHT * 4) as u64,
        );
    }

    fn submit_and_readback(&self, encoder: wgpu::CommandEncoder, rgba: &mut [u8]) -> Result<(), &'static str> {
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        self.staging_buf
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(2)),
            })
            .map_err(|_| "GPU poll failed.")?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "GPU readback timed out.")?
            .map_err(|_| "GPU buffer map failed.")?;
        {
            let view = self.staging_buf.slice(..).get_mapped_range();
            if view.len() != rgba.len() {
                drop(view);
                self.staging_buf.unmap();
                return Err("Unexpected GPU readback size.");
            }
            rgba.copy_from_slice(&view);
        }
        self.staging_buf.unmap();
        Ok(())
    }

    fn process_full_gpu(&mut self, rgba: &mut [u8], mode: BackgroundBlur) -> Result<(), &'static str> {
        self.queue.write_buffer(&self.src_rgba_buf, 0, rgba);
        self.write_img_params(mode);

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mask_wg = (MASK_WIDTH * MASK_HEIGHT).div_ceil(64);
        self.encode_img_pass(&mut encoder, &self.p_preprocess, mask_wg);
        self.encode_nn(&mut encoder);
        self.encode_blur_and_composite(&mut encoder, mode);

        self.submit_and_readback(encoder, rgba)?;
        self.has_prev = true;
        Ok(())
    }

    /// Used when an external accelerator (Intel NPU via OpenVINO) produced the
    /// raw 144x256 mask and wgpu executes mask refinement, Gaussian blur, and
    /// full-resolution composition on the GPU.
    fn composite_with_external_mask(
        &mut self,
        rgba: &mut [u8],
        raw_mask: &[f32],
        mode: BackgroundBlur,
    ) -> Result<(), &'static str> {
        self.queue.write_buffer(&self.src_rgba_buf, 0, rgba);
        let mask_bytes: Vec<u8> = raw_mask.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(
            &self.nn_arena_buf,
            (self.nn_out_off as u64) * 4,
            &mask_bytes,
        );
        self.write_img_params(mode);

        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.encode_blur_and_composite(&mut encoder, mode);
        self.submit_and_readback(encoder, rgba)?;
        self.has_prev = true;
        Ok(())
    }

    #[cfg(test)]
    fn infer_mask_only(&self, input_nhwc: &[f32]) -> Result<Vec<f32>, &'static str> {
        let in_bytes: Vec<u8> = input_nhwc.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.queue
            .write_buffer(&self.nn_arena_buf, (self.nn_in_off as u64) * 4, &in_bytes);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.encode_nn(&mut encoder);
        let mask_bytes = (MASK_WIDTH * MASK_HEIGHT * 4) as u64;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-test-mask-readback"),
            size: mask_bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(
            &self.nn_arena_buf,
            (self.nn_out_off as u64) * 4,
            &readback,
            0,
            mask_bytes,
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(5)),
            })
            .map_err(|_| "GPU poll failed.")?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| "GPU timeout.")?
            .map_err(|_| "GPU map failed.")?;
        let view = readback.slice(..).get_mapped_range();
        let out: Vec<f32> = view
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        drop(view);
        readback.unmap();
        Ok(out)
    }
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

// ---------------------------------------------------------------------------
// OpenVINO NPU dynamic loader (via libloading, zero compile-time dependency)
// ---------------------------------------------------------------------------

#[repr(C)]
struct OvAvailableDevices {
    devices: *mut *mut c_char,
    size: usize,
}

struct OpenVinoNpu {
    _deps: Vec<libloading::os::unix::Library>,
    _lib: libloading::Library,
    core: *mut c_void,
    model: *mut c_void,
    compiled: *mut c_void,
    request: *mut c_void,
    in_tensor: *mut c_void,
    out_tensor: *mut c_void,
    in_ptr: *mut f32,
    out_ptr: *const f32,
    infer_fn: unsafe extern "C" fn(*mut c_void) -> i32,
    tensor_free: unsafe extern "C" fn(*mut c_void),
    request_free: unsafe extern "C" fn(*mut c_void),
    compiled_free: unsafe extern "C" fn(*mut c_void),
    model_free: unsafe extern "C" fn(*mut c_void),
    core_free: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: OpenVinoNpu is owned exclusively by one camera capture thread at a time.
unsafe impl Send for OpenVinoNpu {}

impl Drop for OpenVinoNpu {
    fn drop(&mut self) {
        unsafe {
            if !self.in_tensor.is_null() {
                (self.tensor_free)(self.in_tensor);
            }
            if !self.out_tensor.is_null() {
                (self.tensor_free)(self.out_tensor);
            }
            if !self.request.is_null() {
                (self.request_free)(self.request);
            }
            if !self.compiled.is_null() {
                (self.compiled_free)(self.compiled);
            }
            if !self.model.is_null() {
                (self.model_free)(self.model);
            }
            if !self.core.is_null() {
                (self.core_free)(self.core);
            }
        }
    }
}

impl OpenVinoNpu {
    fn probe_and_init() -> Result<Self, &'static str> {
        let explicit_lib = std::env::var_os("TEAMS_OPENVINO_LIB").map(PathBuf::from);
        if explicit_lib.is_none() && !Path::new("/dev/accel/accel0").exists() {
            return Err("No Linux NPU accelerator node (/dev/accel/accel0) present.");
        }

        let (deps, lib) = load_openvino_library(explicit_lib.as_deref())?;
        let onnx_path = ensure_cached_onnx_model()?;
        let onnx_c = CString::new(onnx_path.to_string_lossy().as_bytes())
            .map_err(|_| "Invalid ONNX model path.")?;
        let device_c = CString::new("NPU").unwrap();

        unsafe {
            type CoreCreate = unsafe extern "C" fn(*mut *mut c_void) -> i32;
            type CoreFree = unsafe extern "C" fn(*mut c_void);
            type CoreSetProp =
                unsafe extern "C" fn(*const c_void, *const c_char, *const c_char, *const c_char) -> i32;
            type GetDevices =
                unsafe extern "C" fn(*const c_void, *mut OvAvailableDevices) -> i32;
            type FreeDevices = unsafe extern "C" fn(*mut OvAvailableDevices);
            type ReadModel = unsafe extern "C" fn(
                *const c_void,
                *const c_char,
                *const c_char,
                *mut *mut c_void,
            ) -> i32;
            type CompileModel = unsafe extern "C" fn(
                *const c_void,
                *const c_void,
                *const c_char,
                usize,
                *mut *mut c_void,
                ...
            ) -> i32;
            type CreateRequest = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
            type GetTensor = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
            type InferFn = unsafe extern "C" fn(*mut c_void) -> i32;
            type TensorData = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
            type TensorByteSize = unsafe extern "C" fn(*const c_void, *mut usize) -> i32;
            type FreeObj = unsafe extern "C" fn(*mut c_void);

            let core_create: CoreCreate = *lib
                .get::<CoreCreate>(b"ov_core_create\0")
                .map_err(|_| "Missing ov_core_create.")?;
            let core_free: CoreFree = *lib
                .get::<CoreFree>(b"ov_core_free\0")
                .map_err(|_| "Missing ov_core_free.")?;
            let set_prop: Option<CoreSetProp> = lib
                .get::<CoreSetProp>(b"ov_core_set_property\0")
                .ok()
                .map(|sym| *sym);
            let get_devices: GetDevices = *lib
                .get::<GetDevices>(b"ov_core_get_available_devices\0")
                .map_err(|_| "Missing ov_core_get_available_devices.")?;
            let free_devices: FreeDevices = *lib
                .get::<FreeDevices>(b"ov_available_devices_free\0")
                .map_err(|_| "Missing ov_available_devices_free.")?;
            let read_model: ReadModel = *lib
                .get::<ReadModel>(b"ov_core_read_model\0")
                .map_err(|_| "Missing ov_core_read_model.")?;
            let compile_model: CompileModel = *lib
                .get::<CompileModel>(b"ov_core_compile_model\0")
                .map_err(|_| "Missing ov_core_compile_model.")?;
            let create_request: CreateRequest = *lib
                .get::<CreateRequest>(b"ov_compiled_model_create_infer_request\0")
                .map_err(|_| "Missing ov_compiled_model_create_infer_request.")?;
            let get_input: GetTensor = *lib
                .get::<GetTensor>(b"ov_infer_request_get_input_tensor\0")
                .map_err(|_| "Missing ov_infer_request_get_input_tensor.")?;
            let get_output: GetTensor = *lib
                .get::<GetTensor>(b"ov_infer_request_get_output_tensor\0")
                .map_err(|_| "Missing ov_infer_request_get_output_tensor.")?;
            let infer_fn: InferFn = *lib
                .get::<InferFn>(b"ov_infer_request_infer\0")
                .map_err(|_| "Missing ov_infer_request_infer.")?;
            let tensor_data: TensorData = *lib
                .get::<TensorData>(b"ov_tensor_data\0")
                .map_err(|_| "Missing ov_tensor_data.")?;
            let tensor_byte_size: TensorByteSize = *lib
                .get::<TensorByteSize>(b"ov_tensor_get_byte_size\0")
                .map_err(|_| "Missing ov_tensor_get_byte_size.")?;
            let tensor_free: FreeObj = *lib
                .get::<FreeObj>(b"ov_tensor_free\0")
                .map_err(|_| "Missing ov_tensor_free.")?;
            let request_free: FreeObj = *lib
                .get::<FreeObj>(b"ov_infer_request_free\0")
                .map_err(|_| "Missing ov_infer_request_free.")?;
            let compiled_free: FreeObj = *lib
                .get::<FreeObj>(b"ov_compiled_model_free\0")
                .map_err(|_| "Missing ov_compiled_model_free.")?;
            let model_free: FreeObj = *lib
                .get::<FreeObj>(b"ov_model_free\0")
                .map_err(|_| "Missing ov_model_free.")?;

            let mut core: *mut c_void = std::ptr::null_mut();
            if core_create(&mut core) != 0 || core.is_null() {
                return Err("ov_core_create failed.");
            }

            let mut npu = Self {
                _deps: deps,
                _lib: lib,
                core,
                model: std::ptr::null_mut(),
                compiled: std::ptr::null_mut(),
                request: std::ptr::null_mut(),
                in_tensor: std::ptr::null_mut(),
                out_tensor: std::ptr::null_mut(),
                in_ptr: std::ptr::null_mut(),
                out_ptr: std::ptr::null(),
                infer_fn,
                tensor_free,
                request_free,
                compiled_free,
                model_free,
                core_free,
            };

            // Verify OpenVINO actually exposes an NPU device.
            let mut devs = OvAvailableDevices {
                devices: std::ptr::null_mut(),
                size: 0,
            };
            if get_devices(npu.core, &mut devs) != 0 {
                return Err("ov_core_get_available_devices failed.");
            }
            let mut has_npu = false;
            if !devs.devices.is_null() {
                for i in 0..devs.size {
                    let p = *devs.devices.add(i);
                    if !p.is_null() {
                        let name = CStr::from_ptr(p).to_string_lossy();
                        if name == "NPU" || name.starts_with("NPU.") {
                            has_npu = true;
                            break;
                        }
                    }
                }
            }
            free_devices(&mut devs);
            if !has_npu {
                return Err("OpenVINO runtime loaded, but NPU device is not available.");
            }

            if let (Some(set_prop), Some(cache_dir)) = (set_prop, npu_cache_dir()) {
                if std::fs::create_dir_all(&cache_dir).is_ok() {
                    if let (Ok(key_c), Ok(val_c)) = (
                        CString::new("CACHE_DIR"),
                        CString::new(cache_dir.to_string_lossy().as_bytes()),
                    ) {
                        let _ = set_prop(npu.core, device_c.as_ptr(), key_c.as_ptr(), val_c.as_ptr());
                    }
                }
            }

            if read_model(npu.core, onnx_c.as_ptr(), std::ptr::null(), &mut npu.model) != 0
                || npu.model.is_null()
            {
                return Err("ov_core_read_model failed for segmentation ONNX.");
            }
            if compile_model(npu.core, npu.model, device_c.as_ptr(), 0, &mut npu.compiled) != 0
                || npu.compiled.is_null()
            {
                return Err("ov_core_compile_model failed on NPU.");
            }
            if create_request(npu.compiled, &mut npu.request) != 0 || npu.request.is_null() {
                return Err("ov_compiled_model_create_infer_request failed.");
            }
            if get_input(npu.request, &mut npu.in_tensor) != 0 || npu.in_tensor.is_null() {
                return Err("ov_infer_request_get_input_tensor failed.");
            }
            if get_output(npu.request, &mut npu.out_tensor) != 0 || npu.out_tensor.is_null() {
                return Err("ov_infer_request_get_output_tensor failed.");
            }

            let expected_in_bytes = (3 * MASK_HEIGHT * MASK_WIDTH * 4) as usize;
            let expected_out_bytes = (MASK_HEIGHT * MASK_WIDTH * 4) as usize;
            let mut in_bytes = 0usize;
            let mut out_bytes = 0usize;
            if tensor_byte_size(npu.in_tensor, &mut in_bytes) != 0
                || tensor_byte_size(npu.out_tensor, &mut out_bytes) != 0
                || in_bytes != expected_in_bytes
                || out_bytes != expected_out_bytes
            {
                return Err("Unexpected OpenVINO tensor byte sizes.");
            }

            let mut in_raw: *mut c_void = std::ptr::null_mut();
            let mut out_raw: *mut c_void = std::ptr::null_mut();
            if tensor_data(npu.in_tensor, &mut in_raw) != 0
                || tensor_data(npu.out_tensor, &mut out_raw) != 0
                || in_raw.is_null()
                || out_raw.is_null()
            {
                return Err("ov_tensor_data failed.");
            }
            npu.in_ptr = in_raw.cast::<f32>();
            npu.out_ptr = out_raw.cast::<f32>();

            // Synthetic inference smoke test before claiming NPU support.
            let in_slice = std::slice::from_raw_parts_mut(npu.in_ptr, (3 * MASK_HEIGHT * MASK_WIDTH) as usize);
            in_slice.fill(0.5);
            if (npu.infer_fn)(npu.request) != 0 {
                return Err("NPU synthetic inference failed.");
            }
            let out_slice = std::slice::from_raw_parts(npu.out_ptr, (MASK_HEIGHT * MASK_WIDTH) as usize);
            if out_slice.iter().any(|v| !v.is_finite() || *v < -0.01 || *v > 1.01) {
                return Err("NPU synthetic inference produced out-of-range mask.");
            }
            Ok(npu)
        }
    }

    fn infer_from_rgba(&mut self, rgba: &[u8], out_mask: &mut [f32]) -> Result<(), &'static str> {
        let fw = FRAME_WIDTH as usize;
        let fh = FRAME_HEIGHT as usize;
        let mw = MASK_WIDTH as usize;
        let mh = MASK_HEIGHT as usize;
        let plane = mw * mh;

        // Bilinear resize into OpenVINO NCHW [1, 3, 144, 256] float32 buffer.
        let in_buf = unsafe { std::slice::from_raw_parts_mut(self.in_ptr, plane * 3) };
        for my in 0..mh {
            let v = (my as f32 + 0.5) / mh as f32;
            let sy = v * fh as f32 - 0.5;
            let fy = sy.floor();
            let wy = sy - fy;
            let y0 = (fy as i32).clamp(0, fh as i32 - 1) as usize;
            let y1 = (fy as i32 + 1).clamp(0, fh as i32 - 1) as usize;
            for mx in 0..mw {
                let u = (mx as f32 + 0.5) / mw as f32;
                let sx = u * fw as f32 - 0.5;
                let fx = sx.floor();
                let wx = sx - fx;
                let x0 = (fx as i32).clamp(0, fw as i32 - 1) as usize;
                let x1 = (fx as i32 + 1).clamp(0, fw as i32 - 1) as usize;
                let p00 = (y0 * fw + x0) * 4;
                let p01 = (y0 * fw + x1) * 4;
                let p10 = (y1 * fw + x0) * 4;
                let p11 = (y1 * fw + x1) * 4;
                let dst = my * mw + mx;
                for c in 0..3 {
                    let top = rgba[p00 + c] as f32 * (1.0 - wx) + rgba[p01 + c] as f32 * wx;
                    let bot = rgba[p10 + c] as f32 * (1.0 - wx) + rgba[p11 + c] as f32 * wx;
                    in_buf[c * plane + dst] = (top * (1.0 - wy) + bot * wy) * (1.0 / 255.0);
                }
            }
        }

        let status = unsafe { (self.infer_fn)(self.request) };
        if status != 0 {
            return Err("NPU inference failed.");
        }
        let out_slice = unsafe { std::slice::from_raw_parts(self.out_ptr, plane) };
        out_mask.copy_from_slice(out_slice);
        Ok(())
    }
}

fn load_openvino_library(
    explicit: Option<&Path>,
) -> Result<(Vec<libloading::os::unix::Library>, libloading::Library), &'static str> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = explicit {
        candidates.push(path.to_path_buf());
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join(".local/lib/openvino/libopenvino_c.so"));
        candidates.push(home.join(".local/lib/libopenvino_c.so"));
    }
    candidates.push(PathBuf::from("/opt/intel/openvino/runtime/lib/intel64/libopenvino_c.so"));
    candidates.push(PathBuf::from("/usr/lib64/libopenvino_c.so"));
    candidates.push(PathBuf::from("/usr/local/lib/libopenvino_c.so"));
    candidates.push(PathBuf::from("libopenvino_c.so"));
    candidates.push(PathBuf::from("libopenvino_c.so.2"));

    for candidate in candidates {
        if let Some(dir) = candidate.parent().filter(|p| !p.as_os_str().is_empty()) {
            if !candidate.exists() {
                continue;
            }
            // Point Level Zero loader at the co-located Intel NPU user-space
            // driver when running from a user-local directory without LD_LIBRARY_PATH.
            let npu_driver = dir.join("libze_intel_npu.so.1");
            if npu_driver.exists() && std::env::var_os("ZE_ENABLE_ALT_DRIVERS").is_none() {
                unsafe {
                    std::env::set_var("ZE_ENABLE_ALT_DRIVERS", &npu_driver);
                }
            }
            let mut deps = Vec::new();
            for companion in [
                "libtbb.so.12",
                "libze_loader.so.1",
                "libopenvino_intel_npu_compiler.so",
                "libopenvino_intel_npu_compiler_loader.so",
                "libopenvino.so",
            ] {
                let comp_path = dir.join(companion);
                if comp_path.exists() {
                    if let Ok(handle) = unsafe {
                        libloading::os::unix::Library::open(
                            Some(&comp_path),
                            libc::RTLD_NOW | libc::RTLD_GLOBAL,
                        )
                    } {
                        deps.push(handle);
                    }
                }
            }
            if let Ok(lib) = unsafe {
                libloading::os::unix::Library::open(
                    Some(&candidate),
                    libc::RTLD_NOW | libc::RTLD_GLOBAL,
                )
            } {
                return Ok((deps, lib.into()));
            }
        } else if let Ok(lib) = unsafe { libloading::Library::new(&candidate) } {
            return Ok((Vec::new(), lib));
        }
    }
    Err("OpenVINO C runtime library (libopenvino_c.so) not found.")
}

fn npu_cache_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|base| base.join("teams-linux-rs/models/npu-cache"))
}

fn ensure_cached_onnx_model() -> Result<PathBuf, &'static str> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or("No cache directory available.")?;
    let dir = base.join("teams-linux-rs/models");
    let path = dir.join("selfie_segmenter_landscape.onnx");
    let up_to_date = std::fs::read(&path)
        .ok()
        .is_some_and(|existing| existing.as_slice() == ONNX_MODEL_BYTES);
    if !up_to_date {
        std::fs::create_dir_all(&dir).map_err(|_| "Failed to create model cache directory.")?;
        let tmp = path.with_extension("onnx.tmp");
        std::fs::write(&tmp, ONNX_MODEL_BYTES).map_err(|_| "Failed to write ONNX cache.")?;
        std::fs::rename(&tmp, &path).map_err(|_| "Failed to publish ONNX cache.")?;
    }
    Ok(path)
}

// ---------------------------------------------------------------------------
// Unified hybrid processor: NPU -> GPU -> CPU with automatic fallback
// ---------------------------------------------------------------------------

enum ActiveEngine {
    NpuWithGpu {
        npu: OpenVinoNpu,
        gpu: WgpuBlurPipeline,
        mask_buf: Vec<f32>,
    },
    NpuWithCpu {
        npu: OpenVinoNpu,
        cpu: CpuBlurPipeline,
        mask_buf: Vec<f32>,
    },
    Gpu(WgpuBlurPipeline),
    Cpu(CpuBlurPipeline),
}

impl ActiveEngine {
    fn backend(&self) -> BlurBackend {
        match self {
            Self::NpuWithGpu { .. } | Self::NpuWithCpu { .. } => BlurBackend::Npu,
            Self::Gpu(_) => BlurBackend::Gpu,
            Self::Cpu(_) => BlurBackend::Cpu,
        }
    }

    fn reset_temporal(&mut self) {
        match self {
            Self::NpuWithGpu { gpu, .. } | Self::Gpu(gpu) => gpu.reset_temporal(),
            Self::NpuWithCpu { cpu, .. } | Self::Cpu(cpu) => cpu.reset_temporal(),
        }
    }
}

pub struct BackgroundBlurProcessor {
    graph: Option<ModelGraph>,
    engine: Option<ActiveEngine>,
    failed: bool,
    last_enabled: bool,
    control: BlurControl,
}

impl BackgroundBlurProcessor {
    pub fn new(control: BlurControl) -> Self {
        Self {
            graph: None,
            engine: None,
            failed: false,
            last_enabled: false,
            control,
        }
    }

    /// Processes a single 640x480 RGBA frame in place when blur is enabled.
    /// Lazy-initializes hardware backends only on first activation.
    pub fn process_frame(&mut self, rgba: &mut [u8]) {
        let mode = self.control.mode();
        if !mode.is_enabled() {
            if self.last_enabled {
                if let Some(engine) = &mut self.engine {
                    engine.reset_temporal();
                }
                self.last_enabled = false;
            }
            return;
        }
        if rgba.len() != (FRAME_WIDTH * FRAME_HEIGHT * 4) as usize || self.failed {
            return;
        }
        if !self.last_enabled {
            if let Some(engine) = &mut self.engine {
                engine.reset_temporal();
            }
            self.last_enabled = true;
        }
        if self.engine.is_none() && !self.initialize() {
            self.failed = true;
            return;
        }

        let started = Instant::now();
        let backend = self.run_once(rgba, mode);
        if let Some(backend) = backend {
            self.control.set_active_backend(Some(backend));
            crate::live_trace::record(
                "video_blur_frame",
                started.elapsed().as_micros() as u64,
                backend.trace_code(),
                mode.as_u8() as usize,
            );
        }
    }

    fn initialize(&mut self) -> bool {
        let Ok(graph) = ModelGraph::load_embedded() else {
            return false;
        };
        let requested = std::env::var("TEAMS_BLUR_BACKEND").ok();
        let engine = select_engine(&graph, requested.as_deref());
        self.control.set_active_backend(Some(engine.backend()));
        crate::live_trace::record("video_blur_backend", 0, engine.backend().trace_code(), 0);
        self.graph = Some(graph);
        self.engine = Some(engine);
        true
    }

    fn run_once(&mut self, rgba: &mut [u8], mode: BackgroundBlur) -> Option<BlurBackend> {
        let graph = self.graph.as_ref()?;
        let engine = self.engine.as_mut()?;
        let result = match engine {
            ActiveEngine::NpuWithGpu { npu, gpu, mask_buf } => npu
                .infer_from_rgba(rgba, mask_buf)
                .and_then(|_| gpu.composite_with_external_mask(rgba, mask_buf, mode)),
            ActiveEngine::NpuWithCpu { npu, cpu, mask_buf } => npu
                .infer_from_rgba(rgba, mask_buf)
                .map(|_| cpu.compose_with_raw_mask(rgba, mask_buf, mode)),
            ActiveEngine::Gpu(gpu) => gpu.process_full_gpu(rgba, mode),
            ActiveEngine::Cpu(cpu) => {
                cpu.process(graph, rgba, mode);
                Ok(())
            }
        };
        if result.is_ok() {
            return Some(engine.backend());
        }

        // Runtime failure on NPU or GPU falls back cleanly to CPU without dropping frames.
        let mut cpu = CpuBlurPipeline::new(graph);
        cpu.process(graph, rgba, mode);
        self.engine = Some(ActiveEngine::Cpu(cpu));
        self.control.set_active_backend(Some(BlurBackend::Cpu));
        crate::live_trace::record("video_blur_backend", 0, BlurBackend::Cpu.trace_code(), 1);
        Some(BlurBackend::Cpu)
    }

    pub fn active_backend(&self) -> Option<BlurBackend> {
        self.engine.as_ref().map(ActiveEngine::backend)
    }
}

fn select_engine(graph: &ModelGraph, override_backend: Option<&str>) -> ActiveEngine {
    let pref = override_backend.map(|s| s.trim().to_ascii_lowercase());
    if pref.as_deref() == Some("cpu") {
        return ActiveEngine::Cpu(CpuBlurPipeline::new(graph));
    }
    if pref.as_deref() != Some("gpu") {
        if let Ok(npu) = OpenVinoNpu::probe_and_init() {
            let mask_buf = vec![0.0f32; (MASK_WIDTH * MASK_HEIGHT) as usize];
            return match WgpuBlurPipeline::init(graph) {
                Ok(gpu) => ActiveEngine::NpuWithGpu { npu, gpu, mask_buf },
                Err(_) => ActiveEngine::NpuWithCpu {
                    npu,
                    cpu: CpuBlurPipeline::new(graph),
                    mask_buf,
                },
            };
        }
    }
    if let Ok(gpu) = WgpuBlurPipeline::init(graph) {
        return ActiveEngine::Gpu(gpu);
    }
    ActiveEngine::Cpu(CpuBlurPipeline::new(graph))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_portrait_frame() -> Vec<u8> {
        // High-frequency textured background + smooth silhouette in center so blur
        // reduces background variance while preserving the foreground subject.
        let mut rgba = vec![0u8; (FRAME_WIDTH * FRAME_HEIGHT * 4) as usize];
        for y in 0..FRAME_HEIGHT {
            for x in 0..FRAME_WIDTH {
                let idx = ((y * FRAME_WIDTH + x) * 4) as usize;
                let cx = x as f32 - 320.0;
                let cy = y as f32 - 200.0;
                let in_head = (cx * cx) / (75.0 * 75.0) + (cy * cy) / (95.0 * 95.0) <= 1.0;
                let in_body = y >= 270 && (x as i32 - 320).abs() <= 145;
                if in_head {
                    rgba[idx] = 215;
                    rgba[idx + 1] = 175;
                    rgba[idx + 2] = 150;
                } else if in_body {
                    rgba[idx] = 45;
                    rgba[idx + 1] = 65;
                    rgba[idx + 2] = 115;
                } else {
                    let stripe = ((x / 6) + (y / 6)) % 2 == 0;
                    rgba[idx] = if stripe { 240 } else { 20 };
                    rgba[idx + 1] = if stripe { 240 } else { 30 };
                    rgba[idx + 2] = if stripe { 240 } else { 40 };
                }
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    #[test]
    fn embedded_model_loads_validates_and_plans_compact_arena() {
        let graph = ModelGraph::load_embedded().expect("embedded .sseg must parse");
        assert_eq!(graph.tensors[graph.input_idx].h, MASK_HEIGHT);
        assert_eq!(graph.tensors[graph.input_idx].w, MASK_WIDTH);
        assert_eq!(graph.tensors[graph.input_idx].c, 3);
        assert_eq!(graph.tensors[graph.output_idx].h, MASK_HEIGHT);
        assert_eq!(graph.tensors[graph.output_idx].w, MASK_WIDTH);
        assert_eq!(graph.tensors[graph.output_idx].c, 1);
        assert!(graph.ops.len() >= 90);
        // Liveness reuse keeps arena well under 2.5 MiB of float32.
        assert!(
            graph.arena_len * 4 < 2_500_000,
            "arena unexpectedly large: {} bytes",
            graph.arena_len * 4
        );
    }

    #[test]
    fn f16_decoder_handles_zero_subnormals_normals_and_signs() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xbc00), -1.0);
        assert!((f16_to_f32(0x3800) - 0.5).abs() < 1e-6);
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6);
        assert!(f16_to_f32(0x0001) > 0.0 && f16_to_f32(0x0001) < 1e-6);
    }

    #[test]
    fn blur_control_roundtrips_modes_and_unknown_serde_falls_back_to_off() {
        for mode in BackgroundBlur::ALL {
            let json = serde_json::to_string(&mode).unwrap();
            let parsed: BackgroundBlur = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, mode);
            assert_eq!(BackgroundBlur::from_u8(mode.as_u8()), mode);
        }
        let future: BackgroundBlur = serde_json::from_str(r#""cinematic_v9""#).unwrap();
        assert_eq!(future, BackgroundBlur::Off);
    }

    #[test]
    fn cpu_pipeline_produces_valid_mask_and_blurs_background_pixels() {
        let graph = ModelGraph::load_embedded().unwrap();
        let mut cpu = CpuBlurPipeline::new(&graph);
        let original = synthetic_portrait_frame();
        let mut blurred = original.clone();
        cpu.process(&graph, &mut blurred, BackgroundBlur::Standard);

        let out_off = graph.output_offset();
        let mask = &cpu.arena[out_off..out_off + (MASK_WIDTH * MASK_HEIGHT) as usize];
        assert!(mask.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 1.0));

        // Checkerboard background in top-left corner should soften significantly.
        let contrast = |buf: &[u8]| -> f32 {
            let mut sum = 0.0f32;
            let mut count = 0usize;
            for y in 16..96 {
                for x in 16..96 {
                    let a = ((y * FRAME_WIDTH + x) * 4) as usize;
                    let b = ((y * FRAME_WIDTH + x + 6) * 4) as usize;
                    sum += (buf[a] as f32 - buf[b] as f32).abs();
                    count += 1;
                }
            }
            sum / count as f32
        };
        let before = contrast(&original);
        let after = contrast(&blurred);
        assert!(
            after < before * 0.5,
            "background contrast should drop sharply (before={before:.1}, after={after:.1})"
        );
    }

    #[test]
    fn off_mode_never_initializes_backend_or_modifies_frame() {
        let control = BlurControl::new(BackgroundBlur::Off);
        let mut proc = BackgroundBlurProcessor::new(control.clone());
        let original = synthetic_portrait_frame();
        let mut frame = original.clone();
        proc.process_frame(&mut frame);
        assert_eq!(frame, original);
        assert!(proc.active_backend().is_none());
        assert!(control.active_backend().is_none());
    }

    #[test]
    #[ignore = "requires a local Vulkan/wgpu GPU adapter; run explicitly for GPU parity and benchmark"]
    fn gpu_matches_cpu_numerically_and_benchmarks_real_hardware() {
        let graph = ModelGraph::load_embedded().unwrap();
        let mut cpu = CpuBlurPipeline::new(&graph);
        let mut gpu = WgpuBlurPipeline::init(&graph).expect("GPU wgpu blur pipeline");
        eprintln!(
            "blur GPU adapter={} arena={} KiB weights={} KiB",
            gpu.adapter_name,
            graph.arena_len * 4 / 1024,
            graph.weights.len() * 4 / 1024
        );

        let frame = synthetic_portrait_frame();
        cpu.preprocess_rgba(&graph, &frame);
        let in_off = graph.input_offset();
        let input_nhwc = cpu.arena[in_off..in_off + (MASK_WIDTH * MASK_HEIGHT * 3) as usize].to_vec();
        cpu.run_network(&graph);
        let out_off = graph.output_offset();
        let cpu_mask = cpu.arena[out_off..out_off + (MASK_WIDTH * MASK_HEIGHT) as usize].to_vec();
        let gpu_mask = gpu.infer_mask_only(&input_nhwc).expect("gpu mask");

        assert_eq!(cpu_mask.len(), gpu_mask.len());
        let mut max_diff = 0.0f32;
        let mut mean_diff = 0.0f32;
        for (a, b) in cpu_mask.iter().zip(gpu_mask.iter()) {
            let d = (a - b).abs();
            max_diff = max_diff.max(d);
            mean_diff += d;
        }
        mean_diff /= cpu_mask.len() as f32;
        eprintln!("mask parity GPU vs CPU: max_diff={max_diff:.6} mean_diff={mean_diff:.6}");
        assert!(
            max_diff < 1e-3,
            "GPU and CPU network outputs diverged: max_diff={max_diff}"
        );

        // Benchmark GPU vs CPU full 640x480 frame processing (warmup + 30 frames GPU, 5 frames CPU).
        let mut work_gpu = frame.clone();
        for _ in 0..5 {
            work_gpu.copy_from_slice(&frame);
            gpu.process_full_gpu(&mut work_gpu, BackgroundBlur::Standard)
                .unwrap();
        }
        let mut gpu_times_us = Vec::with_capacity(30);
        for _ in 0..30 {
            work_gpu.copy_from_slice(&frame);
            let t0 = Instant::now();
            gpu.process_full_gpu(&mut work_gpu, BackgroundBlur::Standard)
                .unwrap();
            gpu_times_us.push(t0.elapsed().as_micros() as u64);
        }
        gpu_times_us.sort_unstable();

        let mut work_cpu = frame.clone();
        cpu.reset_temporal();
        cpu.process(&graph, &mut work_cpu, BackgroundBlur::Standard);
        let mut cpu_times_us = Vec::with_capacity(5);
        for _ in 0..5 {
            work_cpu.copy_from_slice(&frame);
            let t0 = Instant::now();
            cpu.process(&graph, &mut work_cpu, BackgroundBlur::Standard);
            cpu_times_us.push(t0.elapsed().as_micros() as u64);
        }
        cpu_times_us.sort_unstable();

        let mut gpu_strong_us = Vec::with_capacity(20);
        for _ in 0..20 {
            work_gpu.copy_from_slice(&frame);
            let t0 = Instant::now();
            gpu.process_full_gpu(&mut work_gpu, BackgroundBlur::Strong)
                .unwrap();
            gpu_strong_us.push(t0.elapsed().as_micros() as u64);
        }
        gpu_strong_us.sort_unstable();

        let mut npu_summary = String::from("UNAVAILABLE");
        if let Ok(mut npu) = OpenVinoNpu::probe_and_init() {
            let mut npu_mask = vec![0.0f32; (MASK_WIDTH * MASK_HEIGHT) as usize];
            npu.infer_from_rgba(&frame, &mut npu_mask).expect("npu mask");
            let mut npu_max_diff = 0.0f32;
            let mut npu_mean_diff = 0.0f32;
            for (a, b) in cpu_mask.iter().zip(npu_mask.iter()) {
                let d = (a - b).abs();
                npu_max_diff = npu_max_diff.max(d);
                npu_mean_diff += d;
            }
            npu_mean_diff /= cpu_mask.len() as f32;
            eprintln!(
                "mask parity NPU vs CPU: max_diff={npu_max_diff:.6} mean_diff={npu_mean_diff:.6}"
            );
            assert!(
                npu_mean_diff < 0.02,
                "NPU and CPU network outputs diverged: mean_diff={npu_mean_diff}"
            );

            // Warmup + benchmark 30 frames of full NPU segmentation + GPU blur/composite.
            let mut work_npu = frame.clone();
            for _ in 0..5 {
                work_npu.copy_from_slice(&frame);
                npu.infer_from_rgba(&work_npu, &mut npu_mask).unwrap();
                gpu.composite_with_external_mask(&mut work_npu, &npu_mask, BackgroundBlur::Standard)
                    .unwrap();
            }
            let mut npu_total_us = Vec::with_capacity(30);
            let mut npu_infer_us = Vec::with_capacity(30);
            for _ in 0..30 {
                work_npu.copy_from_slice(&frame);
                let t0 = Instant::now();
                npu.infer_from_rgba(&work_npu, &mut npu_mask).unwrap();
                let t_infer = t0.elapsed().as_micros() as u64;
                gpu.composite_with_external_mask(&mut work_npu, &npu_mask, BackgroundBlur::Standard)
                    .unwrap();
                npu_infer_us.push(t_infer);
                npu_total_us.push(t0.elapsed().as_micros() as u64);
            }
            npu_infer_us.sort_unstable();
            npu_total_us.sort_unstable();
            npu_summary = format!(
                "READY (infer p50={:.2}ms | total NPU+GPU blur p50={:.2}ms p95={:.2}ms)",
                npu_infer_us[npu_infer_us.len() / 2] as f64 / 1000.0,
                npu_total_us[npu_total_us.len() / 2] as f64 / 1000.0,
                npu_total_us[(npu_total_us.len() * 95) / 100] as f64 / 1000.0,
            );
        }

        eprintln!(
            "BENCHMARK (640x480): NPU={} | GPU Standard p50={:.2}ms p95={:.2}ms | GPU Strong p50={:.2}ms | CPU Standard p50={:.2}ms",
            npu_summary,
            gpu_times_us[gpu_times_us.len() / 2] as f64 / 1000.0,
            gpu_times_us[(gpu_times_us.len() * 95) / 100] as f64 / 1000.0,
            gpu_strong_us[gpu_strong_us.len() / 2] as f64 / 1000.0,
            cpu_times_us[cpu_times_us.len() / 2] as f64 / 1000.0,
        );
    }
}
