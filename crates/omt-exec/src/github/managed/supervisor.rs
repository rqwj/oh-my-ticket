//! A single shim owns a single attempt. Only static reason codes can reach
//! agent.json, the shim log or the ledger. No harness output or prompt is logged.
use super::super::{
    candidate::{self, Workspace},
    remote,
};
use super::*;
use crate::daemon_link::Connector;
use crate::executor::RpcFn;
use omt_domain::github::{
    dispatch::{digest, Evidence},
    Repository,
};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

type Outcome<T> = Result<T, &'static str>;
const LOST: &str = "receiptLost";
const RETRY_DELAYS_MS: [u64; 4] = [50, 200, 500, 1_000];
const RECOVERY_WINDOW: Duration = Duration::from_secs(5);

// A connector or RPC has its own socket deadline. Do not multiply a slow
// timeout by the retry count when it has already consumed the recovery window.
fn wait_for_retry(start: Instant, delay_ms: u64) -> Outcome<()> {
    let delay = Duration::from_millis(delay_ms);
    if start.elapsed().saturating_add(delay) >= RECOVERY_WINDOW {
        return Err(LOST);
    }
    std::thread::sleep(delay);
    Ok(())
}

struct Guard<'a> {
    rt: &'a Path,
    spec: &'a LaunchSpec,
    stop: &'a AtomicBool,
    proof: String,
    id: &'a str,
    connect: Connector,
    rpc: Option<RpcFn>,
}

impl Guard<'_> {
    fn call(&mut self, method: &str, mut args: Value) -> Outcome<Value> {
        args["homeId"] = json!(self.spec.home_id);
        if self.rpc.is_none() {
            self.rpc =
                Some((self.connect)(&self.spec.home_path, &self.spec.home_id).map_err(|_| LOST)?);
        }
        let response = self.rpc.as_ref().ok_or(LOST)?(method, args);
        response.map_err(|_| {
            self.rpc = None;
            LOST
        })
    }
    fn checked_attempt(&self, state: &Value, original: Option<&Attempt>) -> Outcome<Attempt> {
        let a: Attempt = serde_json::from_value(state["attempt"].clone()).map_err(|_| LOST)?;
        if !matches_attempt(&a, &self.spec.home_id)
            || a.attempt_id != self.id
            || original.is_some_and(|first| {
                first.preview != a.preview
                    || first.created_at_ms != a.created_at_ms
                    || first.approved_by != a.approved_by
            })
            || self.spec.harness != WRITER
            || self.spec.role != ExecRole::Worker
            || self.spec.agent_id != a.agent_id
            || self.spec.exec_id != a.exec_id
            || self.spec.run_id.as_ref() != Some(&a.run_id)
            || self.spec.node_id.as_ref() != Some(&a.node_id)
            || self.spec.model != a.preview.spec.model
            || self.spec.max_duration_secs != Some(a.preview.spec.max_duration_sec)
            || !execution(self.rt, &a)
                .is_some_and(|e| e.shim_pid == Some(std::process::id()) && control::shim_alive(&e))
        {
            return Err(LOST);
        }
        Ok(a)
    }
    fn lookup(&mut self, original: Option<&Attempt>) -> Outcome<Attempt> {
        let state = self.call(
            "github/state",
            json!({"previewId":self.id,"lookupOnly":true}),
        )?;
        self.checked_attempt(&state, original)
    }
    fn advance(&mut self, action: &str, mut params: Value) -> Outcome<Attempt> {
        params["action"] = json!(action);
        params["attemptId"] = json!(self.id);
        params["proof"] = json!(self.proof);
        let value = self.call("github/attempt", params)?;
        let a: Attempt = serde_json::from_value(value["attempt"].clone()).map_err(|_| LOST)?;
        if a.attempt_id != self.id || !matches_attempt(&a, &self.spec.home_id) {
            return Err(LOST);
        }
        Ok(a)
    }
    fn interrupt(&self, a: &Attempt) -> Outcome<()> {
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped");
        }
        if remaining(a).is_zero() {
            return Err("deadline");
        }
        Ok(())
    }
    fn check(&mut self, a: &Attempt) -> Outcome<()> {
        self.interrupt(a)?;
        // Never retry claim, report or verify after an ambiguous reply.
        let refreshed = self
            .advance("check", json!({}))
            .or_else(|_| self.advance("check", json!({})))?;
        match refreshed.state {
            Phase::Running | Phase::Reported => self.interrupt(a),
            Phase::Stopping | Phase::Unknown => Err("stopped"),
            _ => Err(LOST),
        }
    }

    fn unavailable(&mut self, a: &Attempt, retry_at: Option<i64>) -> Outcome<()> {
        let p = &a.preview;
        let repo = &p.source.repository_id;
        let mut obs =
            json!({"mode":"unavailable","repositoryId":repo,"projectRevision":p.project_revision});
        if let Some(at) = retry_at {
            obs["retryAtMs"] = json!(at);
        }
        if self.call("github/sync", obs.clone()).is_ok() {
            return Ok(());
        }
        // Never repeat the GitHub GET or recompute its absolute deadline.
        // A missing reply can also mean this observation already committed.
        let start = Instant::now();
        for delay in RETRY_DELAYS_MS {
            wait_for_retry(start, delay)?;
            let Ok(state) = self.call("github/state", json!({"previewId":self.id})) else {
                continue;
            };
            let current = self.checked_attempt(&state, Some(a))?;
            let project = state["projects"]
                .as_array()
                .ok_or(LOST)?
                .iter()
                .find(|project| project["repository"]["repositoryId"] == *repo)
                .ok_or(LOST)?;
            if project["enabled"] != true || project["revision"] != p.project_revision {
                return Err(LOST);
            }
            if state["inboxes"].as_array().ok_or(LOST)?.iter().any(|i| {
                i["repositoryId"] == *repo
                    && i["available"] == false
                    && i["retryAtMs"].as_i64() >= retry_at
            }) {
                return Ok(());
            }
            if current.state.terminal()
                || retry_at.is_some_and(|at| at <= remote::now_ms())
                || start.elapsed() >= RECOVERY_WINDOW
            {
                return Err(LOST);
            }
            if self.call("github/sync", obs.clone()).is_ok() {
                return Ok(());
            }
        }
        Err(LOST)
    }

    fn source(&mut self, a: &Attempt) -> Outcome<Value> {
        self.interrupt(a)?;
        let p = &a.preview;
        let source = &p.source;
        let repo = Repository {
            full_name: source.repository.clone(),
            repository_id: source.repository_id.clone(),
            private: source.private,
        };
        match remote::issue(&repo, source.number) {
            Ok(issue) if p.source_matches(&issue.source) => {
                self.interrupt(a)?;
                Ok(json!(issue.source))
            }
            Ok(issue) if issue.source.private == source.private => {
                self.call(
                    "github/sync",
                    json!({
                        "repositoryId":source.repository_id, "projectRevision":p.project_revision,
                        "mode":"observe", "sources":[issue.source]
                    }),
                )?;
                Err("sourceChanged")
            }
            unavailable => {
                let retry_at = unavailable
                    .err()
                    .and_then(|err| err.retry_at_ms(remote::now_ms()));
                self.unavailable(a, retry_at)?;
                Err("sourceUnavailable")
            }
        }
    }

    fn submit(
        &mut self,
        a: &Attempt,
        repo: &Path,
        action: &str,
        mut params: Value,
    ) -> Outcome<Attempt> {
        let p = &a.preview;
        params["source"] = self.source(a)?;
        let base = candidate::baseline(repo, &p.spec).map_err(|_| "baselineChanged")?;
        let rules = rules(self.rt, repo, &p.spec).map_err(|_| "policyChanged")?;
        if base != p.base {
            return Err("baselineChanged");
        }
        if rules.hash != p.policy_hash {
            return Err("policyChanged");
        }
        params["base"] = json!(base);
        params["policyHash"] = json!(rules.hash);
        self.interrupt(a)?;
        self.advance(action, params)
    }

    // A lost reply may hide a committed verification or terminal receipt.
    // Re-read the ledger and local shim identity before each redelivery.
    // The daemon still requires the original principal and proof.
    fn settle(&mut self, mut original: Option<Attempt>, reason: &'static str) -> Outcome<Attempt> {
        let action = match reason {
            "stopped" | "sourceChanged" | "sourceUnavailable" | "baselineChanged"
            | "policyChanged" => "stopped",
            _ => "failed",
        };
        let start = Instant::now();
        for delay in [0].into_iter().chain(RETRY_DELAYS_MS) {
            if delay != 0 || reason == LOST || original.is_none() {
                wait_for_retry(start, delay)?;
                match self.lookup(original.as_ref()) {
                    Ok(current) if current.state.terminal() => return Ok(current),
                    Ok(current) => original = Some(current),
                    Err(_) if self.rpc.is_none() => continue,
                    Err(error) => return Err(error),
                }
            }
            if start.elapsed() >= RECOVERY_WINDOW {
                return Err(LOST);
            }
            if let Ok(receipt) = self.advance(action, json!({"reason":reason})) {
                return Ok(receipt);
            }
        }
        // Even the last response could have been lost after commit.
        if start.elapsed() >= RECOVERY_WINDOW {
            return Err(LOST);
        }
        self.lookup(original.as_ref())
            .and_then(|current| current.state.terminal().then_some(current).ok_or(LOST))
    }

    fn execute(&mut self) -> Outcome<Attempt> {
        let a = match self.lookup(None) {
            Ok(a) => a,
            // A broken initial connection grants no permission to start.
            // Recover only to close the original attempt with its proof.
            Err(_) if self.rpc.is_none() => return self.settle(None, LOST),
            Err(error) => return Err(error),
        };
        if a.state.terminal() {
            return Ok(a);
        }
        self.perform(&a)
            .or_else(|reason| self.settle(Some(a), reason))
    }

    fn perform(&mut self, a: &Attempt) -> Outcome<Attempt> {
        if a.state != Phase::Queued {
            return Err("stopped");
        }
        let p = &a.preview;
        self.interrupt(a)?;
        let home = self
            .spec
            .home_path
            .canonicalize()
            .map_err(|_| "workspaceUnavailable")?;
        let repo = home
            .parent()
            .filter(|r| workspace_matches(&home, r))
            .ok_or("workspaceUnavailable")?;
        let mut workspace =
            Workspace::for_attempt(self.rt, repo, a).map_err(|_| "baselineChanged")?;
        let prompt = workspace.prompt().map_err(|_| "workspaceUnavailable")?;
        let launch = rules(self.rt, repo, &p.spec).map_err(|_| "policyChanged")?;
        if launch.hash != p.policy_hash {
            return Err("policyChanged");
        }
        let mut worker = Command::new(&launch.program);
        workspace
            .protect_worker(&mut worker)
            .map_err(|_| "workspaceUnavailable")?;
        worker
            .args(FLAGS)
            .env_clear()
            .env("PATH", launch.path)
            .env("OMT_EXEC_ID", &a.exec_id)
            .env(
                "HOME",
                std::env::var_os("HOME").ok_or("workspaceUnavailable")?,
            )
            .current_dir(workspace.worker_dir());
        if let Some(model) = &p.spec.model {
            worker.args(["--model", model]);
        }
        let claimed = self.submit(a, repo, "claim", json!({}))?;
        if claimed.state != Phase::Running {
            return Err(LOST);
        }
        let (code, output) = self.process(a, worker, Some(prompt))?;
        if code != 0 {
            return Err("workerFailed");
        }
        self.check(a)?;
        let bytes = workspace.apply(&output).map_err(|_| "proposalRejected")?;
        let path = patch_path(self.rt, a, true).ok_or("workspaceUnavailable")?;
        let patch = std::str::from_utf8(&bytes).map_err(|_| "proposalRejected")?;
        omt_harness::atomic_json::write_atomic(&path, patch).map_err(|_| "workspaceUnavailable")?;
        let candidate_hash = sha256_hex(&bytes);
        let reported = self.submit(a, repo, "report", json!({"candidateHash":candidate_hash}))?;
        if reported.state != Phase::Reported || verified_path(self.rt, &reported).is_none() {
            return Err("proposalRejected");
        }
        let validator = workspace.validator().map_err(|_| "validatorFailed")?;
        let (exit_code, _) = self.process(a, validator, None)?;
        let evidence = Evidence {
            attempt_id: a.attempt_id.clone(),
            base: p.base.clone(),
            candidate_hash,
            check: p.spec.check.clone(),
            exit_code,
        };
        if verified_path(self.rt, &reported).is_none() {
            return Err("proposalRejected");
        }
        self.submit(a, repo, "verify", json!({"evidence":evidence}))
    }

    fn process(
        &mut self,
        a: &Attempt,
        mut command: Command,
        prompt: Option<Vec<u8>>,
    ) -> Outcome<(i32, Vec<u8>)> {
        self.check(a)?;
        let worker = prompt.is_some();
        let error = if worker {
            "workerFailed"
        } else {
            "validatorFailed"
        };
        let mut child = command
            .process_group(0)
            .stdin(if worker {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(if worker {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| error)?;
        let mut group = Group(&mut child, false);
        let pid = group.0.id();
        let identity = crate::executor::process_start_identity(pid).ok();
        if !agents::mark_exec_spawned(self.rt, &a.home_id, &a.agent_id, &a.exec_id, pid, identity)
            .map_err(|_| LOST)?
        {
            return Err(LOST);
        }
        let pipes = prompt.map(|data| capture(group.0, data)).transpose()?;
        let code = wait(&mut group, Instant::now() + remaining(a), self.stop, || {
            self.check(a)
        })?
        .code()
        .ok_or(error)?;
        let output = if let Some((input, output)) = pipes {
            if !input.recv_timeout(Duration::from_secs(1)).unwrap_or(false) {
                return Err(error);
            }
            output
                .recv_timeout(Duration::from_secs(1))
                .map_err(|_| error)??
        } else {
            vec![]
        };
        self.interrupt(a)?;
        Ok((code, output))
    }
}

// The heartbeat may block in a slow daemon. A local deadline and SIGTERM
// still have to kill and reap the process group without waiting for that RPC.
fn wait(
    group: &mut Group<'_>,
    end: Instant,
    stop: &AtomicBool,
    mut heartbeat: impl FnMut() -> Outcome<()>,
) -> Outcome<std::process::ExitStatus> {
    let cancelled = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let cancellation = &cancelled;
        scope.spawn(move || {
            let monitor = || loop {
                if cancellation.load(Ordering::SeqCst) || stop.load(Ordering::SeqCst) {
                    return Err("stopped");
                }
                if Instant::now() >= end {
                    return Err("deadline");
                }
                if group.exited()? {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(40));
            };
            let result = monitor();
            let _ = tx.send(result.and(group.reap()));
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(750)) {
                Ok(status) => return status,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("interrupted"),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Err(error) = heartbeat() {
                        cancelled.store(true, Ordering::SeqCst);
                        return Err(error);
                    }
                }
            }
        }
    })
}

fn remaining(a: &Attempt) -> Duration {
    let now = remote::now_ms();
    if now < a.created_at_ms {
        return Duration::ZERO;
    }
    Duration::from_millis(a.deadline_ms().saturating_sub(now).max(0) as u64)
}

type Pipes = (mpsc::Receiver<bool>, mpsc::Receiver<Outcome<Vec<u8>>>);
fn capture(child: &mut Child, input: Vec<u8>) -> Outcome<Pipes> {
    let mut stdin = child.stdin.take().ok_or("workerFailed")?;
    let stdout = child.stdout.take().ok_or("workerFailed")?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(stdin.write_all(&input).is_ok());
        })
        .map_err(|_| "workerFailed")?;
    let (reply, bytes) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let mut data = vec![];
            let read = stdout
                .take(candidate::MAX_OUTPUT as u64 + 1)
                .read_to_end(&mut data);
            let _ = reply.send(if read.is_ok() && data.len() <= candidate::MAX_OUTPUT {
                Ok(data)
            } else {
                Err("proposalRejected")
            });
        })
        .map_err(|_| "workerFailed")?;
    Ok((rx, bytes))
}

// Retain ownership of the leader until descendants have been signaled.
// No persisted or renderer-supplied PID is used here.
struct Group<'a>(&'a mut Child, bool);
impl Group<'_> {
    fn exited(&self) -> Outcome<bool> {
        // SAFETY: waitid inspects only our own child, without reaping the PID.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let rc = libc::waitid(
                libc::P_PID,
                self.0.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err("interrupted");
            }
            Ok(rc == 0 && info.si_pid() == self.0.id() as i32)
        }
    }
    fn reap(&mut self) -> Outcome<std::process::ExitStatus> {
        // SAFETY: process_group(0) made our child the leader. Drop runs before
        // the child object is released and never signals an already reaped PID.
        if !self.1 {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
        }
        let status = self.0.wait().map_err(|_| "interrupted")?;
        self.1 = true;
        Ok(status)
    }
}
impl Drop for Group<'_> {
    fn drop(&mut self) {
        if !self.1 {
            let _ = self.reap();
        }
    }
}

pub(crate) fn run(
    rt: &Path,
    spec: &LaunchSpec,
    stop: &AtomicBool,
    connect: Connector,
) -> Result<(), String> {
    let Some(id) = spec.exec_id.strip_prefix("exec-gh-") else {
        return Err("无效的派工编号".into());
    };
    let mut proof = String::new();
    if io::stdin().take(65).read_to_string(&mut proof).is_err() || !digest(&proof) {
        return Err("缺少单次派工凭据".into());
    }
    let mut guard = Guard {
        rt,
        spec,
        stop,
        proof,
        id,
        connect,
        rpc: None,
    };
    let result = guard.execute();
    let (phase, detail) = match &result {
        Ok(a) if a.state.terminal() => (a.state, a.reason.as_deref().unwrap_or("finished")),
        _ => (Phase::Unknown, LOST),
    };
    finish(rt, spec, phase, detail).map_err(|_| "无法保存派工终态".to_string())
}

#[cfg(test)]
mod receipts;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn watchdog_reaps_the_entire_group_while_heartbeat_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "(sleep 1.6; touch leaked) & wait"])
            .process_group(0)
            .current_dir(dir.path())
            .spawn()
            .unwrap();
        let mut group = Group(&mut child, false);
        let stop = AtomicBool::new(false);
        let status = wait(
            &mut group,
            Instant::now() + Duration::from_millis(950),
            &stop,
            || {
                std::thread::sleep(Duration::from_millis(1100));
                Ok(())
            },
        );
        assert_eq!(status.unwrap_err(), "deadline");
        std::thread::sleep(Duration::from_millis(800));
        assert!(!dir.path().join("leaked").exists());
        assert!(group.1);
    }
}
