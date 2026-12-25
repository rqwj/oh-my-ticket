// Whitelist renderer fields, even for Raw. In particular, never forward a
// session_header, environment, or the Pi envelopes containing system prompts.
use omt_harness::{
    adapters::{extract_agent_outcome, AgentEndOutcome},
    sanitize::{sanitize_args, sanitize_codex_args, sanitize_stderr_tail, sanitize_text},
};
use serde_json::{json, Value};

fn clean_input(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(k, v)| {
                    let key = k.to_ascii_lowercase();
                    let sensitive = matches!(
                        key.as_str(),
                        "env"
                            | "environment"
                            | "headers"
                            | "auth"
                            | "authorization"
                            | "cookie"
                            | "credentials"
                            | "args"
                            | "argv"
                    ) || ["token", "password", "secret", "key"]
                        .iter()
                        .any(|suffix| key.ends_with(suffix));
                    (
                        k.clone(),
                        if sensitive {
                            json!("***")
                        } else {
                            clean_input(v)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(clean_input).collect()),
        Value::String(s) => json!(sanitize_text(s)),
        _ => value.clone(),
    }
}

fn project(harness: &str, event: &Value) -> Option<Value> {
    let kind = event["kind"].as_str()?;
    let text = |key: &str| event[key].as_str().map(sanitize_text);
    let mut out = match kind {
        "session_start" => {
            let args: Vec<String> =
                serde_json::from_value(event["args"].clone()).unwrap_or_default();
            let args = if harness == "codex" {
                sanitize_codex_args(&args)
            } else {
                sanitize_args(&args)
            };
            json!({"program":text("program")?, "harness":harness,"args":args,"cwd":text("cwd").unwrap_or_default(),"pid":event["pid"]})
        }
        "raw" => {
            let line = event["text"].as_str()?;
            if matches!(harness, "pi" | "omp")
                && line.trim_start().starts_with('{')
                && serde_json::from_str::<Value>(line).is_ok_and(|v| v["type"].is_string())
            {
                match extract_agent_outcome(harness, line) {
                    Some(AgentEndOutcome::Failed { detail }) => {
                        json!({"kind":"error","message":sanitize_stderr_tail(&detail)})
                    }
                    _ => return None,
                }
            } else {
                json!({"stream":event["stream"],"text":sanitize_text(line)})
            }
        }
        "assistant_text" | "assistant_thinking" => json!({"text":text("text")?}),
        "tool_call" => json!({"name":text("name")?, "input":clean_input(&event["input"])}),
        "tool_result" => json!({"summary":text("summary")?, "isError":event["isError"] == true}),
        "usage" => json!({"scope":event["scope"], "tokens":event["tokens"],"cost":event["cost"]}),
        "exit" => {
            json!({"status":event["status"],"code":event["code"],"killReason":text("killReason"),"durationMs":event["durationMs"]})
        }
        "error" => json!({"message":text("message")?}),
        _ => return None,
    };
    // Missing tool IDs must stay absent: the shared grouper distinguishes
    // providers without IDs from unmatched, out-of-order results.
    if matches!(kind, "tool_call" | "tool_result") && event["toolId"].is_string() {
        out["toolId"] = event["toolId"].clone();
    }
    if out["kind"].is_null() {
        out["kind"] = json!(kind);
    }
    for key in ["seq", "ts", "execId"] {
        out[key] = event[key].clone();
    }
    Some(out)
}

pub fn tail(harness: &str, mut events: Vec<Value>) -> Value {
    if matches!(harness, "pi" | "omp") {
        omt_harness::adapters::restore_pi_tool_ids(&mut events);
    }
    Value::Array(events.iter().filter_map(|e| project(harness, e)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omits_envelopes_and_keeps_failure_and_plain_diagnostics() {
        let raw = |text: &str| json!({"kind":"raw","text":text});
        for provider in ["pi", "omp"] {
            let system = raw(
                r#"{"type":"message_start","message":{"role":"system","content":"private prompt"}}"#,
            );
            let failed = raw(
                r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"error","errorMessage":"model unavailable","content":"private"}]}"#,
            );
            let result = tail(provider, vec![system, failed, raw("plain output")]);
            assert_eq!(result[0]["kind"], "error");
            assert_eq!(result[0]["message"], "model unavailable");
            assert_eq!(result[1]["text"], "plain output");
            assert!(!result.to_string().contains("private"));
        }
    }

    #[test]
    fn preserves_pairing_and_usage_without_credentials() {
        let result = tail(
            "pi",
            vec![
                json!({"kind":"session_start","program":"pi","args":["--api-key","private"],"env":{"A":"private"}}),
                json!({"kind":"tool_call","name":"read","seq":2,"toolId":"one","input":{"path":"TASK.md","env":{"A":"private"},"nested":[{"apiKey":"private"}]}}),
                json!({"kind":"tool_result","toolId":"one","summary":"file contents","isError":true}),
                json!({"kind":"tool_call","name":"write"}),
                json!({"kind":"usage","tokens":21,"cost":0.13}),
            ],
        );
        assert!(!result.to_string().contains("private"));
        assert_eq!(result[1]["input"]["path"], "TASK.md");
        assert_eq!(result[1]["seq"], 2);
        assert_eq!(result[1]["toolId"], "one");
        assert_eq!(result[2]["toolId"], "one");
        assert_eq!(result[2]["isError"], true);
        assert!(result[3].get("toolId").is_none());
        assert_eq!(result[4]["tokens"], 21);
    }
}
