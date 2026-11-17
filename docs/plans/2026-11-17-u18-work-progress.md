# U18 工作进度

开始：2026-11-17。基线：`feat/desktop-terminal-phase-d` / `c4d7c22`（U17 实现 `1ecd262`）。状态：U18 实现、简化、独立评审修复及自动化验证完成；实现已提交为 `a636f7b`。

范围：Codex 交互主控会话跟踪与精确恢复，保持同一 agent 的子 agent 归属。真实 Codex/GUI 整体验收归 U19；Codex worker/takeover 继续禁用。

## 执行任务

- [x] 收口 CM4 当前引用、持久恢复能力、切换请求及错误/断线状态。
- [x] 连接内协议关联与受验证 exec 的原子会话状态更新。
- [x] 精确恢复前置校验、旧执行终止/归档、恢复基线及连续恢复。
- [x] 桌面恢复状态和错误投影，保持原有 harness 行为。
- [x] 真 CLI/shim + 假 Codex：双会话隔离、切换、空会话、连续恢复、权限与父子关联。
- [x] 简化、正式独立评审、修复与完整 Rust/桌面检查。
- [x] 更新台账及 handoff，记录完成项和 U19 剩余门禁。

## 约束与证据策略

- 按主计划 U18、R13/R14/R18/R28/R35 与 KTD23 执行，不把会话 ID 等同于可恢复证明，不猜最近文件或沿用旧会话。
- 恢复拒绝不得先停止正在运行的原 exec；新 exec 必须保持 agent/role，并确认旧执行已退出归档。未支持模式不能通过恢复升级权限。
- 协议正文、提示词、环境值和凭据不持久化；会话状态只能由与该 exec 身份匹配的监督路径写入，普通 hook 不承担引用更新。
- 使用本会话原生串行 worker；无 CE 配置，artifact root 为 `docs`。共享工作区只有一个产品编辑者，主控负责进度与最终验证。
- 行为改动先观察针对性失败，再实现；沿用真实 CLI/shim 的假 harness 夹具，不启动任何真实 harness、GUI 或用户默认运行目录。
- 未获本单元提交指令前不提交或推送；上一轮提交请求已完成 U17 的两个提交。

## 当前进度

- 开始时工作区干净。读取了 U18、CM4 调查、U17 实现和相关恢复/记录路径；当前代码仍在所有 Codex 恢复入口前置拒绝，尚无会话状态跟踪。
- 已核对 [官方 app-server 文档](https://learn.chatgpt.com/docs/app-server)与[CLI 参考](https://learn.chatgpt.com/docs/cli/reference)：恢复使用记录的 thread ID，读取与恢复是不同操作；remote 模式支持精确 resume。后续实现选择仍需结合 CM4 的版本实测边界，官方文档不代替 U19 最终组合验收。
- 首个行为 red 已观察：真实 CLI/shim + 假 Codex 收到成功 thread/start、尚未提交 turn 时，`harness_session_ref` 仍为 None。日志 `/tmp/omt-u18-tracking-red.log`。首次沙箱内 socket 拒绝不计为行为 red，隔离测试获得执行权限后才确认实际缺口。

## 本轮设计收口

- 每个已认证桥接连接维护请求 ID 关联。非 ephemeral 的成功 start/resume 才更新当前引用；read/list/通知不得选中会话。错误选择不覆盖已确认引用；未知切换、fork 和重叠选择须明确拒绝，不从消息流猜测当前选择。
- 新增向后兼容的 Codex 会话状态，区分选择中/已选/歧义与持久化未确认/已校验/不可用；Codex 不回落 `agent.last_session_id`。空会话切换立即撤销旧恢复假设，通用 SessionStart hook 不得改写 Codex 引用。
- 恢复前通过有超时、私有 stdio 的只读 app-server 探针校验精确 ID，只发送 initialize/initialized/thread/read，不创建会话、恢复会话、提交 turn 或调用工具。探针不注入主控身份/MCP/context，也不复制认证信息。`thread/read` 的只读行为有官方契约支持；最终版本组合仍需 U19 实测。
- 不把 `hooks={}` 或 `--strict-config` 当作禁用全部 hook/MCP 的证明：[官方 hook 文档](https://learn.chatgpt.com/docs/hooks)明确多来源 hook 会叠加，strict-config 只负责未知键校验。探针边界建立在只读协议流程上，不能宣称清空表即可隔离所有插件。
- 校验之后以记录版本/引用比对原子保留恢复目标，防止 stop 前出现切换竞态；不得持有 agent 文件锁等待停止/归档。拒绝或停止前失败需释放保留。等待旧 exec 的终态与已验证 shim 退出后，才能创建同 agent 的新 exec。
- 新 exec 使用精确 ID 恢复，并在协议中再次确认返回同一 ID；初次恢复失败不得改成 start、最近会话或另一个 ID。worker/takeover 仍关闭，原有父子权限继续按 agent 归属。

## 实现与验证进展

- 第一片实现已接入兼容状态字段、每连接 tracker、精确恢复参数、通用 hook 拒绝 Codex 引用写入、只读预检，以及带内部进程身份的恢复保留和 RAII 释放。首个真实 CLI/shim 引用用例已由 red 转 green。
- 主控早期复核要求补齐：预检在持续通知下仍遵守总期限；全连接请求 ID 冲突有界检查；响应为 ephemeral 的 primary 选择不得落主引用；保留目标与协议写入竞态应软拒绝，不误终止旧执行。
- 证据纪律说明：恢复/预检/保留相关部分测试在第一片实现之后补入，不能宣称全部测试先行。将对关键前置拒绝、CAS 和精确恢复确认做受控负面对照，并分别记录实际结果。
- 首轮进展：四项 tracker/reservation 用例通过，覆盖独占、状态 CAS、失效持有者回收和旧 writer 拒绝；同一当前引用连续恢复两次的真实 CLI/shim 用例通过，断言旧 shim 已退出。桌面另有独立 red（不可恢复会话被显示为普通退出），随后补状态/原因投影和失败后刷新，未修改 TerminalPane/cache。
- 父子权限初轮采用预置关联记录的真实 MCP 调用，只证明既定关联下的授权判断，不计为真实派发闭环。主控要求补原主控真实派发假 worker、连续恢复后查询并停止的链路；跨多个 harness 的完整矩阵仍归 U19。

- 已补真实父子链：初始 Codex 主控经 MCP 派发长运行假 pi worker，跨两次恢复保持同一父 agent，恢复后实际查询并停止；worker 终态与 shim 退出均有断言。证据 `/tmp/omt-u18-worker.log`。跨主控停止仍返回公开的 `POLICY_DENIED`。
- 新增并发同工作区双主控、空 `/new` 不回落旧引用，以及缺失/错配/ephemeral/超时预检保护原执行；请求 ID 与引用长度/字符边界另有实际 red `/tmp/omt-u18-bounds-red.log`。
- 三项受控负面对照均被现有测试抓住：去掉初始精确 ID 确认、去掉选择版本 CAS、绕过预检，各自退出 101。日志 `/tmp/omt-u18-negative-{initial,cas,preflight}.log`。这是实现后的负面对照，不冒充测试先行；临时变异均已恢复。

- 实现轮最终针对性检查：Codex 集成 20/20（176.96 秒）、Codex 库筛选 18/18、桌面 takeover 22/22；runtime all-targets clippy、fmt/diff、Python 夹具语法检查通过。最终集成日志 `/tmp/omt-u18-integration-green.log`。此前一轮 19/20 的失败来自测试断言内部字段，真实 MCP 已正确返回公开 `POLICY_DENIED`；断言修为公开契约后完整重跑通过。

## 简化与独立评审

- `ce-simplify-code` 三个独立只读 reviewer 已完成（复用、质量、效率）。采纳四项：复用 `identity_alive`；响应提前排除通知；仅在选择操作按需查询恢复冻结状态；在有界通道中传递已解析值，保持原字节转发。重复的双解析建议合并，不删除任何身份/大小/关联校验。
- 简化后 Codex 库筛选 18/18、根目录 typecheck 通过；一次编译检查发现测试调用仍传布尔值，已同步为惰性闭包后复跑通过。完整 workspace/桌面检查进行中。
- 正式 `ce-code-review mode:agent base:c4d7c22` 已启动，范围为 U18 工作区差异（显式包含未跟踪的 `codex_session.rs`）。遵守实现 session 的真实 harness 禁令，使用原生独立 reviewer，不启动外部 harness 做跨模型评审。

## U18 需求与证据映射

| 要求 | 实现与自动化证据 |
|---|---|
| R13 / R14：恢复顺序与单 agent 单活 exec | 精确引用只读预检、原子恢复预约、停止并等待旧 shim 死亡/finalize；连续两次恢复与预约独占/回收测试 |
| R18 / KTD23：可信主控身份与子归属 | 引用写入绑定最新 exec、PTY 进程身份及 Interactive/Master；原主控实际 MCP 派发的假 pi 跨两次恢复后仍可查询/停止，其他主控子项拒绝 |
| R28：可解释恢复状态 | 无引用/歧义/未保存/预检失败均显示明确原因；预检失败保留原执行且可重试；UI 正常启动与切换不误报 |
| R35：主控闭环与模式边界 | same agent / new exec / Master、最新当前会话精确确认；原有子 agent 关联不变；Codex worker/takeover 仍由能力闸门拒绝 |
| CM4 当前引用与持久能力区分 | start/resume 响应关联；忽略通知/预读/辅助 thread；空 `/new` 撤销旧引用恢复假设，fork/重叠/非精确恢复明确拒绝 |

## U19 操作验证交接

- 在明确获授权的隔离真实环境复核 Codex CLI 0.169.0 的最终 supervisor + 原生 TUI + 专属 app-server 组合，不能用早期分散探针代替。
- 检查预检只读流程实际不启动 MCP/hooks；首跑与恢复上下文、required MCP、配置与显式环境通道、交互审批均保留原门禁。
- 验证同 cwd 双主控、首次提交前引用、`/new` 空会话拒绝、`/resume` 精确切换、连续两次恢复，并对至少两个已有 harness（含 Claude）覆盖完成/失败/停止及原有子 agent 管理。
- 完成真实 IME、桌面粘贴/拖入、resize/重绘与重连；按实测决定是否需 `terminalKeymap.ts` 的 Codex 适配。
- 操作期间观察 `codexSession.selection/persistence/diagnostic`、exec 终态及旧 shim 清理。健康信号是精确引用一致、无双活、原子归属保持；`invalidSelection`、`preflightFailed` 或恢复后子权限错配时停止该验收路径，保留脱敏记录并回到实现修复，不绕过恢复闸门。窗口为每个场景完成后与两次恢复后，由获授权的 U19 验收 session 记录结果。

## 评审期间完整检查

2026-11-17 15:44 完成第一轮完整检查（简化后、正式评审修复前）：

| 检查 | 结果 |
|---|---|
| Rust workspace | 746 passed / 0 failed / 5 ignored；63 个测试结果 |
| Codex 真 CLI/shim 集成 | 20/20，包含于 workspace |
| 桌面测试 | 462/462；30 个文件 |
| workspace all-targets clippy / fmt | 通过 |
| 根 typecheck / build、桌面 build | 通过；桌面保留已有 chunk 大小提示 |
| KD-E9 链接隔离 | daemon 的 omt_exec / omt_harness 均 0；CLI 两者非零 |

日志 `/tmp/omt-u18-full-{build,clippy,workspace-tests,desktop-tests,desktop-build,typecheck,root-build}.log` 与 `/tmp/omt-u18-link-isolation.json`。测试使用 fake-only PATH、空临时 runtime 及独立 Cargo target；原 sidecar 的 SHA-256 已核对恢复，仓库 target symlink 未改。未改 daemon/wire schema，本轮根 TS 的 daemon-backed 测试不重复运行，既有 U17 的 447/447 仅保留为历史结果。

## 正式评审结论与修复批次

`ce-code-review` 已完成，receipt：`/tmp/compound-engineering-501/ce-code-review/20261117-153502-dbdb4228/review.json`，status `complete`，原 verdict `Ready with fixes`。九个独立 reviewer（correctness/security/adversarial/testing/maintainability/project-standards/api-contract/reliability/agent-native）及一批独立 validator 完成；10 个原始候选去重为 6 项，最终保留 4 项。没有外部跨模型审查，不能把本地独立上下文称为跨模型证据。

- 批次 1：#1 P1，最新选择未收口或首个选择失败时，clean close/EOF + TUI exit 0 不能归为成功。正在补真实 CLI/shim 失败证据与修复。
- 批次 2：#4 P2，辅助响应为非临时线程时不能绕过精确恢复的提交闸门；#5 P2，已关闭辅助线程必须释放容量，耗尽时仅拒绝该操作；#6 P2，剔除仅配置中存在的宿主会话变量，同时保留合法 provider 认证配置。等待批次 1 释放共享编辑面后串行实施。
- validator 丢弃 #2：明确被拒绝的切换不使原已确认会话失效；丢弃 #3：`ExecStartOutcome` 按既有异步契约确认启动，后续 provider 失败应由终态记录反映。两者不作为未处理缺陷。
- 辅助生命周期按[官方 app-server 契约](https://learn.chatgpt.com/docs/app-server#unsubscribe-from-a-loaded-thread)：关联成功的 `thread/unsubscribe` 或同连接的 `thread/closed` 释放跟踪；只释放辅助身份，不据此选择新的主线程。最终版本路径仍需 U19 复核。

- 批次 1 已完成：4 个新增用例实际 red（均错误为 Exited/0）后转 green；tracker 6/6，Codex 真 CLI/shim 集成 25/25（206.23 秒）。主控复核所有正常断连出口统一验证最新选择，显式停止仍保留优先级，普通拒绝切换仍可正常结束。日志 `/tmp/omt-u18-fix-completion-{red,green,unit,suite}.log`。修复明细单独保存在 review run 的 `apply-result.json`，不覆盖原始评审。

- 批次 2 已完成：tracker 实际 red 为 4 failed / 1 compatibility passed，配置独有变量探针 red 确认泄露；修复后 tracker 11/11，真 CLI/shim 的三个新用例分别通过（70 次辅助生命周期/64 活跃容量、精确恢复前矛盾响应拒绝、探针配置隔离）。执行面库 clippy、diff 与夹具语法通过。日志 `/tmp/omt-u18-fix-aux-probe-*.log`。原评审 #1/#4/#5/#6 全部已应用，无 actionable 残留。
- 省略 auxiliary `ephemeral` 字段时保留原兼容行为，但仅接受与明确 `ephemeral=true` 请求关联且无错误矛盾的响应；显式 false/null/非布尔均拒绝。省略值不是服务端已验证临时属性，真实版本的字段契约仍须 U19 核对。
- 主控补查 UI 重试入口发现额外显示回归：不可恢复状态携带 exit=0 元信息，使迟到的 stale 回应改显“正常退出”。在稳定 agents 引用下模拟真实 stale 回应得到 red，调用层改为不可恢复时不投影 exit 后 green，并断言按钮确实对当前 `codex-exec` 发起重试。证据 `/tmp/omt-u18-ui-stale-{red,green}.log`；未改 TerminalPane/cache。
- 最终全量检查已启动，日志使用 `/tmp/omt-u18-final-*.log`，保留前一轮日志不覆盖。审查建议的“突然死亡 → reconcile → 精确恢复”的完整组合仍应在 U19 生命周期验收强化；本轮已证明突然死亡清理、独立精确恢复及未收口记录 fail-closed，没有据此声称该组合的真实验收已完成。

## 最终验证与交付状态

2026-11-17 最终结果：

| 检查 | 结果 |
|---|---|
| `cargo test --workspace` | **760 passed / 0 failed / 5 ignored**；63 个测试结果 |
| Codex 真 CLI/shim + 假 harness 集成 | **28/28**，包含于 workspace |
| 既有主控派发 / PTY | **18/18 / 20/20**，包含于 workspace |
| 桌面 `pnpm test` | **462/462**；30 个文件 |
| workspace all-targets clippy / fmt / diff | 通过 |
| 根 typecheck / build、桌面 build | 通过 |
| KD-E9 链接隔离 | daemon 不含 omt_exec/omt_harness；CLI 两者非零 |

最后的桌面构建检查指出 `derivedTerminalConn` 的类型要求显式 `exit` 字段；将不可恢复分支写为 `exit: undefined` 后，桌面 build 和完整 462 项测试均复跑通过。初次类型失败保留在 `/tmp/omt-u18-final-desktop-build-first.log`，不把它记成行为 red。

最终日志 `/tmp/omt-u18-final-{build,clippy,workspace-tests,desktop-tests,desktop-build,typecheck,root-build}.log`，链接证据 `/tmp/omt-u18-final-link-isolation.json`。原 sidecar 已逐个 SHA-256 核对恢复，原 target symlink 未改；没有运行真实 harness/GUI、使用真实账号或操作默认运行目录。测试与构建输出不入库。

正式评审四项（#1/#4/#5/#6）均已修复并验证，无未处理 actionable finding；额外 UI stale 投影问题也已 red→green。原 review receipt 保留，caller 的 apply 与最终验证记录位于同 run 的 `apply-result.json`。U18 需求按上表收口；U19 仍须完成真实协议/配置/审批/跨 harness/GUI 验收。Codex worker/takeover 与台账 §146 的 C2 问题保持原门禁。

已追加台账 §150 并更新阶段 D handoff。用户随后要求提交，实现与测试已提交为 `a636f7b`（`feat(exec): restore Codex master sessions with exact references (U18)`）；验证与交接文档随本次文档提交归档。未推送，未更改主计划的执行勾选。
