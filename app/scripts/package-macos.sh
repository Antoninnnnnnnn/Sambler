#!/usr/bin/env bash
# Build and package Sambler for macOS (Universal Apple Silicon + Intel .dmg and .app.tar.gz)
# + SHA256SUMS-macos.txt.
#
# Usage (from anywhere):
#   bash app/scripts/package-macos.sh [--out-dir <dir>] [--skip-build] [--skip-checks] [--skip-install]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${APP_DIR}/.." && pwd)"
OUT_DIR="${OUT_DIR:-${REPO_ROOT}/dist-macos}"
ENTITLEMENTS_PLIST="${APP_DIR}/src-tauri/Entitlements.plist"
INFO_PLIST="${APP_DIR}/src-tauri/Info.plist"
MACOS_CONF="${APP_DIR}/src-tauri/tauri.macos.conf.json"

SKIP_BUILD=0
SKIP_CHECKS=0
SKIP_INSTALL=0
TMP_WORK_DIR=""
MOUNTED_DMG_DIR=""

cleanup() {
  if [[ -n "${MOUNTED_DMG_DIR}" && -d "${MOUNTED_DMG_DIR}" ]]; then
    detach_dmg "${MOUNTED_DMG_DIR}" || true
  fi
  if [[ -n "${TMP_WORK_DIR}" && -d "${TMP_WORK_DIR}" ]]; then
    rm -rf "${TMP_WORK_DIR}"
  fi
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
Usage: package-macos.sh [options]

Build Sambler Universal macOS bundles (.dmg and .app.tar.gz for Apple Silicon
and Intel) and collect them with SHA256SUMS-macos.txt in dist-macos/.

Options:
  --out-dir <dir>   Output directory (default: <repo>/dist-macos)
  --skip-build      Skip npm/tauri build and only collect existing bundles
  --skip-checks     Skip shell syntax, JSON config, and plist checks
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
  local cmd
  local required=(node awk shasum tar codesign lipo plutil hdiutil ditto xattr)
  if [[ "$SKIP_BUILD" -eq 0 ]]; then
    required+=(npm cargo cmake)
  fi
  for cmd in "${required[@]}"; do
    if ! require_cmd "$cmd"; then
      missing=1
    fi
  done
  if [[ "$missing" -ne 0 ]]; then
    echo "Install missing macOS build dependencies first (see docs/macos/README.md)." >&2
    exit 1
  fi
}

check_version_parity() {
  local tauri_ver pkg_ver cargo_ver
  tauri_ver="$(node -p 'require(process.argv[1]).version' "${APP_DIR}/src-tauri/tauri.conf.json")"
  pkg_ver="$(node -p 'require(process.argv[1]).version' "${APP_DIR}/package.json")"
  cargo_ver="$(awk -F'"' '/^version = / { gsub(/\r/, "", $2); print $2; exit }' "${APP_DIR}/src-tauri/Cargo.toml")"
  if [[ -z "$tauri_ver" || "$tauri_ver" != "$pkg_ver" || "$tauri_ver" != "$cargo_ver" ]]; then
    echo "Error: version mismatch — tauri.conf.json=${tauri_ver}, package.json=${pkg_ver}, src-tauri/Cargo.toml=${cargo_ver}" >&2
    exit 1
  fi
  printf '%s\n' "$tauri_ver"
}

run_checks() {
  echo "==> Checking macOS packaging script syntax (bash -n)..."
  bash -n "${APP_DIR}/scripts/package-macos.sh"

  echo "==> Checking tauri.conf.json and tauri.macos.conf.json validity..."
  node -e 'const fs = require("fs"); JSON.parse(fs.readFileSync(process.argv[1], "utf8")); JSON.parse(fs.readFileSync(process.argv[2], "utf8"));' \
    "${APP_DIR}/src-tauri/tauri.conf.json" \
    "${MACOS_CONF}"

  echo "==> Validating Info.plist and Entitlements.plist (plutil -lint)..."
  plutil -lint "${INFO_PLIST}" "${ENTITLEMENTS_PLIST}"
}

detach_dmg() {
  local mount_point="$1"
  local attempt
  for attempt in 1 2 3 4 5; do
    if hdiutil detach "${mount_point}" >/dev/null 2>&1; then
      MOUNTED_DMG_DIR=""
      return 0
    fi
    sleep 2
  done
  if hdiutil detach -force "${mount_point}" >/dev/null 2>&1; then
    MOUNTED_DMG_DIR=""
    return 0
  fi
  return 1
}

find_built_dmg() {
  local dmg_dir="$1"
  local candidate
  local matches=()

  shopt -s nullglob
  matches=("${dmg_dir}"/*"${VERSION}"*_universal.dmg)
  if [[ ${#matches[@]} -eq 0 ]]; then
    matches=("${dmg_dir}"/*"${VERSION}"*.dmg)
  fi
  shopt -u nullglob

  if [[ ${#matches[@]} -eq 0 ]]; then
    return 1
  fi

  candidate="${matches[0]}"
  printf '%s\n' "${candidate}"
}

update_dmg_with_signed_app() {
  local src_dmg="$1"
  local app_path="$2"
  local out_dmg="$3"
  local app_basename
  app_basename="$(basename "${app_path}")"

  TMP_WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/sambler-dmg.XXXXXX")"
  local rw_dmg="${TMP_WORK_DIR}/rw.dmg"
  local mnt_dir="${TMP_WORK_DIR}/mnt"
  mkdir -p "${mnt_dir}"

  # Try updating Tauri's generated DMG in-place first so Finder window geometry,
  # volume icon, and Applications symlink are preserved.
  if [[ -n "${src_dmg}" && -f "${src_dmg}" ]]; then
    echo "==> Updating DMG in-place with signed ${app_basename}..."
    if hdiutil convert "${src_dmg}" -format UDRW -o "${rw_dmg}" >/dev/null; then
      local cur_bytes resize_mb
      cur_bytes="$(stat -f%z "${rw_dmg}")"
      resize_mb="$(( (cur_bytes / 1048576) + 64 ))"
      hdiutil resize -size "${resize_mb}m" "${rw_dmg}" >/dev/null 2>&1 || true

      if hdiutil attach "${rw_dmg}" -readwrite -noverify -noautoopen -nobrowse -mountpoint "${mnt_dir}" >/dev/null; then
        MOUNTED_DMG_DIR="${mnt_dir}"
        if rm -rf "${mnt_dir:?}/${app_basename}" \
          && ditto "${app_path}" "${mnt_dir}/${app_basename}" \
          && sync \
          && detach_dmg "${mnt_dir}"; then
          rm -f "${out_dmg}"
          if hdiutil convert "${rw_dmg}" -format UDZO -imagekey zlib-level=9 -o "${out_dmg}" >/dev/null; then
            return 0
          fi
        fi
      fi
    fi
    echo "Warning: in-place DMG update failed; rebuilding clean DMG from staging folder..." >&2
    if [[ -n "${MOUNTED_DMG_DIR}" ]]; then
      detach_dmg "${MOUNTED_DMG_DIR}" || true
    fi
  fi

  local stage_dir="${TMP_WORK_DIR}/stage"
  mkdir -p "${stage_dir}"
  ditto "${app_path}" "${stage_dir}/${app_basename}"
  ln -s /Applications "${stage_dir}/Applications"
  rm -f "${out_dmg}"
  hdiutil create \
    -volname "${PRODUCT_NAME}" \
    -srcfolder "${stage_dir}" \
    -ov \
    -format UDZO \
    -imagekey zlib-level=9 \
    "${out_dmg}" >/dev/null
}

check_prerequisites

VERSION="$(check_version_parity)"
PRODUCT_NAME="$(node -p 'require(process.argv[1]).productName' "${APP_DIR}/src-tauri/tauri.conf.json")"
echo "==> Sambler macOS packaging (product=${PRODUCT_NAME}, version=${VERSION})"

if [[ "$SKIP_CHECKS" -eq 0 ]]; then
  run_checks
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  pushd "${APP_DIR}" >/dev/null
  if [[ "$SKIP_INSTALL" -eq 0 ]]; then
    echo "==> Installing frontend dependencies (npm ci)..."
    npm ci
  fi

  echo "==> Building Tauri Universal macOS bundles (.dmg, .app) with --locked..."
  npx tauri build \
    --target universal-apple-darwin \
    --config src-tauri/tauri.macos.conf.json \
    -- --locked
  popd >/dev/null
fi

TARGET_DIR="${CARGO_TARGET_DIR:-${APP_DIR}/src-tauri/target}"
BUNDLE_DIR="${TARGET_DIR}/universal-apple-darwin/release/bundle"
APP_DIR_BUNDLE="${BUNDLE_DIR}/macos"
APP_PATH="${APP_DIR_BUNDLE}/${PRODUCT_NAME}.app"

if [[ ! -d "${APP_PATH}" ]]; then
  echo "Error: built app bundle not found at '${APP_PATH}'." >&2
  exit 1
fi

SRC_DMG=""
if [[ -d "${BUNDLE_DIR}/dmg" ]]; then
  SRC_DMG="$(find_built_dmg "${BUNDLE_DIR}/dmg" || true)"
fi
if [[ -z "${SRC_DMG}" ]]; then
  echo "Error: no built .dmg found in '${BUNDLE_DIR}/dmg'." >&2
  exit 1
fi

mkdir -p "${OUT_DIR}"

DMG_NAME="${PRODUCT_NAME}_${VERSION}_universal.dmg"
TAR_NAME="${PRODUCT_NAME}_${VERSION}_universal.app.tar.gz"
COLLECTED_FILES=("${DMG_NAME}" "${TAR_NAME}")

if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  echo "==> Verifying Developer ID code signature and entitlements on ${PRODUCT_NAME}.app..."
  if ! codesign --verify --deep --strict "${APP_PATH}"; then
    echo "Error: APPLE_SIGNING_IDENTITY is set, but codesign verification failed for '${APP_PATH}'." >&2
    codesign --verify --deep --strict --verbose=2 "${APP_PATH}" || true
    exit 1
  fi
  signed_entitlements="$(codesign -d --entitlements - --xml "${APP_PATH}" 2>&1)"
  if ! grep -Fq "com.apple.security.device.audio-input" <<< "${signed_entitlements}"; then
    echo "Error: APPLE_SIGNING_IDENTITY is set, but com.apple.security.device.audio-input entitlement is missing on '${APP_PATH}'." >&2
    exit 1
  fi
  echo "==> Collecting version ${VERSION} macOS packages into ${OUT_DIR}..."
  cp -f "${SRC_DMG}" "${OUT_DIR}/${DMG_NAME}"
else
  echo "==> Clearing extended attributes and applying ad-hoc Hardened Runtime signature with Entitlements.plist to ${PRODUCT_NAME}.app..."
  xattr -cr "${APP_PATH}"
  codesign \
    --force \
    --deep \
    --options runtime \
    --sign - \
    --entitlements "${ENTITLEMENTS_PLIST}" \
    "${APP_PATH}"
  codesign --verify --deep --strict "${APP_PATH}"
  echo "==> Collecting version ${VERSION} macOS packages into ${OUT_DIR}..."
  update_dmg_with_signed_app "${SRC_DMG}" "${APP_PATH}" "${OUT_DIR}/${DMG_NAME}"
fi

echo "==> Archiving ${PRODUCT_NAME}.app into ${TAR_NAME} (COPYFILE_DISABLE=1)..."
COPYFILE_DISABLE=1 tar -czf "${OUT_DIR}/${TAR_NAME}" -C "${APP_DIR_BUNDLE}" "${PRODUCT_NAME}.app"

echo "==> Generating SHA256SUMS-macos.txt..."
(
  cd "${OUT_DIR}"
  printf '%s\n' "${COLLECTED_FILES[@]}" \
    | LC_ALL=C sort -u \
    | while IFS= read -r file; do
        shasum -a 256 "${file}"
      done > SHA256SUMS-macos.txt
)

echo "==> Done! Generated files in ${OUT_DIR}:"
(
  cd "${OUT_DIR}"
  ls -lh "${COLLECTED_FILES[@]}" SHA256SUMS-macos.txt
)
echo ""
cat "${OUT_DIR}/SHA256SUMS-macos.txt"
