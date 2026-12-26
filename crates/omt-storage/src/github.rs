//! Durable GitHub.com source reservations. An opted-in home is a v4 home plus
//! one ledgered v5 extension. Older daemons must refuse to open it: a reader
//! that ignores the binding could hand an unapproved ticket to an ordinary Run.
//!
//! GitHub issue ids are unique within the host. Reserve *both* that identity
//! and (repository id, number), so transfer or location reuse needs review.
//! Reservations deliberately outlive quarantine. The frontmatter contains
//! only opaque fingerprints useful for collision detection, never permissions.

use crate::files::sha256_hex;
use crate::{store, DbChange, FileOp, PreparedMutation, Problem, Result, Storage};
use omt_domain::error;
use omt_domain::github::{dispatch::digest, IssueSource};
use omt_domain::markdown;
use omt_domain::types::{NodeRow, NodeType};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

pub(crate) const VERSION: i64 = 5;
const SCHEMA: &str = "CREATE TABLE github_bindings (
  node_id TEXT PRIMARY KEY NOT NULL,
  issue_key TEXT NOT NULL UNIQUE,
  location_key TEXT NOT NULL UNIQUE,
  detached INTEGER NOT NULL CHECK (detached IN (0,1)),
  source_json TEXT
)";

/// Preflight must not claim arbitrary v5 databases. Check the actual table
/// as well as both the legacy meta marker and the migration receipt.
pub(crate) fn known_schema(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM migrations_ledger
           WHERE version = 51 AND name = 'github-bindings' AND checksum = ?1
         ) AND (SELECT value FROM meta WHERE key = 'schema_version') = '5'
           AND (SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'github_bindings') = ?2",
        params![sha256_hex(SCHEMA), SCHEMA],
        |r| r.get::<_, bool>(0),
    ).unwrap_or(false)
}

/// Enable only on explicit local configuration (or applying a marker import).
/// Ordinary homes, read-only discovery and reindex previews stay on v4.
pub fn enable(conn: &Connection) -> Result<()> {
    with_enabled(conn, |_| Ok(()))
}

/// Make the schema upgrade and the operation that requested it indivisible.
/// A failed first configuration must leave the home readable by v4 clients.
pub fn with_enabled<T>(
    conn: &Connection,
    update: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    store::in_transaction(conn, |tx| {
        enable_in_tx(tx)?;
        update(tx)
    })
}

pub(crate) fn enable_in_tx(tx: &Connection) -> Result<()> {
    if enabled(tx)? {
        return if known_schema(tx) {
            Ok(())
        } else {
            Err(conflict("unrecognized GitHub schema"))
        };
    }
    if store::get_user_version(tx)? != store::KNOWN_SCHEMA_VERSION {
        return Err(conflict("GitHub configuration requires a current home"));
    }
    tx.execute_batch(SCHEMA)
        .map_err(store::sql_err("github bindings schema"))?;
    tx.execute_batch("CREATE INDEX github_children ON edges(child_id, parent_id)")
        .map_err(store::sql_err("github child guard index"))?;
    // Match recovery::pending_commands, including rows awaiting acknowledgement.
    tx.execute_batch("CREATE INDEX github_pending ON journal(op_id) WHERE phase != 'acknowledged'")
        .map_err(store::sql_err("github recovery guard index"))?;
    tx.execute(
        "INSERT INTO migrations_ledger(version,name,checksum,applied_at)
             VALUES (51,'github-bindings',?1,strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        [sha256_hex(SCHEMA)],
    )
    .map_err(store::sql_err("github migration receipt"))?;
    store::set_user_version(tx, VERSION)
}

/// Opened connections have already passed read-only schema preflight.
pub fn enabled(conn: &Connection) -> Result<bool> {
    Ok(store::get_user_version(conn)? == VERSION)
}

fn conflict(reason: &'static str) -> Problem {
    Problem::with_details(error::CONFLICT, reason, |d| {
        d.insert("rule".into(), "github-binding".into());
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub node_id: String,
    /// Absent after a Markdown-only recovery. Must be verified and explicitly
    /// linked before use. Never a source of approval, even when present.
    pub source: Option<IssueSource>,
    pub detached: bool,
    issue_key: String,
    location_key: String,
}

fn keys(source: &IssueSource) -> Result<(String, String)> {
    source
        .validate()
        .map_err(|_| Problem::new(error::INVALID_INPUT, "invalid GitHub source"))?;
    Ok((
        sha256_hex(&format!("github.com/issue/{}", source.issue_id)),
        sha256_hex(&format!(
            "github.com/repository/{}/{}",
            source.repository_id, source.number
        )),
    ))
}

impl Binding {
    fn marker(&self) -> String {
        let state = if self.detached { "detached" } else { "linked" };
        format!("v1:{state}:{}:{}", self.issue_key, self.location_key)
    }

    fn validate(&self) -> Result<()> {
        if self.node_id.trim().is_empty() || !digest(&self.issue_key) || !digest(&self.location_key)
        {
            return Err(conflict("invalid GitHub marker"));
        }
        if let Some(source) = &self.source {
            let (issue, location) = keys(source)?;
            if self.issue_key != issue || self.location_key != location {
                return Err(conflict(
                    "GitHub source no longer matches its stable identity",
                ));
            }
        }
        Ok(())
    }

    fn digest(&self) -> Result<String> {
        serde_json::to_string(self)
            .map(|s| sha256_hex(&s))
            .map_err(|_| conflict("unreadable GitHub binding"))
    }
}

/// Detect a marker not yet recovered into the local index. Never infer a grant.
pub fn marked(text: &str) -> Result<bool> {
    Ok(marker_from(text)?.is_some())
}

/// A checkout may deliver a marker to an already indexed v4 ticket. Do not
/// allow an ordinary rewrite to erase it before the owner runs reindex.
pub fn parse_for_rewrite(conn: &Connection, text: &str) -> Result<markdown::ParsedNodeFile> {
    let mut parsed = markdown::parse_node_file(text)?;
    if parsed.extra.contains_key("githubIssue") && !enabled(conn)? {
        return Err(conflict("GitHub marker requires reindex before editing"));
    }
    // The canonical writer adds its own blank line and strips only leading
    // LF. Consume the equivalent CRLF separator without changing body lines.
    if parsed.attrs.id.is_some() && parsed.body.starts_with("\r\n") {
        parsed.body.drain(..2);
    }
    Ok(parsed)
}

/// Parse only opaque, strictly versioned references. Refuse duplicate keys
/// rather than allowing a second scalar to override the first.
pub(crate) fn marker_from(text: &str) -> Result<Option<Binding>> {
    let Some((front, _)) = markdown::split_frontmatter(text) else {
        return Ok(None);
    };
    if !front.contains("githubIssue") {
        return Ok(None);
    }
    let parsed =
        markdown::parse_node_file(text).map_err(|_| conflict("invalid GitHub frontmatter"))?;
    let Some(marker) = parsed.extra.get("githubIssue") else {
        return Ok(None);
    };
    let invalid = || conflict("invalid or duplicate GitHub marker");
    let Some(value) = marker.as_str() else {
        return Err(invalid());
    };
    if parsed.attrs.node_type.as_deref() != Some("ticket")
        || front
            .lines()
            .filter(|line| {
                line.split_once(':')
                    .is_some_and(|(k, _)| k.trim() == "githubIssue")
            })
            .count()
            != 1
    {
        return Err(invalid());
    }
    let mut parts = value.split(':');
    if parts.next() != Some("v1") {
        return Err(invalid());
    }
    let detached = match parts.next() {
        Some("linked") => false,
        Some("detached") => true,
        _ => return Err(invalid()),
    };
    let binding = Binding {
        node_id: parsed.attrs.id.ok_or_else(invalid)?,
        source: None,
        detached,
        issue_key: parts.next().ok_or_else(invalid)?.to_owned(),
        location_key: parts.next().ok_or_else(invalid)?.to_owned(),
    };
    if parts.next().is_some() {
        return Err(invalid());
    }
    binding.validate()?;
    Ok(Some(binding))
}

fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Binding>> {
    let json: Option<String> = row.get(4)?;
    let binding = Binding {
        node_id: row.get(0)?,
        issue_key: row.get(1)?,
        location_key: row.get(2)?,
        detached: row.get(3)?,
        source: None,
    };
    Ok((|| {
        let source = json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| conflict("unreadable GitHub binding"))?;
        let binding = Binding { source, ..binding };
        binding.validate()?;
        Ok(binding)
    })())
}

const SELECT: &str =
    "SELECT node_id,issue_key,location_key,detached,source_json FROM github_bindings";

pub fn for_node(conn: &Connection, node_id: &str) -> Result<Option<Binding>> {
    if !enabled(conn)? {
        return Ok(None);
    }
    conn.query_row(&format!("{SELECT} WHERE node_id = ?1"), [node_id], read)
        .optional()
        .map_err(store::sql_err("github node lookup"))?
        .transpose()
}

pub fn find(conn: &Connection, source: &IssueSource) -> Result<Option<Binding>> {
    let (issue, location) = keys(source)?;
    if !enabled(conn)? {
        return Ok(None);
    }
    let found = conn
        .query_row(
            &format!("{SELECT} WHERE issue_key = ?1 OR location_key = ?2"),
            params![issue, location],
            read,
        )
        .optional()
        .map_err(store::sql_err("github source lookup"))?
        .transpose()?;
    if found
        .as_ref()
        .is_some_and(|b| b.issue_key != issue || b.location_key != location)
    {
        return Err(conflict(
            "GitHub issue moved or its location was reused; verify manually",
        ));
    }
    Ok(found)
}

pub fn list(conn: &Connection) -> Result<Vec<Binding>> {
    if !enabled(conn)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(&format!("{SELECT} ORDER BY node_id"))
        .map_err(store::sql_err("github bindings"))?;
    let rows = stmt
        .query_map([], read)
        .map_err(store::sql_err("github bindings"))?;
    rows.map(|r| r.map_err(store::sql_err("github binding"))?)
        .collect()
}

/// Block both the Ticket and its Subtickets, including detached sources.
pub fn protected(conn: &Connection, node_id: &str) -> Result<bool> {
    if !enabled(conn)? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM github_bindings WHERE node_id = ?1)
             OR EXISTS(SELECT 1 FROM edges e JOIN github_bindings b ON b.node_id = e.parent_id WHERE e.child_id = ?1)",
        [node_id], |row| row.get(0),
    ).map_err(store::sql_err("github ticket guard"))
}

pub fn protected_run(conn: &Connection, run_id: &str) -> Result<bool> {
    if !enabled(conn)? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM run_items i
           LEFT JOIN edges e ON e.child_id = i.node_id
           JOIN github_bindings b ON b.node_id IN (i.node_id, e.parent_id)
           WHERE i.run_id = ?1)",
        [run_id],
        |row| row.get(0),
    )
    .map_err(store::sql_err("github run guard"))
}

pub fn verify(storage: &Storage, binding: &Binding) -> Result<()> {
    verified_file(storage, binding).map(drop)
}

/// Return the exact bytes checked against the marker. A preview must not
/// hash a second read that could belong to a different edit.
pub fn verified_file(storage: &Storage, binding: &Binding) -> Result<String> {
    if for_node(storage.conn(), &binding.node_id)?.as_ref() != Some(binding) {
        return Err(conflict("GitHub binding changed; reload first"));
    }
    let node = store::get_node(storage.conn(), &binding.node_id)?
        .ok_or_else(|| conflict("GitHub ticket is missing or quarantined"))?;
    let file = storage
        .files()
        .read_optional(&node.path)?
        .ok_or_else(|| conflict("GitHub ticket file is missing"))?;
    if node.node_type != NodeType::Ticket || !binding.matches(marker_from(&file)?.as_ref()) {
        return Err(conflict(
            "GitHub marker and local index disagree; review before continuing",
        ));
    }
    Ok(file)
}

impl Binding {
    pub(crate) fn matches(&self, marker: Option<&Self>) -> bool {
        marker.is_some_and(|m| self.node_id == m.node_id && self.marker() == m.marker())
    }
    pub(crate) fn keys(&self) -> (&str, &str) {
        (&self.issue_key, &self.location_key)
    }
    pub(crate) fn marker_hash(&self) -> String {
        sha256_hex(&self.marker())
    }
}

fn plan_change(
    storage: &Storage,
    plan: &mut PreparedMutation,
    node: &NodeRow,
    before: Option<&Binding>,
    after: Option<Binding>,
) -> Result<()> {
    if !enabled(storage.conn())? || node.node_type != NodeType::Ticket {
        return Err(conflict("enable GitHub on this home and select a Ticket"));
    }
    if let Some(binding) = before {
        verify(storage, binding)?;
    }
    if !plan
        .files
        .iter()
        .any(|op| matches!(op,FileOp::Write {path,..} if *path == node.path))
        || !plan.changes.iter().any(|c| match c {
            DbChange::NodeInsert { node: n } => n.id == node.id,
            DbChange::NodePatch { patch } => patch.id == node.id,
            _ => false,
        })
        || plan
            .changes
            .iter()
            .any(|c| matches!(c, DbChange::GithubBinding { .. }))
    {
        return Err(conflict(
            "GitHub binding requires one journaled ticket change",
        ));
    }
    let target = after.as_ref().map(Binding::digest).transpose()?;
    plan.input_hash = crate::journal::input_fingerprint(&[
        &plan.input_hash,
        "github-binding",
        &node.id,
        target.as_deref().unwrap_or("release"),
    ]);
    plan.push_change(DbChange::GithubBinding {
        node_id: node.id.clone(),
        previous: before.map(Binding::digest).transpose()?,
        binding: after.map(Box::new),
    });
    Ok(())
}

/// Add a reservation change to a node create/update, never as a second write.
/// Detaching stops tracking but intentionally keeps the reservation and guard.
pub fn attach(
    storage: &Storage,
    plan: &mut PreparedMutation,
    node: &NodeRow,
    source: &IssueSource,
    detached: bool,
) -> Result<()> {
    let before = for_node(storage.conn(), &node.id)?;
    let found = find(storage.conn(), source)?;
    if before != found || (detached && before.is_none()) {
        return Err(conflict(
            "ticket or GitHub source already reserved elsewhere",
        ));
    }
    let (issue_key, location_key) = keys(source)?;
    let after = Binding {
        node_id: node.id.clone(),
        source: Some(source.clone()),
        detached,
        issue_key,
        location_key,
    };
    plan_change(storage, plan, node, before.as_ref(), Some(after))
}

/// Only the operator's separately confirmed local rewrite may clear a guard.
pub fn release_detached(
    storage: &Storage,
    plan: &mut PreparedMutation,
    node: &NodeRow,
    expected_file_sha256: &str,
) -> Result<()> {
    let binding = for_node(storage.conn(), &node.id)?
        .filter(|b| b.detached && b.source.is_some())
        .ok_or_else(|| conflict("release requires a verified detached source"))?;
    // Pin review to the preimage used by plan_update. prepare() still
    // compares this preimage to disk immediately before journaling.
    if !plan.files.iter().any(|op| {
        matches!(op, FileOp::Write { path, before_sha: Some(hash), .. }
            if *path == node.path && hash == expected_file_sha256)
    }) {
        return Err(conflict("ticket file changed since preview"));
    }
    plan_change(storage, plan, node, Some(&binding), None)
}

pub(crate) fn insert(conn: &Connection, binding: &Binding) -> Result<()> {
    binding.validate()?;
    let json = binding
        .source
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| conflict("unreadable GitHub source"))?;
    conn.execute(
        "INSERT INTO github_bindings(node_id,issue_key,location_key,detached,source_json) VALUES (?1,?2,?3,?4,?5)",
        params![binding.node_id,binding.issue_key,binding.location_key,binding.detached,json],
    ).map_err(store::sql_err("reserve github source"))?;
    Ok(())
}

fn validate_change(
    conn: &Connection,
    node_id: &str,
    previous: Option<&str>,
    after: Option<&Binding>,
) -> Result<()> {
    let before = for_node(conn, node_id)?;
    if before.as_ref().map(Binding::digest).transpose()?.as_deref() != previous {
        return Err(conflict("GitHub binding changed since preview"));
    }
    if let Some(binding) = after {
        binding.validate()?;
        let source = binding
            .source
            .as_ref()
            .ok_or_else(|| conflict("missing GitHub identity"))?;
        if binding.node_id != node_id || find(conn, source)? != before {
            return Err(conflict("GitHub source reservation conflict"));
        }
    } else if !before.is_some_and(|b| b.detached && b.source.is_some()) {
        return Err(conflict(
            "cannot release an active or unverified GitHub source",
        ));
    }
    Ok(())
}

pub(crate) fn apply_change(
    conn: &Connection,
    node_id: &str,
    previous: Option<&str>,
    after: Option<&Binding>,
) -> Result<()> {
    validate_change(conn, node_id, previous, after)?;
    conn.execute("DELETE FROM github_bindings WHERE node_id = ?1", [node_id])
        .map_err(store::sql_err("update github reservation"))?;
    if let Some(binding) = after {
        insert(conn, binding)?;
    }
    Ok(())
}

/// Every node serializer, including runtime parent rewrites, ends here.
/// Seal the *final* bytes and hash into the journal before any I/O. Recovery
/// replays them verbatim. A stale plan is rejected before it can write files.
pub(crate) fn prepare<'a>(
    storage: &Storage,
    plan: &'a PreparedMutation,
) -> Result<Cow<'a, PreparedMutation>> {
    let mut result = Cow::Borrowed(plan);
    let mut change = None;
    for c in &plan.changes {
        if let DbChange::GithubBinding {
            node_id,
            previous,
            binding,
        } = c
        {
            // A canceled journal can still commit on the next open. Never
            // supersede its reservation while its database changes are pending.
            if storage
                .conn()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM journal WHERE phase != 'acknowledged'
                 AND phase IN ('prepared','files_applied'))",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(store::sql_err("github recovery check"))?
            {
                return Err(conflict(
                    "pending journal recovery; reopen the home before linking",
                ));
            }
            validate_change(
                storage.conn(),
                node_id,
                previous.as_deref(),
                binding.as_deref(),
            )?;
            if previous.is_none() {
                // After a checkout, opaque reservations can precede their
                // index rows. Pay the disk scan only on a new reservation.
                let audit = crate::reindex::dry_run(storage.conn(), storage.files())?;
                if !audit.github_markers.is_empty()
                    || audit.conflicts.iter().any(|c| c.kind == "github-binding")
                {
                    return Err(Problem::new(
                        error::REINDEX_REQUIRED,
                        "review pending GitHub markers and reindex before linking",
                    ));
                }
            }
            change = Some((node_id, binding.as_deref()));
        }
    }
    if plan.files.is_empty() || !enabled(storage.conn())? {
        return Ok(result);
    }
    for (index, op) in plan.files.iter().enumerate() {
        let FileOp::Write {
            path,
            content,
            before_sha,
            ..
        } = op
        else {
            continue;
        };
        let Some(id) = markdown::parse_node_file(content)?.attrs.id else {
            continue;
        };
        let current = for_node(storage.conn(), &id)?;
        let target = if let Some((_, binding)) = change.filter(|(node_id, _)| **node_id == id) {
            change = None;
            binding
        } else {
            current.as_ref()
        };
        // A move targets the new path, but the bytes to verify still live at
        // the old indexed path until the journal's move step is applied.
        let before = store::get_node(storage.conn(), &id)?;
        let file = storage
            .files()
            .read_optional(before.as_ref().map(|n| &n.path).unwrap_or(path))?;
        if file.as_deref().map(sha256_hex) != *before_sha {
            return Err(conflict(
                "ticket file changed since the operation was prepared",
            ));
        }
        let marker = file.as_deref().map(marker_from).transpose()?.flatten();
        if !match &current {
            Some(binding) => before.is_some() && binding.matches(marker.as_ref()),
            None => marker.is_none(),
        } {
            return Err(conflict(
                "GitHub marker and index disagree; reindex before editing",
            ));
        }
        if let Some(binding) = target {
            // Reindex can rewrite only the parent's child links while
            // retaining the full original header, including BOM and CRLF.
            if let Some(existing) = marker_from(content)? {
                if !binding.matches(Some(&existing)) {
                    return Err(conflict(
                        "prepared GitHub marker does not match the binding",
                    ));
                }
                continue;
            }
            let FileOp::Write {
                content, after_sha, ..
            } = &mut result.to_mut().files[index]
            else {
                unreachable!()
            };
            content.insert_str(4, &format!("githubIssue: {}\n", binding.marker()));
            *after_sha = sha256_hex(content);
        }
    }
    if change.is_some() {
        return Err(conflict("missing ticket file for GitHub binding change"));
    }
    Ok(result)
}
