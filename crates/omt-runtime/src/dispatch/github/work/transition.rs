use super::*;

fn live(ctx: &Ctx, r: &Record) -> Result<()> {
    let a = &r.attempt;
    let p = &a.preview;
    let now = ctx.now_ms();
    if now < a.created_at_ms
        || now >= a.deadline_ms()
        || (a.state == Phase::Queued && now >= p.expires_at_ms)
    {
        return Err(conflict("派工或确认已到期"));
    }
    project_for(ctx, &p.source, &p.project_revision, false)?;
    let (node, parent) = queue::ensure_leaf(ctx, &p.source, &a.node_id)?;
    let (revision, hash) = queue::snapshot(ctx, &node)?;
    if parent != p.parent_id || revision != r.revision || hash != r.node_hash {
        return Err(conflict("工单、父项或任务版本已变化"));
    }
    let conn = ctx.storage.conn();
    let items = store::list_run_items(conn, &a.run_id)?;
    let expected = match a.state {
        Phase::Queued => RunItemState::Pending,
        Phase::Running => RunItemState::Running,
        Phase::Reported => RunItemState::AwaitingConfirmation,
        _ => return Err(conflict("派工已撤销")),
    };
    if items.len() != 1
        || items[0].node_id != a.node_id
        || items[0].state != expected
        || (a.state != Phase::Queued && items[0].executor_session_id.as_ref() != Some(&a.exec_id))
        || read_meta::<String>(conn, &run_key(&a.run_id))?.as_ref() != Some(&a.attempt_id)
        || read_meta::<String>(conn, &latest_key(&p.source))?.as_ref() != Some(&a.attempt_id)
    {
        return Err(conflict("派工与单票 Run 不一致"));
    }
    Ok(())
}

fn check_live(ctx: &Ctx, r: &Record, params: &Value, refresh: bool) -> Result<()> {
    let p = &r.attempt.preview;
    if refresh
        && (!p.source_matches(&parse_source(params)?)
            || params["base"] != p.base
            || params["policyHash"] != p.policy_hash)
    {
        return Err(conflict("Issue、基线或策略已变化，停止接纳本次结果"));
    }
    live(ctx, r)
}

fn save(ctx: &mut Ctx, r: Record) -> Result<Value> {
    let a = &r.attempt;
    let conn = ctx.storage.conn();
    let now = ctx.now_iso();
    let run = store::get_run(conn, &a.run_id)?.ok_or_else(|| error::not_found_run(&a.run_id))?;
    let item = store::get_run_item(conn, &a.run_id, &a.node_id)?
        .ok_or_else(|| error::not_found_run_item(&a.run_id, &a.node_id))?;
    if r.owner.is_none()
        && (run.status != RunStatus::Pending
            || item.state != RunItemState::Pending
            || item.executor_session_id.is_some()
            || item.attempts != 0
            || item.started_at.is_some()
            || read_meta::<String>(conn, &run_key(&a.run_id))?.as_ref() != Some(&a.attempt_id))
    {
        return Err(conflict("未认领的派工与待执行 Run 不一致"));
    }
    let mut changes = vec![metadata(&key(&a.attempt_id), &r)?];
    let mut patch = omt_storage::ItemPatch {
        run_id: a.run_id.clone(),
        node_id: a.node_id.clone(),
        ..Default::default()
    };
    let (item_state, run_status) = match a.state {
        Phase::Running => {
            patch.set_started_at_preserve = Some(now.clone());
            patch.set_executor_session_id = Some(a.exec_id.clone());
            patch.set_attempts = Some(1);
            (RunItemState::Running, RunStatus::Running)
        }
        Phase::Reported => (RunItemState::AwaitingConfirmation, RunStatus::Running),
        Phase::Verified => (RunItemState::Done, RunStatus::Completed),
        Phase::Stopped => (RunItemState::Skipped, RunStatus::Canceled),
        Phase::Failed if run.status == RunStatus::Pending => {
            (RunItemState::Blocked, RunStatus::Canceled)
        }
        Phase::Failed | Phase::VerificationFailed => {
            (RunItemState::Failed, RunStatus::CompletedWithFailures)
        }
        _ => return Err(conflict("无效的派工状态")),
    };
    if !omt_domain::types::item_transition_allowed(item.state, item_state) {
        return Err(conflict("Run 成员状态冲突"));
    }
    if a.state.terminal() {
        let mut ids = active(ctx)?;
        ids.retain(|id| id != &a.attempt_id);
        changes.push(metadata(ACTIVE, &ids)?);
        patch.set_finished_at = Some(now.clone());
        patch.set_last_error = a.reason.clone();
    }
    patch.set_state = Some(item_state.to_string());
    changes.push(DbChange::ItemPatch { patch });
    let mut events = vec![(
        "run.item_changed",
        json!({
            "kind": "run.item_changed",
            "ref": { "homeId": a.home_id, "runId": a.run_id, "nodeId": a.node_id },
            "state": item_state.to_string(),
        }),
    )];
    if run_status != run.status {
        check_run_transition(&a.run_id, run.status, run_status)?;
        changes.push(DbChange::RunPatch {
            patch: run_patch(&a.run_id, run_status, &now),
        });
        events.push(run_changed_event(&a.home_id, &a.run_id));
    }
    let mutation = ctx.storage.plan_run_mutation(
        &short_id(),
        "github_attempt",
        &[&a.attempt_id, &now],
        changes,
        events,
        json!({"attempt":a}),
    );
    ctx.execute_node(mutation)
}

fn reason(params: &Value, fallback: &str) -> String {
    // No user data, diagnostics, command lines or arbitrary worker messages.
    match opt_str(params, "reason") {
        Some(
            s @ ("policyChanged"
            | "sourceChanged"
            | "sourceUnavailable"
            | "launchFailed"
            | "deadline"
            | "stopped"
            | "proposalRejected"
            | "workerFailed"
            | "validatorFailed"
            | "interrupted"
            | "baselineChanged"
            | "workspaceUnavailable"
            | "receiptLost"),
        ) => s.into(),
        _ => fallback.into(),
    }
}

pub(in crate::dispatch) fn advance(ctx: &mut Ctx, params: &Value) -> Result<Value> {
    let id = require_str(params, "attemptId")?;
    let action = require_str(params, "action")?;
    let mut r = required_record(ctx, id)?;
    let phase = r.attempt.state;
    let unclaimed = r.owner.is_none()
        && matches!(
            phase,
            Phase::Queued | Phase::Stopping | Phase::Unknown | Phase::Stopped | Phase::Failed
        );
    if matches!(action, "stop" | "unknown") {
        if !phase.terminal() {
            // A worker cannot start until claim commits. A terminal save
            // revokes the claim and releases the pending Run together.
            // Once claimed, wait for the owner's receipt.
            let (state, reason) = match action {
                "stop" if unclaimed => (Phase::Stopped, "stopped"),
                "stop" => (Phase::Stopping, "stopped"),
                _ => (Phase::Unknown, "receiptLost"),
            };
            // A repeated status poll is not a new transition. Preserve the
            // original revocation reason and timestamp without another write.
            if phase == state {
                return Ok(json!({"attempt":r.attempt}));
            }
            r.attempt.state = state;
            r.attempt.reason = Some(reason.into());
            r.attempt.updated_at_ms = ctx.now_ms();
            if state.terminal() {
                return save(ctx, r);
            }
            store::set_meta(ctx.storage.conn(), &key(id), &encode(&r)?)?;
        }
        return Ok(json!({"attempt":r.attempt}));
    }
    let proof = opt_str(params, "proof").unwrap_or_default();
    // Registration belongs to the approving local operator. Only the CLI
    // shim can send worker reports after spending the proof on claim.
    let authorized = if action == "failed" && opt_str(params, "reason") == Some("launchFailed") {
        unclaimed && ctx.auth.principal_id == r.attempt.approved_by
    } else {
        !phase.terminal()
            && ctx.auth.kind == auth::ClientKind::Cli
            && r.owner.as_ref().is_none_or(|s| s == &ctx.auth.principal_id)
    };
    if !authorized || !digest(proof) || sha256_hex(proof) != r.claim_hash {
        return Err(conflict("派工已结束或当前进程未获授权"));
    }
    if phase.terminal() {
        // Stop won the race, or the registration failure was already saved.
        // A matching receipt can acknowledge that result but never change it.
        return Ok(json!({"attempt":r.attempt}));
    }
    if matches!(phase, Phase::Stopping | Phase::Unknown) && !matches!(action, "stopped" | "failed")
    {
        if action == "check" {
            return Ok(json!({"attempt":r.attempt}));
        }
        return Err(conflict("等待核对停止状态，旧结果不再接纳"));
    }
    if matches!(action, "check" | "claim" | "report" | "verify") {
        if let Err(e) = check_live(ctx, &r, params, action != "check") {
            stop_record(ctx, r, "authorizationChanged")?;
            return Err(e);
        }
    }
    let a = &mut r.attempt;
    a.updated_at_ms = ctx.now_ms();
    match action {
        "check" => return Ok(json!({"attempt":a})),
        "claim" if phase == Phase::Queued && r.owner.is_none() => {
            r.owner = Some(ctx.auth.principal_id.clone());
            a.state = Phase::Running;
        }
        "report" if phase == Phase::Running => {
            let hash = require_str(params, "candidateHash")?;
            if !digest(hash) {
                return Err(invalid_input("candidateHash", "invalid patch digest"));
            }
            a.candidate_hash = Some(hash.into());
            a.state = Phase::Reported;
        }
        "verify" if phase == Phase::Reported => {
            let evidence: Evidence = field(params, "evidence")?;
            if !a.accepts(&evidence) {
                return Err(conflict("验收证据与本次候选不一致"));
            }
            a.state = if evidence.exit_code == 0 {
                Phase::Verified
            } else {
                a.reason = Some("checkFailed".into());
                Phase::VerificationFailed
            };
            a.evidence = Some(evidence);
        }
        "stopped" | "failed" => {
            if action == "stopped" || matches!(phase, Phase::Stopping | Phase::Unknown) {
                a.state = Phase::Stopped;
                if a.reason.is_none() {
                    a.reason = Some(reason(params, "stopped"));
                }
            } else {
                a.state = Phase::Failed;
                a.reason = Some(reason(params, "workerFailed"));
            }
        }
        _ => return Err(conflict("此状态不支持所请求的派工操作")),
    }
    save(ctx, r)
}
