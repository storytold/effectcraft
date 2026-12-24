#!/usr/bin/env bash
# Check the macOS release artifacts package.sh wrote, as users download them, without running them:
#
#   $DIST/effectcraft-<version>-macos-<arch>.dmg       image checksum and signature; holds exactly
#                                                     EffectCraft.app and the /Applications link
#     EffectCraft.app (in the image, mounted read-only) passes `codesign --verify --strict --deep`;
#                                                     the version, bundle ID and architectures of
#                                                     EffectCraft and the bundled effectcraft-cli
#   $DIST/effectcraft-cli-<version>-macos-<arch>.zip   holds effectcraft-cli for the same
#                                                     architectures, version and signature intact
#
# Usage: packaging/macos/verify.sh [--arch universal|aarch64|x86_64]
#
# MACOS_SIGN_IDENTITY (other than "-") requires Developer ID signatures with a secure timestamp,
# the hardened runtime on executables and the expected APPLE_TEAM_ID when supplied. If APPLE_ID,
# APPLE_PASSWORD and APPLE_TEAM_ID are all set too, require stapled tickets on the DMG and app
# and Gatekeeper's notarized verdict on the DMG, app and standalone CLI. For a bare Mach-O,
# spctl --assess --type install looks the ticket up online.
# Local ad-hoc builds still require intact signatures. Neither the app nor either CLI is executed.
set -euo pipefail
# shellcheck source=../env.sh
. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"

ARCH=universal
while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      [[ $# -ge 2 ]] || { echo "missing --arch value" >&2; exit 2; }
      ARCH="$2"; shift 2 ;;
    -h | --help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$ARCH" in
  universal) WANT_ARCHS="arm64 x86_64" ;;
  aarch64) WANT_ARCHS="arm64" ;;
  x86_64) WANT_ARCHS="x86_64" ;;
  *) echo "unknown --arch $ARCH" >&2; exit 2 ;;
esac

DMG="$DIST/effectcraft-$VERSION-macos-$ARCH.dmg"
CLI_ZIP="$DIST/effectcraft-cli-$VERSION-macos-$ARCH.zip"
APP_NAME=EffectCraft.app
SIGNED=0
NOTARIZED=0
if [[ "${MACOS_SIGN_IDENTITY:--}" != "-" ]]; then
  SIGNED=1
  if [[ -n "${APPLE_ID:-}" && -n "${APPLE_PASSWORD:-}" && -n "${APPLE_TEAM_ID:-}" ]]; then
    NOTARIZED=1
  fi
fi

FAILED=0
die() { echo "error: $*" >&2; exit 1; }
fail() {
  if [[ "$SIGNED" = 1 ]]; then
    echo "error: $*" >&2
    FAILED=1
  else
    warn "$* (ad-hoc build)"
  fi
}

# Retry Apple's online services: spctl's ticket lookup can lag behind notarytool's "Accepted", and
# `stapler validate` asks CloudKit, which sometimes drops the connection (error 68).
retry() {
  local attempt out
  for attempt in 1 2 3 4 5; do
    if out="$("$@" 2>&1)"; then printf '%s\n' "$out"; return 0; fi
    [[ "$attempt" = 5 ]] || sleep $((attempt * 10))
  done
  printf '%s\n' "$out" >&2
  return 1
}

# Sorted architectures of a Mach-O, space separated.
archs_of() { lipo -archs "$1" | tr ' ' '\n' | awk 'NF' | sort | paste -sd ' ' -; }
check_archs() {
  local have
  have="$(archs_of "$2")" || die "$1 is not a Mach-O binary"
  [[ "$have" == "$WANT_ARCHS" ]] || die "$1 architectures mismatch (want: $WANT_ARCHS, has: $have)"
}

# The binaries embed the "<name> <version>" banner printed by --version.
# Inspect each signed slice separately, including those this host cannot execute.
check_banner_version() {
  local what="$1" path="$2" name="$3" slice binary banner
  for slice in $WANT_ARCHS; do
    binary="$path"
    if [[ "$ARCH" = universal ]]; then
      binary="$WORK/banner-slice"
      lipo "$path" -thin "$slice" -output "$binary"
    fi
    # The banner literal has no terminator in the binary, so an open-ended match can run into
    # whatever string the linker placed next. Match one whole SemVer-shaped banner (core,
    # optional -prerelease, optional +build) and require it to equal the expected version:
    # a stable banner followed by unrelated text still matches, while a prerelease or build
    # banner never passes for the stable release (or the reverse).
    banner="$(LC_ALL=C grep -aoE "$name [0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?" "$binary" | sort -u)" \
      || die "$what ($slice) has no readable version banner"
    [[ "$banner" == "$name $VERSION" ]] \
      || die "$what ($slice) reports '$banner', expected $name $VERSION"
  done
}

# Developer ID, team, hardened runtime and timestamp of one signature (strict checks only warn ad hoc).
check_release_signature() {
  local what="$1" path="$2" identifier="${3:-}" details slice slices
  # codesign -d reports only the host slice of a universal binary; inspect every slice.
  # Bundles and the DMG are not Mach-O, so they get one display without --arch.
  if [[ -f "$path" && "$path" != *.dmg ]]; then slices="$WANT_ARCHS"; else slices=""; fi
  for slice in $slices ""; do
    [[ -n "$slice" || -z "$slices" ]] || continue
    if [[ -n "$slice" ]]; then
      details="$(codesign -d --verbose=2 --arch "$slice" "$path" 2>&1)" \
        || die "cannot read the signature of $what ($slice)"
    else
      details="$(codesign -d --verbose=2 "$path" 2>&1)" || die "cannot read the signature of $what"
    fi
    grep -E '^(Identifier|CodeDirectory|Authority|Timestamp|TeamIdentifier)[= ]' <<<"$details" || true
    if [[ -n "$identifier" ]] && ! grep -Fqx "Identifier=$identifier" <<<"$details"; then
      die "$what${slice:+ ($slice)} has the wrong signing identifier (want $identifier)"
    fi
    grep -q '^Authority=Developer ID Application:' <<<"$details" \
      || fail "$what${slice:+ ($slice)} is not signed with a Developer ID Application identity"
    [[ -z "${APPLE_TEAM_ID:-}" ]] || grep -Fqx "TeamIdentifier=$APPLE_TEAM_ID" <<<"$details" \
      || fail "$what${slice:+ ($slice)} is not signed by team $APPLE_TEAM_ID"
    grep -q '^Timestamp=' <<<"$details" || fail "$what${slice:+ ($slice)} signature has no secure timestamp"
    # The DMG's signature has no code directory flags; executables must have the hardened runtime.
    if [[ "$path" != *.dmg ]]; then
      grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' <<<"$details" \
        || fail "$what${slice:+ ($slice)} is not signed with the hardened runtime"
    fi
  done
}

check_notarized() {
  local what="$1" out
  shift
  if out="$(retry spctl --assess -vv "$@" 2>&1)"; then
    printf '%s\n' "$out"
    grep -q 'source=Notarized Developer ID' <<<"$out" || fail "Gatekeeper accepts $what but not as notarized"
  else
    printf '%s\n' "$out"
    fail "Gatekeeper rejects $what"
  fi
}

for f in "$DMG" "$CLI_ZIP"; do
  [[ -f "$f" && ! -L "$f" ]] || die "missing $f (run package.sh --arch $ARCH first)"
done

WORK="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/effectcraft-verify.XXXXXX")"
MOUNT="$WORK/dmg"
DEVICE=''
detach() {
  [[ -n "$DEVICE" ]] || return 0
  # An interrupted or failed attach might not have mounted anything.
  if [[ "$DEVICE" == "$MOUNT" ]]; then
    local parent volume
    parent="$(stat -f %d "$WORK")" && volume="$(stat -f %d "$MOUNT")" || return 1
    [[ "$parent" != "$volume" ]] || return 0
  fi
  hdiutil detach "$DEVICE" >/dev/null 2>&1 || hdiutil detach -force "$DEVICE" >/dev/null 2>&1 || return 1
  DEVICE=''
}
cleanup() {
  # Never delete through a volume that is still mounted: leave the work directory instead.
  if detach; then
    rm -rf -- "$WORK"
  else
    warn "could not detach $DEVICE; left $WORK in place"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---- CLI zip -----------------------------------------------------------------------------------
echo "==> $(basename "$CLI_ZIP")"
ditto -x -k --norsrc --noextattr "$CLI_ZIP" "$WORK/cli"
CLI="$WORK/cli/effectcraft-cli-$VERSION-macos-$ARCH/effectcraft-cli"
[[ -f "$CLI" && -x "$CLI" && ! -L "$CLI" ]] \
  || die "$(basename "$CLI_ZIP") has no executable effectcraft-cli-$VERSION-macos-$ARCH/effectcraft-cli"
check_archs effectcraft-cli "$CLI"
codesign --verify --strict --verbose=2 "$CLI"
check_release_signature "effectcraft-cli (zip)" "$CLI"
check_banner_version "effectcraft-cli (zip)" "$CLI" effectcraft-cli
[[ "$NOTARIZED" = 0 ]] || check_notarized "effectcraft-cli (zip)" --type install "$CLI"

# ---- DMG ---------------------------------------------------------------------------------------
echo "==> $(basename "$DMG")"
hdiutil verify -quiet "$DMG" || die "$(basename "$DMG") fails its checksum"
codesign --verify --strict --verbose=2 "$DMG"
check_release_signature "the DMG" "$DMG"
if [[ "$NOTARIZED" = 1 ]]; then
  retry xcrun stapler validate "$DMG" || fail "no notarization ticket stapled to the DMG"
  check_notarized "the DMG" --type open --context context:primary-signature "$DMG"
fi

mkdir "$MOUNT"
# hdiutil accepts the mount point too. Keep it as a fallback across signals and plist errors.
DEVICE="$MOUNT"
attached="$(hdiutil attach -readonly -nobrowse -noautoopen -noverify -plist -mountpoint "$MOUNT" "$DMG")" \
  || die "cannot attach $(basename "$DMG")"
device_node="$(plutil -extract system-entities.0.dev-entry raw -o - - <<<"$attached")" \
  || die "cannot find the attached device of $(basename "$DMG")"
[[ -n "$device_node" ]] || die "empty device name for $(basename "$DMG")"
DEVICE="$device_node"

# Exactly the app and the drag target; anything else (a second app, a stray file) is a packaging bug.
entries="$(cd "$MOUNT" && find . -mindepth 1 -maxdepth 1 ! -name '.*' | sed 's|^\./||' | LC_ALL=C sort | paste -sd ' ' -)"
[[ "$entries" == "Applications $APP_NAME" ]] || die "the DMG holds '$entries', not 'Applications $APP_NAME'"
[[ -L "$MOUNT/Applications" && "$(readlink "$MOUNT/Applications")" == /Applications ]] \
  || die "the DMG's Applications entry is not a link to /Applications"

APP="$MOUNT/$APP_NAME"
echo "==> $APP_NAME (in the DMG)"
[[ -d "$APP" && ! -L "$APP" ]] || die "$APP_NAME in the DMG is not a bundle directory"
plist() { plutil -extract "$1" raw -o - "$APP/Contents/Info.plist" 2>/dev/null || true; }
[[ "$(plist CFBundleIdentifier)" == ai.storyteller.effectcraft ]] || die "$APP_NAME has bundle ID '$(plist CFBundleIdentifier)'"
[[ "$(plist CFBundleExecutable)" == EffectCraft ]] || die "$APP_NAME has executable '$(plist CFBundleExecutable)'"
[[ "$(plist EffectCraftVersion)" == "$VERSION" ]] || die "$APP_NAME is version '$(plist EffectCraftVersion)', not $VERSION"
[[ "$(plist CFBundleShortVersionString)" == "${VERSION%%-*}" ]] \
  || die "$APP_NAME has CFBundleShortVersionString '$(plist CFBundleShortVersionString)', not ${VERSION%%-*}"
for bin in EffectCraft effectcraft-cli; do
  [[ -f "$APP/Contents/MacOS/$bin" && -x "$APP/Contents/MacOS/$bin" && ! -L "$APP/Contents/MacOS/$bin" ]] \
    || die "$APP_NAME has no executable Contents/MacOS/$bin"
  check_archs "$APP_NAME/Contents/MacOS/$bin" "$APP/Contents/MacOS/$bin"
done
# Integrity of the app as users install it; like the signature, this holds even ad hoc.
codesign --verify --strict --deep --verbose=2 "$APP"
check_release_signature "$APP_NAME" "$APP" ai.storyteller.effectcraft
check_release_signature "$APP_NAME's effectcraft-cli" "$APP/Contents/MacOS/effectcraft-cli" ai.storyteller.effectcraft-cli
check_banner_version "$APP_NAME's EffectCraft" "$APP/Contents/MacOS/EffectCraft" effectcraft
check_banner_version "$APP_NAME's effectcraft-cli" "$APP/Contents/MacOS/effectcraft-cli" effectcraft-cli
if [[ "$NOTARIZED" = 1 ]]; then
  retry xcrun stapler validate "$APP" || fail "no notarization ticket stapled to $APP_NAME"
  check_notarized "$APP_NAME" --type execute "$APP"
fi
detach || die "cannot detach $(basename "$DMG")"

if [[ "$FAILED" != 0 ]]; then
  die "macOS $ARCH artifacts failed verification"
fi
if [[ "$NOTARIZED" = 1 ]]; then
  result="Developer ID signed by team $APPLE_TEAM_ID (hardened runtime, timestamp), notarized; DMG and app stapled"
elif [[ "$SIGNED" = 1 ]]; then
  result="Developer ID signed (hardened runtime, timestamp), notarization not checked"
else
  result="signature intact; Developer ID and notarization not required (ad-hoc build)"
fi
echo "==> verified $ARCH ($WANT_ARCHS), EffectCraft $VERSION: $result"
if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
  echo "- macOS \`$(basename "$DMG")\` ($APP_NAME inside), \`$(basename "$CLI_ZIP")\`: $result" >>"$GITHUB_STEP_SUMMARY"
fi
