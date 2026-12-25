//! GitHub dispatch never routes through generic dispatch, runs an MCP
//! bridge or creates a reusable harness session. It shares the machine
//! admission lock, agent records, detached shim, identity and stop controls.
mod supervisor;
pub(crate) use supervisor::run;

use crate::{
    agents::{self, AgentAttachment, AgentRecordStatus, ExecMode, ExecRole, NewExec},
    control, launch,
    layout::{self, ExecFile},
    local,
    policy::{self, LaunchOrigin},
    spec::{LaunchMode, LaunchSpec, SPEC_SCHEMA_VERSION},
};
use omt_domain::{
    error::Problem,
    github::dispatch::{Attempt, Phase, TicketSpec},
};
use omt_harness::harness;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

const WRITER: &str = "pi";
const FLAGS: &[&str] = &[
    "-p",
    "--mode",
    "text",
    "--no-tools",
    "--no-extensions",
    "--no-mcp",
    "--no-skills",
    "--no-prompt-templates",
    "--no-themes",
    "--no-context-files",
    "--no-session",
    "--no-approve",
    "--offline",
];

pub(super) struct Rules {
    pub(super) hash: String,
    pub(super) capacity: usize,
    program: PathBuf,
    path: std::ffi::OsString,
}

pub(super) fn workspace_matches(home: &Path, repo: &Path) -> bool {
    fs::canonicalize(home).is_ok_and(|p| p == repo.join(".omt"))
        && fs::canonicalize(repo).as_deref().ok() == Some(repo)
}

pub(super) fn rules(rt: &Path, repo: &Path, spec: &TicketSpec) -> Result<Rules, Problem> {
    let denied = |msg: &str| Problem::new("POLICY_DENIED", msg);
    if !rt.canonicalize().is_ok_and(|path| !path.starts_with(repo)) {
        return Err(denied("请将 OMT_RUNTIME_DIR 放在项目目录之外"));
    }
    let policy = policy::load(rt)?;
    policy::check_launch(&policy, LaunchOrigin::Cli, WRITER).map_err(|e| e.into_problem())?;
    if spec.validate().is_err() || spec.max_duration_sec > policy.max_duration_sec {
        return Err(denied("无效的派工范围或执行时限超过本机策略"));
    }
    let plan = harness::resolve_launch(rt, WRITER)
        .map_err(|_| denied("请先在 Harnesses 中配置并启用 Pi"))?;
    if !plan.extra_args.is_empty() || !plan.env.is_empty() || !plan.program.is_absolute() {
        return Err(denied(
            "GitHub 派工需要绝对路径的 Pi，不支持自定义环境或附加参数",
        ));
    }
    let unavailable = || denied("无法核对 Pi 的安装位置或版本，请检查本机配置");
    let program = plan.program.canonicalize().map_err(|_| unavailable())?;
    if program.starts_with(repo) {
        return Err(unavailable());
    }
    // NVM installations put node next to the pi symlink. Drop relative PATH
    // segments and any directories inside the repository under review.
    let search = harness::augmented_path();
    let paths = plan
        .program
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(std::env::split_paths(&search))
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| !p.starts_with(repo));
    let path = std::env::join_paths(paths).map_err(|_| unavailable())?;
    let meta = program.metadata().map_err(|_| unavailable())?;
    let frozen = serde_json::to_vec(&(
        &policy,
        WRITER,
        FLAGS,
        &program,
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
    ))
    .map_err(|_| unavailable())?;
    Ok(Rules {
        hash: hash(&frozen),
        capacity: policy.max_concurrent as usize,
        program,
        path,
    })
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn matches_attempt(a: &Attempt, home: &str) -> bool {
    a.home_id == home
        && a.preview.home_id == home
        && a.attempt_id == a.preview.preview_id
        && a.attempt_id.len() == 24
        && omt_domain::github::dispatch::hex(&a.attempt_id)
        && a.exec_id == format!("exec-gh-{}", a.attempt_id)
        && a.agent_id == layout::new_agent_id(&a.exec_id)
}

fn execution(rt: &Path, a: &Attempt) -> Option<agents::ExecRecord> {
    let agent = agents::get_agent(rt, &a.home_id, &a.agent_id).ok()??;
    if agent.id != a.agent_id || agent.last_exec_id.as_ref() != Some(&a.exec_id) {
        return None;
    }
    agent.execs.into_iter().find(|e| {
        e.exec_id == a.exec_id
            && e.node_id.as_ref() == Some(&a.node_id)
            && e.run_id.as_ref() == Some(&a.run_id)
    })
}
pub(super) fn same_execution(rt: &Path, a: &Attempt) -> bool {
    execution(rt, a).is_some()
        && control::find_exec(rt, &a.exec_id)
            .ok()
            .flatten()
            .is_some_and(|loc| loc.home_id == a.home_id && loc.agent.id == a.agent_id)
}
pub(super) fn supervised(rt: &Path, a: &Attempt) -> bool {
    execution(rt, a).is_some_and(|e| control::shim_maybe_alive(&e))
}

// Review artifacts outlive both temporary workspaces and generic agent
// deletion. Only the shim creates directories. Status remains read-only.
fn patch_path(rt: &Path, a: &Attempt, create: bool) -> Option<PathBuf> {
    if !matches_attempt(a, &a.home_id) || layout::validate_segment("home id", &a.home_id).is_err() {
        return None;
    }
    let rt = rt.canonicalize().ok()?;
    let mut dir = rt.clone();
    for part in ["github-patches", &a.home_id, &a.attempt_id] {
        dir.push(part);
        if create {
            if let Err(error) = fs::DirBuilder::new().mode(0o700).create(&dir) {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return None;
                }
            }
        }
        match dir.symlink_metadata() {
            Ok(meta)
                if meta.is_dir()
                    && meta.mode() & 0o077 == 0
                    && meta.uid() == unsafe { libc::geteuid() } => {}
            Err(err) if !create && err.kind() == std::io::ErrorKind::NotFound => {
                // Pre-upgrade shims stored patches in the agent directory.
                return legacy_patch(&rt, a);
            }
            _ => return None,
        }
    }
    let path = dir.join(layout::GITHUB_PATCH);
    if !create
        && path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return legacy_patch(&rt, a);
    }
    Some(path)
}

fn legacy_patch(rt: &Path, a: &Attempt) -> Option<PathBuf> {
    let dir = layout::agent_dir(rt, &a.home_id, &a.agent_id).ok()?;
    (dir.canonicalize().ok()? == dir).then(|| dir.join(layout::GITHUB_PATCH))
}

pub(super) fn verified_path(rt: &Path, a: &Attempt) -> Option<PathBuf> {
    let expected = a.candidate_hash.as_ref()?;
    let path = patch_path(rt, a, false)?;
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = vec![];
    file.take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (hash(&bytes) == *expected).then_some(path)
}

pub(super) fn start(
    ctx: &local::Ctx,
    home: &Path,
    a: &Attempt,
    proof: &str,
    origin: LaunchOrigin,
) -> Result<(), String> {
    let rt = &ctx.runtime_dir;
    let dir = layout::agent_dir(rt, &a.home_id, &a.agent_id)?;
    let spec = LaunchSpec {
        schema_version: SPEC_SCHEMA_VERSION,
        home_id: a.home_id.clone(),
        home_path: home.to_path_buf(),
        agent_id: a.agent_id.clone(),
        exec_id: a.exec_id.clone(),
        harness: WRITER.into(),
        node_id: Some(a.node_id.clone()),
        run_id: Some(a.run_id.clone()),
        unattended: false,
        model: a.preview.spec.model.clone(),
        resume_session: None,
        prompt: String::new(),
        max_duration_secs: Some(a.preview.spec.max_duration_sec),
        omt_path: ctx.omt_bin.clone(),
        mode: LaunchMode::GitHub,
        role: ExecRole::Worker,
    };
    let new = NewExec {
        exec_id: a.exec_id.clone(),
        node_id: spec.node_id.clone(),
        run_id: spec.run_id.clone(),
        binary_path: None,
        binary_args: vec![],
        model: spec.model.clone(),
        launched_by: Some(origin),
        parent: None,
        mode: ExecMode::Headless,
        role: ExecRole::Worker,
    };
    agents::register_agent(rt, &a.home_id, WRITER, new)?;
    spec.write(&layout::exec_file(&dir, &a.exec_id, ExecFile::Spec))
        .and_then(|_| {
            launch::spawn_shim_inner(
                &ctx.omt_bin,
                rt,
                &a.home_id,
                &a.agent_id,
                &a.exec_id,
                &layout::exec_file(&dir, &a.exec_id, ExecFile::ShimLog),
                Some(proof),
            )
        })
        .map(|_| ())
        .inspect_err(|_| {
            let _ = finish(rt, &spec, Phase::Failed, "launchFailed");
        })
}

fn finish(rt: &Path, spec: &LaunchSpec, phase: Phase, reason: &str) -> Result<(), String> {
    let status = match phase {
        Phase::Stopped => AgentRecordStatus::Killed,
        Phase::Verified => AgentRecordStatus::Exited,
        _ => AgentRecordStatus::Failed,
    };
    agents::finalize_agent_exec(rt, &spec.home_id, &spec.agent_id, &spec.exec_id, |agent| {
        if agent.last_exec_id.as_ref() != Some(&spec.exec_id) {
            return;
        }
        let Some(exec) = agent.execs.iter_mut().find(|e| e.exec_id == spec.exec_id) else {
            return;
        };
        // The GitHub ledger, rather than a generic daemon lease, owns this item.
        exec.reconciled = true;
        exec.lease_release_pending = false;
        match status {
            AgentRecordStatus::Killed => exec.kill_reason = Some(reason.to_string()),
            AgentRecordStatus::Exited => exec.exit_code = Some(0),
            _ => {
                exec.exit_code = Some(1);
                exec.failure_detail = Some(reason.to_owned());
            }
        }
        agent.status = status;
        agent.attachment = AgentAttachment::None;
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn plan_rejects_runtime_inside_project_before_claim() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap().join("repo");
        let rt = repo.join(".omt/runtime");
        fs::create_dir_all(&rt).unwrap();
        let alias = dir.path().join("external-looking");
        symlink(&rt, &alias).unwrap();
        let spec = TicketSpec {
            goal: "test".into(),
            paths: vec!["lib.js".into()],
            check: "check.sh".into(),
            model: None,
            max_duration_sec: 120,
        };
        for r in [&repo, &rt, &alias] {
            let error = rules(r, &repo, &spec).err().unwrap();
            assert_eq!(error.code, "POLICY_DENIED");
            assert!(error.message.contains("OMT_RUNTIME_DIR"));
        }
    }
}
