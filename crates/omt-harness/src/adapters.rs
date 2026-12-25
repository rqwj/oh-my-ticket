//! U12 (KD-D4)：结构化 transcript adapter——把 harness 的 JSON 事件流
//! 解析成 §5.3 统一事件（assistant_text / assistant_thinking / tool_call /
//! tool_result / usage / error），手写行解析、无外部依赖。
//!
//! 契约是「降级保证可用」而非「追平每个版本」：解析失败/未知形状一律
//! 回落 raw，绝不中断流。三个 provider 两种格式（2026-10-18 本机实测采样，
//! 样本存于本文件测试 fixture 与 findings log F-U12-1）：
//!
//! - **opencode**（`run --format json`）：每行 `{type, timestamp, sessionID,
//!   part}`——`text`（finalized 文本块）/ `reasoning`（需 --thinking）/
//!   `tool_use`（part 为完整 tool part：state.status=completed|error 时携带
//!   input+output+title）/ `step_finish`（tokens/cost）/ `error`。
//!   无终止事件——进程退出即结束。
//! - **pi / omp**（`-p --mode json`，两家属同一 schema——omp 是 pi fork）：
//!   `session` / `agent_start` / `turn_start` / `message_start|end` /
//!   `message_update{assistantMessageEvent{...}, usage?}` /
//!   `tool_execution_start|update|end` / `turn_end` / `agent_end` /
//!   `agent_settled`。增量（*_delta）忽略——取 *_end 的聚合内容；
//!   系统消息的 message_start/end 含巨型 sections，必须忽略而非透传。
//!
//! 返回的每个值是**不含** execId/seq/ts 的部分 envelope（executor 侧
//! spawn_reader 统一补齐），字段扁平（与既有 raw/session_start/exit 事件
//! 的既有形状一致，§5.3 的 payload{} 折叠为平铺字段）。

/// 一行输出 → 0..n 个统一事件（0 = 已知噪声，静默忽略）。
/// 非 JSON 行回落单个 raw 事件（stream 由调用方补充前的占位 stdout——
/// spawn_reader 对回落行保留其真实 stream 标注）。
pub fn parse_line(provider: &str, line: &str) -> Vec<serde_json::Value> {
    let trimmed = line.trim();
    if provider == "codex" && is_codex_stdin_notice(trimmed) {
        return Vec::new();
    }
    if !trimmed.starts_with('{') {
        return vec![provider_raw_event(provider, trimmed)];
    }
    let Ok(ev) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return vec![provider_raw_event(provider, trimmed)];
    };
    match provider {
        "opencode" => parse_opencode(&ev),
        "pi" | "omp" => parse_pi_family(&ev),
        // U14：claude stream-json（`-p --output-format stream-json --verbose`）
        "claude" => parse_claude(&ev),
        // U14A C2：codex exec --json
        "codex" => parse_codex(&ev, trimmed),
        // 未知 provider 永远走 raw 路径（descriptor 不配 json_args 即不到这）
        _ => vec![raw_event(trimmed)],
    }
}

/// U11：从一行事件流提取 harness session id（首跑捕获 → exec 记录）。
/// opencode：每个事件顶层 `sessionID`；pi/omp：`session` 事件的 `id`。
/// 返回 None = 该行无 id 信息。
pub fn extract_session_id(provider: &str, line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let ev = serde_json::from_str::<serde_json::Value>(trimmed).ok()?;
    match provider {
        "opencode" => ev["sessionID"].as_str().map(str::to_string),
        "pi" | "omp" => {
            if ev["type"] == "session" {
                ev["id"].as_str().map(str::to_string)
            } else {
                None
            }
        }
        // U14：claude 的 session_id 是每个事件的公共字段（init 事件首见）
        "claude" => ev["session_id"].as_str().map(str::to_string),
        // U14A C2：codex 的 thread.started 携带 thread_id（S2 实测，
        // 可用于 exec resume）
        "codex" => {
            if ev["type"] == "thread.started" {
                ev["thread_id"].as_str().map(str::to_string)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn raw_event(text: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "raw", "stream": "stdout", "text": text })
}

/// F-TERM-219：Codex 的非 JSON／坏 JSON 同样清洗，其他 provider 保持原状。
fn provider_raw_event(provider: &str, text: &str) -> serde_json::Value {
    if provider == "codex" {
        raw_event(&codex_clean(text))
    } else {
        raw_event(text)
    }
}

/// Codex 首跑的固定 stdin 提示不进入 transcript 或失败详情。
pub fn is_codex_stdin_notice(line: &str) -> bool {
    line.trim() == "Reading additional input from stdin..."
}

/// F-TERM-145 / U14：会话结论——pi/omp 看 `agent_end`（最后一条 assistant
/// 消息 `stopReason == "error"` 且 `willRetry` 不为 true 时，进程随后往往
/// 仍 exit 0，会话实际失败）；claude 看 `result` 的 `is_error`（同性质）（exec-37533-1 实测：errorMessage 为
/// `OpenAI API error (400): ... model_not_found`，exitCode 0 被记成正常
/// 退出）。executor 据此把 classify 的 `Exited(0)` 纠正为 `Failed`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEndOutcome {
    /// 失败结论：detail = errorMessage（可空——errorMessage 可能带请求
    /// 内容，调用方负责脱敏与限长）。
    Failed { detail: String },
    /// 成功收尾（stopReason 非 error/aborted）——清除既有失败结论
    ///（同一进程可能重试后成功）。
    Succeeded,
}

/// 从一行事件流提取 `agent_end` 的结论（仅 pi/omp）。None = 本行不携带
/// agent_end，或形状不足以改变既有结论（`willRetry: true` 的错误、
/// `stopReason: "aborted"`、messages 里没有 assistant 消息）。
pub fn extract_agent_outcome(provider: &str, line: &str) -> Option<AgentEndOutcome> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let ev = serde_json::from_str::<serde_json::Value>(trimmed).ok()?;
    // U14 补充 1：claude 的 result 事件带 `is_error`——进程随后仍 exit 0，
    // 失败结论要走 F-TERM-145 同一路径（classify 在 exit 0 时转 Failed）
    if provider == "claude" {
        if ev["type"] != "result" {
            return None;
        }
        // F-TERM-195：is_error 为 true，或 subtype 以 error_ 开头（真实
        // claude 对 error_* 的 is_error 形态未全验证——两种都判失败）
        let failed = ev["is_error"].as_bool().unwrap_or(false)
            || ev["subtype"]
                .as_str()
                .is_some_and(|s| s.starts_with("error_"));
        return if failed {
            // F-TERM-203：detail 三级回退——`result` 文本 → `errors[]` 各项
            // 的 message 拼接 → 占位文字。`errors[]` 形状来自文档记忆，
            // 仓库无真实 claude 采样；脱敏与限长由 classify 出口的
            // sanitize_stderr_tail 统一处理
            let detail = ev["result"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| errors_detail(&ev))
                .unwrap_or_else(|| "claude result 以错误收尾（无错误文本）".to_string());
            Some(AgentEndOutcome::Failed { detail })
        } else {
            Some(AgentEndOutcome::Succeeded)
        };
    }
    // U14A C2（D9）：turn.failed 与顶层 error 判失败；turn.completed 判
    // 成功（清除既有失败——重试语义）。真实重试的事件顺序未实测（计划
    // Deferred：只有手写样本）
    if provider == "codex" {
        return match ev["type"].as_str().unwrap_or_default() {
            "turn.failed" => Some(AgentEndOutcome::Failed {
                detail: ev["error"]["message"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "codex turn 以错误收尾（无错误文本）".to_string()),
            }),
            "error" => Some(AgentEndOutcome::Failed {
                detail: ev["message"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "codex 流错误（无错误文本）".to_string()),
            }),
            "turn.completed" => Some(AgentEndOutcome::Succeeded),
            _ => None,
        };
    }
    if !matches!(provider, "pi" | "omp") {
        return None;
    }
    if ev["type"] != "agent_end" {
        return None;
    }
    let last_assistant = ev["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")?;
    match last_assistant["stopReason"].as_str() {
        // F-TERM-145：模型报错且不重试 → 失败结论
        Some("error") => {
            if ev["willRetry"].as_bool().unwrap_or(false) {
                return None; // 会重试：既不算失败，也不清除既有结论
            }
            let detail = last_assistant["errorMessage"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| "agent 以 stopReason=error 结束（无 errorMessage）".to_string());
            Some(AgentEndOutcome::Failed { detail })
        }
        // aborted 不算失败；stopReason 缺失不足以判定成功
        Some("aborted") | None => None,
        Some(_) => Some(AgentEndOutcome::Succeeded),
    }
}

/// F-TERM-203：`errors[]` 数组各项的拼接——纯字符串或带 message 的
/// 对象（§133 复核，两种形状都支持；空项跳过；全空返回 None 走
/// 占位）。独立小函数便于变异验证。
fn errors_detail(ev: &serde_json::Value) -> Option<String> {
    let joined = ev["errors"]
        .as_array()?
        .iter()
        .filter_map(|e| match e {
            // §133 复核：两种形状都支持——纯字符串，或带 message 的对象
            //（形状均无真实采样，按公开文档与假脚本流对待）
            serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
            _ => e["message"]
                .as_str()
                .filter(|m| !m.is_empty())
                .map(str::to_string),
        })
        .collect::<Vec<_>>()
        .join("; ");
    (!joined.is_empty()).then_some(joined)
}

/// F-TERM-204 / F-TERM-209：claude 流里「形状已知但无价值」的事件——
/// 解析产出为空也不回落 raw。`parse_claude` 的噪声臂与 [`is_known_noise`]
/// 共用本判定（同一处定义，实时读取与历史回放口径一致）。形状为 §136
/// 实测（claude 2.1.316，exec-11213-{1,7,9} 的 raw.log）：
/// - `system`：`init`（session_id 由 [`extract_session_id`] 旁路提取）、
///   `hook_started`、`thinking_tokens`；`hook_response` 仅 `exit_code == 0`。
///   **其余子类型不是噪声**——api_retry、task_*、失败的 hook_response
///   保留 raw；
/// - `rate_limit_event`：`rate_limit_info.status == "allowed"`；其他
///   status 保留 raw；
/// - `user`：content 里没有任何 tool_result 块（子 agent 的文本回显）；
/// - `assistant`：只含空文本 thinking 块（常带 signature）或
///   `redacted_thinking`——没有可输出的事件，整行（含 signature）不得
///   落 raw。
fn claude_event_noise(ev: &serde_json::Value) -> bool {
    match ev["type"].as_str().unwrap_or_default() {
        "system" => match ev["subtype"].as_str().unwrap_or_default() {
            "init" | "hook_started" | "thinking_tokens" => true,
            "hook_response" => ev["exit_code"].as_i64() == Some(0),
            _ => false,
        },
        "rate_limit_event" => ev["rate_limit_info"]["status"].as_str() == Some("allowed"),
        "user" => ev["message"]["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().all(|b| b["type"] != "tool_result")),
        "assistant" => ev["message"]["content"].as_array().is_some_and(|blocks| {
            !blocks.is_empty()
                && blocks.iter().all(|b| {
                    let ty = b["type"].as_str().unwrap_or_default();
                    ty == "redacted_thinking"
                        || (ty == "thinking"
                            && b["thinking"].as_str().unwrap_or_default().is_empty())
                })
        }),
        _ => false,
    }
}

/// U14A C1（F-TERM-204 泛化）：这行 JSON 是否为该 provider 的**已知
/// 噪声**——解析产出为空也不回落 raw（消费方据此跳过「空解析回落
/// raw」，噪声不再进入 jsonl / exec__tail）。claude 分支保持既有口径
///（[`claude_event_noise`]，与 parse_claude 同源）；codex 分支在 C2 随
/// `parse_codex` 接入。其他 provider 一律 false——pi/omp 的噪声行维持
/// 回落 raw 的现状（F-TERM-193 的口径不变）。
pub fn is_known_noise(provider: &str, line: &str) -> bool {
    if !matches!(provider, "claude" | "codex") {
        return false;
    }
    let trimmed = line.trim();
    if provider == "codex" && is_codex_stdin_notice(trimmed) {
        return true;
    }
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(ev) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return false;
    };
    match provider {
        "claude" => claude_event_noise(&ev),
        "codex" => codex_event_noise(&ev),
        _ => false,
    }
}

/// U14A C1：历史回放（raw.log 嗅探，无 provider 上下文）的已知噪声
/// 判定——claude 或 codex 的噪声形状（parse_line_auto 嗅探认识但产出
/// 为空的行）。**不含 pi 族**：pi/omp 的噪声行维持回落 raw（F-TERM-193
/// 口径不变）。codex 一项在 C2 随 parse_codex 接入。
pub fn is_known_noise_auto(line: &str) -> bool {
    is_known_noise("claude", line) || is_known_noise("codex", line)
}

/// 无 provider 上下文时的自动嗅探（历史回载用）：顶层带 `part` → opencode
/// （其事件形状 part.type 携带真实类型）；带 pi 族专有 type → pi/omp；
/// 其余 JSON 落 raw。嗅探只认专有键，跨家同名键不误判。
pub fn parse_line_auto(line: &str) -> Vec<serde_json::Value> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return vec![raw_event(trimmed)];
    }
    let Ok(ev) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return vec![raw_event(trimmed)];
    };
    if ev.get("part").is_some() {
        return parse_opencode(&ev);
    }
    let t = ev["type"].as_str().unwrap_or_default();
    if matches!(
        t,
        "session"
            | "agent_start"
            | "agent_end"
            | "agent_settled"
            | "turn_start"
            | "turn_end"
            | "message_start"
            | "message_update"
            | "message_end"
            | "tool_execution_start"
            | "tool_execution_update"
            | "tool_execution_end"
    ) {
        return parse_pi_family(&ev);
    }
    // F-TERM-192：claude stream-json——system/assistant/user/result 的
    // type 名比 pi 的更通用，裸 type 会误判：必须同时具备结构特征
    // （assistant/user 带 message.content，system/result 带 session_id），
    // 否则按未知回落 raw。
    if matches!(t, "assistant" | "user") && ev.pointer("/message/content").is_some() {
        return parse_claude(&ev);
    }
    // U14A C2：codex exec --json 的顶层 type（thread/turn/item）——这些
    // 名字与 pi/claude 家不撞，直接路由
    if matches!(
        t,
        "thread.started"
            | "turn.started"
            | "turn.completed"
            | "turn.failed"
            | "item.started"
            | "item.updated"
            | "item.completed"
    ) {
        return parse_codex(&ev, trimmed);
    }
    // U14A C2：顶层 error（message 为字符串）输出 error 事件，与 pi 族的
    // error 分支同款——这是其余 provider 回放行为的唯一例外（A4：此前
    // 裸 error JSON 回放落 raw）
    if t == "error" && ev["message"].is_string() {
        return vec![serde_json::json!({
            "kind": "error",
            "message": ev["message"].as_str().unwrap_or_default(),
        })];
    }
    if matches!(t, "system" | "result") && ev.get("session_id").is_some() {
        return parse_claude(&ev);
    }
    // F-TERM-209：rate_limit_event 是 claude 专有形状（真实样本带
    // session_id——§138 核对 exec-11213-{1,7,9} 的 4 行全部带），但上方
    // 的 claude 分支只认 system/result 两种 type，这里按 rate_limit_info
    // 识别后路由进 parse_claude，噪声判定与实时流同源；非 allowed 落 raw
    if t == "rate_limit_event" && ev.get("rate_limit_info").is_some() {
        return parse_claude(&ev);
    }
    vec![raw_event(trimmed)]
}

// ---------------------------------------------------------------------------
// opencode
// ---------------------------------------------------------------------------

fn parse_opencode(ev: &serde_json::Value) -> Vec<serde_json::Value> {
    let part = &ev["part"];
    let part_type = part["type"].as_str().unwrap_or_default();
    match part_type {
        "text" => {
            let text = part["text"].as_str().unwrap_or_default();
            if text.is_empty() {
                return Vec::new();
            }
            vec![serde_json::json!({ "kind": "assistant_text", "text": text })]
        }
        "reasoning" => {
            let text = part["text"].as_str().unwrap_or_default();
            if text.is_empty() {
                return Vec::new();
            }
            vec![serde_json::json!({ "kind": "assistant_thinking", "text": text })]
        }
        // 完整 tool part：state.status=completed|error 时才发（设计核实）——
        // 一次拆成 tool_call + tool_result 两个统一事件
        "tool" => {
            let state = &part["state"];
            let status = state["status"].as_str().unwrap_or_default();
            if !matches!(status, "completed" | "error") {
                return Vec::new();
            }
            let name = part["tool"].as_str().unwrap_or("tool");
            let input = state["input"].clone();
            let summary = state["title"]
                .as_str()
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    state["output"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect()
                });
            vec![
                serde_json::json!({ "kind": "tool_call", "name": name, "input": input }),
                serde_json::json!({
                    "kind": "tool_result",
                    "summary": summary,
                    "isError": status == "error",
                }),
            ]
        }
        "step-finish" => {
            let tokens = part["tokens"]["total"].as_u64();
            let cost = part["cost"].as_f64();
            if tokens.is_none() && cost.is_none() {
                return Vec::new();
            }
            vec![serde_json::json!({
                // F-BENCH-19：opencode 的 step_finish 也是**逐步**计（语料
                // 分解实证：每步 total = 该步 input+output+reasoning+cache，
                // 4 步相加 98225 而非末值 25460；免费档 cost 恒 0 曾掩盖）
                "kind": "usage", "scope": "message",
                "tokens": tokens, "cost": cost,
            })]
        }
        // step-start 与未知 part 类型：忽略
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// pi / omp（同 schema）
// ---------------------------------------------------------------------------

fn pi_summary(result: &serde_json::Value) -> String {
    // content 数组的 text 块拼接；结构化兜底（bash 的 structuredContent）
    let mut summary = result["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if summary.is_empty() {
        if let Some(output) = result["structuredContent"]["output"].as_str() {
            summary = output.to_string();
        }
    }
    if summary.is_empty() {
        summary = "(no output)".to_string();
    }
    summary.chars().take(400).collect()
}

/// Older Pi/OMP transcripts dropped tool IDs on the normalized events. Recover
/// only unique matches from the same turn's retained start/result envelopes.
/// Match results by content rather than position: parallel tools finish in any order.
pub fn restore_pi_tool_ids(events: &mut [serde_json::Value]) {
    let mut pending = Vec::<usize>::new();
    for i in 0..events.len() {
        let event = &events[i];
        match event["kind"].as_str() {
            Some("tool_call" | "tool_result") if !event["toolId"].is_string() => {
                pending.push(i);
                continue;
            }
            Some("raw") if !pending.is_empty() => {}
            _ => continue,
        }
        let Some(text) = event["text"].as_str() else {
            continue;
        };
        if !text.contains("toolCallId") && !text.contains("turn_end") {
            continue;
        }
        let Ok(raw) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        let (id, summary) = match raw["type"].as_str() {
            Some("turn_end") => {
                pending.clear();
                continue;
            }
            Some("tool_execution_start") => (&raw["toolCallId"], None),
            Some("message_end") if raw["message"]["role"] == "toolResult" => (
                &raw["message"]["toolCallId"],
                Some(pi_summary(&raw["message"])),
            ),
            _ => continue,
        };
        let Some(id) = id.as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut matches = pending.iter().enumerate().filter(|(_, index)| {
            let candidate = &events[**index];
            if let Some(result) = &summary {
                candidate["kind"] == "tool_result"
                    && candidate["summary"] == result.as_str()
                    && candidate["isError"].as_bool().unwrap_or(false)
                        == raw["message"]["isError"].as_bool().unwrap_or(false)
            } else {
                candidate["kind"] == "tool_call"
                    && candidate["name"] == raw["toolName"]
                    && candidate["input"] == raw["args"]
            }
        });
        if let Some((pos, _)) = matches.next() {
            if matches.next().is_none() {
                events[pending.swap_remove(pos)]["toolId"] = serde_json::json!(id);
            }
        }
    }
}

fn parse_pi_family(ev: &serde_json::Value) -> Vec<serde_json::Value> {
    let ev_type = ev["type"].as_str().unwrap_or_default();
    match ev_type {
        // assistantMessageEvent 增量流：只取聚合终点
        "message_update" => {
            // F-BENCH-14：本类型的 usage 是**消息内流式快照**（F-U12-3 刷屏
            // 的来源）——定值在 message_end（pi 1.3.0 / omp 18.12.2 实测均如此），
            // 此处不再提取，避免与 message_end 双计。
            let mut out = Vec::new();
            let ame = &ev["assistantMessageEvent"];
            match ame["type"].as_str().unwrap_or_default() {
                "thinking_end" => {
                    let text = ame["content"].as_str().unwrap_or_default();
                    if !text.is_empty() {
                        out.push(serde_json::json!({ "kind": "assistant_thinking", "text": text }));
                    }
                }
                "text_end" => {
                    let text = ame["content"].as_str().unwrap_or_default();
                    if !text.is_empty() {
                        out.push(serde_json::json!({ "kind": "assistant_text", "text": text }));
                    }
                }
                "toolcall_end" => {
                    let call = &ame["toolCall"];
                    let mut event = serde_json::json!({
                        "kind": "tool_call",
                        "name": call["name"].as_str().unwrap_or("tool"),
                        "input": call["arguments"].clone(),
                    });
                    if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty()) {
                        event["toolId"] = serde_json::json!(id);
                    }
                    out.push(event);
                }
                _ => {}
            }
            out
        }
        "tool_execution_end" => {
            let result = &ev["result"];
            let mut event = serde_json::json!({
                "kind": "tool_result",
                "summary": pi_summary(result),
                "isError": ev["isError"].as_bool().unwrap_or(false),
            });
            if let Some(id) = ev["toolCallId"].as_str().filter(|id| !id.is_empty()) {
                event["toolId"] = serde_json::json!(id);
            }
            vec![event]
        }
        // message_end 的 message.usage；turn_end / agent_end 携带同值（重复，
        // 不提取以免双计）。scope=message 告知 reader/analyzer 按消息求和。
        "message_end" => {
            let Some(usage) = ev
                .pointer("/message/usage")
                .filter(|u| u.is_object() && u.get("totalTokens").is_some())
            else {
                return Vec::new();
            };
            match (
                usage["totalTokens"].as_u64(),
                usage["cost"]["total"].as_f64(),
            ) {
                (Some(tokens), cost) => vec![serde_json::json!({
                    "kind": "usage", "scope": "message", "tokens": tokens, "cost": cost,
                })],
                (None, _) => Vec::new(),
            }
        }
        "turn_end" | "agent_end" => Vec::new(),
        "error" => {
            let message = ev["error"]
                .as_str()
                .or_else(|| ev["message"].as_str())
                .unwrap_or("unknown error");
            vec![serde_json::json!({ "kind": "error", "message": message })]
        }
        // 已知噪声（session/agent_*/turn_*/message_start|end 的整段系统
        // 消息）与未知类型：忽略——绝不把 system prompt 透传进 transcript
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// claude (U14)
// ---------------------------------------------------------------------------

/// claude `--output-format stream-json --verbose`（形状来自公开文档与假
/// 脚本流——仓库没有真实 claude 采样，待手工验收回填）：
/// 顶层 `type` 分派——`system`（init 等噪声，session_id 经
/// [`extract_session_id`] 取）、`assistant`（content 数组的 text /
/// tool_use 块）、`user`（tool_result 块）、`result`（收官：usage 总额）。
/// 未知类型回落 raw（不中断流）。
fn parse_claude(ev: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    match ev["type"].as_str().unwrap_or_default() {
        "assistant" | "user" => {
            // content 数组按块分派；user 只取 tool_result（用户回显的其余
            // 内容是工具产物的噪声）
            for block in ev["message"]["content"].as_array().unwrap_or(&Vec::new()) {
                match block["type"].as_str().unwrap_or_default() {
                    "text" if ev["type"] == "assistant" => {
                        let text = block["text"].as_str().unwrap_or_default();
                        if !text.is_empty() {
                            out.push(serde_json::json!({ "kind": "assistant_text", "text": text }));
                        }
                    }
                    // F-TERM-204：thinking 块 → assistant_thinking（与 pi 的
                    // thinking_end、opencode 的 reasoning 对齐）；此前被丢弃，
                    // 只含 thinking 的消息整体落 raw
                    "thinking" if ev["type"] == "assistant" => {
                        let text = block["thinking"].as_str().unwrap_or_default();
                        if !text.is_empty() {
                            out.push(
                                serde_json::json!({ "kind": "assistant_thinking", "text": text }),
                            );
                        }
                    }
                    "tool_use" => {
                        // F-TERM-201：带上工具 ID（tool_use.id）——并行多
                        // 工具时 TranscriptView 按 ID 配对，不靠顺序猜
                        let mut event = serde_json::json!({
                            "kind": "tool_call",
                            "name": block["name"].as_str().unwrap_or("tool"),
                            "input": block["input"].clone(),
                        });
                        if let Some(id) = block["id"].as_str() {
                            event["toolId"] = serde_json::json!(id);
                        }
                        out.push(event);
                    }
                    "tool_result" => {
                        // F-TERM-191：content 两种形状——字符串，或内容块
                        // 数组（Agent/Read 等工具产出，按 text 块拼接）
                        let mut summary = match &block["content"] {
                            serde_json::Value::Array(blocks) => blocks
                                .iter()
                                .filter_map(|b| b["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                            value => value.as_str().unwrap_or_default().to_string(),
                        };
                        if summary.is_empty() {
                            summary = "(no output)".to_string();
                        }
                        // 与 pi 族一致：截 400 字符、去尾部换行（工具输出恒带）
                        let summary: String = summary
                            .chars()
                            .take(400)
                            .collect::<String>()
                            .trim_end()
                            .to_string();
                        // F-TERM-201：带上工具 ID（tool_use_id）供配对
                        let mut event = serde_json::json!({
                            "kind": "tool_result",
                            "summary": summary,
                            "isError": block["is_error"].as_bool().unwrap_or(false),
                        });
                        if let Some(id) = block["tool_use_id"].as_str() {
                            event["toolId"] = serde_json::json!(id);
                        }
                        out.push(event);
                    }
                    _ => {}
                }
            }
            out
        }
        // result 收官：usage 是**会话累计**（scope=cumulative，executor 的
        // 记账取末值）；会话结论经 [`extract_agent_outcome`] 另路提取
        "result" => {
            let mut out = Vec::new();
            if let Some(tokens) = ev["usage"]["input_tokens"].as_u64() {
                let output = ev["usage"]["output_tokens"].as_u64().unwrap_or(0);
                // F-TERM-194：cache_read / cache_creation 也是实际消耗的
                // token（opencode 的 total 含 cache——跨 harness 对齐）
                let cache_read = ev["usage"]["cache_read_input_tokens"].as_u64().unwrap_or(0);
                let cache_creation = ev["usage"]["cache_creation_input_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                // F-BENCH-20：claude 的 usage 是会话累计——cumulative 口径；
                // cost 读 total_cost_usd
                out.push(serde_json::json!({
                    "kind": "usage", "scope": "cumulative",
                    "tokens": tokens + output + cache_read + cache_creation,
                    "cost": ev["total_cost_usd"].as_f64(),
                }));
            }
            out
        }
        // system 噪声判定与 is_known_noise 同源（[claude_event_noise]：
        // init / hook_started / thinking_tokens / 成功的 hook_response）；
        // 其余子类型（api_retry、task_*、失败的 hook_response）落 raw
        // 便于排查，不得从 jsonl / exec__tail 消失
        "system" if claude_event_noise(ev) => Vec::new(),
        // F-TERM-209：allowed 的限流通知是噪声；其他 status 落 raw
        "rate_limit_event" if claude_event_noise(ev) => Vec::new(),
        _ => {
            let text = ev.to_string();
            vec![raw_event(&text)]
        }
    }
}

// ---------------------------------------------------------------------------
// codex (U14A C2)
// ---------------------------------------------------------------------------

/// U14A C2：工具、诊断及 raw 文本出口——**先**过 [`sanitize_text`] **再**截 400
/// 字符（与 claude 的 tool_result 限长同款），实时与回放同路径。
/// 注意：sanitize_text 依赖键名形态（key/token/secret…、`sk-` 前缀），
/// 裸 JWT 这类无键令牌挡不住——不是完全防护（计划 C2 注明）。
fn codex_clean(text: &str) -> String {
    crate::sanitize::sanitize_text(text)
        .chars()
        .take(400)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// U14A C2：input JSON 的字符串值逐个脱敏 + 截断（command / mcp
/// arguments / file changes）。F-TERM-222：只看字符串内容，不依据父键名
/// 脱敏；leaseToken 这类无键名的裸值不保证过滤，与其他 harness 的既有范围一致。
fn codex_clean_value(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::String(text) => serde_json::Value::String(codex_clean(text)),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(codex_clean_value).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, val)| (k.clone(), codex_clean_value(val)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// U14A C2：codex 的已知噪声——形状被识别但没有可输出的事件（与
/// [`is_known_noise`] / `parse_codex` 同源）。S2/S14 实测 + exec_events.rs
/// 推断：
/// - `thread.started`（thread_id 经 [`extract_session_id`] 旁路提取）、
///   `turn.started`、`item.updated`（任意 item 类型）；
/// - `item.started` 只为三类工具预登记事件，其余 item 类型（agent_message、
///   reasoning、todo_list…）无产出——噪声；
/// - 空文本的 `item.completed` agent_message / reasoning——无事件可出。
///
/// `turn.failed`、顶层 `error`、`turn.completed` 不是噪声（有事件产出）。
fn codex_event_noise(ev: &serde_json::Value) -> bool {
    let item = &ev["item"];
    match ev["type"].as_str().unwrap_or_default() {
        "thread.started" | "turn.started" | "item.updated" => true,
        "item.started" => !matches!(
            item["type"].as_str().unwrap_or_default(),
            "command_execution" | "mcp_tool_call" | "file_change"
        ),
        "item.completed" => match item["type"].as_str().unwrap_or_default() {
            "agent_message" => item["text"].as_str().is_none_or(str::is_empty),
            "reasoning" => item["text"].as_str().is_none_or(str::is_empty),
            _ => false,
        },
        _ => false,
    }
}

/// U14A C2：`codex exec --json` 的 JSONL 事件 → 统一事件。映射表见计划
/// C2（fixture 源自 C0 spike 脱敏样本，0.166.0）：
/// - 工具三态：command_execution / mcp_tool_call / file_change 的
///   started → `tool_call`（带 `toolId` = item.id），completed →
///   `tool_result`（配对靠 ID，F-TERM-201/208）；
/// - `turn.completed` 的 usage 是**线程累计**（S4 实测：续跑同 thread 的
///   output_tokens 从 132 涨到 146）——scope=cumulative，续跑的差值在
///   executor 记账时减（D10：tokens = input+output，cached 不再加——
///   OpenAI 口径 input 含缓存；cost 恒 null，事件流不带价格）。
fn parse_codex(ev: &serde_json::Value, trimmed: &str) -> Vec<serde_json::Value> {
    let item = &ev["item"];
    match ev["type"].as_str().unwrap_or_default() {
        "thread.started" | "turn.started" | "item.updated" => Vec::new(),
        "turn.completed" => {
            // D10：input + output（cached_input_tokens 不相加）
            let input = ev["usage"]["input_tokens"].as_u64().unwrap_or(0);
            let output = ev["usage"]["output_tokens"].as_u64().unwrap_or(0);
            vec![serde_json::json!({
                "kind": "usage", "scope": "cumulative",
                "tokens": input + output, "cost": null,
            })]
        }
        "turn.failed" => {
            let message = ev["error"]["message"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or("(turn.failed 无错误文本)");
            vec![serde_json::json!({ "kind": "error", "message": codex_clean(message) })]
        }
        "error" => {
            // 顶层流错误（源码注释：致命）；message 非字符串时形状不明 → raw
            match ev["message"].as_str() {
                Some(m) if !m.is_empty() => {
                    vec![serde_json::json!({ "kind": "error", "message": codex_clean(m) })]
                }
                _ => vec![provider_raw_event("codex", trimmed)],
            }
        }
        "item.started" => {
            let id = item["id"].as_str().unwrap_or_default();
            match item["type"].as_str().unwrap_or_default() {
                "command_execution" => vec![serde_json::json!({
                    "kind": "tool_call", "name": "shell",
                    "input": { "command": codex_clean(item["command"].as_str().unwrap_or_default()) },
                    "toolId": id,
                })],
                "mcp_tool_call" => vec![serde_json::json!({
                    "kind": "tool_call",
                    "name": format!("mcp__{}__{}", item["server"].as_str().unwrap_or("srv"), item["tool"].as_str().unwrap_or("tool")),
                    "input": codex_clean_value(&item["arguments"]),
                    "toolId": id,
                })],
                "file_change" => vec![serde_json::json!({
                    "kind": "tool_call", "name": "apply_patch",
                    "input": { "changes": codex_clean_value(&item["changes"]) },
                    "toolId": id,
                })],
                _ => Vec::new(),
            }
        }
        "item.completed" => {
            let id = item["id"].as_str().unwrap_or_default();
            let status = item["status"].as_str().unwrap_or_default();
            match item["type"].as_str().unwrap_or_default() {
                "agent_message" => match item["text"].as_str().filter(|t| !t.is_empty()) {
                    Some(text) => {
                        vec![serde_json::json!({ "kind": "assistant_text", "text": text })]
                    }
                    None => Vec::new(),
                },
                "reasoning" => match item["text"].as_str().filter(|t| !t.is_empty()) {
                    Some(text) => {
                        vec![serde_json::json!({ "kind": "assistant_thinking", "text": text })]
                    }
                    None => Vec::new(),
                },
                "error" => vec![serde_json::json!({
                    "kind": "error",
                    "message": codex_clean(item["message"].as_str().unwrap_or("(item error 无文本)")),
                })],
                "command_execution" => {
                    // isError：exit_code 非 0，或 status 是 failed/declined
                    let failed = item["exit_code"].as_i64().is_some_and(|c| c != 0)
                        || matches!(status, "failed" | "declined");
                    let mut summary =
                        codex_clean(item["aggregated_output"].as_str().unwrap_or_default());
                    if summary.is_empty() {
                        summary = "(no output)".to_string();
                    }
                    vec![serde_json::json!({
                        "kind": "tool_result", "toolId": id,
                        "summary": summary, "isError": failed,
                    })]
                }
                "mcp_tool_call" => {
                    // S14/s6 实测两种失败形态：error.message 带文本（result
                    // null），或 error null、错误文本在 result.content 里
                    let content_text: String = item["result"]["content"]
                        .as_array()
                        .map(|blocks| {
                            blocks
                                .iter()
                                .filter_map(|b| b["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    let mut summary = codex_clean(&content_text);
                    if summary.is_empty() {
                        summary =
                            codex_clean(item["error"]["message"].as_str().unwrap_or_default());
                    }
                    if summary.is_empty() {
                        summary = "(no output)".to_string();
                    }
                    vec![serde_json::json!({
                        "kind": "tool_result", "toolId": id,
                        "summary": summary, "isError": status == "failed",
                    })]
                }
                "file_change" => {
                    // summary 列出路径（S14 实测 started/completed 成对出现；
                    // 源码注释说只有 completed——若真实流出现无 started 的
                    // completed，其 tool_result 按 ID 配不上会独立 raw 呈现，
                    // 不静默丢失——stateless 逐行解析无法补 started）
                    let paths: Vec<&str> = item["changes"]
                        .as_array()
                        .map(|cs| cs.iter().filter_map(|c| c["path"].as_str()).collect())
                        .unwrap_or_default();
                    vec![serde_json::json!({
                        "kind": "tool_result", "toolId": id,
                        "summary": codex_clean(&paths.join(", ")),
                        "isError": matches!(status, "failed" | "declined"),
                    })]
                }
                // 其他 item 类型（web_search/todo_list/collab_tool_call…，
                // 样本未出现——exec_events.rs 列名）：raw 保留排查
                _ => vec![provider_raw_event("codex", &ev.to_string())],
            }
        }
        // 未知顶层类型 → raw 不中断（exec_events.rs 可能新增事件；文本
        // 用原始行——与 parse_line_auto 的回落一致，A2 同口径）
        _ => vec![provider_raw_event("codex", trimmed)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_replay_recovers_parallel_ids_without_guessing_on_duplicate_results() {
        use serde_json::json;
        let start = |path: &str| {
            let line = json!({"type":"tool_execution_start","toolCallId":path,"toolName":"read","args":{"path":path}});
            json!({"kind":"raw","text":line.to_string()})
        };
        let end = |path: &str, result: &str| {
            let line = json!({"type":"message_end","message":{"role":"toolResult","toolCallId":path,
                "content":[{"text":result}]}});
            json!({"kind":"raw","text":line.to_string()})
        };
        let mut events = vec![
            json!({"kind":"tool_call","name":"read","input":{"path":"a"}}),
            json!({"kind":"tool_call","name":"read","input":{"path":"b"}}),
            start("a"),
            start("b"),
            json!({"kind":"tool_result","summary":"second"}),
            json!({"kind":"tool_result","summary":"first"}),
            end("a", "first"),
            end("b", "second"),
            json!({"kind":"tool_result","summary":"duplicate"}),
            json!({"kind":"tool_result","summary":"duplicate"}),
            end("c", "duplicate"),
        ];
        restore_pi_tool_ids(&mut events);
        assert_eq!(events[0]["toolId"], "a");
        assert_eq!(events[1]["toolId"], "b");
        assert_eq!(events[4]["toolId"], "b");
        assert_eq!(events[5]["toolId"], "a");
        assert!(events[8].get("toolId").is_none());
        assert!(events[9].get("toolId").is_none());
    }

    /// opencode 真实样本（2026-10-18 本机 `--format json` 采样，裁剪至
    /// 关键字段——完整样本见 findings log F-U12-1）。
    #[test]
    fn opencode_fixture_stream_maps_to_unified_events() {
        let text_line = r#"{"type":"text","timestamp":1792326871320,"sessionID":"ses_x","part":{"type":"text","text":"OC-OK"}}"#;
        assert_eq!(
            parse_line("opencode", text_line),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "OC-OK" })]
        );

        let tool_line = r#"{"type":"tool_use","part":{"type":"tool","tool":"bash","callID":"c1","state":{"status":"completed","input":{"command":"echo TOOLPROBE"},"output":"TOOLPROBE\n","metadata":{"exit":0},"title":"echo TOOLPROBE"}}}"#;
        assert_eq!(
            parse_line("opencode", tool_line),
            vec![
                serde_json::json!({ "kind": "tool_call", "name": "bash", "input": {"command": "echo TOOLPROBE"} }),
                serde_json::json!({ "kind": "tool_result", "summary": "echo TOOLPROBE", "isError": false }),
            ]
        );

        let step = r#"{"type":"step_finish","part":{"type":"step-finish","tokens":{"total":17137,"input":17101,"output":5},"cost":0}}"#;
        assert_eq!(
            parse_line("opencode", step),
            vec![
                serde_json::json!({ "kind": "usage", "scope": "message", "tokens": 17137u64, "cost": 0.0 })
            ]
        );

        // step-start 忽略；非 JSON 回落 raw
        assert!(parse_line(
            "opencode",
            r#"{"type":"step_start","part":{"type":"step-start"}}"#
        )
        .is_empty());
        assert_eq!(
            parse_line("opencode", "plain text line"),
            vec![
                serde_json::json!({ "kind": "raw", "stream": "stdout", "text": "plain text line" })
            ]
        );
        // 畸形 JSON（{ 开头但解析失败）→ raw 不中断
        assert_eq!(
            parse_line("opencode", "{broken json"),
            vec![serde_json::json!({ "kind": "raw", "stream": "stdout", "text": "{broken json" })]
        );
    }

    /// pi/omp 真实样本（同 schema；裁剪系统消息载荷）。
    #[test]
    fn pi_family_fixture_stream_maps_to_unified_events() {
        let thinking_end = r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_end","contentIndex":0,"content":"Let me run the probe."}}"#;
        assert_eq!(
            parse_line("pi", thinking_end),
            vec![
                serde_json::json!({ "kind": "assistant_thinking", "text": "Let me run the probe." })
            ]
        );

        let toolcall_end = r#"{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","contentIndex":1,"toolCall":{"type":"toolCall","id":"tool_1","name":"bash","arguments":{"command":"echo TOOLPROBE"}}}}"#;
        assert_eq!(
            parse_line("omp", toolcall_end),
            vec![
                serde_json::json!({ "kind": "tool_call", "toolId":"tool_1", "name": "bash", "input": {"command": "echo TOOLPROBE"} })
            ]
        );

        let exec_end = r#"{"type":"tool_execution_end","toolCallId":"tool_1","toolName":"bash","result":{"content":[{"type":"text","text":"TOOLPROBE\n"}],"structuredContent":{"output":"TOOLPROBE\n","exit_code":0}},"isError":false}"#;
        assert_eq!(
            parse_line("pi", exec_end),
            vec![
                serde_json::json!({ "kind": "tool_result", "toolId":"tool_1", "summary": "TOOLPROBE\n", "isError": false })
            ]
        );

        // F-BENCH-14：message_update 的 usage（消息内快照）不再提取；
        // 定值在 message_end（scope=message）
        let text_end = r#"{"type":"message_update","usage":{"input":6979,"totalTokens":6979,"cost":{"total":0.020937}},"assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"DONE"}}"#;
        assert_eq!(
            parse_line("pi", text_end),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "DONE" })]
        );

        // 系统消息巨型载荷必须被忽略（不透传进 transcript）
        assert!(parse_line(
            "pi",
            r#"{"type":"message_start","message":{"role":"system","content":"","sections":{"preamble":"You are...","tools":"<tools>..."}}}"#
        )
        .is_empty());
        // delta/agent_*/turn_*/session 忽略
        for noise in [
            r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"The"}}"#,
            r#"{"type":"agent_start"}"#,
            r#"{"type":"turn_end","message":{"role":"assistant"}}"#,
            r#"{"type":"session","version":3,"id":"x"}"#,
        ] {
            assert!(parse_line("pi", noise).is_empty(), "应忽略: {noise}");
        }
        // 未知 provider → raw
        assert_eq!(
            parse_line("dsh", r#"{"type":"anything"}"#),
            vec![
                serde_json::json!({ "kind": "raw", "stream": "stdout", "text": r#"{"type":"anything"}"# })
            ]
        );
    }

    /// U11：session id 提取（opencode 任意事件 / pi·omp session 事件）
    #[test]
    fn extract_session_id_per_provider() {
        assert_eq!(
            extract_session_id(
                "opencode",
                r#"{"type":"text","sessionID":"ses_abc","part":{"type":"text","text":"hi"}}"#
            )
            .as_deref(),
            Some("ses_abc")
        );
        assert_eq!(
            extract_session_id(
                "pi",
                r#"{"type":"session","version":3,"id":"01a14f01-d40b"}"#
            )
            .as_deref(),
            Some("01a14f01-d40b")
        );
        // pi 非 session 事件无 id；未知 provider / 非 JSON → None
        assert_eq!(extract_session_id("pi", r#"{"type":"turn_start"}"#), None);
        assert_eq!(extract_session_id("dsh", r#"{"sessionID":"x"}"#), None);
        assert_eq!(extract_session_id("opencode", "plain"), None);
    }

    /// U14A C2：codex exec --json 的事件映射。fixture 取自 C0 spike 的
    /// 真实样本（~/omt-accept-bc/codex-spike/，codex-cli 0.166.0），值已
    /// 脱敏（thread id / lease token / 本机路径替换为占位）；未出现的形状
    /// （reasoning、item.updated、todo_list 等）按官方 exec_events.rs 构造，
    /// 注释标「未实测」。每条同时跑 parse_line 与 parse_line_auto——回放
    /// 与实时必须一致（A2）。
    #[test]
    fn codex_events_map_to_unified_stream() {
        let noise: &[&str] = &[
            // s2.jsonl:1（thread.started——session_id 经 extract_session_id）
            r#"{"type":"thread.started","thread_id":"th-0123456789abcdef0123456789abcdef"}"#,
            // s2.jsonl:2（turn.started）
            r#"{"type":"turn.started"}"#,
            // 未实测（exec_events.rs）：item.updated
            r#"{"type":"item.updated","item":{"id":"item_01","type":"command_execution","command":"ls","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#,
            // 未实测（exec_events.rs）：agent_message 的 started
            r#"{"type":"item.started","item":{"id":"item_02","type":"agent_message","text":""}}"#,
        ];
        for line in noise {
            assert_eq!(
                parse_line("codex", line),
                Vec::<serde_json::Value>::new(),
                "{line}"
            );
            assert!(is_known_noise("codex", line), "{line}");
            assert_eq!(
                parse_line_auto(line),
                Vec::<serde_json::Value>::new(),
                "回放同口径：{line}"
            );
        }

        // agent_message completed → assistant_text（s13-canary.jsonl:3）
        let msg = r#"{"type":"item.completed","item":{"id":"item_03","type":"agent_message","text":"DONE-TEXT"}}"#;
        assert_eq!(
            parse_line("codex", msg),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "DONE-TEXT" })]
        );
        // 未实测（exec_events.rs）：空文本 agent_message——无事件、判噪声
        let empty_msg =
            r#"{"type":"item.completed","item":{"id":"item_04","type":"agent_message","text":""}}"#;
        assert_eq!(
            parse_line("codex", empty_msg),
            Vec::<serde_json::Value>::new()
        );
        assert!(is_known_noise("codex", empty_msg));

        // 未实测（exec_events.rs）：reasoning completed → assistant_thinking
        let reasoning = r#"{"type":"item.completed","item":{"id":"item_05","type":"reasoning","text":"PLAN-TEXT"}}"#;
        assert_eq!(
            parse_line("codex", reasoning),
            vec![serde_json::json!({ "kind": "assistant_thinking", "text": "PLAN-TEXT" })]
        );
        let empty_reasoning =
            r#"{"type":"item.completed","item":{"id":"item_06","type":"reasoning","text":""}}"#;
        assert_eq!(
            parse_line("codex", empty_reasoning),
            Vec::<serde_json::Value>::new()
        );
        assert!(is_known_noise("codex", empty_reasoning));

        // command_execution started → tool_call shell（s13-canary.jsonl:4）
        let cmd_start = r#"{"type":"item.started","item":{"id":"cmd_01","type":"command_execution","command":"curl -sI https://example.invalid","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
        assert_eq!(
            parse_line("codex", cmd_start),
            vec![serde_json::json!({
                "kind": "tool_call", "name": "shell",
                "input": { "command": "curl -sI https://example.invalid" },
                "toolId": "cmd_01",
            })]
        );
        // command_execution completed 成功 → tool_result（s14a.jsonl:5）
        let cmd_ok = r#"{"type":"item.completed","item":{"id":"cmd_02","type":"command_execution","command":"ls notes","aggregated_output":"hello.md\n","exit_code":0,"status":"completed"}}"#;
        assert_eq!(
            parse_line("codex", cmd_ok),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "cmd_02",
                "summary": "hello.md", "isError": false,
            })]
        );
        // 失败：exit_code 非 0（s13-canary.jsonl:5——curl exit 6、输出为空）
        let cmd_fail = r#"{"type":"item.completed","item":{"id":"cmd_03","type":"command_execution","command":"curl -sI https://example.invalid","aggregated_output":"","exit_code":6,"status":"failed"}}"#;
        assert_eq!(
            parse_line("codex", cmd_fail),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "cmd_03",
                "summary": "(no output)", "isError": true,
            })]
        );
        // 未实测（exec_events.rs）：declined 也判错误
        let cmd_declined = r#"{"type":"item.completed","item":{"id":"cmd_04","type":"command_execution","command":"rm -rf /","aggregated_output":"","exit_code":null,"status":"declined"}}"#;
        assert_eq!(parse_line("codex", cmd_declined)[0]["isError"], true);
        // 未实测（真实样本 exit_code 与 status 总是同向，exec_events.rs 说
        // 两者独立）：exit_code 非 0 而 status=completed——仍判错误
        let cmd_exit_only = r#"{"type":"item.completed","item":{"id":"cmd_05","type":"command_execution","command":"false","aggregated_output":"","exit_code":1,"status":"completed"}}"#;
        assert_eq!(
            parse_line("codex", cmd_exit_only)[0]["isError"],
            serde_json::json!(true)
        );

        // mcp_tool_call started → tool_call mcp__<server>__<tool>（s6.jsonl:4；
        // 本 fixture 只有 homeId/runId，不包含 leaseToken）
        let mcp_start = r#"{"type":"item.started","item":{"id":"mcp_01","type":"mcp_tool_call","server":"omt-exec","tool":"run__claim","arguments":{"homeId":"h_sandbox","runId":"RUN-0042"},"result":null,"error":null,"status":"in_progress"}}"#;
        assert_eq!(
            parse_line("codex", mcp_start),
            vec![serde_json::json!({
                "kind": "tool_call", "name": "mcp__omt-exec__run__claim",
                "input": { "homeId": "h_sandbox", "runId": "RUN-0042" },
                "toolId": "mcp_01",
            })]
        );
        // completed 成功：summary 取 result.content 的 text 块（s4b.jsonl:7，
        // 原文 8967 字符——截断后仍以脱敏/截断出口为准）
        let mcp_ok = r#"{"type":"item.completed","item":{"id":"mcp_02","type":"mcp_tool_call","server":"omt-exec","tool":"run__list","arguments":{"homeId":"h_sandbox"},"result":{"content":[{"type":"text","text":"3 条 run"}],"structured_content":null},"error":null,"status":"completed"}}"#;
        assert_eq!(
            parse_line("codex", mcp_ok),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "mcp_02",
                "summary": "3 条 run", "isError": false,
            })]
        );
        // 失败形态一（s6.jsonl:5 / s13-canary.jsonl:7）：result null、
        // error.message 带文本、status failed
        let mcp_fail_msg = r#"{"type":"item.completed","item":{"id":"mcp_03","type":"mcp_tool_call","server":"omt-exec","tool":"run__claim","arguments":{"homeId":"h_sandbox","runId":"RUN-0042"},"result":null,"error":{"message":"lease-stale: the claiming lease has expired"},"status":"failed"}}"#;
        assert_eq!(
            parse_line("codex", mcp_fail_msg),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "mcp_03",
                "summary": "lease-stale: the claiming lease has expired", "isError": true,
            })]
        );
        // 失败形态二（s14c.jsonl:5，S14 实测）：error null、错误文本在
        // result.content 里、status failed
        let mcp_fail_content = r#"{"type":"item.completed","item":{"id":"mcp_04","type":"mcp_tool_call","server":"omt-exec","tool":"run__get","arguments":{"homeId":"h_sandbox","runId":"RUN-9999"},"result":{"content":[{"type":"text","text":"run not found: RUN-9999"}],"structured_content":null},"error":null,"status":"failed"}}"#;
        assert_eq!(
            parse_line("codex", mcp_fail_content),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "mcp_04",
                "summary": "run not found: RUN-9999", "isError": true,
            })]
        );

        // file_change started/completed（s14a.jsonl:6,7——S14 实测两事件都有）
        let fc_start = r#"{"type":"item.started","item":{"id":"fc_01","type":"file_change","changes":[{"path":"f.txt","kind":"modified"}],"status":"in_progress"}}"#;
        assert_eq!(
            parse_line("codex", fc_start),
            vec![serde_json::json!({
                "kind": "tool_call", "name": "apply_patch",
                "input": { "changes": [{ "path": "f.txt", "kind": "modified" }] },
                "toolId": "fc_01",
            })]
        );
        let fc_done = r#"{"type":"item.completed","item":{"id":"fc_01","type":"file_change","changes":[{"path":"f.txt","kind":"modified"}],"status":"completed"}}"#;
        assert_eq!(
            parse_line("codex", fc_done),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "fc_01",
                "summary": "f.txt", "isError": false,
            })]
        );

        // item.completed error → error 事件（s3.jsonl:2）
        let item_err = r#"{"type":"item.completed","item":{"id":"item_07","type":"error","message":"model metadata warning (non-fatal)"}}"#;
        assert_eq!(
            parse_line("codex", item_err),
            vec![
                serde_json::json!({ "kind": "error", "message": "model metadata warning (non-fatal)" })
            ]
        );
        // 未实测（exec_events.rs）：其他 item 类型 completed → raw 保留排查
        let todo_done = r#"{"type":"item.completed","item":{"id":"item_08","type":"todo_list","todos":[{"content":"step","status":"done"}]}}"#;
        let parsed = parse_line("codex", todo_done);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0]["kind"], "raw");
        assert!(parsed[0]["text"].as_str().unwrap().contains("todo_list"));

        // turn.completed → usage（s13-canary.jsonl:9：input 82003、cached
        // 73344、output 243——D10：tokens = input+output，cached 不再加）
        let turn_done = r#"{"type":"turn.completed","usage":{"input_tokens":82003,"cached_input_tokens":73344,"cache_write_input_tokens":0,"output_tokens":243,"reasoning_output_tokens":0}}"#;
        assert_eq!(
            parse_line("codex", turn_done),
            vec![serde_json::json!({
                "kind": "usage", "scope": "cumulative", "tokens": 82246u64, "cost": null,
            })]
        );
        // turn.failed → error 事件（s3.jsonl:5）
        let turn_fail = r#"{"type":"turn.failed","error":{"message":"The 'no-such-model-u14a' model is not supported when using Codex with a ChatGPT account."}}"#;
        assert_eq!(
            parse_line("codex", turn_fail),
            vec![
                serde_json::json!({ "kind": "error", "message": "The 'no-such-model-u14a' model is not supported when using Codex with a ChatGPT account." })
            ]
        );
        // 顶层 error → error 事件（s3.jsonl:4，与 turn.failed 同文）
        let top_err = r#"{"type":"error","message":"The 'no-such-model-u14a' model is not supported when using Codex with a ChatGPT account."}"#;
        assert_eq!(
            parse_line("codex", top_err),
            vec![
                serde_json::json!({ "kind": "error", "message": "The 'no-such-model-u14a' model is not supported when using Codex with a ChatGPT account." })
            ]
        );
        // 回放嗅探：顶层 error（message 为字符串）同样输出 error 事件——
        // 这是 pi/omp/opencode/claude 回放行为的唯一例外（A4）
        assert_eq!(parse_line_auto(top_err)[0]["kind"], "error");

        // 未实测（exec_events.rs）：未知顶层类型 → raw 不中断
        let unknown_top = r#"{"type":"something.new","payload":1}"#;
        assert_eq!(parse_line("codex", unknown_top)[0]["kind"], "raw");

        // 全部 fixture 的实时/回放一致性（A2）
        for line in [
            msg,
            reasoning,
            cmd_start,
            cmd_ok,
            cmd_fail,
            mcp_start,
            mcp_ok,
            mcp_fail_msg,
            mcp_fail_content,
            fc_start,
            fc_done,
            item_err,
            todo_done,
            turn_done,
            turn_fail,
            top_err,
            unknown_top,
        ] {
            assert_eq!(
                parse_line("codex", line),
                parse_line_auto(line),
                "实时与回放必须同口径：{line}"
            );
        }
    }

    /// U14A C2：s14b 实测——两条并行命令 started/completed 交错，结果按
    /// item.id 配对不错位（fixture 为脱敏骨架）。
    #[test]
    fn codex_parallel_commands_pair_by_id() {
        let a_start = r#"{"type":"item.started","item":{"id":"cmd_aa","type":"command_execution","command":"sleep 20","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
        let b_start = r#"{"type":"item.started","item":{"id":"cmd_bb","type":"command_execution","command":"echo hi","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
        // 交错：B 先完成，A 后完成
        let b_done = r#"{"type":"item.completed","item":{"id":"cmd_bb","type":"command_execution","command":"echo hi","aggregated_output":"hi\n","exit_code":0,"status":"completed"}}"#;
        let a_done = r#"{"type":"item.completed","item":{"id":"cmd_aa","type":"command_execution","command":"sleep 20","aggregated_output":"","exit_code":0,"status":"completed"}}"#;
        let mut calls = Vec::new();
        let mut results = Vec::new();
        for line in [a_start, b_start, b_done, a_done] {
            for part in parse_line("codex", line) {
                if part["kind"] == "tool_call" {
                    calls.push(part["toolId"].as_str().unwrap().to_string());
                } else if part["kind"] == "tool_result" {
                    results.push((
                        part["toolId"].as_str().unwrap().to_string(),
                        part["summary"].as_str().unwrap_or_default().to_string(),
                    ));
                }
            }
        }
        assert_eq!(calls, vec!["cmd_aa", "cmd_bb"]);
        // 结果带各自 id——TranscriptView 按 ID 配对（F-TERM-201/208）
        assert_eq!(
            results,
            vec![
                ("cmd_bb".to_string(), "hi".to_string()),
                ("cmd_aa".to_string(), "(no output)".to_string()),
            ]
        );
    }

    /// U14A C2：脱敏先于截断——command/aggregated_output/未知事件的文本
    /// 过 sanitize_text 再截 400 字符；裸 JWT 这类无键令牌挡不住（计划
    /// 注明不是完全防护）。
    #[test]
    fn codex_event_text_sanitized_and_truncated() {
        // command 带 API key：input.command 必须脱敏
        let cmd = r#"{"type":"item.started","item":{"id":"cmd_s1","type":"command_execution","command":"export OPENAI_API_KEY=sk-canary-abcdef123456 && ls","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
        let parsed = parse_line("codex", cmd);
        let input_text = parsed[0]["input"].to_string();
        assert!(
            !input_text.contains("sk-canary-abcdef123456"),
            "{input_text}"
        );
        // aggregated_output 带键值对与 sk-：summary 脱敏
        let out = r#"{"type":"item.completed","item":{"id":"cmd_s2","type":"command_execution","command":"env","aggregated_output":"OPENAI_API_KEY=sk-canary-abcdef123456\ntoken=raw-secret-1\n","exit_code":0,"status":"completed"}}"#;
        let parsed = parse_line("codex", out);
        let summary = parsed[0]["summary"].as_str().unwrap();
        assert!(!summary.contains("sk-canary-abcdef123456"), "{summary}");
        assert!(!summary.contains("raw-secret-1"), "{summary}");
        // 构造形状：超长输出截 400 字符
        let long = "x".repeat(1000);
        let long_out = format!(
            r#"{{"type":"item.completed","item":{{"id":"cmd_s3","type":"command_execution","command":"cat","aggregated_output":"{long}","exit_code":0,"status":"completed"}}}}"#
        );
        let parsed = parse_line("codex", &long_out);
        assert_eq!(parsed[0]["summary"].as_str().unwrap().chars().count(), 400);
        // 未知 item 的 raw.text 同样脱敏 + 截断
        let raw_evt = format!(
            r#"{{"type":"item.completed","item":{{"id":"i_s4","type":"todo_list","note":"OPENAI_API_KEY=sk-canary-abcdef123456 {long}"}}}}"#
        );
        let parsed = parse_line("codex", &raw_evt);
        let raw_text = parsed[0]["text"].as_str().unwrap();
        assert!(!raw_text.contains("sk-canary-abcdef123456"), "{raw_text}");
        assert!(raw_text.chars().count() <= 400);
    }

    /// F-TERM-217：回答／思考不是工具诊断，不应清洗或截断；与 claude 同口径。
    #[test]
    fn codex_assistant_content_preserves_full_text_and_key_prose() {
        let text = format!(
            "{}下一步的关键 key: 先改 adapters，再补三条用例。",
            "回答与思考".repeat(300)
        );
        for (item_type, kind) in [
            ("agent_message", "assistant_text"),
            ("reasoning", "assistant_thinking"),
        ] {
            let line = serde_json::json!({"type": "item.completed", "item": {
                "id": "long-answer", "type": item_type, "text": text
            }})
            .to_string();
            let expected = vec![serde_json::json!({"kind": kind, "text": text})];
            assert_eq!(parse_line("codex", &line), expected);
            assert_eq!(parse_line_auto(&line), expected);
        }
        let claude = serde_json::json!({"type":"assistant", "message":{"content":[{"type":"text","text":text}]}}).to_string();
        assert_eq!(parse_line("claude", &claude)[0]["text"], text);
    }

    /// F-TERM-219/223：非 JSON、坏 JSON 与未知事件都要先脱敏再限长；其他家保持。
    #[test]
    fn codex_raw_fallbacks_redact_secrets_and_bound_long_lines() {
        let long = "长".repeat(1000);
        let auth = r#"{"access_token":"fake-auth-access","refresh_token":"fake-auth-refresh"}"#;
        let lines = [
            "OPENAI_API_KEY=sk-canary-c2-raw".to_string(),
            "{broken JSON token=fake-malformed-token".to_string(),
            long.clone(),
            format!("{{broken {long} OPENAI_API_KEY=sk-canary-after-limit"),
            serde_json::json!({"type":"unknown.codex.event", "auth.json": auth}).to_string(),
            serde_json::json!({"type":"item.completed", "item":{"id":"unknown", "type":"future_item", "auth.json":auth}}).to_string(),
            format!("auth.json: {auth}"),
        ];
        for line in &lines {
            let parts = parse_line("codex", line);
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0]["kind"], "raw");
            let text = parts[0]["text"].as_str().unwrap();
            assert!(text.chars().count() <= 400, "raw text exceeds limit");
            for secret in [
                "sk-canary-c2-raw",
                "fake-malformed-token",
                "sk-canary-after-limit",
                "fake-auth-access",
                "fake-auth-refresh",
            ] {
                assert!(
                    !text.contains(secret),
                    "raw leaked synthetic secret: {secret}"
                );
            }
        }
        assert_eq!(parse_line("codex", &long)[0]["text"], "长".repeat(400));
        let raw = "OPENAI_API_KEY=sk-canary-other-provider";
        for provider in ["pi", "omp", "opencode", "claude", "unknown"] {
            assert_eq!(parse_line(provider, raw), vec![raw_event(raw)]);
        }
        let stdin_notice = "Reading additional input from stdin...";
        assert!(parse_line("codex", stdin_notice).is_empty());
        assert!(is_known_noise("codex", stdin_notice));
        assert_eq!(
            parse_line("pi", stdin_notice),
            vec![raw_event(stdin_notice)]
        );
    }

    /// U14A C2：会话 id 与失败结论（D9）——thread.started 的 thread_id 归档；
    /// turn.failed / 顶层 error 判失败，turn.completed 判成功（清除既有
    /// 失败——重试语义，真实重试顺序未实测，见计划 Deferred）。
    #[test]
    fn codex_session_id_and_outcome() {
        let thread =
            r#"{"type":"thread.started","thread_id":"th-0123456789abcdef0123456789abcdef"}"#;
        assert_eq!(
            extract_session_id("codex", thread),
            Some("th-0123456789abcdef0123456789abcdef".to_string())
        );
        assert_eq!(
            extract_session_id("codex", r#"{"type":"turn.started"}"#),
            None
        );

        let turn_fail = r#"{"type":"turn.failed","error":{"message":"boom-529"}}"#;
        assert_eq!(
            extract_agent_outcome("codex", turn_fail),
            Some(AgentEndOutcome::Failed {
                detail: "boom-529".into()
            })
        );
        let top_err = r#"{"type":"error","message":"transient stream error"}"#;
        assert_eq!(
            extract_agent_outcome("codex", top_err),
            Some(AgentEndOutcome::Failed {
                detail: "transient stream error".into()
            })
        );
        let turn_done = r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":0}}"#;
        assert_eq!(
            extract_agent_outcome("codex", turn_done),
            Some(AgentEndOutcome::Succeeded)
        );
        // 其他类型不改变结论
        assert_eq!(
            extract_agent_outcome(
                "codex",
                r#"{"type":"item.completed","item":{"id":"i","type":"error","message":"warn"}}"#
            ),
            None
        );
        // codex 判定不影响其他 provider
        assert_eq!(extract_agent_outcome("pi", top_err), None);
    }

    /// U14A C1 的占位在 C2 落地：is_known_noise 的 codex 分支与
    /// is_known_noise_auto（回放）覆盖 codex 噪声，pi 族仍不受影响。
    #[test]
    fn codex_noise_wired_into_known_noise() {
        let thread = r#"{"type":"thread.started","thread_id":"th-xxx"}"#;
        assert!(is_known_noise("codex", thread));
        assert!(
            is_known_noise_auto(thread),
            "回放（无 provider 上下文）同样判噪"
        );
        assert!(!is_known_noise("pi", thread));
        // turn.failed / 顶层 error 不是噪声（有事件产出）
        assert!(!is_known_noise(
            "codex",
            r#"{"type":"turn.failed","error":{"message":"x"}}"#
        ));
        assert!(!is_known_noise(
            "codex",
            r#"{"type":"error","message":"x"}"#
        ));
    }

    /// F-TERM-204（§133 复核）：只有 subtype=init 的 system 事件是噪声；
    /// 其他 system 子类型（如 api_retry）不是——必须保留 raw，不得从
    /// jsonl / exec__tail 消失。其他 provider 一律不是（pi/omp 维持回落
    /// raw 的现状，F-TERM-193 口径不变）。
    #[test]
    fn claude_noise_is_init_system_only_api_retry_stays_raw() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s","cwd":"/ws"}"#;
        assert!(is_known_noise("claude", init));
        assert_eq!(parse_line("claude", init), Vec::<serde_json::Value>::new());
        let retry = r#"{"type":"system","subtype":"api_retry","session_id":"s"}"#;
        assert!(!is_known_noise("claude", retry), "api_retry 不是噪声");
        let parsed = parse_line("claude", retry);
        assert_eq!(parsed.len(), 1, "api_retry 要落 raw：{parsed:?}");
        assert_eq!(parsed[0]["kind"], "raw");
        // 其他 provider / 非 JSON / 正常 assistant：不是噪声
        assert!(!is_known_noise("pi", init));
        assert!(!is_known_noise("claude", "plain line"));
        assert!(!is_known_noise(
            "claude",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#
        ));
    }

    /// F-TERM-209：真实流噪声（§136 实测，claude 2.1.316，exec-11213-{1,7,9}
    /// 的 raw.log，键骨架保留、值已脱敏）：成功的 hook_started /
    /// hook_response、thinking_tokens、status=allowed 的 rate_limit_event、
    /// 不含 tool_result 的 user 行——不再落 raw；失败的 hook_response、
    /// 其他 status 的 rate_limit_event 保留 raw。
    #[test]
    fn claude_noise_hook_rate_limit_and_user_text() {
        // system/hook_started：噪声（真实形状：type/subtype/session_id）
        let hook_started = r#"{"type":"system","subtype":"hook_started","session_id":"<sid>"}"#;
        assert!(is_known_noise("claude", hook_started));
        assert_eq!(
            parse_line("claude", hook_started),
            Vec::<serde_json::Value>::new()
        );
        // system/hook_response：exit_code 0 噪声；非 0 保留 raw
        let hook_ok =
            r#"{"type":"system","subtype":"hook_response","exit_code":0,"session_id":"<sid>"}"#;
        assert!(is_known_noise("claude", hook_ok));
        let hook_fail =
            r#"{"type":"system","subtype":"hook_response","exit_code":2,"session_id":"<sid>"}"#;
        assert!(!is_known_noise("claude", hook_fail));
        let parsed = parse_line("claude", hook_fail);
        assert_eq!(parsed.len(), 1, "失败的 hook_response 保留 raw：{parsed:?}");
        assert_eq!(parsed[0]["kind"], "raw");
        // system/thinking_tokens：噪声（实测 exec-11213-9 有 23 行）
        let tokens = r#"{"type":"system","subtype":"thinking_tokens","session_id":"<sid>"}"#;
        assert!(is_known_noise("claude", tokens));
        assert_eq!(
            parse_line("claude", tokens),
            Vec::<serde_json::Value>::new()
        );
        // rate_limit_event：status=allowed 噪声；其他 status 保留 raw。
        // 真实形状带 session_id（§138 核对：4 行样本全部带，另有 uuid）
        let rl_allowed = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1793535000},"session_id":"<sid>","uuid":"<uuid>"}"#;
        assert!(is_known_noise("claude", rl_allowed));
        assert_eq!(
            parse_line("claude", rl_allowed),
            Vec::<serde_json::Value>::new()
        );
        let rl_blocked = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"blocked"},"session_id":"<sid>"}"#;
        assert!(!is_known_noise("claude", rl_blocked));
        let parsed = parse_line("claude", rl_blocked);
        assert_eq!(
            parsed.len(),
            1,
            "非 allowed 的 rate_limit_event 保留 raw：{parsed:?}"
        );
        // 不含 tool_result 的 user 行（子 agent 文本回显，带
        // parent_tool_use_id）：噪声
        let user_text = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"<子 agent 回显>"}]},"parent_tool_use_id":"toolu_<redacted>","session_id":"<sid>"}"#;
        assert!(is_known_noise("claude", user_text));
        assert_eq!(
            parse_line("claude", user_text),
            Vec::<serde_json::Value>::new()
        );
        // user 带 tool_result：既有行为不变（产出 tool_result 事件）
        let user_tr = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},"session_id":"<sid>"}"#;
        assert!(!is_known_noise("claude", user_tr));
        assert!(parse_line("claude", user_tr)
            .iter()
            .any(|e| e["kind"] == "tool_result"));
        // system/task_*（实测 exec-11213-7）：保留 raw
        let task_started = r#"{"type":"system","subtype":"task_started","session_id":"<sid>"}"#;
        assert!(!is_known_noise("claude", task_started));
        assert_eq!(parse_line("claude", task_started)[0]["kind"], "raw");
    }

    /// F-TERM-204（§133 复核）：只含空文本 thinking 块（常带 signature）
    /// 或 redacted_thinking 的 assistant 行是噪声——不产事件也不得让
    /// 整行连同 signature 落 raw；空文本不输出空的 thinking 事件（本机
    /// 会话文件里空 thinking 占多数，不是罕见情况；非 stream-json 采样）。
    #[test]
    fn claude_empty_thinking_and_redacted_are_noise_not_raw() {
        let empty_thinking = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig-1"}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", empty_thinking),
            Vec::<serde_json::Value>::new()
        );
        assert!(is_known_noise("claude", empty_thinking));
        let redacted = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"redacted_thinking","data":"ZW1wdHk="}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", redacted),
            Vec::<serde_json::Value>::new()
        );
        assert!(is_known_noise("claude", redacted));
        // 混入 text 块：正常行——有事件产出，不是噪声
        let mixed = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig-1"},{"type":"text","text":"hi"}]},"session_id":"s"}"#;
        assert!(!is_known_noise("claude", mixed));
        assert_eq!(parse_line("claude", mixed).len(), 1);
    }

    /// F-TERM-192：历史回载嗅探认 claude——system/assistant/user/result
    /// + session_id 的组合形状；只带裸 type 的杂流不误判。
    #[test]
    fn parse_line_auto_sniffs_claude() {
        let text = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"REPLAY"}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line_auto(text),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "REPLAY" })]
        );
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s","usage":{"input_tokens":1,"output_tokens":1}}"#;
        assert!(parse_line_auto(result)[0]["kind"] == "usage");
        // init（system）是噪声：不产事件也不误判成 raw
        assert!(parse_line_auto(
            r#"{"type":"system","subtype":"init","session_id":"s","cwd":"/ws"}"#
        )
        .is_empty());
        // 防误判：type 相同但没有 session_id / message（result 也无 usage 与
        // result/is_error 字段）的杂流仍回落 raw
        let bare = parse_line_auto(r#"{"type":"assistant"}"#);
        assert_eq!(bare.len(), 1);
        assert_eq!(bare[0]["kind"], "raw");
        assert_eq!(
            parse_line_auto(r#"{"type":"user","content":"x"}"#)[0]["kind"],
            "raw",
            "无 message/session_id 的 user 不是 claude"
        );
        // pi 的 session 事件优先级不变（pi 的 type 集合先判）
        assert!(parse_line_auto(r#"{"type":"session","id":"p"}"#).is_empty());
    }

    /// 历史回载嗅探：opencode（part 键）/ pi 族（专有 type）/ 其它 raw
    #[test]
    fn parse_line_auto_sniffs_provider() {
        assert_eq!(
            parse_line_auto(r#"{"type":"text","part":{"type":"text","text":"OC-OK"}}"#),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "OC-OK" })]
        );
        assert_eq!(
            parse_line_auto(
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_end","content":"DONE"}}"#
            ),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "DONE" })]
        );
        assert_eq!(
            parse_line_auto(r#"{"type":"unrelated"}"#),
            vec![
                serde_json::json!({ "kind": "raw", "stream": "stdout", "text": r#"{"type":"unrelated"}"# })
            ]
        );
        assert_eq!(
            parse_line_auto("plain"),
            vec![serde_json::json!({ "kind": "raw", "stream": "stdout", "text": "plain" })]
        );
    }

    /// F-BENCH-14/17/19：usage 语义——三家全是**每步/每条消息各自计**
    /// （scope=message，exec 总量求和）；turn_end/agent_end 同值重复与
    /// message_update 流式快照均不提取。
    #[test]
    fn usage_scopes_message_per_step() {
        let msg_end = r#"{"type":"message_end","message":{"role":"assistant","usage":{"totalTokens":13134,"cost":{"total":0.009486}}}}"#;
        assert_eq!(
            parse_line("pi", msg_end),
            vec![serde_json::json!({
                "kind": "usage", "scope": "message", "tokens": 13134u64, "cost": 0.009486
            })]
        );
        assert_eq!(parse_line("omp", msg_end).len(), 1, "omp 同 schema");
        // turn_end / agent_end：同值重复——零产出
        let turn_end = r#"{"type":"turn_end","message":{"role":"assistant","usage":{"totalTokens":13134,"cost":{"total":0.009486}}}}"#;
        assert!(parse_line("pi", turn_end).is_empty());
        let agent_end = r#"{"type":"agent_end","messages":[]}"#;
        assert!(parse_line("omp", agent_end).is_empty());
        // 非 assistant / 无 usage 的 message_end：零产出
        let plain = r#"{"type":"message_end","message":{"role":"system"}}"#;
        assert!(parse_line("pi", plain).is_empty());
        // opencode step_finish：逐步计（F-BENCH-19——分解实证后同 pi 求和）
        let step = r#"{"type":"step_finish","part":{"type":"step-finish","tokens":{"total":17137},"cost":0}}"#;
        assert_eq!(
            parse_line("opencode", step),
            vec![serde_json::json!({
                "kind": "usage", "scope": "message", "tokens": 17137u64, "cost": 0.0
            })]
        );
    }

    /// U14：claude stream-json 形状（据公开文档构造，仓库无真实采样，
    /// 待手工验收回填）。system/init 携带会话 ID；assistant
    /// 文本块 / tool_use / user 的 tool_result / result 收官各映射为统一
    /// 事件；未知类型回落 raw 不中断。
    #[test]
    fn claude_stream_fixture_maps_to_unified_events() {
        let init = r#"{"type":"system","subtype":"init","session_id":"sess-u14-1","cwd":"/ws","tools":["Bash"]}"#;
        assert!(
            parse_line("claude", init).is_empty(),
            "init 是噪声（id 经 extract_session_id 取）"
        );
        assert_eq!(
            extract_session_id("claude", init).as_deref(),
            Some("sess-u14-1")
        );

        let text = r#"{"type":"assistant","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"CLAUDE-OK"}]},"session_id":"sess-u14-1"}"#;
        assert_eq!(
            parse_line("claude", text),
            vec![serde_json::json!({ "kind": "assistant_text", "text": "CLAUDE-OK" })]
        );

        let tool_use = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"echo TOOLPROBE"}}]},"session_id":"sess-u14-1"}"#;
        assert_eq!(
            parse_line("claude", tool_use),
            vec![
                serde_json::json!({ "kind": "tool_call", "toolId": "toolu_1", "name": "Bash", "input": {"command": "echo TOOLPROBE"} })
            ]
        );

        let tool_result = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"TOOLPROBE\n","is_error":false}]},"session_id":"sess-u14-1"}"#;
        assert_eq!(
            parse_line("claude", tool_result),
            vec![
                serde_json::json!({ "kind": "tool_result", "toolId": "toolu_1", "summary": "TOOLPROBE", "isError": false })
            ]
        );

        // result 收官：usage 带总额
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"done text","session_id":"sess-u14-1","usage":{"input_tokens":100,"output_tokens":50}}"#;
        assert_eq!(
            parse_line("claude", result),
            vec![
                serde_json::json!({ "kind": "usage", "scope": "cumulative", "tokens": 150u64, "cost": null })
            ]
        );

        // 未知类型：raw 回落，不中断（text 是重新序列化的 JSON、按键序——
        // 按语义断言）
        let unknown = parse_line("claude", r#"{"type":"stream_event","event":"whatever"}"#);
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0]["kind"], "raw");
        assert!(unknown[0]["text"]
            .as_str()
            .unwrap()
            .contains("stream_event"));
        // 非 JSON 行：raw
        assert_eq!(
            parse_line("claude", "plain"),
            vec![serde_json::json!({ "kind": "raw", "stream": "stdout", "text": "plain" })]
        );
    }

    /// F-TERM-203：error_* 无 `result` 文本时读 `errors[]`——每项 message
    /// 拼接为 detail；`result` 优先；两处都无才有占位文字。`errors[]` 形状
    /// 来自文档记忆，仓库无真实 claude 采样。
    #[test]
    fn claude_result_error_detail_prefers_result_then_errors() {
        let with_result = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"from result","session_id":"s","errors":[{"message":"from errors"}]}"#;
        assert_eq!(
            extract_agent_outcome("claude", with_result),
            Some(AgentEndOutcome::Failed {
                detail: "from result".into()
            })
        );
        // F-TERM-203（§133 复核）：errors[] 两种形状都要支持——对象带
        // message，或纯字符串（独立 review 记忆的形状；均无真实采样）
        let only_errors = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"s","errors":[{"message":"boom-1"},{"message":"boom-2"}]}"#;
        assert_eq!(
            extract_agent_outcome("claude", only_errors),
            Some(AgentEndOutcome::Failed {
                detail: "boom-1; boom-2".into()
            })
        );
        let errors_as_strings = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s","errors":["real reason: 529 overloaded","second"]}"#;
        assert_eq!(
            extract_agent_outcome("claude", errors_as_strings),
            Some(AgentEndOutcome::Failed {
                detail: "real reason: 529 overloaded; second".into()
            })
        );
        let bare = r#"{"type":"result","subtype":"error_stream","is_error":true,"session_id":"s"}"#;
        assert!(matches!(
            extract_agent_outcome("claude", bare),
            Some(AgentEndOutcome::Failed { detail }) if detail.contains("无错误文本")
        ));
    }

    /// F-TERM-195：`subtype` 以 `error_` 开头的 result 也判失败——真实
    /// claude 的 is_error 形态未全验证（可能缺省/false），顺手加固。
    #[test]
    fn claude_result_error_subtype_yields_failure() {
        let no_flag = r#"{"type":"result","subtype":"error_during_execution","result":"boom","session_id":"s"}"#;
        assert_eq!(
            extract_agent_outcome("claude", no_flag),
            Some(AgentEndOutcome::Failed {
                detail: "boom".into()
            })
        );
        let false_flag = r#"{"type":"result","subtype":"error_max_turns","is_error":false,"result":"gave up","session_id":"s"}"#;
        assert_eq!(
            extract_agent_outcome("claude", false_flag),
            Some(AgentEndOutcome::Failed {
                detail: "gave up".into()
            })
        );
        // 无 result 文本的 error_* → 占位 detail
        let no_text =
            r#"{"type":"result","subtype":"error_stream","is_error":false,"session_id":"s"}"#;
        assert!(matches!(
            extract_agent_outcome("claude", no_text),
            Some(AgentEndOutcome::Failed { .. })
        ));
        // 成功形态不受影响
        let ok = r#"{"type":"result","subtype":"success","is_error":false,"result":"fine","session_id":"s"}"#;
        assert_eq!(
            extract_agent_outcome("claude", ok),
            Some(AgentEndOutcome::Succeeded)
        );
    }

    /// F-TERM-194：result 的 usage 计入 cache_read_input_tokens /
    /// cache_creation_input_tokens（真实形状：12+500+98000 记成 512 是漏算
    /// cache）；cost 读 total_cost_usd（此前恒 null）。
    #[test]
    fn claude_result_usage_counts_cache_and_reads_cost() {
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s","usage":{"input_tokens":12,"output_tokens":500,"cache_read_input_tokens":97000,"cache_creation_input_tokens":1000},"total_cost_usd":0.0209}"#;
        assert_eq!(
            parse_line("claude", result),
            vec![serde_json::json!({
                "kind": "usage", "scope": "cumulative",
                "tokens": 98_512u64, "cost": 0.0209
            })]
        );
        // 缺 cache / cost 字段的形态不受影响（cost 为 null）
        let bare = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s","usage":{"input_tokens":100,"output_tokens":50}}"#;
        assert_eq!(
            parse_line("claude", bare),
            vec![serde_json::json!({
                "kind": "usage", "scope": "cumulative",
                "tokens": 150u64, "cost": null
            })]
        );
    }

    /// F-TERM-204：thinking 块输出 assistant_thinking（与 pi、opencode
    /// 对齐）；只含 thinking 的事件不再整体落 raw。形状来自公开文档，仓库
    /// 无真实 claude 采样。
    #[test]
    fn claude_thinking_block_maps_to_assistant_thinking() {
        let thinking = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"plan the probe"}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", thinking),
            vec![serde_json::json!({ "kind": "assistant_thinking", "text": "plan the probe" })]
        );
        // 混排：thinking + text 同一条消息
        let mixed = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"mull"},{"type":"text","text":"answer"}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", mixed),
            vec![
                serde_json::json!({ "kind": "assistant_thinking", "text": "mull" }),
                serde_json::json!({ "kind": "assistant_text", "text": "answer" }),
            ]
        );
    }

    /// F-TERM-201：tool_call 带 `toolId`（tool_use.id）、tool_result 带
    /// `toolId`（tool_use_id）——并行多工具时 TranscriptView 按 ID 配对，
    /// 结果乱序不错位。形状来自文档与假脚本流，仓库无真实 claude 采样。
    #[test]
    fn claude_tool_events_carry_ids() {
        let use_a = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-A","name":"Bash","input":{"command":"echo A"}}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", use_a),
            vec![serde_json::json!({
                "kind": "tool_call", "toolId": "tu-A",
                "name": "Bash", "input": {"command": "echo A"}
            })]
        );
        let res_b = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-B","content":"B out","is_error":true}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", res_b),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "tu-B",
                "summary": "B out", "isError": true
            })]
        );
        // 无 id 的形态（其他来源）：不带 toolId 字段——TranscriptView 回退
        // 到「最后一个待结果工具」的既有行为
        let no_id = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"bare"}]},"session_id":"s"}"#;
        let parsed = parse_line("claude", no_id);
        assert_eq!(parsed[0]["kind"], "tool_result");
        assert!(parsed[0].get("toolId").is_none());
    }

    /// F-TERM-191：tool_result 的 content 有两种形状——字符串，或内容块
    /// 数组（`[{"type":"text","text":...}]`，本机 Claude Code 会话记录里
    /// ~6% 来自 Agent/Read/ToolSearch/SendMessage）。数组按 text 块拼接，
    /// 不再记成 `(no output)`。
    #[test]
    fn claude_tool_result_content_array_is_joined() {
        let array = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"part-1"},{"type":"text","text":"part-2"}],"is_error":false}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", array),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "t1",
                "summary": "part-1\npart-2", "isError": false
            })]
        );
        // 空数组 / 无 text 块 → (no output)
        let empty = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[]}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", empty),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "t1",
                "summary": "(no output)", "isError": false
            })]
        );
        // 字符串形状不受影响
        let string = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"plain","is_error":true}]},"session_id":"s"}"#;
        assert_eq!(
            parse_line("claude", string),
            vec![serde_json::json!({
                "kind": "tool_result", "toolId": "t1", "summary": "plain", "isError": true
            })]
        );
    }

    /// U14 补充 1（F-TERM-145 路径）：result 带 `is_error: true` 的会话结论
    /// ——claude 进程仍 exit 0，必须产出错误摘要供 classify 转 Failed；
    /// 成功的 result 清除结论；`is_error` 缺省视为成功。
    #[test]
    fn claude_result_is_error_yields_agent_outcome() {
        let err = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"API Error: 400 model not found","session_id":"s","usage":{"input_tokens":1,"output_tokens":1}}"#;
        assert_eq!(
            extract_agent_outcome("claude", err),
            Some(AgentEndOutcome::Failed {
                detail: "API Error: 400 model not found".into()
            })
        );
        // is_error 缺省 / false → 成功收尾（清除）
        let ok = r#"{"type":"result","subtype":"success","result":"fine","session_id":"s"}"#;
        assert_eq!(
            extract_agent_outcome("claude", ok),
            Some(AgentEndOutcome::Succeeded)
        );
        // 非 result 行不参与
        assert_eq!(
            extract_agent_outcome("claude", r#"{"type":"assistant"}"#),
            None
        );
        assert_eq!(extract_agent_outcome("claude", "plain"), None);
    }

    /// 错误事件（pi 族顶层 error）
    #[test]
    fn pi_family_error_event_maps() {
        let line = r#"{"type":"error","error":"boom"}"#;
        assert_eq!(
            parse_line("omp", line),
            vec![serde_json::json!({ "kind": "error", "message": "boom" })]
        );
    }

    /// F-TERM-145：agent_end 结论提取——真实事件形状（exec-37533-1，
    /// pi 默认模型不可用：最后一条 assistant stopReason=error、进程 exit 0）。
    #[test]
    fn agent_end_outcome_error_without_retry_fails() {
        let line = r#"{"type":"agent_end","messages":[{"role":"user","content":"do it"},{"role":"assistant","stopReason":"error","errorMessage":"OpenAI API error (400): The model `nope` does not exist"}],"willRetry":false}"#;
        assert_eq!(
            extract_agent_outcome("pi", line),
            Some(AgentEndOutcome::Failed {
                detail: "OpenAI API error (400): The model `nope` does not exist".into()
            })
        );
        // omp 同 schema
        assert_eq!(
            extract_agent_outcome("omp", line),
            Some(AgentEndOutcome::Failed {
                detail: "OpenAI API error (400): The model `nope` does not exist".into()
            })
        );
        // errorMessage 缺失：仍是失败，占位摘要
        let no_msg = r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"error"}],"willRetry":false}"#;
        assert!(matches!(
            extract_agent_outcome("pi", no_msg),
            Some(AgentEndOutcome::Failed { .. })
        ));
    }

    /// F-TERM-145：willRetry 的错误不算失败（会重试）；成功与 aborted 的
    /// agent_end 分别清除/不改变既有结论；非 agent_end 行与 opencode 不参与。
    #[test]
    fn agent_end_outcome_retry_success_aborted_shapes() {
        // willRetry: true——错误但会重试
        let retry = r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"error","errorMessage":"rate limited"}],"willRetry":true}"#;
        assert_eq!(extract_agent_outcome("pi", retry), None);
        // 成功收尾（stopReason 非 error/aborted）→ 清除既有失败
        let ok = r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop"}],"willRetry":false}"#;
        assert_eq!(
            extract_agent_outcome("pi", ok),
            Some(AgentEndOutcome::Succeeded)
        );
        // aborted 不算失败，也不清除
        let aborted = r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"aborted"}],"willRetry":false}"#;
        assert_eq!(extract_agent_outcome("pi", aborted), None);
        // 无 assistant 消息 / 非 agent_end / opencode / 非 JSON → None
        assert_eq!(
            extract_agent_outcome("pi", r#"{"type":"agent_end","messages":[]}"#),
            None
        );
        assert_eq!(
            extract_agent_outcome(
                "pi",
                r#"{"type":"turn_end","message":{"role":"assistant","stopReason":"stop"}}"#
            ),
            None
        );
        assert_eq!(
            extract_agent_outcome(
                "opencode",
                r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"error"}]}"#
            ),
            None
        );
        assert_eq!(extract_agent_outcome("pi", "plain"), None);
    }
}
