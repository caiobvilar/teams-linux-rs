#!/usr/bin/env bash
set -euo pipefail

# Build a single-file x86_64 Flatpak bundle from a compiled teams-linux-rs binary.
# Usage: scripts/build-flatpak.sh [binary-path] [output-flatpak]

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-${ROOT}/target/release/teams-linux-rs}"
OUTPUT="${2:-${ROOT}/dist/teams-linux-rs-x86_64.flatpak}"
APP_ID="io.github.gutopardini.TeamsLinux"
MANIFEST="${ROOT}/packaging/flatpak/${APP_ID}.yml"

if [[ ! -x "${BINARY}" ]]; then
    echo "Release binary not found or not executable: ${BINARY}" >&2
    exit 1
fi

STAGE="$(mktemp -d)"
chmod 0755 "${STAGE}"
trap 'rm -rf -- "${STAGE}"' EXIT

cp "${MANIFEST}" "${STAGE}/${APP_ID}.yml"
cp "${BINARY}" "${STAGE}/teams-linux-rs"
cp "${ROOT}/packaging/${APP_ID}.desktop" "${STAGE}/${APP_ID}.desktop"
cp "${ROOT}/packaging/${APP_ID}.metainfo.xml" "${STAGE}/${APP_ID}.metainfo.xml"
cp "${ROOT}/assets/teams-linux-rs.svg" "${STAGE}/teams-linux-rs.svg"
cp "${ROOT}/assets/teams-linux-rs.png" "${STAGE}/teams-linux-rs.png"

mkdir -p "$(dirname "${OUTPUT}")"
flatpak-builder \
    --user \
    --force-clean \
    --disable-rofiles-fuse \
    --state-dir="${STAGE}/state" \
    --repo="${STAGE}/repo" \
    "${STAGE}/build-dir" \
    "${STAGE}/${APP_ID}.yml"

flatpak build-bundle \
    "${STAGE}/repo" \
    "${OUTPUT}" \
    "${APP_ID}" \
    --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo

echo "Built Flatpak bundle: ${OUTPUT}"
