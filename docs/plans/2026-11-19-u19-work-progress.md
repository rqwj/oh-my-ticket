# U19 Codex 主控跨 harness 验收进度

2026-11-19，基线 `325a037`，U18 实现 `a636f7b`。**U19 进行中**。本轮在真实 OMT 进程之间验证了主控派发、观察、停止及恢复。Codex TUI/app-server 和四种 worker 由本地夹具模拟。还需用真实 Codex 派发 Claude 和另一种 worker，并完成桌面交互验收。[主计划 U19](2026-10-25-0113-feat-desktop-embedded-terminal-plan.md#u19-codex-主控跨-harness-派发与生命周期验收) · [真机验收操作单](2026-11-19-u19-live-acceptance.md)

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
