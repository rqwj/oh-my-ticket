# Oh My Ticket 旧计划复核与 v0.7.0 交付顺序

2026-12-25 · 范围为 Apple 芯片 Mac 上的个人开发工作流。发布前的判断依据是版本、代码入口、测试和实际验收记录。旧文档中的勾选和问题台账不会单独证明某项功能已经开放。

**建议以 v0.7.0 为新的稳定基线。** GitHub 与 npm 的上一正式版是 v0.6.5。源码版本 0.6.6 覆盖了多轮本地迭代，不能用版本号判断功能差异。基线合并后先把一个 GitHub Issue 可靠地关联到一张本地票，再交付本机确认后的一次派工，随后决定是否让 OMT 管理本项目。默认安装的运行时、开发源码和验收产物始终分开。

## 从哪些版本比较

| 起止点 | 可以复核的事实 | 交付判断 |
| --- | --- | --- |
| `v0.6.5` → `185d3b2` | 174 个提交。主线已合入 [#9](https://github.com/rqwj/oh-my-ticket/pull/9)、[#10](https://github.com/rqwj/oh-my-ticket/pull/10)、[#11](https://github.com/rqwj/oh-my-ticket/pull/11) 和 [#12](https://github.com/rqwj/oh-my-ticket/pull/12)，覆盖桌面派发、执行面抽离、Run 租约以及工作区入口 | 已在主线，需纳入本次发行差异 |
| `185d3b2` → `fe93d4c` | 206 个提交。涵盖终端 B、C、D 和 Codex 候选验收 | 保留提交历史，复核生产能力开关，不按提交量推算完成度 |
| `fe93d4c` → 本次发行变更 | NSH 客户端、Rust 桥接、共享日志、兼容性修复、发包和测试 | 原生桌面进入独立安装包，Tauri 继续作为默认入口 |

```sh
git rev-list --count v0.6.5..185d3b2
git rev-list --left-right --count 185d3b2...fe93d4c
git log --first-parent --oneline v0.6.5..185d3b2
git diff --stat fe93d4c..v0.7.0
```

最后一条用于发布后复核。发布前用候选提交代替 tag。运行时数据、临时检验样本和本机私有计划不构成发行输入。

## 旧计划的实际落点

| 计划 | 已有证据 | 本版边界与下一步 |
| --- | --- | --- |
| [最初的 DSH 计划 M0–M6](../../EXECUTION-PLAN.md) | DSH 入口、工具、树、详情、引用及插件归档已存在。原 TS 数据核心已迁至 Rust。见 [协议](../../schema/)、[客户端](../../packages/client-ts/) 和 [DSH 适配](../../src/) | 保留产品行为。早期文件清单按历史记录阅读，不重建第二套数据核心 |
| [多端运行时与分发](2026-08-25-2209-feat-multi-surface-runtime-desktop-distribution-plan.md) | SQLite 与 Markdown、daemon、CLI、MCP、Tauri 和 npm 平台包已有共享路径。见 [配置](../runtime/config.md) 与 [分发](../runtime/distribution.md) | daemon 不能链接执行面。CLI、桌面 sidecar 和平台包应取自同一归档。发布矩阵仍限 macOS arm64 |
| [终端 A–C，U1–U13](2026-10-25-0113-feat-desktop-embedded-terminal-plan.md) | 工作区、PTY、分离与重连、主控授权、子任务和接管已落地。`0894d77`、`1865a53` 对应工作区限制与回归。见 [PTY](../../crates/omt-runtime/tests/exec_pty.rs) 和 [主控派发](../../crates/omt-runtime/tests/exec_master_dispatch.rs) | 接管取决于工具能力，不能把“能接入终端”视为自动拥有其它工作区的派发权 |
| [阶段 D 交接](2026-10-31-1125-feat-desktop-terminal-phase-d-handoff.md) | U14 Claude 后台执行和只读日志已有实现。U16–U19 的 [Codex 主控验收](2026-11-19-u19-work-progress.md)覆盖真实 Codex/Pi、恢复、停止和权限限额 | 后台模式与交互模式分别判断。U19 未覆盖真实 Claude，本次不扩大结论 |
| [U14A C5 候选](2026-12-01-codex-worker-c5-live-acceptance.md) | 特制 Codex 候选有实测。`b200f37` 增加回放，`fe93d4c` 收口 A6。A5 严格 home 元数据检查未通过，单列 `C5-FOLLOWUP-A5` | 保留 [Rust 能力限制](../../crates/omt-harness/src/harness.rs)。正式版只开放 Codex 交互主控。worker 与接管需单独决策和验收 |
| [NSH](../../apps/desktop-nsh/README.md) | AppKit 窗口、工单与批次、日志、模型选择、终端、[桥接](../../crates/omt-nsh/)与解压冒烟 | 同版并行分发。Agent 绑定、接管裁决、完整配置、通知和插件安装继续用 Tauri。模拟工具验收不外推到所有真实账号 |

## 稳定版放行条件

- **兼容性**　在专用 HOME、全局库、项目库和运行目录导入旧版样本。旧 CLI 创建父子节点、笔记和待执行 Run，换新 daemon 继续认领、汇报，重启再读。核对 ID、层级、正文、进度和旧客户端可读性。该演练不证明跨版迁移活跃 shim 安全。升级前应完成或明确停止活动执行。
- **正确性**　断线后只重放安全读取。未知写入先重新读取实际结果。检查失效工作区、并发接管、授权拒绝、失败、取消和退出清理。凭据不得进入历史日志。使用本地模拟工具，不以未授权的真实模型调用代替回归。
- **双桌面**　分别运行 Rust 工作区、根前端和 Tauri 套件。运行 NSH 无界面与 AppKit 测试，解压 ZIP 在临时 HOME 启动，交叉验证 CLI 和桥接读写。核对架构、版本、签名和两个 sidecar 的来源。
- **发布**　检查 [CI](../../.github/workflows/ci.yml) 与 PR，对合并提交再次验收，之后才打标签。按[发布手册](../runtime/distribution.md)检查七项制品、GitHub 公开状态与两个 npm 包的实际结果。升级和回退都不覆盖正在使用的数据库。

### 候选包验收记录

以下记录来自 macOS arm64 上的隔离候选。表内的性能数字来自发现长测问题前的首轮短测。后续修复和复测见 [PR #13](https://github.com/rqwj/oh-my-ticket/pull/13)，公开包仍需单独复核。

| 范围 | 可复核结果 |
| --- | --- |
| 客户端 | 根项目 458 项、Tauri 493 项、NSH 无界面 17 项和 AppKit 窗口 1 项通过。窗口使用模拟 Pi。NSH 桥接程序 34 项通过，慢查询期间仍可处理终端控制 |
| 安装包 | 两个应用都通过 `codesign --verify --strict --deep`。Tauri 的 DMG 通过 `hdiutil verify`。两款应用分别在临时 HOME 拉起同版 daemon，内置 `omt`、`omt-daemon` 均与 CLI 归档逐字节一致 |
| 数据与分发 | 两条升级路径均保留层级、笔记和批次。离线安装拒绝校验失败的归档。临时 npm 项目可加载 DSH 插件并运行平台包中的 CLI |
| 运行时 | 10,000 条混合命令零失败。60 秒四客户端测试共 7,434 条命令，零失败，4 次版本冲突单列。交互请求 P95 为 63.35 毫秒。保留 100,000 条事件后，恢复 10,000 条增量耗时 52.3 毫秒 |

同一台机器还在执行构建与测试。吞吐和延迟仅用于核对仓库既有门槛。可用下列命令复跑短测，省略 `OMT_SOAK_SECONDS` 可运行默认 30 分钟持续测试。

```sh
OMT_SOAK_SECONDS=60 cargo test --locked --release --target aarch64-apple-darwin \
  -p omt-runtime --test bench_tier -- --ignored --nocapture --test-threads=1
```

### 长时间写入与恢复

短测无法覆盖一次重要故障。首轮 30 分钟测试在预置 202 个节点、成功更新 9,798 次后耗尽默认 10,000 条去重配额，此后发生 1,670,899 次失败。大量快速拒绝会抬高表面吞吐，不能用该轮吞吐衡量性能。

复核时用[小配额回归](../../crates/omt-runtime/tests/limits_matrix.rs)确认普通写入不再占用持久重试键，用[中断恢复测试](../../crates/omt-storage/tests/cancel_points.rs)分别检查准备、落盘、提交、清理中断和旧版记录。最后用原始默认配额重跑完整长测，以零非冲突失败为放行条件。不得通过删除既有重试记录或放大配额来通过测试。

### 复现升级演练

解开并核对两份 CLI 归档，每个目录内都需要配套的 `omt-daemon`。运行[独立升级脚本](../../scripts/upgrade-smoke.mjs)，传入两个 CLI 路径。

```sh
node scripts/upgrade-smoke.mjs ./omt-aarch64-apple-darwin-v0.6.5/omt ./omt-aarch64-apple-darwin-v0.7.0/omt
```

脚本只在临时项目中构造数据，用清空继承配置的子进程访问专用运行目录。发布准备阶段已分别从 v0.6.5 公开归档和 0.6.6 本地安装包演练至候选版。发布后应再用公开归档执行。旧 CLI 读取新 daemon 的结果不能代替数据库降级测试。

### 仍需跟进的旧事项

[问题台账](2026-09-06-1245-review-desktop-agents-dispatch-findings-log.md)中同一编号可能有发现、修正和复核多行。应结合后续章节和实际回归阅读。F-TERM-33 已在[两个租约释放调用点](../../crates/omt-exec/src/executor.rs)补测旧 spec。切回严格读取时，对账和强制释放两项测试都失败，恢复兼容读取后通过。仍需关注 F-TERM-87、91、97 的重连和并发接管。F-TERM-141 / 142 保留为终端界面专项。F-TERM-172 涉及 Claude 放行策略，不默认写入工作区授权。A5 独立复验不阻挡当前已开放的主控能力。

**U15 只准备实测清单。** 分别对 Pi、OMP、OpenCode 记录版本、临时工作区、是否可预分配或准确发现会话、断线重连、重启恢复、Shift+Enter、终端闪烁与高吞吐、MCP 是否仅注入本次执行、取消后清理、旧客户端是否失去写权。每项附实际结果和遗漏项。由获得授权的验收者分别验证，验证前不新增主控能力声明。

## 发布后依次推进

1. **单条 GitHub Issue 接入。** 限定已选仓库和合法父项。预览 URL 或短引用并排除 PR，人工确认后新建或关联已有 Ticket。并发与重试保持唯一，来源变化展示差异，解绑保留本地笔记。覆盖重启、重建、仓库改名、转移、失去权限和本地删除。验收在独立副本执行，自动 Run 数、进程启动数和 GitHub 写回数必须为零。
2. **本机确认后派工。** 支持从叶子票和手动刷新的收件箱预览任务。显示 Issue 版本、范围、工作区与基线、工具和验收要求。确认后仅对该票创建一次尝试和一个新单成员 Run。去重并复核失效条件，拒绝过期授权和重复启动。标签仅用于筛选。首次联动不接受远程指令，不自动公开结果。
3. **评估是否自用。** 先验证公开版可安装与回退、Issue 关联可恢复、派工仅接受有效的本地确认、正式环境和测试环境互不影响。由维护者决定是否用一张低风险票试行跟踪，保留原有 Git 和 CI 证据。未决定前不批量迁移、不自动派发。后续按本地候选、草稿 PR、经预授权的低风险修复逐级验收。跨机器协作与团队权限安排在单机可靠之后。

已安装产品只使用自己的程序和运行目录。开发阶段在独立源码副本生成候选。验证阶段从确认过的基线在另一份干净副本重建、测试。候选不能替换安装版、复用正式工单库或自行提升发布权限。
