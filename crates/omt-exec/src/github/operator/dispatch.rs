//! Local confirmations only. Resolve inputs from a fresh daemon snapshot and
//! never retry process creation after a lost reply.
use super::*;
use crate::{
    control,
    github::{candidate, managed},
    layout,
};
use omt_domain::github::dispatch::{Attempt, Entry, Preview, TicketSpec};
use omt_harness::atomic_json::lock_exclusive;
use std::path::Path;
use std::time::Duration;

pub(super) fn spec(args: &Value) -> Result<TicketSpec> {
    let spec: TicketSpec = serde_json::from_value(args["spec"].clone())
        .map_err(|_| invalid("派工范围需要 goal、paths、check、maxDurationSec，可选 model"))?;
    spec.validate().map_err(invalid)?;
    if !managed::safe_spec(&spec) {
        return Err(invalid("请从派工范围移除敏感值"));
    }
    Ok(spec)
}

impl Session {
    fn scope(
        &self,
        ctx: &local::Ctx,
        project: &Project,
        spec: &TicketSpec,
    ) -> Result<(String, managed::Rules)> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(denied) = local::workspace_scope_denial(&self.kind, &self.path, home.as_deref())
        {
            return Err(denied.into_problem());
        }
        let repo = Path::new(&project.code_dir);
        if !project.enabled || !managed::workspace_matches(&self.path, repo) {
            return Err(conflict(
                "派工需要以配置的 Git 仓库根目录下的 .omt 为工单工作区",
            ));
        }
        let rules = managed::rules(&ctx.runtime_dir, repo, spec)?;
        let base = candidate::baseline(repo, spec).map_err(|s| conflict(&s))?;
        Ok((base, rules))
    }
    pub(super) fn plan(&mut self, ctx: &local::Ctx, args: &Value, state: &Value) -> Result<Value> {
        let spec = spec(args)?;
        let issue = fetch_issue(self, args, state)?;
        let project = by_id(state, &issue.source.repository_id)?;
        let (base, rules) = self.scope(ctx, &project, &spec)?;
        let mut p = json!({"entry":Entry::Inbox,"source":issue.source,"spec":spec,
            "base":base,"policyHash":rules.hash,"projectRevision":project.revision});
        if let Some(node) = args.get("nodeId") {
            p["entry"] = json!(Entry::Ticket);
            p["nodeId"] = node.clone();
        }
        let mut result = self.rpc("github/plan", p)?;
        result["project"] = json!(project);
        result["issue"] = json!(issue);
        result["warning"]=json!("确认后会把本地目标和选中文件内容发送给 Pi。只生成本地补丁，基线脚本独立验收，不改原仓库、不写 GitHub。");
        Ok(result)
    }
    pub(super) fn run(&mut self, ctx: &local::Ctx, args: &Value, state: &Value) -> Result<Value> {
        let id = required(args, "previewId")?;
        if state["attempt"].is_object() {
            return Ok(json!({"attempt":state["attempt"],"created":false}));
        }
        let preview: Preview = serde_json::from_value(state["preview"].clone())
            .map_err(|_| conflict("预览已失效，请重新核对后确认"))?;
        let project = by_id(state, &preview.source.repository_id)?;
        let issue = self.read_issue(state, &project, &project.repository, preview.source.number)?;
        let (base, rules) = self.scope(ctx, &project, &preview.spec).inspect_err(|_| {
            let _ = self.rpc("github/discard", json!({"previewId":id}));
        })?;
        if !preview.source_matches(&issue.source) || project.revision != preview.project_revision {
            let _ = self.rpc("github/discard", json!({"previewId":id}));
            return Err(conflict("来源或项目已变化，请重新预览"));
        }

        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| conflict("无法创建派工凭据"))?;
        let proof = bytes.iter().map(|v| format!("{v:02x}")).collect::<String>();
        let hash = format!("{:x}", Sha256::digest(proof.as_bytes()));
        // Keep network reads outside the shared capacity lock. It protects
        // admission + registration, and is released before the worker runs.
        let rt = &ctx.runtime_dir;
        let _lock = lock_exclusive(&layout::launch_lock_file(rt), Duration::from_secs(5))
            .map_err(|_| conflict("派工锁忙，请核对原派工状态"))?;
        if control::try_active_exec_count(rt).map_err(|_| conflict("无法核对本机执行数量"))?
            >= rules.capacity
        {
            let current = self.rpc("github/state", json!({"previewId":id}))?;
            if current["attempt"].is_object() {
                return Ok(json!({"attempt":current["attempt"],"created":false}));
            }
            return Err(conflict("已达到派工并发上限"));
        }
        let result = self.rpc(
            "github/confirm",
            json!({"previewId":id,"claimHash":hash,
            "source":issue.source,"base":base,"policyHash":rules.hash}),
        )?;
        if result["created"] != true {
            return Ok(result);
        }
        let a: Attempt = serde_json::from_value(result["attempt"].clone())
            .map_err(|_| conflict("回执异常，请根据预览编号查询，勿重复派工"))?;
        if a.attempt_id != id
            || a.preview != preview
            || !managed::matches_attempt(&a, &self.home_id)
        {
            return Err(conflict("派工回执不匹配，请按编号核对状态"));
        }
        if managed::start(ctx, &self.path, &a, &proof, self.origin).is_err() {
            let outcome = self.rpc(
                "github/attempt",
                json!({"attemptId":id,"action":"failed","reason":"launchFailed","proof":proof}),
            )?;
            return Ok(json!({"created":true,"attempt":outcome["attempt"]}));
        }
        Ok(result)
    }
    pub(super) fn status(&mut self, ctx: &local::Ctx, state: &Value, stop: bool) -> Result<Value> {
        if state["preview"].is_object() && !stop {
            return Ok(json!({"preview":state["preview"]}));
        }
        let a: Attempt = serde_json::from_value(state["attempt"].clone())
            .map_err(|_| conflict("没有此派工，或预览已失效"))?;
        if !managed::matches_attempt(&a, &self.home_id) {
            return Err(conflict("派工身份不匹配"));
        }
        let rt = &ctx.runtime_dir;
        let mut result = json!({"attempt":a});
        if !a.state.terminal() {
            if stop {
                result = self.rpc(
                    "github/attempt",
                    json!({"attemptId":a.attempt_id,"action":"stop"}),
                )?;
                // The ledger invalidates acceptance first. A missing or lost
                // signal is never sufficient evidence of actual termination.
                if managed::same_execution(rt, &a) {
                    let _ = control::stop_exec(rt, &a.exec_id);
                }
            }
            if observe::now_ms().saturating_sub(a.created_at_ms) > 10_000
                && !managed::supervised(rt, &a)
            {
                result = self.rpc(
                    "github/attempt",
                    json!({"attemptId":a.attempt_id,"action":"unknown"}),
                )?;
            }
        }
        if a.state == omt_domain::github::dispatch::Phase::Verified {
            if let Some(path) = managed::verified_path(rt, &a) {
                result["patchPath"] = json!(path);
            } else {
                result["patchUnavailable"] = json!(true);
            }
        }
        Ok(result)
    }
}
