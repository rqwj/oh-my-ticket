//! Real CLI + daemon; isolated homes and a disposable, GET-only gh fixture.
#![allow(dead_code)]
mod common;
use common::{DaemonProcess, Descriptor, TestCtx};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const GH: &str = r#"#!/bin/sh
set -eu
echo "$*" >> "$HOME/requests"
test "$#" -eq 9
test "$1 $2 $3 $4 $5 $6 $7 $8" = "api --hostname github.com --method GET --include --cache 0s"
test -z "${GH_TOKEN:-}"
if test -e "$HOME/rate-limited" || test -e "$HOME/rate-limited-${9##*/}"; then
  printf 'HTTP/2.0 429 Too Many Requests\r\nRetry-After: 5\r\n\r\n{}'
  exit 1
fi
if test -e "$HOME/offline"; then
  printf 'HTTP/2.0 401 Unauthorized\r\n\r\n{"message":"do-not-leak-secret"}'
  exit 1
fi
if test "$9" = repos/acme/app/issues/99; then
  printf 'HTTP/2.0 404 Not Found\r\n\r\n{}'
  exit 1
fi
printf 'HTTP/2.0 200 OK\r\n\r\n'
case "$9" in
  repos/acme/other) printf '{"id":555,"full_name":"acme/other","private":false}' ;;
  repos/acme/app|repos/acme/renamed) cat "$HOME/repo.json" ;;
  repos/acme/app/issues/42|repos/acme/renamed/issues/42) cat "$HOME/issue.json" ;;
  repos/acme/app/issues/43) cat "$HOME/pr.json" ;;
  repos/acme/app/issues/[0-9]*)
    cat "$HOME/${9##*/}.json"
    if test -f "$HOME/repo-after-${9##*/}.json"; then
      mv "$HOME/repo-after-${9##*/}.json" "$HOME/repo.json"
    fi ;;
  repos/acme/app/issues\?state=open\&labels=omt%3Aready\&per_page=100\&page=1) cat "$HOME/list.json" ;;
  *) exit 2 ;;
esac
"#;

struct Rig {
    _proc: DaemonProcess,
    ctx: TestCtx,
}
impl Rig {
    fn new() -> Self {
        Self::with_context(TestCtx::spawn())
    }
    fn with_context(ctx: TestCtx) -> Self {
        let root = ctx.dir.path();
        fs::write(root.join("gh"), GH).unwrap();
        fs::set_permissions(root.join("gh"), fs::Permissions::from_mode(0o700)).unwrap();
        let proc = DaemonProcess::spawn_with_env(
            &ctx,
            &["--home", ctx.home_str()],
            &[
                ("HOME", root.display().to_string()),
                ("OMT_HOME", ctx.global_home.display().to_string()),
            ],
        );
        let end = Instant::now() + Duration::from_secs(20);
        while Descriptor::read(&ctx.runtime_dir).is_none() {
            assert!(
                Instant::now() < end && proc.is_alive(),
                "daemon startup: {}",
                proc.stderr_text()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let r = Self { _proc: proc, ctx };
        r.fixture("acme/app", 1, "private-instructions");
        r.ok(&["create", "--type", "epic", "--title", "E"]);
        r.ok(&[
            "create",
            "--type",
            "story",
            "--title",
            "S",
            "--parent",
            "EPIC-0001",
        ]);
        r
    }
    fn fixture(&self, name: &str, id: u64, body: &str) {
        let root = self.ctx.dir.path();
        fs::write(
            root.join("repo.json"),
            json!({"id":id,"full_name":name,"private":true}).to_string(),
        )
        .unwrap();
        fs::write(root.join("issue.json"),json!({"id":200,"number":42,"state":"open",
            "title":"private-title\u{001b}[2J","body":body,"labels":[],
            "repository_url":format!("https://api.github.com/repos/{name}"),"html_url":format!("https://github.com/{name}/issues/42")}).to_string()).unwrap();
    }
    fn cmd(&self) -> Command {
        let root = self.ctx.dir.path();
        let mut c = Command::new(env!("CARGO_BIN_EXE_omt"));
        c.current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", format!("{}:/bin:/usr/bin", root.display()))
            .env("GH_TOKEN", "do-not-forward")
            .env("GITHUB_TOKEN", "do-not-forward")
            .env("OMT_HOME", &self.ctx.global_home)
            .env("OMT_RUNTIME_DIR", &self.ctx.runtime_dir)
            .args([
                "--json",
                "--runtime-dir",
                self.ctx.runtime_dir_str(),
                "--home",
                self.ctx.home_str(),
            ]);
        c
    }
    fn ok(&self, args: &[&str]) -> Value {
        success(self.cmd().args(args).output().unwrap())
    }
    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd().args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        String::from_utf8(out.stderr).unwrap()
    }
    fn reviewed(&self, args: &[&str]) -> Value {
        let preview = self.ok(args);
        let receipt = preview["receipt"]
            .as_str()
            .expect("review must return a receipt");
        let mut confirm = args.to_vec();
        confirm.extend(["--confirm", receipt]);
        self.ok(&confirm)
    }
    fn configure(&self) {
        self.configure_at(self.ctx.dir.path())
    }
    fn configure_at(&self, path: &std::path::Path) {
        let mut args = vec![
            "github",
            "configure",
            "acme/app",
            "--parent",
            "STORY-0001",
            "--code-dir",
            path.to_str().unwrap(),
        ];
        let read = self.ok(&args);
        assert!(read["warning"].as_str().unwrap().contains("v5"));
        assert_eq!(self.ok(&["github", "state"])["projects"], json!([]));
        args.extend(["--confirm", read["receipt"].as_str().unwrap()]);
        self.ok(&args);
    }
    fn requests(&self) -> String {
        fs::read_to_string(self.ctx.dir.path().join("requests")).unwrap_or_default()
    }
}
fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.stdout.contains(&0x1b));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn assert_rejection(out: Output, reason: &str, hint: &str) {
    assert!(!out.status.success());
    let problem: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(problem["code"], "CONFLICT");
    assert_eq!(problem["details"], json!({"rule":"github","reason":reason}));
    assert!(problem["message"].as_str().unwrap().contains(hint));
    assert!(!problem.to_string().contains("private-"));
}

#[test]
fn github_missing_ticket_returns_the_daemon_problem() {
    let rig = Rig::new();
    rig.configure();
    let err = rig.fail(&[
        "github",
        "preview",
        "acme/app#42",
        "--ticket",
        "TICKET-9999",
    ]);
    let problem: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(problem["code"], "NOT_FOUND");
    assert_eq!(
        problem["details"],
        json!({"kind":"node","id":"TICKET-9999"})
    );
    assert!(!err.contains("private-instructions"));
}

#[test]
fn github_lost_confirmation_reply_keeps_the_transport_phase() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};

    let rig = Rig::new();
    rig.configure();
    let preview = rig.ok(&["github", "preview", "acme/app#42"]);
    let descriptor = omt_client::descriptor_path(&rig.ctx.runtime_dir);
    let backend = omt_client::read_descriptor(&rig.ctx.runtime_dir).unwrap();
    let socket = rig.ctx.dir.path().join("drop.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    fs::write(
        &descriptor,
        serde_json::to_vec(&omt_client::Descriptor {
            endpoint: socket.to_str().unwrap().into(),
            ..backend.clone()
        })
        .unwrap(),
    )
    .unwrap();

    // Forward discovery, enrollment and reads. Drop only the response to a
    // successful live write, leaving the real daemon available for inspection.
    let proxy = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut client = BufReader::new(stream.unwrap());
            let mut request = String::new();
            if client.read_line(&mut request).unwrap() == 0 {
                continue; // Endpoint liveness probe.
            }
            let mut daemon = BufReader::new(UnixStream::connect(&backend.endpoint).unwrap());
            for stream in [client.get_ref(), daemon.get_ref()] {
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
            }
            loop {
                daemon.get_mut().write_all(request.as_bytes()).unwrap();
                let mut response = String::new();
                assert!(daemon.read_line(&mut response).unwrap() > 0);
                let rpc: Value = serde_json::from_str(&request).unwrap();
                if rpc["method"] == "github/link" {
                    let result: Value = serde_json::from_str(&response).unwrap();
                    assert_eq!(result["result"]["nodeId"], "TICKET-0001");
                    fs::write(&descriptor, serde_json::to_vec(&backend).unwrap()).unwrap();
                    return;
                }
                client.get_mut().write_all(response.as_bytes()).unwrap();
                request.clear();
                if client.read_line(&mut request).unwrap() == 0 {
                    break;
                }
            }
        }
    });
    let receipt = preview["receipt"].as_str().unwrap();
    let err = rig.fail(&["github", "create", "acme/app#42", "--confirm", receipt]);
    let problem: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(problem["code"], "IO");
    assert_eq!(problem["details"], json!({"transport":true,"phase":"read"}));
    assert!(!err.contains(receipt));
    proxy.join().unwrap();
    assert_eq!(
        rig.ok(&["github", "state"])["bindings"][0]["nodeId"],
        "TICKET-0001"
    );
}

#[test]
fn preview_uses_live_read_only_source_and_guards_confirmation() {
    let rig = Rig::new();
    rig.configure();
    let p = rig.ok(&["github", "preview", "acme/app#42"]);
    let url = rig.ok(&["github", "preview", "https://github.com/acme/app/issues/42"]);
    assert_eq!(p["receipt"], url["receipt"]);
    assert_eq!(p["action"], "create");
    assert_eq!(p["parentId"], "STORY-0001");
    assert_eq!(p["issue"]["body"], "private-instructions");
    assert_eq!(rig.ok(&["github", "state"])["bindings"], json!([]));
    let old = p["receipt"].as_str().unwrap();
    rig.fixture("acme/app", 1, "private-changed");
    rig.fail(&["github", "create", "acme/app#42", "--confirm", old]);
    rig.fail(&["github", "create", "acme/app#42", "--confirm"]);
    assert_eq!(rig.ok(&["github", "state"])["bindings"], json!([]));
    let current = rig.ok(&["github", "preview", "acme/app#42"]);
    let args = [
        "github",
        "create",
        "acme/app#42",
        "--confirm",
        current["receipt"].as_str().unwrap(),
    ];
    let created = rig.ok(&args);
    assert_eq!(created["nodeId"], "TICKET-0001");
    assert_eq!(rig.ok(&args)["nodeId"], created["nodeId"]);
    assert_eq!(
        rig.ok(&["github", "state"])["bindings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let detail = rig.ok(&["show", "TICKET-0001"]);
    assert_eq!(detail["runs"], json!([]));
    for text in [
        "private-instructions",
        "private-title",
        "private-changed",
        "acme/app",
    ] {
        assert!(!detail.to_string().contains(text));
    }
    for entry in fs::read_dir(&rig.ctx.home)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
    {
        let bytes = fs::read(entry.path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("private-title") && !text.contains("private-changed"));
    }
    assert!(rig
        .requests()
        .lines()
        .all(|line| line.starts_with("api --hostname github.com --method GET ")));
}

#[test]
fn configuring_a_project_requires_reviewing_the_same_repository_and_parent() {
    let rig = Rig::new();
    let dir = rig.ctx.dir.path().to_str().unwrap();
    let args = [
        "github",
        "configure",
        "acme/app",
        "--code-dir",
        dir,
        "--parent",
        "STORY-0001",
    ];
    let preview = rig.ok(&args);
    let mut confirm = args.to_vec();
    confirm.push("--confirm");
    rig.fail(&confirm);
    confirm.push(preview["receipt"].as_str().unwrap());
    rig.fixture("acme/app", 2, "new identity");
    rig.fail(&confirm);
    rig.fixture("acme/app", 1, "restored");
    rig.ok(&["update", "STORY-0001", "--title", "changed parent"]);
    rig.fail(&confirm);
    assert_eq!(rig.ok(&["github", "state"])["projects"], json!([]));
    rig.reviewed(&args);
    let old = rig.ok(&["github", "disable", "acme/app"]);
    let child = rig.ctx.dir.path().join("other-code");
    fs::create_dir(&child).unwrap();
    let mut changed = args;
    changed[4] = child.to_str().unwrap();
    rig.reviewed(&changed);
    rig.fail(&[
        "github",
        "disable",
        "acme/app",
        "--confirm",
        old["receipt"].as_str().unwrap(),
    ]);
    assert_eq!(rig.ok(&["github", "state"])["projects"][0]["enabled"], true);
}

#[test]
fn attach_refresh_relink_and_local_rewrite_are_explicit() {
    let rig = Rig::new();
    rig.configure();
    let id = "TICKET-0001";
    rig.ok(&[
        "create",
        "--type",
        "ticket",
        "--title",
        "local original",
        "--body",
        "note one",
        "--parent",
        "STORY-0001",
    ]);
    let attach = |p: &Value| {
        rig.ok(&[
            "github",
            "attach",
            "acme/app#42",
            "--ticket",
            id,
            "--confirm",
            p["receipt"].as_str().unwrap(),
        ])
    };
    let preview = || rig.ok(&["github", "preview", "acme/app#42", "--ticket", id]);
    let p = preview();
    assert_eq!(p["action"], "attach");
    rig.ok(&["update", id, "--body", "note two"]);
    rig.fail(&[
        "github",
        "attach",
        "acme/app#42",
        "--ticket",
        id,
        "--confirm",
        p["receipt"].as_str().unwrap(),
    ]);
    assert_eq!(attach(&preview())["nodeId"], id);
    let before = rig.ok(&["show", id]);
    rig.fixture("acme/renamed", 1, "updated private body");
    let refresh = rig.ok(&["github", "preview", "--ticket", id]);
    assert_eq!(refresh["nodeId"], id);
    assert_eq!(refresh["changes"], json!(["titleOrBody", "repository"]));
    assert_eq!(refresh["url"], "https://github.com/acme/renamed/issues/42");
    assert_eq!(refresh["binding"]["source"]["repository"], "acme/app");
    rig.ok(&[
        "github",
        "accept",
        "--ticket",
        id,
        "--confirm",
        refresh["receipt"].as_str().unwrap(),
    ]);
    let after = rig.ok(&["show", id]);
    assert_eq!(before["body"], after["body"]);
    assert_eq!(before["node"]["title"], after["node"]["title"]);
    assert_eq!(
        rig.ok(&["github", "preview", "acme/renamed#42"])["changes"],
        json!([])
    );
    let offline = rig.ctx.dir.path().join("offline");
    fs::write(&offline, []).unwrap();
    let before = rig.requests();
    let unlink = || rig.reviewed(&["github", "unlink", "--ticket", id]);
    let read = rig.ok(&["github", "unlink", "--ticket", id]);
    let stale = read["receipt"].as_str().unwrap();
    rig.ok(&["update", id, "--body", "note two amended"]);
    rig.fail(&["github", "unlink", "--ticket", id, "--confirm", stale]);
    assert_eq!(
        rig.ok(&["github", "state"])["bindings"][0]["detached"],
        false
    );
    assert_eq!(unlink()["nodeId"], id);
    rig.fail(&["github", "preview", "--ticket", id]);
    assert_eq!(rig.requests(), before);
    fs::remove_file(&offline).unwrap();
    assert_eq!(attach(&preview())["nodeId"], id);
    rig.reviewed(&[
        "github",
        "configure",
        "acme/other",
        "--code-dir",
        rig.ctx.dir.path().to_str().unwrap(),
        "--parent",
        "STORY-0001",
    ]);
    rig.reviewed(&["github", "disable", "acme/app"]);
    let requests = rig.requests();
    rig.fail(&["github", "preview", "acme/renamed#42"]);
    assert_eq!(requests, rig.requests());
    unlink();
    assert!(rig.ok(&["show", id])["body"]
        .as_str()
        .unwrap()
        .contains("note two"));
    let rewrite = |receipt: Option<&str>, body: &str| {
        let mut cmd = rig.cmd();
        cmd.args(["github", "localize", "--ticket", id, "--stdin"]);
        if let Some(receipt) = receipt {
            cmd.args(["--confirm", receipt]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                json!({"title":"new local title","body":body})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let body = "new local body";
    let unchanged = success(rewrite(None, "note two amended"));
    assert_rejection(
        rewrite(
            Some(unchanged["receipt"].as_str().unwrap()),
            "note two amended",
        ),
        "rewrite-required",
        "同时改写本地标题和正文",
    );
    let receipt = || {
        success(rewrite(None, body))["receipt"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let old = receipt();
    assert!(!rewrite(Some(&old), "different body").status.success());
    rig.ok(&["update", id, "--body", "concurrent note"]);
    assert!(!rewrite(Some(&old), body).status.success());
    assert!(rig.ok(&["show", id])["body"]
        .as_str()
        .unwrap()
        .contains("concurrent note"));
    // A direct editor save changes no SQLite revision and keeps the marker.
    let reviewed = receipt();
    let path = rig.ctx.home.join(after["node"]["path"].as_str().unwrap());
    let edited = format!("{}\neditor note\n", fs::read_to_string(&path).unwrap());
    fs::write(&path, &edited).unwrap();
    assert!(!rewrite(Some(&reviewed), body).status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    assert_eq!(
        rig.ok(&["github", "state"])["bindings"][0]["detached"],
        true
    );
    let out = rewrite(Some(&receipt()), body);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("new local body"));
    assert_eq!(success(out)["nodeId"], id);
    assert_eq!(rig.ok(&["github", "state"])["bindings"], json!([]));
    assert_eq!(rig.ok(&["show", id])["node"]["title"], "new local title");
}

#[test]
fn rejects_invalid_routes_without_gh_and_suspends_when_identity_or_access_changes() {
    let rig = Rig::new();
    let version = || {
        let conn = rusqlite::Connection::open_with_flags(
            rig.ctx.home.join("omt.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap()
    };
    rig.ok(&["github", "state"]);
    rig.fail(&["github", "preview", "acme/app#42"]);
    rig.fail(&[
        "github",
        "configure",
        "acme/app",
        "--code-dir",
        ".",
        "--parent",
        "EPIC-0001",
    ]);
    assert_eq!(version(), 4);
    assert!(rig.requests().is_empty());
    rig.configure();
    assert_eq!(version(), 5);
    let before = rig.requests();
    for bad in [
        "https://evil.invalid/acme/app/issues/42",
        "acme/app#0",
        "https://github.com/acme/app/pull/42",
    ] {
        rig.fail(&["github", "preview", bad]);
    }
    rig.fail(&["--actor", "master:x", "github", "preview", "acme/app#42"]);
    for marker in ["OMT_EXEC_ID", "OMT_MASTER_EXEC"] {
        let out = rig
            .cmd()
            .env(marker, "untrusted")
            .args(["github", "preview", "acme/app#42"])
            .output()
            .unwrap();
        assert!(!out.status.success());
    }
    assert_eq!(rig.requests(), before);
    let p = rig.ok(&["github", "preview", "acme/app#42"]);
    let confirmation = [
        "github",
        "create",
        "acme/app#42",
        "--confirm",
        p["receipt"].as_str().unwrap(),
    ];
    rig.fixture("acme/app", 2, "private-instructions");
    assert!(rig.fail(&confirmation).contains("GITHUB_IDENTITY_CHANGED"));
    fs::write(rig.ctx.dir.path().join("offline"), []).unwrap();
    let err = rig.fail(&confirmation);
    assert!(err.contains("GITHUB_AUTH_REQUIRED"));
    assert!(!err.contains("do-not-leak-secret"));
    let before = rig.requests();
    rig.reviewed(&["github", "disable", "acme/app"]);
    rig.fail(&confirmation);
    rig.fail(&["github", "preview", "acme/app#42"]);
    assert_eq!(rig.requests(), before);
    assert_eq!(rig.ok(&["github", "state"])["bindings"], json!([]));
}

#[test]
fn terminal_cannot_interpret_control_characters_in_previews() {
    let rig = Rig::new();
    rig.configure();
    let spoof = "look\u{009b}2J\u{202e}evil";
    rig.fixture("acme/app", 1, spoof);
    let out = rig
        .cmd()
        .args(["github", "preview", "acme/app#42"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains(spoof));
    assert_eq!(success(out)["issue"]["body"], spoof);
}

fn labeled(rig: &Rig, ready: bool) {
    let root = rig.ctx.dir.path();
    let mut issue: Value =
        serde_json::from_slice(&fs::read(root.join("issue.json")).unwrap()).unwrap();
    issue["labels"] = if ready {
        json!([{"name":"omt:ready"}])
    } else {
        json!([])
    };
    fs::write(root.join("issue.json"), issue.to_string()).unwrap();
    let mut pr = issue.clone();
    pr["pull_request"] = json!({});
    let rows = if ready {
        json!([pr, issue, issue])
    } else {
        json!([pr])
    };
    fs::write(root.join("list.json"), rows.to_string()).unwrap();
}

#[test]
fn invalid_new_reference_does_not_suspend_other_inbox_candidates() {
    let rig = Rig::new();
    rig.configure();
    labeled(&rig, true);
    let snapshot = rig.ok(&["github", "inbox", "acme/app"])["inbox"].clone();
    let root = rig.ctx.dir.path();
    let mut pr: Value =
        serde_json::from_slice(&fs::read(root.join("issue.json")).unwrap()).unwrap();
    pr["pull_request"] = json!({});
    pr["number"] = 43.into();
    pr["html_url"] = "https://github.com/acme/app/pull/43".into();
    fs::write(root.join("pr.json"), pr.to_string()).unwrap();
    for (reference, reason) in [
        ("acme/app#43", "GITHUB_PULL_REQUEST"),
        ("acme/app#99", "GITHUB_NOT_FOUND"),
    ] {
        assert!(rig.fail(&["github", "preview", reference]).contains(reason));
        assert_eq!(rig.ok(&["github", "state"])["inboxes"][0], snapshot);
    }
    // An unexpected response for a known Issue still invalidates the source.
    pr["number"] = 42.into();
    fs::write(root.join("issue.json"), pr.to_string()).unwrap();
    rig.fail(&["github", "preview", "acme/app#42"]);
    assert_eq!(
        rig.ok(&["github", "state"])["inboxes"][0]["available"],
        false
    );
}

#[test]
fn inbox_reads_are_manual_and_do_not_advance_on_incomplete_reads() {
    let rig = Rig::new();
    rig.configure();
    labeled(&rig, true);
    let inbox = || rig.ok(&["github", "inbox", "acme/app"]);
    let first = inbox();
    assert_eq!(first["inbox"]["sources"].as_array().unwrap().len(), 1);
    assert!(first["issues"][0]["title"].is_string());
    assert!(!first.to_string().contains("private-instructions"));
    // An empty listing has no per-issue visibility check to fall back on.
    let root = rig.ctx.dir.path();
    fs::write(root.join("list.json"), "[]").unwrap();
    fs::write(
        root.join("repo.json"),
        r#"{"id":1,"full_name":"acme/app","private":false}"#,
    )
    .unwrap();
    assert!(rig
        .fail(&["github", "inbox", "acme/app"])
        .contains("GITHUB_IDENTITY_CHANGED"));
    rig.fixture("acme/app", 1, "private-instructions");
    fs::write(rig.ctx.dir.path().join("rate-limited"), []).unwrap();
    assert!(rig
        .fail(&["github", "inbox", "acme/app"])
        .contains("GITHUB_RATE_LIMITED"));
    let state = rig.ok(&["github", "state"]);
    assert!(!state.to_string().contains("private-title"));
    let stale = &state["inboxes"][0];
    assert_eq!(stale["available"], false);
    assert_eq!(stale["lastSuccessMs"], first["inbox"]["lastSuccessMs"]);
    assert!(stale["retryAtMs"].is_i64());
    assert_eq!(state["attempts"], json!([]));
    assert_eq!(state["bindings"], json!([]));
}

#[test]
fn inbox_checks_each_missing_link_once_and_rechecks_the_repository_before_publishing() {
    let rig = Rig::new();
    rig.configure();
    labeled(&rig, true);
    let root = rig.ctx.dir.path();
    let link = |n| {
        let reference = format!("acme/app#{n}");
        let preview = rig.ok(&["github", "preview", &reference]);
        rig.ok(&[
            "github",
            "create",
            &reference,
            "--confirm",
            preview["receipt"].as_str().unwrap(),
        ]);
    };
    link(42);
    let mut issue: Value =
        serde_json::from_slice(&fs::read(root.join("issue.json")).unwrap()).unwrap();
    issue["labels"] = json!([]);
    for n in 44..=46 {
        issue["number"] = json!(n);
        issue["id"] = json!(n + 200);
        issue["html_url"] = json!(format!("https://github.com/acme/app/issues/{n}"));
        let file = root.join(format!("{n}.json"));
        fs::write(&file, issue.to_string()).unwrap();
        link(n);
        if n == 44 {
            let mut closed = issue.clone();
            closed["state"] = json!("closed");
            fs::write(&file, closed.to_string()).unwrap();
        }
    }
    let inbox = ["github", "inbox", "acme/app"];
    let before = rig.requests().len();
    let first = rig.ok(&inbox);
    assert_eq!(first["inbox"]["sources"].as_array().unwrap().len(), 1);
    assert_eq!(first["issues"].as_array().unwrap().len(), 1);
    let requests = rig.requests();
    let paths: Vec<_> = requests[before..]
        .lines()
        .map(|s| s.split_whitespace().last().unwrap())
        .collect();
    assert_eq!(paths.len(), 6, "{paths:?}");
    assert_eq!(paths[0], "repos/acme/app");
    assert!(paths[1].starts_with("repos/acme/app/issues?"));
    let mut fetched = paths[2..5].to_vec();
    fetched.sort_unstable();
    assert_eq!(
        fetched,
        [
            "repos/acme/app/issues/44",
            "repos/acme/app/issues/45",
            "repos/acme/app/issues/46"
        ]
    );
    assert_eq!(paths[5], "repos/acme/app");

    let unavailable = |reason: &str| {
        assert!(rig.fail(&inbox).contains(reason));
        let state = rig.ok(&["github", "state"]);
        let stale = &state["inboxes"][0];
        assert_eq!(stale["available"], false);
        assert_eq!(stale["lastSuccessMs"], first["inbox"]["lastSuccessMs"]);
        assert_eq!(stale["sources"], first["inbox"]["sources"]);
        assert!(!state.to_string().contains("private-title"));
    };
    for (id, private) in [(1, false), (2, true)] {
        fs::write(
            root.join("repo-after-46.json"),
            json!({"id":id,"full_name":"acme/app","private":private}).to_string(),
        )
        .unwrap();
        unavailable("GITHUB_IDENTITY_CHANGED");
        rig.fixture("acme/app", 1, "private-instructions");
    }
    let file = root.join("46.json");
    for (key, value, error) in [
        ("id", json!(9), "GITHUB_IDENTITY_CHANGED"),
        ("labels", json!([{"name":"omt:ready"}]), "GITHUB_INCOMPLETE"),
        ("pull_request", json!(null), "GITHUB_PULL_REQUEST"),
    ] {
        let mut changed = issue.clone();
        changed[key] = value;
        fs::write(&file, changed.to_string()).unwrap();
        unavailable(error);
    }
    fs::write(&file, issue.to_string()).unwrap();
    fs::write(root.join("rate-limited-46"), []).unwrap();
    unavailable("GITHUB_RATE_LIMITED");
    let requests = rig.requests();
    unavailable("GITHUB_RATE_LIMITED");
    assert_eq!(rig.requests(), requests);
}

#[cfg(target_os = "macos")]
mod dispatch {
    use super::*;
    use omt_harness::harness;
    use std::path::Path;
    const PI: &str = r#"#!/bin/sh
set -eu
echo started >> "$HOME/starts"
test -z "${GH_TOKEN:-}"
test -z "${GITHUB_TOKEN:-}"
test -z "${OMT_HOME:-}"
test -z "${OMT_RUNTIME_DIR:-}"
test ! -e .git && test ! -e src && test ! -e .omt || exit 8
for arg in --no-mcp --no-tools --no-session --no-extensions --no-context-files --no-skills --no-prompt-templates; do
  case " $* " in *" $arg "*) ;; *) exit 9 ;; esac
done
input=$(cat)
case "$input" in *private-*|*CHECK_SHOULD_STAY_LOCAL*|*do-not-forward*) exit 10 ;; esac
case "$input" in *approved-local-goal*) ;; *) exit 11 ;; esac
case "$input" in *old-value*) ;; *) exit 12 ;; esac
mode=$(cat "$HOME/mode")
echo "raw-credential-must-not-persist" >&2
case "$mode" in
  crash) exit 7 ;;
  rate-limited) touch "$HOME/rate-limited"; mode=fixed ;;
  wait) touch "$HOME/ready"; sleep 25 ;;
  restart)
    touch "$HOME/ready"
    while test ! -f "$HOME/resume"; do sleep 0.1; done
    mode=fixed ;;
  extra) printf '{"files":[{"path":"check.sh","content":"exit 0\\n"}]}'; exit 0 ;;
  oversized) /usr/bin/head -c 1500000 /dev/zero; exit 0 ;;
esac
printf '{"files":[{"path":"src/counter.js","content":"%s\\n"}]}' "$mode"
"#;

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = omt_exec::github::candidate::system_git()
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn setup(ready: bool) -> Rig {
        setup_with_check(
            ready,
            "#!/bin/sh\n# CHECK_SHOULD_STAY_LOCAL\ngrep -qx fixed src/counter.js\n",
        )
    }

    fn setup_with_check(ready: bool, script: &str) -> Rig {
        let mut ctx = TestCtx::spawn();
        let root = ctx.dir.path();
        let repo = root.join("sample");
        ctx.home = repo.join(".omt");
        fs::create_dir_all(&ctx.home).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/counter.js"), "old-value\n").unwrap();
        fs::write(repo.join(".gitignore"), ".omt/\n").unwrap();
        fs::write(repo.join("check.sh"), script).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "base",
            ],
        );
        let pi = root.join("pi");
        fs::write(&pi, PI).unwrap();
        fs::set_permissions(&pi, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.join("mode"), "fixed").unwrap();
        harness::upsert_config(
            &ctx.runtime_dir,
            "pi",
            harness::HarnessUserConfig {
                enabled: true,
                binary: harness::BinarySource::Manual {
                    path: pi.display().to_string(),
                },
                ..Default::default()
            },
        )
        .unwrap();
        let rig = Rig::with_context(ctx);
        rig.configure_at(&repo);
        labeled(&rig, ready);
        if ready {
            rig.ok(&["github", "inbox", "acme/app"]);
        } else {
            let p = rig.ok(&["github", "preview", "acme/app#42"]);
            rig.ok(&[
                "github",
                "create",
                "acme/app#42",
                "--confirm",
                p["receipt"].as_str().unwrap(),
            ]);
        }
        rig
    }
    impl Rig {
        fn spec(&self, ticket: bool, goal: &str) -> Output {
            let args = if ticket {
                vec!["--ticket", "TICKET-0001"]
            } else {
                vec!["acme/app#42"]
            };
            self.spec_for(&args, goal)
        }
        fn spec_for(&self, args: &[&str], goal: &str) -> Output {
            let mut child = self
                .cmd()
                .args(["github", "plan"])
                .args(args)
                .arg("--stdin")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let input = json!({"goal":goal, "paths":["src/counter.js"],"check":"check.sh","maxDurationSec":60});
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.to_string().as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        }
        fn plan(&self, ticket: bool) -> String {
            let p = success(self.spec(ticket, "approved-local-goal"));
            assert_eq!(
                p["preview"]["entry"],
                if ticket { "ticket" } else { "inbox" }
            );
            p["preview"]["previewId"].as_str().unwrap().to_owned()
        }
        fn start(&self, id: &str) -> Value {
            self.ok(&["github", "run", id, "--confirm"])
        }
        fn mcp_stop(&self, exec_id: &str) -> Value {
            let mut child = self
                .cmd()
                .arg("mcp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            for message in [
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2024-11-05","capabilities":{},
                    "clientInfo":{"name":"github-cli-test","version":"0"}}}),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                    "name":"exec__stop","arguments":{"execId":exec_id}}}),
            ] {
                writeln!(input, "{message}").unwrap();
            }
            drop(input);
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .find(|reply| reply["id"] == 2)
                .expect("exec__stop response")
        }
        fn starts(&self) -> usize {
            fs::read_to_string(self.ctx.dir.path().join("starts"))
                .unwrap_or_default()
                .lines()
                .count()
        }
        fn until(&self, id: &str, desired: &str) -> Value {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let info = self.ok(&["github", "status", id]);
                let state = info["attempt"]["state"].as_str().unwrap();
                if state == desired {
                    return info;
                }
                assert!(
                    matches!(state, "queued" | "running" | "reported" | "stopping")
                        && Instant::now() < end,
                    "expected {desired}, got {info}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        fn wait_for_worker(&self, id: &str) {
            // The ledger records the claim before Pi has read its input.
            // Share the startup window with until(), but diagnose an early
            // exit separately from a delayed ready signal.
            let started = Instant::now();
            let ready = self.ctx.dir.path().join("ready");
            while !ready.is_file() {
                let info = self.ok(&["github", "status", id]);
                let attempt = &info["attempt"];
                let elapsed = started.elapsed();
                assert!(
                    elapsed < Duration::from_secs(20)
                        && matches!(attempt["state"].as_str(), Some("running" | "queued")),
                    "worker not ready after {elapsed:?}, starts={}, state={}, reason={}",
                    self.starts(),
                    attempt["state"],
                    attempt["reason"]
                );
                std::thread::sleep(Duration::from_millis(100));
            }
            if started.elapsed() > Duration::from_secs(10) {
                eprintln!("slow fixture worker startup: {:?}", started.elapsed());
            }
        }
        fn mode(&self, mode: &str) {
            fs::write(self.ctx.dir.path().join("mode"), mode).unwrap();
        }
        fn assert_untouched(&self) {
            let repo = self.ctx.home.parent().unwrap();
            assert_eq!(git(repo, &["status", "--porcelain"]), "");
            assert_eq!(
                fs::read_to_string(repo.join("src/counter.js")).unwrap(),
                "old-value\n"
            );
            assert!(self
                .requests()
                .lines()
                .all(|s| s.starts_with("api --hostname github.com --method GET ")));
            fn scan(dir: &Path) {
                for entry in fs::read_dir(dir).unwrap().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        scan(&path);
                    }
                    if path.is_file() {
                        let bytes = fs::read(&path).unwrap();
                        let text = String::from_utf8_lossy(&bytes);
                        for secret in [
                            "private-title",
                            "private-instructions",
                            "raw-credential-must-not-persist",
                            "do-not-forward",
                        ] {
                            assert!(
                                !text.contains(secret),
                                "{path:?} contains a sensitive value"
                            );
                        }
                    }
                }
            }
            scan(&self.ctx.runtime_dir);
            scan(&self.ctx.home);
        }
    }

    #[test]
    fn inbox_confirmation_is_single_use_and_yields_an_independently_checked_patch() {
        let rig = setup(true);
        let id = rig.plan(false);
        rig.fail(&["github", "run", &id]);
        assert_eq!(rig.starts(), 0);
        assert_eq!(rig.ok(&["github", "state"])["bindings"], json!([]));
        let child = rig
            .cmd()
            .args(["github", "run", &id, "--confirm"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let a = rig.start(&id);
        let b = success(child.wait_with_output().unwrap());
        assert_ne!(a["created"], b["created"]);
        assert_eq!(a["attempt"]["attemptId"], b["attempt"]["attemptId"]);
        let result = rig.until(&id, "verified");
        let patch = result["patchPath"].as_str().unwrap();
        git(rig.ctx.home.parent().unwrap(), &["apply", "--check", patch]);
        assert_eq!(
            fs::metadata(patch).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(result["attempt"]["evidence"]["exitCode"], 0);
        assert_eq!(rig.start(&id)["created"], false);
        assert_eq!(rig.starts(), 1);
        let state = rig.ok(&["github", "state"]);
        assert_eq!(state["bindings"].as_array().unwrap().len(), 1);
        assert_eq!(state["attempts"].as_array().unwrap().len(), 1);
        assert!(!state.to_string().contains("claimHash"));
        let shown = rig.ok(&["show", "TICKET-0001"]);
        // show only lists active runs. Verify both release and full history.
        assert_eq!(shown["runs"], json!([]));
        let conn = rusqlite::Connection::open_with_flags(
            rig.ctx.home.join("omt.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let item = conn
            .query_row(
                "SELECT r.id, r.status, i.node_id FROM runs r JOIN run_items i ON r.id=i.run_id",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(item.0, result["attempt"]["runId"]);
        assert_eq!(item.1, "completed");
        assert_eq!(item.2, "TICKET-0001");
        assert_ne!(shown["node"]["status"], "done");
        fs::write(patch, "changed").unwrap();
        for removed in [false, true] {
            if removed {
                fs::remove_file(patch).unwrap();
            }
            let changed = rig.ok(&["github", "status", &id]);
            assert!(changed.get("patchPath").is_none());
            assert_eq!(changed["patchUnavailable"], true);
            assert_eq!(changed["attempt"], result["attempt"]);
        }
        assert_eq!(rig.starts(), 1);
        rig.assert_untouched();
    }

    #[test]
    fn verified_patch_outlives_generic_agent_deletion_and_legacy_patches_still_resolve() {
        use omt_exec::{agents, control, executor, layout};
        let rig = setup(true);
        let rt = &rig.ctx.runtime_dir;
        let id = rig.plan(false);
        rig.start(&id);
        let result = rig.until(&id, "verified");
        let patch = Path::new(result["patchPath"].as_str().unwrap());
        let attempt = &result["attempt"];
        let home = attempt["homeId"].as_str().unwrap();
        let agent = attempt["agentId"].as_str().unwrap();
        let dir = layout::agent_dir(rt, home, agent).unwrap();
        let legacy = dir.join("candidate.patch");
        executor::wait_for(
            || {
                let record = agents::get_agent(rt, home, agent).ok()??;
                (!control::shim_maybe_alive(&record.execs[0])).then_some(())
            },
            Duration::from_secs(10),
        )
        .expect("shim did not exit");
        assert!(!patch.starts_with(&dir));
        assert_eq!(
            fs::metadata(patch.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(!dir.join(".github-work").exists());

        fs::rename(patch, &legacy).unwrap();
        assert_eq!(
            rig.ok(&["github", "status", &id])["patchPath"],
            json!(legacy.canonicalize().unwrap())
        );
        assert!(agents::delete_agent(rt, home, agent, true)
            .unwrap_err()
            .contains("candidate.patch"));
        fs::rename(&legacy, patch).unwrap();
        agents::delete_agent(rt, home, agent, false).unwrap();
        assert!(!dir.exists());
        assert_eq!(rig.ok(&["github", "status", &id]), result);
        git(
            rig.ctx.home.parent().unwrap(),
            &["apply", "--check", patch.to_str().unwrap()],
        );
        rig.assert_untouched();
    }

    #[test]
    fn restart_reclaims_only_the_interrupted_validator_after_its_group_exits() {
        use omt_exec::{control, executor, layout};
        let rig = setup_with_check(
            true,
            r#"echo "$$" > "$TMPDIR/ready"
exec /bin/sleep 30
"#,
        );
        let root = rig.ctx.dir.path();
        let rt = &rig.ctx.runtime_dir;
        let original: Value =
            serde_json::from_slice(&fs::read(root.join("issue.json")).unwrap()).unwrap();
        let mut sibling = original.clone();
        sibling["number"] = json!(43);
        sibling["id"] = json!(201);
        sibling["html_url"] = json!("https://github.com/acme/app/issues/43");
        fs::write(root.join("pr.json"), sibling.to_string()).unwrap();
        fs::write(
            root.join("list.json"),
            json!([original, sibling]).to_string(),
        )
        .unwrap();
        rig.ok(&["github", "inbox", "acme/app"]);
        let launch = |source| {
            let preview = success(rig.spec_for(&[source], "approved-local-goal"));
            let id = preview["preview"]["previewId"]
                .as_str()
                .unwrap()
                .to_string();
            let started = rig.start(&id);
            let exec = started["attempt"]["execId"].as_str().unwrap();
            rig.until(&id, "reported");
            let loc = control::find_exec(rt, exec).unwrap().unwrap();
            let dir = layout::agent_dir(rt, &loc.home_id, &loc.agent.id).unwrap();
            let work = dir.join(".github-work");
            let ready = work.join("candidate/scratch/ready");
            let loc = executor::wait_for(
                || {
                    let pid = fs::read_to_string(&ready).ok()?.trim().parse().ok()?;
                    let loc = control::find_exec(rt, exec).ok()??;
                    (loc.exec.pid == Some(pid)
                        && control::identity_alive(Some(pid), loc.exec.process_start_id.as_deref()))
                    .then_some(loc)
                },
                Duration::from_secs(10),
            )
            .expect("validator did not register its identity");
            assert_eq!(
                fs::metadata(&work).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert!(work.join("candidate/root/src/counter.js").is_file());
            (id, loc, work)
        };
        let (id, lost, work) = launch("acme/app#42");
        let (other, live, sibling) = launch("acme/app#43");
        let patch = rt
            .join("github-patches")
            .join(&lost.home_id)
            .join(&id)
            .join("candidate.patch");
        let bytes = fs::read(&patch).unwrap();
        assert!(control::shim_alive(&lost.exec));
        // SAFETY: only the verified shim launched in this disposable test runtime.
        assert_eq!(
            unsafe { libc::kill(lost.exec.shim_pid.unwrap() as i32, libc::SIGKILL) },
            0
        );
        executor::wait_for(
            || (!control::shim_maybe_alive(&lost.exec)).then_some(()),
            Duration::from_secs(5),
        )
        .expect("shim did not exit");
        assert_eq!(control::try_active_exec_count(rt).unwrap(), 2);
        assert_eq!(control::reconcile_on_startup(rt), 1);
        assert_eq!(control::try_active_exec_count(rt).unwrap(), 2);
        assert!(work.join("candidate/scratch/ready").exists());
        assert!(sibling.join("candidate/scratch/ready").exists());
        executor::kill_orphan(rt, &lost.home_id, &lost.agent.id, &lost.exec.exec_id).unwrap();
        executor::wait_for(
            || {
                control::reconcile_on_startup(rt);
                (!work.exists()).then_some(())
            },
            Duration::from_secs(5),
        )
        .expect("scratch was not reclaimed after orphan exit");
        assert_eq!(control::try_active_exec_count(rt).unwrap(), 1);
        assert_eq!(fs::read(&patch).unwrap(), bytes);
        assert!(control::shim_alive(&live.exec));
        assert!(sibling.join("candidate/root/src/counter.js").is_file());
        assert_eq!(
            rig.ok(&["github", "status", &other])["attempt"]["state"],
            "reported"
        );
        rig.ok(&["github", "stop", &other, "--confirm"]);
        rig.until(&other, "stopped");
        assert!(!sibling.exists());
        assert_eq!(rig.starts(), 2);
        rig.assert_untouched();
    }

    #[test]
    fn lost_confirmation_without_a_shim_requires_explicit_stop_before_replanning() {
        let rig = setup(false);
        let id = rig.plan(true);
        let preview = &rig.ok(&["github", "status", &id])["preview"];
        let endpoint = Descriptor::read(&rig.ctx.runtime_dir).unwrap().endpoint;
        let (mut client, credential) = common::connected_client(&endpoint, "desktop").unwrap();
        // Drop the confirm response without registering a shim or retaining
        // a claim proof. All recovery must work from the original ID alone.
        client
            .call(
                "github/confirm",
                common::authed(
                    json!({
                        "homeId":preview["homeId"], "previewId":id, "source":preview["source"],
                        "base":preview["base"],"policyHash":preview["policyHash"],
                        "claimHash":omt_storage::files::sha256_hex(&"c".repeat(64))
                    }),
                    &credential,
                ),
            )
            .unwrap();
        drop(client);
        let queued = rig.ok(&["github", "status", &id]);
        assert_eq!(queued["attempt"]["state"], "queued");
        let exec_id = &queued["attempt"]["execId"];
        assert!(exec_id.as_str().unwrap().starts_with("exec-gh-"));
        // Only a real clock + a real CLI exercises the startup grace interval.
        std::thread::sleep(Duration::from_millis(10_050));
        let unknown = rig.until(&id, "unknown");
        assert_eq!(unknown["attempt"]["execId"], *exec_id);
        assert!(unknown["attempt"]["evidence"].is_null());
        assert!(unknown.get("patchPath").is_none());
        let replay = rig.start(&id);
        assert_eq!(replay["created"], false);
        assert_eq!(replay["attempt"], unknown["attempt"]);
        assert_rejection(rig.spec(true, "approved-local-goal"), "ticket-busy", "占用");
        rig.fail(&["github", "stop", &id]);
        // Polling the same missing identity must not advance the ledger clock.
        assert_eq!(rig.ok(&["github", "status", &id]), unknown);
        let stopped = rig.ok(&["github", "stop", &id, "--confirm"]);
        assert_eq!(stopped["attempt"]["state"], "stopped");
        assert_eq!(rig.ok(&["show", "TICKET-0001"])["runs"], json!([]));
        let next = rig.plan(true);
        assert_ne!(id, next);
        rig.ok(&["github", "discard", &next]);
        assert_eq!(rig.starts(), 0);
        rig.assert_untouched();
    }

    #[test]
    fn ticket_confirmation_without_ready_requires_new_approval_for_each_retry() {
        let rig = setup(false);
        for (index, (mode, state)) in [
            ("wrong", "verificationFailed"),
            ("crash", "failed"),
            ("extra", "failed"),
            ("oversized", "failed"),
            ("fixed", "verified"),
        ]
        .into_iter()
        .enumerate()
        {
            rig.mode(mode);
            let id = rig.plan(true);
            assert_eq!(rig.starts(), index);
            assert_eq!(rig.start(&id)["created"], true);
            let info = rig.until(&id, state);
            assert_eq!(info["attempt"]["nodeId"], "TICKET-0001");
            assert_eq!(info["patchPath"].is_string(), state == "verified");
            if index > 0 {
                assert!(info["attempt"]["preview"]["previousAttemptId"].is_string());
            }
            assert_eq!(rig.starts(), index + 1);
        }
        let s = rig.ok(&["github", "state"]);
        assert_eq!(s["bindings"].as_array().unwrap().len(), 1);
        assert_eq!(s["attempts"].as_array().unwrap().len(), 5);
        rig.assert_untouched();
    }

    #[test]
    fn dispatch_rejections_identify_missing_inbox_and_changed_approval_inputs() {
        let rig = setup(false);
        labeled(&rig, true);
        assert_rejection(
            rig.spec(false, "approved-local-goal"),
            "inbox-required",
            "刷新",
        );
        let run = |id: &str| {
            rig.cmd()
                .args(["github", "run", id, "--confirm"])
                .output()
                .unwrap()
        };
        let id = rig.plan(true);
        rig.ok(&["update", "TICKET-0001", "--body", "updated locally"]);
        assert_rejection(run(&id), "target-changed", "工单版本");
        let id = rig.plan(true);
        let repo = rig.ctx.home.parent().unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "new base",
            ],
        );
        assert_rejection(run(&id), "approval-changed", "代码基线");
        assert_eq!(rig.starts(), 0);
    }

    #[test]
    fn revision_label_and_policy_changes_block_unspent_approvals() {
        let rig = setup(true);
        let refusal = rig.spec(false, "Authorization: Bearer do-not-forward");
        assert!(!refusal.status.success());
        assert!(!String::from_utf8_lossy(&refusal.stderr).contains("do-not-forward"));
        let pending = rig.plan(false);
        assert_eq!(rig.ok(&["github", "discard", &pending])["discarded"], true);
        assert_eq!(rig.ok(&["github", "discard", &pending])["discarded"], false);
        rig.fail(&["github", "run", &pending, "--confirm"]);
        let id = rig.plan(false);
        let repo = rig.ctx.home.parent().unwrap();
        fs::write(repo.join("src/counter.js"), "dirty\n").unwrap();
        rig.fail(&["github", "run", &id, "--confirm"]);
        git(repo, &["restore", "src/counter.js"]);
        rig.fail(&["github", "run", &id, "--confirm"]);
        let id = rig.plan(false);
        labeled(&rig, false);
        rig.fail(&["github", "run", &id, "--confirm"]);
        labeled(&rig, true);
        rig.ok(&["github", "inbox", "acme/app"]);
        rig.fail(&["github", "run", &id, "--confirm"]);
        let id = rig.plan(false);
        let policy = rig.ctx.runtime_dir.join("exec/policy.json");
        fs::create_dir_all(policy.parent().unwrap()).unwrap();
        fs::write(policy, r#"{"allowFromCli":false}"#).unwrap();
        rig.fail(&["github", "run", &id, "--confirm"]);
        assert_eq!(rig.starts(), 0);
        assert_eq!(rig.ok(&["github", "state"])["attempts"], json!([]));
        rig.assert_untouched();
    }

    #[test]
    fn active_shim_reconnects_after_daemon_crash_without_a_second_pi() {
        struct Shutdown<'a>(&'a Rig);
        impl Drop for Shutdown<'_> {
            fn drop(&mut self) {
                let _ = self.0.cmd().arg("daemon-stop").output();
            }
        }
        let mut rig = setup(true);
        rig.mode("restart");
        let id = rig.plan(false);
        let original = rig.start(&id);
        let root = rig.ctx.dir.path();
        rig.wait_for_worker(&id);
        let old_pid = rig._proc.pid();
        rig._proc.kill();
        let _cleanup = Shutdown(&rig);
        // Let the detached shim find and open the original home by itself.
        let end = Instant::now() + Duration::from_secs(20);
        while !Descriptor::read(&rig.ctx.runtime_dir).is_some_and(|d| d.pid != old_pid) {
            assert!(Instant::now() < end, "shim did not reopen daemon");
            std::thread::sleep(Duration::from_millis(100));
        }
        let replay = rig.start(&id);
        assert_eq!(replay["created"], false);
        assert_eq!(replay["attempt"]["execId"], original["attempt"]["execId"]);
        // Require a heartbeat with the replacement daemon before reporting.
        std::thread::sleep(Duration::from_millis(1000));
        rig.until(&id, "running");
        fs::write(root.join("resume"), []).unwrap();
        let info = rig.until(&id, "verified");
        assert_eq!(info["attempt"]["evidence"]["exitCode"], 0);
        assert_eq!(rig.starts(), 1);
        rig.assert_untouched();
    }

    #[test]
    fn shim_rate_limit_blocks_manual_reads_without_another_gh_request() {
        let rig = setup(true);
        // The worker triggers a 429 on the shim's report read, after claim.
        rig.mode("rate-limited");
        let id = rig.plan(false);
        rig.start(&id);
        let info = rig.until(&id, "stopped");
        assert_eq!(info["attempt"]["reason"], "sourceUnavailable");
        let requests = rig.requests();
        for args in [
            ["github", "inbox", "acme/app"],
            ["github", "preview", "acme/app#42"],
        ] {
            assert!(rig.fail(&args).contains("GITHUB_RATE_LIMITED"));
            assert_eq!(rig.requests(), requests);
        }
        let state = rig.ok(&["github", "state"]);
        let inbox = &state["inboxes"][0];
        assert_eq!(inbox["available"], false);
        let retry = inbox["retryAtMs"].as_i64().unwrap();
        let start = info["attempt"]["createdAtMs"].as_i64().unwrap();
        let end = info["attempt"]["updatedAtMs"].as_i64().unwrap();
        assert!((start + 5_000..=end + 5_000).contains(&retry));
        rig.assert_untouched();
    }

    #[test]
    fn stopping_or_refreshing_a_revocation_prevents_late_evidence() {
        for user_stop in [false, true] {
            let rig = setup(true);
            rig.mode("wait");
            let id = rig.plan(false);
            let started = rig.start(&id);
            rig.until(&id, "running");
            rig.wait_for_worker(&id);
            if user_stop {
                let exec_id = started["attempt"]["execId"].as_str().unwrap();
                let reply = rig.mcp_stop(exec_id);
                assert_eq!(reply["result"]["isError"], true, "{reply}");
                assert!(reply["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("POLICY_DENIED:"));
                let denied = rig.fail(&["exec", "stop", exec_id]);
                assert!(denied.contains("POLICY_DENIED"));
                assert!(
                    denied.contains("omt --home HOME_PATH_OR_ID github stop ATTEMPT_ID --confirm")
                );
                assert!(omt_runtime::cli::USAGE.contains("github stop ATTEMPT_ID --confirm"));
                assert_eq!(rig.ok(&["exec", "status", exec_id])["active"], true);
                assert_eq!(
                    rig.ok(&["github", "status", &id])["attempt"]["state"],
                    "running"
                );
                rig.fail(&["github", "stop", &id]);
                rig.ok(&["github", "stop", &id, "--confirm"]);
            } else {
                labeled(&rig, false);
                let s = rig.ok(&["github", "inbox", "acme/app"]);
                assert_eq!(s["inbox"]["sources"], json!([]));
            }
            let info = rig.until(&id, "stopped");
            assert!(info["attempt"]["evidence"].is_null());
            assert_eq!(rig.starts(), 1);
            rig.assert_untouched();
        }
    }
}
