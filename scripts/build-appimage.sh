#!/usr/bin/env bash
set -euo pipefail

# Build an x86_64 AppImage from a compiled teams-linux-rs release binary.
# Usage: scripts/build-appimage.sh [binary-path] [output-appimage]

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-${ROOT}/target/release/teams-linux-rs}"
OUTPUT="${2:-${ROOT}/dist/teams-linux-rs-x86_64.AppImage}"
APP_ID="io.github.gutopardini.TeamsLinux"

if [[ ! -x "${BINARY}" ]]; then
    echo "Release binary not found or not executable: ${BINARY}" >&2
    exit 1
fi

APPIMAGETOOL="${APPIMAGETOOL:-appimagetool}"
if ! command -v "${APPIMAGETOOL}" >/dev/null 2>&1 && [[ ! -x "${APPIMAGETOOL}" ]]; then
    echo "appimagetool not found (set APPIMAGETOOL or add it to PATH)" >&2
    exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf -- "${STAGE}"' EXIT
APPDIR="${STAGE}/AppDir"

install -Dm755 "${BINARY}" "${APPDIR}/usr/bin/teams-linux-rs"
install -Dm644 "${ROOT}/packaging/${APP_ID}.desktop" "${APPDIR}/${APP_ID}.desktop"
install -Dm644 "${ROOT}/packaging/${APP_ID}.desktop" "${APPDIR}/usr/share/applications/${APP_ID}.desktop"
install -Dm644 "${ROOT}/packaging/${APP_ID}.metainfo.xml" "${APPDIR}/usr/share/metainfo/${APP_ID}.metainfo.xml"
install -Dm644 "${ROOT}/assets/teams-linux-rs.png" "${APPDIR}/${APP_ID}.png"
install -Dm644 "${ROOT}/assets/teams-linux-rs.png" "${APPDIR}/usr/share/icons/hicolor/256x256/apps/${APP_ID}.png"
install -Dm644 "${ROOT}/assets/teams-linux-rs.svg" "${APPDIR}/usr/share/icons/hicolor/scalable/apps/${APP_ID}.svg"
ln -sf "${APP_ID}.png" "${APPDIR}/.DirIcon"

cat > "${APPDIR}/AppRun" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(dirname "$(readlink -f "$0")")"
export TEAMS_LINUX_WEBRTC_AV="${TEAMS_LINUX_WEBRTC_AV:-1}"
exec "${HERE}/usr/bin/teams-linux-rs" "$@"
EOF
chmod 0755 "${APPDIR}/AppRun"

mkdir -p "$(dirname "${OUTPUT}")"
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "${APPIMAGETOOL}" --no-appstream "${APPDIR}" "${OUTPUT}"
chmod 0755 "${OUTPUT}"
echo "Built AppImage: ${OUTPUT}"
