//! One-shot approvals for one leaf and one private Run. The home actor
//! serializes this ledger with its node/Run journal. Approval previews expire
//! across restarts, while a consumed ID always resolves to its durable Attempt.
use super::*;
use crate::problem::entropy::short_id;
use omt_domain::github::dispatch::{
    digest, valid_attempt_id, validate_base, Attempt, Entry, Evidence, Inbox, Phase, Preview,
    TicketSpec,
};
use omt_domain::types::{RunConfigValue, RunRow};
use omt_storage::files::sha256_hex;
use serde::Deserialize;

const PREVIEWS: &str = "github.previews";
const ACTIVE: &str = "github.active";
const ATTEMPT: &str = "github.attempt.";
const PREVIEW_TTL_MS: i64 = 600_000;

#[derive(Default, Serialize, Deserialize)]
struct Pending {
    generation: String,
    items: Vec<Preview>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    attempt: Attempt,
    // A digest of a single-use secret passed to the shim over a pipe.
    // The secret never enters argv, a renderer, a log or a journal record.
    claim_hash: String,
    owner: Option<String>,
    revision: i64,
    node_hash: String,
}

impl Record {
    // Older clients could bypass the operator's spec checks. Keep the original
    // identity for history and stop, but never authorize a substituted task.
    fn checked(mut self) -> Self {
        let a = &mut self.attempt;
        if a.preview.spec.validate().is_err() {
            a.preview.spec.goal = "原派工内容已隐藏".into();
            a.preview.spec.paths = vec!["[hidden]".into()];
            a.preview.spec.check = "[hidden]".into();
            if let Some(evidence) = &mut a.evidence {
                evidence.check.clone_from(&a.preview.spec.check);
            }
            a.preview.spec.model = None;
            if matches!(a.state, Phase::Queued | Phase::Running | Phase::Reported) {
                a.state = Phase::Stopping;
                a.reason = Some("authorizationChanged".into());
            }
        }
        self
    }
}

fn metadata<T: Serialize>(key: &str, data: &T) -> Result<DbChange> {
    Ok(DbChange::MetaSet {
        key: key.to_owned(),
        value: encode(data)?,
    })
}

fn pending(ctx: &Ctx) -> Result<Pending> {
    static GENERATION: OnceLock<String> = OnceLock::new();
    let now = ctx.now_ms();
    let generation = GENERATION.get_or_init(short_id);
    let mut book = read_meta::<Pending>(ctx.storage.conn(), PREVIEWS)?.unwrap_or_default();
    // A preview from an older daemon must not be served, confirmed, or copied
    // back to metadata with an unsafe spec. Remove it on first access.
    let count = book.items.len();
    book.items.retain(|p| p.spec.validate().is_ok());
    let unsafe_removed = book.items.len() != count;
    if book.generation != *generation {
        book.generation = generation.clone();
        book.items.clear();
    }
    book.items
        .retain(|p| p.expires_at_ms > now && p.expires_at_ms <= now + PREVIEW_TTL_MS);
    if unsafe_removed {
        store::set_meta(ctx.storage.conn(), PREVIEWS, &encode(&book)?)?;
    }
    Ok(book)
}

pub(in crate::dispatch) fn discard(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let id = require_str(params, "previewId")?;
    valid_id(id)?;
    let mut book = pending(ctx)?;
    let count = book.items.len();
    book.items.retain(|p| p.preview_id != id);
    let discarded = book.items.len() < count;
    if discarded {
        store::set_meta(ctx.storage.conn(), PREVIEWS, &encode(&book)?)?;
    }
    Ok(json!({"discarded":discarded}))
}

fn active(ctx: &Ctx) -> Result<Vec<String>> {
    Ok(read_meta(ctx.storage.conn(), ACTIVE)?.unwrap_or_default())
}

fn key(id: &str) -> String {
    format!("{ATTEMPT}{id}")
}
fn latest_key(source: &IssueSource) -> String {
    format!("github.latest.{}", source.issue_id)
}
fn inbox_key(repository_id: &str) -> String {
    format!("github.inbox.{repository_id}")
}
fn run_key(id: &str) -> String {
    format!("github.run.{id}")
}
fn valid_id(id: &str) -> Result<()> {
    if !valid_attempt_id(id) {
        Err(invalid_input("id", "invalid GitHub preview or attempt id"))
    } else {
        Ok(())
    }
}

fn record(ctx: &Ctx, id: &str) -> Result<Option<Record>> {
    valid_id(id)?;
    let r = read_meta::<Record>(ctx.storage.conn(), &key(id))?;
    if let Some(row) = &r {
        let a = &row.attempt;
        if a.attempt_id != id
            || a.preview.preview_id != id
            || a.home_id != ctx.home_id()?
            || a.home_id != a.preview.home_id
        {
            return Err(conflict("派工记录与工作区不匹配"));
        }
    }
    Ok(r.map(Record::checked))
}

fn required_record(ctx: &Ctx, id: &str) -> Result<Record> {
    record(ctx, id)?.ok_or_else(|| conflict("找不到本次派工记录"))
}

pub(in crate::dispatch) fn dedicated_run(conn: &rusqlite::Connection, id: &str) -> Result<bool> {
    Ok(links::enabled(conn)? && store::get_meta(conn, &run_key(id))?.is_some())
}

pub(super) fn add_inboxes(
    ctx: &Ctx,
    projects: &BTreeMap<String, Project>,
    number: Option<u64>,
    result: &mut Value,
) -> Result<()> {
    let conn = ctx.storage.conn();
    let mut inboxes = vec![];
    for id in projects.keys() {
        if let Some(mut inbox) = read_meta::<Inbox>(conn, &inbox_key(id))? {
            if let Some(number) = number {
                inbox.sources.retain(|s| s.number == number);
            }
            inboxes.push(inbox);
        }
    }
    result["inboxes"] = json!(inboxes);
    Ok(())
}

pub(super) fn add_state(ctx: &Ctx, params: &Value, result: &mut Value) -> Result<()> {
    let conn = ctx.storage.conn();
    let mut stmt = conn
        .prepare("SELECT value FROM meta WHERE key GLOB 'github.attempt.*' ORDER BY rowid DESC LIMIT 100")
        .map_err(store_sql("github history"))?;
    let mut attempts = vec![];
    let mut seen = BTreeSet::new();
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(store_sql("github history query"))?;
    for row in rows {
        let data = row.map_err(store_sql("github history read"))?;
        let item: Record = serde_json::from_str(&data).map_err(|_| conflict("无法读取派工历史"))?;
        if seen.insert(item.attempt.attempt_id.clone()) {
            attempts.push(item.checked().attempt);
        }
    }
    // Updating a lost receipt does not change its rowid. Keep older unresolved
    // attempts reachable for status and stop, even before a shim has claimed them.
    for id in active(ctx)?.into_iter().rev() {
        if seen.insert(id.clone()) {
            let attempt = required_record(ctx, &id)?.attempt;
            if !attempt.state.terminal() {
                attempts.push(attempt);
            }
        }
    }
    result["attempts"] = json!(attempts);
    if let Some(id) = opt_str(params, "previewId") {
        add_lookup(ctx, id, result)?;
    }
    Ok(())
}

pub(super) fn add_lookup(ctx: &Ctx, id: &str, result: &mut Value) -> Result<()> {
    if let Some(r) = record(ctx, id)? {
        result["attempt"] = json!(r.attempt);
    } else if let Some(p) = pending(ctx)?.items.iter().find(|p| p.preview_id == id) {
        result["preview"] = json!(p);
    }
    Ok(())
}

// Manual reads only. A missing or failed page may revoke work, but cannot
// replace the last complete inbox or advance its success timestamp.
fn stop_record(ctx: &Ctx, mut r: Record, reason: &str) -> Result<()> {
    if !r.attempt.state.terminal() {
        r.attempt.state = Phase::Stopping;
        r.attempt.reason = Some(reason.to_owned());
        r.attempt.updated_at_ms = ctx.now_ms();
        store::set_meta(
            ctx.storage.conn(),
            &key(&r.attempt.attempt_id),
            &encode(&r)?,
        )?;
    }
    Ok(())
}

fn revoke(ctx: &Ctx, stale: impl Fn(&Preview) -> bool, reason: &str) -> Result<()> {
    let conn = ctx.storage.conn();
    let mut book = pending(ctx)?;
    book.items.retain(|p| !stale(p));
    store::set_meta(conn, PREVIEWS, &encode(&book)?)?;
    for id in active(ctx)? {
        let r = required_record(ctx, &id)?;
        if stale(&r.attempt.preview) {
            stop_record(ctx, r, reason)?;
        }
    }
    Ok(())
}

pub(super) fn reset_project(ctx: &Ctx, project: &Project) -> Result<()> {
    let id = &project.repository.repository_id;
    revoke(ctx, |p| &p.source.repository_id == id, "projectChanged")?;
    let conn = ctx.storage.conn();
    if store::get_meta(conn, &inbox_key(id))?.is_some() {
        store::set_meta(conn, &inbox_key(id), &encode(&empty_inbox(ctx, id)?)?)?;
    }
    Ok(())
}

pub(super) fn invalidate_link(
    ctx: &Ctx,
    plan: &mut PreparedMutation,
    source: &IssueSource,
) -> Result<()> {
    let mut pending = pending(ctx)?;
    pending.items.retain(|p| !p.source.same_identity(source));
    plan.push_change(metadata(PREVIEWS, &pending)?);
    Ok(())
}
fn empty_inbox(ctx: &Ctx, id: &str) -> Result<Inbox> {
    Ok(Inbox {
        home_id: ctx.home_id()?.to_owned(),
        repository_id: id.to_owned(),
        sources: Vec::new(),
        available: false,
        last_success_ms: None,
        retry_at_ms: None,
    })
}

pub(in crate::dispatch) fn sync(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let id = require_str(params, "repositoryId")?;
    let project = projects(ctx)?
        .remove(id)
        .filter(|p| p.enabled && p.revision == params["projectRevision"])
        .ok_or_else(|| conflict("项目已停用或配置已变化，请重新读取"))?;
    let mode = require_str(params, "mode")?;
    let key = inbox_key(id);
    let conn = ctx.storage.conn();
    let mut inbox = read_meta::<Inbox>(conn, &key)?.unwrap_or(empty_inbox(ctx, id)?);
    let mut by_id = BTreeMap::new();
    let mut by_number = BTreeMap::new();
    if mode != "unavailable" {
        let rows: Vec<IssueSource> = field(params, "sources")?;
        if rows.len() > 10_000 || (mode == "observe" && rows.is_empty()) {
            return Err(invalid_input("sources", "invalid observation size"));
        }
        for row in rows {
            if row.validate().is_err() || !project.matches(&row) {
                return Err(conflict("来源与项目身份不一致，已暂停刷新"));
            }
            if by_number
                .insert(row.number, row.issue_id.clone())
                .is_some_and(|prior| prior != row.issue_id)
                || by_id
                    .insert(row.issue_id.clone(), row.clone())
                    .is_some_and(|old| old != row)
            {
                return Err(conflict(
                    "同一批结果中的 Issue 身份或版本不一致，请重新读取",
                ));
            }
        }
    }
    let now = ctx.now_ms();
    match mode {
        "complete" => {
            // This fetch may have started before another client or the shim
            // observed a rate limit. Only a post-deadline read may resume.
            if inbox.retry_at_ms.is_some_and(|until| until > now) {
                return Err(conflict("GitHub 仍在限流，请在重试时间后刷新"));
            }
            inbox.available = true;
            inbox.last_success_ms = Some(now);
            inbox.retry_at_ms = None;
            inbox.sources = by_id
                .values()
                .filter(|s| s.open && s.ready)
                .cloned()
                .collect();
        }
        "observe" => {
            inbox.sources.retain_mut(|item| {
                if let Some(source) = by_id.get(&item.issue_id) {
                    *item = source.clone();
                } else if by_number.contains_key(&item.number) {
                    return false;
                }
                item.open && item.ready
            });
        }
        "unavailable" => {
            inbox.available = false;
            let backoff = opt_i64(params, "retryAtMs")?.filter(|delay| *delay > now);
            inbox.retry_at_ms = inbox.retry_at_ms.filter(|d| *d > now).max(backoff);
        }
        _ => return Err(invalid_input("mode", "invalid observation mode")),
    }
    store::in_transaction(conn, |tx| {
        // A ticket linked during pagination may be absent from the filtered
        // listing. Require the reader to have checked every current link
        // before treating omissions as revocations.
        if mode == "complete"
            && links::list(tx)?
                .into_iter()
                .filter(|b| !b.detached)
                .filter_map(|b| b.source)
                .any(|s| s.repository_id == id && by_number.get(&s.number) != Some(&s.issue_id))
        {
            return Err(conflict("收件箱缺少已关联工单的来源，请重新刷新"));
        }
        revoke(
            ctx,
            |p| {
                if p.source.repository_id != id {
                    return false;
                }
                match by_id.get(&p.source.issue_id) {
                    Some(current) => !p.source_matches(current),
                    None => mode != "observe" || by_number.contains_key(&p.source.number),
                }
            },
            if mode == "unavailable" {
                "sourceUnavailable"
            } else {
                "sourceChanged"
            },
        )?;
        store::set_meta(tx, &key, &encode(&inbox)?)
    })?;
    Ok(json!({"inbox":inbox}))
}

mod queue;
mod transition;
pub(in crate::dispatch) use queue::{confirm, plan};
pub(in crate::dispatch) use transition::advance;
