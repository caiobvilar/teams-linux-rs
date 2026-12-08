#!/usr/bin/env python3
"""Convert Google MediaPipe selfie_segmenter_landscape.tflite (Apache-2.0) into:
  1. assets/models/selfie_segmenter_landscape.sseg  (compact runtime graph + fp16 weights for wgpu/CPU)
  2. assets/models/selfie_segmenter_landscape.onnx  (standard opset-13 ONNX for OpenVINO NPU/GPU/CPU)

Zero third-party Python dependencies required (standard library only).
"""

import hashlib
import pathlib
import struct
import sys

MAGIC = b"SSEG0001"

OP_CONV2D = 1
OP_DEPTHWISE_CONV2D = 2
OP_GLOBAL_AVG_POOL = 3
OP_MUL_CHANNEL = 4
OP_ADD = 5
OP_RESIZE_BILINEAR = 6
OP_CONV_TRANSPOSE2X2 = 7
OP_ACTIVATION = 8

ACT_NONE = 0
ACT_RELU = 1
ACT_HARD_SWISH = 2
ACT_SIGMOID = 3

BUILTIN = {
    0: "ADD",
    3: "CONV_2D",
    4: "DEPTHWISE_CONV_2D",
    6: "DEQUANTIZE",
    14: "LOGISTIC",
    18: "MUL",
    19: "RELU",
    23: "RESIZE_BILINEAR",
    32: "CUSTOM",
    40: "MEAN",
    117: "HARD_SWISH",
}


class FlatBuf:
    def __init__(self, buf: bytes):
        self.buf = buf

    def u8(self, o: int) -> int:
        return self.buf[o]

    def i8(self, o: int) -> int:
        return struct.unpack_from("<b", self.buf, o)[0]

    def u16(self, o: int) -> int:
        return struct.unpack_from("<H", self.buf, o)[0]

    def i32(self, o: int) -> int:
        return struct.unpack_from("<i", self.buf, o)[0]

    def u32(self, o: int) -> int:
        return struct.unpack_from("<I", self.buf, o)[0]

    def table_field(self, tbl: int, idx: int) -> int:
        vt = tbl - self.i32(tbl)
        vt_len = self.u16(vt)
        off_pos = 4 + idx * 2
        if off_pos >= vt_len:
            return 0
        foff = self.u16(vt + off_pos)
        return tbl + foff if foff else 0

    def indirect(self, o: int) -> int:
        return o + self.u32(o)

    def string(self, o: int) -> str:
        if not o:
            return ""
        p = self.indirect(o)
        n = self.u32(p)
        return self.buf[p + 4 : p + 4 + n].decode("utf-8", errors="replace")

    def vec(self, o: int):
        if not o:
            return (0, 0)
        p = self.indirect(o)
        return (p + 4, self.u32(p))

    def vec_i32(self, o: int):
        p, n = self.vec(o)
        return [self.i32(p + i * 4) for i in range(n)]

    def vec_tables(self, o: int):
        p, n = self.vec(o)
        return [self.indirect(p + i * 4) for i in range(n)]

    def vec_bytes(self, o: int) -> bytes:
        p, n = self.vec(o)
        return self.buf[p : p + n]


def parse_tflite(data: bytes):
    fb = FlatBuf(data)
    root = fb.u32(0)

    opcodes = []
    for oc in fb.vec_tables(fb.table_field(root, 1)):
        f3 = fb.table_field(oc, 3)
        f0 = fb.table_field(oc, 0)
        code = fb.i32(f3) if f3 else (fb.i8(f0) if f0 else 0)
        if code == 0 and f0:
            code = fb.i8(f0)
        custom = fb.string(fb.table_field(oc, 1))
        opcodes.append((BUILTIN.get(code, f"OP_{code}"), custom))

    buffers = [
        fb.vec_bytes(fb.table_field(b, 0)) if fb.table_field(b, 0) else b""
        for b in fb.vec_tables(fb.table_field(root, 4))
    ]
    sg = fb.vec_tables(fb.table_field(root, 2))[0]

    tensors = []
    for i, t in enumerate(fb.vec_tables(fb.table_field(sg, 0))):
        shape = fb.vec_i32(fb.table_field(t, 0))
        f1 = fb.table_field(t, 1)
        ttype = fb.u8(f1) if f1 else 0
        f2 = fb.table_field(t, 2)
        buf_idx = fb.u32(f2) if f2 else 0
        name = fb.string(fb.table_field(t, 3))
        tensors.append(
            {
                "id": i,
                "shape": shape,
                "type": ttype,
                "buf": buffers[buf_idx],
                "name": name,
            }
        )

    sg_inputs = fb.vec_i32(fb.table_field(sg, 1))
    sg_outputs = fb.vec_i32(fb.table_field(sg, 2))
    assert len(sg_inputs) == 1 and len(sg_outputs) == 1

    raw_ops = []
    dequant_source = {}
    for op in fb.vec_tables(fb.table_field(sg, 3)):
        oc_idx = fb.u32(fb.table_field(op, 0)) if fb.table_field(op, 0) else 0
        oc_name, custom_name = opcodes[oc_idx]
        ins = fb.vec_i32(fb.table_field(op, 1))
        outs = fb.vec_i32(fb.table_field(op, 2))
        if oc_name == "DEQUANTIZE":
            src = tensors[ins[0]]
            assert src["type"] == 1 and len(src["buf"]) > 0
            dequant_source[outs[0]] = src
            continue

        opt_f = fb.table_field(op, 4)
        opt = fb.indirect(opt_f) if opt_f else 0
        attrs = {}
        if oc_name == "CONV_2D":
            attrs["pad_same"] = 1 if (fb.i8(fb.table_field(opt, 0)) if fb.table_field(opt, 0) else 0) == 0 else 0
            attrs["sw"] = fb.i32(fb.table_field(opt, 1)) if fb.table_field(opt, 1) else 1
            attrs["sh"] = fb.i32(fb.table_field(opt, 2)) if fb.table_field(opt, 2) else 1
        elif oc_name == "DEPTHWISE_CONV_2D":
            attrs["pad_same"] = 1 if (fb.i8(fb.table_field(opt, 0)) if fb.table_field(opt, 0) else 0) == 0 else 0
            attrs["sw"] = fb.i32(fb.table_field(opt, 1)) if fb.table_field(opt, 1) else 1
            attrs["sh"] = fb.i32(fb.table_field(opt, 2)) if fb.table_field(opt, 2) else 1
        elif oc_name == "CUSTOM":
            assert custom_name == "Convolution2DTransposeBias", f"Unexpected custom op: {custom_name}"
            co = fb.vec_bytes(fb.table_field(op, 5))
            pad_mode, sw, sh = struct.unpack("<3i", co)
            assert sw == 2 and sh == 2
            attrs["pad_same"] = 1
            attrs["sw"] = sw
            attrs["sh"] = sh

        raw_ops.append({"op": oc_name, "ins": ins, "outs": outs, "attrs": attrs})

    return tensors, dequant_source, sg_inputs[0], sg_outputs[0], raw_ops


def fuse_and_lower(tensors, dequant_source, input_id, output_id, raw_ops):
    # Count consumers of each activation tensor so we only fuse single-consumer activations.
    consumer_count = {}
    for op in raw_ops:
        for tid in op["ins"]:
            if tid not in dequant_source and len(tensors[tid]["buf"]) == 0:
                consumer_count[tid] = consumer_count.get(tid, 0) + 1

    # Fuse Conv/Depthwise/ConvTranspose followed by single-consumer Relu/HardSwish/Logistic
    act_map = {"RELU": ACT_RELU, "HARD_SWISH": ACT_HARD_SWISH, "LOGISTIC": ACT_SIGMOID}
    fused = []
    i = 0
    while i < len(raw_ops):
        cur = raw_ops[i]
        act = ACT_NONE
        out_id = cur["outs"][0]
        if (
            cur["op"] in ("CONV_2D", "DEPTHWISE_CONV_2D", "CUSTOM")
            and i + 1 < len(raw_ops)
            and raw_ops[i + 1]["op"] in act_map
            and raw_ops[i + 1]["ins"][0] == out_id
            and consumer_count.get(out_id, 0) == 1
        ):
            act = act_map[raw_ops[i + 1]["op"]]
            out_id = raw_ops[i + 1]["outs"][0]
            i += 2
        else:
            i += 1
        fused.append({**cur, "out": out_id, "act": act})

    # Re-index only active tensors (activation tensors referenced by fused ops)
    active_ids = []
    seen = set()
    def reg(tid):
        if tid not in seen:
            seen.add(tid)
            active_ids.append(tid)

    reg(input_id)
    for op in fused:
        if op["op"] in ("CONV_2D", "DEPTHWISE_CONV_2D", "CUSTOM"):
            reg(op["ins"][0])
        elif op["op"] in ("ADD", "MUL"):
            reg(op["ins"][0])
            reg(op["ins"][1])
        else:
            reg(op["ins"][0])
        reg(op["out"])
    reg(output_id)

    tid_to_idx = {tid: idx for idx, tid in enumerate(active_ids)}
    act_tensors = []
    for tid in active_ids:
        shape = tensors[tid]["shape"]
        assert len(shape) == 4 and shape[0] == 1, f"Unexpected shape {shape}"
        act_tensors.append((shape[1], shape[2], shape[3]))  # (H, W, C)

    # Pack fp16 weights sequentially
    weights_u16 = bytearray()
    def add_weights_fp16(tid):
        src = dequant_source[tid]
        off = len(weights_u16) // 2
        weights_u16.extend(src["buf"])
        return off, src["shape"], src["buf"]

    ops_out = []
    onnx_nodes_meta = []
    for op in fused:
        name = op["op"]
        in0 = tid_to_idx[op["ins"][0]]
        in1 = 0
        out = tid_to_idx[op["out"]]
        w_off = 0
        b_off = 0
        kh = kw = sh = sw = pad_same = 0
        act = op["act"]

        if name == "CONV_2D":
            kind = OP_CONV2D
            w_off, w_shape, w_buf = add_weights_fp16(op["ins"][1])
            b_off, b_shape, b_buf = add_weights_fp16(op["ins"][2])
            _, kh, kw, _ = w_shape
            sh, sw = op["attrs"]["sh"], op["attrs"]["sw"]
            pad_same = op["attrs"]["pad_same"]
            onnx_nodes_meta.append(("CONV_2D", in0, out, w_shape, w_buf, b_shape, b_buf, sh, sw, pad_same, act))
        elif name == "DEPTHWISE_CONV_2D":
            kind = OP_DEPTHWISE_CONV2D
            w_off, w_shape, w_buf = add_weights_fp16(op["ins"][1])
            b_off, b_shape, b_buf = add_weights_fp16(op["ins"][2])
            _, kh, kw, _ = w_shape
            sh, sw = op["attrs"]["sh"], op["attrs"]["sw"]
            pad_same = op["attrs"]["pad_same"]
            onnx_nodes_meta.append(("DEPTHWISE_CONV_2D", in0, out, w_shape, w_buf, b_shape, b_buf, sh, sw, pad_same, act))
        elif name == "CUSTOM":
            kind = OP_CONV_TRANSPOSE2X2
            w_off, w_shape, w_buf = add_weights_fp16(op["ins"][1])
            b_off, b_shape, b_buf = add_weights_fp16(op["ins"][2])
            _, kh, kw, _ = w_shape
            sh, sw = 2, 2
            pad_same = 1
            onnx_nodes_meta.append(("CONV_TRANSPOSE", in0, out, w_shape, w_buf, b_shape, b_buf, sh, sw, pad_same, act))
        elif name == "MEAN":
            kind = OP_GLOBAL_AVG_POOL
            onnx_nodes_meta.append(("GAP", in0, out))
        elif name == "MUL":
            kind = OP_MUL_CHANNEL
            in1 = tid_to_idx[op["ins"][1]]
            onnx_nodes_meta.append(("MUL", in0, in1, out))
        elif name == "ADD":
            kind = OP_ADD
            in1 = tid_to_idx[op["ins"][1]]
            onnx_nodes_meta.append(("ADD", in0, in1, out))
        elif name == "RESIZE_BILINEAR":
            kind = OP_RESIZE_BILINEAR
            onnx_nodes_meta.append(("RESIZE", in0, out))
        elif name in act_map:
            kind = OP_ACTIVATION
            act = act_map[name]
            onnx_nodes_meta.append(("ACT", in0, out, act))
        else:
            raise ValueError(f"Unsupported op: {name}")

        ops_out.append((kind, in0, in1, out, w_off, b_off, kh, kw, sh, sw, pad_same, act))

    return act_tensors, tid_to_idx[input_id], tid_to_idx[output_id], ops_out, bytes(weights_u16), onnx_nodes_meta


def write_sseg(path: pathlib.Path, act_tensors, input_idx, output_idx, ops_out, weights_u16: bytes):
    in_h, in_w, in_c = act_tensors[input_idx]
    assert (in_h, in_w, in_c) == (144, 256, 3)
    out = bytearray()
    # Header: magic(8), input_w(u32), input_h(u32), num_tensors(u32), input_idx(u32), output_idx(u32), num_ops(u32), num_weights_f16(u32)
    out.extend(MAGIC)
    out.extend(
        struct.pack(
            "<7I",
            in_w,
            in_h,
            len(act_tensors),
            input_idx,
            output_idx,
            len(ops_out),
            len(weights_u16) // 2,
        )
    )
    for h, w, c in act_tensors:
        out.extend(struct.pack("<3I", h, w, c))
    for op in ops_out:
        # kind(u8), act(u8), pad_same(u8), reserved(u8), in0(u16), in1(u16), out(u16), kh(u8), kw(u8), sh(u8), sw(u8), reserved(u16), w_off(u32), b_off(u32)
        kind, in0, in1, out_i, w_off, b_off, kh, kw, sh, sw, pad_same, act = op
        out.extend(
            struct.pack(
                "<BBBBHHHBBBBHII",
                kind,
                act,
                pad_same,
                0,
                in0,
                in1,
                out_i,
                kh,
                kw,
                sh,
                sw,
                0,
                w_off,
                b_off,
            )
        )
    out.extend(weights_u16)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(out)


# --- Minimal Protobuf serializer for ONNX opset 13 ---
def pb_varint(v: int) -> bytes:
    if v < 0:
        v &= (1 << 64) - 1
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)

def pb_key(field: int, wire: int) -> bytes:
    return pb_varint((field << 3) | wire)

def pb_int(field: int, v: int) -> bytes:
    return pb_key(field, 0) + pb_varint(v)

def pb_bytes(field: int, b: bytes) -> bytes:
    return pb_key(field, 2) + pb_varint(len(b)) + b

def pb_str(field: int, s: str) -> bytes:
    return pb_bytes(field, s.encode("utf-8"))

def pb_attr_ints(name: str, vals) -> bytes:
    # AttributeProto (proto2): 1:name, 8:ints(repeated int64, unpacked), 20:type=7 (INTS)
    body = pb_str(1, name) + pb_int(20, 7)
    body += b"".join(pb_int(8, v) for v in vals)
    return body

def pb_attr_int(name: str, val: int) -> bytes:
    return pb_str(1, name) + pb_int(20, 2) + pb_int(3, val)

def pb_attr_str(name: str, val: str) -> bytes:
    return pb_str(1, name) + pb_int(20, 3) + pb_str(4, val)

def pb_tensor_f32(name: str, dims, floats_bytes: bytes) -> bytes:
    # TensorProto: 1:dims(repeated int64), 2:data_type(1=FLOAT), 8:name, 9:raw_data
    body = b"".join(pb_int(1, d) for d in dims)
    body += pb_int(2, 1) + pb_str(8, name) + pb_bytes(9, floats_bytes)
    return body

def pb_tensor_i64(name: str, dims, vals) -> bytes:
    body = b"".join(pb_int(1, d) for d in dims)
    body += pb_int(2, 7) + pb_str(8, name)
    body += pb_bytes(9, struct.pack(f"<{len(vals)}q", *vals))
    return body

def pb_value_info_f32(name: str, dims) -> bytes:
    # ValueInfoProto: 1:name, 2:type(TypeProto { 1:tensor_type { 1:elem_type=1, 2:shape { 1:dim { 1:dim_value } } } })
    shape = b"".join(pb_bytes(1, pb_int(1, d)) for d in dims)
    tensor_type = pb_int(1, 1) + pb_bytes(2, shape)
    type_proto = pb_bytes(1, tensor_type)
    return pb_str(1, name) + pb_bytes(2, type_proto)

def pb_node(op_type: str, inputs, outputs, attrs=(), name: str = "") -> bytes:
    body = b"".join(pb_str(1, x) for x in inputs)
    body += b"".join(pb_str(2, x) for x in outputs)
    if name:
        body += pb_str(3, name)
    body += pb_str(4, op_type)
    body += b"".join(pb_bytes(5, a) for a in attrs)
    return body

def fp16_bytes_to_f32_list(buf: bytes):
    n = len(buf) // 2
    return list(struct.unpack(f"<{n}e", buf))

def compute_same_pads(in_h, in_w, kh, kw, sh, sw):
    out_h = (in_h + sh - 1) // sh
    out_w = (in_w + sw - 1) // sw
    pad_h = max(0, (out_h - 1) * sh + kh - in_h)
    pad_w = max(0, (out_w - 1) * sw + kw - in_w)
    pt = pad_h // 2
    pb = pad_h - pt
    pl = pad_w // 2
    pr = pad_w - pl
    return [pt, pl, pb, pr]


def write_onnx(path: pathlib.Path, act_tensors, input_idx, output_idx, onnx_nodes_meta):
    # Standard NCHW ONNX opset 13: input [1, 3, 144, 256], output [1, 1, 144, 256]
    def tname(idx):
        return f"t{idx}"

    nodes = []
    initializers = []
    nid = 0

    def emit_act(act_code, src_name, dst_name):
        nonlocal nid
        nid += 1
        if act_code == ACT_RELU:
            nodes.append(pb_node("Relu", [src_name], [dst_name], name=f"n{nid}"))
        elif act_code == ACT_HARD_SWISH:
            nodes.append(pb_node("HardSwish", [src_name], [dst_name], name=f"n{nid}"))
        elif act_code == ACT_SIGMOID:
            nodes.append(pb_node("Sigmoid", [src_name], [dst_name], name=f"n{nid}"))

    for item in onnx_nodes_meta:
        kind = item[0]
        nid += 1
        if kind == "CONV_2D":
            _, in0, out, w_shape, w_buf, b_shape, b_buf, sh, sw, pad_same, act = item
            oc, kh, kw, ic = w_shape
            # OHWI -> OIHW
            vals = fp16_bytes_to_f32_list(w_buf)
            oihw = [0.0] * len(vals)
            for o in range(oc):
                for y in range(kh):
                    for x in range(kw):
                        for c in range(ic):
                            oihw[((o * ic + c) * kh + y) * kw + x] = vals[((o * kh + y) * kw + x) * ic + c]
            w_name = f"w_{nid}"
            b_name = f"b_{nid}"
            initializers.append(pb_tensor_f32(w_name, [oc, ic, kh, kw], struct.pack(f"<{len(oihw)}f", *oihw)))
            bvals = fp16_bytes_to_f32_list(b_buf)
            initializers.append(pb_tensor_f32(b_name, [oc], struct.pack(f"<{len(bvals)}f", *bvals)))

            in_h, in_w, _ = act_tensors[in0]
            pads = compute_same_pads(in_h, in_w, kh, kw, sh, sw) if pad_same else [0, 0, 0, 0]
            conv_out = tname(out) if act == ACT_NONE else f"{tname(out)}_pre"
            attrs = [
                pb_attr_ints("kernel_shape", [kh, kw]),
                pb_attr_ints("strides", [sh, sw]),
                pb_attr_ints("pads", pads),
            ]
            nodes.append(pb_node("Conv", [tname(in0), w_name, b_name], [conv_out], attrs, name=f"n{nid}"))
            if act != ACT_NONE:
                emit_act(act, conv_out, tname(out))

        elif kind == "DEPTHWISE_CONV_2D":
            _, in0, out, w_shape, w_buf, b_shape, b_buf, sh, sw, pad_same, act = item
            _, kh, kw, c = w_shape
            # 1HWC -> C1HW (groups=C)
            vals = fp16_bytes_to_f32_list(w_buf)
            c1hw = [0.0] * len(vals)
            for y in range(kh):
                for x in range(kw):
                    for ch in range(c):
                        c1hw[(ch * kh + y) * kw + x] = vals[(y * kw + x) * c + ch]
            w_name = f"w_{nid}"
            b_name = f"b_{nid}"
            initializers.append(pb_tensor_f32(w_name, [c, 1, kh, kw], struct.pack(f"<{len(c1hw)}f", *c1hw)))
            bvals = fp16_bytes_to_f32_list(b_buf)
            initializers.append(pb_tensor_f32(b_name, [c], struct.pack(f"<{len(bvals)}f", *bvals)))

            in_h, in_w, _ = act_tensors[in0]
            pads = compute_same_pads(in_h, in_w, kh, kw, sh, sw) if pad_same else [0, 0, 0, 0]
            conv_out = tname(out) if act == ACT_NONE else f"{tname(out)}_pre"
            attrs = [
                pb_attr_ints("kernel_shape", [kh, kw]),
                pb_attr_ints("strides", [sh, sw]),
                pb_attr_ints("pads", pads),
                pb_attr_int("group", c),
            ]
            nodes.append(pb_node("Conv", [tname(in0), w_name, b_name], [conv_out], attrs, name=f"n{nid}"))
            if act != ACT_NONE:
                emit_act(act, conv_out, tname(out))

        elif kind == "CONV_TRANSPOSE":
            _, in0, out, w_shape, w_buf, b_shape, b_buf, sh, sw, pad_same, act = item
            oc, kh, kw, ic = w_shape
            # TFLite OHWI -> ONNX ConvTranspose IOHW
            vals = fp16_bytes_to_f32_list(w_buf)
            iohw = [0.0] * len(vals)
            for o in range(oc):
                for y in range(kh):
                    for x in range(kw):
                        for c in range(ic):
                            iohw[((c * oc + o) * kh + y) * kw + x] = vals[((o * kh + y) * kw + x) * ic + c]
            w_name = f"w_{nid}"
            b_name = f"b_{nid}"
            initializers.append(pb_tensor_f32(w_name, [ic, oc, kh, kw], struct.pack(f"<{len(iohw)}f", *iohw)))
            bvals = fp16_bytes_to_f32_list(b_buf)
            initializers.append(pb_tensor_f32(b_name, [oc], struct.pack(f"<{len(bvals)}f", *bvals)))

            conv_out = tname(out) if act == ACT_NONE else f"{tname(out)}_pre"
            attrs = [
                pb_attr_ints("kernel_shape", [kh, kw]),
                pb_attr_ints("strides", [sh, sw]),
                pb_attr_ints("pads", [0, 0, 0, 0]),
            ]
            nodes.append(pb_node("ConvTranspose", [tname(in0), w_name, b_name], [conv_out], attrs, name=f"n{nid}"))
            if act != ACT_NONE:
                emit_act(act, conv_out, tname(out))

        elif kind == "GAP":
            _, in0, out = item
            nodes.append(pb_node("GlobalAveragePool", [tname(in0)], [tname(out)], name=f"n{nid}"))

        elif kind == "MUL":
            _, in0, in1, out = item
            nodes.append(pb_node("Mul", [tname(in0), tname(in1)], [tname(out)], name=f"n{nid}"))

        elif kind == "ADD":
            _, in0, in1, out = item
            nodes.append(pb_node("Add", [tname(in0), tname(in1)], [tname(out)], name=f"n{nid}"))

        elif kind == "RESIZE":
            _, in0, out = item
            oh, ow, oc = act_tensors[out]
            sizes_name = f"sizes_{nid}"
            initializers.append(pb_tensor_i64(sizes_name, [4], [1, oc, oh, ow]))
            attrs = [
                pb_attr_str("mode", "linear"),
                pb_attr_str("coordinate_transformation_mode", "half_pixel"),
            ]
            nodes.append(pb_node("Resize", [tname(in0), "", "", sizes_name], [tname(out)], attrs, name=f"n{nid}"))

        elif kind == "ACT":
            _, in0, out, act = item
            emit_act(act, tname(in0), tname(out))

    in_h, in_w, in_c = act_tensors[input_idx]
    out_h, out_w, out_c = act_tensors[output_idx]
    graph = b"".join(pb_bytes(1, n) for n in nodes)
    graph += pb_str(2, "selfie_segmenter_landscape")
    graph += b"".join(pb_bytes(5, init) for init in initializers)
    graph += pb_bytes(11, pb_value_info_f32(tname(input_idx), [1, in_c, in_h, in_w]))
    graph += pb_bytes(12, pb_value_info_f32(tname(output_idx), [1, out_c, out_h, out_w]))

    # ModelProto: 1:ir_version=7, 2:producer_name, 7:graph, 8:opset_import(version=14 for HardSwish)
    opset = pb_int(2, 14)
    model = pb_int(1, 7) + pb_str(2, "teams-linux-rs") + pb_bytes(7, graph) + pb_bytes(8, opset)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(model)


def main():
    if len(sys.argv) < 2:
        print("Usage: export-blur-model.py <selfie_segmenter_landscape.tflite> [out_dir]", file=sys.stderr)
        sys.exit(2)
    src = pathlib.Path(sys.argv[1])
    out_dir = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else pathlib.Path("assets/models")
    raw = src.read_bytes()
    tensors, dequant_source, input_id, output_id, raw_ops = parse_tflite(raw)
    act_tensors, in_idx, out_idx, ops_out, weights_u16, onnx_meta = fuse_and_lower(
        tensors, dequant_source, input_id, output_id, raw_ops
    )

    sseg_path = out_dir / "selfie_segmenter_landscape.sseg"
    onnx_path = out_dir / "selfie_segmenter_landscape.onnx"
    write_sseg(sseg_path, act_tensors, in_idx, out_idx, ops_out, weights_u16)
    write_onnx(onnx_path, act_tensors, in_idx, out_idx, onnx_meta)

    print(f"Source TFLite sha256: {hashlib.sha256(raw).hexdigest()}")
    print(f"Tensors: {len(act_tensors)}, Fused ops: {len(ops_out)}, Weights f16: {len(weights_u16)//2}")
    print(f"Wrote {sseg_path} ({sseg_path.stat().st_size} bytes, sha256={hashlib.sha256(sseg_path.read_bytes()).hexdigest()[:16]})")
    print(f"Wrote {onnx_path} ({onnx_path.stat().st_size} bytes, sha256={hashlib.sha256(onnx_path.read_bytes()).hexdigest()[:16]})")


if __name__ == "__main__":
    main()
