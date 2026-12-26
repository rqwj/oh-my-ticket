# 用 GitHub Issue 建票与本地派工

本文对应 [v0.8.0 候选版](../releases/v0.8.0.md)的 CLI、Tauri 和 NSH。公开稳定版 v0.7.1 尚无这些入口。首次试用请用独立副本、独立工单库和位于项目以外的独立运行目录。不要用开发版打开日常工作的工单库。

| 想做的事 | 从哪里开始 | 什么时候启动 Agent |
| --- | --- | --- |
| 把一个 Issue 加入 OMT，或关联已有 Ticket | GitHub → 导入 Issue | 导入、刷新、解绑都不会启动 |
| 让 Pi 处理已关联的单张票 | 票内的 GitHub 派工，或 GitHub → 关联票 | 本机核对本次目标、文件、验收脚本、模型和期限，点「确认并运行」 |
| 从开放的 `omt:ready` Issue 挑一件事做 | GitHub → 收件箱 → 读取收件箱 | 点「确认并运行」后新建或复用一张票，登记专用 Run 和一次尝试 |
| 找到上一次执行或要求停止 | GitHub → 派工记录 | 查看或停止不会启动新的尝试 |

只有本机操作员能确认。GitHub 连接器使用本机已登录的 `gh`，只向 GitHub.com 发起读取请求。没有后台抓取、评论指令、Webhook、远程派工或 GitHub 回写。MCP、DSH 和常规批量运行都不能代替本机确认。

在同批开发构建的 DSH 中，可以查看关联票和本地笔记。详情中的「执行」和「加入 run」会禁用，输入框里的工单引用也无法展开成模型消息。若从工单树批量选择，daemon 会拒绝包含受限票的普通批次。要交给 Pi，请回到 OMT 桌面或 CLI 预览并确认本次任务。

## 首次试用

1. 使用同次构建的 CLI、daemon 及桌面随附程序。用绝对路径运行 `omt --version`，候选版应显示 `omt 0.8.0`。保留日常使用的 v0.7.1 安装。
2. 准备一份独立的 Git 仓库副本，一开始就把工单放在这份副本的 `.omt` 下。需要先有 Epic 和下属 Story 或 Substory。全局工单库支持导入，派工还要求当前工作区恰好是所选 Git 根目录下的 `.omt`。
3. 在终端通过 `gh auth status --hostname github.com` 检查已保存的登录配置和仓库读权限。连接器不会转交环境变量里的 `GH_TOKEN` 或 `GITHUB_TOKEN`。不要把 token 放在 URL、任务、文件、启动参数或配置表单里。
4. 在 GitHub → 项目填写 `owner/repo`、默认父项和代码根目录的绝对路径。核对仓库、可见性、工单库及代码路径后再启用。OMT 不会猜测这些目录与 Git 远端的对应关系。
5. 要派工时，在 Harnesses 中启用可信、已登录的 Pi，确保程序位于仓库外且能解析到绝对路径。此流程要求没有附加参数和自定义环境。适用本机执行策略，包括允许 CLI、允许 Pi、并发上限和时限。GitHub 入口只实现 macOS 的受限补丁流程，依赖 `/usr/bin/git`、`/usr/bin/sandbox-exec` 与 `/bin/sh`。宿主侧 Git 优先使用已安装的 Apple Command Line Tools，不向 Pi 或验收脚本转交开发者工具目录。

**兼容性**　启用项目会把这个工单库升级到数据格式 v5。重建索引时应用已有的 GitHub 关联标记也可能启用 v5。未启用且没有标记的 v4 库只读查询后仍为 v4。v0.7.0 和 v0.7.1 均拒绝打开 v5，停用项目或解绑都不会降级。

**备份与回退**　关闭桌面或运行 `daemon-stop` 都不会停止独立运行的执行进程（shim）。备份或回退前，用 `omt exec list --all-homes` 和 GitHub 派工记录核对相关执行，等待完成或明确停止，确认相关 shim 均已退出，再关闭客户端并停止 daemon。复用已有库前，备份完整工单库和运行目录。回退使用独立旧库或恢复升级前的一致备份，保留新库和证据供比对。不要手改 SQLite 版本号。详见[配置解析](config.md)与[迁移指南](migrations.md)。

**备份副本的身份。** 同一工单库的完整备份会保留原工作区 ID。若两个路径下的副本同时加载到一个 daemon，它无法根据这个 ID 唯一确定写入对象，会拒绝指向该 ID 的操作。先核对两个实际目录，保留备份，使用隔离的运行目录只打开目标副本。不要删除数据库或手改 ID。

以下命令使用新建的私有临时目录。示例需要把 `repo` 换成独立的、已受 Git 管理的项目副本。选择**没有现存工单库**的副本，切勿把 `repo` 指到日常工作树。示例中的仓库、票号、路径、回执和编号均需换成实际值。

```sh
# 从本项目开发源码的根目录开始
cargo build --locked -p omt-runtime --bin omt --bin omt-daemon
omt_dev="$PWD/target/debug/omt"
lab="$(mktemp -d)"
export OMT_HOME="$lab/global" OMT_RUNTIME_DIR="$lab/run"
repo="/absolute/path/to/disposable-clone"
tickets="$repo/.omt"
mkdir -p "$OMT_HOME" "$OMT_RUNTIME_DIR"
mkdir "$tickets"  # 此步成功后再继续，若已存在请换用新副本
"$omt_dev" --home "$tickets" daemon-start
"$omt_dev" --home "$tickets" create --type epic --title "个人开发"
"$omt_dev" --home "$tickets" create --type story --parent EPIC-0001 --title "待处理"
"$omt_dev" --home "$tickets" github configure owner/repo --parent STORY-0001 --code-dir "$repo"
# 阅读 warning 和 project，将上一步的 receipt 填入下行
"$omt_dev" --home "$tickets" github configure owner/repo --parent STORY-0001 --code-dir "$repo" --confirm RECEIPT
```

桌面试用也应从设置了上述两个环境变量的终端启动同批开发构建，再打开该副本的工作区。不要把开发进程连接到稳定版的 socket。试用结束后，先确认相关执行均已结束并退出客户端，再在该终端中运行 `"$omt_dev" --home "$tickets" daemon-stop`，关闭终端即可结束这些临时环境设置。

## 导入或关联

输入 `owner/repo#42` 或 `https://github.com/owner/repo/issues/42`。核对目标与来源后选择新建或关联。已有绑定会显示原票。每次只执行预览结果中 `action` 对应的一条写入命令。下面用 shell 函数简化命令，只在上面那个终端中有效。

```sh
omt_issue() { "$omt_dev" --home "$tickets" github "$@"; }
omt_issue state
omt_issue preview 'owner/repo#42'
omt_issue create 'owner/repo#42' --confirm RECEIPT

# 另一个 Issue 关联一张已有票
omt_issue preview 'owner/repo#43' --ticket TICKET-0002
omt_issue attach 'owner/repo#43' --ticket TICKET-0002 --confirm RECEIPT

# 核对已关联来源的当前内容和变化项，确认后只更新来源记录
omt_issue preview --ticket TICKET-0001
omt_issue accept --ticket TICKET-0001 --confirm RECEIPT
```

- 自选父项时，给预览和创建都传 `--parent STORY-0002`，与 `--ticket` 二选一。不能直接挂到根或 Epic。PR、其他主机、非法编号和来源冲突均会拒绝。
- 关联依据本地库、仓库 ID 和 Issue ID，同号的不同仓库互不混淆。重复创建会定位原票或提示重新核对。仓库更名可按身份复核。仓库转移、访问丢失、票文件缺失或标记冲突应先处理来源，避免手工复制标记。
- 远端标题和正文仅供本次核对。终端可见明文，注意录屏、日志和重定向。数据库保存来源身份、仓库名、编号、开关状态、标签状态、可见性和内容摘要。Markdown 保存不透明标记。新票的公开标题采用仓库与编号，私有来源用通用标题。原票笔记不会因来源刷新被覆盖。
- `receipt` 用于比较预览与确认时的实际状态。仓库、父项、目标版本或改写内容发生变化时需重新核对。不要把预览输出自动接到确认命令。若确认后未收到回复，写入可能已生效。先用 `omt_issue state` 核对项目和关联，必要时查看工单内容。若仍需操作，重新预览并核对新回执。

## 确认一次派工

**已关联票**可以直接拟定任务，无需标签。**收件箱**手动完整读取开放且带 `omt:ready` 的候选。每次手动读取都会再次核对仓库身份和可见性，并单独核对未出现在列表内的关联票。完整读取成功后才更新列表。读取中途新增关联，旧结果未覆盖该票时会要求重新刷新。获取失败会标记为不可用并保留上次成功时间。执行中如果收到限流回复，手动刷新和预览也会遵守同一重试时间，迟到的成功响应不能提前解除限流。两条路径最终都要求开放的 Issue、一张未归档且未完成的叶子 Ticket，以及无冲突的运行状态。派工不展开子树。

```sh
# 把这个任务文件保存在仓库外，示例假定两个文件已经提交到 HEAD
cat > "$lab/task.json" <<'JSON'
{
  "goal": "修复计数器从零开始时首次递增的错误，保持其他行为不变",
  "paths": ["src/counter.js"],
  "check": "tests/check-counter.sh",
  "maxDurationSec": 600
}
JSON

# 两种入口选一种。已有工单从票号进入
omt_issue plan --ticket TICKET-0001 --stdin < "$lab/task.json"

# 或先读取收件箱，再用确实位于列表中的 Issue 拟定
omt_issue inbox owner/repo
omt_issue plan 'owner/repo#42' --stdin < "$lab/task.json"
```

核对 `preview` 内的来源、票或父项、Git 基线、任务、文件、验收脚本、模型与时限。保存 `preview.previewId` 作为下列命令的 `PREVIEW_ID`。未确认的预览有效期 10 分钟，daemon 重启后需重新拟定。

```sh
# 放弃时只执行这一行
omt_issue discard PREVIEW_ID

# 决定运行时，在未撤销的预览上执行
omt_issue run PREVIEW_ID --confirm
```

收到 `run` 回执后，比较 `attempt.attemptId` 与提交的 `PREVIEW_ID`。

- `created=true` 时编号相同，已登记新尝试。启动结果看 `attempt.state`。
- `created=false` 且编号相同，返回的是该预览已登记的尝试，没有重复启动。
- `created=false` 且编号不同，同一 Issue 的另一份预览先获确认，**本次提交的任务未启动**。先核对返回的 `attempt.nodeId`、`attempt.preview.source` 和 `attempt.preview.spec`，确认要操作的是那次派工再使用它的编号。

查询或停止时，将 `ATTEMPT_ID` 换成核对过的 `attempt.attemptId`。未收到回执时，先按下节步骤用原预览编号查询。

```sh
omt_issue status ATTEMPT_ID

# 需要停止时
omt_issue stop ATTEMPT_ID --confirm
omt_issue status ATTEMPT_ID
```

- 从本机用自己的话填写 `goal`，最多 4096 字节。模型可用 `model` 指定，时限为 60–3600 秒且不高于本机策略，默认策略上限 1800 秒。默认最多 4 个并发执行，受本机现有任务占用影响。
- 使用干净的 Git 根目录。基线只支持常规文件，最多 20,000 个候选树条目和 64 MiB。符号链接、子模块、索引与基线差异、未忽略的新文件或工作树内容不一致都可能阻止派工。工单目录不会进入候选副本。
- 选 1–12 个已有 UTF-8 文本文件和另一个已提交的 `.sh` 验收脚本，合计最多 256 KiB。按仓库根目录填写字面相对路径，各段使用 ASCII 字母、数字、点、下划线和短横线，不以点或短横线开头。禁止隐藏目录、常见凭据文件、重复路径和通配符。
- **模型会收到本地目标、选定路径及完整文件内容。** 请先检查这些内容是否允许发给 Pi 所选的模型服务。即使仓库私有，也需要单独判断授权。真实调用可能计费。派工会拦截任务、所选文件或提案中部分带常见 GitHub 前缀的疑似令牌，识别范围有限，转发前仍需自行检查。OMT 不自动转交 Issue 原文、评论、工单笔记、验收脚本或 GitHub 凭据。Pi 使用本机登录，处于无工具、无扩展、无 MCP、无持久会话的提案模式。请使用可信的 Pi 安装和本机配置。
- Pi 只能返回指定路径的完整替换文本，输出上限 1 MiB。独立检查使用基线脚本，通过 `/bin/sh` 在只读候选树内运行，网络不可用，只能写临时目录。可执行程序来自系统路径 `/usr/bin:/bin`。验收脚本要提前审阅，能够独立运行。依赖下载、写源码树或直接调用本机用户目录中的构建工具不适合此流程。

## 验收、重试与停止

派工使用单成员 Run，关闭桌面窗口不代表撤销。桌面派工记录和 `omt_issue state` 列出最近 100 条尝试，也会列出更早仍未结束的尝试，包括 `unknown`。更早已结束的派工可凭编号用 `status` 查询。原始工作树不会被应用补丁，工单不会因为脚本退出码为零而自动完成。

| 观察结果 | 处理方式 |
| --- | --- |
| `queued` / `running` / `reported` | 分别对应排队、执行和已收到候选。等待独立验收，用 `status` 复查进度 |
| `verified` | 查看 `attempt.evidence`、`attempt.candidateHash` 和 `patchPath`。先人工审查。若文件缺失或摘要不一致，显示 `patchUnavailable`，不要应用 |
| `failed` / `verificationFailed` | 区分执行失败与验收失败，查看原因及退出码。排查后在原票上重新拟定，再次确认才会新建尝试 |
| `stopping` / `stopped` | 前者仅表示已撤销接纳，后者表示已确认停止。停止动作根据受管执行身份核对进程 |
| `unknown` | 用同一编号复查。希望取消时可明确请求停止。只有确认执行从未领取、或已收到执行端的终止回执，才能释放这张票。已经领取且无法确认终止的尝试会继续阻止重派 |

**确认后未收到回执**　不要重发 `run`。先用 `omt_issue status PREVIEW_ID` 查询原预览编号。若返回 `attempt`，核对任务并保存 `attempt.attemptId`。若只返回 `preview` 或查不到该编号，用 `omt_issue state` 按 Issue 核对是否有其他预览获确认。仅有预览时不能用它停止派工。

**NSH 断线**　点「重新连接」后在原工作区核对派工记录。重连不会重放操作。「启动结果未知」提醒只保留在当前应用进程内，隐藏提醒或退出应用前请保存编号。隐藏提醒不会停止派工。

**停止与复查**　执行器有 10 秒注册宽限期，超过后若仍没有可核实的执行记录，查询可能显示 `unknown`。需要取消时，核对派工后在记录中确认停止，或用 `omt_issue stop ATTEMPT_ID --confirm`。随后重新查询，以最终回执为准。若验收先完成，按返回的验收结果处理。仍为 `stopping` 或 `unknown` 时不要重派。通用的单个停止和批量停止会拒绝 GitHub 派工，并保留派工记录。批次中其他执行仍可停止。请保留工单库和运行目录，不要删除记录强制重试。

核对补丁时先切到原项目目录，比较实际 HEAD 与 `attempt.preview.base`，比较摘要与本次 `candidateHash`。将 `patch_path` 设为本次 `status` 返回的 `patchPath`。以下命令只检查补丁。

```sh
git -C "$repo" rev-parse HEAD
shasum -a 256 "$patch_path"
git -C "$repo" apply --stat "$patch_path"
git -C "$repo" apply --check "$patch_path"
```

补丁保存在 `OMT_RUNTIME_DIR` 下的 `github-patches/<homeId>/<attemptId>/candidate.patch`。删除普通 Agent 记录不会删除这里的补丁。老开发构建曾把补丁放在 Agent 目录内，查询仍可找回并校验，存在旧补丁时会拒绝删除该 Agent。清理或迁移运行目录前，先保存需要的补丁与回执。进程崩溃后，启动检查只有在能核实归属、相关进程均已退出且锁已释放时才回收工作副本。没有归属记录的早期临时目录会保留。

完整补丁和本地目标可能包含私有代码，运行目录也需限制访问。验收通过只代表这份补丁在记录的基线和脚本下通过了本次检查，合入前还需人工审阅差异并运行项目自己的回归测试。

派工会在确认、领取、汇报及验收等关键节点重新读取来源。手动刷新可以更早观察变更。已观察到的关闭、需求变化、来源失联、收件箱任务移除就绪标签等会撤销相应授权。两次读取之间如果发生关闭又重开且最终数据相同，轮询无法还原中间事件。重新打开不会自动派工。

## 恢复工单和批次

从 Markdown 重建索引时，OMT 会根据父项声明及目录结构核实层级。保留了子票却丢失 GitHub 父票，或父项与目录不一致时，请先从备份恢复缺失的文件并核对层级。无法确认父项的子票不能加入普通执行。普通批次因还原或切换源码而包含受保护的票时，可在 Runs 中取消批次，整理工单后再重新安排。GitHub 专用批次仍需从派工记录停止。

若祖先和子项改标题后都需要重命名各自的目录，`reindex` 会拒绝同时移动。先恢复子项的原标题，离线重建索引，让子目录随父目录一起移动。再给子项改标题，单独做第二次离线重建。

## 停用与解除关联

下列动作可以离线执行。先省略 `--confirm`，核对预览后用相同参数加上 `--confirm RECEIPT`。每一步需要自己的回执。

```sh
omt_issue disable owner/repo
omt_issue unlink --ticket TICKET-0001
# 可选。新标题与正文放在仓库外的 JSON 文件中
omt_issue localize --ticket TICKET-0001 --stdin < "$lab/rewrite.json"
```

停用保留项目历史，撤销待执行的授权，执行中的任务需继续查证停止结果。解绑前先处理活动执行。解绑保留原票和笔记，也保留执行限制。恢复关联可在「导入 Issue」中显式选择原票。要转成普通工单，先备份笔记，再用仅含 `title` 和 `body` 两个非空字符串的 JSON 预览并确认改写。确认会替换原有标题和正文。预览回执包含原工单 Markdown 的文件摘要。若确认前在编辑器里修改了笔记，即使数据库版本号没变也需要重新预览。先把新笔记合并到待写内容再确认。
