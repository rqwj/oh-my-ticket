//! 子项目 2 本地工具核心（设计 §3.5 / KD-E4）：harness / exec / policy 的
//! JSON 进、JSON 出。CLI 动词与 MCP 工具（omt-runtime 的 LocalImpl）只做
//! 参数搬运，语义全部在这里——两面行为一致，测试也只需一处。

use std::path::{Path, PathBuf};
use std::time::Duration;

use omt_domain::error::Problem;
use serde_json::{json, Value};

use crate::executor::LaunchTarget;
use crate::policy::LaunchOrigin;

pub struct Ctx {
    pub runtime_dir: PathBuf,
    /// 拉起 shim 的 `omt` 二进制（即当前进程的 current_exe）。
    pub omt_bin: PathBuf,
    /// 同目录的 `omt-daemon`（缺失时只能连接已在线的 daemon）。
    pub daemon_bin: Option<PathBuf>,
}

fn invalid(field: &str, message: impl Into<String>) -> Problem {
    let field = field.to_string();
    Problem::with_details("INVALID_INPUT", message.into(), |d| {
        d.insert("field".into(), field.into());
    })
}

fn not_found(message: impl Into<String>) -> Problem {
    Problem::new("NOT_FOUND", message.into())
}

fn io(message: impl Into<String>) -> Problem {
    Problem::new("IO", message.into())
}

fn launch_problem(err: String) -> Problem {
    let (code, message, field) = crate::launch::problem_from_launch_error(&err);
    Problem::with_details(code, message, |d| {
        if let Some(field) = field {
            d.insert("field".into(), field.into());
        }
    })
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// 本地工具路径的 argv 脱敏（§49 sanitize 漏网）：`sanitize_args` 只看以
/// key/token/secret/password 结尾的 flag，`["--auth", "sk-abc"]`、
/// `["-H", "Authorization: Bearer xyz"]` 会原样漏出。本地工具的输出直接进
/// 主控 agent 的上下文——在 `sanitize_args` 之上再逐词过 `sanitize_line`
///（sk- 前缀 / Bearer / key=value 形态），宁枉勿纵。
fn sanitize_args_deep(args: &[String]) -> Vec<String> {
    omt_harness::sanitize::sanitize_args(args)
        .into_iter()
        .map(|arg| omt_harness::sanitize::sanitize_line(&arg))
        .collect()
}

/// KTD6：终端主 agent 的独立派发身份。shim 在 interactive+master 的 exec 里
/// 注入 `OMT_MASTER_EXEC=<homeId>/<agentId>/<execId>`（代替 OMT_EXEC_ID），
/// `omt mcp` 桥以 `--actor master:<execId>` 与之配对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterIdentity {
    pub home_id: String,
    pub agent_id: String,
    pub exec_id: String,
}

/// 本进程环境里的 master 标记（KTD6）。只报告存在性；是否可信由
/// [`validate_master_identity`] 逐项校验。
pub fn master_marker() -> Option<String> {
    std::env::var("OMT_MASTER_EXEC")
        .ok()
        .filter(|v| !v.is_empty())
}

/// KTD6 服务端校验：标记必须在 agent 记录里坐实——
/// 1. 形状 `<homeId>/<agentId>/<execId>`（三段非空、segment 校验防穿越）；
/// 2. `actor`（mcp-config 注入的 `--actor`，形如 `master:<execId>` 或
///    `exec:<execId>`）给出时必须与标记指向同一个 exec——worker 桥的
///    `exec:*` actor 配 master 标记属于身份错配，拒绝；
/// 3. 该 exec 记录为 interactive + master 角色；
/// 4. shim 身份存活（`shim_alive` 严格判定——伪造或已死的标记一律不过）。
///
/// 校验失败按嵌套调用处理（KTD6），Err 载明原因供拒绝信息使用。
pub fn validate_master_identity(
    runtime_dir: &Path,
    marker: &str,
    actor: Option<&str>,
) -> Result<MasterIdentity, String> {
    let mut parts = marker.splitn(3, '/');
    let identity = match (parts.next(), parts.next(), parts.next()) {
        (Some(home), Some(agent), Some(exec))
            if !home.is_empty() && !agent.is_empty() && !exec.is_empty() =>
        {
            MasterIdentity {
                home_id: home.to_string(),
                agent_id: agent.to_string(),
                exec_id: exec.to_string(),
            }
        }
        _ => return Err(format!("OMT_MASTER_EXEC 形状非法：{marker:?}")),
    };
    if let Some(err) = crate::agents::validate_home_id(&identity.home_id).err() {
        return Err(format!("OMT_MASTER_EXEC 的 homeId 非法：{err}"));
    }
    if let Some(err) = crate::layout::validate_segment("agent id", &identity.agent_id).err() {
        return Err(format!("OMT_MASTER_EXEC 的 agentId 非法：{err}"));
    }
    if let Some(err) = crate::layout::validate_segment("exec id", &identity.exec_id).err() {
        return Err(format!("OMT_MASTER_EXEC 的 execId 非法：{err}"));
    }
    if let Some(actor) = actor {
        if actor != format!("master:{}", identity.exec_id) {
            return Err(format!(
                "master 标记与 MCP actor 不一致（actor {actor:?} 不是本 exec 的 master 身份）"
            ));
        }
    }
    let agent = crate::agents::get_agent(runtime_dir, &identity.home_id, &identity.agent_id)
        .map_err(|e| format!("读取 agent 记录失败：{e}"))?
        .ok_or_else(|| {
            format!(
                "master 标记指向不存在的 agent（{}/{}/{}）",
                identity.home_id, identity.agent_id, identity.exec_id
            )
        })?;
    let exec = agent
        .execs
        .iter()
        .find(|e| e.exec_id == identity.exec_id)
        .ok_or_else(|| {
            format!(
                "master 标记指向不存在的 exec（{}/{}/{}）",
                identity.home_id, identity.agent_id, identity.exec_id
            )
        })?;
    if exec.mode != crate::agents::ExecMode::Interactive {
        return Err(format!(
            "master 标记指向的 exec {} 不是交互式（headless exec 无派发身份）",
            identity.exec_id
        ));
    }
    if exec.role != crate::agents::ExecRole::Master {
        return Err(format!(
            "master 标记指向的 exec {} 角色不是 master（takeover/worker 受嵌套闸门约束）",
            identity.exec_id
        ));
    }
    if !crate::control::shim_alive(exec) {
        return Err(format!(
            "master 标记指向的 exec {} 的 shim 已不在运行（身份随会话结束失效）",
            identity.exec_id
        ));
    }
    // §89 F-TERM-109：标记绑定调用进程——本进程的祖先链必须包含该 master
    // 的 shim（harness 与注入的 omt mcp 桥都是 shim 的后代）。平行进程从
    // agent 记录里捡到一个活 master 的三段 id 不足以通过校验。
    let Some(shim_pid) = exec.shim_pid else {
        return Err(format!(
            "master 标记指向的 exec {} 没有 shim 身份，拒绝",
            identity.exec_id
        ));
    };
    let ancestors = crate::executor::ancestor_pids();
    let Some(position) = ancestors.iter().position(|&p| p == shim_pid) else {
        return Err(format!(
            "master 标记与调用进程不符（本进程不是 exec {} 的 shim 的后代）",
            identity.exec_id
        ));
    };
    // §91 F-TERM-122：**最近的 exec-shim 祖先**必须是该 master 自己的 shim。
    // spawn_shim 只 setsid 不 double-fork：master 经 omt mcp 桥派出的子
    // agent 的 shim 是桥的子进程，其整条谱系的祖先链里同样有 master 的
    // shim——单查包含关系挡不住子 agent 冒充（还能借 master 开关在
    // allowFromCli=false 时派发、伪造血缘进入 master 可停范围）。这里逐个
    // 看调用者与 master shim 之间的祖先：夹着任何一个别的 exec-shim（argv
    // 含 `exec-shim <home> <agent> <exec>`）即拒绝。
    for pid in &ancestors[0..position] {
        let Some(argv) = crate::executor::process_argv(*pid) else {
            continue;
        };
        if let Some(verb_at) = argv.iter().position(|a| a == "exec-shim") {
            let exec_of_that_shim = argv.get(verb_at + 3).cloned().unwrap_or_default();
            return Err(format!(
                "master 标记与调用进程不符（本进程属于另一个 exec（{exec_of_that_shim}）的 shim 谱系，不是 exec {} 的 master）",
                identity.exec_id
            ));
        }
    }
    Ok(identity)
}

/// §89 F-TERM-110：校验通过的 master 只能停止**自己派出的子 agent**——
/// 目标 exec 所在 agent 的 parent 必须指向该 master（R30 同一父子口径）。
/// 不限范围的 stop 会把可被提示注入的 LLM 主 agent 变成全局终止开关
///（别的终端主 agent、桌面端启动的 exec 都不该被它停掉）。
pub fn master_may_stop(
    runtime_dir: &Path,
    master: &MasterIdentity,
    exec_id: &str,
) -> Result<(), Problem> {
    let Some(loc) = crate::control::find_exec(runtime_dir, exec_id).map_err(io)? else {
        // exec 不存在——交给 exec_stop 的 NOT_FOUND 语义
        return Ok(());
    };
    let parent_matches = loc
        .agent
        .parent
        .as_ref()
        .is_some_and(|p| p.home_id == master.home_id && p.agent_id == master.agent_id);
    if !parent_matches {
        return Err(Problem::with_details(
            "POLICY_DENIED",
            format!("终端主 agent 只能停止自己派出的子 agent（exec {exec_id} 不属于它）"),
            |d| {
                d.insert("field".into(), "masterStopScope".into());
            },
        ));
    }
    Ok(())
}

/// 本地工具路径的 harness 投影：与桌面端设置页同源，但 env 只给键名、extraArgs
/// 脱敏——工具输出会进入主控 agent 的上下文与 transcript（secrets 纪律）。
pub fn harness_list(ctx: &Ctx) -> Result<Value, Problem> {
    let mut value = omt_harness::harness::list_value(&ctx.runtime_dir).map_err(io)?;
    if let Some(entries) = value["harnesses"].as_array_mut() {
        for entry in entries {
            let keys: Vec<Value> = entry["env"]
                .as_object()
                .map(|env| env.keys().map(|k| json!(k)).collect())
                .unwrap_or_default();
            let args: Vec<String> = entry["extraArgs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let args = if entry["id"] == "codex" {
                omt_harness::sanitize::sanitize_codex_args(&args)
            } else {
                args
            };
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("env");
                obj.insert("envKeys".into(), Value::Array(keys));
                obj.insert("extraArgs".into(), json!(sanitize_args_deep(&args)));
            }
        }
    }
    Ok(value)
}

pub fn harness_models(ctx: &Ctx, harness: &str) -> Result<Value, Problem> {
    if omt_harness::harness::descriptor_of(harness).is_none() {
        return Err(invalid("harness", format!("未知的 harness：{harness}")));
    }
    omt_harness::harness::models_value(&ctx.runtime_dir, harness).map_err(io)
}

pub fn policy_show(ctx: &Ctx) -> Result<Value, Problem> {
    let source = if crate::layout::policy_file(&ctx.runtime_dir).is_file() {
        "file"
    } else {
        "default"
    };
    let policy = crate::policy::load(&ctx.runtime_dir)?;
    Ok(json!({
        "policy": policy,
        "source": source,
        "path": crate::layout::policy_file(&ctx.runtime_dir).display().to_string(),
    }))
}

/// Q-3：解析目标 home → (homeId, .omt 路径, kind)，一律以 daemon 的映射为准。
/// MCP 只接受已服务的 `homeId`（`home` 键被忽略，MCP 不能借它声明 home，R7）；
/// CLI 另认 `home`（路径或 homeId），给出已初始化但未被服务的路径时经
/// DaemonLink::connect 声明。§49 Q-13 先判后声明：声明**之前**先对规范路径
/// 预判 workspace 范围——被拒的请求不得先在 daemon 里留下已登记的 home。
/// §49「MCP 的 homeId 也按路径匹配」：路径匹配（及随后的按路径声明）是
/// CLI 专属——MCP 的 `homeId` 出现路径形态（含路径分隔符）直接 INVALID_INPUT，
/// 不再尝试按规范路径解析到已服务的 home。
pub(crate) fn resolve_home(
    ctx: &Ctx,
    origin: LaunchOrigin,
    args: &Value,
    user_home: Option<&Path>,
    master: Option<&MasterIdentity>,
) -> Result<(String, PathBuf, String), Problem> {
    let cli_home = match origin {
        LaunchOrigin::Cli => opt_str(args, "home"),
        _ => None,
    };
    let wanted = opt_str(args, "homeId")
        .or(cli_home)
        .ok_or_else(|| invalid("homeId", "需要 homeId（CLI：全局 --home）"))?;
    if origin != LaunchOrigin::Cli && wanted.contains(std::path::MAIN_SEPARATOR) {
        return Err(invalid(
            "homeId",
            "MCP 只接受 homeId；按路径查找 / 声明 home 是 CLI 专属（--home）",
        ));
    }
    let served = crate::daemon_link::served_homes(&ctx.runtime_dir, ctx.daemon_bin.as_deref())
        .map_err(io)?;
    let canonical = std::fs::canonicalize(wanted).ok();
    if let Some(home) = served.iter().find(|h| {
        h.home_id == wanted
            || (origin == LaunchOrigin::Cli
                && canonical
                    .as_ref()
                    .is_some_and(|c| std::fs::canonicalize(&h.path).ok().as_ref() == Some(c)))
    }) {
        // F-TERM-113：master 派发的目标工作区必须还在桌面端图标栏列表里
        //（rail.json 镜像；非 master 的 CLI / MCP 派发不受影响）
        if master.is_some() {
            if let Some(denial) = rail_denial(ctx, &home.path) {
                return Err(denial);
            }
        }
        return Ok((home.home_id.clone(), home.path.clone(), home.kind.clone()));
    }
    if cli_home.is_some() {
        if let Some(path) = canonical.filter(|p| p.join("omt.db").is_file()) {
            // F-TERM-113：master 经 CLI --home 派发同样受 rail 约束（先判后
            // 声明——被拒的请求不得在 daemon 里留下已登记的 home）
            if master.is_some() {
                if let Some(denial) = rail_denial(ctx, &path) {
                    return Err(denial);
                }
            }
            return declare_and_resolve(ctx, &path, user_home);
        }
    }
    // KTD13 / R29：master 派发到尚未打开的工作区——按 homeId 在 known-homes
    // 目录里登记过的条目解析路径，再走同一声明路径（目标 daemon 打开数满
    // 时 daemon 会以 QUOTA_EXCEEDED 拒绝，这里点名工作区与配额）。仅限
    // 已校验的 master 身份；其他 MCP 调用方维持「只认已服务 homeId」。
    // F-TERM-113：known-homes 只用于解析路径——解析出的工作区不在图标栏
    // 列表（rail.json 镜像）同样拒绝，且在声明**之前**判。
    if master.is_some() && !wanted.contains(std::path::MAIN_SEPARATOR) {
        if let Some(path) = known_home_path_of(ctx, wanted)? {
            if let Some(denial) = rail_denial(ctx, &path) {
                return Err(denial);
            }
            return declare_and_resolve(ctx, &path, user_home);
        }
    }
    Err(not_found(format!(
        "home {wanted} 不在 daemon 当前服务的 home 中"
    )))
}

/// F-TERM-113（用户决定 2026-10-30）：master 派发的 rail 闸门——工作区从
/// 桌面端图标栏列表移除后，主 agent 不能再往里派发。按路径匹配
/// rail.json 镜像（homeId 会轮换、可能为空，不适用）；rail.json 缺失或
/// 损坏时 fail closed 拒绝（主 agent 只由桌面端拉起，正常使用时文件一定
/// 存在）。非 master 的派发、桌面端自己的派发、接管、恢复会话都不经过
/// 本闸门。
fn rail_denial(ctx: &Ctx, home_path: &Path) -> Option<Problem> {
    match crate::rail::contains(&ctx.runtime_dir, home_path) {
        Ok(true) => None,
        Ok(false) => {
            let name = crate::executor::workspace_root_of(home_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| home_path.display().to_string());
            Some(Problem::with_details(
                "POLICY_DENIED",
                format!(
                    "工作区 {name} 不在桌面端列表中，主 agent 不能向它派发——请先在图标栏加回该工作区"
                ),
                |d| {
                    d.insert("field".into(), "railWorkspace".into());
                    d.insert("homePath".into(), home_path.display().to_string().into());
                },
            ))
        }
        Err(reason) => Some(Problem::with_details(
            "POLICY_DENIED",
            format!(
                "无法确认工作区 {} 是否在桌面端列表中（{reason}）——请先打开桌面端再派发",
                home_path.display()
            ),
            |d| {
                d.insert("field".into(), "railWorkspace".into());
                d.insert("homePath".into(), home_path.display().to_string().into());
            },
        )),
    }
}

/// 声明一个已初始化（含 omt.db）的 home 并解析其 `(homeId, path, kind)`。
/// §49 Q-13 judge-before-declare：全局 home / workspace 根等于用户主目录
/// 的派发在这里直接拒绝——先声明再判会在 daemon 里留下已登记的 home。
fn declare_and_resolve(
    ctx: &Ctx,
    path: &Path,
    user_home: Option<&Path>,
) -> Result<(String, PathBuf, String), Problem> {
    if let Some(denial) = pre_declare_scope_denial(path, user_home) {
        return Err(denial.into_problem());
    }
    let link = crate::daemon_link::DaemonLink::connect(
        &ctx.runtime_dir,
        "cli",
        ctx.daemon_bin.as_deref(),
        path,
        None,
    )
    .map_err(|err| quota_or_io(ctx, path, err))?;
    if let Some(id) = link.home_id_for(path) {
        // kind 取声明后握手自己的 homes[]（缺 kind → "unknown"，
        // Q-13 fail closed——绝不默认 workspace）
        let kind = link.home_kind_for(path).unwrap_or_else(|| "unknown".into());
        return Ok((id, path.to_path_buf(), kind));
    }
    Err(io(format!("home {} 声明后未出现在握手中", path.display())))
}

/// KTD13：daemon 打开配额满时把声明失败翻成点名工作区与配额的 Problem
///（QUOTA_EXCEEDED 的正文由 daemon 给出，这里补上下文）；其余错误按 IO 透传。
fn quota_or_io(ctx: &Ctx, path: &Path, err: String) -> Problem {
    if err.contains("QUOTA_EXCEEDED") || err.contains("open-homes") {
        return Problem::with_details(
            "QUOTA_EXCEEDED",
            format!(
                "工作区 {} 无法在 daemon 打开（已达打开上限；先关闭或移除部分工作区再派发）：{err}",
                path.display()
            ),
            |d| {
                d.insert("homePath".into(), path.display().to_string().into());
                d.insert(
                    "runtimeDir".into(),
                    ctx.runtime_dir.display().to_string().into(),
                );
            },
        );
    }
    io(err)
}

/// KTD13：按 homeId 查 known-homes 目录（daemon 的 `home/list-known`，cli
/// 凭据有 home 族权限）里登记过的路径。返回 None = 没登记过（调用方按
/// NOT_FOUND 走）。连接用已服务 home 的 plain RPC（只读查询，不声明）。
fn known_home_path_of(ctx: &Ctx, home_id: &str) -> Result<Option<PathBuf>, Problem> {
    let served = crate::daemon_link::served_homes(&ctx.runtime_dir, ctx.daemon_bin.as_deref())
        .map_err(io)?;
    let Some(anchor) = served.first() else {
        return Ok(None);
    };
    let rpc = crate::daemon_link::plain_connector(ctx.runtime_dir.clone(), ctx.daemon_bin.clone())(
        &anchor.path,
        &anchor.home_id,
    )
    .map_err(io)?;
    let listed = rpc("home/list-known", serde_json::json!({})).map_err(io)?;
    let entries = listed["homes"].as_array().cloned().unwrap_or_default();
    Ok(entries
        .into_iter()
        .filter(|entry| entry["lastHomeId"].as_str() == Some(home_id))
        .find_map(|entry| entry["path"].as_str().map(PathBuf::from))
        .filter(|path| path.join("omt.db").is_file()))
}

/// 声明前的路径预判（§49 Q-13）：kind 尚无 daemon 映射，按 daemon 的规范
/// 规则（homes.rs：路径 == 解析出的全局 home → global）从路径推断；workspace
/// 根等于用户主目录的判定与声明后同一函数，保证先判 / 后判结论一致。
fn pre_declare_scope_denial(
    path: &Path,
    user_home: Option<&Path>,
) -> Option<crate::policy::PolicyDenial> {
    let global_home = std::env::var_os("OMT_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".omt")));
    let is_global = global_home
        .and_then(|global| std::fs::canonicalize(global).ok())
        .is_some_and(|global| global == path);
    workspace_scope_denial(
        if is_global { "global" } else { "workspace" },
        path,
        user_home,
    )
}

/// Q-13：`workspaces: homeWorkspaceOnly` 的纯判定。全局 home，或 workspace 根
/// （与执行器同一规则 `executor::workspace_root_of`：尾段是 `.omt` 才剥掉）等于
/// 用户主目录，都会让无人值守 harness 以 $HOME 为 cwd 运行。
/// §49 fail closed：kind 未知（缺字段 / 旧 daemon 的怪值）一律按拒绝——
/// 「kind 缺失默认 workspace 放行」会把不敢确认的 home 悄悄放开。
pub fn workspace_scope_denial(
    kind: &str,
    home_path: &Path,
    user_home: Option<&Path>,
) -> Option<crate::policy::PolicyDenial> {
    let root = crate::executor::workspace_root_of(home_path);
    let at_user_home = user_home.is_some_and(|h| {
        std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone())
            == std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf())
    });
    (kind != "workspace" || at_user_home).then(|| crate::policy::PolicyDenial {
        field: "workspaces",
        reason: format!(
            "policy 只允许在 workspace 内的 home 上执行（{} 的工作目录会是用户主目录）",
            home_path.display()
        ),
    })
}

pub fn exec_start(
    ctx: &Ctx,
    origin: LaunchOrigin,
    args: &Value,
    master: Option<&MasterIdentity>,
) -> Result<Value, Problem> {
    let harness = opt_str(args, "harness").ok_or_else(|| invalid("harness", "需要 harness"))?;
    let target = match (opt_str(args, "nodeId"), opt_str(args, "runId")) {
        (Some(node), None) => LaunchTarget::Node(node),
        (None, Some(run)) => LaunchTarget::Run(run),
        _ => return Err(invalid("nodeId", "nodeId 与 runId 必须且只能给一个")),
    };
    // 先判 policy（不碰 daemon）：被拒的请求不留任何痕迹。KTD7 / §89
    // F-TERM-105：master 身份已校验时**不论来源**（MCP 桥或它自己的 Bash
    // 里跑 omt CLI）授权都读 desktop.json 的 terminalMasterDispatch，
    // 不看 allowFromMcp / allowFromCli——否则开关对 master 形同虚设；
    // 白名单照常生效。其余调用方走原有 check_launch。
    let policy = crate::policy::load(&ctx.runtime_dir)?;
    if master.is_some() {
        let settings = crate::desktop_settings::load(&ctx.runtime_dir).settings;
        crate::policy::check_launch_master(&settings, &policy, harness)
            .map_err(|d| d.into_problem())?;
    } else {
        crate::policy::check_launch(&policy, origin, harness).map_err(|d| d.into_problem())?;
    }
    // The CLI/MCP adapter resolves (and may declare) homes before launch::start.
    // Reject unsupported workers here too, before any daemon-side mutation.
    crate::launch::ensure_execution_supported(
        &crate::spec::LaunchMode::Headless,
        crate::agents::ExecRole::Worker,
        harness,
    )
    .map_err(launch_problem)?;
    // §49 maxDurationSec 校验：0 / <60 / 非整数（"600"、30.5、-1）一律
    // INVALID_INPUT——非整数此前被静默忽略改用 policy 上限；0/30 则会被
    // watchdog 首个 tick 以 MaxDuration 杀掉、run 无人认领。
    let requested = match args.get("maxDurationSec") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let secs = value
                .as_u64()
                .filter(|n| *n >= crate::policy::MIN_DURATION_SEC);
            let secs = secs.ok_or_else(|| {
                invalid(
                    "maxDurationSec",
                    format!(
                        "maxDurationSec 必须为不小于 {} 的整数秒（当前值 {value}）",
                        crate::policy::MIN_DURATION_SEC
                    ),
                )
            })?;
            Some(Duration::from_secs(secs))
        }
    };
    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    let (home_id, home_path, home_kind) =
        resolve_home(ctx, origin, args, user_home.as_deref(), master)?;
    if let Some(denial) = workspace_scope_denial(&home_kind, &home_path, user_home.as_deref()) {
        return Err(denial.into_problem());
    }
    let rpc = crate::daemon_link::plain_connector(ctx.runtime_dir.clone(), ctx.daemon_bin.clone())(
        &home_path, &home_id,
    )
    .map_err(io)?;
    // KTD8：父子关联由服务端写入——master 派发时从已校验身份推导 parent，
    // 模型传入的 parentAgentId 一律忽略（伪造不了别人的父子关系）；非
    // master 调用保留 Q-7 语义（同 home 的显式指定）。
    let parent = match master {
        Some(identity) => Some(crate::agents::AgentParent {
            home_id: identity.home_id.clone(),
            agent_id: identity.agent_id.clone(),
        }),
        None => opt_str(args, "parentAgentId").map(|agent_id| crate::agents::AgentParent {
            home_id: home_id.clone(),
            agent_id: agent_id.to_string(),
        }),
    };
    let request = crate::launch::LaunchRequest {
        runtime_dir: &ctx.runtime_dir,
        omt_bin: &ctx.omt_bin,
        home_id: &home_id,
        home_path: &home_path,
        target,
        origin,
        harness,
        // CLI / MCP 派发总是无人值守：附加 descriptor 的无人值守参数（pi `--auto`、
        // omp `--approval-mode=yolo`），等效桌面端派发但没有派发弹窗那一步人工确认。
        // approvalMode=inherit 只表示派发方不能改它（harness 配置里没有该开关）。
        unattended: true,
        model: opt_str(args, "model"),
        resume_session: None,
        target_agent_id: opt_str(args, "agentId"),
        parent,
        max_duration: Some(crate::policy::effective_max_duration(&policy, requested)),
        mode: crate::spec::LaunchMode::Headless,
        role: crate::agents::ExecRole::Worker,
        master_dispatch: master.is_some(),
    };
    let resume_session = match request.target_agent_id {
        Some(agent_id) => {
            let agent = crate::agents::get_agent(&ctx.runtime_dir, &home_id, agent_id)
                .map_err(io)?
                .ok_or_else(|| not_found(format!("agent {agent_id} 不存在")))?;
            // R22：接管期间该 agent 视为忙碌——任何以它为目标的派发（包括
            // 这里的 MCP 续跑）都被拒绝，直到接管终端退出且用户完成状态裁决
            if matches!(
                agent.status,
                crate::agents::AgentRecordStatus::Starting
                    | crate::agents::AgentRecordStatus::Running
            ) {
                return Err(Problem::with_details(
                    "POLICY_DENIED",
                    format!("agent {agent_id} 正在运行或正被接管，续跑被拒绝"),
                    |d| {
                        d.insert("field".into(), "agentBusy".into());
                    },
                ));
            }
            if agent.execs.iter().any(|e| e.pending_status_decision) {
                return Err(Problem::with_details(
                    "POLICY_DENIED",
                    format!("agent {agent_id} 的接管会话已结束，等待用户裁决 ticket 状态后再续跑"),
                    |d| {
                        d.insert("field".into(), "agentBusy".into());
                    },
                ));
            }
            agent.last_session_id
        }
        None => None,
    };
    let request = crate::launch::LaunchRequest {
        resume_session: resume_session.as_deref(),
        ..request
    };
    let outcome = crate::launch::start(&|m, p| rpc(m, p), &request).map_err(launch_problem)?;
    serde_json::to_value(outcome).map_err(|e| io(e.to_string()))
}

/// Q-4：停止不受 allowFrom* 与 policy 文件有效性约束——拒绝启动是安全方向，拒绝
/// 停止反而危险。被派发的 agent 不能停止，由 LocalImpl 的嵌套标记检查拦截（Q-12）。
pub fn exec_stop(ctx: &Ctx, exec_id: &str) -> Result<Value, Problem> {
    crate::layout::validate_segment("exec_id", exec_id).map_err(|e| invalid("execId", e))?;
    if crate::control::find_exec(&ctx.runtime_dir, exec_id)
        .map_err(io)?
        .is_none()
    {
        return Err(not_found(format!("exec {exec_id} 不存在")));
    }
    crate::control::stop_exec(&ctx.runtime_dir, exec_id).map_err(io)?;
    Ok(json!({ "execId": exec_id, "stopped": true }))
}

pub fn exec_status(ctx: &Ctx, exec_id: &str) -> Result<Value, Problem> {
    crate::layout::validate_segment("exec_id", exec_id).map_err(|e| invalid("execId", e))?;
    let loc = crate::control::find_exec(&ctx.runtime_dir, exec_id)
        .map_err(io)?
        .ok_or_else(|| not_found(format!("exec {exec_id} 不存在")))?;
    let mut exec = serde_json::to_value(&loc.exec).map_err(|e| io(e.to_string()))?;
    exec["binaryArgs"] = json!(sanitize_args_deep(&loc.exec.binary_args));
    let active =
        crate::control::exec_active(&ctx.runtime_dir, &loc.home_id, &loc.agent.id, exec_id);
    Ok(json!({
        "homeId": loc.home_id,
        "agent": {
            "id": loc.agent.id,
            "displayName": loc.agent.display_name,
            "harness": loc.agent.harness,
            "status": loc.agent.status,
            "attachment": loc.agent.attachment,
            "parent": loc.agent.parent,
            // F-TERM-211：读 agent.parent（KTD8 字段；旧记录的
            // parentAgentId 已在读取时经 migrate_parent_compat 折算进来）
            "parentAgentId": loc.agent.parent.as_ref().map(|p| p.agent_id.clone()),
        },
        "exec": exec,
        "active": active,
    }))
}

pub fn exec_list(ctx: &Ctx, home_id: Option<&str>) -> Result<Value, Problem> {
    let homes: Vec<String> = match home_id {
        Some(id) => vec![id.to_string()],
        None => crate::layout::home_ids(&ctx.runtime_dir),
    };
    let mut rows = Vec::new();
    for home in homes {
        let (agents, _) = crate::agents::list_agents(&ctx.runtime_dir, &home).map_err(io)?;
        for agent in agents {
            for exec in &agent.execs {
                rows.push(json!({
                    "homeId": home,
                    "agentId": agent.id,
                    "displayName": agent.display_name,
                    "harness": agent.harness,
                    "status": agent.status,
                    "execId": exec.exec_id,
                    "nodeId": exec.node_id,
                    "runId": exec.run_id,
                    "launchedBy": exec.launched_by,
                    "startedAt": exec.started_at,
                    "active": crate::control::exec_active(&ctx.runtime_dir, &home, &agent.id, &exec.exec_id),
                }));
            }
        }
    }
    rows.sort_by(|a, b| b["startedAt"].as_str().cmp(&a["startedAt"].as_str()));
    Ok(json!({ "execs": rows }))
}

pub fn exec_tail(
    ctx: &Ctx,
    exec_id: &str,
    since: Option<u64>,
    limit: Option<usize>,
) -> Result<Value, Problem> {
    crate::layout::validate_segment("exec_id", exec_id).map_err(|e| invalid("execId", e))?;
    let loc = crate::control::find_exec(&ctx.runtime_dir, exec_id)
        .map_err(io)?
        .ok_or_else(|| not_found(format!("exec {exec_id} 不存在")))?;
    crate::executor::transcript_page(
        &ctx.runtime_dir,
        &loc.home_id,
        exec_id,
        since,
        limit.unwrap_or(crate::executor::TAIL_PAGE_DEFAULT),
    )
    .map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{register_agent, NewExec};

    fn ctx(rt: &Path) -> Ctx {
        Ctx {
            runtime_dir: rt.to_path_buf(),
            omt_bin: rt.join("omt"),
            daemon_bin: None,
        }
    }

    /// KTD6 测试脚手架：注册一个 exec 并把 shim 身份指到指定 pid（缺省 =
    /// 测试进程自己——存活）。返回 agentId。
    fn seed_master_exec(
        rt: &Path,
        home: &str,
        exec_id: &str,
        mode: crate::agents::ExecMode,
        role: crate::agents::ExecRole,
        shim_pid: u32,
    ) -> String {
        let agent = register_agent(
            rt,
            home,
            "claude",
            NewExec {
                exec_id: exec_id.into(),
                node_id: None,
                run_id: None,
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: Some(LaunchOrigin::Desktop),
                parent: None,
                mode,
                role,
            },
        )
        .expect("register agent");
        let start_id = crate::executor::process_start_identity(shim_pid).ok();
        crate::agents::update_exec(rt, home, &agent.id, exec_id, |e| {
            e.shim_pid = Some(shim_pid);
            e.shim_start_id = start_id;
        })
        .expect("record shim identity");
        agent.id
    }

    /// KTD6：master 标记的服务端校验内核——合法放行；形状非法、actor 错配、
    /// headless/takeover 冒充、shim 已死、记录缺失都拒绝。
    #[test]
    fn validate_master_identity_kernel() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let me = std::process::id();
        let agent_id = seed_master_exec(
            rt,
            "h_m",
            "exec-live",
            crate::agents::ExecMode::Interactive,
            crate::agents::ExecRole::Master,
            me,
        );
        let marker = format!("h_m/{agent_id}/exec-live");

        // 合法：actor 同指（含 None 的 CLI 直调形态）
        let ok = validate_master_identity(rt, &marker, Some("master:exec-live")).unwrap();
        assert_eq!(ok.home_id, "h_m");
        assert_eq!(ok.agent_id, agent_id);
        assert_eq!(ok.exec_id, "exec-live");
        assert!(validate_master_identity(rt, &marker, None).is_ok());

        // actor 错配：另一个 exec 的 master actor、worker 桥的 exec: actor
        assert!(validate_master_identity(rt, &marker, Some("master:exec-other")).is_err());
        assert!(validate_master_identity(rt, &marker, Some("exec:exec-live")).is_err());

        // 形状非法 / 路径穿越
        for bad in [
            "",
            "only-two",
            "h_m/agent",
            "h_m/../agent/exec-live",
            "h_m/a//x",
        ] {
            assert!(validate_master_identity(rt, bad, None).is_err(), "{bad:?}");
        }

        // 记录缺失
        assert!(validate_master_identity(rt, "h_m/agent-none/exec-none", None).is_err());

        // headless exec 冒充 master
        let head_id = seed_master_exec(
            rt,
            "h_m",
            "exec-head",
            crate::agents::ExecMode::Headless,
            crate::agents::ExecRole::Master,
            me,
        );
        assert!(validate_master_identity(rt, &format!("h_m/{head_id}/exec-head"), None).is_err());

        // takeover 角色冒充（interactive 但角色不是 master）
        let take_id = seed_master_exec(
            rt,
            "h_m",
            "exec-take",
            crate::agents::ExecMode::Interactive,
            crate::agents::ExecRole::Takeover,
            me,
        );
        assert!(validate_master_identity(rt, &format!("h_m/{take_id}/exec-take"), None).is_err());

        // shim 已死（不存在的 pid + 任意起始身份）
        let dead_id = seed_master_exec(
            rt,
            "h_m",
            "exec-dead",
            crate::agents::ExecMode::Interactive,
            crate::agents::ExecRole::Master,
            999_999,
        );
        assert!(
            validate_master_identity(rt, &format!("h_m/{dead_id}/exec-dead"), None).is_err(),
            "已死的 master 标记必须按嵌套处理"
        );
    }

    /// §91 F-TERM-123(e)：pid 复用/起始身份不符——pid 仍在祖先链里但
    /// shim_alive（start id 比对）必须先拦下（单删 shim_alive 的变异在此
    /// 失败：祖先检查会因「pid 在链上」放行）。
    #[test]
    fn validate_master_identity_checks_start_identity_not_just_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        // shim_pid = 测试进程（一定在祖先链上），但 start id 是伪造值
        let agent_id = seed_master_exec(
            rt,
            "h_sid",
            "exec-sid",
            crate::agents::ExecMode::Interactive,
            crate::agents::ExecRole::Master,
            std::process::id(),
        );
        crate::agents::update_exec(rt, "h_sid", &agent_id, "exec-sid", |e| {
            e.shim_start_id = Some("macos:0:0-forged".into());
        })
        .unwrap();
        let err = validate_master_identity(
            rt,
            &format!("h_sid/{agent_id}/exec-sid"),
            Some("master:exec-sid"),
        )
        .unwrap_err();
        assert!(
            err.contains("不在运行") || err.contains("不符"),
            "身份不符必须拒绝：{err}"
        );
    }

    /// §91 F-TERM-123(d)：master_may_stop 的 parent 比对含 homeId——同
    /// agentId 字符串出现在别的 home、parent.homeId 不同的一律拒绝。
    #[test]
    fn master_may_stop_matches_home_too() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        let master = MasterIdentity {
            home_id: "h_A".into(),
            agent_id: "agent-same".into(),
            exec_id: "exec-m".into(),
        };
        // 同 agentId，但 parent 的 homeId 指向别的 home（变异「只比 agentId」
        // 在此放行）
        let agent = crate::agents::register_agent(rt, "h_B", "pi", {
            let mut e = crate::agents::NewExec {
                exec_id: "exec-b".into(),
                node_id: None,
                run_id: None,
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: None,
                parent: None,
                mode: crate::agents::ExecMode::Headless,
                role: crate::agents::ExecRole::Worker,
            };
            e.parent = Some(crate::agents::AgentParent {
                home_id: "h_OTHER".into(),
                agent_id: "agent-same".into(),
            });
            e
        })
        .unwrap();
        let _ = agent;
        let err = master_may_stop(rt, &master, "exec-b").unwrap_err();
        assert_eq!(
            err.details.as_ref().unwrap()["field"],
            "masterStopScope",
            "{err:?}"
        );
    }

    /// §89 F-TERM-109：master 标记绑定调用进程——shim 活着但**不是本进程
    /// 的祖先**（平行进程捡到三段 id）也必须拒绝。
    #[test]
    fn validate_master_identity_binds_to_caller_ancestry() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path();
        // 一个真实存活、但与测试进程无血缘的子进程（sleep——yes 会在断言
        // panic 时被 launchd 收养并吃满核，§93 F-TERM-130(5)）；kill-on-drop
        // 守卫保证任何路径都不泄漏
        struct Reaped(std::process::Child);
        impl Drop for Reaped {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let stranger = Reaped(
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn stranger"),
        );
        let stranger_pid = stranger.0.id();
        let agent_id = seed_master_exec(
            rt,
            "h_anc",
            "exec-anc",
            crate::agents::ExecMode::Interactive,
            crate::agents::ExecRole::Master,
            stranger_pid,
        );
        let err = validate_master_identity(
            rt,
            &format!("h_anc/{agent_id}/exec-anc"),
            Some("master:exec-anc"),
        )
        .unwrap_err();
        assert!(
            err.contains("后代") || err.contains("不符"),
            "非 shim 后代的调用必须被拒：{err}"
        );
        // 对照：shim 指向测试进程自己（祖先链含自身）——放行
        let self_id = seed_master_exec(
            rt,
            "h_anc",
            "exec-self",
            crate::agents::ExecMode::Interactive,
            crate::agents::ExecRole::Master,
            std::process::id(),
        );
        assert!(validate_master_identity(
            rt,
            &format!("h_anc/{self_id}/exec-self"),
            Some("master:exec-self")
        )
        .is_ok());
        drop(stranger);
    }

    /// F-TERM-113：rail 闸门——列表内放行；不在列表 / 文件缺失 / 损坏都
    /// 拒绝，field=railWorkspace 且文案点名工作区与处理办法。
    #[test]
    fn rail_gate_denies_workspaces_off_the_rail() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws").join(".omt");
        std::fs::create_dir_all(&ws).unwrap();
        // 缺失 → fail closed 拒绝（主 agent 只由桌面端拉起，正常时文件必在）
        let err = rail_denial(&ctx(tmp.path()), &ws).expect("缺失必须拒绝");
        assert_eq!(err.code, "POLICY_DENIED", "{err:?}");
        assert_eq!(err.details.as_ref().unwrap()["field"], "railWorkspace");
        assert!(
            err.message.contains("打开桌面端"),
            "缺失要说明需要打开桌面端：{err:?}"
        );
        // 收录后放行
        crate::rail::save(tmp.path(), std::slice::from_ref(&ws)).unwrap();
        assert!(rail_denial(&ctx(tmp.path()), &ws).is_none(), "在列表内放行");
        // 损坏 → fail closed 拒绝
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        std::fs::write(crate::layout::rail_file(tmp.path()), "{ broken").unwrap();
        let err = rail_denial(&ctx(tmp.path()), &ws).expect("损坏必须拒绝");
        assert_eq!(err.code, "POLICY_DENIED");
        assert_eq!(err.details.as_ref().unwrap()["field"], "railWorkspace");
        // 不在列表 → 点名工作区（workspace 根 basename）与处理办法
        crate::rail::save(tmp.path(), &[tmp.path().join("other").join(".omt")]).unwrap();
        std::fs::create_dir_all(tmp.path().join("other").join(".omt")).unwrap();
        let err = rail_denial(&ctx(tmp.path()), &ws).expect("不在列表必须拒绝");
        assert_eq!(err.code, "POLICY_DENIED", "{err:?}");
        assert_eq!(err.details.as_ref().unwrap()["field"], "railWorkspace");
        assert!(
            err.message.contains("工作区 ws 不在桌面端列表中"),
            "文案点名工作区：{err:?}"
        );
        assert!(
            err.message.contains("图标栏加回"),
            "文案给出处理办法：{err:?}"
        );
        assert_eq!(
            err.details.as_ref().unwrap()["homePath"],
            ws.display().to_string()
        );
    }

    /// KTD7：master 派发的授权开关——terminalMasterDispatch 关闭时拒绝并指
    /// 向设置；开启时白名单照常生效。
    #[test]
    fn exec_start_master_uses_terminal_master_dispatch_gate() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        // allowFromMcp 关闭：普通 MCP 调用被拒（既有语义），master 调用只看
        // terminalMasterDispatch
        std::fs::write(
            crate::layout::policy_file(tmp.path()),
            r#"{"allowFromCli": false, "allowFromMcp": false, "harnesses": ["pi"]}"#,
        )
        .unwrap();
        let identity = MasterIdentity {
            home_id: "h_t".into(),
            agent_id: "agent-1".into(),
            exec_id: "exec-live".into(),
        };
        let args = serde_json::json!({"homeId": "h_t", "harness": "pi", "nodeId": "T-1"});
        // 默认（开关关闭）：POLICY_DENIED / terminalMasterDispatch
        let err =
            exec_start(&ctx(tmp.path()), LaunchOrigin::Mcp, &args, Some(&identity)).unwrap_err();
        assert_eq!(err.code, "POLICY_DENIED", "{err:?}");
        assert_eq!(
            err.details.as_ref().unwrap()["field"],
            "terminalMasterDispatch",
            "{err:?}"
        );
        assert!(
            err.message.contains("派发策略"),
            "拒绝信息指向设置入口：{err:?}"
        );
        // 同参数下普通 MCP（无 master 身份）仍走 allowFromMcp
        let err = exec_start(&ctx(tmp.path()), LaunchOrigin::Mcp, &args, None).unwrap_err();
        assert_eq!(err.details.as_ref().unwrap()["field"], "allowFromMcp");

        // 开启后：白名单不含 omp → 拒绝并点名
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        crate::desktop_settings::save(
            tmp.path(),
            &crate::desktop_settings::DesktopSettings {
                terminal_master_dispatch: true,
                ..Default::default()
            },
        )
        .unwrap();
        let err = exec_start(
            &ctx(tmp.path()),
            LaunchOrigin::Mcp,
            &serde_json::json!({"homeId": "h_t", "harness": "omp", "nodeId": "T-1"}),
            Some(&identity),
        )
        .unwrap_err();
        assert_eq!(err.details.as_ref().unwrap()["field"], "harnesses");
        assert!(err.message.contains("白名单"), "{}", err.message);

        // §89 F-TERM-105：master 不论来源都读 terminalMasterDispatch——CLI
        // 直调在开关开启时也通过授权（此测试里开关已开），继续走到 home
        // 解析的失败（无 daemon：非 policy 拒绝）；无 master 的 CLI 仍走
        // allowFromCli
        let err =
            exec_start(&ctx(tmp.path()), LaunchOrigin::Cli, &args, Some(&identity)).unwrap_err();
        assert_ne!(
            err.details.as_ref().and_then(|d| d["field"].as_str()),
            Some("allowFromCli"),
            "master 的 CLI 直调不再受 allowFromCli 约束：{err:?}"
        );
        let err = exec_start(&ctx(tmp.path()), LaunchOrigin::Cli, &args, None).unwrap_err();
        assert_eq!(err.details.as_ref().unwrap()["field"], "allowFromCli");
    }

    fn seed_exec(rt: &Path, exec_id: &str, lines: &[&str]) -> String {
        let agent = register_agent(
            rt,
            "h_t",
            "pi",
            NewExec {
                exec_id: exec_id.into(),
                node_id: Some("T-1".into()),
                run_id: Some("RUN-1".into()),
                binary_path: None,
                binary_args: vec![
                    "--api-key".into(),
                    "sk-secret".into(),
                    "--auth".into(),
                    "sk-leak-789".into(),
                    "-H".into(),
                    "Authorization: Bearer abc.def".into(),
                ],
                model: None,
                launched_by: Some(LaunchOrigin::Cli),
                parent: None,
                mode: crate::agents::ExecMode::Headless,
                role: crate::agents::ExecRole::Worker,
            },
        )
        .unwrap();
        let dir = crate::layout::agent_dir(rt, "h_t", &agent.id).unwrap();
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(
            crate::layout::exec_file(&dir, exec_id, crate::layout::ExecFile::Jsonl),
            body,
        )
        .unwrap();
        agent.id
    }

    #[test]
    fn exec_list_and_status_project_records() {
        let tmp = tempfile::tempdir().unwrap();
        let agent_id = seed_exec(tmp.path(), "exec-a", &[]);
        let list = exec_list(&ctx(tmp.path()), None).unwrap();
        assert_eq!(list["execs"][0]["execId"], "exec-a");
        assert_eq!(list["execs"][0]["launchedBy"], "cli");
        assert_eq!(list["execs"][0]["agentId"], agent_id.as_str());
        let status = exec_status(&ctx(tmp.path()), "exec-a").unwrap();
        assert_eq!(status["homeId"], "h_t");
        assert_eq!(status["agent"]["harness"], "pi");
        let args = status["exec"]["binaryArgs"].to_string();
        assert!(!args.contains("sk-secret"), "argv 输出前必须脱敏：{args}");
        // §49 sanitize 漏网：不以敏感词结尾的 flag 形态同样不得漏出
        assert!(!args.contains("sk-leak-789"), "--auth sk-… 漏网：{args}");
        assert!(
            !args.contains("abc.def"),
            "Authorization: Bearer 漏网：{args}"
        );
    }

    /// F-TERM-211：exec_status 的 parentAgentId 读 agent.parent（KTD8 字
    /// 段；旧记录的 parentAgentId 经 migrate_parent_compat 折算进
    /// parent）。§136：master 派发的 worker 父 agent 正确，状态却显示 null。
    #[test]
    fn exec_status_parent_agent_id_reads_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let agent = register_agent(
            tmp.path(),
            "h_t",
            "pi",
            NewExec {
                exec_id: "exec-w".into(),
                node_id: None,
                run_id: None,
                binary_path: None,
                binary_args: vec![],
                model: None,
                launched_by: Some(LaunchOrigin::Cli),
                parent: Some(crate::agents::AgentParent {
                    home_id: "h_m".into(),
                    agent_id: "agent-master".into(),
                }),
                mode: crate::agents::ExecMode::Headless,
                role: crate::agents::ExecRole::Worker,
            },
        )
        .unwrap();
        let status = exec_status(&ctx(tmp.path()), "exec-w").unwrap();
        assert_eq!(
            status["agent"]["parentAgentId"], "agent-master",
            "master 派发的 worker 父 agent 不得为 null"
        );

        // 旧记录形态：只写 parentAgentId（KTD8 之前）——migrate 折算进
        // parent 后同样返回
        let path = crate::layout::agent_file(tmp.path(), "h_t", &agent.id).unwrap();
        let mut rec: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        rec["parent"] = serde_json::Value::Null;
        rec["parentAgentId"] = "agent-old".into();
        std::fs::write(&path, rec.to_string()).unwrap();
        let status = exec_status(&ctx(tmp.path()), "exec-w").unwrap();
        assert_eq!(
            status["agent"]["parentAgentId"], "agent-old",
            "旧记录折算进 parent 后照常返回"
        );
    }

    #[test]
    fn exec_status_unknown_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            exec_status(&ctx(tmp.path()), "exec-nope").unwrap_err().code,
            "NOT_FOUND"
        );
    }

    #[test]
    fn exec_tail_pages_by_seq_and_reports_done() {
        let tmp = tempfile::tempdir().unwrap();
        seed_exec(
            tmp.path(),
            "exec-t",
            &[
                r#"{"kind":"session_header","seq":0}"#,
                r#"{"kind":"session_start","execId":"exec-t","seq":1}"#,
                r#"{"kind":"raw","execId":"exec-t","seq":2,"text":"a"}"#,
                r#"{"kind":"raw","execId":"exec-t","seq":3,"text":"b"}"#,
                r#"{"kind":"exit","execId":"exec-t","seq":4,"status":"exited"}"#,
            ],
        );
        let first = exec_tail(&ctx(tmp.path()), "exec-t", None, Some(2)).unwrap();
        let seqs: Vec<u64> = first["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![1, 2]);
        assert_eq!(first["nextSeq"], 2);
        assert_eq!(first["done"], false);
        let rest = exec_tail(&ctx(tmp.path()), "exec-t", Some(2), Some(10)).unwrap();
        let seqs: Vec<u64> = rest["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![3, 4]);
        assert_eq!(rest["done"], true);
    }

    #[test]
    fn exec_start_is_policy_gated_before_daemon_contact() {
        let tmp = tempfile::tempdir().unwrap();
        let err = exec_start(
            &ctx(tmp.path()),
            LaunchOrigin::Mcp,
            &serde_json::json!({
                "homeId": "h_t", "harness": "pi", "nodeId": "T-1"
            }),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "POLICY_DENIED");
        assert_eq!(err.details.as_ref().unwrap()["field"], "allowFromMcp");
    }

    #[test]
    fn codex_worker_is_rejected_before_home_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        crate::policy::save(
            tmp.path(),
            &crate::policy::ExecPolicy {
                allow_from_cli: true,
                allow_from_mcp: true,
                harnesses: vec!["codex".into()],
                ..Default::default()
            },
        )
        .unwrap();
        // No daemon is available: reaching home resolution would return IO
        // instead of the shared unsupported-mode error. In particular, a CLI
        // path must never be declared before this capability check.
        for (origin, home) in [
            (LaunchOrigin::Cli, json!({"home": tmp.path()})),
            (LaunchOrigin::Mcp, json!({"homeId": "h_unopened"})),
        ] {
            let mut args = home;
            args["harness"] = json!("codex");
            args["nodeId"] = json!("T-1");
            let err = exec_start(&ctx(tmp.path()), origin, &args, None).unwrap_err();
            assert_eq!(err.code, "LAUNCH_FAILED", "{origin:?}: {err:?}");
            assert!(err.message.contains("Codex") && err.message.contains("worker"));
        }
        assert!(!tmp.path().join("agents").exists());
    }

    /// Q-4：停止不受 allowFrom* 与 policy 文件有效性约束（止损方向不 fail closed）。
    #[test]
    fn exec_stop_ignores_policy_even_when_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        std::fs::write(crate::layout::policy_file(tmp.path()), "{broken").unwrap();
        // 不存在的 exec → NOT_FOUND，而不是 POLICY_INVALID / POLICY_DENIED
        assert_eq!(
            exec_stop(&ctx(tmp.path()), "exec-x").unwrap_err().code,
            "NOT_FOUND"
        );
    }

    /// 本地工具路径不泄露 harness env 的值（secrets 纪律）。§49 sanitize
    /// 漏网：`--auth sk-…`、`-H "Authorization: Bearer …"` 不以敏感词结尾的
    /// flag 形态也必须挡下（sanitize_args 之上再逐词过 sanitize_line）。
    #[test]
    fn harness_list_redacts_env_values_and_extra_args() {
        let tmp = tempfile::tempdir().unwrap();
        // Projection tests must not discover or execute installed harnesses.
        for descriptor in omt_harness::harness::REGISTRY {
            omt_harness::harness::upsert_config(
                tmp.path(),
                descriptor.id,
                omt_harness::harness::HarnessUserConfig {
                    binary: omt_harness::harness::BinarySource::Manual {
                        path: tmp.path().join("missing-harness").display().to_string(),
                    },
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let mut env = std::collections::BTreeMap::new();
        env.insert("API_KEY".to_string(), "sk-secret-123".to_string());
        omt_harness::harness::upsert_config(
            tmp.path(),
            "pi",
            omt_harness::harness::HarnessUserConfig {
                enabled: true,
                binary: omt_harness::harness::BinarySource::Manual {
                    path: tmp.path().join("missing-pi").display().to_string(),
                },
                extra_args: vec![
                    "--api-key".into(),
                    "sk-secret-456".into(),
                    "--auth".into(),
                    "sk-leak-789".into(),
                    "-H".into(),
                    "Authorization: Bearer abc.def".into(),
                ],
                env,
            },
        )
        .unwrap();
        let out = harness_list(&ctx(tmp.path())).unwrap().to_string();
        assert!(!out.contains("sk-secret"), "{out}");
        assert!(!out.contains("sk-leak-789"), "§49 --auth sk-… 漏网：{out}");
        assert!(
            !out.contains("abc.def"),
            "§49 Authorization: Bearer 漏网：{out}"
        );
        assert!(out.contains("API_KEY"), "键名保留：{out}");
        assert!(!out.contains("\"env\""), "env 字段整体换成 envKeys：{out}");
    }

    #[test]
    fn harness_list_redacts_opaque_codex_config_but_preserves_settings() {
        let tmp = tempfile::tempdir().unwrap();
        // Never probe an installed harness in this security regression.
        for descriptor in omt_harness::harness::REGISTRY {
            omt_harness::harness::upsert_config(
                tmp.path(),
                descriptor.id,
                omt_harness::harness::HarnessUserConfig {
                    binary: omt_harness::harness::BinarySource::Manual {
                        path: tmp.path().join("missing-harness").display().to_string(),
                    },
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let config =
            r#"model_providers.company.http_headers={"X-Custom-Auth"="OPAQUE_CREDENTIAL_731"}"#;
        for args in [
            vec!["-c".into(), config.into()],
            vec!["--config".into(), config.into()],
            vec![format!("--config={config}")],
        ] {
            omt_harness::harness::upsert_config(
                tmp.path(),
                "codex",
                omt_harness::harness::HarnessUserConfig {
                    enabled: true,
                    binary: omt_harness::harness::BinarySource::Manual {
                        path: tmp.path().join("missing-codex").display().to_string(),
                    },
                    extra_args: args.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
            let public = harness_list(&ctx(tmp.path())).unwrap().to_string();
            assert!(
                !public.contains("OPAQUE_CREDENTIAL_731"),
                "{args:?}: {public}"
            );
            let settings = omt_harness::harness::list_value(tmp.path()).unwrap();
            let codex = settings["harnesses"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["id"] == "codex")
                .unwrap();
            assert_eq!(codex["extraArgs"], json!(args));
        }
    }

    /// Q-13：全局 home、或 workspace 根等于用户主目录 → 拒绝；workspace home
    /// 放行。§49 fail closed：kind 未知（缺字段 / 旧 daemon 怪值）同样拒绝。
    #[test]
    fn workspace_scope_rejects_global_and_user_home_roots() {
        let user_home = Path::new("/Users/someone");
        assert_eq!(
            workspace_scope_denial("global", Path::new("/Users/someone/.omt"), Some(user_home))
                .unwrap()
                .field,
            "workspaces"
        );
        assert!(
            workspace_scope_denial(
                "workspace",
                Path::new("/Users/someone/.omt"),
                Some(user_home)
            )
            .is_some(),
            "kind 报 workspace 但根目录就是 $HOME 也拒绝"
        );
        assert!(
            workspace_scope_denial(
                "unknown",
                Path::new("/Users/someone/dev/proj/.omt"),
                Some(user_home)
            )
            .is_some(),
            "§49 fail closed：kind 未知不得按 workspace 放行"
        );
        assert!(workspace_scope_denial(
            "workspace",
            Path::new("/Users/someone/dev/proj/.omt"),
            Some(user_home)
        )
        .is_none());
        // 没有 .omt 尾段的 home（测试与 --home 直开的形态）：根就是它自己
        assert!(
            workspace_scope_denial("workspace", Path::new("/tmp/ws-home"), Some(user_home))
                .is_none()
        );
    }

    #[test]
    fn exec_start_validates_target_shape() {
        let tmp = tempfile::tempdir().unwrap();
        for args in [
            serde_json::json!({"homeId": "h_t", "harness": "pi"}),
            serde_json::json!({"homeId": "h_t", "harness": "pi", "nodeId": "a", "runId": "b"}),
            serde_json::json!({"homeId": "h_t", "nodeId": "a"}),
        ] {
            assert_eq!(
                exec_start(&ctx(tmp.path()), LaunchOrigin::Cli, &args, None)
                    .unwrap_err()
                    .code,
                "INVALID_INPUT",
                "{args}"
            );
        }
    }

    /// §49 maxDurationSec 校验：0 / <60 / 非整数（"600"、30.5、-1）一律
    /// INVALID_INPUT（field maxDurationSec），不再静默回落 policy 上限
    /// （0/30 会被 watchdog 首个 tick 以 MaxDuration 杀掉、run 无人认领）。
    #[test]
    fn exec_start_rejects_subminute_and_non_integer_max_duration() {
        let tmp = tempfile::tempdir().unwrap();
        for bad in [
            serde_json::json!(0),
            serde_json::json!(30),
            serde_json::json!("600"),
            serde_json::json!(30.5),
            serde_json::json!(-1),
        ] {
            let args = serde_json::json!({
                "homeId": "h_t", "harness": "pi", "nodeId": "T-1",
                "maxDurationSec": bad,
            });
            let err = exec_start(&ctx(tmp.path()), LaunchOrigin::Cli, &args, None).unwrap_err();
            assert_eq!(err.code, "INVALID_INPUT", "{bad}: {err:?}");
            assert_eq!(
                err.details.as_ref().unwrap()["field"],
                "maxDurationSec",
                "{bad}: {err:?}"
            );
        }
    }

    #[test]
    fn policy_show_reports_effective_policy_and_source() {
        let tmp = tempfile::tempdir().unwrap();
        let shown = policy_show(&ctx(tmp.path())).unwrap();
        assert_eq!(shown["policy"]["allowFromMcp"], false);
        assert_eq!(shown["source"], "default");
    }

    /// §49「MCP 的 homeId 也按路径匹配」：`{"homeId": "/Users/x/proj/.omt"}`
    /// 此前能按规范路径解析到已服务的 home，偏离「MCP 只认 homeId」（路径
    /// 匹配与声明是 CLI 专属）。路径形态（含路径分隔符）在 MCP 侧必须是
    /// INVALID_INPUT（field homeId），而不是被当作可解析的查找键。
    #[test]
    fn mcp_origin_rejects_path_shaped_home_id() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(crate::layout::exec_dir(tmp.path())).unwrap();
        // 放行 MCP（否则 POLICY_DENIED 先于 resolve_home，测不到目标分支）
        std::fs::write(
            crate::layout::policy_file(tmp.path()),
            r#"{"allowFromMcp": true}"#,
        )
        .unwrap();
        let err = exec_start(
            &ctx(tmp.path()),
            LaunchOrigin::Mcp,
            &serde_json::json!({
                "homeId": "/Users/x/proj/.omt",
                "harness": "pi",
                "nodeId": "T-1",
            }),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT", "{err:?}");
        assert_eq!(err.details.as_ref().unwrap()["field"], "homeId", "{err:?}");
    }
}
