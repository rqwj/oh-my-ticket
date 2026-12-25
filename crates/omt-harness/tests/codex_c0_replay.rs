//! C0 0.166.0 structure replay. Original source basenames and one-based line
//! numbers accompany each event; all payload strings and IDs were replaced.
//! The additional 0.171.0 capture covers real reasoning, patch and web-search
//! events. Uncaptured shapes and retry sequences remain outside this evidence.
use omt_harness::adapters::{parse_line, parse_line_auto};
use serde_json::Value;

#[test]
fn c5_codex_c0_redacted_capture_replays_without_unexplained_raw() {
    let fixture = include_str!("../../../fixtures/harness/codex/0.166.0/c0-redacted.jsonl");
    let mut rows = 0;
    let mut emitted = 0;
    for row in fixture.lines() {
        let row: Value = serde_json::from_str(row).unwrap();
        let source = &row["source"];
        let event = &row["event"];
        let line = serde_json::to_string(event).unwrap();
        let explicit = parse_line("codex", &line);
        assert_eq!(explicit, parse_line_auto(&line), "{source}");
        assert!(source["file"].as_str().unwrap().ends_with(".jsonl"));
        assert!(source["line"].as_u64().unwrap() > 0);
        assert!(
            !explicit.iter().any(|e| e["kind"] == "raw"),
            "unexplained raw at {source}: {explicit:?}"
        );
        if explicit.is_empty() {
            assert!(
                matches!(
                    event["type"].as_str(),
                    Some("thread.started" | "turn.started")
                ),
                "unexplained noise at {source}: {event}"
            );
        }
        rows += 1;
        emitted += explicit.len();
    }
    assert_eq!(rows, 119);
    assert!(emitted > 60, "capture replay must emit substantive events");
}

#[test]
fn c5_codex_0171_capture_replays_reasoning_patch_and_search() {
    let fixture = include_str!("../../../fixtures/harness/codex/0.171.0/a6-redacted.jsonl");
    let mut kinds = std::collections::BTreeMap::new();
    let mut patch_ids = Vec::new();
    let mut failed_tools = 0;
    for row in fixture.lines() {
        let row: Value = serde_json::from_str(row).unwrap();
        let event = &row["event"];
        let line = serde_json::to_string(event).unwrap();
        let parsed = parse_line("codex", &line);
        assert_eq!(parsed, parse_line_auto(&line), "{}", row["source"]);
        assert_eq!(row["source"]["file"], "exec-35634-1.raw.log");
        assert!(row["source"]["line"].as_u64().unwrap() > 0);
        if parsed.is_empty() {
            assert!(
                matches!(
                    event["type"].as_str(),
                    Some("thread.started" | "turn.started")
                ) || (event["type"] == "item.started" && event["item"]["type"] == "web_search")
            );
        }
        for output in &parsed {
            let kind = output["kind"].as_str().unwrap();
            *kinds.entry(kind.to_owned()).or_insert(0) += 1;
            if kind == "raw" {
                assert_eq!(event["type"], "item.completed");
                assert_eq!(event["item"]["type"], "web_search");
                // Raw is a diagnostic prefix, bounded to 400 characters.
                assert_eq!(output["text"], line.chars().take(400).collect::<String>());
            }
            if event["item"]["type"] == "file_change" {
                assert!(matches!(kind, "tool_call" | "tool_result"));
                patch_ids.push(output["toolId"].clone());
            }
            if kind == "tool_result" && output["isError"] == true {
                assert_eq!(event["item"]["type"], "mcp_tool_call");
                assert!(event["item"]["error"].is_null());
                assert_eq!(output["summary"], "fixture-text");
                failed_tools += 1;
            }
        }
    }
    assert_eq!(fixture.lines().count(), 24);
    assert_eq!(kinds.get("assistant_thinking"), Some(&2));
    assert_eq!(kinds.get("tool_call"), Some(&7));
    assert_eq!(kinds.get("tool_result"), Some(&7));
    assert_eq!(kinds.get("raw"), Some(&1));
    assert_eq!(kinds.get("usage"), Some(&1));
    assert_eq!(patch_ids.len(), 2);
    assert_eq!(patch_ids[0], patch_ids[1]);
    assert_eq!(failed_tools, 1);
}
