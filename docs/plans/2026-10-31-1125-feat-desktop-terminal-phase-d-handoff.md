# 阶段 D 与验收遗留任务

本文交给实现 agent。目标分四批：修掉 B/C 验收留下的问题，做 U14（claude 子 agent），做 U14A（codex 接入，2026-11-01 追加），做 U15（pi / omp / opencode 主 agent）。

- 分支：从 `feat/desktop-terminal-phase-c` 的 `a7ea84e` 新建 `feat/desktop-terminal-phase-d`。B、C 的 PR 由用户另行处理，不要动这两个分支。
- 需求与设计：`docs/plans/2026-10-25-0113-feat-desktop-embedded-terminal-plan.md`，U14、U14A、U15 按单元标题查找。
- 问题原文：`docs/plans/2026-09-06-1245-review-desktop-agents-dispatch-findings-log.md` 的台账。动手前先读对应行，本文只写取舍。

| 批次 | 内容 | 完成后 |
|---|---|---|
| 1 | 验收遗留的 11 项 | 停下，等 review |
| 2 | U14 | 停下，等 review |
| 3 | U14A：codex 接入，见 `2026-11-01-2311-feat-codex-harness-plan.md` | 每个单元完成后停下，等 review |
| 4 | U15：先写 spike 清单，由用户跑完再实现 | 清单写完就停下 |

每项一个独立提交，按表内顺序做。

## 工作约束

- 不要启动真实 harness（claude、pi、omp、opencode，连 `--help` 也不行），测试用假 harness。
- 不要运行 GUI，也不要在测试套件之外运行 `omt` 或 `omt-daemon`。
- 不要碰 `~/.omt`、`~/.omt-stable`、`~/omt-accept`、`~/omt-accept-bc`。Rust 测试用全新的空临时目录，运行时清掉继承的环境：`env -u OMT_RUNTIME_DIR -u OMT_HOME cargo test ...`。
- 不要改 `TerminalPane.tsx` 和 `terminalCache.ts`，xterm 由另一个 session 在调研。唯一例外是 U15 计划点名的 `terminalKeymap.ts`。
- 不要推送，不要开或合并 PR。
- 协议以 `schema/*.schema.json` 为准，生成的 bindings 不要手改。
- 代码注释和既有风格保持一致：中文注释，带 finding 编号。

## 共同的完成标准

- 每项先写失败的测试，确认失败后再改。提交说明里写明修复前的失败现象。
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

- 在 findings log 的台账里，把对应行改成 `fixed` 并写上 commit；在日志末尾追加一节（从 §110 开始），说明改了什么、测试结果、哪些没做。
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

## 批次 3：U14A codex 接入

U14 已在台账 §140 收口。按 `docs/plans/2026-11-01-2311-feat-codex-harness-plan.md` 执行，单元、验收规格和约束都以该文档为准。

spike（C0）由用户或验收 session 运行。S2、S5、S6 通过、结论写进该文档之后，实现 agent 才开始写代码。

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
