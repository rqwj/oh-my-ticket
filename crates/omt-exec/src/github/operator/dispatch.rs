//! Local confirmations only. Resolve inputs from a fresh daemon snapshot and
//! never retry process creation after a lost reply.
use super::*;
use crate::{
    control,
    github::{candidate, managed},
    layout,
};
use omt_domain::github::dispatch::{Attempt, Entry, Phase, Preview, TicketSpec};
use omt_harness::atomic_json::lock_exclusive;
use std::path::Path;
use std::time::Duration;

pub(super) fn spec(args: &Value) -> Result<TicketSpec> {
    let spec: TicketSpec = serde_json::from_value(args["spec"].clone())
        .map_err(|_| invalid("派工范围需要 goal、paths、check、maxDurationSec，可选 model"))?;
    spec.validate().map_err(invalid)?;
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
        let hash = sha256_hex(proof.as_bytes());
        // Keep network reads outside the shared capacity lock. It protects
        // admission + registration, and is released before the worker runs.
        let rt = &ctx.runtime_dir;
        let _lock = lock_exclusive(&layout::launch_lock_file(rt), Duration::from_secs(5))
            .map_err(|_| conflict("派工锁忙，请核对原派工状态"))?;
        if control::try_active_exec_count(rt).map_err(|_| conflict("无法核对本机执行数量"))?
            >= rules.capacity
        {
            let current = self.rpc("github/state", json!({"previewId":id,"lookupOnly":true}))?;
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
}

pub(super) fn status(
    rt: &Path,
    home: &str,
    id: &str,
    state: &Value,
    stop: bool,
    mut advance: impl FnMut(Value) -> Result<Value>,
) -> Result<Value> {
    if state["homeId"] != home {
        return Err(conflict("工作区 ID 已变化"));
    }
    if state["preview"].is_object() && !stop {
        let p = &state["preview"];
        if p["homeId"] != home || p["previewId"] != id {
            return Err(conflict("派工预览身份不匹配"));
        }
        return Ok(json!({"preview":p}));
    }
    let decode = |reply: &Value| {
        let a: Attempt = serde_json::from_value(reply["attempt"].clone())
            .map_err(|_| conflict("没有此派工，或预览已失效"))?;
        if a.attempt_id != id || !managed::matches_attempt(&a, home) {
            return Err(conflict("派工身份不匹配"));
        }
        Ok(a)
    };
    let mut a = decode(state)?;
    // Verification may win the race against stop or unknown. The returned
    // ledger entry governs both process control and review artifacts.
    if stop && !a.state.terminal() {
        a = decode(&advance(json!({"attemptId":id,"action":"stop"}))?)?;
        if matches!(a.state, Phase::Stopping | Phase::Stopped) && managed::same_execution(rt, &a) {
            let _ = control::stop_exec_signaled(rt, &a.exec_id);
        }
    }
    if !a.state.terminal()
        && a.state != Phase::Unknown
        && remote::now_ms().saturating_sub(a.created_at_ms) > 10_000
        && !managed::supervised(rt, &a)
    {
        a = decode(&advance(json!({"attemptId":id,"action":"unknown"}))?)?;
    }
    let mut result = json!({"attempt":a});
    if a.state == Phase::Verified {
        if let Some(path) = managed::verified_path(rt, &a) {
            result["patchPath"] = json!(path);
        } else {
            result["patchUnavailable"] = json!(true);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_verified_receipt_controls_patch_availability_even_after_reconciliation() {
        let root = tempfile::tempdir().unwrap();
        let home = "h_example";
        let id = "a".repeat(24);
        let exec = format!("exec-gh-{id}");
        let initial = json!({"homeId":home,"attempt":{
            "homeId":home, "attemptId":id, "execId":exec, "agentId":layout::new_agent_id(&exec),
            "runId":"RUN-0001", "nodeId":"TICKET-0001", "approvedBy":"cli:1",
            "state":"reported", "createdAtMs":1, "updatedAtMs":2,
            "preview":{
                "homeId":home,"previewId":id,"entry":"inbox","projectRevision":"revision",
                "source":{"repositoryId":"1","repository":"acme/app","issueId":"2",
                    "number":1,"open":true,"ready":true,"private":false,"contentHash":"1".repeat(64)},
                "spec":{"goal":"test","paths":["app.js"],"check":"test.sh","maxDurationSec":60},
                "base":"2".repeat(40),"policyHash":"3".repeat(64),"targetHash":"4".repeat(64),
                "parentId":"STORY-0001","targetId":"TICKET-0001","revision":1,"expiresAtMs":3000
            }
        }});
        let mut verified = initial.clone();
        verified["attempt"]["state"] = json!("verified");
        verified["attempt"]["candidateHash"] = json!(sha256_hex(b"candidate"));
        let reconcile = |stop: bool, reply: &Value| {
            status(root.path(), home, &id, &initial, stop, |params| {
                assert_eq!(params["action"], if stop { "stop" } else { "unknown" });
                Ok(reply.clone())
            })
        };
        assert_eq!(
            reconcile(false, &verified).unwrap()["patchUnavailable"],
            true
        );
        let dir = layout::agent_dir(
            &root.path().canonicalize().unwrap(),
            home,
            &layout::new_agent_id(&exec),
        )
        .unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let patch = dir.join(layout::GITHUB_PATCH);
        std::fs::write(&patch, "candidate").unwrap();
        for stop in [true, false] {
            let result = reconcile(stop, &verified).unwrap();
            assert_eq!(result["attempt"], verified["attempt"]);
            assert_eq!(result["patchPath"], json!(patch));
            assert!(result.get("patchUnavailable").is_none());
        }
        verified["attempt"]["homeId"] = json!("h_other");
        assert!(reconcile(false, &verified).is_err());
    }
}
