//! GitHub operator handlers. The home actor serializes bindings, revisions and
//! Run membership. Network reads and process control belong to the exec plane.
pub(super) mod work;
use super::*;
use omt_domain::github::{IssueSource, Project, Repository};
use omt_storage::github as links;
use omt_storage::PreparedMutation;
use serde::Serialize;
use std::io::{BufRead, BufReader};

fn conflict(message: impl Into<String>) -> Problem {
    conflict_rule("github", message, json!({}))
}

fn field<T: serde::de::DeserializeOwned>(params: &Value, name: &str) -> Result<T> {
    serde_json::from_value(params[name].clone())
        .map_err(|_| invalid_input(name, "invalid GitHub field"))
}

fn parse_source(params: &Value) -> Result<IssueSource> {
    let source: IssueSource = field(params, "source")?;
    source
        .validate()
        .map_err(|_| invalid_input("source", "invalid issue metadata"))?;
    Ok(source)
}

// A checkout can bring markers into an existing index. Check the file when
// choosing a member, even if no GitHub operation has ever run in this home.
pub(super) fn file_restricted(storage: &Storage, node: &NodeRow) -> Result<bool> {
    // Old reindexes could leave a Subticket without an edge. It cannot
    // establish its parent's approval state until the hierarchy is repaired.
    let parent;
    let ticket = match node.node_type {
        NodeType::Ticket => node,
        NodeType::Subticket => {
            parent = store::parent_of(storage.conn(), &node.id)?;
            match &parent {
                Some(p) if p.node_type == NodeType::Ticket => p,
                _ => return Ok(true),
            }
        }
        _ => return Ok(false),
    };
    match storage.files().read_optional(&ticket.path)? {
        Some(raw) => links::marked(&raw),
        None => Ok(node.node_type == NodeType::Subticket),
    }
}

// Run details are polled frequently, even on v4 homes. Keep checkout
// detection fresh without reading the same parent once per Subticket.
pub(super) fn run_files_restricted(storage: &Storage, run_id: &str) -> Result<bool> {
    // Group the relevant edges first. A v4 home has no child_id index, so
    // joining edges directly would scan the tree for every member. A child
    // with multiple parents is just as unresolved as one with no parent.
    let mut stmt = storage
        .conn()
        .prepare(
            "WITH members AS (
                 SELECT i.node_id, n.type, n.path FROM run_items i
                 LEFT JOIN nodes n ON n.id = i.node_id WHERE i.run_id = ?1
             ), parents AS (
                 SELECT child_id, MIN(parent_id) AS parent_id FROM edges
                 WHERE child_id IN (SELECT node_id FROM members WHERE type = 'subticket')
                 GROUP BY child_id HAVING COUNT(*) = 1
             )
             SELECT CASE WHEN type = 'ticket' THEN path END FROM members WHERE type IS NOT 'subticket'
             UNION
             SELECT p.path FROM members n
             LEFT JOIN parents e ON e.child_id = n.node_id
             LEFT JOIN nodes p ON p.id = e.parent_id AND p.type = 'ticket'
             WHERE n.type = 'subticket'",
        )
        .map_err(store_sql("run ticket paths"))?;
    let paths = stmt
        .query_map([run_id], |row| row.get::<_, Option<String>>(0))
        .map_err(store_sql("run ticket paths"))?;
    for path in paths {
        // A missing member or unresolved parent cannot establish approval.
        let Some(path) = path.map_err(store_sql("run ticket path"))? else {
            return Ok(true);
        };
        if ticket_header_marked(storage, &path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ticket_header_marked(storage: &Storage, path: &str) -> Result<bool> {
    let unreadable = |_| Problem::new(error::IO, "cannot read ticket frontmatter");
    let file = std::fs::File::open(storage.files().resolve(path)?).map_err(unreadable)?;
    let mut reader = BufReader::new(file);
    let mut header = String::new();
    loop {
        let start = header.len();
        if reader.read_line(&mut header).map_err(unreadable)? == 0 {
            break;
        }
        let line = &header[start..];
        if start == 0 {
            let opening = line.strip_prefix('\u{feff}').unwrap_or(line);
            if !matches!(opening, "---\n" | "---\r\n") {
                return Ok(false);
            }
        } else if line.starts_with("---")
            && omt_domain::markdown::split_frontmatter(&header).is_some()
        {
            break;
        }
    }
    links::marked(&header)
}

fn restricted_member(storage: &Storage, node: &NodeRow) -> Result<bool> {
    Ok(links::protected(storage.conn(), &node.id)? || file_restricted(storage, node)?)
}

pub(super) fn standard_member(storage: &Storage, node: &NodeRow) -> Result<()> {
    if restricted_member(storage, node)? {
        return Err(conflict("GitHub 工单需要单独预览并在本机确认派工"));
    }
    Ok(())
}

pub(super) fn guard_move(storage: &Storage, node: &NodeRow, destination: &NodeRow) -> Result<()> {
    if node.node_type == NodeType::Subticket
        && busy(storage.conn(), &node.id)?
        && restricted_member(storage, destination)?
    {
        return Err(conflict("子票仍有活动 Run，无法移入 GitHub 工单"));
    }
    Ok(())
}

pub(super) fn guard_standard_actions(
    storage: &Storage,
    method: &str,
    params: &Value,
) -> Result<()> {
    if matches!(
        method,
        "run/claim"
            | "run/report"
            | "run/control"
            | "run/add-members"
            | "run/nudge-record"
            | "run/interrupt"
    ) {
        let id = require_str(params, "runId")?;
        // Ordinary runs can acquire a reservation via a checkout. They
        // have no dedicated attempt to stop, so keep cancellation available.
        if work::dedicated_run(storage.conn(), id)? {
            return Err(conflict("GitHub 专用 Run 只能由获准的单票执行器更新"));
        }
        let cancel = method == "run/control" && params["action"] == "cancel";
        if !cancel && links::protected_run(storage.conn(), id)? {
            return Err(conflict("批次包含 GitHub 工单，请先取消批次再单独派工"));
        }
    }
    Ok(())
}

const PROJECTS: &str = "github.projects";

fn read_meta<T: serde::de::DeserializeOwned>(
    conn: &rusqlite::Connection,
    key: &str,
) -> Result<Option<T>> {
    store::get_meta(conn, key)?
        .map(|s| serde_json::from_str(&s).map_err(|_| conflict("unreadable GitHub record")))
        .transpose()
}
fn encode<T: Serialize>(record: &T) -> Result<String> {
    serde_json::to_string(record)
        .map_err(|_| Problem::new(error::IO, "GitHub record serialization failed"))
}
fn projects(ctx: &Ctx) -> Result<BTreeMap<String, Project>> {
    let entries: BTreeMap<String, Project> =
        read_meta(ctx.storage.conn(), PROJECTS)?.unwrap_or_default();
    let home = ctx.home_id()?;
    if entries.iter().any(|(id, p)| {
        p.home_id != home || &p.repository.repository_id != id || p.repository.validate().is_err()
    }) {
        return Err(conflict("invalid GitHub home configuration"));
    }
    Ok(entries)
}

fn project_for(
    ctx: &Ctx,
    source: &IssueSource,
    revision: &str,
    allow_disabled: bool,
) -> Result<Project> {
    let project = projects(ctx)?
        .remove(&source.repository_id)
        .ok_or_else(|| conflict("请先为此仓库选择工作区和默认 Story 或 Substory"))?;
    if project.revision != revision {
        return Err(conflict("项目映射已变化，请重新预览"));
    }
    if !allow_disabled && (!project.enabled || !project.matches(source)) {
        return Err(conflict("项目已停用或可见性变化，请重新确认项目映射"));
    }
    Ok(project)
}

fn destination(ctx: &Ctx, id: &str) -> Result<NodeRow> {
    let parent = require_node(ctx.storage.conn(), id)?;
    omt_domain::hierarchy::check_child_type(&parent, NodeType::Ticket)?;
    if parent.archived || ctx.storage.files().read_optional(&parent.path)?.is_none() {
        return Err(conflict("目标父项已归档或缺少本地文件"));
    }
    Ok(parent)
}

pub(super) fn configure(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let repository: Repository = field(params, "repository")?;
    repository
        .validate()
        .map_err(|_| invalid_input("repository", "invalid repository"))?;
    let mut all = projects(ctx)?;
    let key = repository.repository_id.clone();
    let previous = all.get(&key);
    let enabled: bool = field(params, "enabled")?;
    let parent_id = require_str(params, "parentId")?;
    let dir = require_str(params, "codeDir")?;
    let mut project = Project {
        home_id: ctx.home_id()?.to_owned(),
        repository,
        parent_id: parent_id.to_owned(),
        code_dir: dir.to_owned(),
        enabled,
        revision: crate::problem::entropy::short_id(),
    };
    if let Some(prev) = previous {
        let mut same = project.clone();
        same.revision.clone_from(&prev.revision);
        if &same == prev {
            return Ok(json!({"project":prev}));
        }
    }
    if previous.map(|p| p.revision.as_str()) != opt_str(params, "expectedRevision") {
        return Err(conflict("项目配置已变更，请重新预览"));
    }
    if enabled {
        destination(ctx, parent_id)?;
        let path = std::path::Path::new(dir);
        if !path.is_absolute()
            || !path.is_dir()
            || path.canonicalize().ok().as_deref() != Some(path)
        {
            return Err(invalid_input(
                "codeDir",
                "select an existing absolute code directory",
            ));
        }
        if all.iter().any(|(id, existing)| {
            id != &key
                && existing
                    .repository
                    .full_name
                    .eq_ignore_ascii_case(&project.repository.full_name)
        }) {
            return Err(conflict(
                "仓库名称对应的 GitHub 身份已经变化，请核对原始来源",
            ));
        }
    } else {
        // Disabling must remain possible offline, including after a directory
        // is gone. It cannot be used to change the selected path or identity.
        let prev = previous.ok_or_else(|| conflict("项目尚未启用"))?;
        project = Project {
            enabled: false,
            revision: project.revision,
            ..prev.clone()
        };
    }
    all.insert(key, project.clone());
    links::with_enabled(ctx.storage.conn(), |tx| {
        work::reset_project(ctx, &project)?;
        store::set_meta(tx, PROJECTS, &encode(&all)?)
    })?;
    Ok(json!({"project":project}))
}

fn busy(conn: &rusqlite::Connection, node_id: &str) -> Result<bool> {
    let active = [
        RunStatus::Pending,
        RunStatus::Running,
        RunStatus::Paused,
        RunStatus::Interrupted,
    ];
    if !items_for_node(conn, node_id, &active)?.is_empty() {
        return Ok(true);
    }
    for child in store::children_of(conn, node_id)? {
        if !items_for_node(conn, &child.id, &active)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

// Keep the state projection and the live checks at plan/confirm in sync.
// Reuse the node and child lookup already needed for the binding view.
fn plan_parent(ctx: &Ctx, node: &NodeRow, leaf: bool) -> Result<String> {
    if node.node_type != NodeType::Ticket
        || node.archived
        || matches!(node.status, NodeStatus::Done | NodeStatus::Skipped)
        || !leaf
    {
        return Err(conflict("只能派发未归档、未完成且没有子项的 Ticket"));
    }
    let parent = store::parent_of(ctx.storage.conn(), &node.id)?
        .ok_or_else(|| conflict("请先为工单选择父项"))?;
    destination(ctx, &parent.id)?;
    Ok(parent.id)
}

fn binding_view(
    ctx: &Ctx,
    b: &links::Binding,
    projects: &BTreeMap<String, Project>,
) -> Result<Value> {
    let conn = ctx.storage.conn();
    let file = links::verified_file(ctx.storage, b).ok();
    let verified = file.is_some();
    let mut row = json!({"homeId":ctx.home_id()?,"nodeId":b.node_id,"detached":b.detached,
        "missing":!verified,"canPlan":false});
    if let Some(text) = file.filter(|_| b.detached) {
        row["fileSha256"] = json!(omt_storage::files::sha256_hex(&text));
    }
    if let Some(source) = &b.source {
        row["source"] = json!(source);
    }
    if let Some(n) = store::get_node(conn, &b.node_id)? {
        row["revision"] = json!(store::current_revision(conn, &n.id)?);
        row["archived"] = json!(n.archived);
        let leaf = store::children_of(conn, &n.id)?.is_empty();
        let active = busy(conn, &n.id)?;
        let project = b
            .source
            .as_ref()
            .and_then(|s| projects.get(&s.repository_id));
        let can_plan = verified
            && !b.detached
            && !active
            && project.is_some_and(|p| p.enabled)
            && plan_parent(ctx, &n, leaf).is_ok();
        row["leaf"] = json!(leaf);
        row["active"] = json!(active);
        row["canPlan"] = json!(can_plan);
    }
    Ok(row)
}

pub(super) fn state(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    // Heartbeats and stop must not wait for unrelated ticket files or
    // history. Confirmation still requests the full project and binding view.
    if params.get("lookupOnly").is_some() && field::<bool>(params, "lookupOnly")? {
        let id = require_str(params, "previewId")?;
        if params.get("source").is_some() {
            return Err(invalid_input(
                "source",
                "lookupOnly requires a preview ID alone",
            ));
        }
        let mut result = json!({"homeId":ctx.home_id()?,"projects":[],"bindings":[]});
        work::add_lookup(ctx, id, &mut result)?;
        return Ok(result);
    }
    let conn = ctx.storage.conn();
    let projects = projects(ctx)?;
    let list = links::list(conn)?
        .iter()
        .map(|b| binding_view(ctx, b, &projects))
        .collect::<Result<Vec<_>>>()?;
    let mut result = json!({"homeId":ctx.home_id()?,"projects":projects.values().collect::<Vec<_>>(),"bindings":list});
    if params.get("source").is_some() {
        let source = parse_source(params)?;
        if let Some(b) = links::find(conn, &source)? {
            result["match"] = binding_view(ctx, &b, &projects)?;
        }
    }
    work::add_state(ctx, params, &mut result)?;
    Ok(result)
}

fn new_ticket(
    ctx: &Ctx,
    source: &IssueSource,
    parent_id: &str,
) -> Result<(NodeRow, PreparedMutation)> {
    destination(ctx, parent_id)?;
    let (node, mut plan) = plan_node_create(
        ctx,
        &json!({"type":"ticket","parentId":parent_id}),
        &crate::problem::entropy::short_id(),
        source.ticket_title(),
    )?;
    links::attach(ctx.storage, &mut plan, &node, source, false)?;
    Ok((node, plan))
}

fn checkout(ctx: &Ctx, node_id: &str) -> Result<NodeRow> {
    let node = require_node(ctx.storage.conn(), node_id)?;
    if node.node_type != NodeType::Ticket || node.archived {
        return Err(conflict("请选择未归档的 Ticket"));
    }
    if busy(ctx.storage.conn(), node_id)? {
        return Err(conflict("这张票或其子票仍有活动 Run，请先处理现有执行"));
    }
    Ok(node)
}

fn local_rewrite(ctx: &Ctx, node: &NodeRow, params: &Value) -> Result<(String, String)> {
    let title = require_str(params, "title")?.trim();
    let body = require_str(params, "body")?.trim();
    let text = ctx
        .storage
        .files()
        .read_optional(&node.path)?
        .ok_or_else(|| conflict("本地工单已丢失"))?;
    let parsed = omt_domain::markdown::parse_node_file(&text)?;
    let old = omt_domain::markdown::strip_children_block(&parsed.body);
    if title.is_empty()
        || body.is_empty()
        || old.trim() == body
        || title == node.title
        || body.contains(omt_domain::markdown::CHILDREN_BEGIN)
        || body.contains(omt_domain::markdown::CHILDREN_END)
    {
        return Err(conflict("请重写本地标题和任务正文并重新确认"));
    }
    let block = ctx.storage.render_children_block_for(node)?;
    Ok((
        title.to_owned(),
        omt_domain::markdown::replace_children_block(body, &block),
    ))
}

fn change_ticket(
    ctx: &mut Ctx,
    params: &Value,
    source: &IssueSource,
    action: &str,
    existing: Option<&links::Binding>,
) -> Result<(NodeRow, PreparedMutation)> {
    let id = require_str(params, "nodeId")?;
    let node = checkout(ctx, id)?;
    let expected = opt_i64(params, "expectedRevision")?
        .ok_or_else(|| invalid_input("expectedRevision", "current revision required"))?;
    let revision = store::current_revision(ctx.storage.conn(), id)?;
    if expected != revision {
        return Err(revision_mismatch(id, expected, revision));
    }
    if let Some(b) = existing {
        if b.node_id != id {
            return Err(conflict("此 Issue 已关联另一张票"));
        }
        links::verify(ctx.storage, b)?;
    }
    let prior = existing.and_then(|b| b.source.as_ref());
    let linked = existing.is_some_and(|b| !b.detached && b.source.is_some());
    let (title, body) = match action {
        "attach" if !linked => (None, None),
        "accept" if linked => (None, None),
        "unlink" if linked && prior == Some(source) => (None, None),
        "localize" if existing.is_some_and(|b| b.detached) && prior == Some(source) => {
            let (title, body) = local_rewrite(ctx, &node, params)?;
            (Some(title), Some(body))
        }
        _ => return Err(conflict("关联状态已变化，请重新预览工单")),
    };
    let parent = store::parent_of(ctx.storage.conn(), id)?;
    let mut plan = ctx.storage.plan_update(
        &crate::problem::entropy::short_id(),
        &node,
        title,
        None,
        None,
        None,
        body,
        None,
        parent.as_ref(),
        vec![],
        json!({"nodeId":id}),
    )?;
    if action == "localize" {
        let expected_file = require_str(params, "expectedFileSha256")?;
        if !omt_domain::github::dispatch::digest(expected_file) {
            return Err(invalid_input(
                "expectedFileSha256",
                "invalid ticket file digest",
            ));
        }
        links::release_detached(ctx.storage, &mut plan, &node, expected_file)?;
        if let Some(p) = &parent {
            append_children_block_rewrite(ctx.storage, &mut plan, p)?;
        }
    } else {
        links::attach(ctx.storage, &mut plan, &node, source, action == "unlink")?;
    }
    Ok((node, plan))
}

pub(super) fn link(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let source = parse_source(params)?;
    let action = require_str(params, "action")?;
    let project = project_for(
        ctx,
        &source,
        require_str(params, "projectRevision")?,
        matches!(action, "unlink" | "localize"),
    )?;
    if action != "localize"
        && ["title", "body", "expectedFileSha256"]
            .iter()
            .any(|key| params.get(key).is_some())
    {
        return Err(invalid_input(
            "action",
            "only a confirmed local rewrite may supply content",
        ));
    }
    let existing = links::find(ctx.storage.conn(), &source)?;
    let home = ctx.home_id()?.to_owned();
    let (node, mut plan) = if action == "create" {
        if params.get("nodeId").is_some() {
            return Err(invalid_input("nodeId", "select attach to link a Ticket"));
        }
        if let Some(b) = existing {
            links::verify(ctx.storage, &b)?;
            if b.detached || b.source.is_none() {
                return Err(conflict("请核对来源后明确重新关联原票"));
            }
            return Ok(json!({"homeId":home,"nodeId":b.node_id}));
        }
        new_ticket(
            ctx,
            &source,
            opt_str(params, "parentId").unwrap_or(&project.parent_id),
        )?
    } else {
        change_ticket(ctx, params, &source, action, existing.as_ref())?
    };
    work::invalidate_link(ctx, &mut plan, &source)?;
    plan.result = json!({"homeId":home,"nodeId":node.id});
    ctx.execute_node(plan)
}
