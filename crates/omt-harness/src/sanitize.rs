//! §3.1 secrets 纪律：argv / stderr 进事件、日志、持久化之前的行级脱敏。
//! 执行器（omt-exec）与 launcher 共用。

/// Failed 诊断 stderr 尾部的最大字符数（截断在 UTF-8 边界回退）。
const STDERR_TAIL_MAX_CHARS: usize = 2000;

pub use omt_sanitize::{has_github_credential, sanitize_line, sanitize_text};

pub fn sanitize_stderr_tail(tail: &str) -> String {
    let mut joined = tail
        .lines()
        .map(sanitize_line)
        .collect::<Vec<_>>()
        .join("\n");
    if joined.len() > STDERR_TAIL_MAX_CHARS {
        let mut end = STDERR_TAIL_MAX_CHARS;
        while !joined.is_char_boundary(end) {
            end -= 1;
        }
        joined.truncate(end);
    }
    joined
}

/// F-U2-8(b)：argv 进事件/日志前的脱敏。`--api-key=xxx` 同词内替换值；
/// `--api-key xxx` 值在下一个 arg，置 redact_next。宁枉勿纵：以 `-` 开头的
/// 词以关键字结尾即视为敏感标志位。
/// §51：`--auth` / `-H` 的值是凭证（header 串 / token）——按敏感标志位处理
///（精确匹配，不做后缀匹配：`--path` 这类以 h 结尾的词不受影响）。
/// §53 F-SP2-6：VALUE_FLAGS（`--auth`）要求**前导 `-`**——裸位置参数
/// （`gh auth login` 的 `auth`、裸 `h`）不是 flag，不得吞掉下一个 arg；
/// `-H` **区分大小写**（curl 的 header flag 是大写 `-H`，`-h` 是 help），
/// 且任何以 `-H` 开头的 arg（含 `-HAuthorization: …` 连写）都按敏感处理。
/// §55 P3：`--header` 精确匹配（独立 flag 或 `--header=…` 连写、保留 `=`），
/// 不再误伤 `--headers` / `--header-file`（见 [`header_flag_prefix`]）。
pub fn sanitize_args(args: &[String]) -> Vec<String> {
    const KEYWORDS: &[&str] = &["key", "token", "secret", "password"];
    const VALUE_FLAGS: &[&str] = &["auth"];
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    let mut config_next = false;
    let mut json_values = false;
    for arg in args {
        // Claude accepts file paths and inline JSON in the same --mcp-config
        // list. Track the flag even when a preceding heuristic masks it.
        let is_flag = arg.starts_with('-');
        let (name, value) = arg.split_once('=').unwrap_or((arg, ""));
        if is_flag {
            json_values = matches!(name, "--settings" | "--mcp-config");
        }
        if redact_next {
            out.push("***".to_string());
            redact_next = false;
            continue;
        }
        if config_next {
            config_next = false;
            // Claude's -c is a valueless flag. Do not consume the next flag:
            // it may itself introduce a credential-bearing argument.
            if !arg.starts_with('-') && arg.contains('=') {
                out.push(sanitize_config_override(arg));
                continue;
            }
        }
        if json_values && looks_like_inline_json(if is_flag { value } else { arg }) {
            out.push(if is_flag {
                format!("{name}=***")
            } else {
                "***".into()
            });
            continue;
        }
        if arg == "-c" || arg == "--config" {
            out.push(arg.clone());
            config_next = true;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--config=") {
            out.push(format!("--config={}", sanitize_config_override(value)));
            continue;
        }
        if let Some(value) = arg.strip_prefix("-c").filter(|v| v.contains('=')) {
            out.push(format!("-c{}", sanitize_config_override(value)));
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        let bare = lower.trim_start_matches('-');
        if let Some(eq) = bare.find('=') {
            let name = &bare[..eq];
            if KEYWORDS.iter().any(|kw| name.ends_with(kw))
                || (is_flag && VALUE_FLAGS.contains(&name))
            {
                out.push(format!(
                    "{}=***",
                    &arg[..arg.find('=').unwrap_or(arg.len())]
                ));
                continue;
            }
        }
        if let Some(prefix_len) = header_flag_prefix(arg) {
            if arg.len() > prefix_len {
                // 连写形态（`-HAuthorization: …` / `--header=…`）：flag 前缀
                // 保留，其余整体替换
                out.push(format!("{}***", &arg[..prefix_len]));
            } else {
                out.push(arg.clone());
                redact_next = true;
            }
            continue;
        }
        if KEYWORDS.iter().any(|kw| bare.ends_with(kw)) || (is_flag && VALUE_FLAGS.contains(&bare))
        {
            out.push(arg.clone());
            redact_next = true;
            continue;
        }
        out.push(arg.clone());
    }
    out
}

// Never require a successful parse: malformed settings can still contain
// credentials. Keep the paths of generated and user-supplied files visible.
fn looks_like_inline_json(value: &str) -> bool {
    value
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\u{feff}'))
        .starts_with(['{', '['])
}

/// Config is an arbitrary TOML value: env/header credentials need not have a
/// sensitive key name. Keep only the non-secret fields/shapes OMT owns, rather
/// than exempting the whole server namespace (or an inline server table).
fn sanitize_config_override(arg: &str) -> String {
    let Some((key, value)) = arg.split_once('=') else {
        return "***".into();
    };
    let retained = key.strip_prefix("mcp_servers.omt-exec.").and_then(|field| {
        if !matches!(
            field,
            "required" | "default_tools_approval_mode" | "command" | "args"
        ) {
            return None;
        }
        let Ok(parsed) = toml::from_str::<toml::Table>(&format!("value={value}")) else {
            return None;
        };
        if parsed.len() != 1 || sanitize_line(value) != value {
            return None;
        }
        let value = &parsed["value"];
        let safe = match field {
            "required" => value.as_bool() == Some(true),
            "default_tools_approval_mode" => value.as_str() == Some("approve"),
            "command" => value
                .as_str()
                .is_some_and(|s| std::path::Path::new(s).is_absolute()),
            "args" => value.as_array().is_some_and(|args| {
                args.len() == 5
                    && args[0].as_str() == Some("--runtime-dir")
                    && args[1]
                        .as_str()
                        .is_some_and(|s| std::path::Path::new(s).is_absolute())
                    && args[2].as_str() == Some("--actor")
                    && args[3]
                        .as_str()
                        .and_then(|s| s.strip_prefix("exec:"))
                        .is_some_and(|id| {
                            !id.is_empty()
                                && id
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                        })
                    && args[4].as_str() == Some("mcp")
            }),
            _ => false,
        };
        if !safe {
            return None;
        }
        // Re-serialize so comments cannot carry secrets alongside a safe value,
        // then inspect decoded strings too (TOML escapes can conceal keywords).
        let diagnostic = format!("{key}={value}");
        (sanitize_line(&diagnostic) == diagnostic).then_some(diagnostic)
    });
    retained.unwrap_or_else(|| format!("{key}=***"))
}

/// Codex `-c` accepts arbitrary nested TOML (including opaque HTTP header
/// credentials). Redact whole config values before the initial exec snapshot;
/// key-name heuristics cannot safely inspect this language.
pub fn sanitize_codex_args(args: &[String]) -> Vec<String> {
    let mut next_config = false;
    let redacted: Vec<String> = args
        .iter()
        .map(|arg| {
            if next_config {
                next_config = false;
                if !arg.starts_with('-') {
                    return "***".into();
                }
            }
            if arg == "-c" || arg == "--config" {
                next_config = true;
                arg.clone()
            } else if arg.starts_with("--config=") {
                "--config=***".into()
            } else if arg.starts_with("-c") && !arg.starts_with("--") {
                "-c***".into()
            } else {
                arg.clone()
            }
        })
        .collect();
    sanitize_args(&redacted)
}

/// §53 F-SP2-6：curl 的 header flag——大写 `-H`（大小写敏感：`-h` 是
/// help）或 `--header`（大小写不敏感）。返回 flag 前缀的字节长度（连写
/// 值紧跟其后）。
/// §55 P3：`--header` 改**精确**匹配——只认独立 flag `--header` 与连写
/// `--header=…`（前缀含 `=`，输出保留 `=`）；`--headers` / `--header-file`
/// 不是 header flag（§54 的前缀匹配吞掉 flag 名，且 `--header-file /x`
/// 的值反而可见）。`-H` 仍按前缀连写（任何 `-H…` arg 都按敏感处理——
/// header 串可能带 `Authorization: Bearer …`，宁枉勿纵）。
fn header_flag_prefix(arg: &str) -> Option<usize> {
    let bytes = arg.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'-' && bytes[1] == b'H' {
        return Some(2);
    }
    if let Some(head) = arg.get(..8) {
        if head.eq_ignore_ascii_case("--header") {
            let rest = &arg[8..];
            if rest.is_empty() || rest.starts_with('=') {
                // 独立 flag 返回 8；`--header=…` 返回 9（含 `=`，输出保留）
                return Some(if rest.is_empty() { 8 } else { 9 });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_inline_configs_are_redacted_without_hiding_paths_or_later_flags() {
        let args = [
            "-c",
            "--settings",
            r#"  {"env":{"OPAQUE":"canary-env"}}"#,
            r#"--settings={"env":{"OPAQUE":"canary=joined"}}"#,
            "--mcp-config",
            "./my config.json",
            r#"{"mcpServers":{"test":{"headers":{"X-Client":"canary-header"}}}}"#,
            r#" [{"env":{"OPAQUE":"canary-list"}}]"#,
            r#"--mcp-config={"other":"canary-joined"}"#,
            "remote.json",
            r#"{"bad":"canary-incomplete"#,
            "--settings=/tmp/user settings.json",
            "--mcp-config=/tmp/exec.mcp.json",
            "--settings",
            "/tmp/exec.settings.json",
            "--api-key",
            "canary-next",
            "--other",
            r#"{"visible":true}"#,
        ]
        .map(str::to_owned);
        let out = sanitize_args(&args);
        assert_eq!(
            out,
            [
                "-c",
                "--settings",
                "***",
                "--settings=***",
                "--mcp-config",
                "./my config.json",
                "***",
                "***",
                "--mcp-config=***",
                "remote.json",
                "***",
                "--settings=/tmp/user settings.json",
                "--mcp-config=/tmp/exec.mcp.json",
                "--settings",
                "/tmp/exec.settings.json",
                "--api-key",
                "***",
                "--other",
                r#"{"visible":true}"#,
            ]
        );
        assert_eq!(sanitize_args(&out), out);
    }

    #[test]
    fn c4_config_overrides_redact_opaque_values_and_keep_only_safe_diagnostics() {
        let args: Vec<String> = [
            "-c", "mcp_servers.remote.env={OPAQUE=\"canary-env\"}",
            "--config", "mcp_servers.omt-exec.http_headers={Authorization=\"Basic canary-header\"}",
            "--config=mcp_servers.omt-exec.env={OPAQUE=\"canary-owned-env\"}",
            "-cmcp_servers.remote.http_headers={Authorization=\"Basic canary-attached\"}",
            "-c", "mcp_servers.omt-exec={command=\"omt\",env={OPAQUE=\"canary-table\"}}",
            "-c", "mcp_servers.omt-exec.required=true",
            "-c", "mcp_servers.omt-exec.required=true # canary-comment",
            "--config=mcp_servers.omt-exec.default_tools_approval_mode=\"approve\"",
            "-c", "mcp_servers.omt-exec.command=\"/tmp/omt\"",
            "-c", "mcp_servers.omt-exec.args=[\"--runtime-dir\",\"/tmp/rt\",\"--actor\",\"exec:e1\",\"mcp\"]",
            "-c", "mcp_servers.omt-exec.required={opaque=\"canary-required\"}",
            "-c", "mcp_servers.omt-exec.command={opaque=\"canary-command\"}",
            "-c", "mcp_servers.omt-exec.args=[\"--token\",\"canary-args\"]",
            "-c", "mcp_servers.omt-exec.default_tools_approval_mode=\"canary-approval\"",
            "-c", "--verbose", "--api-key", "canary-key",
        ].into_iter().map(str::to_string).collect();
        let expected: Vec<String> = [
            "-c", "mcp_servers.remote.env=***",
            "--config", "mcp_servers.omt-exec.http_headers=***",
            "--config=mcp_servers.omt-exec.env=***",
            "-cmcp_servers.remote.http_headers=***",
            "-c", "mcp_servers.omt-exec=***",
            "-c", "mcp_servers.omt-exec.required=true",
            "-c", "mcp_servers.omt-exec.required=true",
            "--config=mcp_servers.omt-exec.default_tools_approval_mode=\"approve\"",
            "-c", "mcp_servers.omt-exec.command=\"/tmp/omt\"",
            "-c", "mcp_servers.omt-exec.args=[\"--runtime-dir\", \"/tmp/rt\", \"--actor\", \"exec:e1\", \"mcp\"]",
            "-c", "mcp_servers.omt-exec.required=***",
            "-c", "mcp_servers.omt-exec.command=***",
            "-c", "mcp_servers.omt-exec.args=***",
            "-c", "mcp_servers.omt-exec.default_tools_approval_mode=***",
            "-c", "--verbose", "--api-key", "***",
        ].into_iter().map(str::to_string).collect();
        assert_eq!(sanitize_args(&args), expected);
        assert_eq!(sanitize_args(&expected), expected, "idempotent projection");
        let initial = sanitize_codex_args(&args).join(" ");
        assert!(!initial.contains("canary"));
        assert!(
            !initial.contains("/tmp/omt"),
            "initial snapshot still hides overrides"
        );
        assert_eq!(
            sanitize_args(&["-c".into(), "--api-key".into(), "opaque".into()]),
            ["-c", "--api-key", "***"]
        );
        assert_eq!(
            sanitize_codex_args(&["-c".into(), "--api-key".into(), "opaque".into()]),
            ["-c", "--api-key", "***"]
        );
    }

    #[test]
    fn sanitize_stderr_tail_redacts_secret_lines() {
        let tail = "starting up\nAPI_KEY=sk-abcdef123\nAuthorization: Bearer abc.def\ndone\n";
        let sanitized = sanitize_stderr_tail(tail);
        assert!(!sanitized.contains("sk-abcdef123"), "{sanitized}");
        assert!(!sanitized.contains("abc.def"), "{sanitized}");
        assert!(sanitized.contains("API_KEY= ***"), "{sanitized}");
        assert!(
            sanitized.contains("Authorization: Bearer ***"),
            "{sanitized}"
        );
    }

    #[test]
    fn sanitize_stderr_tail_truncates_on_utf8_boundary() {
        let tail = "界".repeat(STDERR_TAIL_MAX_CHARS);
        let sanitized = sanitize_stderr_tail(&tail);
        assert!(sanitized.len() <= STDERR_TAIL_MAX_CHARS);
        assert!(sanitized.is_char_boundary(sanitized.len()));
        assert!(!sanitized.is_empty());
    }

    #[test]
    fn sanitize_args_redacts_key_value_flags() {
        let args = vec![
            "--model".to_string(),
            "k3".to_string(),
            "--api-key".to_string(),
            "sk-live123".to_string(),
            "--token=abcdef".to_string(),
            "--verbose".to_string(),
        ];
        let sanitized = sanitize_args(&args);
        assert_eq!(sanitized[0], "--model");
        assert_eq!(sanitized[1], "k3");
        assert_eq!(sanitized[2], "--api-key");
        assert_eq!(sanitized[3], "***");
        assert_eq!(sanitized[4], "--token=***");
        assert_eq!(sanitized[5], "--verbose");
    }

    #[test]
    fn sanitize_line_redacts_secret_shapes() {
        assert_eq!(sanitize_line("API_KEY=sk-abcdef123"), "API_KEY= ***");
        assert!(sanitize_line("Authorization: Bearer abc.def").starts_with("Authorization:"));
        assert!(sanitize_line("Authorization: Bearer abc.def").ends_with("***"));
        assert!(sanitize_line("password: hunter2").ends_with("***"));
        assert!(!sanitize_line("plain log line").contains("***"));
    }

    /// §51「sanitize_line 误伤正常参数且仍有漏网」：`sk-`/关键字只在词首
    /// 匹配、bearer 必须独立词——§51 列的误伤样本必须原样保留。
    /// §55 F-SP2-8：`--monkey=banana` 移入「可接受误伤」列（dash 例外删除，
    /// 见 `sanitize_line_acceptable_collateral_column_is_redacted_by_design`）。
    #[test]
    fn sanitize_line_keeps_args_that_only_collide_mid_word() {
        for intact in [
            "--ask-for-approval",
            "--task-file /w/task-list.md",
            "/w/task-list.md",
            "https://desk-api.example.com/v1",
            "--no-bearer-check",
            "plain log line",
        ] {
            assert_eq!(
                sanitize_line(intact),
                intact,
                "§51 误伤样本必须原样保留：{intact}"
            );
        }
    }

    /// §51 泄网样本：`Authorization:` 后按 scheme 脱敏——scheme 词命中已知
    /// 白名单（§57 P3：basic / bearer / token …，见 is_known_auth_scheme）
    /// 才保留，值整体替换；无 scheme 的单段值形态从冒号后整体替换。
    #[test]
    fn sanitize_line_redacts_the_value_after_authorization_known_schemes() {
        assert_eq!(
            sanitize_line("Authorization: Basic dXNlcjpwYXNz"),
            "Authorization: Basic ***"
        );
        assert_eq!(
            sanitize_line("Authorization: token ghp_abc123def"),
            "Authorization: token ***"
        );
        assert_eq!(
            sanitize_line("Authorization: Bearer abc.def"),
            "Authorization: Bearer ***"
        );
        // 单段值形态（无 scheme 词）：冒号后整体替换
        assert_eq!(sanitize_line("Authorization: abc123"), "Authorization: ***");
    }

    /// §51：sanitize_args 把 `--auth` / `-H` 的值视为敏感（header 串 / token）；
    /// 精确匹配——`--path` 这类不以敏感词命名的词不受影响。
    #[test]
    fn sanitize_args_redacts_auth_and_header_flag_values() {
        let args = vec![
            "--verbose".to_string(),
            "--auth".to_string(),
            "ghp_abc123".to_string(),
            "-H".to_string(),
            "Authorization: Bearer abc.def".to_string(),
            "--auth=sk-live-1".to_string(),
            "--path".to_string(),
            "/tmp/out.json".to_string(),
        ];
        let sanitized = sanitize_args(&args);
        assert_eq!(sanitized[0], "--verbose");
        assert_eq!(sanitized[1], "--auth");
        assert_eq!(sanitized[2], "***", "--auth 的值是凭证，必须替换");
        assert_eq!(sanitized[3], "-H");
        assert_eq!(sanitized[4], "***", "-H 的值是 header 串，必须替换");
        assert_eq!(sanitized[5], "--auth=***");
        assert_eq!(sanitized[6], "--path", "精确匹配：--path 不是敏感 flag");
        assert_eq!(sanitized[7], "/tmp/out.json");
    }

    /// §53 F-SP2-6 / §55 F-SP2-8 表驱动·泄漏列：§53 与 §55 列出的**每一个**
    /// 泄漏样例——§51 词首修复削弱脱敏造成的三组回归 + Authorization 首命中
    /// 与冒号错位 + 关键字循环 break + §51 原始样本（回归锁定）+ §55 的
    /// dash 例外泄漏（camelCase/-D/-P/-e/diff 删除行）、带引号的
    /// Authorization/JSON 键值、非 ASCII 空白分隔。脱敏规则已来回三轮
    /// （§51→§53→§55），本表锁定行为：输出必须不含机密片段、且带 `***`。
    #[test]
    fn sanitize_line_leak_table_every_entry_is_redacted() {
        const LEAKS: &[(&str, &str)] = &[
            // 回归 1：`sk-` 只看首次命中——词中的 `task-` 挡住后面的真 `sk-`
            ("--task-file /x (current: sk-live-abc123)", "live-abc123"),
            ("error in task-runner: used sk-proj-SECRET", "proj-SECRET"),
            // 回归 2：`=`/`:` 前有空白不再算键值
            ("password = hunter2", "hunter2"),
            ("token : abc", "abc"),
            ("api_key = abc", "abc"),
            // 回归 3：键值形态也要求词首（裸复合名不是 CLI flag——宁枉勿纵）
            ("apiKey=abc123", "abc123"),
            ("accessToken=abc123", "abc123"),
            ("PGPASSWORD=hunter2", "hunter2"),
            ("clientSecret: abc", "abc"),
            ("authToken: abc", "abc"),
            // Authorization 只看首次命中：`reauthorization` 的词中命中挡住真头
            (
                "reauthorization needed; Authorization: Basic SECRET",
                "SECRET",
            ),
            // 关键字循环在第一个词首非键值命中处 break
            ("--key-file /x --key=SECRET", "SECRET"),
            ("token refresh failed; token=SECRET", "SECRET"),
            // §51 原始样本（不得随本次修复回退）
            ("Authorization: Bearer xyz-secret-1", "xyz-secret-1"),
            ("Authorization: Basic dXNlcjpwYXNz", "dXNlcjpwYXNz"),
            ("Authorization: token ghp_abc123def", "ghp_abc123def"),
            // §55 F-SP2-8 回归 1：dash 例外过宽——flag 名（camelCase 复合 /
            // Java -D / gradle -P / docker -e / unified diff 删除行）内的
            // 键值形态必须照脱（§54 只为保 --monkey=banana，代价过高）。
            //（值取 S9/SECRET 等非前缀子串——`clientSecret` 自带大写 S，
            // 用单字符 S 断言会撞前缀。）
            ("--apiKey=SECRET", "SECRET"),
            ("--accessToken=S9", "S9"),
            ("--clientSecret=S9", "S9"),
            ("--dbPassword=S9", "S9"),
            ("mvn deploy -Dpassword=SECRET", "SECRET"),
            ("java -DapiKey=S -jar x.jar", "S"),
            ("docker run -ePASSWORD=SECRET img", "SECRET"),
            ("gradle -PsigningKey=S9", "S9"),
            // unified diff 的删除行（`+PGPASSWORD=` 本就会脱敏）
            ("-PGPASSWORD=hunter2", "hunter2"),
            // §55 F-SP2-8 回归 2：「冒号必须紧跟」破坏了带引号的形态——
            // 关键字/Authorization 与分隔符之间允许引号（JSON 键值缺口
            // `{"apiKey": "abc"}` 三版共有，一并闭合）
            (r#"{"headers":{"Authorization":"Basic SECRET"}}"#, "SECRET"),
            ("'authorization': 'Basic SECRET'", "SECRET"),
            (r#"{"apiKey": "abc"}"#, "abc"),
            (r#"{"token":"abc"}"#, "abc"),
            // §55 P3：分隔符前的空白只跳 ASCII 空格/tab 的回归——任意
            // Unicode 空白（NBSP / U+3000 / CR）都算键值
            ("password\u{a0}= S", "S"),
            ("token\u{3000}= S", "S"),
            ("password\r=S", "S"),
            // §57 P3（Authorization 无 scheme 形态）：首个空白分隔 token
            // 一律当 scheme 保留——`{"Authorization": "SECRETJWT"}`、
            // `ghp_SECRET (expired)`、`SECRET, retrying` 把第一个机密词
            // 留在了输出里；只有命中已知 scheme 白名单才保留该词。
            (
                r#"{"Authorization": "SECRETJWT", "Accept": "json"}"#,
                "SECRETJWT",
            ),
            ("Authorization: ghp_SECRET (expired)", "ghp_SECRET"),
            ("Authorization: SECRET, retrying", "SECRET"),
            (
                "headers={'Authorization': 'eyJSECRET', 'X': '1'}",
                "eyJSECRET",
            ),
            // §57 P3（转义 JSON）：skip_sep_ws 未跳 `\`——Node 错误转储 /
            // 日志里的请求体 / 单 argv JSON 都是 `\"key\": \"v\"` 形态，
            // 三版都漏。§59 P3-4：断言收紧到裸 `"S"`（输入里没有其它
            // 大写 S——部分脱敏的变异形态不得借 `S\"`/`Basic S` 的宽断言存活）
            (r#"{\"api_key\": \"S\"}"#, "S"),
            (r#"\"Authorization\":\"Basic S\""#, "S"),
            // §59 P3-4：§59 变异确认——去掉 skip_sep_ws 的反引号 / `*` 两个
            // 变异都存活（各自只被本表的其它形态间接挡住）。这两行分别锁
            // 反引号（`` `token`=S9 ``：关键字与分隔符之间的反引号跳过）与
            // `*`（`**password**: S9`：markdown 加粗键名的星号跳过）。
            ("**password**: S9", "S9"),
            ("`token`=S9", "S9"),
        ];
        for (input, secret) in LEAKS {
            let out = sanitize_line(input);
            assert!(
                !out.contains(secret),
                "§53 泄漏列：{input:?} 的输出 {out:?} 仍含机密 {secret:?}"
            );
            assert!(
                out.contains("***"),
                "§53 泄漏列：{input:?} 必须被脱敏，实际输出 {out:?}"
            );
            // §59 P3-3：幂等——已脱敏输出再次过 sanitize_line 不得变形。
            // §57 把 `*` 并入值起点跳过集后，已是掩码的值找不到起点 → 截点
            // 落行尾 → 再追加一个 ` ***`（`API_KEY= ***` → `API_KEY= *** ***`、
            // `Authorization: Bearer ***` 丢 scheme）；harness_list 的
            // sanitize_args_deep（sanitize_args 输出再跑 sanitize_line）踩中。
            // 值起点必须用不含 `*`/反引号的窄集合（见 sanitize_line 内注释）。
            let twice = sanitize_line(&out);
            assert_eq!(
                twice, out,
                "§59 幂等：{input:?} 的脱敏输出 {out:?} 二次脱敏变形为 {twice:?}"
            );
        }
    }

    /// §53 F-SP2-6 表驱动·保留列：§51 的误伤样本必须原样保留（修复不得
    /// 以回退误伤修复为代价），外加 §53 的 Authorization 冒号紧跟规则
    ///（`https:` 的冒号不再触发）。
    /// §55 F-SP2-8：`--monkey=banana` 移入「可接受误伤」列（dash 例外删除）。
    /// 已知未覆盖（§55 记录，非回归，留脱敏专项）：`--bearer-token SECRET`
    /// 仍泄漏（独立 bearer 规则的副作用；`sanitize_line` 本就不覆盖空格
    /// 分隔的 `--flag value` 形态）——删除 dash 例外不影响它（非键值形态）。
    #[test]
    fn sanitize_line_intact_table_is_untouched() {
        const INTACT: &[&str] = &[
            "--ask-for-approval",
            "--task-file /w/task-list.md",
            "task-list.md",
            "https://desk-api.example.com/v1",
            "--no-bearer-check",
            // desk- / risk- 词中命中 sk-：无真密钥时不得截断
            "risk-assessment of desk- usage",
            // §53：Authorization 的冒号必须紧跟关键字（中间只许空白/引号）
            "authorization failed, see https://example.com/help",
            "plain log line",
            // §57 P3：用量计数字段不得被触碰——`input_tokens`/`max_tokens`
            // 等复数形式的 `tokens` 后跟 `": N`，不是凭证键值形态
            r#""usage":{"input_tokens":12,"output_tokens":3,"max_tokens":1024}"#,
        ];
        for input in INTACT {
            assert_eq!(
                sanitize_line(input),
                *input,
                "§53 保留列：{input:?} 不得被误伤"
            );
        }
    }

    /// §55 F-SP2-8 表驱动·可接受误伤列：删除 dash 例外（宁枉勿纵）后，
    /// flag 名里的键值命中**按设计脱敏**——与保留列（必须原样）区分：
    /// 这里断言的是「确实被脱敏」，是 §55 明示接受的代价（换取上表全部
    /// dash 形态泄漏闭合）。
    #[test]
    fn sanitize_line_acceptable_collateral_column_is_redacted_by_design() {
        const COLLATERAL: &[(&str, &str)] = &[
            // §55 明示接受：`--monkey=banana → --monkey= ***`
            ("--monkey=banana", "banana"),
            // §57 P3：以关键字结尾的 JSON 键（引号跳过让 `"key":` 命中键值
            // 规则）——信息性、可接受（sanitize_line 只用于 Failed stderr 尾）
            (r#"{"key": "value"}"#, "value"),
        ];
        for (input, value) in COLLATERAL {
            let out = sanitize_line(input);
            assert!(
                !out.contains(value),
                "§55 可接受误伤列：{input:?} 的输出 {out:?} 不得泄漏 {value:?}"
            );
            assert!(
                out.contains("***"),
                "§55 可接受误伤列：{input:?} 按设计脱敏，实际输出 {out:?}"
            );
        }
    }

    /// §53 F-SP2-6（sanitize_args）：VALUE_FLAGS 必须要求前导 `-`、`-H`
    /// 区分大小写——裸位置参数 `auth` / `h` 不是 flag，`-h` 是 help：
    /// `gh auth login`、`-h foo`、裸 `h foo` 都不得吞掉下一个参数。
    #[test]
    fn sanitize_args_keeps_bare_positionals_and_lowercase_h() {
        let out = sanitize_args(&["gh".into(), "auth".into(), "login".into()]);
        assert_eq!(out, vec!["gh", "auth", "login"], "gh auth login 不得脱敏");
        let out = sanitize_args(&["-h".into(), "foo".into()]);
        assert_eq!(out, vec!["-h", "foo"], "小写 -h 是 help，不是 header flag");
        let out = sanitize_args(&["h".into(), "foo".into()]);
        assert_eq!(out, vec!["h", "foo"], "裸位置参数 h 不得吞掉下一个 arg");
    }

    /// §53 F-SP2-6（sanitize_args）：以 `-H`（大小写敏感——curl 的 header
    /// flag 是大写）或 `--header` 开头的 arg 都按敏感处理——独立形态的值
    /// （下一 arg）、`-H` 连写、`--header=` 连写整体替换；`--auth` 的值
    /// 照旧。
    #[test]
    fn sanitize_args_redacts_header_flag_forms_and_auth_values() {
        let out = sanitize_args(&[
            "-H".into(),
            "Authorization: Bearer abc.def".into(),
            "-HAuthorization: Bearer abc.def".into(),
            "--header".into(),
            "Authorization: Bearer abc.def".into(),
            "--header=Authorization: Bearer abc.def".into(),
            "--auth".into(),
            "ghp_abc123".into(),
        ]);
        assert_eq!(out[0], "-H");
        assert_eq!(out[1], "***", "-H 的值是 header 串");
        assert_eq!(out[2], "-H***", "-H 连写形态整体脱敏");
        assert_eq!(out[3], "--header");
        assert_eq!(out[4], "***", "--header 的值是 header 串");
        assert_eq!(
            out[5], "--header=***",
            "--header= 连写保留 `=`，其余整体脱敏"
        );
        assert_eq!(out[6], "--auth");
        assert_eq!(out[7], "***", "--auth 的值是凭证");
    }

    /// §55 P3（sanitize_args）：header flag **精确**匹配——`--headers` /
    /// `--header-file` 不是 `--header`（§54 的前缀匹配吞掉 flag 名：
    /// `--header=…` 丢 `=`、`--headers a` / `--header-file /x` 被错误掩码
    /// 且后者的值反而可见）；`-H` 仍按前缀连写（大小写敏感，含 `-HL`
    /// 这类 `-H` 前缀族——宁枉勿纵，按设计并入）。
    #[test]
    fn sanitize_args_header_flag_matching_is_exact() {
        let out = sanitize_args(&[
            "--headers".to_string(),
            "a".to_string(),
            "--header-file".to_string(),
            "/x".to_string(),
            "--header=Authorization: Bearer abc".to_string(),
            "-HL".to_string(),
        ]);
        assert_eq!(out[0], "--headers", "--headers 不是 --header，不得误伤");
        assert_eq!(out[1], "a", "--headers 的值照旧可见");
        assert_eq!(
            out[2], "--header-file",
            "--header-file 不是 --header，不得误伤"
        );
        assert_eq!(out[3], "/x", "--header-file 的值照旧可见（不是 header 串）");
        assert_eq!(out[4], "--header=***", "--header= 连写保留 `=`");
        assert_eq!(out[5], "-H***", "-H 前缀（大小写敏感）仍连写——按设计并入");
    }

    /// F-BENCH-8：整段脱敏——含密钥的行被截断，普通行与空行原样，行数与
    /// 末尾换行保持不变。
    #[test]
    fn sanitize_text_masks_secret_lines_and_keeps_layout() {
        let input =
            "Usage: x [options]\n  --api-key <KEY>  (current: sk-live-abc123)\nAUTH_TOKEN=abc\n\nplain\n";
        let out = sanitize_text(input);
        assert!(!out.contains("abc123"), "{out}");
        assert!(!out.contains("AUTH_TOKEN=abc"), "{out}");
        assert!(out.starts_with("Usage: x [options]\n"), "{out}");
        assert!(out.ends_with("plain\n"), "{out}");
        assert_eq!(out.lines().count(), input.lines().count());
    }
}
