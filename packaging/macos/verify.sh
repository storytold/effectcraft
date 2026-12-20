#!/usr/bin/env bash
# Check the macOS release artifacts package.sh wrote, as users download them, without running them:
#
#   $DIST/effectcraft-<version>-macos-<arch>.dmg       image checksum and signature; holds exactly
#                                                     EffectCraft.app and the /Applications link
#     EffectCraft.app (in the image, mounted read-only) passes `codesign --verify --strict --deep`;
#                                                     the version, bundle ID and architectures of
#                                                     EffectCraft and the bundled effectcraft-cli
#   $DIST/effectcraft-cli-<version>-macos-<arch>.zip   holds effectcraft-cli for the same
#                                                     architectures, signature intact
#
# Usage: packaging/macos/verify.sh [--arch universal|aarch64|x86_64]
#
# With a real signing identity and notarization credentials in the environment (the same
# MACOS_SIGN_IDENTITY / APPLE_ID / APPLE_PASSWORD / APPLE_TEAM_ID that package.sh uses), the release
# checks are strict too: the DMG, the app, its bundled CLI and the CLI zip's binary are Developer ID
# signed by team APPLE_TEAM_ID with the hardened runtime and a secure timestamp; the DMG and the app
# carry stapled tickets, and Gatekeeper accepts the DMG, the app and the CLI as notarized (for a bare
# Mach-O, `spctl --assess --type install` looks the ticket up online). Without them (local ad-hoc
# builds) those checks only warn, matching package.sh. Nothing here reads or prints a secret's value;
# it only tests whether one is set. No binary is executed (package.sh runs `--version`).
set -euo pipefail
# shellcheck source=../env.sh
. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"

ARCH=universal
while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      [[ $# -ge 2 ]] || { echo "missing --arch value" >&2; exit 2; }
      ARCH="$2"; shift 2 ;;
    -h | --help) sed -n '2,21p' "$0"; exit 0 ;;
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
STRICT=0
if [[ "${MACOS_SIGN_IDENTITY:--}" != "-" ]] && [[ -n "${APPLE_ID:-}" ]] && [[ -n "${APPLE_PASSWORD:-}" ]] && [[ -n "${APPLE_TEAM_ID:-}" ]]; then
  STRICT=1
fi

FAILED=0
die() { echo "error: $*" >&2; exit 1; }
fail() {
  if [[ "$STRICT" = 1 ]]; then
    echo "error: $*" >&2
    FAILED=1
  else
    warn "$* (expected without signing secrets)"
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

# Developer ID, team, hardened runtime and timestamp of one signature (strict checks only warn ad hoc).
check_release_signature() {
  local what="$1" path="$2" identifier="${3:-}" details
  details="$(codesign -d --verbose=2 "$path" 2>&1)" || die "cannot read the signature of $what"
  grep -E '^(Identifier|CodeDirectory|Authority|Timestamp|TeamIdentifier)[= ]' <<<"$details" || true
  if [[ -n "$identifier" ]] && ! grep -qx "Identifier=$identifier" <<<"$details"; then
    die "$what has the wrong signing identifier (want $identifier)"
  fi
  grep -q '^Authority=Developer ID Application:' <<<"$details" \
    || fail "$what is not signed with a Developer ID Application identity"
  [[ -z "${APPLE_TEAM_ID:-}" ]] || grep -qx "TeamIdentifier=$APPLE_TEAM_ID" <<<"$details" \
    || fail "$what is not signed by team $APPLE_TEAM_ID"
  grep -q '^Timestamp=' <<<"$details" || fail "$what signature has no secure timestamp"
  # The DMG's signature has no code directory flags; executables must have the hardened runtime.
  if [[ "$path" != *.dmg ]]; then
    grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' <<<"$details" \
      || fail "$what is not signed with the hardened runtime"
  fi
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
[[ "$STRICT" = 0 ]] || check_notarized "effectcraft-cli (zip)" --type install "$CLI"

# ---- DMG ---------------------------------------------------------------------------------------
echo "==> $(basename "$DMG")"
hdiutil verify -quiet "$DMG" || die "$(basename "$DMG") fails its checksum"
codesign --verify --strict --verbose=2 "$DMG"
check_release_signature "the DMG" "$DMG"
if [[ "$STRICT" = 1 ]]; then
  retry xcrun stapler validate "$DMG" || fail "no notarization ticket stapled to the DMG"
  check_notarized "the DMG" --type open --context context:primary-signature "$DMG"
fi

mkdir "$MOUNT"
attached="$(hdiutil attach -readonly -nobrowse -noautoopen -noverify -plist -mountpoint "$MOUNT" "$DMG")" \
  || die "cannot attach $(basename "$DMG")"
DEVICE="$(plutil -extract system-entities.0.dev-entry raw -o - - <<<"$attached")" \
  || die "cannot find the attached device of $(basename "$DMG")"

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
if [[ "$STRICT" = 1 ]]; then
  retry xcrun stapler validate "$APP" || fail "no notarization ticket stapled to $APP_NAME"
  check_notarized "$APP_NAME" --type execute "$APP"
fi
detach || die "cannot detach $(basename "$DMG")"

if [[ "$FAILED" != 0 ]]; then
  die "macOS $ARCH artifacts failed verification"
fi
if [[ "$STRICT" = 1 ]]; then
  result="Developer ID signed by team $APPLE_TEAM_ID (hardened runtime, timestamp), notarized; DMG and app stapled"
else
  result="signature intact; Developer ID and notarization not required (no signing secrets)"
fi
echo "==> verified $ARCH ($WANT_ARCHS), EffectCraft $VERSION: $result"
if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
  echo "- macOS \`$(basename "$DMG")\` ($APP_NAME inside), \`$(basename "$CLI_ZIP")\`: $result" >>"$GITHUB_STEP_SUMMARY"
fi
