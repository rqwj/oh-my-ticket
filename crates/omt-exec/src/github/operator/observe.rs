//! Read-only GitHub operations. Propagate incomplete reads as unavailable.
//! A partial page, a disappearing binding or an offline response is never
//! a new successful inbox snapshot, and remote text never enters the RPC.
use super::*;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
fn retry_at(error: RemoteError) -> Option<i64> {
    if let RemoteError::RateLimited {
        retry_after_seconds,
        reset_at,
    } = error
    {
        let now = now_ms();
        let millis = |s: u64| i64::try_from(s).unwrap_or(i64::MAX).saturating_mul(1000);
        Some(
            retry_after_seconds
                .map(|s| now.saturating_add(millis(s)))
                .or_else(|| reset_at.map(millis))
                .filter(|at| *at > now)
                .unwrap_or(now + 60_000),
        )
    } else {
        None
    }
}
fn backoff(state: &Value, project: &Project) -> Result<()> {
    let inbox = state["inboxes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["repositoryId"] == project.repository.repository_id);
    if let Some(ms) = inbox
        .and_then(|i| i["retryAtMs"].as_i64())
        .filter(|ms| *ms > now_ms())
    {
        return Err(remote_error(RemoteError::RateLimited {
            retry_after_seconds: None,
            reset_at: Some((ms as u64).div_ceil(1000)),
        }));
    }
    Ok(())
}

impl Session {
    fn observe(
        &mut self,
        project: &Project,
        mode: &str,
        sources: &[IssueSource],
        retry: Option<i64>,
    ) -> Result<Value> {
        let mut params = json!({"mode":mode,"repositoryId":project.repository.repository_id,"projectRevision":project.revision,"sources":sources});
        if let Some(at) = retry {
            params["retryAtMs"] = json!(at);
        }
        self.rpc("github/sync", params)
    }
    fn unavailable(&mut self, project: &Project, error: RemoteError) -> Problem {
        let _ = self.observe(project, "unavailable", &[], retry_at(error));
        remote_error(error)
    }

    pub(super) fn read_issue(
        &mut self,
        state: &Value,
        project: &Project,
        repo: &Repository,
        number: u64,
    ) -> Result<IssuePreview> {
        backoff(state, project)?;
        let issue = remote::issue(repo, number).map_err(|err| {
            // A rejected new reference says nothing about the availability
            // of an existing inbox. A missing known source still fails closed.
            if matches!(err, RemoteError::PullRequest | RemoteError::IssueNotFound)
                && !known_number(state, &repo.repository_id, number)
            {
                remote_error(err)
            } else {
                self.unavailable(project, err)
            }
        })?;
        if !project.matches(&issue.source) {
            return Err(self.unavailable(project, RemoteError::IdentityChanged));
        }
        self.observe(
            project,
            "observe",
            std::slice::from_ref(&issue.source),
            None,
        )?;
        Ok(issue)
    }

    pub(super) fn inbox(&mut self, args: &Value, state: &Value) -> Result<Value> {
        let name = required(args, "repository")?;
        let project = projects(state)?
            .into_iter()
            .find(|p| p.enabled && p.repository.full_name.eq_ignore_ascii_case(name))
            .ok_or_else(|| invalid("请先启用指定仓库"))?;
        backoff(state, &project)?;
        let (rows, titles) =
            read_snapshot(state, &project).map_err(|err| self.unavailable(&project, err))?;
        let mut out = self.observe(&project, "complete", &rows, None)?;
        out["issues"] = Value::Array(titles);
        Ok(out)
    }
}

fn known_number(state: &Value, repository: &str, number: u64) -> bool {
    let matches = |s: &Value| s["repositoryId"] == repository && s["number"] == number;
    state["bindings"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|b| b["detached"] == false && matches(&b["source"]))
        || state["inboxes"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|b| b["sources"].as_array().into_iter().flatten())
            .any(matches)
}

fn read_snapshot(
    state: &Value,
    project: &Project,
) -> std::result::Result<(Vec<IssueSource>, Vec<Value>), RemoteError> {
    let start = Instant::now();
    let repo = &project.repository;
    let mut by_number = BTreeMap::new();
    let mut titles = vec![];
    for row in remote::inbox(repo)? {
        if !project.matches(&row.source) {
            return Err(RemoteError::IdentityChanged);
        }
        titles.push(json!({"source":row.source,"title":row.title}));
        by_number.insert(row.source.number, row.source);
    }
    // Bound tickets need not have the label. A missing listing alone cannot
    // distinguish a closed issue, removed label, transfer or revoked access.
    for binding in state["bindings"].as_array().into_iter().flatten() {
        if binding["detached"] != false || binding["source"]["repositoryId"] != repo.repository_id {
            continue;
        }
        let old = known_source(binding).map_err(|_| RemoteError::Incomplete)?;
        if let Some(current) = by_number.get(&old.number) {
            if !current.same_identity(&old) {
                return Err(RemoteError::IdentityChanged);
            }
        } else {
            if start.elapsed() >= Duration::from_secs(120) {
                return Err(RemoteError::Timeout);
            }
            let issue = remote::issue(repo, old.number)?;
            if !project.matches(&issue.source) || !issue.source.same_identity(&old) {
                return Err(RemoteError::IdentityChanged);
            }
            // A ready item omitted from the filtered listing signals a
            // concurrent change. Retry a complete read instead of advancing.
            if issue.source.ready && issue.source.open {
                return Err(RemoteError::Incomplete);
            }
            by_number.insert(old.number, issue.source);
        }
    }
    Ok((by_number.into_values().collect(), titles))
}
