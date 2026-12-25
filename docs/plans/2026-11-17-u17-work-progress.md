# U17 工作进度

开始/完成：2026-11-17。基线：`feat/desktop-terminal-phase-d` / `60f81c9`。状态：U17 实现、评审修复与自动化验证完成，已提交为 `1ecd262`；真实 Codex/GUI 整体验收仍归 U19。

范围：主计划 U17（Codex 主控启动、能力闸门与 MCP），包含 CM4 调查要求的专属 app-server 启动与生命周期准备；U18 的会话引用持久化/恢复状态机、U19 真机整体验收和 Codex worker/takeover 不在本次开放范围。

实现期间保留已有未提交的主计划、handoff、worker 计划、台账 §146–148，以及 U16/CM4 验证报告。用户随后要求提交：代码与测试记于 `1ecd262`，相关计划、验证和进度记录随文档提交归档。未推送，未操作 GUI 或用户默认运行目录。

## 执行任务

- [x] 读取现有启动/PTY/身份链与测试，收口 U17 专属 app-server 的实现边界。
- [x] 共享 Rust mode/role 能力矩阵、Codex 主控注册、启动和恢复前置拒绝。
- [x] 桌面所有 worker 选择路径与 takeover 读取后端能力并拒绝未支持模式。
- [x] 执行面专属 app-server 的监督与鉴权；原生 TUI 继续由现有 PTY/shim 承载。
- [x] 主控 MCP、环境键与上下文注入，错误和清理路径。
- [x] 真 CLI/shim + 假 Codex 的集成覆盖；不调用真实 harness。
- [x] 规定的 Rust/TS 检查、简化与独立代码评审，修复后复验。
- [x] 更新本记录及 findings log，明确 U17 完成项与 U18/U19 剩余门禁。

## 实现约束

- 执行面监督 app-server；领域 daemon 不链接 `omt-exec`。保持原生 TUI 和既有 xterm/PTY 重连机制。
- 仅开放 Interactive/Master；Headless/Worker 和 Interactive/Takeover 必须在任何持久化副作用及停止旧 exec 前拒绝。
- 每 exec 独立身份和通信凭据，仅 loopback listener；凭据不进 argv、agent/event/log，MCP 不继承通信凭据。
- 不把 Unix socket 路径或 PTY 创建当作授权/初始化成功。保留最近 shim 祖先、活进程身份、actor 与派发策略检查。
- U17 不将临时 thread 或未经验证的会话当作可恢复引用；U18 再接入结构化引用更新与恢复状态机。
- 行为改动先观察针对性测试失败，再实现；全套检查由主控统一执行，避免共享工作区并发干扰。

## 进度与证据

- 开始时确认基线只有此前文档修改，产品代码尚未变动。CE 配置目录不存在，采用本会话原生执行方式，文档根为 `docs`。
- 已读取 U17、关联 R/KTD、handoff 约束与 CM4 报告。开始时注册表只有四家 harness，Codex 描述符尚未注册；`masterUnsupported` 只区分交互支持，无法表达 Codex 仅主控可用。
- 本文件记录执行进度；主计划作为决策依据，不用勾选状态替代实际代码和验证结果。
- 能力单元已观察 red：桌面 4 项用例复现 Codex 被 worker 默认/回退选中及定向入口未禁用；Rust 注册表缺 Codex、启动能力拒绝过晚进入 RPC。隔离构建目录为 `/tmp/omt-u17-capabilities-target`，避免仓库 `target` 链接指向不可写缓存。
- 能力单元 green：`omt-harness harness::tests` 32/32，`omt-exec launch::policy_gate_tests` 9/9；桌面 agents / execution-dialog / harness-manager / takeover 共 172/172，随后保留环境键参数化扩展后 harness-manager 11/11。Codex 仅主控可选；所有 worker 来源和接管禁用。真实临时 sleep 进程证明拒绝恢复不停止旧 exec、不改记录。认证键 `OMT_CODEX_REMOTE_TOKEN` 已列入 Rust 与 UI 保留键。
- 启动阶段新增 supervisor/认证桥、MCP/context 和真 CLI/shim 的假 Codex 集成测试。采用串行编辑，最终整套检查由主控统一运行。自动化通过不等于真实 Codex 已完成验收。
- 主控已完成桌面完整测试：30 文件、457 用例通过；桌面 `pnpm build` 通过（既有 bundle >500KB 提示仍在）。根 `pnpm typecheck`、`pnpm build` 通过。日志：`/tmp/omt-u17-desktop-all.log`、`/tmp/omt-u17-desktop-build.log`、`/tmp/omt-u17-root-typecheck.log`、`/tmp/omt-u17-root-build.log`。该步骤先完成前端检查；Rust 和 daemon-backed 根测试随后验证，结果见下文。
- 启动单元阶段证据：先观察 Codex MCP 无实现的 red，再补完整 ConfigArgs；真实 CLI 的隐藏 supervisor 用例先因 unknown verb 失败，入口完成后未登记身份被拒绝。补充 launcher 清除旧连接 token、精确清除宿主 `CODEX_THREAD_ID`（保留 `CODEX_HOME`/认证配置），其精确键回归也已观察 red。主控复核推动修正 strict-config 重复、父 shim 身份竞态和 server 失败退出优先级。当时完整双进程夹具尚未计为通过，最终结果见下文。
- 真 `launch → shim → supervisor → 假 server/TUI → 真 omt MCP` 正常路径已通过：缺/错 token 及 Origin 为 401、合法连接为 101；tools/list 有 exec/harness，错 actor/缺 marker 没有本地工具；context hook、特殊路径与不写虚假 session ref 均通过。故障测试发现现有交互退出分类会把非零码记作 Exited，已仅为 Codex 修正为 Failed，并通过故障回归。
- 参数复核补充：[官方 TUI 源码](https://github.com/openai/codex/blob/main/codex-rs/tui/src/app_server_session.rs) 的 remote thread/start 仍发送客户端权限/模型配置。两端应共用配置前缀，避免 TUI 默认值覆盖 OMT 设置；最终真机行为仍由 U19 验证。另补注册阶段 `-c` 凭据脱敏：不能仅依赖 shim 启动后覆盖 argv，启动失败留下的初始快照也必须安全。
- 启动单元最终聚焦验证：真 CLI/shim + 假 Codex 6/6（61.10 秒），覆盖正常 Close、直接 TCP 关闭后正常退出、server/MCP/JSON/超大消息/断线失败、停止、supervisor/shim SIGKILL、时长限制、顽固孙进程清理、shim 死亡后对账；MCP 28/28、Codex 单测 11/11、宿主环境键 1/1。`omt-exec`/`omt-runtime` all-targets clippy（`-D warnings`）、fmt、diff 检查通过。
- 已补真实注册阶段的凭据 red/green：`OPAQUE_VALUE_731` 曾进入初始记录，Codex 专用 argv 脱敏后消失；其他 harness 脱敏逻辑保持。双向审批 decline 原样转发，两端配置完全一致；token hash 对比确认 agent 文件无连接 token。退出宽限与既有控制语义保持 3 秒。
- 夹具诊断更正：首次握手失败最终定位为测试 WebSocket key 误写为 17 字节（协议要求 16 字节），不是已证实的产品 socket 故障。夹具采用短 `/tmp` 根保留特殊路径覆盖。Python 3.11+ 仅为测试夹具依赖（tomllib），没有加入产品运行依赖。
- 启动单元完成后进入代码简化、独立评审及仓库级验证；下文记录最终结果。
- 根 `pnpm test` 已通过：37 文件、447 用例，30.45 秒；日志 `/tmp/omt-u17-root-tests.log`。使用本次编译的 daemon 与临时运行目录；为适配既有 fixture 硬编码的 `target/debug`，测试期间临时替换 ignored `target` 符号链接，`finally` 已恢复原外部缓存链接。测试 PATH 前置五家假 harness 且包含增广 PATH 前缀，未调用真实 harness。
- `ce-simplify-code` 的三个独立 reviewer 已完成，应用 9 处行为保持简化（复用 4、可读性 1、效率 4），跳过 4 项不宜扩大或收益低的建议。背压、审批转发、权限检查和退出状态机保留。简化后复验：6/6 集成（60.69 秒）、Codex 11、MCP 28、harness 32、桌面 457、桌面 build、根 typecheck、三 crate all-targets clippy、workspace fmt/diff 均通过，日志 `/tmp/omt-u17-simplify-*.log`。
- 正式 `ce-code-review` 已开始，显式包含新建未跟踪的 supervisor 与集成夹具。按实现 session 禁止运行真实 harness 的约束，仅使用本会话内置 reviewer，不运行外部 Codex/Claude 评审 CLI。仓库级 Rust 检查由主控执行。
- `cargo clippy --workspace --all-targets -- -D warnings` 通过（含 Tauri，1 分钟），日志 `/tmp/omt-u17-workspace-clippy.log`。按 CI 顺序构建并暂存 sidecar 后执行；既有 sidecar 已备份，完成检查后恢复。KD-E9 符号检查通过：daemon 的 `omt_exec`/`omt_harness` 符号均为 0，CLI 分别为 11118/5703。
- `cargo test --workspace` 全部通过：63 个测试结果汇总为 722 passed、0 failed、5 ignored（保持既有默认忽略项）；日志 `/tmp/omt-u17-workspace-tests.log`。这是正式评审修复前的全工作区基线，后续修复按影响范围复验。
- 正式评审完成：`status: complete`，run `20261117-135503-d1183005`，完整 receipt `/tmp/compound-engineering-501/ce-code-review/20261117-135503-d1183005/review.json`。十项 persona 全部覆盖，一批独立 validator 确认 8 项；本地 adversarial 替代受约束的外部真实 CLI 评审，没有减少 persona。进入按文件串行修复，未把全绿测试当作无缺陷证明。

### 正式评审修复进度

| Finding | 问题 | 状态 |
| --- | --- | --- |
| #1 P1 | CLI/MCP 拒绝 Codex worker 前已 declare home | 已修复，CLI/MCP 无 daemon 回归通过 |
| #2 P1 | MCP harness/list 未使用 Codex 配置整体脱敏 | 已修复，三种 config 参数形式与原始设置保留回归通过 |
| #3 P2 | 只有 Codex 启用时，现有 run 操作被 worker 配置引导挡住 | 已修复，查看/追加与异步旧结果回归通过 |
| #4 P2 | TUI 未认证建链即 exit 0 被记为成功 | 已修复，认证前 exit 0 明确失败 |
| #5 P2 | server stdin 持续背压阻止观察 TUI 断开 | 已修复，pending 写入无进展 5 秒失败，空闲会话不受影响 |
| #6 P2 | shim/supervisor 两次解析设置可混用不同 env/argv | 已修复，已认证 supervisor 单次权威配置解析 |
| #7 P2 | 进程退出后的组清理窗口允许晚到 stop 覆盖退出分类 | 已修复，冻结分类且保留之前已接受 stop 的清理义务 |
| #8 P2 | 失败集成用例可能未抵达目标故障就通过 | 已修复，故障矩阵、负面对照与最终 11 项集成通过 |

共享 master prompt 的 `harness` 参数说明不足作为既有文案建议保留；实时工具 schema 已声明必填参数，本轮未证实为新增缺陷。桌面 launch preview 原始参数候选已由 reviewer 撤回：同 renderer 本就可编辑配置，不等同于进入模型上下文的 MCP 投影。

- 修复批次 1：#1/#2 已先复现 red，再通过 local 20/20、launch policy 9/9、omt-exec all-targets clippy、workspace fmt/diff。复用同一能力检查与错误映射；不改变设置页的原始配置。恢复错误移除内部 U18 编号，仍明确提示当前不支持及新建终端。日志 `/tmp/omt-u17-fix-local-{red,green,launch,clippy}.log`。
- 修复批次 2：#3 的三项回归先观察失败，再通过 ExecutionDialog 44/44、桌面完整 460/460、桌面 build 与 diff check。Codex-only 配置仍可查看/追加已有 Pending run；切换节点后的旧 `run/get` 响应不会污染新节点。日志 `/tmp/omt-u17-fix-dialog-{red,green,all,build}.log`。
- 修复批次 3 的 #4/#5/#6 三项针对性 red→green 已完成。全套复验额外暴露 shim 死亡与 supervisor 清理重叠的竞态：已确认有 PPID=1 的活孙进程，非僵尸或误判；STOP 分支后等待 server 退出时漏掉父 shim 死亡，导致无人扫尾。已补确定性 red→green 回归：假 server 在 stdin EOF 后保持存活并记录清理阶段；父身份 guard 在子进程清理后复查父 shim，覆盖正常结束和提前返回。最终集成 11/11（99.30 秒）、执行面库 291/291、两 crate all-targets clippy、fmt/diff/Python 语法通过。日志 `/tmp/omt-u17-fix-supervisor-*.log`（最终 `final-all.log`），保留首次失败证据，已知残留假进程确认退出。该问题为复验新增发现，不改写原正式评审的 8 项计数。
- 修复批次 4：#7 已用真实 PTY 的清理阶段标记复现 exit 0/7 被晚 stop 覆盖，再验证冻结原结果；另补 red→green 证明其他 provider 已接受停止请求后的 KILL 升级保留。统一生命周期锁只保护非阻塞退出观察与停止决定，不持锁等待进程。PTY 7/7、执行面库 294/294、既有显式停止/时长限制各 1/1、clippy/fmt/diff 通过。日志 `/tmp/omt-u17-fix-pty-*.log`。
- 修复批次 5：#8 先加强断言使旧夹具因缺目标故障证据失败，再补各模式 `fault.json`、阶段、预期子进程 PID 和诊断。五种故障矩阵通过（25.47 秒）；将 bad_json 临时改成注入前退出的负面对照仍为 Failed，但测试明确拒绝通过，随后 finally 恢复夹具。malformed JSON 的伪 secret 哨兵不得进入 screen/records/events。最终整套集成 11/11（94.36 秒），runtime all-targets clippy、fmt/diff/Python 语法通过。日志 `/tmp/omt-u17-fix-failure-proof-{red,green,negative,all,clippy}.log`。
- 正式评审修复按 5 个串行文件批次执行，#1–#8 全部应用，无跳过或未处理 actionable finding；主控逐批复核差异。额外清理竞态与其他 provider 停止升级均有实际回归。没有二次覆盖原 review receipt。
- 最终 `cargo build -p omt-runtime --bin omt-daemon --bin omt`、workspace all-targets clippy、fmt/diff 通过；KD-E9 再验 daemon 的 `omt_exec`/`omt_harness` 符号均为 0，CLI 为 11122/5715。最后一轮 `cargo test --workspace` exit 0：63 个测试结果、732 passed / 0 failed / 5 ignored，包含 Codex 集成 11/11、既有 master dispatch 18/18、PTY 20/20。日志 `/tmp/omt-u17-final-{build,clippy,workspace-tests}.log`。
- 最终前端/根目录结果：桌面 460/460 与 build 通过，根目录 447/447 与 typecheck/build 通过。无 wire schema 改动，无需生成绑定。原有两个 ignored sidecar 已从备份恢复并校验内容，`target` 保持原外部缓存符号链接；未提交构建输出或运行数据。
- 评审修复回执保存在原 review 目录的 `apply-result.json`，原 `review.json` 保持不变。全部 8 项 actionable finding 已关闭，无剩余修复门禁；U18/U19 是原计划的后续交付边界。

## U17 要求核对

| 要求 | 本轮实现及验证边界 |
| --- | --- |
| R10–R12 | 复用桌面主控入口、工作区 cwd 与全局 home 禁用规则；Codex 加入共享能力投影，桌面完整测试通过。 |
| R17、KTD6–KTD8、KTD21 | 真 CLI/shim + 假 Codex 验证主控记录、MCP actor/env、最近活 shim 身份及上下文；不放宽身份链。 |
| R21、R27 | 复用主控派发授权和既有服务端控制链；完整 workspace 覆盖现有 master dispatch/policy 回归，最终跨 harness 实机闭环归 U19。 |
| R25、R26、KTD22–KTD23 | 仅 Interactive/Master 可用；argv 保留交互审批；worker/takeover 与恢复请求前置拒绝，原四家能力保持。 |
| R35 | 主控可发现 exec/harness 工具；UI 各派发来源及后端都拒绝 Codex worker/takeover。会话跟踪/恢复归 U18，支持声明须等 U19 验收。 |
| CM6 条件项 | 未更改 terminal keymap；真实 IME、粘贴/拖入、resize 和可能的按键适配仍须在 U19 终端验收前完成。 |

## U17 启动拓扑决策

执行链为 `exec-shim → PTY/login shell → omt codex-master → Codex app-server + 原生 Codex TUI`。隐藏 supervisor 是 PTY 进程组首进程，server 与 TUI 均留在该组内；沿用现有按已登记进程身份停止整个组的控制路径。关闭桌面只断开 attach；TUI 正常退出则结束其专属 server，server 意外退出或桥接失败则结束 TUI 并返回失败。不会留下一个已被 OMT 归档却仍工作的 server。

通信采用 supervisor 持有的 loopback WebSocket listener，TUI 通过 `--remote` 和 token-env 连接。每 exec 新建随机 token，仅在 TUI 环境中传入，不写文件、不放 argv、不传给 app-server/MCP。app-server 用官方 stdio JSONL 私有管道；桥接层认证后转发协议，为 U18 的请求/响应关联保留单一观察点。这样既没有第二个未经认证的后端监听端口，也没有“先占端口再释放”造成的抢占窗口。使用 WebSocket 库，不自行实现生产协议。

协议依据：[官方 app-server 文档](https://learn.chatgpt.com/docs/app-server#protocol) 支持 `--listen stdio://` 的 JSONL 与 WS text frame；[tungstenite](https://docs.rs/tungstenite/latest/tungstenite/) 提供握手回调及帧/缓冲上限。桥接不记录协议正文，不自动批准工具请求。断线时收口本 exec，不静默连接别人的 server 或新开线程。

隐藏入口验证 persisted spec 的 Codex/Interactive/Master、最近活 shim 祖先，以及本进程与 exec 已登记 PID/start identity 匹配；独立 CLI 或子进程不能仅凭 marker 重启第二个 server。Codex 配置由已认证 supervisor 单次解析，统一用于两子进程的程序、参数与环境；shim 只提供身份和终端默认值，argv/环境值不扩充进 LaunchSpec。MCP 使用 `ConfigArgs` 注入完整 `mcp_servers.omt-exec` 表、明确 runtime/actor 和环境键；上下文首跑走 developer instructions，切换走只补上下文的受验证 SessionStart hook，U17 不写会话引用。恢复请求在 U18 前明确拒绝。

上述是本次实现选择，**不是新的真机验收结论**：此前 CM4 实测覆盖原生 TUI 的认证 loopback WS 和 app-server 协议；stdio 桥接组合在 U17 用假 Codex/真 CLI 测试，U19 必须对最终组合重跑 CM1–CM5。SessionStart 信任交互不自动批准；失败和未授权由 Codex 原生界面呈现。CM6 GUI 按键验收仍待 U19。
