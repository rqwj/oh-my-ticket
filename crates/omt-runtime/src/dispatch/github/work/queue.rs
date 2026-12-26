use super::*;

// Compare the exact local task, including manual Markdown edits. The only
// write-time change is the opaque marker added by the journal. It is checked
// on the same bytes by links::verified_file, including after a checkout or recovery.
pub(super) fn fingerprint(node: &NodeRow, text: &str) -> Result<String> {
    let file = omt_domain::markdown::parse_node_file(text)?;
    let attrs = file.attrs;
    if attrs.id.as_deref() != Some(&node.id)
        || attrs.title.as_deref() != Some(&node.title)
        || attrs.node_type.as_deref() != Some(&node.node_type.to_string())
        || attrs.status.as_deref() != Some(&node.status.to_string())
        || attrs.archived.unwrap_or_default() != node.archived
    {
        return Err(rejected(
            "ticket-index-mismatch",
            "工单文件和索引不一致，请先核对",
        ));
    }
    Ok(sha256_hex(&encode(&(node, &file.body, attrs.parent))?))
}

pub(super) struct Target {
    node: NodeRow,
    pub(super) parent_id: String,
    pub(super) revision: i64,
    pub(super) hash: String,
}

fn snapshot(ctx: &Ctx, node: NodeRow, parent_id: String, text: &str) -> Result<Target> {
    Ok(Target {
        revision: store::current_revision(ctx.storage.conn(), &node.id)?,
        hash: fingerprint(&node, text)?,
        node,
        parent_id,
    })
}

pub(super) fn ensure_leaf(ctx: &Ctx, source: &IssueSource, node_id: &str) -> Result<Target> {
    let binding = links::find(ctx.storage.conn(), source)?
        .filter(|b| b.node_id == node_id)
        .ok_or_else(|| conflict("请先确认 Issue 与此票的关联"))?;
    // A live attempt already owns the dedicated Run.
    linked_target(ctx, &binding, false)
}

fn linked_target(ctx: &Ctx, binding: &links::Binding, require_idle: bool) -> Result<Target> {
    if binding.detached || binding.source.is_none() {
        return Err(conflict("请先确认 Issue 与此票的关联"));
    }
    let text = links::verified_file(ctx.storage, binding)?;
    let node = require_node(ctx.storage.conn(), &binding.node_id)?;
    let usage = ticket_usage(ctx.storage.conn(), &node)?;
    if require_idle && usage.active {
        return Err(rejected("ticket-busy", "关联工单仍被其他 Run 占用"));
    }
    let parent_id = plan_parent(ctx, &node, usage.leaf, &mut BTreeSet::new())?;
    snapshot(ctx, node, parent_id, &text)
}

fn target(
    ctx: &Ctx,
    p: &Project,
    source: &IssueSource,
    entry: Entry,
    requested: Option<&str>,
) -> Result<Target> {
    if !source.open {
        return Err(rejected("issue-closed", "Issue 已关闭"));
    }
    let conn = ctx.storage.conn();
    if entry == Entry::Inbox {
        // An individual Issue read can create an empty inbox before the
        // operator has ever requested a full refresh.
        let inbox = read_meta::<Inbox>(conn, &inbox_key(&source.repository_id))?
            .filter(|i| i.available)
            .ok_or_else(|| rejected("inbox-required", "请先刷新收件箱"))?;
        if !source.ready
            || !inbox
                .sources
                .iter()
                .any(|i| i.number == source.number && source.same_revision(i, true))
        {
            return Err(rejected(
                "inbox-candidate-missing",
                "收件箱缺少此版本的开放候选，请刷新并核对 omt:ready",
            ));
        }
    } else if requested.is_none() {
        return Err(invalid_input(
            "nodeId",
            "ticket entry requires the linked ticket",
        ));
    }
    if let Some(binding) = links::find(conn, source)? {
        if requested.is_some_and(|id| id != binding.node_id) {
            return Err(conflict("关联工单已变化"));
        }
        return linked_target(ctx, &binding, true);
    }
    if requested.is_some() || entry != Entry::Inbox {
        return Err(conflict("此来源尚未关联，请重新确认"));
    }
    let node = destination(ctx, &p.parent_id)?;
    let text = ctx
        .storage
        .files()
        .read_optional(&node.path)?
        .ok_or_else(|| conflict("工单文件缺失"))?;
    snapshot(ctx, node, p.parent_id.clone(), &text)
}

pub(in crate::dispatch) fn plan(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let source = parse_source(params)?;
    let p = project_for(ctx, &source, require_str(params, "projectRevision")?, false)?;
    let spec: TicketSpec = field(params, "spec")?;
    spec.validate().map_err(|e| invalid_input("spec", e))?;
    let base = require_str(params, "base")?;
    let policy_hash = require_str(params, "policyHash")?;
    if !validate_base(base) || !digest(policy_hash) {
        return Err(invalid_input("base", "invalid baseline or policy"));
    }
    let entry: Entry = field(params, "entry")?;
    let Target {
        node,
        parent_id,
        revision,
        hash: target_hash,
    } = target(ctx, &p, &source, entry, opt_str(params, "nodeId"))?;
    let previous_attempt_id: Option<String> = read_meta(ctx.storage.conn(), &latest_key(&source))?;
    if let Some(id) = &previous_attempt_id {
        if !required_record(ctx, id)?.attempt.state.terminal() {
            return Err(rejected("attempt-pending", "上次派工状态尚未核实"));
        }
    }
    let preview = Preview {
        home_id: ctx.home_id()?.to_string(),
        preview_id: short_id(),
        source,
        project_revision: p.revision,
        spec,
        entry,
        base: base.into(),
        policy_hash: policy_hash.into(),
        target_id: node.id,
        parent_id,
        revision,
        target_hash,
        expires_at_ms: ctx.now_ms() + PREVIEW_TTL_MS,
        previous_attempt_id,
    };
    let mut book = pending(ctx)?;
    if book.items.len() >= 128 {
        return Err(rejected(
            "preview-limit",
            "待确认预览过多，请取消旧预览或等待其失效",
        ));
    }
    book.items.push(preview.clone());
    store::set_meta(ctx.storage.conn(), PREVIEWS, &encode(&book)?)?;
    Ok(json!({"preview":preview}))
}

fn check_preview(ctx: &Ctx, preview: &Preview, params: &Value) -> Result<Option<NodeRow>> {
    let current = parse_source(params)?;
    if !preview.source_matches(&current)
        || params["base"] != preview.base
        || params["policyHash"] != preview.policy_hash
    {
        return Err(rejected(
            "approval-changed",
            "Issue、基线或派工策略已变化，请重新预览",
        ));
    }
    let p = project_for(ctx, &current, &preview.project_revision, false)?;
    let request = (preview.entry == Entry::Ticket).then_some(preview.target_id.as_str());
    let Target {
        node,
        parent_id: parent,
        revision,
        hash,
    } = target(ctx, &p, &current, preview.entry, request)?;
    if preview.target_id != node.id
        || preview.parent_id != parent
        || preview.revision != revision
        || preview.target_hash != hash
    {
        return Err(rejected(
            "target-changed",
            "工单版本或目标已变化，请重新预览",
        ));
    }
    Ok((node.node_type == NodeType::Ticket).then_some(node))
}

fn replay(r: Record) -> Value {
    json!({"created":false,"attempt":r.attempt})
}

pub(in crate::dispatch) fn confirm(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let id = require_str(params, "previewId")?;
    if let Some(consumed) = record(ctx, id)? {
        return Ok(replay(consumed));
    }
    let claim_hash = require_str(params, "claimHash")?;
    if !digest(claim_hash) {
        return Err(invalid_input("claimHash", "invalid launch proof"));
    }
    let mut book = pending(ctx)?;
    let index = book
        .items
        .iter()
        .position(|p| p.preview_id == id)
        .ok_or_else(|| rejected("preview-expired", "预览已失效，请重新核对后确认"))?;
    let preview = book.items.remove(index);
    let conn = ctx.storage.conn();
    let latest = latest_key(&preview.source);
    let previous: Option<String> = read_meta(conn, &latest)?;
    // Siblings race for the same predecessor. A later retry has a different
    // predecessor and cannot be the result of this confirmation.
    if previous != preview.previous_attempt_id {
        if let Some(other) = previous {
            let winner = required_record(ctx, &other)?;
            let approved = &winner.attempt.preview;
            if approved.previous_attempt_id == preview.previous_attempt_id
                && approved.source.same_identity(&preview.source)
            {
                return Ok(replay(winner));
            }
        }
        store::set_meta(conn, PREVIEWS, &encode(&book)?)?;
        return Err(conflict("派工历史已变化，预览已失效"));
    }
    let existing = match check_preview(ctx, &preview, params) {
        Ok(node) => node,
        Err(error) => {
            store::set_meta(conn, PREVIEWS, &encode(&book)?)?;
            return Err(error);
        }
    };
    let (node, revision, node_hash, ticket) = if let Some(node) = existing {
        (node, preview.revision, preview.target_hash.clone(), None)
    } else {
        let (node, m) = new_ticket(ctx, &preview.source, &preview.parent_id)?;
        let content = m
            .files
            .iter()
            .find_map(|op| match op {
                FileOp::Write { path, content, .. } if *path == node.path => Some(content),
                _ => None,
            })
            .ok_or_else(|| conflict("工单计划缺少正文"))?;
        let hash = fingerprint(&node, content)?;
        (node, 1, hash, Some(m))
    };
    let now = ctx.now_ms();
    let run = RunRow {
        id: format!("RUN-{:04}", store::counter_value_of(conn, "RUN")? + 1),
        title: Some("GitHub · L1".into()),
        status: RunStatus::Pending,
        config: RunConfigValue {
            auto_continue: false,
            ..Default::default()
        },
        created_at: ctx.now_iso(),
        finished_at: None,
    };
    let item = RunItemRow::new(&run.id, &node.id, 0, RunItemState::Pending);
    let mut m = ctx
        .storage
        .plan_run_create(&short_id(), &run, &[item], ctx.home_id()?)?;
    if let Some(ticket) = ticket {
        m.files = ticket.files;
        m.changes.extend(ticket.changes);
        m.events.extend(ticket.events);
    }
    let a = Attempt {
        home_id: ctx.home_id()?.to_string(),
        attempt_id: id.into(),
        preview,
        node_id: node.id,
        run_id: run.id,
        exec_id: format!("exec-gh-{id}"),
        agent_id: format!("agent-exec-gh-{id}"),
        approved_by: ctx.auth.principal_id.clone(),
        state: Phase::Queued,
        created_at_ms: now,
        updated_at_ms: now,
        reason: None,
        candidate_hash: None,
        evidence: None,
    };
    let mut active = active(ctx)?;
    active.push(id.into());
    m.op_kind = "github_dispatch".into();
    m.result = json!({"created":true,"attempt":a});
    let run_key = run_key(&a.run_id);
    let record = Record {
        attempt: a,
        claim_hash: claim_hash.to_string(),
        owner: None,
        revision,
        node_hash,
    };
    m.changes.extend([
        metadata(&key(id), &record)?,
        metadata(&latest, &id)?,
        metadata(ACTIVE, &active)?,
        metadata(&run_key, &id)?,
        metadata(PREVIEWS, &book)?,
    ]);
    ctx.execute_node(m)
}
