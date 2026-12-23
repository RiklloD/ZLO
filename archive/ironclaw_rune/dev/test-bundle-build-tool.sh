#!/bin/sh
# Exercise the real bundle script without invoking Rust, Apple's signing tools,
# or installing an app. Run with sh tools/ironclaw_rune/dev/test-bundle-build-tool.sh.
set -eu

here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
app="$tmp/repo/tools/ironclaw_rune"
mkdir -p "$app" "$tmp/bin" "$tmp/target/app"
cp "$here/bundle.sh" "$app/bundle.sh"
printf 'version = "0.1.0"\n' > "$app/Cargo.toml"
touch "$tmp/target/app/AppIcon.icns"

cat > "$tmp/bin/build-stub" <<'STUB'
#!/bin/sh
set -eu
tool=${0##*/}
case "$tool" in
  rustup)
    [ "${RUST_READY:-1}" = 1 ] || exit 1
    [ "$*" = "which --toolchain 1.100.1 cargo" ] ||
      [ "$*" = "which --toolchain 1.100.1 rustc" ] || exit 2
    printf '/fake/%s\n' "$4"
    exit 0 ;;
  forge)
    [ "$RUSTUP_TOOLCHAIN" = 1.100.1 ] &&
      [ "$FORGE_CARGO" = /fake/cargo ] && [ "$FORGE_RUSTC" = /fake/rustc ] || exit 2
    if [ "$*" = doctor ]; then
      [ "${FORGE_READY:-1}" = 1 ]
      exit
    fi
    ;;
esac
printf '%s|%s|%s\n' "$tool" "${SKIP_FRONTEND_BUILD:-}" "$*" >> "$CALLS"
case "$*" in
  *ironclaw_rune*) [ "${FAIL_BUILD:-0}" = 0 ] || exit 41 ;;
esac
mkdir -p "$CARGO_TARGET_DIR/release"
touch "$CARGO_TARGET_DIR/release/zlo"
STUB
chmod +x "$tmp/bin/build-stub"
for cmd in cargo forge rustup; do ln -s build-stub "$tmp/bin/$cmd"; done
for cmd in plutil codesign; do
  printf '#!/bin/sh\nexit 0\n' > "$tmp/bin/$cmd"
  chmod +x "$tmp/bin/$cmd"
done

export PATH="$tmp/bin:/usr/bin:/bin"
export CALLS="$tmp/calls" CARGO_TARGET_DIR="$tmp/target" IRONCLAW_SIGN_IDENTITY=test
unset CI GITHUB_ACTIONS ZLO_BUILD_TOOL ZLO_BACKEND ZLO_LIGHT ZLO_INSTALL_DEST
run() {
  : > "$CALLS"
  sh "$app/bundle.sh" --no-install "$@" > "$tmp/output" 2>&1
}
expect_tool() {
  expected="$1"
  grep -Fqx "$expected|1|build --release --locked -p ironclaw --bin zlo" "$CALLS"
  grep -Fqx "$expected||build --release --locked -p ironclaw_rune" "$CALLS"
  test "$(wc -l < "$CALLS" | tr -d ' ')" = 2
  test -f "$app/target/ZLO.app/Contents/MacOS/zlo"
  test -f "$app/target/ZLO.app/Contents/MacOS/zlo-backend"
}
run
expect_tool forge
(FORGE_READY=0 run)
expect_tool cargo
mv "$tmp/bin/forge" "$tmp/forge-disabled"
run
expect_tool cargo
mv "$tmp/forge-disabled" "$tmp/bin/forge"
(RUST_READY=0 run)
expect_tool cargo
(CI=true run)
expect_tool cargo
(GITHUB_ACTIONS=true run)
expect_tool cargo
(ZLO_BUILD_TOOL=cargo run)
expect_tool cargo
(CI=true ZLO_BUILD_TOOL=forge run)
expect_tool forge
(ZLO_BUILD_TOOL=forge run --light)
test "$(cat "$CALLS")" = 'forge||build --release --locked -p ironclaw_rune'
test ! -e "$app/target/ZLO Light.app/Contents/MacOS/zlo-backend"
if (ZLO_BUILD_TOOL=forge FORGE_READY=0 run); then
  echo "expected forced Forge to reject a missing backend" >&2; exit 1
fi
test ! -s "$CALLS"
if (ZLO_BUILD_TOOL=invalid run); then
  echo "expected invalid build tool to be rejected" >&2; exit 1
fi
test ! -s "$CALLS"
rc=0
(FAIL_BUILD=1 run --light) || rc=$?
test "$rc" = 41
test "$(cat "$CALLS")" = 'forge||build --release --locked -p ironclaw_rune'
echo "Bundle build tool regression tests passed"
