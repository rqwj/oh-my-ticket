//! Interrupt real CLI reads against a disposable daemon and a blocking fake gh.
mod common;

use common::{authed, connected_client, wait_for_descriptor, DaemonProcess, TestCtx};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GH: &str = r#"#!/bin/sh
set -eu
if test -e "$HOME/parallel"; then
  case "$9" in
    repos/acme/app) printf 'HTTP/2 200 OK\n\n{"id":1,"full_name":"acme/app","private":false}'; exit ;;
    repos/acme/app/issues\?*) printf 'HTTP/2 200 OK\n\n[]'; exit ;;
    repos/acme/app/issues/*) exec 1>&- ;;
    *) exit 1 ;;
  esac
fi
echo "$$" >> "$HOME/pids"
exec /bin/sleep 10
"#;

#[test]
fn signals_reap_blocked_gh_and_preserve_the_last_complete_inbox() {
    let ctx = TestCtx::spawn();
    let root = ctx.dir.path();
    fs::write(root.join("gh"), GH).unwrap();
    fs::set_permissions(root.join("gh"), fs::Permissions::from_mode(0o700)).unwrap();
    let daemon = DaemonProcess::spawn_with_env(
        &ctx,
        &["--home", ctx.home_str()],
        &[
            ("HOME", root.display().to_string()),
            ("OMT_HOME", ctx.global_home.display().to_string()),
        ],
    );
    let descriptor = wait_for_descriptor(&ctx.runtime_dir, Duration::from_secs(20)).unwrap();
    let (mut client, credential) = connected_client(&descriptor.endpoint, "cli").unwrap();
    let mut rpc = |method: &str, mut params: Value| {
        params["homeId"] = credential["homes"][0].clone();
        client.call(method, authed(params, &credential)).unwrap()
    };
    let epic = rpc("node/create", json!({"type":"epic","title":"E"}));
    let story = rpc(
        "node/create",
        json!({"type":"story","title":"S","parentId":epic["node"]["nodeId"]}),
    );
    let project = rpc(
        "github/configure",
        json!({
            "repository":{"repositoryId":"1","fullName":"acme/app","private":false},
            "parentId":story["node"]["nodeId"],"codeDir":root.canonicalize().unwrap(),"enabled":true
        }),
    );
    let revision = &project["project"]["revision"];
    let mut sources = Vec::new();
    for n in 1..=5 {
        let source = json!({"repositoryId":"1","issueId":n.to_string(),"number":n,
            "repository":"acme/app","private":false,"open":true,"ready":true,"contentHash":"1".repeat(64)});
        rpc(
            "github/link",
            json!({"action":"create","projectRevision":revision,"source":source}),
        );
        sources.push(source);
    }
    rpc(
        "github/sync",
        json!({"mode":"complete","repositoryId":"1","projectRevision":revision,"sources":sources}),
    );
    let before = rpc("github/state", json!({}));
    assert_eq!(before["inboxes"][0]["available"], true);

    // SIGINT while waiting for the first byte. SIGTERM after stdout EOF,
    // with all four issue readers busy and a fifth still queued.
    for (signal, expected) in [(libc::SIGINT, 1), (libc::SIGTERM, 4)] {
        if signal == libc::SIGTERM {
            fs::write(root.join("parallel"), "").unwrap();
        }
        let marker = root.join("pids");
        fs::write(&marker, "").unwrap();
        let mut cli = Command::new(env!("CARGO_BIN_EXE_omt"));
        let mut child = cli
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("OMT_HOME", &ctx.global_home)
            .env("PATH", root)
            .args([
                "--runtime-dir",
                ctx.runtime_dir_str(),
                "--home",
                ctx.home_str(),
                "--json",
                "github",
                "inbox",
                "acme/app",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::read_to_string(&marker).unwrap().lines().count() < expected {
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                let out = child.wait_with_output().unwrap();
                panic!(
                    "fake gh did not start: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Only signal our own unreaped CLI. Helper PIDs are for observation.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("CLI failed to cancel promptly");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(130));
        assert!(out.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stderr).unwrap()["code"],
            "CANCELED"
        );
        let pids = fs::read_to_string(&marker).unwrap();
        assert_eq!(pids.lines().count(), expected);
        for pid in pids.lines() {
            assert_eq!(unsafe { libc::getpgid(pid.parse().unwrap()) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
        assert!(daemon.is_alive());
        assert_eq!(rpc("github/state", json!({}))["inboxes"], before["inboxes"]);
    }
}
