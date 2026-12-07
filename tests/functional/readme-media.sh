#!/usr/bin/env bash
# Retakes the README's pictures of the console (README.md, top):
#
#   tests/functional/readme-media.sh [--no-build]
#
# Runs specs/readme-media.spec.ts on the functional stack (run.sh; model
# answers come from its stand-in Bedrock, so nothing is billed), then writes
#
#   apps/docs/public/images/console-playground.gif   the recorded Playground
#   apps/docs/public/images/console-usage.png        the usage dashboard
#
# Needs what run.sh needs (Docker, npm ci and Playwright's Chromium in
# tests/functional) plus ffmpeg. The stack listens on port 8080, as the
# quickstart's does, so the code the Playground shows names
# http://localhost:8080; GATEWAY_HTTP_PORT changes it. --no-build uses
# gateway:local and gateway-admin:local as they are, e.g. a release's images
# tagged so:
#   docker tag ghcr.io/qucelerate/ai-gateway:latest gateway:local
#   docker tag ghcr.io/qucelerate/ai-gateway-admin:latest gateway-admin:local
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
images="$root/apps/docs/public/images"

command -v ffmpeg >/dev/null || { echo "readme-media: ffmpeg is needed" >&2; exit 1; }

raw="$(mktemp -d)"
trap 'rm -rf "$raw"' EXIT

GATEWAY_HTTP_PORT="${GATEWAY_HTTP_PORT:-8080}" README_MEDIA="$raw" \
  "$here/run.sh" "$@" specs/readme-media.spec.ts

# The recording starts when the page opens; keep the part the spec marked
# (from the Playground's first frame to the code dialog), 10 frames a
# second, 960 pixels wide, with one palette made for the clip.
read -r video start end < <(node -e '
  const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
  console.log(r.video, (r.start / 1000).toFixed(2), (r.end / 1000).toFixed(2));
' "$raw/recording.json")
filters="fps=10,scale=960:-1:flags=lanczos"
ffmpeg -v error -y -ss "$start" -to "$end" -i "$video" \
  -vf "$filters,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle" \
  -loop 0 "$images/console-playground.gif"
cp "$raw/usage.png" "$images/console-usage.png"
ls -l "$images"/console-*
