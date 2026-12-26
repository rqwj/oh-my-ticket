//! Shared CLI and desktop controller. Network data is transient. Only a
//! normalized IssueSource can enter the daemon, even when creating a ticket.
mod dispatch;
mod observe;
mod poll;
use super::remote::{self, IssuePreview, RemoteError};
use super::sha256_hex;
use crate::{daemon_link::DaemonLink, local, policy::LaunchOrigin};
use omt_domain::error::{Problem, Result};
use omt_domain::github::{parse_issue_ref, validate_repository, IssueSource, Project, Repository};
use omt_domain::types::{hierarchy_allows, id_matches_pattern, NodeType};
use serde_json::{json, Value};
use std::path::PathBuf;

fn invalid(message: &str) -> Problem {
    Problem::new("INVALID_INPUT", message)
}
fn conflict(message: &str) -> Problem {
    Problem::new("CONFLICT", message)
}
fn remote_error(error: RemoteError) -> Problem {
    Problem::new(error.code(), error.to_string())
}

fn required<'a>(args: &'a Value, field: &str) -> Result<&'a str> {
    args[field]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(&format!("github: 缺少 {field}")))
}

// Reject unknown keys instead of ever forwarding a renderer request to the daemon.
pub fn validate_request(args: &Value) -> Result<&str> {
    let action = required(args, "action")?;
    let allowed: &[&str] = match action {
        "state" => &[],
        "inbox" => &["repository"],
        "plan" => &["reference", "nodeId", "spec"],
        "run" | "stop" => &["previewId", "confirm"],
        "status" | "discard" => &["previewId"],
        "configure" => &["repository", "codeDir", "parentId", "confirm"],
        "disable" => &["repository", "confirm"],
        "preview" => &["reference", "nodeId", "parentId"],
        "create" => &["reference", "parentId", "confirm"],
        "accept" | "attach" => &["reference", "nodeId", "confirm"],
        "unlink" => &["nodeId", "confirm"],
        "localize" => &["nodeId", "confirm", "title", "body"],
        _ => return Err(invalid("不支持的 GitHub 操作")),
    };
    if args.get("home").is_some() == args.get("homeId").is_some() {
        return Err(invalid("请明确选择一个工单工作区"));
    }
    for key in args.as_object().expect("action requires an object").keys() {
        if !matches!(key.as_str(), "home" | "homeId" | "action") && !allowed.contains(&key.as_str())
        {
            return Err(invalid("GitHub 操作参数无效"));
        }
        if key == "confirm" {
            if !matches!(action, "run" | "stop") {
                let value = required(args, key)?;
                if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid("需要预览返回的 receipt"));
                }
            } else if !args[key].is_boolean() {
                return Err(invalid("需要显式确认"));
            }
            continue;
        }
        if key == "spec" {
            dispatch::spec(args)?;
            continue;
        }
        let s = required(args, key)?;
        match key.as_str() {
            "nodeId" | "parentId" if !id_matches_pattern(s) => {
                return Err(invalid("无效的工单 ID"))
            }
            "previewId" if !omt_domain::github::dispatch::valid_attempt_id(s) => {
                return Err(invalid("无效的派工编号"))
            }
            "homeId" if !s.starts_with("h_") || s.contains('/') => {
                return Err(invalid("无效的工作区 ID"))
            }
            "reference" => {
                parse_issue_ref(s).map_err(|e| invalid(&e))?;
            }
            "repository" => validate_repository(s).map_err(|e| invalid(&e))?,
            _ => {}
        }
    }
    if args.get("nodeId").is_some() && args.get("parentId").is_some() {
        return Err(invalid("只能选择已有票或新建位置之一"));
    }
    if matches!(action, "create" | "accept" | "attach") {
        required(args, "confirm")?;
    }
    if matches!(action, "stop" | "run") && args["confirm"] != true {
        return Err(invalid("本操作需要显式确认 --confirm"));
    }
    if action == "plan"
        && (args.get("nodeId").is_some() == args.get("reference").is_some()
            || !args["spec"].is_object())
    {
        return Err(invalid(
            "请给出一个 Issue 引用或已关联的票号，以及本地派工范围",
        ));
    }
    if matches!(action, "run" | "stop" | "status" | "discard") {
        required(args, "previewId")?;
    }
    Ok(action)
}

// A receipt binds a confirmation to a fresh reading of the reviewed values.
// It is not a credential. Daemon-side revision and identity checks still apply.
fn receipt(params: &Value, target: &Value) -> Result<String> {
    let frozen = serde_json::to_vec(&(params, target)).map_err(|_| conflict("无法计算预览版本"))?;
    Ok(sha256_hex(&frozen))
}

fn reviewed(args: &Value, mut preview: Value, receipt: String) -> Result<Option<Value>> {
    if let Some(submitted) = args.get("confirm") {
        if submitted != &receipt {
            return Err(conflict("项目、工单或内容已变化，请重新核对"));
        }
        return Ok(None);
    }
    preview["receipt"] = json!(receipt);
    Ok(Some(preview))
}

// This is also the allowlist for reporting a GitHub rejection reason. Never
// use the daemon's free-form message, even for a known reason.
fn rejection_message(reason: &Value) -> Option<&'static str> {
    Some(match reason.as_str()? {
        "inbox-required" => "请先刷新 GitHub 收件箱，再从收件箱预览派工",
        "inbox-candidate-missing" => "请刷新收件箱，确认 Issue 仍处于开放状态且带有 omt:ready 标签",
        "issue-closed" => "Issue 已关闭，无法派工",
        "ticket-busy" => "这张工单或其子票仍被 Run 占用，请先处理现有执行",
        "ticket-ineligible" => "请选择未归档、未完成且没有子项的 Ticket",
        "ticket-index-mismatch" => "工单文件和索引不一致，请先核对本地文件和索引",
        "attempt-pending" => "请先核对上次派工的执行状态",
        "preview-limit" => "待确认预览过多，请取消旧预览或等待其失效",
        "preview-expired" => "预览已失效，请重新预览并确认",
        "project-changed" => "项目映射已变化，请核对仓库和工作区后重新预览",
        "approval-changed" => "Issue、代码基线或派工策略已变化，请重新预览并确认",
        "target-changed" => "工单版本或目标已变化，请核对工单内容和父项后重新预览",
        "rewrite-required" => "请同时改写本地标题和正文，正文中不要包含子项标记，然后重新确认",
        _ => return None,
    })
}

// Daemon messages and extensible details can include file paths, credentials
// or request data. Only pass through bounded protocol identifiers, enum
// values and counters that the operator UI and CLI can safely report.
fn daemon_problem(method: &str, mut problem: Problem) -> Problem {
    let mut details = problem.details.take().unwrap_or_default();
    let rejection = if problem.code == "CONFLICT" && details["rule"] == "github" {
        rejection_message(&details["reason"])
    } else {
        None
    };
    if let Some(fields) = details.as_object_mut() {
        fields.retain(|key, value| match key.as_str() {
            "transport" | "requiresRehandshake" | "retryable" => value.is_boolean(),
            "expectedRevision" | "currentRevision" | "limit" | "observed" | "maxLength"
            | "retryAfterMs" | "retryAtMs" => value.is_u64(),
            "phase" => matches!(value.as_str(), Some("read" | "write")),
            "kind" => matches!(
                value.as_str(),
                Some("method" | "node" | "home" | "run" | "run-item")
            ),
            "method" => value == method,
            "id" | "nodeId" | "runId" | "homeId" => value.as_str().is_some_and(|id| {
                id.len() <= 32
                    && (id == method
                        || id_matches_pattern(id)
                        || id.strip_prefix("RUN-").is_some_and(|s| {
                            !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
                        })
                        || id.strip_prefix("h_").is_some_and(|s| {
                            s.len() >= 6
                                && s.bytes()
                                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                        }))
            }),
            "field" => matches!(
                value.as_str(),
                Some(
                    "homeId"
                        | "id"
                        | "nodeId"
                        | "parentId"
                        | "projectRevision"
                        | "expectedRevision"
                        | "expectedFileSha256"
                        | "action"
                        | "title"
                        | "body"
                        | "source"
                        | "sources"
                        | "mode"
                        | "repository"
                        | "repositoryId"
                        | "codeDir"
                        | "enabled"
                        | "previewId"
                        | "attemptId"
                        | "base"
                        | "policyHash"
                        | "spec"
                        | "entry"
                        | "claimHash"
                        | "candidateHash"
                        | "evidence"
                )
            ),
            "reason" if rejection.is_some() => true,
            "rule" | "reason" => matches!(
                value.as_str(),
                Some(
                    "github"
                        | "github-binding"
                        | "revision-mismatch"
                        | "ambiguous-home-id"
                        | "local-operator-required"
                        | "operation-not-granted"
                        | "home-not-scoped"
                        | "missing-credential"
                        | "expired-credential"
                        | "unknown-credential"
                        | "home-queue-depth"
                        | "concurrent-connections"
                        | "open-homes"
                        | "idempotency-table"
                )
            ),
            _ => false,
        });
    }
    problem.message = match problem.code {
        "NOT_FOUND" if details["kind"] == "method" => {
            "当前 daemon 不支持 GitHub 联动，请先升级并重启"
        }
        "NOT_FOUND" if details["kind"] == "node" => "找不到指定工单",
        "NOT_FOUND" => "找不到指定工作区或记录",
        "IO" if details["transport"] == true && details["phase"] == "read" => {
            "未收到 daemon 回执，操作可能已生效，请先核对状态"
        }
        "IO" => "无法完成工单工作区的读写，请检查 daemon 和本地文件",
        "CONFLICT" if details["rule"] == "ambiguous-home-id" => {
            return omt_domain::error::ambiguous_home_id()
        }
        "CONFLICT" => rejection.unwrap_or("工单或项目状态有冲突，请核对后重新预览"),
        "INVALID_INPUT" => "请核对 GitHub 操作参数",
        "FORBIDDEN" | "UNAUTHORIZED" => "当前会话无权执行此操作",
        "RATE_LIMITED" | "QUOTA_EXCEEDED" => "daemon 已达到资源限制，请稍后重试",
        _ => "daemon 未能完成 GitHub 操作",
    }
    .into();
    problem.details = details.is_object().then_some(details);
    problem
}

pub(super) struct Session {
    pub(super) home_id: String,
    path: PathBuf,
    kind: String,
    link: DaemonLink,
    origin: LaunchOrigin,
}

impl Session {
    fn open(ctx: &local::Ctx, args: &Value) -> Result<Self> {
        let user_home = std::env::var_os("HOME").map(PathBuf::from);
        let (home_id, path, kind) =
            local::resolve_home(ctx, LaunchOrigin::Cli, args, user_home.as_deref(), None)
                .map_err(|p| daemon_problem("home/declare", p))?;
        if args.get("homeId").is_some() && args["homeId"] != home_id {
            return Err(conflict("工作区 ID 已变化"));
        }
        let origin = if args.get("homeId").is_some() {
            LaunchOrigin::Desktop
        } else {
            LaunchOrigin::Cli
        };
        let link = DaemonLink::connect(
            &ctx.runtime_dir,
            origin.as_str(),
            ctx.daemon_bin.as_deref(),
            &path,
            Some(&home_id),
        )
        .map_err(|_| Problem::new("IO", "无法连接到所选工作区的 daemon"))?;
        // Older daemons route by the first matching ID. Check the final
        // handshake after any home/declare, before sending even a read.
        if !link.unique_home_id(&home_id) {
            return Err(omt_domain::error::ambiguous_home_id());
        }
        Ok(Self {
            home_id,
            path,
            kind,
            origin,
            link,
        })
    }
    pub(super) fn rpc(&mut self, method: &str, mut params: Value) -> Result<Value> {
        // Do not turn an interrupted read into an unavailable inbox or
        // discard a preview. A confirmed launch may still need its failure
        // receipt if starting the detached shim failed.
        if super::cli_canceled() && !(method == "github/attempt" && params["action"] == "failed") {
            return Err(Problem::new("CANCELED", "操作已取消"));
        }
        params["homeId"] = json!(self.home_id);
        self.link
            .call_problem(method, params)
            .map_err(|p| daemon_problem(method, p))
    }

    fn target(&mut self, id: &str, parent: bool) -> Result<Value> {
        let result = self.rpc("node/get", json!({"nodeId":id}))?;
        let node = &result["node"];
        if node["nodeId"] != id || node["homeId"] != self.home_id {
            return Err(conflict("目标工作区或工单已变化"));
        }
        let kind: NodeType = required(node, "type")?
            .parse()
            .map_err(|_| invalid("未知的工单类型"))?;
        if parent {
            if !hierarchy_allows(kind, NodeType::Ticket) || node["archived"] != false {
                return Err(invalid("请指定未归档的 Story 或 Substory"));
            }
        } else if kind != NodeType::Ticket {
            return Err(invalid("只能关联 Ticket"));
        }
        Ok(node.clone())
    }

    fn configure(&mut self, args: &Value, state: &Value, enabled: bool) -> Result<Value> {
        let name = required(args, "repository")?;
        let (repo, parent, dir, target) = if enabled {
            let parent = required(args, "parentId")?;
            let target = self.target(parent, true)?;
            let requested = PathBuf::from(required(args, "codeDir")?);
            if !requested.is_absolute() {
                return Err(invalid("请选择代码目录的绝对路径"));
            }
            let path = requested
                .canonicalize()
                .map_err(|_| invalid("请选择已有代码目录"))?;
            if !path.is_dir() {
                return Err(invalid("请选择已有代码目录"));
            }
            let dir = path
                .to_str()
                .ok_or_else(|| invalid("代码目录必须为 UTF-8"))?;
            (
                remote::repository(name).map_err(remote_error)?,
                parent.to_owned(),
                dir.to_owned(),
                target,
            )
        } else {
            // Turning the integration off must not require a working credential.
            let old = projects(state)?
                .into_iter()
                .find(|p| p.repository.full_name.eq_ignore_ascii_case(name))
                .ok_or_else(|| invalid("未配置这个项目"))?;
            (old.repository, old.parent_id, old.code_dir, Value::Null)
        };
        let old = projects(state)?
            .into_iter()
            .find(|p| p.repository.repository_id == repo.repository_id);
        let mut params = json!({"homeId":self.home_id,"repository":repo,"parentId":parent,"codeDir":dir,"enabled":enabled});
        if let Some(p) = old {
            params["expectedRevision"] = json!(p.revision);
        }
        let preview = json!({"action":args["action"],"project":params,
                "warning":if enabled {"仅从 GitHub.com 读取。确认后工作区将升级到 v5，旧版本无法打开。"}else{"停用后保留历史记录，工作区仍使用 v5。"}});
        if let Some(reply) = reviewed(args, preview, receipt(&params, &target)?)? {
            return Ok(reply);
        }
        self.rpc("github/configure", params)
    }

    fn offline(&mut self, args: &Value, state: &Value) -> Result<Value> {
        let id = required(args, "nodeId")?;
        let binding = binding_for(state, id).ok_or_else(|| conflict("没有已关联的来源"))?;
        let source = known_source(binding)?;
        let project = by_id(state, &source.repository_id)?;
        let localize = args["action"] == "localize";
        if binding["detached"] != localize || binding["missing"] != false {
            return Err(conflict("请先核对关联状态和本地工单文件"));
        }
        let mut params = json!({"action":args["action"],"projectRevision":project.revision,
            "source":source,"nodeId":id,"expectedRevision":binding["revision"]});
        if localize {
            let digest = binding["fileSha256"]
                .as_str()
                .filter(|v| omt_domain::github::dispatch::digest(v))
                .ok_or_else(|| conflict("缺少本地工单文件摘要，请升级并重启 daemon 后重新预览"))?;
            params["expectedFileSha256"] = json!(digest);
            params["title"] = json!(required(args, "title")?);
            params["body"] = json!(required(args, "body")?);
        }
        let preview = json!({"homeId":self.home_id,"action":args["action"],"nodeId":id,"binding":binding,
                "warning":if localize{"将覆盖本地标题和正文，并解除派工限制。"}else{"解绑保留工单和笔记。转为普通工单需另行确认改写。"}});
        if let Some(reply) = reviewed(args, preview, receipt(&params, binding)?)? {
            return Ok(reply);
        }
        self.rpc("github/link", params)
    }
}

fn projects(state: &Value) -> Result<Vec<Project>> {
    serde_json::from_value(state["projects"].clone()).map_err(|_| conflict("无法读取项目映射"))
}
fn by_id(state: &Value, id: &str) -> Result<Project> {
    projects(state)?
        .into_iter()
        .find(|p| p.repository.repository_id == id)
        .ok_or_else(|| conflict("请先配置仓库和默认 Story 或 Substory"))
}
fn binding_for<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    state["bindings"]
        .as_array()?
        .iter()
        .find(|b| b["nodeId"] == id)
}
fn known_source(binding: &Value) -> Result<IssueSource> {
    serde_json::from_value(binding["source"].clone())
        .map_err(|_| conflict("来源尚未核实，请输入 Issue 引用并手动关联"))
}

fn changes(binding: &Value, source: &IssueSource) -> Vec<&'static str> {
    let Ok(old) = known_source(binding) else {
        return vec![];
    };
    [
        (old.content_hash != source.content_hash, "titleOrBody"),
        (old.repository != source.repository, "repository"),
        (old.open != source.open, "open"),
        (old.ready != source.ready, "ready"),
        (old.private != source.private, "private"),
    ]
    .into_iter()
    .filter_map(|(changed, key)| changed.then_some(key))
    .collect()
}

// Select by stored identity before refreshing a ticket. For a pasted new
// repository name, verify that name resolves to a configured ID first.
fn fetch_issue(session: &mut Session, args: &Value, state: &Value) -> Result<IssuePreview> {
    let (repo, number, expected) = if let Some(reference) = args["reference"].as_str() {
        let loc = parse_issue_ref(reference).map_err(|e| invalid(&e))?;
        let candidates = projects(state)?;
        // A refreshed ticket can already know a new canonical name while the
        // project mapping still uses the previous one. Both must obey disable.
        let alias = state
            .get("linkSources")
            .unwrap_or(&state["bindings"])
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|b| {
                let source = &b["source"];
                if source["repository"]
                    .as_str()?
                    .eq_ignore_ascii_case(&loc.repository)
                {
                    source["repositoryId"].as_str()
                } else {
                    None
                }
            });
        let project = candidates.iter().find(|p| {
            p.repository.full_name.eq_ignore_ascii_case(&loc.repository)
                || alias == Some(p.repository.repository_id.as_str())
        });
        let repo = match project {
            Some(p) if p.enabled => Repository {
                full_name: loc.repository,
                ..p.repository.clone()
            },
            Some(_) => return Err(conflict("GitHub 项目已停用")),
            None if candidates.iter().any(|p| p.enabled) => {
                let repo = remote::repository(&loc.repository).map_err(remote_error)?;
                if !by_id(state, &repo.repository_id)?.enabled {
                    return Err(conflict("GitHub 项目已停用"));
                }
                repo
            }
            None => return Err(conflict("请先配置并启用这个 GitHub 项目")),
        };
        (repo, loc.number, None)
    } else {
        let id = required(args, "nodeId")?;
        let binding =
            binding_for(state, id).ok_or_else(|| invalid("请粘贴 Issue 链接或 owner/repo#编号"))?;
        if binding["missing"] != false || binding["detached"] != false {
            return Err(conflict("工单缺失或已解绑，请核对后显式重新关联"));
        }
        let source = known_source(binding)?;
        let project = by_id(state, &source.repository_id)?;
        if !project.enabled {
            return Err(conflict("GitHub 项目已停用"));
        }
        let repo = Repository {
            full_name: source.repository.clone(),
            ..project.repository
        };
        (repo, source.number, Some(source))
    };
    let project = by_id(state, &repo.repository_id)?;
    let preview = session.read_issue(state, &project, &repo, number)?;
    if expected
        .as_ref()
        .is_some_and(|s| !s.same_identity(&preview.source))
    {
        return Err(conflict("Issue 来源已变化，暂停关联"));
    }
    Ok(preview)
}

impl Session {
    fn link(&mut self, args: &Value, state: &Value) -> Result<Value> {
        let issue = fetch_issue(self, args, state)?;
        let source = &issue.source;
        let project = by_id(state, &source.repository_id)?;
        if !project.enabled || !project.matches(source) {
            return Err(conflict("项目可见性变化，请重新确认项目配置"));
        }
        let mut query = link_query(args, false)?;
        query["source"] = json!(source);
        let fresh = self.rpc("github/state", query)?;
        if by_id(&fresh, &source.repository_id)? != project {
            return Err(conflict("项目映射已变化，请重新预览"));
        }
        let binding = &fresh["match"];
        if binding["missing"] == true {
            return Err(conflict("关联票已丢失或标记有冲突，请先核对本地文件"));
        }
        let requested = args["nodeId"].as_str();
        if let Some(id) = requested {
            if (binding.is_object() && binding["nodeId"] != id)
                || (binding.is_null() && binding_for(&fresh, id).is_some())
            {
                return Err(conflict("Issue 或工单已关联其他来源，请先核对原票"));
            }
        }
        // Replaying a create after a lost response still resolves to the
        // original ticket via daemon-side uniqueness, never to an update.
        let target_id = if args["action"] == "create" {
            None
        } else {
            requested.or(binding["nodeId"].as_str())
        };
        let mut params =
            json!({"homeId":self.home_id,"source":source,"projectRevision":project.revision});
        let (action, target, title) = if let Some(id) = target_id {
            let node = self.target(id, false)?;
            let action = if binding["detached"] == false && binding["source"].is_object() {
                "accept"
            } else {
                "attach"
            };
            params["nodeId"] = json!(id);
            params["expectedRevision"] = node["revision"].clone();
            let title = required(&node, "title")?.to_owned();
            (action, node, title)
        } else {
            let id = args["parentId"].as_str().unwrap_or(&project.parent_id);
            params["parentId"] = json!(id);
            ("create", self.target(id, true)?, source.ticket_title())
        };
        params["action"] = json!(action);
        // A receipt is only a comparison against a fresh preview. Never trust
        // a renderer-supplied source, remote payload or target revision.
        let receipt = receipt(&params, &target)?;
        if args["action"] == "preview" {
            return Ok(
                json!({"homeId":self.home_id,"action":action,"project":project,
                "issue":issue,"url":source.url(),"target":target,
                "parentId":params["parentId"],"nodeId":params["nodeId"],"ticketTitle":title,
                "binding":binding,"changes":changes(binding,source),"receipt":receipt,
                "storage":{"markdown":if action=="create"{vec!["ticketTitle","githubIssue"]}else{vec!["githubIssue"]},
                    "database":["source"],"remoteTextSaved":false}}),
            );
        }
        if args["action"] != action || args["confirm"] != receipt {
            return Err(conflict("来源、目标或操作已变化，请重新预览并确认"));
        }
        self.rpc("github/link", params)
    }
}

fn link_query(args: &Value, before_fetch: bool) -> Result<Value> {
    let mut lookup = json!({});
    if let Some(id) = args.get("nodeId") {
        lookup["nodeId"] = id.clone();
    }
    if before_fetch {
        if let Some(reference) = args["reference"].as_str() {
            lookup["reference"] = json!(parse_issue_ref(reference).map_err(|e| invalid(&e))?);
        }
    }
    Ok(json!({"linkLookup":lookup}))
}

/// Entry point for the native desktop and the top-level CLI only. Remote
/// text is returned to the initiating UI as data. Only a confirmed run may start a worker.
pub fn call(ctx: &local::Ctx, args: Value) -> Result<Value> {
    if ["OMT_EXEC_ID", "OMT_MASTER_EXEC"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|s| !s.is_empty()))
    {
        return Err(Problem::new("FORBIDDEN", "GitHub 操作需要本机用户发起"));
    }
    let action = validate_request(&args)?;
    if action == "status" && args.get("homeId").is_some() {
        return poll::status(ctx, &args);
    }
    let mut session = Session::open(ctx, &args)?;
    let mut query = json!({});
    if matches!(
        action,
        "preview" | "create" | "attach" | "accept" | "unlink" | "localize"
    ) {
        query = link_query(&args, true)?;
    } else if let Some(id) = args.get("previewId") {
        query["previewId"] = id.clone();
        if action == "discard" {
            return session.rpc("github/discard", query);
        }
        if matches!(action, "status" | "stop") {
            query["lookupOnly"] = Value::Bool(true);
        }
    }
    let state = session.rpc("github/state", query)?;
    match action {
        "state" => Ok(state),
        "inbox" => session.inbox(&args, &state),
        "plan" => session.plan(ctx, &args, &state),
        "run" => session.run(ctx, &args, &state),
        "stop" | "status" => dispatch::status(
            &ctx.runtime_dir,
            &session.home_id.clone(),
            required(&args, "previewId")?,
            &state,
            action == "stop",
            |p| session.rpc("github/attempt", p),
        ),
        "configure" | "disable" => session.configure(&args, &state, action == "configure"),
        "unlink" | "localize" => session.offline(&args, &state),
        _ => session.link(&args, &state),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_upgrade_hint_uses_the_problem_kind_and_never_echoes_free_text() {
        let method = "github/link";
        let error = |code, details| {
            daemon_problem(
                method,
                Problem {
                    code,
                    message: "unknown method: /private/body secret".into(),
                    details: Some(details),
                },
            )
        };
        let missing = error("NOT_FOUND", json!({"kind":"method","id":method}));
        assert_eq!(missing.code, "NOT_FOUND");
        assert!(missing.message.contains("升级"));
        assert_eq!(missing.details, Some(json!({"kind":"method","id":method})));
        let invalid = error(
            "INVALID_INPUT",
            json!({
                "field":"body", "path":"/private/path", "body":"secret", "source":{"title":"secret"},
                "proof":"ab".repeat(32), "id":"secret", "reason":"secret", "phase":"secret",
                "transport":{"token":"secret"}, "limit":"secret", "value":"secret"
            }),
        );
        assert_eq!(invalid.code, "INVALID_INPUT");
        assert!(!invalid.message.contains("升级"));
        assert!(!invalid.message.contains("secret"));
        assert_eq!(invalid.details, Some(json!({"field":"body"})));
        let busy = error(
            "CONFLICT",
            json!({"rule":"github","reason":"ticket-busy","diagnostic":"secret"}),
        );
        assert!(busy.message.contains("占用"));
        assert!(!busy.message.contains("secret"));
        assert_eq!(
            busy.details,
            Some(json!({"rule":"github","reason":"ticket-busy"}))
        );
        let unknown = error("CONFLICT", json!({"rule":"github","reason":"secret"}));
        assert_eq!(unknown.message, "工单或项目状态有冲突，请核对后重新预览");
        assert_eq!(unknown.details, Some(json!({"rule":"github"})));
        let write = error("IO", json!({"transport":true,"phase":"write"}));
        assert_eq!(
            write.details,
            Some(json!({"transport":true,"phase":"write"}))
        );
    }
}
