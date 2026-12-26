use super::*;
use serde_json::json;

const REPO: &str = "repos/acme/app";
const ISSUE: &str = "repos/acme/app/issues/42";
const PAGE1: &str = "repos/acme/app/issues?state=open&labels=omt%3Aready&per_page=100&page=1";
const PAGE2: &str = "repos/acme/app/issues?state=open&labels=omt%3Aready&per_page=100&page=2";
const NEXT: &str = r#"<https://api.github.com/repositories/9/issues?labels=omt%3Aready&state=open&page=2&per_page=100>; rel="next""#;

fn fixture<const N: usize>(
    steps: [(&'static str, Result<Response, RemoteError>); N],
) -> Client<impl FnMut(&str) -> Result<Response, RemoteError>> {
    let mut steps = steps.into_iter();
    Client(move |path: &str| {
        let (expected, response) = steps.next().expect("unexpected extra GET");
        assert_eq!(path, expected);
        response
    })
}

fn page(body: Value, link: &str) -> Result<Response, RemoteError> {
    let header = if link.is_empty() {
        String::new()
    } else {
        format!("LiNk: {link}\r\n")
    };
    let wire = format!("HTTP/2.0 200 OK\nContent-Type: application/json\r\n{header}\r\n{body}");
    Response::parse(wire.into_bytes(), Some(0))
}

fn repo() -> Repository {
    Repository {
        repository_id: "9".into(),
        full_name: "acme/app".into(),
        private: false,
    }
}

fn metadata() -> Result<Response, RemoteError> {
    page(
        json!({"id":9, "full_name":"acme/app", "private":true, "fork":true, "parent":{"id":7}}),
        "",
    )
}

fn row(n: u64) -> Value {
    json!({
        "id":9007199254740993u64 + n,
        "number":n, "state":"open", "labels":[{"name":"omt:ready"}],
        "title":"Fix issue", "body":"/omt run old", "comments":99,
        "repository_url":"https://api.github.com/repos/acme/app",
        "html_url":format!("https://github.com/acme/app/issues/{n}")
    })
}

fn preview(value: Value) -> Result<IssuePreview, RemoteError> {
    fixture([(REPO, metadata()), (ISSUE, page(value, ""))]).issue(&repo(), 42)
}

#[test]
fn rejects_unsafe_input_before_starting_gh() {
    let mut client = fixture([]);
    assert_eq!(
        client.repository("a/b/../evil").unwrap_err(),
        RemoteError::InvalidInput
    );
    assert_eq!(
        client.issue(&repo(), 0).unwrap_err(),
        RemoteError::InvalidInput
    );
    let mut invalid = repo();
    invalid.repository_id = "0".into();
    assert_eq!(
        client.inbox(&invalid).unwrap_err(),
        RemoteError::InvalidInput
    );
}

#[test]
fn hash_covers_only_title_and_body_and_debug_never_includes_source() {
    let original = preview(row(42)).unwrap();
    assert_eq!(original.source.repository_id, "9");
    assert_eq!(original.source.issue_id, "9007199254741035");
    assert!(original.source.private && original.source.open && original.source.ready);
    assert_eq!(
        original.source.content_hash,
        "c496b00aeb18281aab5757a6257bb5dacde5480578653a3138efdf56ec474351"
    );
    assert_eq!(format!("{original:?}"), "IssuePreview { .. }");
    let mut data = row(42);
    data["updated_at"] = json!("later");
    data["comments"] = json!(10);
    data["labels"] = json!([]);
    data["state"] = json!("closed");
    let changed = preview(data.clone()).unwrap();
    assert!(!changed.source.open && !changed.source.ready);
    assert_eq!(changed.source.content_hash, original.source.content_hash);
    data["title"] = json!("different");
    assert_ne!(
        preview(data.clone()).unwrap().source.content_hash,
        original.source.content_hash
    );
    data["title"] = json!("Fix issue");
    data["body"] = Value::Null;
    let empty = preview(data).unwrap();
    assert!(empty.body.is_empty());
    assert_ne!(empty.source.content_hash, original.source.content_hash);
}

#[test]
fn rename_requires_stable_id_and_fork_cannot_substitute_upstream() {
    let mut old = repo();
    old.full_name = "acme/previous".into();
    let renamed = fixture([
        ("repos/acme/previous", metadata()),
        (REPO, metadata()),
        (ISSUE, page(row(42), "")),
    ])
    .issue(&old, 42)
    .unwrap();
    assert_eq!(renamed.source.repository, "acme/app");
    let mut upstream = repo();
    upstream.repository_id = "7".into();
    assert_eq!(
        fixture([(REPO, metadata())])
            .issue(&upstream, 42)
            .unwrap_err(),
        RemoteError::IdentityChanged
    );
    let reassigned = page(json!({"id":10,"full_name":"acme/app","private":false}), "");
    assert_eq!(
        fixture([("repos/acme/previous", metadata()), (REPO, reassigned)])
            .issue(&old, 42)
            .unwrap_err(),
        RemoteError::IdentityChanged
    );
}

#[test]
fn reject_transfers_pr_and_missing_or_malformed_issue_fields() {
    for (key, bad, expected) in [
        (
            "repository_url",
            json!("https://api.github.com/repos/acme/new"),
            RemoteError::IdentityChanged,
        ),
        (
            "html_url",
            json!("https://github.com/acme/new/issues/42"),
            RemoteError::IdentityChanged,
        ),
        ("repository_id", json!(7), RemoteError::IdentityChanged),
        (
            "repository",
            json!({"id":7,"full_name":"acme/app","private":true}),
            RemoteError::IdentityChanged,
        ),
        (
            "url",
            json!("https://api.github.com/repos/acme/app/issues/43"),
            RemoteError::IdentityChanged,
        ),
        ("number", json!(43), RemoteError::IdentityChanged),
        ("pull_request", Value::Null, RemoteError::PullRequest),
        ("id", json!(0), RemoteError::InvalidResponse),
        ("labels", json!([{}]), RemoteError::InvalidResponse),
        (
            "labels",
            Value::Array(vec![json!({"name":"tag"}); 101]),
            RemoteError::InvalidResponse,
        ),
        ("state", json!("unknown"), RemoteError::InvalidResponse),
        ("body", json!(42), RemoteError::InvalidResponse),
    ] {
        let mut invalid = row(42);
        invalid[key] = bad;
        assert_eq!(preview(invalid).unwrap_err(), expected);
    }
    let mut incomplete = row(42);
    incomplete.as_object_mut().unwrap().remove("body");
    assert_eq!(
        preview(incomplete).unwrap_err(),
        RemoteError::InvalidResponse
    );
}

#[test]
fn inbox_follows_numbered_links_and_reconciles_duplicate_rows() {
    let mut pr = row(3);
    pr["pull_request"] = json!({});
    let mut closed = row(4);
    closed["state"] = json!("closed");
    let mut removed = row(5);
    removed["labels"] = json!([]);
    let previous = r#"<https://api.github.com/repos/acme/app/issues?page=1>; rel="prev""#;
    let candidates = fixture([
        (REPO, metadata()),
        (PAGE1, page(json!([row(2), pr, closed, row(5)]), NEXT)),
        (PAGE2, page(json!([row(2), removed]), previous)),
    ])
    .inbox(&repo())
    .unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].source.number, 2);
    assert!(fixture([(REPO, metadata()), (PAGE1, page(json!([]), ""))])
        .inbox(&repo())
        .unwrap()
        .is_empty());
}

#[test]
fn unsafe_missing_skipped_or_partial_pages_never_return_a_prefix() {
    for link in [
        NEXT.replace("api.github.com", "api.github.com.evil"),
        NEXT.replace("repositories/9", "repositories/12"),
        NEXT.replace("page=2", "page=1"),
        NEXT.replace("page=2", "page=3"),
        NEXT.replace("page=2", "page=2&page=3"),
        NEXT.replace("open", "all"),
        NEXT.replace("omt%3Aready", "other"),
        NEXT.replace("next", "last"),
        NEXT.replace("next", "unknown"),
    ] {
        let mut client = fixture([(REPO, metadata()), (PAGE1, page(json!([row(1)]), &link))]);
        assert_eq!(client.inbox(&repo()).unwrap_err(), RemoteError::Incomplete);
    }
    let promised =
        format!(r#"{NEXT}, <https://api.github.com/repositories/9/issues?page=3>; rel="last""#);
    for lost in [
        Err(RemoteError::Unavailable),
        Err(RemoteError::RateLimited {
            retry_after_seconds: Some(10),
            reset_at: None,
        }),
        page(json!([]), ""),
        page(json!([row(2)]), ""),
    ] {
        let mut client = fixture([
            (REPO, metadata()),
            (PAGE1, page(json!([row(1)]), &promised)),
            (PAGE2, lost),
        ]);
        assert!(client.inbox(&repo()).is_err());
    }
    let partial = Response {
        link: None,
        body: "[{".into(),
    };
    let mut client = fixture([
        (REPO, metadata()),
        (PAGE1, page(json!([row(1)]), NEXT)),
        (PAGE2, Ok(partial)),
    ]);
    assert_eq!(
        client.inbox(&repo()).unwrap_err(),
        RemoteError::InvalidResponse
    );
}

#[test]
fn rejects_length_mismatch_and_identity_collisions() {
    let partial = b"HTTP/2 200\r\nContent-Length: 100\r\n\r\n[]";
    assert_eq!(
        Response::parse(partial.to_vec(), Some(0)).err(),
        Some(RemoteError::Incomplete)
    );
    for (first, second) in [(1, 2), (1, 1)] {
        let mut duplicate = row(second);
        duplicate["id"] = if first != second {
            row(first)["id"].clone()
        } else {
            json!(2)
        };
        let mut client = fixture([
            (REPO, metadata()),
            (PAGE1, page(json!([row(first), duplicate]), "")),
        ]);
        assert_eq!(
            client.inbox(&repo()).unwrap_err(),
            RemoteError::IdentityChanged
        );
    }
}

#[test]
fn http_status_and_cli_failures_never_leak_diagnostics() {
    for (status, headers, error) in [
        (401, "", RemoteError::Authentication),
        (403, "", RemoteError::Forbidden),
        (404, "", RemoteError::NotFound),
        (
            403,
            "X-Ratelimit-Remaining: 0\nX-RateLimit-Reset: 1234\n",
            RemoteError::RateLimited {
                retry_after_seconds: None,
                reset_at: Some(1234),
            },
        ),
        (
            429,
            "Retry-After: 40\n",
            RemoteError::RateLimited {
                retry_after_seconds: Some(40),
                reset_at: None,
            },
        ),
        (206, "", RemoteError::Incomplete),
        (200, "", RemoteError::Unavailable),
    ] {
        let wire = format!("HTTP/1.1 {status} Error\n{headers}\nsecret");
        let failure = Response::parse(wire.into_bytes(), Some(1)).err().unwrap();
        assert_eq!(failure, error);
        assert!(!format!("{failure:?} {failure}").contains("secret"));
        if status == 429 {
            assert!(failure.to_string().contains("40s"));
        }
    }
    assert_eq!(
        Response::parse(vec![], Some(4)).err(),
        Some(RemoteError::Authentication)
    );
    for malformed in [
        b"secret".to_vec(),
        vec![0xff],
        b"HTTP/2 200\nheader\n\n{}".to_vec(),
    ] {
        assert_eq!(
            Response::parse(malformed, Some(0)).err(),
            Some(RemoteError::InvalidResponse)
        );
    }
}

#[test]
fn rate_limit_deadlines_use_delay_then_reset_then_a_minute() {
    let deadline = |retry_after_seconds, reset_at| {
        RemoteError::RateLimited {
            retry_after_seconds,
            reset_at,
        }
        .retry_at_ms(10_500)
    };
    assert_eq!(deadline(Some(5), Some(45)), Some(15_500));
    assert_eq!(deadline(None, Some(45)), Some(45_000));
    assert_eq!(deadline(None, Some(10)), Some(70_500));
    assert_eq!(deadline(None, None), Some(70_500));
    assert_eq!(deadline(Some(u64::MAX), None), Some(i64::MAX));
    assert_eq!(RemoteError::Forbidden.retry_at_ms(10_500), None);
}

#[test]
fn missing_issue_workers_stop_on_failure_and_keep_the_longest_backoff() {
    let missing = vec![preview(row(42)).unwrap().source; 50];
    let calls = AtomicUsize::new(0);
    let end = Instant::now() + Duration::from_secs(5);
    let limited = |seconds| RemoteError::RateLimited {
        retry_after_seconds: Some(seconds),
        reset_at: None,
    };
    let result = fetch_missing(&missing, |_| {
        let index = calls.fetch_add(1, Ordering::SeqCst);
        // Hold the first requests until the pool fills. No new request may
        // start after these failures, regardless of worker completion order.
        while calls.load(Ordering::SeqCst) < ISSUE_WORKERS {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        Err(match index {
            0 => limited(5),
            1 => RemoteError::Timeout,
            2 => limited(60),
            _ => RemoteError::Incomplete,
        })
    });
    assert_eq!(result, Err(limited(60)));
    assert_eq!(calls.load(Ordering::SeqCst), ISSUE_WORKERS);
}

#[test]
fn expired_inbox_deadline_covers_missing_issues_and_final_repository_check() {
    let expired = Instant::now();
    let known = [preview(row(42)).unwrap().source];
    for missing in [&known[..], &[]] {
        let read = InboxRead {
            repo: repo(),
            deadline: expired,
        };
        assert_eq!(read.finish(missing), Err(RemoteError::Timeout));
    }
}

#[test]
fn command_is_fixed_read_only_noninteractive_and_uncached() {
    let cmd = gh_command("gh".as_ref(), ISSUE);
    assert_eq!(cmd.get_program(), "gh");
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        [
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "--include",
            "--cache",
            "0s",
            ISSUE
        ]
    );
    let keys = cmd.get_envs().map(|(k, _)| k).collect::<Vec<_>>();
    for safe in ["GH_PROMPT_DISABLED", "GH_NO_UPDATE_NOTIFIER", "NO_COLOR"] {
        assert!(keys.contains(&safe.as_ref()));
    }
    for removed in [
        "GH_HOST",
        "GH_DEBUG",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "CLICOLOR_FORCE",
        "GH_FORCE_TTY",
    ] {
        assert!(!keys.contains(&removed.as_ref()));
    }
}

#[test]
fn subprocess_drains_stdout_and_aborts_on_timeout_and_size_limit() {
    fn stub(program: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        cmd
    }
    let ok = run(
        stub("/usr/bin/printf", &["HTTP/2 200 OK\n\n[]"]),
        Instant::now() + TIMEOUT,
    )
    .unwrap();
    assert_eq!(ok.body, "[]");
    let start = Instant::now();
    let deadline = start + Duration::from_millis(50);
    assert_eq!(
        run(stub("/bin/sleep", &["10"]), deadline).err(),
        Some(RemoteError::Timeout)
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(
        run(stub("/usr/bin/printf", &["HTTP/2 200 OK\n\n[]"]), deadline).err(),
        Some(RemoteError::Timeout)
    );
    assert_eq!(
        run(stub("/usr/bin/yes", &[]), Instant::now() + TIMEOUT).err(),
        Some(RemoteError::TooLarge)
    );
}
