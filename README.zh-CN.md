<div align="center">

<img src="packaging/macos/AppIcon.png" width="120" alt="CompassOne icon" />

# CompassOne

**为 Claude Code 打造的语音优先终端 —— 按住空格说话,话就落在命令行上。**

[![Build & Release](https://github.com/10XTeams/CompassOne/actions/workflows/release.yml/badge.svg)](https://github.com/10XTeams/CompassOne/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/10XTeams/CompassOne?sort=semver)](https://github.com/10XTeams/CompassOne/releases)
[![Stars](https://img.shields.io/github/stars/10XTeams/CompassOne?style=social)](https://github.com/10XTeams/CompassOne/stargazers)
![Platform](https://img.shields.io/badge/macOS-13%2B-black?logo=apple)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow)](LICENSE)

[**English →**](README.md)

</div>

<p align="center"><img src="docs/demo.gif" width="860" alt="CompassOne 演示:按住空格说话、窗格状态灯、用量洞察、文件面板" /></p>

## 亮点

- 🎙 **按住空格说话** —— 离线 whisper 识别,边说边出字幕,结果落在光标处。**绝不自动回车**,执行永远由你决定。
- 🚦 **一眼看出谁在等你** —— 每个窗格一盏灯:执行中转红色小风扇,**等你回答**(Claude 请求批准、`[y/N]`)黄红交替闪,做完未看黄绿交替闪 —— 闪着黄就是该你了,看过后变常亮绿。做完响一声,后台时发通知。
- 📈 **看清 token 花在哪** —— <kbd>⌘I</kbd> 按模型、项目、会话看 Claude Code 的用量和费用,提示缓存倒计时,外加省钱建议;表头吸顶、列宽可拖。只读本机,不调 API。
- 🧩 **一键加载技能、Agent、插件、MCP** —— 勾选即装进当前项目(`.claude/`、`.mcp.json`),技能和插件自动重载;CLAUDE.md / AGENTS.md 按当前跑的 CLI 直接打开编辑,常用写法存成模板一键载入。
- 💻 **让另一台电脑替 Agent 干活** —— 客户端模式:Claude Code / Codex 照常在本机跑,命令和文件操作发到局域网里另一台 Mac / Windows 上执行,结果回到对话;那边的 CompassOne Client 同步显示窗格、两边都能输入,可逐条确认。
- 📱 **在手机上远程输入** —— 扫码,或在浏览器打开地址、输入验证码即可接入;人不在 Mac 前也能看窗格状态和屏幕、发文字和按键、回答 Claude 的确认;只走局域网、HTTPS 加密,默认关闭。
- 🗂 **标签、任意分屏与快捷按钮** —— 嵌套分屏、拖动调整、跨标签页移动,shell 不中断;常用命令做成状态栏按钮,点一下就输入;「新建项目」一步建文件夹、加入常用项目、在新标签页里启动 Claude,目录已在别的标签页打开会先提醒。
- 📁 **终端旁边就是文件夹** —— 单窗格时一键在左边展开目录树和文件列表,跟着 `cd` 走;系统文件图标,列表 / 图标 / 预览视图(大图 + 缩略图条,可看图片和 txt / md),可排序、列宽可拖,可显示隐藏文件;双击打开,右键把路径敲进终端或 cd 过去。

界面支持简体中文与 English,跟随系统语言,也可在设置里切换。完整功能清单:[docs/FEATURES.zh-CN.md](docs/FEATURES.zh-CN.md)

## 安装

```bash
brew install --cask 10xteams/tap/compassone
```

或从 [Releases](https://github.com/10XTeams/CompassOne/releases) 下载,移到 `/Applications` 后执行 `xattr -cr /Applications/CompassOne.app`(未经 Apple 公证)。
首次启动会提示下载语音模型,点一下即可。
客户端模式要在另一台电脑上运行 CompassOne Client:同一个 Release 里的 `CompassOne-Client-*-windows-x64.zip`(解压运行 `compassone-client.exe`)或 `*-macos-arm64.zip`。

从源码构建(需要 Rust 和 cmake):

```bash
git clone https://github.com/10XTeams/CompassOne.git && cd CompassOne
./make-app.sh                                       # macOS
cargo run --release -p vg-app --features whisper    # Linux / Windows
```

## 常用快捷键

| | macOS |
|---|---|
| 说话 | 按住 <kbd>空格</kbd> |
| 撤销上一次语音输入 | <kbd>⌘Z</kbd> |
| 分屏 | <kbd>⌘D</kbd> / <kbd>⌘⇧D</kbd> |
| 窗格列表 · 加载器 · 用量洞察 | <kbd>⌘B</kbd> · <kbd>⌘L</kbd> · <kbd>⌘I</kbd> |
| 设置 · 全部快捷键 | <kbd>⌘,</kbd> · <kbd>⌘/</kbd> |

Linux / Windows 上大多用 <kbd>Ctrl⇧</kbd> 代替 <kbd>⌘</kbd>,以 app 内 <kbd>⌘/</kbd> 的快捷键表为准。

## 配置

大部分选项在设置窗口(<kbd>⌘,</kbd>)里改。进阶选项写在 `~/.config/compassone/config`,全部键见 [FEATURES](docs/FEATURES.zh-CN.md#17-配置文件)。

## 技术栈

Rust · [egui](https://github.com/emilk/egui) · [alacritty_terminal](https://crates.io/crates/alacritty_terminal) · [whisper.cpp](https://github.com/ggml-org/whisper.cpp)。
遵循语义化版本,改动见 [CHANGELOG](CHANGELOG.md)。

## 许可

[MIT](LICENSE) © 10XTeams。如果对你有用,点个 ⭐ 吧。
