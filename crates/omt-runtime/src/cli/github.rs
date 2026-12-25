//! CLI transport only. All GitHub reads, confirmation checks and actions live
//! in omt-exec, shared with the desktop. No GitHub action is an MCP tool.
use super::{usage_err, CliResult, GlobalArgs};
use serde_json::{json, Value};
use std::fmt::Write;
use std::io::Read;

const MAX_INPUT: u64 = 1024 * 1024;

/// Preserve the JSON value for clients while neutralizing terminal and Unicode
/// direction controls in untrusted remote text. JSON already escapes C0.
pub(super) fn print_result(result: Value, compact: bool) -> CliResult<()> {
    let raw = if compact {
        serde_json::to_string(&result)
    } else {
        serde_json::to_string_pretty(&result)
    }
    .map_err(|_| usage_err("github: 无法序列化结果"))?;
    let mut safe = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\u{7f}'..='\u{9f}'
            | '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {
                write!(safe, "\\u{:04x}", ch as u32).expect("writing a string");
            }
            _ => safe.push(ch),
        }
    }
    println!("{safe}");
    Ok(())
}

fn stdin_json() -> CliResult<Value> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| usage_err("github: 无法读取标准输入"))?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(usage_err("github: 标准输入最多 1 MiB"));
    }
    serde_json::from_slice(&bytes).map_err(|_| usage_err("github: 需要有效的 JSON 输入"))
}

pub(super) fn parse(globals: &GlobalArgs, argv: &[String]) -> CliResult<Value> {
    let [home] = globals.homes.as_slice() else {
        return Err(usage_err("github: 指定一个 --home PATH 或 ID"));
    };
    if globals.actor.is_some() {
        return Err(usage_err("github: 不允许 --actor"));
    }
    let (action, args) = argv
        .split_first()
        .ok_or_else(|| usage_err("github: 需要子命令"))?;
    let mut request = json!({"home":home,"action":action});
    let mut stdin = false;
    let mut args = args.iter();
    while let Some(token) = args.next() {
        let key = match token.as_str() {
            "--parent" => "parentId",
            "--ticket" => "nodeId",
            "--code-dir" => "codeDir",
            "--confirm" => "confirm",
            "--stdin" if !stdin && matches!(action.as_str(), "localize" | "plan") => {
                stdin = true;
                continue;
            }
            _ if !token.starts_with('-') => {
                let key = match action.as_str() {
                    "configure" | "disable" | "inbox" => "repository",
                    "run" | "discard" | "status" | "stop" => "previewId",
                    _ => "reference",
                };
                if request.get(key).is_some() {
                    return Err(usage_err("github: 参数重复"));
                }
                request[key] = json!(token);
                continue;
            }
            _ => return Err(usage_err("github: 参数无效")),
        };
        if request.get(key).is_some() {
            return Err(usage_err("github: 参数重复"));
        }
        request[key] =
            if key == "confirm" && !matches!(action.as_str(), "create" | "attach" | "accept") {
                Value::Bool(true)
            } else {
                json!(args
                    .next()
                    .filter(|value| !value.starts_with("--"))
                    .ok_or_else(|| usage_err("github: 缺少参数值"))?)
            };
    }
    if action == "plan" {
        if !stdin {
            return Err(usage_err("github plan: 使用 --stdin 输入派工范围 JSON"));
        }
        request["spec"] = stdin_json()?;
    }
    if action == "localize" {
        if !stdin {
            return Err(usage_err(
                "github localize: 使用 --stdin 输入新的 title 和 body",
            ));
        }
        let rewrite = stdin_json()?;
        if !rewrite.as_object().is_some_and(|o| {
            o.len() == 2 && rewrite["title"].is_string() && rewrite["body"].is_string()
        }) {
            return Err(usage_err(
                "github localize: 仅接受 title 和 body 两个字符串",
            ));
        }
        request["title"] = rewrite["title"].clone();
        request["body"] = rewrite["body"].clone();
    }
    Ok(request)
}
