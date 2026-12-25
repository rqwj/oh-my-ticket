# 阶段 B/C 手工验收后续修复

本文交给实现 agent。目标是修掉 B/C 手工验收（§100）留下的 6 个问题，修完后由用户在真实应用里复测。

- 分支：直接在 `feat/desktop-terminal-phase-c` 上继续，基线 `0342b54` 之后的最新提交。
- 问题原文：`docs/plans/2026-09-06-1245-review-desktop-agents-dispatch-findings-log.md` 的台账与 §100。
- 需求与设计：`docs/plans/2026-10-25-0113-feat-desktop-embedded-terminal-plan.md`（R29、KTD8、KTD13、KTD14）。

| 顺序 | 编号 | 优先级 | 一句话 |
|---|---|---|---|
| 1 | F-TERM-153 | P2 | 电脑重启后首次启动连到旧 socket，报 `Connection refused` |
| 2 | F-TERM-147 + F-TERM-151 | P2 | 列表行的 run 统计不刷新，跨工作区行串到本地同号 run 和工单 |
| 3 | F-TERM-145 | P3 | pi 模型报错但 exit 0，显示「正常退出」 |
| 4 | F-TERM-146 | P3 | worker 未认领就退出，run 悬空且无提示 |
| 5 | F-TERM-113 | P2 | 工作区移出列表后，主 agent 不得再往里派发（用户已决定） |

每项一个独立提交，按上表顺序做。F-TERM-146 依赖 F-TERM-145 的失败路径；F-TERM-113 改动最大，放最后。

## 工作约束

- 不要启动真实 harness（claude、pi、omp、opencode，连 `--help` 也不行），测试用假 harness。
- 不要运行 GUI，也不要在测试套件之外运行 `omt` 或 `omt-daemon`。
- 不要碰 `~/.omt`、`~/.omt-stable`、`~/omt-accept`、`~/omt-accept-bc`。Rust 测试用全新的空临时目录，运行时清掉继承的环境：`env -u OMT_RUNTIME_DIR -u OMT_HOME cargo test ...`。
- 不要改 xterm 相关代码（`TerminalPane.tsx`、`terminalCache.ts` 的渲染部分）。
- 不要推送，不要开或合并 PR。合并由用户完成。
- 协议以 `schema/*.schema.json` 为准，生成的 bindings 不要手改。本文的改动预计不涉及 schema。
- 代码注释和既有风格保持一致：中文注释，带 finding 编号。

## 共同的完成标准

- 每项先写失败的测试，确认失败后再改。提交说明里写明修复前的失败现象。
- 单测不能只靠 mock 证明。验收中两个 P1（F-TERM-152、F-TERM-154）都是因为 mock 或走了不同路径才漏掉的。涉及真实路径的项，用 `crates/omt-runtime/tests/` 的真二进制 e2e。
- 全部做完后跑：

```sh
env -u OMT_RUNTIME_DIR -u OMT_HOME cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cd apps/desktop && pnpm test && pnpm build
```

- 在 findings log 的台账里，把对应行改成 `fixed` 并写上 commit；在日志末尾追加一节，说明改了什么、测试结果、哪些没做。

---

## 1. F-TERM-153：重启后首次启动失败

**现象。** 电脑重启后第一次打开应用，顶部报 `endpoint connect: Connection refused (os error 61)`，左侧显示「还没有打开的工作区」。其实 daemon 不到 1 秒就起来了，切一下窗口焦点才恢复。

**根因。** 重启留下了旧 descriptor。`apps/desktop/src-tauri/src/daemon.rs` 的 `live_descriptor` 判定它已死，于是 `spawn_sidecar` 拉起新 daemon。但随后的 `omt_client::wait_for_descriptor`（`crates/omt-client/src/lib.rs:418`）只看文件存在，立刻返回旧 descriptor，enroll 连旧 socket 必然被拒。§39 在 `crates/omt-exec/src/daemon_link.rs` 修过同一问题（`wait_for_live_descriptor`），桌面端这条路径漏了。

**改法。**

1. 把「等存活 descriptor」下沉到 `omt-client`（判据：`pid_live` 且 `endpoint_live`），`daemon_link.rs` 和 `daemon.rs::spawn_sidecar` 共用，删掉 `daemon_link.rs` 里的私有副本。
2. 检查 `wait_for_descriptor` 其余的生产调用方是否有同样问题。测试里的 `common::wait_for_descriptor` 不用动。

**测试。** 在 `daemon.rs` 或 `omt-client` 写用例：目录里预置一份指向已死 pid 的 descriptor，延迟写入存活 descriptor，断言等待函数不返回旧值。

**顺带确认。** 同一轮启动的 daemon 日志里有 6 个 daemon 同时拉起（pid 3645–3649、3655），其中 5 个败在 `DAEMON_OWNS_HOME` / `DAEMON_PRESENT`。败者自行退出，看上去无害，但并发来源没有查明（`state.rs` 的 `with_session` 在锁内建立会话，不像是它）。修完后判断这是否自然消失；如果没有，写进 findings log，不要为此扩大改动。

---

## 2. F-TERM-147 + F-TERM-151：列表行统计错误

这两个问题在同一段代码里，一起改。

**现象。**

- F-TERM-147：Agent 8 完成了 TICKET-0001，行上却显示「完成 0 / 失败 0 · 未认领任何项」。主 agent 派发的子 agent 一出现就拉统计，那时 run 还没推进，之后不再刷新，所以成功的 worker 几乎总被说成「未认领」。
- F-TERM-151：ws 的 Agents 页里，ws2 的子 agent（ws2 的 RUN-0001）显示的是 ws 的 RUN-0001 的统计；ws2 的 RUN-0002 在 ws 没有同号 run，统计整段空白。它们的工单标题也串了：显示 ws 的 TICKET-0006，实际执行的是 ws2 的 TICKET-0006。

**根因。**

- `apps/desktop/src/AgentsPanel.tsx` 的 run 统计 effect（`statsRef`、`pull`）按 `runId` 缓存，`if (!runId || statsRef.current[runId]) continue` 跳过已缓存项，running run 也永不刷新。
- 缓存键只有 `runId`，`store.ts` 的 `fetchRun` 只查 `activeHomeRef.current`，而 run 编号和工单编号都是每个 home 各自计数。
- `renderRow` 的 `nodeTitle` 用本地 `titleById` 查跨工作区子 agent 的 `nodeId`。

**改法。**

1. `fetchRun` 增加可选的 `homeId`，缺省仍取当前 home，`RunsPanel` 不受影响。
2. 统计键改成 `${homeId}/${runId}`。需要一起改的使用点：`awaitingItems` 循环、`refreshStat`、`confirmGateItem` / `rejectGateItem`、`activeClaimed` 汇总、`selectedStat`、`renderRow`。`awaitingItems` 必须保留每项所属的 home，裁决不能发到错误的 home。
3. 跨工作区行用自己的 `homeId` 拉统计，来源是 `crossHomeChildren` 的 `homeId`（`renderRow` 的 `foreignHome`）。拉取失败（home 未打开、不在范围内）时保持空白，这是既有的「统计失败留白」语义，不要报错。
4. 跨工作区行不用 `titleById`，改用 `stat.items` 里对应 `nodeId` 的 `title`，取不到就不显示标题。
5. 刷新：为每个 run 记录一个签名（该 run 下各 agent 最新 exec 的 `execId:status` 拼接），签名变化时重拉。这样 worker 退出后一定会更新。不要加定时轮询。
6. `run/list` 兜底扫描（U14）对 running run 也要按同样的规则刷新，不能再被缓存挡住。

**测试（`apps/desktop/tests/agents.spec.tsx`）。**

- 同一 run：先返回 pending，agent 转 exited 后返回 done，且 `executorActor` 匹配，断言行上是「完成 1」且没有「未认领任何项」。
- 跨工作区子 agent 与本地 run 同号：断言 `fetchRun` 以子 agent 的 `homeId` 调用，行上是它自己的统计。
- 跨工作区子 agent 的 `nodeId` 与本地工单同号：断言不显示本地标题。
- `fetchRun` 对跨工作区 home 拒绝时，行上留白、不报错。

---

## 3. F-TERM-145：模型报错却显示正常退出

**现象。** pi 默认模型不可用时，最后一条 assistant 消息 `stopReason: "error"`，`errorMessage` 是 `OpenAI API error (400): ... model_not_found`，随后 `agent_settled`，进程 exit 0（`exec-37533-1`，5.7 秒）。exec 落档 `exitCode 0`、`failureDetail null`，界面显示 exited，用户和主 agent 都看不出原因。

**真实事件形状**（来自 `exec-37533-1.jsonl`）：

```json
{"type":"agent_end","messages":[ ..., {"role":"assistant","stopReason":"error","errorMessage":"OpenAI API error (400): ..."}],"willRetry":false}
{"type":"agent_settled","aborted":false}
```

**根因。** `crates/omt-harness/src/adapters.rs` 的 pi 族解析不看 `stopReason`；`crates/omt-exec/src/executor.rs` 的 `classify` 只凭退出码、信号和起动窗判定。

**改法。**

1. pi 族解析在 `agent_end` 时提取结论：`messages` 最后一条 assistant 消息 `stopReason == "error"` 且 `willRetry` 不为 true 时，产出错误摘要；后续出现成功的 `agent_end` 要清除它（同一进程可能重试后成功）。`stopReason` 为 `aborted` 不算失败。
2. 通过 `spawn_reader` 把结论记到 `ExecSession`，`classify` 在 `code == 0` 时据此返回 `Terminal::Failed(detail)`。优先级保持：停止 / 信号在前。
3. `detail` 必须走现有脱敏（同 `sanitize_stderr_tail`）并限制长度，`errorMessage` 可能带请求内容。
4. 只影响 headless。交互式走 `shim.rs` 自己的分类，不要动。
5. omp 是 pi fork，schema 相同，一起覆盖。opencode 不在本项范围。

**先确认的点。** `apps/desktop/src/agentUi.tsx` 的 `describeFailure` 对这类 detail 的呈现：既不能说成「执行进程异常退出」，也不能丢掉 `errorMessage`。如果不合适，一并调整。

**测试。**

- `adapters.rs` 单测：用上面的真实形状，覆盖 error、`willRetry: true`、先错后成功、aborted。
- `classify` 单测：exit 0 + 错误结论 → Failed；有 stop_reason 时仍是 Killed。
- 真二进制 e2e（`crates/omt-runtime/tests/`）：假 pi 输出这两行后 exit 0，断言 agent 为 failed 且 `failureDetail` 含错误信息。

---

## 4. F-TERM-146：worker 未认领就退出，run 悬空

**现象。** worker 在 `run__claim` 之前退出后，RUN-0001 仍是 `running`，TICKET-0001 的 item 停在 `pending`，没有执行者，也没有提示。验收时靠主 agent 再派一次、复用该 run 才完成。

**改法。** 不改变 run 状态，也不自动取消：保留 run 是有用的，重新派发可以复用。只把情况说清楚。

1. shim 收尾时，对 role 为 worker 且带 `runId` 的 headless exec：如果它是 `Exited`（未被停止、未失败），run 仍是 `running`，有 pending item，本 exec 没有认领过任何 item（`executorActor` 不以 `/exec:<execId>` 结尾），且没有其他活跃 exec 属于这个 run，就转成 `Terminal::Failed("worker 未认领任何项即退出，run 仍有待处理项；可重新派发复用该 run")`。
2. run 查询复用 shim 现有的连接（租约释放序列 `release`，在 `shim.rs` 里已经做 `run/get`），受同一个 `lease_timeout` 约束。查询失败时保持 `Exited`，不要因为查询失败把正常退出误判成失败。
3. 注意 `finalize` 与 release 的先后顺序。如果当前是先落终态再释放，需要调整或补写，但不能破坏 F-EXEC-10 / F-EXEC-15 的有界等待。

**不要误伤。** 这些情况必须保持 `Exited`：

- run 已完成；
- 并发 worker 已把 item 全部认领（`run__claim` 返回 `claimed: false`）；
- 本 exec 认领过 item 后才退出；
- 用户主动停止。

**测试。** 真二进制 e2e，用假 pi：覆盖不认领退出 → failed，以及上面前三种不误伤的情况。第 3 种需要假 harness 实际走 MCP 认领，参考 `exec_master_dispatch.rs` 里 `worker_dispatched_through_mcp_stops_on_request` 的 MCP 驱动方式。

---

## 5. F-TERM-113：不向已移出列表的工作区派发

**用户决定（2026-10-30）。** 工作区从图标栏列表移除后，主 agent 不再往里派发。R29 的口径取「图标栏」，KTD13 的 known-homes 只用于解析路径。

**难点。** 图标栏列表只存在 webview 的 localStorage（KTD14，`omt-desktop-workspaces`），而派发在 `omt mcp` 进程里判定，读不到它。

**当前行为（§100 第 13 项）。** ws2 移出列表后，`exec__start` 仍被接受，新建 run，子 agent 跑完。原因有两条路径：daemon 还开着 ws2 时走 `resolve_home` 的 `served` 分支；没开时走 KTD13 的 known-homes 声明分支。

**改法。**

1. **镜像文件。** 新增 `<runtime>/exec/rail.json`，内容 `{"paths": ["<home 目录>", ...]}`。用 `omt_harness::atomic_json` 加锁并原子写，写法参照 `crates/omt-exec/src/desktop_settings.rs` 的 `save`。按**路径**匹配，不按 homeId：列表条目的 homeId 可能在重新声明后变化，也可能为空（见 `workspaceList.ts` 与 `store.ts` 里 `fresh.homeId` 的更新）。比较时两边都做 `canonicalize`。
2. **桌面端同步。** 新增 Tauri 命令写 `rail.json`，在 `store.ts` 用 effect 监听 `state.workspaces`，工作区初始化完成后（`workspacesInitRef.current` 为真）每次变化都写。
   - 必须覆盖 `initializeWorkspaces` 首次迁移的路径，那条路径不经过 `updateWorkspaces`。
   - localStorage 损坏时（`storageBrokenRef`）`state.workspaces` 仍是有效列表，照常同步。
   - F-TERM-3：`daemon_homes` 拉取失败时不初始化，也就不能写空列表。
3. **派发判定。** 在 `crates/omt-exec/src/local.rs` 的 `resolve_home` 里，只对已校验的 master（`master.is_some()`）生效，**在声明之前**判定（沿用 §49 Q-13 的「先判后声明」，被拒的请求不能在 daemon 里留下已登记的 home）：
   - `served` 分支命中时用 `home.path` 判定；
   - KTD13 分支用 `known_home_path_of` 的结果判定。
4. **拒绝语义。**
   - 走 `POLICY_DENIED`，`details.field` 用 `railWorkspace`，文案写清楚工作区名和处理办法，例如：`工作区 ws2 不在桌面端列表中，主 agent 不能向它派发——请先在图标栏加回该工作区`。
   - 主 agent 自己所在的工作区被移除后，同样拒绝。
   - `rail.json` 缺失或损坏时拒绝（fail closed），文案说明需要打开桌面端。主 agent 只由桌面端拉起，正常使用时文件一定存在。
5. **范围之外。** 非 master 的 CLI / MCP 派发、用户在桌面端的派发、接管、恢复会话都不受影响。已在运行的子 agent 不受影响。移除前已派出的子 agent 上「工作区不在列表中」的标注保留。
6. **文档。** 在计划文档的 KTD13 和 R29 处记录这个决定，让设计与实现一致。

**测试。**

- `local.rs` 单测：路径在列表内放行；不在列表内拒绝，`field` 正确；文件缺失和损坏都拒绝；非 master 不受影响；路径经符号链接时仍匹配。
- e2e（`exec_master_dispatch.rs`）：
  - 已开 home 不在列表 → 拒绝，没有新 run、没有新 agent；
  - 未开 home 不在列表 → 拒绝，且 daemon 没有声明它（断言声明没发生）；
  - 加回列表后派发成功；
  - 主 agent 自己的 home 被移除 → 拒绝。
- 现有用例需要预置 `rail.json`：`seed_master_exec` / `enable_terminal_master_dispatch` 及 `local.rs` 的 master 用例。不要用「文件缺失时放行」绕过。
- `apps/desktop/tests`：列表增删、首次初始化都触发同步；初始化之前不写。

---

## 不在本次范围

其余 open 项不要顺手改：F-TERM-129、134、136、137、139–142、143(2)、144、149、150、155。如果修复时发现它们和本文的改动有冲突，写进 findings log，由用户决定。

## 修完后交给用户复测

实现 agent 不运行 GUI。下面这些由用户在 `~/omt-accept-bc/` 环境里操作，完成后回到验收 session 核对：

1. **F-TERM-153：** 重启电脑后首次打开应用，不再报 `Connection refused`，工作区正常显示。
2. **F-TERM-147：** 主 agent 派发一个子 agent，跑完后行上是「完成 1」，没有「未认领任何项」。
3. **F-TERM-151：** 跨工作区子 agent 的统计和工单标题都是它自己的。
4. **F-TERM-145：** 用一个不可用的模型派发 pi，agent 显示 failed，并写明模型错误。
5. **F-TERM-146：** 让 worker 不认领就退出，行上写明原因；再派发一次能复用该 run。
6. **F-TERM-113：** 重跑 §100 第 12、13 项。列表内的 ws2 能跨工作区派发；移出后被拒绝，错误提示加回工作区，且不产生新 run。加回后恢复。
