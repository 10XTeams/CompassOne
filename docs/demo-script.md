# README demo: storyboard

The demo (`docs/demo.gif`, `docs/demo.mp4`) is rendered from the real app, not screen-recorded: the `demo_frames`
screenshot test drives the English UI off-screen at a fixed 12.5 fps, then `scripts/make-demo-gif.sh` adds the caption cards
and the end card. It runs in a throwaway HOME (clean prompt, small demo repo, fake agent screens), so no real paths, settings or usage data appear.

```bash
source ~/.cargo/env
VG_SHOTS=/tmp/demo cargo test -p vg-app --features whisper demo_frames -- --ignored --nocapture   # ~4 min, 261 frames
scripts/make-demo-gif.sh /tmp/demo                                                                # writes docs/demo.gif + docs/demo.mp4
```

To change a scene, edit `demo_frames` in `crates/vg-app/src/shots.rs`; captions and their timing come from `reel.caption(...)` calls there.

| Time | Scene | What happens on screen | Caption card |
|---|---|---|---|
| 0.0–3.9 s | 1. Push to talk | Repo with `git status` shown. Space held: red "Listening" capsule with a live level meter, the live caption grows word by word: *git checkout -b voice-captions*. "Transcribing…" | Hold Space and talk · offline Whisper with live captions |
| 3.9–7.2 s | 1. Lands at the cursor | The command appears at the prompt and waits; status bar: *Inserted: …*. Then Enter is pressed and the prompt shows the new branch | It lands at your cursor. You press Enter, never the app. |
| 7.2–10.4 s | 2. Status lights | New tab, 2x2 split, four agents (api-server, web-app, docs, infra); pane list open: red fan *Running*, yellow/red *Needs input*, yellow/green *Done*, green | One light per pane: working · waiting for you · done |
| 10.4–13.1 s | 2. Your turn | api-server finishes and starts blinking yellow/green | Blinking yellow means it's your turn |
| 13.1–17.5 s | 3. Usage insights | ⌘I panel with sample data: Usage tab (tokens, cost, daily chart, models), then Advice | ⌘I  See where your Claude Code tokens and dollars go |
| 17.5–20.9 s | 4. Folder beside the terminal | Back to tab 1, file panel on the left, Preview view showing `logo.png` with the thumbnail strip | Your project folder, right beside the terminal |
| 20.9–23.7 s | End card | Icon, "CompassOne", tagline, `brew install --cask 10xteams/tap/compassone`, repo URL | — |

Notes
- Voice states (listening, transcribing, live caption) and the four status lights are set through test-only hooks
  (`preview_voice`, `caption`, `PaneShared::forced_status`); everything else is the real app with real shells.
- The GIF is 960 px wide, 128-color palette, about 0.8 MB; the MP4 is the sharper option where video is supported.
