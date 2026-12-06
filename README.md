<div align="center">

<img src="packaging/macos/AppIcon.png" width="120" alt="CompassOne icon" />

# CompassOne

**A voice-first terminal for Claude Code — hold space, talk, and your words land at the command line.**

[![Build & Release](https://github.com/10XTeams/CompassOne/actions/workflows/release.yml/badge.svg)](https://github.com/10XTeams/CompassOne/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/10XTeams/CompassOne?sort=semver)](https://github.com/10XTeams/CompassOne/releases)
[![Stars](https://img.shields.io/github/stars/10XTeams/CompassOne?style=social)](https://github.com/10XTeams/CompassOne/stargazers)
![Platform](https://img.shields.io/badge/macOS-13%2B-black?logo=apple)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow)](LICENSE)

[**中文文档 →**](README.zh-CN.md)

</div>

<p align="center"><img src="docs/demo.gif" width="860" alt="CompassOne demo: push-to-talk dictation, status lights, usage insights, file panel" /></p>

## Highlights

- 🎙 **Hold Space to talk** — offline whisper recognition with live captions; text lands at the cursor. **Never auto-presses Enter** — you decide what runs.
- 🚦 **See who's waiting on you** — a light per pane: a spinning red fan while running, yellow ↔ red when it **needs your answer** (Claude asking for permission, `[y/N]`), yellow ↔ green when it's done and unseen — blinking yellow means your turn, steady green once you've looked. A chime when it finishes, a notification when you're away.
- 📈 **See where your tokens go** — <kbd>⌘I</kbd> shows Claude Code usage and cost by model, project and session, a prompt-cache countdown, and tips to save; sticky headers and resizable columns. Local only, no API calls.
- 🧩 **One-click skills, agents, plugins & MCP servers** — check them and they're installed into the project (`.claude/`, `.mcp.json`); skills and plugins reload on the spot. Edit the CLAUDE.md / AGENTS.md of whichever CLI is running, and save your usual rules as templates to load in one click.
- 💻 **Let another computer do the agent's work** — client mode: Claude Code / Codex keep running here while their commands and file operations run on another Mac or Windows PC on your LAN, with the output back in the conversation; CompassOne Client there mirrors the pane, both sides can type, and it can ask before each command.
- 📱 **Type from your phone** — scan the QR code, or open the address in any browser and enter the code; away from the Mac, see pane status and screen, send text and keys, answer Claude's prompts; LAN only over HTTPS, off by default.
- 🗂 **Tabs, any-depth splits & quick buttons** — nest, drag to resize, move between tabs without interrupting the shell; frequent commands become one-click status-bar buttons; "New project" creates the folder, adds it to Projects and starts Claude in a new tab in one step, warning first if another tab already has that folder open.
- 📁 **Your folder, right beside the terminal** — in a single-pane tab, one click opens a folder tree and file list on the left that follows your `cd`; system file icons, list / icon / preview view (large preview plus a thumbnail strip for images and txt / md), sortable with resizable columns, hidden files on demand; double-click to open, right-click to type the path into the terminal or cd there.

The UI speaks English and 简体中文, following your system language or switchable in Settings. Full feature list: [docs/FEATURES.md](docs/FEATURES.md)

## Install

```bash
brew install --cask 10xteams/tap/compassone
```

Or download from [Releases](https://github.com/10XTeams/CompassOne/releases), move it to `/Applications`, and run `xattr -cr /Applications/CompassOne.app` (the build isn't notarized).
On first launch you'll be offered a one-click speech-model download.
For client mode, run CompassOne Client on the other computer: `CompassOne-Client-*-windows-x64.zip` (unzip and run `compassone-client.exe`) or `*-macos-arm64.zip` from the same Release.

Build from source (needs Rust and cmake):

```bash
git clone https://github.com/10XTeams/CompassOne.git && cd CompassOne
./make-app.sh                                       # macOS
cargo run --release -p vg-app --features whisper    # Linux / Windows
```

## Key shortcuts

| | macOS |
|---|---|
| Talk | Hold <kbd>Space</kbd> |
| Undo last voice input | <kbd>⌘Z</kbd> |
| Split | <kbd>⌘D</kbd> / <kbd>⌘⇧D</kbd> |
| Pane list · loader · usage insights | <kbd>⌘B</kbd> · <kbd>⌘L</kbd> · <kbd>⌘I</kbd> |
| Settings · all shortcuts | <kbd>⌘,</kbd> · <kbd>⌘/</kbd> |

On Linux / Windows most use <kbd>Ctrl⇧</kbd> in place of <kbd>⌘</kbd>; the in-app table (<kbd>⌘/</kbd>) has the exact keys.

## Configuration

Most options live in the Settings window (<kbd>⌘,</kbd>). Advanced ones go in `~/.config/compassone/config`; every key is listed in [FEATURES](docs/FEATURES.md).

## Built with

Rust · [egui](https://github.com/emilk/egui) · [alacritty_terminal](https://crates.io/crates/alacritty_terminal) · [whisper.cpp](https://github.com/ggml-org/whisper.cpp).
Semantic versioning; see the [CHANGELOG](CHANGELOG.md).

## License

[MIT](LICENSE) © 10XTeams. If it's useful to you, a ⭐ helps.
