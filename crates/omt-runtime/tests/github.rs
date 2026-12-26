//! GitHub operator API, tested across a live, disposable daemon. Only normalized
//! metadata crosses this boundary. The CLI/desktop tests cover remote reads.
#![allow(dead_code)]
mod common;
use common::{authed, connected_client, DaemonProcess, RpcError, TestClient, TestCtx};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

struct Client {
    socket: TestClient,
    credential: Value,
    home: Value,
}

impl Client {
    fn new(endpoint: &str, kind: &str) -> Self {
        let (socket, credential) = connected_client(endpoint, kind).unwrap();
        let home = credential["homes"][0].clone();
        assert!(home.is_string());
        Self {
            socket,
            credential,
            home,
        }
    }

    fn request(&mut self, method: &str, mut args: Value) -> Result<Value, RpcError> {
        args["homeId"] = self.home.clone();
        self.socket.call(method, authed(args, &self.credential))
    }

    fn call(&mut self, method: &str, args: Value) -> Value {
        self.request(method, args)
            .unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    fn refused(&mut self, method: &str, args: Value) {
        match self.request(method, args) {
            Err(RpcError::Problem { code, details }) => {
                assert_ne!(details["kind"], "method");
                assert!(
                    !matches!(code.as_str(), "IO" | "INTERNAL" | "INTERNAL_ERROR"),
                    "{method}: {code} {details}"
                );
            }
            other => panic!("{method} should be refused: {other:?}"),
        }
    }

    fn node(&mut self, kind: &str, parent: &Value) -> Value {
        self.call(
            "node/create",
            json!({"type":kind,"title":"local","parentId":parent}),
        )["node"]["nodeId"]
            .clone()
    }

    fn detail(&mut self, node: &Value) -> Value {
        self.call("node/get", json!({"nodeId":node}))
    }

    fn configure(
        &mut self,
        root: &std::path::Path,
        parent: &Value,
        repo_id: &str,
        name: &str,
    ) -> Value {
        self.call(
            "github/configure",
            json!({"repository":{"repositoryId":repo_id,"fullName":name,"private":false},
            "parentId":parent,"codeDir":root,"enabled":true}),
        )["project"]
            .clone()
    }
}

fn start(ctx: &TestCtx) -> (DaemonProcess, String, Client) {
    let proc = DaemonProcess::spawn(ctx, &["--home", ctx.home_str()]);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(d) = common::Descriptor::read(&ctx.runtime_dir) {
            let c = Client::new(&d.endpoint, "cli");
            return (proc, d.endpoint, c);
        }
        assert!(
            proc.is_alive() && Instant::now() < deadline,
            "daemon startup failed: {}",
            proc.stderr_text()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn shutdown(mut proc: DaemonProcess, client: Client) {
    drop(client);
    // SAFETY: the handle owns this isolated daemon and we have not waited on it.
    unsafe {
        libc::kill(proc.pid() as i32, libc::SIGTERM);
    }
    assert!(proc.wait_with_timeout(Duration::from_secs(15)).is_some());
}

fn issue() -> Value {
    json!({"repositoryId":"9007199254740993","issueId":"882","number":42,"repository":"acme/app","private":false,
           "open":true,"ready":true,"contentHash":"11".repeat(32)})
}

fn setup(ctx: &TestCtx) -> (DaemonProcess, String, Client, Value, Value) {
    let (proc, endpoint, mut c) = start(ctx);
    let epic = c.node("epic", &Value::Null);
    let parent = c.node("story", &epic);
    let project = c.configure(
        &ctx.dir.path().canonicalize().unwrap(),
        &parent,
        "9007199254740993",
        "acme/app",
    );
    (proc, endpoint, c, parent, project)
}

fn create(project: &Value, source: &Value) -> Value {
    json!({"action":"create","projectRevision":project["revision"],"source":source})
}

#[test]
fn explicit_home_and_local_operator_required_even_for_metadata() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut cli) = start(&ctx);
    for kind in ["external", "mcp", "dsh"] {
        let mut denied = Client::new(&ep, kind);
        for op in ["github/state", "github/configure", "github/link"] {
            assert!(
                matches!(denied.request(op,json!({})),Err(RpcError::Problem{code,..}) if code=="FORBIDDEN")
            );
        }
    }
    assert!(cli
        .socket
        .call("github/state", authed(json!({}), &cli.credential))
        .is_err());
    assert_eq!(cli.call("github/state", json!({}))["projects"], json!([]));
    let mut desktop = Client::new(&ep, "desktop");
    assert_eq!(
        desktop.call("github/state", json!({}))["bindings"],
        json!([])
    );
    let epic = cli.node("epic", &Value::Null);
    cli.refused(
        "github/configure",
        json!({"repository":{"repositoryId":"23","fullName":"acme/app","private":false},
        "parentId":epic,"codeDir":ctx.dir.path(),"enabled":true}),
    );
    cli.refused("github/link", create(&json!({"revision":"oops"}), &issue()));
}

#[test]
fn restored_copy_with_same_home_id_cannot_redirect_state_or_localize() {
    use omt_storage::{backup, clock::FixedClock};
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, project) = setup(&ctx);
    let node = c.call("github/link", create(&project, &issue()))["nodeId"].clone();
    let original = c.detail(&node);
    let path = original["node"]["path"].as_str().unwrap();
    c.call(
        "github/link",
        json!({"action":"unlink","projectRevision":project["revision"],
        "source":issue(),"nodeId":node,"expectedRevision":original["node"]["revision"]}),
    );
    let reviewed = c.call("github/state", json!({"source":issue()}));
    let binding = &reviewed["match"];
    let bundle = ctx.dir.path().join("bundle");
    let copy = ctx.dir.path().join("restored");
    backup::backup_home(&ctx.home, &bundle, &FixedClock::at_ms(0)).unwrap();
    backup::restore_home(&bundle, &copy).unwrap();
    let before = std::fs::read(ctx.home.join(path)).unwrap();
    let declared = c
        .socket
        .call(
            "home/declare",
            authed(json!({"path":copy,"expectedHomeId":c.home}), &c.credential),
        )
        .unwrap();
    assert_eq!(declared["homeId"], c.home);

    // The original connection enrolled before the restore. Each RPC must
    // choose the actor and check uniqueness against one live snapshot.
    let state = c.request("github/state", json!({}));
    let rewrite = c.request(
        "github/link",
        json!({"action":"localize",
        "projectRevision":project["revision"],"source":issue(),"nodeId":node,
        "expectedRevision":binding["revision"],"expectedFileSha256":binding["fileSha256"],
        "title":"local only","body":"new instructions"}),
    );
    for result in [state, rewrite] {
        assert!(
            matches!(result, Err(RpcError::Problem { ref code, ref details })
            if code == "CONFLICT" && details["rule"] == "ambiguous-home-id"),
            "{result:?}"
        );
    }
    // Both the path-based CLI and ID-based desktop must also refuse a
    // duplicate handshake, even when connecting to an older daemon.
    let operator = omt_exec::local::Ctx {
        runtime_dir: ctx.runtime_dir.clone(),
        omt_bin: env!("CARGO_BIN_EXE_omt").into(),
        daemon_bin: None,
    };
    for args in [
        json!({"action":"state","home":copy}),
        json!({"action":"state","homeId":c.home}),
    ] {
        let err = omt_exec::github::operator::call(&operator, args).unwrap_err();
        assert_eq!(err.code, "CONFLICT");
        assert_eq!(err.details.unwrap()["rule"], "ambiguous-home-id");
    }
    assert_eq!(std::fs::read(ctx.home.join(path)).unwrap(), before);
    assert_eq!(std::fs::read(copy.join(path)).unwrap(), before);

    let other = c
        .socket
        .call(
            "home/declare",
            authed(json!({"path":ctx.global_home}), &c.credential),
        )
        .unwrap();
    assert_ne!(other["homeId"], c.home);
    let state = omt_exec::github::operator::call(
        &operator,
        json!({"action":"state","homeId":other["homeId"]}),
    )
    .unwrap();
    assert_eq!(state["homeId"], other["homeId"]);
    assert_eq!(state["bindings"], json!([]));
}

#[test]
fn closing_a_restored_copy_only_evicts_its_own_actor() {
    use omt_runtime::homes::{HomeKind, Homes};
    use omt_storage::{backup, clock::FixedClock};
    use std::sync::Arc;
    let ctx = TestCtx::spawn();
    let homes = Homes::new();
    let open = |path| {
        homes
            .open(
                path,
                HomeKind::Workspace,
                None,
                Arc::new(FixedClock::at_ms(0)),
                &Default::default(),
            )
            .unwrap()
    };
    let original = open(ctx.home.clone());
    let bundle = ctx.dir.path().join("bundle");
    let copy = ctx.dir.path().join("restored");
    backup::backup_home(&ctx.home, &bundle, &FixedClock::at_ms(0)).unwrap();
    backup::restore_home(&bundle, &copy).unwrap();
    let restored = open(copy);
    assert_eq!(restored.home_id, original.home_id);
    assert!(restored.request_shutdown());
    let deadline = Instant::now() + Duration::from_secs(5);
    while homes.live_actor_count() > 1 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let remaining = homes.list();
    homes.shutdown_all();
    assert_eq!(remaining.len(), 1);
    assert!(Arc::ptr_eq(&original, &remaining[0]));
}

#[test]
fn first_import_is_atomic_and_duplicate_client_reuses_ticket_without_a_run() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut c, parent, project) = setup(&ctx);
    let initial = c.call("github/state", json!({"source":issue()}));
    assert_eq!(initial["bindings"], json!([]));
    let mut second = Client::new(&ep, "desktop");
    let request = create(&project, &issue());
    let same = request.clone();
    let other = std::thread::spawn(move || second.call("github/link", same));
    let created = c.call("github/link", request.clone());
    let node = created["nodeId"].clone();
    assert!(node.is_string());
    assert_eq!(other.join().unwrap()["nodeId"], node);
    assert_eq!(c.call("github/link", request)["nodeId"], node);
    let state = c.call("github/state", json!({"source":issue()}));
    assert_eq!(state["match"]["nodeId"], node);
    assert_eq!(state["bindings"].as_array().unwrap().len(), 1);
    let detail = c.detail(&node);
    assert_eq!(detail["parent"]["nodeId"], parent);
    assert_eq!(detail["executionRestricted"], true);
    assert_eq!(detail["runs"], json!([]));
    let mut another = issue();
    another["repositoryId"] = "5".into();
    another["issueId"] = "77".into();
    another["repository"] = "acme/other".into();
    let other_project = c.configure(
        &ctx.dir.path().canonicalize().unwrap(),
        &parent,
        "5",
        "acme/other",
    );
    let id2 = c.call("github/link", create(&other_project, &another))["nodeId"].clone();
    assert!(id2.is_string() && node != id2);
    another["issueId"] = "882".into();
    c.refused("github/link", create(&other_project, &another));
    let mut replaced = issue();
    replaced["issueId"] = "9".into();
    c.refused("github/link", create(&project, &replaced));
    let path = ctx.home.join(detail["node"]["path"].as_str().unwrap());
    std::fs::remove_file(&path).unwrap();
    c.refused("github/link", create(&project, &issue()));
    let state = c.call("github/state", json!({}));
    assert!(state["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["nodeId"] == node && b["missing"] == true));
    assert_eq!(state["bindings"].as_array().unwrap().len(), 2);
}

#[test]
fn attach_refresh_detach_relink_preserves_notes_and_protects_children() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut c, parent, project) = setup(&ctx);
    let mut desktop = Client::new(&ep, "desktop");
    let node = c.node("ticket", &parent);
    let child = c.node("subticket", &node);
    let other = c.node("ticket", &parent);
    let mut source = issue();
    let mut args = json!({"action":"attach","projectRevision":project["revision"],"source":source,"nodeId":node,
        "expectedRevision":c.detail(&node)["node"]["revision"]});
    c.call("github/link", args.clone());
    for id in [&node, &child] {
        c.refused("run/create", json!({"nodeIds":[id]}));
        desktop.refused("node/execute", json!({"nodeId":id}));
    }
    let run = c.call("run/create", json!({"nodeIds":[other]}));
    c.refused(
        "run/add-members",
        json!({"runId":run["run"]["runId"],"nodeIds":[child]}),
    );
    args["nodeId"] = other.clone();
    c.refused("github/link", args.clone());
    args["nodeId"] = node.clone();
    c.call(
        "node/update",
        json!({"nodeId":node,"changes":{"body":"keep my notes"}}),
    );
    source["contentHash"] = "22".repeat(32).into();
    let state = c.call("github/state", json!({"source":source}));
    assert_eq!(state["match"]["source"], issue());
    args["action"] = "accept".into();
    args["source"] = source.clone();
    c.refused("github/link", args.clone());
    for act in ["accept", "unlink", "attach", "unlink"] {
        args["action"] = act.into();
        args["expectedRevision"] = c.detail(&node)["node"]["revision"].clone();
        assert_eq!(c.call("github/link", args.clone())["nodeId"], node);
        let d = c.detail(&node);
        assert_eq!(d["executionRestricted"], true);
        assert!(d["body"].as_str().unwrap().contains("keep my notes"));
        c.refused("run/create", json!({"nodeIds":[node]}));
        if act == "unlink" {
            c.refused("github/link", create(&project, &source));
        }
    }
    args["action"] = "localize".into();
    args["expectedRevision"] = c.detail(&node)["node"]["revision"].clone();
    c.refused("github/link", args.clone());
    args["title"] = "local only".into();
    args["body"] = "revised instructions".into();
    for invalid in [None, Some(json!("invalid"))] {
        if let Some(digest) = invalid {
            args["expectedFileSha256"] = digest;
        }
        assert!(matches!(c.request("github/link", args.clone()),
            Err(RpcError::Problem { code, details }) if code == "INVALID_INPUT" && details["field"] == "expectedFileSha256"));
    }
    let detail = c.detail(&node);
    let path = ctx.home.join(detail["node"]["path"].as_str().unwrap());
    let original = std::fs::read_to_string(&path).unwrap();
    let binding = &c.call("github/state", json!({"source":source}))["match"];
    assert_eq!(
        binding["fileSha256"],
        omt_storage::files::sha256_hex(&original)
    );
    args["expectedFileSha256"] = binding["fileSha256"].clone();
    // The operator may have already rechecked its receipt before this edit.
    let edited = format!("{original}\neditor note\n");
    std::fs::write(&path, &edited).unwrap();
    assert!(matches!(c.request("github/link", args.clone()),
        Err(RpcError::Problem { code, .. }) if code == "CONFLICT"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    let fresh = c.call("github/state", json!({"source":source}));
    assert_eq!(fresh["match"]["detached"], true);
    assert_eq!(fresh["match"]["revision"], args["expectedRevision"]);
    args["expectedFileSha256"] = fresh["match"]["fileSha256"].clone();
    c.call("github/link", args);
    assert_ne!(c.detail(&node)["executionRestricted"], true);
    c.call("run/create", json!({"nodeIds":[node]}));
}

#[test]
fn unlinked_ticket_in_active_run_is_never_reassigned() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, parent, project) = setup(&ctx);
    let node = c.node("ticket", &parent);
    c.call("run/create", json!({"nodeIds":[node]}));
    let revision = c.detail(&node)["node"]["revision"].clone();
    c.refused(
        "github/link",
        json!({"action":"attach","nodeId":node,"projectRevision":project["revision"],
        "source": issue(),"expectedRevision":revision}),
    );
    assert_eq!(c.call("github/state", json!({}))["bindings"], json!([]));
}

#[test]
fn scopes_disabled_mapping_and_stale_project_cannot_link() {
    let ctx = TestCtx::spawn();
    let (_p, ep, mut c, parent, project) = setup(&ctx);
    let mut nested = TestClient::connect(&ep).unwrap();
    let base = c.credential["principalId"].as_str().unwrap();
    for scope in [
        json!({"actorNamespace":format!("{base}/exec:worker")}),
        json!({"operations":["node","run"]}),
        json!({"homes":["h_others999"]}),
    ] {
        let (_, auth) = common::enroll(&mut nested, "cli", scope).unwrap();
        let args = authed(json!({"homeId":c.home}), &auth);
        assert!(
            matches!(nested.call("github/state",args),Err(RpcError::Problem{code,..}) if code=="FORBIDDEN")
        );
    }
    let mut mapping = json!({"repository":project["repository"],"parentId":parent,"codeDir":project["codeDir"],
        "enabled":false,"expectedRevision":project["revision"]});
    let disabled = c.call("github/configure", mapping.clone())["project"].clone();
    c.refused("github/link", create(&project, &issue()));
    c.refused("github/link", create(&disabled, &issue()));
    mapping["enabled"] = true.into();
    c.refused("github/configure", mapping.clone());
    mapping["expectedRevision"] = disabled["revision"].clone();
    let updated = c.call("github/configure", mapping)["project"].clone();
    c.refused("github/link", create(&project, &issue()));
    let mut bad = create(&updated, &issue());
    bad["source"]["body"] = "untrusted issue body".into();
    c.refused("github/link", bad);
    let mut bad = create(&updated, &issue());
    bad["body"] = "untrusted issue body".into();
    c.refused("github/link", bad);
    assert_eq!(c.call("github/state", json!({}))["bindings"], json!([]));
    let node = c.call("github/link", create(&updated, &issue()))["nodeId"].clone();
    let mut renamed = issue();
    renamed["repository"] = "acme/new-name".into();
    c.call("github/link",json!({"action":"accept","nodeId":node,"source":renamed,"projectRevision":updated["revision"],"expectedRevision":1}));
    let after = c.call("github/state", json!({"source":renamed}));
    assert_eq!(after["match"]["source"], renamed);
    assert_eq!(after["match"]["nodeId"], node);
}

#[test]
fn private_metadata_stays_out_of_markdown_and_shared_views() {
    let ctx = TestCtx::spawn();
    let (_p, ep, mut c, parent, project) = setup(&ctx);
    let mut mcp = Client::new(&ep, "mcp");
    let mut src = issue();
    src["private"] = true.into();
    src["repository"] = "acme/hidden-tool".into();
    let config = c.call(
        "github/configure",
        json!({"repository":{"repositoryId":src["repositoryId"],"private":true,
        "fullName":src["repository"]},"parentId":parent,"codeDir":project["codeDir"],"enabled":true,
        "expectedRevision":project["revision"]}),
    )["project"]
        .clone();
    let id = c.call("github/link", create(&config, &src))["nodeId"].clone();
    let row = mcp.detail(&id);
    let text =
        std::fs::read_to_string(ctx.home.join(row["node"]["path"].as_str().unwrap())).unwrap();
    assert!(text.contains("githubIssue: v1:linked:"));
    for secret in ["hidden-tool", "#42", "9007199254740993"] {
        assert!(!text.contains(secret));
        assert!(!row.to_string().contains(secret));
    }
    mcp.refused("run/create", json!({"nodeIds":[id]}));
}

#[test]
fn marker_from_checkout_blocks_existing_run_before_reindex() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c) = start(&ctx);
    let e = c.node("epic", &Value::Null);
    let s = c.node("story", &e);
    let id = c.node("ticket", &s);
    let path = ctx
        .home
        .join(c.detail(&id)["node"]["path"].as_str().unwrap());
    let run = c.call("run/create", json!({"nodeIds":[id]}))["run"]["runId"].clone();
    c.call("run/control", json!({"runId":run,"action":"start"}));
    let original = std::fs::read_to_string(&path).unwrap();
    let marker = format!(
        "---\ngithubIssue: v1:linked:{}:{}\n",
        "0a".repeat(32),
        "0b".repeat(32)
    );
    std::fs::write(&path, original.replacen("---\n", &marker, 1)).unwrap();
    assert_eq!(c.detail(&id)["executionRestricted"], true);
    c.refused("run/claim", json!({"runId":run}));
    let view = c.call("run/get", json!({"runId":run}));
    assert_eq!(view["items"][0]["state"], "pending");
    assert_eq!(view["executionRestricted"], true);
}

#[test]
fn parent_checkout_after_claim_blocks_report_and_pending_controls_before_reindex() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c) = start(&ctx);
    let epic = c.node("epic", &Value::Null);
    let story = c.node("story", &epic);
    let parent = c.node("ticket", &story);
    let child = c.node("subticket", &parent);
    let local = c.node("ticket", &story);
    let path = ctx
        .home
        .join(c.detail(&parent)["node"]["path"].as_str().unwrap());
    let running = c.call("run/create", json!({"nodeIds":[child]}))["run"]["runId"].clone();
    let pending = c.call("run/create", json!({"nodeIds":[local,child]}))["run"]["runId"].clone();
    c.call("run/control", json!({"runId":running,"action":"start"}));
    let claim = c.call("run/claim", json!({"runId":running}));
    let before = c.detail(&child)["node"].clone();
    let original = std::fs::read_to_string(&path).unwrap();
    let marker = format!(
        "---\ngithubIssue: v1:linked:{}:{}\n",
        "0a".repeat(32),
        "0b".repeat(32)
    );
    std::fs::write(&path, original.replacen("---\n", &marker, 1)).unwrap();
    let report = json!({"runId":running,"nodeId":child,"leaseToken":claim["lease"]["token"],"outcome":"done"});
    for (method, args) in [
        ("run/report", report.clone()),
        ("run/control", json!({"runId":pending,"action":"start"})),
        (
            "run/control",
            json!({"runId":pending,"action":"remove","nodeId":local}),
        ),
    ] {
        let result = c.request(method, args);
        assert!(
            matches!(&result, Err(RpcError::Problem { code, details }) if code=="CONFLICT" && details["rule"]=="github"),
            "{result:?}"
        );
    }
    assert_eq!(c.detail(&child)["node"], before);
    let view = c.call("run/get", json!({"runId":pending}));
    assert_eq!(view["items"][1]["state"], "pending");
    assert_eq!(view["executionRestricted"], true);
    assert_eq!(view["canCancel"], true);
    c.call("run/control", json!({"runId":pending,"action":"cancel"}));
    // A denied report must leave the lease intact if checkout is undone.
    std::fs::write(path, original).unwrap();
    c.call("run/report", report);
    assert_eq!(c.detail(&child)["node"]["status"], "done");
}

#[test]
fn sibling_run_polls_only_the_current_parent_frontmatter() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c) = start(&ctx);
    let epic = c.node("epic", &Value::Null);
    let story = c.node("story", &epic);
    let ticket = c.node("ticket", &story);
    let first = c.node("subticket", &ticket);
    let second = c.node("subticket", &ticket);
    let path = ctx
        .home
        .join(c.detail(&ticket)["node"]["path"].as_str().unwrap());
    let run = c.call("run/create", json!({"nodeIds":[second,first]}))["run"]["runId"].clone();
    let original = std::fs::read_to_string(&path).unwrap();
    let markdown = format!("\u{feff}{}", original.replace('\n', "\r\n"));
    // A detail poll should neither decode the body nor cache a negative
    // marker result across requests. A checkout can replace it at any time.
    let mut body = markdown.as_bytes().to_vec();
    body.push(0xff);
    std::fs::write(&path, body).unwrap();
    let view = c.call("run/get", json!({"runId":run}));
    assert!(view["executionRestricted"].is_null());
    assert_eq!(view["items"][0]["nodeId"], second);
    assert_eq!(view["items"][1]["nodeId"], first);
    assert_eq!(view["items"][1]["title"], "local");
    let marker = format!(
        "---\r\ngithubIssue: v1:linked:{}:{}\r\n",
        "ee".repeat(32),
        "ff".repeat(32)
    );
    std::fs::write(&path, markdown.replacen("---\r\n", &marker, 1)).unwrap();
    let view = c.call("run/get", json!({"runId":run}));
    assert_eq!(view["executionRestricted"], true);
    assert_eq!(view["canCancel"], true);
    std::fs::write(&path, markdown).unwrap();
    assert!(c.call("run/get", json!({"runId":run}))["executionRestricted"].is_null());
}

#[test]
fn unreadable_or_malformed_marker_allows_ordinary_cancel_and_publishes_the_change() {
    let ctx = TestCtx::spawn();
    let (_proc, endpoint, mut c, story, _) = setup(&ctx);
    let ticket = c.node("ticket", &story);
    let path = ctx
        .home
        .join(c.detail(&ticket)["node"]["path"].as_str().unwrap());
    let original = std::fs::read_to_string(&path).unwrap();
    let malformed = original.replacen("---\n", "---\ngithubIssue: invalid\n", 1);
    for bytes in [malformed.as_bytes(), &[0xff]] {
        let run = c.call("run/create", json!({"nodeIds":[ticket]}))["run"]["runId"].clone();
        c.call("run/control", json!({"runId":run,"action":"start"}));
        std::fs::write(&path, bytes).unwrap();
        let view = c.call("run/get", json!({"runId":run}));
        assert_eq!(view["executionRestricted"], true);
        assert_eq!(view["canCancel"], true);
        assert!(matches!(
            c.request("run/claim", json!({"runId":run})),
            Err(RpcError::Problem { .. })
        ));
        let mut observer = Client::new(&endpoint, "desktop");
        observer.call("events/resume", json!({"cursor":0}));
        let canceled = c.call("run/control", json!({"runId":run,"action":"cancel"}));
        assert_eq!(canceled["run"]["status"], "canceled");
        assert_eq!(canceled["canCancel"], false);
        let event = observer
            .socket
            .wait_notification("omt/event", Duration::from_secs(5))
            .unwrap();
        assert_eq!(event["type"], "run.changed");
        assert_eq!(event["payload"]["ref"]["runId"], run);
        std::fs::write(&path, &original).unwrap();
    }
}

fn ticket_spec() -> Value {
    json!({"goal":"Fix visible counter after switching sessions","paths":["src/counter.js"],
            "check":"tests/counter.sh","maxDurationSec":120})
}
fn preview_req(project: &Value, source: &Value, node: Option<&Value>) -> Value {
    let mut r = json!({"entry":if node.is_some(){"ticket"}else{"inbox"},
            "projectRevision":project["revision"],"source":source,"spec":ticket_spec(),
            "base":"a".repeat(40),"policyHash":"b".repeat(64)});
    if let Some(n) = node {
        r["nodeId"] = n.clone();
    }
    r
}

const SYNTHETIC: &str = "omt-test-credential-314159";

#[test]
fn direct_plan_rejects_credentials_without_echoing_or_persisting_them() {
    let ctx = TestCtx::spawn();
    let (proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    for (field, text) in [
        (
            "goal",
            format!("Fix counter\nAuthorization: Bearer {SYNTHETIC}"),
        ),
        ("model", format!("vendor/sk-{SYNTHETIC}")),
    ] {
        let mut args = preview_req(&p, &issue(), None);
        args["spec"][field] = text.into();
        args["homeId"] = c.home.clone();
        // TestClient::call drops the error message. Check the full wire response.
        let request = json!({"jsonrpc":"2.0","id":1001,"method":"github/plan",
            "params":authed(args, &c.credential)});
        c.socket.send_line(&request.to_string()).unwrap();
        let mut raw = String::new();
        c.socket.reader_line(&mut raw).unwrap();
        assert!(!raw.contains(SYNTHETIC));
        let reply: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(reply["error"]["data"]["code"], "INVALID_INPUT");
        assert_eq!(reply["error"]["data"]["details"]["field"], "spec");
        let leaked: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM meta WHERE instr(value, ?1) > 0)",
                [SYNTHETIC],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!leaked);
        assert!(!proc.stderr_text().contains(SYNTHETIC));
    }
}

#[test]
fn raw_github_credential_in_any_task_field_cannot_enter_metadata() {
    let ctx = TestCtx::spawn();
    let (proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    let synthetic = format!("github_pat_{}", "Example0".repeat(6));
    for (field, input) in [
        ("goal", json!(format!("修复 {synthetic} 相关的提示"))),
        ("model", json!(format!("vendor/{synthetic}"))),
        ("paths", json!([format!("lib/{synthetic}.js")])),
        ("check", json!(format!("ci/{synthetic}.sh"))),
    ] {
        let mut args = preview_req(&p, &issue(), None);
        args["spec"][field] = input;
        c.refused("github/plan", args);
        let leaked: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM meta WHERE instr(value, ?1) > 0)",
                [&synthetic],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!leaked);
        assert!(!proc.stderr_text().contains(&synthetic));
    }
}

#[test]
fn legacy_preview_with_credentials_is_neither_exposed_nor_confirmed() {
    use omt_storage::store;
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let old = c.plan(&p, &issue(), None);
    let valid = c.plan(&p, &issue(), None);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    let mut pending: Value =
        serde_json::from_str(&store::get_meta(&conn, "github.previews").unwrap().unwrap()).unwrap();
    pending["items"][0]["spec"]["goal"] = format!("Authorization: Bearer {SYNTHETIC}").into();
    store::set_meta(&conn, "github.previews", &pending.to_string()).unwrap();
    let state = c.call("github/state", json!({"previewId":old["previewId"]}));
    assert!(!state.to_string().contains(SYNTHETIC));
    assert!(state["preview"].is_null());
    // A direct confirmation must reject the same legacy data without a lookup.
    store::set_meta(&conn, "github.previews", &pending.to_string()).unwrap();
    c.refused("github/confirm", confirm(&old));
    assert_eq!(c.call("github/state", json!({}))["attempts"], json!([]));
    assert!(!store::get_meta(&conn, "github.previews")
        .unwrap()
        .unwrap()
        .contains(SYNTHETIC));
    c.approve(&valid);
}

#[test]
fn legacy_attempt_with_credentials_is_redacted_but_can_still_be_stopped() {
    use omt_storage::store;
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    for claimed in [false, true] {
        let old = c.plan(&p, &issue(), None);
        let a = c.approve(&old);
        if claimed {
            c.advance(step(&a, "claim"), "running");
        }
        let key = format!("github.attempt.{}", a["attemptId"].as_str().unwrap());
        let mut record: Value =
            serde_json::from_str(&store::get_meta(&conn, &key).unwrap().unwrap()).unwrap();
        record["attempt"]["preview"]["spec"]["model"] = format!("vendor/sk-{SYNTHETIC}").into();
        record["attempt"]["preview"]["spec"]["paths"] = json!([format!("example/{SYNTHETIC}.txt")]);
        record["attempt"]["preview"]["spec"]["check"] = json!(format!("{SYNTHETIC}.sh"));
        store::set_meta(&conn, &key, &record.to_string()).unwrap();
        let state = c.call("github/state", json!({}));
        assert_eq!(state["attempts"][0]["attemptId"], a["attemptId"]);
        assert!(!state.to_string().contains(SYNTHETIC));
        let lookup = c.lookup(&a);
        assert_eq!(lookup["attemptId"], a["attemptId"]);
        assert_eq!(lookup["state"], "stopping");
        assert!(!lookup.to_string().contains(SYNTHETIC));
        let replay = c.call("github/confirm", confirm(&old));
        assert_eq!(replay["created"], false);
        assert!(!replay.to_string().contains(SYNTHETIC));
        let stopped = if claimed {
            c.refused("github/attempt", report(&a));
            c.advance(step(&a, "stop"), "stopping");
            c.advance(step(&a, "stopped"), "stopped")
        } else {
            c.refused("github/attempt", step(&a, "claim"));
            c.advance(step(&a, "stop"), "stopped")
        };
        assert!(!stopped.to_string().contains(SYNTHETIC));
        assert!(!store::get_meta(&conn, &key)
            .unwrap()
            .unwrap()
            .contains(SYNTHETIC));
    }
}

#[test]
fn legacy_check_is_hidden_in_both_the_spec_and_verification_evidence() {
    use omt_storage::store;
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    let synthetic = format!("github_pat_{}", "Example0".repeat(6));
    for (exit, state) in [(1, "verificationFailed"), (0, "verified")] {
        let preview = c.plan(&p, &issue(), None);
        let a = c.approve(&preview);
        c.advance(step(&a, "claim"), "running");
        c.advance(report(&a), "reported");
        let verified = c.advance(verify(&a, exit), state);
        assert_eq!(verified["evidence"]["check"], preview["spec"]["check"]);

        let key = format!("github.attempt.{}", a["attemptId"].as_str().unwrap());
        let mut record: Value =
            serde_json::from_str(&store::get_meta(&conn, &key).unwrap().unwrap()).unwrap();
        let check = json!(format!("ci/{synthetic}.sh"));
        record["attempt"]["preview"]["spec"]["check"] = check.clone();
        record["attempt"]["evidence"]["check"] = check;
        store::set_meta(&conn, &key, &record.to_string()).unwrap();

        let history = c.call("github/state", json!({}));
        let lookup = c.call(
            "github/state",
            json!({"previewId":a["attemptId"],"lookupOnly":true}),
        );
        let replay = c.call("github/confirm", confirm(&preview));
        assert_eq!(replay["created"], false);
        for result in [&history, &lookup, &replay] {
            assert!(!result.to_string().contains(&synthetic));
        }
        for item in [
            &history["attempts"][0],
            &lookup["attempt"],
            &replay["attempt"],
        ] {
            assert_eq!(item["attemptId"], a["attemptId"]);
            assert_eq!(item["state"], state);
            assert_eq!(item["preview"]["spec"]["check"], "[hidden]");
            assert_eq!(item["evidence"]["check"], "[hidden]");
            assert_eq!(item["evidence"]["exitCode"], exit);
        }
    }
}

fn sync(project: &Value, mode: &str, sources: &[Value]) -> Value {
    json!({"mode":mode,"repositoryId":project["repository"]["repositoryId"],"projectRevision":project["revision"],"sources":sources})
}
fn proof() -> String {
    "d".repeat(64)
}
fn confirm(preview: &Value) -> Value {
    json!({"previewId":preview["previewId"],"source":preview["source"],
        "base":preview["base"],"policyHash":preview["policyHash"],"claimHash":omt_storage::files::sha256_hex(&proof())})
}
fn step(a: &Value, action: &str) -> Value {
    let preview = &a["preview"];
    json!({"attemptId":a["attemptId"],"action":action,"proof":proof(),
         "source":preview["source"],"base":preview["base"],"policyHash":preview["policyHash"]})
}
fn launch_failure(a: &Value) -> Value {
    json!({"attemptId":a["attemptId"],"action":"failed","reason":"launchFailed","proof":proof()})
}
fn report(a: &Value) -> Value {
    let mut r = step(a, "report");
    r["candidateHash"] = "c".repeat(64).into();
    r
}
fn verify(a: &Value, exit: i64) -> Value {
    let mut r = step(a, "verify");
    r["evidence"] = json!({"attemptId":a["attemptId"],"base":a["preview"]["base"],
        "candidateHash":"c".repeat(64),"check":a["preview"]["spec"]["check"],"exitCode":exit});
    r
}
impl Client {
    fn sync(&mut self, p: &Value, rows: &[Value]) -> Value {
        self.call("github/sync", sync(p, "complete", rows))["inbox"].clone()
    }
    fn plan(&mut self, p: &Value, source: &Value, node: Option<&Value>) -> Value {
        self.call("github/plan", preview_req(p, source, node))["preview"].clone()
    }
    fn approve(&mut self, plan: &Value) -> Value {
        let r = self.call("github/confirm", confirm(plan));
        assert_eq!(r["created"], true);
        assert_eq!(r["attempt"]["state"], "queued");
        r["attempt"].clone()
    }
    fn advance(&mut self, args: Value, state: &str) -> Value {
        let r = self.call("github/attempt", args);
        assert_eq!(r["attempt"]["state"], state);
        r["attempt"].clone()
    }
    fn lookup(&mut self, a: &Value) -> Value {
        self.call("github/state", json!({"previewId":a["attemptId"]}))["attempt"].clone()
    }
}

#[test]
fn binding_projects_local_plan_eligibility_for_linked_tickets() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, project) = setup(&ctx);
    let source = issue();
    let node = c.call("github/link", create(&project, &source))["nodeId"].clone();
    for status in ["open", "done", "skipped", "open"] {
        c.call(
            "node/update",
            json!({"nodeId":node,"changes":{"status":status}}),
        );
        let state = c.call("github/state", json!({"source":source}));
        for binding in [&state["bindings"][0], &state["match"]] {
            assert_eq!(binding["leaf"], true);
            assert_eq!(binding["active"], false);
            assert_eq!(binding["canPlan"], status == "open", "{status}");
        }
        if status != "open" {
            c.refused("github/plan", preview_req(&project, &source, Some(&node)));
        }
    }
    let preview = c.plan(&project, &source, Some(&node));
    c.approve(&preview);
    let state = c.call("github/state", json!({"source":source}));
    assert_eq!(state["match"]["active"], true);
    assert_eq!(state["match"]["canPlan"], false);
    c.refused("github/plan", preview_req(&project, &source, Some(&node)));
}

#[test]
fn complete_inbox_only_no_auto_dispatch_and_revocations_are_per_entry() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    c.refused("github/plan", preview_req(&p, &issue(), None));
    let inbox = c.sync(&p, &[issue(), issue()]);
    assert_eq!(inbox["sources"], json!([issue()]));
    let last = inbox["lastSuccessMs"].clone();
    let preview = c.plan(&p, &issue(), None);
    let unavailable = c.call("github/sync", sync(&p, "unavailable", &[]))["inbox"].clone();
    assert_eq!(unavailable["available"], false);
    assert_eq!(unavailable["lastSuccessMs"], last);
    c.refused("github/plan", preview_req(&p, &issue(), None));
    c.sync(&p, &[issue()]);
    c.refused("github/confirm", confirm(&preview));
    let preview = c.plan(&p, &issue(), None);
    let mut bare = issue();
    bare["ready"] = false.into();
    assert_eq!(
        c.sync(&p, std::slice::from_ref(&bare))["sources"],
        json!([])
    );
    c.sync(&p, &[issue()]);
    c.refused("github/confirm", confirm(&preview));
    let state = c.call("github/state", json!({}));
    assert_eq!(state["bindings"], json!([]));
    assert_eq!(state["attempts"], json!([]));
    let n = c.call("github/link", create(&p, &bare))["nodeId"].clone();
    let plan = c.plan(&p, &bare, Some(&n));
    c.sync(&p, &[issue()]);
    let a = c.approve(&plan);
    assert_eq!(a["nodeId"], n);
    assert_eq!(c.detail(&n)["runs"].as_array().unwrap().len(), 1);
    c.advance(step(&a, "claim"), "running");
    c.advance(step(&a, "failed"), "failed");
}

#[test]
fn stale_complete_response_cannot_cancel_another_readers_rate_limit() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut reader, _, p) = setup(&ctx);
    let mut observer = Client::new(&ep, "desktop");
    let prior = reader.sync(&p, &[issue()]);
    let stale = sync(&p, "complete", &[]);
    let mut limited = sync(&p, "unavailable", &[]);
    let deadline = prior["lastSuccessMs"].as_i64().unwrap() + 120_000;
    limited["retryAtMs"] = deadline.into();
    let paused = observer.call("github/sync", limited.clone())["inbox"].clone();
    assert_eq!(paused["available"], false);
    limited["retryAtMs"] = (deadline - 50_000).into();
    assert_eq!(
        reader.call("github/sync", limited)["inbox"]["retryAtMs"],
        deadline
    );
    let response = reader.request("github/sync", stale);
    let inbox = reader.call("github/state", json!({}))["inboxes"][0].clone();
    assert_eq!(inbox["available"], false);
    assert_eq!(inbox, paused);
    assert!(matches!(response, Err(RpcError::Problem {code, ..}) if code == "CONFLICT"));
}

#[test]
fn late_inbox_snapshot_cannot_revoke_a_new_unlabelled_ticket_dispatch() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut dispatcher, _, p) = setup(&ctx);
    let mut reader = Client::new(&ep, "desktop");
    let inbox = reader.sync(&p, &[issue()]);
    let pending = reader.plan(&p, &issue(), None);
    // The filtered listing is empty and the reader saw no bindings to recheck.
    let before = reader.call("github/state", json!({}));
    assert_eq!(before["bindings"], json!([]));
    let late = sync(&before["projects"][0], "complete", &[]);

    let mut bare = issue();
    bare["number"] = 43.into();
    bare["issueId"] = "883".into();
    bare["ready"] = false.into();
    let node = dispatcher.call("github/link", create(&p, &bare))["nodeId"].clone();
    let plan = dispatcher.plan(&p, &bare, Some(&node));
    let attempt = dispatcher.approve(&plan);
    dispatcher.advance(step(&attempt, "claim"), "running");

    let result = reader.request("github/sync", late);
    assert_eq!(reader.lookup(&attempt)["state"], "running");
    assert!(matches!(result, Err(RpcError::Problem { code, .. }) if code == "CONFLICT"));
    let state = reader.call("github/state", json!({"previewId":pending["previewId"]}));
    assert_eq!(state["inboxes"], json!([inbox]));
    assert_eq!(state["preview"], pending);

    // An explicit observation keeps the unlabelled ticket running until closure.
    assert_eq!(
        reader.sync(&p, std::slice::from_ref(&bare))["sources"],
        json!([])
    );
    assert_eq!(reader.lookup(&attempt)["state"], "running");
    reader.refused("github/confirm", confirm(&pending));
    bare["open"] = false.into();
    reader.sync(&p, &[bare]);
    assert_eq!(reader.lookup(&attempt)["state"], "stopping");
    dispatcher.advance(step(&attempt, "stopped"), "stopped");
}

#[test]
fn complete_snapshot_checks_live_links_only_in_the_refreshed_repository() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, parent, p) = setup(&ctx);
    let node = c.call("github/link", create(&p, &issue()))["nodeId"].clone();
    let other = c.configure(
        &ctx.dir.path().canonicalize().unwrap(),
        &parent,
        "99",
        "acme/other",
    );
    c.sync(&other, &[]);

    let mut reused = issue();
    reused["issueId"] = "883".into();
    let mut moved = issue();
    moved["number"] = 43.into();
    c.refused("github/sync", sync(&p, "complete", &[reused, moved]));

    let detail = c.detail(&node);
    c.call(
        "github/link",
        json!({"action":"unlink","projectRevision":p["revision"],"source":issue(),
            "nodeId":node,"expectedRevision":detail["node"]["revision"]}),
    );
    c.sync(&p, &[]);
}

#[test]
fn approval_has_one_consumer_and_one_managed_item_across_clients() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut c, parent, p) = setup(&ctx);
    let mut desktop = Client::new(&ep, "desktop");
    c.sync(&p, &[issue()]);
    let preview = c.plan(&p, &issue(), None);
    assert_eq!(preview["targetId"], parent);
    let req = confirm(&preview);
    let copy = req.clone();
    let other = std::thread::spawn(move || desktop.call("github/confirm", copy));
    let first = c.call("github/confirm", req.clone());
    let second = other.join().unwrap();
    assert_ne!(first["created"], second["created"]);
    assert_eq!(first["attempt"], second["attempt"]);
    let a = &first["attempt"];
    let node = &a["nodeId"];
    let run = &a["runId"];
    let view = c.call("run/get", json!({"runId":run}));
    assert_eq!(view["executionRestricted"], true);
    assert_eq!(view["items"].as_array().unwrap().len(), 1);
    assert_eq!(view["items"][0]["nodeId"], *node);
    assert_eq!(
        c.call("github/state", json!({}))["bindings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for (method, args) in [
        ("run/claim", json!({"runId":run})),
        ("run/control", json!({"runId":run,"action":"start"})),
        ("run/add-members", json!({"runId":run,"nodeIds":[node]})),
        (
            "run/report",
            json!({"runId":run,"nodeId":node,"outcome":"done"}),
        ),
    ] {
        c.refused(method, args);
    }
    let mut forged = step(a, "claim");
    forged["proof"] = "a".repeat(64).into();
    c.refused("github/attempt", forged);
    c.advance(step(a, "claim"), "running");
    c.refused("github/attempt", step(a, "claim"));
    c.refused("github/attempt", verify(a, 0));
    c.advance(report(a), "reported");
    let mut stale = verify(a, 0);
    stale["evidence"]["candidateHash"] = "f".repeat(64).into();
    c.refused("github/attempt", stale);
    c.advance(verify(a, 1), "verificationFailed");
    let replay = c.call("github/confirm", req);
    assert_eq!(replay["created"], false);
    assert_eq!(replay["attempt"]["state"], "verificationFailed");
    let next = c.plan(&p, &issue(), Some(node));
    let alternate = c.plan(&p, &issue(), None);
    assert_eq!(next["previousAttemptId"], a["attemptId"]);
    let a2 = c.approve(&next);
    assert_ne!(a2["runId"], *run);
    assert_eq!(a2["nodeId"], *node);
    let duplicate = c.call("github/confirm", confirm(&alternate));
    assert_eq!(duplicate["created"], false);
    assert_eq!(duplicate["attempt"]["attemptId"], a2["attemptId"]);
    c.advance(step(&a2, "claim"), "running");
    c.advance(report(&a2), "reported");
    let mut stale = verify(&a2, 0);
    stale["evidence"]["attemptId"] = a["attemptId"].clone();
    c.refused("github/attempt", stale);
    let done = c.advance(verify(&a2, 0), "verified");
    assert_eq!(done["evidence"]["exitCode"], 0);
    assert_ne!(c.detail(node)["node"]["status"], "done");
    let state = c.call("github/state", json!({}));
    assert_eq!(state["attempts"].as_array().unwrap().len(), 2);
    assert!(!state.to_string().contains(&proof()));
    assert!(!state.to_string().contains("claimHash"));
    let duplicate = c.call("github/confirm", confirm(&alternate));
    assert_eq!(duplicate["created"], false);
    assert_eq!(duplicate["attempt"], done);

    let mut retry = preview_req(&p, &issue(), Some(node));
    retry["spec"]["goal"] = "Fix an unrelated retry".into();
    let third = c.call("github/plan", retry)["preview"].clone();
    assert_eq!(third["previousAttemptId"], a2["attemptId"]);
    let a3 = c.approve(&third);
    assert_ne!(a3["attemptId"], a2["attemptId"]);
    // A confirmed ID still resolves to its own attempt. Its sibling cannot
    // drift to the next generation or remain available for confirmation.
    assert_eq!(c.call("github/confirm", confirm(&next))["attempt"], done);
    assert!(matches!(
        c.request("github/confirm", confirm(&alternate)),
        Err(RpcError::Problem { code, .. }) if code == "CONFLICT"
    ));
    let stale = json!({"previewId":alternate["previewId"]});
    assert!(c.call("github/state", stale.clone())["preview"].is_null());
    assert_eq!(c.call("github/discard", stale)["discarded"], false);
    assert_eq!(c.lookup(&a3), a3);
}

#[test]
fn unclaimed_attempt_remains_recoverable_beyond_the_recent_history_limit() {
    let ctx = TestCtx::spawn();
    let (_proc, endpoint, mut c, _, p) = setup(&ctx);
    let mut other = issue();
    other["issueId"] = "883".into();
    other["number"] = 43.into();
    c.sync(&p, &[issue(), other.clone()]);
    let preview = c.plan(&p, &issue(), None);
    let lost = c.approve(&preview);
    for _ in 0..100 {
        let plan = c.plan(&p, &other, None);
        let attempt = c.approve(&plan);
        c.advance(step(&attempt, "stop"), "stopped");
    }
    let plan = c.plan(&p, &other, None);
    let latest = c.approve(&plan);
    c.advance(step(&lost, "unknown"), "unknown");

    // A new operator has no saved preview ID and no shim registration.
    let mut desktop = Client::new(&endpoint, "desktop");
    let state = desktop.call("github/state", json!({}));
    let attempts = state["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 101);
    assert_eq!(attempts[0], latest);
    let recovered = &attempts[100];
    assert_eq!(recovered["attemptId"], lost["attemptId"]);
    assert_eq!(recovered["state"], "unknown");
    desktop.advance(
        json!({"action":"stop","attemptId":recovered["attemptId"]}),
        "stopped",
    );
    let state = desktop.call("github/state", json!({}));
    let attempts = state["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 100);
    assert!(!attempts.iter().any(|a| a["attemptId"] == lost["attemptId"]));
    let retry = desktop.plan(&p, &issue(), None);
    assert_eq!(retry["previousAttemptId"], lost["attemptId"]);
}

#[test]
fn dedicated_run_preserves_member_history_across_restart() {
    let ctx = TestCtx::spawn();
    let (proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let plan = c.plan(&p, &issue(), None);
    let a = c.approve(&plan);
    let run = json!({"runId":a["runId"]});
    assert_eq!(c.call("run/get", run.clone())["canCancel"], false);
    c.refused("run/control", json!({"runId":a["runId"],"action":"cancel"}));
    let item = |c: &mut Client| c.call("run/get", run.clone())["items"][0].clone();
    assert!(item(&mut c)["startedAt"].is_null());
    let cursor = c.call("events/resume", json!({"cursor":0}))["cursor"].clone();
    c.advance(step(&a, "claim"), "running");
    let started = item(&mut c)["startedAt"].clone();
    assert!(started.is_string());
    c.advance(report(&a), "reported");
    assert_eq!(item(&mut c)["startedAt"], started);
    c.advance(verify(&a, 0), "verified");
    let done = item(&mut c);
    assert_eq!(done["startedAt"], started);
    assert!(done["finishedAt"].is_string());
    shutdown(proc, c);
    let (_reopened, _, mut c) = start(&ctx);
    assert_eq!(item(&mut c), done);

    let page = c.call("events/resume", json!({"cursor":cursor}));
    let events = page["events"].as_array().unwrap();
    let run_event = json!({"kind":"run.changed","ref":{"homeId":c.home,"runId":a["runId"]}});
    let item_event = |state: &str| {
        json!({"kind":"run.item_changed","state":state,
        "ref":{"homeId":c.home,"runId":a["runId"],"nodeId":a["nodeId"]}})
    };
    // Only claim and verification also change the Run status. No event
    // carries the private spec, approval, proof, or candidate.
    let expected = [
        item_event("running"),
        run_event.clone(),
        item_event("awaiting_confirmation"),
        item_event("done"),
        run_event,
    ];
    assert_eq!(events.len(), expected.len());
    for (event, payload) in events.iter().zip(expected) {
        assert_eq!(event["type"], payload["kind"]);
        assert_eq!(event["payload"], payload);
    }
}

#[test]
fn changing_target_before_consent_or_claim_never_expands_a_ticket() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    let n = c.call("github/link", create(&p, &issue()))["nodeId"].clone();
    let preview = c.plan(&p, &issue(), Some(&n));
    c.call(
        "node/update",
        json!({"nodeId":n,"changes":{"body":"revised goal"}}),
    );
    c.refused("github/confirm", confirm(&preview));
    for (key, value) in [("base", "9".repeat(40)), ("policyHash", "b1".repeat(32))] {
        let mut q = confirm(&c.plan(&p, &issue(), Some(&n)));
        q[key] = value.into();
        c.refused("github/confirm", q);
    }
    let mut q = confirm(&c.plan(&p, &issue(), Some(&n)));
    q["source"]["contentHash"] = "88".repeat(32).into();
    c.refused("github/confirm", q);
    let first = c.plan(&p, &issue(), Some(&n));
    let a = c.approve(&first);
    let child = c.node("subticket", &n);
    c.refused("github/attempt", step(&a, "claim"));
    c.refused("github/plan", preview_req(&p, &issue(), Some(&n)));
    assert_eq!(c.detail(&child)["runs"], json!([]));
    assert_ne!(c.lookup(&a)["state"], "running");
    c.advance(step(&a, "stopped"), "stopped");
    c.refused("github/plan", preview_req(&p, &issue(), Some(&n)));
}

#[test]
fn stop_revoke_and_late_success_after_reopen_never_auto_restart() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let preview = c.plan(&p, &issue(), None);
    let first = c.approve(&preview);
    let id = first["nodeId"].clone();
    let stop = json!({"action":"stop","attemptId":first["attemptId"]});
    let stopped = c.advance(stop.clone(), "stopped");
    assert_eq!(c.advance(stop, "stopped"), stopped);
    c.refused("github/attempt", step(&first, "claim"));
    let replay = c.call("github/confirm", confirm(&preview));
    assert_eq!(replay, json!({"created":false,"attempt":stopped}));
    let run = c.call("run/get", json!({"runId":first["runId"]}));
    assert_eq!(run["run"]["status"], "canceled");
    assert_eq!(run["items"][0]["state"], "skipped");
    assert_eq!(run["items"][0]["attempts"], 0);
    assert!(run["items"][0]["startedAt"].is_null());
    assert!(run["items"][0]["finishedAt"].is_string());
    let fresh = c.plan(&p, &issue(), Some(&id));
    assert_eq!(fresh["previousAttemptId"], first["attemptId"]);
    let lost = c.approve(&fresh);
    c.advance(
        json!({"action":"unknown","attemptId":lost["attemptId"]}),
        "unknown",
    );
    c.refused("github/plan", preview_req(&p, &issue(), Some(&id)));
    c.advance(
        json!({"action":"stop","attemptId":lost["attemptId"]}),
        "stopped",
    );
    c.refused("github/attempt", step(&lost, "claim"));
    for changed in ["open", "ready", "contentHash"] {
        let pr = c.plan(&p, &issue(), None);
        let a = c.approve(&pr);
        c.advance(step(&a, "claim"), "running");
        c.advance(report(&a), "reported");
        let mut row = issue();
        row[changed] = if changed == "contentHash" {
            "4d".repeat(32).into()
        } else {
            false.into()
        };
        c.call("github/sync", sync(&p, "observe", &[row]));
        assert_eq!(c.lookup(&a)["state"], "stopping");
        c.sync(&p, &[issue()]);
        c.refused("github/attempt", verify(&a, 0));
        c.refused("github/plan", preview_req(&p, &issue(), Some(&id)));
        c.advance(step(&a, "stopped"), "stopped");
        c.refused("github/attempt", verify(&a, 0));
        assert_eq!(c.call("github/confirm", confirm(&pr))["created"], false);
    }
    let p2 = c.plan(&p, &issue(), Some(&id));
    let a = c.approve(&p2);
    c.advance(step(&a, "claim"), "running");
    c.call(
        "github/configure",
        json!({"repository":p["repository"],"codeDir":p["codeDir"],
       "parentId":p["parentId"],"enabled":false,"expectedRevision":p["revision"]}),
    );
    assert_eq!(c.lookup(&a)["state"], "stopping");
    c.refused("github/attempt", report(&a));
    c.advance(step(&a, "stopped"), "stopped");
}

#[test]
fn source_recheck_and_scope_may_only_narrow_access() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    for (k, v) in [
        ("paths", json!(["../etc/passwd"])),
        ("paths", json!([".omt/omt.db"])),
        ("paths", json!(["src/.env"])),
        ("paths", json!(["tests/counter.sh"])),
        ("paths", json!(["src/a", "src/A"])),
        ("paths", json!([])),
        ("goal", json!("  ")),
        ("maxDurationSec", json!(59)),
        ("maxDurationSec", json!(90000)),
        ("check", json!("tests/t.sh;whoami")),
        ("check", json!("/usr/bin/true")),
        ("model", json!("--api-key")),
        ("tool", json!("shell")),
        ("level", json!("L3")),
    ] {
        let mut r = preview_req(&p, &issue(), None);
        r["spec"][k] = v;
        c.refused("github/plan", r);
    }
    let preview = c.plan(&p, &issue(), None);
    let a = c.approve(&preview);
    let mut claim = step(&a, "claim");
    claim["source"]["open"] = false.into();
    c.refused("github/attempt", claim);
    c.refused("github/attempt", step(&a, "claim"));
    c.advance(step(&a, "stopped"), "stopped");
    let preview = c.plan(&p, &issue(), None);
    let a = c.approve(&preview);
    c.advance(step(&a, "claim"), "running");
    c.advance(report(&a), "reported");
    let mut receipt = verify(&a, 0);
    receipt["base"] = "f".repeat(40).into();
    c.refused("github/attempt", receipt);
    c.refused("github/attempt", verify(&a, 0));
    c.advance(step(&a, "stopped"), "stopped");
}

#[test]
fn lost_ack_or_restart_never_resends_approved_work() {
    let ctx = TestCtx::spawn();
    let (proc, _, mut c, _, p) = setup(&ctx);
    let mut other = issue();
    other["number"] = 7.into();
    other["issueId"] = "77".into();
    c.sync(&p, &[issue(), other.clone()]);
    let pending = c.plan(&p, &other, None);
    let ready = c.plan(&p, &issue(), None);
    let a = c.approve(&ready);
    c.advance(step(&a, "claim"), "running");
    shutdown(proc, c);
    let (_reopened, _, mut c) = start(&ctx);
    c.refused("github/confirm", confirm(&pending));
    let replay = c.call("github/confirm", confirm(&ready));
    assert_eq!(replay["created"], false);
    assert_eq!(replay["attempt"]["execId"], a["execId"]);
    c.refused("github/attempt", step(&a, "claim"));
    c.advance(
        json!({"action":"unknown","attemptId":a["attemptId"]}),
        "unknown",
    );
    c.advance(
        json!({"action":"stop","attemptId":a["attemptId"]}),
        "stopping",
    );
    let run = c.call("run/get", json!({"runId":a["runId"]}));
    assert_eq!(run["run"]["status"], "running");
    assert_eq!(run["items"][0]["state"], "running");
    c.refused("github/plan", preview_req(&p, &issue(), None));
    assert_eq!(
        c.call("github/state", json!({}))["attempts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    c.advance(step(&a, "stopped"), "stopped");
}

fn direct_cli(
    config: &omt_storage::OpenConfig,
    home: &Value,
) -> impl Fn(&mut omt_storage::Storage, &str, Value) -> omt_storage::Result<Value> {
    use omt_runtime::{
        auth::{ClientKind, Registry},
        dispatch::dispatch,
        events::Hub,
        ipc::PeerId,
    };
    let home = home.as_str().unwrap().to_owned();
    let (_, auth) = Registry::new()
        .issue(
            PeerId {
                pid: i64::from(std::process::id()),
                uid: None,
            },
            ClientKind::Cli,
            &json!({}),
            std::slice::from_ref(&home),
            &config.clock,
        )
        .unwrap();
    let hub = Hub::new();
    move |storage, method, mut args: Value| {
        args["homeId"] = json!(home);
        dispatch(storage, &hub, method, args, &auth, None)
    }
}

#[test]
fn ordinary_run_recovers_a_pending_confirmation_before_allocating_its_id() {
    use omt_storage::{FaultSchedule, OpenConfig, Storage};

    let ctx = TestCtx::spawn();
    let (proc, _, mut c, story, project) = setup(&ctx);
    let local = c.node("ticket", &story);
    let linked = c.call("github/link", create(&project, &issue()))["nodeId"].clone();
    let home = c.home.clone();
    shutdown(proc, c);

    let mut config = OpenConfig::new(&ctx.home);
    config.fault = FaultSchedule::at(0);
    let call = direct_cli(&config, &home);
    let mut storage = Storage::open(config).unwrap();
    // Previews are valid only in the daemon generation that issued them.
    let preview = call(
        &mut storage,
        "github/plan",
        preview_req(&project, &issue(), Some(&linked)),
    )
    .unwrap()["preview"]
        .clone();
    let fault = call(&mut storage, "github/confirm", confirm(&preview)).unwrap_err();
    assert_eq!(fault.details.unwrap()["step"], "TxnCommit");
    let ordinary = call(&mut storage, "run/create", json!({"nodeIds":[local]})).unwrap();
    assert_eq!(ordinary["run"]["runId"], "RUN-0002");
    drop(storage);

    let mut reopened = Storage::open(OpenConfig::new(&ctx.home)).unwrap();
    let replay = call(&mut reopened, "github/confirm", confirm(&preview)).unwrap();
    assert_eq!(replay["created"], false);
    assert_eq!(replay["attempt"]["runId"], "RUN-0001");
    for (id, node) in [("RUN-0001", linked), ("RUN-0002", local)] {
        let view = call(&mut reopened, "run/get", json!({"runId":id})).unwrap();
        assert_eq!(view["items"][0]["nodeId"], node);
    }
}

#[test]
fn pending_report_is_recovered_before_compensation_on_the_same_handle() {
    use omt_storage::{store, FaultSchedule, OpenConfig, Storage};

    let ctx = TestCtx::spawn();
    let (proc, _, mut c, _, p) = setup(&ctx);
    c.sync(&p, &[issue()]);
    let plan = c.plan(&p, &issue(), None);
    let a = c.approve(&plan);
    c.advance(step(&a, "claim"), "running");
    shutdown(proc, c);

    // Reopen under the same CLI principal, with the first no-file mutation
    // set to fail just before committing its transaction.
    let mut config = OpenConfig::new(&ctx.home);
    config.fault = FaultSchedule::at(0);
    let call = direct_cli(&config, &a["homeId"]);
    let mut storage = Storage::open(config).unwrap();
    let fault = call(&mut storage, "github/attempt", report(&a)).unwrap_err();
    assert_eq!(fault.details.unwrap()["step"], "TxnCommit");
    // A persistent recovery error must also prevent a later write.
    storage
        .conn()
        .execute_batch(
            "CREATE TEMP TRIGGER abort_report BEFORE UPDATE OF state ON run_items
             WHEN NEW.state = 'awaiting_confirmation'
             BEGIN SELECT RAISE(ABORT, 'cannot commit report'); END;",
        )
        .unwrap();
    let blocked = call(&mut storage, "github/attempt", step(&a, "failed")).unwrap_err();
    assert_eq!(blocked.code, "IO");
    storage
        .conn()
        .execute_batch("DROP TRIGGER abort_report")
        .unwrap();

    let failed = call(&mut storage, "github/attempt", step(&a, "failed")).unwrap();
    assert_eq!(failed["attempt"]["state"], "failed");
    drop(storage);

    let mut reopened = Storage::open(OpenConfig::new(&ctx.home)).unwrap();
    let state = call(
        &mut reopened,
        "github/state",
        json!({"previewId":a["attemptId"]}),
    )
    .unwrap();
    assert_eq!(state["attempt"], failed["attempt"]);
    assert_eq!(state["attempt"]["candidateHash"], "c".repeat(64));
    let run = call(&mut reopened, "run/get", json!({"runId":a["runId"]})).unwrap();
    assert_eq!(run["run"]["status"], "completed_with_failures");
    assert_eq!(run["items"][0]["state"], "failed");
    assert_eq!(
        store::get_meta(reopened.conn(), "github.active")
            .unwrap()
            .as_deref(),
        Some("[]")
    );
}

#[test]
fn desktop_only_compensates_its_own_unclaimed_launch_with_the_matching_proof() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut cli, _, p) = setup(&ctx);
    let mut desk = Client::new(&ep, "desktop");
    cli.sync(&p, &[issue()]);
    let preview = desk.plan(&p, &issue(), None);
    let a = desk.approve(&preview);
    assert_eq!(a["approvedBy"], desk.credential["principalId"]);
    desk.refused("github/attempt", step(&a, "claim"));
    let mut spoofed = launch_failure(&a);
    spoofed["proof"] = "1".repeat(64).into();
    desk.refused("github/attempt", spoofed);
    let failed = desk.advance(launch_failure(&a), "failed");
    assert_eq!(
        cli.advance(
            json!({"attemptId":a["attemptId"],"action":"stop"}),
            "failed"
        ),
        failed
    );

    for interruption in ["stop", "unknown", "revoked"] {
        let plan = desk.plan(&p, &issue(), None);
        let a = desk.approve(&plan);
        let id = &a["attemptId"];
        match interruption {
            "stop" => {
                cli.advance(json!({"attemptId":id,"action":"stop"}), "stopped");
            }
            "unknown" => {
                cli.advance(json!({"attemptId":id,"action":"unknown"}), "unknown");
            }
            _ => {
                let mut closed = issue();
                closed["open"] = false.into();
                cli.sync(&p, &[closed]);
                assert_eq!(cli.lookup(&a)["state"], "stopping");
                cli.sync(&p, &[issue()]);
            }
        }
        let mut spoofed = launch_failure(&a);
        spoofed["proof"] = "1".repeat(64).into();
        desk.refused("github/attempt", spoofed);
        desk.refused("github/attempt", step(&a, "failed"));
        cli.refused("github/attempt", launch_failure(&a));
        let stopped = desk.advance(launch_failure(&a), "stopped");
        assert_eq!(desk.advance(launch_failure(&a), "stopped"), stopped);
        let run = cli.call("run/get", json!({"runId":a["runId"]}));
        assert_eq!(run["run"]["status"], "canceled");
        assert_eq!(run["items"][0]["state"], "skipped");
        cli.refused("github/attempt", step(&a, "claim"));
    }

    let p2 = cli.plan(&p, &issue(), None);
    let a2 = cli.approve(&p2);
    desk.refused("github/attempt", launch_failure(&a2));
    cli.advance(launch_failure(&a2), "failed");
    let p3 = desk.plan(&p, &issue(), None);
    let a3 = desk.approve(&p3);
    cli.advance(step(&a3, "claim"), "running");
    desk.refused("github/attempt", launch_failure(&a3));
    cli.advance(step(&a3, "failed"), "failed");
}

fn grant_reindex(ctx: &TestCtx, c: &Client) {
    std::fs::write(
        ctx.runtime_dir.join("admin-grants.json"),
        json!({"principalIds":[c.credential["principalId"]]}).to_string(),
    )
    .unwrap();
}

#[test]
fn online_reindex_recovers_a_pending_first_link_only_after_admin_grant() {
    let ctx = TestCtx::spawn();
    let (proc, _, mut c, story, project) = setup(&ctx);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    // Fail the last transaction after the new ticket and its marker reached disk.
    conn.execute_batch(
        "CREATE TRIGGER abort_link BEFORE INSERT ON github_bindings
         BEGIN SELECT RAISE(ABORT, 'cannot finalize link'); END;",
    )
    .unwrap();
    assert!(
        matches!(c.request("github/link", create(&project, &issue())),
        Err(RpcError::Problem { code, .. }) if code == "IO")
    );
    assert!(
        matches!(c.request("node/create", json!({"type":"ticket","title":"local","parentId":story})),
        Err(RpcError::Problem { code, .. }) if code == "IO")
    );
    conn.execute_batch("DROP TRIGGER abort_link").unwrap();
    assert!(matches!(c.request("home/reindex", json!({})),
        Err(RpcError::Problem { code, .. }) if code == "FORBIDDEN"));
    assert!(omt_storage::github::list(&conn).unwrap().is_empty());
    grant_reindex(&ctx, &c);
    assert_eq!(c.call("home/reindex", json!({}))["nodes"], 3);
    drop(conn);
    shutdown(proc, c);

    let (_reopened, _, mut c) = start(&ctx);
    let state = c.call("github/state", json!({"source":issue()}));
    assert_eq!(state["bindings"].as_array().unwrap().len(), 1);
    assert_eq!(state["match"]["source"], issue());
    assert_eq!(state["match"]["missing"], false);
    assert_eq!(
        c.detail(&state["match"]["nodeId"])["parent"]["nodeId"],
        story
    );
}

#[test]
fn reindex_restores_tree_edges_and_protects_subtickets_after_markdown_only_import() {
    let original = TestCtx::spawn();
    let (_proc, _, mut c, story, project) = setup(&original);
    let ticket = c.call("github/link", create(&project, &issue()))["nodeId"].clone();
    let child = c.node("subticket", &ticket);
    let local_ticket = c.node("ticket", &story);
    let local_child = c.node("subticket", &local_ticket);
    let child_path = original
        .home
        .join(c.detail(&child)["node"]["path"].as_str().unwrap());
    let restored = TestCtx::spawn();
    let (_proc, ep, mut c) = start(&restored);
    grant_reindex(&restored, &c);
    let source = omt_storage::files::DiskFiles::new(&original.home);
    for path in source.list_markdown_under_tickets() {
        let to = restored.home.join(&path);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(original.home.join(path), to).unwrap();
    }
    let restored_child = restored
        .home
        .join(child_path.strip_prefix(&original.home).unwrap());
    let before = std::fs::read_to_string(&restored_child).unwrap();
    // A declared parent and the enclosing ticket directory must agree.
    let declared = before
        .lines()
        .find(|line| line.starts_with("parent:"))
        .unwrap();
    std::fs::write(
        &restored_child,
        before.replace(
            declared,
            &format!("parent: {}", local_ticket.as_str().unwrap()),
        ),
    )
    .unwrap();
    c.refused("home/reindex", json!({}));
    c.refused("node/get", json!({"nodeId":ticket}));
    std::fs::write(&restored_child, before).unwrap();
    assert_eq!(c.call("home/reindex", json!({}))["edges"], 5);
    assert_eq!(c.detail(&ticket)["parent"]["nodeId"], story);
    assert_eq!(c.detail(&child)["parent"]["nodeId"], ticket);
    assert_eq!(c.detail(&child)["executionRestricted"], true);
    c.refused("run/create", json!({"nodeIds":[child]}));
    Client::new(&ep, "desktop").refused("node/execute", json!({"nodeId":child}));
    assert_eq!(c.detail(&local_child)["parent"]["nodeId"], local_ticket);
    c.call("run/create", json!({"nodeIds":[local_child]}));
    assert_eq!(c.call("home/reindex", json!({}))["edges"], 5);
}

#[test]
fn reindex_refuses_to_quarantine_bound_parent_while_a_subticket_survives() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, project) = setup(&ctx);
    grant_reindex(&ctx, &c);
    let ticket = c.call("github/link", create(&project, &issue()))["nodeId"].clone();
    let child = c.node("subticket", &ticket);
    let path = ctx
        .home
        .join(c.detail(&ticket)["node"]["path"].as_str().unwrap());
    std::fs::remove_file(path).unwrap();
    c.refused("home/reindex", json!({}));
    let detail = c.detail(&child);
    assert_eq!(detail["parent"]["nodeId"], ticket);
    assert_eq!(detail["executionRestricted"], true);
    c.refused("run/create", json!({"nodeIds":[child]}));
    // A preexisting missing edge cannot hide the file below this ticket.
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    omt_storage::store::delete_edge(&conn, ticket.as_str().unwrap(), child.as_str().unwrap())
        .unwrap();
    c.refused("home/reindex", json!({}));
    std::fs::remove_file(ctx.home.join(detail["node"]["path"].as_str().unwrap())).unwrap();
    assert_eq!(c.call("home/reindex", json!({}))["skipped"], 2);
}

#[test]
fn unresolved_subticket_blocks_membership_execution_and_claim_until_repaired() {
    let ctx = TestCtx::spawn();
    let (_proc, ep, mut c, story, _) = setup(&ctx);
    let ticket = c.node("ticket", &story);
    let child = c.node("subticket", &ticket);
    let local = c.node("ticket", &story);
    let run = c.call("run/create", json!({"nodeIds":[child]}))["run"]["runId"].clone();
    c.call("run/control", json!({"runId":run,"action":"start"}));
    // Simulate a home restored by an older reindex without its edges.
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    omt_storage::store::delete_edge(&conn, ticket.as_str().unwrap(), child.as_str().unwrap())
        .unwrap();
    assert_eq!(c.detail(&child)["executionRestricted"], true);
    c.refused("run/create", json!({"nodeIds":[child]}));
    Client::new(&ep, "desktop").refused("node/execute", json!({"nodeId":child}));
    c.refused("run/claim", json!({"runId":run}));
    c.refused("run/control", json!({"runId":run,"action":"pause"}));
    c.call("run/control", json!({"runId":run,"action":"cancel"}));
    c.call("node/move", json!({"nodeId":child,"newParentId":local}));
    c.call("run/create", json!({"nodeIds":[child]}));
}

#[test]
fn missing_edge_cannot_hide_a_subticket_or_its_active_run_from_the_parent() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, story, project) = setup(&ctx);
    let ticket = c.node("ticket", &story);
    let child = c.node("subticket", &ticket);
    let run = c.call("run/create", json!({"nodeIds":[child]}))["run"]["runId"].clone();
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    omt_storage::store::delete_edge(&conn, ticket.as_str().unwrap(), child.as_str().unwrap())
        .unwrap();
    let attach = json!({"action":"attach","nodeId":ticket,"source":issue(),
        "projectRevision":project["revision"],"expectedRevision":c.detail(&ticket)["node"]["revision"]});
    c.refused("github/link", attach.clone());
    c.call("run/control", json!({"runId":run,"action":"cancel"}));
    c.call("github/link", attach);
    let state = c.call("github/state", json!({"source":issue()}));
    for binding in [&state["bindings"][0], &state["match"]] {
        assert_eq!(binding["active"], false);
        assert_eq!(binding["leaf"], false);
        assert_eq!(binding["canPlan"], false);
    }
    c.refused(
        "github/plan",
        preview_req(&project, &issue(), Some(&ticket)),
    );
}

#[test]
fn recovered_marker_permits_only_cancellation_of_an_ordinary_run_after_restart() {
    let ctx = TestCtx::spawn();
    let (proc, _, mut c, story, project) = setup(&ctx);
    grant_reindex(&ctx, &c);
    let ticket = c.node("ticket", &story);
    let other = c.node("ticket", &story);
    let run = c.call("run/create", json!({"nodeIds":[ticket,other]}))["run"]["runId"].clone();
    let path = ctx
        .home
        .join(c.detail(&ticket)["node"]["path"].as_str().unwrap());
    let original = std::fs::read_to_string(&path).unwrap();
    let marker = format!(
        "---\ngithubIssue: v1:linked:{}:{}\n",
        omt_storage::files::sha256_hex("github.com/issue/882"),
        omt_storage::files::sha256_hex("github.com/repository/9007199254740993/42")
    );
    std::fs::write(path, original.replacen("---\n", &marker, 1)).unwrap();
    c.call("home/reindex", json!({}));
    shutdown(proc, c);

    let (_proc, ep, mut c) = start(&ctx);
    let mut desktop = Client::new(&ep, "desktop");
    let view = desktop.call("run/get", json!({"runId":run}));
    assert_eq!(view["executionRestricted"], true);
    assert_eq!(view["canCancel"], true);
    c.refused("run/control", json!({"runId":run,"action":"start"}));
    c.refused(
        "run/control",
        json!({"runId":run,"action":"remove","nodeId":ticket}),
    );
    c.refused("run/claim", json!({"runId":run}));
    let attach = json!({"action":"attach","nodeId":ticket,"source":issue(),
        "projectRevision":project["revision"],"expectedRevision":c.detail(&ticket)["node"]["revision"]});
    c.refused("github/link", attach.clone());
    let view = desktop.call("run/control", json!({"runId":run,"action":"cancel"}));
    assert_eq!(view["run"]["status"], "canceled");
    assert_eq!(view["canCancel"], false);
    c.call("github/link", attach);
    c.refused("run/create", json!({"nodeIds":[ticket]}));
    c.call("run/create", json!({"nodeIds":[other]}));
}

#[test]
fn first_project_failure_rolls_back_schema_ledger_and_metadata() {
    use omt_storage::store;
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c) = start(&ctx);
    let epic = c.node("epic", &Value::Null);
    let story = c.node("story", &epic);
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_project BEFORE INSERT ON meta WHEN NEW.key='github.projects'
         BEGIN SELECT RAISE(ABORT,'reject project'); END;",
    )
    .unwrap();
    let args = json!({"repository":{"repositoryId":"23","fullName":"acme/app","private":false},
        "parentId":story,"codeDir":ctx.dir.path().canonicalize().unwrap(),"enabled":true});
    assert!(matches!(c.request("github/configure", args.clone()),
        Err(RpcError::Problem { code, .. }) if code=="IO"));
    assert_eq!(store::get_user_version(&conn).unwrap(), 4);
    assert_eq!(
        store::get_meta(&conn, "schema_version").unwrap().as_deref(),
        Some("4")
    );
    for key in ["github.projects", "github.previews"] {
        assert_eq!(store::get_meta(&conn, key).unwrap(), None);
    }
    for query in [
        "SELECT COUNT(*) FROM migrations_ledger WHERE version=51",
        "SELECT COUNT(*) FROM sqlite_master WHERE name GLOB 'github_*'",
    ] {
        assert_eq!(
            conn.query_row(query, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    conn.execute_batch("DROP TRIGGER reject_project").unwrap();
    c.call("github/configure", args);
    assert_eq!(store::get_user_version(&conn).unwrap(), 5);
    assert!(store::get_meta(&conn, "github.projects").unwrap().is_some());
}

#[test]
fn targeted_link_lookup_checks_selected_files_and_keeps_aliases_and_backoff() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, project) = setup(&ctx);
    let mut renamed = issue();
    renamed["repository"] = "acme/renamed".into();
    let first = c.call("github/link", create(&project, &renamed))["nodeId"].clone();
    let mut other = issue();
    other["issueId"] = "883".into();
    other["number"] = 43.into();
    let second = c.call("github/link", create(&project, &other))["nodeId"].clone();
    let inbox = c.sync(&project, &[renamed.clone(), other.clone()]);
    let mut limited = sync(&project, "unavailable", &[]);
    limited["retryAtMs"] = (inbox["lastSuccessMs"].as_i64().unwrap() + 120_000).into();
    c.call("github/sync", limited.clone());
    let reference = json!({"repository":"ACME/renamed","number":43});
    let initial = c.call(
        "github/state",
        json!({"linkLookup":{"reference":reference}}),
    );
    assert_eq!(initial["projects"], json!([project]));
    assert_eq!(initial["bindings"], json!([]));
    assert!(initial.get("attempts").is_none());
    assert_eq!(
        initial["linkSources"],
        json!([
            {"source":renamed,"detached":false},{"source":other,"detached":false}
        ])
    );
    assert_eq!(initial["inboxes"][0]["sources"], json!([other]));
    assert_eq!(initial["inboxes"][0]["retryAtMs"], limited["retryAtMs"]);
    let by_ticket = c.call("github/state", json!({"linkLookup":{"nodeId":first}}));
    assert_eq!(by_ticket["bindings"].as_array().unwrap().len(), 1);
    let target = &by_ticket["bindings"][0];
    assert_eq!(target["nodeId"], first);
    assert_eq!(target["missing"], false);
    let fresh = json!({"linkLookup":{"nodeId":first},"source":renamed});
    let matched = c.call("github/state", fresh.clone());
    assert_eq!(matched["match"], *target);
    assert_eq!(matched["bindings"], json!([target]));
    let conflict = c.call(
        "github/state",
        json!({"linkLookup":{"nodeId":second},"source":renamed}),
    );
    assert_eq!(conflict["match"]["nodeId"], first);
    assert!(conflict["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["nodeId"] == second));
    let path = ctx
        .home
        .join(c.detail(&first)["node"]["path"].as_str().unwrap());
    std::fs::remove_file(&path).unwrap();
    assert_eq!(c.call("github/state", fresh)["match"]["missing"], true);
    for bad in [
        json!({"linkLookup":true}),
        json!({"linkLookup":{},"lookupOnly":false}),
        json!({"linkLookup":{},"previewId":"a".repeat(24)}),
        json!({"linkLookup":{"nodeId":"invalid"}}),
        json!({"linkLookup":{"reference":{"repository":"acme/app","number":0}}}),
    ] {
        c.refused("github/state", bad);
    }
}

#[test]
fn targeted_status_and_stop_ignore_unrelated_broken_bindings_but_full_state_does_not() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, _, project) = setup(&ctx);
    let mut other = issue();
    other["issueId"] = "883".into();
    other["number"] = 43.into();
    let other_node = c.call("github/link", create(&project, &other))["nodeId"].clone();
    c.sync(&project, &[issue(), other.clone()]);
    let preview = c.plan(&project, &issue(), None);
    let attempt = c.approve(&preview);
    let pending = c.plan(&project, &other, Some(&other_node));
    let id = &attempt["attemptId"];
    let full = c.call("github/state", json!({"previewId":id}));
    assert_eq!(full["attempt"], attempt);
    assert_eq!(full["projects"], json!([project]));
    assert_eq!(full["bindings"].as_array().unwrap().len(), 2);
    c.refused("github/state", json!({"lookupOnly":true}));
    c.refused("github/state", json!({"lookupOnly":"true","previewId":id}));
    c.refused(
        "github/state",
        json!({"lookupOnly":true,"previewId":id,"source":issue()}),
    );
    let conn = rusqlite::Connection::open(ctx.home.join(omt_storage::DB_FILE_NAME)).unwrap();
    assert_eq!(
        conn.execute(
            "UPDATE github_bindings SET source_json='invalid' WHERE node_id=?1",
            [other_node.as_str().unwrap()]
        )
        .unwrap(),
        1
    );
    c.refused("github/state", json!({}));
    c.refused("github/state", json!({"previewId":id}));
    let by_source = c.call("github/state", json!({"linkLookup":{},"source":issue()}));
    assert_eq!(by_source["match"]["nodeId"], attempt["nodeId"]);
    assert_eq!(by_source["bindings"].as_array().unwrap().len(), 1);
    let lookup = c.call("github/state", json!({"previewId":id,"lookupOnly":true}));
    assert_eq!(
        lookup,
        json!({"homeId":c.home,"projects":[],"bindings":[],"attempt":attempt})
    );
    let operator = omt_exec::local::Ctx {
        runtime_dir: ctx.runtime_dir.clone(),
        omt_bin: env!("CARGO_BIN_EXE_omt").into(),
        daemon_bin: None,
    };
    // Even a replay must use the full confirmation request. A targeted
    // lookup here would have returned the prior attempt successfully.
    let replay = omt_exec::github::operator::call(
        &operator,
        json!({"action":"run","confirm":true,"homeId":c.home,"previewId":id}),
    );
    assert_eq!(replay.unwrap_err().code, "CONFLICT");
    let check = |args| omt_exec::github::operator::call(&operator, args).unwrap();
    assert_eq!(
        check(json!({"action":"status","homeId":c.home,"previewId":pending["previewId"]}))
            ["preview"],
        pending
    );
    assert_eq!(
        check(json!({"action":"status","homeId":c.home,"previewId":id}))["attempt"],
        attempt
    );
    assert_eq!(
        check(json!({"action":"stop","confirm":true,"homeId":c.home,"previewId":id}))["attempt"]
            ["state"],
        "stopped"
    );
}

#[test]
fn localizing_updates_the_parent_label_but_keeps_the_actual_directory() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, story, project) = setup(&ctx);
    let node = c.call("github/link", create(&project, &issue()))["nodeId"].clone();
    let ticket = c.detail(&node);
    let path = std::path::Path::new(ticket["node"]["path"].as_str().unwrap());
    let parent = c.detail(&story);
    let parent_path = ctx.home.join(parent["node"]["path"].as_str().unwrap());
    let relative = path
        .strip_prefix(
            std::path::Path::new(parent["node"]["path"].as_str().unwrap())
                .parent()
                .unwrap(),
        )
        .unwrap();
    // Updating a title does not rename the Markdown directory.
    c.call(
        "node/update",
        json!({"nodeId":node,"changes":{"title":"old issue title"}}),
    );
    let mut args = json!({"action":"unlink","projectRevision":project["revision"],
        "nodeId":node,"source":issue(),"expectedRevision":c.detail(&node)["node"]["revision"]});
    c.call("github/link", args.clone());
    let binding = &c.call("github/state", json!({"source":issue()}))["match"];
    args["action"] = "localize".into();
    args["expectedRevision"] = binding["revision"].clone();
    args["expectedFileSha256"] = binding["fileSha256"].clone();
    args["title"] = "local goal".into();
    args["body"] = "local instructions".into();
    c.call("github/link", args);
    let text = std::fs::read_to_string(parent_path).unwrap();
    assert!(!text.contains("old issue title"), "{text}");
    assert!(
        text.contains(&format!(
            "[{} local goal]({})",
            node.as_str().unwrap(),
            relative.display()
        )),
        "{text}"
    );
    assert!(ctx.home.join(path).is_file());
}

#[test]
fn duplicate_members_and_non_pending_runs_are_rejected_before_later_markdown_reads() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c) = start(&ctx);
    let epic = c.node("epic", &Value::Null);
    let story = c.node("story", &epic);
    let member = c.node("ticket", &story);
    let other = c.node("ticket", &story);
    let unreadable = c.node("ticket", &story);
    let path = ctx
        .home
        .join(c.detail(&unreadable)["node"]["path"].as_str().unwrap());
    std::fs::write(path, [0xff]).unwrap();
    let run = c.call("run/create", json!({"nodeIds":[other]}))["run"]["runId"].clone();
    let mut repeated = vec![member; 10_000];
    repeated.push(unreadable.clone());
    for (method, args) in [
        ("run/create", json!({"nodeIds":repeated})),
        ("run/add-members", json!({"runId":run,"nodeIds":repeated})),
        (
            "run/add-members",
            json!({"runId":run,"nodeIds":[other,unreadable]}),
        ),
    ] {
        let result = c.request(method, args);
        assert!(
            matches!(&result, Err(RpcError::Problem { code, .. }) if code=="DUPLICATE_MEMBER"),
            "{result:?}"
        );
    }
    c.call("run/control", json!({"runId":run,"action":"start"}));
    assert!(
        matches!(c.request("run/add-members", json!({"runId":run,"nodeIds":[unreadable]})),
        Err(RpcError::Problem { details, .. }) if details["rule"]=="run-status-gate")
    );
    assert!(
        matches!(c.request("run/add-members", json!({"runId":"RUN-9999","nodeIds":[unreadable]})),
        Err(RpcError::Problem { code, .. }) if code=="NOT_FOUND")
    );
}

#[test]
fn active_subticket_cannot_move_under_a_reserved_or_checked_out_ticket() {
    let ctx = TestCtx::spawn();
    let (_proc, _, mut c, story, project) = setup(&ctx);
    let parent = c.node("ticket", &story);
    let child = c.node("subticket", &parent);
    let sibling = c.node("subticket", &parent);
    let linked = c.call("github/link", create(&project, &issue()))["nodeId"].clone();
    let checkout = c.node("ticket", &story);
    let path = ctx
        .home
        .join(c.detail(&checkout)["node"]["path"].as_str().unwrap());
    let marker = format!(
        "---\ngithubIssue: v1:linked:{}:{}\n",
        "fe".repeat(32),
        "ee".repeat(32)
    );
    let initial = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, initial.replacen("---\n", &marker, 1)).unwrap();
    let run = c.call("run/create", json!({"nodeIds":[child,sibling]}))["run"]["runId"].clone();
    c.call("run/control", json!({"runId":run,"action":"start"}));
    let claim = c.call("run/claim", json!({"runId":run}));
    assert_eq!(claim["item"]["nodeId"], child);
    for target in [&linked, &checkout] {
        let result = c.request("node/move", json!({"nodeId":child,"newParentId":target}));
        assert!(
            matches!(&result, Err(RpcError::Problem { code, details }) if code=="CONFLICT" && details["rule"]=="github"),
            "{result:?}"
        );
        assert_eq!(c.detail(&child)["parent"]["nodeId"], parent);
    }
    c.call(
        "run/report",
        json!({"runId":run,"nodeId":child,"leaseToken":claim["lease"]["token"],"outcome":"done"}),
    );
    let next = c.call("run/claim", json!({"runId":run}));
    assert_eq!(next["item"]["nodeId"], sibling);
    c.call("run/control", json!({"runId":run,"action":"cancel"}));
    c.call("node/move", json!({"nodeId":sibling,"newParentId":linked}));
    assert_eq!(c.detail(&sibling)["executionRestricted"], true);
}
