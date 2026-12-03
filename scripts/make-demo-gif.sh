#!/usr/bin/env bash
# Builds the README demo (docs/demo.gif + docs/demo.mp4) from frames rendered by the `demo_frames` screenshot test.
#
#   source ~/.cargo/env
#   VG_SHOTS=/tmp/demo cargo test -p vg-app --features whisper demo_frames -- --ignored --nocapture
#   scripts/make-demo-gif.sh /tmp/demo
#
# The storyboard (scenes, captions, timing) is in docs/demo-script.md. Needs ffmpeg (with drawtext) and macOS system fonts.
set -euo pipefail

src="${1:?usage: make-demo-gif.sh <VG_SHOTS dir>}"
frames="$src/frames"
root="$(cd "$(dirname "$0")/.." && pwd)"
out="${2:-$root/docs}"
fps=12.5
width=960          # GIF width; frames are rendered at 2240x1400
end_secs=2.8       # end card held on the last frame

font=/System/Library/Fonts/SFNS.ttf
mono=/System/Library/Fonts/SFNSMono.ttf
icon="$root/packaging/macos/AppIcon.png"

[ -f "$frames/captions.tsv" ] || { echo "no $frames/captions.tsv: run the demo_frames test first" >&2; exit 1; }
total=$(awk 'NR==1{print $2}' "$frames/captions.tsv")

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Caption cards: one drawtext per line of captions.tsv, text read from a file so quotes need no escaping
filters="tpad=stop_mode=clone:stop_duration=$end_secs"
i=0
while IFS=$'\t' read -r start end text; do
  printf '%s' "$text" > "$work/cap$i.txt"
  filters+=",drawtext=fontfile=$font:textfile=$work/cap$i.txt:fontsize=46:fontcolor=white"
  filters+=":box=1:boxcolor=0x0b0b0f@0.82:boxborderw=26:x=(w-text_w)/2:y=h-250"
  filters+=":enable='between(t,$start,$end)'"
  i=$((i + 1))
done < <(tail -n +2 "$frames/captions.tsv")

# End card: dim the last frame, icon + name + tagline + install command
e="gte(t,$total)"
printf '%s' "Voice-first terminal for Claude Code" > "$work/tag.txt"
printf '%s' "brew install --cask 10xteams/tap/compassone" > "$work/brew.txt"
printf '%s' "github.com/10XTeams/CompassOne" > "$work/url.txt"
filters+=",drawbox=x=0:y=0:w=iw:h=ih:color=0x0b0b0f@0.88:t=fill:enable='$e'"
card="[base][logo]overlay=x=(W-w)/2:y=H/2-400:enable='$e'"
card+=",drawtext=fontfile=$font:text=CompassOne:fontsize=110:fontcolor=white:x=(w-text_w)/2:y=h/2-90:enable='$e'"
card+=",drawtext=fontfile=$font:textfile=$work/tag.txt:fontsize=48:fontcolor=0xb8b8c0:x=(w-text_w)/2:y=h/2+50:enable='$e'"
card+=",drawtext=fontfile=$mono:textfile=$work/brew.txt:fontsize=40:fontcolor=0x8fd18f:box=1:boxcolor=0x1d1d24:boxborderw=22:x=(w-text_w)/2:y=h/2+170:enable='$e'"
card+=",drawtext=fontfile=$font:textfile=$work/url.txt:fontsize=36:fontcolor=0x8a8a94:x=(w-text_w)/2:y=h/2+290:enable='$e'"

graph="[0:v]$filters[base];[1:v]scale=230:-1[logo];$card,scale=$width:-1:flags=lanczos[v]"

ffmpeg -loglevel error -y -framerate "$fps" -i "$frames/f%04d.png" -i "$icon" \
  -filter_complex "$graph" -map '[v]' -c:v libx264 -pix_fmt yuv420p -crf 20 -preset slow -movflags +faststart \
  "$out/demo.mp4"

ffmpeg -loglevel error -y -i "$out/demo.mp4" \
  -vf "fps=$fps,split[a][b];[a]palettegen=max_colors=128:stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle" \
  "$out/demo.gif"

ls -lh "$out/demo.gif" "$out/demo.mp4"
