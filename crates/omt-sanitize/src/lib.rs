//! Shared by persistence and launch paths without linking execution code.

/// Accept one non-flag model ID suitable for a literal command argument.
pub fn valid_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && !model.starts_with('-')
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:/".contains(&b))
}

// A pasted GitHub credential need not have a key or Authorization header.
// Check a short ASCII prefix of its payload, including fine-grained PATs.
// Deliberately leave short source identifiers and examples alone.
fn github_credential_offset(text: &str) -> Option<usize> {
    for (start, _) in text.match_indices('g') {
        let suffix = &text[start..];
        let payload = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"]
            .iter()
            .find_map(|p| suffix.strip_prefix(*p));
        if payload.is_some_and(|rest| {
            rest.as_bytes()
                .get(..20)
                .is_some_and(|s| s.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_'))
        }) {
            return Some(start);
        }
    }
    None
}

pub fn has_github_credential(text: &str) -> bool {
    github_credential_offset(text).is_some()
}

/// §3.1 secrets 纪律：无 regex 依赖的行级启发式脱敏，用于诊断和本地派工检查。
///
/// §51 修订：
/// - 关键字与 `sk-` 只在**词首**匹配——`--ask-for-approval`、`--task-file`、
///   `/w/task-list.md`、`https://desk-api…`、`--monkey=banana` 这类中间撞上
///   `sk-`/`key` 的正常参数不再被截断（此前 `--ask- ***`）。
/// - `bearer` 必须是独立词（其后不得紧跟字母数字或 `-`）——`--no-bearer-check`
///   不再被截断；`Bearer <值>` 照旧脱敏。
/// - `Authorization:` 后按 scheme 整体脱敏（任意 scheme）：`Basic …`、
///   `token ghp_…` 此前完全漏网；scheme 词保留（诊断有用），其后的值整体
///   替换。
///
/// §53 F-SP2-6 修订（§51 的词首修复削弱了脱敏，三组回归——行为由表驱动
/// 测试 `sanitize_line_leak_table_every_entry_is_redacted` /
/// `sanitize_line_intact_table_is_untouched` /
/// `sanitize_line_acceptable_collateral_column_is_redacted_by_design` 锁定）：
/// - **键值形态不再要求词首**：「关键字 + 可选空白 + `=`/`:`」任意位置命中
///   （`apiKey=…`、`PGPASSWORD=…`、`clientSecret: …`）；分隔符前的空白
///   （`password = hunter2`、`token : abc`）重新算键值。
/// - `sk-` 用 `match_indices` 取第一个**词首**命中——词中的 `task-`/
///   `desk-` 不再挡住后面的真 `sk-` 密钥。
/// - Authorization 遍历命中（`reauthorization` 的词中命中不挡真头），且
///   冒号必须紧跟关键字——`… see https://…` 的 `https:` 冒号不再误伤。
/// - 关键字循环不再在首个词首非键值命中处 break（`--key-file /x
///   --key=SECRET` 的后者必须命中）。
///
/// §55 F-SP2-8 修订（§54 复审：dash 例外过宽、「冒号必须紧跟」破坏引号
/// 形态、空白只跳 ASCII 空格/tab——取最简单、宁枉勿纵的方案）：
/// - **dash 例外删除**：§54 的「命中所在 token 以 `-` 开头即跳过」只为保
///   `--monkey=banana`，却放过 `--apiKey=SECRET`、`-Dpassword=…`、
///   `-ePASSWORD=…`、`-PsigningKey=…`、diff 删除行 `-PGPASSWORD=`——键值
///   形态现在**任意位置**命中即脱敏；`--monkey=banana` 移入「可接受误伤」
///   列（测试按列区分）。
/// - 键值与 Authorization 的分隔符判定都跳过**任意 Unicode 空白和引号**
///   （`"`/`'`）——`{"headers":{"Authorization":"Basic SECRET"}}`、
///   `'authorization': 'Basic SECRET'`、`{"apiKey": "abc"}`（关键字与 `:`
///   之间隔着闭合引号的 JSON 形态）闭合；Authorization 的 scheme 值前也
///   跳过引号。
/// - 空白从「ASCII 空格/tab」回到 `char` 级：NBSP（U+00A0）、U+3000、`\r`
///   等都算键值分隔前的合法空白（`trim_start_matches` 的字符闭包保证偏移
///   算术仍在字节边界上）。
///
/// §57 P3 修订：
/// - Authorization 的 scheme 词改**已知白名单**（basic / bearer / token /
///   digest / negotiate / ntlm / dpop / apikey / aws4-hmac-sha256，去引号、
///   不区分大小写）——首个空白分隔 token 无条件保留会泄漏无 scheme 形态
///   （`{"Authorization": "SECRETJWT"}`、`Authorization: ghp_SECRET (expired)`、
///   `Authorization: SECRET, retrying`）。
/// - 跳过集补 `\`（+ 反引号 / `*`）——转义 JSON（`{\"api_key\": \"S\"}`、
///   `\"Authorization\":\"Basic S\"`）三版都漏。
pub fn sanitize_line(line: &str) -> String {
    const KEYWORDS: &[&str] = &["key", "token", "secret", "password", "bearer"];
    // F-U2-8(a)：ascii 小写不改字节长度——lower 的偏移对原串安全（多字节
    // 非 ASCII 字符不会被 to_ascii_lowercase 改写）。
    let lower = line.to_ascii_lowercase();
    let mut cut = github_credential_offset(line);
    let mut note = |at: usize| {
        cut = Some(cut.map_or(at, |c| c.min(at)));
    };
    // 词首判定：前一个字节不是 ascii 字母数字（行首也算词首；多字节 UTF-8
    // 字节的 is_ascii_alphanumeric 为 false，中文后接英文关键词也算词首——
    // 宁枉勿纵）。
    let is_word_start =
        |pos: usize| -> bool { pos == 0 || !lower.as_bytes()[pos - 1].is_ascii_alphanumeric() };
    // §55：关键字/Authorization 与分隔符（`=`/`:`）之间允许任意 Unicode
    // 空白**和引号**——JSON 键值（`{"apiKey": "abc"}`）、带引号的
    // Authorization 头都算命中。trim_start_matches 按字符跳过，偏移差
    //（字节）仍是字符边界。
    // §57 P3：跳过集补 `\`（转义 JSON：Node 错误转储 / 日志里的请求体 /
    // 单 argv JSON 都是 `\"key\": \"v\"` 形态，三版都漏），顺带并入
    // 反引号与 `*`（markdown / 强调包裹的同构形态，宁枉勿纵）。
    let skip_sep_ws =
        |c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '\\' || c == '`' || c == '*';
    // §59 P3-3：**值起点**用窄集合——不含 `*`、也不含反引号。宽集合会把已
    // 脱敏输出里的掩码 `***` 当「分隔符前缀」整体跳过 → 值起点找不到 →
    // 截点落行尾 → 再追加一个 ` ***`（`API_KEY= ***` → `API_KEY= *** ***`、
    // `--token=***` 尾巴多一个 ` ***`、`Authorization: Bearer ***` 连 scheme
    // 一起丢）——脱敏不再幂等，而 `sanitize_args_deep`
    // （omt-exec/src/local.rs）对 `sanitize_args` 的输出**再跑一遍**
    // sanitize_line，harness_list 工具输出实测踩中。掩码值本身当普通值
    // 命中（截点落在 `*` 上）即恢复幂等；`` ` `` 同理不入值起点集合
    //（`**password**: ***` 的重脱敏路径）。
    let skip_value_edge = |c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '\\';
    for kw in KEYWORDS {
        // §53：遍历全部命中——词中命中、或词首但非键值（`--key-file`）都
        // 不得挡住同串后面的真键值形态（`--key-file /x --key=SECRET`）。
        // §55：dash 例外删除——键值命中不再要求词首，也不再看 flag 名。
        for (pos, _) in lower.match_indices(kw) {
            let after = &lower[pos + kw.len()..];
            let rest = after.trim_start_matches(skip_sep_ws);
            let ws = after.len() - rest.len();
            let is_kv = rest.starts_with('=') || rest.starts_with(':');
            if is_kv {
                // 值起点：跳过连续的分隔符/空白/引号/`\`（§55 引号、§57 转义
                // JSON；`{"token":"abc"}` 的值从 abc 起截）。§59 P3-3：用窄
                // 集合（不含 `*`/反引号）——掩码 `***` 是合法值起点，脱敏
                // 保持幂等（见 skip_value_edge 注释）
                let value_start = rest
                    .find(|c: char| !skip_value_edge(c) && c != '=' && c != ':')
                    .map(|off| pos + kw.len() + ws + off)
                    .unwrap_or(line.len());
                note(value_start);
                break;
            }
            if !is_word_start(pos) {
                // 词中且非键值形态——继续找后面的命中
                continue;
            }
            if *kw == "bearer"
                // 独立词：其后不得紧跟字母数字或 `-`（kebab-case 的
                // `--no-bearer-check` 不是 Bearer scheme）
                && !after
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-')
            {
                // 保留 Bearer，值部分替换
                note(pos + kw.len());
                break;
            }
            // 词首但既非键值也非独立 bearer（`--key-file`）——继续找后面的
            // 命中，不得 break
        }
    }
    // §53：`sk-` 前缀密钥形态取第一个**词首**命中（保留 sk-，值部分替换）——
    // `--task-file /x (current: sk-…)` 里词中的 `task-` 不再挡住后面的真密钥。
    for (pos, _) in lower.match_indices("sk-") {
        if is_word_start(pos) {
            note(pos + 3);
            break;
        }
    }
    // §51/§53：Authorization: 后按 scheme 脱敏——scheme 词**只有命中已知
    // 白名单**（is_known_auth_scheme）才保留，其后的值整体替换；
    // `Authorization: <单段值>`（无 scheme 形态）从冒号后直接整体替换。
    // §53：遍历命中且冒号必须紧跟关键字；§55：关键字与冒号之间允许空白
    // **和引号**（`"Authorization":"Basic …"`、`'authorization': 'Basic …'`），
    // scheme 值前也跳过引号。§59 P3-3：值起点/跟随跳过用窄集合
    //（skip_value_edge——掩码 `***` 是合法值起点，重脱敏幂等）。
    for (pos, _) in lower.match_indices("authorization") {
        if !is_word_start(pos) {
            continue;
        }
        let after_kw = &lower[pos + "authorization".len()..];
        let trimmed = after_kw.trim_start_matches(skip_sep_ws);
        if !trimmed.starts_with(':') {
            // 不是 Authorization 头（`authorization failed, see https://…`）——
            // 不得拿后面任意位置的冒号（`https:`）误伤
            continue;
        }
        let credentials = &trimmed[1..];
        if let Some(mut value_start) = credentials.find(|c: char| !skip_value_edge(c)) {
            // 跳过一个 scheme 词（Basic / Bearer / token …）再取值；
            // §57 P3：scheme 词只有命中已知白名单才保留——首个空白分隔
            // token 无条件保留会把无 scheme 形态的第一个机密词留下
            //（`Authorization: ghp_SECRET (expired)`）。
            let scheme_and_rest = &credentials[value_start..];
            let scheme_len = scheme_and_rest
                .find(|c: char| c.is_whitespace())
                .unwrap_or(scheme_and_rest.len());
            let scheme_token = &scheme_and_rest[..scheme_len];
            let after_scheme = &scheme_and_rest[scheme_len..];
            if let Some(follow) = after_scheme.find(|c: char| !skip_value_edge(c)) {
                if is_known_auth_scheme(scheme_token) {
                    value_start += scheme_len + follow;
                }
            }
            let colon_off = after_kw.len() - trimmed.len() + 1;
            note(pos + "authorization".len() + colon_off + value_start);
        }
        break;
    }
    match cut {
        Some(idx) if idx <= line.len() && line.is_char_boundary(idx) => {
            format!("{} ***", line[..idx].trim_end())
        }
        _ => line.to_string(),
    }
}

/// §57 P3：Authorization 的已知 scheme 白名单——冒号后的首个空白分隔
/// token 只有命中已知 scheme（去引号、不区分大小写）才保留；否则整个值
/// 从起点替换。此前首个 token **无条件**当 scheme 保留：
/// `{"Authorization": "SECRETJWT", …}`、`Authorization: ghp_SECRET (expired)`、
/// `Authorization: SECRET, retrying` 都把第一个机密词留在了输出里。
fn is_known_auth_scheme(token: &str) -> bool {
    const SCHEMES: &[&str] = &[
        "basic",
        "bearer",
        "token",
        "digest",
        "negotiate",
        "ntlm",
        "dpop",
        "apikey",
        "aws4-hmac-sha256",
    ];
    let bare = token.trim_matches(|c| c == '"' || c == '\'');
    SCHEMES
        .iter()
        .any(|scheme| bare.eq_ignore_ascii_case(scheme))
}

/// F-BENCH-8（评测设计 B）：语料采集的整段文本脱敏——逐行过 sanitize_line，
/// 保留原有换行结构（含末尾换行）。help / models 输出可能回显 env 里的 key
/// （如 `--api-key <KEY>  (current: sk-…)`），harness-capture 先调用本函数，
/// 再做 HOME / 时间戳 / pid 归一。
pub fn sanitize_text(text: &str) -> String {
    let mut out = text
        .lines()
        .map(sanitize_line)
        .collect::<Vec<_>>()
        .join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_github_credentials_are_masked_even_without_a_header() {
        for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"] {
            let raw = format!("样例 ghp_short，{prefix}{} 不应保留", "Example0".repeat(5));
            assert!(has_github_credential(&raw));
            let masked = sanitize_line(&raw);
            assert_eq!(masked, "样例 ghp_short， ***");
            assert_eq!(sanitize_line(&masked), masked);
        }
        for snippet in [
            "ghp_test_method",
            "github_pat_…",
            "ghs_中文说明",
            "src/auth.rs",
        ] {
            assert!(!has_github_credential(snippet));
            assert_eq!(sanitize_line(snippet), snippet);
        }
    }
}
