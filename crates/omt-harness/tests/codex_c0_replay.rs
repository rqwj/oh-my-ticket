//! C0 0.166.0 structure replay. Original source basenames and one-based line
//! numbers accompany each event; all payload strings and IDs were replaced.
//! This verifies captured shapes, not uncaptured reasoning/retry event shapes.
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
