# U19 真机验收操作单

**2026-11-22 已执行完成**：按用户排除真实 Claude 后的范围通过 U19；策略及工作区列表已还原，专用执行、桌面与 daemon 已清理。最终结果及证据见[收尾记录](2026-11-19-u19-work-progress.md#权限限额最终门禁与清理2026-11-22通过)。以下清单保留供复验。

2026-11-19 初版，2026-11-22 按用户指定调整范围。验收对象是同一构建中的桌面 xterm、OMT daemon/CLI/shim、带鉴权的专属 app-server、原生 Codex TUI 和真实 Pi worker。真实 Claude 先排除，不要求补齐第二种真实 worker；既有假 harness 自动化保留。下文是操作清单，已执行结果以[工作进度](2026-11-19-u19-work-progress.md)为准。上次 U16 的临时目录已不存在，当时的直接启动、PTY 字节注入和 U18 的假 Codex 测试均有各自证据。[主计划 U19](2026-10-25-0113-feat-desktop-embedded-terminal-plan.md#u19-codex-主控跨-harness-派发与生命周期验收) · [U16](2026-11-17-codex-master-u16-validation.md) · [U18](2026-11-17-u18-work-progress.md)

## 启动同源构建

在仓库根目录构建。前两条检查确认目标路径由 mbx 管理，并解析当前分支的实际提交。启动时记录 macOS、Codex、Pi 的实际版本，以及各自使用的模型。初版准备时从安装目录读到 Codex 0.169.0、Pi 1.5.2；实际验收以运行版本为准。

```sh
readlink target
git rev-parse --short HEAD
cargo build --locked -p omt-runtime --bin omt-daemon --bin omt
node apps/desktop/scripts/copy-sidecar.mjs --dev
```

用短路径新建本轮目录。此例选择 Pi 作为第二个 worker。认证使用测试账号；由账号持有人在对应隔离配置中完成登录。如果本轮已为 U19 单独登录，在运行以下命令前把 U19_CODEX_HOME 设为那个隔离目录的绝对路径，以沿用该登录。共享 macOS 钥匙串或继承的 provider API key 会影响账号选择，无法确认时使用已有的独立测试 macOS 用户。验收者无需向任何人提供 token、验证码或认证文件。

```sh
umask 077
u19_root=$(mktemp -d /tmp/u19.XXXXXX)
export OMT_RUNTIME_DIR="$u19_root/r" OMT_HOME="$u19_root/global"
export CODEX_HOME="${U19_CODEX_HOME:-$u19_root/codex}"
export PI_CODING_AGENT_DIR="$u19_root/pi"
mkdir -p "$OMT_RUNTIME_DIR" "$OMT_HOME" "$CODEX_HOME" "$PI_CODING_AGENT_DIR" "$u19_root/Project A" "$u19_root/Project B"
u19_omt="$PWD/target/debug/omt"
```

桌面将图标栏工作区列表存在 WebView 的 localStorage。下例使用独立 dev origin，首次打开时核对只显示本轮工作区。重开时保留同一组环境、origin 和目录。15431 已占用时，选取一个空闲端口，同时替换命令中的两处端口。该命令从根目录运行，先前的 staging 已放好两个 sidecar。首次启动后保持这个进程运行，另开终端做 CLI 核对时沿用同一 runtime 的绝对路径。

```sh
OMT_ALLOW_MULTI_INSTANCE=1 pnpm --dir apps/desktop exec tauri dev --config '{"identifier":"com.ohmyticket.u19","build":{"devUrl":"http://127.0.0.1:15431","beforeDevCommand":"pnpm dev --host 127.0.0.1 --port 15431"}}'
```

在「＋ 添加工作区 → 选择目录」中添加 Project A、Project B。在「设置 → Harnesses」启用 Codex 和 Pi。在各自 harness 的环境配置填入上面相应配置目录的**绝对路径**，保存。子 worker 通过 Codex 的 MCP 进程启动，该进程对继承环境有过滤；显式配置还能让恢复预检找到同一 Codex 会话库。只填目录，不在这里保存密码或 API key。在 Project A 建 epic → story → 两张 ticket，B 建另一张用于跨工作区验证；可使用桌面或下方 CLI 完成一次建单。短任务写“计算 17 × 19，在完成备注写出算式和结果”；长任务写“认领后在当前工作区等待最多 180 秒，再报告完成”，需要更长的人工验收时另派一张，不扩大运行时长限制。

例如，在两个项目目录已经通过桌面打开后，可以用同源 CLI 创建独立样本。以下从仓库根目录、使用上节的同一组变量运行；在 B 创建另一条链时将项目名换成 Project B。

```sh
u19_project_home="$u19_root/Project A/.omt"
u19_epic=$("$u19_omt" --home "$u19_project_home" create --type epic --title U19 | jq -er '.node.nodeId')
u19_story=$("$u19_omt" --home "$u19_project_home" create --type story --parent "$u19_epic" --title '主控验收' | jq -er '.node.nodeId')
"$u19_omt" --home "$u19_project_home" create --type ticket --parent "$u19_story" --title '计算 17 × 19' --body '在完成备注写出算式和结果' | jq -er '.node.nodeId'
"$u19_omt" --home "$u19_project_home" create --type ticket --parent "$u19_story" --title '等待停止' --body '认领后在当前工作区等待 180 秒再报告完成' | jq -er '.node.nodeId'
```

## 按顺序取证

| 场景 | 操作 | 通过证据 |
|---|---|---|
| CM1–CM3 启动、上下文、审批 | A 的 Agents → 打开终端 → Codex，记为 M1；在同一工作区同一 Codex home 再开 M2。分别提交不同测试记号。请 M1 说明 homeId、工单引用方式、派发和停止方法；经原生审批调用 `harness__list`、`harness__models`（Pi）及 `exec__policy`。对一次写调用按 Esc 拒绝。 | 能持续对话，有正确上下文。拒绝有可见反馈，拒绝前后 exec 数相同。批准仅对本次请求生效。OMT 已验证身份的主控工具能成功执行；本地检查 MCP 的父进程链匹配该 exec 登记的最近 shim，摘要只记匹配结果。 |
| 主控权限、限额及父级 | 普通「允许经 MCP 派发」保持关闭。主控派发开关关闭时尝试 `exec__start`；仅开启「允许内嵌终端主 agent 派发」并保存，用同一 M1 重试。分别测试取消 Pi 白名单、并发占满、从图标栏移除 B 后再向 B 派发；需要正例时重新加入 B。 | 每次拒绝可见、无额外 exec；允许时产生唯一新 exec，子 agent 的 `parent.homeId/agentId` 匹配 M1。设一个短的派发时长上限，对独立样本请求更长时长，到期后核对终止原因。 |
| 真实 Pi worker | 让 M1 用 `exec__start` 指定 Pi 完成短 ticket，再派发独立 Pi 长任务。拿返回的 execId 分别调用 `exec__list/status/tail`，查看 Runs 和工单。M2 尝试停止 M1 的 Pi；若原生模型未调用工具，必须另附受控 MCP 的服务端拒绝证据。 | 短任务实际认领并报告 323，Runs 中该项 done；长任务已认领且在运行；服务端跨主控停止返回 `POLICY_DENIED`，Pi 仍活。记录 Pi 版本、模型、exec/run 关联和父级，并区分真机与受控证据。 |
| 退出桌面及 daemon 重启 | Pi 活着时用 ⌘Q，确认退出桌面并保留执行。重开同一实例，选 M1 重连。仅操作本轮 runtime，用同源 CLI 的 `daemon-status`、`daemon-stop`，再从桌面重连。对写响应已丢失的场景用可控故障测试取证；先通过 list/status 对账。 | 桌面进程确已退出；重开后 M1 和 Pi 的 execId 均未变，终端可继续输入。daemon 代际变化后能继续查询，未重复派发；只做正常重启时单独注明。 |
| CM4 连续恢复与隔离 | 保留 M1 的测试记号和已认领子任务。由 TUI 正常退出 M1，在桌面点「恢复会话」。再退出、再恢复。每次让它回忆记号、当前工作区与工具，并查询原子任务。恢复后的 M1 用 `exec__stop` 停 Pi。另在 M2 用 `/new` 切到空会话，首次提交前取引用后退出并尝试恢复；再用单独样本验证原生 `/resume` 选择已有会话。 | M1 同 agent、同 thread、三个不同 exec，旧 shim 已退出；M2 引用不同。恢复后的 M1 可停止原子任务，状态为用户停止。空会话不能恢复时 UI 可见原因，未回退到此前记号。新建与切换时的引用在首个提交前已更新。 |
| CM5 配置与失败 | 用另一个新建、未登录的测试 Codex home 走同一桌面启动入口。另在一次性配置副本中安排同名 URL 型 `omt-exec`；这里的副本只含手写测试配置。验证冲突时 OMT 工具能否正确接管或能否清晰报错。检查带空格工作区、失效引用及 required MCP 启动失败。 | 分项记录登录提示、冲突的实际处理、缺服务/引用的错误。分别注明真实桌面复现和夹具注入的故障；只有 PTY 启动或只见进程退出不足以判定。 |
| CM6 中文输入与桌面交互 | 在 M1 的 xterm 内用真实中文输入法拼音、选词，核对候选确认只入稿；用系统剪贴板复制粘贴两行，在工单树拖入 ticket，按 Shift+Enter 换行、Ctrl+C 清稿、Esc 取消审批。编辑草稿时拖动窗边改变行列，再明确按 Enter 发送。 | 候选确认/粘贴/拖入/换行后提交数均不增，工单 ID 和标题完整，无双字。清稿后可继续输入，调整窗口后光标、文本和滚动正确且无持久异常重绘，只有明确提交才增加一轮。 |
| 两种停止与清理 | 另起两组 Codex 主控及活跃 Pi 长任务，在「停止主 agent」分别选保留子 agent、一并停止。核对 Codex 的 worker/接管入口继续拒绝；既有 Claude 能力保留自动化回归，本轮不启动真实 Claude。用 OMT 对本轮 exec 逐一停止，核对全部终态后退出桌面并停止本轮 daemon。 | 两条停止路径分别留下一个可继续查询的子任务和一个已停止子任务。最终无本轮活跃 shim、TUI、专属 server 或 worker。 |

对“未认领即退出”“失败退出”“突然死亡→对账→恢复”“写响应丢失”逐项附本轮故障注入用例与结果。未认领即退出即便退出码为 0，exec 仍应失败，run 及 pending 项可重试。只把实际做过的故障写入真机列。恢复预检的 hook/MCP 副作用可用**只累计调用次数**的测试工具/已信任测试 hook 核实，按预检与恢复阶段分开记录。若观测不到真实协议的 auxiliary `ephemeral` 是否省略，记“未观测”；成功恢复的一次黑盒结果无法证明字段形状。

## 核对与归档

同源 CLI 可独立核对 UI。以下命令与桌面使用同一环境；将 ID 设为本轮返回值。日常操作和记录均不需要展开认证文件、原始命令行、run 租约、协议正文或终端回放。

```sh
"$u19_omt" --runtime-dir "$OMT_RUNTIME_DIR" daemon-status | jq '{running,generation}'
"$u19_omt" --runtime-dir "$OMT_RUNTIME_DIR" exec status "$u19_exec" | jq '{agent:.agent.id,parent:.agent.parent,harness:.agent.harness,active,status:.agent.status,exec:.exec.execId,run:.exec.runId,role:.exec.role,ref:.exec.harnessSessionRef,selection:.exec.codexSession.selection,persistence:.exec.codexSession.persistence,kill:.exec.killReason}'
```

在 findings log 逐项记本轮提交、时间、客户端/模型版本、操作者、结果（通过／失败／未做）、可复核的状态变化和下一步。主控填 M1/M2，引用只留“相同／不同／缺失”，工单用本轮 ID。需要人工参与的最小操作是测试账号登录或原生授权，以及实际中文输入法选词和窗口体验确认。其余准备、自动化、状态核对与退出清理可由执行方完成。达到主计划 U19 全部门禁后更新支持状态。
