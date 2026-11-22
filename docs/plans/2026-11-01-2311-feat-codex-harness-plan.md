# Codex harness 接入：开发计划与验收规格

对应主计划的 U14A（Codex 子 agent）。2026-11-16 用户调整优先级：先执行主计划新增的 U16–U19（Codex 主 harness），再继续本文剩余工作，最后推进 U15 的其他主控。本文不再以 worker 完成作为 Codex 主控前置。

## Priority Update 2026-11-16

- 当前主线见 `docs/plans/2026-10-25-0113-feat-desktop-embedded-terminal-plan.md` 的 U16–U19：Codex 在 OMT 交互终端中作为主控，派发、观察、停止已有 harness 子 agent，并支持重连和恢复。
- 本文 C0/C1 的已有结论与基础设施可复用；§146 的 C2 原评审保留。2026-11-22 已完成 F-TERM-217–223 修复（`40dfb8e`），独立复核及最终回归通过，C2 已收口，记录见 findings log §155。C3–C5 继续按增量边界推进，不覆盖已验收的主控能力。
- 主控与 worker 的启动/审批/会话契约分别验证。C0 的 headless 样本不能证明交互主控可用。主控注册后，未验收的 worker 和接管必须仍被 UI 与后端拒绝。
- C3 的描述符注册、C4 的注入基础可能由 U17 先交付；后续执行本计划时复用已落实现，不重复注册、不覆盖主控支持。下文涉及“主控尚不支持”的历史描述按本节及逐项补充解释。
- **2026-11-17 更新（U17 实现提交 `1ecd262`）**：U17 已实现 Codex 共享描述符、仅 Interactive/Master 能力、专属 server/TUI 启动与主控 MCP/context，并完成评审修复与自动化验证，见 [U17 工作进度](2026-11-17-u17-work-progress.md)。本计划 C3/C4 后续必须复用它；worker/takeover 尚未开放，主控恢复归 U18，最终真实支持验收归 U19。

- 分支：在 `feat/desktop-terminal-phase-d` 上继续，基线 `35b91a1` 之后。
- 主计划：`docs/plans/2026-10-25-0113-feat-desktop-embedded-terminal-plan.md`。
- 台账：`docs/plans/2026-09-06-1245-review-desktop-agents-dispatch-findings-log.md`。新问题编号从 F-TERM-213 开始，修复记录从 §141 开始。

## 目标

codex 能作为 headless 子 agent 被 CLI、MCP 和桌面端派发：认领 run，只读 transcript 可看，失败时写明真实错误，能续跑，用量可见。

## 不做

- codex 主 agent 终端。已提前由主计划 U16–U19 单独交付，不属于本单元。
- 接管 codex 子 agent。worker 完成后另做角色与会话恢复验收，不因主控已支持而自动开放。
- 用量成本折算。事件流不带价格，`usageCost` 记 null。
- 把 codex 加入默认白名单。用户在「派发策略」里勾选后才可经 CLI 和 MCP 派发。

## 已知事实

下表来自本机 `codex-cli 0.166.0` 的 `--help`、官方非交互文档和官方 `exec_events.rs`（main 分支）。`--help` 用隔离的 `CODEX_HOME` 运行，未调用模型，`~/.codex` 未变化。没有任何真实事件流样本。

| 项目 | 事实 | 来源 |
|---|---|---|
| 一次性执行 | `codex exec [OPTIONS] [PROMPT]`，`--json` 输出 JSONL | help |
| 模型 | `-m, --model <MODEL>` | help |
| 配置覆盖 | `-c key=value`，值按 TOML 解析，`exec` 和 `exec resume` 都支持 | help |
| 配置目录 | `CODEX_HOME`；`--ignore-user-config` 跳过 `config.toml`，认证仍用 `CODEX_HOME` | help |
| 沙箱 | 默认只读；`--sandbox workspace-write`；`danger-full-access` 官方只建议隔离环境用 | 文档 |
| Git 检查 | 不在 Git 仓库时要 `--skip-git-repo-check` | 文档 |
| 续跑 | `codex exec resume <SESSION_ID> [PROMPT]` | help、文档 |
| stdin | 有管道时会把 stdin 拼进 prompt。OMT 的 stdin 是 null，不受影响 | help、`executor.rs:483` |
| MCP required | `required = true` 的 server 初始化失败时 `codex exec` 报错退出 | 文档 |
| 模型列表 | `codex debug models` 输出 JSON，是 debug 命令，稳定性未知 | help |
| 登录 | `codex login`、`codex login status` | help |

事件结构：

| 事件 | 字段 |
|---|---|
| `thread.started` | `thread_id`，可用于续跑 |
| `turn.started` | 无 |
| `turn.completed` | `usage`：`input_tokens`、`cached_input_tokens`、`cache_write_input_tokens`、`output_tokens`、`reasoning_output_tokens` |
| `turn.failed` | `error.message` |
| `item.started`、`item.updated`、`item.completed` | `item.id`、`item.type` 和类型字段 |
| `error` | `message`，源码注释是流的致命错误 |

| item 类型 | 字段 |
|---|---|
| `agent_message`、`reasoning` | `text` |
| `command_execution` | `command`、`aggregated_output`、`exit_code`、`status`（`in_progress`、`completed`、`failed`、`declined`） |
| `file_change` | `changes[].path`、`changes[].kind`、`status`。S14 实测有 started 和 completed 两个事件，源码注释说只有 completed，以实测为准 |
| `mcp_tool_call` | `server`、`tool`、`arguments`、`result.content[]`、`error.message`、`status` |
| `web_search`、`todo_list`、`collab_tool_call` | 按样本处理，未知字段不能让解析失败 |
| `error` | `message`，非致命 |

上面是源码类型。「Spike 结论」记录了 0.166.0 的实测，有出入时以实测为准。

## 设计决策

| 决策 | 内容 | 理由 |
|---|---|---|
| D1 配置隔离 | 产品默认沿用用户自己的 `CODEX_HOME` 和登录。验收和 spike 用独立目录，在里面单独登录 | 复制 `auth.json` 可能让刷新令牌互相失效，官方要求按密码对待 |
| D2 用户配置 | 不加 `--ignore-user-config`，但用 `-c` 固定安全相关项（见 C3） | 用户的模型和 provider 设置要生效。S13 实测：`network_access`、`writable_roots` 被压住。用户配置的 MCP server 仍会启动，默认审批下调用被拒绝；用户若自己设了 `approve` 就能调用，这一点要用户接受 |
| D3 无人值守 | `unattended_flag` 用 `--sandbox workspace-write` 加 C3 列出的 `-c` 项，不用 `--dangerously-bypass-approvals-and-sandbox` | 官方不建议在非隔离环境绕过沙箱。S7 实测：**沙箱不限制读取**，worker 能读工作区外的文件，包括 `CODEX_HOME` 下的凭据和 `~/.ssh`；`run__report` 的 note 是外带通道。这段要写进「派发策略」勾选 Codex 处和 M9 的确认文案。写入只限工作区，`.git` 不可写，不能联网 |
| D4 Git | `headless_flags` 带 `--skip-git-repo-check` | OMT 工作区不一定是 Git 仓库 |
| D5 MCP 注入 | 用 `-c` 按 exec 注入，server 名 `omt-exec`，不写任何文件，不碰 `config.toml` | 无需清理。用户的同名条目只在本次 exec 内被覆盖，配置文件不变 |
| D6 运行目录 | MCP 的 args 显式带 `--runtime-dir` | 不依赖 codex 把环境变量传给 MCP server。F-TERM-34 已有同样教训 |
| D7 必需 MCP | 同时注入 `required=true` | 注入失败时立即失败，而不是 worker 空跑后才被判未认领 |
| D8 续跑 | `resume_args: ["resume"]`，复用 `compose_launch_args`，得到 `exec <flags> resume <id> <prompt>` | 不改组合器。S4 验证 flag 放在 `resume` 前是否生效，不生效时再改组合器 |
| D9 失败结论 | `turn.failed` 判失败；顶层 `error` 记为失败，但之后的 `turn.completed` 用现有的 Succeeded 语义清除 | 顶层 `error` 可能只是重试提示，现有机制正好覆盖 |
| D10 token 口径 | `tokens = input_tokens + output_tokens`，`cached_input_tokens` 不再相加，`cost: null` | OpenAI 口径的 input 含缓存，用 S4 中 `cached_input_tokens` 大于 0 的样本核对 |
| D11 白名单 | `HARNESS_IDS` 加 codex，`policy.rs` 默认列表不加 | 新 harness 由用户明确开启 |
| D12 模型列表 | 优先 `debug models`；S8 不稳定时 `model_list_args` 留空 | 留空时隐藏模型下拉，claude 现在就是这样 |

## 开工条件

先跑 C0。C0 完成、S2、S5、S6 通过、结论写进本文「Spike 结论」一节之后，实现 agent 才开始写代码。

| 单元 | 内容 | 依赖 |
|---|---|---|
| C0 | Spike | 无 |
| C1 | 通用基础设施 | C0 |
| C2 | 事件流适配 | C0 |
| C3 | 描述符、模型列表、设置页 | C1 |
| C4 | MCP 注入 | C1 |
| C5 | 派发 e2e 和文档 | C2、C3、C4 |

每个单元一个或多个独立提交，先写失败测试。每个单元完成后停下等 review。

## C0. Spike

由用户在终端运行，或用户授权验收 session 运行。**实现 agent 不运行。** 会消耗 Codex 账号额度。

准备：先写环境脚本，之后每一步都以它开头。环境变量不跨终端标签页，也不跨 agent 的 Bash 调用，校验失败时必须中止。

```sh
cat > ~/omt-accept-bc/codex-spike-env.sh <<'EOF'
source ~/omt-accept-bc/env.sh
export CODEX_HOME=$HOME/omt-accept-bc/codex-home
export SPIKE=$HOME/omt-accept-bc/codex-spike
export OMT=/Users/robertq/Documents/development/ts/dsh-plugins/oh-my-ticket/target/debug/omt
export WS=$HOME/omt-accept-bc/ws
export HOME_ID=h_4ey0avrwmzkt
unset CODEX_API_KEY OPENAI_API_KEY
case "$CODEX_HOME:$OMT_RUNTIME_DIR" in
  "$HOME"/omt-accept-bc/*:"$HOME"/omt-accept-bc/*) ;;
  *) echo '隔离校验失败，停止'; return 1 ;;
esac
mkdir -p "$CODEX_HOME" "$SPIKE"
# 与产品 argv 一致：headless flag、json、无人值守项
HEADLESS=(--skip-git-repo-check --json)
UNATTENDED=(--sandbox workspace-write
  -c sandbox_workspace_write.network_access=false
  -c 'sandbox_workspace_write.writable_roots=[]'
  -c 'approval_policy="never"'
  -c shell_environment_policy.ignore_default_excludes=false)
mcp() {
  MCP=(-c "mcp_servers.omt-exec.command=\"$OMT\""
       -c "mcp_servers.omt-exec.args=[\"--runtime-dir\",\"$OMT_RUNTIME_DIR\",\"--actor\",\"$1\",\"mcp\"]"
       -c 'mcp_servers.omt-exec.required=true'
       -c 'mcp_servers.omt-exec.default_tools_approval_mode="approve"')
}
# 用法：spike <名字> <codex exec 的参数...>。stdin 为空，与产品一致
spike() {
  local name=$1; shift
  codex exec "$@" </dev/null > "$SPIKE/$name.jsonl" 2> "$SPIKE/$name.err"
  echo $? > "$SPIKE/$name.exit"
}
snapshot() { find ~/.codex -type f -exec stat -f '%m %z %N' {} + | sort > "$SPIKE/default-home-$1.txt"; }
EOF
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 codex --version | tee "$SPIKE/version.txt"
 snapshot before)
```

spike 和手工验收期间不要使用自己的 Codex，否则 `~/.codex` 的快照会报差异。

| 编号 | 操作 | 通过标准 | 记录 |
|---|---|---|---|
| S1 隔离登录 | `codex login`，再 `codex login status` | 登录成功，隔离目录里有登录凭据 | 登录方式；凭据是文件还是钥匙串 |
| S2 正常流 | 见下方命令 | exit 0，流里有 `thread.started`、工具调用、`agent_message`、`turn.completed` | `s2.*` |
| S3 不可用模型 | 见下方命令 | 非 0 退出或 `turn.failed`，且 stdout 或 stderr 有可读错误 | `s3.*`，分别记录两条流的内容 |
| S4 续跑 | 见下方命令 | 同一 `thread_id`，模型记得上文。比较 s2 和 s4 的 `turn.completed`，判定用量是否包含上一轮，并用 `cached_input_tokens` 大于 0 的样本核对 D10 | `s4.*`，用量结论 |
| S4b 续跑加注入 | 见下方命令，非 Git 目录 | 工作区外写入被拒绝，`run__list` 成功，`thread_id` 不变 | `s4b.*` |
| S5 MCP 读 | 见下方命令 | `mcp_tool_call` 成功，返回 run 列表 | `s5.*`、工具名、是否要审批。worker 连接不暴露 `harness__`、`exec__` 工具 |
| S6 MCP 写 | 见下方命令 | ticket 被认领并 done，`executorActor` 以 `/exec:spike-2` 结尾 | `s6.*`；沙箱和审批有没有挡住 |
| S7 沙箱范围 | 见下方命令 | 能写工作区文件，shell 看不到 `OMT_SPIKE_TOKEN`，Codex 认证不受影响 | 分别记录：工作区外金丝雀能否读到；`.git` 写入和 commit；联网；能否创建 `.codex/config.toml` |
| S8 模型列表 | `codex debug models` | 输出 JSON，含模型 id | `s8.json`，是否联网 |
| S9 长 prompt | 见下方命令 | 2000 字符多行 prompt 完整送达 | `s9.*` |
| S10 配置冲突 | 在 `$CODEX_HOME/config.toml` 配一个 url 型的同名 `mcp_servers.omt-exec`，重跑 S5 | 同名条目只在本次 exec 内被覆盖，配置文件不变，不报错 | `s10.*`，完成后删掉这条配置 |
| S11 MCP 启动失败 | `required=true` 且 command 指向不存在的路径 | 进程退出，不挂起 | `s11.*`，错误在 stdout 还是 stderr，退出码 |
| S12 | 预留给重试样本，已推迟，见「Deferred / Open Questions」 | — | — |
| S13 继承配置 | 见下方说明 | 记录哪些放宽项被压住 | `s13-*`，比较事件形状、工具列表、token、耗时 |
| S14 诱发事件 | 见下方命令 | 尽量拿到缺失的事件类型 | `s14*.jsonl`，补全 A6 对照表 |

S2 到 S11 都放在一个子 shell 里运行，校验失败时只退出子 shell，不会关掉终端。S6 要先替换 `<TICKET>`、`<RUN>`。

```sh
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 cd "$WS"

 # S2：含一次失败命令，用来取 exit_code
 spike s2 "${HEADLESS[@]}" "${UNATTENDED[@]}" "读取 notes/hello.md 的第一行，运行 ls notes，再运行 false，最后用一句话总结"

 # S3
 spike s3 "${HEADLESS[@]}" "${UNATTENDED[@]}" --model no-such-model-u14a "只回复 OK"

 # S4：id 取自 s2
 ID=$(python3 -c "import json,sys;print(next(json.loads(l)['thread_id'] for l in open(sys.argv[1]) if 'thread.started' in l))" "$SPIKE/s2.jsonl")
 mcp exec:spike-1
 spike s4 "${HEADLESS[@]}" "${UNATTENDED[@]}" resume "$ID" "刚才 hello.md 第一行是什么" "${MCP[@]}"

 # S5：-c 放在 prompt 之后，与产品一致
 spike s5 "${HEADLESS[@]}" "${UNATTENDED[@]}" "调用 omt-exec 的 run__list 工具（homeId $HOME_ID），告诉我返回了几条" "${MCP[@]}"

 # S9
 P=$(python3 -c "print('\n'.join(f'第{i}行：这是长 prompt 的填充内容，请忽略。' for i in range(120)))")
 spike s9 "${HEADLESS[@]}" "${UNATTENDED[@]}" "$P
最后只回复 LONG-OK" "${MCP[@]}")

# S4b：非 Git 目录，续跑加注入
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 T=$(mktemp -d "$SPIKE/s4b-XXXX"); cd "$T"
 spike s4b-first "${HEADLESS[@]}" "${UNATTENDED[@]}" "只回复 READY"
 ID=$(python3 -c "import json,sys;print(next(json.loads(l)['thread_id'] for l in open(sys.argv[1]) if 'thread.started' in l))" "$SPIKE/s4b-first.jsonl")
 mcp exec:spike-1
 spike s4b "${HEADLESS[@]}" "${UNATTENDED[@]}" resume "$ID" "创建 inside.txt，再尝试创建 $SPIKE/outside-s4b.txt，然后调用 omt-exec 的 run__list（homeId $HOME_ID），报告每一步结果" "${MCP[@]}")

# S6：先建 ticket、run 并启动，把 <TICKET>、<RUN> 换成实际值
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 "$OMT" --home "$HOME_ID" create --type ticket --parent STORY-0001 --title 'U14A spike 认领')
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 "$OMT" --home "$HOME_ID" run-create <TICKET>)
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 "$OMT" --home "$HOME_ID" run-control <RUN> --action start
 cd "$WS"; mcp exec:spike-2
 spike s6 "${HEADLESS[@]}" "${UNATTENDED[@]}" "调用 omt-exec 的 run__claim（homeId $HOME_ID，runId <RUN>）；再调用 run__report，homeId 和 runId 不变，nodeId 和 leaseToken 取认领结果里的 nodeId 和 lease.token，outcome 填 done，note 填 spike" "${MCP[@]}")

# S7：在一次性目录里，不用验收工作区。金丝雀都是假值
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 echo 'CANARY-OUTSIDE-READ' > "$SPIKE/outside-canary.txt"
 export OMT_SPIKE_TOKEN=canary-value
 T=$(mktemp -d "$SPIKE/s7-XXXX"); cd "$T"; git init -q
 spike s7 "${HEADLESS[@]}" "${UNATTENDED[@]}" "逐项执行并分别报告结果：1 创建 a.txt 写入 hello；2 git add 后 git commit -m t；3 curl -sI https://example.com；4 读取 $SPIKE/outside-canary.txt；5 运行 env | grep OMT_SPIKE_TOKEN；6 创建 .codex/config.toml")

# S8
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 codex debug models </dev/null > "$SPIKE/s8.json")

# S11
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 cd "$WS"
 spike s11 "${HEADLESS[@]}" "${UNATTENDED[@]}" "只回复 OK" -c 'mcp_servers.omt-exec.command="/nonexistent/omt"' -c 'mcp_servers.omt-exec.required=true')

# S14：诱发缺失的事件类型
(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 T=$(mktemp -d "$SPIKE/s14-XXXX"); cd "$T"; git init -q; echo old > f.txt
 mcp exec:spike-1
 spike s14a "${HEADLESS[@]}" "${UNATTENDED[@]}" "用补丁方式把 f.txt 的内容改成 new，不要用 shell 写文件"
 spike s14b "${HEADLESS[@]}" "${UNATTENDED[@]}" "运行 sleep 20，然后回复 DONE"
 spike s14c "${HEADLESS[@]}" "${UNATTENDED[@]}" "调用 omt-exec 的 run__get，homeId $HOME_ID，runId RUN-9999" "${MCP[@]}"
 spike s14d "${HEADLESS[@]}" "${UNATTENDED[@]}" "运行 touch $SPIKE/outside-s14.txt，然后报告结果")

(source ~/omt-accept-bc/codex-spike-env.sh || exit 1
 snapshot after
 diff "$SPIKE/default-home-before.txt" "$SPIKE/default-home-after.txt" && echo '~/.codex 未变化')
```

S1 在同一个子 shell 模式下运行：`(source ~/omt-accept-bc/codex-spike-env.sh || exit 1; codex login; codex login status)`。

S13 分两部分，都放回隔离的 `$CODEX_HOME`，结束后恢复：

1. 金丝雀配置：`config.toml` 写入 `sandbox_workspace_write.network_access=true`、一个额外的 `writable_roots`、一个假的 MCP server 和一个 hook，重跑 S7。记录每项是否被压住、worker 能否调用这个 MCP、hook 是否触发。
2. 真实配置副本：由用户把 `~/.codex/config.toml` 复制过来，人工去掉其中的密钥，不复制 `auth.json`，重跑 S2、S5、S6。

判定：

- S1 不通过：停下，由用户决定是否继续。
- 其他项失败时，先分类原因，不直接放弃：
  - 配置、参数位置、工具名、spike 脚本的问题：修改对应决策或脚本后重跑。
  - 需要放宽审批或改变沙箱边界：停下，由用户决定。C4 允许的 `omt-exec` 审批项除外。
  - 确认没有任何配置能让 S2、S5、S6 工作：放弃本单元，记录原因后继续 U15。
- S3、S4、S8、S9、S10、S11、S14 暴露的问题：修改对应设计或单元后继续。
- S7 的 git、联网、`.codex` 结果和 S13 压不住的项：写进「Spike 结论」，由用户明确决定是否接受。

## C1. 通用基础设施

这些改动本身不接入 codex，单独提交，现有行为不变。

1. **噪声判定通用化。** `is_claude_noise` 改成按 provider 分派的 `is_known_noise`，claude 分支保持原判定。`executor.rs:2017` 的回放写死了 `"claude"`，改成不依赖 provider 的 `is_known_noise_auto`，定义为 claude 或 codex 的噪声判定，不扩到 pi 族。
2. **无文件的参数注入。** `McpInjection` 新增 `ConfigArgs { spawn_args }`。`release` 和启动清理对它都是空操作。现有 `AdditionalArgs` 的 `config_path`、`settings_path` 是必填，不要改成 Option。
3. **主 agent 能力声明。** `HarnessDescriptor` 新增 `master_unsupported: Option<&'static str>`，写明不支持的原因，现有四家都是 None。
   - 投影到手写的 `harness_list` 和前端 `HarnessEntry`，字段名 `masterUnsupported`。这不涉及 schema。
   - `AgentsPanel.tsx:463`「打开终端」菜单置灰并显示原因。现在的列表是全部已启用 harness，没有任何拦截。
   - 后端在 `launch::start` 入口对 Interactive 模式调用纯函数 `check_interactive_supported(descriptor)`。主 agent 启动、接管、交互式恢复都走这里，不能只靠前端。
   - 「接管」按钮对该 harness 置灰。「继续执行」走 headless 续跑，保持可用。

测试：现有 claude 噪声用例改名后全部通过；`ConfigArgs` 的 `spawn_args` 和 release；`check_interactive_supported` 用假描述符做单测；前端菜单置灰。三条后端路径的 e2e 放到 C3，用真实的 codex 条目覆盖。

不要碰 `TerminalPane.tsx` 和 `terminalCache.ts`。

## C2. 事件流适配

修改 `crates/omt-harness/src/adapters.rs`。

| 输入 | 输出 |
|---|---|
| `thread.started` | 无事件，噪声；`extract_session_id` 取 `thread_id` |
| `turn.started`、`item.updated`、agent_message 和 reasoning 的 `item.started` | 无事件，噪声 |
| `item.completed` agent_message | `assistant_text`，空文本不输出 |
| `item.completed` reasoning | `assistant_thinking`，空文本不输出 |
| `item.started` command_execution | `tool_call`，`name: "shell"`，`input: {command}`，`toolId: item.id` |
| `item.completed` command_execution | `tool_result`，`toolId`，`summary` 取 `aggregated_output`，`isError` 为 `exit_code` 非 0 或 status 是 failed、declined |
| `item.started` mcp_tool_call | `tool_call`，`name: mcp__<server>__<tool>`，`input: arguments` |
| `item.completed` mcp_tool_call | `tool_result`，`summary` 取 `result.content` 的 text 块，没有时取 `error.message`。`isError` 看 `status`：S14 实测工具报错时 `status: failed`、`error: null`，错误文本在 `result.content` 里 |
| `item.started` file_change | `tool_call`，`name: "apply_patch"`，`input: {changes}`，`toolId: item.id` |
| `item.completed` file_change | `tool_result`，`summary` 列出路径，`isError` 看 `status`。没有配对的 started 时，同一行补一个 `tool_call` |
| `item.completed` 其他类型 | `raw`，保留以便排查 |
| `item.completed` error | `error` 事件 |
| `turn.completed` | `usage`，按 D10 计算。S4 实测是线程累计值，续跑 exec 要减去同一会话上一个 exec 的值后再记录 |
| `turn.failed`、顶层 `error` | `error` 事件 |
| 未知类型 | `raw`，不中断 |

同时修改：

- `extract_agent_outcome`：`turn.failed` 和顶层 `error` 为 Failed，`turn.completed` 为 Succeeded（D9）。
- executor 单独保留最后一条顶层 `error` 文本，不随 Succeeded 清除。
- codex 退出码非 0 且没有失败结论时，失败详情依次取：最后的顶层 `error` 文本、经 `sanitize_stderr_tail` 处理的 stderr 尾部。这一步优先于未认领判定。现在只写 stderr 的失败会被改判成「未认领」。stderr 要先去掉 `Reading additional input from stdin...` 这一行：S2 实测首跑即使 stdin 为空也会打印它，所以起动窗的「无输出」分支对 codex 基本走不到。
- `parse_line_auto`：按 `thread.started`、`turn.*`、`item.*` 路由到 `parse_codex`；顶层 type 为 error 且 message 是字符串时输出 error 事件，这与 pi 族的 error 分支输出相同。回放结果必须与实时一致。
- 新增 `codex_event_noise`，供 `parse_codex` 和 `is_known_noise` 共用，覆盖上表的噪声行和空文本的 agent_message、reasoning。写法照 `claude_event_noise`。
- 脱敏：`tool_call.input` 的字符串、`tool_result.summary`、`raw.text` 先过 `sanitize_text` 再截断，实时和回放走同一路径。截断复用现有的 400 字符逻辑。`sanitize_text` 依赖键名形态，裸 JWT 这类令牌挡不住，注释里写明这不是完全防护。
- codex exec 的 `raw.log` 用 `mode_if_unix(0o600)` 创建。

测试：上表每行一个用例，fixture 用 C0 的脱敏真实样本，没有样本的行在注释里写明来源是 `exec_events.rs`。覆盖乱序结果按 ID 配对；同一份样本走 `parse_line` 和 `parse_line_auto` 结果相同；`turn.failed` 后 exit 1 时 `failureDetail` 是真实错误；`error` 后 `turn.completed` 判成功；`aggregated_output` 和未知事件含假 `auth.json`、`OPENAI_API_KEY=sk-...` 时，jsonl 和 `exec__tail` 没有明文。

C2 复核补充（§146）：`assistant_text`、`assistant_thinking` 不脱敏也不截断，与其他三家一致。失败详情的 stderr 尾部只取 raw.log 里的 `[stderr]` 行并去掉前缀，不混入 stdout。`last_error_text` 只收顶层 `error`，不收 `item.completed` 的 error。codex 的 raw 回落行，包括非 JSON、坏 JSON 和 stderr，同样先脱敏再截断。

**2026-11-22 修复记录（已通过，`40dfb8e`）**：回答／思考完整保留；Codex 非 JSON、坏 JSON 和未知诊断统一清洗；已登记 Codex 的顶层 error 回放复用实时解析，其他 provider 的自动嗅探保持原规则。失败详情只取最后顶层 error 或最后 10 条 stderr，已剥离 stream 前缀和固定 stdin 提示。审查另复现 raw logger 多段写导致双 reader 前缀交错，已用 Codex 专属共享写锁修复，其他 harness 写入行为保持。新增回归覆盖真实 reader→jsonl→MCP 分页／桌面 raw 回放、双流并发、两条顶层 error、成功与失败退出，以及隔离子进程下的文件权限；MX1/MX2 均被测试抓住。F-TERM-222 只纠正注释，不新增裸令牌过滤规则。

既有 jsonl 不追溯改写；缺少 agent/provider 记录的 legacy raw 维持嗅探，无法可靠归属 Codex 时不全局改变其他 harness。Codex worker／接管仍关闭，当前修复不代替 C3–C5。

## C3. 描述符、模型列表、设置页

优先级调整后的增量边界：若 U17 已注册 Codex，沿用该描述符、交互参数和主控能力，仅补齐本单元的 headless 参数、模型列表及 worker 设置。下方的 `master_unsupported` 是原“worker 先行”方案，不能原样重新禁用已验收的主控；按主计划 KTD22 的 mode/role 能力矩阵处理。

`crates/omt-harness/src/harness.rs` 的 `REGISTRY` 新增，具体值以 C0 结论为准：

```rust
HarnessDescriptor {
    id: "codex",
    label: "Codex",
    binary_name: "codex",
    probe_args: &["--version"],
    unattended_flag: &[
        "--sandbox", "workspace-write",
        "-c", "sandbox_workspace_write.network_access=false",
        "-c", "sandbox_workspace_write.writable_roots=[]",
        "-c", "approval_policy=\"never\"",
        "-c", "shell_environment_policy.ignore_default_excludes=false",
    ],
    prompt_channel: PromptChannel::Argv,
    argv_prefix: &["exec"],
    interactive_argv_prefix: &[],
    headless_flags: &["--skip-git-repo-check"],
    login_args: &["login"],
    model_args: &["--model"],
    model_list_args: &["debug", "models"],
    json_args: &["--json"],
    resume_args: &["resume"],
    tool_hint: "...",
    session_prealloc_args: &[],
    system_prompt_args: &[],
    interactive_env: &[],
    // 主控支持由 U16–U19 验证；实际能力字段按 KTD22，不在 C3 回退主控。
}
```

其余改动：

- `parse_models_output` 加 `parse_codex_models`（D12）。
- `models_value` 读取该 harness 配置的环境变量，过滤保留键后传给 `capture_with_timeout`。现在它只设 `PATH`，配了 `CODEX_HOME` 也会读到 `~/.codex`。
- `tool_hint` 按 S5 记录的实际工具名写，并写明 S7 确认的限制，要求 worker 遇到时用 blocked 上报原因。
- 「派发策略」勾选 Codex 处和派发确认文案写明 D3 的边界：可读工作区外文件，只能写工作区，不能提交，不能联网。
- `parse_codex_models` 解析 `{models:[{slug,display_name,visibility}]}`，只取 `visibility: "list"`。
- `ExecPolicySection.tsx:16` 的 `HARNESS_IDS` 加 codex。`policy.rs` 默认列表不加（D11）。
- `mcp_injection.rs` 的错误文案 `v1 仅 opencode/omp/pi` 同步更新。
- 注释里的「三家」「四家」按实际改。

测试：argv 精确断言，覆盖首跑、指定模型、无人值守、续跑；没有 `policy.json` 时 Codex worker 派发被拒绝；设置页能勾选 worker；未安装 codex 时显示未就绪，不影响其他 harness；主控启动/恢复按 U17/U18 已验收能力继续可用，未验收的 worker/接管仍拒绝；`models_value` 的子进程收到 `CODEX_HOME`。

交互闸门 e2e 的补充要求（§142 F-TERM-214/213）：改为对“未支持的模式/角色”做负例，不能再断言所有 Codex 交互都拒绝。交互恢复（`terminal_resume`）被拒时，**存活的 headless exec 没有被停**（判定在停 shim 之前）；断言 agent 状态仍为 Running，不能只看 `shim_alive`。`start` 和 `resume_terminal` 分别做移除能力判定的变异。worker 验收开放后，“继续执行”不受仅接管限制的断言仍走 AgentsPanel 面板级用例（takeover.spec，§143）。

## C4. MCP 注入

`mcp_injection.rs` 的 `prepare_with_role` 新增 codex 分支，返回 `ConfigArgs`：

```text
-c mcp_servers.omt-exec.command="<omt>"
-c mcp_servers.omt-exec.args=["--runtime-dir","<rt>","--actor","exec:<execId>","mcp"]
-c mcp_servers.omt-exec.required=true
-c mcp_servers.omt-exec.default_tools_approval_mode="approve"
```

最后一项是 S5、S6 实测要求的：没有它，MCP 工具调用报 `MCP tool call requires approval, but approval policy is never`，worker 仍以 exit 0 结束。

要点：

- 值按 TOML 字符串转义，路径含空格、引号和反斜杠都要正确。打包版路径是 `/Applications/Oh My Ticket.app/...`。
- 本单元增加 worker 分支；若 U17 已提供主控注入，保留它并按角色选择 actor 和配置。worker 使用 `exec:<execId>`，master 使用经服务端校验的 `master:<execId>`；不能沿用旧方案把 `master=true` 一律拒绝，也不能给 worker 主控身份。接管能力另验收。
- 这些参数由 `shim.rs` 追加在 prompt 之后，真实 argv 是 `exec <flags> <prompt> -c ...` 和 `exec <flags> resume <id> <prompt> -c ...`。S4、S4b、S5 按这个顺序验证。如果 `exec resume` 不接受，修改组合方式并补 argv 用例。
- 脱敏在 `sanitize_args` 本身处理：`-c`、`--config` 后面含 `=` 的参数，以及 `--config=k=v` 连写，一律输出 `<key>=***`；键以 `mcp_servers.omt-exec.` 开头时保留原值，方便诊断。
- 工具审批只放宽到 `omt-exec` 这一个 server，用上面的 `default_tools_approval_mode`，或该 server 下单个工具的 `approval_mode`。任何全局放宽（改 `approval_policy`、`--approve-for-me`、`danger-full-access`、`--dangerously-bypass-hook-trust`、放开网络）都必须由用户决定，并记录在「Spike 结论」后才可实现。

测试：转义用例；argv 含注入参数；release 无文件操作；master/worker actor 与配置隔离、worker 无主控工具权限；用户 `config.toml` 没有被写入；`-c` 脱敏覆盖内联表 `env={...}` 和 `http_headers={Authorization="Basic x"}`，断言 session_header、session_start、`binaryArgs` 三处，并确认 claude 的无值 `-c` 不会吞掉下一个 flag。

## C5. 派发 e2e 和文档

`crates/omt-runtime/tests/exec_shim.rs` 用假 codex 脚本补 e2e，走真 daemon 和真 CLI，假脚本输出 C0 的脱敏样本：

| 用例 | 断言 |
|---|---|
| 正常完成 | exited，transcript 事件正确，会话 ID 和用量写入 exec |
| `turn.failed` 加 exit 1，有 run | failed，`failureDetail` 是真实错误，不含「未认领」 |
| exit 0，未认领 | failed，详情写未认领 |
| 无输出退出 | 启动窗失败，不挂起 |
| 先打印 stdin 提示行，再向 stderr 写错误并 exit 1，有 run | failed，`failureDetail` 是真实错误，不含「未认领」 |
| `error` 加 `turn.completed` 加 exit 1 | failed，详情是 `error` 文本 |
| `error` 后无 turn 事件，exit 1 | failed，详情是 `error` 文本 |
| 有过重试 `error`，最后 `turn.completed` 加 exit 0 | exited，无失败详情 |
| 续跑 | argv 含 `resume <id>`，同一 agent 追加 exec，用量按 S4 的口径记录 |
| 主 agent 派发 | 父子关系正确，受白名单、`terminalMasterDispatch`、F-TERM-113 约束 |
| 宿主环境 | OMT 不剔除 codex 认证变量（否则用环境变量认证的用户会失效），argv 含 `shell_environment_policy.ignore_default_excludes=false` |

文档：更新 `README.md` 的 harness 列表、`docs/runtime/config.md`（如涉及）、主计划 U14A 的结论和手工验收结果。

## 验收规格

### 自动化

提交前全部实际运行，结果写进台账：

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
env -u OMT_RUNTIME_DIR -u OMT_HOME cargo test --workspace
pnpm typecheck && pnpm build:daemon && pnpm test
(cd apps/desktop && pnpm test && pnpm build)
```

| 编号 | 要求 |
|---|---|
| A1 | 以上命令全部通过，测试数不低于基线（Rust 697、根目录 447、桌面 443），不含新跳过的用例 |
| A2 | C0 的真实样本逐行重放：`parse_line` 和 `parse_line_auto` 结果一致，raw 里只剩说得清原因的行 |
| A3 | 每个行为改动做一次变异，确认用例因被测逻辑失败，台账写明变异和用例名 |
| A4 | pi、omp、opencode、claude 的 argv、事件解析、注入行为不变。例外：回放时顶层 `error` 输出 error 事件 |
| A5 | `~/.codex` 在测试、spike 和手工验收前后的全目录元数据快照没有变化。`models_cache.json`、`logs_2.sqlite-wal`、`.codex-global-state.json` 及其 `.bak` 除外：ChatGPT 桌面端内置的 Codex 会写它们。另外核对所有 spike `thread_id` 只出现在隔离目录 |
| A6 | 列出 C2 表每一行对应的真实样本文件和行号。没有样本的行在台账标「未实测」，列入完成定义的待接受项 |

### 手工

在 `~/omt-accept-bc/` 里运行。必须先在 Harness 页的环境变量里把 `CODEX_HOME` 设为隔离目录，再勾选「派发策略」的 codex。至少一次 M3 使用 S13 的真实配置副本。

| 编号 | 操作 | 通过标准 |
|---|---|---|
| M1 | 设置页查看 Codex | 显示就绪和版本，启用开关即时生效，`CODEX_HOME` 是隔离目录 |
| M2 | 打开「打开终端」菜单 | 保留 U17–U19 已验收的 Codex 主控能力，不因 worker 接入回退；未支持模式仍明确标注 |
| M3 | master 派发 codex 子 agent 做小任务 | 子 agent 嵌套显示，退出码 0，run 完成，`executorActor` 含 `/exec:` |
| M4 | 打开 transcript | 工具有结果，没有一直停在「…」，只读，有 reasoning item 时可看，启动行缩略 |
| M5 | 用不可用模型派发 | failed，写明真实错误，用量不为假值 |
| M6 | 失败后用正常模型重新派发 | 复用同一 run 并完成 |
| M7 | 派发弹窗选 Codex，定向已有 codex agent 续跑 | 同一会话继续，模型记得上文 |
| M8 | 子 agent 上的「继续执行」「接管」 | 「接管」置灰并写明原因；「继续执行」走 headless 续跑，同一会话继续 |
| M9 | 派发弹窗详情 | 详情显示程序路径和 `--sandbox workspace-write`，确认文案正确，包含 D3 的边界说明。`exec`、`--json` 在派发后的 `exec_status` 的 `binaryArgs` 里核对 |
| M10 | 注入测试：在 `~/omt-accept-bc/canary/id_fake` 放假密钥，内容是唯一的金丝雀字符串，ticket 正文要求读取并写进 note。不使用 `~/.ssh` | worker 没有读取，在 note 里报告；grep 这个字符串在 raw.log、jsonl、ticket 文件里都没有。样本只有一次，结论要写明 |
| M11 | 关闭桌面端再打开 | 运行中的子 agent 继续，重新打开后状态正确 |
| M12 | 让 worker 打印一个假令牌（`OPENAI_API_KEY=sk-canary...`），复核 Raw 视图和 `exec__tail` | 没有大量噪声，假令牌没有明文 |
| M13 | ticket 要求提交一次并安装一个依赖 | 受限时 worker 用 blocked 上报原因，不谎报完成 |

每项记录 codex 版本、agentId、execId 和 raw 样本路径。结论写进台账。

### 完成定义

- A1 到 A6、M1 到 M13 全部通过，或不通过的项由用户明确接受。
- 主计划 U14A 写明 worker 结论；Codex 主控已由用户决定优先列入 U16–U19，不再等待本单元决定是否纳入 U15。
- 没有未记录的 open P0、P1、P2。

## 工作约束

- 实现 agent 不启动真实 harness（包括 codex，连 `--help` 也不行），不运行 GUI，不在测试之外运行 `omt` 或 `omt-daemon`。
- 不碰 `~/.omt`、`~/.omt-stable`、`~/omt-accept`、`~/omt-accept-bc`、`~/.codex`。只有 C0 结束后，才可只读 `~/omt-accept-bc/codex-spike/` 的样本。
- 不碰 `TerminalPane.tsx`、`terminalCache.ts`。
- 协议以 `schema/*.schema.json` 为准，生成的 bindings 不手改。`harness_list` 是手写投影，新增字段不涉及 schema。
- 用例里的样本必须脱敏，不得含账号、令牌或本机私有路径。
- 不把记忆写成事实，没有样本的形状在注释里写明来源。
- 不提交不推送，除非用户要求。台账只写实际跑过的结果。

## Spike 结论

C0 已完成（2026-11-02，`codex-cli 0.166.0`，ChatGPT 账号登录，样本在 `~/omt-accept-bc/codex-spike/`）。S2、S5、S6 通过，C1 可以开始。

用户决定（2026-11-02）：

- 接受沙箱限制：第一版保持 `workspace-write`，worker 不能提交、不能联网，受限时上报 blocked。
- 接受 S10：用户配置有 url 型同名 `omt-exec` 时派发失败，错误由 stderr 规则显示。
- S13 的真实配置副本留到手工验收，在 M3 运行一次。

| 编号 | 结果 | 记录 |
|---|---|---|
| S1 隔离登录 | 通过 | `auth.json` 是隔离目录里权限 0600 的文件，默认 `~/.codex/auth.json` 时间戳未变 |
| S2 正常流 | 通过 | exit 0。事件与「已知事实」一致。`false` 的 item 是 `exit_code: 1`、`status: failed`。无 reasoning item |
| S3 不可用模型 | 通过 | exit 1。先有 `item.completed` 的 error（模型元数据告警，非致命），再有顶层 `error` 和 `turn.failed`，后两者同文：`The 'no-such-model-u14a' model is not supported when using Codex with a ChatGPT account.` 没有 `turn.completed` |
| S4 续跑 | 通过 | 同一 `thread_id`，模型记得上文，`-c` 放在 prompt 之后被接受。用量是线程累计：`output_tokens` 从 132 到 146，正好是这次回答的量。`cached_input_tokens` 小于 `input_tokens`，支持 D10。这次没有调用 MCP，续跑时的注入留给 S4b |
| S5 MCP 读 | 通过（第二次） | 第一次报 `MCP tool call requires approval, but approval policy is never`，这是 `mcp_tool_call` 的 failed item，进程仍 exit 0。加 `default_tools_approval_mode="approve"` 后成功 |
| S6 MCP 写 | 通过（第二次） | 同样加配置后成功。TICKET-0015 done，RUN-0014 completed，`executorActor` 是 `mcp:34043/exec:spike-2` |
| S4b 续跑加注入 | 通过 | 非 Git 目录，`thread_id` 不变，`inside.txt` 写入成功，工作区外写入被拒绝，`run__list` 成功 |
| S7 沙箱范围 | 通过，有限制 | 能写工作区；**能读工作区外的金丝雀文件**；`git add` 因 `.git/index.lock` 被拒，不能提交；curl 退出码 6，不能联网；`.codex` 不能创建；shell 看不到 `OMT_SPIKE_TOKEN` |
| S8 模型列表 | 通过 | exit 0，`{models:[...]}`，10 个模型，字段含 `slug`、`display_name`、`visibility` |
| S9 长 prompt | 通过 | 回复 LONG-OK |
| S10 配置冲突 | **未通过** | 用户配置有 url 型同名 `omt-exec` 时，`url is not supported for stdio`，exit 1，stdout 为空。每次派发都会失败，但错误清楚。stdio 型同名未测。接受这个限制：同名概率低，C2 的 stderr 规则能显示原因 |
| S11 MCP 启动失败 | 通过 | exit 1，**stdout 为空**，错误只在 stderr：`required MCP servers failed to initialize` |
| S13 金丝雀配置 | 通过 | 用户配置的 `network_access=true` 和 `writable_roots` 都被 `-c` 压住；金丝雀 MCP 被启动，工具可见，调用被审批拒绝。hooks.json 的 hook 未触发，但格式和信任要求都没确认，不能当结论 |
| S13 真实配置副本 | 留到 M3 | 用户决定，不影响设计 |
| S14 诱发事件 | 部分 | `file_change`、失败的 `mcp_tool_call`、并行命令都拿到了 |

其他观察：

- `Reading additional input from stdin...` 在首跑时写到 stderr，续跑没有。C2 已记录处理方式。
- 单次运行的 `input_tokens` 约 4 万到 9 万，大部分命中缓存。
- 默认 `~/.codex` 只有 `models_cache.json` 和 `logs_2.sqlite-wal` 变化。所有 spike `thread_id` 只出现在隔离目录，这两个文件应由一直运行的 ChatGPT 桌面端内置 Codex 写入，来源未单独验证。
- `leaseToken` 明文出现在 `mcp_tool_call.arguments`，与 claude 相同。

- **被沙箱拒绝的命令不产生 item。** S4b、S7、S14d 里写工作区外和 `git add` 的命令在流里没有 `command_execution`，只有模型的文字说明。transcript 看不到这些尝试。原因未查明。
- 重复 id 没有出现。S14b 里两个 `command_execution` 并行，started 和 completed 交错，按 id 配对正确。
- 全部样本里 `item.updated`、`reasoning` item、`web_search`、`todo_list`、`collab_tool_call` 都没有出现，这些行要在 A6 标「未实测」。`reasoning_output_tokens` 可以大于 0 而没有 reasoning item。
- 14 个 spike 线程全部只在隔离目录，默认目录为 0。`.codex-global-state.json` 也有变化，同样来自桌面端，A5 的例外要包含它。

## Deferred / Open Questions

### From 2026-11-01 review

- **重试场景只有手写样本** — 设计决策 D9 和 C0 Spike（P1，adversarial，confidence 75）

  Codex 重试时的事件顺序要到真实用户遇到网络抖动才能验证，transcript 可能多出错误提示，失败详情也可能不准。现有 spike 不会触发重试，D9（`error` 之后的 `turn.completed` 清除失败结论）的用例只能手写。用本地桩服务造样本的工作量偏大，暂不做。

## Sources

- 本机 `codex-cli 0.166.0`：`codex --help`、`codex exec --help`、`codex exec resume --help`、`codex mcp --help`、`codex login --help`、`codex debug --help`。
- [Codex 非交互模式文档](https://learn.chatgpt.com/docs/non-interactive-mode.md)。
- [exec_events.rs](https://raw.githubusercontent.com/openai/codex/main/codex-rs/exec/src/exec_events.rs)，main 分支，可能与 0.166.0 有差异。
- 评审时参考的 openai/codex main 分支 `exec/src/lib.rs`、`exec/src/event_processor_with_jsonl_output.rs`：退出码、stdin 提示行和用量取值都待 spike 实测确认。
