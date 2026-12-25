# C5 Codex worker 自动化验证与真机交接

基线 `4b3a19d`，2026-11-24。本文记录 C5 的自动化阶段；不表示 U14A、真实 Codex worker 或 M1–M13 已全部验收。正式工作区的 Codex worker／接管闸门与默认白名单保持原样。

## 验证边界

- **正式构建**：真实 CLI 的 Codex worker 请求仍被能力检查拒绝，即使临时测试 policy 显式加入 Codex，也不创建新执行。
- **底层执行链**：在临时目录登记 LaunchSpec，经真实 `omt exec-shim`、daemon 和 MCP，运行假 Codex。覆盖失败分类、认领汇报、transcript/tail、用量、续跑和环境继承。
- **候选构建**：从当前工作副本复制编译输入到 `/private/tmp/omt-c5-candidate-source`，只将 Codex 描述符的 `worker_unsupported` 改为 `None`；没有增加产品 feature、环境开关或运行时绕过接口。校验清单证明副本仅此一处差异。候选版用独立 target，在临时 home 中执行假任务，实际验证公开 CLI 的派发／续跑和主控授权。
- **未做**：安装的真实 Codex、GUI、登录、真实配置副本、默认 home 元数据快照及 M1–M13。没有把假进程或候选版通过写成真实外部协议通过。

候选 CLI 为 `/private/tmp/omt-c5-candidate-target/debug/omt`；SHA256、源文件清单和唯一能力声明差异保存在 `/private/tmp/omt-c5-candidate-manifest.json`。这不是已经验收的桌面安装包。

## 修复与自动化矩阵

唯一生产逻辑修复是 `launch::preflight_resume`：U18 的 app-server 会话预检只适用于交互模式。headless `exec resume` 不应启动交互 app-server。用固定缺失的假 binary 先复现 headless 误入实际 probe 的失败，再限定交互模式；交互预检和已预检路径仍有断言。

| C5 项目 | 证据与范围 |
|---|---|
| 正常完成 | 假 Codex 使用真实注入的 `omt-exec` MCP，initialize、tools/list、run__claim、run__report 后退出；实际 run completed，执行 exited，session、usage、transcript 和 CLI tail 有断言。 |
| turn.failed＋exit 1，有 run | 保留真实失败文本，不被“未认领”覆盖。 |
| exit 0 未认领 | 保留 running run，执行 failed，详情指出未认领。 |
| 无输出非零退出 | 启动窗失败；新夹具用 20 秒 deadline、kill/reap 和文件输出捕获，避免依赖 pipe EOF。 |
| stdin 提示＋stderr 错误 | 两条均写 stderr，详情保留后者并去掉固定 stdin 提示，不误判未认领。 |
| error＋turn.completed＋exit 1 | 非零退出仍取顶层 error。 |
| error 后无 turn，exit 1 | 保留顶层 error。 |
| error 后 turn.completed＋exit 0 | 执行 exited，无失败详情。该重试序列为人工组合，不是 C0 的真实重试捕获。 |
| 续跑 | 同一 agent 追加 exec，实际 argv 带 resume 和同一会话；累计 200 减前次 120，本次记 80。底层链和候选公开 CLI 均有验证。 |
| 主控派发与限制 | 候选公开 CLI 验证 terminalMasterDispatch、白名单、railWorkspace 拒绝，父级由已校验主控推导并忽略调用者指定父级；后续续跑保留父级。正式构建仍拒绝 Codex worker。 |
| 认证／宿主环境 | 独立测试子进程只传假 OPENAI/CODEX 认证变量，验证 spawn_shim 保留它们并移除宿主 CODEX_THREAD_ID；只记录预期值检查结果，不转储继承环境。 |

公开入口测试 `c5_codex_public_cli_respects_declared_capability` 随已声明能力验证相应契约。正式构建必须产生 `C5_PUBLIC_GATE_CLOSED`；临时候选必须产生 `C5_PUBLIC_CANDIDATE_POSITIVE` 并通过实际正向断言。不能把正式构建的拒绝分支通过冒充正向覆盖。

## C0 样本溯源与 A2／A6

源为已完成 C0 的 `codex-spike/`，版本 0.166.0。只读处理 18 个 `s*.jsonl` 文件，得到 119 行事件。仓库 fixture 保留事件结构、状态、数值、源 basename 和原始一基行号；所有正文、命令、输出、参数文本均替换，ID 一致映射。它验证捕获结构的 provider／auto 回放一致性，不保留原文语义，也不是新的真实执行记录。

`c5_codex_c0_redacted_capture_replays_without_unexplained_raw` 对全部 119 行比较 `parse_line("codex")` 与 `parse_line_auto`，检查无无法解释的 raw；空投影仅为捕获到的 thread.started／turn.started。脱敏 fixture 为 `fixtures/harness/codex/0.166.0/c0-redacted.jsonl`。

| C2 分支 | 原始样本 basename:行号 | 实测边界 |
|---|---|---|
| thread.started／会话引用 | s2.jsonl:1；s4.jsonl:1 | 有捕获；续跑为同会话。 |
| turn.started | s2.jsonl:2 | 有捕获。 |
| item.updated | 无 | 未实测，人工构造覆盖。 |
| agent_message／reasoning 的 item.started | 无 | 未实测，人工构造覆盖。 |
| agent_message completed | s2.jsonl:3、10 | 有捕获；空文本边界另由构造测试覆盖。 |
| reasoning completed | 无 | 未实测；usage 有 reasoning 计数不能证明存在 reasoning item。 |
| command_execution started／completed | s2.jsonl:4–9；s14b.jsonl:4–7 | 有成功、失败及并行交错捕获，按 ID 配对。 |
| mcp_tool_call started／completed | s5r.jsonl:4–5；s6r.jsonl:4–7 | 有真实读写捕获；C5 另执行实际注入 MCP 的认领汇报。 |
| mcp_tool_call failed | s5.jsonl:4–5；s14c.jsonl:4–5 | 有审批／工具失败捕获；错误文本不一定来自 error 字段。 |
| file_change started／completed | s14a.jsonl:6–7 | 有配对捕获；只有 completed 的补配对分支未实测。 |
| 其他 completed item | 无 | web_search、todo_list、collab_tool_call 等未实测，不能声称真实支持已验收。 |
| item.completed error | s3.jsonl:2 | 有非致命告警捕获。 |
| turn.completed／累计用量 | s2.jsonl:11；s4.jsonl:4 | 有捕获；C5 假进程独立验证续跑差值与 cost null。 |
| turn.failed／顶层 error | s3.jsonl:5／4 | 有捕获；error 后成功重试顺序未实测。 |
| 未知类型／坏 JSON／非 JSON raw | 无 | 人工构造覆盖，不冒称 C0 样本。 |
| 固定 stdin 提示／required 初始化失败 stderr | s2.err:1；s11.err:2–3 | 有 stderr 捕获；C5 组合错误用例仍为假进程。 |

以上“未实测”项继续属于真实验收／用户接受范围，不能因单元测试、结构回放或候选构建通过而关闭。

## 自动化结果与审查

- 完整 Rust workspace 低并发复验：**805 passed / 0 failed / 5 ignored**，64 个顶层测试结果；隔离认证子进程的嵌套结果不重复计数。生产代码冻结后，另增强了认证目录的测试断言，定向复核和最终 Clippy 通过。
- 根 typecheck/build/build:daemon、根测试 **454/454**（maxWorkers=2）、桌面 build/test **471/471**、workspace all-targets Clippy -D warnings、fmt 和 diff 检查通过。没有新忽略项。
- 首次完整 Rust 默认并发在既有 `explicit_home_refreshes_cached_credential_when_default_home_is_still_scoped` 返回 `FORBIDDEN/home-not-scoped`。未改该测试或 CLI 授权实现；同用例隔离 **1/1**、同文件默认并发 **9/9**、随后完整 workspace 两线程复验全部通过。首次失败的原因尚未确认，不能将复验通过当作根因已修复。
- **九项实际变异被断言捕获**：移除 headless 模式区分、跳过交互预检、丢失非零退出详情、忽略流失败、禁用未认领判定、取消续跑用量差值、保留宿主会话变量、破坏 C0 auto 路由，以及在临时候选中剔除 CODEX_HOME。所有源码已还原；编译失败不计为捕获。
- 三份独立简化检查完成，只复用相同的测试 ChildGuard，保留 kill→wait 及变量生命周期。正式 `ce-code-review` 八个独立上下文完成，receipt complete／Ready to merge，0 actionable；后续精确 CODEX_HOME 继承断言也经独立定向复核。没有外部跨模型审查，没有重试先前的外部认证／自动审批边界。
- 候选公开入口在最终测试源码中通过，必须有 `C5_PUBLIC_CANDIDATE_POSITIVE`；正式构建的拒绝分支单独通过。候选正常完成、真实 MCP、主控授权、parent 和 headless resume 不能由仅打印该标记代替，均有状态／用量／argv 断言。

证据索引：`/private/tmp/omt-c5-verification.json`；完整 Rust `/private/tmp/omt-c5-workspace-recheck.log`；首次失败 `/private/tmp/omt-c5-workspace-final.log`；候选正向 `/private/tmp/omt-c5-candidate-public-verified.log`；变异 `/private/tmp/omt-c5-mutations.json`；认证目录补强 `/private/tmp/omt-c5-auth-home-inheritance-green.log`。审查工件 `/tmp/compound-engineering-501/ce-code-review/20261124-161138-5de3d686/`，原 receipt 和 `followup.json` 分别保留。

## 剩余真机门禁与执行顺序

C5 真机 M1–M13 均未在本轮执行，U14A 尚不收口。先在授权的专用验收 session 中准备隔离 CODEX_HOME 和经过审查的候选构建，核对 A5 元数据基线，再按原计划执行 M1–M13；至少一次 M3 使用用户人工去掉密钥的真实配置副本，不复制认证文件。

重点观察安装版本对 argv、同名 MCP 配置、required 初始化失败及 server-scoped approve 的解释，run／item／ticket、父子关系、续跑引用、失败详情及后台存活。M10 只使用假 canary；D3 已知沙箱可读工作区外文件，单次未读取不能证明隔离保证。M13 的提交／联网限制需真实 blocked 汇报。

若出现凭据明文、错误主控身份、默认构建提前开放或状态无法收口，停止该轮验收，保留脱敏证据，回退本单元提交或候选构建，正式 worker／接管保持禁用。真实验收及未捕获形状的接受完成后，才单独变更正式 worker 能力；接管仍需后续专门验收。
