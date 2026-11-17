# Codex 主 harness：U16 交互验证记录

日期：2026-11-17。状态：**第一轮隔离实测记录，U16 尚未全绿。后续 CM4 已找到并验证协议观测方案，见[后续调查](2026-11-17-codex-master-cm4-followup.md)；需将新启动拓扑、鉴权和生命周期纳入 U17/U18 后再完整定案。CM6 尚待桌面验收。** 本记录随 U17 完成文档归档（实现提交 `1ecd262`）；保留以下原始验证结论与边界。

本记录对应[主计划 U16](2026-10-25-0113-feat-desktop-embedded-terminal-plan.md#u16-codex-主控交互验证与契约定案)，不是 Codex 主控产品功能已交付的声明。用户明确授权本轮真实验证，并亲自在隔离 `CODEX_HOME` 登录；不沿用历史 headless C0 作为本轮通过证据。

## 环境与证据边界

- 仓库基线：`feat/desktop-terminal-phase-d`，HEAD `60f81c9`；保留此前未提交的计划调整、§146 评审及 C2 补充。本轮仅修改文档。
- 二进制：`/opt/homebrew/bin/codex`，`codex-cli 0.169.0`；真实 TUI 显示模型 `GPT-6.1-Sol`。结论只覆盖此版本，没有验证旧版或其他平台。
- 临时根目录：`/tmp/omt-u16-20261117-85__y2ge`。独立 `codex-home`、未登录的 `negative-home`、无真实模型服务的 `structural-home`、配置冲突专用 `conflict-home`；cwd 为 `workspace with spaces`。
- 真实会话使用 ChatGPT 登录；结构探针使用仅指向本机未监听端口的测试 provider。后者只证明 CLI 配置、MCP、会话加载或错误行为，不能证明模型可用。
- 不复制凭据，不读取认证文件内容，不修改用户默认 Codex 配置或 OMT home，不启动真实 OMT daemon、shim 或其他 harness。本轮 MCP 是仅提供 `probe_ping` 的无副作用 stdio 服务；runtime socket 是临时 Unix socket 回声探针。
- 下表中的 `evidence/...` 均相对于临时根目录。仓库保留本报告中的脱敏摘要；临时目录不是长期归档，认证目录及原始 Codex 会话文件不加入仓库。环境证据仅记录键名和匹配布尔值。

## 验证矩阵

| 项目 | 实测结果 | 判定与后续门禁 |
|---|---|---|
| CM1 启动与审批 | 原生 TUI 完成真实对话；一次 MCP Allow 成功，再次调用按 Esc 取消，服务端累计调用仍为 1；每轮回复后 TUI 保持运行 | 本轮范围通过；交互模式保留审批，不复用 worker 的无人值守参数 |
| CM2 上下文 | 首跑 `developer_instructions` 可读；恢复保留原上下文，但修改启动参数未刷新开发者指令；改由 `SessionStart.additionalContext` 后，新约定和原会话记忆同时可读 | 注入通道定案：首跑参数注入，恢复/切换以受信任 hook 补充；U17/U18 实现 hook 未授权、失败及缺失的可见状态 |
| CM3 MCP 与进程 | 可发现并调用 stdio 工具；默认不传 OMT 环境键，显式 `env_vars` 后可传；`--no-daemon` 下 MCP 的父进程是对应 CLI；临时 runtime socket 可达 | 外部契约通过；真实最近 shim 祖先、actor 和持久化身份仍由 U17/U19 验证 |
| CM4 会话引用 | 两个同 cwd、同 Codex home 的并发主控引用不同；A 连续两次精确恢复保留口令，hook 为同 ID / `source=resume`；B `/new` 后提交得到新 ID | **本轮部分通过**：hook 延迟至首次提交；[后续协议探针](2026-11-17-codex-master-cm4-followup.md)补上了提交前观测，但需要新的执行面集成契约，不能沿用本轮单进程直启方案宣称全部通过 |
| CM5 失败与配置 | 未登录状态明确；失效 ID、required MCP 缺失、同名 URL/stdio 冲突均可读失败；带空格 cwd 中真实对话、MCP、恢复成功 | 本轮列举场景通过；同名异类型 MCP 配置作为显式不兼容错误，不宣称透明兼容 |
| CM6 终端交互 | 中文字节输入、bracketed paste、Shift+Enter 换行、Ctrl+C 清除草稿、Esc 拒绝工具成功；工单文本粘贴未自动提交 | **部分通过**：没有真实 IME、桌面拖入、剪贴板、resize/重绘或 xterm 验收；U19 前补齐 |

## 已选定的启动与上下文契约

首跑与恢复都使用原生交互 CLI。探针采用如下参数形状；这是 argv 的示意，不是可直接复制执行的 shell 命令：

```text
codex --no-daemon --strict-config
  -c developer_instructions=<TOML string>
  -c mcp_servers.omt-exec.command=<TOML string>
  -c mcp_servers.omt-exec.args=<TOML string array>
  -c mcp_servers.omt-exec.required=true
  -c mcp_servers.omt-exec.env_vars=["OMT_MASTER_EXEC","OMT_RUNTIME_DIR"]
  -c hooks.SessionStart=<validated hook array>
  [resume <exact session_id>]
```

`-c` 的每个赋值作为一个独立 argv 元素传入，字符串/数组正确编码，不拼接 shell 字符串。不追加任务 prompt，不使用 `exec`、`--last`、审批绕过或 hook trust 绕过。`--no-daemon` 的目的是保持本次 CLI 的进程归属；默认共享 daemon 模式本轮未做实测，不能假定它满足最近 shim 祖先校验。[CLI 官方参考](https://learn.chatgpt.com/docs/developer-commands?surface=cli)

首跑 A 明确提交后回答：

```text
homeId：h_u16_probe；上下文标记：U16_CONTEXT_731；ticket 引用格式：ID plus title
```

第一次恢复仍回答 `ALPHA-731 / h_u16_probe / U16_CONTEXT_731`。第二次恢复在 argv 中追加完整的派发/查询/停止说明，模型却回答“工具名：当前上下文未提供”；对应会话记录中的 developer 消息也没有新增的 `exec__start` 内容。**不能把恢复保留原指令当成每次启动参数重新注入成功。**

补测时，已受信任的探针 hook 返回：

```json
{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"<本次工作区及 OMT 工具约定>"}}
```

恢复后的回答同时包含新标记 `U16_HOOK_964`、`exec__start`（homeId/nodeId）、`exec__list` / `exec__status`、`exec__stop`（validated execId）、`POLICY_DENIED` 时提示在桌面派发策略启用，以及原口令 `ALPHA-731`。新建 C 同样读到完整约定。这里验证的是约定传递，没有调用生产 OMT 工具。[SessionStart 官方输出契约](https://learn.chatgpt.com/docs/hooks#sessionstart)

首次使用 hook 时出现原生信任提示，本轮仅信任自建探针。产品实现需保留这个交互，不静默改全局 trust 配置；缺少可信 hook 回传时不能伪造 session ref。探针后来为补测上下文修改了自己的 hook 脚本；临时目录同时保留原 `session_hook.record-only.py`，两阶段不要混读。

证据：`live-a.case.json`、`live-a-full.case.json`、`live-c.case.json`、`session_hook.py`、`evidence/live-conversations.json`（仅提取本轮 user/assistant 文本）、`evidence/live-terminal-partial.json`（局部终端输出，不是完整录像）。

## MCP、环境和进程

只在父进程设置环境不足以传给 MCP：默认探针记录的 OMT 环境键列表为空；显式配置 `env_vars` 后记录 `OMT_MASTER_EXEC`、`OMT_RUNTIME_DIR`，受控身份标记匹配为 true。生产实现必须显式传递需要的键，不能将这两个键的实际值写入日志或事件。[MCP 配置参考](https://learn.chatgpt.com/docs/extend/mcp?surface=cli)

真实会话的进程摘要如下。PID 仅是本轮观察值，不是产品授权依据：

| 会话 | CLI PID | MCP PID / PPID | hook PPID |
|---|---:|---|---:|
| A 首跑 | 65387 | 65450 / 65387 | 65387 |
| B 同时运行 | 67283 | 67300 / 67283 | 67283 |
| A 恢复 1 | 67856 | 67866 / 67856 | 67856 |
| A 恢复 2 | 68728 | 68740 / 68728 | 68728 |

独立 `runtime-probe` 从 MCP 连接临时 Unix socket，客户端 `reachable=true`、服务端 `accepted_probe=true`；退出码 0。实际 `omt mcp --actor master:<execId>` 及最近 shim 祖先校验不在本轮链路内，不能据此开放任意外部 MCP 权限。

MCP Allow 后返回 `U16_MCP_OK`。再次请求按 Esc 后，TUI 显示 `user cancelled MCP tool call`，模型表示停止；`tools/call` 总数保持 1。没有选择“本 session 总是允许”或“Always allow”。

证据：`evidence/mcp.jsonl`、`evidence/hooks.jsonl`、`evidence/cm3-runtime-socket.json`、`evidence/runtime-socket.json`。

## 会话引用与尚未闭合的边界

引用来源是 hook stdin 中的结构化 `session_id`，不是终端显示或按 cwd 查找“最近会话”。本轮真实记录：

| 事件 | session_id | source | hook 的父进程 |
|---|---|---|---:|
| A 首次提交 | `01a1e7a5-4fa6-7a90-8c0f-19c3d8d93020` | startup | 65387 |
| B 首次提交 | `01a1e7aa-9949-76e3-b9cc-3b4c928a77c0` | startup | 67283 |
| A 第一次恢复提交 | 与 A 首跑相同 | resume | 67856 |
| A 第二次恢复提交 | 与 A 首跑相同 | resume | 68728 |
| B `/new` 后提交 | `01a1e7ac-bcd5-7952-8df5-fbb438b0f0ef` | startup | 67283 |

A 两次恢复均回忆 `ALPHA-731`，没有串到 B 的 `BETA-842`；B 新会话回答 `GAMMA-953`。观察到 `/new` 后的 source 是 `startup`，不能仅匹配 `clear`。A 的首跑和两次恢复均经 `/quit` 正常退出 0；补测 hook 上下文的第三次恢复也正常退出。

但 `SessionStart` 并非 TUI 一启动就回传。本轮 C 完成一轮后执行 `/new`、不提交新消息、再退出：hook 行数始终是 9；终端退出时显示另一个 session ID，但这里不将屏幕文字当作可信输入。**仅保存最后一个 hook ID 会留下旧引用，不能据此宣称覆盖“切换后恢复当前会话”。**

因此第一轮仍要求 U18 前补充可信的空会话/切换观测方案，或经明确产品决策限定恢复语义并同步需求；本轮不擅自将其改成“恢复最近已提交会话”。[同日后续调查](2026-11-17-codex-master-cm4-followup.md)已验证 app-server 协议可在提交前回传，但空会话在 server 退出后仍不可恢复，必须区分当前引用与可恢复状态。缺失、歧义、失效的引用必须失败可见，禁止按最新文件或终端文本兜底。U18 实现中还要将回传与服务端验证的活 exec/最近 shim 绑定，拒绝另一 exec 或旧进程的更新；本轮父子关系观察不替代该授权测试。

证据：`evidence/hooks.jsonl`、`evidence/live-conversations.json`、`evidence/cm4-empty-new.json`。同目录的 `cm4-resume-1/2.json` 是较早的**结构探针**，不能冒充上述真实模型恢复证据。

## 错误、配置与输入

| 场景 | 实际结果 | 产品处理边界 |
|---|---|---|
| 未登录的隔离 home | `Not logged in`，状态命令退出 1；交互入口显示登录引导 | TUI 进程存在不代表主控已就绪；本轮随后由用户登录专用 home |
| 用户登录后的同一 home | `Logged in using ChatGPT`，状态命令退出 0，随后真实对话成功 | 最新状态保存在 `login-authenticated.txt`；早期 `login-confirmed.txt` 仍是失败记录，不能按文件名判断 |
| `resume` 一个不存在的 UUID | `No saved session found with ID ...`，退出 1 | 不隐式新建或切换到其他会话 |
| required MCP 的 command 不存在 | `required MCP servers failed to initialize` / os error 2，退出 1 | 配置/启动失败必须显示，不把 PTY 创建当成功 |
| 用户同名 `omt-exec` 为 URL 类型，注入 stdio 字段 | `url is not supported for stdio`，退出 1 | 本轮选定显式报错；未验证自动改名或整表覆盖方案，不改用户配置 |
| cwd 含空格 | 新建、上下文、MCP、恢复均成功 | argv 编码仍需在 U17 中以真实 sidecar 路径和测试覆盖 |

错误证据：`evidence/cm5-*.json`、同名 `.terminal.txt`、`evidence/login-authenticated.txt`。没有测试认证过期、网络中断或 MCP 启动后崩溃，不扩张本轮结论。

CM6 输入采用真实 CLI 的 PTY 字节注入：中文正常显示/回答；bracketed paste 的工单 ID、中文标题及换行停留在 composer；发送 Shift+Enter 序列后不提交；Ctrl+C 清空草稿；Esc 可取消 MCP 授权。C 的已有提交轮次为 1，粘贴、Shift+Enter、Ctrl+C 后仍为 1，见 `evidence/cm6-paste-observation.json`。

这没有经过中文输入法 composition、操作系统剪贴板、桌面 ticket 拖入或 xterm resize。不能据此判定只需改 `terminalKeymap.ts` 或终端无需适配。CM6 留待 U17 接入后、U19 收口前在真实桌面验证。

## 清理与后续执行

早期自动 PTY 驱动将斜杠命令和回车一起发送时，部分输入未被当作命令执行，导致两个结构探针超时；其退出字段为 null，不能算正常退出通过。后续真实探针将命令与回车分开发送，均正常退出。沙箱内 Unix socket bind 被环境拒绝后，使用获授权的沙箱外探针完成验证，不将沙箱限制记成产品缺陷。

最终按本轮记录的 PID 检查，没有遗留 CLI、hook 或 MCP 进程；临时 socket 已移除。保留隔离目录供复核，未把认证文件或运行时状态复制到仓库。证据：`evidence/cleanup-process-check.txt`。

下一步可以进入 **U17**：能力闸门、Codex 交互描述符、正确编码的 ConfigArgs、显式环境传递、保留审批、required MCP 失败可见，以及上下文 hook 的产品接入。生产环境中的配置兼容、hook 信任提示、进程身份校验和清理仍须实现及测试。

**U18 暂不定案**：第一轮的空会话观测缺口已有[后续协议方案](2026-11-17-codex-master-cm4-followup.md)，下一步收口每 exec 专属 app-server 的监督、鉴权、引用状态机及完整组合复核；不能因两次恢复成功就忽略这些边界。**U19 暂不验收通过**：还需真实 OMT 跨 harness 派发/查询/停止、重连与父子关系，以及完整 CM6。Codex worker / takeover 未因此开放，§146 的既有问题状态不变。

本轮没有产品代码变更，按 U16 约定不新增产品单测、不重跑全仓库构建；只检查文档差异和证据一致性。
