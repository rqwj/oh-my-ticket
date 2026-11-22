//! U17: a per-exec Codex app-server supervised inside the existing PTY group.
//! The only public transport is an authenticated loopback WebSocket. Its backend
//! is private JSONL pipes; neither credentials nor protocol bodies are persisted.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::handshake::server::{Request, Response};
use tungstenite::protocol::{Message, WebSocketConfig};

use crate::agents::ExecRole;
use crate::mcp_injection::posix_single_quote;
use crate::spec::LaunchSpec;

pub const TOKEN_ENV: &str = "OMT_CODEX_REMOTE_TOKEN";
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const TICK: Duration = Duration::from_millis(10);
const CLEAN_TUI_EXIT_GRACE: Duration = Duration::from_secs(2);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
const INPUT_STALL_TIMEOUT: Duration = Duration::from_secs(5);
static STOP: AtomicBool = AtomicBool::new(false);

fn literal(value: &str) -> String {
    // JSON strings are also TOML basic string literals.
    serde_json::to_string(value).expect("string serialization")
}

/// U19：Codex 临时标题/recap 会话整表覆盖会丢失 CLI 注入的 MCP 传输。
/// 仅将纯禁用表改为等价的叶覆盖；未知配置、冲突键及主会话原样转发。
fn preserve_auxiliary_mcp_transports(value: &mut Value) {
    if value["method"] != "thread/start" || value["params"]["ephemeral"] != true {
        return;
    }
    let Some(config) = value
        .pointer_mut("/params/config")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let Some(servers) = config.get("mcp_servers").and_then(Value::as_object) else {
        return;
    };
    if servers.is_empty()
        || config.keys().any(|key| key.starts_with("mcp_servers."))
        || servers.iter().any(|(name, settings)| {
            name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || settings.as_object().is_none_or(|table| {
                    table.len() != 1 || table.get("enabled") != Some(&Value::Bool(false))
                })
        })
    {
        return;
    }
    if let Some(Value::Object(servers)) = config.remove("mcp_servers") {
        config.extend(
            servers
                .into_iter()
                .map(|(name, _)| (format!("mcp_servers.{name}.enabled"), Value::Bool(false))),
        );
    }
}

fn context(spec: &LaunchSpec) -> String {
    format!(
        "{}\nUse exec__list / exec__status to observe child agents. Stop an owned child with exec__stop using its validated execId, never a PID. Preserve ticket IDs and titles when reporting results.",
        omt_harness::harness::master_context_prompt(
            &crate::executor::workspace_root_of(&spec.home_path), &spec.home_id
        )
    )
}

/// Validate the supervisor's single settings snapshot. Unknown CLI switches
/// cannot replace the owned transport or turn this master into a headless run.
fn configuration_args(
    runtime: &Path,
    spec: &LaunchSpec,
    plan: &omt_harness::harness::LaunchPlan,
    mcp_args: &[String],
) -> Result<Vec<String>, String> {
    if spec.harness != "codex" || spec.role != ExecRole::Master || !spec.mode.is_interactive() {
        return Err("Codex supervisor 仅支持交互主控".into());
    }
    let mut args = config_overrides(plan)?;
    if let Some(model) = &spec.model {
        omt_harness::harness::validate_model_id(model)?;
        args.extend(["-c".into(), format!("model={}", literal(model))]);
    }
    args.extend([
        "-c".into(),
        format!("developer_instructions={}", literal(&context(spec))),
        // The supervised client must connect before any interactive startup prompt.
        "-c".into(),
        "check_for_update_on_startup=false".into(),
    ]);
    let hook = format!(
        "{} --runtime-dir {} exec-hook codex-context",
        posix_single_quote(&spec.omt_path.display().to_string()),
        posix_single_quote(&runtime.display().to_string())
    );
    args.extend([
        "-c".into(),
        format!("hooks.SessionStart=[{{matcher = \"startup|resume|clear|fork|compact\", hooks = [{{type = \"command\", command = {}}}]}}]", literal(&hook)),
    ]);
    args.extend_from_slice(mcp_args);
    Ok(args)
}

pub(crate) fn config_overrides(
    plan: &omt_harness::harness::LaunchPlan,
) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut extras = plan.extra_args.iter();
    while let Some(arg) = extras.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                let value = extras.next().ok_or("Codex 配置参数缺少值")?;
                if !value.contains('=') {
                    return Err("Codex 配置参数必须为 key=value".into());
                }
                args.extend([arg.clone(), value.clone()]);
            }
            "--strict-config" => (),
            _ if arg.starts_with("--config=") => args.push(arg.clone()),
            _ => {
                return Err(
                    "Codex 主控附加参数仅支持 -c/--config 和 --strict-config；模型请使用模型设置"
                        .into(),
                )
            }
        }
    }
    args.push("--strict-config".into());
    Ok(args)
}

fn read_spec(runtime: &Path, home: &str, agent: &str, exec: &str) -> Result<LaunchSpec, String> {
    let dir = crate::layout::agent_dir(runtime, home, agent)?;
    crate::layout::validate_segment("exec id", exec)?;
    let spec = LaunchSpec::read(&crate::layout::exec_file(
        &dir,
        exec,
        crate::layout::ExecFile::Spec,
    ))?;
    if spec.home_id != home
        || spec.agent_id != agent
        || spec.exec_id != exec
        || spec.harness != "codex"
        || spec.role != ExecRole::Master
        || !spec.mode.is_interactive()
    {
        return Err("Codex master 身份无效".into());
    }
    Ok(spec)
}

fn authorize(
    runtime: &Path,
    home: &str,
    agent: &str,
    exec: &str,
) -> Result<(LaunchSpec, i32), String> {
    let invalid = || "Codex master 身份无效：必须由本 exec 的 PTY/shim 启动".to_string();
    let marker = std::env::var("OMT_MASTER_EXEC").map_err(|_| invalid())?;
    if marker != format!("{home}/{agent}/{exec}") || std::env::var_os("OMT_EXEC_ID").is_some() {
        return Err(invalid());
    }
    crate::local::validate_master_identity(runtime, &marker, Some(&format!("master:{exec}")))
        .map_err(|_| invalid())?;
    let spec = read_spec(runtime, home, agent, exec).map_err(|_| invalid())?;
    let pid = std::process::id();
    if unsafe { libc::getpgrp() } != pid as i32 {
        return Err(invalid());
    }
    let start = crate::executor::process_start_identity(pid).map_err(|_| invalid())?;
    // on_spawned records the PTY identity immediately after spawn. Wait only for
    // that race, never for a different PID/identity to become ours.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let record = crate::agents::get_agent(runtime, home, agent)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        let record = record
            .execs
            .iter()
            .find(|e| e.exec_id == exec)
            .ok_or_else(invalid)?;
        let parent = record.shim_pid.ok_or_else(invalid)? as i32;
        if unsafe { libc::getppid() } != parent {
            return Err(invalid());
        }
        if record.pid == Some(pid) && record.process_start_id.as_ref() == Some(&start) {
            return Ok((spec, parent));
        }
        if record.pid.is_some() || Instant::now() >= deadline {
            return Err(invalid());
        }
        std::thread::sleep(TICK);
    }
}

/// Context only: the U18 session tracker owns session references. The hook cannot
/// update any exec and an external process cannot forge its ancestry.
pub fn hook_context(runtime: &Path) -> Result<Value, String> {
    let marker = std::env::var("OMT_MASTER_EXEC").map_err(|_| "Codex context 缺少主控身份")?;
    if std::env::var_os("OMT_EXEC_ID").is_some() {
        return Err("Codex context 拒绝 worker 身份".into());
    }
    let identity = crate::local::validate_master_identity(runtime, &marker, None)
        .map_err(|_| "Codex context 主控身份无效")?;
    let spec = read_spec(
        runtime,
        &identity.home_id,
        &identity.agent_id,
        &identity.exec_id,
    )
    .map_err(|_| "Codex context 主控记录无效")?;
    Ok(serde_json::json!({"hookSpecificOutput": {
        "hookEventName": "SessionStart", "additionalContext": context(&spec)
    }}))
}

extern "C" fn stop_signal(_: i32) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_signals() -> Result<(), String> {
    STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, signal);
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = stop_signal as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err("Codex supervisor 无法安装退出处理".into());
            }
        }
        if libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err("Codex supervisor 无法解除信号屏蔽".into());
        }
    }
    Ok(())
}

struct ManagedChild(Child);
impl Drop for ManagedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_some() {
            return;
        }
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while Instant::now() < deadline {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(TICK);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Declared after authorization and before children so it runs after every
/// child cleanup path, including a shim dying during graceful shutdown.
struct AuthorizedParentGuard(libc::pid_t);

impl Drop for AuthorizedParentGuard {
    fn drop(&mut self) {
        if unsafe { libc::getppid() } != self.0 {
            // Authorization established that this process leads its own PTY
            // group. Keeping the leader alive until here prevents PGID reuse.
            unsafe {
                libc::kill(-(std::process::id() as i32), libc::SIGKILL);
            }
        }
    }
}

fn nonblocking(fd: i32) -> Result<(), &'static str> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err("Codex bridge 无法配置管道");
        }
    }
    Ok(())
}

fn token_matches(actual: &[u8], expected: &[u8]) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn authenticate(stream: TcpStream, token: &str) -> Option<tungstenite::WebSocket<TcpStream>> {
    // Resume partial nonblocking handshakes with an absolute deadline: a peer
    // cannot prolong the handshake by sending one byte per socket timeout.
    // Tungstenite also bounds handshake bytes/packets before parsing headers.
    stream.set_nonblocking(true).ok()?;
    let bearer = format!("Bearer {token}");
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_MESSAGE + 1024);
    // Tungstenite's callback contract fixes this concrete HTTP error type.
    #[allow(clippy::result_large_err)]
    let callback = |request: &Request, response: Response| {
        let permitted = !request.headers().contains_key("origin")
            && request
                .headers()
                .get("authorization")
                .is_some_and(|value| token_matches(value.as_bytes(), bearer.as_bytes()));
        if permitted {
            Ok(response)
        } else {
            Err(tungstenite::http::Response::builder()
                .status(401)
                .body(Some("Unauthorized".into()))
                .unwrap())
        }
    };
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut handshake = tungstenite::accept_hdr_with_config(stream, callback, Some(config));
    loop {
        match handshake {
            Ok(socket) => return Some(socket),
            Err(tungstenite::HandshakeError::Interrupted(mid)) if Instant::now() < deadline => {
                std::thread::sleep(TICK);
                handshake = mid.handshake();
            }
            Err(_) => return None,
        }
    }
}

fn would_block(error: &tungstenite::Error) -> bool {
    matches!(error, tungstenite::Error::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

fn connection_ended(error: &tungstenite::Error) -> bool {
    matches!(
        error,
        tungstenite::Error::ConnectionClosed
            | tungstenite::Error::AlreadyClosed
            | tungstenite::Error::Protocol(
                tungstenite::error::ProtocolError::ResetWithoutClosingHandshake
            )
    ) || matches!(error, tungstenite::Error::Io(e) if matches!(e.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
    ))
}

struct BridgeSession {
    owner: crate::codex_session::Owner,
    expected: Option<String>,
}

fn finish_selection(
    owner: &crate::codex_session::Owner,
    tracker: &mut crate::codex_session::Tracker,
) -> Result<(), &'static str> {
    // U18/评审#1：所有正常断连入口统一收口并持久化诊断；显式停止不走此检查。
    let result = tracker.finish();
    if result.is_err() {
        owner.store(&tracker.state, &tracker.reference)?;
    }
    result
}

/// No logs: JSON messages may contain prompts, tool results and secrets.
fn bridge(
    listener: TcpListener,
    token: String,
    mut input: ChildStdin,
    output: impl Read + Send + 'static,
    stop: Arc<AtomicBool>,
    authenticated: Arc<AtomicBool>,
    session: BridgeSession,
) -> Result<(), &'static str> {
    let BridgeSession { owner, expected } = session;
    listener
        .set_nonblocking(true)
        .map_err(|_| "Codex bridge 无法监听")?;
    nonblocking(input.as_raw_fd())?;
    let (send, receive) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(output);
        loop {
            let mut line = Vec::new();
            let result = reader
                .by_ref()
                .take((MAX_MESSAGE + 1) as u64)
                .read_until(b'\n', &mut line);
            let message = match result {
                Ok(0) | Err(_) => Err("Codex app-server 输出已关闭"),
                Ok(_) if line.len() > MAX_MESSAGE || !line.ends_with(b"\n") => {
                    Err("Codex app-server 消息超限或不完整")
                }
                Ok(_) => String::from_utf8(line)
                    .map_err(|_| "Codex app-server 消息编码无效")
                    .and_then(|text| {
                        serde_json::from_str::<Value>(&text)
                            .ok()
                            .filter(Value::is_object)
                            .map(|value| (text, value))
                            .ok_or("Codex app-server 消息格式无效")
                    }),
            };
            let failed = message.is_err();
            if send.send(message).is_err() || failed {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut connection_received = false;
    let mut socket = loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(if connection_received {
                "Codex TUI 未在 30 秒内连接专属服务（本地连接认证未完成）"
            } else {
                "Codex TUI 未在 30 秒内连接专属服务（未收到本地连接）"
            });
        }
        match listener.accept() {
            Ok((stream, _)) => {
                connection_received = true;
                if let Some(socket) = authenticate(stream, &token) {
                    authenticated.store(true, Ordering::SeqCst);
                    break socket;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(TICK),
            Err(_) => return Err("Codex bridge 监听失败"),
        }
    };
    // Keep listener bound for the whole connection lifetime. A failed connection
    // never gets replaced by another client or an unowned endpoint at this port.
    let mut tracker = crate::codex_session::Tracker::new(expected);
    let mut pending = Vec::new();
    let mut offset = 0;
    let mut input_progress = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut progressed = false;
        match socket.flush() {
            Ok(()) => match receive.try_recv() {
                Ok(Ok((text, value))) => {
                    let observed = tracker.response(&value);
                    if observed.as_ref().is_ok_and(|changed| *changed) || observed.is_err() {
                        owner.store(&tracker.state, &tracker.reference)?;
                    }
                    observed?;
                    progressed = true;
                    if let Err(error) = socket.write(Message::Text(text.into())) {
                        if connection_ended(&error) {
                            return finish_selection(&owner, &mut tracker);
                        }
                        if !would_block(&error) {
                            return Err("Codex bridge 写入失败");
                        }
                    }
                }
                Ok(Err(reason)) => return Err(reason),
                Err(mpsc::TryRecvError::Disconnected) => return Err("Codex app-server 输出已关闭"),
                Err(mpsc::TryRecvError::Empty) => (),
            },
            Err(error) if would_block(&error) => (),
            Err(error) if connection_ended(&error) => {
                return finish_selection(&owner, &mut tracker)
            }
            Err(_) => return Err("Codex bridge 连接已关闭"),
        }
        if offset < pending.len() {
            match input.write(&pending[offset..]) {
                Ok(0) => return Err("Codex app-server 输入已关闭"),
                Ok(n) => {
                    offset += n;
                    input_progress = Instant::now();
                    progressed = true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if input_progress.elapsed() >= INPUT_STALL_TIMEOUT {
                        return Err("Codex app-server 输入持续阻塞");
                    }
                }
                Err(_) => return Err("Codex app-server 输入失败"),
            }
        } else {
            pending.clear();
            offset = 0;
            match socket.read() {
                Ok(Message::Text(text)) => {
                    let mut value: Value =
                        serde_json::from_str(&text).map_err(|_| "Codex TUI 消息格式无效")?;
                    if !value.is_object() {
                        return Err("Codex TUI 消息必须为对象");
                    }
                    let before = tracker.clone();
                    let observation = tracker.request(&value, || owner.frozen());
                    let rejection = match observation {
                        Err(reason) => Some(reason),
                        Ok(true) => match owner.store(&tracker.state, &tracker.reference) {
                            Ok(()) => None,
                            Err(_) if owner.frozen() => {
                                tracker = before;
                                Some("OMT 正在恢复此会话；暂不能切换")
                            }
                            Err(reason) => return Err(reason),
                        },
                        Ok(false) => None,
                    };
                    if let Some(reason) = rejection {
                        socket
                            .write(Message::Text(
                                crate::codex_session::Tracker::rejection(&value, reason)
                                    .to_string()
                                    .into(),
                            ))
                            .or_else(|error| {
                                if would_block(&error) {
                                    Ok(())
                                } else {
                                    Err(error)
                                }
                            })
                            .map_err(|_| "Codex bridge 拒绝响应失败")?;
                        continue;
                    }
                    preserve_auxiliary_mcp_transports(&mut value);
                    pending = serde_json::to_vec(&value).map_err(|_| "Codex TUI 消息编码失败")?;
                    pending.push(b'\n');
                    input_progress = Instant::now();
                    progressed = true;
                }
                Ok(Message::Close(_)) => return finish_selection(&owner, &mut tracker),
                Ok(Message::Ping(_) | Message::Pong(_)) => progressed = true,
                Ok(_) => return Err("Codex bridge 只接受 JSON 文本消息"),
                Err(error) if would_block(&error) => (),
                Err(error) if connection_ended(&error) => {
                    return finish_selection(&owner, &mut tracker)
                }
                Err(_) => return Err("Codex bridge 读取失败"),
            }
        }
        if !progressed {
            std::thread::sleep(TICK);
        }
    }
}

pub fn run(runtime: &Path, home: &str, agent: &str, exec: &str) -> i32 {
    match run_inner(runtime, home, agent, exec) {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("{reason}");
            1
        }
    }
}

fn run_inner(runtime: &Path, home: &str, agent: &str, exec: &str) -> Result<i32, String> {
    install_signals()?;
    let (spec, parent) = authorize(runtime, home, agent, exec)?;
    let _parent_guard = AuthorizedParentGuard(parent);
    let plan = omt_harness::harness::resolve_launch(runtime, "codex")
        .map_err(|_| "Codex 启动配置不可用：请检查启用状态和二进制路径")?;
    let mcp = crate::mcp_injection::prepare_with_role(
        &spec.omt_path,
        runtime,
        &crate::executor::workspace_root_of(&spec.home_path),
        "codex",
        exec,
        false,
        true,
    )?;
    let config_args = configuration_args(runtime, &spec, &plan, mcp.spawn_args())?;
    // One authoritative settings snapshot supplies both children. The shim
    // injects only identity/terminal defaults for Codex, never stale plan env.
    let mut configured_env = plan.sanitized_env();
    configured_env.insert("TERM".into(), "xterm-256color".into());
    configured_env.insert("COLORTERM".into(), "truecolor".into());
    configured_env.extend(plan.interactive_env.clone());
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Codex bridge 无法绑定 loopback listener")?;
    let endpoint = format!(
        "ws://{}",
        listener
            .local_addr()
            .map_err(|_| "Codex bridge 地址不可用")?
    );
    let bridge_listener = listener
        .try_clone()
        .map_err(|_| "Codex bridge listener 不可用")?;
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| "Codex bridge 无法生成认证凭据")?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let cwd = crate::executor::workspace_root_of(&spec.home_path);
    let mut server = ManagedChild(
        Command::new(&plan.program)
            .args(&config_args)
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(&cwd)
            .envs(&configured_env)
            .env_remove(TOKEN_ENV)
            .env_remove("OMT_EXEC_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Codex app-server 启动失败")?,
    );
    let input = server.0.stdin.take().ok_or("Codex app-server 输入不可用")?;
    let output = server
        .0
        .stdout
        .take()
        .ok_or("Codex app-server 输出不可用")?;
    let stopping = Arc::new(AtomicBool::new(false));
    let authenticated = Arc::new(AtomicBool::new(false));
    let bridge_authenticated = authenticated.clone();
    let bridge_stop = stopping.clone();
    let bridge_token = token.clone();
    let owner = crate::codex_session::Owner {
        runtime: runtime.into(),
        home: home.into(),
        agent: agent.into(),
        exec: exec.into(),
        pid: std::process::id(),
        start_id: crate::executor::process_start_identity(std::process::id())?,
    };
    let expected = spec.resume_session.clone();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(bridge(
            bridge_listener,
            bridge_token,
            input,
            output,
            bridge_stop,
            bridge_authenticated,
            BridgeSession { owner, expected },
        ));
    });
    // Bridge gets its own copy, the TUI credential never enters the backend env.
    let mut tui_command = Command::new(&plan.program);
    // The native remote TUI supplies thread-start overrides from its own config.
    // Give both processes the same config so local defaults cannot replace the
    // requested approval policy, model or OMT developer instructions.
    tui_command.args(&config_args);
    tui_command.args(["--remote", &endpoint, "--remote-auth-token-env", TOKEN_ENV]);
    if let Some(reference) = &spec.resume_session {
        tui_command.args(["resume", reference]);
    }
    let mut tui = ManagedChild(
        tui_command
            .envs(&configured_env)
            .env(TOKEN_ENV, token)
            .env_remove("OMT_EXEC_ID")
            .current_dir(&cwd)
            .spawn()
            .map_err(|_| "Codex TUI 启动失败")?,
    );
    let mut disconnected: Option<(Instant, &'static str)> = None;
    let mut clean_disconnect = false;
    let mut bridge_finished = false;
    let result = loop {
        if unsafe { libc::getppid() } != parent {
            break Err("Codex supervisor 的 shim 已退出".into());
        }
        if STOP.load(Ordering::SeqCst) {
            break Ok(130);
        }
        if !bridge_finished {
            let outcome = match receive.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("Codex bridge 意外结束")),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(outcome) = outcome {
                bridge_finished = true;
                clean_disconnect = outcome.is_ok();
                disconnected = Some((
                    Instant::now(),
                    outcome.err().unwrap_or("Codex TUI 连接已关闭"),
                ));
            }
        }
        let server_status = server
            .0
            .try_wait()
            .map_err(|_| "Codex app-server 状态读取失败")?;
        if server_status.is_some_and(|status| !status.success()) {
            break Err("Codex app-server 异常退出".into());
        }
        if let Some(status) = tui.0.try_wait().map_err(|_| "Codex TUI 状态读取失败")? {
            // U18：原生 TUI 零退出不能抢在协议错误前结算；进程关 socket 后仍等桥完成收口。
            if status.success() && !bridge_finished && authenticated.load(Ordering::SeqCst) {
                match receive.recv_timeout(Duration::from_millis(500)) {
                    Ok(Ok(())) => clean_disconnect = true,
                    Ok(Err(reason)) => break Err(reason.into()),
                    Err(_) => break Err("Codex TUI 退出后协议状态未收口".into()),
                }
            }
            if status.success() && !authenticated.load(Ordering::SeqCst) {
                break Err("Codex TUI 未建立已认证连接即退出".into());
            }
            if (server_status.is_some() || disconnected.is_some()) && !clean_disconnect {
                break Err("Codex app-server/bridge 在 TUI 完成前失败".into());
            }
            break Ok(status.code().unwrap_or(1));
        }
        if let Some((at, reason)) = disconnected {
            // Native /exit closes the connection before its shutdown finishes.
            // A clean bridge close can precede a zero TUI exit by more than 500 ms.
            let grace = if clean_disconnect {
                CLEAN_TUI_EXIT_GRACE
            } else {
                Duration::from_millis(500)
            };
            if at.elapsed() >= grace {
                break Err(reason.into());
            }
        } else if server_status.is_some() {
            disconnected = Some((Instant::now(), "Codex app-server 提前退出"));
        }
        std::thread::sleep(TICK);
    };
    stopping.store(true, Ordering::SeqCst);
    drop(tui);
    drop(server);
    drop(listener);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_mcp_disable_compatibility_keeps_other_settings_and_is_idempotent() {
        let mut value = serde_json::json!({"id": 7, "method": "thread/start", "params": {
            "ephemeral": true, "config": {"model": "test-model", "mcp_servers": {
                "omt-exec": {"enabled": false}, "other_2": {"enabled": false}
            }}
        }});
        preserve_auxiliary_mcp_transports(&mut value);
        assert_eq!(
            value,
            serde_json::json!({"id": 7, "method": "thread/start", "params": {
                "ephemeral": true, "config": {"model": "test-model",
                    "mcp_servers.omt-exec.enabled": false, "mcp_servers.other_2.enabled": false}
            }})
        );
        let once = value.clone();
        preserve_auxiliary_mcp_transports(&mut value);
        assert_eq!(value, once);
    }

    #[test]
    fn auxiliary_mcp_disable_compatibility_preserves_unknown_and_primary_requests() {
        let mut without_config =
            serde_json::json!({"method": "thread/start", "params": {"ephemeral": true}});
        let original = without_config.clone();
        preserve_auxiliary_mcp_transports(&mut without_config);
        assert_eq!(without_config, original);
        for config in [
            serde_json::json!({"mcp_servers": {}}),
            serde_json::json!({"mcp_servers": {"omt-exec": {"enabled": true}}}),
            serde_json::json!({"mcp_servers": {"omt-exec": {"enabled": false, "command": "/custom"}}}),
            serde_json::json!({"mcp_servers": {"omt-exec": {"enabled": false}, "other": {"enabled": "false"}}}),
            serde_json::json!({"mcp_servers": {"special.name": {"enabled": false}}}),
            serde_json::json!({"mcp_servers": {"": {"enabled": false}}}),
            serde_json::json!({"mcp_servers": {"omt-exec": {"enabled": false}}, "mcp_servers.omt-exec.command": "/custom"}),
            serde_json::json!({"mcp_servers": false}),
            Value::Null,
        ] {
            let mut request = serde_json::json!({"method": "thread/start", "params": {"ephemeral": true, "config": config}});
            let original = request.clone();
            preserve_auxiliary_mcp_transports(&mut request);
            assert_eq!(request, original);
        }
        for (method, ephemeral) in [("thread/start", false), ("thread/resume", true)] {
            let mut request = serde_json::json!({"method": method, "params": {"ephemeral": ephemeral,
                "config": {"mcp_servers": {"omt-exec": {"enabled": false}}}}});
            let original = request.clone();
            preserve_auxiliary_mcp_transports(&mut request);
            assert_eq!(request, original);
        }
    }

    #[test]
    fn codex_configuration_preserves_literals_and_owns_transport() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("codex");
        std::fs::write(&binary, "fake").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        omt_harness::harness::upsert_config(
            tmp.path(),
            "codex",
            omt_harness::harness::HarnessUserConfig {
                enabled: true,
                binary: omt_harness::harness::BinarySource::Manual {
                    path: binary.display().to_string(),
                },
                extra_args: vec![
                    "--strict-config".into(),
                    "-c".into(),
                    "model_reasoning_effort=\"high\"".into(),
                ],
                env: Default::default(),
            },
        )
        .unwrap();
        let mut plan = omt_harness::harness::resolve_launch(tmp.path(), "codex").unwrap();
        let mut spec = crate::spec::sample(
            Path::new("/path 'with\\ space/.omt"),
            Path::new("/bin/omt 'quoted\\"),
        );
        spec.harness = "codex".into();
        spec.mode = crate::spec::LaunchMode::Interactive { cols: 80, rows: 24 };
        spec.role = ExecRole::Master;
        let args = configuration_args(tmp.path(), &spec, &plan, &[]).unwrap();
        assert_eq!(
            args.iter().filter(|arg| *arg == "--strict-config").count(),
            1
        );
        assert!(args
            .iter()
            .any(|arg| arg.starts_with("developer_instructions=")));
        assert!(args
            .iter()
            .any(|arg| arg.contains("exec-hook codex-context")));
        assert!(args
            .iter()
            .any(|arg| arg == "check_for_update_on_startup=false"));
        for rejected in [
            vec!["--remote", "SECRET"],
            vec!["exec"],
            vec!["--yolo"],
            vec!["-c"],
            vec!["-c", "SECRET"],
        ] {
            plan.extra_args = rejected.into_iter().map(str::to_string).collect();
            let error = configuration_args(tmp.path(), &spec, &plan, &[]).unwrap_err();
            assert!(!error.contains("SECRET"));
        }
        plan.extra_args.clear();
        spec.resume_session = Some("thread-old".into());
        assert!(configuration_args(tmp.path(), &spec, &plan, &[]).is_ok());
        spec.resume_session = None;
        spec.role = ExecRole::Takeover;
        assert!(configuration_args(tmp.path(), &spec, &plan, &[]).is_err());
    }

    #[test]
    fn codex_token_comparison_rejects_missing_prefix_and_suffix() {
        assert!(token_matches(b"Bearer secret", b"Bearer secret"));
        assert!(!token_matches(b"Bearer secre", b"Bearer secret"));
        assert!(!token_matches(b"Bearer secreta", b"Bearer secret"));
        assert!(!token_matches(b"Bearer wrong!", b"Bearer secret"));
    }
}
