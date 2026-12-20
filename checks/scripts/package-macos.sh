#!/usr/bin/env bash
# Build loupe-term and Loupe.app (loupe-menubar) for macOS and package them for release:
# checks/generated/macos-release/loupe-VERSION-universal-apple-darwin.tar.gz and SHA256SUMS beside it.
# Both binaries are built for aarch64-apple-darwin and x86_64-apple-darwin and joined with lipo, so
# one archive serves every Mac. With --native-only it builds only this Mac's architecture (for a Mac
# without the other Rust target) and names the archive loupe-VERSION-aarch64-apple-darwin.tar.gz or
# ...-x86_64-apple-darwin.tar.gz.
# The archive unpacks into one folder holding loupe-term, Loupe.app (ad-hoc signed menu bar app with
# Info.plist and Loupe.icns), LICENSE, THIRD-PARTY-NOTICES.md, README and BUILD-INFO.
# There is no install.sh: it is written for Linux and has not been run on macOS. Nothing is published.
# The hand-started workflow .github/workflows/macos-release.yml runs this on a GitHub runner.
# Plain bash that also runs under macOS's /bin/bash 3.2.
set -euo pipefail
cd "$(dirname "$0")/../.."

native_only=0
for arg in "$@"; do
  case "$arg" in
    --native-only) native_only=1;;
    -h|--help) echo 'Usage: checks/scripts/package-macos.sh [--native-only]'; exit 0;;
    *) echo "Unknown argument: $arg (usage: checks/scripts/package-macos.sh [--native-only])" >&2; exit 1;;
  esac
done

for tool in cargo rustc git python3 tar gzip shasum lipo vtool otool codesign plutil file sort awk grep uname; do
  command -v "$tool" >/dev/null || { echo "Missing required tool: $tool (the Xcode command line tools provide most of them)" >&2; exit 1; }
done
[[ $(uname -s) == Darwin ]] || { echo 'macOS is required' >&2; exit 1; }

host=$(rustc -vV | awk '/^host: / {print $2}')
case "$host" in aarch64-apple-darwin|x86_64-apple-darwin) ;; *) echo "Unsupported Rust host: $host" >&2; exit 1;; esac

if [[ $native_only == 1 ]]; then
  targets=$host
  label=$host
else
  targets='aarch64-apple-darwin x86_64-apple-darwin'
  label=universal-apple-darwin
  for target in $targets; do
    libdir=$(rustc --target "$target" --print target-libdir)
    if ! ls "$libdir"/libstd-*.rlib >/dev/null 2>&1; then
      echo "The Rust target $target is not installed. Run: rustup target add $target" >&2
      echo 'Or build only this Mac'\''s architecture with: checks/scripts/package-macos.sh --native-only' >&2
      exit 1
    fi
  done
fi

# 11.0 is the first macOS release for Apple silicon and the floor Rust sets for aarch64-apple-darwin. It is used for
# both architectures, so every slice of every binary asks for the same system. Read back from each binary below.
export MACOSX_DEPLOYMENT_TARGET=11.0

version=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; d=json.load(sys.stdin); print(next(p["version"] for p in d["packages"] if p["name"] == "loupe-term"))')
out="$PWD/checks/generated/macos-release"
folder="loupe-$version-$label"
archive="$folder.tar.gz"
rm -rf -- "$out/$folder"
rm -f -- "$out/$archive" "$out/SHA256SUMS"
mkdir -p "$out/$folder"
export CARGO_TARGET_DIR="$out/target"

# loupe-term must link ONLY /usr/lib/*.dylib (zero Cocoa/AppKit/UserNotifications frameworks).
check_term_deps() { # $1 = binary, $2 = architecture; prints otool -L, fails on anything else
  local deps
  deps=$(otool -arch "$2" -L "$1" | sed '1d')
  printf '%s\n' "$deps"
  if printf '%s\n' "$deps" | awk 'NF {print $1}' | grep -Ev '^/usr/lib/[^ ]+\.dylib$'; then
    echo "Unexpected dynamic dependency in the $2 loupe-term binary" >&2; return 1
  fi
}

# loupe-menubar may link /usr/lib/*.dylib and Apple /System/Library/Frameworks only.
check_menubar_deps() { # $1 = binary, $2 = architecture; prints otool -L, fails on anything else
  local deps
  deps=$(otool -arch "$2" -L "$1" | sed '1d')
  printf '%s\n' "$deps"
  if printf '%s\n' "$deps" | awk 'NF {print $1}' | grep -Ev '^(/usr/lib/[^ ]+\.dylib|/System/Library/Frameworks/[^ ]+\.framework/Versions/[^ ]+/[^ ]+)$'; then
    echo "Unexpected dynamic dependency in the $2 loupe-menubar binary" >&2; return 1
  fi
}

min_macos() { vtool -arch "$2" -show-build "$1" | awk '$1 == "minos" {print $2}'; } # $1 = binary, $2 = architecture

thin_term=''
thin_menubar=''
for target in $targets; do
  cargo build --release --locked -p loupe-term -p loupe-menubar --target "$target"
  thin_term="$thin_term $CARGO_TARGET_DIR/$target/release/loupe-term"
  thin_menubar="$thin_menubar $CARGO_TARGET_DIR/$target/release/loupe-menubar"
done

program="$out/$folder/loupe-term"
app_bundle="$out/$folder/Loupe.app"
menubar_bin="$app_bundle/Contents/MacOS/loupe-menubar"
mkdir -p "$app_bundle/Contents/MacOS" "$app_bundle/Contents/Resources"

if [[ $native_only == 1 ]]; then
  cp "${thin_term# }" "$program"
  cp "${thin_menubar# }" "$menubar_bin"
  expected_archs=${host%%-*}
  [[ $expected_archs == aarch64 ]] && expected_archs=arm64
else
  # shellcheck disable=SC2086 # the two paths contain no spaces
  lipo -create -output "$program" $thin_term
  # shellcheck disable=SC2086 # the two paths contain no spaces
  lipo -create -output "$menubar_bin" $thin_menubar
  expected_archs='arm64 x86_64'
fi

cp crates/menubar/assets/Loupe.icns "$app_bundle/Contents/Resources/Loupe.icns"
cat > "$app_bundle/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Loupe</string>
  <key>CFBundleExecutable</key>
  <string>loupe-menubar</string>
  <key>CFBundleIconFile</key>
  <string>Loupe</string>
  <key>CFBundleIdentifier</key>
  <string>org.loupe.menubar</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Loupe</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>LSMinimumSystemVersion</key>
  <string>${MACOSX_DEPLOYMENT_TARGET}</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF
plutil -lint "$app_bundle/Contents/Info.plist"

# lipo (and copies) drop or invalidate the linker's signature; sign both ad hoc with fixed identifiers.
codesign --force --sign - --identifier loupe-term "$program"
codesign --verify --strict --all-architectures "$program"

codesign --force --sign - --identifier org.loupe.menubar "$app_bundle"
codesign --verify --deep --strict --verbose=2 "$app_bundle"
codesign --verify --strict --all-architectures "$menubar_bin"

verify_archs() {
  local bin=$1 name=$2 got
  got=$(lipo -archs "$bin")
  [[ $(printf '%s\n' $got | sort | tr '\n' ' ') == "$(printf '%s\n' $expected_archs | sort | tr '\n' ' ')" ]] \
    || { echo "Unexpected architectures for $name: $got (wanted: $expected_archs)" >&2; exit 1; }
  printf '%s' "$got"
}

archs=$(verify_archs "$program" 'loupe-term')
menubar_archs=$(verify_archs "$menubar_bin" 'Loupe.app')
echo "Architectures (loupe-term): $archs"
echo "Architectures (Loupe.app): $menubar_archs"

term_deps=''
menubar_deps=''
minos=''
for arch in $archs; do
  echo "Dynamic dependencies (loupe-term, $arch):"
  one=$(check_term_deps "$program" "$arch")
  printf '%s\n' "$one"
  term_deps="$term_deps$arch:
$one
"
  m=$(min_macos "$program" "$arch")
  echo "Minimum macOS (loupe-term, $arch): $m"
  [[ $m == "$MACOSX_DEPLOYMENT_TARGET" ]] || { echo "The $arch loupe-term binary asks for macOS $m, not $MACOSX_DEPLOYMENT_TARGET" >&2; exit 1; }
  minos=$m

  echo "Dynamic dependencies (Loupe.app, $arch):"
  one_mb=$(check_menubar_deps "$menubar_bin" "$arch")
  printf '%s\n' "$one_mb"
  menubar_deps="$menubar_deps$arch:
$one_mb
"
  m_mb=$(min_macos "$menubar_bin" "$arch")
  echo "Minimum macOS (Loupe.app, $arch): $m_mb"
  [[ $m_mb == "$MACOSX_DEPLOYMENT_TARGET" ]] || { echo "The $arch Loupe.app binary asks for macOS $m_mb, not $MACOSX_DEPLOYMENT_TARGET" >&2; exit 1; }
done

term_signature=$(codesign -dv --verbose=2 "$program" 2>&1 | grep -E '^((Identifier|Format|Signature|TeamIdentifier)=|CodeDirectory )' || true)
[[ $term_signature == *'Signature=adhoc'* ]] || { echo 'loupe-term is not ad hoc signed' >&2; exit 1; }
printf 'Signature (loupe-term):\n%s\n' "$term_signature"

app_signature=$(codesign -dv --verbose=2 "$app_bundle" 2>&1 | grep -E '^((Identifier|Format|Signature|TeamIdentifier)=|CodeDirectory )' || true)
[[ $app_signature == *'Signature=adhoc'* ]] || { echo 'Loupe.app is not ad hoc signed' >&2; exit 1; }
printf 'Signature (Loupe.app):\n%s\n' "$app_signature"

# Safe headless CLI smoke check against an empty T3CODE_HOME (never reads ~/.t3 or opens a window).
smoke_home=$(mktemp -d)
trap 'rm -rf -- "$smoke_home"' EXIT
T3CODE_HOME="$smoke_home" "$program" --version
T3CODE_HOME="$smoke_home" "$menubar_bin" --version
T3CODE_HOME="$smoke_home" "$menubar_bin" --help >/dev/null
rm -rf -- "$smoke_home"
trap - EXIT

cp LICENSE THIRD-PARTY-NOTICES.md "$out/$folder/"
cat > "$out/$folder/README" <<EOF
Loupe $version for macOS ($label)

This is a preview of the macOS dashboard (loupe-term) and menu bar item (Loupe.app).

Loupe shows your T3 Code agents in the terminal and in your macOS menu bar.
T3 Code must be installed on this same Mac: Loupe reads its local database,
read-only.

Try the terminal dashboard, from this folder, on made-up data (touches none of yours):

  ./loupe-term --demo

Start the menu bar watcher (shows agent state in your menu bar and sends
"Needs you" macOS notifications respecting Focus / Do Not Disturb):

  open ./Loupe.app
  # or from the terminal (supports --calm, --interval, --db):
  ./loupe-term --menubar

Keep them: copy loupe-term to a folder on your PATH, and copy Loupe.app to
~/Applications or /Applications:

  mkdir -p ~/.local/bin ~/Applications
  cp loupe-term ~/.local/bin/loupe
  cp -R Loupe.app ~/Applications/

Then run loupe or loupe --menubar. If ~/.local/bin is not on your PATH, add it
to your shell configuration yourself; nothing here changes it for you.

Both binaries are signed ad hoc, not by an Apple developer account. If macOS
blocks a copy downloaded with a browser, open System Settings > Privacy &
Security and allow it there, or remove the quarantine mark yourself.

THIRD-PARTY-NOTICES.md contains third-party notices.

BUILD-INFO says which commit this was built from, the architectures, the
oldest macOS it runs on, the dynamic dependencies, and the signatures.
EOF
{
  printf 'Commit: %s\n' "$(git rev-parse HEAD)"
  if [[ -n $(git status --porcelain --untracked-files=normal) ]]; then echo 'Working tree: dirty'; else echo 'Working tree: clean'; fi
  rustc -vV
  printf 'Target: %s\nArchitectures: %s\nMinimum macOS: %s\n' "$label" "$archs" "$minos"
  printf 'Dynamic dependencies (loupe-term):\n%s' "$term_deps"
  printf 'Dynamic dependencies (Loupe.app):\n%s' "$menubar_deps"
  printf 'Signature (loupe-term):\n%s\n' "$term_signature"
  printf 'Signature (Loupe.app):\n%s\n' "$app_signature"
} > "$out/$folder/BUILD-INFO"

# No macOS metadata (._ files, extended attributes) and no local user or group names in the archive.
COPYFILE_DISABLE=1 tar -C "$out" --no-xattrs --uid 0 --gid 0 --uname root --gname wheel -cf - "$folder" | gzip -n > "$out/$archive"
(cd "$out" && shasum -a 256 "$archive" > SHA256SUMS)
printf 'Archive: %s\n' "$out/$archive"
