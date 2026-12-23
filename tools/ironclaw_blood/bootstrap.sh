#!/usr/bin/env bash
# Prepares this folder for a build: checks the pinned Blood compiler, fetches
# the matching `ui` sources from Blood's own repository into `vendor/blood`
# (git-ignored) and applies `patches/`. Safe to run again.
#
#   ./bootstrap.sh            prepare vendor/
#   ./bootstrap.sh --install  also install the compiler and, on Linux,
#                             wgpu-native (needs sudo for /usr/local)
set -euo pipefail
cd "$(dirname "$0")"

BLOOD_VERSION=0.0.19
BLOOD_REV=2d107f137191b2c89b36998034017627a48fbf34
BLOOD_REPO=https://github.com/anomalyco/blood
WGPU_VERSION=v29.0.1.1
WGPU_SHA256=95a4d90c071005a98d03eab348beaa6b07e16eb00d1dcdb9f8348f75eb97ec5a
# The packages ZLO builds from source because it patches the Linux host in
# `ui`; the rest are plain `.Blood` dependencies pinned by package.lock.
VENDOR_PATHS=(pkg/abi pkg/ui LICENSE THIRD-PARTY-NOTICES.md)

die() { echo "bootstrap: $*" >&2; exit 1; }

find_blood() {
  if [ -n "${BLOOD:-}" ]; then echo "$BLOOD"; return; fi
  for c in "$HOME/.local/blood-$BLOOD_VERSION/blood" "$HOME/.local/blood/blood" "$HOME/.blood/bin/blood"; do
    [ -x "$c" ] && { echo "$c"; return; }
  done
  command -v blood || true
}

install_toolchain() {
  local dir="$HOME/.local/blood-$BLOOD_VERSION" tmp host
  if [ ! -x "$dir/blood" ]; then
    case "$(uname -sm)" in
      "Linux x86_64") host=linux-x86_64 ;;
      "Linux aarch64") host=linux-arm64 ;;
      "Darwin arm64") host=macos-arm64 ;;
      *) die "no prebuilt Blood for $(uname -sm)" ;;
    esac
    tmp=$(mktemp -d)
    local a="blood-$BLOOD_VERSION-$host.tar.gz" base="$BLOOD_REPO/releases/download/v$BLOOD_VERSION"
    curl -fsSL "$base/$a" -o "$tmp/$a"
    curl -fsSL "$base/SHA256SUMS.txt" -o "$tmp/SHA256SUMS.txt"
    (cd "$tmp" && grep "  $a\$" SHA256SUMS.txt > one.sha256 &&
      if command -v sha256sum >/dev/null; then sha256sum -c one.sha256; else shasum -a 256 -c one.sha256; fi)
    mkdir -p "$dir" && tar -xzf "$tmp/$a" -C "$dir"
    rm -rf "$tmp"
  fi
  if [ "$(uname -s)" = Linux ] && [ ! -e /usr/local/lib/libwgpu_native.so ]; then
    [ "$(uname -m)" = x86_64 ] || die "install wgpu-native $WGPU_VERSION in /usr/local by hand on this machine"
    tmp=$(mktemp -d)
    curl -fsSL -o "$tmp/w.zip" "https://github.com/gfx-rs/wgpu-native/releases/download/$WGPU_VERSION/wgpu-linux-x86_64-release.zip"
    echo "$WGPU_SHA256  $tmp/w.zip" | sha256sum -c -
    (cd "$tmp" && unzip -q w.zip)
    sudo mkdir -p /usr/local/include/webgpu
    sudo cp "$tmp"/include/webgpu/*.h /usr/local/include/webgpu/
    sudo cp "$tmp/lib/libwgpu_native.so" /usr/local/lib/
    rm -rf "$tmp"
  fi
}

[ "${1:-}" = --install ] && install_toolchain
BLOOD=$(find_blood)
[ -n "$BLOOD" ] || die "Blood $BLOOD_VERSION is not installed; run ./bootstrap.sh --install"
"$BLOOD" --version | grep -q "blood $BLOOD_VERSION " || die "$BLOOD is not version $BLOOD_VERSION"

# What vendor/ was made from: the revision and the exact patches.
stamp="$BLOOD_REV $(cat patches/*.patch bootstrap.sh | cksum)"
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
  # Blood's own tests and other platforms' packages are not part of ZLO's build.
  find vendor/blood/pkg -name '*_tests.blood' -delete
  rm -rf vendor/blood/.git vendor/blood/pkg/ui/{android,examples,web,terminal,inbox,desktop}
  # A member of this workspace names its files relative to it, not to Blood's.
  # (`-i.was`: the one spelling both GNU's and macOS's sed take.)
  find vendor/blood/pkg -name package.blood -exec sed -i.was \
    -e 's#"pkg/#"vendor/blood/pkg/#g' -e '/^ *test_deps:/d' -e '/^ *test_caps:/d' \
    -e '/Batch { name: "tests"/d' {} +
  find vendor/blood/pkg -name package.blood.was -delete
  echo "$stamp" > vendor/.stamp
fi
# The plain dependencies, at the versions and hashes in package.lock. Only a
# machine that has not built ZLO before downloads anything.
"$BLOOD" pkg fetch >/dev/null || die "the packages in package.lock could not be fetched"
echo "ready: $("$BLOOD" --version)"
