# Codex 0.171.0 A6 capture

`a6-redacted.jsonl` contains 24 stdout event projections from the real isolated
C5 worker `exec-35634-1`, captured on 2026-12-01 using `gpt-6.2-sol`.
Each `source` retains the original raw-log basename and its one-based line.
This is captured input, not a generated example of an uncaptured event.

All payload strings are replaced, IDs are consistently mapped, and argument
and structured-content objects are emptied. Event/item/action types, statuses,
collection structure, numeric values and nulls remain. No configuration or
authentication files are included. These projections validate event structure,
not the semantics of the original text or nested MCP arguments.

The capture adds real reasoning completions, paired file changes, web search,
and an expected failed MCP lookup whose error field is null and whose message
is in result.content. Web-search started is recognized noise; completed remains
an intentional Raw diagnostic, sanitized and truncated to 400 characters.
It is not a parsed search-result card or a complete JSON export in the UI.

The isolated CLI requested high reasoning effort, detailed reasoning summaries,
and cached web search. Its original configuration was restored byte-for-byte
when the task ended. OMT's workspace-write sandbox and approval/network flags
were unchanged. Plan updates were requested but the worker reported no plan
tool; no todo-list event was observed. Collaboration was not enabled.

Uncaptured updates/starts, completed-only file changes, malformed/unknown raw,
and top-level error followed by successful turn completion remain synthetic
coverage only. See the A6 ledger in
[the live acceptance record](../../../../docs/plans/2026-12-01-codex-worker-c5-live-acceptance.md).
