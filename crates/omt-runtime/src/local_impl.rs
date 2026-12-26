//! `LocalTools` 的执行面实现——只由 `omt` 二进制（cli_main.rs）编译与构造，
//! omt-daemon 不链接（KD-E9；CI nm 门同时检查 omt_exec 与 omt_harness）。

use omt_exec::local::Ctx;
use omt_exec::policy::LaunchOrigin;
use omt_runtime::local_tools::{LocalCaller, LocalTools};
use omt_storage::Problem;
use serde_json::Value;

pub struct LocalImpl {
    ctx: Ctx,
}

impl LocalImpl {
    pub fn new(runtime_dir: std::path::PathBuf) -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("omt"));
        let daemon_bin = exe
            .parent()
            .map(|dir| dir.join("omt-daemon"))
            .filter(|path| path.is_file());
        Self {
            ctx: Ctx {
                runtime_dir,
                omt_bin: exe,
                daemon_bin,
            },
        }
    }
}

fn origin(caller: LocalCaller) -> LaunchOrigin {
    match caller {
        LocalCaller::Cli => LaunchOrigin::Cli,
        LocalCaller::Mcp => LaunchOrigin::Mcp,
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, Problem> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            let field = key.to_string();
            Problem::with_details("INVALID_INPUT", format!("需要 {key}"), |d| {
                d.insert("field".into(), field.into());
            })
        })
}

/// Q-12：本进程是被派发的 harness（或其子进程）？shim 在 spawn 时注入
/// `OMT_EXEC_ID`。纵深防御：手握 shell 的 agent 仍可清掉它（见威胁模型）。
pub fn nested_exec_id() -> Option<String> {
    std::env::var("OMT_EXEC_ID").ok().filter(|v| !v.is_empty())
}

/// KTD6：本进程 argv 里的 `--actor`（`omt --actor master:<execId> mcp` 由
/// mcp-config 注入）。master 标记与 actor 必须指向同一个 exec——worker 桥的
/// `exec:*` actor 配 master 环境标记属于身份错配，校验拒绝。
fn actor_from_argv() -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--actor" {
            return iter.next().cloned().filter(|v| !v.is_empty());
        }
    }
    None
}

/// KTD6：exec/start 与 exec/stop 的调用方身份。Ok(None) = 普通顶层会话；
/// Ok(Some) = 校验过的终端主 agent；Err = 伪造 / 已死 / 错配的 master 标记
/// ——与嵌套调用同样处理（POLICY_DENIED nestedDispatch）。
fn caller_master_identity(
    ctx: &omt_exec::local::Ctx,
) -> Result<Option<omt_exec::local::MasterIdentity>, Problem> {
    match omt_exec::local::master_marker() {
        None => Ok(None),
        Some(marker) => {
            let actor = actor_from_argv();
            omt_exec::local::validate_master_identity(&ctx.runtime_dir, &marker, actor.as_deref())
                .map(Some)
                .map_err(|reason| {
                    Problem::with_details(
                        "POLICY_DENIED",
                        format!("master 身份校验失败，按嵌套派发处理：{reason}"),
                        |d| {
                            d.insert("field".into(), "nestedDispatch".into());
                        },
                    )
                })
        }
    }
}

impl LocalTools for LocalImpl {
    /// KTD6：mcp.rs 启动闸门（tools/list）经此缝校验（lib 侧不得引用
    /// omt_exec，KD-E9）。调用时的逐次重校验在 `call` 里。
    fn master_gate(&self) -> Result<bool, String> {
        match omt_exec::local::master_marker() {
            None => Ok(false),
            Some(marker) => omt_exec::local::validate_master_identity(
                &self.ctx.runtime_dir,
                &marker,
                actor_from_argv().as_deref(),
            )
            .map(|_| true),
        }
    }

    fn call(&self, caller: LocalCaller, tool: &str, args: Value) -> Result<Value, Problem> {
        let ctx = &self.ctx;
        // This entry point is intentionally absent from the MCP tool registry.
        if tool == "github/operator" {
            if caller != LocalCaller::Cli || actor_from_argv().is_some() {
                return Err(Problem::new("FORBIDDEN", "GitHub 操作只允许本机用户发起"));
            }
            omt_runtime::signal::install(Box::new(omt_exec::github::cancel_cli));
            return omt_exec::github::operator::call(ctx, args);
        }
        // 每次调用都重新校验（KTD6）：agent 记录与会话存活状态会变，启动时
        // 的一次性判定不够。
        let master = if matches!(tool, "exec/start" | "exec/stop") {
            if let Some(parent) = nested_exec_id() {
                return Err(Problem::with_details(
                    "POLICY_DENIED",
                    format!("被派发的 agent（exec {parent}）不能再派发或停止执行"),
                    |d| {
                        d.insert("field".into(), "nestedDispatch".into());
                    },
                ));
            }
            caller_master_identity(ctx)?
        } else {
            None
        };
        match tool {
            "harness/list" => omt_exec::local::harness_list(ctx),
            "harness/models" => omt_exec::local::harness_models(ctx, str_arg(&args, "harness")?),
            "exec/start" => {
                omt_exec::local::exec_start(ctx, origin(caller), &args, master.as_ref())
            }
            "exec/stop" => {
                let exec_id = str_arg(&args, "execId")?;
                // GitHub 专用 shim 必须先通过操作员确认并在派工记录中撤销接纳，
                // 再发送停止信号。通用 CLI 和 MCP 都不能绕过这一步。
                if exec_id.starts_with("exec-gh-") {
                    return Err(Problem::new(
                        "POLICY_DENIED",
                        "GitHub 派工只能由本机操作员停止。核对回执中的 attempt.attemptId 后执行 omt --home HOME_PATH_OR_ID github stop ATTEMPT_ID --confirm",
                    ));
                }
                // §89 F-TERM-110：master 的 stop 限自己派出的子 agent。
                if let Some(master) = &master {
                    omt_exec::local::master_may_stop(&ctx.runtime_dir, master, exec_id)?;
                }
                omt_exec::local::exec_stop(ctx, exec_id)
            }
            "exec/status" => omt_exec::local::exec_status(ctx, str_arg(&args, "execId")?),
            "exec/list" => {
                // CLI 的 home 可能是路径：映射到 homeId；allHomes / 缺省 = 全部
                let home = args
                    .get("homeId")
                    .or_else(|| args.get("home"))
                    .and_then(Value::as_str);
                // §51 P3（与 exec_start 的 §50 守卫同一拒绝）：MCP 只认
                // homeId——路径形态（含路径分隔符）或借 `home` 键传路径都是
                // INVALID_INPUT，只读动词同样守卫，不按路径查找。CLI 另认
                // `home`（路径或 homeId，§49）。
                if caller == LocalCaller::Mcp {
                    if let Some(h) = home {
                        if h.contains(std::path::MAIN_SEPARATOR) || args.get("home").is_some() {
                            return Err(Problem::with_details(
                                "INVALID_INPUT",
                                "MCP 只接受 homeId；按路径查找 / 声明 home 是 CLI 专属（--home）",
                                |d| {
                                    d.insert("field".into(), "homeId".into());
                                },
                            ));
                        }
                    }
                }
                let home_id = match home {
                    Some(h)
                        if !args
                            .get("allHomes")
                            .and_then(Value::as_bool)
                            .unwrap_or(false) =>
                    {
                        Some(resolve_home_id(ctx, h)?)
                    }
                    _ => None,
                };
                omt_exec::local::exec_list(ctx, home_id.as_deref())
            }
            "exec/tail" => omt_exec::local::exec_tail(
                ctx,
                str_arg(&args, "execId")?,
                args.get("since").and_then(Value::as_u64),
                args.get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
            ),
            "exec/policy" => omt_exec::local::policy_show(ctx),
            other => Err(Problem::new(
                "NOT_FOUND",
                format!("unknown local tool: {other}"),
            )),
        }
    }
}

/// exec list 只读的 home 解析。§51 F-SP2-5：先查磁盘（`agents/` 下的 home
/// 目录）——非路径形状且磁盘上存在 → 直接用，**不联系 daemon**（exec list
/// 本来就只读 `agents/<homeId>/`：idle 关闭的 home 也要能列出，且只读动词
/// 不得为解析 home 拉起 daemon）。磁盘未命中再按 homeId 匹配已服务 home、
/// 按规范路径匹配（§49：旧实现以「含不含 `/`」区分，相对路径如 `.omt` 被
/// 当成 homeId 报 invalid home id）。
/// 规范路径匹配要求输入自身可规范化（want.is_some()，§51 P3）：want=None
///（输入不存在）时不得匹配「自身路径也无法规范化」的已服务 home（目录已
/// 删）——拼写错误必须报 NOT_FOUND，不能静默解析到错误的 home。
fn resolve_home_id(ctx: &Ctx, home: &str) -> Result<String, Problem> {
    let path_shaped = home.contains(std::path::MAIN_SEPARATOR);
    if !path_shaped
        && omt_exec::layout::home_ids(&ctx.runtime_dir)
            .iter()
            .any(|h| h == home)
    {
        return Ok(home.to_string());
    }
    let served = omt_exec::daemon_link::served_homes(&ctx.runtime_dir, ctx.daemon_bin.as_deref())
        .map_err(|e| Problem::new("IO", e))?;
    if let Some(found) = served.iter().find(|h| h.home_id == home) {
        return Ok(found.home_id.clone());
    }
    let not_found = || {
        Problem::new(
            "NOT_FOUND",
            format!("home {home} 不在 daemon 当前服务的 home 中"),
        )
    };
    let want = std::fs::canonicalize(home).ok();
    match want {
        Some(want) => served
            .into_iter()
            .find(|h| std::fs::canonicalize(&h.path).ok().as_ref() == Some(&want))
            .map(|h| h.home_id)
            .ok_or_else(not_found),
        None => Err(not_found()),
    }
}
