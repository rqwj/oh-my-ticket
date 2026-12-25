//! U1 (R-A): Provider Contract — 内置 harness 类型表 × 机器探测 × 用户配置。
//!
//! daemon 是纯协调面（KD-D1），harness 的探测、配置与启动解析全部在
//! 发起方进程内闭环（tauri command 包装留在桌面端）。本模块是 U2/U3 的地基：
//! - `REGISTRY`/`HarnessDescriptor`：编译期内置类型表与分模式能力；
//! - `HarnessUserConfig`/`BinarySource`：机器本地用户配置（0600 落盘）；
//! - `which_binary`/`probe_version`：探测原语（探测补超时——原实现
//!   `.output()` 直等，挂起的 binary 会永久阻塞）。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// GUI 启动（Finder/Dock）的 PATH 往往只有系统目录（/usr/bin:/bin:…），
/// homebrew/nvm 装的 CLI 会找不到。把常见包管理器前缀补进查找与
/// 子进程环境，避免「终端里能跑、GUI 里找不到」。
pub fn augmented_path() -> String {
    let existing = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    let prefixes = [
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
        format!("{home}/.local/bin"),
        format!("{home}/bin"),
    ];
    let missing: Vec<String> = prefixes
        .into_iter()
        .filter(|p| !existing.split(':').any(|d| d == p.as_str()))
        .collect();
    if missing.is_empty() {
        existing
    } else {
        format!("{}:{existing}", missing.join(":"))
    }
}

/// 在给定 PATH 串上查找可执行文件（探测与测试共用；`which_binary` 用增广 PATH）。
pub fn which_binary_in(path_var: &str, name: &str) -> Option<PathBuf> {
    path_var
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    })
}

fn absolute_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn pi_in_nvm(nvm_dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(nvm_dir.join("versions/node"))
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let mut parts = name.to_str()?.strip_prefix('v')?.splitn(3, '.');
            let version: (u32, u32, u32) = (
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            );
            let pi = entry.path().join("bin/pi");
            is_executable(&pi).then_some((version, pi))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, pi)| pi)
}

fn find_pi() -> Option<PathBuf> {
    let home = absolute_env_path("HOME");
    let nvm_dirs = [
        absolute_env_path("NVM_DIR"),
        absolute_env_path("XDG_CONFIG_HOME").map(|dir| dir.join("nvm")),
        home.as_ref().map(|dir| dir.join(".nvm")),
    ];
    nvm_dirs
        .into_iter()
        .flatten()
        .find_map(|dir| pi_in_nvm(&dir))
        .or_else(|| which_binary_in(&augmented_path(), "pi"))
        .or_else(|| {
            let package_manager_bins = [
                absolute_env_path("NPM_CONFIG_PREFIX").map(|dir| dir.join("bin")),
                absolute_env_path("npm_config_prefix").map(|dir| dir.join("bin")),
                absolute_env_path("PNPM_HOME"),
                absolute_env_path("BUN_INSTALL").map(|dir| dir.join("bin")),
                absolute_env_path("XDG_DATA_HOME").map(|dir| dir.join("pnpm")),
            ];
            let user_bins = [
                ".npm-global/bin",
                "Library/pnpm",
                ".local/share/pnpm",
                ".bun/bin",
                ".nix-profile/bin",
            ];
            package_manager_bins
                .into_iter()
                .flatten()
                .chain(
                    home.iter()
                        .flat_map(|dir| user_bins.map(|bin| dir.join(bin))),
                )
                .map(|dir| dir.join("pi"))
                .find(|pi| is_executable(pi))
        })
}

/// Pi 优先扫描 nvm 的 Node 版本目录，再查找常见的全局安装位置。
pub fn which_binary(name: &str) -> Option<PathBuf> {
    if name == "pi" {
        find_pi()
    } else {
        which_binary_in(&augmented_path(), name)
    }
}

/// npm 安装的 Pi 用 `/usr/bin/env node` 启动，优先使用与它同目录的 Node。
pub fn pi_node_bin_dir(program: &Path) -> Option<&Path> {
    if program.file_name()? != "pi" {
        return None;
    }
    program
        .parent()
        .filter(|dir| dir.is_absolute() && is_executable(&dir.join("node")))
}

/// 给直接启动的 harness 补全 PATH。登录 shell 应在初始化后挂上同目录 Node。
pub fn path_for_program(program: &Path) -> OsString {
    let path = augmented_path();
    pi_node_bin_dir(program)
        .and_then(|dir| {
            std::env::join_paths(
                std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path)),
            )
            .ok()
        })
        .unwrap_or_else(|| path.into())
}

/// `<binary> <probe_args>` 首行输出，带超时（F1：原 `.output()` 会永久挂起）。
/// stdout 首行优先，空则回落 stderr 首行（F-U1-7：有的 CLI 把版本号打到
/// stderr）。超时后 kill 子进程；探针是 best-effort，失败只表现为无版本号。
pub fn probe_version(binary: &Path, args: &[&str], timeout_secs: u64) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(binary)
        .args(args)
        .stdout(Stdio::piped())
        // F-U1-7：stderr 也读——有的 CLI 把版本号打到 stderr
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .env("PATH", path_for_program(binary))
        .spawn()
        .ok()?;
    // 两路各起一个读线程（先于等待退出——F-BENCH-21：退出后才读会在大输出时卡死）
    let read_all = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = pipe.read_to_string(&mut buf);
            buf
        })
    };
    let out_reader = read_all(Box::new(child.stdout.take()?));
    let err_reader = read_all(Box::new(child.stderr.take()?));
    let first_line = |text: String| {
        text.lines()
            .next()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
    };
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let line = loop {
        match child.try_wait() {
            // 进程已退出：两路管道落 EOF，读线程随即结束。stdout 首行优先，
            // 为空时回落 stderr 首行（F-U1-7）
            Ok(Some(_)) => {
                let out = out_reader.join().ok().and_then(first_line);
                break out.or_else(|| err_reader.join().ok().and_then(first_line));
            }
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    };
    // 超时路径先 kill 再返回——读线程随管道 EOF 收尾，不悬挂。
    let _ = child.kill();
    let _ = child.wait();
    line
}

/// 超时捕获完整 stdout（probe_version 的全量变体——模型列表要整份输出）。
pub fn capture_with_timeout(binary: &Path, args: &[&str], timeout_secs: u64) -> Option<String> {
    capture_with_timeout_env(binary, args, timeout_secs, &BTreeMap::new())
}

fn capture_with_timeout_env(
    binary: &Path,
    args: &[&str],
    timeout_secs: u64,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(binary)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .envs(env)
        .env("PATH", path_for_program(binary))
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = pipe.read_to_string(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let output = loop {
        match child.try_wait() {
            Ok(Some(status)) => break reader.join().ok().filter(|_| status.success()),
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    output.map(|text| text.trim().to_string())
}

// ---------------------------------------------------------------------------
// 静态类型表（计划 §3.1）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct HarnessDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    /// PATH 探测名
    pub binary_name: &'static str,
    /// 版本探针参数
    pub probe_args: &'static [&'static str],
    /// 无人值守放行 flag（U6 权限知情确认勾选后追加；omp `--approval-mode
    /// write` 无 TTY 实测结论回填前按官方文档记 `--yolo`，显式传避免默认漂移）
    pub unattended_flag: &'static [&'static str],
    /// prompt 传递渠道（F-ACC-6：opencode 对位置参数 lstat 判文件附件，
    /// 多行长 prompt 被当路径 ENAMETOOLONG 启动即炸——改走文件附着）
    pub prompt_channel: PromptChannel,
    /// 子命令前缀（F-ACC-7：`--auto`/`-f` 均为 `opencode run` 的子命令
    /// flag，缺 `run` 时根命令不识别 → 打印帮助退出 1）。omp 无子命令。
    pub argv_prefix: &'static [&'static str],
    /// 交互（TUI）模式的子命令前缀（§89 F-TERM-116）：headless 的 `run`
    /// 是一次性执行，TUI 要回到根命令。目前只有 opencode 不同于 argv_prefix
    ///（其余为空）。U15 的 spike 会复核各家的 TUI 续接参数。
    pub interactive_argv_prefix: &'static [&'static str],
    /// 无头/一次性模式 flag（F-ACC-12：omp 不加 `-p` 会起 TUI，向无终端
    /// 的管道发能力查询序列后挂起）。opencode 的 `run` 子命令本身即一次性。
    pub headless_flags: &'static [&'static str],
    /// 「终端登录」按钮在 Terminal 里运行的交互命令（订阅/OAuth 认证
    /// 无法在无头进程内完成）。omp 裸跑进 TUI /login；opencode 走
    /// `auth login` 子命令。
    pub login_args: &'static [&'static str],
    /// 指定模型的 flag（值接一个 model id；当前各家同为 `--model`）。
    pub model_args: &'static [&'static str],
    /// 模型列表命令参数（F-PI-2：opencode/omp 是 `models` 子命令，pi 是
    /// `--list-models` flag——`pi models` 会被当消息起 TUI 超时失败）。
    pub model_list_args: &'static [&'static str],
    /// 结构化输出 flag（U12：开 JSON 事件流；空 = raw 透传，未知 harness
    /// 永远 raw）。实测：opencode `--format json`、pi/omp `--mode json`。
    pub json_args: &'static [&'static str],
    /// 续跑 flag（U11，值接一个 session id；空 = 该 harness 不支持续跑，
    /// UI 隐藏「继续会话」）。实测：opencode `-s`、pi `--session`、omp `--resume`。
    pub resume_args: &'static [&'static str],
    /// MCP 工具调用方式提示（F-PROMPT：Agent 26 分析——模型曾花 6 轮探索
    /// pi 里怎么调 omt 工具、3 轮挖 homeId，158s 里 2/3 耗在发现上）。
    /// 拼进 DISPATCH_PROMPT 尾部，按各 harness 实测调用形态书写。
    pub tool_hint: &'static str,
    /// KTD11：会话 ID 预分配参数（值接一个 UUID；空 = 不支持——交互式主
    /// agent 靠它把 exec 与 harness 会话的对应关系在启动前钉死）。实测：
    /// claude `--session-id`（2.1.310）。
    pub session_prealloc_args: &'static [&'static str],
    /// KTD21：主 agent 上下文注入 flag（值接一段补充系统提示；空 = 不支持，
    /// U15 为其余 harness 找等价方式）。实测：claude `--append-system-prompt`。
    pub system_prompt_args: &'static [&'static str],
    /// KTD11/R15：交互（TUI）模式的额外 env（值非敏感——静态字面量，可进
    /// descriptor）。claude：DOM 渲染器 + NO_FLICKER（spike 实测闪烁最少）。
    pub interactive_env: &'static [(&'static str, &'static str)],
    /// 模式/角色能力：None = 已支持；Some = 拒绝原因。由执行面与 UI 共用。
    pub master_unsupported: Option<&'static str>,
    pub worker_unsupported: Option<&'static str>,
    pub takeover_unsupported: Option<&'static str>,
}

/// dispatch prompt 的传递渠道（provider 适配差异，注册表静态声明）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptChannel {
    /// prompt 作为最后一个位置参数（omp 等）
    Argv,
    /// prompt 写 per-exec 文件，argv 只留 `-f <path>` + 短指令（opencode）
    FileAttach,
}

pub const REGISTRY: &[HarnessDescriptor] = &[
    HarnessDescriptor {
        id: "opencode",
        label: "OpenCode",
        binary_name: "opencode",
        probe_args: &["--version"],
        unattended_flag: &["--auto"],
        prompt_channel: PromptChannel::FileAttach,
        argv_prefix: &["run"],
        interactive_argv_prefix: &[],
        headless_flags: &[],
        login_args: &["auth", "login"],
        model_args: &["--model"],
        model_list_args: &["models"],
        json_args: &["--format", "json"],
        resume_args: &["-s"],
        tool_hint: "MCP tools appear as `omt_run__claim`-style tools in your toolset — call them directly as tools.",
        session_prealloc_args: &[],
        system_prompt_args: &[],
        interactive_env: &[],
        master_unsupported: None,
        worker_unsupported: None,
        takeover_unsupported: None,
    },
    HarnessDescriptor {
        id: "omp",
        label: "OMP (oh-my-pi)",
        binary_name: "omp",
        probe_args: &["--version"],
        // F-ACC-12（F-U1-4 实测回填）：裸 `--yolo` 在 omp v18.0.9 不存在，
        // 真实放行 flag 是 `--approval-mode=yolo`（always-ask|write|yolo）
        unattended_flag: &["--approval-mode=yolo"],
        prompt_channel: PromptChannel::Argv,
        argv_prefix: &[],
        interactive_argv_prefix: &[],
        headless_flags: &["-p"],
        login_args: &[],
        model_args: &["--model"],
        model_list_args: &["models"],
        json_args: &["--mode", "json"],
        resume_args: &["--resume"],
        tool_hint: "MCP tools are callable via the codemode tool, e.g. `await tools.mcp__omt__run__claim({homeId, runId})`; use run__list / run__get to inspect, mcp__omt__ prefixed names for all omt tools.",
        session_prealloc_args: &[],
        system_prompt_args: &[],
        interactive_env: &[],
        master_unsupported: None,
        worker_unsupported: None,
        takeover_unsupported: None,
    },
    HarnessDescriptor {
        id: "pi",
        label: "Pi",
        binary_name: "pi",
        probe_args: &["--version"],
        // pi 1.0.0 实测：基础无 omp 式审批层，-p 非交互模式工具自动执行
        unattended_flag: &[],
        prompt_channel: PromptChannel::Argv,
        argv_prefix: &[],
        interactive_argv_prefix: &[],
        // --approve（信任项目文件）是 MCP 注入的硬前提——pi mcp add 实测
        // 提示「项目未受信则 .pi/mcp.json 被忽略」，漏掉即重演 F-ACC-9
        // 式静默无工具。位置参数消息无 lstat 行为（长 prompt 可直传）。
        headless_flags: &["-p", "--approve"],
        login_args: &[],
        model_args: &["--model"],
        model_list_args: &["--list-models"],
        json_args: &["--mode", "json"],
        resume_args: &["--session"],
        // F-EXPOSE：注入的 omt server 带 exposure:direct（pi ≥1.0）——工具
        // 已像内置工具一样声明给模型，直接调用即可
        tool_hint: "The omt tools (run__claim, run__report, ...) are declared directly in your toolset (named mcp__omt__run__claim etc.) — call them directly as tools.",
        session_prealloc_args: &[],
        system_prompt_args: &[],
        interactive_env: &[],
        master_unsupported: None,
        worker_unsupported: None,
        takeover_unsupported: None,
    },
    HarnessDescriptor {
        id: "claude",
        label: "Claude Code",
        binary_name: "claude",
        probe_args: &["--version"],
        // 无人值守权限参数（headless 子 agent 用；交互式不消费）——真机
        // 验证待 U14 手工验收回填
        unattended_flag: &["--dangerously-skip-permissions"],
        prompt_channel: PromptChannel::Argv,
        argv_prefix: &[],
        interactive_argv_prefix: &[],
        headless_flags: &["-p"],
        login_args: &[],
        model_args: &["--model"],
        // claude 的模型列表经 `claude model list`（3.x）——尚未接入（空 =
        // 不列模型）。此时桌面弹窗的模型下拉整块隐藏，只能用默认模型；
        // 不可用模型要由主 agent 经 exec__start 指定
        model_list_args: &[],
        json_args: &["--output-format", "stream-json", "--verbose"],
        resume_args: &["--resume"],
        // F-PROMPT 同源：MCP 工具以 omt-exec server 名直声明
        tool_hint: "The omt tools (exec__start, run__claim, ...) are declared by the omt-exec MCP server — call them directly as tools.",
        session_prealloc_args: &["--session-id"],
        system_prompt_args: &["--append-system-prompt"],
        interactive_env: &[("CLAUDE_CODE_NO_FLICKER", "1")],
        master_unsupported: None,
        worker_unsupported: None,
        takeover_unsupported: None,
    },
    HarnessDescriptor {
        id: "codex",
        label: "Codex CLI",
        binary_name: "codex",
        probe_args: &["--version"],
        unattended_flag: &[
            "--sandbox", "workspace-write",
            "-c", "sandbox_workspace_write.network_access=false",
            "-c", "sandbox_workspace_write.writable_roots=[]",
            "-c", "approval_policy=\"never\"",
            "-c", "shell_environment_policy.ignore_default_excludes=false",
        ],
        prompt_channel: PromptChannel::Argv,
        // Future worker composition data; execution remains gated until accepted.
        argv_prefix: &["exec"],
        // Interactive master connects to an execution-owned dedicated app-server;
        // the supervisor supplies its endpoint and context, not a generic prompt flag.
        interactive_argv_prefix: &[],
        headless_flags: &["--skip-git-repo-check"],
        login_args: &["login"],
        model_args: &["--model"],
        model_list_args: &["debug", "models"],
        json_args: &["--json"],
        resume_args: &["resume"],
        tool_hint: "Call run__list, run__get, run__claim and run__report directly as tools provided by the omt-exec MCP server. The workspace-write sandbox allows reading files outside the workspace, but only writing inside the workspace; .git is not writable, so commits and network access are unavailable. If a ticket needs these operations or another sandbox-denied operation, use run__report with outcome blocked and explain the limitation; do not report it as done.",
        session_prealloc_args: &[],
        system_prompt_args: &[],
        interactive_env: &[],
        master_unsupported: None,
        worker_unsupported: Some("Codex worker 后台派发尚未验收；当前仅支持主控终端"),
        takeover_unsupported: Some("Codex 接管尚未验收；当前仅支持主控终端"),
    },
];

pub fn descriptor_of(id: &str) -> Option<&'static HarnessDescriptor> {
    REGISTRY.iter().find(|d| d.id == id)
}

// ---------------------------------------------------------------------------
// 用户配置（机器本地：<runtime-dir>/harness/config.json）
// ---------------------------------------------------------------------------

/// binary 来源：探测到 → `Detected`（路径每次 exec_start 重探，不落死路径，
/// brew 升级换 Cellar 不失效）；检测不到 → 用户手动指定 `Manual(path)`。
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BinarySource {
    #[default]
    Detected,
    Manual {
        path: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HarnessUserConfig {
    pub enabled: bool,
    pub binary: BinarySource,
    pub extra_args: Vec<String>,
    /// 启动环境变量；v1 值为字面量（${VAR} 展开入 backlog）。保留键见
    /// `validate_env`。
    pub env: BTreeMap<String, String>,
}

/// 保留键：用户设了会破坏探测/MCP 连接（§3.1 spawn env 合并规则——进程 env →
/// augmented PATH → 用户 env → 强制 OMT_RUNTIME_DIR / OMT_EXEC_ID，用户值绝不
/// 覆盖这些）。`OMT_EXEC_ID` 是 Q-12 的嵌套派发标记，由执行面注入。
const RESERVED_ENV_KEYS: &[&str] = &[
    "OMT_RUNTIME_DIR",
    "OMT_HOME",
    "PATH",
    "OMT_EXEC_ID",
    // KTD6：主 agent 的独立身份（U11 注入；先占住保留键，用户配置不得覆盖）
    "OMT_MASTER_EXEC",
    "OMT_CODEX_REMOTE_TOKEN",
];

pub fn validate_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    for key in env.keys() {
        if key.is_empty() || key.contains('=') {
            return Err(format!("非法环境变量名：{key:?}（空键或含 '='）"));
        }
        if RESERVED_ENV_KEYS.iter().any(|r| *r == key) {
            return Err(format!(
                "环境变量 {key} 为保留键，由 desktop 注入，拒绝保存"
            ));
        }
    }
    Ok(())
}

/// 保存前的整份配置校验（F-U1-6：Manual 空路径在这里拒绝，不要求存在——
/// 允许「待验证」态）。
pub fn validate_config(config: &HarnessUserConfig) -> Result<(), String> {
    if let BinarySource::Manual { path } = &config.binary {
        if path.trim().is_empty() {
            return Err("手动指定的 binary 路径不能为空".to_string());
        }
    }
    validate_env(&config.env)
}

fn harness_config_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("harness").join("config.json")
}

/// 读取全部 provider 配置。文件损坏 → 改名 `.corrupt-<ts>` 留证后从空开始
/// （§3.6.6 写纪律，实现在 atomic_json）；目录不存在等其它 IO 错误同样按
/// 空配置处理（首次启动）。
pub fn load_configs(runtime_dir: &Path) -> BTreeMap<String, HarnessUserConfig> {
    let path = harness_config_path(runtime_dir);
    // 损坏降级（rename 留证 + 返回默认）由 atomic_json 统一负责。
    let (configs, _parse_failed) =
        crate::atomic_json::read_json::<BTreeMap<String, HarnessUserConfig>>(&path)
            .unwrap_or_default();
    configs
}

/// 锁内 read-merge-write（F-U1-2）：进程内锁 + companion flock + 原子替换
/// 全部由共用 helper 提供（F-U15-1/F-U1-8/F-U1-9 的关闭实现）。
pub fn upsert_config(
    runtime_dir: &Path,
    id: &str,
    config: HarnessUserConfig,
) -> Result<(), String> {
    let path = harness_config_path(runtime_dir);
    crate::atomic_json::update_json(
        &path,
        |configs: &mut BTreeMap<String, HarnessUserConfig>| {
            configs.insert(id.to_string(), config);
            true
        },
    )
    .map(|_| ())
}

/// Change only the switch under the store lock. The UI need not read or
/// round-trip credentials and arguments to enable an installed harness.
pub fn set_enabled(runtime_dir: &Path, id: &str, enabled: bool) -> Result<(), String> {
    descriptor_of(id).ok_or("未知的执行工具")?;
    crate::atomic_json::update_json(
        &harness_config_path(runtime_dir),
        |configs: &mut BTreeMap<String, HarnessUserConfig>| {
            configs.entry(id.to_owned()).or_default().enabled = enabled;
            true
        },
    )
    .map(|_| ())
}

/// exec_start 时的 binary 解析：`Detected` 现场重探（不落死路径），
/// `Manual` 校验文件存在且可执行；错误信息带解析后的完整路径（§3.1）。
pub fn resolve_program(cfg: &HarnessUserConfig, binary_name: &str) -> Result<PathBuf, String> {
    match &cfg.binary {
        BinarySource::Detected => which_binary(binary_name)
            .ok_or_else(|| format!("未自动检测到 {binary_name}，可在设置中手动指定")),
        BinarySource::Manual { path } => {
            let candidate = PathBuf::from(path);
            if !candidate.is_file() {
                return Err(format!(
                    "指定的 harness 路径不存在：{}",
                    candidate.display()
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let executable = std::fs::metadata(&candidate)
                    .map(|m| m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false);
                if !executable {
                    return Err(format!(
                        "指定的 harness 路径不可执行：{}",
                        candidate.display()
                    ));
                }
            }
            Ok(candidate)
        }
    }
}

// ---------------------------------------------------------------------------
// U6 (R-B)：exec_start 的 launch 解析（真实用户配置）与预览投影
// ---------------------------------------------------------------------------

/// 一次派发的启动解析结果（§3.1：binary 现场解析、args/env 来自用户配置）。
#[derive(Debug)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub extra_args: Vec<String>,
    /// 无人值守放行 flag（descriptor 静态值；unattended=true 时由
    /// `compose_launch_args` 追加）
    pub unattended_flag: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// prompt 传递渠道（descriptor 静态值）
    pub prompt_channel: PromptChannel,
    /// 子命令前缀（descriptor 静态值，如 opencode 的 `run`）
    pub argv_prefix: Vec<String>,
    /// 交互（TUI）模式子命令前缀（§89 F-TERM-116：opencode TUI 回根命令）
    pub interactive_argv_prefix: Vec<String>,
    /// 无头模式 flag（descriptor 静态值，如 omp 的 `-p`）
    pub headless_flags: Vec<String>,
    /// 指定模型的 flag（descriptor 静态值，两家同为 --model）
    pub model_args: Vec<String>,
    /// 结构化输出 flag（descriptor 静态值；空 = raw）
    pub json_args: Vec<String>,
    /// 续跑 flag（descriptor 静态值；空 = 不支持）
    pub resume_args: Vec<String>,
    /// 会话 ID 预分配 flag（KTD11；空 = 不支持）
    pub session_prealloc_args: Vec<String>,
    /// 主 agent 上下文注入 flag（KTD21；空 = 不支持）
    pub system_prompt_args: Vec<String>,
    /// 交互（TUI）模式的额外 env（KTD11/R15；静态字面量，非 secrets）
    pub interactive_env: std::collections::BTreeMap<String, String>,
}

impl LaunchPlan {
    /// spawn env_additions：保留键防御性再滤一次（保存时 validate_env 已拒，
    /// 手工改写的 config.json 不得经此路径破坏 desktop 注入——§3.1 spawn env
    /// 合并规则，`manager.spawn` 侧还有第三道硬校验）。
    pub fn sanitized_env(&self) -> BTreeMap<String, String> {
        sanitized_env(&self.env)
    }
}

fn sanitized_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    // C3：只过滤用户配置的覆盖项，保留继承的执行身份。
    env.iter()
        .filter(|(k, _)| !RESERVED_ENV_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// exec_start 的 launch 解析：读真实用户配置（无配置/未启用 → Err，含可读
/// 文案——R-B 的预览与放行 flag 因此才是实话），binary 按 BinarySource 现场解析。
pub fn resolve_launch(runtime_dir: &Path, provider_id: &str) -> Result<LaunchPlan, String> {
    let descriptor = descriptor_of(provider_id)
        .ok_or_else(|| format!("unsupported harness type: {provider_id}"))?;
    let configs = load_configs(runtime_dir);
    let cfg = configs.get(provider_id).ok_or_else(|| {
        format!("harness {provider_id} 尚未配置：请到 设置 → Harnesses 完成配置并启用")
    })?;
    if !cfg.enabled {
        return Err(format!(
            "harness {provider_id} 未启用：请到 设置 → Harnesses 启用后再派发"
        ));
    }
    let program = resolve_program(cfg, descriptor.binary_name)?;
    Ok(LaunchPlan {
        program,
        extra_args: cfg.extra_args.clone(),
        unattended_flag: descriptor
            .unattended_flag
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        env: cfg.env.clone(),
        prompt_channel: descriptor.prompt_channel,
        argv_prefix: descriptor
            .argv_prefix
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        interactive_argv_prefix: descriptor
            .interactive_argv_prefix
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        headless_flags: descriptor
            .headless_flags
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        model_args: descriptor
            .model_args
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        json_args: descriptor
            .json_args
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        resume_args: descriptor
            .resume_args
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        session_prealloc_args: descriptor
            .session_prealloc_args
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        system_prompt_args: descriptor
            .system_prompt_args
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        interactive_env: descriptor
            .interactive_env
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
    })
}

/// FileAttach 渠道的 per-exec prompt 文件路径（纯函数，无 IO）：
/// `<dir>/<exec>.prompt.md`（KD-E2 后 dir = agent 目录）。非该渠道返回
/// None。路径确定性——调用方先定路径（compose/Agent 记录用），写盘时机
/// 自定。
pub fn prompt_file_path(dir: &Path, exec_id: &str, channel: PromptChannel) -> Option<PathBuf> {
    (channel == PromptChannel::FileAttach).then(|| dir.join(format!("{exec_id}.prompt.md")))
}

/// FileAttach 渠道的短指令：完整 DISPATCH_PROMPT 在附着文件里，argv 保持
/// 单行短串（ENAMETOOLONG 的另一道保险）。
const ATTACH_MESSAGE: &str = "Execute the task in the attached file. Follow its rules exactly.";

/// SpawnRequest args 契约（顺序由本函数统一保证，调用方不再各自拼装）：
/// `[argv_prefix..., headless_flags..., extra_args..., (unattended=true 时
/// unattended_flag), (model), message, -f <prompt_file>]`（FileAttach）/
/// `[..., prompt]`（Argv）。model 经 validate_model_id 后方可入参。
/// 子命令前缀在最前（F-ACC-7：opencode 的 flag 属 `run` 子命令）；
/// desktop 注入的 flag 在用户 args 之后——同名 flag 以 desktop 的为准。
/// FileAttach 渠道（F-ACC-6）prompt 落 per-exec 文件，argv 只留短指令；
/// **message 必须在 `-f` 之前**（F-ACC-8：yargs 数组 flag 贪心吞噬后续
/// 位置参数，`-f <file> <msg>` 的 msg 会被当成第二个文件 → "File not
/// found"，已本机复现）。prompt_file 为 None 时防御性回落 argv prompt。
pub fn compose_launch_args(
    plan: &LaunchPlan,
    unattended: bool,
    prompt: &str,
    prompt_file: Option<&Path>,
    model: Option<&str>,
    resume_session: Option<&str>,
) -> Vec<String> {
    let mut args = plan.argv_prefix.clone();
    args.extend(plan.headless_flags.iter().cloned());
    // U12：结构化流 flag 紧随模式 flag（opencode `run --format json` /
    // pi·omp `-p --mode json`）
    args.extend(plan.json_args.iter().cloned());
    args.extend(plan.extra_args.iter().cloned());
    if unattended {
        args.extend(plan.unattended_flag.iter().cloned());
    }
    if let Some(model) = model {
        args.extend(plan.model_args.iter().map(|s| (*s).to_string()));
        args.push(model.to_string());
    }
    // U11：续跑 flag + session id（opencode `-s <id>` / pi `--session <id>` /
    // omp `--resume <id>`）——id 经 validate_model_id 同款字符集校验
    if let Some(session) = resume_session {
        args.extend(plan.resume_args.iter().map(|s| (*s).to_string()));
        args.push(session.to_string());
    }
    match (plan.prompt_channel, prompt_file) {
        (PromptChannel::FileAttach, Some(file)) => {
            args.push(ATTACH_MESSAGE.to_string());
            args.push("-f".to_string());
            args.push(file.display().to_string());
        }
        _ => args.push(prompt.to_string()),
    }
    args
}

/// KTD4/R26：交互（TUI）模式的 argv——不带 headless/json flag、不带
/// prompt（主 agent 上下文经 `system_prompt_args` 注入，KTD21）、不带无人
/// 值守参数（harness 自身的交互审批模式）。注入的附加参数（claude 的
/// `--mcp-config` / `--settings`）由调用方经 `injection_args` 传入。
pub fn compose_interactive_args(
    plan: &LaunchPlan,
    model: Option<&str>,
    resume_session: Option<&str>,
    prealloc_session: Option<&str>,
    injection_args: &[String],
    system_prompt: Option<&str>,
) -> Vec<String> {
    // §89 F-TERM-116：TUI 用交互前缀（opencode 不带 `run`——那是一次性
    // 执行模式，会把接管/主 agent 终端变成跑完即退的命令）
    let mut args = plan.interactive_argv_prefix.clone();
    args.extend(plan.extra_args.iter().cloned());
    if let Some(model) = model {
        args.extend(plan.model_args.iter().map(|s| (*s).to_string()));
        args.push(model.to_string());
    }
    // KTD11：恢复用 `--resume <最新会话引用>`，且不再带预分配参数
    if let Some(session) = resume_session {
        args.extend(plan.resume_args.iter().map(|s| (*s).to_string()));
        args.push(session.to_string());
    } else if let Some(prealloc) = prealloc_session {
        args.extend(plan.session_prealloc_args.iter().map(|s| (*s).to_string()));
        args.push(prealloc.to_string());
    }
    args.extend(injection_args.iter().cloned());
    if let Some(context) = system_prompt {
        args.extend(plan.system_prompt_args.iter().map(|s| (*s).to_string()));
        args.push(context.to_string());
    }
    args
}

/// KTD21：TUI 主 agent 不会收到 prompt.md，单独告诉它所在的工作区与派发
/// 约定。不含它自己的 agentId（父子关联由服务端写入，KTD8），不含任何
/// 环境变量值（secrets 纪律）。
pub fn master_context_prompt(workspace_root: &Path, home_id: &str) -> String {
    format!(
        "You are running inside an OMT workspace.\n\
Workspace root: {root}\n\
homeId: \"{home_id}\" — pass it as the homeId argument to every omt tool call.\n\
Tickets are referenced by ID (e.g. TICKET-0084). To dispatch a ticket to a sub-agent, \
call the omt tool exec__start with homeId, the ticket's nodeId, and an allowed harness.\n\
For POLICY_DENIED, relay the specific denial message to the user. \
Suggest enabling terminal master dispatch in the desktop app under Settings → 派发策略 \
only if the denial identifies terminalMasterDispatch as disabled.\n",
        root = workspace_root.display(),
    )
}

/// KTD11：预分配会话 ID（UUID v4）。claude 的 `--session-id` 要求 UUID 形态。
pub fn new_session_uuid() -> String {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = f.read_exact(&mut bytes);
        }
    }
    if bytes == [0u8; 16] {
        // /dev/urandom 不可用（极端）：时间 + pid + 计数兜底，仍保持 UUID 形态
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        bytes[..8].copy_from_slice(&nanos.to_le_bytes());
        bytes[8..].copy_from_slice(&(std::process::id() as u128).to_le_bytes()[..8]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// 弹窗「详情」预览投影：program/args（用户 extra_args）/env 只回键名/
/// unattendedFlag（§3.1 secrets 纪律——env 值绝不离开 Rust 侧）。
pub fn launch_preview_value(plan: &LaunchPlan) -> serde_json::Value {
    serde_json::json!({
        "program": plan.program.display().to_string(),
        "args": plan.extra_args,
        "envKeys": plan.env.keys().collect::<Vec<&String>>(),
        "unattendedFlag": plan.unattended_flag,
    })
}

// ---------------------------------------------------------------------------
// 模型列表（执行弹窗下拉）：`<binary> models` 零成本本地命令，输出格式
// per-provider 解析。解析器是纯函数（真实输出 fixture 钉在测试里）。
// ---------------------------------------------------------------------------

/// 一个可选模型（group 供下拉分组显示；omp 的 provider 组头 / opencode
/// 的 id 前缀）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ModelEntry {
    pub id: String,
    pub group: Option<String>,
}

/// 派发入参的 model id 校验：非空、限 `[A-Za-z0-9._:/-]`、≤128——防
/// argv 注入（换行/空白/新 flag）。拒绝时返回可读文案。
pub fn validate_model_id(model: &str) -> Result<(), String> {
    let ok_len = !model.is_empty() && model.len() <= 128;
    // 不得以 '-' 开头——`--model --flag` 会被 CLI 当新 flag 解析（注入面）
    let ok_prefix = !model.starts_with('-');
    let ok_chars = model
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'));
    if ok_len && ok_prefix && ok_chars {
        Ok(())
    } else {
        Err(format!(
            "非法 model id「{model}」：仅允许字母/数字/._:/-（长度 ≤128）"
        ))
    }
}

/// opencode `models`：每行 `provider/model`（纯行输出，无表头）。
fn parse_opencode_models(output: &str) -> Vec<ModelEntry> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| {
            // 严格形状：恰一个 '/'，两侧非空——排除任何提示/警告行
            let parts: Vec<&str> = line.split('/').collect();
            parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty()
        })
        .map(|line| ModelEntry {
            id: line.to_string(),
            group: Some(line.split('/').next().unwrap_or(line).to_string()),
        })
        .collect()
}

/// omp `models`：provider 组头 `name (N)` + 表格行 `│ model │ … │`。
fn parse_omp_models(output: &str) -> Vec<ModelEntry> {
    let mut models = Vec::new();
    let mut group: Option<String> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(stripped) = trimmed.strip_prefix('│') {
            // 表格数据行：取第一格（│ 后到下一个 │）
            if let Some(end) = stripped.find('│') {
                let id = stripped[..end].trim();
                if id != "model"
                    && !id.is_empty()
                    && id.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-')
                    })
                {
                    models.push(ModelEntry {
                        id: id.to_string(),
                        group: group.clone(),
                    });
                }
            }
            continue;
        }
        // 组头：`kimi-code (7)` 形状（数字 + 括号收尾）
        if let Some(paren) = trimmed.rfind(" (") {
            let (name, tail) = trimmed.split_at(paren);
            let digits: String = tail
                .trim_start_matches(" (")
                .trim_end_matches(')')
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            if !name.is_empty() && !digits.is_empty() {
                group = Some(name.to_string());
            }
        }
    }
    models
}

/// pi `--list-models`：空白对齐表格，表头 `provider model context …`，
/// 取前两列组成 `provider/model` id（pi `--model` 支持 provider/id 形式）。
fn parse_pi_models(output: &str) -> Vec<ModelEntry> {
    let mut models = Vec::new();
    // Pi also exits successfully when it prints login instructions instead
    // of a model table. Never turn that prose into a selectable model ID.
    let mut columns = 0;
    for line in output.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.starts_with(&["provider", "model"]) {
            columns = cols.len();
            continue;
        }
        if columns == 0 || cols.len() != columns {
            continue;
        }
        // The compact table has two columns. In the full table the next
        // field is the context size (e.g. 128K, 1.0M).
        if columns > 2 && !cols[2].starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let (provider, model) = (cols[0], cols[1]);
        let id = format!("{provider}/{model}");
        if validate_model_id(&id).is_ok() {
            models.push(ModelEntry {
                id,
                group: Some(provider.to_string()),
            });
        }
    }
    models
}

/// C3：Codex `debug models` 只投影可见且有效的 slug，
/// 不返回目录中的指令或其他供应商、账号元数据。
fn parse_codex_models(output: &str) -> Vec<ModelEntry> {
    let Ok(catalog) = serde_json::from_str::<serde_json::Value>(output) else {
        return Vec::new();
    };
    catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["visibility"].as_str() == Some("list"))
        .filter_map(|model| {
            let id = model["slug"].as_str()?;
            validate_model_id(id).ok()?;
            Some(ModelEntry {
                id: id.to_string(),
                group: None,
            })
        })
        .collect()
}

pub fn parse_models_output(provider_id: &str, output: &str) -> Vec<ModelEntry> {
    match provider_id {
        "opencode" => parse_opencode_models(output),
        "omp" => parse_omp_models(output),
        "pi" => parse_pi_models(output),
        "codex" => parse_codex_models(output),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// 探测投影与并行探测（设置页数据面 harness_list 的内核；各家并行、
// 单家梯子最长 14s）
// ---------------------------------------------------------------------------

fn probe_descriptor(detected: Option<&Path>, d: &HarnessDescriptor) -> Option<String> {
    detected.and_then(|path| {
        // F-BENCH-22（真因回填）：首次 exec「刚落盘的可执行文件」在 macOS
        // 有系统级评估停顿（实测退化态 p50 6.3s / worst 9.3s；重复 exec 或
        // sh 以数据方式读同文件仅 ~15-40ms；spawn 本身不报错——ETXTBSY
        // 推断已被插桩证伪）。梯子 2/6/6 覆盖停顿窗口（旧 2s×3 在停顿 >6s
        // 时全灭）。代价（§33）：挂起型 binary（flag 写错起 TUI）判「无版本」
        // 要等满全梯 6→14s——没有「首试快否决」；由设置页并行探测
        // （F-BENCH-25 probe_all）补偿，墙钟 = 最慢一家。
        probe_version(path, d.probe_args, 2)
            .or_else(|| probe_version(path, d.probe_args, 6))
            .or_else(|| probe_version(path, d.probe_args, 6))
    })
}

/// 纯库能力模型，不依赖执行面的 LaunchMode / ExecRole。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessExecution {
    HeadlessWorker,
    InteractiveMaster,
    InteractiveTakeover,
}

pub fn check_execution_supported(
    d: &HarnessDescriptor,
    execution: HarnessExecution,
) -> Result<(), &'static str> {
    let reason = match execution {
        HarnessExecution::HeadlessWorker => d.worker_unsupported,
        HarnessExecution::InteractiveMaster => d.master_unsupported,
        HarnessExecution::InteractiveTakeover => d.takeover_unsupported.or(d.master_unsupported),
    };
    reason.map_or(Ok(()), Err)
}

/// 兼容旧主控调用方；接管和 worker 必须使用明确的能力类型。
pub fn check_interactive_supported(d: &HarnessDescriptor) -> Result<(), &'static str> {
    check_execution_supported(d, HarnessExecution::InteractiveMaster)
}

pub fn harness_entry(d: &HarnessDescriptor, cfg: Option<&HarnessUserConfig>) -> serde_json::Value {
    let cfg = cfg.cloned().unwrap_or_default();
    let (detected_path, detected_version) = match &cfg.binary {
        BinarySource::Detected => {
            let path = which_binary(d.binary_name);
            let version = probe_descriptor(path.as_deref(), d);
            (path, version)
        }
        BinarySource::Manual { path } => {
            // 手动路径同样探针回显；探针失败 = 「待验证」（§3.1）
            let path = PathBuf::from(path);
            let version = probe_descriptor(Some(path.as_path()), d);
            (Some(path), version)
        }
    };
    let state = match &cfg.binary {
        BinarySource::Manual { .. } => {
            if detected_version.is_some() {
                "ready"
            } else {
                "pendingVerification"
            }
        }
        BinarySource::Detected => {
            if detected_path.is_some() {
                "ready"
            } else {
                "notDetected"
            }
        }
    };
    let manual_path = match &cfg.binary {
        BinarySource::Manual { path } => Some(path.clone()),
        BinarySource::Detected => None,
    };
    // F-U1-5：installed 表达「binary 文件真实存在」——Manual 路径缺失时
    // 不得与 pendingVerification 并存出 true。
    let installed = match &cfg.binary {
        BinarySource::Detected => detected_path.is_some(),
        BinarySource::Manual { path } => Path::new(path).is_file(),
    };
    serde_json::json!({
        "id": d.id,
        "label": d.label,
        "installed": installed,
        "detectedPath": detected_path.map(|p| p.display().to_string()),
        "detectedVersion": detected_version,
        "enabled": cfg.enabled,
        "binarySource": match cfg.binary {
            BinarySource::Detected => "detected",
            BinarySource::Manual { .. } => "manual",
        },
        "manualPath": manual_path,
        "state": state,
        "unattendedFlag": d.unattended_flag,
        // Shared mode/role capabilities (None → null); UI does not infer a whitelist.
        "masterUnsupported": d.master_unsupported,
        "workerUnsupported": d.worker_unsupported,
        "takeoverUnsupported": check_execution_supported(d, HarnessExecution::InteractiveTakeover).err(),
        // U7 (R-A)：设置页编辑需要回显已存配置（v1 值为字面量）——否则任何
        // 保存（含 Enabled 切换）都会以未知空值全量替换既有 env/args。只读
        // 投影，零语义变化；§3.1 secrets 纪律约束的是 transcript/execs/预览，
        // 设置页回显的是用户刚写入的自身配置（config.json 0600 机器本地）。
        "extraArgs": cfg.extra_args,
        "env": cfg.env,
    })
}

/// 对全部 REGISTRY 条目并行求值（F-BENCH-25）：探测是 spawn+等待的 I/O
/// 等待，顺序执行会把各家的探针梯子叠加——梯子放宽到 2/6/6s 后，一个
/// 挂住的 binary 单家最坏 14s，并行墙钟 = 最慢一家。
/// 输出保持 REGISTRY 顺序；共享数据（configs）以只读引用进入。
pub fn probe_all<T: Send>(
    f: impl Fn(&'static HarnessDescriptor) -> T + Sync,
) -> Result<Vec<T>, String> {
    std::thread::scope(|s| {
        let f = &f;
        let handles: Vec<_> = REGISTRY.iter().map(|d| s.spawn(move || f(d))).collect();
        REGISTRY
            .iter()
            .zip(handles)
            .map(|(d, h)| h.join().map_err(|_| format!("probe {} panicked", d.id)))
            .collect()
    })
}

/// 登录/列模型用的 binary 解析（原桌面端 `resolve_login_program`，A4 下沉）：
/// 与派发不同，**不要求 enabled**（用户通常先登录再启用；列模型是启用前的
/// 探查动作）。Manual 路径须存在；Detected 现场重探。
pub fn resolve_listing_program(runtime_dir: &Path, provider_id: &str) -> Result<PathBuf, String> {
    let descriptor = descriptor_of(provider_id)
        .ok_or_else(|| format!("unsupported harness type: {provider_id}"))?;
    let configs = load_configs(runtime_dir);
    resolve_listing_program_for(descriptor, configs.get(provider_id))
}

fn resolve_listing_program_for(
    descriptor: &HarnessDescriptor,
    cfg: Option<&HarnessUserConfig>,
) -> Result<PathBuf, String> {
    if let Some(cfg) = cfg {
        if let BinarySource::Manual { path } = &cfg.binary {
            let p = PathBuf::from(path);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!("Manual binary 不存在：{path}"));
        }
    }
    which_binary(descriptor.binary_name).ok_or_else(|| {
        format!(
            "未自动检测到 {}，请先安装或在设置中手动指定",
            descriptor.binary_name
        )
    })
}

/// 桌面端设置页与 `omt harness list` 共用的投影（A4）。
pub fn list_value(runtime_dir: &Path) -> Result<serde_json::Value, String> {
    let configs = load_configs(runtime_dir);
    let harnesses = probe_all(|d| harness_entry(d, configs.get(d.id)))?;
    Ok(serde_json::json!({ "harnesses": harnesses }))
}

const MODEL_LIST_TIMEOUT_SECS: u64 = 8;

/// `omt harness models <id>` / 桌面端模型下拉共用（不要求 enabled——列模型
/// 是启用前的探查动作，与原桌面端行为一致）。
pub fn models_value(runtime_dir: &Path, harness: &str) -> Result<serde_json::Value, String> {
    let d = descriptor_of(harness).ok_or_else(|| format!("unsupported harness type: {harness}"))?;
    if d.model_list_args.is_empty() {
        return Ok(serde_json::json!({ "models": [] }));
    }
    let configs = load_configs(runtime_dir);
    let cfg = configs.get(harness);
    let program = resolve_listing_program_for(d, cfg)?;
    let env = cfg.map(|cfg| sanitized_env(&cfg.env)).unwrap_or_default();
    let output =
        capture_with_timeout_env(&program, d.model_list_args, MODEL_LIST_TIMEOUT_SECS, &env)
            .ok_or_else(|| {
                format!("{harness} 的模型列表命令失败或 {MODEL_LIST_TIMEOUT_SECS}s 内未完成")
            })?;
    let models = parse_models_output(harness, &output);
    Ok(serde_json::json!({ "models": models }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_switch_preserves_private_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let mut original = HarnessUserConfig {
            env: BTreeMap::from([("LOCAL_KEY".into(), "fixture".into())]),
            extra_args: vec!["--model".into(), "test".into()],
            ..Default::default()
        };
        upsert_config(dir.path(), "pi", original.clone()).unwrap();
        set_enabled(dir.path(), "pi", true).unwrap();
        original.enabled = true;
        assert_eq!(load_configs(dir.path())["pi"], original);
        assert!(set_enabled(dir.path(), "unknown", true).is_err());
    }

    /// Legacy master capability projection remains available to existing callers.
    #[test]
    fn master_unsupported_gates_interactive_mode() {
        // All registered harnesses support the interactive master role.
        for d in REGISTRY {
            assert_eq!(d.master_unsupported, None, "{} 不应声明不支持", d.id);
            check_interactive_supported(d).expect("registered master must be supported");
        }
        // 假描述符：声明原因 → Err(原因)（主 agent 启动/接管/交互恢复共用）
        let mut fake = REGISTRY[0];
        fake.master_unsupported = Some("Fake 主 agent 终端尚未支持（计划 U15）");
        assert_eq!(
            check_interactive_supported(&fake),
            Err("Fake 主 agent 终端尚未支持（计划 U15）")
        );
        // 投影：harness_list 携带 masterUnsupported（None → null）
        let cfg = HarnessUserConfig {
            binary: BinarySource::Manual {
                path: "/nonexistent/omt-u17-probe".into(),
            },
            ..Default::default()
        };
        let entry = harness_entry(&fake, Some(&cfg));
        assert_eq!(
            entry["masterUnsupported"],
            serde_json::json!("Fake 主 agent 终端尚未支持（计划 U15）")
        );
        assert_eq!(
            harness_entry(descriptor_of("claude").unwrap(), Some(&cfg))["masterUnsupported"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn u17_codex_registration_projects_separate_capabilities() {
        let d = descriptor_of("codex").expect("U17 registers Codex");
        let cfg = HarnessUserConfig {
            binary: BinarySource::Manual {
                path: "/nonexistent/omt-u17-codex".into(),
            },
            ..Default::default()
        };
        let entry = harness_entry(d, Some(&cfg));
        assert!(entry["masterUnsupported"].is_null());
        assert!(entry["workerUnsupported"].is_string());
        assert!(entry["takeoverUnsupported"].is_string());
        assert!(check_execution_supported(d, HarnessExecution::InteractiveMaster).is_ok());
        assert!(check_execution_supported(d, HarnessExecution::HeadlessWorker).is_err());
        assert!(check_execution_supported(d, HarnessExecution::InteractiveTakeover).is_err());
        for id in ["claude", "pi", "omp", "opencode"] {
            for execution in [
                HarnessExecution::InteractiveMaster,
                HarnessExecution::HeadlessWorker,
                HarnessExecution::InteractiveTakeover,
            ] {
                assert!(check_execution_supported(descriptor_of(id).unwrap(), execution).is_ok());
            }
        }
    }

    #[test]
    fn c3_codex_headless_composition_preserves_master_contract() {
        let d = descriptor_of("codex").unwrap();
        assert_eq!(d.model_list_args, &["debug", "models"]);
        assert_eq!(d.login_args, &["login"]);
        for name in ["omt-exec", "run__claim", "run__report", "blocked"] {
            assert!(d.tool_hint.contains(name), "missing {name}");
        }
        assert!(!d.tool_hint.contains("exec__start"));
        let plan = resolve_launch_shape_of("codex");
        assert_eq!(
            compose_launch_args(&plan, false, "PROMPT", None, None, None),
            ["exec", "--skip-git-repo-check", "--json", "PROMPT"]
        );
        let mut expected = vec!["exec", "--skip-git-repo-check", "--json"];
        expected.extend([
            "--sandbox",
            "workspace-write",
            "-c",
            "sandbox_workspace_write.network_access=false",
            "-c",
            "sandbox_workspace_write.writable_roots=[]",
            "-c",
            "approval_policy=\"never\"",
            "-c",
            "shell_environment_policy.ignore_default_excludes=false",
            "--model",
            "gpt-5.1-codex",
        ]);
        let mut first = expected.clone();
        first.push("PROMPT");
        assert_eq!(
            compose_launch_args(&plan, true, "PROMPT", None, Some("gpt-5.1-codex"), None),
            first
        );
        expected.extend(["resume", "exact-thread-id", "FOLLOWUP"]);
        assert_eq!(
            compose_launch_args(
                &plan,
                true,
                "FOLLOWUP",
                None,
                Some("gpt-5.1-codex"),
                Some("exact-thread-id")
            ),
            expected
        );
        assert_eq!(
            compose_interactive_args(&plan, None, None, None, &[], None),
            Vec::<String>::new()
        );
        assert_eq!(
            compose_interactive_args(&plan, None, Some("exact-thread-id"), None, &[], None),
            ["resume", "exact-thread-id"]
        );
        assert!(d.master_unsupported.is_none());
        assert!(d.worker_unsupported.is_some());
        assert!(d.takeover_unsupported.is_some());
    }

    #[test]
    fn c3_codex_models_only_expose_valid_visible_slugs() {
        let output = serde_json::json!({ "models": [
            {"slug":"gpt-5.1-codex", "display_name":"Codex", "visibility":"list", "instructions":"private catalog details"},
            {"slug":"hidden", "visibility":"hide"},
            {"slug":"missing-visibility"},
            {"slug":"--flag", "visibility":"list"},
            {"slug":"bad id", "visibility":"list"},
            {"slug":"", "visibility":"list"},
            {"slug":"x".repeat(129), "visibility":"list"},
            {"slug":42, "visibility":"list"},
            {"slug":"provider/model-2", "visibility":"list"}
        ] }).to_string();
        assert_eq!(
            parse_models_output("codex", &output),
            vec![
                ModelEntry {
                    id: "gpt-5.1-codex".into(),
                    group: None
                },
                ModelEntry {
                    id: "provider/model-2".into(),
                    group: None
                },
            ]
        );
        for invalid in ["not json", "[]", "{}", r#"{"models":{}}"#] {
            assert!(parse_models_output("codex", invalid).is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn c3_models_value_uses_configured_home_and_filters_reserved_env() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("fake-codex-home");
        std::fs::create_dir(&home).unwrap();
        // C3：输出超过管道缓冲区，验证子进程退出前能持续读取完整 JSON。
        std::fs::write(home.join("catalog.json"), serde_json::json!({"models":[{
            "slug":"configured-model", "visibility":"list", "display_name":"x".repeat(256 * 1024),
        }]}).to_string()).unwrap();
        let binary = tmp.path().join("fake-model-list");
        std::fs::write(&binary, r##"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = debug ] && [ "$2" = models ] || exit 11
[ "$MODEL_LIST_CANARY" = configured ] || exit 12
[ "$OPENAI_API_KEY" = fake-model-list-auth ] || exit 14
for value in "$OMT_RUNTIME_DIR" "$OMT_HOME" "$OMT_EXEC_ID" "$OMT_MASTER_EXEC" "$OMT_CODEX_REMOTE_TOKEN" "$PATH"; do
  [ "$value" != forged-reserved ] || exit 13
done
/bin/cat "$CODEX_HOME/catalog.json"
"##).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut env = BTreeMap::from([
            ("CODEX_HOME".into(), home.display().to_string()),
            ("MODEL_LIST_CANARY".into(), "configured".into()),
            ("OPENAI_API_KEY".into(), "fake-model-list-auth".into()),
        ]);
        for key in RESERVED_ENV_KEYS {
            env.insert((*key).into(), "forged-reserved".into());
        }
        // C3：绕过保存校验，覆盖用户手动改写 config.json 的情况。
        upsert_config(
            tmp.path(),
            "codex",
            HarnessUserConfig {
                enabled: false,
                binary: BinarySource::Manual {
                    path: binary.display().to_string(),
                },
                env,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            models_value(tmp.path(), "codex").unwrap(),
            serde_json::json!({"models":[{"id":"configured-model", "group":null}]})
        );
        std::fs::write(
            &binary,
            "#!/bin/sh\nprintf 'fake-catalog-secret'\nprintf 'fake-stderr-secret' >&2\nexit 1\n",
        )
        .unwrap();
        let err = models_value(tmp.path(), "codex").unwrap_err();
        assert!(err.contains("codex"));
        assert!(
            !err.contains("secret"),
            "child output must not appear in errors"
        );
    }

    /// KTD11：claude 进入注册表，会话预分配 / 系统提示注入 / 交互 env 就位。
    #[test]
    fn claude_descriptor_registered_with_ktd11_fields() {
        let d = descriptor_of("claude").expect("claude 应在 REGISTRY");
        assert_eq!(d.binary_name, "claude");
        assert_eq!(d.resume_args, &["--resume"]);
        assert_eq!(d.session_prealloc_args, &["--session-id"]);
        assert_eq!(d.system_prompt_args, &["--append-system-prompt"]);
        assert!(d.interactive_env.contains(&("CLAUDE_CODE_NO_FLICKER", "1")));
        // 交互模式不消费 headless/json flag，但 descriptor 如实声明（U14 用）
        assert!(d.headless_flags.contains(&"-p"));
    }

    /// KTD4/R26/KTD11：交互 argv——全新启动带预分配会话；恢复带 --resume 且
    /// 不带 --session-id；注入参数追加；系统提示在尾部；无 headless/json。
    /// §91 F-TERM-123(f)：交互 argv 用 interactive_argv_prefix——opencode 的
    /// TUI 不带 `run` 子命令（headless 前缀照旧）。
    #[test]
    fn interactive_args_use_interactive_prefix_not_run() {
        let plan = resolve_launch_shape_of("opencode");
        assert_eq!(plan.argv_prefix, vec!["run".to_string()]);
        assert!(plan.interactive_argv_prefix.is_empty());
        let args = compose_interactive_args(&plan, None, Some("s-1"), None, &[], None);
        assert!(
            !args.iter().any(|a| a == "run"),
            "交互 argv 不得带 run 子命令：{args:?}"
        );
        assert!(args.contains(&"-s".to_string()) && args.contains(&"s-1".to_string()));
    }

    #[test]
    fn compose_interactive_args_full_and_resume_shapes() {
        let plan = resolve_launch_shape_of("claude");
        let injection = vec![
            "--mcp-config".to_string(),
            "/rt/harness/claude-mcp/e.mcp.json".to_string(),
            "--settings".to_string(),
            "/rt/harness/claude-mcp/e.settings.json".to_string(),
        ];
        let context = master_context_prompt(Path::new("/ws"), "h_abc");
        let full = compose_interactive_args(
            &plan,
            Some("sonnet"),
            None,
            Some("11111111-2222-4333-8444-555555555555"),
            &injection,
            Some(&context),
        );
        assert!(!full.contains(&"-p".to_string()), "交互不带 -p：{full:?}");
        assert!(
            !full.iter().any(|a| a.contains("stream-json")),
            "交互不带 stream-json：{full:?}"
        );
        let flag = |name: &str| full.iter().position(|a| a == name).unwrap();
        let session_id = flag("--session-id");
        assert_eq!(full[session_id + 1], "11111111-2222-4333-8444-555555555555");
        let mcp = flag("--mcp-config");
        assert!(full[mcp + 1].ends_with("e.mcp.json"));
        assert!(full.contains(&"--settings".to_string()));
        let ctx = flag("--append-system-prompt");
        assert!(full[ctx + 1].contains("exec__start"));

        // 恢复形态：--resume <id>，无 --session-id
        let resumed = compose_interactive_args(
            &plan,
            None,
            Some("ses-latest"),
            None,
            &injection,
            Some(&context),
        );
        assert!(resumed.contains(&"--resume".to_string()));
        let resume_at = resumed.iter().position(|a| a == "--resume").unwrap();
        assert_eq!(resumed[resume_at + 1], "ses-latest");
        assert!(!resumed.contains(&"--session-id".to_string()));
        // mcp-config / settings 重新带上（claude 的 --resume 不会继承它们）
        assert!(resumed.contains(&"--mcp-config".to_string()));
        assert!(resumed.contains(&"--settings".to_string()));
    }

    /// KTD21：主 agent 上下文——工作区路径 / homeId / exec__start 约定 /
    /// POLICY_DENIED 指引；不含 agentId，不含环境变量值。
    #[test]
    fn master_context_prompt_contents() {
        let context = master_context_prompt(Path::new("/Users/x/work/ws"), "h_1a2b");
        assert!(context.contains("/Users/x/work/ws"));
        assert!(context.contains("h_1a2b"));
        assert!(context
            .contains("exec__start with homeId, the ticket's nodeId, and an allowed harness"));
        assert!(context.contains("POLICY_DENIED, relay the specific denial message"));
        assert!(
            context.contains("only if the denial identifies terminalMasterDispatch as disabled")
        );
        assert!(context.contains("TICKET-"), "引用格式示例");
        assert!(!context.contains("agent-"), "不含 agentId：{context}");
    }

    /// KTD11：预分配会话 ID 是 UUID v4 形态且互不相同。
    #[test]
    fn session_uuid_is_v4_shaped_and_unique() {
        let first = new_session_uuid();
        let second = new_session_uuid();
        assert_ne!(first, second);
        let parts: Vec<&str> = first.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12],
            "{first}"
        );
        assert!(first.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert!(parts[2].starts_with('4'), "version 4：{first}");
        assert!(
            parts[3].starts_with('8')
                || parts[3].starts_with('9')
                || parts[3].starts_with('a')
                || parts[3].starts_with('b'),
            "variant：{first}"
        );
    }

    /// 测试形状器：绕过用户配置（resolve_launch 要求已启用配置）直接从
    /// descriptor 构造 LaunchPlan 的字段面。
    fn resolve_launch_shape_of(id: &str) -> LaunchPlan {
        let d = descriptor_of(id).expect("descriptor");
        LaunchPlan {
            program: PathBuf::from("/usr/local/bin/omt-fake"),
            extra_args: vec![],
            unattended_flag: d.unattended_flag.iter().map(|s| (*s).to_string()).collect(),
            env: Default::default(),
            prompt_channel: d.prompt_channel,
            argv_prefix: d.argv_prefix.iter().map(|s| (*s).to_string()).collect(),
            interactive_argv_prefix: d
                .interactive_argv_prefix
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            headless_flags: d.headless_flags.iter().map(|s| (*s).to_string()).collect(),
            model_args: d.model_args.iter().map(|s| (*s).to_string()).collect(),
            json_args: d.json_args.iter().map(|s| (*s).to_string()).collect(),
            resume_args: d.resume_args.iter().map(|s| (*s).to_string()).collect(),
            session_prealloc_args: d
                .session_prealloc_args
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            system_prompt_args: d
                .system_prompt_args
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            interactive_env: d
                .interactive_env
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        }
    }

    /// F-BENCH-25：各家并行——顺序执行随注册表长度增加，并行 ≈ 600ms。纯线程
    /// sleep（无进程 spawn），不受 exec 评估停顿影响
    #[test]
    fn probe_all_runs_entries_concurrently() {
        let started = std::time::Instant::now();
        let out = probe_all(|d| {
            std::thread::sleep(std::time::Duration::from_millis(600));
            d.id
        })
        .unwrap();
        assert_eq!(
            out,
            REGISTRY.iter().map(|d| d.id).collect::<Vec<_>>(),
            "输出必须保持 REGISTRY 顺序"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1500),
            "顺序执行 ≥1800ms，并行应 ~600ms：{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn env_validation_rejects_reserved_and_illegal_keys() {
        let mut env = BTreeMap::new();
        for reserved in [
            "OMT_RUNTIME_DIR",
            "OMT_HOME",
            "PATH",
            "OMT_EXEC_ID",
            "OMT_MASTER_EXEC",
            "OMT_CODEX_REMOTE_TOKEN",
        ] {
            env.insert(reserved.to_string(), "x".to_string());
            assert!(validate_env(&env).is_err(), "{reserved} 应为保留键");
            env.clear();
        }
        env.insert(String::new(), "v".to_string());
        assert!(validate_env(&env).is_err(), "空键应拒绝");
        env.insert("A=B".to_string(), "v".to_string());
        assert!(validate_env(&env).is_err(), "含 '=' 的键应拒绝");
        env.clear();
        env.insert("MY_FLAG".to_string(), "1".to_string());
        assert!(validate_env(&env).is_ok());
    }

    #[test]
    fn config_roundtrip_preserves_binary_source() {
        let mut env = BTreeMap::new();
        env.insert("MY_FLAG".to_string(), "1".to_string());
        let mut configs = BTreeMap::new();
        configs.insert(
            "omp".to_string(),
            HarnessUserConfig {
                enabled: true,
                binary: BinarySource::Manual {
                    path: "/usr/local/bin/omp".to_string(),
                },
                extra_args: vec!["--model".to_string(), "k3".to_string()],
                env,
            },
        );
        let text = serde_json::to_string(&configs).unwrap();
        assert!(text.contains("\"kind\":\"manual\""), "{text}");
        let parsed: BTreeMap<String, HarnessUserConfig> = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, configs);
        // 缺省字段回退默认（binary=Detected、env/args 空）
        let minimal: BTreeMap<String, HarnessUserConfig> =
            serde_json::from_str(r#"{ "opencode": { "enabled": true } }"#).unwrap();
        assert_eq!(minimal["opencode"].binary, BinarySource::Detected);
        assert!(minimal["opencode"].env.is_empty());
    }

    #[test]
    fn corrupt_config_downgrades_to_empty_with_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("harness").join("config.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        let configs = load_configs(dir.path());
        assert!(configs.is_empty());
        let restored: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            restored
                .iter()
                .any(|n| n.starts_with("config.json.corrupt-")),
            "{restored:?}"
        );
    }

    #[test]
    fn validate_config_rejects_empty_manual_path() {
        let empty = HarnessUserConfig {
            binary: BinarySource::Manual {
                path: "   ".to_string(),
            },
            ..Default::default()
        };
        let err = validate_config(&empty).unwrap_err();
        assert!(err.contains("不能为空"), "{err}");
        // 存在性不在这里要求（允许「待验证」态）——合法路径即通过
        let plausible = HarnessUserConfig {
            binary: BinarySource::Manual {
                path: "/opt/harness/maybe-later".to_string(),
            },
            ..Default::default()
        };
        assert!(validate_config(&plausible).is_ok());
    }

    #[test]
    fn concurrent_upsert_does_not_lose_updates() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for i in 0..8u32 {
                let dir = dir.path().to_path_buf();
                scope.spawn(move || {
                    for _ in 0..5 {
                        upsert_config(
                            &dir,
                            &format!("provider-{i}"),
                            HarnessUserConfig {
                                enabled: true,
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    }
                });
            }
        });
        let configs = load_configs(dir.path());
        assert_eq!(configs.len(), 8, "并发 upsert 不得丢 key：{configs:?}");
    }

    #[cfg(unix)]
    #[test]
    fn saved_config_is_0600_and_parseable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        upsert_config(
            dir.path(),
            "opencode",
            HarnessUserConfig {
                enabled: true,
                ..Default::default()
            },
        )
        .unwrap();
        let path = dir.path().join("harness").join("config.json");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let mut expected = BTreeMap::new();
        expected.insert(
            "opencode".to_string(),
            HarnessUserConfig {
                enabled: true,
                ..Default::default()
            },
        );
        assert_eq!(load_configs(dir.path()), expected);
        let leftovers: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "tmp 残留: {leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn which_binary_in_requires_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("fake-harness");
        std::fs::write(&candidate, "#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(which_binary_in(dir.path().to_str().unwrap(), "fake-harness").is_none());
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            which_binary_in(dir.path().to_str().unwrap(), "fake-harness"),
            Some(candidate)
        );
    }

    #[cfg(unix)]
    #[test]
    fn probe_version_times_out_hanging_binary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good");
        std::fs::write(&good, "#!/bin/sh\necho v1.2.3\n").unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            // F-BENCH-22：现写脚本首跑有 exec 评估停顿（退化态实测 worst
            // 9.3s）——预算须远超停顿窗口；hanging 相位单独计时
            probe_version(&good, &["--version"], 20).as_deref(),
            Some("v1.2.3")
        );

        let hanging = dir.path().join("hanging");
        std::fs::write(&hanging, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&hanging, std::fs::Permissions::from_mode(0o755)).unwrap();
        let hang_started = std::time::Instant::now();
        assert_eq!(probe_version(&hanging, &["--version"], 1), None);
        assert!(
            hang_started.elapsed() < std::time::Duration::from_secs(10),
            "探针必须在超时后返回而不是永久挂起"
        );
    }

    /// F-U1-7：把版本号打到 stderr 的 CLI（stdout 为空）——回落 stderr 首行，
    /// 不再被判「待验证」；stdout 有内容时仍取 stdout（stderr 噪声不干扰）。
    #[cfg(unix)]
    #[test]
    fn probe_version_falls_back_to_stderr_when_stdout_is_empty() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let stderr_only = dir.path().join("stderr-only");
        std::fs::write(&stderr_only, "#!/bin/sh\necho 'tool 4.5.6' >&2\n").unwrap();
        std::fs::set_permissions(&stderr_only, std::fs::Permissions::from_mode(0o755)).unwrap();
        // F-BENCH-22：现写脚本首跑可能有 exec 评估停顿，预算放宽到 20s
        assert_eq!(
            probe_version(&stderr_only, &["--version"], 20).as_deref(),
            Some("tool 4.5.6")
        );
        let both = dir.path().join("both");
        std::fs::write(&both, "#!/bin/sh\necho v1.0.0\necho 'warning: noise' >&2\n").unwrap();
        std::fs::set_permissions(&both, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            probe_version(&both, &["--version"], 20).as_deref(),
            Some("v1.0.0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_program_validates_manual_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let missing = HarnessUserConfig {
            binary: BinarySource::Manual {
                path: dir.path().join("nope").display().to_string(),
            },
            ..Default::default()
        };
        let err = resolve_program(&missing, "omp").unwrap_err();
        assert!(err.contains("不存在"), "{err}");

        let non_exec = dir.path().join("tool");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        let cfg = HarnessUserConfig {
            binary: BinarySource::Manual {
                path: non_exec.display().to_string(),
            },
            ..Default::default()
        };
        assert!(resolve_program(&cfg, "tool")
            .unwrap_err()
            .contains("不可执行"));
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve_program(&cfg, "tool").unwrap(), non_exec);

        // Detected：binary 未在 PATH 时报错信息含 binary 名（现场重探语义由 U2 集成验证）
        let detected_missing = HarnessUserConfig::default();
        assert!(resolve_program(&detected_missing, "definitely-not-on-path-xyz").is_err());
    }

    // ── U6 (R-B)：launch 解析接真实用户配置 ────────────────────────────────

    #[test]
    fn compose_launch_args_extra_args_first_flag_then_prompt() {
        let plan = LaunchPlan {
            program: PathBuf::from("/usr/local/bin/omp"),
            extra_args: vec!["--model".to_string(), "k3".to_string()],
            unattended_flag: vec!["--approval-mode=yolo".to_string()],
            env: BTreeMap::new(),
            prompt_channel: PromptChannel::Argv,
            argv_prefix: vec![],
            interactive_argv_prefix: vec![],
            headless_flags: vec!["-p".to_string()],
            model_args: vec!["--model".to_string()],
            json_args: vec![],
            resume_args: vec![],
            session_prealloc_args: vec![],
            system_prompt_args: vec![],
            interactive_env: Default::default(),
        };
        // SpawnRequest doc 契约：用户 extra_args 在前、desktop 注入 flag 在后
        //（覆盖用户同名 flag）、prompt 收尾
        let args = compose_launch_args(&plan, true, "PROMPT", None, None, None);
        assert_eq!(
            args,
            vec!["-p", "--model", "k3", "--approval-mode=yolo", "PROMPT"],
            "unattended=true 时 args 必须含 headless 与放行 flag 且顺序正确"
        );
        assert_eq!(
            compose_launch_args(&plan, false, "PROMPT", None, None, None),
            vec!["-p", "--model", "k3", "PROMPT"],
            "unattended=false 不得追加放行 flag（headless 始终在）"
        );
    }

    /// 模型解析：两家真实输出 fixture 钉形状（opencode 纯行 / omp 分组表格，
    /// 表头行 `│ model │` 不得误收）。
    #[test]
    fn parse_models_output_handles_both_providers() {
        let oc = parse_models_output(
            "opencode",
            "opencode/glm-5.3-flash-free\nzai-coding-plan/glm-4.7\nnot-a-model-line\n",
        );
        assert_eq!(
            oc,
            vec![
                ModelEntry {
                    id: "opencode/glm-5.3-flash-free".into(),
                    group: Some("opencode".into())
                },
                ModelEntry {
                    id: "zai-coding-plan/glm-4.7".into(),
                    group: Some("zai-coding-plan".into())
                },
            ]
        );
        let omp_out = concat!(
            "kimi-code (7)\n",
            "┌───────────┬─────────┐\n",
            "│ model     │ context │\n",
            "├───────────┼─────────┤\n",
            "│ k3        │      1M │\n",
            "│ kimi-k2.5 │    262K │\n",
        );
        let omp = parse_models_output("omp", omp_out);
        assert_eq!(
            omp,
            vec![
                ModelEntry {
                    id: "k3".into(),
                    group: Some("kimi-code".into())
                },
                ModelEntry {
                    id: "kimi-k2.5".into(),
                    group: Some("kimi-code".into())
                },
            ]
        );
    }

    /// model id 校验：正常 id 放行；argv 注入形状（换行/空白/flag 前缀/
    /// 空/超长）拒绝。
    #[test]
    fn validate_model_id_rejects_injection_shapes() {
        assert!(validate_model_id("zai-coding-plan/glm-4.7").is_ok());
        assert!(validate_model_id("k3").is_ok());
        for bad in ["", "k3 -x", "k3\n--flag", "--flag", &"a".repeat(129)] {
            assert!(validate_model_id(bad).is_err(), "应拒绝: {bad:?}");
        }
    }

    /// compose：model 位于 unattended flag 之后、prompt 位之前。
    #[test]
    fn compose_launch_args_places_model_before_prompt() {
        let plan = LaunchPlan {
            program: PathBuf::from("/usr/local/bin/omp"),
            extra_args: vec![],
            unattended_flag: vec!["--approval-mode=yolo".to_string()],
            env: BTreeMap::new(),
            prompt_channel: PromptChannel::Argv,
            argv_prefix: vec![],
            interactive_argv_prefix: vec![],
            headless_flags: vec!["-p".to_string()],
            model_args: vec!["--model".to_string()],
            json_args: vec![],
            resume_args: vec![],
            session_prealloc_args: vec![],
            system_prompt_args: vec![],
            interactive_env: Default::default(),
        };
        assert_eq!(
            compose_launch_args(&plan, true, "PROMPT", None, Some("k3"), None),
            vec!["-p", "--approval-mode=yolo", "--model", "k3", "PROMPT"],
        );
    }

    /// F-PI：pi 的 argv 形态——`-p --approve`（MCP 注入需信任项目文件），
    /// 无放行 flag，prompt 位置参数直传。
    #[test]
    fn compose_launch_args_pi_headless_with_approve() {
        let plan = LaunchPlan {
            program: PathBuf::from("/usr/local/bin/pi"),
            extra_args: vec![],
            unattended_flag: vec![],
            env: BTreeMap::new(),
            prompt_channel: PromptChannel::Argv,
            argv_prefix: vec![],
            interactive_argv_prefix: vec![],
            headless_flags: vec!["-p".to_string(), "--approve".to_string()],
            model_args: vec!["--model".to_string()],
            json_args: vec!["--mode".to_string(), "json".to_string()],
            resume_args: vec!["--session".to_string()],
            session_prealloc_args: vec![],
            system_prompt_args: vec![],
            interactive_env: Default::default(),
        };
        assert_eq!(
            compose_launch_args(&plan, true, "LONG PROMPT", None, None, None),
            vec!["-p", "--approve", "--mode", "json", "LONG PROMPT"],
            "无放行 flag 时 unattended=true 不追加任何项"
        );
        // U11：续跑 session 紧随其后（payload 之前）
        assert_eq!(
            compose_launch_args(&plan, true, "P", None, None, Some("ses_pi1")),
            vec![
                "-p",
                "--approve",
                "--mode",
                "json",
                "--session",
                "ses_pi1",
                "P"
            ],
        );
        assert_eq!(
            compose_launch_args(&plan, true, "P", None, Some("kimi-coding/k3"), None),
            vec![
                "-p",
                "--approve",
                "--mode",
                "json",
                "--model",
                "kimi-coding/k3",
                "P"
            ],
        );
    }

    #[test]
    fn pi_model_list_requires_table_rows_not_login_guidance() {
        let empty =
            "No models available. Use /login to log into a provider via OAuth or API key.\n";
        assert!(parse_models_output("pi", empty).is_empty());
        let output = concat!(
            "Checking configuration\n",
            "provider model context\n",
            "acme small 16K\n",
            "No models available.\n",
            "Login required\n",
        );
        let models = parse_models_output("pi", output);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "acme/small");
        let compact = parse_models_output("pi", "provider model\nlocal preview\n");
        assert_eq!(compact[0].id, "local/preview");
        let recorded = include_str!("../../../fixtures/harness/pi/1.3.0/models.txt");
        assert_eq!(parse_models_output("pi", recorded).len(), 59);
    }

    /// F-PI：pi --list-models 表格解析（表头跳过，provider/model 组 id）。
    #[test]
    fn parse_pi_models_table() {
        let out = concat!(
            "provider     model                      context  max-out  thinking  images\n",
            "kimi-coding  k3                         1.0M     131.1K   yes       yes\n",
            "openai       gpt-4.1                    1.0M     32.8K    no        no\n",
        );
        assert_eq!(
            parse_models_output("pi", out),
            vec![
                ModelEntry {
                    id: "kimi-coding/k3".into(),
                    group: Some("kimi-coding".into())
                },
                ModelEntry {
                    id: "openai/gpt-4.1".into(),
                    group: Some("openai".into())
                },
            ]
        );
    }

    /// F-ACC-6 回归：opencode 对位置参数 lstat 判附件，多行长 prompt 被
    /// 当路径 ENAMETOOLONG——FileAttach 渠道 argv 只留 -f + 短指令。
    #[test]
    fn compose_launch_args_file_attach_avoids_long_positional() {
        let plan = LaunchPlan {
            program: PathBuf::from("/opencode/bin/opencode"),
            extra_args: vec![],
            unattended_flag: vec!["--auto".to_string()],
            env: BTreeMap::new(),
            prompt_channel: PromptChannel::FileAttach,
            argv_prefix: vec!["run".to_string()],
            interactive_argv_prefix: vec![],
            headless_flags: vec![],
            model_args: vec!["--model".to_string()],
            json_args: vec![],
            resume_args: vec![],
            session_prealloc_args: vec![],
            system_prompt_args: vec![],
            interactive_env: Default::default(),
        };
        let long_prompt = "You are executing tickets…\nrule 1\nrule 2";
        let args = compose_launch_args(
            &plan,
            true,
            long_prompt,
            Some(Path::new("/rt/transcripts/h/exec-1.prompt.md")),
            None,
            None,
        );
        assert_eq!(
            args,
            vec![
                "run",
                "--auto",
                ATTACH_MESSAGE,
                "-f",
                "/rt/transcripts/h/exec-1.prompt.md"
            ]
        );
        assert!(
            !args.iter().any(|a| a.contains('\n')),
            "argv 不得再含多行 prompt: {args:?}"
        );
        // 渠道为 FileAttach 但文件缺失 → 防御性回落 argv prompt
        let fallback = compose_launch_args(&plan, true, long_prompt, None, None, None);
        assert_eq!(fallback.last().map(String::as_str), Some(long_prompt));
    }

    #[test]
    fn resolve_launch_requires_enabled_user_config() {
        let dir = tempfile::tempdir().unwrap();
        // 无配置 → Err（含可读文案）
        let err = resolve_launch(dir.path(), "omp").unwrap_err();
        assert!(err.contains("omp"), "{err}");
        // 未启用 → Err
        upsert_config(
            dir.path(),
            "omp",
            HarnessUserConfig {
                enabled: false,
                ..Default::default()
            },
        )
        .unwrap();
        let err = resolve_launch(dir.path(), "omp").unwrap_err();
        assert!(err.contains("未启用"), "{err}");
        // enabled + Manual 可执行路径 → program/flags/extra_args 如实解析
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tool = dir.path().join("omp-tool");
            std::fs::write(&tool, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            upsert_config(
                dir.path(),
                "omp",
                HarnessUserConfig {
                    enabled: true,
                    binary: BinarySource::Manual {
                        path: tool.display().to_string(),
                    },
                    extra_args: vec!["--model".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
            let plan = resolve_launch(dir.path(), "omp").unwrap();
            assert_eq!(plan.program, tool);
            assert_eq!(
                plan.unattended_flag,
                vec!["--approval-mode=yolo".to_string()]
            );
            assert_eq!(plan.headless_flags, vec!["-p".to_string()]);
            assert_eq!(plan.extra_args, vec!["--model".to_string()]);
        }
        // 未知 provider → Err
        assert!(resolve_launch(dir.path(), "definitely-not-a-provider").is_err());
    }

    #[test]
    fn sanitized_env_filters_reserved_keys_defensively() {
        // 保存时 validate_env 已拒绝保留键；这里防御手工改写的 config.json
        let mut env = BTreeMap::new();
        env.insert("MY_FLAG".to_string(), "1".to_string());
        for reserved in ["OMT_RUNTIME_DIR", "OMT_HOME", "PATH"] {
            env.insert(reserved.to_string(), "/evil".to_string());
        }
        let plan = LaunchPlan {
            program: PathBuf::from("/bin/omp"),
            extra_args: vec![],
            unattended_flag: vec![],
            env,
            prompt_channel: PromptChannel::Argv,
            argv_prefix: vec![],
            interactive_argv_prefix: vec![],
            headless_flags: vec![],
            model_args: vec!["--model".to_string()],
            json_args: vec![],
            resume_args: vec![],
            session_prealloc_args: vec![],
            system_prompt_args: vec![],
            interactive_env: Default::default(),
        };
        let filtered = plan.sanitized_env();
        assert_eq!(filtered.len(), 1, "{filtered:?}");
        assert_eq!(filtered.get("MY_FLAG").map(String::as_str), Some("1"));
    }

    #[test]
    fn launch_preview_projects_env_keys_never_values() {
        // §3.1 secrets 纪律：预览只回键名，任何位置不得出现 env 值
        let mut env = BTreeMap::new();
        env.insert("API_KEY".to_string(), "sk-secret-value".to_string());
        let plan = LaunchPlan {
            program: PathBuf::from("/bin/omp"),
            extra_args: vec!["--model".to_string()],
            unattended_flag: vec!["--approval-mode=yolo".to_string()],
            env,
            prompt_channel: PromptChannel::Argv,
            argv_prefix: vec![],
            interactive_argv_prefix: vec![],
            headless_flags: vec![],
            model_args: vec!["--model".to_string()],
            json_args: vec![],
            resume_args: vec![],
            session_prealloc_args: vec![],
            system_prompt_args: vec![],
            interactive_env: Default::default(),
        };
        let value = launch_preview_value(&plan);
        let keys: Vec<&str> = value["envKeys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap())
            .collect();
        assert_eq!(keys, vec!["API_KEY"]);
        let text = serde_json::to_string(&value).unwrap();
        assert!(!text.contains("sk-secret-value"), "{text}");
        assert_eq!(value["program"], "/bin/omp");
        assert_eq!(value["args"], serde_json::json!(["--model"]));
        assert_eq!(
            value["unattendedFlag"],
            serde_json::json!(["--approval-mode=yolo"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn harness_entry_projects_state_from_binary_source() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        std::fs::write(&tool, "#!/bin/sh\necho v9\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let d = descriptor_of("omp").unwrap();

        // Manual + 探针成功 → ready
        let ready = harness_entry(
            d,
            Some(&HarnessUserConfig {
                enabled: true,
                binary: BinarySource::Manual {
                    path: tool.display().to_string(),
                },
                extra_args: vec!["--model".to_string(), "k3".to_string()],
                env: BTreeMap::from([("MY_FLAG".to_string(), "1".to_string())]),
            }),
        );
        assert_eq!(ready["state"], "ready");
        assert_eq!(ready["installed"], true);
        assert_eq!(ready["detectedVersion"], "v9");
        assert_eq!(ready["binarySource"], "manual");
        // U7：设置页回显已存 extra_args/env（v1 值为字面量）——缺失会让任何
        // 保存以空值全量替换既有配置
        assert_eq!(ready["extraArgs"], serde_json::json!(["--model", "k3"]));
        assert_eq!(ready["env"], serde_json::json!({ "MY_FLAG": "1" }));

        // Manual + 探针失败 → pendingVerification（「待验证」）
        let pending = harness_entry(
            d,
            Some(&HarnessUserConfig {
                enabled: true,
                binary: BinarySource::Manual {
                    path: dir.path().join("missing").display().to_string(),
                },
                ..Default::default()
            }),
        );
        assert_eq!(pending["state"], "pendingVerification");
        assert_eq!(pending["installed"], false, "F-U1-5：路径缺失不得报已安装");

        // Detected projection without probing an installed real harness.
        let mut missing = *d;
        missing.binary_name = "omt-nonexistent-harness-u17";
        let projected = harness_entry(&missing, None);
        let installed = projected["installed"].as_bool().unwrap();
        let state = projected["state"].as_str().unwrap();
        assert_eq!(
            installed,
            state == "ready",
            "Detected 投影：installed 与 state 必须自洽"
        );
        assert_eq!(projected["binarySource"], "detected");
    }

    #[test]
    fn list_value_projects_every_registry_entry() {
        let tmp = tempfile::tempdir().unwrap();
        for d in REGISTRY {
            upsert_config(
                tmp.path(),
                d.id,
                HarnessUserConfig {
                    binary: BinarySource::Manual {
                        path: tmp.path().join("missing").display().to_string(),
                    },
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let value = list_value(tmp.path()).unwrap();
        let ids: Vec<&str> = value["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["id"].as_str().unwrap())
            .collect();
        let expected: Vec<&str> = REGISTRY.iter().map(|d| d.id).collect();
        assert_eq!(ids, expected);
        assert!(
            value["harnesses"][0].get("env").is_some(),
            "投影与桌面端 harness_list 同形"
        );
    }

    #[test]
    fn models_value_rejects_unknown_harness() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(models_value(tmp.path(), "nope")
            .unwrap_err()
            .contains("nope"));
    }

    /// F-ACC-13（自桌面端 harness.rs 移入，A4 下沉）：登录/列模型解析不要求
    /// enabled（先登录后启用是常态流）。
    #[test]
    fn resolve_listing_program_works_without_enabled_config() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("omp-tool");
        std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        upsert_config(
            dir.path(),
            "omp",
            HarnessUserConfig {
                enabled: false,
                binary: BinarySource::Manual {
                    path: tool.display().to_string(),
                },
                ..Default::default()
            },
        )
        .unwrap();
        let p = resolve_listing_program(dir.path(), "omp").expect("未启用也应解析出登录 binary");
        assert_eq!(p, tool);
        // Manual 路径不存在 → 可读错误（不静默回落 Detected）
        upsert_config(
            dir.path(),
            "omp",
            HarnessUserConfig {
                enabled: false,
                binary: BinarySource::Manual {
                    path: dir.path().join("nope").display().to_string(),
                },
                ..Default::default()
            },
        )
        .unwrap();
        let err = resolve_listing_program(dir.path(), "omp").unwrap_err();
        assert!(err.contains("不存在"), "{err}");
    }
}
