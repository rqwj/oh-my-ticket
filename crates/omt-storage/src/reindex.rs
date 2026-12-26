//! Deterministic reindex (R19/U4c): zero-write dry-run plan, then an execute
//! phase that applies exactly what the plan listed — never more.
//!
//! Semantics:
//! * **imports** — Markdown files under `tickets/` no active DB row claims;
//!   execute inserts their rows (frontmatter-driven, hand-edit tolerant).
//! * **moves** — active nodes whose stored `path` no longer matches the
//!   canonical `<parent-dir>/<ID>-<slug(title)>/<type>.md` layout; execute
//!   journals each directory rename, all relocated rows and parent links.
//! * **conflicts** — ambiguous situations (duplicate ids on disk, two nodes
//!   targeting one directory, an import colliding with an existing path);
//!   ANY conflict fails execution CLOSED before a single write.
//! * **quarantines** — missing active members: a DB row whose Markdown file
//!   is gone. Execute records a FULL identity snapshot in
//!   `quarantined_nodes` (id/type/title/path/lastKnownBodyHash/…), removes
//!   the member from the active set, and appends a durable `node.quarantined`
//!   stream event — nothing is silently deleted or rebound.
//!
//! Drift between dry-run and execute is gated the same way the U4a journal
//! gates recovery replays: if observed disk state no longer matches the plan,
//! execution refuses with [`REINDEX_REQUIRED`] instead of improvising.

use crate::clock::MillisClock;
use crate::files::{sha256_hex, DiskFiles};
use crate::github;
use crate::outbox;
use crate::store;
use crate::{DbChange, FileOp, NodePatch, OpenConfig, PreparedMutation, Problem, Result, Storage};
use omt_domain::error;
use omt_domain::markdown;
use omt_domain::types::{hierarchy_allows, NodeRow, NodeType};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One stray-file import candidate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImportCandidate {
    /// Home-relative Markdown path of the stray file.
    pub path: String,
    /// Node id parsed from its frontmatter (`null` when unparseable — such
    /// files land in `conflicts` at execute time).
    pub id: Option<String>,
    /// Validated against the enclosing node directory, including when both
    /// files are being restored in the same pass.
    #[serde(default, rename = "parentId", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// One relocated row, including rows carried along by a directory rename.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MoveAction {
    #[serde(rename = "nodeId")]
    pub node_id: String,
    pub from: String,
    pub to: String,
}

/// One ambiguity that blocks execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Conflict {
    pub kind: String,
    pub detail: String,
}

/// Full identity preserved for a missing active member.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuarantineSnapshot {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub title: String,
    pub path: String,
    /// SHA-256 of the last indexed body text (`nodes_search.body`) — proves
    /// what content the runtime last saw for this member.
    #[serde(rename = "lastKnownBodyHash")]
    pub last_known_body_hash: String,
    pub status: String,
    pub archived: bool,
    pub priority: i64,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    pub reason: String,
}

/// Zero-write reindex plan (dry-run output, execute input).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ReindexPlan {
    pub imports: Vec<ImportCandidate>,
    pub moves: Vec<MoveAction>,
    pub conflicts: Vec<Conflict>,
    pub quarantines: Vec<QuarantineSnapshot>,
    /// Ticket id -> marker digest for reservations missing from this index.
    /// Includes both new imports and previously indexed files from a checkout.
    #[serde(
        default,
        rename = "githubMarkers",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub github_markers: BTreeMap<String, String>,
}

impl ReindexPlan {
    pub fn is_empty(&self) -> bool {
        self.imports.is_empty()
            && self.moves.is_empty()
            && self.conflicts.is_empty()
            && self.quarantines.is_empty()
            && self.github_markers.is_empty()
    }
}

/// Last indexed body text for one node (empty string when unindexed).
fn last_known_body(conn: &Connection, id: &str) -> String {
    conn.query_row("SELECT body FROM nodes_search WHERE id = ?1", [id], |row| {
        row.get::<_, String>(0)
    })
    .unwrap_or_default()
}

/// Canonical home-relative path for a node: replace ONLY the node-directory
/// segment (`<ID>-<slug(title)>`) with the one recomputed from the CURRENT
/// title, keeping the grandparent directory and file name.
fn canonical_move_target(node: &NodeRow) -> String {
    let dir_name = markdown::node_dir_name(&node.id, &node.title);
    let segments: Vec<&str> = node.path.split('/').collect();
    // segments = […, <node-dir>, <file>] — the grandparent holds the dir.
    let base = if segments.len() >= 3 {
        segments[..segments.len() - 2].join("/")
    } else {
        "tickets".to_string()
    };
    format!("{base}/{dir_name}/{}.md", node.node_type)
}

/// Only a change to the node's own directory needs a physical rename.
/// Descendants already travel with the enclosing directory.
fn renamed_dirs(plan: &ReindexPlan) -> BTreeMap<String, String> {
    plan.moves
        .iter()
        .map(|m| (markdown::dirname(&m.from), markdown::dirname(&m.to)))
        .filter(|(from, to)| from.rsplit('/').next() != to.rsplit('/').next())
        .collect()
}

fn relocated(path: &str, dirs: &BTreeMap<String, String>) -> Option<String> {
    let mut current = path;
    while let Some((dir, _)) = current.rsplit_once('/') {
        if let Some(to) = dirs.get(dir) {
            return Some(format!("{to}{}", &path[dir.len()..]));
        }
        current = dir;
    }
    None
}

/// Journal recovery requires disjoint move endpoints. Reject overlapping
/// renames and occupied targets before marker recovery or any other writes.
fn plan_subtrees(
    plan: &mut ReindexPlan,
    files: &DiskFiles,
    nodes: &[NodeRow],
    claimed: &BTreeSet<String>,
) -> Result<()> {
    let dirs = renamed_dirs(plan);
    for action in &plan.moves {
        let from = markdown::dirname(&action.from);
        let to = markdown::dirname(&action.to);
        let reason = if from == "tickets"
            || markdown::dirname(&from) != markdown::dirname(&to)
            || action.from.rsplit('/').next() != action.to.rsplit('/').next()
        {
            Some("restore the expected node directory and Markdown filename before reindexing")
        } else if relocated(&from, &dirs).is_some() {
            Some("rename the ancestor and child separately; restore one title before reindexing")
        } else {
            match files.resolve(&to)?.symlink_metadata() {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => {
                    return Err(Problem::new(error::IO, format!("cannot check {to}: {err}")))
                }
                Ok(_) => Some("move the existing destination aside before reindexing"),
            }
        };
        if let Some(reason) = reason {
            plan.conflicts.push(Conflict {
                kind: "move-collision".into(),
                detail: format!("cannot move {from} to {to}: {reason}"),
            });
        }
    }
    for node in nodes.iter().filter(|n| claimed.contains(&n.path)) {
        let dir = markdown::dirname(&node.path);
        if dirs.contains_key(&dir) {
            continue;
        }
        if let Some(to) = relocated(&node.path, &dirs) {
            plan.moves.push(MoveAction {
                node_id: node.id.clone(),
                from: node.path.clone(),
                to,
            });
        }
    }
    Ok(())
}

/// Build the zero-write dry-run plan for one opened home.
pub fn dry_run(conn: &Connection, files: &DiskFiles) -> Result<ReindexPlan> {
    let mut plan = ReindexPlan::default();
    let nodes = store::list_nodes(conn, None, None)?;
    let bindings: BTreeMap<_, _> = github::list(conn)?
        .into_iter()
        .map(|b| (b.node_id.clone(), b))
        .collect();
    let (mut issues, mut locations): (BTreeSet<_>, BTreeSet<_>) = bindings
        .values()
        .map(|b| {
            let (issue, loc) = b.keys();
            (issue.to_string(), loc.to_string())
        })
        .unzip();
    let mut ids: BTreeSet<_> = nodes.iter().map(|n| n.id.clone()).collect();
    let mut marked_ids: BTreeSet<_> = bindings.keys().cloned().collect();
    let marker_conflict = |path: &str| Conflict {
        kind: "github-binding".into(),
        detail: format!("missing, malformed or conflicting GitHub marker in {path}"),
    };
    let mut recover = |plan: &mut ReindexPlan, path: &str, marker: github::Binding| {
        let (issue, location) = marker.keys();
        if !marked_ids.insert(marker.node_id.clone())
            || !issues.insert(issue.into())
            || !locations.insert(location.into())
        {
            plan.conflicts.push(marker_conflict(path));
        } else {
            plan.github_markers
                .insert(marker.node_id.clone(), marker.marker_hash());
        }
    };

    let mut claimed_paths: std::collections::BTreeSet<String> = Default::default();
    let mut target_dirs: std::collections::BTreeMap<String, String> = Default::default();

    for node in &nodes {
        let Some(text) = files.read_optional(&node.path)? else {
            // Missing active member → quarantine candidate with FULL identity.
            let body = last_known_body(conn, &node.id);
            plan.quarantines.push(QuarantineSnapshot {
                id: node.id.clone(),
                node_type: node.node_type.to_string(),
                title: node.title.clone(),
                path: node.path.clone(),
                last_known_body_hash: sha256_hex(&body),
                status: node.status.to_string(),
                archived: node.archived,
                priority: node.priority,
                created_at: node.created_at.clone(),
                updated_at: node.updated_at.clone(),
                reason: "markdown-missing".to_string(),
            });
            continue;
        };
        match (bindings.get(&node.id), github::marker_from(&text)) {
            (Some(binding), Ok(marker)) if binding.matches(marker.as_ref()) => (),
            (None, Ok(None)) => (),
            (None, Ok(Some(marker)))
                if marker.node_id == node.id
                    && node.node_type == omt_domain::types::NodeType::Ticket =>
            {
                recover(&mut plan, &node.path, marker);
            }
            _ => plan.conflicts.push(marker_conflict(&node.path)),
        }
        claimed_paths.insert(node.path.clone());
        let target = canonical_move_target(node);
        if target != node.path {
            plan.moves.push(MoveAction {
                node_id: node.id.clone(),
                from: node.path.clone(),
                to: target.clone(),
            });
        }
        let target_dir = markdown::dirname(&target);
        if let Some(previous) = target_dirs.insert(target_dir.clone(), node.id.clone()) {
            plan.conflicts.push(Conflict {
                kind: "move-collision".to_string(),
                detail: format!(
                    "nodes {} and {} both canonicalize into {target_dir}",
                    previous, node.id
                ),
            });
        }
    }

    if !plan.moves.is_empty() {
        plan_subtrees(&mut plan, files, &nodes, &claimed_paths)?;
    }

    // Quarantining a bound Ticket must never sever a surviving Subticket's
    // only link to the reservation. Restore the Ticket or remove both files.
    for missing in &plan.quarantines {
        if !bindings.contains_key(&missing.id) {
            continue;
        }
        // Older Markdown-only imports can also be missing the edge itself.
        let prefix = format!("{}/", markdown::dirname(&missing.path));
        let nested = claimed_paths
            .range(prefix.clone()..)
            .next()
            .is_some_and(|path| path.starts_with(&prefix));
        if nested
            || store::children_of(conn, &missing.id)?
                .iter()
                .any(|child| claimed_paths.contains(&child.path))
        {
            plan.conflicts.push(Conflict {
                kind: "github-binding".into(),
                detail: format!(
                    "missing GitHub ticket {} has surviving subtickets",
                    missing.id
                ),
            });
        }
    }

    // A parent rewrite can omit its own parent field. Recover from the
    // enclosing directory and check any explicit declaration against it.
    let mut layout = BTreeMap::new();
    let mut register = |plan: &mut ReindexPlan, path: &str, id: &str, kind: NodeType| {
        let dir = markdown::dirname(path);
        if layout.insert(dir.clone(), (id.to_owned(), kind)).is_some() {
            plan.conflicts.push(Conflict {
                kind: "ambiguous-parent".into(),
                detail: format!("multiple nodes in {dir}"),
            });
        }
    };

    // Stray Markdown files no active row claims.
    for rel_path in files.list_markdown_under_tickets() {
        if claimed_paths.contains(&rel_path) {
            continue;
        }
        // A quarantined candidate's path must NOT be re-imported as a stray.
        let text = files.read_optional(&rel_path)?.unwrap_or_default();
        let attrs = markdown::parse_node_file(&text)
            .ok()
            .map(|parsed| parsed.attrs);
        let id = attrs
            .as_ref()
            .and_then(|attrs| attrs.id.clone())
            .filter(|id| {
                !plan
                    .quarantines
                    .iter()
                    .any(|q| q.id == *id && q.path == rel_path)
            });
        // Seeded from all reservations, including quarantined rows, so a
        // copied file cannot silently resurrect a deleted Ticket.
        let duplicate_id = id.as_ref().is_some_and(|id| !ids.insert(id.clone()));
        match github::marker_from(&text) {
            Ok(Some(marker)) if !duplicate_id => recover(&mut plan, &rel_path, marker),
            Ok(None)
                if !id.as_ref().is_some_and(|id| {
                    bindings.contains_key(id) || plan.github_markers.contains_key(id)
                }) => {}
            _ => plan.conflicts.push(marker_conflict(&rel_path)),
        };
        let kind = attrs.as_ref().and_then(|a| {
            a.node_type
                .as_deref()
                .unwrap_or("ticket")
                .parse::<NodeType>()
                .ok()
        });
        if let (Some(id), Some(kind)) = (&id, kind) {
            register(&mut plan, &rel_path, id, kind);
        } else if !plan.moves.is_empty() {
            plan.conflicts.push(Conflict {
                kind: "invalid-import".into(),
                detail: format!(
                    "repair the node id and type in {rel_path} before moving directories"
                ),
            });
        }
        plan.imports.push(ImportCandidate {
            path: rel_path,
            id,
            parent_id: attrs.and_then(|attrs| attrs.parent),
        });
    }

    if plan.imports.is_empty() && plan.moves.is_empty() {
        return Ok(plan);
    }
    for node in nodes.iter().filter(|n| claimed_paths.contains(&n.path)) {
        register(&mut plan, &node.path, &node.id, node.node_type);
    }
    for import in &mut plan.imports {
        let dir = markdown::dirname(&import.path);
        let Some((_, kind)) = layout.get(&dir) else {
            continue;
        };
        match layout.get(&markdown::dirname(&dir)) {
            Some((parent, parent_kind))
                if hierarchy_allows(*parent_kind, *kind)
                    && import.parent_id.as_ref().is_none_or(|id| id == parent) =>
            {
                import.parent_id = Some(parent.clone());
            }
            // Keep supporting standalone hand-written tickets.
            None if *kind != NodeType::Subticket && import.parent_id.is_none() => {}
            _ => plan.conflicts.push(Conflict {
                kind: "ambiguous-parent".into(),
                detail: format!("missing or conflicting parent for {}", import.path),
            }),
        }
    }

    Ok(plan)
}

/// Use the same recovery journal as node/move. The reindex caller already
/// owns the home lock. Check its identity and never replay unrelated work
/// between the dry-run and this batch.
fn prepare_moves(
    conn: &Connection,
    files: &DiskFiles,
    plan: &ReindexPlan,
    dirs: &BTreeMap<String, String>,
    clock: &dyn MillisClock,
) -> Result<(Storage, PreparedMutation)> {
    if !crate::recovery::pending_commands(conn)?.is_empty() {
        return Err(drift_problem(
            "reopen the home to recover pending writes before reindexing",
        ));
    }
    let home_id =
        store::get_home_id(conn)?.ok_or_else(|| drift_problem("missing home identity"))?;
    let mut config = OpenConfig::new(files.root());
    config.recover_on_open = false;
    config.clock = std::sync::Arc::new(crate::FixedClock::at_ms(clock.now_ms()));
    let storage = Storage::open_checked(config, Some(&home_id), || Ok(()))?;
    let key = format!("reindex-{}", crate::files::entropy_token());
    let mut mutation = PreparedMutation::new(&key, "reindex", sha256_hex(&key)).recovery_only();
    for (from, to) in dirs {
        // The journal must be able to snapshot every file before moving any
        // directory. In particular, raw binary attachments cannot be replayed.
        for path in files.list_files_under(from) {
            files.read(&path)?;
        }
        mutation.push_file(FileOp::MoveDir {
            from: from.clone(),
            to: to.clone(),
        });
    }
    let mut parents = BTreeMap::new();
    for action in &plan.moves {
        mutation.push_change(DbChange::NodePatch {
            patch: NodePatch {
                id: action.node_id.clone(),
                set_path: Some(action.to.clone()),
                ..NodePatch::default()
            },
        });
        let from = markdown::dirname(&action.from);
        if !dirs.contains_key(&from) {
            continue;
        }
        if let Some(parent) = store::parent_of(conn, &action.node_id)? {
            if markdown::dirname(&parent.path) != markdown::dirname(&from) {
                return Err(drift_problem(&format!(
                    "restore the parent directory for {} before reindexing",
                    action.node_id
                )));
            }
            parents.insert(parent.id.clone(), parent);
        }
    }
    // Relative links inside a relocated tree are unchanged. Rewrite each
    // enclosing parent only once, even when several siblings were renamed.
    for parent in parents.into_values() {
        let Some(raw) = files.read_optional(&parent.path)? else {
            continue; // planned quarantine
        };
        let parsed = markdown::parse_node_file(&raw)?;
        if parsed.attrs.id.as_deref() != Some(&parent.id) {
            return Err(drift_problem(
                "restore the parent file identity before reindexing",
            ));
        }
        let children = store::children_of(conn, &parent.id)?
            .into_iter()
            .map(|child| {
                let dir = markdown::dirname(&child.path);
                let target = dirs.get(&dir).unwrap_or(&dir);
                markdown::ChildEntry {
                    id: child.id,
                    title: child.title,
                    dir_name: target.rsplit('/').next().unwrap_or_default().to_owned(),
                    node_type: child.node_type.to_string(),
                    status: child.status.to_string(),
                }
            })
            .collect::<Vec<_>>();
        let block = markdown::render_children_entries(&children);
        let body = markdown::replace_children_block(&parsed.body, &block);
        let header = &raw[..raw.len() - parsed.body.len()];
        // Child links are body-only edits. Keep the exact frontmatter bytes.
        let content = format!("{header}{body}");
        mutation.push_file(FileOp::Write {
            path: parent.path,
            before_sha: Some(sha256_hex(&raw)),
            after_sha: sha256_hex(&content),
            content,
        });
    }
    Ok((storage, mutation))
}

/// Execute exactly what the plan lists. Fails CLOSED (REINDEX_REQUIRED /
/// CONFLICT, zero writes) when reality drifted from the dry-run or when the
/// plan carries conflicts.
pub fn execute(
    conn: &mut Connection,
    files: &DiskFiles,
    plan: &ReindexPlan,
    clock: &dyn MillisClock,
) -> Result<ExecutedReindex> {
    if let Some(first) = plan.conflicts.first() {
        return Err(Problem::with_details(
            error::INVALID_INPUT,
            format!("reindex plan carries conflicts: {}", first.detail),
            |d| {
                d.insert(
                    "conflicts".into(),
                    Value::Number(plan.conflicts.len().into()),
                );
            },
        ));
    }

    // ── drift gates BEFORE any write: observed state must match the plan ──
    // This also catches new marker collisions on files outside the plan.
    if dry_run(conn, files)? != *plan {
        return Err(drift_problem("reindex input changed since dry-run"));
    }
    for action in &plan.moves {
        if files.read_optional(&action.from)?.is_none() {
            return Err(drift_problem(&format!(
                "planned move source vanished since dry-run: {}",
                action.from
            )));
        }
    }
    for quarantine in &plan.quarantines {
        if files.read_optional(&quarantine.path)?.is_some() {
            return Err(drift_problem(&format!(
                "quarantine candidate reappeared on disk since dry-run: {}",
                quarantine.path
            )));
        }
        if store::get_node(conn, &quarantine.id)?.is_none() {
            return Err(drift_problem(&format!(
                "quarantine candidate already left the active set: {}",
                quarantine.id
            )));
        }
    }
    let mut importing = BTreeSet::new();
    for import in &plan.imports {
        if files.read_optional(&import.path)?.is_none() {
            return Err(drift_problem(&format!(
                "import candidate vanished since dry-run: {}",
                import.path
            )));
        }
        // Detect duplicate ids before a successful move can be followed by
        // a failed import. An unbound missing row leaves the active set first.
        let Some(id) = &import.id else { continue };
        if !importing.insert(id)
            || (store::get_node(conn, id)?.is_some()
                && !plan.quarantines.iter().any(|q| q.id == *id))
        {
            return Err(Problem::with_details(
                error::CONFLICT,
                "import candidate duplicates an active node id",
                |d| {
                    d.insert("id".into(), id.clone().into());
                    d.insert("path".into(), import.path.clone().into());
                },
            ));
        }
    }

    let mut executed = ExecutedReindex::default();
    let home_id = store::get_home_id(conn)?;
    let dirs = renamed_dirs(plan);
    let moves = (!plan.moves.is_empty())
        .then(|| prepare_moves(conn, files, plan, &dirs, clock))
        .transpose()?;

    // Existing tickets may have acquired markers via a checkout. New files
    // are reserved below in the transaction that imports their node row.
    if !plan.github_markers.is_empty() {
        store::in_transaction(conn, |tx| {
            for (id, hash) in &plan.github_markers {
                let Some(node) = store::get_node(tx, id)? else {
                    continue;
                };
                let binding = github::marker_from(&files.read(&node.path)?)?
                    .filter(|b| b.node_id == *id && b.marker_hash() == *hash)
                    .ok_or_else(|| drift_problem("GitHub marker changed during reindex"))?;
                github::enable_in_tx(tx)?;
                github::insert(tx, &binding)?;
            }
            Ok(())
        })?;
    }

    if let Some((mut storage, mutation)) = moves {
        storage.execute(&mutation)?;
        executed.moved = plan.moves.len();
    }

    // ── quarantines: snapshot + deactivate + durable event, atomically ──
    for quarantine in &plan.quarantines {
        let snapshot_json = serde_json::to_string(quarantine).map_err(|err| {
            Problem::new(error::IO, format!("serialize quarantine snapshot: {err}"))
        })?;
        let event_payload = serde_json::json!({
            "kind": "node.quarantined",
            "nodeId": quarantine.id,
            "path": quarantine.path,
            "reason": quarantine.reason,
        });
        let tx = conn
            .transaction()
            .map_err(|err| Problem::new(error::IO, format!("reindex txn: {err}")))?;
        tx.execute(
            "INSERT INTO quarantined_nodes (node_id, snapshot_json, reason, quarantined_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(node_id) DO NOTHING",
            rusqlite::params![
                quarantine.id,
                snapshot_json,
                quarantine.reason,
                crate::clock::iso_from_ms(clock.now_ms()),
            ],
        )
        .map_err(store::sql_err("quarantine insert"))?;
        let inserted = tx.changes() > 0;
        // Deactivate the member: remove row, edges, and search mirror. The
        // snapshot above preserves the full identity — nothing is lost.
        tx.execute(
            "DELETE FROM edges WHERE parent_id = ?1 OR child_id = ?1",
            [&quarantine.id],
        )
        .map_err(store::sql_err("quarantine edges"))?;
        tx.execute("DELETE FROM nodes_search WHERE id = ?1", [&quarantine.id])
            .map_err(store::sql_err("quarantine search"))?;
        tx.execute("DELETE FROM nodes WHERE id = ?1", [&quarantine.id])
            .map_err(store::sql_err("quarantine node"))?;
        if inserted {
            if let Some(home_id) = &home_id {
                outbox::append(
                    &tx,
                    home_id,
                    "node.quarantined",
                    &event_payload,
                    &crate::clock::iso_from_ms(clock.now_ms()),
                )?;
            }
        }
        tx.commit()
            .map_err(|err| Problem::new(error::IO, format!("reindex commit: {err}")))?;
        if inserted {
            executed.quarantined.push(quarantine.id.clone());
        }
    }

    // Activate parents before descendants, even when the child file sorts
    // first. A child and its edge must become visible in one transaction.
    let mut imports: Vec<_> = plan.imports.iter().collect();
    imports.sort_by_key(|import| import.path.matches('/').count());
    for import in imports {
        let path = relocated(&import.path, &dirs).unwrap_or_else(|| import.path.clone());
        let text = files
            .read_optional(&path)?
            .ok_or_else(|| drift_problem("import file vanished mid-execute"))?;
        let parsed = markdown::parse_node_file(&text).map_err(|_| {
            Problem::with_details(
                error::INVALID_INPUT,
                "import candidate has invalid frontmatter",
                |d| {
                    d.insert("path".into(), import.path.clone().into());
                },
            )
        })?;
        let Some(id) = parsed.attrs.id else {
            return Err(Problem::with_details(
                error::INVALID_INPUT,
                "import candidate lacks a usable id",
                |d| {
                    d.insert("path".into(), import.path.clone().into());
                },
            ));
        };
        let now_iso = crate::clock::iso_from_ms(clock.now_ms());
        let node_type = parsed
            .attrs
            .node_type
            .clone()
            .unwrap_or_else(|| "ticket".to_string());
        let node_type: omt_domain::types::NodeType = node_type.parse().map_err(|_| {
            Problem::with_details(
                error::INVALID_INPUT,
                "import candidate has unknown type",
                |d| {
                    d.insert("type".into(), node_type.clone().into());
                },
            )
        })?;
        let title = match &parsed.attrs.title {
            Some(title) if !title.trim_matches(js_trim).is_empty() => title.clone(),
            _ => id.clone(),
        };
        let node = NodeRow {
            id: id.clone(),
            node_type,
            title,
            status: parsed
                .attrs
                .status
                .clone()
                .unwrap_or_else(|| "open".to_string())
                .parse()
                .unwrap_or(omt_domain::types::NodeStatus::Open),
            archived: parsed.attrs.archived == Some(true),
            priority: parsed.attrs.priority.map(|p| p as i64).unwrap_or(0),
            path,
            created_at: parsed
                .attrs
                .created_at
                .clone()
                .unwrap_or_else(|| now_iso.clone()),
            updated_at: parsed
                .attrs
                .updated_at
                .clone()
                .unwrap_or_else(|| now_iso.clone()),
        };
        let marker = github::marker_from(&text)?;
        if marker.as_ref().map(github::Binding::marker_hash).as_ref()
            != plan.github_markers.get(&id)
            || import.id.as_deref() != Some(&id)
        {
            return Err(drift_problem(
                "ticket or GitHub marker changed during reindex",
            ));
        }
        let indexed_body = markdown::strip_children_block(&parsed.body);
        store::in_transaction(conn, |tx| {
            if let Some(binding) = &marker {
                github::enable_in_tx(tx)?;
                github::insert(tx, binding)?;
            }
            store::insert_node(tx, &node, 1)?;
            if let Some(parent_id) = &import.parent_id {
                let parent = store::get_node(tx, parent_id)?
                    .ok_or_else(|| drift_problem("import parent disappeared"))?;
                if !hierarchy_allows(parent.node_type, node.node_type)
                    || markdown::dirname(&parent.path)
                        != markdown::dirname(&markdown::dirname(&node.path))
                    || parsed
                        .attrs
                        .parent
                        .as_ref()
                        .is_some_and(|id| id != parent_id)
                {
                    return Err(drift_problem("import parent changed during reindex"));
                }
                let ord = tx
                    .query_row(
                        "SELECT COALESCE(MAX(ord) + 1, 0) FROM edges WHERE parent_id = ?1",
                        [parent_id],
                        |row| row.get(0),
                    )
                    .map_err(store::sql_err("reindex child order"))?;
                store::insert_edge(tx, parent_id, &id, ord)?;
            } else if node.node_type == NodeType::Subticket || parsed.attrs.parent.is_some() {
                return Err(drift_problem("import requires a parent"));
            }
            store::index_node(tx, &id, &node.title, &indexed_body)?;
            store::reset_counters(tx, std::slice::from_ref(&id))
        })?;
        executed.imported += 1;
    }

    Ok(executed)
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ExecutedReindex {
    pub moved: usize,
    pub imported: usize,
    /// Ids actually quarantined THIS pass (excludes already-quarantined ids).
    pub quarantined: Vec<String>,
}

fn js_trim(c: char) -> bool {
    c.is_whitespace()
}

fn drift_problem(detail: &str) -> Problem {
    Problem::with_details(error::REINDEX_REQUIRED, detail, |d| {
        d.insert("requiresReindex".into(), true.into());
    })
}
