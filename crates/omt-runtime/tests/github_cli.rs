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
if test -e "$HOME/offline"; then
  printf 'HTTP/2.0 401 Unauthorized\r\n\r\n{"message":"do-not-leak-secret"}'
  exit 1
fi
printf 'HTTP/2.0 200 OK\r\n\r\n'
case "$9" in
  repos/acme/other) printf '{"id":555,"full_name":"acme/other","private":false}' ;;
  repos/acme/app|repos/acme/renamed) cat "$HOME/repo.json" ;;
  repos/acme/app/issues/42|repos/acme/renamed/issues/42) cat "$HOME/issue.json" ;;
  *) exit 2 ;;
esac
"#;

struct Rig {
    _proc: DaemonProcess,
    ctx: TestCtx,
}
impl Rig {
    fn new() -> Self {
        let ctx = TestCtx::spawn();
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
    fn configure(&self) {
        let mut args = vec![
            "github",
            "configure",
            "acme/app",
            "--parent",
            "STORY-0001",
            "--code-dir",
            self.ctx.dir.path().to_str().unwrap(),
        ];
        let read = self.ok(&args);
        assert!(read["warning"].as_str().unwrap().contains("v5"));
        assert_eq!(self.ok(&["github", "state"])["projects"], json!([]));
        args.push("--confirm");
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
    let unlink = || rig.ok(&["github", "unlink", "--ticket", id, "--confirm"]);
    rig.ok(&["github", "unlink", "--ticket", id]);
    assert_eq!(
        rig.ok(&["github", "state"])["bindings"][0]["detached"],
        false
    );
    assert_eq!(unlink()["nodeId"], id);
    rig.fail(&["github", "preview", "--ticket", id]);
    assert_eq!(rig.requests(), before);
    fs::remove_file(&offline).unwrap();
    assert_eq!(attach(&preview())["nodeId"], id);
    rig.ok(&[
        "github",
        "configure",
        "acme/other",
        "--code-dir",
        ".",
        "--parent",
        "STORY-0001",
        "--confirm",
    ]);
    rig.ok(&["github", "disable", "acme/app", "--confirm"]);
    let requests = rig.requests();
    rig.fail(&["github", "preview", "acme/renamed#42"]);
    assert_eq!(requests, rig.requests());
    unlink();
    assert!(rig.ok(&["show", id])["body"]
        .as_str()
        .unwrap()
        .contains("note two"));
    let mut child = rig
        .cmd()
        .args(["github", "localize", "--ticket", id, "--stdin", "--confirm"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"title":"new local title","body":"new local body"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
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
        "--confirm",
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
    rig.ok(&["github", "disable", "acme/app", "--confirm"]);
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
