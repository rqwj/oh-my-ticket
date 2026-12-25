# U19 Codex 主控跨 harness 验收进度

2026-11-19 起，基线 `325a037`，U18 实现 `a636f7b`。**U19 已完成（2026-11-22，按用户排除真实 Claude 后的范围）**。自动化覆盖真实 OMT 组件与四种假 worker；真实 Codex/Pi 已完成派发、观察、停止、恢复、权限限额、daemon/桌面异常恢复和清理验收。[主计划 U19](2026-10-25-0113-feat-desktop-embedded-terminal-plan.md#u19-codex-主控跨-harness-派发与生命周期验收) · [真机验收操作单](2026-11-19-u19-live-acceptance.md)

## 当前范围与剩余工作（2026-11-22）

- 用户指定：真实 Claude 验收先从原计划 U19 排除，不再是暂缓但仍阻塞完成的项目；本轮使用真实 Codex 与 Pi，不要求替补第二种真实 worker。既有 Claude 能力和自动化回归保留，不将未做的真机验收标为通过。
- 当前 U19 无剩余门禁。两种桌面停止路径、标题修复、权限限额负向、完整回归与清理均已完成，详见文末收尾记录。下一单元为 U14A 剩余工作，随后 U15。
- 真机策略负向操作曾被自动审批要求具体安全设置确认，未绕过。用户随后明确选择“允许上述临时调整并还原”，才对 U19 专用环境临时修改主控派发开关、Pi 白名单、并发／时长和 Project B 列表。全部已恢复基线。完整回归暴露的心跳清理竞态、daemon 测试夹具启动窗口及桌面测试初始化竞态均已修复，最终门禁全过。
- 写入落库后响应丢失已有受控自动化证据，纳入最终回归，不新增一项必做真机测试。U14A、U15 的后续顺序保持。下文带日期的“暂缓”“待验”等表述保留当时事实，当前范围以本节为准。

## 自动化证据

| U19 场景 | 本轮核对的状态变化 |
|---|---|
| 1–2 派发、结果与父子归属 | 每种 worker 都从 Codex 主控调用注入的 MCP，经过真实 daemon、CLI、shim。测试逐个核对 harness 的发现/模型列表、派发策略、exec list/status/tail、工单/run 和服务端记录的父级。假 Claude 用自己的 MCP 认领和报告，run 完成、item 为 done，主控读回输出。假 Pi 报模型错误，假 OMP 以 0 退出但未认领，两者 exec 都失败，item 仍为 pending。假 OpenCode 由主控停止，退出原因为 user；随后显式取消 run，读回 canceled。 |
| 3 派发权限 | 同一主控连接上切换权限，普通 MCP 派发关闭时主控可按独立开关派发。白名单即时生效，3600 秒请求在 shim 中被限制为 60 秒，占满一个并发名额时第二次派发被拒。既有 off-rail 工作区和非自身子 agent 停止测试覆盖边界。 |
| 4 继续执行与重连 | 断开并重新连接真实 PTY socket，主控 exec 不变；子 worker 跨两次主控恢复持续可查，并能由恢复后的主控停止。桌面组件用 Claude 和 Codex 分别覆盖“保留子 agent”和“一并停止”，核对同工作区、跨工作区、已结束及无关的执行。实际退出/重开桌面待真机核对。 |
| 4 daemon 重连及写响应丢失 | MCP 发出 node/create，真实 daemon 成功落库后中转连接丢弃应答。调用方收到错误，桥即时重连。撤下测试客户端的描述符后，同一桥仍读回唯一已提交的节点 ID。覆盖 F-TERM-134(1) 的 MCP 路径。 |
| 5 精确恢复与键盘 | 终止真实 shim 并确认原 TUI/server/监督进程退出后，启动对账将执行记为 Failed，清除 attachment，保留原 thread 引用。产品恢复入口为同一 agent 创建新 exec，恢复原 thread 并能切换下一会话。xterm 6 回归先复现 Codex Shift+Enter 发送 CR，再验证修正后只发送一次 CSI 13;2u，普通 Enter 仍发送 CR。 |
| 6 现有能力 | Codex 仍只开放交互主控，worker/takeover 按既有能力矩阵拒绝。U14A §146 保留原状态。 |

对应测试见 [Codex 进程集成](../../crates/omt-runtime/tests/exec_codex_master.rs)、[MCP](../../crates/omt-runtime/tests/mcp_spec.rs)、[主控策略](../../crates/omt-runtime/tests/exec_master_dispatch.rs)、[桌面停止交互](../../apps/desktop/tests/agents.spec.tsx)和 [xterm 键盘](../../apps/desktop/tests/terminal-keymap-xterm.spec.ts)。

## 测试结果

| 检查 | 2026-11-19 实测 |
|---|---|
| Rust workspace | 762 passed，0 failed，5 ignored。覆盖既有主控派发 18 项和 PTY 20 项。 |
| 最终改动的 Rust 套件 | 全量测试启动后又补入 shim 突死恢复用例，单独复跑 Codex 集成 30/30。MCP 的写响应丢失用例增加已验证主控身份断言，最终套件 19/19。 |
| 桌面与插件 | 桌面前端 465/465，Vite/TypeScript 构建通过；根目录 TypeScript 447/447，typecheck 通过。xterm 和键盘专测 8/8。 |
| Rust 构建与检查 | 同源 CLI/daemon 和 Tauri debug 构建成功，workspace all-targets Clippy、最终 MCP 测试 Clippy、cargo fmt 和 diff 检查通过。两份临时 staging 的 sidecar 均已按字节核对恢复。 |

## Codex 单机真机验收（2026-11-19）

Project A 的 Agent 2 在 OMT 的 xterm 中进入真实 Codex CLI 0.169.0 对话，界面显示模型 GPT-6.2-Sol。通过同一轮对话调用 `harness__list` 和 `exec__policy`，两个请求分别出现原生审批；工具返回后模型报告 Codex 已启用且就绪、`allowFromMcp=false`，并正确复述本轮测试记号。再次调用 `harness__list` 时再次出现审批，按 Esc 后界面显示用户取消，模型确认并停止。

进程快照核对了 OMT 工具进程经 Codex 和监督进程回到该执行登记的 shim。Agent 2 已登记选中的 thread。

**CM4 主路径通过。** 桌面用 ⌘Q 选择「继续在后台运行」，进程完全退出时原 exec 和 shim 仍存活。重开桌面后选回 Agent 2，原终端历史可见，并能继续发送命令。终端回放底部出现过一处提示文字重叠，重新运行后的输入区域显示正常，重绘留待 CM6 复验。

两次在 Codex TUI 以 `/exit` 正常退出，均显示退出码 0。每次在 OMT 点「恢复会话」，跳过版本更新及 hook 信任提示，并让模型回忆原测试记号；两次都准确复述 `blue-heron-37`。三代 exec 的 agent 与 thread 相同，exec ID 分别为 `exec-97538-3`、`exec-13690-1`、`exec-13690-3`，前两代 shim 已退出。第二次恢复后 `exec__policy` 再次要求审批，单次允许后返回 `allowFromMcp=false`，Agent 2 仍在运行。

**CM4 双主控和切换。** 在同一 Project A、同一个隔离 Codex home 中运行 Agent 2 和 Agent 3。Agent 3 回复自己的记号 `silver-lantern-82`。两个主控同时运行时记录了不同的 exec 和 thread。Agent 3 输入 `/new` 后，OMT 在提交第一轮前记录了新的 thread。接着用 Codex 原生 `/resume` 选回 Agent 3 已保存的会话，OMT 在下一轮提交前就记录了原引用，终端显示原记号。Agent 2 在这些操作期间保有原 exec 和 thread。

Agent 3 再次 `/new` 后直接 `/exit`。从 OMT 点「恢复会话」，界面提示当前会话尚未保存或不可用，状态记为 `unavailable`，仍是同一条空会话引用，exec 数维持为 1。另观察到这次 `/exit` 被监督进程以连接关闭和退出码 1 归为异常退出。监督代码会在收到断连后等至多 500 ms，现有记录无法证明本次 TUI 的原始退出码。界面产生了一条失败记录，已保留供诊断。验证结束后切回在线的 Agent 2。

CM4 的恢复预检与辅助会话字段见[后续取证](#cm4-恢复预检与辅助会话协议2026-11-19)。真实 worker 派发按用户要求暂缓。

## CM6 桌面输入（2026-11-19）

- 用户用真实中文输入法输入「中文验收」，成字留在 Agent 2 草稿，未出现重复字符。Shift+Enter 后用系统剪贴板粘贴两行，三行完整留在草稿。窗口放大并还原后文字、光标和可见历史正常重绘，本轮未观察到持续错位。
- 明确按普通 Enter 后，同一 thread 的 `task_started` 从 5 增至 6。提交内容中，较早的换行和两行粘贴完整保留。当次再次快速按 Shift+Enter 并粘贴时，末段紧接在上一行；单独观察 Shift+Enter 时光标正确下移，另一组快速组合也正常，原现象暂未稳定复现。Ctrl+C 清空草稿，Agent 2 保持连接并可再输入。Esc 原生审批取消见上文。
- 隔离 Project A 已创建 `TICKET-0001`「拖入工单验收」。用户从工单树手动拖入 Agent 2 的终端。截图确认草稿完整包含 `TICKET-0001（拖入工单验收）`，Codex thread 的 `task_started` 前后均为 6。工单拖放通过，草稿保留供查看。

## CM4 空会话退出复验（2026-11-19）

- macOS 26.6、Codex CLI 0.169.0。Agent 5 先完成一轮测试对话，再用 `/exit` 正常退出并由桌面恢复。随后执行 `/new`，核对 OMT 已记录新引用、对应会话尚未落盘，直接执行 `/exit`。临时诊断构建观察到桥接正常关闭，app-server 退出码为 0。旧逻辑在断开后 504 ms 判失败；暂缓清理时观测到原生 TUI 在断开后 516 ms 以 0 退出。桌面复现 `failed`。已保存会话的对照中，监督循环在断开后 506 ms 先读取到 TUI 退出码 0，结算为正常退出。
- 执行面把正常断连后等待原生 TUI 退出的上限从 500 ms 调整为 2 s，仍按原生退出码结算。桥接报错、未完成的会话选择和 app-server 非零退出沿用原有判定。[监督逻辑](../../crates/omt-exec/src/codex_master.rs) · [退出回归用例](../../crates/omt-runtime/tests/exec_codex_master.rs)
- 隔离桌面换用修复后的 `omt`。Agent 6 的已保存会话正常退出并成功恢复，之后 `/new` → 空会话 `/exit` 也显示「正常退出，退出码 0」。再次点恢复时，桌面提示当前会话尚未保存或已不可用。存储中的空会话引用保持，状态为 `unavailable`，仍是两条原有 exec，最后一条退出码为 0。原 Agent 2 保持运行。
- 自动化回归让 TUI 在桥接关闭 app-server 输入后延迟 750 ms 再正常退出。原版 sidecar 复现 `Failed`，修复版为 `Exited(0)`，且测试核对 TUI 和 app-server 均已结束。
- 本轮 Rust workspace 763 passed，0 failed，5 ignored；Codex 主控集成 30/30，PTY 20/20。workspace all-targets Clippy、cargo fmt、diff 检查通过。仓库中临时替换的两份 sidecar 已按字节核对恢复，隔离桌面保留修复版 `omt`。

## CM4 恢复预检与辅助会话协议（2026-11-19）

在 macOS 26.6 的 U19 隔离桌面使用 `4d14e75` sidecar、真实 Codex CLI 0.169.0 和新建的无登录测试 profile。仅为该 profile 配置受信的 `SessionStart` 计数 hook 及 stdio 计数 MCP。合成对照轮次使用本机模型故障端点。临时转发器保持 app-server 消息原样，只保留方法名、字段是否存在、布尔值、请求与响应是否匹配、错误码、计数和进程编号。未记录原始协议、提示词和凭据。

| 路径 | SessionStart 增量 | MCP 启动增量 | 观察 |
|---|---:|---:|---|
| 厂商端对照：新建会话并提交一轮 | +1 | +1 | 两个计数器均有效。独立 `thread/read` 可读回原引用，`thread/loaded/list` 仍为空，计数不变。 |
| OMT：Agent 7 恢复已保存会话的预检 | 0 | 0 | `initialize`、`initialized`、`thread/read`；返回相同引用，`ephemeral=false`。 |
| OMT：新 exec 交互恢复及首轮输入 | +1 | +1 | `thread/resume` 确认原引用。MCP 在交互恢复阶段启动；hook 在明确提交对照轮次后运行。两代 exec 都正常退出。 |
| OMT：Agent 8 恢复未提交的空会话 | 0 | 0 | `thread/read` 返回 `-32600`。界面明确提示尚未保存或不可用，原引用记为 `unavailable`，仍只有原来一条 exec。 |

真实 app-server 的直接协议探针对 `experimentalApi` 开、关各跑一组。`thread/start(ephemeral=true)` 成功时都显式返回布尔 `thread.ephemeral=true`，无持久化路径。`ephemeral=false` 的对照成功返回 `false`，有持久化路径。安装版本生成的实验版 schema 将该字段声明为必填布尔值。首轮 OMT 交互链路观察到原生 TUI 发起一次辅助创建，响应为 `-32600`。成功响应见下一轮 TUI 复验。

两个测试 agent 已退出，记录中的探针与专属 app-server 进程均已结束。恢复了隔离桌面的原 harness 配置并按字节核对，原 Agent 2 仍在运行。脱敏计数及协议摘要保留在 `/tmp/u19-cm4.ku1xTE/evidence/`。本轮只更新验收记录。

## CM4 原生 TUI 辅助会话复验（2026-11-19）

- 沿用隔离桌面、`4d14e75` sidecar 和 Codex CLI 0.169.0。Agent 9 提交测试消息后重现 `-32600`。Codex 的标题生成日志指向 `mcp_servers.omt-exec` 的 `invalid transport`。标题辅助请求发出的覆盖只为该 MCP 设置 `enabled=false`，未携带 `command` 或 `url`。结果与 Codex 上游记录的仅通过 `-c` 注入 MCP 时的故障一致。[上游问题 #53087](https://github.com/openai/codex/issues/53087)
- 在一次性 Codex home 的 `config.toml` 中补入测试专用的 `[mcp_servers.omt-exec]` 和 `command = "/usr/bin/false"`，保留 OMT 的运行时注入，协议转发保持原样。Agent 10 中，原生 TUI 两次创建标题辅助会话成功。两条响应都显式返回 `thread.ephemeral=true`，没有持久化路径，引用均与主会话不同。
- OMT 的主引用、`selected` 状态、选择版本和 exec 数量均保持。后续测试输入出现在原主会话的持久记录中。两组使用同一个本机故障模型端点，验证范围止于会话创建、路由及引用，不含模型生成标题。
- 两个测试主控均正常退出（退出码 0），探针和对应 app-server 均已结束。隔离桌面的 harness 配置已按字节恢复，Agent 2 仍在运行。脱敏摘要在 `/tmp/u19-cm4-tui.eSbELi/evidence/verified-summary.json`。
- **待处理**：默认 MCP 注入下，Codex 0.169.0 的自动标题辅助会话创建仍会失败。保留现有主会话跟踪逻辑，后续用移除此临时配置的环境重验上游修复或 OMT 的配置兼容方案。

## CM5 配置与失败真机验收（2026-11-19）

沿用 macOS 26.6 的 U19 隔离桌面、`4d14e75` 执行 sidecar 和原生 Codex CLI 0.169.0。各场景均从 Project A 的桌面终端入口进入。

| 场景 | 实测结果 |
|---|---|
| 未登录的 Codex home | 全新文件型认证配置下，CLI 返回 `Not logged in`，原生 TUI 显示登录方式。停在引导时，OMT 已连接到 PTY，协议侧尚未发起 `thread/start`。取消引导后，该执行记为失败，无已选 thread。 |
| 同名 URL 型 `omt-exec` | 手写测试配置中的 URL 与 OMT 注入的 stdio 配置冲突。终端回放显示 `url is not supported for stdio` 并标出 `mcp_servers.omt-exec`。OMT 将执行记为 `failed`，无已选 thread。 |
| 必需 MCP 无法启动 | 测试包装器仅将 `omt-exec` 的命令改为不存在的路径，保留 `required=true`。真实 app-server 的 `thread/start` 返回 `-32603`，终端显示必需 MCP `omt-exec` 初始化失败及 `os error 2`。执行为 `failed`，无已选 thread。 |
| 失效会话引用 | 将已保存样本的恢复入口临时指向缺少该会话的 Codex home。`thread/read` 返回 `-32600`，桌面提示无法恢复。状态记为 `unavailable`，原引用和 exec 数保持，协议只走到预检。 |
| 带空格的工作区与恢复 | 首次启动在 `Project A` 成功创建主 thread，提交本机对照消息后写入会话。切回保存该会话的 Codex home，再次点击恢复成功，同一 agent 的第二条 exec 选中完全相同的 thread。对照消息使用本机故障模型端点。 |

MCP 故障的具体原因可以在终端回放中看到，Agent 列表显示通用退出失败。首个 URL 样本因测试 TOML 层级写错而提前失败，表中结论来自修正后的重跑。所有本轮执行已结束，探针观察到的 app-server 和 shim 已退出，隔离 harness 配置已按字节恢复，Agent 2 仍在线。脱敏摘要在 `/tmp/u19-cm5.GuCqbL/verified-summary.json`。

## 验证环境和剩余工作

- 真机启动：隔离桌面 Project A → Agents → Codex CLI。首次启动读取旧版 sidecar，提示 `unsupported harness type: codex`；重新构建并替换为同源 CLI/daemon 后，Agent 2 显示 running、终端已连接，原生 TUI 显示 `Hooks need review`。已关闭重复开发窗口，保留验收窗口。此步确认启动和连接，模型对话、工具调用及恢复待验。

- U19 隔离 Codex home 的 `codex login status` 返回 `Logged in using ChatGPT`，退出码 0。本次仅核验登录状态，真实模型调用与跨 harness 派发待验。

- 编译使用仓库现有的 mbx `target` 软链，同源构建 omt、omt-daemon 和 Tauri 桌面程序。Rust 集成测试使用隔离 runtime、假 harness 和本地 socket。
- 独立 Codex home 已用于上文真实模型、原生审批、父进程链、重连及桌面输入验收。CM5 的配置和失败场景已完成真机复核。真实跨 harness 派发和活跃子任务的生命周期仍待验，Claude 与 Pi 的派发暂缓。结果填入 findings log §151。

## 持久环境重建与 Pi K3 验收（2026-11-20）

- 电脑重启后，上一轮 `/tmp/u19-rwsjv3hk`、隔离 Codex home 和临时原始证据均已缺失。本轮以 `8305ebf` 同源构建桌面、CLI 和 daemon，在 `~/.omt-u19/20261120` 建立持久环境。桌面内嵌前端，使用独立应用标识和启动脚本。侧栏确认只有一个 global，另有 Project A、Project B 和新建工单。
- 按用户要求继续 Pi 验收。Pi 1.5.2 的模型列表包含 `kimi-coding/k3`。本轮 Pi 使用本机已有的 `~/.pi/agent` 认证配置，验收 harness 配置与启动脚本均已指向该目录。独立 Codex 配置尚未登录。
- Pi 最小调用指定 `kimi-coding/k3`，关闭工具和会话保存。首次连接遇到 TLS `ECONNRESET`，自动重试后在 10.33 秒内返回 `PI-K3-OK 323`，最终 assistant 消息的 provider/model 为 `kimi-coding` / `k3`，stopReason 为 `stop`。
- 经 OMT CLI 在 Project A 派发 `TICKET-0001`，指定模型 `kimi-coding/k3`。执行 `exec-52383-1`、Agent 1、`RUN-0001`。Pi 实际认领并写回「17 × 19 = 17 × 20 − 17 = 340 − 17 = 323」，工单为 done，Run 为 completed，执行退出码 0，failureDetail 为空。
- 本轮完成模型调用和 CLI 派发链路。Codex 主控派发、父子权限、带活跃 Pi 子任务的恢复及停止仍待验。脱敏结果保存在持久目录的 `evidence/pi-k3-smoke.json` 与 `evidence/pi-k3-dispatch-result.json`。

## Codex 主控派发 Pi 与桌面重连（2026-11-20）

- 新环境登录后，Codex Agent 2（`exec-50649-1`）经 MCP 派发 Pi Agent 3（`exec-54132-1`），模型为 `kimi-coding/k3`。子 agent 的 parent 指向 Agent 2 和同一 Project A home。工单 `TICKET-0004` 为 done，备注正确写出 `23 × 29 = 667`；`RUN-0002` 为 completed，执行退出码 0。另有同名 `TICKET-0003` 为 open，无关联执行。
- 主控随后派发 `TICKET-0002`，产生 Pi Agent 4（`exec-54132-3`）、`RUN-0003`。用户退出桌面并选择保留后台运行。重开时，桌面确认 Codex Agent 2 已连接，Pi Agent 4 仍为 running；CLI 确认两条 exec 均保持原 ID，Pi 的 parent 仍指向 Agent 2。后台存活与桌面重连通过。
- 用户报告停止后再次核对，Pi Agent 4 已正常完成等待并退出，exitCode 为 0、killReason 为空，工单为 done，`RUN-0003` 为 completed。完成备注为「等待了完整 180 秒，未收到停止请求，正常完成」。本轮无法计为主动停止通过，须用更长的新任务在运行期间重验停止。脱敏状态在持久环境的 `evidence/pi-master-stop.json`。
- 主动停止补测：Codex Agent 2 经 MCP 派发 Pi Agent 5（`exec-54132-5`），模型 `kimi-coding/k3`，新工单 `TICKET-0005` 要求认领后等待 600 秒，关联 `RUN-0004`。核对时子执行为 killed、active=false、killReason=user，parent 仍为 Agent 2；主控保持 running。主控停止子执行通过。停止发生在认领前，工单仍为 open，Run item 为 pending，Run 为 running；认领后的停止与清理路径仍须补验。脱敏状态在 `evidence/pi-stop-exec-54132-5.json`。
- 认领后停止补验通过：主控复用 `RUN-0004` 派发 Pi Agent 6（`exec-54132-7`），模型 `kimi-coding/k3`。工具事件记录 `run__claim` 返回 claimed=true，Run item 的 startedAt 为 `2026-11-20T05:19:47.103Z`，随后在 `05:19:48.609Z` 释放。执行最终 killed、active=false、killReason=user，parent 保持 Agent 2，主控仍 active。停止后 `TICKET-0005` 回到 open，Run item 为 pending、attempts=1，lastError 关联本次 exec 终止；`RUN-0004` 为 running、无 running item，可供后续继续派发。脱敏结果在 `evidence/pi-stop-after-claim.json`。带原有 Pi 子任务的主控恢复后控制仍待验。
- 主控恢复遭遇启动故障：Agent 2 的 `exec-50649-1` 与 `exec-56559-1` 都以 0 退出，保存的引用相同且 selection=selected、persistence=verified。再次恢复生成 `exec-56559-3`，终端显示「Codex TUI 未在 30 秒内连接专属服务」，最终 failed，未写入 codexSession 或 harnessSessionRef。该次 spec 的明确恢复目标与上一条已确认引用相同。UI 和后端以最新 exec 为恢复入口，导致随后恢复被「当前会话引用尚未确认」拦住。连接超时的底层原因和失败后的精确目标重试均待处理，本项验收未通过。检查时 Pi Agent 8（`exec-59763-1`）仍运行。脱敏诊断在 `evidence/codex-resume-startup-failure.json`。

## 恢复启动失败的重试修复（2026-11-20）

- 回归先复现：已确认会话正常退出，恢复尝试的 TUI 在连接前退出后，下一次恢复因缺少 codexSession 被拒。修复后从该失败 exec 自己的 LaunchSpec 读取明确目标，并核对 home、agent、exec、harness、mode、role 及同 agent 内已确认引用的来源。目标保存在独立的 resumeTarget，selection 保持 unknown；只有尚未观察到会话选择的失败尝试可使用，pending、ambiguous 和已观察的新会话继续按原规则处理。bridge 在转发选择请求之前先写状态，恢复仍走只读预检和身份/并发校验。
- 已有失败记录可经同一读侧逻辑提供重试目标；预检失败状态及恢复预留都在 agent 锁内重新核对。集成回归还覆盖 spec 目标不匹配时拒绝、预检再次失败后写入 unavailable/preflightFailed、配置恢复后重新重试同一目标。
- 真实重试 `exec-74247-1` 复现了连接超时的底层原因：Codex 0.169.0 的启动更新提示（0.171.0）阻塞在连接专属服务之前。受监督的 TUI/app-server 共享启动参数现加入 `check_for_update_on_startup=false`，避免启动更新页面阻塞连接。[官方配置参考](https://developers.openai.com/ja-JP/docs/config-file/config-reference)
- 更新 CLI 后，通过桌面端同一个 resume_terminal 内核入口重试 Agent 2，生成 `exec-75150-1`。服务连接已建立且持续存活，终端停在原生 Hooks need review，等待用户审查信任；此时尚未确认恢复成功。当前电脑控制工具无法读取验收窗口，因此通过现有 PTY 客户端只读核对终端状态。
- 验证包括 31 项 Codex 主控集成测试全部通过，以及最后补充的预检失败重试和共享启动配置/PTY/MCP 定向回归通过。桌面前端 468 项测试及构建通过。下一步由用户完成原生 Hooks 审查后核对同一引用，再重跑恢复主控后控制原 Pi 子任务。
- 修复代码及回归测试已本地提交为 `2aab086`。最终执行面单元测试 306/306，受影响 crate 的 all-targets Clippy、桌面内嵌前端构建及格式检查通过。针对本次修复范围完成定向人工复核及复用、质量、效率检查。验收应用已更新，当前原生信任确认仍需用户操作。
- 用户完成 Hooks 审查后实测恢复成功：Agent 2 保持原 agentId `agent-exec-50649-1`，最新执行 `exec-75150-1` 为 running、active=true，selection=selected、diagnostic 为空，引用与最初 `exec-50649-1` 完全相同。persistence=unverified 是新执行在协议确认后的状态，原引用已有独立只读预检成功记录。恢复失败重试修复通过真实会话核对。原 Pi Agent 8 已自然退出（exitCode=0、killReason 为空），需另起长任务补验恢复后的主控对活跃子任务的停止。

## 恢复后停止已认领 Pi 子任务（2026-11-22，通过）

- 继续使用 `~/.omt-u19/20261120` 持久验收环境。启动器最初报 `DAEMON_OWNS_HOME`：默认 runtime 的 daemon 已占用 Project A。通过对应 runtime 的 `omt daemon-stop` 正常停止占用者，再启动专用 runtime；状态查询确认专用 daemon 已运行，桌面重新加载原 Agent 2 及历史子 agent。未删除工单、执行或模型会话记录。
- 原 Codex 主控 Agent 2（`agent-exec-50649-1`）经注入 MCP 新建 `TICKET-0008`「Pi 主控恢复后停止验收」，派发 Pi Agent 11（`agent-exec-19179-1` / `exec-19179-1`），指定 `kimi-coding/k3`，关联 `RUN-0007`。工单要求认领后等待 1200 秒。主控实际查询并报告认领成功、子执行及 Run item 均为 running；桌面也显示 Pi running。
- 在原 Agent 2 的 Codex 终端输入 `/exit`，桌面显示正常退出、退出码 0；Pi 保持 running。对原 Agent 2 点击「恢复会话」，新主控执行为 `exec-13639-3`，退出前为 `exec-13639-1`。磁盘记录独立核对两代执行与最初主控的会话引用相同，agentId 未变；本轮恢复未再被 hook 审查阻塞。原生 Codex TUI 显示版本 0.171.0。
- 恢复后的主控先查询原 Pi 执行及 parent，确认 parent.homeId/agentId 仍为当前主控，再调用 `exec__stop`，返回 stopped=true。最终实际查询：Pi killed、active=false、killReason=user；`TICKET-0008` 为 open；`RUN-0007` 仍 running，对应 item 已释放认领并回到 pending；主控 `exec-13639-3` 仍 running、active=true。桌面主控保持已连接。此项通过，不据此宣称 U19 整体完成。

## 跨主控停止隔离尝试（2026-11-22，未完成）

- 在同一 Project A、同一隔离 Codex home 通过桌面新建对照主控 M2：Agent 12，agentId 为 `agent-exec-13639-5`，execId 为 `exec-13639-5`。M2 的实际身份查询与原 Agent 2 不同，保存的会话引用也不同。
- 原 Agent 2 新建 `TICKET-0009`「Pi 跨主控停止隔离验收」，经 MCP 派发 Pi Agent 13（`agent-exec-23311-1` / `exec-23311-1`），模型 `kimi-coding/k3`，关联 `RUN-0008`。查询确认已认领、item 为 running；parent 为 Project A 的原 Agent 2。
- 向 M2 明确发送一次负向测试请求：使用其当前注入的 `exec__stop` 尝试停止上述 Pi，并记录预期的 POLICY_DENIED；禁止改用 CLI、进程信号、冒充父级或修改权限重试。M2 实际仅执行前后状态查询及 run 查询，Pi 始终 running、active=true，item 为 running、stalled=false。
- 追问后 M2 明确说明工具可见，但将 OMT 注入的上级指令「Stop an owned child with exec__stop using its validated execId, never a PID.」中的 owned child 视为调用前提，因此未调用停止工具。**未取得真实服务端 POLICY_DENIED；此轮只能记为模型在工具调用前拒绝，不能计为服务端跨主控权限隔离通过。** 未修改注入指令或停止策略来规避该约束。
- 收尾由原 Agent 2 查询并确认父级后调用 `exec__stop`，返回 stopped=true。Pi 最终 killed、active=false、killReason=user；`TICKET-0009` 为 open；`RUN-0008` 仍 running，对应 item 已释放并回到 pending。M2 通过 `/exit` 正常退出、退出码 0；原 Agent 2 的 `exec-13639-3` 仍 running、active=true。磁盘记录另行核对了两主控身份、不同会话引用、Pi parent 及 user 停止原因。

## 受控 MCP 跨主控停止隔离补测（2026-11-22，通过）

- 新增 `codex_foreign_master_mcp_stop_preserves_live_claimed_worker` 进程集成用例。使用独立临时 runtime/home、本地 Codex TUI/app-server 与 Pi 夹具，不访问真实模型或用户认证；OMT CLI、daemon、MCP 桥、主控身份校验、独立 shim、worker 认领与停止均走生产实现。未修改生产权限策略、注入指令或桌面验收环境。这是受控客户端的服务端验证，不能改写上一节原生模型未调用停止工具的事实。
- M1 经其注入的 MCP 派发 Pi 夹具。Pi 从实际 `.pi/mcp.json` 启动自己的注入桥并调用 `run__claim`，持有 running item 等待停止。M2 在同一隔离工作区通过正常 launcher 启动，核对其 agent、exec 与已选会话引用均与 M1 不同。
- M2 在同一真实 MCP 连接上依次读取子执行和 Run、仅发起一次 `exec__stop`、再读取同一执行和 Run。实际返回 isError=true，消息为 `POLICY_DENIED: 终端主 agent 只能停止自己派出的子 agent（exec … 不属于它）`。此消息来自每次调用的主控身份及最近 shim 谱系校验通过后的所属范围检查，不是身份无效或嵌套调用的拒绝。
- 拒绝前后子执行均 running、active=true、killReason 为空；parent 保持指向 M1；Run 和 item 均为 running，完整 item 投影相同，未释放认领。两名主控的 shim 均存活。随后由 M1 经注入 MCP 调用停止，返回 stopped=true；实际复查为 killed、active=false、killReason=user，Run 仍 running、item 回到 pending，两主控仍存活。
- 验证结果：新增用例单跑 1/1；Codex 主控进程集成全套 32/32（285.97 秒）；定向 Clippy `-D warnings`、workspace 格式检查、Python 夹具语法检查和 diff 检查通过。测试进程清理后独立核对无本轮夹具、CLI、daemon 残留。桌面原 Agent 2 的 `exec-13639-3` 只读回查仍 running、active=true。未操作真实 Claude worker。
- 持久脱敏摘要：`~/.omt-u19/20261120/evidence/controlled-master-stop-scope-20261122.json`，包含源提交与测试文件 SHA-256、实际拒绝消息、状态对照、检查结果及范围限制。构建与完整日志仅保存在本轮独立临时 target/log，未暂存 sidecar 或修改仓库 target 软链。本轮仅增加测试与验收记录，未改变生产行为。U19 整体验收仍未完成。

## 活跃 Pi 跨 daemon 正常重启（2026-11-22，部分通过）

- 原 Codex Agent 2（`agent-exec-50649-1` / `exec-13639-3`）经 MCP 新建 `TICKET-0010`「Pi 跨 daemon 重启存活验收」，派发真实 Pi Agent 14（`agent-exec-23311-3` / `exec-23311-3`），指定 `kimi-coding/k3`，关联 `RUN-0009`。认领后等待 1200 秒；重启前独立查询确认 Pi 与 item 均 running，item.startedAt 为 `2026-11-22T06:40:15.787Z`。
- 保持桌面、主控和 Pi 打开，只对专用 runtime 执行正常 `daemon-stop`。旧 daemon PID 10481 正常 drain 并退出；随后专用 runtime 已由新 daemon PID 36696 接管，startedAt 为 `2026-11-22T06:41:20.417Z`。generation 从 2 变为 1，因此以 PID、启动时间和日志确认重启，不以 generation 递增作为依据。
- **执行跨重启存活通过**：重启前后主控与原 Pi 均 running、active=true，execId 与 Pi parent 保持，主控会话引用的 SHA-256 相同。全 runtime 的 23 个 execId 集合前后相同，未重派发或产生重复执行。当前主控也经其已有 MCP 得到相同执行结果。
- **工作区查询自动恢复未通过**：桌面事件订阅提示 `NOT_FOUND: home not opened`；主控的工单和 Run 查询各重试一次后仍返回该错误。新 daemon 的进程参数未包含 Project A/B 的显式 `--home`。这是已观察到的启动差异，尚未完成根因修复验证。CLI 的独立查询也失败，返回 `FORBIDDEN: principal not authorized for this action: home-not-scoped`。
- 为收尾，通过桌面正常重新选择 Project A；界面错误提示消失，其 home.lock 的 owner 已为新 daemon。未重启或恢复主控，未改权限或凭据。主控再次查询工单和 Run，错误变为 `FORBIDDEN: … home-not-scoped`，只读重试仍失败。此手动重连不能计为自动恢复通过，也未恢复该主控的领域查询能力。
- 原主控确认 Pi parent 仍为自己后，经已有 `exec__stop` 返回 stopped=true。最终独立执行查询确认 Pi killed、active=false、killReason=user，主控仍 running、active=true，引用与执行集合保持。另以 SQLite `mode=ro` 只读核对落盘状态：`TICKET-0010` 为 open，`RUN-0009` 为 running，item 为 pending、attempts=1、executor_session_id 为空。此数据库核对不代表主控 MCP 查询恢复；重启后、停止前的认领连续性未得到领域查询验证。
- 脱敏前后快照及观察摘要保存在 `~/.omt-u19/20261120/evidence/pi-daemon-restart-20261122.json`。本轮仅更新验收记录；未修改生产代码，未操作 Claude worker。下一步应修复 daemon 重连后的 home 注册与客户端 scope 恢复，再用新长任务重跑此项。

## daemon 重连工作区与原 scope 恢复修复（2026-11-22，通过）

- 根因分三段：默认重启的 daemon 只打开全局 home；桌面业务连接和事件泵重握手时未重新声明旧连接已打开的 workspace；MCP 在 workspace 尚未重开时握手，拿到缺少该 home 的新凭据，后续 scope 拒绝不触发刷新。CLI 的旧凭据探针只读默认 home，因全局 home 可读而遗漏显式 Project A 的拒绝。目录中已知但关闭的 home 本就不应全部自动打开，未修改该契约。
- 桌面业务连接和事件泵保留各自握手中的 workspace 快照，重连时只恢复其中缺失、仍有 `omt.db` 的目录，并核对声明返回的 homeId；重新握手使其进入新凭据。目录缺失或身份已替换时拒绝恢复，不初始化缺失目录。订阅目标切换时刷新连接，避免新目标沿用旧 home 范围。超时仍不重放原请求。
- MCP 记住最初服务端授予的 homeId 集合，重连及 scope 自愈均显式请求该集合与当前 open homes 的交集。只对原范围内、带服务端 requiresRehandshake 提示的拒绝重握手并重试一次；MCP 仍无 home 管理能力，后来新声明的 home 不会因此变得可读。CLI 按显式选择的 home 探测旧凭据，复用原有一次刷新流程。未扩大操作族或修改跨主控停止策略。
- 三个核心回归先在原实现上复现对应失败，再验证修复；补充缺失目录不初始化、替换目录身份拒绝和订阅目标刷新测试。最终 MCP 20/20、CLI 9/9、home declare 16/16、known homes 3/3、桌面 Rust 55/55、共享客户端 5/5，共 108 项通过。scope 回归同时验证拒绝后的写只落一次、随后原 home 可读、新 home 仍被拒。workspace all-targets Clippy `-D warnings`、root TypeScript typecheck、格式与 diff 检查通过。
- 仅对本次修复文件进行了复用、质量、效率三份独立检查，统一 scope 提示判据与操作族配置，去掉每次 RPC 的 homes 深拷贝；另完成针对性人工正确性复核。未扩大到分支其他历史改动。专用 U19 桌面与 CLI/daemon 已更新为同源修复版，旧二进制保留在临时备份目录，未提交构建产物。
- 真实复验准备阶段：原 Agent 2 的 `exec-13639-3` 经 `/exit` 正常退出为 0，修复版桌面恢复同一 agent，产生 `exec-68174-1`，会话引用 SHA-256 与最初主控相同。主控通过已有 MCP 新建 `TICKET-0011`「Pi daemon 重连修复验收」，派发 Pi Agent 15（`agent-exec-70517-1` / `exec-70517-1`，`kimi-coding/k3`），关联 `RUN-0010`。已认领，item.startedAt 为 `2026-11-22T07:08:58.210Z`，attempts=0。
- 保持桌面、主控和 Pi，正常停止专用 daemon PID 36696。新 daemon PID 77772 的 startedAt 为 `2026-11-22T07:09:49.804Z`，参数只有 `--runtime-dir`，没有显式 Project A/B `--home`；日志在 READY 后自动记录 Project A 的 DECLARE。期间未切换或重新选择工作区，未手动声明 home、修改凭据或重启主控来辅助验收。
- 自动恢复后 CLI 和原主控已有 MCP 均成功查询原工单与 Run，无前轮 NOT_FOUND/FORBIDDEN。停止前主控、子执行、父级、引用摘要和 Run 投影均与重启前相同；item 仍 running、startedAt/attempts 保持，25 个 execId 的集合不变，无重复派发。
- 原主控核对 parent 仍为 `agent-exec-50649-1` 后调用 `exec__stop`，返回 stopped=true。MCP 报告与独立 CLI 复查一致：Pi killed、active=false、killReason=user；`TICKET-0011` open；`RUN-0010` running，item pending、attempts=1；主控 `exec-68174-1` running、active=true。桌面仍已连接，Pi 行显示 killed。此项通过，Claude worker 继续暂缓。
- 脱敏证据：`~/.omt-u19/20261120/evidence/pi-daemon-reconnect-fix-20261122.json`，含前后快照、自动 DECLARE 日志、执行集合/认领投影对照、原引用摘要、部署二进制 SHA-256 及检查结果。原失败证据保留，未被通过结果覆盖。

## daemon 异常退出恢复验收（2026-11-22，最终恢复与控制通过，启动回收待修）

- 使用 `7cbb534` 的专用验收桌面和 sidecar。原主控 Agent 2（`agent-exec-50649-1` / `exec-68174-1`）经已有 MCP 新建 `TICKET-0012`「Pi daemon 异常退出恢复验收」，派发真实 Pi Agent 16（`agent-exec-70517-3` / `exec-70517-3`，`kimi-coding/k3`），关联 `RUN-0011`，认领后等待 1200 秒。故障前 Pi/item 均 running；item.startedAt 为 `2026-11-22T07:21:02.550Z`、attempts=0、stalled=false，另记录认领者 SHA-256。
- 从专用 runtime 的持久 descriptor 解析 daemon PID 77772，核对内核可执行路径、精确 runtime 参数、进程启动时间、socket 可达和 descriptor 未变化后，于 `2026-11-22T07:22:08.258578Z` 只向该 PID 发送一次 SIGKILL。未向进程组、主控、Pi 或其他 worker 发送信号。桌面保持打开，未手动启动 daemon、切换工作区、声明 home 或修改凭据。
- 第一份故障后快照确认旧 daemon 已不可用，工单/Run 查询暂时返回 stale descriptor 的 NOT_FOUND；主控和 Pi 均仍 running、active=true。随后后台自动拉起新 daemon PID 89695，generation=2，startedAt 为 `2026-11-22T07:22:43.997Z`，距故障约 35.7 秒。新 daemon 参数只有专用 `--runtime-dir`，READY 后自动恢复 Project A，未通过显式 Project A `--home` 辅助。
- 最终恢复后的 CLI 与原主控已有 MCP 均可查询原工单和 Run。停止前两条执行、Pi parent、主控引用摘要、Run item 投影与故障前一致，认领者哈希、startedAt、attempts=0、stalled=false 均保持。26 个 execId 的集合不变，无重复派发或替代执行。
- 原主控核对父级仍为自己后调用 `exec__stop`，返回 stopped=true。主控报告与独立 CLI 复查一致：Pi killed、active=false、killReason=user；`TICKET-0012` open；`RUN-0011` running，item pending、attempts=1、认领者已清空；主控 `exec-68174-1` running、active=true，桌面已连接。最终恢复与原 Pi 子任务控制通过；Claude worker 未操作。
- **待修：崩溃后的启动重试与子进程回收。** 成功前另有 PID 89167、89303 的 STARTUP，日志出现 DAEMON_OWNS_HOME（指向 89167）和 BOOTSTRAP_TIMEOUT。只读 ps 确认旧 PID 77772 及这两个失败启动进程均为 Z，父进程均为桌面 PID 68174；当前服务进程 89695 也由该桌面持有。此为已观察到的回收问题，尚未完成完整因果诊断，不能据最终恢复宣称启动过程无异常。建议下一步排查桌面的 daemon 子进程 wait/reap、僵尸 PID 判活与 bootstrap 竞争，再复验恢复耗时和无僵尸残留。
- 本轮没有在途写请求，因此不覆盖响应丢失时的写入幂等性。本轮只新增验收记录，未修改生产代码；脱敏快照、故障注入校验、日志、认领哈希对照与限制保存在 `~/.omt-u19/20261120/evidence/pi-daemon-crash-20261122.json`。

## 桌面 daemon 子进程回收修复与崩溃复验（2026-11-22，通过）

- 根因：桌面的 `spawn_sidecar` 丢弃 std::process::Child，daemon 退出后没有 wait/reap；僵尸 PID 的 kill(0) 仍成功，bootstrap 把旧持有者判作存活并进入描述符等待。第一名重启者已先占用 global home，等待超时期间其他启动又被 DAEMON_OWNS_HOME 拒绝。上轮的 Z 状态、父进程与日志对应这一链路；原有进程集成夹具会主动回收被杀 daemon，所以未覆盖桌面父进程这条路径。
- 修复仅在桌面 daemon 启动包装内保留 Child 并启动专用 wait 线程，沿用执行面已有的回收方式；spawn 内芯抽为私有测试缝。保持 setsid 脱离会话和存活 descriptor 的就绪判据，不修改共享 PID 判活、bootstrap、领域逻辑或停止权限。
- 正常退出、启动失败和 SIGKILL 三个回收用例先失败，修复后通过。复核发现临时 shell 可在 dyld 启动阶段消耗原来的两秒预算，夹具现先发 ready 标志，再开始不变的两秒回收断言；未用更长的回收等待掩盖僵尸。另修正上一轮缺失目录测试的非阻塞读断言：EOF 或 WouldBlock 均表示没有收到 RPC 数据，任何字节或其他错误仍失败。最终桌面 Rust 58/58、daemon 生命周期 4/4、选举 1/1，共 63 项通过；桌面 all-targets Clippy -D warnings、root typecheck、格式和 diff 检查通过。
- 针对本次单文件代码差异完成复用、质量、效率三份独立检查，以及 correctness、standards、testing、reliability、adversarial 本地审查；无可操作缺陷。外部审查均未产出结果：Claude 执行环境认证失败，Grok 初始化失败，Grok 提权重试被自动审批以缺少明确代码内容及接收方授权为由拒绝；未再重试，使用本地 adversarial 替代，不宣称跨模型审查通过。审查记录在 `/tmp/compound-engineering-501/ce-code-review/20261122-154023-f5d89b87/`。
- 更新仅替换专用 U19 桌面二进制。退出旧桌面时选择继续后台运行，原 Codex 主控 `exec-68174-1` 保持，没有 /exit 或恢复。旧桌面退出后的遗留僵尸交由系统收养回收。准备阶段正常停止旧 daemon，让修复版桌面 PID 14817 自动启动 daemon PID 15511；ps 核对后者 PPID=14817，确保本次故障确实覆盖新回收路径。
- 原 Agent 2 经已有 MCP 新建 `TICKET-0013`「Pi daemon 回收修复崩溃复验」，派发 Pi Agent 17（`agent-exec-70517-5` / `exec-70517-5`，`kimi-coding/k3`），关联 `RUN-0012`。已认领，startedAt=`2026-11-22T07:50:43.801Z`、attempts=0、stalled=false。
- 经 descriptor、内核可执行路径、runtime 参数及启动时间校验后，于 `2026-11-22T07:52:37.252335Z` 只对 daemon PID 15511 发送一次 SIGKILL。未手动重启或切换工作区，新 daemon PID 43219、generation=2 在 `07:52:43.266Z` 自动发布，约 6.0 秒；日志只有一次 STARTUP/READY，没有 BOOTSTRAP_TIMEOUT 或 DAEMON_OWNS_HOME。旧 PID 已不存在，桌面子进程只剩 43219（Ss），没有 Z。此为单次观测，不代表固定恢复时限。
- 停止前快照逐项对照确认主控、原 Pi、父级、引用摘要、Run 认领投影完全相同；认领者哈希、startedAt、attempts 与 stalled 保持，27 个 execId 的集合不变。原主控已有 MCP 同样成功核对，确认父级为 `agent-exec-50649-1` 后调用 exec__stop，返回 stopped=true。最终 MCP 与独立 CLI 一致：Pi killed、active=false、killReason=user；工单 open；`RUN-0012` running，item pending、attempts=1、认领者清空；原主控 running、active=true，桌面已连接。
- 持久脱敏结果在 `~/.omt-u19/20261120/evidence/pi-daemon-reaping-fix-20261122.json`，包含身份校验、前后快照、认领哈希、启动日志、子进程状态、部署哈希和审查限制。Claude worker 未操作。下一步建议补测桌面进程异常退出后重新打开，核对原主控/Pi 存活、PTY 接回与原 Pi 停止控制；在途写响应丢失仍是另一独立场景。

## 桌面异常退出后原终端接回与子任务停止（2026-11-22，通过）

- 使用 `781aa17` 的专用 U19 桌面。原主控 Agent 2（`agent-exec-50649-1` / `exec-68174-1`）经已有 MCP 新建 `TICKET-0014`「Pi 桌面异常退出后接回验收」，派发 Pi Agent 18（`agent-exec-70517-7` / `exec-70517-7`，`kimi-coding/k3`），关联 `RUN-0013`。已认领，item 为 running，startedAt=`2026-11-22T08:03:36.797Z`、attempts=0、stalled=false。
- 从持久 daemon descriptor 解析 PID 43219，核对内核可执行路径、精确 runtime 参数、socket 可达及父进程关系；另核对其父进程为唯一的专用桌面、内核路径与启动时间未变。于 `2026-11-22T08:04:41.165461Z` 仅向桌面 PID 14817 发送一次 SIGKILL，未向进程组、daemon、主控或 Pi 发送信号。
- 桌面关闭期间，ps 确认旧桌面已不存在，daemon PID 43219 被系统收养，主控 shim 68327 和 Pi shim 22427 仍存活。独立 CLI 快照确认 daemon、原主控、原 Pi、工单、Run 认领投影及全部 execId 集合与故障前一致。daemon 未重启，generation=2、startedAt=`2026-11-22T07:52:43.266Z` 保持。
- 通过专用启动器重开桌面，新桌面 PID 55437。进入 Project A → Agents，选中原 Agent 2 后直接显示「已连接」，历史回放和原生输入均正常；未点恢复会话、退出主控或创建新主控。重开后的快照再次完全匹配故障前状态，两条执行的进程 PID、shim PID 及各自启动标识、主控会话引用摘要、Pi parent 和认领者哈希均保持；28 个 execId 的集合不变。
- 原主控通过已有 MCP 成功查询原 Pi、工单和 Run，确认 parent 仍指向 `h_i1d3ut26xpgp` 下的自己，认领者、startedAt 和 attempts=0 保持，未发现重复派发。随后 `exec__stop` 返回 stopped=true。MCP 完成报告与独立 CLI 最终复查一致：Pi killed、active=false、killReason=user；`TICKET-0014` open；`RUN-0013` running，item pending、attempts=1、认领者清空；原主控 `exec-68174-1` running、active=true。桌面保持已连接，Agent 18 显示 killed。
- 本轮仅增加验收记录，无生产代码修改；diff 检查通过。脱敏证据保存在 `~/.omt-u19/20261120/evidence/pi-desktop-crash-20261122.json`，含故障身份校验、桌面关闭期间的进程状态、四阶段快照与逐项对照。此结果覆盖单个桌面进程异常退出，不覆盖系统重启或故障瞬间的在途写入。Claude worker 继续暂缓。下一步建议用受控用例补验写入已落库但响应丢失时的重试行为，核对不会重复建单或派发。

## 默认 MCP 注入的自动标题修复与两种桌面停止路径（2026-11-22，通过）

- 使用 `ff601c8` 基线、真实 Codex 0.171.0 和没有基础 `mcp_servers.omt-exec` 配置的专用 Codex home。新建 Agent 19（`exec-55437-1`）首轮仍复现标题辅助线程的 `-32600 / invalid transport`。其存储名称是首条提示词的截断回退，不能用“name 非空”判定标题生成成功。此为旧版问题在当前安装版本的再次复现，不依据上游 issue 状态推断。
- 根因对照使用全新未登录 home 和真实 app-server，不提交模型 turn：同一 CLI-only stdio MCP 定义下，辅助 `thread/start` 的整表 `mcp_servers={…enabled=false}` 覆盖丢失原传输配置，返回 -32600；逐项 `mcp_servers.<name>.enabled=false` 成功创建 ephemeral=true 的 thread，MCP 计数文件始终未创建，探针 server 已回收。与[上游问题 #53087](https://github.com/openai/codex/issues/53087)描述的配置覆盖机制一致。
- 修复限于执行面的 Codex bridge：只对明确 ephemeral 的 `thread/start`，把简单名称、纯 false 禁用表转换为等价叶覆盖。已有 dotted MCP 键、未知字段／名称、非纯禁用表及主会话保持原样；不写用户配置，不重新启用 MCP，不新增日志。独立检查发现缺省 config 会被可变 JSON 索引补成 null，先补失败回归，再改为不插入字段的 pointer_mut 查找。复用检查后直接消费已验证的原表，避免中间 Vec。
- 新真实桥接进程用例先在旧实现上失败，修复后通过；完整 Codex 主控集成 33/33、配置单测 4/4。检查后的最终代码又复跑辅助会话三项集成 3/3，覆盖容量复用、矛盾身份和本次禁用覆盖。定向 all-targets Clippy -D warnings、根 TypeScript typecheck、Python 语法、格式和 diff 检查通过。复用、质量、效率三份独立检查及 correctness、standards、testing、agent-native、API-contract、本地 adversarial 审查已完成，无遗留可操作发现；未进行外部模型重试，不宣称跨模型审查通过。审查记录：`/tmp/compound-engineering-501/ce-code-review/20261122-172914-46e9c735/`。
- 专用验收环境仅原子替换 `omt` CLI 并保留旧二进制备份，未替换 daemon 或桌面，未退出原 Agent 2。修复版新建 Agent 21（`exec-55437-3`）的真实原生 TUI 首轮自动生成名称“准备 TICKET-0015 验收”，新增标题日志无失败；Codex home 仍没有基础 omt-exec MCP 定义。旧故障和修复证据分别保留。
- **保留子任务路径**：Agent 19 经自身 MCP 创建 `TICKET-0015`「Pi 停主控保留子任务验收」，派发 Pi Agent 20（`exec-78437-1`，`kimi-coding/k3`），关联 `RUN-0014`。已认领，startedAt=`2026-11-22T09:22:47.087Z`、attempts=0。桌面点击终止并在“是否一并停止”选择 No 后，主控 killed/user，原 Pi 仍 running、active=true，父级、进程启动标识和完整 Run 认领投影不变。随后单独通过桌面停止 Pi 做清理，item 回 pending、attempts=1。
- **一并停止路径**：修复版 Agent 21 复用同一 open 工单派发新的 Pi Agent 22（`exec-90989-1`），仍关联 `RUN-0014`。独立 CLI 确认新认领者和 parent 指向 Agent 21，item running、attempts=1；不把上一条 Pi 当作本次样本。临时主控回复期间在桌面终止并选择 Yes，主控与 Pi 均 killed、active=false、killReason=user；工单 open，Run running、item pending、attempts=2、认领者清空。第二条路径的停止前认领取证来自独立 CLI，未宣称主控已完成其报告。
- 两条停止路径未产生额外执行，原 Agent 2（`agent-exec-50649-1` / `exec-68174-1`）的完整身份与引用摘要保持，仍 running、active=true。所有本轮临时主控和 Pi 已停止，未操作真实 Claude。脱敏证据：`~/.omt-u19/20261120/evidence/u19-title-and-stop-paths-20261122.json`。当时完整测试另有失败，后续修复及最终通过结果见下节。标题兼容代码提交为 `834b64c`。

## 权限限额、最终门禁与清理（2026-11-22，通过）

策略测试均由原 Agent 2 经原生 MCP 发起，每个拒绝样本仅调用一次 `exec__start`，未用 CLI 绕过；普通 `allowFromMcp` 始终为 false。用户明确授权列明的临时调整与还原后才执行。原主控的 agent、exec、PID、shim 启动标识及引用摘要在各测试中保持。

| 真机样本 | 实际结果 |
|---|---|
| 关闭主控派发 | `POLICY_DENIED`，理由 `terminalMasterDispatch`；执行集合保持 32 条。随后恢复开关。 |
| 移除 Pi 白名单 | `POLICY_DENIED`，理由 Pi 不在白名单；执行集合不变。随后恢复 Pi。 |
| 并发上限 1 | 交互主控不占 headless 名额，首只 Pi `exec-70517-9` 成功启动并认领。它占满名额后，对另一工单 `TICKET-0014` 的第二次派发被 `POLICY_DENIED` 拒绝；33 条执行集合、原 Pi 身份和认领投影保持。最初将交互主控计入容量的预期已纠正，无产品缺陷。 |
| 时长上限 60 秒 | 原主控停止自己的容量样本（user），再对 `TICKET-0015` 请求 1200 秒，仅派发一次。新 Pi `exec-70517-11` 的实际 spec 为 60 秒，已认领；约 60.4 秒后 `killed / maxduration`。`RUN-0014` 仍 running，item pending、attempts=4、认领者清空；工单 open，主控仍 running。 |
| Project B 移出侧栏 | 原主控对 B 的既有 `TICKET-0001` 派发被 `POLICY_DENIED` 拒绝，提示先加回图标栏（对应服务端 railWorkspace 闸门）；34 条执行集合未增加。随后通过“可添加的工作区”恢复原 B，未新建 home。 |

策略按值核对恢复为原基线：CLI=true、普通 MCP=false、主控派发=true、四个原 harness 白名单、homeWorkspaceOnly、并发 4、最长 1800 秒、approvalMode=inherit；桌面 7200 秒、交互不限时保持。GUI 只调整了白名单数组顺序，成员相同。Project A/B 均在列表。

完整回归发现并修复三个问题，代码提交 `0d50ea7`：

- `home-lock` 的异步 heartbeat 在 release 后仍可能发布临时文件，重建旧锁或覆盖继任者。release 现在同步撤销发布权并按 token 释放，随后等待所有在途 heartbeat 清理；最终发布前检查与 rename 间不让出事件循环。双在途写入、立即继任和重复 release 的确定性回归先失败后通过。既有跨进程 TOCTOU 限制保留，不宣称替代 daemon 内核锁。
- daemon 测试夹具原先约 2 秒的等待窗口小于本轮实际启动时间。改为匹配客户端的 10 秒截止时间，要求 descriptor PID 属于该 child，提前识别退出／启动错误；清理等待持有的 ChildProcess 关闭并回收失败夹具。六个定向用例覆盖延迟、前任 descriptor、提前退出、截止、启动错误和握手失败。
- 桌面 CF2 测试曾在首次 workspace refresh 启动前注入超时，被随后的正常 refresh 清除。只修测试：先等到真实首个 node/tree 请求，再注入超时；保留 banner 可见及关闭断言。未修改终端渲染文件。

上述改动完成三份独立简化检查及一次独立正确性／测试／生命周期审查，无遗留可操作发现。审查记录 `/private/tmp/omt-u19-closeout-20261122/root-gate-review.json`；审查未独立复跑套件，也未进行外部模型审查。

| 最终门禁（最终代码） | 结果 |
|---|---|
| `cargo test --locked --workspace` | 全部通过；包含 Codex 主控进程集成 33 项、PTY 20 项、MCP 20 项及桌面 Rust。未据截断输出推算总数。 |
| workspace all-targets Clippy `-D warnings`、cargo fmt | 通过。Rust 运行清除继承的 OMT_HOME/OMT_RUNTIME_DIR。 |
| 根目录 typecheck、build:daemon、build、test | 通过；38 个测试文件、454/454。 |
| 桌面 build、test | 通过；31 个测试文件、468/468。 |
| Python fixture 语法、diff 检查 | 通过；无构建产物或验收运行数据进入提交。 |

清理前留存上述状态后，原主控通过 `/exit` 正常退出，`exec-68174-1` 为 exited、exitCode=0，原引用摘要保留。专用桌面正常退出，专用 daemon 43219 经 `daemon-stop` 停止；34 条执行记录无活动执行，70 个登记／专用进程 PID 核对无残留，daemon 端点返回 ECONNREFUSED。停止清理不改变此前各 Run 的实测状态。未删除验收目录、会话或历史证据，未操作默认环境或真实 Claude。

持久脱敏归档：`~/.omt-u19/20261120/evidence/u19-policy-and-closeout-20261122.json`。初始失败日志和原证据保留；最终测试日志在 `/private/tmp/omt-u19-closeout-20261122/`。U19 按当前范围完成，Codex 交互主控可用；Codex worker／接管继续由能力闸门拒绝，U14A §146 遗留问题和 U15 不因此完成。
