#!/usr/bin/env bash
# Retakes the README's pictures of the console (README.md, top):
#
#   tests/functional/readme-media.sh [--no-build]
#
# Runs specs/readme-media.spec.ts on the functional stack (run.sh; model
# answers come from its stand-in Bedrock, so nothing is billed), then writes
#
#   apps/docs/public/images/console-tour.gif         budgets, usage and a trace
#   apps/docs/public/images/console-usage.png        the usage dashboard
#
# Needs what run.sh needs (Docker, npm ci and Playwright's Chromium in
# tests/functional) plus ffmpeg. The stack listens on port 8080, as the
# quickstart's does; GATEWAY_HTTP_PORT changes it. --no-build uses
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

# The spec saved the tour as PNG frames named for when Chromium painted
# them (milliseconds), and the clip's start and end on the same clock. Each
# frame lasts until the next one; the last, until the end. The README gets
# a GIF 1280 pixels wide, 10 frames a second, with one palette made for the
# clip. With TOUR_VIDEO_DIR set, the tour is also written there, same size,
# as tour.mp4 and tour.webm, for the product page.
node -e '
  const fs = require("fs"), path = require("path");
  const { frames, start, end } = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
  const shots = fs.readdirSync(frames).filter(f => f.endsWith(".png"))
    .map(f => ({ f: path.join(frames, f), at: Number(f.slice(0, -4)) })).sort((a, b) => a.at - b.at);
  const first = Math.max(0, shots.findLastIndex(s => s.at <= start));
  const kept = shots.slice(first).filter(s => s.at < end);
  const lines = ["ffconcat version 1.0"];
  kept.forEach((s, k) => {
    const from = Math.max(s.at, start), to = k + 1 < kept.length ? kept[k + 1].at : end;
    lines.push(`file ${s.f}`, `duration ${((to - from) / 1000).toFixed(3)}`);
  });
  lines.push(`file ${kept[kept.length - 1].f}`);
  fs.writeFileSync(path.join(path.dirname(frames), "tour.ffconcat"), lines.join("\n") + "\n");
  console.log(`readme-media: ${kept.length} frames, ${((end - start) / 1000).toFixed(1)} s`);
' "$raw/recording.json"
concat=(-f concat -safe 0 -i "$raw/tour.ffconcat")
ffmpeg -v error -y "${concat[@]}" \
  -vf "fps=10,scale=1280:-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle" \
  -loop 0 "$images/console-tour.gif"
if [ -n "${TOUR_VIDEO_DIR:-}" ]; then
  mkdir -p "$TOUR_VIDEO_DIR"
  ffmpeg -v error -y "${concat[@]}" -vf "fps=30,format=yuv420p" -c:v libx264 -crf 20 -preset slow \
    -tune stillimage -movflags +faststart -an "$TOUR_VIDEO_DIR/tour.mp4"
  ffmpeg -v error -y "${concat[@]}" -vf "fps=30,format=yuv420p" -c:v libvpx-vp9 -crf 32 -b:v 0 \
    -row-mt 1 -an "$TOUR_VIDEO_DIR/tour.webm"
  ls -l "$TOUR_VIDEO_DIR"
fi
cp "$raw/usage.png" "$images/console-usage.png"
ls -l "$images"/console-*
