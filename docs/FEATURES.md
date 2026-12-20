# CompassOne — Feature Inventory

A complete inventory of what the app currently does, derived from the source. Each row names the file that
implements it, so this doubles as a map of the codebase.

[中文版 →](FEATURES.zh-CN.md)

**Stack:** Rust. UI in [egui](https://github.com/emilk/egui) / eframe, terminal emulation by
[alacritty_terminal](https://github.com/alacritty/alacritty), audio capture and the chime through
[cpal](https://github.com/RustAudio/cpal), optional in-process [whisper-rs](https://github.com/tazz4843/whisper-rs)
(whisper.cpp), HTTP via reqwest (rustls, no system OpenSSL). Three crates: `vg-core` (config, themes, text rewriting, shell
integration, loader — no GUI dependency), `vg-voice` (recording, preprocessing, recognition engines) and `vg-app`
(window, terminal widget, pipeline). ~9.9k lines of Rust in 46 files (~8.4k without unit tests). Cross-platform
(macOS / Linux / Windows); no external service is required to run — with the built-in whisper engine compiled in,
even speech recognition is fully offline.

---

## 1. Voice capture

| Feature | Detail | Source |
|---|---|---|
| Push-to-talk | Hold the **talk key** (<kbd>Space</kbd> by default) ≥ `voice-hold-ms` (250 ms by default) to record, release to stop. A quick tap below the threshold re-sends the key's normal keystroke (a space for Space), so typing is unaffected; system key-repeat is swallowed while holding. Only active while a terminal pane has keyboard focus; combinations with Ctrl / Alt / ⌘ are not intercepted; while the IME is composing (pinyin not yet committed) Space belongs to the IME. Losing focus abandons the key press and stops any recording in progress. | `crates/vg-app/src/ptt.rs`, `crates/vg-app/src/terminal/view.rs` |
| Configurable talk key | `voice-ptt-key` / "Talk key" in Settings: `Space` (default), `Insert`, `F13`–`F19` (any egui key name works in the config file, but non-printing keys are the sensible choice). Map CapsLock to F13 and talk with that while Space stays untouched. The status-bar capsule and the shortcut help follow the setting. | `crates/vg-core/src/config.rs`, `crates/vg-app/src/app.rs` (`ptt_key`) |
| Global hotkey | `voice-global-hotkey` (config file; unset by default), e.g. `ctrl+alt+space`, `cmd+shift+f13`, `f19`. **Push-to-talk while the window is in the background**; the result still lands in the active pane. Press to start; on release, stop if held longer than `voice-hold-ms`, otherwise keep recording and stop on the next press. macOS uses Carbon `RegisterEventHotKey` via direct FFI: the combination is claimed system-wide, no Accessibility permission needed, press and release are separate events, and the callback runs on the main-thread run loop, pushing into a channel and requesting a repaint. A bare letter or digit must carry a modifier (otherwise every app loses that key); function keys may stand alone. If another program owns the key or the spec is malformed, the "Global hotkey" row in Settings shows why. Other platforms are not supported yet. | `crates/vg-app/src/hotkey.rs`, `crates/vg-app/src/app.rs` (`sync_global_hotkey`) |
| Toggle recording | <kbd>⌘⇧M</kbd>, or click the voice capsule in the status bar. While recording the capsule turns red and shows "listening", a 28-bar level waveform (sampled roughly every 40 ms) and a timer; click again to stop. | `crates/vg-app/src/app.rs`, `crates/vg-app/src/chrome.rs` |
| Voice into text fields | If, when recording starts, keyboard focus is not in the terminal but in a text field (the <kbd>⌘F</kbd> search box, the tab-rename box, the dictionary or other fields in Settings), the result goes into that field instead of the terminal: it is handed to egui as a text input event, after giving the field its focus back (clicking the capsule to stop recording blurs it). So <kbd>⌘⇧M</kbd>, the capsule and the global hotkey all work; push-to-talk needs terminal focus and therefore does not apply here. The search box searches as soon as the text arrives. Text that lands in a field is not recorded for voice undo. | `crates/vg-app/src/app.rs` (`VoiceTarget`) |
| Recording | cpal opens the system default input device (or the one named by `voice-device`); f32 / i16 / u16 sample formats, multi-channel audio is averaged down to mono. cpal's `Stream` is not `Send` on macOS, so the stream is created and held on a dedicated thread; the main thread only sends "stop" over a channel and takes the clip back. The RMS level is updated continuously for the waveform. | `crates/vg-voice/src/recorder.rs` |
| Preprocessing | Linear-interpolation resampling to 16 kHz (the native rate of the Whisper family); leading and trailing silence trimmed with a 20 ms window at RMS threshold 0.01, keeping 200 ms of margin at each end so the onset is never clipped. All-silent, or less than 0.3 s of speech → recognition is skipped and the status bar says "didn't hear anything". | `crates/vg-voice/src/clip.rs`, `crates/vg-voice/src/lib.rs` |
| Final recognition | On release the whole clip goes to the engine; what gets typed is always this result. Recognition, correction and command generation run on a background thread and report back over a channel; the status-bar capsule shows the stage in turn ("recognizing…", "tidying…", "generating command…"). | `crates/vg-app/src/pipeline.rs` |
| Live captions | `voice-live-caption` / "Live captions" in Settings, on by default. While recording, a background thread re-transcribes the **last 20 s** of audio roughly every 0.7 s (only once at least 1 s is recorded and 0.5 s of new audio has arrived since the last pass) and shows the result in italics after the status-bar capsule; it stays until the final result replaces it. Each pass re-transcribes the whole window rather than appending, so early misheard words get corrected by later passes. Local engines only (in-process whisper, HTTP pointed at localhost): cloud APIs bill per call and external commands spawn a process each time, neither is worth running every second. Shares the engine with the final pass (whisper serializes internally); the caption thread exits after its current pass once the key is released. | `crates/vg-app/src/pipeline.rs` (`live_captions`), `crates/vg-voice/src/recorder.rs` (`LiveAudio`), `crates/vg-app/src/chrome.rs` |
| Output cleanup | Every engine's output is normalized the same way: lines joined into one (no space inserted between CJK characters), Whisper's bracketed annotations such as `[BLANK_AUDIO]` / `[Music]` removed. | `crates/vg-voice/src/engine.rs` (`clean_transcript`) |
| Hotwords | At the moment recording starts, a batch of proper nouns is appended to the Whisper prompt ("词汇:…" for Chinese, "Vocabulary: …" otherwise); live captions and the final pass share it. Sources: the manual `voice-hotwords` list (comma-separated, repeatable); with `voice-hotwords-auto` (on by default) also the file and folder names in the active pane's directory (hidden entries, names of ≤ 2 characters and names without letters skipped, longest first, at most 30) and the git branch (read from `.git/HEAD`, worktrees supported, no subprocess). Capped at 400 characters to stay inside Whisper's 224-token prompt window. The prompt-echo check compares against the fixed part of the prompt only, so a transcript that happens to be a filename is not discarded as a hallucination. The HTTP engine receives the hotwords through its `prompt` field too; the external-command engine does not. | `crates/vg-core/src/hotwords.rs`, `crates/vg-voice/src/engine.rs` (`TranscribeOptions::prompt`), `crates/vg-app/src/app.rs` (`hotwords`) |
| Punctuation | `voice-punctuation` / "Automatic punctuation" in Settings, on by default. Implemented as a prompt that steers Whisper-family models: for Chinese it asks for Simplified (otherwise Traditional slips in), with punctuation off it gives an unpunctuated example. Worth turning off when you mostly dictate shell commands — full stops are noise there. | `crates/vg-voice/src/engine.rs` (`TranscribeOptions::prompt`) |
| Permissions | Microphone permission is the system's dialog, which needs the `.app` bundle's `NSMicrophoneUsageDescription` (hence `make-app.sh`; a bare binary is not granted access). If no device is found or the stream fails to start, the error asks you to check the input device and microphone permission. | `crates/vg-voice/src/recorder.rs`, `packaging/macos/Info.plist` |

## 2. Recognition engines

The recognizer is **pluggable**, chosen by `voice-engine`. Every engine implements the same interface (`SpeechEngine`):
take a 16 kHz mono, silence-trimmed clip, return text. The engine is constructed before each recording starts, so a
misconfiguration fails immediately instead of after you have spoken; the status-bar capsule names the current engine
(e.g. `whisper · large-v3-turbo`).

| Engine | Detail | Source |
|---|---|---|
| `whisper` (built-in) | whisper.cpp in-process, behind the `whisper` (CPU) or `whisper-metal` (macOS GPU) cargo feature; needs cmake and a C++ compiler at build time. Models are ggml files: `voice-model` names one, otherwise the first `ggml-*.bin` (sorted by name) in `<config dir>/models/`. **Loaded once per process**, cached by model path and reloaded only when the path changes; the inference `WhisperState` (~460 MB of KV cache and Metal compute buffers) is likewise created once and reused, and the lock is held for the whole recognition. **`audio_ctx` shrinks with the recording length**: Whisper pads every input to 30 s and runs the encoder over all of it, which is where nearly all the latency goes; actual frames (50 per second) plus ~5 s of margin, rounded up to a multiple of 64 and clamped to [512, 1500] — about 3× faster for 4 s of speech on an M3, and the 512 floor exists because a smaller context makes the decoder hallucinate and repeat. Flash attention on; greedy decoding, single segment, no cross-segment context; threads = min(cores, 8). The model is **preloaded** in the background at app start so the first utterance does not wait, and **explicitly released** before exit — otherwise ggml's Metal device is torn down first at `exit` and aborts. | `crates/vg-voice/src/whisper.rs`, `crates/vg-voice/src/lib.rs` |
| One-click model download | When whisper is compiled in, the engine is auto or whisper, and there is no model (and, in auto, no other engine either), a download window opens on first launch; "Later" stops it from opening by itself (`model-prompt-dismissed`), while the status-bar capsule turns into "Download speech model" and Settings → whisper model still opens it. Four choices: large-v3-turbo quantized (574 MB, recommended), large-v3-turbo (1.6 GB), small (488 MB), base (148 MB). Tries huggingface.co, then hf-mirror.com; the proxy comes from environment variables, or `scutil --proxy` on macOS (an app launched from Finder has no shell environment), and local addresses always go direct. Writes `<file>.part` and resumes with HTTP Range: after a drop it reconnects to the same source at once as long as that attempt made progress, and moves on only after 3 attempts in a row with none; blocking reqwest's timeout applies per read, so only 30 s without a single byte counts as stuck and long downloads are never cut off. The length and the ggml magic `lmgg` are checked before the file is renamed into place, so a half-downloaded `.part` is never loaded as a model. On completion the path is saved as `voice-model` in settings and preloaded immediately, no restart. The progress bar shows downloaded / total, speed, time left and source; it can be cancelled (keeping what was downloaded) or sent to the background, with a percentage in the status-bar capsule. | `crates/vg-core/src/model_download.rs`, `crates/vg-app/src/model_ui.rs` |
| `command` (external program) | A `voice-command` template where `{wav}` becomes the path of a 16 kHz mono WAV temp file and `{lang}` the recognition language (both quoted for the platform shell), run through `sh -c` (`cmd /C` on Windows); stdout is the result. Example: `whisper-cli -m ~/models/ggml-base.bin -l {lang} -nt -f {wav}`. A non-zero exit reports the first 300 characters of stderr. Anything that can turn a WAV into text plugs in. | `crates/vg-voice/src/engine.rs` |
| `http` (OpenAI-compatible) | `POST voice-api-url` (default `https://api.openai.com/v1/audio/transcriptions`) as multipart: `model`, `response_format=json`, `file`, `language` unless `auto`, and the prompt above. The key comes from `voice-api-key`, else `VOICE_API_KEY`, else `OPENAI_API_KEY`. A URL pointing at this machine (`127.0.0.1` / `localhost` / `[::1]` / `0.0.0.0`) needs no key and **bypasses the system proxy**. 60 s timeout; error text is taken from the body's `error.message` / `error` / `detail`. OpenAI, Groq and the like, as well as local faster-whisper-server, speaches and whisper.cpp server all speak this protocol. | `crates/vg-voice/src/engine.rs` |
| `off` | Voice disabled; Space is just Space. | — |
| `auto` (default) | Picks the first available: built-in whisper (compiled in and a model found) → external command (`voice-command` set) → HTTP (a key exists, or the URL is local). With none of them the capsule reads "no speech engine available · open Settings" and clicking it opens Settings. | `crates/vg-voice/src/lib.rs` (`build_engine`) |

The recognition language is `voice-language` / "Recognition language" in Settings: `zh` / `en` / `auto` (`zh-CN`,
`en-US` are accepted and reduced to the part before the dash). There is **no** bilingual arbitration with a fallback
rerun as in the old app: one recording is recognized once, in whatever language is set.

## 3. Dictation

Recognized text lands at the cursor **without any model rewriting**. Dictation is mostly command fragments, paths and filenames, where a small model is likelier to damage the text than improve it — so no LLM is involved. Only two deterministic text passes apply, both in `vg-core/src/rewrite.rs`:

| Feature | Detail | Source |
|---|---|---|
| Personal dictionary | `voice-replace = heard => wanted` (repeatable; `->` also accepted), or maintained under "Voice dictionary" in Settings. Whisper keeps mishearing project and tool names as homophones; a table you own is the most direct fix. Longest pattern first, literal replacement, **applied before anything else**. | `crates/vg-core/src/rewrite.rs` (`apply_dictionary`), `crates/vg-core/src/config.rs`, `crates/vg-app/src/settings_ui.rs` |
| Spoken symbols | `voice-spoken-symbols` / "Spoken symbols" in Settings, on by default. "cargo dot toml" → `cargo.toml`, "ls dash l" → `ls -l`, "src slash main" → `src/main`, "double dash force" → `--force`, plus underscore, colon, pipe, tilde, star, brackets and more; the Chinese names (点、横杠、斜杠、下划线…) work too. Words like 点 ("dot", also "a bit"/"click") are everywhere in Chinese prose, so a symbol word is converted only when it is **adjacent** (ignoring spaces) to ASCII alphanumerics, another symbol or another symbol word; 「帮我点一下」 stays as is. English words also need non-alphanumeric boundaries (dotfiles is untouched). Each symbol carries its own spacing rule: `.` `_` `/` `:` glue both sides, `-` `~` `*` swallow only the following space, `,` `;` only the preceding one, `|` `>` `<` keep both. | `crates/vg-core/src/rewrite.rs` (`spoken_symbols`) |

Newlines are then replaced with spaces (see § 4, Safety model) and the text is typed. The status bar reads "typed: …".

### Voice commands and undo

| Feature | Detail | Source |
|---|---|---|
| Voice commands | `voice-commands` / "Voice commands" in Settings, on by default, **checked first**. When the whole utterance is exactly one action it runs directly, with nothing typed: "清屏 / clear screen", "新标签 / new tab", "关闭标签 / close tab", "下一个标签 / next tab", "第二个标签 / tab 3 / go to tab three", "最后一个标签 / last tab", "向右分屏 / split right", "向下分屏 / split down", "搜索 / search", "撤销 / undo". **Exact whole-utterance match only** (punctuation, spaces and case stripped, then compared to the table); keywords inside a sentence are never picked out, so 「帮我清屏之前先保存」 is still typed. The status bar reports "ran: …"; the shortcut help (<kbd>⌘/</kbd>) lists every phrase. | `crates/vg-core/src/voice_commands.rs`, `crates/vg-app/src/app.rs` (`run_voice_command`) |
| Undo voice insertion | <kbd>⌘Z</kbd> (<kbd>Ctrl+Shift+Z</kbd> on Linux / Windows) or say "undo": sends as many backspaces as the last voice insertion had characters, to the pane it landed in. Only when **nothing has been typed in that pane since** and the pane still exists, otherwise backspaces would eat your own typing; each insertion can be undone once. | `crates/vg-app/src/app.rs` (`undo_voice`), `crates/vg-app/src/terminal/view.rs` (`typed_seq`) |

## 4. Safety model

- **Never auto-executes.** Every recognized result is *typed* at the terminal cursor (`type_text`: scroll to the bottom, then write the bytes to the pty with no carriage return). You press <kbd>Return</kbd>.
- **Newlines stripped.** `\r` and `\n` are replaced with spaces and the ends trimmed before insertion, so a stray newline inside a sentence cannot trigger execution.
- **Empty results are reported**, not silently dropped ("didn't hear anything").
- Only four paths in the whole app press Return, and all are explicit user actions: `cd '<dir>' && claude` (or codex / agy / copilot) from the favourite-projects menu, a quick button with "Return" ticked (§ 14.1), "Press Return after sending" and the Return key on the Remote web page, or Return typed on the web page's or CompassOne Client's screen (§ 14.2; Remote is off by default and a device must pair with a code first), and `/reload-skills` / `/reload-plugins` after the loader applies (several commands are sent 2 s apart, because a second slash command arriving while claude executes the first stays in its input box unsubmitted).

Source: `crates/vg-core/src/rewrite.rs` (`strip_newlines`), `crates/vg-app/src/terminal/session.rs` (`type_text`), `crates/vg-app/src/app.rs` (`pending_commands`)

## 5. Terminal core

| Feature | Detail | Source |
|---|---|---|
| Real PTY shell | alacritty_terminal's `Term` state machine plus its `EventLoop` (pty I/O runs on its own thread; the UI thread only takes a brief lock on the grid while drawing). Runs `$SHELL` (`/bin/sh` if unset); zsh / bash / fish / sh / ksh get `-l` so they start as a **login shell** (reading `.zprofile` for the full PATH); Windows prefers `pwsh.exe`, falling back to `powershell.exe`, with `-NoLogo`. Starts in the user's home directory. Environment: `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=CompassOne`, `VG_STATE_FILE` (see § 9). | `crates/vg-app/src/terminal/session.rs`, `crates/vg-core/src/shell.rs` |
| Rendering | Each frame recomputes columns and rows from the pane's available area and resizes the pty. The grid is drawn by hand: foreground/background, inverse, dim, underline, strikethrough, wide characters (CJK glyphs are narrower than two cells and are centred across both so spacing stays even), the 256-colour cube and greys, 24-bit truecolour; block / beam / underline cursor, outlined only when unfocused; the glyph under the cursor drawn inverted. | `crates/vg-app/src/terminal/view.rs` |
| Font | egui's bundled fonts have neither CJK glyphs nor symbols like ⌘⇧, so a set is assembled from system fonts at startup: the terminal uses `font-family` (searched by file name in the system font directories, skipping bold/italic variants) → SF Mono on macOS → egui's bundled Hack; the UI uses SF Pro (a variable font, from which Medium and Semibold weights are derived) → Ubuntu; then CJK fallbacks (PingFang / Hiragino Sans GB / Microsoft YaHei / Noto CJK / WenQuanYi) and a symbol font. CJK fonts have a much taller line height, which would float Chinese ~0.21 em above the Latin baseline; the baseline difference is measured at startup and corrected through `y_offset_factor`. Live resize <kbd>⌘+</kbd> / <kbd>⌘=</kbd> / <kbd>⌘-</kbd> / <kbd>⌘0</kbd>, clamped to 8–48; the size is global and applies to every pane. Default 13. | `crates/vg-app/src/fonts.rs`, `crates/vg-app/src/app.rs` |
| Themes | Dark / Light / Solarized Dark / Dracula — each a full 16-colour ANSI palette plus foreground/background/cursor. **The entire UI palette** (tab bar, status bar, popups, buttons, text tiers) is derived from the terminal theme, so switching themes recolours the chrome too — never a purple terminal in a grey frame. The swatches in Settings switch instantly and are saved (`theme` in `settings.json`, which wins over the config file); `foreground` / `background` can override any theme. | `crates/vg-core/src/theme.rs`, `crates/vg-app/src/style.rs`, `crates/vg-app/src/settings_ui.rs` |
| Scrollback | 10 000 lines per pane by default (`scrolling_history`). Settable from the config file (`scrollback`) or Settings (500–200 000); a Settings change applies immediately to panes that are already open (shrinking drops the oldest lines at once). | `crates/vg-app/src/terminal/session.rs`, `crates/vg-core/src/settings.rs` |
| Clear screen | <kbd>⌘K</kbd> sends a form feed (Ctrl-L) so the shell redraws clean. | `crates/vg-app/src/terminal/session.rs` |
| Selection & copy | Drag to select; double-click selects a word, triple-click a line (clicks within 400 ms and 4 px count as a sequence); a click without a drag clears the selection. <kbd>⌘C</kbd> copies on macOS; on Linux / Windows egui turns Ctrl+C into a copy event too, so **copying needs Shift (Ctrl+Shift+C)** and a bare Ctrl+C remains interrupt (`^C`). <kbd>⌘A</kbd> selects the whole history and screen. A program writing the clipboard through OSC 52 reaches the system clipboard as well. | `crates/vg-app/src/terminal/view.rs` |
| Click to move the cursor | While the shell sits at its prompt (known only with the zsh integration), not scrolled and not on the alternate screen, a single click **on the cursor's own row** sends as many ← / → as needed to move the cursor there (Ghostty 1.3's click-to-move-cursor); it stops at the last non-blank character of the row, and clicks on other rows still just clear the selection. For multi-line commands it works within the current row only. | `crates/vg-app/src/terminal/view.rs` (`click_to_move_cursor`), `crates/vg-core/src/status.rs` (`at_prompt`) |
| Links | Hold <kbd>⌘</kbd> (Ctrl on Linux / Windows) and hover: a URL under the pointer gets underlined and the cursor becomes a hand; click to open it with the system default app. Two sources: hyperlinks a program marks with OSC 8 (`ls --hyperlink`, `gh`), and plain text matching `http(s)://`, `file://`, `ftp://`, `git://`, `ssh://` or `mailto:` on the visible screen. Trailing sentence punctuation (`.` `,` `;` `)` when unbalanced…) is dropped from the address. A ⌘-click on non-link text is an ordinary click. Only those schemes are ever opened, even from OSC 8. | `crates/vg-app/src/terminal/links.rs` |
| Paste | <kbd>⌘V</kbd> (Ctrl+V elsewhere). With bracketed paste mode on, the text is wrapped in `\e[200~…\e[201~` after removing any end marker from the content, so a paste cannot "escape" the brackets and execute; otherwise newlines become `\r`. Scrolls to the bottom first. | `crates/vg-app/src/terminal/view.rs` |
| Keyboard | xterm-style encoding: arrows / Home / End honour application cursor mode (DECCKM) and use `CSI 1;m X` with modifiers; PageUp / Delete / F1–F12; Ctrl+letter → control characters, Ctrl+Space → NUL; on non-macOS Alt+letter is Meta (ESC prefix), while macOS leaves Option combinations to the system to produce characters; ⌘ combinations are never sent to the terminal. Printable characters arrive as text events. | `crates/vg-app/src/terminal/keys.rs` |
| Input method | The IME candidate window follows the terminal cursor; the pinyin being composed is drawn at the cursor with an underline; Space does not trigger push-to-talk while composing. | `crates/vg-app/src/terminal/view.rs` |
| Mouse wheel | Pixel / line / page deltas accumulate into whole-line scrolling of the history; in the alternate screen (less, vim) with no mouse mode, wheel movement becomes Up/Down arrow keys. | `crates/vg-app/src/terminal/view.rs` |
| Process exit | A pane whose shell exits **closes itself** (final history flush, pty hung up); a tab left empty closes too, and when everything is gone the app quits. | `crates/vg-app/src/app.rs` (`pump`), `crates/vg-app/src/workspace.rs` (`retain`) |

## 6. Tabs

| Feature | Detail |
|---|---|
| Create / close | <kbd>⌘T</kbd> new tab; <kbd>⌘W</kbd> closes the active split first, then the tab. The tab's ✕ and a middle-click close it as well. Closing the last tab quits the app (an explicit action, so no confirmation). |
| Switch | <kbd>⌘⇧]</kbd> / <kbd>⌘⇧[</kbd> cycle (wrapping around), <kbd>⌘1</kbd>…<kbd>⌘8</kbd> jump, <kbd>⌘9</kbd> last tab (Ghostty-compatible). |
| Smart titles | The tab name is derived from each pane's **current directory** (home shown as `~`, split panes joined with `-`). The directory does not rely on shell integration: the shell process's cwd is asked of the OS (`proc_pidinfo` on macOS, `/proc/<pid>/cwd` on Linux), refreshed by the monitor thread every 0.5 s; when the lookup fails the previous value is kept so the title never flickers back. Without a directory the terminal title is used; with no panes, `shell`. The window title is "<active pane's terminal title> — CompassOne". |
| Rename | Double-click a tab to set a custom name; <kbd>Esc</kbd> cancels, <kbd>Return</kbd> or blur commits, an empty name restores the derived title. |
| Chrome | Per tab: index number, status lights (one per pane, at most 4, picked by priority when there are more; running is a spinning red fan, done / waiting blink with a glow), title (cut to 26 characters), close button (always on the active tab, on hover elsewhere); width clamped to 120–240; hovering lists the panes' terminal titles; a trailing `+` creates a tab. A hairline along the bottom breaks under the active tab so tab and terminal read as one surface. |

Source: `crates/vg-app/src/workspace.rs`, `crates/vg-app/src/chrome.rs` (`tab_bar`), `crates/vg-app/src/app.rs` (`tab_title`)

## 7. Splits

A tab holds a **split tree**: `Node` is either a `Leaf` (one terminal) or a `Branch` (a row or column of children).
Branches nest, so any number of panes in any arrangement is possible — a column of terminals beside a single one, a
2×2 grid, and so on. The tree is the single source of truth; the pane list and every pane's rectangle are derived from
it each frame. A Branch gives each child a **weight** and sizes them in proportion; a fresh split has equal weights,
i.e. an even split.

- <kbd>⌘D</kbd> splits the **active pane** right, <kbd>⌘⇧D</kbd> splits it down, and both repeat. Splitting along
  the axis a pane already sits on adds a **sibling**, so three <kbd>⌘D</kbd> in a row give three evenly-sized
  columns rather than a lopsided ½ + ¼ + ¼ nest. Splitting along the other axis replaces that leaf with a
  two-child branch, which is what lets grids form. The new pane takes focus and **starts its shell in the directory
  the original pane is currently in** (read from the OS for that pane's shell, so splitting right after a `cd` lands in the
  new directory; a directory that no longer exists falls back to home). <kbd>⌘T</kbd> still opens a new tab at home.
- <kbd>⌘W</kbd> closes the active pane and moves focus to the visually previous one (to the right-hand one when the
  leftmost was closed); on the tab's last pane it closes the tab. A branch left holding one child collapses into that
  child, so closing panes never leaves empty scaffolding.
- <kbd>⌘⌥←↑↓→</kbd> moves focus by direction (Ghostty `goto_split` semantics), resolved against the tree: walk up
  to the nearest ancestor split along that direction's axis, step to the sibling on that side, then descend to
  its facing edge — so moving left enters the neighbouring subtree from *its* right-hand side. Works across
  nested splits; a direction with no pane on that side leaves focus where it is.
- <kbd>⌘⌃1…8</kbd> / <kbd>⌘⌃←→</kbd> / <kbd>⌘⌃T</kbd> **send the active pane to another tab** — the same number
  as the tab's own <kbd>⌘N</kbd>, one modifier apart. The shell keeps running, the scrollback comes along and the
  status light never flickers: sessions (pty, terminal state, logger) live in a table keyed by id and the split tree
  stores only ids, so the move is a detach from one tree and an insert into another. It lands to the right of the
  target tab's active pane (where that tab's own <kbd>⌘D</kbd> would put it). Moving a tab's last pane out takes the
  (now empty) tab with it, which makes it a tab merge. <kbd>⌘⌃←→</kbd> wrap around; <kbd>⌘⌃T</kbd> moves the active
  pane out into a new tab right after the current one, and does nothing when the tab is not split.
- egui is an immediate-mode UI with no notion of a view owned by two parents at once, so the old app's
  detach → wait for teardown → re-attach handshake is unnecessary here; a move is one tree edit.
- Clicking a pane routes **voice, search and execution** to it — focus and the active tab switch on mouse-down
  (not on release), since focus should arrive as soon as a drag-select begins.
- Inactive panes are dimmed with a translucent overlay rather than outlined. Separators are the 1 pt spacing
  between panes, showing a background layer through the gap.
- **Drag a separator to resize.** Hovering a separator shows a resize cursor and highlights the line; drag it. Only
  the two panes on either side change (their combined size stays fixed), the rest of the row stays put, and nested
  separators are independent. Each pane keeps at least 60 pt along the drag axis. The hit zone is 4 pt either side of
  the line — narrower than the terminal padding — so it never competes with clicks or drag-selection inside a
  terminal. **Double-click a separator** to even out that row; <kbd>⌘⌃=</kbd> evens out the whole tab.
- Splitting after a resize: once a row is uneven, the new pane takes half of the original pane's share and the
  others are unaffected (an even row stays even, so repeated <kbd>⌘D</kbd> still gives equal columns). Closing a pane
  hands its share to the pane just before it (or after it, if it was first).
- **Zoom the active pane.** <kbd>⌘⇧↩</kbd> lets the active pane fill the whole tab; the others are only hidden — their
  shells keep running and their lights keep advancing — and a small badge bottom-right says it is zoomed. Press again to
  restore; moving focus, splitting, closing, swapping or moving panes also restores it, since a zoom belongs to that
  pane in that layout. Same keys as Ghostty's `toggle_split_zoom` / `equalize_splits`.
- When split, the tab bar carries one status dot per lit pane in the panes' visual order (left→right / top→bottom),
  so you can tell at a glance which pane is busy and which has finished.

Source: `crates/vg-app/src/split.rs`, `crates/vg-app/src/workspace.rs`, `crates/vg-app/src/app.rs` (`terminals`)

### 7.1 File preview

| Feature | Details |
|---|---|
| Open | The folder-tree button in the status bar or <kbd>⌘⇧F</kbd> (<kbd>Ctrl+Alt+F</kbd> on Linux / Windows); **only enabled when the current tab has a single pane** (greyed out with splits). Each tab has its own. Shares its place with JSON watch: opening one tucks the other away (see 7.2). |
| Layout | Left: folder tree; middle: files in the selected folder; right: the terminal. Both dividers drag; the terminal keeps at least 240 pt and the two left columns shrink proportionally in narrow windows. |
| Folder tree | Rooted at your home folder (`/` when the current folder is outside it). Opens with only the current folder's path expanded; when the terminal cds elsewhere the tree follows and collapses the rest. Chevron / double-click toggles, click selects. |
| Hidden files | The eye button above the file list toggles files and folders starting with `.`, in both the tree and the list; shared by all tabs and saved in settings (`files-show-hidden`, off by default). |
| Icons | On macOS, the system's file-type icons (`NSWorkspace`, by extension; bundles like `.app` and `.xcodeproj` get their own icon by path), cached as textures per size; line icons elsewhere. |
| File list | List, icon or preview view; sort by name, modified, size or kind (folders first); in list view click a column header to sort, again to flip; drag the dividers between column headers to resize the Modified, Size and Kind columns (Name takes the rest, at least 120 pt), double-click a divider to fit its contents; widths are shared by all tabs, and when the list gets narrow columns collapse in the order Kind → Modified → Size. Double-click a folder to enter it, a file to open it with its default app; right-click: show in Finder, type path into terminal, cd here, copy path, and for .json files "Add to JSON watch". Re-lists automatically when the folder changes (checked once a second). |
| Preview view | A large preview of the selected item on top, a strip of thumbnails below (scrolls sideways, mouse wheel too). Content previews for jpg / jpeg / png / gif (first frame, decoded with NSImage on macOS) and txt / md (first 256 KB, monospace, selectable); other files and folders show a large system icon with kind and size. With nothing selected, the first previewable file is picked. Decoding runs on background threads, work scrolled out of view is dropped, and thumbnails and large previews each have a cache cap. The preview view remembers its own middle-column width (640 pt by default), so list / icon widths don't change. |
| Limits | While open, the tab can't be split (<kbd>⌘D</kbd> and the voice command are blocked with a message) and no other pane can be moved in; moving or closing this pane closes the preview. |

Source: `crates/vg-app/src/files.rs`, `crates/vg-app/src/files_gallery.rs`

### 7.2 JSON watch

Like a debugger's watch window: add the JSON files (or single fields in them) that agents and skills read and write, and see their current values and changes at any time.

| Feature | Details |
|---|---|
| Open | The `{ }` button in the status bar or <kbd>⌘⇧J</kbd> (<kbd>Ctrl+Alt+J</kbd> on Linux / Windows); like file preview, **only on a single-pane tab**, and while open the tab can't be split or take another pane. |
| Side | Right of the terminal (default) or left: Settings › Terminal › "JSON watch side", or the panel's `⋯` menu (`json-watch-side`). The divider drags; each side keeps its own width. |
| Shares the slot with file preview | Opening one tucks the other away (<kbd>⌘⇧F</kbd> file preview / <kbd>⌘⇧J</kbd> JSON watch; the same key again closes it). The tucked-away one keeps its state. |
| Watch items | A file (relative to the project root; `{dir}` and `*` allowed) plus an optional JSON path (`grade_rec`, `cameras[0].lens`, `cameras[*].lens`, `["key.with.dots"]`). Project root = the nearest folder up from the pane with `.git` or `.claude`. `{dir}` is the subfolder picked in the header (a Penn shoot folder, say); switching it re-points every item that uses it. Grouped by where they came from (agent / skill / manual), collapsible. |
| Display | A collapsible tree; strings, numbers, booleans and null each in their own color. Files are checked every 500 ms (modified time and size) and re-parsed only when changed. Changed nodes light up for about 3 s and keep a dot for 30 s (green = added, red = removed, blue = modified), scalars show `← old value`; the row ends with the time of the last change and, when the session log shows it, who made it (`21:03:12 · shoot-design-grade`). A file caught mid-write keeps its last value and says so; missing files say "Missing"; files over 4 MB aren't parsed. |
| Status-bar badge | Polling continues while the panel is closed (or tucked behind file preview); the number of files changed since you last looked shows on the `{ }` button. |
| History | The last 20 versions of each file are kept in memory. Double-click a row for its history: pick a version on the timeline, Shift-click another to compare; "Diff" lists additions / removals / changes, "Value" shows that version in full; ←/→ step through versions while the pointer is over the panel. |
| Adding | `＋` in the header. Three tabs: **By agent / skill** (scans `agents/` and `skills/` in the project and `~/.claude`, plus plugins inside the project — folders with `.claude-plugin/` — and lists the `.json` their Markdown mentions, marked write / read with how many files match now; when nothing is where the instructions say, files of that name are offered where they actually are; when the plugin ships a `*.d.ts` with `@writes` / `@reads` field notes, the right column lists the fields related to that agent); **Recent** (the .json the pane's Claude session and its subagents touched with Read / Write / Edit or named in a Bash command, with time and who); **Manual path** (with a live preview). Right-clicking a .json in file preview also offers "Add to JSON watch". |
| Right-click | Copy value, copy JSON path, watch this on its own, open the file with its default app, copy file path, remove the watch. |
| Storage | Watch lists are kept per project root in `~/.config/compassone/json-watch.json`; nothing is written into the project. |

Source: `crates/vg-core/src/json_watch/`, `crates/vg-app/src/json_watch_panel.rs`, `crates/vg-app/src/json_watch_add.rs`

## 8. Status lights (busy / done / waiting) and the pane list

Four lights, and **anything blinking wants you** — on every tab; when split, one light per pane in visual order, up to 4
(picked by priority when there are more), so the tab bar says *which* pane is waiting for you rather than only that
one of them is.

| State | Looks like | Chime |
|---|---|---|
| Running | 🔴 a spinning red three-blade fan, no blinking | none |
| Done, not yet seen | 🟡 slow yellow ↔ green blink (0.8 Hz) with a glow | yes (see "the bell is stricter" below) |
| Seen / idle | 🟢 steady green | none |
| Waiting for your input | 🟡 fast yellow ↔ red blink (2 Hz) with a glow | **none** — the blink is the alert |

Yellow means it needs you (a finished result to look at, or a question to answer); green means leave it. Yellow ↔ red (fast) = stuck on a question, yellow ↔ green (slow) = finished, go look; both are round dots, unlike the red fan.

Running is told apart by shape, not only colour, so red–green colour-blind users can still distinguish it from steady
green. While a light animates the UI repaints at ~30 fps, dropping to 5 fps when the window is in the background.

- **Seen.** CompassOne is in front and the pane has held focus for **1 s** (`status::SEEN_AFTER`): the yellow ↔ green blink turns
  steady green. Flicking through tabs with <kbd>⌘1</kbd>…<kbd>⌘9</kbd> does not count. A pane you have just switched to (under 1 s)
  advances normally but neither chimes nor notifies.

- **Waiting (yellow ↔ red blink).** The command is still running, has been quiet for ≥ 2 s, and the dozen lines around the cursor contain something that reads like a question — Claude Code's "Do you want to…", "Yes, and don't ask again", "Esc to cancel", generic `[y/N]` `(yes/no)` `continue?`, `Password:`, Chinese 「是否继续」「请输入」 and so on (the list lives in `status::looks_like_prompt` and errs on the quiet side). The light alternates yellow and red fast and does **not** chime (a system notification still goes out while the window is in the background); however long it stays quiet it is never mistaken for done. Once you answer and output resumes it goes back to the red fan. Aggregate priority: yellow↔red > yellow↔green > red fan > steady green. The monitor thread reads the screen only while a command is running, every 0.5 s — cheap.
- **Background commands (a red ring round the light).** When an agent's turn is over and the light has gone green, but it left
  commands running in the background (Claude Code's "2 shells still running", Copilot's "1 background", Codex's "1 background
  terminal running"), the light gets a thin red ring, the pane list shows "⏳N" on the right, and hovering lists the commands; the
  tab tooltip says "⏳ N in background" too. The light itself doesn't change — the agent really is waiting for you and you can type;
  when the commands finish and the agent wakes up and writes again, the light follows the usual rules. Not shown under the red fan
  (foreground tool calls look the same). Checked every 2 seconds:
  - **Claude Code**: every Bash tool command is a direct child of the `claude` process,
    `zsh -c source ~/.claude/shell-snapshots/snapshot-… && eval '…'`; one still alive after the turn ended is a background shell.
  - **Copilot CLI**: a background shell is `sh -c __copilot_pid_path=…` under the `copilot` process (with an npm install, `node` sits above it).
  - For both, up to 3 levels below the foreground process; the command shown is that shell's child (`npm start`, say); a shell must
    be seen by two scans in a row to count, so a hook or a foreground call that's just ending doesn't flash.
  - **Codex**: commands run in the shared `codex app-server` daemon, not under the pane's processes, and the daemon serves every
    session, so they can't be told apart; instead the bottom 8 screen lines are read for "N background terminal(s) running · /ps to
    view", which gives only the number (wording as of Codex 0.171).
  Source: `crates/vg-core/src/background.rs` (recognition and parsing, unit-tested), `crates/vg-app/src/terminal/proc.rs`
  (`descendants`), `crates/vg-app/src/terminal/session.rs` (`refresh_background`).
- **Pane list sidebar.** <kbd>⌘B</kbd> (<kbd>Ctrl+Shift+B</kbd> on Linux / Windows) or the sidebar button in the status bar; the open state is persisted in `settings.json`. A column on the left: one group per tab (number + title, click to switch tabs) listing each of its panes with status dot, folder name and a status word on the right (running / done / waiting for you); hover for the terminal title; click a row to jump straight to that pane. With many tabs and splits, finding the blinking one here beats scanning the tab-bar dots.
  **The list and the top tab bar are an either/or**: while the list is open the tab bar is hidden, and everything the tab bar did lives in the list — hover a tab's row for its close button (middle-click works too), double-click to rename, and "New tab" sits at the end of the list.

- **Precise mode.** Once a command boundary written by shell integration has been seen, it drives the light: command
  started → red fan, command finished → yellow ↔ green blink, which keeps blinking until you look at it or the next command starts.
  Boundaries **do not travel over OSC 133** (alacritty_terminal discards OSCs it does not know); instead the zsh hooks
  write `C <n>` / `D <n>` into the pane's own state file (see § 9), which the monitor thread reads every 0.5 s. The
  sequence number matters: a quick command that starts and ends between two polls leaves only `D n`, and the changed
  number proves a command happened, so the fan still spins briefly and the light settles into a yellow ↔ green blink; `D 0` only says the shell has
  reached its first prompt and the integration works.
- **Interactive TUIs are the exception.** To the shell, `claude` (or vim, or less) is a single command that runs
  until you quit it, so boundaries alone would keep the fan spinning for the whole session. Such an app is detected
  by the tty line discipline — a plain command like `sleep 4` runs with `ICANON` **on**, because zsh restores
  canonical mode before exec'ing it, while an app that reads keystrokes itself turns it off (`tcgetattr` on the
  pty primary reflects the secondary's termios). While a command runs in raw mode the light comes from output
  activity instead: *sustained* output for 1.5 s (`status::TUI_SUSTAIN`; gaps up to 1.2 s still count as one burst) =
  working (red fan); after working, quiet for ≥ 4.5 s (`status::TUI_SILENCE`, longer than the 2 s for plain commands) =
  your turn (yellow ↔ green blink). claude's spinner redraws constantly while it works, whereas its startup screen and the
  occasional idle tip / usage notice are one-off bursts that leave the light alone — so a freshly started claude is
  steady green, not red-then-blinking. Output within 0.5 s of a keystroke is echo (`status::ECHO_WINDOW`), so typing in
  the input box doesn't light the fan either. claude / codex pause between tool calls, and a shorter threshold makes
  the light flap. At the prompt zle is also
  raw, but this is only consulted while a command is running, so that case never arises.
- **Heuristic fallback.** Without shell integration (a shell other than zsh): terminal bell, or "had output then went
  silent for ≥ 2 s", counts as done; recent output counts as busy.
- Once seen, the pane you are looking at (in a split, the focused one) still shows the red fan while it works, but never
  blinks or chimes — a terminal never nags you with its own light — and only while CompassOne is in front. Sent to the
  background, that pane advances like any other, since its finish is exactly what you left to wait for; back in front,
  1 s of focus stops the blinking. In a split the other panes report independently; panes in other tabs always advance.
- **Chime on green** (Settings → Terminal → Done chime, on by default, with a ▶ preview next to it). No audio file
  and no system sound: it is synthesized live on a cpal output stream — three partials (E6 / B6 / E7) with exponential
  decay and a 5 ms attack to avoid a click, 0.9 s long, roughly a glass tone, identical on every platform. Throttled
  to at most one ring every 5 s so a task that flickers done→busy→done, or a split finishing two panes at once,
  sounds like one notification.
- **The chime is stricter than the light.** It rings only for a finish that was *announced* — a bell, or a
  command-end marker — not for one inferred from silence inside an interactive app. A TUI pausing between tool calls
  is indistinguishable from a TUI finishing, so ringing on that inference turned the 5 s throttle into a
  metronome for the length of the task. Such a pause still turns the light green: a dot you can ignore costs
  nothing, a sound you have to ignore costs attention.
- The fallback branch does not attempt that distinction, and must not. Raw mode only means "interactive
  app" *while a command is running* — at the prompt zle holds the tty raw as well — and without command boundaries
  there is no running-command state to gate it with. So without shell integration, silence rings, TUI or not.
- The machine advances on a **dedicated monitor thread**, one round every 0.5 s, off the UI thread — the moment the
  chime matters most is exactly when the window is in the background and egui is not repainting. The same round
  refreshes the working directory (which keeps tab titles current), writes the session log every 10th round and reads
  claude's usage every 4th. The pty I/O thread records only "last output time / output sequence / bell seen" in
  atomics, which the monitor reads without locking.

Source: `crates/vg-core/src/status.rs` (state machine and marker parsing — pure logic with unit tests), `crates/vg-app/src/terminal/session.rs` (`PaneShared::tick`), `crates/vg-app/src/monitor.rs`, `crates/vg-app/src/terminal/proc.rs` (`is_raw_mode`), `crates/vg-voice/src/chime.rs`

## 9. zsh shell integration

Installed through a generated **ZDOTDIR wrapper** at `~/.config/compassone/shell-rs/`, whose `.zshenv` /
`.zprofile` / `.zshrc` / `.zlogin` source your real `~/.z*` first and then append the integration. It is regenerated
every time a pane is opened. Running inside `.zshrc` means everything is in place *before the first prompt is drawn* —
no startup flash, and your own prompt is left untouched. (The directory is `shell-rs/` rather than `shell/` so it never
overwrites the one the old Swift app wrote.)

- **Input line colouring** — a `line-pre-redraw` ZLE hook colours the command you are typing. It re-reads
  `~/.config/compassone/input-color` on every redraw using the `read` builtin (no subprocess), so changing
  the colour in Settings applies live in every open tab; when the file is unreadable the default `#5CC8FF` is used.
  Past output and full-screen TUIs like `claude` are untouched.
- **Command boundaries** — `preexec` / `precmd` hooks write `C <n>` (followed by the command text on the next line) / `D <n> <exit code>` into `$VG_STATE_FILE` with a zsh builtin
  redirect (no subprocess), driving the precise status lights. They still emit **OSC 133** `C` / `D` markers and an
  **OSC 7** working-directory report — CompassOne itself does not use them, but the same `.zshrc` keeps working in
  other terminals.
- **`COLORTERM=truecolor`** is exported.
- **Agent wrappers** — `claude`, `codex`, `agy` and `copilot` are shell functions (`function claude {…}`, so a user alias
  with the same name can't break the definition): in a pane with an executor device they add the arguments the App wrote
  next to the state file, and an agent that isn't supported yet (`agy`) prints a warning first; otherwise the real command
  runs unchanged. See § 14.3.
- State files live at `~/.config/compassone/run/<app pid>-<pane id>.state` and are deleted when the pane closes; at
  startup any left behind by a process that no longer exists (an instance that was killed) are cleaned up.

Only zsh is instrumented; other shells run unmodified (and therefore get neither precise lights nor input colouring,
falling back to the heuristics of § 8).

Source: `crates/vg-core/src/shell.rs` (`prepare_zdotdir`), `crates/vg-core/src/settings.rs` (`write_input_color_file`), `crates/vg-app/src/terminal/session.rs`, `crates/vg-app/src/monitor.rs` (`clean_stale_state_files`)

## 10. Scrollback search

<kbd>⌘F</kbd> floats a search box over the top-right corner of the terminal area. It searches **literal text** (every
regex metacharacter is escaped); an all-lowercase query is case-insensitive, one with capitals is case-sensitive
(alacritty's smart case). It searches as you type, and the first search always starts at the bottom of the screen and
walks **upwards** — what you are looking for is usually what you just saw; <kbd>Return</kbd> continues upwards to older
matches, <kbd>⇧Return</kbd> goes downwards to newer ones, and the ▲ / ▼ buttons in the box do the same. A match is shown
as the **selection** and scrolled into view, so <kbd>⌘C</kbd> copies it directly; no match shows "no results".
<kbd>Esc</kbd> or ✕ closes the box and clears the selection. Search targets the active pane, each pane remembers its own
query, and while the box is open the keyboard belongs to it rather than the terminal.

Source: `crates/vg-app/src/terminal/search.rs`, `crates/vg-app/src/chrome.rs` (`search_box`)

## 11. Session history files

Each pane's transcript is appended to `~/.config/compassone/history/<folder>-<yyyyMMdd-HHmmss>.log`, where
`<folder>` is the directory the pane was working in when the file was created (panes all start in the home
directory, so waiting for real output usually names the file after the project you `cd`'d into; still at home it is
`home`). Toggleable in Settings; on by default; applies to panes opened from then on.

- **The terminal grid is the source of truth, not the raw pty stream.** By the time a line reaches the grid,
  alacritty has applied every escape sequence — so a redrawing TUI (claude's spinner, its re-rendered message
  blocks) lands as the one final line you actually saw instead of dozens of half-painted ones. Wide-character
  placeholder cells are dropped and trailing whitespace trimmed.
- **Only lines that have scrolled off screen are written**, since anything still on screen can be repainted. The
  final write, on pane close or app quit, takes the on-screen remainder too (minus trailing blank lines).
- **Incremental, not a buffer dump** — the file keeps the whole session even after `scrollback` trims the oldest
  lines out of memory.
- **Positioning uses an anchor.** alacritty does not expose "how many lines have scrolled off in total": while the
  history is not yet full, its growth is exactly the number of new lines (precise); once it is full and rotating, or
  when it shrinks (`clear`, a reflow after a width change), the last 8 lines written are looked up in the current
  history as an anchor and writing resumes after them; if the front of the anchor has already rotated out, its tail
  must sit at the very top of the history, which is matched too. If the anchor has been pushed out entirely (a burst
  outran the whole scrollback between flushes, e.g. `cat`ing a huge file), the gap is recorded as
  `[… lines dropped: scrollback limit reached …]` rather than silently lost.
- The alternate screen buffer (vim, less) is skipped: it has no scrollback and its own row numbering, so logging
  it would only interleave garbage.
- Appended every 5 s (every 10th monitor round), plus a final flush when the pane closes or the app quits. If the file
  cannot be opened (permissions, etc.) logging gives up silently instead of complaining on every flush.

Source: `crates/vg-app/src/terminal/history.rs`, `crates/vg-app/src/terminal/session.rs` (`flush_history`)

## 12. Claude context usage

While a pane is running claude, the right end of the status bar shows how full its context window is: `claude`, a
thin bar, `65K / 1M` and `7%`. It disappears the moment claude exits.

The numbers are **not scraped off the screen** — they come from claude's own record. Claude Code appends one
JSON object per record to `~/.claude/projects/<cwd with / turned into ->/<session-id>.jsonl`, and every
assistant record carries that request's `usage`. Context = `input + cache_creation + cache_read + output`
(`cache_read` dominates it, and it is still context).

- **Free and unintrusive.** No extra API call, no cooperation needed from claude, and nothing to break when
  claude changes what its screen looks like — it changes the screen, not this file.
- **One request behind.** The record is written once the response completes, so **a request in flight is not
  counted yet**; the tooltip says so.
- **Recognising claude.** `tcgetpgrp` on the pty primary gives the foreground process group; the executable's **path**
  (`proc_pidpath` on macOS, `/proc/<pid>/exe` on Linux) then says whether it contains "claude". The native installer
  execs `~/.local/share/claude/versions/<version>`, so the process *name* is a bare version number and only the path
  still carries the clue. The working directory is asked of that process too, not of the shell. An npm/node install
  execs "node" and is not recognised. Windows has none of this probing, so the feature is absent there.
- **Both spellings of the project folder are tried.** Some claude versions turn `.` into `-` as well, so both
  `-Users-me-my.app` and `-Users-me-my-app` are looked up and the most recently written `.jsonl` wins.
- **The window comes from the model identity.** A `[1m]` suffix in the transcript's model attachment
  (`claude-opus-5-5[1m]`) means 1M, otherwise 200K. A reading that overflows the assumed window is itself proof
  of a long-context model we do not know — believe the tokens rather than pinning the bar at 100%.
- **Read incrementally, the same way the history file is written.** The first poll parses the whole transcript
  (the model identity lives near the top); after that only the appended bytes are read, a record claude is
  still writing waits for the next poll, and a file shorter than the cursor (rotated or rewritten) is re-read from the
  start. Each line is substring-filtered (`"usage"` / `"modelId"`) before JSON parsing — parsing every record of a
  multi-MB transcript costs more than everything else combined. Subagent turns (`isSidechain`) are excluded — they
  burn their own window.
- **Every 2 s** (every 4th monitor round). Colours: accent below 70%, orange 70–90%, red above 90% (compaction
  happens at roughly 90%).
- Two panes running claude in the same project read the **same file** (the most recently written one): the
  transcript names no pid, so there is nothing to match a session to a pane by. The tooltip shows the token counts,
  model, session id and file, so a reading is at least attributable.

Source: `crates/vg-core/src/claude_usage.rs`, `crates/vg-app/src/terminal/proc.rs` (`claude_working_directory`), `crates/vg-app/src/terminal/session.rs`, `crates/vg-app/src/widgets.rs` (`claude_meter`)

### 12.1 Cache countdown and usage insights

- **Cache countdown.** Once a claude pane turns green (waiting for you), the meter adds `⏱ 4:12`: time left on the
  prompt cache, counted from the last request (1 h if the session has written 1-hour cache, else 5 min). Orange in
  the last minute, "已过期" after — the next message then re-pays the whole context as cache writes.
- **Insights panel** (<kbd>⌘I</kbd> / <kbd>Ctrl+Shift+I</kbd>, the chart icon, saying "用量", or clicking the meter, which
  opens the Sessions tab filtered to that project). Tabs: Advice / Usage / Sessions; 7 or 30 days; filter by agent,
  model (vendor → model, multi-select) and project, applied to every tab.
- **Ledger.** A background thread reads `~/.claude/projects/**` (main sessions and `subagents/agent-*.jsonl`) into
  `~/.config/compassone/usage/YYYY-MM.tsv`, one row per turn, numbers only. Per-file byte cursors; the last turn is
  re-parsed each scan and the newest row per key wins, so nothing is double-counted. Repeated assistant records of one
  response (same `message.id`) are counted once. Scans on start if a period (default 60 min) has passed, every period
  while running, and whenever the panel opens. Kept forever (Claude Code deletes its own records after ~30 days);
  Settings → 数据 → 用量洞察 can clear it.
- **Two numbers, no "equivalent tokens".** Token total = input + cache write + cache read + output; 折合费用 = each
  part × the model's official price (cache writes 1.25× / 2× input for 5 min / 1 h). Models without a price show "—".
  Prices are overridable per model in `settings.json` (`insights-prices`).
- **Advice (rules, no LLM):** continuing after the cache expired (gap > TTL and the request wrote more cache than it
  read), and projects whose first-request context is ≥ 1.3× your own median across projects. Sorted by estimated
  saving; each can be muted.

Source: `crates/vg-core/src/insights/`, `crates/vg-app/src/insights.rs`, `crates/vg-app/src/insights_panel.rs`

## 13. Claude Code loader (🧩)

Opened with <kbd>⌘L</kbd> or the 🧩 button in the status bar. One centred panel, **four tabs — Skill / Agent / Plugin / MCP**.
The target project is the active pane's working directory (when it cannot be determined the panel says so); hovering
the directory name shows where each kind goes. A folder added in Settings is never asked *what it is*,
only *what it has*, so the same folder can contribute its skills, its agents and its plugin at once, each landing in
the matching tab. Add as many folders as you like; inside a tab they stay one group per folder.

The tabs are a view of one list, not three panels: checkboxes ticked in one tab survive switching to another,
**Apply commits every tab at once** (the button is enabled only when something changed), and each tab's title
carries its item count so an unvisited tab is worth visiting. An empty tab explains which marker the added folders
are missing rather than disappearing.

### 13.1 What a folder is scanned for

Scanning is per kind (`crates/vg-core/src/loader.rs`), reading the same markers Claude Code itself reads:

| Kind | Found by | Looked for in |
|---|---|---|
| Plugin | `.claude-plugin/marketplace.json` (each of its `plugins[]`; a marketplace without a readable name takes the folder's name), else `.claude-plugin/plugin.json` | the folder's root |
| Skill | a subfolder holding `SKILL.md` | `<folder>/skills/` and `<folder>/` — **only when the folder declares no plugin** |
| Agent | a `.md` file opening with YAML front matter (`---`), judged from its first 512 bytes | `<folder>/agents/` and `<folder>/` — **only when the folder declares no plugin** |
| MCP | each entry of `mcpServers` in `.mcp.json` (or `mcp.json`), the same format as Claude Code's project MCP config; on a name clash `.mcp.json` wins | the folder's root — **only when the folder declares no plugin** |

- **A folder declaring a plugin contributes only that plugin** — it is not searched for skills or agents at
  all. What is inside it is the plugin's own and arrives when the plugin loads; offering it separately would
  only invite loading the same thing twice, as a detached copy under `.claude/`. The rule goes by the
  manifest, not the plugin count: a marketplace listing nothing loadable is still a plugin folder. A broken manifest
  (invalid JSON) counts as no plugin, and the folder's skills and agents remain loadable.
- Everywhere else, `SKILL.md` and front matter are what keep a folder's build directories and its
  `README.md` out of the list.
- **Legacy fallback**: a folder with no `SKILL.md` anywhere is an old-style library, where every subfolder is
  taken to be a skill; with no front matter anywhere, every top-level `.md` (bar `README.md`, `LICENSE.md`,
  `CLAUDE.md` and similar documents) is an agent — so a library assembled before those conventions still lists.
- Hidden files and folders (leading `.`) are always skipped; listings are sorted by name.

### 13.2 One name, one folder

A skill, an agent and a plugin each end up under a single project-wide name (`.claude/skills/<name>`,
`.claude/agents/<name>.md`, one `enabledPlugins` key), so two folders offering the same name cannot both be
loaded. **The first folder in the Settings list to offer a name owns it**; a later folder offering the same
name gets a disabled row badged *duplicate*, whose tooltip names the folder that already provides it and how to
change that (remove that folder in Settings, or reorder). The panel heads the current tab with a count of what it
skipped, and Settings warns the moment a folder is added how many of its items collide with the folders above — no
silent coin toss, and nothing overwritten.

### 13.3 Applying

- **Skills and agents** are copied into `cwd/.claude/skills/` and `cwd/.claude/agents/` (a skill folder is copied
  recursively); unchecking deletes that one item and touches nothing else. Existing targets are never overwritten,
  and per-item failures are collected into the result without aborting the rest.
- **Plugins** are not copied. Checking one writes two things into the project's `settings.local.json`: the
  switch in `enabledPlugins`, and a `directory`-source registration in `extraKnownMarketplaces` pointing at
  the folder. Unchecking removes the switch, and once no plugin from a marketplace is enabled its registration
  goes too (only when its path really points at our folder), so the file never accumulates paths nothing uses.
  `settings.local.json` rather than `settings.json` because the registration must name the folder by **absolute
  path** — a fact about this machine, meaningless in a file shared through the repo.
- Only `enabledPlugins` and `extraKnownMarketplaces` are rewritten, leaving every other setting untouched,
  and marketplace entries this panel did not register are left alone. The file is written to a temp file and
  renamed into place, so a crash mid-write cannot leave corrupt settings. A file that does not exist with nothing
  to write is not created — merely browsing the panel never litters a project with a stub file. A
  `settings.local.json` hand-edited into invalid JSON is reported, not overwritten.
- **On success, reload commands are typed into the terminal**: `/reload-skills` when skills or agents changed,
  `/reload-plugins` when plugins changed, 2 s apart when both apply (see § 4), so a running Claude session picks the
  changes up at once. The status line reads "synced: copied N, removed M · plugins enabled X, disabled Y, sent …",
  and the list is rescanned so the checkboxes reflect what is actually on disk.
- A **bare plugin folder** (only `plugin.json`) cannot be checked and is badged *no marketplace*: project settings
  reference a plugin as `name@marketplace`, and such a folder declares no marketplace. The tooltip says to add the
  marketplace folder that lists the plugin instead.
- Items already in the project that no added folder offers are still listed (checked), so something left
  behind by a folder since removed stays switchable; unchecking removes it for good.

- **MCP servers** are written into the project's root `.mcp.json`: only the entries whose checkbox changed are
  added to or removed from `mcpServers`; every other server and key stays, and an existing entry of the same name
  is never overwritten. When nothing but an empty shell would remain, the file is deleted. Checking one also
  approves it in `settings.local.json` (`enabledMcpjsonServers`, and drops it from `disabledMcpjsonServers`), so
  Claude Code does not ask whether to trust it on every start; unchecking revokes the approval. `.mcp.json` is shared
  through the repo, so a machine-local command path in it is useless to others — add it to `.gitignore` if that
  matters. MCP has no hot-reload command: **changes take effect when claude restarts**, as the status line says.

### 13.4 The list itself

- Items are pre-checked when they are already loaded in the project; the whole row is clickable.
- **One group per folder** inside each tab, in the Settings order, headed by the folder's name (the full path
  when two folders end in the same name). A trailing **"In the project only"** group holds items the project
  has that no added folder offers.
- Each group folds: click its header to collapse/expand, or use the top-right buttons to **expand all** /
  **collapse all** (shown only with more than one group; they act on the tab on screen, leaving the other tabs'
  folding alone). A collapsed header still shows `checked / total`, and the folding is remembered across panel opens
  (`loader-groups-collapsed` in `settings.json`, keyed by `<tab>/<folder>` so the same folder can be folded in
  one tab and open in another).
- A row's only trailing badge is why it cannot be checked (*duplicate*, *no marketplace*) — where it came from
  is the group header's job; the tooltip shows the source path or the reason.
- Rescan button, live status line, and a **warning (not an error)** for any added path that does not exist or a
  settings file that cannot be read — the remaining folders and the loaded items still list.

Source: `crates/vg-core/src/loader.rs` (scanning, ownership, applying — pure logic with unit tests), `crates/vg-app/src/loader_panel.rs` (UI), `crates/vg-app/src/app.rs` (`loader_window`), `crates/vg-app/src/settings_ui.rs` (`library_section`)

### 13.5 Agent instructions (CLAUDE.md / AGENTS.md)

The 📄 icon in the status bar's bottom-right row opens an editor for the instruction file your agent reads:

- **Picks the file for you**: if the current pane is running Claude Code in the foreground it opens `CLAUDE.md`; if it is
  running Codex, `AGENTS.md` (judged by the foreground process's executable path; an npm install runs as node, so then by
  the command zsh integration recorded). The picked tab is marked ●. Otherwise it keeps your last choice; switch by hand.
- **Project / Global**: Project = the nearest file from the CLI's working folder up to the repository root (the folder
  with `.git`); if none, a new one at the root. Global = `~/.claude/CLAUDE.md` or `~/.codex/AGENTS.md`.
- A missing file shows "new file, created on save"; <kbd>⌘S</kbd> or **Save** writes it (temp file + rename). If the file
  changed on disk since it was read (claude itself, an editor, git), you choose **Overwrite** or **Load theirs**.
- Unsaved edits are kept per file in memory: closing the window or switching tabs loses nothing until you save or
  click the refresh button to reread.
- **Templates**: the **Templates ▾** menu saves the current text as a template, loads one (replacing the editor text;
  the file is written only when you Save) or deletes one. Templates live in
  `~/.config/compassone/templates/agent-docs/<name>.md`, shared by CLAUDE.md and AGENTS.md.

Source: `crates/vg-core/src/agent_docs.rs` (file choice, read/write, templates — unit tested), `crates/vg-app/src/agent_docs_panel.rs` (UI),
`crates/vg-app/src/terminal/session.rs` (`foreground_agent`)

## 14. Agent quick-launch (✨ favourite projects)

The ✨ button in the status bar opens a menu. Save frequently used project directories via a native folder picker
(rfd), then pick which agent the folder starts in a small dialog: Claude Code (`claude`), Codex (`codex`), Google Antigravity (`agy`)
or GitHub Copilot (`copilot`), preselecting the last one used. Clicking a folder runs `cd '<dir>' && <agent command>` followed by Return in the **active pane** (path single-quoted and
escaped, so spaces are safe; PowerShell's `''` escaping on Windows). Entries show the folder name and an agent tag (CC / Codex / AGY / GHCP; click it to change), the full command on
hover and a trash button to remove them individually, and persist in `settings.json` under `claude-dirs`; each folder's agent is in `project-agents`
(folders saved before 3.5.0 have none and start Claude Code) and the last choice in `last-project-agent`. "Add folder…" on a folder already in the list changes its agent. The menu lists
them by lowercased folder name; the stored array keeps its insertion order, and adding a directory twice is ignored.

The menu also ends with "New project…": a dialog asks for a folder name and the agent; Return (or "Create & launch") creates that folder
under the **projects directory**, adds it to the favourites and opens a new tab whose shell starts in that folder and runs `cd` + the chosen agent there, with the
outcome shown in the status bar. The projects directory is chosen in Settings › Terminal › Projects folder; when unset it
follows the default folder, then home. The name must be a single folder name (no `/` or `\`, not `.` or `..`): the button is
disabled with a hint otherwise. The target is checked first: an existing folder is reused without error (the path preview says "already exists; will be reused"), and a non-folder with that name is an error.

Before opening, it also checks whether the folder is already open in another tab (any pane whose shell is currently in it; clicking a favourite ignores the current tab, "New project…" counts every tab). If so, a warning lists those tabs and offers "Open anyway" (Return), "Switch to that tab" or "Cancel" (Esc); nothing opens until you confirm.

Source: `crates/vg-app/src/chrome.rs` (`projects_menu`, `new_project_dialog`, `add_project_dialog`), `crates/vg-core/src/settings.rs` (`ProjectAgent`, `projects_root`, `create_project_dir`), `crates/vg-core/src/shell.rs` (`launch_agent_command`, `quote`)

### 14.1 Quick buttons

A row of small buttons in the status bar, left of ✨, **one set for the whole app** (`quick-buttons` in `settings.json`),
independent of windows and tabs. Each has a name, the text to enter, and a "Return" tick. A click enters the text into the
**active pane** the way a paste does (wrapped in bracketed paste when the program has it on, so multi-line text doesn't run
line by line), after scrolling to the bottom. Without "Return" trailing newlines are dropped and nothing runs; with it a
Return follows and the command executes — those buttons carry a ▶. An unnamed button shows the first 12 characters of its
text; buttons with no text are hidden. Hover shows the full text; right-click → "Edit quick buttons…" opens Settings on the
Terminal tab.

Add, edit, remove and reorder them in Settings › Terminal › Quick buttons; changes show up in the status bar immediately.

Source: `crates/vg-core/src/settings.rs` (`QuickButton`), `crates/vg-app/src/chrome.rs` (`quick_buttons_bar`, `quick_chip`), `crates/vg-app/src/settings_ui.rs` (`quick_buttons_section`), `crates/vg-app/src/terminal/session.rs` (`paste`)

### 14.2 Remote (web page and client)

See panes, type into the terminal and move files from other devices on the local network when you're away from this
computer, or when another computer should take part. There are two front ends that can do the same things: the **web page**
(any browser; a phone just scans a QR code, no app to install) and the **client** (**CompassOne Client** on another Mac or
Windows PC). Only the client can also be a pane's **executor device** (§ 14.3). Before 4.0.0 these were two features,
"phone input" and "client mode".

- **Turning it on**: the Remote icon in the status bar opens the Remote popup; turn on "Let devices on the local network send
  commands" (**off by default**, stored as `remote-enabled` in settings.json). While it's on, a small dot on the icon is a
  reminder that a door is open on the LAN: green while a device is online, grey otherwise.
- **One port**: the web page and the client share one HTTPS port (default 8787, `remote-port`; avoid 5000 / 7000, which
  AirPlay uses). It **listens only on the selected address** (never 0.0.0.0): private addresses on Wi-Fi / Ethernet come first;
  loopback, link-local and the TUN-proxy range 198.18/15 are skipped; with several addresses you can switch in the popup, and it
  follows a network change. A port already in use is reported in the popup. In the TLS handshake the client offers the ALPN
  protocol `compassone-link`; such connections go to the client protocol, everything else is the web page. Plain HTTP on the
  same port only gets a 301 to the https home page, without looking at credentials or touching any pane.
- **Pairing**: the popup shows a QR code, the address and an 8-character **pairing code** (`ABCD-EFGH`, 31 letters and digits,
  without look-alikes such as 0/O/1/I/L). Scan the QR code with a phone camera (`https://<address>:<port>/#c=<code>`; the code is
  after `#`, so the browser never sends it to the server, and the page wipes it from the address bar as soon as it reads it), or
  open the address in a browser / enter it as "Server address" in the Client, then type the code. A code is valid for 10 minutes
  and **works once**; "New code" replaces it by hand (devices already paired are unaffected). Five wrong tries from the web page
  and the client together drop the code and pause pairing for 60 seconds, with a countdown in the popup.
- **Paired devices**: every device gets its own 128-bit credential on pairing. Only its SHA-256 is stored, in
  `remote-devices.json` in the config directory (mode 600): the web page and the Client stay paired across CompassOne restarts,
  and a leaked file can't be used to connect. The popup lists every device: kind (Web / Client), name, whether it's online (a web
  request in the last 6 seconds, a connected Client) with its IP or when it was last seen, and for a Client its OS, shell and host.
  "Revoke" one device or "Revoke all": a command already running finishes first, after that nothing from that device lands in a
  terminal, and its file transfers stop at once; it has to pair again to come back. Turning Remote off waits the same way.
- **What the web page can do**: the pane list (tab number, name, the same status lights as CompassOne, panes running claude
  marked); the selected pane's **colored screen** (foreground / background colors, bold, underline, strikethrough, wide CJK
  characters, the cursor; long polling on `/api/state`: a change of the screen or the list is pushed at once, an unchanged one
  answers empty after at most 20 seconds, and a page in the background stops asking). On a phone, "Fit width" shrinks the font to
  fit whole lines, or keep the size and swipe sideways. The text box sends text (the phone keyboard's dictation works), optionally
  followed by Return ("Press Return after sending", 120 ms later so claude doesn't take the Return for a newline inside a paste); multi-line
  text goes in as a paste. The key bar: Return / Esc / ⌃C / arrows / 1 / 2 / 3 (answers to claude's choices, typed without Return) /
  Tab / ⇧Tab / Backspace. In a desktop browser, **click the screen and type directly**: Return, Backspace, Tab, Esc, arrows,
  Home / End / PgUp / PgDn / Delete, Ctrl+letter, paste (bracketed when the program asked for it) and input methods all work, and
  keys are sent in order, batched. "Show on computer" moves the computer's focus to that pane; Files below. The credential lives
  only in that browser's localStorage (no re-entering after a refresh or add-to-home-screen) and is accepted only in the
  `X-VG-Token` header, never in the URL. The page itself holds no secrets; every endpoint except `/api/pair` answers 403 without a
  valid credential. The page follows the computer's UI language (after a refresh).
- **What the client can do**: run CompassOne Client on the other computer (`compassone-client.exe` on Windows,
  `CompassOne Client.app` on macOS), enter the "Server address" (like `192.168.1.20:8787`) and the code, and click Connect. Once
  paired it remembers the server (credential + certificate key fingerprint, in `CompassOne Client/client.json` in the client's
  config directory) and reconnects on its own at the next start; "Forget pairing" lets you pair again with a new code. The left
  side is the full pane list (tab number, title, status light, claude marker, ⚙ for panes this computer executes); the selected
  pane is mirrored in CompassOne's theme colors, about every 60 ms and only when it changed. Click the screen to type, paste, use
  arrows / Esc / Ctrl+C (an interrupt on Windows); both sides can type. Above the screen: the pane's status and "Show on server".
  Files browses the pane's files (downloads go to this computer's Downloads folder; drop files on the window to upload); Activity
  lists every request from the server with its state and output (§ 14.3); the MCP servers window is in § 14.3.
- **Files**: the web page and the Client both browse the selected pane's **working directory** (the pane shell's current
  directory, the same one the App's Files panel follows, so it changes with `cd`) and the folders below it: click a folder to
  enter it, a file to download it, or upload files from the device into the current folder (several at once on the web page, drag
  and drop on a computer; with progress and Cancel; at most 4 transfers at once per Client).
  - **Side by side in a computer's browser**: when the web page is 900px or wider and used with a mouse or trackpad, Screen / Files is no longer a switch: files on
    the left, the screen on the right, with a draggable divider (width remembered, double-click to reset). Click a file to preview
    it below the list — images (jpg / png / gif / webp / bmp / svg…, up to 40 MB) in full, text and code up to the first 256 KB
    (anything with NUL bytes counts as binary); double-click or Download to download, ↑ / ↓ to move through the list. Preview
    uses the same endpoint as downloads, so it reaches exactly what downloading does. Narrow screens (phones) keep the switch and
    tap-to-download.
  - **Scope**: paths are always relative to the working directory; absolute paths, `..`, drive prefixes and anything that
    resolves outside after canonicalization are refused. A folder lists at most 5000 entries.
  - **Symlinks**: one pointing inside the working directory behaves like its target; one pointing outside, or broken, is listed
    as "points outside the working directory" and can't be entered, downloaded or written through. Downloads open the file with
    `O_NOFOLLOW` and check where the opened file really is (`F_GETPATH` on macOS, `/proc/self/fd` on Linux) before reading a
    byte, so a file swapped for a link is caught.
  - **Uploads never overwrite**: the data goes to a hidden temporary file in the target folder and only a complete upload is
    put in place under its name, or `name (1).ext`, `name (2)…` when taken; failure, Cancel, revocation or a dropped connection
    deletes the temporary file, so no half file is left. Large files stream in 128 KB chunks and never sit in memory.
  - **Download tickets**: a plain link can't carry the credential header, so the page first trades it for a **single-use**
    ticket valid for 60 seconds and lets the browser download `/api/files/download?ticket=…` natively; the path is resolved
    again, with the device's rights, when the ticket is used.
  - Each chunk is read or written only after checking the device still exists, so revoking never waits on a transfer and the next
    chunk fails.
- **Security model**:
  - **TLS**: the web page and the client share one self-signed ECDSA P-256 certificate generated on this computer, stored in
    `link-tls.json` in the config directory (mode 600) and covering this computer's LAN IPs. A changed LAN address doesn't replace
    it; near expiry it is renewed with **the same key**. The browser warns about the certificate the first time; choose to visit
    the site. That stops eavesdropping on the same network, not an active man-in-the-middle impersonating this computer, so don't
    turn Remote on at work or on public Wi-Fi. The old phone input's `remote-tls.json` (with its private key) is deleted at startup.
  - **Key pinning** (Client): the pairing code never crosses the network. Each side proves itself with
    `HMAC-SHA256(code, role | certificate key fingerprint | both nonces)`, using the certificate the client actually saw, so a
    man-in-the-middle with another certificate fails on both sides. After pairing the Client accepts only that key and asks to
    pair again if it changes.
  - **Per-device credentials**: one 128-bit credential per device, only its hash stored, revocable one by one; revocation takes a
    write lock that waits for the command in progress, so nothing lands afterwards.
  - **Noticing dead peers**: on a client link both sides send a heartbeat every 4 seconds and give up after 15 seconds of silence;
    every TCP connection on the listening port has keepalive on (probes after 3 idle seconds, every 2 seconds, 3 misses end it), so
    a phone that left Wi-Fi without a word is noticed within seconds and doesn't hold a file transfer. At most 32 connections at once.
  - **What a paired device can do**: type into any pane on this computer, i.e. **run any command as you**, and download / upload
    files in each pane's working directory. A Client picked as an executor device in turn hands command execution on its own
    computer to the agent here (§ 14.3). No third-party servers are involved. The pairing code is control of your terminal: don't
    share it, and pair only your own devices.
- **If it doesn't connect**: the device and this computer must be on the same local network; routers with "AP isolation" block
  it; the first time, macOS may ask whether to allow incoming connections (choose Allow; possibly again after a rebuild), and on
  Windows the firewall asks the first time the Client runs (allow private networks). With several network interfaces, try another
  listen address in the popup. If the Client says the client and CompassOne versions don't match, update both to the same version
  (a Client older than 4.0 that reaches CompassOne 4.0 is told to update CompassOne Client to the same version and pair again).
- **Limits**:
  - CompassOne and CompassOne Client **must be the same version** (a different protocol version is refused): update both
    together. Every pairing made before 4.0.0 is invalid; pair again.
  - The executor choice **lives in memory only**: pick it again after CompassOne restarts, the pane closes or Remote is turned off.
  - When this computer's LAN address changes, the web page's credential is tied to the old address (browsers keep storage per
    origin): scan or enter the code at the new address. The Client keeps connecting to the address it paired with: "Forget pairing"
    and pair again with the new address.
  - An interrupted file transfer **can't be resumed**; start it again.
  - Windows can only be a client: the CompassOne side needs macOS (or Linux), since the local socket and MCP bridge behind
    executor devices exist only there.

Source: `crates/vg-remote/` (shared listener, HTTPS endpoints and long polling `lib.rs`, `http.rs`, self-signed certificate
`tls.rs`, LAN addresses `net.rs`, the `page.html` web page), `crates/vg-link/` (devices and pairing code `devices.rs`, pairing
proofs `pair.rs`, key pinning `tls.rs`, TLS frames and heartbeats `wire.rs`, protocol `proto.rs`, server `server.rs`, client
session `client.rs`, files `files.rs`, key table `keys.rs`), `crates/vg-app/src/remote.rs` (pane registry `AppPanes`, listener and
devices), `crates/vg-app/src/remote_ui.rs` (popup), `crates/vg-app/src/terminal/session.rs` (`PaneHandle`), `crates/vg-client/`
(CompassOne Client: `main.rs`, screen `mirror.rs`, files `files.rs`, MCP window `mcp_panel.rs`)

### 14.3 Executor devices (another computer runs the agent's commands)

The agent keeps running in a pane on this computer, but its shell commands and file operations go to a paired **Client**
computer (Mac / Windows) and run there; the output comes back as the tool result, into the conversation. Useful when the project
and its toolchain live on another machine (a Windows-only toolchain, a lab machine). The web page can't be an executor device.

- **Picking one**: in the Remote popup's "Executor" card, choose for the **current pane** either "This computer"
  or a paired Client. One Client can be the executor for several panes. The card shows the remote working directory, the MCP
  servers and tool count on that computer (below) and recent requests; when the executor isn't connected it says requests wait for
  it to reconnect, then fail. **Restart the agent in that pane** for the choice to take effect.
- **How the agent gets the remote tools**: CompassOne's zsh integration (§ 9) wraps every known agent command in a shell function
  (`function claude {…}`; a user alias with the same name doesn't break it). For a pane with an executor, the App writes
  `<state>.link-<command>` (arguments, NUL-separated) and `.link-mcp.json` (the `compassone` MCP server) next to the pane's state
  file; the function puts those arguments **before** the user's own. Without an executor the command runs unchanged. **Only
  CompassOne's default zsh integration has these wrappers**: in bash, fish, PowerShell or a zsh with its own ZDOTDIR the agents run
  unchanged, on this computer.

  | Agent | Supported | Arguments added |
  |---|---|---|
  | Claude Code (`claude`) | ✅ | `--mcp-config <.link-mcp.json>`; `--disallowedTools Bash,BashOutput,KillShell,Read,Write,Edit,NotebookEdit,Glob,Grep` (they would act on the wrong computer); `--allowedTools` for the read-only `remote_read_file` / `remote_list_dir` / `remote_info` (commands, edits and relayed tools still ask as Claude's permissions say); last the single-value `--append-system-prompt` (which computer, which shell syntax), so the multi-value options before it can't swallow the user's own arguments |
  | Codex (`codex`) | ✅ | `-c mcp_servers.compassone.command/args=…`, `-c developer_instructions=…`, `--disable shell_tool --disable unified_exec`. Codex can't turn off every tool that runs code (e.g. MCP servers from plugins); the instructions cover those |
  | GitHub Copilot CLI (`copilot`) | ✅ | `--allow-all-mcp-server-instructions` (Copilot has no option to add system instructions, so the MCP server's instructions carry them; by default only allowlisted servers' instructions are included); `--excluded-tools=` the local shell, file and search tools and subagents (`bash`, `powershell` and their read / write / stop / list, `view`, `create`, `edit`, `apply_patch`, `str_replace_editor`, `glob`, `grep`, `rg`, `lsp`, `task`, `search_code_subagent`, as named in Copilot CLI 1.0.114); `--deny-tool=shell,write` (refuses every local shell command and file write by kind, so new or renamed built-in tools are covered; `--yolo` can't override it); `--allow-tool=compassone(remote_read_file),compassone(remote_list_dir),compassone(remote_info)`; `--disable-mcp-server=computer-use` (the built-in Computer Use server drives this computer's screen); last the single-value `--additional-mcp-config @<.link-mcp.json>`. Multi-value options are always written `--option=a,b`, so user arguments such as `copilot mcp list` or `copilot -p "…"` aren't swallowed |
  | Google Antigravity (`agy`) | ❌ not yet | No arguments. Started in a pane with an executor, it first prints a one-line warning in Chinese and English on stderr ("Remote execution doesn't support agy yet: its commands run on THIS computer"), then runs unchanged |

  Which agents are supported is one table, `adapter` in `crates/vg-app/src/link.rs`: the wrappers, argument files, cleanup and the
  popup's note all follow it, so supporting another agent means one arguments function and one line.
- **Remote tools** (the MCP server `compassone mcp --sock … --pane …`, which talks to the App over the local unix socket
  `~/.config/compassone/run/link-<pid>.sock` (mode 600); the App forwards to the executor device): `remote_shell` (a command; 120 s
  timeout by default, 600 s at most; stdout and stderr together, a non-zero exit code noted, long output keeps 30,000 characters
  from the start and the end), `remote_read_file` (numbered lines, 2000 by default, offset / limit), `remote_write_file`,
  `remote_edit_file` (exact replacement, unique match by default; an LF old_string also matches CRLF files), `remote_list_dir`,
  `remote_info` (OS, shell, host name, home, current directory). Tool descriptions name the remote OS and shell; the instructions
  in the MCP `initialize` answer tell the agent where the project lives and that every command and file operation goes through
  these tools. When the pane's executor changes or goes on- or offline, the bridge tells the agent to refresh its tool list.
- **How it runs on the executor device**: a new shell process per command (like Claude Code's own Bash): the working directory
  carries over between commands (`cd` sticks), environment variables don't; stdin is empty. macOS / Linux use the user's zsh / bash
  login shell; Windows uses PowerShell (pwsh when installed), with UTF-8 output. A timeout or cancel kills the whole process tree.
  Relative paths and `~` resolve against the executor's current directory / home. The Client's Activity list shows each request,
  its state and output, with Stop for running ones; with "Ask before running" on, every command / file operation asks first (Allow /
  Deny / "Allow, and stop asking"), and a denial reaches the agent as "the user denied it".
- **Dropped links**: when the executor is briefly away, a request waits 20 seconds for it to reconnect; results that finished
  during the outage are delivered after the reconnect to an agent still waiting. When the pane no longer has an executor, or it
  doesn't come back, the agent gets a clear error (ask the user to pick one under Remote › Executor, or to start the Client).
- **The executor's own MCP servers (relayed)**: local (stdio) MCP servers set up on the Client computer, such as Blender or
  browser automation, show up among the agent's `compassone` tools next to `remote_shell` and friends, run on that computer, and
  their results (images such as screenshots included) come back unchanged.
  - **Config**: `mcp.json` in the Client's config directory, next to `client.json`
    (`~/Library/Application Support/CompassOne Client/mcp.json` on macOS, `%APPDATA%\CompassOne Client\mcp.json` on Windows), in
    the usual `mcpServers` format with `command`, `args`, `env`, `cwd`, `disabled`; entries with a `url` (HTTP / SSE servers) are
    listed as unsupported without failing the rest. For example:
    ```json
    {
      "mcpServers": {
        "blender": { "command": "uvx", "args": ["blender-mcp"] },
        "playwright": { "command": "npx", "args": ["@playwright/mcp@latest"] }
      }
    }
    ```
  - **Naming**: the agent sees `<server>__<tool>` (e.g. `blender__get_scene_info`; in Claude
    `mcp__compassone__blender__get_scene_info`), only `[A-Za-z0-9_-]`, long names cut with a 4-digit hash, clashes numbered `_2`,
    `_3`; each description starts with which computer and which MCP server runs it.
  - **Running**: the Client starts them with the login shell's PATH (so `npx`, `uvx`, `python` are found), lists every tool after
    the handshake and again when a server reports a change; one call may take up to 30 minutes and can be cancelled. A server that
    crashes is restarted after 2 / 10 / 30 seconds a few times, then waits for a manual restart; stopping kills its whole process
    tree. The Client's "MCP servers" window shows each server's state, tools (read-only ones marked) and recent error output, with
    on / off, Restart, Open config file and Reload.
  - **Approval scope**: servers are defined only on the Client side and run with that user's rights. CompassOne can't send server
    definitions, commands or environment: it can only call, by name, the tools of servers the Client already runs (checked against
    that server's own tool list). Every call is recorded in the Client's Activity list; with "Ask before running" on it asks first, with
    "Allow, and don't ask again for this tool". On the agent side these tools are **never pre-allowed**: Claude and Copilot ask
    before each call as usual.
- **Security**: picking an executor for a pane lets the agent on this computer run any command and read / write any file on that
  computer, as the user running the Client; the Client can also type into this computer's panes. Use it only between your own
  computers; turn on "Ask before running" when you want to approve each step.

Source: `crates/vg-app/src/link.rs` (`adapter`, each agent's arguments, argument files, the `compassone mcp` entry point),
`crates/vg-core/src/shell.rs` (zsh wrappers), `crates/vg-link/` (MCP bridge `mcp.rs`, local socket `ipc.rs`, executor `exec.rs`,
relayed MCP servers `mcp_host.rs`, server `server.rs`), `crates/vg-app/src/remote_ui.rs` (Executor card),
`crates/vg-client/src/mcp_panel.rs`

## 15. Settings panel (⚙️)

<kbd>⌘,</kbd> or the gear in the status bar; a centred window whose subtitle says changes apply immediately. Tabs are Voice /
Terminal / Appearance / Loader / Data, opening on Voice; reopening returns to the last tab. The width follows the window; in short windows the footer
moves into the scroll area. Each row's hint wraps to the left of its control instead of running underneath it.

| Group | Setting | Effect |
|---|---|---|
| Voice | Speech engine | `Auto` / `Built-in whisper` / `HTTP API` / `External command` / `Off`, each with a one-line hint (see § 2). |
| Voice | Recognition language | `中文` / `English` / `Auto-detect`; affects speech recognition only (see § 16). |
| Voice | Microphone | `System default` or a specific input device (the list is re-read each time the dropdown opens); maps to `voice-device`. |
| Voice | Automatic punctuation | Whether dictation is punctuated; on by default, worth turning off when mostly dictating shell commands. |
| Terminal | Done chime | Ring when a light starts blinking green (done); waiting for input never rings; on by default, with a ▶ preview. Takes effect in the monitor thread at once. |
| Terminal | Background notifications | While the window is in the background, a pane finishing / starting to wait for input posts a system notification ("<folder>: done / waiting for you", several in one tick are merged); on by default, with a ▶ test button. macOS uses `osascript display notification` (no dependency, no permission prompt; the notification is attributed to Script Editor), Linux uses `notify-send`. |
| Terminal | Save session logs | Session history on/off, on by default, applies to panes opened from then on; a folder button opens the log directory. |
| Terminal | Default folder | Where <kbd>⌘T</kbd> new tabs and the first pane at launch start; home by default. The folder button picks a directory, ✕ resets to home; a directory that no longer exists falls back to home. Splits ignore it and follow the original pane (see §7). |
| Terminal | Projects folder | Where the status bar's favourite projects › "New project…" creates folders (see §14); follows the default folder when unset, ✕ resets to following it. |
| Terminal | Scrollback lines | A drag-value field for 500–200 000, clamped automatically; applies immediately to panes that are already open. |
| Terminal | Quick buttons | Per row: name, text to enter, "Return" tick, move up, remove; "Add button…" appends a row. See § 14.1. |
| Appearance | Theme | Four swatches (terminal background, three ANSI colour dots and a foreground stroke); clicking recolours the whole UI and is saved (`theme`). |
| Appearance | Terminal font / size | Font name (or part of the file name) is committed on blur and the fonts are reinstalled at once; an unknown name is flagged in the hint and falls back to the default monospace font. Size 8–48; ⌘0 returns to it. |
| Appearance | Command input colour | Colour picker; mirrored to `~/.config/compassone/input-color` and picked up live by the zsh hook in every open tab. |
| Voice | API URL / key / model | Shown when the engine is "HTTP"; the key is a password field. |
| Voice | Recognition command | Shown when the engine is "External command"; `{wav}` / `{lang}` placeholders. |
| Data | History save interval, runtime data locations, usage insights | Interval 1–300 s (default 5), applied to open panes immediately; each data folder opens in one click. |
| Loader | Load folders | The source directories the 🧩 panel reads. **Add folder…** takes several at once; hovering a row reveals "move up (higher priority)" and "remove"; the index is the priority for duplicate names; adding a folder immediately reports how many of its items collide with the folders above. Removing every row is allowed and sticks — with no folders, the 🧩 panel lists only what is already loaded in the project. |

A footer line notes that hotwords, hold time, colour overrides and the rest live in
`~/.config/compassone/config`; clicking the path reveals its folder in the file manager. The bottom-right corner shows
the version and commit (`CompassOne v1.0.0 (abc1234+)`, see § 18), with the build time on hover.

Settings made here are stored in `~/.config/compassone/settings.json` (keys: `default-language`, `voice-engine`,
`adds-punctuation`, `scrollback`, `save-history`, `input-color`, `done-sound`, `skill-library-dirs`,
`loader-groups-collapsed`, `claude-dirs`, `default-dir`, `projects-dir`, `history-save-seconds`, `theme`, `font-family`,
`font-size`, `voice-api-url`, `voice-api-key`, `voice-api-model`, `voice-command`, `voice-device`, `quick-buttons`). Text fields commit on blur; clearing one falls back to the config file / default. For the keys it shares with the config file the GUI setting wins; a key never
set in the GUI (`null`) falls back to the config file, which remains the power-user / fallback path. Saving settings also
rewrites the `input-color` file.

Every popup (Settings, 🧩 loader, shortcut reference, quit confirmation) is a centred egui window with no default title
bar — a hand-drawn left-aligned title with a ✕ in the corner, closed by <kbd>Esc</kbd>.

Source: `crates/vg-app/src/settings_ui.rs`, `crates/vg-core/src/settings.rs`, `crates/vg-app/src/kit.rs` (window, setting row, toggle and other widgets), `crates/vg-app/src/style.rs` (design tokens)

## 16. UI language

The UI comes in **English** and **Simplified Chinese**. Settings › Appearance › "界面语言 · Language" (the title is
bilingual so you can find it whichever language is showing):

- `System` (default): Chinese if the system's preferred language is any variant of Chinese, otherwise English. macOS reads
  the preferred-language list from system preferences (apps launched from Finder have no `LANG`); other platforms use
  `LC_ALL` / `LC_MESSAGES` / `LANG`.
- `中文` / `English`: fixed. Stored as `ui-language` (`zh` / `en`) in settings.json; omitted when following the system.

Switching takes effect immediately, no restart; status messages already on screen keep their language. The Remote web
page follows the desktop UI language (after a page reload). The voice-commands section of the shortcut sheet lists the
phrasings recognised in the current UI language. Low-level errors (microphone permission, API key…)
come in both languages too.

"Recognition language" is a separate thing: it only decides which language speech recognition listens for
(`voice-language`) and does not affect the UI.

Implementation: strings are written inline at the call site as zh/en pairs — `t("设置", "Settings")` returns a
`&'static str`, and `tr!("已上屏:{text}", "Inserted: {text}")` formats with arguments; the current language is a
process-wide global that background threads can read too. There is no string table, so the two languages sit side by side
and cannot drift apart. Keys in the shortcut sheet are described as data (keycaps / text) instead of being parsed out of
Chinese text.

Source: `crates/vg-core/src/i18n.rs`, `crates/vg-app/src/settings_ui.rs` (Appearance tab), `crates/vg-app/src/shortcuts.rs`

## 17. Configuration file

`~/.config/compassone/config` (`%APPDATA%\compassone\config` on Windows), minimal `key = value`, `#` comments;
unknown keys, malformed lines and empty values are ignored (never an error). Booleans: `off` / `false` / `no` / `0` are
false, anything else is true. **23 keys:**

> Before the rename (VoiceGhostty) the whole config folder lived at `~/.config/voiceghostty/`. On first launch, if `~/.config/compassone/` doesn't exist yet, the old folder is renamed into place — config, settings, models, history and usage ledger all come along (`vg_core::paths::migrate_legacy_dir`).

| Key | Default | Purpose |
|---|---|---|
| `font-family` | platform monospace | Terminal font family (looked up by file name in the system font directories) |
| `font-size` | `13` | Also the <kbd>⌘0</kbd> reset target; must be > 0 |
| `theme` | `dark` | `dark` / `light` / `solarized-dark` / `dracula`; unknown values fall back to `dark` |
| `foreground` | — | `#rrggbb` override on top of the theme |
| `background` | — | `#rrggbb` override on top of the theme |
| `scrollback` | `10000` | Lines kept per pane; Settings overrides this |
| `skill-library-dir` | empty | Loader sources (tilde expanded). Several folders: comma-separate them, or repeat the key (each line appends) — the order is the 🧩 panel's group order and the priority for duplicate names; the Settings list overrides this |
| `voice-engine` | `auto` | `auto` / `whisper` / `http` / `command` / `off` (aliases: `local` = whisper, `api` / `openai` = http, `cmd` / `exec` = command, `none` / `disabled` = off); Settings overrides this |
| `voice-language` | `zh` | `zh` / `en` / `auto`; spellings like `zh-CN` keep the part before the dash; Settings overrides this |
| `voice-punctuation` | `on` | Whether to ask for punctuation; Settings overrides this |
| `voice-api-url` | `https://api.openai.com/v1/audio/transcriptions` | HTTP engine endpoint; a local address needs no key and bypasses the proxy |
| `voice-api-key` | — | Falls back to `$VOICE_API_KEY`, then `$OPENAI_API_KEY` |
| `voice-api-model` | `whisper-1` | Model name for the HTTP engine |
| `voice-command` | — | External command template with `{wav}` and `{lang}` placeholders |
| `voice-model` | first `ggml-*.bin` in `<config dir>/models/` | ggml model path for the built-in whisper engine (tilde expanded); a model downloaded through the download window is recorded in settings and wins |
| `voice-device` | system default | Microphone device name |
| `voice-hold-ms` | `250` | How long the talk key must be held to count as push-to-talk |
| `voice-ptt-key` | `Space` | Talk key (egui key name: `Space`, `Insert`, `F13`…) |
| `voice-global-hotkey` | — | Global hotkey such as `ctrl+alt+space` or `f19`; macOS |
| `voice-live-caption` | `on` | Show live captions while recording (local engines only) |
| `voice-spoken-symbols` | `on` | Dictation turns spoken symbol names into symbols ("dot" → `.`, "dash" → `-`) |
| `voice-hotwords-auto` | `on` | Feed the current directory's file names and git branch to the Whisper prompt as hotwords when recording starts |
| `voice-hotwords` | — | Manual hotwords, comma-separated, repeatable |
| `voice-commands` | `on` | Run actions directly when the whole utterance is "clear screen", "new tab" etc. |
| `voice-replace` | — | Personal dictionary, `heard => wanted`, repeatable; the Settings dictionary takes precedence |

Source: `crates/vg-core/src/config.rs`, `crates/vg-core/src/paths.rs`

## 18. App & window behaviour

- An eframe native window, 960×600 at launch, minimum 400×240; the window title follows the active pane's terminal
  title ("<title> — CompassOne").
- Layout: tab bar on top (38 pt), status bar at the bottom (34 pt), terminals in between. The status bar is **always in
  the layout**, empty or not, and never wraps past one line (long text truncates, the tooltip holds all of it). A strip
  that appeared and disappeared with each message — or grew a second line — would resize the terminal under whatever is
  running in it, and a SIGWINCH landing mid-frame leaves a full-screen TUI drawn a row off until it repaints itself.
  Result messages fade out after 15 s; errors stay until the next message.
- Status bar, left to right: the voice-mode segmented control, the voice capsule (§ 1), the result of the last action;
  at the right end quick buttons (§ 14.1), ✨ favourite projects, 🧩 loader, ⌨ shortcut reference, ⚙️ Settings, and the claude usage meter (§ 12).
- **Closing the window asks first**: the system's close request is intercepted (on macOS the Quit menu item and <kbd>⌘Q</kbd> go the same way: at startup that item's action is changed from a direct `terminate:` to `performClose:`, the same path as the ✕ button, see `crates/vg-app/src/macos.rs`) and a modal
  "Quit CompassOne?" states how many panes' shells would be hung up; <kbd>Return</kbd> quits, <kbd>Esc</kbd> cancels.
  Exceptions: closing the last split or tab with <kbd>⌘W</kbd> / ✕ is an explicit action and quits without asking, as
  does every shell exiting on its own.
- On exit: each pane writes its final log and sends Shutdown to its pty; then the built-in whisper model is released
  (without this, ggml's Metal device is torn down first at `exit` and aborts).
- Startup order: clean stale state files → load `settings.json` on top of the config file → install fonts → apply the
  theme → preload the whisper model in the background → open
  the first tab. `alacritty_terminal::tty::setup_env()` lets the shell inherit a correct locale.
- Logging goes through `env_logger`, `RUST_LOG` defaulting to `warn`; whisper.cpp / ggml logs are routed into the same
  sink instead of flooding stderr.
- **Cross-platform**: two shortcut sets, macOS and Linux/Windows (§ 19); Windows runs PowerShell and has no pty probing
  (`tcgetattr` / `tcgetpgrp`) or process-table lookups, so TUI detection, cwd-by-process and the claude meter are absent
  there and tab titles fall back to the terminal title.
- **Packaging** (`make-app.sh`): `cargo build --release -p vg-app --features whisper-metal` (`VG_FEATURES` overrides
  the feature list; empty skips whisper and the cmake requirement) → kill any running instance (otherwise `open` would
  only bring the old process to the front) → assemble `build/CompassOne.app` from `packaging/macos/Info.plist` and
  `AppIcon.icns` → write the version info → ad-hoc codesign → launch; `--no-open` only builds and packages (for CI). The
  microphone permission dialog depends on the bundle's `NSMicrophoneUsageDescription`, so a bare `cargo run` binary is
  not granted access. `LSMinimumSystemVersion` is 13.0.
- **The version number has a single source**: the workspace `version` in `Cargo.toml`. `vg-app`'s `build.rs` injects
  the git commit as the `VG_GIT_COMMIT` environment variable (the packaging script and CI set it themselves, with a
  trailing `+` for uncommitted changes; unset, build.rs asks git) together with the build time `VG_BUILD_EPOCH`; the
  bottom of the Settings window shows `v1.0.0 (abc1234+)`, with version / commit / build time on hover. The packaging
  script also writes the version into `CFBundleShortVersionString`, a build timestamp into `CFBundleVersion` and the
  commit into a custom `VGGitCommit` key. The marketing version does not change between builds, so it alone cannot tell
  old from new; the commit says whether the `.app` you are running contains a given fix.
- Screenshot tests (`shots.rs`, skipped by default) render the real app with a real shell off-screen through wgpu into
  PNGs for visual inspection.

Source: `crates/vg-app/src/main.rs`, `crates/vg-app/src/app.rs`, `crates/vg-app/src/chrome.rs` (`status_bar`, `quit_dialog`), `crates/vg-app/build.rs`, `crates/vg-app/src/version.rs`, `make-app.sh`, `packaging/macos/Info.plist`

## 19. Keyboard shortcuts

The shortcut table is defined once (`crates/vg-app/src/shortcuts.rs`); both key handling and the <kbd>⌘/</kbd> help
window read it, so they cannot disagree. macOS uses ⌘ combinations; on Linux / Windows bare Ctrl combinations are left to
the terminal (Ctrl+T / W / D all mean something in a shell), so most shortcuts use Ctrl+Shift, and split moves add Alt.

| Action | macOS | Linux / Windows |
|---|---|---|
| Talk (release to stop; a quick tap types a space) | Hold <kbd>Space</kbd> | Hold <kbd>Space</kbd> |
| Start / stop recording | <kbd>⌘⇧M</kbd> | <kbd>Ctrl+Shift+M</kbd> |
| Undo the last voice insertion | <kbd>⌘Z</kbd> | <kbd>Ctrl+Shift+Z</kbd> |
| New tab | <kbd>⌘T</kbd> | <kbd>Ctrl+Shift+T</kbd> |
| Close split, else close tab | <kbd>⌘W</kbd> | <kbd>Ctrl+Shift+W</kbd> |
| Next / previous tab | <kbd>⌘⇧]</kbd> / <kbd>⌘⇧[</kbd> | <kbd>Ctrl+PageDown</kbd> / <kbd>Ctrl+PageUp</kbd> |
| Jump to Nth / last tab | <kbd>⌘1</kbd>…<kbd>⌘8</kbd> / <kbd>⌘9</kbd> | <kbd>Alt+1</kbd>…<kbd>Alt+8</kbd> / <kbd>Alt+9</kbd> |
| Split right / split down | <kbd>⌘D</kbd> / <kbd>⌘⇧D</kbd> | <kbd>Ctrl+Shift+D</kbd> / <kbd>Ctrl+Shift+E</kbd> |
| Move split focus by direction | <kbd>⌘⌥←↑↓→</kbd> | <kbd>Ctrl+Alt+←↑↓→</kbd> |
| Swap places with the split in that direction | <kbd>⌘⌥⇧←↑↓→</kbd> | <kbd>Ctrl+Shift+←↑↓→</kbd> |
| Send this split to the Nth tab | <kbd>⌘⌃1</kbd>…<kbd>⌘⌃8</kbd> | <kbd>Ctrl+Alt+1</kbd>…<kbd>Ctrl+Alt+8</kbd> |
| Send this split to the previous / next tab | <kbd>⌘⌃←</kbd> / <kbd>⌘⌃→</kbd> | <kbd>Ctrl+Alt+Shift+←</kbd> / <kbd>Ctrl+Alt+Shift+→</kbd> |
| Send this split out to a tab of its own | <kbd>⌘⌃T</kbd> | <kbd>Ctrl+Alt+Shift+T</kbd> |
| Zoom the active split / restore | <kbd>⌘⇧↩</kbd> | <kbd>Ctrl+Shift+Enter</kbd> |
| Even out all splits | <kbd>⌘⌃=</kbd> | <kbd>Ctrl+Alt+=</kbd> |
| Resize splits | drag a separator (double-click to even out) | same |
| Font larger / smaller / reset | <kbd>⌘+</kbd> <kbd>⌘=</kbd> / <kbd>⌘-</kbd> / <kbd>⌘0</kbd> | <kbd>Ctrl+Shift++</kbd> <kbd>Ctrl+Shift+=</kbd> / <kbd>Ctrl+Shift+-</kbd> / <kbd>Ctrl+Shift+0</kbd> |
| Clear screen | <kbd>⌘K</kbd> | <kbd>Ctrl+Shift+K</kbd> |
| Search scrollback | <kbd>⌘F</kbd> | <kbd>Ctrl+Shift+F</kbd> |
| Select all | <kbd>⌘A</kbd> | <kbd>Ctrl+Shift+A</kbd> |
| Copy selection / paste | <kbd>⌘C</kbd> / <kbd>⌘V</kbd> | <kbd>Ctrl+Shift+C</kbd> / <kbd>Ctrl+V</kbd> (a bare <kbd>Ctrl+C</kbd> is still interrupt) |
| Open link under pointer | <kbd>⌘</kbd>+click | <kbd>Ctrl</kbd>+click |
| Pane list sidebar | <kbd>⌘B</kbd> | <kbd>Ctrl+Shift+B</kbd> |
| File preview | <kbd>⌘⇧F</kbd> | <kbd>Ctrl+Alt+F</kbd> |
| JSON watch | <kbd>⌘⇧J</kbd> | <kbd>Ctrl+Alt+J</kbd> |
| 🧩 Loader | <kbd>⌘L</kbd> | <kbd>Ctrl+Shift+L</kbd> |
| Usage insights | <kbd>⌘I</kbd> | <kbd>Ctrl+Shift+I</kbd> |
| Settings | <kbd>⌘,</kbd> | <kbd>Ctrl+Shift+,</kbd> |
| Shortcut reference | <kbd>⌘/</kbd> | <kbd>Ctrl+Shift+/</kbd> |

Mouse: double-click a tab to rename it, middle-click to close it, click a pane to focus it, double- / triple-click in the
terminal to select a word / line, ⌘-click to open a link.
