//! Scripted daemon replies let a connection break at a precise write, before
//! the next heartbeat. No real worker, daemon, GitHub account or user home.
use super::*;
use std::sync::{Arc, Mutex};

const ID: &str = "0123456789abcdef01234567";
const HOME: &str = "h_fixture";
const REV: &str = "revision-1";
const REPO: &str = "42";
const PROOF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn attempt(state: Phase) -> Attempt {
    let exec = format!("exec-gh-{ID}");
    serde_json::from_value(json!({
        "homeId":HOME, "attemptId":ID, "execId":exec, "agentId":layout::new_agent_id(&exec),
        "runId":"run-1", "nodeId":"TICKET-0001", "approvedBy":"cli:123",
        "state":state, "createdAtMs":1000, "updatedAtMs":2000,
        "preview":{
            "homeId":HOME, "previewId":ID, "entry":"inbox", "projectRevision":REV,
            "source":{"repositoryId":REPO, "repository":"acme/app", "issueId":"5",
                "number":2, "open":true, "ready":true, "private":false, "contentHash":"1".repeat(64)},
            "spec":{"goal":"fixture", "paths":["app.js"], "check":"test.sh", "maxDurationSec":60},
            "base":"2".repeat(40), "policyHash":"3".repeat(64), "targetHash":"4".repeat(64),
            "parentId":"STORY-0001", "targetId":"TICKET-0001", "revision":1, "expiresAtMs":3000
        }
    })).unwrap()
}

// Each step specifies the complete request and its reply. None breaks the
// socket, so the next request has to use a new connection.
type Step = (&'static str, Value, Option<Value>);

fn script(steps: Vec<Step>, run: impl FnOnce(&mut Guard<'_>)) {
    let root = tempfile::tempdir().unwrap();
    let rt = root.path();
    let a = attempt(Phase::Queued);
    let spec = LaunchSpec {
        schema_version: SPEC_SCHEMA_VERSION,
        home_id: HOME.into(),
        home_path: rt.join("workspace/.omt"),
        agent_id: a.agent_id.clone(),
        exec_id: a.exec_id.clone(),
        harness: WRITER.into(),
        node_id: Some(a.node_id.clone()),
        run_id: Some(a.run_id.clone()),
        unattended: false,
        model: None,
        resume_session: None,
        prompt: String::new(),
        max_duration_secs: Some(60),
        omt_path: rt.join("omt"),
        mode: LaunchMode::GitHub,
        role: ExecRole::Worker,
    };
    agents::register_agent(
        rt,
        HOME,
        WRITER,
        NewExec {
            exec_id: a.exec_id.clone(),
            node_id: spec.node_id.clone(),
            run_id: spec.run_id.clone(),
            binary_path: None,
            binary_args: vec![],
            model: None,
            launched_by: Some(LaunchOrigin::Cli),
            parent: None,
            mode: ExecMode::Headless,
            role: ExecRole::Worker,
        },
    )
    .unwrap();
    let pid = std::process::id();
    let identity = crate::executor::process_start_identity(pid).unwrap();
    agents::update_exec(rt, HOME, &a.agent_id, &a.exec_id, |e| {
        e.shim_pid = Some(pid);
        e.shim_start_id = Some(identity);
    })
    .unwrap();

    let remaining = Arc::new(Mutex::new(steps.into_iter()));
    let requests = remaining.clone();
    let home = spec.home_path.clone();
    let connect: Connector = Arc::new(move |path, id| {
        assert_eq!(path, home);
        assert_eq!(id, HOME);
        let requests = requests.clone();
        let broken = AtomicBool::new(false);
        Ok(Arc::new(move |method, args| {
            assert!(!broken.load(Ordering::SeqCst), "reused a broken socket");
            let (expected, mut params, reply) =
                requests.lock().unwrap().next().expect("unexpected RPC");
            assert_eq!(method, expected);
            params["homeId"] = json!(HOME);
            assert_eq!(args, params);
            reply.ok_or_else(|| {
                broken.store(true, Ordering::SeqCst);
                "disconnected".into()
            })
        }))
    });
    run(&mut Guard {
        rt,
        spec: &spec,
        stop: &AtomicBool::new(false),
        proof: PROOF.into(),
        id: ID,
        connect,
        rpc: None,
    });
    assert_eq!(remaining.lock().unwrap().len(), 0);
}

fn receipt(action: &str, reason: &str, reply: Option<Phase>) -> Step {
    (
        "github/attempt",
        json!({"attemptId":ID,"proof":PROOF,"action":action,"reason":reason}),
        reply.map(|phase| json!({"attempt":attempt(phase)})),
    )
}

fn lookup(a: Attempt) -> Step {
    (
        "github/state",
        json!({"previewId":ID,"lookupOnly":true}),
        Some(json!({"attempt":a})),
    )
}

#[test]
fn initial_disconnect_recovers_after_a_daemon_outage_without_starting_or_claiming() {
    let mut steps = vec![
        (
            "github/state",
            json!({"previewId":ID,"lookupOnly":true}),
            None
        );
        4
    ];
    steps.extend([
        lookup(attempt(Phase::Queued)),
        receipt("failed", LOST, Some(Phase::Failed)),
    ]);
    script(steps, |guard| {
        let start = Instant::now();
        assert_eq!(guard.execute().unwrap().state, Phase::Failed);
        assert!(start.elapsed() > Duration::from_millis(250));
    });
}

#[test]
fn redelivers_only_the_original_terminal_receipt_after_a_stale_socket() {
    for (action, reason, phase, terminal) in [
        ("failed", "workerFailed", Phase::Running, Phase::Failed),
        ("stopped", "stopped", Phase::Stopping, Phase::Stopped),
        ("failed", "validatorFailed", Phase::Unknown, Phase::Stopped),
    ] {
        script(
            vec![
                receipt(action, reason, None),
                lookup(attempt(phase)),
                receipt(action, reason, Some(terminal)),
            ],
            |guard| {
                assert_eq!(
                    guard
                        .settle(Some(attempt(Phase::Queued)), reason)
                        .unwrap()
                        .state,
                    terminal
                );
            },
        );
    }
}

#[test]
fn committed_receipts_and_lost_verification_replies_are_never_overwritten() {
    script(
        vec![
            receipt("failed", "workerFailed", None),
            lookup(attempt(Phase::Failed)),
        ],
        |guard| {
            assert_eq!(
                guard
                    .settle(Some(attempt(Phase::Queued)), "workerFailed")
                    .unwrap()
                    .state,
                Phase::Failed
            );
        },
    );
    script(vec![lookup(attempt(Phase::Verified))], |guard| {
        assert_eq!(
            guard
                .settle(Some(attempt(Phase::Queued)), LOST)
                .unwrap()
                .state,
            Phase::Verified
        );
    });
}

#[test]
fn changed_approval_or_local_shim_identity_blocks_redelivery() {
    for local in [false, true] {
        let mut current = attempt(Phase::Running);
        if !local {
            current.preview.project_revision = "revision-2".into();
        }
        script(
            vec![receipt("failed", "workerFailed", None), lookup(current)],
            |guard| {
                let original = attempt(Phase::Queued);
                if local {
                    agents::update_exec(
                        guard.rt,
                        HOME,
                        &original.agent_id,
                        &original.exec_id,
                        |e| e.shim_start_id = Some("replaced".into()),
                    )
                    .unwrap();
                }
                assert_eq!(guard.settle(Some(original), "workerFailed"), Err(LOST));
            },
        );
    }
}

#[test]
fn persistent_write_loss_is_bounded_and_the_last_lookup_decides() {
    for last in [Phase::Running, Phase::Failed] {
        let mut steps = vec![receipt("failed", "workerFailed", None)];
        for _ in RETRY_DELAYS_MS {
            steps.extend([
                lookup(attempt(Phase::Running)),
                receipt("failed", "workerFailed", None),
            ]);
        }
        steps.push(lookup(attempt(last)));
        script(steps, |guard| {
            let result = guard.settle(Some(attempt(Phase::Queued)), "workerFailed");
            if last.terminal() {
                assert_eq!(result.unwrap().state, last);
            } else {
                assert_eq!(result, Err(LOST));
            }
        });
    }
}

fn unavailable(at: i64, reply: Option<Value>) -> Step {
    (
        "github/sync",
        json!({"mode":"unavailable","repositoryId":REPO,"projectRevision":REV,"retryAtMs":at}),
        reply,
    )
}

fn inbox(revision: &str, retry: Option<i64>) -> Step {
    (
        "github/state",
        json!({"previewId":ID}),
        Some(json!({
            "attempt":attempt(Phase::Running),
            "projects":[{"enabled":true,"repository":{"repositoryId":REPO},"revision":revision}],
            "inboxes":[{"repositoryId":REPO,"available":retry.is_none(),"retryAtMs":retry}]
        })),
    )
}

#[test]
fn lost_sync_reuses_the_absolute_deadline_and_respects_a_longer_cooldown() {
    let at = remote::now_ms() + 60_000;
    script(
        vec![
            unavailable(at, None),
            inbox(REV, None),
            unavailable(at, Some(json!({}))),
        ],
        |guard| {
            guard
                .unavailable(&attempt(Phase::Queued), Some(at))
                .unwrap();
        },
    );
    script(
        vec![unavailable(at, None), inbox(REV, Some(at + 1000))],
        |guard| {
            guard
                .unavailable(&attempt(Phase::Queued), Some(at))
                .unwrap();
        },
    );
}

#[test]
fn lost_sync_surfaces_revision_conflicts_and_exhausted_retries() {
    let at = remote::now_ms() + 60_000;
    script(
        vec![unavailable(at, None), inbox("revision-2", None)],
        |guard| {
            assert_eq!(
                guard.unavailable(&attempt(Phase::Queued), Some(at)),
                Err(LOST)
            );
        },
    );
    let mut steps = vec![unavailable(at, None)];
    for _ in RETRY_DELAYS_MS {
        steps.extend([inbox(REV, None), unavailable(at, None)]);
    }
    script(steps, |guard| {
        assert_eq!(
            guard.unavailable(&attempt(Phase::Queued), Some(at)),
            Err(LOST)
        );
    });
}
