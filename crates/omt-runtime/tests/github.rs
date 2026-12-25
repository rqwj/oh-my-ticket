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
