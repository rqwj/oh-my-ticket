# CM4 后续调查：首次提交前的会话引用

2026-11-17，`codex-cli 0.169.0`。本记录随 U17 完成文档归档（实现提交 `1ecd262`）。本次调查继续用户授权的 U16 隔离验证，仅修改文档和临时探针，不改产品代码。

**结论：已经找到并实测可行的结构化观测渠道。** 原生 Codex TUI 连接每个 exec 专属的 app-server，通过其请求/响应可在首次提交前识别新会话、`/new` 和 `/resume`。但这不是给原 `--no-daemon` 启动方式追加一个 hook 就能实现：U17/U18 需先纳入独立 server 的监督、通信鉴权及退出语义，再做产品集成。CM4 从“没有可信观测方案”推进为“候选协议路线已验证，集成契约待收口”，不宣称 OMT 恢复功能已通过。

本记录补充[第一轮 U16 结果](2026-11-17-codex-master-u16-validation.md)，不覆盖或抹去其失败证据。CM6 状态不变。

## 方法与证据

沿用 `/tmp/omt-u16-20261117-85__y2ge` 的隔离 home、含空格工作区与无副作用 `probe_ping` MCP。新探针及证据放在 `cm4-followup/`。用户的默认 Codex home、OMT home 和凭据均未改动；没有复制登录凭据。

官方支持原生 TUI 的 `--remote` 接入和 app-server 的结构化 thread 接口；本轮检查安装版本的 help 后，实际运行 CLI 验证，未用 API 文档代替 TUI 行为。[官方 app-server 协议及 TUI 连接说明](https://learn.chatgpt.com/docs/app-server)

探针 `remote_probe.py` 启动专用 app-server 和原生 TUI，在二者之间透明转发 WebSocket 流量。记录白名单仅包含方法名、请求 ID、thread ID、参数键名、`ephemeral` 布尔值、错误码、时间及 PID；不落盘原始协议消息、HTTP 鉴权头、提示词参数或环境值。TUI 的权限确认完全由原生界面处理，代理不代答、不改写。

最初使用私有 Unix socket，随后单独验证鉴权。最终可用的鉴权探针使用**仅监听 127.0.0.1 的 WebSocket + capability-token**；令牌只进入临时 0600 文件和子进程环境，argv 只传文件路径/环境键名。所有临时令牌、监听端点和记录的进程均已清理。脚本用于调查，不是可直接移植的生产 WebSocket 实现。

## 1. 当前引用可以在提交前得到

| 场景 | 结构化证据 | 结果 |
|---|---|---|
| 新建空会话，hook 不授信、不提交 | `thread/start` 响应返回 `01a1e7c7-55f3-7cb2-a4f7-c1c1d5f8a07e`；无 `turn/start` | 不依赖 hook，也不依赖模型请求 |
| 同一 TUI `/new`，仍不提交 | 第二次 `thread/start` 返回 `01a1e7c7-906f-7980-9b6f-13ab2249a9e3` | 当前引用立即变化 |
| 真实 A 首跑 | 返回 `01a1e7c8-9851-70b0-9beb-12e44a03ec60`，约 27 秒后才收到首次 `turn/start` | 可区分创建与首次用户提交 |
| 同 cwd、同 home 的真实 B 同时运行 | 返回 `01a1e7c8-aeb7-73d0-8f06-23bc78d54034` | 不同 server/连接上的引用独立 |
| B `/new` 后无输入 | 返回 `01a1e7ca-9ebd-73c0-87d0-a018e54ddda6` | 不会继续把旧 B 当作当前引用 |
| B 在原生 `/resume` picker 选择旧 B | `thread/resume` 返回原 B ID；没有提交新消息 | 已存会话的切换也可观察 |

证据：`structural-a.jsonl`、`live-remote-a.jsonl`、`live-remote-b.jsonl`。ID 全部来自协议响应，不来自终端退出提示或文件排序。

**不能只订阅所有 `thread/started` 并保存最后一个 ID。** 实测原生 TUI 也发起 `ephemeral=true` 的辅助 `thread/start` 请求；本轮这些请求返回 `-32600`，但不能依赖其永远失败。启动和恢复也会预读其他会话的 `thread/read` / `thread/list`，预读不是选中。

实现应按连接及请求 ID 关联 `thread/start` / `thread/resume` / 已支持的切换操作与成功响应，排除 ephemeral 辅助 thread。失败响应不得覆盖当前引用；异步通知只能作为一致性检查。`thread/fork`、原生 agent command center 的所有切换路径、并发响应乱序和断线重试尚未逐一验收，需在接入时补齐或显式拒绝未覆盖路径，不能扩大本次结论。

## 2. 有引用不等于已持久化、可恢复

将上述纯空会话的 TUI 和 app-server 退出，再用捕获的确切 ID 恢复：

```text
thread/read -> error.code = -32600
TUI: No saved session found with ID ...
TUI exit code = 1
```

没有退回旧会话，也没有隐式新建。证据：`empty-resume.jsonl`。早期探针 wrapper 没有传播子 TUI 退出码，外层命令显示 0；记录中的 TUI 退出码是 1。随后修正了临时 wrapper 的退出码传播，不将外层 0 当作恢复成功。

因此设计需区分**当前选中的引用**与**已确认可持久恢复的引用/状态**：

- `/new` 成功后，即使没有消息，也必须更新当前引用，并撤销沿用旧会话的恢复假设。
- 不能仅凭 `thread/start` 成功或拿到 UUID 就标记“可恢复”。恢复前以真实 API 结果校验；空会话未保存时，显示明确原因。
- 不通过发送假消息、自动开一轮模型请求来强迫持久化，这会违反“不自动提交”。
- 用户显式新建另一个会话、或选择历史会话是另一项操作；失败时不自动替用户完成。

这与现有“缺失/失效引用必须失败可见、不隐式恢复其他会话”的要求一致。若产品未来要求空会话在 server 退出后也原样恢复，需另行提出能力要求；本轮没有验证到此能力。

## 3. 非空会话连续两次恢复通过

A 在原生 TUI 中记住 `REMOTE-ALPHA-157`，B 记住 `REMOTE-BETA-268`。A 正常退出后，专用 app-server 也停止；分别重新创建 server/TUI 两次，均使用从协议捕获的 A ID。

| 启动 | `thread/resume` 响应 | 实际回答 | TUI 退出 |
|---|---|---|---:|
| 恢复 1 | 与 A 首跑 ID 相同，`ephemeral=false` | `REMOTE-ALPHA-157`，`h_u16_probe` | 0 |
| 恢复 2 | 与 A 首跑 ID 相同，`ephemeral=false` | `REMOTE-ALPHA-157`，`h_u16_probe` | 0 |

B 仍在独立连接中运行，A 未读到 B 口令。证据：`remote-resume-1.jsonl`、`remote-resume-2.jsonl`、`live-conversations.json`（仅本轮 user/assistant 文本）。本轮真实对话、双会话和恢复走 Unix socket；后面的已鉴权 WebSocket 探针验证的是连接与零消息 thread 创建，尚未在这一最终组合上重复全部真实对话矩阵。

MCP 的实际父进程变为 app-server：A 的 MCP PID 76718 / PPID 76596；B 为 77026 / 77009。两者仍收到显式传递的 OMT 环境键。恢复 1 中原生 `mcpServer/elicitation/request` 显示审批，选择 Allow 后服务端收到一次 `tools/call` 并返回 `U16_MCP_OK`。A 首轮另一次工具尝试通过 Esc 取消，没有执行服务端调用。

这里只验证候选进程结构和 MCP 可用性，**没有真实 OMT shim/actor 认证**。将来 TUI 与 app-server 必须归同一个受监督 exec，并通过现有最近 shim 祖先规则；不能按旧假设硬编码“MCP 的父进程必须是 TUI”。

## 4. 本地 socket 不是充分的身份隔离

专用 Unix socket 即使处于 0700 目录、文件模式 0600，仍允许同一 OS 用户的另一个客户端初始化并调用只读 `thread/loaded/list`。探针只读取得 loaded 数量 2，没有发送工具调用。证据：`ipc-boundary.json`。

进一步验证结果：

| 组合 | 结果 | 判定 |
|---|---|---|
| TUI `--remote unix://... --remote-auth-token-env ...` | TUI 退出 1，提示该参数仅支持 wss 或 loopback ws | 不能把 token 参数直接套在 Unix TUI 路径 |
| app-server 监听 Unix socket，同时设置 `--ws-auth capability-token`；前端转发 loopback ws | 无 token、错误 token 均得到 HTTP 101 | 此版本此组合没有在握手层执行预期鉴权；拒绝作为选定安全方案 |
| app-server 本身监听 loopback ws，设置 capability-token；TUI 经 loopback ws 连接 | 有效 token 可创建非 ephemeral thread；代理和后端对缺失/错误 token 均返回 HTTP 401 | 本轮验证可用的鉴权组合 |

证据：`secure-a.jsonl`、`secure-b.jsonl`、`secure-auth-check.json`、`secure-c.jsonl`、`secure-ws-auth-check.json`。成功探针只记录环境键名 `U16_REMOTE_TOKEN`，不保留令牌值。它证明连接鉴权行为，不证明已经满足全部产品威胁模型；凭据的最小继承、每 exec 独立/轮换、旧进程和其他 exec 拒绝仍需集成测试。

## 推荐的集成方向与剩余门禁

建议选择 **每 exec 专属 app-server + 原生 TUI + 受控协议转发/观测**，由执行面监督，不引入共享后台 daemon，不重写终端 UI：

```text
omt exec-shim
  └─ Codex 主控 supervisor（执行面）
      ├─ 专属 app-server（仅 loopback，按 exec 鉴权）
      │   └─ omt MCP（保留 actor / 最近 shim 祖先校验）
      └─ 原生 Codex TUI（PTY，连接受控协议入口）
```

这是一项有实测依据的设计建议，尚未作为产品代码交付。U17/U18 的实施计划需要补入以下内容后再将 CM4 标为完整定案：

1. **执行面归属与生命周期**：专属 server 的启动失败、TUI 断开、显式退出、取消、崩溃、超时、重启与清理；持久化的进程身份必须由服务端验证。原生 remote TUI `/quit` 只表示断开，server 中任务可能继续，本轮 wrapper 为收尾主动终止 server，这个测试策略不能直接作为生产行为。
2. **连接边界**：仅 loopback、每 exec 独立凭据，禁止令牌值进入 argv、agent/event/log；前后两个入口都必须执行鉴权，不能留绕过代理的未保护后端。实际 shim/actor 和跨 exec 拒绝测试仍按 U17/U19 完成。
3. **引用更新状态机**：区分当前引用、持久恢复能力、选择请求处理中/失败状态；排除 ephemeral 和预读；失败不回落“最新”或旧会话。对未验证的原生命令切换路径补测，并处理请求关联和断线重试。
4. **完整组合复核**：在最终已鉴权的启动拓扑下重跑 CM1–CM5，不能混用直启、Unix socket 和鉴权 WebSocket 三组证据宣称同一组合全部通过；最终仍需 U19 的实际 OMT 主控验收。

`omt-daemon` 不得因此链接 `omt-exec`；supervisor、传输观测和状态归执行面。现有 U17 的能力闸门工作可继续，但其原生单进程直启方案不能被当成完整 CM4 方案；启动拓扑应先与本建议一起收口，避免 U18 再推翻启动实现。

## 检查与清理

对结构化日志验证：首次 turn 前已有主 thread 响应；空会话切换 ID 不同；两次恢复 ID 相同；ephemeral 辅助请求不能成为主引用；零消息恢复失败没有发起新 thread；鉴权拒绝结果与实际记录一致。产品代码未变，不新增产品单测或重跑全仓库构建。

所有记录的 wrapper/TUI/app-server/MCP PID 已不存在，临时 token 和 socket 文件已移除，见 `cleanup-process-check.txt`。保留脱敏探针日志和会话文本摘要，认证 home 仍仅在原隔离目录。
