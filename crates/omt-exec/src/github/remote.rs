//! Manual, read-only GitHub.com access. The only command is a structured
//! `gh api` GET. Response text, headers and subprocess diagnostics are private.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::{cli_canceled, sha256_hex, wait_output};
use omt_domain::github::{validate_repository, IssueSource, Repository};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 100;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
const MAX_INBOX: usize = 64 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const INBOX_TIMEOUT: Duration = Duration::from_secs(120);
const ISSUE_WORKERS: usize = 4;

/// Untrusted, transient display data. Only `source` is suitable for storage.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuePreview {
    pub source: IssueSource,
    pub title: String,
    pub body: String,
}

impl fmt::Debug for IssuePreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuePreview").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteError {
    InvalidInput,
    Canceled,
    Unavailable,
    Timeout,
    TooLarge,
    InvalidResponse,
    Authentication,
    Forbidden,
    NotFound,
    /// The project identity was just checked. Only the numbered resource
    /// is missing, so a typo need not invalidate an unrelated assignment.
    IssueNotFound,
    RateLimited {
        retry_after_seconds: Option<u64>,
        reset_at: Option<u64>,
    },
    IdentityChanged,
    PullRequest,
    Incomplete,
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl RemoteError {
    /// Convert GitHub's delay or Unix reset time to the inbox deadline.
    pub(super) fn retry_at_ms(self, now: i64) -> Option<i64> {
        let Self::RateLimited {
            retry_after_seconds,
            reset_at,
        } = self
        else {
            return None;
        };
        let millis = |s: u64| i64::try_from(s).unwrap_or(i64::MAX).saturating_mul(1000);
        Some(
            retry_after_seconds
                .map(|s| now.saturating_add(millis(s)))
                .or_else(|| reset_at.map(millis))
                .filter(|at| *at > now)
                .unwrap_or_else(|| now.saturating_add(60_000)),
        )
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput => "GITHUB_INVALID_INPUT",
            Self::Canceled => "CANCELED",
            Self::Unavailable => "GITHUB_UNAVAILABLE",
            Self::Timeout => "GITHUB_TIMEOUT",
            Self::TooLarge => "GITHUB_TOO_LARGE",
            Self::InvalidResponse => "GITHUB_INVALID_RESPONSE",
            Self::Authentication => "GITHUB_AUTH_REQUIRED",
            Self::Forbidden => "GITHUB_FORBIDDEN",
            Self::NotFound | Self::IssueNotFound => "GITHUB_NOT_FOUND",
            Self::RateLimited { .. } => "GITHUB_RATE_LIMITED",
            Self::IdentityChanged => "GITHUB_IDENTITY_CHANGED",
            Self::PullRequest => "GITHUB_PULL_REQUEST",
            Self::Incomplete => "GITHUB_INCOMPLETE",
        }
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())?;
        match self {
            Self::RateLimited {
                retry_after_seconds: Some(secs),
                ..
            } => write!(f, " (retry after {secs}s)"),
            Self::RateLimited {
                reset_at: Some(unix),
                ..
            } => write!(f, " (reset at Unix time {unix})"),
            Self::RateLimited { .. } => f.write_str(" (retry after at least 60s)"),
            Self::NotFound | Self::IssueNotFound => f.write_str(" (unavailable or not visible)"),
            _ => Ok(()),
        }
    }
}

impl std::error::Error for RemoteError {}

pub fn repository(full_name: &str) -> Result<Repository, RemoteError> {
    Client(get).repository(full_name)
}

pub fn issue(repo: &Repository, number: u64) -> Result<IssuePreview, RemoteError> {
    Client(get).issue(repo, number)
}

pub fn inbox(repo: &Repository) -> Result<Vec<IssuePreview>, RemoteError> {
    let deadline = Instant::now() + INBOX_TIMEOUT;
    Client(|path: &str| get_until(path, deadline)).inbox(repo)
}

struct Client<F>(F);

#[derive(Deserialize)]
struct ApiRepository {
    id: u64,
    full_name: String,
    private: bool,
}

impl ApiRepository {
    fn checked(self) -> Result<Repository, RemoteError> {
        // A fork is its own repository. Never use parent/source metadata.
        let repo = Repository {
            repository_id: self.id.to_string(),
            full_name: self.full_name,
            private: self.private,
        };
        repo.validate().map_err(|_| RemoteError::InvalidResponse)?;
        Ok(repo)
    }
}

impl<F: FnMut(&str) -> Result<Response, RemoteError>> Client<F> {
    fn repository(&mut self, full_name: &str) -> Result<Repository, RemoteError> {
        validate_repository(full_name).map_err(|_| RemoteError::InvalidInput)?;
        let mut fetch = |name: &str| {
            (self.0)(&format!("repos/{name}"))?
                .json::<ApiRepository>()?
                .checked()
        };
        let repo = fetch(full_name)?;
        if !repo.full_name.eq_ignore_ascii_case(full_name) {
            // gh follows redirects. Verify a returned canonical name by ID
            // before accepting a rename. Never follow a response URL.
            let canonical = fetch(&repo.full_name)?;
            if canonical != repo {
                return Err(RemoteError::IdentityChanged);
            }
        }
        Ok(repo)
    }

    fn current(&mut self, expected: &Repository) -> Result<Repository, RemoteError> {
        expected.validate().map_err(|_| RemoteError::InvalidInput)?;
        let current = self.repository(&expected.full_name)?;
        if current.repository_id != expected.repository_id {
            return Err(RemoteError::IdentityChanged);
        }
        Ok(current)
    }

    fn issue(&mut self, repo: &Repository, number: u64) -> Result<IssuePreview, RemoteError> {
        if number == 0 {
            return Err(RemoteError::InvalidInput);
        }
        let repo = self.current(repo)?;
        self.numbered_issue(&repo, number)
    }

    fn numbered_issue(
        &mut self,
        repo: &Repository,
        number: u64,
    ) -> Result<IssuePreview, RemoteError> {
        if number == 0 {
            return Err(RemoteError::InvalidInput);
        }
        let res =
            (self.0)(&format!("repos/{}/issues/{number}", repo.full_name)).map_err(
                |e| match e {
                    RemoteError::NotFound => RemoteError::IssueNotFound,
                    e => e,
                },
            )?;
        let row: ApiIssue = res.json()?;
        if row.number != number {
            return Err(RemoteError::IdentityChanged);
        }
        row.preview(repo)
    }

    fn inbox(&mut self, repo: &Repository) -> Result<Vec<IssuePreview>, RemoteError> {
        let repo = self.current(repo)?;
        self.listed(&repo)
    }

    fn listed(&mut self, repo: &Repository) -> Result<Vec<IssuePreview>, RemoteError> {
        let mut last = None;
        let mut bytes = 0;
        let mut by_id = BTreeMap::new();
        let mut numbers = BTreeMap::new();
        for page in 1..=MAX_PAGES {
            let path = format!(
                "repos/{}/issues?state=open&labels=omt%3Aready&per_page={PAGE_SIZE}&page={page}",
                repo.full_name
            );
            let res = (self.0)(&path)?;
            bytes += res.body.len();
            if bytes > MAX_INBOX {
                return Err(RemoteError::TooLarge);
            }
            let more = pagination(repo, res.link.as_deref(), page, &mut last)?;
            let rows: Vec<ApiIssue> = res.json()?;
            if rows.len() > PAGE_SIZE || (rows.is_empty() && (more || page != 1)) {
                return Err(RemoteError::Incomplete);
            }
            for row in rows {
                if row.pull_request {
                    continue;
                }
                let preview = row.preview(repo)?;
                let source = &preview.source;
                let id = source.issue_id.clone();
                if numbers
                    .insert(source.number, id.clone())
                    .is_some_and(|prev| prev != id)
                    || by_id
                        .get(&id)
                        .is_some_and(|prev: &IssuePreview| prev.source.number != source.number)
                {
                    return Err(RemoteError::IdentityChanged);
                }
                // A repeated row can lose its label or close between pages.
                by_id.insert(id, preview);
            }
            if !more {
                return Ok(by_id
                    .into_values()
                    .filter(|p| p.source.open && p.source.ready)
                    .collect());
            }
        }
        Err(RemoteError::Incomplete)
    }
}

/// An inbox read pins the canonical repository and one budget across the
/// listing, the linked issues it omitted, and the final metadata check.
pub(super) struct InboxRead {
    repo: Repository,
    deadline: Instant,
}

impl InboxRead {
    pub(super) fn begin(expected: &Repository) -> Result<(Self, Vec<IssuePreview>), RemoteError> {
        let deadline = Instant::now() + INBOX_TIMEOUT;
        let mut client = Client(|path: &str| get_until(path, deadline));
        let repo = client.current(expected)?;
        if repo.private != expected.private {
            return Err(RemoteError::IdentityChanged);
        }
        let listed = client.listed(&repo)?;
        Ok((Self { repo, deadline }, listed))
    }

    pub(super) fn finish(self, missing: &[IssueSource]) -> Result<Vec<IssueSource>, RemoteError> {
        let get = |path: &str| get_until(path, self.deadline);
        let rows = fetch_missing(missing, |old| {
            let source = Client(get).numbered_issue(&self.repo, old.number)?.source;
            if !source.same_identity(old) {
                return Err(RemoteError::IdentityChanged);
            }
            // An open, ready issue absent from the listing means the read raced a change.
            if source.ready && source.open {
                return Err(RemoteError::Incomplete);
            }
            Ok(source)
        })?;
        if Client(get).current(&self.repo)? != self.repo {
            return Err(RemoteError::IdentityChanged);
        }
        if Instant::now() >= self.deadline {
            return Err(RemoteError::Timeout);
        }
        Ok(rows)
    }
}

fn fetch_missing(
    missing: &[IssueSource],
    fetch: impl Fn(&IssueSource) -> Result<IssueSource, RemoteError> + Sync,
) -> Result<Vec<IssueSource>, RemoteError> {
    if missing.len() <= 1 {
        return missing.iter().map(fetch).collect();
    }
    let next = AtomicUsize::new(0);
    // Stop assigning new GETs on any failure. In-flight requests share the deadline.
    let stop = || next.store(missing.len(), Ordering::Relaxed);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        let mut failures = Vec::new();
        for _ in 0..missing.len().min(ISSUE_WORKERS) {
            let worker = std::thread::Builder::new().spawn_scoped(scope, || {
                let mut rows = Vec::new();
                while let Some(old) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if cli_canceled() {
                        return Err(RemoteError::Canceled);
                    }
                    rows.push(fetch(old).inspect_err(|_| stop())?);
                }
                Ok(rows)
            });
            match worker {
                Ok(worker) => workers.push(worker),
                Err(_) => {
                    stop();
                    failures.push(RemoteError::Unavailable);
                    break;
                }
            }
        }
        let mut rows = Vec::with_capacity(missing.len());
        for worker in workers {
            match worker.join().unwrap_or(Err(RemoteError::Unavailable)) {
                Ok(done) => rows.extend(done),
                Err(err) => failures.push(err),
            }
        }
        // Compare Retry-After and reset times against the same clock after
        // all workers finish. A sibling failure cannot shorten the backoff.
        let now = now_ms();
        failures
            .into_iter()
            .max_by_key(|err| err.retry_at_ms(now))
            .map_or(Ok(rows), Err)
    })
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct ApiIssue {
    id: u64,
    number: u64,
    repository: Option<ApiRepository>,
    repository_id: Option<u64>,
    repository_url: String,
    url: Option<String>,
    html_url: String,
    state: String,
    title: String,
    body: Value,
    labels: Vec<Label>,
    #[serde(default, deserialize_with = "present")]
    pull_request: bool,
}

// Even a null pull_request field must not turn a PR into an issue.
fn present<'de, D: serde::Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(de).map(|_| true)
}

impl ApiIssue {
    fn preview(self, repo: &Repository) -> Result<IssuePreview, RemoteError> {
        if self.pull_request {
            return Err(RemoteError::PullRequest);
        }
        let body = match self.body {
            Value::String(text) => text,
            Value::Null => String::new(),
            _ => return Err(RemoteError::InvalidResponse),
        };
        if self.title.trim().is_empty()
            || self.title.len() > 4096
            || body.len() > 512 * 1024
            || self.labels.len() > 100
            || self
                .labels
                .iter()
                .any(|l| l.name.is_empty() || l.name.len() > 256)
        {
            return Err(RemoteError::InvalidResponse);
        }
        let content =
            serde_json::to_vec(&[&self.title, &body]).map_err(|_| RemoteError::InvalidResponse)?;
        let source = IssueSource {
            repository_id: repo.repository_id.clone(),
            issue_id: self.id.to_string(),
            repository: repo.full_name.clone(),
            number: self.number,
            open: match self.state.as_str() {
                "open" => true,
                "closed" => false,
                _ => return Err(RemoteError::InvalidResponse),
            },
            ready: self.labels.iter().any(|l| l.name == "omt:ready"),
            private: repo.private,
            content_hash: sha256_hex(&content),
        };
        source
            .validate()
            .map_err(|_| RemoteError::InvalidResponse)?;
        let api = format!("https://api.github.com/repos/{}", repo.full_name);
        if self.repository_url != api
            || self.html_url != source.url()
            || self
                .url
                .is_some_and(|url| url != format!("{api}/issues/{}", source.number))
            || self
                .repository_id
                .is_some_and(|id| id.to_string() != repo.repository_id)
            || self
                .repository
                .map(ApiRepository::checked)
                .transpose()?
                .as_ref()
                .is_some_and(|r| r != repo)
        {
            return Err(RemoteError::IdentityChanged);
        }
        Ok(IssuePreview {
            source,
            title: self.title,
            body,
        })
    }
}

// Only consume page numbers. Every subsequent request is rebuilt locally with
// the same owner, repository, state, label and page size as the initial one.
fn link_page(repo: &Repository, url: &str) -> Result<usize, RemoteError> {
    let (path, query) = url.split_once('?').ok_or(RemoteError::Incomplete)?;
    if path != format!("https://api.github.com/repos/{}/issues", repo.full_name)
        && path
            != format!(
                "https://api.github.com/repositories/{}/issues",
                repo.repository_id
            )
    {
        return Err(RemoteError::Incomplete);
    }
    let mut page = None;
    let mut params = BTreeMap::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').ok_or(RemoteError::Incomplete)?;
        if params.insert(key, value).is_some() {
            return Err(RemoteError::Incomplete);
        }
        match (key, value) {
            ("page", n) if !n.starts_with('0') && n.bytes().all(|c| c.is_ascii_digit()) => {
                page = n.parse().ok();
            }
            ("state", "open") | ("labels", "omt%3Aready" | "omt%3aready" | "omt:ready") => (),
            ("per_page", size) if size == PAGE_SIZE.to_string() => (),
            _ => return Err(RemoteError::Incomplete),
        }
    }
    page.filter(|n| *n <= MAX_PAGES)
        .ok_or(RemoteError::Incomplete)
}

fn pagination(
    repo: &Repository,
    link: Option<&str>,
    page: usize,
    last: &mut Option<usize>,
) -> Result<bool, RemoteError> {
    let mut relations = BTreeMap::new();
    if let Some(header) = link {
        for part in header.split(',') {
            let (url, rel) = part
                .trim()
                .strip_prefix('<')
                .and_then(|p| p.split_once(">;"))
                .ok_or(RemoteError::Incomplete)?;
            let target = link_page(repo, url)?;
            let rel = rel.trim();
            if relations.insert(rel, target).is_some() {
                return Err(RemoteError::Incomplete);
            }
            match rel {
                "rel=\"next\"" if target == page + 1 => (),
                "rel=\"prev\"" if target == page - 1 => (),
                "rel=\"first\"" if target == 1 => (),
                "rel=\"last\"" if target >= page && last.is_none_or(|n| n == target) => {
                    *last = Some(target);
                }
                _ => return Err(RemoteError::Incomplete),
            }
        }
    }
    let more = relations.contains_key("rel=\"next\"");
    if last.is_some_and(|n| more != (page < n)) {
        return Err(RemoteError::Incomplete);
    }
    Ok(more)
}

struct Response {
    link: Option<String>,
    body: String,
}

impl Response {
    fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, RemoteError> {
        serde_json::from_str(&self.body).map_err(|_| RemoteError::InvalidResponse)
    }

    fn parse(output: Vec<u8>, exit: Option<i32>) -> Result<Self, RemoteError> {
        if exit == Some(4) {
            return Err(RemoteError::Authentication);
        }
        if output.is_empty() && exit != Some(0) {
            return Err(RemoteError::Unavailable);
        }
        let text = String::from_utf8(output).map_err(|_| RemoteError::InvalidResponse)?;
        // gh uses LF for the status line and may use CRLF for headers.
        let (status, mut rest) = text.split_once('\n').ok_or(RemoteError::InvalidResponse)?;
        let mut words = status.split_ascii_whitespace();
        if !matches!(
            words.next(),
            Some("HTTP/1.1" | "HTTP/2" | "HTTP/2.0" | "HTTP/3.0")
        ) {
            return Err(RemoteError::InvalidResponse);
        }
        let code = words.next().ok_or(RemoteError::InvalidResponse)?;
        let mut link = None;
        let mut retry_after_seconds = None;
        let mut reset_at = None;
        let mut exhausted = false;
        let mut content_length = None;
        loop {
            let (line, tail) = rest.split_once('\n').ok_or(RemoteError::InvalidResponse)?;
            rest = tail;
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or(RemoteError::InvalidResponse)?;
            if name.is_empty() || name.bytes().any(|c| !c.is_ascii_graphic()) {
                return Err(RemoteError::InvalidResponse);
            }
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "link" if link.is_some() => return Err(RemoteError::Incomplete),
                "link" => link = Some(value.to_owned()),
                "retry-after" => retry_after_seconds = value.parse().ok(),
                "x-ratelimit-reset" => reset_at = value.parse().ok(),
                "x-ratelimit-remaining" => exhausted = value == "0",
                "content-length" if content_length.is_some() => {
                    return Err(RemoteError::Incomplete)
                }
                "content-length" => {
                    content_length = Some(
                        value
                            .parse::<usize>()
                            .map_err(|_| RemoteError::InvalidResponse)?,
                    )
                }
                _ => (),
            }
        }
        match code {
            "200" if content_length.is_some_and(|n| n != rest.len()) => {
                Err(RemoteError::Incomplete)
            }
            "200" if exit == Some(0) => Ok(Response {
                link,
                body: rest.to_owned(),
            }),
            "401" => Err(RemoteError::Authentication),
            "429" | "403"
                if code == "429"
                    || exhausted
                    || retry_after_seconds.is_some()
                    || rest.to_ascii_lowercase().contains("rate limit") =>
            {
                Err(RemoteError::RateLimited {
                    retry_after_seconds,
                    reset_at,
                })
            }
            "403" => Err(RemoteError::Forbidden),
            "404" | "410" => Err(RemoteError::NotFound),
            "206" => Err(RemoteError::Incomplete),
            "200" | "500" | "502" | "503" | "504" => Err(RemoteError::Unavailable),
            _ => Err(RemoteError::InvalidResponse),
        }
    }
}

fn gh_command(program: &std::ffi::OsStr, path: &str) -> Command {
    let mut command = Command::new(program);
    // Use the user's logged-in gh profile. Do not inspect token variables or
    // inherit host overrides, debug traces, tools, pager commands or caches.
    command.env_clear();
    for key in [
        "PATH",
        "HOME",
        "GH_CONFIG_DIR",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "--include",
            "--cache",
            "0s",
            path,
        ])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_TELEMETRY", "false")
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0);
    command
}

fn get(path: &str) -> Result<Response, RemoteError> {
    get_until(path, Instant::now() + TIMEOUT)
}

fn get_until(path: &str, deadline: Instant) -> Result<Response, RemoteError> {
    if cli_canceled() {
        return Err(RemoteError::Canceled);
    }
    if Instant::now() >= deadline {
        return Err(RemoteError::Timeout);
    }
    // Finder often omits Homebrew from PATH. Preserve an explicitly
    // configured PATH first and never resolve gh from a relative directory.
    let existing = std::env::var("PATH").unwrap_or_default();
    let augmented = omt_harness::harness::augmented_path();
    let search = existing
        .split(':')
        .chain(augmented.split(':'))
        .filter(|s| std::path::Path::new(s).is_absolute())
        .collect::<Vec<_>>()
        .join(":");
    let gh =
        omt_harness::harness::which_binary_in(&search, "gh").ok_or(RemoteError::Unavailable)?;
    let mut command = gh_command(gh.as_os_str(), path);
    command.env("PATH", search);
    run(command, deadline.min(Instant::now() + TIMEOUT))
}

fn run(mut cmd: Command, deadline: Instant) -> Result<Response, RemoteError> {
    if cli_canceled() {
        return Err(RemoteError::Canceled);
    }
    if Instant::now() >= deadline {
        return Err(RemoteError::Timeout);
    }
    let mut child = cmd.spawn().map_err(|_| RemoteError::Unavailable)?;
    let mut collect = || {
        let stdout = child.stdout.take().ok_or(RemoteError::Unavailable)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let mut buf = Vec::new();
                let result = stdout.take(MAX_RESPONSE as u64 + 1).read_to_end(&mut buf);
                let _ = tx.send(result.map(|_| buf));
            })
            .map_err(|_| RemoteError::Unavailable)?;
        let output = wait_output(rx, deadline)
            .ok_or_else(|| {
                if cli_canceled() {
                    RemoteError::Canceled
                } else {
                    RemoteError::Timeout
                }
            })?
            .map_err(|_| RemoteError::Unavailable)?;
        if output.len() > MAX_RESPONSE {
            return Err(RemoteError::TooLarge);
        }
        // EOF alone isn't completion. A hung child can close stdout early.
        loop {
            if cli_canceled() {
                return Err(RemoteError::Canceled);
            }
            if let Some(status) = child.try_wait().map_err(|_| RemoteError::Unavailable)? {
                return Ok((output, status.code()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(RemoteError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(10).min(remaining));
        }
    };
    let (output, exit) = collect().inspect_err(|_| {
        // The child has not been reaped on any error path. Only signal the
        // dedicated process group that we just created, then reap its leader.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
    })?;
    let response = Response::parse(output, exit)?;
    if Instant::now() >= deadline {
        return Err(RemoteError::Timeout);
    }
    Ok(response)
}

#[cfg(test)]
mod tests;
