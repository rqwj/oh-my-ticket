use super::{baseline, TicketSpec, Workspace};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const OK: &[u8] = br#"{"files":[{"path":"src/counter.js","content":"return 2"}]}"#;

fn prepare(repo: &Path, spec: &TicketSpec, base: &str) -> Result<(TempDir, Workspace), String> {
    let owner = tempfile::tempdir_in("/private/tmp").unwrap();
    let scratch = super::Scratch::new(owner.path(), "test").unwrap();
    let workspace = Workspace::prepare(repo, spec, base, scratch)?;
    Ok((owner, workspace))
}

fn git(repo: &Path, args: &[&str]) {
    assert!(super::system_git()
        .current_dir(repo)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=/dev/null"
        ])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success());
}

#[test]
fn only_the_system_git_process_selects_an_installed_apple_toolchain() {
    let git = super::system_git();
    assert_eq!(git.get_program(), "/usr/bin/git");
    let vars: std::collections::BTreeMap<_, _> = git.get_envs().collect();
    let read = |key: &str| vars.get(std::ffi::OsStr::new(key)).copied().flatten();
    assert_eq!(read("PATH"), Some("/usr/bin:/bin".as_ref()));
    assert_eq!(read("GIT_CONFIG_GLOBAL"), Some("/dev/null".as_ref()));
    assert_eq!(read("GIT_TERMINAL_PROMPT"), Some("0".as_ref()));
    let clt = "/Library/Developer/CommandLineTools";
    let installed = cfg!(target_os = "macos") && Path::new(clt).join("usr/bin/git").is_file();
    assert_eq!(read("DEVELOPER_DIR"), installed.then(|| clt.as_ref()));
}

fn save(repo: &Path) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "fixture"]);
}

fn setup(script: &str) -> (TempDir, TicketSpec) {
    let dir = tempfile::tempdir_in("/private/tmp").unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "--template="]);
    fs::create_dir(repo.join("src")).unwrap();
    fs::write(repo.join("src/counter.js"), "return 1\n").unwrap();
    fs::write(repo.join("src/empty.js"), "").unwrap();
    fs::write(repo.join("check.sh"), script).unwrap();
    fs::write(repo.join("support.txt"), "support-only\n").unwrap();
    fs::write(repo.join(".env"), "hidden-value").unwrap();
    fs::write(repo.join("credentials.json"), "private-value").unwrap();
    save(repo);
    let spec = TicketSpec {
        goal: "修复计数器".into(),
        paths: vec!["src/counter.js".into(), "src/empty.js".into()],
        check: "check.sh".into(),
        model: None,
        max_duration_sec: 120,
    };
    (dir, spec)
}

#[test]
fn baseline_checks_keep_only_approved_files_but_validation_gets_support_files() {
    use super::git::{snapshot, Retain};
    let (dir, spec) = setup("exit 0\n");
    let probe = snapshot(dir.path(), &spec, Retain::Approved).unwrap();
    let full = snapshot(dir.path(), &spec, Retain::ValidatorTree).unwrap();
    assert_eq!(probe.base, full.base);
    assert_eq!(probe.files.len(), spec.paths.len() + 1);
    for path in spec.paths.iter().chain([&spec.check]) {
        assert_eq!(probe.files[path].bytes, full.files[path].bytes);
    }
    assert!(full.files.contains_key("support.txt"));
    assert!(!full.files.contains_key("credentials.json"));
}

#[test]
fn exact_root_index_worktree_and_head_required_even_for_unselected_files() {
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    let base = baseline(repo, &spec).unwrap();
    assert!(baseline(&repo.join("src"), &spec).is_err());
    fs::create_dir(repo.join(".omt")).unwrap();
    fs::write(repo.join(".omt/local"), "metadata").unwrap();
    assert_eq!(baseline(repo, &spec).unwrap(), base);
    fs::write(repo.join("untracked"), "pending").unwrap();
    assert!(baseline(repo, &spec).is_err());
    fs::remove_file(repo.join("untracked")).unwrap();
    fs::write(repo.join("support.txt"), "modified").unwrap();
    assert!(baseline(repo, &spec).is_err());
    git(repo, &["add", "support.txt"]);
    fs::write(repo.join("support.txt"), "support-only\n").unwrap();
    assert!(baseline(repo, &spec).is_err());
    git(repo, &["commit", "-qm", "next"]);
    fs::write(repo.join("support.txt"), "modified").unwrap();
    assert_ne!(baseline(repo, &spec).unwrap(), base);
    assert!(prepare(repo, &spec, &base).is_err());
}

#[test]
fn no_clean_filters_hooks_or_fsmonitor_from_repository() {
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    fs::write(repo.join(".gitattributes"), "src/*.js filter=trap\n").unwrap();
    save(repo);
    git(
        repo,
        &["config", "filter.trap.clean", "touch ran-clean; cat"],
    );
    git(repo, &["config", "core.fsmonitor", "touch ran-monitor"]);
    assert!(baseline(repo, &spec).is_ok());
    fs::write(repo.join("src/counter.js"), "dirty\n").unwrap();
    assert!(baseline(repo, &spec).is_err());
    assert!(!repo.join("ran-clean").exists());
    assert!(!repo.join("ran-monitor").exists());
}

#[test]
fn approved_files_must_be_tracked_ordinary_and_text() {
    let (dir, mut spec) = setup("exit 0\n");
    let repo = dir.path();
    fs::write(repo.join("bad.js"), [0xff]).unwrap();
    fs::write(repo.join("binary.js"), [0, 1]).unwrap();
    fs::write(repo.join("large.js"), vec![b'a'; 256 * 1024 + 1]).unwrap();
    save(repo);
    baseline(repo, &spec).unwrap();
    for name in [
        "bad.js",
        "binary.js",
        "large.js",
        "missing",
        "src/COUNTER.js",
        ".env",
        "credentials.json",
        "check.sh",
        "../host",
    ] {
        spec.paths = vec![name.into()];
        assert!(baseline(repo, &spec).is_err(), "{name}");
    }
}

#[test]
fn raw_github_credentials_are_not_sent_to_pi_or_saved_as_proposals() {
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    let synthetic = format!("ghp_{}", "example0".repeat(5));
    fs::write(repo.join("support.txt"), &synthetic).unwrap();
    save(repo);
    let base = baseline(repo, &spec).unwrap();
    let (_owner, mut workspace) = prepare(repo, &spec, &base).unwrap();
    let suggestion = serde_json::to_vec(&serde_json::json!({
        "files":[{"path":"src/counter.js","content":synthetic}]
    }))
    .unwrap();
    assert!(workspace.apply(&suggestion).is_err());
    fs::write(repo.join("src/counter.js"), format!("// {synthetic}")).unwrap();
    save(repo);
    let error = baseline(repo, &spec).unwrap_err();
    assert!(!error.contains(&synthetic));
}

#[test]
fn reject_symlink_components_and_gitlinks_even_with_an_ordinary_target() {
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    let base = baseline(repo, &spec).unwrap();
    fs::rename(repo.join("src"), repo.join("real")).unwrap();
    symlink("real", repo.join("src")).unwrap();
    assert!(baseline(repo, &spec).is_err());
    save(repo);
    assert!(baseline(repo, &spec).is_err());
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    fs::rename(repo.join("check.sh"), repo.join("real.sh")).unwrap();
    symlink("real.sh", repo.join("check.sh")).unwrap();
    save(repo);
    assert!(baseline(repo, &spec).is_err());
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{base},dependency"),
        ],
    );
    git(repo, &["commit", "-qm", "gitlink"]);
    assert!(baseline(repo, &spec).is_err());
}

#[test]
fn worker_receives_only_approved_inputs_patch_replays_and_workspaces_drop() {
    let (dir, spec) = setup("# pristine-check\nexit 0\n");
    let repo = dir.path();
    let private_paths = [
        ".omt/local.txt",
        "测试 数据/.hidden/case.txt",
        "测试 数据/credentials.json",
        "测试 数据/private key.PEM",
    ];
    for name in private_paths {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "private-value").unwrap();
    }
    save(repo);
    let base = baseline(repo, &spec).unwrap();
    let (_owner, mut workspace) = prepare(repo, &spec, &base).unwrap();
    let worker = workspace.worker_dir().to_owned();
    assert!(!worker.starts_with(repo));
    assert_eq!(
        fs::metadata(&worker).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(&worker).unwrap().count(), 0);
    let prompt = String::from_utf8(workspace.prompt().unwrap()).unwrap();
    assert!(
        prompt.contains("修复计数器")
            && prompt.contains("src/counter.js")
            && prompt.contains("return 1")
    );
    for private in [
        "support-only",
        "pristine-check",
        "private-value",
        "hidden-value",
    ] {
        assert!(!prompt.contains(private));
    }
    assert!(workspace.validator().is_err());
    let proposal = br#"{"files":[
        {"path":"src/counter.js","content":"return 2"},
        {"path":"src/empty.js","content":"new\n"}
    ]}"#;
    let patch = workspace.apply(proposal).unwrap();
    assert!(
        String::from_utf8_lossy(&patch).contains("diff --git a/src/counter.js b/src/counter.js")
    );
    assert_eq!(baseline(repo, &spec).unwrap(), base);
    assert!(workspace.apply(OK).is_err());
    let candidate = workspace
        .validator()
        .unwrap()
        .get_current_dir()
        .unwrap()
        .to_owned();
    assert!(!candidate.starts_with(repo) && !candidate.starts_with(&worker));
    for name in [".env", ".omt", ".git", "credentials.json"]
        .into_iter()
        .chain(private_paths)
    {
        assert!(!candidate.join(name).exists());
    }
    let replay = tempfile::tempdir_in("/private/tmp").unwrap();
    fs::create_dir(replay.path().join("src")).unwrap();
    for name in &spec.paths {
        fs::copy(repo.join(name), replay.path().join(name)).unwrap();
    }
    fs::write(replay.path().join("change.patch"), patch).unwrap();
    git(replay.path(), &["apply", "change.patch"]);
    for name in &spec.paths {
        assert_eq!(
            fs::read(replay.path().join(name)).unwrap(),
            fs::read(candidate.join(name)).unwrap()
        );
    }
    assert_eq!(
        fs::read_to_string(candidate.join("src/counter.js")).unwrap(),
        "return 2"
    );
    drop(workspace);
    assert!(!worker.exists() && !candidate.exists());
}

#[test]
fn strict_single_proposal_rejects_aliases_extras_duplicates_unchanged_and_large_output() {
    let (dir, spec) = setup("exit 0\n");
    let repo = dir.path();
    let base = baseline(repo, &spec).unwrap();
    let (_owner, mut workspace) = prepare(repo, &spec, &base).unwrap();
    for invalid in [
        r#"{"files":[]}"#,
        r#"{"files":[{"path":"check.sh","content":"exit 0"}]}"#,
        r#"{"files":[{"path":"src/../check.sh","content":"exit 0"}]}"#,
        r#"{"files":[{"path":"src/\u0063ounter.js","content":"new"}]}"#,
        r#"{"files":[{"path":"src/Counter.js","content":"new"}]}"#,
        r#"{"files":[{"path":"src/counter.js","content":"return 1\n"}]}"#,
        r#"{"files":[{"path":"src/counter.js","content":"a\u0000b"}]}"#,
        r#"{"files":[{"path":"src/counter.js","content":"one"},{"path":"src/counter.js","content":"two"}]}"#,
        r#"{"files":[{"path":"src/counter.js","content":"one","content":"two"}]}"#,
        r#"{"files":[{"path":"src/counter.js","content":"one","extra":0}]}"#,
        r#"{"files":[["src/counter.js","one"]]}"#,
        r#"{"files":[{"path":"src/counter.js","content":"new"}],"cmd":"fake-secret"}"#,
        r#"{"files":[{"path":"src/counter.js","content":"new"}]} {}"#,
        r#"text {"files":[{"path":"src/counter.js","content":"new"}]}"#,
    ] {
        let error = workspace.apply(invalid.as_bytes()).unwrap_err();
        assert!(
            !error.contains("fake-secret")
                && !error.contains("counter.js")
                && !error.contains("check.sh")
        );
        assert!(workspace.validator().is_err());
    }
    let large =
        serde_json::json!({"files":[{"path":"src/counter.js","content":"x".repeat(1024*1024)}]});
    assert!(workspace
        .apply(&serde_json::to_vec(&large).unwrap())
        .is_err());
    assert_eq!(baseline(repo, &spec).unwrap(), base);
}

#[test]
fn actual_sandbox_can_verify_but_cannot_read_origin_or_write_candidate_or_host() {
    let (dir, spec) = setup("exit 1\n");
    let repo = dir.path();
    let script = format!(
        r#"
set -eu
[ "$HOME" = "$TMPDIR" ]
[ "$PATH" = /usr/bin:/bin ]
if /usr/bin/env | grep '^USER='; then exit 8; fi
echo ok > "$TMPDIR/result"
grep -q 'return 2' src/counter.js
grep -q 'support-only' support.txt
if cat '{repo}/support.txt'; then exit 9; fi
if /bin/sh -c 'echo bad > "{repo}/outside"'; then exit 10; fi
if /bin/sh -c 'echo bad > src/counter.js'; then exit 11; fi
if /bin/sh -c 'echo bad > src/new'; then exit 12; fi
if chmod u+w check.sh; then exit 13; fi
exit 0
"#,
        repo = repo.display()
    );
    fs::write(repo.join("check.sh"), script).unwrap();
    save(repo);
    let base = baseline(repo, &spec).unwrap();
    let (_owner, mut work) = prepare(repo, &spec, &base).unwrap();
    work.apply(OK).unwrap();
    let mut command = work.validator().unwrap();
    assert_eq!(command.get_program(), "/usr/bin/sandbox-exec");
    assert!(!command.get_envs().any(|(key, _)| key == "DEVELOPER_DIR"));
    let result = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(0));
    assert!(!repo.join("outside").exists());
    assert_eq!(baseline(repo, &spec).unwrap(), base);
}

#[test]
fn validator_enumerates_read_only_fixtures_with_spaces_and_unicode() {
    let script = r#"
actual=$(cat src/counter.js) || exit 1
for fixture in tests/cases/*.txt; do
    expected=$(cat "$fixture") || exit 1
    [ "$actual" = "$expected" ] || exit 42
done
"#;
    for name in ["edge case.txt", "边界.txt"] {
        let (dir, spec) = setup(script);
        let repo = dir.path();
        fs::create_dir_all(repo.join("tests/cases")).unwrap();
        fs::write(repo.join("tests/cases/basic.txt"), "return 2").unwrap();
        let fixture = format!("tests/cases/{name}");
        fs::write(repo.join(&fixture), "return 3").unwrap();
        save(repo);

        let mut invalid = spec.clone();
        invalid.paths = vec![fixture.clone()];
        assert!(baseline(repo, &invalid).is_err());
        let base = baseline(repo, &spec).unwrap();
        let (_owner, mut work) = prepare(repo, &spec, &base).unwrap();
        let prompt = String::from_utf8(work.prompt().unwrap()).unwrap();
        assert!(!prompt.contains("return 3"));
        let proposal = serde_json::json!({"files":[{"path":fixture,"content":"return 2"}]});
        assert!(work.apply(&serde_json::to_vec(&proposal).unwrap()).is_err());
        work.apply(OK).unwrap();
        let result = work
            .validator()
            .unwrap()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(42), "{fixture}");
    }
}

#[test]
fn validator_cannot_contact_a_live_loopback_listener() {
    use std::net::TcpListener;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let script =
        format!("test -x /usr/bin/nc || exit 77\n/usr/bin/nc -n -z -G 1 -w 1 127.0.0.1 {port}\n");
    let (dir, spec) = setup(&script);
    let base = baseline(dir.path(), &spec).unwrap();
    let (_owner, mut work) = prepare(dir.path(), &spec, &base).unwrap();
    work.apply(OK).unwrap();

    // Check that this exact command can reach our private listener without
    // the profile. A missing binary or inactive listener must not count as denial.
    let control = Command::new("/bin/sh")
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg("check.sh")
        .output()
        .unwrap();
    assert!(control.status.success(), "{control:?}");
    drop(listener.accept().unwrap());
    let restricted = work.validator().unwrap().output().unwrap();
    assert_eq!(restricted.status.code(), Some(1), "{restricted:?}");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn actual_sandbox_preserves_failure_of_the_baseline_script() {
    let (dir, spec) = setup("exit 23\n");
    let repo = dir.path();
    let base = baseline(repo, &spec).unwrap();
    let (_owner, mut work) = prepare(repo, &spec, &base).unwrap();
    fs::write(repo.join("check.sh"), "exit 0\n").unwrap();
    fs::write(work.worker_dir().join("check.sh"), "exit 0\n").unwrap();
    work.apply(OK).unwrap();
    let result = work
        .validator()
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(23));
}
