# Oh-My-Ticket (OMT)

![version](https://img.shields.io/badge/version-0.7.1-blue)
![tests](https://img.shields.io/badge/tests-root%20%2B%20desktop-brightgreen)
![platform](https://img.shields.io/badge/platform-DeepSeek%20Harness-purple)
![dsh](https://img.shields.io/badge/DeepSeek%20Harness%20tested-0.2.1--rc.2-blue)

**Oh My Ticket 是本地优先的工单与 Agent 执行工具。** 用默认 Tauri 桌面、NSH 原生桌面、CLI、MCP 或 DSH 插件访问同一个工作区。[下载 v0.7.1](https://github.com/rqwj/oh-my-ticket/releases/tag/v0.7.1) · [选择安装包和升级](docs/runtime/distribution.md) · [本版变化与限制](docs/releases/v0.7.1.md)

OMT 采用 `Epic → Story → [SubStory] → Ticket → [SubTicket]` 五级任务体系。
SQLite 存元数据与层级关系，Markdown 存正文。ticket 随项目走（`.omt/` 目录可直接进 git），
模型通过工具创建/推进，人通过三种可切换的 UI 展现方式浏览与管理；
run 机制支持把一批 ticket 交给模型批量执行，全程有状态机、进度与信任策略兜底。
DSH 插件启用后，完整 OMT 操作规范默认写入系统提示，不必先 load `omt` skill。
设置页可追加约定，并从已装 skill 勾选拆票 skill；实质性开发（新功能 / 重新对接 / 改造）以及提到 ticket / 拆任务 / 节点 id 时进入 OMT 阶段并 load 绑定 skill。

![image-20260819114848240](attachments/README/image-20260819114848240.png)

## ✨ 功能特性

### 三种展现方式，一键切换

同一份 ticket 树，三种外壳共享同一套过滤/排序/搜索交互：

- **左侧抽屉**：`shell.overlay` 浮层，顶部 OMT 按钮开合，宽度可拖拽记忆
- **浮窗**：自由拖拽移动、右下角缩放，位置尺寸持久化；浮窗激活时 OMT Tab 自动隐藏并回退 Chat
- **OMT Tab**：注册进会话视图环，与 Chat ｜ Trajectory 并列，可"弹出为浮窗"

### 完整的树交互

- 类型徽章（E/S/SS/T/ST）、状态点（归档空心化）、优先级信号条（P1–P3 渐强着色）
- 搜索、类型/状态/优先级多选过滤、优先级排序、编号显示开关；过滤器状态
  自动保存到工作区 `.omt/ui-filters.json`，刷新自动恢复，面板内一键重置
- 归档独立维度（与生命周期状态正交，归档只读）、折叠状态跨会话记忆
- 窄视口适配（<640px 抽屉全宽、拖拽把手退役）、键盘焦点环规范
- 变更即时推送：通过 DSH 认证的 SSE 通道（`/api/omt/events`）刷新视图

### 文档详情面板

- 选中节点即在右侧打开完整文档。支持旧版详情列的宿主保留原工具详情，其他 Web 配置使用独立浮层
- 标题/状态/优先级/归档操作、追加进度记录、相对时间展示
- 会话提供输入能力时，可用“执行”把 ticket 引用提交到对话。执行中显示状态并锁定面板操作

### 模型与 UI 双向联动

- `@` 输入触发器：引用 ticket 进对话（候选排序 + 状态着色）
- 输入框上方引用条、激活 ticket 状态条
- 每轮对话末尾自动展示"相关 ticket"列表（来源：`@` 引用 ∪ 工具调用 ∪ UI 操作）

### Workspace 归属

- 工作区根目录存在 `.omt/` 时 ticket 随项目走（可进 git），否则回退全局 home
  （插件 config > `OMT_HOME` > `~/.omt`）
- 创建 Epic 时弹窗选择归属；id 跨 home 全局唯一
- 树跟随当前会话的工作区自动切换

### Run 批量执行

把一批 Ticket/SubTicket 快照成有序 run，交给模型逐项认领、执行、如实报告：

- **item 状态机**：`pending → running → done / failed / blocked / skipped / interrupted`，
  另有信任策略态 `awaiting_confirmation`——非 report 的裸 done 需人在 run 详情确认或打回
- **续跑**：run 可 pause/resume，interrupted 项 retry 后重新入队；idle 续跑 nudge 自动提醒
- **UI 联动**：Runs 区块展示列表/详情/进度统计，树行"▸▸"一键加入 run；
  从 UI 触发「开始执行」会自动唤醒执行会话进入 claim 循环
- **执行上下文注入**：claim 成功即时读取祖先链（Epic → Story → SubStory → 父 Ticket）
  正文作为只读背景返回，16 KiB 预算内最近父级优先，截断显式标记，单点读取失败降级不阻塞
- **祖先激活**：ticket 开工（置 in_progress 或 claim 成功）自动点亮仍为 open 的
  祖先链；done/blocked/skipped 祖先永不重开，归档祖先静默跳过

### 通过 GitHub Issue 建票与派工（v0.8.0 候选）

在 CLI、Tauri 或 NSH 中预览 Issue、创建或关联 Ticket。可以在已关联票或 `omt:ready` 收件箱中拟定任务，本机确认后由 Pi 生成补丁，独立脚本检查通过后由本人复核。[v0.8.0 候选说明](docs/releases/v0.8.0.md)对应当前源码，公开稳定版 v0.7.1 没有这些入口。**确认启用项目会将该工单库升级到 v5，v0.7.1 无法打开。** 请按[隔离配置和回退说明](docs/runtime/github.md)在独立副本中试用。

### 桌面端 Codex 主控

在桌面端启用 Codex 后，可从工作区打开交互主控终端。主控能用 OMT 工具派发子 agent、读取执行输出并停止自己派发的任务。会话恢复会沿用同一 agent 的子任务归属。真实 Codex/Pi 的派发、恢复、停止和权限限额已通过 [U19 验收](docs/plans/2026-11-19-u19-work-progress.md)。Codex worker 和接管尚未开放；本轮不包含真实 Claude 验收。配置和故障处理见[运行手册](docs/runtime/operations.md#codex-主控验收)。

| Harness | 当前执行支持 |
|---|---|
| Pi、OMP、OpenCode、Claude Code | 已有后台子 agent 支持；交互与接管以各 harness 的既有能力和独立验收记录为准 |
| Codex CLI | 已开放交互主控；后台子 agent 已在独立候选上验证，正式版仍拒绝后台派发和接管 |

Codex 不在默认派发白名单中。为它显式配置白名单也不会解除尚未验收的执行模式限制；worker 注入通过本次进程的 argv 完成，不写工作区配置文件。[C5 自动化记录](docs/plans/2026-11-24-codex-worker-c5-validation.md)和[隔离候选真机记录](docs/plans/2026-12-01-codex-worker-c5-live-acceptance.md)列出了覆盖边界和待复验项。

## 🤖 模型工具

| 工具 | 用途 |
|---|---|
| `omt_create` | 创建节点（Epic/Story/SubStory/Ticket/SubTicket），层级合法性校验 |
| `omt_list` | 列出节点（类型/状态过滤，关键词搜索） |
| `omt_show` | 节点详情（元信息、正文、父子清单），toolview 渲染为 Markdown 文档 |
| `omt_update` | 标题/状态/优先级/归档，替换正文或追加进度记录 |
| `omt_move` | 移动节点（连同子树） |
| `omt_reindex` | 磁盘 markdown 手工修改后重建 SQLite 索引 |
| `omt_run_create` | 创建 run：按顺序快照 Ticket/SubTicket 为执行批次 |
| `omt_run_list` | 列出 run（状态过滤 + 成员进度统计） |
| `omt_run_show` | 查看 run 详情：配置、成员状态、执行者谱系、attempts、last_error |
| `omt_run_control` | start / pause / resume / cancel / retry(nodeId) / remove(nodeId) |
| `omt_run_claim` | 原子认领下一项并绑定执行者；返回只读祖先上下文，激活 open 祖先 |
| `omt_run_report` | 报告单项结果（done/failed/blocked/skipped），note 记入 ticket 进度 |

内嵌两个 skill：`omt` 教 ticket 体系操作规范与状态流转约定，`omt-runs` 教
run 批次纪律（创建/认领/报告/续跑响应）。

运行时配置（home / runtime dir）的解析契约见
[docs/runtime/config.md](docs/runtime/config.md)——参数 > 环境变量 >
默认值，多端一致，由跨层 parity 测试锁定。

## 📦 安装

macOS Apple 芯片用户可在 [Releases](https://github.com/rqwj/oh-my-ticket/releases) 下载默认桌面、NSH 桌面（macOS 14+）或独立命令行工具。两款桌面都自带 CLI 和 daemon，使用不同的应用标识，默认共享工单。请先阅读[安装与回退说明](docs/runtime/distribution.md)。

### DSH 插件

**请使用 v0.7.1 的 DSH 插件。** 它修复了 [v0.7.0](https://github.com/rqwj/oh-my-ticket/releases/tag/v0.7.0) 的 Web 兼容问题。下载 [dsh-oh-my-ticket-0.7.1.tgz](https://github.com/rqwj/oh-my-ticket/releases/download/v0.7.1/dsh-oh-my-ticket-0.7.1.tgz)，或从 `v0.7.1` 标签的独立源码副本按下列步骤构建。当前源码构建的是候选包，仅用于隔离环境。请先确认 `omt` 和 `omt-daemon` 是同版并且都在 PATH 中。

```sh
pnpm install --frozen-lockfile
pnpm build
npm pack --ignore-scripts
```

按[独立 Web 配置试用](docs/runtime/distribution.md#独立-web-配置试用)先确认侧栏可打开工单、当前 profile 能读写、CLI 更新会推送到浏览器。要安装到已有的 Web profile，使用 `dsh plugin --profile web add /绝对路径/插件包.tgz`，再重启该 profile。单独运行 `npm install` 无法注册 DSH 的浏览器模块。只有对应版本的 npm 包已发布，才可以直接指定版本从 npm 安装。

创建首个 Epic 时选择“当前工作区”，OMT 会在项目根目录初始化 `.omt/`。项目之间可能有同号的工单。个人试用时使用空白项目，并将配置、运行目录和数据目录一起隔离。

## 🛠 开发

### 安装依赖

`@deepseek-ai/*` 依赖自 0.1.2-alpha.x 起已发布到 npm，克隆仓库后直接：

```sh
pnpm install
```

host 半构建会把 `dsh-tools` / `schemastery` / `cosmokit` 内联进 `lib/index.js`
（发布包自包含，运行时不再解析任何 `@deepseek-ai/*`）；浏览器半的
`ui-primitives` / `ui-slots` 是运行时外部依赖（模块表提供），不安装、
类型由 `src/client/externals.d.ts` 的结构化声明提供。

### 日常开发

```sh
pnpm build        # lib/index.js（host 半）+ lib/client.js（浏览器半）
pnpm watch        # 增量重建
pnpm typecheck    # tsc --noEmit
pnpm test         # 根目录 vitest 套件（desktop 套件需在 apps/desktop 单独运行）
pnpm sync-version <version>   # 同步产品版本号（Cargo.toml 为权威源）
```

### NSH 原生桌面（macOS）

Tauri 仍是默认桌面，NSH 随同版提供独立安装包。运行 `pnpm nsh:demo` 可在临时工作区试用原生界面和模拟 Agent。
`pnpm nsh:dev` 和本地打包的应用会连接真实 OMT 运行目录，写入会同步到其他客户端。
详见[启动、测试与评测记录](apps/desktop-nsh/README.md)。

### 仓库结构

```
├── package.json          # dsh.bundle + dsh.client 双 manifest
├── cordis.patch.yml      # 组合层：insert omt 行
├── tsdown.config.ts      # host 半 + client bundle 构建
├── src/
│   ├── index.ts          # host 插件入口（daemon client + 工具/skill/hook 注册）
│   ├── host/
│   │   ├── service/rpc/events               # daemon 生命周期、浏览器 RPC 与 SSE 推送
│   │   ├── tools/skill                      # omt_* 工具面 + omt / omt-runs skill
│   │   ├── running/recent/idle-hook/disposed-hook/notify-hook   # 执行态与提醒
│   │   └── ui-state.ts                      # 过滤器持久化（ui-filters.json）
│   └── client/
│       ├── index.ts      # 浏览器半入口（slot 注册装配）
│       ├── controller.ts # snapshot stores 与全部异步流
│       └── components/   # TicketPanel（共享树面板）+ Drawer/FloatWindow/TicketTab 三壳
│                         # + DocPanel/RunsView/RunPicker/TurnTickets 等
├── crates/               # ticket/domain 权威：daemon、CLI/MCP、存储与共享 Rust client
├── packages/client-ts/   # TS daemon 客户端（discover-or-spawn、握手、RPC、事件流重放）
├── apps/desktop-nsh/     # NSH 原生桌面，桥接程序在 crates/omt-nsh/
├── apps/desktop/         # Tauri 桌面端 + 本地 harness/agent 执行平面及独立测试套件
├── tests/                # 根目录 vitest 单测（desktop 测试位于 apps/desktop/tests）
└── .omt/tickets/         # 本项目的 ticket 库（SQLite 索引已 gitignore，可 omt_reindex 重建）
```

## 📚 设计文档

- 可行性分析：[`FEASIBILITY.md`](FEASIBILITY.md)
- 代码证据调研：[`RESEARCH-dsh-ticket-plugin.md`](RESEARCH-dsh-ticket-plugin.md)
- 执行计划：[`EXECUTION-PLAN.md`](EXECUTION-PLAN.md)
- 开发笔记：[`docs/dsh-plugin-dev-notes.md`](docs/dsh-plugin-dev-notes.md)

## License

[MIT](LICENSE)
