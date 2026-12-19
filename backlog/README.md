# Backlog

还没排期的功能设想。每个设想一个文件,定下来要做时再挪进 CHANGELOG 的「未发布」。

| 条目 | 状态 | 说明 |
|---|---|---|
| [JSON 监视](json-watch.md) | 已实现 | 像调试器的变量监视:选 agent / skill 涉及的 JSON 或其中的字段加进侧栏,随时看当前值、变化和历史 |
| [手机遥控](mobile-remote.md) | 第 1 期已实现 | 局域网内用手机向 Mac 上的窗格发指令、看状态、应答确认 |
| [用量洞察](usage-insights.md) | 第 1 期已实现 | 分析 Claude Code / Codex 的用量记录,给出省 token 的建议;按厂家 / 模型、项目、会话看 Token 和折合费用,统计技能和子代理的触发次数、所用模型与 token。原型见 [insights-panel-preview.html](insights-panel-preview.html) |
| [界面审查](ui-audit.md) | 已完成(1.6.0 / 1.7.0) | 2026-11-28 对入口、图标、提示、中英文和窄窗口布局的审查:状态栏和设置行有文字重叠,侧边栏提示配色过时,界面只有中文,首次使用缺引导 |
| [窗格间 Agent 通讯](agent-messaging.md) | 设想 | 不同窗格的 agent 经 `compassone mcp` 桥互发消息:收件箱 + `check` 取信,对方空闲时才唤醒;参考 Orca 的编排设计 |
| [早期功能清单](backlog.htm) | 历史存档 | 2026-07 整理的功能 Backlog(网页),部分已实现 |
