#!/usr/bin/env bash
# Build and package Sambler for Linux (.deb, .rpm, .AppImage) + SHA256SUMS-linux.txt.
#
# Usage (from anywhere):
#   bash app/scripts/package-linux.sh [--out-dir <dir>] [--skip-build] [--skip-checks] [--skip-install]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${APP_DIR}/.." && pwd)"
PACKAGING_DIR="${REPO_ROOT}/packaging/linux"
OUT_DIR="${OUT_DIR:-${REPO_ROOT}/dist-linux}"

SKIP_BUILD=0
SKIP_CHECKS=0
SKIP_INSTALL=0

usage() {
  cat <<'EOF'
Usage: package-linux.sh [options]

Build Sambler Linux bundles (.deb, .rpm, .AppImage) and collect them with
sambler-setup-wayland and SHA256SUMS-linux.txt in dist-linux/.

Options:
  --out-dir <dir>   Output directory (default: <repo>/dist-linux)
  --skip-build      Skip npm/tauri build and only collect existing bundles
  --skip-checks     Skip shell syntax and JSON config checks
  --skip-install    Skip `npm ci` (use existing app/node_modules)
  -h, --help        Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      if [[ $# -lt 2 ]]; then
        echo "Error: --out-dir requires a directory argument." >&2
        exit 1
      fi
      OUT_DIR="$2"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --skip-checks)
      SKIP_CHECKS=1
      shift
      ;;
    --skip-install)
      SKIP_INSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown option '$1'." >&2
      usage >&2
      exit 1
      ;;
  esac
done

require_cmd() {
  local cmd="$1"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "Error: required tool '$cmd' not found in PATH." >&2
    return 1
  fi
}

check_prerequisites() {
  local missing=0
  for cmd in node npm cargo pkg-config sha256sum; do
    if ! require_cmd "$cmd"; then
      missing=1
    fi
  done
  if [[ "$missing" -ne 0 ]]; then
    echo "Install missing build dependencies first (see docs/linux/README.md)." >&2
    exit 1
  fi
}

run_checks() {
  echo "==> Checking Linux shell scripts syntax (bash -n)..."
  bash -n "${PACKAGING_DIR}/sambler-setup-wayland"
  bash -n "${PACKAGING_DIR}/postrm.sh"
  bash -n "${APP_DIR}/scripts/package-linux.sh"

  echo "==> Checking tauri.linux.conf.json validity..."
  node -e 'const fs = require("fs"); JSON.parse(fs.readFileSync(process.argv[1], "utf8"));' \
    "${APP_DIR}/src-tauri/tauri.linux.conf.json"
}

check_prerequisites

VERSION="$(node -p 'require(process.argv[1]).version' "${APP_DIR}/package.json")"
echo "==> Sambler Linux packaging (version ${VERSION})"

if [[ "$SKIP_CHECKS" -eq 0 ]]; then
  run_checks
fi

# Ensure executable permissions so .deb/.rpm bundle scripts with mode 0755.
chmod 0755 "${PACKAGING_DIR}/sambler-setup-wayland" "${PACKAGING_DIR}/postrm.sh"

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  pushd "${APP_DIR}" >/dev/null
  if [[ "$SKIP_INSTALL" -eq 0 ]]; then
    echo "==> Installing frontend dependencies (npm ci)..."
    npm ci
  fi
  echo "==> Building frontend (npm run build)..."
  npm run build

  echo "==> Building Tauri Linux bundles (.deb, .rpm, .AppImage)..."
  APPIMAGE_EXTRACT_AND_RUN="${APPIMAGE_EXTRACT_AND_RUN:-1}" \
    npx tauri build --config src-tauri/tauri.linux.conf.json
  popd >/dev/null
fi

TARGET_DIR="${CARGO_TARGET_DIR:-${APP_DIR}/src-tauri/target}"
BUNDLE_DIR="${TARGET_DIR}/release/bundle"

if [[ ! -d "${BUNDLE_DIR}" ]]; then
  echo "Error: bundle directory not found at '${BUNDLE_DIR}'." >&2
  exit 1
fi

rm -rf "${OUT_DIR}"
mkdir -p "${OUT_DIR}"

copy_bundles() {
  local pattern_dir="$1"
  local ext="$2"
  local copied=0
  local file

  shopt -s nullglob
  for file in "${BUNDLE_DIR}/${pattern_dir}"/*."${ext}"; do
    cp -f "$file" "${OUT_DIR}/"
    copied=$((copied + 1))
  done
  shopt -u nullglob

  if [[ "$copied" -eq 0 ]]; then
    echo "Error: no *.${ext} bundle found in '${BUNDLE_DIR}/${pattern_dir}'." >&2
    exit 1
  fi
}

echo "==> Collecting packages into ${OUT_DIR}..."
copy_bundles "deb" "deb"
copy_bundles "rpm" "rpm"
copy_bundles "appimage" "AppImage"

install -m 0755 "${PACKAGING_DIR}/sambler-setup-wayland" "${OUT_DIR}/sambler-setup-wayland"

echo "==> Generating SHA256SUMS-linux.txt..."
(
  cd "${OUT_DIR}"
  LC_ALL=C find . -maxdepth 1 -type f ! -name 'SHA256SUMS-linux.txt' -printf '%P\n' \
    | LC_ALL=C sort \
    | xargs -r sha256sum > SHA256SUMS-linux.txt
)

echo "==> Done! Generated files in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"
echo ""
cat "${OUT_DIR}/SHA256SUMS-linux.txt"
