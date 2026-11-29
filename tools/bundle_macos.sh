#!/usr/bin/env bash
# Builds a standalone macOS "Anvil Scribe.app" bundle in target/bundle/
# with a programmatically generated AnvilScribe.icns icon and validated Info.plist.
#
# Usage:
#   tools/bundle_macos.sh [--skip-build] [--install]

set -euo pipefail

usage() {
  cat <<'EOF'
Usage: tools/bundle_macos.sh [OPTIONS]

Build target/bundle/Anvil Scribe.app for macOS with a generated app icon.

Options:
  --skip-build   Reuse an existing target/release/anvil-scribe binary
  --install      Copy the built bundle to /Applications/Anvil Scribe.app
  -h, --help     Show this help message
EOF
}

SKIP_BUILD=0
INSTALL_APP=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --install)
      INSTALL_APP=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "Error: tools/bundle_macos.sh requires macOS (Darwin)." >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

APP_VERSION="$(python3 -c '
import pathlib, re
in_pkg = False
for line in pathlib.Path("Cargo.toml").read_text(encoding="utf-8").splitlines():
    s = line.strip()
    if s.startswith("["):
        in_pkg = (s == "[package]")
        continue
    if in_pkg:
        m = re.match(r"^version\s*=\s*\"([^\"]+)\"", s)
        if m:
            print(m.group(1))
            raise SystemExit(0)
raise SystemExit("Could not find [package] version in Cargo.toml")
')"
if [[ ! "${APP_VERSION}" =~ ^[0-9A-Za-z._+-]+$ ]]; then
  echo "Error: invalid package version '${APP_VERSION}' in Cargo.toml" >&2
  exit 1
fi

if [[ "${SKIP_BUILD}" -eq 0 ]]; then
  echo "Building release binary (anvil-scribe ${APP_VERSION})..."
  cargo build --release
fi

BIN_PATH="${REPO_ROOT}/target/release/anvil-scribe"
if [[ ! -x "${BIN_PATH}" ]]; then
  echo "Error: release binary not found at ${BIN_PATH}. Run without --skip-build." >&2
  exit 1
fi

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/anvil-scribe-bundle.XXXXXX")"
trap 'rm -rf "${WORK_DIR}"' EXIT

MASTER_PNG="${WORK_DIR}/icon_1024.png"
ICONSET_DIR="${WORK_DIR}/AnvilScribe.iconset"
ICNS_PATH="${WORK_DIR}/AnvilScribe.icns"
mkdir -p "${ICONSET_DIR}"

echo "Generating AnvilScribe.icns (1024x1024 squircle + Forge Amber mark)..."
python3 - "${MASTER_PNG}" <<'PY'
import math
import struct
import sys
import zlib

out_path = sys.argv[1]
SIZE = 1024
HALF = SIZE / 2.0
# macOS icon canvas margin (~10% padding inside 1024px grid)
RADIUS = 412.0
BORDER_INNER = 398.0

def clamp01(v: float) -> float:
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)

def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = clamp01((x - edge0) / (edge1 - edge0))
    return t * t * (3.0 - 2.0 * t)

def point_in_poly(px: float, py: float, poly) -> bool:
    inside = False
    n = len(poly)
    j = n - 1
    for i in range(n):
        xi, yi = poly[i]
        xj, yj = poly[j]
        if ((yi > py) != (yj > py)) and (px < (xj - xi) * (py - yi) / (yj - yi + 1e-12) + xi):
            inside = not inside
        j = i
    return inside

def dist_to_segment(px: float, py: float, ax: float, ay: float, bx: float, by: float) -> float:
    vx, vy = bx - ax, by - ay
    wx, wy = px - ax, py - ay
    c1 = vx * wx + vy * wy
    if c1 <= 0.0:
        return math.hypot(px - ax, py - ay)
    c2 = vx * vx + vy * vy
    if c2 <= c1:
        return math.hypot(px - bx, py - by)
    t = c1 / c2
    return math.hypot(px - (ax + t * vx), py - (ay + t * vy))

def signed_poly_dist(px: float, py: float, poly) -> float:
    d = 1e9
    n = len(poly)
    for i in range(n):
        ax, ay = poly[i]
        bx, by = poly[(i + 1) % n]
        seg_d = dist_to_segment(px, py, ax, ay, bx, by)
        if seg_d < d:
            d = seg_d
    return -d if point_in_poly(px, py, poly) else d

# Stylized geometric Anvil silhouette in normalized coordinates [-1, 1]
ANVIL_TOP = [
    (-0.58, -0.26),
    (0.56, -0.26),
    (0.56, -0.09),
    (0.32, -0.04),
    (0.24, 0.06),
    (-0.22, 0.06),
    (-0.26, -0.05),
    (-0.46, -0.10),
    (-0.58, -0.19),
]
ANVIL_WAIST = [
    (-0.20, 0.04),
    (0.22, 0.04),
    (0.28, 0.25),
    (-0.26, 0.25),
]
ANVIL_BASE = [
    (-0.42, 0.22),
    (0.44, 0.22),
    (0.48, 0.36),
    (-0.46, 0.36),
]

rows = []
for y in range(SIZE):
    ny = (y + 0.5 - HALF) / RADIUS
    ay = abs(ny)
    ay5 = ay ** 5.0
    # Vertical background gradient factor [0 top .. 1 bottom]
    grad_y = clamp01((ny + 1.0) * 0.5)
    row = bytearray(SIZE * 4)
    row_offset = 0

    for x in range(SIZE):
        nx = (x + 0.5 - HALF) / RADIUS
        ax = abs(nx)
        # Superellipse squircle distance (p = 5 matches modern macOS icon curvature)
        squircle = (ax ** 5.0 + ay5) ** 0.2
        alpha_bg = 1.0 - smoothstep(1.0 - 0.0045, 1.0 + 0.0045, squircle)

        if alpha_bg <= 0.0005:
            row_offset += 4
            continue

        # Obsidian slate canvas (#0a0e13 -> #131c26 with subtle top radial glow)
        glow = math.exp(-((nx * 1.15) ** 2 + ((ny + 0.45) * 1.1) ** 2) * 1.6)
        r = 10.0 + 10.0 * (1.0 - grad_y) + 18.0 * glow
        g = 14.0 + 13.0 * (1.0 - grad_y) + 22.0 * glow
        b = 19.0 + 18.0 * (1.0 - grad_y) + 28.0 * glow

        # Crisp translucent Liquid Glass inner rim
        rim = smoothstep(BORDER_INNER / RADIUS - 0.012, BORDER_INNER / RADIUS, squircle) * (
            1.0 - smoothstep(0.992, 1.002, squircle)
        )
        if rim > 0.0:
            rim_boost = rim * (0.45 + 0.35 * (1.0 - grad_y))
            r = r * (1.0 - rim_boost) + 82.0 * rim_boost
            g = g * (1.0 - rim_boost) + 108.0 * rim_boost
            b = b * (1.0 - rim_boost) + 136.0 * rim_boost

        # Forge Amber Anvil mark (#ffb454 with subtle vertical sheen)
        if -0.64 <= nx <= 0.62 and -0.32 <= ny <= 0.42:
            d = min(
                signed_poly_dist(nx, ny, ANVIL_TOP),
                signed_poly_dist(nx, ny, ANVIL_WAIST),
                signed_poly_dist(nx, ny, ANVIL_BASE),
            )
            # Soft amber under-glow behind the mark
            if d > 0.0 and d < 0.16:
                halo = (1.0 - d / 0.16) ** 2 * 0.18
                r = r * (1.0 - halo) + 255.0 * halo
                g = g * (1.0 - halo) + 180.0 * halo
                b = b * (1.0 - halo) + 84.0 * halo

            cov = 1.0 - smoothstep(-0.006, 0.006, d)
            if cov > 0.0:
                sheen = clamp01((0.36 - ny) / 0.62)
                ar = 228.0 + 27.0 * sheen
                ag = 142.0 + 58.0 * sheen
                ab = 46.0 + 62.0 * sheen
                r = r * (1.0 - cov) + ar * cov
                g = g * (1.0 - cov) + ag * cov
                b = b * (1.0 - cov) + ab * cov

        row[row_offset] = int(max(0, min(255, round(r))))
        row[row_offset + 1] = int(max(0, min(255, round(g))))
        row[row_offset + 2] = int(max(0, min(255, round(b))))
        row[row_offset + 3] = int(max(0, min(255, round(alpha_bg * 255.0))))
        row_offset += 4

    rows.append(b"\x00" + bytes(row))

def png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)

ihdr = struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0)
idat = zlib.compress(b"".join(rows), level=6)
png_bytes = (
    b"\x89PNG\r\n\x1a\n"
    + png_chunk(b"IHDR", ihdr)
    + png_chunk(b"IDAT", idat)
    + png_chunk(b"IEND", b"")
)
with open(out_path, "wb") as f:
    f.write(png_bytes)
PY

for spec in \
  "16:icon_16x16.png" \
  "32:icon_16x16@2x.png" \
  "32:icon_32x32.png" \
  "64:icon_32x32@2x.png" \
  "128:icon_128x128.png" \
  "256:icon_128x128@2x.png" \
  "256:icon_256x256.png" \
  "512:icon_256x256@2x.png" \
  "512:icon_512x512.png" \
  "1024:icon_512x512@2x.png"; do
  px_size="${spec%%:*}"
  out_name="${spec##*:}"
  sips -z "${px_size}" "${px_size}" "${MASTER_PNG}" --out "${ICONSET_DIR}/${out_name}" >/dev/null
done

iconutil -c icns "${ICONSET_DIR}" -o "${ICNS_PATH}"

BUNDLE_DIR="${REPO_ROOT}/target/bundle/Anvil Scribe.app"
rm -rf "${BUNDLE_DIR}"
mkdir -p "${BUNDLE_DIR}/Contents/MacOS" "${BUNDLE_DIR}/Contents/Resources"

cp "${BIN_PATH}" "${BUNDLE_DIR}/Contents/MacOS/anvil-scribe"
chmod 755 "${BUNDLE_DIR}/Contents/MacOS/anvil-scribe"
cp "${ICNS_PATH}" "${BUNDLE_DIR}/Contents/Resources/AnvilScribe.icns"

cat > "${BUNDLE_DIR}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Anvil Scribe</string>
  <key>CFBundleDisplayName</key>
  <string>Anvil Scribe</string>
  <key>CFBundleIdentifier</key>
  <string>com.fakoli.anvil-scribe</string>
  <key>CFBundleExecutable</key>
  <string>anvil-scribe</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleIconFile</key>
  <string>AnvilScribe</string>
  <key>LSMinimumSystemVersion</key>
  <string>15.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Anvil Scribe uses your microphone only when you click Record to capture audio for transcription.</string>
</dict>
</plist>
EOF

plutil -lint "${BUNDLE_DIR}/Contents/Info.plist"
echo "Built macOS bundle: ${BUNDLE_DIR}"

if [[ "${INSTALL_APP}" -eq 1 ]]; then
  DEST_APP="/Applications/Anvil Scribe.app"
  echo "Installing to ${DEST_APP}..."
  rm -rf "${DEST_APP}"
  ditto "${BUNDLE_DIR}" "${DEST_APP}"
  echo "Installed: ${DEST_APP}"
fi
