#!/usr/bin/env bash
# Prepares this folder for a build: checks the pinned Blood compiler, fetches
# the matching `ui` sources from Blood's own repository into `vendor/blood`
# (git-ignored) and applies `patches/`. Safe to run again.
#
#   ./bootstrap.sh            prepare vendor/
#   ./bootstrap.sh --install  also download the compiler and, on Linux,
#                             wgpu-native, where they are missing
#
# Both live in ~/.local/blood-<version>/, which this script owns; nothing is
# written outside it and this folder, and nothing needs sudo.
set -euo pipefail
cd "$(dirname "$0")"

BLOOD_VERSION=0.0.29
BLOOD_REV=e81cbcb1b714fe58b5f7105029795fb684385674
BLOOD_REPO=https://github.com/anomalyco/blood
WGPU_VERSION=v29.0.1.1
WGPU_SHA256_x86_64=95a4d90c071005a98d03eab348beaa6b07e16eb00d1dcdb9f8348f75eb97ec5a
WGPU_SHA256_aarch64=015fcdf1dbae82e614a783cc38017e5399ae0927a889fe9b69c9b664bc61b47a
# The packages ZLO builds from source because it patches the Linux host in
# `ui`; the rest are plain `.Blood` dependencies pinned by package.lock.
VENDOR_PATHS=(pkg/abi pkg/ui LICENSE THIRD-PARTY-NOTICES.md)
TOOLS="$HOME/.local/blood-$BLOOD_VERSION"
WGPU="$TOOLS/wgpu-$WGPU_VERSION"

die() { echo "bootstrap: $*" >&2; exit 1; }

# Require one filename directly below an exact, pinned release prefix. The
# callers separately allowlist the host/architecture used to build the name.
require_release_url() {
  local rest
  case "$1" in
    "$2"/*) ;;
    *) die "refusing release URL outside $2: $1" ;;
  esac
  rest=${1#"$2"/}
  case "$rest" in
    ""|*/*|*..*|*'?'*|*'#'*) die "refusing non-canonical release URL: $1" ;;
  esac
}

find_blood() {
  if [ -n "${BLOOD:-}" ]; then echo "$BLOOD"; return; fi
  for c in "$TOOLS/blood" "$HOME/.local/blood/blood" "$HOME/.blood/bin/blood"; do
    [ -x "$c" ] && { echo "$c"; return; }
  done
  command -v blood || true
}

install_toolchain() {
  local tmp host
  if [ ! -x "$TOOLS/blood" ]; then
    case "$(uname -sm)" in
      "Linux x86_64") host=linux-x86_64 ;;
      "Linux aarch64") host=linux-arm64 ;;
      "Darwin arm64") host=macos-arm64 ;;
      *) die "no prebuilt Blood for $(uname -sm)" ;;
    esac
    tmp=$(mktemp -d)
    local a="blood-$BLOOD_VERSION-$host.tar.gz"
    local base="https://github.com/anomalyco/blood/releases/download/v$BLOOD_VERSION"
    require_release_url "$base/$a" "https://github.com/anomalyco/blood/releases/download/v$BLOOD_VERSION"
    require_release_url "$base/SHA256SUMS.txt" "https://github.com/anomalyco/blood/releases/download/v$BLOOD_VERSION"
    curl --proto '=https' --tlsv1.2 -fsSL "$base/$a" -o "$tmp/$a"
    curl --proto '=https' --tlsv1.2 -fsSL "$base/SHA256SUMS.txt" -o "$tmp/SHA256SUMS.txt"
    (cd "$tmp" && grep "  $a\$" SHA256SUMS.txt > one.sha256 &&
      if command -v sha256sum >/dev/null; then sha256sum -c one.sha256; else shasum -a 256 -c one.sha256; fi)
    mkdir -p "$TOOLS" && tar -xzf "$tmp/$a" -C "$TOOLS"
    rm -rf "$tmp"
  fi
  if [ "$(uname -s)" = Linux ] && [ ! -e "$WGPU/lib/libwgpu_native.a" ]; then
    local arch sum url
    arch=$(uname -m)
    case "$arch" in
      x86_64) sum=WGPU_SHA256_x86_64 ;;
      aarch64) sum=WGPU_SHA256_aarch64 ;;
      *) die "no prebuilt wgpu-native for $arch" ;;
    esac
    [ -n "${!sum:-}" ] || die "no prebuilt wgpu-native for $arch"
    tmp=$(mktemp -d)
    url="https://github.com/gfx-rs/wgpu-native/releases/download/$WGPU_VERSION/wgpu-linux-$arch-release.zip"
    require_release_url "$url" "https://github.com/gfx-rs/wgpu-native/releases/download/$WGPU_VERSION"
    curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/w.zip" "$url"
    echo "${!sum}  $tmp/w.zip" | sha256sum -c -
    python3 -I -m zipfile -e "$tmp/w.zip" "$tmp/w"
    mkdir -p "$TOOLS"
    rm -rf "$WGPU.new"
    mkdir -p "$WGPU.new/include/webgpu" "$WGPU.new/lib"
    cp "$tmp"/w/include/webgpu/*.h "$WGPU.new/include/webgpu/"
    # The static one: the app is then one program that needs no library of ours beside it.
    install -m 0644 "$tmp/w/lib/libwgpu_native.a" "$WGPU.new/lib/"
    # Whole or not there: a download cut short never looks installed.
    rm -rf "$WGPU" && mv "$WGPU.new" "$WGPU"
    rm -rf "$tmp"
  fi
}

[ "${1:-}" = --install ] && install_toolchain
BLOOD=$(find_blood)
[ -n "$BLOOD" ] || die "Blood $BLOOD_VERSION is not installed; run ./bootstrap.sh --install"
"$BLOOD" --version | grep -q "blood $BLOOD_VERSION " || die "$BLOOD is not version $BLOOD_VERSION"
[ "$(uname -s)" != Linux ] || [ -e "$WGPU/lib/libwgpu_native.a" ] || die "wgpu-native $WGPU_VERSION is missing; run ./bootstrap.sh --install"

# What vendor/ was made from: the revision and the exact patches.
stamp="$BLOOD_REV $(cat patches/*.patch patches/*.inc bootstrap.sh | cksum)"
if [ "$(cat vendor/.stamp 2>/dev/null || true)" != "$stamp" ]; then
  rm -rf vendor
  mkdir -p vendor
  git init -q vendor/blood
  git -C vendor/blood remote add origin "$BLOOD_REPO"
  git -C vendor/blood sparse-checkout set --no-cone "${VENDOR_PATHS[@]}"
  git -C vendor/blood fetch -q --depth 1 --filter=blob:none origin "$BLOOD_REV"
  git -C vendor/blood checkout -q FETCH_HEAD
  for p in patches/*.patch; do
    [ -e "$p" ] || continue
    git -C vendor/blood apply --whitespace=nowarn "../../$p" || die "$p does not apply"
  done
  # What 0039-ui-windows.patch says of the compiled shaders.
  cp patches/win-shaders_dxil.inc vendor/blood/pkg/ui/win/shaders_dxil.inc
  # Blood's own tests and other platforms' packages are not part of ZLO's build.
  find vendor/blood/pkg -name '*_tests.blood' -delete
  rm -rf vendor/blood/.git vendor/blood/pkg/ui/{android,examples,web,terminal,inbox,desktop}
  # A member of this workspace names its files relative to it, not to Blood's, and has the packages
  # beside it from Blood.
  # (`-i.was`: the one spelling both GNU's and macOS's sed take. macOS's knows no `\|`.)
  find vendor/blood/pkg -name package.blood -exec sed -i.was \
    -e 's#"pkg/#"vendor/blood/pkg/#g' -e '/^ *test_deps:/d' -e '/^ *test_caps:/d' \
    -e '/Batch { name: "tests"/d' \
    -e 's#Dep { name: "color" }#Dep { name: "color", source: .Blood }#' \
    -e 's#Dep { name: "gpu" }#Dep { name: "gpu", source: .Blood }#' \
    -e 's#Dep { name: "motion" }#Dep { name: "motion", source: .Blood }#' {} +
  if [ "$(uname -s)" = Linux ]; then
    # wgpu-native is the one from $WGPU, not whatever /usr/local may hold. A package's
    # paths stay inside it, so its headers and library are copied in.
    cp -R "$WGPU" vendor/blood/pkg/ui/linux/wgpu
    sed -i -e 's#, "-I/usr/local/include"\]#]#' -e 's#\(include_dirs: \["linux", \)#\1"linux/wgpu/include", #' \
      -e 's#ld_flags: \["-L/usr/local/lib", "-Wl,-rpath,/usr/local/lib"\]#lib_dirs: ["linux/wgpu/lib"]#' vendor/blood/pkg/ui/package.blood
    grep -q 'lib_dirs: \["linux/wgpu/lib"\]' vendor/blood/pkg/ui/package.blood || die "Blood's ui package names wgpu-native in another way than before"
    # `#embed` needs clang 19; Ubuntu 24.04 has 18. Its bytes are written out instead.
    python3 -I - vendor/blood/pkg/ui/linux/shaders_wgsl.h <<'EMBED'
import pathlib, re, sys
at = pathlib.Path(sys.argv[1])
def bytes_of(m):
    data = (at.parent / m[1]).read_bytes()
    return "".join(f"{b - 256 if b > 127 else b}," + "\n" * (i % 32 == 31) for i, b in enumerate(data))
text, n = re.subn(r'^#embed "([^"]+)" suffix\(,\)$', bytes_of, at.read_text(), flags=re.M)
if n != 1: sys.exit(f"{at} embeds its shaders in another way than before")
at.write_text(text)
EMBED
  fi
  find vendor/blood/pkg -name package.blood.was -delete
  echo "$stamp" > vendor/.stamp
fi

# The plain dependencies, at the versions and hashes in package.lock. Only a
# machine that has not built ZLO before downloads anything.
"$BLOOD" pkg fetch >/dev/null || die "the packages in package.lock could not be fetched"
echo "ready: $("$BLOOD" --version)"
