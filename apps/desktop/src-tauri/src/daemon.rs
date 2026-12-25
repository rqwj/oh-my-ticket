//! U9 (R12-R14, KD5): desktop daemon lifecycle — the app is a PEER member
//! of the shared multi-surface runtime, not the daemon's private guardian.
//!
//! Contract:
//! - discover-or-spawn: a live descriptor (pid alive AND endpoint
//!   reachable) is reused as-is; otherwise the sidecar daemon is spawned
//!   DETACHED (its own process group) so window close never kills it —
//!   `RunEvent::ExitRequested` semantics: exit means exit the APP.
//! - handshake kind:"desktop" with the default scoped operations (same
//!   shape every surface gets; admin capability comes only from the
//!   out-of-band grants file).
//! - admin grant self-registration is single-entry REPLACEMENT (never
//!   append): one desktop principal entry, refreshed to the current pid
//!   on every launch — pid-recycled stale entries are dropped, bounding
//!   the privilege-inheritance surface (see plan Risks).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use omt_client::{Client, Descriptor, EnrollOptions, Enrollment};

/// Daemon status projection for the settings page (`daemon status`
/// command) and lifecycle decisions.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<i64>,
    pub generation: Option<i64>,
    pub endpoint: Option<String>,
    pub spawned_by_us: bool,
}

/// Resolve a sidecar binary by name: sibling of the running executable
/// (bundled .app AND dev target dir — current_exe().parent(), never
/// resource_dir, per the U8 research contract). U3 泛化：`omt` CLI 作为
/// 第二 sidecar（MCP 桥）共用同一解析约定。
pub fn sidecar_path(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|err| format!("current_exe: {err}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "current_exe has no parent dir".to_string())?;
    let candidate = dir.join(name);
    if candidate.exists() {
        Ok(candidate)
    } else {
        Err(format!("no sidecar {name} next to {}", exe.display()))
    }
}

/// `omt mcp` sidecar 的绝对路径（MCP config 的 command 指向它）。
pub fn omt_sidecar_path() -> Result<PathBuf, String> {
    sidecar_path("omt")
}

/// The shared per-user runtime dir (same resolution rule as every other
/// surface — see docs/runtime/config.md). CF7：与 `omt` CLI / shim 共用
/// `omt_client::runtime_dir::resolve` 的同一实现——此前的本地副本把空白
/// `OMT_RUNTIME_DIR` 当已设置、缺 `HOME` 回退 `/tmp`，会让 `<rt>` 键控的
/// 产物（daemon socket、exec/desktop.json、pty/*.sock）解析到不同目录。
pub fn runtime_dir() -> PathBuf {
    omt_client::runtime_dir::resolve(None)
}

/// Live descriptor = pid alive AND endpoint connectable.
/// F-TERM-153：判据下沉到 `omt_client::live_descriptor`，与 shim 侧
/// （daemon_link.rs）共用同一实现。
pub fn live_descriptor(dir: &Path) -> Option<Descriptor> {
    omt_client::live_descriptor(dir)
}

/// Spawn the sidecar daemon detached (own process group) and wait for its
/// descriptor. Detachment is THE R14 guarantee: the daemon outlives the
/// app; an idle watchdog exits it when truly unused.
#[cfg(unix)]
pub fn spawn_sidecar(dir: &Path) -> Result<Descriptor, String> {
    let binary = sidecar_path("omt-daemon")?;
    spawn_sidecar_process(&binary, dir)?;
    // F-TERM-153：只等**存活**的 descriptor——`wait_for_descriptor` 只看文件
    // 存在，重启残留的旧 descriptor（pid 已死）会被立刻接受，随后 enroll 连
    // 旧 socket 必然 `Connection refused`（§39 已在 shim 侧修过同一问题）。
    omt_client::wait_for_live_descriptor(dir, Duration::from_secs(10))
        .ok_or_else(|| "sidecar produced no live descriptor within 10s".to_string())
}

#[cfg(unix)]
fn spawn_sidecar_process(binary: &Path, dir: &Path) -> Result<u32, String> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(binary);
    command
        .arg("--runtime-dir")
        .arg(dir)
        .env("OMT_RUNTIME_DIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid in the pre-exec gap detaches the daemon from our
    // process group/session — window close can never signal it.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|err| format!("spawn sidecar: {err}"))?;
    let pid = child.id();
    // Retain the Child until it exits. A detached session still needs its
    // parent to reap it; otherwise bootstrap mistakes the zombie for a live
    // predecessor. App exit drops the waiter, leaving the daemon running.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// §49 desktop-dispatch-rpc-bound：desktop 会话 socket 的读写超时。桌面端
/// 派发链（state::BlockingScope::rpc → session.call，旧 rpc_of）在跨进程
/// exec/launch.lock 内逐条调
/// daemon——卡死的 daemon（accept 但永不回复）此前让桌面端无限期持锁，
/// CLI/MCP 每次 60s 后 LAUNCH_FAILED。与 daemon_link 的 DEFAULT_RPC_TIMEOUT
/// （30s）同值：卡死时最坏「一次调用超时 + state.rs 的单次重连」各 30s，
/// 仍在锁超时的量级内有界返回，锁最终释放。daemon 各操作都是本地快速
/// 往返（事件长轮询在 rpc_bridge 自己的连接上，不受影响）。
const SESSION_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// §49 desktop-dispatch-rpc-bound：enroll 内芯（超时注入的测试缝）——与
/// daemon_link::DaemonLink::enroll（F-EXEC-10）同法：自行 connect 并先在
/// socket 上装读写超时（SO_RCVTIMEO/SO_SNDTIMEO），再经 omt_client 公开的
/// from_stream + enroll 组装——`connect_and_enroll` 不带超时，直接用会被
/// wedged daemon（accept 但永不回复）挂死，派发锁被无限期传导占用。
fn enroll_with_timeout(
    descriptor: &Descriptor,
    options: &EnrollOptions,
    timeout: Duration,
) -> Result<Enrollment, String> {
    let stream = std::os::unix::net::UnixStream::connect(&descriptor.endpoint)
        .map_err(|err| format!("endpoint connect: {err}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|err| format!("set read timeout: {err}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|err| format!("set write timeout: {err}"))?;
    let mut client = Client::from_stream(stream);
    let handshake = client
        .enroll(options)
        .map_err(|problem| format!("enroll: {} ({})", problem.message, problem.code))?;
    Ok(Enrollment { client, handshake })
}

/// discover-or-spawn → handshake kind:"desktop". Idempotent: a live
/// descriptor is reused verbatim (second-instance semantics, R13).
pub fn discover_or_spawn_and_enroll(dir: &Path) -> Result<(Enrollment, bool), String> {
    let (descriptor, spawned) = match live_descriptor(dir) {
        Some(descriptor) => (descriptor, false),
        None => {
            let descriptor = spawn_sidecar(dir)?;
            (descriptor, true)
        }
    };
    let options = EnrollOptions {
        kind: "desktop".into(),
        name: Some("oh-my-ticket-desktop".into()),
        actor_namespace: None,
        operations: None,
        credential_path: None,
    };
    let enrollment = enroll_with_timeout(&descriptor, &options, SESSION_RPC_TIMEOUT)?;
    Ok((enrollment, spawned))
}

/// Reopen only workspace homes remembered by this live desktop connection.
/// The daemon's known-home catalog deliberately includes closed homes; it is
/// not a startup list. Never initialize a missing/replaced directory here.
pub fn restore_enrollment_homes(
    dir: &Path,
    mut enrollment: Enrollment,
    previous: &serde_json::Value,
) -> Result<Enrollment, String> {
    let mut declared = false;
    for home in previous.as_array().into_iter().flatten() {
        if home["kind"] != "workspace" {
            continue;
        }
        let (Some(id), Some(path)) = (home["homeId"].as_str(), home["path"].as_str()) else {
            continue;
        };
        if enrollment.handshake["homes"]
            .as_array()
            .is_some_and(|homes| homes.iter().any(|h| h["homeId"] == id))
        {
            continue;
        }
        // Older daemons silently ignore extra params and could initialize a
        // replacement. Leave that workspace closed until explicitly opened.
        if enrollment.handshake["features"]["homeDeclareExpectedId"] != true {
            eprintln!("cannot restore home {id}: daemon lacks identity checks");
            continue;
        }
        if !Path::new(path).join("omt.db").is_file() {
            eprintln!("cannot restore home {id}: initialized directory is missing");
            continue;
        }
        match enrollment.client.call(
            "home/declare",
            serde_json::json!({"path":path, "expectedHomeId":id}),
        ) {
            Ok(result) if result["homeId"] == id => declared = true,
            Ok(_) => eprintln!("cannot restore home {id}: directory identity changed"),
            Err(p) if is_transport_failure(&p) => {
                // Discard the broken socket. The next connection will first
                // check which declarations actually reached the daemon.
                return Err(format!("restore home {id}: {} ({})", p.message, p.code));
            }
            Err(p) => eprintln!("cannot restore home {id} ({})", p.code),
        }
    }
    if declared {
        enrollment = discover_or_spawn_and_enroll(dir)?.0;
    }
    Ok(enrollment)
}

/// §51 timeout-no-replay：30s 读超时（socket 的 WouldBlock / TimedOut 一族）
/// **不是**「daemon 已断」——是慢但存活的 daemon。omt_client 把读错误包成
/// `connection closed: <io err>`，超时形态的文案是
/// "Resource temporarily unavailable"（macOS 的 WouldBlock）或 "timed out"
/// 一族，此前恰好命中 "connection closed" 子串，触发
/// 「重连 + 重放一次」：不带 commandId 的写（node/create、run/create、
/// node/update …）会被重复提交。
/// §53 P3：规则限定在**会话 socket 自身**的错误形态（`connection closed:`
/// / `request write:` 前缀，含写超时）——此前作用于任何 `code == "IO"`
/// 的问题，daemon 回传的 IO 错误（message 含「timed out」）会被误判为
/// 本地超时而无谓断连。
pub fn is_read_timeout(problem_message: &str, problem_code: &str) -> bool {
    problem_code == "IO"
        && (problem_message.starts_with("connection closed:")
            || problem_message.starts_with("request write:"))
        && (problem_message.contains("Resource temporarily unavailable")
            || problem_message.to_ascii_lowercase().contains("timed out"))
}

/// §57 F-SP2-11 / §59 P3-1：超时文案开头的机器可读前缀——前端 bridge.ts
/// 的 `DAEMON_TIMEOUT_MARKER` 据此把超时类失败分流到独立的 timeoutNotice
/// 状态。真正的跨语言锁定在前端：vitest（daemon-timeout-message.ts 与
/// exec-plane-p59.spec）直接读本文件抽取本常量与
/// [`DAEMON_TIMEOUT_MESSAGE`] 的字面量，断言 message 以 TS 侧 marker 开头、
/// 两边 marker 同值——改任何一边，测试即红（此前两边各写一份硬编码、
/// 各自对自己的拷贝断言，Rust 侧连前缀带测试一起改前端会静默退回）。
// crate 内只有测试引用本常量（消费方在前端）；staticlib/cdylib 目标会把
// 无生产引用的 pub const 当死码——显式标注。
#[allow(dead_code)]
pub const DAEMON_TIMEOUT_MARKER: &str = "[daemon-timeout]";

/// §51 timeout-no-replay：超时路径的统一错误文案（与 daemon 已断的重连+
/// 重放相区分）。连接在 state.rs 侧被丢弃，下次调用惰性重建。
/// §53 P3：如实说明**结果未知、可能已生效**——读超时时 daemon 通常仍会
/// 完成写入，「已放弃且未重试」会诱导用户立即重试（正是要避免的
/// 重复提交）；引导先刷新确认结果再重试。
/// §57 F-SP2-11：开头带机器可读前缀 [`DAEMON_TIMEOUT_MARKER`]——前端在
/// bridge 出口（omtCall / execStart，§59 F-SP2-12）剥掉前缀并按类型分流；
/// 友好文案仍以本常量为唯一来源（前端不复制文案）。
pub const DAEMON_TIMEOUT_MESSAGE: &str =
    "[daemon-timeout] daemon 无响应（30s）：请求结果未知、可能已生效——\
     为避免重复提交未自动重试；请刷新确认结果后再决定是否重试（连接已丢弃，下次调用将重建）";

/// F-TERM-159（KTD3 客户端半边，桌面版）：home 族调用被拒且带服务端的
/// `requiresRehandshake: true` 提示（只有 FORBIDDEN home-not-scoped 与
/// NOT_FOUND kind:home 带；操作族 FORBIDDEN 故意不带——重握手扩不了操作
/// 族，带提示只会招来无限重试）。桌面凭据的 home 范围在 enroll 那一刻
/// 固定，声明后的新 home 要重握手才能进范围。判据与 CLI 的
/// `home_scope_rehandshake_hint`（cli/mod.rs）一致。
pub fn home_scope_rehandshake_hint(problem: &omt_domain::error::Problem) -> bool {
    let hint = problem
        .details
        .as_ref()
        .and_then(|d| d.get("requiresRehandshake"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    hint && (problem.code == "FORBIDDEN" || problem.code == "NOT_FOUND")
}

/// Only the client's transport tags distinguish a dead socket from a
/// server-side IO error (including an error while opening one workspace).
pub fn is_transport_failure(problem: &omt_domain::error::Problem) -> bool {
    problem.code == "IO"
        && problem
            .details
            .as_ref()
            .is_some_and(|d| d["transport"] == true)
}

/// Default deny. A missing reply does not establish whether a write ran.
pub fn is_replayable_read(method: &str) -> bool {
    matches!(
        method,
        "home/list-known"
            | "node/tree"
            | "node/get"
            | "node/list"
            | "node/search"
            | "run/list"
            | "run/get"
            | "ui/filters-get"
            | "ui/recent-get"
    )
}

/// Both desktop clients discard the failed socket before consulting this
/// policy. Only a first, non-timeout read failure permits a retry.
pub fn allow_transport_retry(
    problem: &omt_domain::error::Problem,
    method: &str,
    first_attempt: bool,
) -> Result<(), String> {
    if is_read_timeout(&problem.message, problem.code) {
        return Err(DAEMON_TIMEOUT_MESSAGE.into());
    }
    if !is_replayable_read(method) {
        return Err("连接中断，请求结果未知、可能已生效。未自动重试，请刷新确认结果。".into());
    }
    if !first_attempt {
        return Err(format!("{} ({})", problem.message, problem.code));
    }
    Ok(())
}

/// Single-entry admin-grant registration for this desktop principal
/// (REPLACEMENT semantics — see module docs). Reads and rewrites
/// `<runtime-dir>/admin-grants.json` atomically (tmp + rename); all other
/// principal entries are preserved verbatim, only desktop-kind entries
/// are collapsed to the one current principal.
/// 写入经 omt_exec::grants 加锁。
pub fn register_admin_grant(dir: &Path, principal_id: &str) -> Result<(), String> {
    // P-1：与 exec-shim 的临时授权共用同一把 flock，避免并发覆盖
    omt_exec::grants::register_replacing_prefix(dir, "desktop:", principal_id)
}

/// Current status projection (settings page).
pub fn status(dir: &Path) -> DaemonStatus {
    match omt_client::read_descriptor(dir) {
        None => DaemonStatus {
            running: false,
            pid: None,
            generation: None,
            endpoint: None,
            spawned_by_us: false,
        },
        Some(descriptor) => {
            let running = omt_client::pid_live(descriptor.pid)
                && omt_client::endpoint_live(&descriptor.endpoint);
            DaemonStatus {
                running,
                pid: Some(descriptor.pid),
                generation: Some(descriptor.generation),
                endpoint: Some(descriptor.endpoint),
                spawned_by_us: false,
            }
        }
    }
}

/// Drive both desktop session implementations through the same wire exchange.
/// An expired credential must trigger the usual identity-checked restoration,
/// then one write attempt, even when the second reply also asks for renewal.
#[cfg(test)]
pub(crate) fn check_credential_renewal(
    call: impl Fn(&Path, Enrollment) -> Result<serde_json::Value, String>,
) {
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    for denied_again in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("renew.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::fs::write(
            omt_client::descriptor_path(tmp.path()),
            json!({"schemaVersion":1, "endpoint":socket, "generation":1,
                "pid":std::process::id(), "bootToken":"test"})
            .to_string(),
        )
        .unwrap();
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("omt.db"), []).unwrap();
        let home = json!({"homeId":"h_original","kind":"workspace","path":workspace});
        let (stream, peer) = UnixStream::pair().unwrap();
        let mut client = Client::from_stream(stream);
        client.set_token("old".into());
        let enrollment = Enrollment {
            client,
            handshake: json!({"homes":[home]}),
        };
        let server = std::thread::spawn(move || {
            let denied = json!({"error":{"code":-32000,"data":{"code":"UNAUTHORIZED",
                "message":"credential rejected","details":{"reason":"unknown-credential"}}}});
            let mut step = 0;
            for stream in std::iter::once(Ok(peer)).chain(listener.incoming()) {
                let mut stream = stream.unwrap();
                // The endpoint probe closes without sending a request. Darwin
                // can reject setsockopt on that already-disconnected socket.
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    let params = &request["params"];
                    let mut reply = match (step, request["method"].as_str().unwrap()) {
                        (0, "node/create") => {
                            assert_eq!(params["credential"]["token"], "old");
                            denied.clone()
                        }
                        (1, "handshake/request") => json!({"result":{"homes":[],
                            "features":{"homeDeclareExpectedId":true},"credential":{"token":"restore"}}}),
                        (2, "home/declare") => {
                            assert_eq!(params["path"], home["path"]);
                            assert_eq!(params["expectedHomeId"], home["homeId"]);
                            json!({"result":{"homeId":"h_original"}})
                        }
                        (3, "handshake/request") => json!({"result":{"homes":[home],
                            "credential":{"token":"fresh"}}}),
                        (4, "node/create") => {
                            assert_eq!(params["homeId"], home["homeId"]);
                            assert_eq!(params["credential"]["token"], "fresh");
                            if denied_again {
                                denied.clone()
                            } else {
                                json!({"result":{"created":true}})
                            }
                        }
                        (_, method) => panic!("unexpected {method} at step {step}"),
                    };
                    reply["id"] = request["id"].clone();
                    writeln!(stream, "{reply}").unwrap();
                    step += 1;
                    if step == 3 {
                        break; // restoration re-enrolls on another socket
                    }
                    if step == 5 {
                        return;
                    }
                }
            }
        });
        let result = call(tmp.path(), enrollment);
        if denied_again {
            assert!(result.unwrap_err().contains("UNAUTHORIZED"));
        } else {
            assert_eq!(result.unwrap()["created"], true);
        }
        server.join().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SidecarChild(u32);

    impl Drop for SidecarChild {
        fn drop(&mut self) {
            // Red-test/panic cleanup only. Successful assertions disarm this
            // guard, so the test cannot accidentally reap on behalf of code.
            if self.0 == 0 {
                return;
            }
            unsafe {
                let mut status = 0;
                if libc::waitpid(self.0 as i32, &mut status, libc::WNOHANG) == 0 {
                    libc::kill(self.0 as i32, libc::SIGKILL);
                    libc::waitpid(self.0 as i32, &mut status, 0);
                }
            }
        }
    }

    fn check_sidecar_child_reaped(script: &str, kill: bool) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("fake-daemon");
        std::fs::write(
            &binary,
            format!("#!/bin/sh\n: > \"$OMT_RUNTIME_DIR/ready\"\n{script}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let pid = spawn_sidecar_process(&binary, dir.path()).unwrap();
        let mut cleanup = SidecarChild(pid);
        // macOS can delay loading a fresh script. Start the reap budget only
        // once the fixture has actually entered its exit/long-running path.
        let startup_deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !dir.path().join("ready").exists() {
            assert!(
                std::time::Instant::now() < startup_deadline,
                "sidecar fixture did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        if kill {
            assert_eq!(
                unsafe { libc::getsid(pid as i32) },
                pid as i32,
                "daemon stays detached"
            );
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let disappeared = loop {
            if unsafe { libc::kill(pid as i32, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            disappeared,
            "desktop left daemon child {pid} unreaped after exit"
        );
        cleanup.0 = 0;
    }

    #[test]
    fn sidecar_child_is_reaped_after_successful_exit() {
        check_sidecar_child_reaped("exit 0", false);
    }

    #[test]
    fn sidecar_child_is_reaped_after_startup_failure() {
        check_sidecar_child_reaped("exit 17", false);
    }

    #[test]
    fn sidecar_child_is_reaped_after_sigkill() {
        check_sidecar_child_reaped("exec /bin/sleep 60", true);
    }

    #[test]
    fn missing_workspace_and_older_daemons_never_trigger_blind_declarations() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("removed/.omt");
        let unverified = dir.path().join("unverified");
        std::fs::create_dir(&unverified).unwrap();
        std::fs::write(unverified.join("omt.db"), []).unwrap();
        for (path, features) in [
            (&missing, serde_json::json!({"homeDeclareExpectedId":true})),
            (&unverified, serde_json::json!({"homeDeclare":true})),
        ] {
            let (client, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            peer.set_nonblocking(true).unwrap();
            let healthy = serde_json::json!({"homeId":"h_healthy","kind":"workspace"});
            let enrollment = Enrollment {
                client: Client::from_stream(client),
                handshake: serde_json::json!({"homes":[healthy],"features":features}),
            };
            let restored = restore_enrollment_homes(
                dir.path(),
                enrollment,
                &serde_json::json!([
                    {"homeId":"h_previous","kind":"workspace","path":path}, healthy
                ]),
            )
            .expect("one stale workspace must not block the healthy home");
            assert_eq!(restored.handshake["homes"], serde_json::json!([healthy]));
            assert_eq!(
                peer.read(&mut [0]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
        assert!(!missing.exists());
    }

    #[test]
    fn rejected_restoration_keeps_the_healthy_workspace_connected() {
        use std::io::{BufRead, BufReader, Write};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replaced");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("omt.db"), []).unwrap();
        let (client, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let reply = std::thread::spawn(move || {
            let mut lines = BufReader::new(peer.try_clone().unwrap()).lines();
            let mut next = || {
                serde_json::from_str::<serde_json::Value>(&lines.next().unwrap().unwrap()).unwrap()
            };
            let request = next();
            assert_eq!(request["method"], "home/declare");
            assert_eq!(request["params"]["expectedHomeId"], "h_previous");
            writeln!(peer,"{}",serde_json::json!({"jsonrpc":"2.0","id":request["id"],
                "error":{"code":-32000,"data":{"code":"CONFLICT","message":"workspace identity changed"}}})).unwrap();
            let read = next();
            assert_eq!(read["method"], "node/list");
            assert_eq!(read["params"]["homeId"], "h_healthy");
            writeln!(
                peer,
                "{}",
                serde_json::json!({"jsonrpc":"2.0","id":read["id"],"result":{"nodes":[]}})
            )
            .unwrap();
        });
        let enrollment = Enrollment {
            client: Client::from_stream(client),
            handshake: serde_json::json!({"homes":[{"homeId":"h_healthy"}],"features":{"homeDeclareExpectedId":true}}),
        };
        let mut restored = restore_enrollment_homes(
            dir.path(),
            enrollment,
            &serde_json::json!([
                {"homeId":"h_previous", "kind":"workspace", "path":path}
            ]),
        )
        .unwrap();
        let result = restored
            .client
            .call("node/list", serde_json::json!({"homeId":"h_healthy"}))
            .unwrap();
        assert_eq!(result["nodes"], serde_json::json!([]));
        reply.join().unwrap();
    }

    #[test]
    fn admin_grant_registration_replaces_desktop_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("admin-grants.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "schemaVersion": 1,
                "principalIds": ["desktop:111", "desktop:222", "dsh:333", "cli:444"]
            })
            .to_string(),
        )
        .expect("seed grants");

        register_admin_grant(dir.path(), "desktop:999").expect("register");

        let raw = std::fs::read_to_string(&path).expect("read grants");
        let value: serde_json::Value = serde_json::from_str(&raw).expect("parse grants");
        let ids: Vec<&str> = value["principalIds"]
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|id| id.as_str())
            .collect();
        let desktop_entries: Vec<&&str> =
            ids.iter().filter(|id| id.starts_with("desktop:")).collect();
        assert_eq!(
            desktop_entries.len(),
            1,
            "exactly one desktop entry: {ids:?}"
        );
        assert_eq!(
            *desktop_entries[0], "desktop:999",
            "entry is the current principal"
        );
        assert!(
            ids.contains(&"dsh:333") && ids.contains(&"cli:444"),
            "other principals preserved"
        );

        // Second launch replaces again — never accumulates.
        register_admin_grant(dir.path(), "desktop:1000").expect("re-register");
        let raw = std::fs::read_to_string(&path).expect("read grants 2");
        let value: serde_json::Value = serde_json::from_str(&raw).expect("parse grants 2");
        let ids: Vec<&str> = value["principalIds"]
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|id| id.as_str())
            .collect();
        let desktop_entries: Vec<&&str> =
            ids.iter().filter(|id| id.starts_with("desktop:")).collect();
        assert_eq!(
            desktop_entries.len(),
            1,
            "still one entry after second launch: {ids:?}"
        );
        assert_eq!(*desktop_entries[0], "desktop:1000");
    }

    /// F-TERM-159：requiresRehandshake 提示只认 FORBIDDEN / NOT_FOUND +
    /// details.requiresRehandshake==true——操作族 FORBIDDEN 与不带提示的
    /// 拒绝不得触发重握手。
    #[test]
    fn home_scope_rehandshake_hint_classification() {
        use omt_domain::error::Problem;
        let hint_problem =
            Problem::with_details("FORBIDDEN", "home not in credential scope", |d| {
                d.insert("requiresRehandshake".into(), true.into());
            });
        assert!(home_scope_rehandshake_hint(&hint_problem));
        let not_found_hint = Problem::with_details("NOT_FOUND", "home h_x unknown", |d| {
            d.insert("requiresRehandshake".into(), true.into());
        });
        assert!(home_scope_rehandshake_hint(&not_found_hint));
        // 不带提示的 FORBIDDEN（如操作族 operation-not-granted）与其他
        // code 带提示：都不触发。服务端不会对操作族 FORBIDDEN 带
        // requiresRehandshake（dispatch.rs：带了只会招来无限重试），判据
        // 不必按消息再细分。
        let plain_forbidden = Problem::with_details("FORBIDDEN", "operation-not-granted", |d| {
            d.insert("operations".into(), vec!["node"].into());
        });
        assert!(!home_scope_rehandshake_hint(&plain_forbidden));
        let io_hinted = Problem::with_details("IO", "boom", |d| {
            d.insert("requiresRehandshake".into(), true.into());
        });
        assert!(!home_scope_rehandshake_hint(&io_hinted));
        assert!(!home_scope_rehandshake_hint(&Problem::new(
            "FORBIDDEN",
            "no details"
        )));
        assert!(!home_scope_rehandshake_hint(&Problem::new(
            "FORBIDDEN",
            "home not in credential scope"
        )));
    }

    #[test]
    fn only_allowlisted_reads_retry_after_a_lost_reply() {
        use omt_domain::error::Problem;
        let problem = Problem::with_details("IO", "connection closed before response", |d| {
            d.insert("transport".into(), true.into());
            d.insert("phase".into(), "read".into());
        });
        assert!(is_transport_failure(&problem));
        assert!(!is_transport_failure(&Problem::new(
            "IO",
            "connection closed: server-side error"
        )));
        for method in [
            "node/list",
            "node/tree",
            "node/get",
            "node/search",
            "run/get",
            "run/list",
            "home/list-known",
            "ui/filters-get",
            "ui/recent-get",
        ] {
            assert!(allow_transport_retry(&problem, method, true).is_ok());
            assert!(allow_transport_retry(&problem, method, false).is_err());
        }
        for method in [
            "node/create",
            "run/create",
            "node/update",
            "home/declare",
            "ui/recent-set",
            "unknown/future",
        ] {
            let error = allow_transport_retry(&problem, method, true).unwrap_err();
            assert!(error.contains("结果未知"), "{method}: {error}");
        }
    }

    #[test]
    fn read_timeouts_are_never_replayed() {
        use omt_domain::error::Problem;
        for message in [
            "connection closed: Resource temporarily unavailable",
            "connection closed: Operation timed out",
            "connection closed: read timed out",
            "request write: Operation timed out",
        ] {
            let timeout = Problem::with_details("IO", message, |d| {
                d.insert("transport".into(), true.into());
            });
            for method in ["node/tree", "node/create"] {
                assert_eq!(
                    allow_transport_retry(&timeout, method, true).unwrap_err(),
                    DAEMON_TIMEOUT_MESSAGE
                );
            }
        }
        assert!(!is_read_timeout(
            "Operation timed out somewhere",
            "FORBIDDEN"
        ));
    }

    /// §53 P3：超时判定限定在**会话 socket 自身**的错误形态（`connection
    /// closed:` / `request write:` 前缀——omt_client 的读/写错误文案）。
    /// 此前规则作用于任何 `code == "IO"` 的问题：daemon 回传的 IO 错误只要
    /// message 里含「timed out」就被误判为本地读超时 → 无谓丢弃连接 +
    /// 「daemon 无响应」提示。
    #[test]
    fn timeout_classification_is_scoped_to_session_socket_shapes() {
        // 会话 socket 自身的读/写超时形态（§51 实测的文案）
        assert!(is_read_timeout(
            "connection closed: Resource temporarily unavailable",
            "IO"
        ));
        assert!(is_read_timeout("connection closed: read timed out", "IO"));
        assert!(is_read_timeout(
            "request write: Resource temporarily unavailable",
            "IO"
        ));
        assert!(is_read_timeout("request write: Operation timed out", "IO"));
        // daemon 回传的 IO 错误（非 socket 形态）：含 timed out 也不得误判
        assert!(
            !is_read_timeout("node snapshot io timed out", "IO"),
            "daemon 回传的 IO 错误不得误判为本地读超时"
        );
        assert!(!is_read_timeout("lock wait timed out on agents.json", "IO"));
        assert!(!is_read_timeout("something timed out mid-write", "IO"));
        // 前缀不符的连接类文案：交给 daemon-gone / 普通错误路径分类
        assert!(!is_read_timeout(
            "endpoint connect: Operation timed out",
            "IO"
        ));
    }

    /// §53 P3：超时提示如实说明**结果未知**——「已放弃且未重试」会诱导
    /// 用户立即手动重试（读超时时 daemon 通常仍会完成写入，重试正是要
    /// 避免的重复提交）。
    #[test]
    fn daemon_timeout_message_is_honest_about_unknown_outcome() {
        assert!(
            DAEMON_TIMEOUT_MESSAGE.contains("结果未知"),
            "提示必须如实说明结果未知：{DAEMON_TIMEOUT_MESSAGE}"
        );
        assert!(
            DAEMON_TIMEOUT_MESSAGE.contains("可能已生效"),
            "提示必须说明可能已生效：{DAEMON_TIMEOUT_MESSAGE}"
        );
        assert!(
            DAEMON_TIMEOUT_MESSAGE.contains("刷新"),
            "提示必须引导先刷新确认再重试：{DAEMON_TIMEOUT_MESSAGE}"
        );
        assert!(
            !DAEMON_TIMEOUT_MESSAGE.contains("已放弃"),
            "「已放弃」诱导用户立即重试（重复提交）：{DAEMON_TIMEOUT_MESSAGE}"
        );
    }

    /// §57 F-SP2-11 → §59 P3-1：超时文案必须带机器可读前缀（本 crate 内
    /// message↔marker 一致性）——跨语言方向由前端 vitest 锁定：它直接读
    /// 本文件抽取两个常量的字面量，断言 message 以 TS 侧 marker 开头、
    /// marker 两边同值（此前本测试硬编码 `"[daemon-timeout] "`，与前端
    /// 各自对自己的拷贝断言——Rust 侧连前缀带测试一起改前端会静默退回）。
    #[test]
    fn daemon_timeout_message_carries_machine_marker() {
        assert!(
            DAEMON_TIMEOUT_MESSAGE.starts_with(DAEMON_TIMEOUT_MARKER),
            "超时文案必须以 {DAEMON_TIMEOUT_MARKER} 开头（前端 bridge.ts 依赖此前缀分流）：\
             {DAEMON_TIMEOUT_MESSAGE}"
        );
    }

    /// §49「跨进程派发锁把桌面端卡死的 daemon 传导给 CLI/MCP」：desktop 会话
    /// 的 daemon RPC 此前无读超时——卡死的 daemon（accept 但永不回复）让桌面
    /// 端派发在 exec/launch.lock 内无限期挂住。socket 必须带读写超时
    /// （与 daemon_link 的 F-EXEC-10 同法）：enroll 在界内报错返回。
    #[test]
    fn wedged_daemon_session_times_out() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let socket = tmp.path().join("wedged.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        std::thread::spawn(move || {
            // accept 并持有连接、永不回复（live 探活连接也吃掉）
            let mut held = Vec::new();
            for _ in 0..4 {
                if let Ok((stream, _)) = listener.accept() {
                    held.push(stream);
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(30));
        });
        let descriptor = Descriptor {
            schema_version: 1,
            endpoint: socket.display().to_string(),
            generation: 1,
            pid: i64::from(std::process::id()),
            boot_token: "test".into(),
        };
        let options = EnrollOptions {
            kind: "desktop".into(),
            name: Some("wedged-test".into()),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let err =
            match enroll_with_timeout(&descriptor, &options, std::time::Duration::from_millis(300))
            {
                Ok(_) => panic!("wedged daemon 的 enroll 必须在界内报错"),
                Err(err) => err,
            };
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "enroll 应在 300ms 超时界内返回，实际 {:?}（err={err}）",
            started.elapsed()
        );
    }

    #[test]
    fn runtime_dir_prefers_env_then_home_default() {
        let dir = runtime_dir();
        assert!(dir.ends_with(".omt/run") || std::env::var("OMT_RUNTIME_DIR").is_ok());
    }

    /// CF7：桌面端与 CLI 解析规则完全一致（同一实现），此前桌面端副本把空白
    /// `OMT_RUNTIME_DIR` 当已设置、缺 `HOME` 回退 `/tmp`。env 是进程全局的，
    /// 用例串行并恢复原值。
    #[test]
    fn runtime_dir_matches_the_shared_resolution_contract() {
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV.lock().unwrap();
        let saved_rt = std::env::var("OMT_RUNTIME_DIR").ok();
        let saved_home = std::env::var("HOME").ok();

        let restore = || {
            match saved_rt.clone() {
                Some(v) => std::env::set_var("OMT_RUNTIME_DIR", v),
                None => std::env::remove_var("OMT_RUNTIME_DIR"),
            }
            match saved_home.clone() {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        };

        // 空白 env = 未设置：走 HOME 默认
        std::env::set_var("OMT_RUNTIME_DIR", "  ");
        std::env::set_var("HOME", "/users/parity");
        assert_eq!(
            runtime_dir(),
            std::path::PathBuf::from("/users/parity/.omt/run"),
            "空白 OMT_RUNTIME_DIR 必须视为未设置"
        );

        // 缺 HOME：回退 `.`（与 paths.rs 一致），不再是 /tmp
        std::env::remove_var("OMT_RUNTIME_DIR");
        std::env::remove_var("HOME");
        assert_eq!(
            runtime_dir(),
            std::path::PathBuf::from("./.omt/run"),
            "缺 HOME 时回退 cwd，与 omt CLI 同规则"
        );

        restore();
        // 任意 env 形态下与共享实现逐字节一致
        assert_eq!(runtime_dir(), omt_client::runtime_dir::resolve(None));
    }
}
