#!/usr/bin/env bash
# Notarize a signed macOS .app bundle with Apple's notarytool, staple the
# ticket onto the bundle, verify Gatekeeper acceptance, and optionally write
# a distributable zip containing the stapled bundle.
#
# Usage:
#   scripts/notarize.sh <path/to/App.app> [output.zip]
#
# Credentials (one of):
#   - Local keychain profile: HAL_NOTARY_PROFILE=hal-notary
#     (created once with `xcrun notarytool store-credentials ...`)
#   - App Store Connect API key (CI):
#     APPLE_NOTARY_KEY_PATH, APPLE_NOTARY_KEY_ID, APPLE_NOTARY_ISSUER_ID
set -euo pipefail

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  echo "Usage: $0 <path/to/App.app> [output.zip]" >&2
  exit 2
fi

app=${1%/}
out_zip=${2:-}

if [ ! -d "$app" ]; then
  echo "notarize: $app is not a directory" >&2
  exit 1
fi

auth_args=()
if [ -n "${HAL_NOTARY_PROFILE:-}" ]; then
  auth_args=(--keychain-profile "$HAL_NOTARY_PROFILE")
elif [ -n "${APPLE_NOTARY_KEY_PATH:-}" ] && [ -n "${APPLE_NOTARY_KEY_ID:-}" ] && [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ]; then
  auth_args=(--key "$APPLE_NOTARY_KEY_PATH" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID")
else
  echo "notarize: set HAL_NOTARY_PROFILE or APPLE_NOTARY_KEY_PATH + APPLE_NOTARY_KEY_ID + APPLE_NOTARY_ISSUER_ID" >&2
  exit 1
fi

codesign --verify --deep --strict --verbose=2 "$app"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

submit_zip="$tmp/submit.zip"
ditto -c -k --keepParent "$app" "$submit_zip"

echo "notarize: submitting $app to Apple..."
result_json="$tmp/result.json"
set +e
xcrun notarytool submit "$submit_zip" "${auth_args[@]}" --wait --output-format json >"$result_json"
submit_status=$?
set -e

cat "$result_json"
submission_id=$(/usr/bin/plutil -extract id raw -o - "$result_json" 2>/dev/null || true)
notary_status=$(/usr/bin/plutil -extract status raw -o - "$result_json" 2>/dev/null || true)

if [ "$submit_status" -ne 0 ] || [ "$notary_status" != "Accepted" ]; then
  echo "notarize: submission failed (exit=$submit_status status=${notary_status:-unknown})" >&2
  if [ -n "$submission_id" ]; then
    echo "notarize: fetching Apple notary log for $submission_id..." >&2
    xcrun notarytool log "$submission_id" "${auth_args[@]}" >&2 || true
  fi
  exit 1
fi

echo "notarize: stapling ticket to $app..."
xcrun stapler staple "$app"
xcrun stapler validate "$app"
spctl -a -vvv -t exec "$app"

if [ -n "$out_zip" ]; then
  mkdir -p "$(dirname "$out_zip")"
  # `ditto` keeps modification times: prebuilt plugins must stay newer than
  # their sources, or the app treats them as out of date.
  rm -f "$out_zip"
  ditto -c -k --keepParent "$app" "$out_zip"
  echo "notarize: wrote stapled archive $out_zip"
fi
