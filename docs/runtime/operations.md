# 运行与运维（operations）

## 安装后自查

```sh
omt --version            # 应为 'omt <workspace 版本>'（KTD1）
omt doctor [<home>]      # 在线前导 + 离线深度探针
omt daemon-status        # descriptor/代际/pid
```

## doctor 在线前导（U7/R10）

`omt doctor` 先输出观察性 runtime 段（**不**取任何锁）：

```json
"runtime": {
  "descriptorFound": true,
  "daemonVersion": "0.2.0",
  "cliVersion": "0.2.0",
  "match": true,
  "generation": 3
},
"adminGrants": { "totalEntries": 2, "deadPidEntries": [] }
```

- `match: false` → brew/install.sh 升级后旧 daemon 仍在跑：空闲退出后
  下次 spawn 自然换代，或 `omt daemon-stop` 后由任一客户端拉起。
- `match: "unknown"` → 握手失败或缺版本字段；不报错、退出码 0。
- 活跃 daemon 服务时深度离线探针让位（note + refusal 字段，退出码 0）；
  无 daemon 时离线探针照常（cohorts/orphans/schemaTooNew）。
- `deadPidEntries`：admin-grants 中嵌死 pid 的条目（命名空间
  `<prefix>:<pid>` 解析）——清理提示。

## 常见运维动作

| 场景 | 动作 |
|------|------|
| daemon 未运行 | 任一客户端自动拉起（discover-or-spawn）；或 `omt daemon-start` |
| 升级后版本漂移 | `omt doctor` 看 `runtime.match`；`daemon-stop` 换代 |
| home 未被收录 | DSH/桌面自动 declare（U5/U6）；旧 daemon 提示升级 |
| ts-bridge 占用 | `omt takeover <home>`（显式，绝不自动） |
| `QUOTA_EXCEEDED`，规则为 `open-homes` | 按需调整 `daemon.json` 的 `limits.maxOpenHomes` 后重启 daemon |
| `QUOTA_EXCEEDED`，规则为 `idempotency-table` | 已有命令仍可重放。保留旧记录。确需新重试键时核对磁盘余量，按需提高 `limits.maxIdempotencyEntries` 后重启。单独重启不会清空记录 |
| CLI / MCP 派发被拒 | `omt exec policy` 看生效值与来源（default / file）；桌面端「设置 → 派发策略」改 |

从 v0.7.0 起，普通编辑不会因历史去重记录达到上限而被拒。旧版本已经写入的记录无法可靠区分由谁指定命令 ID，升级时全部保留。不要手工删除 `operations` 或 `journal` 记录来释放配额，删除后可能重复提交或无法恢复。详见[写入恢复与重放](protocol.md#写入恢复与重放)。

## 本地工具与派发策略（exec 子项目 2）

`omt` 的本地工具动词（读操作不经 daemon 往返；派发受
`<runtime-dir>/exec/policy.json` 约束，详见下节）：

```
harness list
harness models <harness>
exec start  --harness H (--node ID | --run ID) [--model M] [--agent AGENT_ID]
            [--parent AGENT_ID] [--max-duration SECS]   (home: global --home PATH|ID)
exec stop   <execId>
exec status <execId>
exec list   [--all-homes]
exec tail   <execId> [--since SEQ] [--limit N]
exec policy
```

### 派发策略（`<runtime-dir>/exec/policy.json`）

- **文件与默认值**：缺省为 `allowFromCli: true`、`allowFromMcp: false`、
  `harnesses: ["pi","omp","opencode","claude"]`、`workspaces: "homeWorkspaceOnly"`、
  `maxConcurrent: 4`、`maxDurationSec: 1800`、`approvalMode: "inherit"`。文件
  存在但无法解析或含未知字段 = **fail closed**：CLI / MCP 的派发一律
  `POLICY_INVALID` 拒绝；桌面端派发不受影响。调用方请求的 `maxDurationSec`
  只能收紧（min(请求, policy)），不在白名单的 harness 一律拒绝。
- **停止不受 policy 约束**：`exec stop` 不检查 `allowFrom*` 与文件有效性——
  拒绝启动是安全方向，拒绝停止反而危险（关掉派发后仍要能停掉失控执行）。
- **CLI / MCP 直接派发采用无人值守模式。** OpenCode 使用 `--auto`，OMP 使用
  `--approval-mode=yolo`。Pi 后台启动固定带 `-p --approve`，即使没有独立的
  自动批准开关也必须按无人值守处理。只在可信工作区授权。普通 CLI / MCP
  直接派发不显示桌面的确认对话框。`approvalMode: "inherit"` 表示调用方
  无权放宽审批策略。
- **派发开关按调用方生效**。普通 MCP 客户端使用 `allowFromMcp`，普通 shell
  调用 `omt exec start` 使用 `allowFromCli`。要停用已验证主控的派发，
  在桌面设置中关闭「允许内嵌终端主 agent 派发」。两款桌面共享这个总开关。
  主控派发还会核对 Tauri 图标栏中的目标工作区。仅用 NSH 手动打开工作区不会
  授予主控派发权限。遇到拒绝时查看具体原因，逐项核对工具白名单、工作区、
  并发上限和开关。
- **workspace 限制**：CLI / MCP 派发只允许目标为 workspace 内 `.omt` 的
  home；全局 home（handshake `kind: "global"`）或 workspace 根等于用户主
  目录时拒绝（`POLICY_DENIED`，field `workspaces`）。
- **被派发的 agent 不能再派发或停止**：shim 注入保留环境变量
  `OMT_EXEC_ID=<execId>`；带该变量的进程里 `exec start` / `exec stop` 均
  被拒（field `nestedDispatch`），`omt mcp` 注入桥不暴露任何本地工具。
- **威胁模型**：policy 约束的是经 omt 自身工具面（CLI / MCP）行事的
  agent，属**纵深防御而非安全边界**——同一用户的进程（包括手握 shell 的
  无人值守 harness 或主控）仍可清除环境变量、直接改写 runtime dir 下的
  `policy.json` / `admin-grants.json`。

## Codex 主控验收

桌面端在 Harnesses 设置中启用 Codex 和要派发的 worker，在工作区打开 Codex 终端。经执行面验证的主控由派发策略中的 `terminalMasterDispatch` 授权。该开关即时生效，普通 CLI/MCP 的 `allowFromCli`、`allowFromMcp` 适用于其他调用方。worker 白名单、并发、时长和目标工作区限制继续生效。

主控通过 MCP 工具 `exec__status` 查看状态，用 `exec__tail` 读取输出。判断工单是否完成时核对 run item 的认领、报告和最终状态。关闭桌面后可重新连接仍在运行的终端。需要重启主控会话时使用「恢复会话」，执行面会先校验当前 thread 已保存，再停止旧执行。刚执行 `/new` 的空会话可能尚未保存，界面会给出原因并允许重试。恢复后仍可管理原来的子 agent。

Codex 交互主控已通过 U19 的真实 Codex/Pi 派发、恢复、停止及权限限额验收；版本与证据见 [U19 工作进度](../plans/2026-11-19-u19-work-progress.md)。本轮排除真实 Claude；Codex worker 和接管仍未开放。

并发限额只统计 headless 执行，交互主控不占名额。主控派发仍要求目标工作区保留在桌面图标栏；移出后必须加回才能派发。时长请求只能收紧策略上限，到期记录 `maxduration`，手动停止记录 `user`；停止后应同时核对 Run item 的认领释放，不能仅凭 exec 结束判断工单完成。

## 已知约束

- **UDS sun_path 上限（约 104 字符）**：runtime dir 路径过长会导致
  daemon 在 socket bind 阶段失败。测试与沙箱环境使用短路径（如
  `/tmp/omt-*`）；深层 `$TMPDIR` 前缀 + 长标签会触限（U6 实施期实测）。
- 空闲退出：无活跃连接且无订阅者时按 `daemon.json` 的 quiet 期退出；
  订阅保活抑制退出（U5）。
