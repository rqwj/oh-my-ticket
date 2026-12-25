# 阶段 D 与验收遗留任务

本文交给实现 agent。2026-11-16 用户将 Codex CLI 主 harness 提为当前优先级：在已完成的验收遗留修复与 U14 基础上，先做主计划 U16–U19（Codex 主控），再续做 U14A（Codex 子 agent），最后做 U15（pi / omp / opencode 主控）。保留原批次编号与 U-ID，新增优先批次，避免历史记录失去指向。

**2026-11-22 范围更新（用户指定）**：真实 Claude 验收先从当前 U19 排除，以真实 Codex 主控与 Pi 完成闭环，不再要求第二种真实 worker。保留既有 Claude 能力和自动化回归，本轮不启动真实 Claude，也不把排除项写为通过。历史进度按原日期保留，当前剩余项以 [U19 工作进度](2026-11-19-u19-work-progress.md#当前范围与剩余工作2026-11-22)为准。

**2026-12-01 进度与用户决定**：U14A C3／C4／C5 自动化和 M1–M13 真机场景已完成（M3 为用户批准的兼容配置副本）；用量标签问题已修复并经用户界面复验。A5 默认 Codex home 的元数据差异已由用户决定转为不阻塞整体开发的独立复验待办 `C5-FOLLOWUP-A5`，不应再要求先查清该项才能继续开发；严格检查本身未通过。A6 已补采真实思考／补丁／搜索／MCP 失败，用户接受剩余未实测限制；143 行回放、omt-harness 100 项回归和独立审查通过。本轮 C5 结论已记录，正式 worker／接管尚未开放。当前证据与独立待办见 [C5 真机验收记录](2026-12-01-codex-worker-c5-live-acceptance.md)。下一开发单元可先准备 U15 spike 清单，遵守下文“清单写完就停下”的边界。

- 分支：继续现有 `feat/desktop-terminal-phase-d`；该分支原从 phase-c 的 `a7ea84e` 建立。B、C 的 PR 由用户另行处理，不要动这两个分支。保留当前未提交的 §146 评审与 C2 补充，不重建或覆盖它们。
- 需求与设计：`docs/plans/2026-10-25-0113-feat-desktop-embedded-terminal-plan.md`，U14、U14A、U15 按单元标题查找。
- 问题原文：`docs/plans/2026-09-06-1245-review-desktop-agents-dispatch-findings-log.md` 的台账。动手前先读对应行，本文只写取舍。

| 批次 | 内容 | 完成后 |
|---|---|---|
| 1 | 验收遗留的 11 项 | 停下，等 review |
| 2 | U14 | 停下，等 review |
| 已完成优先批次 | U16–U19：Codex 主控，见主计划同名单元 | U19 按当前范围完成：真实 Codex/Pi 生命周期、两种停止路径、权限限额、标题修复、完整回归和清理通过；真实 Claude 已排除。代码修复 `834b64c`、`0d50ea7`，证据见 U19 工作进度 |
| 3（顺延） | U14A：Codex 子 agent，见 `2026-11-01-2311-feat-codex-harness-plan.md` | C2–C5 开发及 M1–M13 真机完成；A6 剩余覆盖限制已接受，A5 延后独立调查、不阻塞开发。证据见台账 §160 与 C5 真机记录；正式 worker 开放另行处理 |
| 4 | U15：先写 spike 清单，由用户跑完再实现 | 清单写完就停下 |

按表内顺序保留可独立审查的单元改动与验证记录；当前未经用户要求不提交。获得提交指令后，再按单元拆分提交。

## 工作约束

- 实现 session 不要启动真实 harness（含 codex、claude、pi、omp、opencode，连 `--help` 也不行），测试用假 harness。U16/19 真实交互验证由用户或明确获授权的验收 session 在隔离环境执行；优先级调整本身不授权使用真实账号。
- 不要运行 GUI，也不要在测试套件之外运行 `omt` 或 `omt-daemon`。
- 不要碰 `~/.omt`、`~/.omt-stable`、`~/omt-accept`、`~/omt-accept-bc`。Rust 测试用全新的空临时目录，运行时清掉继承的环境：`env -u OMT_RUNTIME_DIR -u OMT_HOME cargo test ...`。
- 不要改 `TerminalPane.tsx` 和 `terminalCache.ts`，保留 xterm 专项边界。`terminalKeymap.ts` 的 provider 适配可按 U17 的 CM6 结论或 U15 计划实施，不扩大到终端渲染重写。
- 未经用户要求不提交、不推送、不开或合并 PR。
- 协议以 `schema/*.schema.json` 为准，生成的 bindings 不要手改。
- 代码注释和既有风格保持一致：中文注释，带 finding 编号。

## 共同的完成标准

- 行为改动先写失败的测试，确认失败后再改；验证记录写明修复前的失败现象。U16 的纯验证准备不新增产品单测。
- 涉及真实路径的项，用 `crates/omt-runtime/tests/` 的真二进制 e2e，不要只靠 mock。F-TERM-152、F-TERM-154 都是这样漏掉的。
- 桌面组件测试要模拟真实条件，这两类问题都发生过：
  - `agents` 引用要保持稳定。静默轮询在数据不变时不更新引用，用新数组 rerender 会掩盖问题（F-TERM-161）。
  - 定时器相关的失败不要落在相位 0。fake timer 下退避恰好在下一次 tick 到期，测不出竞态（F-TERM-171）。
- 每批做完后跑：

```sh
env -u OMT_RUNTIME_DIR -u OMT_HOME cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cd apps/desktop && pnpm test && pnpm build
```

如果改到 daemon 或协议，再跑根目录的 `pnpm typecheck`、`pnpm build:daemon`、`pnpm test`。

- 实际修复并验证后再更新 findings log；提交前写清“未提交”，不要编造 commit。获准提交后补真实 commit；日志追加到当前末尾（本轮已有 §146），说明改动、实测结果和未做事项。
- 无法复现或没做完的，如实写下来，不要标 `fixed`。

---

## 批次 1：验收遗留

| 顺序 | 编号 | 优先级 | 要做的事 |
|---|---|---|---|
| 1 | F-TERM-137 + F-TERM-57 | P3 / P2 | 同一根因：`update_exec` 把「未变化」和「未找到」都返回 false，每次打开 claude 主 agent、每次 compact 都显示 hook 报错 |
| 2 | F-TERM-139 | P3 | 启动交互 harness 前，剔除宿主 harness 的会话类环境变量 |
| 3 | F-TERM-149 | P3 | 让主 agent 知道跨工作区派发不需要先读工单 |
| 4 | F-TERM-144 | P3 | 移除工作区的确认框，默认项改成「移除但保留运行」 |
| 5 | F-TERM-140 | P3 | 点「终止」后行内立即显示「停止中」 |
| 6 | F-TERM-143 第 2 点 | P3 | 未 attach 的后台会话显示「后台运行」，不要显示「重连中」 |
| 7 | F-TERM-169 | P3 | 失败详情看得全 |
| 8 | F-TERM-170 | P3 | 失败 agent 的行不要显示别人完成的统计 |
| 9 | F-TERM-150 | P3 | 徽标指向实际认领的 agent，跨工作区行显示工作区名 |
| 10 | F-TERM-155 | P3 | 退出接管后能看到完整过程 |
| 11 | F-TERM-168 | P3 | 筛选面板折叠（用户需求） |

**已定的取舍：**

- **F-TERM-139：** 剔除 `CLAUDECODE`、`CLAUDE_CODE_*`、`CLAUDE_PID`、`CLAUDE_EFFORT`。OMT 自己通过 `interactive_env` 设置的变量（如 `CLAUDE_CODE_NO_FLICKER`）必须保留，所以要先剔除、后注入。
- **F-TERM-149：** 只改工具描述或拒绝信息，**不要扩大主 agent 凭据的读取范围**。F-TERM-113 的决定是收紧跨工作区边界，这里不能反向放开。
- **F-TERM-169：** 行内允许换行显示完整错误，或在详情面板显示完整 `failureDetail`，二选一。现有 `title` 悬停保留。详情面板目前只显示 `failed · 5.3s`。
- **F-TERM-170：** 行内统计只计本 exec 认领的项（`executorActor` 以 `/exec:<execId>` 结尾）。F-TERM-147 的「完成 1」和 F-TERM-146 的「未认领」判定不能回退。
- **F-TERM-168：** 折叠按钮放在筛选区。
  - 折叠时隐藏类型、状态、Archived、排序这些胶囊，只留新建按钮、`# ID`、P0–P3。搜索框不在用户截图的范围内，保持显示。
  - 默认展开，折叠状态随现有 filter bag 持久化。
  - 折叠后被隐藏的筛选仍然生效。如果有筛选不是默认值，折叠按钮上要有标记，否则用户看不出列表为什么变少。

---

## 批次 2：U14 claude 子 agent

按计划 U14 做，补充三点：

1. **模型报错：** claude 的 `result` 事件带 `is_error` 时，要走和 F-TERM-145 相同的路径：exit 0 也判 failed，`failureDetail` 脱敏并限长。需要 adapter 单测和假脚本 e2e。
2. **未认领判定：** F-TERM-146 的探针要对 claude worker 同样生效，加一条 e2e。
3. **F-TERM-136 一起修：** 交互 exec 的 `binaryArgs` 要登记实际 argv，不能是无人值守那套参数。U14 会让两套参数都真正被使用，这时最容易分清。

---

## 当前优先：U16–U19 Codex 主 harness

当前目标是让用户在 OMT 中选择 Codex 作为主控，派发、查询输出、停止已有 harness 的子 agent，并在重连和恢复后继续管理它们。不是更换仓库开发工具，也不要求先完成 Codex worker。

1. **U16：交互验证与契约定案。** 已由用户明确授权的验收 session 完成 2026-11-17 隔离实测（Codex CLI 0.169.0），见 [U16 记录](2026-11-17-codex-master-u16-validation.md)与台账 §147。CM1–CM3、CM5 的外部契约已定案；首轮 CM4 的并发和连续两次恢复通过，但 hook 不覆盖提交前引用；后续协议方案及新的集成门禁见下文更新。CM6 只有 PTY 字节输入证据。旧 headless C0 不替代本轮结果，本轮授权也不改变其他实现 session 的真实账号边界。
2. **U17：主控启动与 MCP。** 复用 C1 的通用设施和既有 master 身份校验，先加 mode/role 能力闸门，再注册 Codex 主控。暂不开放 Codex worker 或接管；不能把默认白名单当成能力闸门。
3. **U18：会话跟踪与恢复。** 精确保存会话引用，连续两次恢复保持同一 agent 和子 agent 关联；缺失/歧义时明确失败，不能猜最近会话。
4. **U19：派发与生命周期验收。** 真 daemon/CLI/shim + 假 harness 自动化，随后授权环境下用真实 Codex 主控派发 Pi，覆盖完成、失败、停止、桌面重连和主控恢复。按 2026-11-22 用户调整，真实 Claude 与第二种真实 worker 要求先从本轮门禁排除。

**U17 已完成（2026-11-17，实现提交 `1ecd262`）**：能力闸门、执行面 supervisor、认证 WS→stdio 桥、MCP/context 与假 Codex 的真 CLI/shim 集成已落地。正式评审 8 项全部修复，并修复复验发现的清理期间 shim 死亡竞态。最终 Rust workspace 732 passed / 0 failed / 5 ignored，根 TS 447/447，桌面 460/460；build/typecheck/clippy/fmt 与 daemon 链接隔离检查通过。设计、逐批证据和边界见 [U17 工作进度](2026-11-17-u17-work-progress.md)及台账 §149。U18 的后续完成状态见下文；U19 真机验收尚未进行。

**U18 已完成（2026-11-17，实现提交 `a636f7b`）**：当前引用与持久能力分开记录；按认证连接关联选择响应，精确预检通过后预约目标并等待旧 shim 死亡/finalize，再创建同 agent 的新 Master exec。连续两次恢复、原有子 agent 查询/停止、空会话和歧义拒绝均有真 CLI/shim + 假 harness 覆盖。正式评审四项全部修复，额外 UI stale 投影回归也已修复。最终 Rust workspace 760 passed / 0 failed / 5 ignored，Codex 集成 28/28，桌面 462/462，build/typecheck/clippy/fmt 和链接隔离通过。逐批证据见 [U18 工作进度](2026-11-17-u18-work-progress.md)及台账 §150。

**U19 进展（2026-11-19）**：真 CLI/daemon/shim 已覆盖四种假 worker、派发策略、断线重连、连续恢复和 shim 突然退出后的精确恢复。桌面已修正 Codex 的 Shift+Enter 编码。下次从[工作进度](2026-11-19-u19-work-progress.md)和[真机操作单](2026-11-19-u19-live-acceptance.md)继续真实 Codex、Claude、Pi 及中文输入法验证。

**同日后续更新**：§148 与 [CM4 后续调查](2026-11-17-codex-master-cm4-followup.md)已验证专属 app-server 协议可以在首次提交前识别新建、`/new`、`/resume`；空会话在 server 退出后仍不可恢复，须失败可见。推荐每 exec 专属 server + 原生 TUI，由执行面监督，按连接关联响应、排除 ephemeral 与预读；最终接入须使用实测生效的 loopback WebSocket 鉴权组合，不能将未鉴权 Unix socket 当作主控隔离。

U17 已收口专属 server 的监督、鉴权与退出语义：已验证身份的 supervisor 单次解析配置，独立 token 只交给 TUI，桥接到私有 stdio，退出后清理整个 exec；真实 CLI/shim + 假 Codex 已覆盖身份与生命周期。首轮 `--no-daemon` 直启只保留作历史验证基线，不能替代最终组合的真实 CM1–CM5 复核。ConfigArgs、required MCP、显式环境传递和交互审批仍须 U19 实机确认。首跑上下文走 `developer_instructions`，受验证 SessionStart hook 仅补上下文，不绕过 hook trust。U18 已实现当前引用/可恢复状态、切换和重试；恢复入口仅接受当前已确认的精确引用，预检拒绝不停止原执行。辅助响应省略 ephemeral 字段的兼容假设、预检实际不启动 MCP/hooks、故障对账后恢复仍须 U19 复核。U19 前补真实 IME、桌面粘贴/拖入、resize 和对应按键适配。

共享路径若需要 C2 已知修复，保留 F-TERM 编号并只提前必要部分；§146 的 F-TERM-217–223 不因调整优先级自动关闭。当前不进行 xterm 专项重写，也不改变 F-TERM-172 的全局审批取舍。

## 批次 3（顺延）：U14A codex 子 agent

U14 已在台账 §140 收口。U19 后继续 `docs/plans/2026-11-01-2311-feat-codex-harness-plan.md` 的剩余工作，C2 §146 的修复与复核见台账 §155；C3/C4 复用主控阶段先交付的描述符和注入，不覆盖已验收的主控能力。

C0 已有 2026-11-02 的历史结论，C1 已收口；C2 已修复并通过最终回归／审查（`40dfb8e`，台账 §155）。主控有独立 U16 验证，不能以 C0 已通过替代。

## 批次 4：U15 其余 harness 主 agent

计划要求 spike 优先，而 spike 需要真实 harness 和 GUI，超出上面的工作约束。所以这样分工：

1. 实现 agent 读代码和计划，写一份 spike 清单，放在 `docs/plans/`。对 pi、omp、opencode 分别列出要验证的项：会话预分配、发现和恢复、Shift+Enter、MCP 注入、闪烁，每项写明操作步骤和判定标准。
2. **写完清单就停下**，由用户跑。不要先写实现。
3. 用户把结论追加到计划的 Sources 一节后，再按计划定案和实现。没通过的 harness 在「打开终端」里置灰并注明原因，不阻塞其他 harness。

实现时一并处理：

| 编号 | 内容 |
|---|---|
| F-TERM-116 | pi 交互式与 `--approve`；opencode 接管的残留部分 |
| F-TERM-119、120、126、127、129 | 第 99 节定下并入 U15 的项，先读台账确认哪些部分还开着 |
| F-TERM-134 | 补「响应阶段失败 + 写操作只重连、不重放」的行为测试，修桌面单测的环境变量竞态 |

非 claude 主 agent 也要受 F-TERM-113 的列表限制，并且要有对应的 e2e。

---

## 不在本次范围

不要顺手改。如果和改动有冲突，写进 findings log，由用户决定。

- **F-TERM-172：** auto mode 下主 agent 的 `exec__start` 被拦截。是否由 OMT 自动放行是权限决策，等用户决定。
- **F-TERM-141、142：** 代码在 xterm 调研范围内。
- **其余 open 或 partial 项：** 阶段 B 的 PTY 测试缺口与边缘问题（如 F-TERM-44、52、64、65、82、92），以及 F-TERM-111、117、118、124、125 的测试补强。

## 完成后交给用户验收

实现 agent 不运行 GUI。下面这些由用户在 `~/omt-accept-bc/` 环境里操作，再回到验收 session 核对：

1. **批次 1：** 打开 claude 主 agent 没有 hook 报错；筛选面板折叠和恢复正常；失败详情看得全；重复派发同一 run 后，失败行的统计正确。
2. **U14：** 主 agent 派发一个 claude 子 agent，查看它的只读 transcript；用不可用的模型派发，显示 failed 并写明错误。
3. **U14A：** 主 agent 派发一个 codex 子 agent，查看只读 transcript；用不可用的模型派发，显示 failed 并写明错误；记录 codex 版本。
4. **U15：** 每个通过 spike 的 harness 走完计划 Verification Contract 的手工清单，并记录 harness 版本。

**当前先验收 U16–U19：** Codex 主控的启动、OMT 工具发现、跨 harness 派发/观察/停止、权限拒绝、后台继续、重连、连续恢复和双会话隔离。按主计划 U19 保存实际证据；Codex worker/接管在未验收时仍拒绝。
