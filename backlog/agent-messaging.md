# 窗格间 Agent 通讯

状态:设想,未排期(2026-12-19 记录)。

## 要解决什么

同一个 CompassOne 里,不同窗格各跑一个 agent(Claude Code / Codex / Copilot),现在它们之间没有任何通道:
要让 A 把结果交给 B、或者让 B 等 A 做完再继续,只能靠人在两个窗格之间复制粘贴。

现有的相关能力都不是 agent ↔ agent:

| 已有 | 方向 | 说明 |
|---|---|---|
| 执行设备 + `compassone mcp` 桥(4.0.0) | agent → 另一台电脑的工具 | `crates/vg-link/src/mcp.rs`、`crates/vg-app/src/link.rs`;只在窗格有执行设备时注入 |
| 远程网页 / Client 向窗格输入 | 人 → agent | 往终端里打字 |
| JSON 监视 | 人看 agent 写的文件 | 只读 |

## 参考:Orca(stablyai/orca,MIT)

Orca 是并排跑多个终端 agent(各自一个 worktree)的桌面应用,它的「编排」功能就是 agent 之间的通讯
(文档 <https://orca.dev/docs/cli/orchestration>,2026-12 读;功能标为实验性,文档写编排面板「暂时不可用」)。要点:

- **传输**:agent 在自己终端里调 `orca` CLI,CLI 连运行中的 Orca 主程序。
- **收件箱,不打字**:Orca 明确「从不把文字打进终端 agent 的输入」。消息先存起来,agent 运行
  `orca orchestration check` 取最早一封未读(FIFO,取完即标记已处理);`--peek` / `--all` 只看不取。
- **三层**:
  - 单条消息 `send --to <终端> --subject --body`,无需建 Run;
  - 受监管的任务:`run-create` → `task-create` → `worker-start --agent codex|claude --worktree new-child`,
    worker 结束时必须且只能发一次 `send --type worker_done --outcome succeeded|failed`;
  - 同步决策:`ask --question --options [--wait]` 阻塞等答复;`gate-create` / `gate-resolve` 卡住任务,第一个答案为准,之后不同答案报 `answer_conflict`。
- **唤醒**:worker 汇报 / 提问 / 退出时唤醒协调者,并告诉它运行哪条 `check`(文档没写唤醒怎么送到终端)。
- **群发地址**:`@all`、`@idle`、`@claude`、`@codex`、`@worktree:<id>`。
- **任务状态**:`pending` → `ready` → `dispatched` → `completed` / `failed` / `blocked`;worker 没汇报就退出,任务退回 `ready`,反复失败则 `failed`。
- **权限**:worker 的权限确认默认只有人能批;协调者只能拒绝,用户开设置后才能代批。
- `orca terminal wait --for tui-idle`:等某个终端空闲。

## 方案(第一期)

借 Orca 的收件箱模型,传输用我们已有的 MCP 桥,不另造 CLI。

```
窗格 A 的 agent ──MCP 工具──> compassone mcp(A) ──unix socket──> App:收件箱
                                                                   │ 对方空闲时
                                                                   ▼
窗格 B 的 agent <──MCP 工具 check── compassone mcp(B) <──── 在 B 终端打一行短提示唤醒
```

### 工具

| 工具 | 作用 |
|---|---|
| `list_panes()` | 列出窗格:id、标题、工作目录、前台 agent、状态(空闲 / 忙 / 等确认,复用 `monitor.rs` 的判定) |
| `send(to, subject, body)` | 存进目标窗格的收件箱;`to` 是窗格 id 或群发地址(第一期只做 `@all`、`@idle`) |
| `check(peek?)` | 取本窗格最早一封未读;`peek` 只看不取 |
| `ask(to, question, options?, wait?)` | 发问题;`wait` 时阻塞到对方 `reply`(要有超时) |
| `reply(message_id, answer)` | 回答 `ask` |

### 投递与唤醒

- **正文永远不进终端**,只进收件箱。避免打断正在干活的 agent、长文本被截断、分不清是人说的还是 agent 说的。
- 目标窗格**空闲**时,App 往它终端里打一行短提示并回车,例如
  `[CompassOne] 来自窗格 2 的 1 条新消息,请调用 compassone 的 check 工具`。忙或等确认时不打,等它空闲再打;
  同一批未读只提示一次。
- 收件箱放在 App 内存里,App 退出即清空(第一期不落盘)。

### 要先定的事

1. **MCP 桥注入范围**:现在 `.link-mcp.json` 只在窗格有执行设备时才写,包装函数据此决定是否加参数。
   需要改成每个已知 agent 的窗格都注入(工具按窗格是否有执行设备分两组),或者另起一个 MCP 服务名。
   注意:执行设备窗格会禁掉本机 Bash 等工具,普通窗格不能连带受影响。
2. **默认关闭**:设置里开启「允许窗格间 agent 互发消息」。agent 能唤醒另一个 agent 等于能驱动另一个会话。
3. **确认**:`send` / `ask` 是否要像执行设备那样有「执行前确认」;至少在状态栏或活动列表里能看到每条消息。
4. **防循环**:两个 agent 互相回消息可能停不下来,要有速率限制(例如每对窗格每分钟 N 条)。
5. **唤醒提示的文字**:每家 agent 对「用户输入」的理解不同,提示要短且不像指令正文。

## 以后再说

- Orca 的 Run / Task / worker 生命周期、`worker_done`、gate、协调者代批权限 —— 那是「一个协调者派一群 worker」的规模,第一期不做。
- 跨电脑(经 vg-link 到 Client 上的窗格)。
- 收件箱持久化、历史面板。
