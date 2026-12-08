#!/usr/bin/env bash
set -euo pipefail

# Install user-space Intel NPU driver + Level Zero loader + OpenVINO 2026.5 C runtime
# into ~/.local/lib/openvino without modifying system directories or requiring root.

DEST="${1:-${HOME}/.local/lib/openvino}"
CACHE_BASE="${XDG_CACHE_HOME:-${HOME}/.cache}/teams-linux/npu-runtime-dl"
mkdir -p "$CACHE_BASE" "$DEST"

LEVEL_ZERO_URL="https://github.com/oneapi-src/level-zero/releases/download/v1.36.0/libze1_1.36.0%2Bu24.04_amd64.deb"
NPU_DRIVER_URL="https://github.com/intel/linux-npu-driver/releases/download/v1.39.1/linux-npu-driver-v1.39.1.20261119-44517102376-ubuntu2404.tar.gz"
OPENVINO_URL="https://storage.openvinotoolkit.org/repositories/openvino/packages/2026.5/linux/openvino_toolkit_rhel9_2026.5.0.23836.73088206582_x86_64.tgz"

fetch() {
    local url="$1" out="$2"
    if [[ ! -f "$out" ]]; then
        curl --fail --location --retry 2 --silent --show-error "$url" -o "$out.tmp"
        mv "$out.tmp" "$out"
    fi
}

fetch "$LEVEL_ZERO_URL" "$CACHE_BASE/libze1.deb"
fetch "$NPU_DRIVER_URL" "$CACHE_BASE/npu-driver.tar.gz"
fetch "$OPENVINO_URL" "$CACHE_BASE/openvino.tgz"

WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT
mkdir -p "$WORK/ze" "$WORK/npu" "$WORK/ov"

(cd "$WORK/ze" && ar x "$CACHE_BASE/libze1.deb" && tar -xf data.tar.*)
cp -a "$WORK/ze"/usr/lib/x86_64-linux-gnu/libze_loader.so* "$DEST/"

tar -xzf "$CACHE_BASE/npu-driver.tar.gz" -C "$WORK/npu"
for deb in "$WORK/npu"/*.deb; do
    case "$(basename "$deb")" in
        *fw*|*dev*|*validation*) continue ;;
    esac
    sub="$WORK/npu/$(basename "$deb" .deb)"
    mkdir -p "$sub"
    (cd "$sub" && ar x "$deb" && tar -xf data.tar.*)
    find "$sub/usr" -name "*.so*" -exec cp -a {} "$DEST/" \; 2>/dev/null || true
done

tar -xzf "$CACHE_BASE/openvino.tgz" -C "$WORK/ov"
OV_LIB="$(find "$WORK/ov" -type d -path "*/runtime/lib/intel64" | head -n 1)"
cp -a "$OV_LIB"/libopenvino.so* "$DEST/"
cp -a "$OV_LIB"/libopenvino_c.so* "$DEST/"
cp -a "$OV_LIB"/libopenvino_intel_npu_plugin.so* "$DEST/"
cp -a "$OV_LIB"/libopenvino_onnx_frontend.so* "$DEST/"

OV_TBB="$(find "$WORK/ov" -type d -path "*/runtime/3rdparty/tbb/lib" | head -n 1 || true)"
if [[ -n "$OV_TBB" ]]; then
    cp -a "$OV_TBB"/libtbb*.so* "$DEST/" 2>/dev/null || true
fi

printf 'Installed OpenVINO + Intel NPU user-space runtime into %s\n' "$DEST"
