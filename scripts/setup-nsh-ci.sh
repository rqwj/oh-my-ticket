#!/usr/bin/env bash
# Only used on the arm64 macOS runners. Keep NSH's runtime beside its CLI.
set -euo pipefail
: "${RUNNER_TEMP:?missing runner temp directory}"
: "${GITHUB_PATH:?missing Actions path file}"
test "$(uname -sm)" = "Darwin arm64"
version=0.10.0
sha=023f7b2d5c6fa2cc8d4bfe7e65810424234bdd0b3eb4f2f7d0f4dfec96026301
dest="$(mktemp -d "$RUNNER_TEMP/omt-nsh.XXXXXXXX")"
curl --fail --silent --show-error --location --retry 3 --proto '=https' \
  "https://github.com/longbridge/nsh/releases/download/v${version}/nsh-macos-arm64.tar.gz" \
  --output "$dest/nsh.tar.gz"
(cd "$dest" && echo "$sha  nsh.tar.gz" | shasum -a 256 -c - && tar -xzf nsh.tar.gz)
cmp apps/desktop-nsh/NSH-LICENSE-APACHE "$dest/nsh/LICENSE-APACHE"
"$dest/nsh/bin/nsh" --version
echo "$dest/nsh/bin" >> "$GITHUB_PATH"
