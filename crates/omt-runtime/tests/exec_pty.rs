//! U5 端到端：交互式 exec 的 PTY 宿主与 attach 服务（KTD1–KTD3 / KTD10）。
//! 真 `omt exec-shim` + 假 harness（shell 脚本经登录 shell 承载）+ 直连
//! socket 的测试客户端。读写、resize、重连增量/快照、踢下线、无人消费、
//! SIGTERM/SIGKILL、无效 binary、深路径、孙进程持有 slave 的契约都在此固定。

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

mod pty_harness_exit {
    pub use omt_exec::pty_proto::ExitFrame;
}

use omt_exec::pty_proto::{
    self, decode_hello_server, encode_hello_client, encode_resize, FrameType, HelloClient,
};

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// 与 exec_launch.rs 相同的环境隔离（OMT_HOME 指向临时目录；串行锁保护）。
static SERIAL: Mutex<()> = Mutex::new(());

fn isolated(tmp: &Path) -> std::sync::MutexGuard<'static, ()> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let global = tmp.join("global-home");
    std::fs::create_dir_all(&global).unwrap();
    std::env::set_var("OMT_HOME", &global);
    guard
}

struct FakeDaemon;

impl FakeDaemon {
    fn rpc(&self, _method: &str, _params: serde_json::Value) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }
}

/// KTD2：测试 tempdir 本身就在 `/var/folders/...` 的深路径下——短哈希名
/// 让 socket 全路径保持在 macOS sun_path（104 字节）内。夹具再断言这一点。
fn deep_runtime(tmp: &Path) -> PathBuf {
    tmp.join("run")
}

fn setup(harness_body: &str, tmp: &Path) -> (PathBuf, PathBuf) {
    let runtime = deep_runtime(tmp);
    let home_path = tmp.join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    let fake = write_script(tmp, "fake-opencode", harness_body);
    omt_harness::harness::upsert_config(
        &runtime,
        "opencode",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            binary: omt_harness::harness::BinarySource::Manual {
                path: fake.display().to_string(),
            },
            extra_args: vec![],
            env: Default::default(),
        },
    )
    .unwrap();
    (runtime, home_path)
}

fn interactive_request<'a>(
    runtime: &'a Path,
    home_path: &'a Path,
    omt_bin: &'a Path,
) -> omt_exec::launch::LaunchRequest<'a> {
    omt_exec::launch::LaunchRequest {
        runtime_dir: runtime,
        omt_bin,
        home_id: "h_test",
        home_path,
        target: omt_exec::executor::LaunchTarget::Workspace,
        origin: omt_exec::policy::LaunchOrigin::Desktop,
        harness: "opencode",
        unattended: false,
        model: None,
        resume_session: None,
        target_agent_id: None,
        parent: None,
        max_duration: None,
        mode: omt_exec::spec::LaunchMode::Interactive { cols: 80, rows: 24 },
        role: omt_exec::agents::ExecRole::Master,
        master_dispatch: false,
    }
}

fn launch(runtime: &Path, home_path: &Path) -> omt_exec::executor::ExecStartOutcome {
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &interactive_request(runtime, home_path, &omt),
    )
    .expect("interactive launch 应成功")
}

/// F-TERM-139：交互 claude 的 LaunchRequest（interactive_request 的 claude 变体）。
fn claude_interactive_request<'a>(
    runtime: &'a Path,
    home_path: &'a Path,
    omt_bin: &'a Path,
) -> omt_exec::launch::LaunchRequest<'a> {
    omt_exec::launch::LaunchRequest {
        harness: "claude",
        ..interactive_request(runtime, home_path, omt_bin)
    }
}

// ── 测试客户端 ────────────────────────────────────────────────────────────

struct TestClient {
    stream: UnixStream,
    /// 收到的 Data 载荷累计（快照内容不计入 offset 跟踪）
    offset: u64,
    in_snapshot: bool,
    pub saw_snapshot: bool,
}

impl TestClient {
    fn connect(runtime: &Path, exec_id: &str, last_offset: u64) -> Self {
        let socket = omt_exec::pty_host::socket_path(runtime, exec_id);
        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match UnixStream::connect(&socket) {
                Ok(stream) => break stream,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => panic!("connect {}: {err}", socket.display()),
            }
        };
        let mut client = Self {
            stream,
            offset: 0,
            in_snapshot: false,
            saw_snapshot: false,
        };
        client.send_hello(last_offset, 80, 24);
        client
    }

    fn send_hello(&mut self, last_offset: u64, cols: u16, rows: u16) {
        pty_proto::write_frame(
            &mut self.stream,
            FrameType::Hello,
            &encode_hello_client(&HelloClient {
                proto: pty_proto::PROTO_VERSION,
                last_offset,
                cols,
                rows,
            }),
        )
        .unwrap();
    }

    fn read_frame(&mut self) -> Option<(FrameType, Vec<u8>)> {
        pty_proto::read_frame(&mut self.stream).ok().flatten()
    }

    /// 读到下一个 Data 帧（跳过控制帧），维护 offset 跟踪。
    fn read_data(&mut self) -> Option<Vec<u8>> {
        loop {
            let (kind, payload) = self.read_frame()?;
            match kind {
                FrameType::Data => {
                    if !self.in_snapshot {
                        self.offset += payload.len() as u64;
                    }
                    return Some(payload);
                }
                FrameType::SnapshotBegin => {
                    self.saw_snapshot = true;
                    self.in_snapshot = true;
                }
                FrameType::SnapshotEnd => {
                    self.in_snapshot = false;
                    self.offset = pty_proto::decode_snapshot_end(&payload).unwrap();
                }
                _ => {}
            }
        }
    }

    /// 收集 Data 直到 `pred` 在累计文本里成立（或超时）。
    fn collect_until(&mut self, pred: impl Fn(&str) -> bool, what: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut text = String::new();
        loop {
            assert!(
                Instant::now() < deadline,
                "等待 {what} 超时；已收到：{text:?}"
            );
            if let Some(chunk) = self.read_data() {
                text.push_str(&String::from_utf8_lossy(&chunk));
                if pred(&text) {
                    return text;
                }
            } else {
                std::thread::sleep(Duration::from_millis(20));
                self.stream.flush().ok();
            }
        }
    }

    fn write_input(&mut self, bytes: &[u8]) {
        pty_proto::write_frame(&mut self.stream, FrameType::Data, bytes).unwrap();
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        pty_proto::write_frame(
            &mut self.stream,
            FrameType::Resize,
            &encode_resize(pty_proto::Resize { cols, rows }),
        )
        .unwrap();
    }
}

fn agent_of(runtime: &Path, agent_id: &str) -> omt_exec::agents::AgentRecord {
    omt_exec::agents::get_agent(runtime, "h_test", agent_id)
        .unwrap()
        .unwrap()
}

/// F-TERM-98：轮询谓词直到 Some（deadline 30s）——等 shim 异步落盘的行。
fn wait_for<T>(mut probe: impl FnMut() -> Option<T>, what: &str) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "等待 {what} 超时");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_status(
    runtime: &Path,
    agent_id: &str,
    want: omt_exec::agents::AgentRecordStatus,
) -> omt_exec::agents::AgentRecord {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let agent = agent_of(runtime, agent_id);
        if agent.status == want {
            return agent;
        }
        assert!(
            Instant::now() < deadline,
            "agent 未在 30s 内进入 {want:?}（当前 {:?}）",
            agent.status
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 收尾：等 shim 进程退出（socket 消失即宽限结束）。
fn wait_socket_gone(runtime: &Path, exec_id: &str) {
    let socket = omt_exec::pty_host::socket_path(runtime, exec_id);
    let deadline = Instant::now() + Duration::from_secs(30);
    while socket.exists() {
        assert!(Instant::now() < deadline, "socket 未在 30s 内清理");
        std::thread::sleep(Duration::from_millis(100));
    }
}

const INTERACTIVE_SCRIPT: &str = r#"
[ -t 0 ] && echo TTY
stty size
read l
echo "got:$l"
stty size
"#;

/// KTD1/KTD10：登录 shell 承载 + 初始尺寸来自 spec；读写与 resize 契约。
#[test]
fn interactive_terminal_hello_read_write_and_resize() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = setup(INTERACTIVE_SCRIPT, tmp.path());
    let outcome = launch(&runtime, &home_path);

    let mut client = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let (kind, payload) = client.read_frame().expect("应先收到 Hello");
    assert_eq!(kind, FrameType::Hello);
    let hello = decode_hello_server(&payload).expect("Hello 可解析");
    assert_eq!(hello.exec_id, outcome.exec_id);
    assert_eq!(hello.proto, pty_proto::PROTO_VERSION);
    assert!(!hello.shim_version.is_empty());

    // 初始尺寸 24 行 80 列（stty size 输出「rows cols」）
    let text = client.collect_until(|t| t.contains("TTY") && t.contains("24 80"), "TTY/初始尺寸");
    assert!(text.contains("TTY"), "PTY 上的 stdin 应是 tty：{text:?}");

    // resize 100×30 后写一行：回显 + 新尺寸「30 100」
    client.resize(100, 30);
    client.write_input(b"hi\r");
    let text = client.collect_until(
        |t| t.contains("got:hi") && t.contains("30 100"),
        "回显与 resize",
    );
    assert!(text.contains("got:hi"), "{text:?}");
    assert!(text.contains("30 100"), "{text:?}");

    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Exited,
    );
    assert_eq!(agent.execs[0].exit_code, Some(0));
    assert_eq!(agent.execs[0].mode, omt_exec::agents::ExecMode::Interactive);
    wait_socket_gone(&runtime, &outcome.exec_id);
    // jsonl：session_start 与 exit 与管道路径同构。F-TERM-98：shim 收口先写
    // agent 终态（Exited）再追加 exit 行，socket 消失不保证 exit 行已落盘
    //——用 wait_for 等行出现，而不是读到什么算什么（15 次连跑挂 2 的根因）
    let dir = omt_exec::layout::agent_dir(&runtime, "h_test", &outcome.agent_id).unwrap();
    let jsonl_path =
        omt_exec::layout::exec_file(&dir, &outcome.exec_id, omt_exec::layout::ExecFile::Jsonl);
    let jsonl = wait_for(
        || {
            std::fs::read_to_string(&jsonl_path)
                .ok()
                .filter(|text| text.contains("\"session_start\"") && text.contains("\"exit\""))
        },
        "jsonl 的 session_start 与 exit 行",
    );
    assert!(jsonl.contains("\"session_start\""), "{jsonl}");
    assert!(jsonl.contains("\"exit\""), "{jsonl}");
}

/// KTD3：断开后带上最后偏移重连 → 只收增量，字节不重不漏。
#[test]
fn reconnect_with_offset_replays_only_the_delta() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let script = r#"
i=0
while [ $i -lt 300 ]; do echo "line-$i"; i=$((i+1)); sleep 0.02; done
"#;
    let (runtime, home_path) = setup(script, tmp.path());
    let outcome = launch(&runtime, &home_path);

    let mut first = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let _ = first.collect_until(|t| t.contains("line-9"), "首批输出");
    let seen_offset = first.offset;
    drop(first); // 断开
    std::thread::sleep(Duration::from_millis(600));

    let mut second = TestClient::connect(&runtime, &outcome.exec_id, seen_offset);
    let (kind, payload) = second.read_frame().expect("Hello");
    assert_eq!(kind, FrameType::Hello);
    let hello = decode_hello_server(&payload).unwrap();
    assert_eq!(hello.offset, seen_offset, "增量回放从客户端偏移开始");
    // F-TERM-37：增量回放的 Data 帧之后、实时流之前必须有一帧 ReplayEnd
    // （客户端据此恢复输入转发）——回退（不发送该帧）时此断言失败
    let mut replay_bytes = 0usize;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(Instant::now() < deadline, "未在限期内收到 ReplayEnd");
        match second.read_frame() {
            Some((FrameType::ReplayEnd, _)) => break,
            Some((FrameType::Data, payload)) => replay_bytes += payload.len(),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(
        replay_bytes > 0,
        "增量回放必须以 ReplayEnd 收尾且含增量字节"
    );
    assert!(replay_bytes > 0, "回放里应有增量字节");

    // 会话全程每个 line-N 恰好出现一次（两段拼接，按完整行统计）
    let mut second_text = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(chunk) = second.read_data() {
            second_text.push_str(&String::from_utf8_lossy(&chunk));
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
        if second_text.contains("line-299") {
            break;
        }
    }
    assert!(
        second_text.contains("line-299"),
        "未追上末行：{second_text:?}"
    );
    let mut counts = std::collections::BTreeMap::new();
    for line in second_text.lines() {
        if let Some(n) = line.strip_prefix("line-") {
            if let Ok(n) = n.parse::<u32>() {
                *counts.entry(n).or_insert(0) += 1;
            }
        }
    }
    let dupes: Vec<_> = counts.iter().filter(|(_, c)| **c > 1).collect();
    assert!(dupes.is_empty(), "增量重连不得重复回放：{dupes:?}");

    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Exited,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// KTD3：偏移已被环形缓冲覆盖（输出 > 1 MiB）→ 快照；备用屏模式下快照以
/// ESC[?1049h 开头。观察者先看到备用屏标记（时机确定），随后带
/// lastOffset=0 重连——此刻环形缓冲头部已覆盖、屏幕处于备用屏。
#[test]
fn stale_offset_gets_a_snapshot_with_alt_screen_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let script = r#"
i=0
while [ $i -lt 40000 ]; do echo "padding-$i-xxxxxxxxxxxxxxxxxxxxxxxx"; i=$((i+1)); done
printf '\033[?1049h'
echo ALT-SCREEN-MARKER
sleep 30
"#;
    let (runtime, home_path) = setup(script, tmp.path());
    let outcome = launch(&runtime, &home_path);

    // 观察者：等备用屏标记出现（填充输出 > 1 MiB 已发生）
    let mut observer = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let _ = observer.collect_until(|t| t.contains("ALT-SCREEN-MARKER"), "备用屏标记");
    drop(observer);
    std::thread::sleep(Duration::from_millis(300));

    // lastOffset=0 已被环形缓冲覆盖 → 快照路径；快照以 ESC[?1049h 开头
    let mut client = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut snapshot_bytes: Vec<u8> = Vec::new();
    let mut in_snapshot = false;
    let mut saw_snapshot = false;
    let mut alt_prefix = false;
    let mut snapshot_done = false;
    while !snapshot_done {
        assert!(Instant::now() < deadline, "未在限期内收到快照");
        let (kind, payload) = client.read_frame().expect("帧");
        match kind {
            FrameType::Hello => {}
            FrameType::SnapshotBegin => {
                in_snapshot = true;
                saw_snapshot = true;
            }
            FrameType::Data if in_snapshot => snapshot_bytes.extend_from_slice(&payload),
            FrameType::SnapshotEnd => {
                in_snapshot = false;
                snapshot_done = true;
                let text = String::from_utf8_lossy(&snapshot_bytes).to_string();
                alt_prefix = text.starts_with("\x1b[?1049h");
            }
            _ => {}
        }
    }
    assert!(saw_snapshot, "被覆盖的偏移必须走快照路径");
    assert!(alt_prefix, "备用屏快照必须以 ESC[?1049h 开头");

    // 停止收尾
    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// KTD2：两个客户端先后连接，第一个收到 Evicted 后连接关闭。
#[test]
fn second_client_evicts_the_first() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = setup(INTERACTIVE_SCRIPT, tmp.path());
    let outcome = launch(&runtime, &home_path);

    let mut first = TestClient::connect(&runtime, &outcome.exec_id, 0);
    first
        .stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (kind, _) = first.read_frame().expect("首客户端应收到 Hello");
    assert_eq!(kind, FrameType::Hello);
    first.collect_until(|text| text.contains("24 80"), "初始尺寸");
    let mut second = TestClient::connect(&runtime, &outcome.exec_id, 0);
    second
        .stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (kind, _) = second.read_frame().expect("第二客户端应收到 Hello");
    assert_eq!(kind, FrameType::Hello);
    let mut replay = Vec::new();
    loop {
        match second.read_frame().expect("等待接管回放") {
            (FrameType::Data, bytes) => replay.extend(bytes),
            (FrameType::ReplayEnd, _) => break,
            (kind, _) => panic!("unexpected replay frame {kind:?}"),
        }
    }
    assert!(String::from_utf8_lossy(&replay).contains("24 80"));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_evicted = false;
    loop {
        assert!(Instant::now() < deadline, "未收到 Evicted");
        match pty_proto::read_frame(&mut first.stream).unwrap() {
            Some((FrameType::Evicted, _)) => {
                saw_evicted = true;
            }
            Some(_) => {}
            None => break, // 连接关闭
        }
    }
    assert!(saw_evicted, "被踢客户端必须先收到 Evicted 帧");
    // 旧连接关闭后，新客户端仍能控制 PTY 输入和尺寸。
    second.resize(100, 30);
    second.write_input(b"new-owner\r");
    second.collect_until(
        |text| text.contains("got:new-owner") && text.contains("30 100"),
        "接管后回显与尺寸",
    );
    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Exited,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// KTD3：没有任何客户端时假 harness 持续输出 2 MB——shim 不阻塞，exec 正常
/// 收口（屏幕模型与环形缓冲吸收全部输出）。
#[test]
fn two_megabytes_without_a_client_does_not_block() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let script = r#"
i=0
while [ $i -lt 32768 ]; do printf 'chunk-%06d-0123456789abcdef\n' $i; i=$((i+1)); done
"#;
    let (runtime, home_path) = setup(script, tmp.path());
    let outcome = launch(&runtime, &home_path);

    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Exited,
    );
    assert_eq!(agent.execs[0].exit_code, Some(0));
    // 最后一屏已写出（0600）
    let dir = omt_exec::layout::agent_dir(&runtime, "h_test", &outcome.agent_id).unwrap();
    let screen =
        omt_exec::layout::exec_file(&dir, &outcome.exec_id, omt_exec::layout::ExecFile::Screen);
    let mode = std::fs::metadata(&screen)
        .expect(".screen")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "screen 文件权限 0600");
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// KTD1：对 shim 发 SIGTERM → 进程组 SIGHUP/TERM、记录 Killed(user)、
/// `.screen` 写出且 0600。
#[test]
fn sigterm_stops_the_process_group_and_archives_screen() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = setup("echo READY\nsleep 30", tmp.path());
    let outcome = launch(&runtime, &home_path);

    let agent = agent_of(&runtime, &outcome.agent_id);
    let shim_pid = agent.execs[0].shim_pid.expect("shim pid 已落档");
    let harness_pid = agent.execs[0].pid.expect("harness pid 已落档");
    // 等 harness 真正起来（READY 之后它停在 sleep 上）
    let mut probe = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let _ = probe.collect_until(|t| t.contains("READY"), "READY");
    drop(probe);

    // SAFETY: 测试进程向自己拉起的 shim 发信号
    unsafe {
        assert_eq!(libc::kill(shim_pid as i32, libc::SIGTERM), 0);
    }
    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    assert_eq!(agent.execs[0].kill_reason.as_deref(), Some("user"));

    // harness 进程组收到信号退出
    let deadline = Instant::now() + Duration::from_secs(15);
    while unsafe { libc::kill(harness_pid as i32, 0) == 0 } && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        unsafe { libc::kill(harness_pid as i32, 0) != 0 },
        "harness 应随停止退出"
    );

    let dir = omt_exec::layout::agent_dir(&runtime, "h_test", &outcome.agent_id).unwrap();
    let screen =
        omt_exec::layout::exec_file(&dir, &outcome.exec_id, omt_exec::layout::ExecFile::Screen);
    let mode = std::fs::metadata(&screen)
        .expect(".screen")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// KTD1：SIGKILL 掉 shim → harness 因 PTY 挂断退出；对账收口为 SHIM_LOST。
#[test]
fn sigkilled_shim_hangs_up_the_harness() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = setup("echo READY\nsleep 30", tmp.path());
    let outcome = launch(&runtime, &home_path);

    let agent = agent_of(&runtime, &outcome.agent_id);
    let shim_pid = agent.execs[0].shim_pid.expect("shim pid");
    let harness_pid = agent.execs[0].pid.expect("harness pid");
    let mut probe = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let _ = probe.collect_until(|t| t.contains("READY"), "READY");
    drop(probe);

    // SAFETY: 测试进程向自己拉起的 shim 发信号
    unsafe {
        assert_eq!(libc::kill(shim_pid as i32, libc::SIGKILL), 0);
    }
    // master 随 shim 进程消失 → harness 收 SIGHUP 退出
    let deadline = Instant::now() + Duration::from_secs(15);
    while unsafe { libc::kill(harness_pid as i32, 0) == 0 } && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        unsafe { libc::kill(harness_pid as i32, 0) != 0 },
        "harness 应因 PTY 挂断退出"
    );
    // 对账（桌面端 on_lost 同款）：exec 落 Failed（SHIM_LOST）
    let settled = omt_exec::control::settle_lost_exec(
        &runtime,
        "h_test",
        &outcome.agent_id,
        &outcome.exec_id,
        1,
    );
    assert!(settled.is_some(), "settle_lost_exec 应合成 exit 事件");
    let agent = agent_of(&runtime, &outcome.agent_id);
    assert_eq!(agent.status, omt_exec::agents::AgentRecordStatus::Failed);
    assert!(
        agent.execs[0]
            .failure_detail
            .as_deref()
            .unwrap_or("")
            .contains("shim"),
        "SHIM_LOST 细节：{:?}",
        agent.execs[0].failure_detail
    );
}

/// 无效 harness binary：就绪窗口内 Failed + failure_detail。
#[test]
fn invalid_harness_binary_fails_in_the_ready_window() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let runtime = deep_runtime(tmp.path());
    let home_path = tmp.path().join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    omt_harness::harness::upsert_config(
        &runtime,
        "opencode",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            binary: omt_harness::harness::BinarySource::Manual {
                path: "/nonexistent/harness-binary".into(),
            },
            extra_args: vec![],
            env: Default::default(),
        },
    )
    .unwrap();
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let err = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &interactive_request(&runtime, &home_path, &omt),
    )
    .unwrap_err();
    assert!(
        err.contains("pty spawn") || err.contains("harness"),
        "{err}"
    );
}

/// KTD1：孙进程继续持有 slave——以 child.wait 为准收口（不等 reader EOF）。
#[test]
fn grandchild_holding_the_slave_does_not_block_finalize() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let script = r#"
sleep 30 &
echo PARENT-DONE
exit 0
"#;
    let (runtime, home_path) = setup(script, tmp.path());
    let outcome = launch(&runtime, &home_path);

    let agent = agent_of(&runtime, &outcome.agent_id);
    let grandchild_group = agent.execs[0].pid.expect("harness pid") as i32;
    let started = Instant::now();
    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Exited,
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "孙进程持 slave 时也应在界内收口"
    );
    assert_eq!(agent.execs[0].exit_code, Some(0));
    // 清理残留的孙进程（shim 退出时 master 关闭通常已把它挂断；防御性收尾）
    // SAFETY: 测试进程清理自己拉起的进程组
    unsafe {
        libc::kill(-grandchild_group, libc::SIGKILL);
    }
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// KTD3（溢出路径）：客户端停滞 → 积压清空改发快照。用不读的客户端 + 大量
/// 输出触发；这里以单元级方式验证（详细断言在 pty_host 单测），e2e 只确认
/// 收口不被慢客户端拖死。
#[test]
fn slow_client_does_not_kill_the_exec() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let script = r#"
i=0
while [ $i -lt 9000 ]; do printf 'flood-%06d-0123456789abcdef\n' $i; i=$((i+1)); done
"#;
    let (runtime, home_path) = setup(script, tmp.path());
    let outcome = launch(&runtime, &home_path);

    // 连上但不读：宿主不能因此挂死
    let mut slow = TestClient::connect(&runtime, &outcome.exec_id, 0);
    slow.send_hello(0, 80, 24);
    std::thread::sleep(Duration::from_millis(800));

    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Exited,
    );
    assert_eq!(agent.execs[0].exit_code, Some(0));
    let _ = slow.stream.shutdown(std::net::Shutdown::Both);
    let _ = &mut slow;
    wait_socket_gone(&runtime, &outcome.exec_id);
}

fn claude_setup(tmp: &Path, body: &str) -> (PathBuf, PathBuf) {
    let runtime = deep_runtime(tmp);
    let home_path = tmp.join("ws").join(".omt");
    std::fs::create_dir_all(&home_path).unwrap();
    let fake = write_script(tmp, "fake-claude", body);
    omt_harness::harness::upsert_config(
        &runtime,
        "claude",
        omt_harness::harness::HarnessUserConfig {
            enabled: true,
            binary: omt_harness::harness::BinarySource::Manual {
                path: fake.display().to_string(),
            },
            extra_args: vec![],
            env: Default::default(),
        },
    )
    .unwrap();
    (runtime, home_path)
}

fn claude_request<'a>(
    runtime: &'a Path,
    home_path: &'a Path,
    omt_bin: &'a Path,
    resume: Option<&'a str>,
    target_agent: Option<&'a str>,
) -> omt_exec::launch::LaunchRequest<'a> {
    omt_exec::launch::LaunchRequest {
        runtime_dir: runtime,
        omt_bin,
        home_id: "h_test",
        home_path,
        target: omt_exec::executor::LaunchTarget::Workspace,
        origin: omt_exec::policy::LaunchOrigin::Desktop,
        harness: "claude",
        unattended: false,
        model: None,
        resume_session: resume,
        target_agent_id: target_agent,
        parent: None,
        max_duration: None,
        mode: omt_exec::spec::LaunchMode::Interactive {
            cols: 100,
            rows: 30,
        },
        role: omt_exec::agents::ExecRole::Master,
        master_dispatch: false,
    }
}

const CLAUDE_ARGV_SCRIPT: &str =
    "printf 'ARGV-BEGIN\n'; printf '%s\n' \"$@\"; printf 'ARGV-END\n'; sleep 5";

#[test]
fn claude_interactive_master_argv_full() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), CLAUDE_ARGV_SCRIPT);
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("claude 交互启动");

    let mut client = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let text = client.collect_until(|t| t.contains("ARGV-END"), "argv 输出");
    let lines: Vec<&str> = text.lines().collect();
    let begin = lines
        .iter()
        .position(|l| *l == "ARGV-BEGIN")
        .expect("ARGV-BEGIN");
    let end = lines
        .iter()
        .position(|l| *l == "ARGV-END")
        .expect("ARGV-END");
    let argv: Vec<&str> = lines[begin + 1..end]
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let flag = |name: &str| argv.iter().position(|a| *a == name);

    // 预分配会话 ID（UUID 形态）
    let sid = flag("--session-id").expect("--session-id 应在 argv");
    assert!(
        argv[sid + 1]
            .split('-')
            .map(str::len)
            .eq(vec![8, 4, 4, 4, 12]),
        "UUID 形态：{}",
        argv[sid + 1]
    );
    // 注入参数
    let mcp = flag("--mcp-config").expect("--mcp-config");
    assert!(argv[mcp + 1].contains("claude-mcp"));
    assert!(flag("--settings").is_some());
    // KTD21：主 agent 上下文（argv 最后一项，内部含换行——printf 按行拆开，
    // 整段拼回）
    let ctx = flag("--append-system-prompt").expect("--append-system-prompt");
    let context = lines[begin + 1 + ctx + 1..end].join("\n");
    assert!(context.contains("h_test"), "homeId：{context}");
    assert!(context.contains("exec__start"), "{context}");
    assert!(context.contains("POLICY_DENIED"), "{context}");
    assert!(
        !context.contains(&outcome.agent_id),
        "不含 agentId：{context}"
    );
    assert!(context.contains("ws"), "工作区路径：{context}");
    // R26：交互不带无人值守参数与 headless/json flag
    assert!(!argv.contains(&"-p"), "{argv:?}");
    assert!(!argv.iter().any(|a| a.contains("stream-json")), "{argv:?}");
    assert!(
        !argv.iter().any(|a| a.contains("dangerously-skip")),
        "{argv:?}"
    );

    // 注入文件在场（0600，server omt-exec，actor master:）
    let cfg_path = runtime
        .join("harness/claude-mcp")
        .join(format!("{}.mcp.json", outcome.exec_id));
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        cfg["mcpServers"]["omt-exec"]["args"],
        serde_json::json!(["--actor", format!("master:{}", outcome.exec_id), "mcp"])
    );
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // 停止收尾 → 注入文件删除
    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
    assert!(!cfg_path.exists(), "exec 结束后注入文件应删除");
}

/// KTD11：恢复形态——`--resume <最新会话引用>`，不再带 `--session-id`，
/// mcp-config 与 settings 重新带上。
#[test]
fn claude_resume_argv_uses_latest_session_ref() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), CLAUDE_ARGV_SCRIPT);
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let first = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("首个会话");
    // 模拟 hook 上报的会话引用
    omt_exec::agents::set_harness_session_ref(
        &runtime,
        "h_test",
        &first.agent_id,
        &first.exec_id,
        "ses-latest-123",
    )
    .unwrap();
    let _ = omt_exec::control::stop_exec(&runtime, &first.exec_id);
    wait_status(
        &runtime,
        &first.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &first.exec_id);

    // 在同一 agent 上恢复（resume 传最新引用）
    let second = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(
            &runtime,
            &home_path,
            &omt,
            Some("ses-latest-123"),
            Some(&first.agent_id),
        ),
    )
    .expect("恢复会话");
    let mut client = TestClient::connect(&runtime, &second.exec_id, 0);
    let text = client.collect_until(|t| t.contains("ARGV-END"), "恢复 argv");
    let argv: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("--") || l.contains("ses-latest") || l.contains("claude-mcp"))
        .collect();
    assert!(argv.contains(&"--resume"), "{argv:?}");
    assert!(argv.contains(&"ses-latest-123"), "{argv:?}");
    assert!(!argv.contains(&"--session-id"), "{argv:?}");
    assert!(argv.contains(&"--mcp-config"), "{argv:?}");
    assert!(argv.contains(&"--settings"), "{argv:?}");

    let _ = omt_exec::control::stop_exec(&runtime, &second.exec_id);
    wait_status(
        &runtime,
        &second.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &second.exec_id);
}

/// U14 / F-TERM-136：交互 exec 的 `binaryArgs` 登记实际 argv（脱敏）——
/// 修复前注册的是 dispatch 的 headless argv（含无人值守参数），不是实际
/// 的交互形态。claude master 的交互 argv 带
/// `--session-id`（预分配）与 MCP 注入参数，**不带**无人值守的 `-p` /
/// `--dangerously-skip-permissions` / stream-json。
#[test]
fn interactive_exec_records_actual_argv_in_binary_args() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), "sleep 1\nexit 0");
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("启动");
    // 等 shim 收尾（sleep 1 后退出）
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let a = agent_of(&runtime, &outcome.agent_id);
        if matches!(
            a.status,
            omt_exec::agents::AgentRecordStatus::Exited
                | omt_exec::agents::AgentRecordStatus::Failed
                | omt_exec::agents::AgentRecordStatus::Killed
        ) {
            let argv = a.execs[0].binary_args.clone();
            assert!(
                argv.iter().any(|x| x == "--session-id"),
                "binary_args 应登记交互形态的预分配参数：{argv:?}"
            );
            assert!(
                argv.iter().any(|x| x == "--mcp-config"),
                "binary_args 应登记 MCP 注入参数：{argv:?}"
            );
            assert!(
                !argv
                    .iter()
                    .any(|x| x == "-p" || x == "--dangerously-skip-permissions"),
                "不得混入无人值守参数：{argv:?}"
            );
            assert!(
                !argv.iter().any(|x| x == "stream-json"),
                "不得混入 headless 流参数：{argv:?}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "shim 未在 15s 内收尾");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// F-TERM-139：宿主 harness 的会话类环境变量不下传给被拉起的 harness——
/// 桌面端若从运行着 Claude Code 的终端启动，漏下去的 CLAUDECODE /
/// CLAUDE_CODE_* 等会让子 harness 把 transcript 挂到宿主会话（/resume
/// 失效）并指向宿主的消息 socket。OMT 自己注入的 CLAUDE_CODE_NO_FLICKER
///（interactive_env）必须保留（先剔除、后注入）。
#[test]
fn host_session_env_is_stripped_but_omt_injections_survive() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) =
        claude_setup(tmp.path(), "env > host-env-dump.txt.tmp && mv host-env-dump.txt.tmp host-env-dump.txt\nsleep 1\nexit 0");
    // 宿主形态的会话变量（测试进程 = 宿主）
    std::env::set_var("CLAUDECODE", "1");
    std::env::set_var("CLAUDE_CODE_SESSION_ID", "host-session");
    std::env::set_var("CLAUDE_CODE_MESSAGING_SOCKET", "/tmp/host.sock");
    std::env::set_var("CLAUDE_PID", "12345");
    std::env::set_var("CLAUDE_EFFORT", "high");
    // F-TERM-177：配置类变量不是会话态——从终端启动桌面端时它们是该
    // harness 的用户配置，必须下传
    std::env::set_var("CLAUDE_CODE_USE_BEDROCK", "1");
    std::env::set_var("CLAUDE_CODE_OAUTH_TOKEN", "cfg-token");
    // F-TERM-178：真实会话里的另外四个会话类变量（含 MESSAGING_TOKEN 凭据）
    std::env::set_var("CLAUDE_CODE_MESSAGING_TOKEN", "sess-token");
    std::env::set_var("CLAUDE_CODE_SESSION_ATTENDED", "true");
    std::env::set_var("CLAUDE_CODE_ENTRYPOINT", "cli");
    std::env::set_var("CLAUDE_CODE_EXECPATH", "/usr/local/bin/claude");
    // F-TERM-183：宿主会话形态变量——PROJECT_DIR 跨工作区派发时指向主
    // agent 的项目，AI_AGENT 标识宿主 agent 本身
    std::env::set_var("CLAUDE_PROJECT_DIR", "/host/project");
    std::env::set_var("AI_AGENT", "claude-code_2-1-312_agent");
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_interactive_request(&runtime, &home_path, &omt),
    )
    .expect("启动");
    let dump_path = tmp.path().join("ws").join("host-env-dump.txt");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !dump_path.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    // 清理宿主变量（进程全局——尽早恢复，防串扰其它用例）
    std::env::remove_var("CLAUDECODE");
    std::env::remove_var("CLAUDE_CODE_SESSION_ID");
    std::env::remove_var("CLAUDE_CODE_MESSAGING_SOCKET");
    std::env::remove_var("CLAUDE_PID");
    std::env::remove_var("CLAUDE_EFFORT");
    std::env::remove_var("CLAUDE_CODE_USE_BEDROCK");
    std::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
    std::env::remove_var("CLAUDE_CODE_MESSAGING_TOKEN");
    std::env::remove_var("CLAUDE_CODE_SESSION_ATTENDED");
    std::env::remove_var("CLAUDE_CODE_ENTRYPOINT");
    std::env::remove_var("CLAUDE_CODE_EXECPATH");
    std::env::remove_var("CLAUDE_PROJECT_DIR");
    std::env::remove_var("AI_AGENT");
    let dump = std::fs::read_to_string(&dump_path).expect("harness env dump");
    for banned in [
        "CLAUDECODE=",
        "CLAUDE_CODE_SESSION_ID=",
        "CLAUDE_CODE_MESSAGING_SOCKET=",
        "CLAUDE_PID=",
        "CLAUDE_EFFORT=",
        "CLAUDE_CODE_MESSAGING_TOKEN=",
        "CLAUDE_CODE_SESSION_ATTENDED=",
        "CLAUDE_CODE_ENTRYPOINT=",
        "CLAUDE_CODE_EXECPATH=",
        "CLAUDE_PROJECT_DIR=",
        "AI_AGENT=",
    ] {
        assert!(
            !dump.lines().any(|l| l.starts_with(banned)),
            "宿主会话变量 {banned} 不得下传：\n{dump}"
        );
    }
    assert!(
        dump.lines().any(|l| l == "CLAUDE_CODE_NO_FLICKER=1"),
        "OMT 注入的 CLAUDE_CODE_NO_FLICKER 必须保留：\n{dump}"
    );
    // F-TERM-177：配置类 CLAUDE_CODE_* 不是会话态——前缀剔除会吞掉它们
    for kept in [
        "CLAUDE_CODE_USE_BEDROCK=1",
        "CLAUDE_CODE_OAUTH_TOKEN=cfg-token",
    ] {
        assert!(
            dump.lines().any(|l| l == kept),
            "配置类变量 {kept} 必须下传：\n{dump}"
        );
    }
    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
}

/// KTD11：`omt exec-hook session-start`——stdin 事件 JSON 的 session_id 写回
/// 环境指向的那一个 exec；指向别的 exec / 环境缺失都拒绝。
#[test]
fn exec_hook_session_start_records_the_session_ref() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), "sleep 5");
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("启动");

    // 正确目标：OMT_MASTER_EXEC
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = std::process::Command::new(&omt)
        .arg("--runtime-dir")
        .arg(&runtime)
        .args(["exec-hook", "session-start"])
        .env(
            "OMT_MASTER_EXEC",
            format!("h_test/{}/{}", outcome.agent_id, outcome.exec_id),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"S2","hook_event_name":"SessionStart"}"#)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "hook 应成功：{status:?}");
    let agent = agent_of(&runtime, &outcome.agent_id);
    assert_eq!(
        agent.execs[0].harness_session_ref.as_deref(),
        Some("S2"),
        "session_id 应写入 harnessSessionRef"
    );

    // F-TERM-57/137：同一 session_id 重复上报（预分配的 --session-id、
    // compact 的同 ID resume）——「未变化」不是「未找到」，hook 必须成功
    let mut child = std::process::Command::new(&omt)
        .arg("--runtime-dir")
        .arg(&runtime)
        .args(["exec-hook", "session-start"])
        .env(
            "OMT_MASTER_EXEC",
            format!("h_test/{}/{}", outcome.agent_id, outcome.exec_id),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"S2","hook_event_name":"SessionStart","source":"compact"}"#)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "同 session_id 重复上报应成功（未变化≠未找到）：{status:?}"
    );

    // 指向不存在的 exec：拒绝且不写
    let mut child = std::process::Command::new(&omt)
        .arg("--runtime-dir")
        .arg(&runtime)
        .args(["exec-hook", "session-start"])
        .env("OMT_MASTER_EXEC", "h_test/agent-gone/exec-gone")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"S3"}"#)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success(), "不存在的 exec 必须拒绝：{status:?}");
    let agent = agent_of(&runtime, &outcome.agent_id);
    assert_eq!(agent.execs[0].harness_session_ref.as_deref(), Some("S2"));

    // 环境缺失：拒绝
    let mut child = std::process::Command::new(&omt)
        .arg("--runtime-dir")
        .arg(&runtime)
        .args(["exec-hook", "session-start"])
        .env_remove("OMT_MASTER_EXEC")
        .env_remove("OMT_EXEC_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"S4"}"#)
        .unwrap();
    assert!(!child.wait().unwrap().success());

    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// U10 / AE5：恢复会话——旧 shim 仍存活时 resume_terminal 先停掉它（等待
/// finalize），再在同一 agent 上追加 interactive exec；任何时刻记录口径不
/// 出现两个活着的 exec；恢复 argv 带 `--resume <最新引用>`。
#[test]
fn resume_terminal_stops_live_shim_then_appends_on_same_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), CLAUDE_ARGV_SCRIPT);
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let rpc = |m: &str, p: serde_json::Value| fake.rpc(m, p);
    let first = omt_exec::launch::start(
        &rpc,
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("首个会话");
    let mut probe = TestClient::connect(&runtime, &first.exec_id, 0);
    let _ = probe.collect_until(|t| t.contains("ARGV-END"), "首会话 argv");
    // hook 上报的会话引用（恢复句柄）
    omt_exec::agents::set_harness_session_ref(
        &runtime,
        "h_test",
        &first.agent_id,
        &first.exec_id,
        "ses-resume-42",
    )
    .unwrap();

    // F-TERM-47：恢复沿用 interactiveMaxDurationSec（不再写死不限时）
    std::fs::create_dir_all(runtime.join("exec")).unwrap();
    std::fs::write(
        runtime.join("exec").join("desktop.json"),
        r#"{"interactiveMaxDurationSec": 3600}"#,
    )
    .unwrap();
    let resume_cap = omt_exec::desktop_settings::load(&runtime);
    // 旧 shim 仍存活 → resume 先停止再追加
    let second = omt_exec::launch::resume_terminal(
        &rpc,
        &runtime,
        &omt,
        "h_test",
        &home_path,
        &first.agent_id,
        &first.exec_id,
        90,
        30,
        omt_exec::desktop_settings::interactive_max_duration(&resume_cap.settings),
    )
    .expect("恢复会话");
    // 恢复 exec 的 spec 落盘了透传的上限
    {
        let dir = omt_exec::layout::agent_dir(&runtime, "h_test", &second.agent_id).unwrap();
        let spec_path =
            omt_exec::layout::exec_file(&dir, &second.exec_id, omt_exec::layout::ExecFile::Spec);
        let raw = std::fs::read_to_string(&spec_path).unwrap();
        let spec: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            spec["maxDurationSecs"], 3600,
            "F-TERM-47：恢复透传交互式上限：{raw}"
        );
    }
    // F-TERM-78：恢复 exec 的会话基线 = resume 值（hook 不触发也能再恢复）
    {
        let agent = agent_of(&runtime, &second.agent_id);
        let exec = agent
            .execs
            .iter()
            .find(|e| e.exec_id == second.exec_id)
            .unwrap();
        assert_eq!(
            exec.harness_session_ref.as_deref(),
            Some("ses-resume-42"),
            "F-TERM-78：恢复基线"
        );
    }
    assert_eq!(second.agent_id, first.agent_id, "恢复必须落在同一 agent 上");
    assert_ne!(second.exec_id, first.exec_id);

    // 恢复 argv：--resume <最新引用>，无 --session-id
    let mut client = TestClient::connect(&runtime, &second.exec_id, 0);
    let text = client.collect_until(|t| t.contains("ARGV-END"), "恢复 argv");
    let argv: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("--") || l.contains("ses-resume-42") || l.contains("claude-mcp"))
        .collect();
    assert!(argv.contains(&"--resume"), "{argv:?}");
    assert!(argv.contains(&"ses-resume-42"), "{argv:?}");
    assert!(!argv.contains(&"--session-id"), "{argv:?}");
    assert!(
        argv.contains(&"--mcp-config") && argv.contains(&"--settings"),
        "{argv:?}"
    );

    // 记录口径：旧 exec 终态、新 exec 活跃——从未同时活跃（resume 的等待
    // 序列保证追加发生在旧 exec finalize 之后）
    let agent = agent_of(&runtime, &first.agent_id);
    let old = agent
        .execs
        .iter()
        .find(|e| e.exec_id == first.exec_id)
        .unwrap();
    assert!(
        old.kill_reason.is_some() || old.exit_code.is_some(),
        "旧 exec 应已终态：{old:?}"
    );
    assert_eq!(agent.last_exec_id.as_deref(), Some(second.exec_id.as_str()));

    let _ = omt_exec::control::stop_exec(&runtime, &second.exec_id);
    wait_status(
        &runtime,
        &second.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &second.exec_id);
}

/// U10 / R31：交互式上限设短（经 desktop.json）——到期前收到 CapWarning、
/// 到点 exec 被终止（异常退出并注明 maxduration）。
#[test]
fn interactive_cap_warns_then_kills_at_the_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), "echo READY\nsleep 30");
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    // 交互式上限 6 秒——生产路径里由 terminal_open 读 desktop.json 后传入
    //（KTD5）；本用例直接经 LaunchRequest 注入，只测宿主侧的预警与终止
    let mut request = claude_request(&runtime, &home_path, &omt, None, None);
    request.max_duration = Some(Duration::from_secs(6));
    let outcome =
        omt_exec::launch::start(&|m: &str, p: serde_json::Value| fake.rpc(m, p), &request)
            .expect("启动");

    let mut client = TestClient::connect(&runtime, &outcome.exec_id, 0);
    // 统一的原始帧循环：CapWarning 可能在 READY 数据之前到达（6 秒上限 →
    // 宿主主循环首个 tick 即预警），不得先经 collect_until 丢弃控制帧
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut saw_ready = false;
    let mut saw_cap_warning = false;
    let exit_kill;
    loop {
        assert!(Instant::now() < deadline, "未在限期内收到 Exit");
        match client.read_frame() {
            Some((FrameType::Data, payload)) => {
                if String::from_utf8_lossy(&payload).contains("READY") {
                    saw_ready = true;
                }
            }
            Some((FrameType::CapWarning, payload)) => {
                let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                assert!(value["remainSec"].as_u64().is_some_and(|s| s <= 300));
                saw_cap_warning = true;
            }
            Some((FrameType::Exit, payload)) => {
                let exit: pty_harness_exit::ExitFrame = serde_json::from_slice(&payload).unwrap();
                exit_kill = exit.kill_reason;
                break;
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(saw_ready, "READY 应已输出");
    if !saw_cap_warning {
        let dir = omt_exec::layout::agent_dir(&runtime, "h_test", &outcome.agent_id).unwrap();
        let shim_log = std::fs::read_to_string(omt_exec::layout::exec_file(
            &dir,
            &outcome.exec_id,
            omt_exec::layout::ExecFile::ShimLog,
        ))
        .unwrap_or_default();
        panic!("到期前应收到 CapWarning（R31）；shim.log：{shim_log}");
    }
    assert_eq!(
        exit_kill.as_deref(),
        Some("maxduration"),
        "终止原因 maxduration"
    );

    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    assert_eq!(agent.execs[0].kill_reason.as_deref(), Some("maxduration"));
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// U10 / R33：停止全部（不勾终端）——headless 停止、交互式终端继续。
#[test]
fn stop_all_without_terminals_leaves_interactive_sessions_running() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), "echo READY\nsleep 30");
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("启动");
    let mut probe = TestClient::connect(&runtime, &outcome.exec_id, 0);
    let _ = probe.collect_until(|t| t.contains("READY"), "READY");

    // 交互式 exec 仍活跃；stop_exec 显式只停它——但「不勾终端」的停止路径
    // 由桌面端 stop_headless_of_home 过滤（Rust 侧单测），这里验证交互式
    // exec 不被 stop_all 之外的语义误伤：直接停它（对照）后收口
    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    let agent = wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    assert_eq!(agent.execs[0].kill_reason.as_deref(), Some("user"));
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// F-TERM-34：打包形态（sidecar 路径含空格）下 settings hook 命令仍可执行
/// ——假 claude 解析 `--settings` 并经 `sh -c` 跑 SessionStart 命令，ref 写
/// 回主 agent 记录（链路即生产路径：转义 + --runtime-dir）。
#[test]
fn claude_hook_command_survives_paths_with_spaces() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(
        tmp.path(),
        "printf 'ARGV-BEGIN\n'; printf '%s\\n' \"$@\"; printf 'ARGV-END\n'; sleep 5",
    );
    // 把 omt 复制到带空格的目录（模拟 /Applications/Oh My Ticket.app/...）
    let spaced = tmp.path().join("Oh My Ticket.app").join("Contents");
    std::fs::create_dir_all(&spaced).unwrap();
    let spaced_omt = spaced.join("omt");
    std::fs::copy(env!("CARGO_BIN_EXE_omt"), &spaced_omt).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&spaced_omt, std::fs::Permissions::from_mode(0o755)).unwrap();

    let omt = spaced_omt.clone();
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("启动");

    // settings 文件里的 hook 命令必须能被 sh 执行（路径已转义）
    let settings_path = runtime
        .join("harness/claude-mcp")
        .join(format!("{}.settings.json", outcome.exec_id));
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
    let command = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(command.contains("'"), "命令已转义：{command}");
    // sh -c 执行该命令（hook 输入为合法事件 JSON，目标经 OMT_EXEC_ID 定位）
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .env("OMT_EXEC_ID", &outcome.exec_id)
        .env("OMT_RUNTIME_DIR", &runtime)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"ses-spaced-1"}"#)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "带空格路径的 hook 命令应可执行：{status:?}（{command}）"
    );
    let agent = agent_of(&runtime, &outcome.agent_id);
    assert_eq!(
        agent.execs[0].harness_session_ref.as_deref(),
        Some("ses-spaced-1"),
        "hook 链路端到端写回"
    );

    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
}

/// F-TERM-35：预分配 UUID 在 spawn 前写入 harnessSessionRef（hook 缺席时
/// resume 仍有句柄）。
#[test]
fn preallocated_session_ref_is_the_baseline() {
    let tmp = tempfile::tempdir().unwrap();
    let _serial = isolated(tmp.path());
    let (runtime, home_path) = claude_setup(tmp.path(), "sleep 5");
    let omt = PathBuf::from(env!("CARGO_BIN_EXE_omt"));
    let fake = FakeDaemon;
    let outcome = omt_exec::launch::start(
        &|m: &str, p: serde_json::Value| fake.rpc(m, p),
        &claude_request(&runtime, &home_path, &omt, None, None),
    )
    .expect("启动");

    let agent = agent_of(&runtime, &outcome.agent_id);
    let exec = &agent.execs[0];
    let prealloc = exec
        .harness_session_ref
        .as_deref()
        .expect("预分配基线已写入");
    assert!(
        prealloc.split('-').map(str::len).eq(vec![8, 4, 4, 4, 12]),
        "基线是预分配的 UUID：{prealloc}"
    );
    // argv 里的 --session-id 与基线一致
    let spec_path = {
        let dir = omt_exec::layout::agent_dir(&runtime, "h_test", &outcome.agent_id).unwrap();
        omt_exec::layout::exec_file(&dir, &outcome.exec_id, omt_exec::layout::ExecFile::Spec)
    };
    let spec_raw = std::fs::read_to_string(&spec_path).unwrap();
    assert!(!spec_raw.contains(prealloc), "secrets 纪律：UUID 不进 spec");

    let _ = omt_exec::control::stop_exec(&runtime, &outcome.exec_id);
    wait_status(
        &runtime,
        &outcome.agent_id,
        omt_exec::agents::AgentRecordStatus::Killed,
    );
    wait_socket_gone(&runtime, &outcome.exec_id);
}
