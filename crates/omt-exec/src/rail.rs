//! F-TERM-113（用户决定 2026-10-30）：桌面端图标栏工作区列表的镜像
//! `<runtime>/exec/rail.json`。图标栏列表只存在 webview 的 localStorage
//! （KTD14，`omt-desktop-workspaces`），而 master 派发判定在 `omt mcp` 进程
//! 里读不到它——桌面端在列表变化时把**路径**镜像到这里，`local.rs` 的
//! master 派发闸门据此拒绝向已移出列表的工作区派发（R29 取「图标栏」口
//! 径；KTD13 的 known-homes 只用于解析路径）。
//!
//! 按**路径**匹配而不是 homeId：列表条目的 homeId 可能在重新声明后变化，
//! 也可能为空（见 workspaceList.ts 与 store.ts 里 `fresh.homeId` 的更新）。
//! 主 agent 只由桌面端拉起，正常使用时文件一定存在——读取失败（缺失 /
//! 损坏）按 fail closed 处理（拒绝派发），文件由桌面端在每次列表变化时
//! 重写（`rail_sync` Tauri 命令 → [`save`]）。

use std::path::{Path, PathBuf};

/// rail.json 的载荷：`{"paths": ["<home 目录>", ...]}`（home 目录 =
/// `<workspace 根>/.omt`，与 daemon 握手 / known-homes 报告的 path 同形）。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rail {
    pub paths: Vec<String>,
}

/// F-TERM-113：原子写 rail.json（加锁 + 临时文件 rename，写法与
/// desktop_settings::save 同一模式——桌面端列表变化与 master 派发读取
/// 可能并发）。
pub fn save(runtime_dir: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let rail = Rail {
        paths: paths.iter().map(|p| p.display().to_string()).collect(),
    };
    let text = serde_json::to_string_pretty(&rail).map_err(|e| e.to_string())?;
    let path = crate::layout::rail_file(runtime_dir);
    let _lock =
        omt_harness::atomic_json::lock_exclusive(&path, std::time::Duration::from_secs(10))?;
    omt_harness::atomic_json::write_atomic(&path, &text)
}

/// F-TERM-113：读取结果——Ok = 文件可用；Err(reason) = 缺失 / 损坏（调用
/// 方 fail closed：拒绝 master 派发并说明需要打开桌面端）。
pub fn load(runtime_dir: &Path) -> Result<Rail, String> {
    let path = crate::layout::rail_file(runtime_dir);
    let text = std::fs::read_to_string(&path)
        .map_err(|err| format!("{} 读取失败：{err}", path.display()))?;
    serde_json::from_str::<Rail>(&text)
        .map_err(|err| format!("{} 无法解析：{err}", path.display()))
        .and_then(|rail| {
            rail.paths
                .iter()
                .all(|p| p.starts_with('/'))
                .then_some(rail)
                .ok_or_else(|| format!("{} 的 paths 含非绝对路径", path.display()))
        })
}

/// 规范化比较：两边都 canonicalize（macOS 的 /tmp ↔ /private/tmp 一类）；
/// canonicalize 失败（目录不存在）时退回原样比较——列表条目记的是原始写
/// 法，与 daemon / known-homes 报告的规范路径要能对上。
fn same_home(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// F-TERM-113：home 路径是否在图标栏列表中。Err = rail.json 不可用
/// （缺失 / 损坏），调用方按 fail closed 拒绝。
pub fn contains(runtime_dir: &Path, home_path: &Path) -> Result<bool, String> {
    let rail = load(runtime_dir)?;
    Ok(rail
        .paths
        .iter()
        .any(|p| same_home(Path::new(p), home_path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_dir(root: &Path) -> PathBuf {
        let home = root.join(".omt");
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    /// F-TERM-113：路径在列表内放行（含经符号链接的形态）；不在列表内
    /// Err 侧拒绝；文件缺失与损坏都按不可用（fail closed）。
    #[test]
    fn contains_matches_by_path_and_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path().join("runtime");
        std::fs::create_dir_all(&rt).unwrap();
        let ws = home_dir(&tmp.path().join("ws"));
        let other = home_dir(&tmp.path().join("other"));

        // 缺失 → Err（fail closed）
        assert!(contains(&rt, &ws).is_err(), "文件缺失必须拒绝");

        save(&rt, &[ws.clone(), other]).unwrap();
        assert_eq!(contains(&rt, &ws), Ok(true));
        // 未收录的工作区
        let stranger = home_dir(&tmp.path().join("stranger"));
        assert_eq!(contains(&rt, &stranger), Ok(false));

        // 符号链接：列表记原始写法 /tmp/...，判定传入规范形态（或反过来）
        // 仍匹配——macOS 的 /tmp ↔ /private/tmp
        let link = tmp.path().join("ws-link");
        std::os::unix::fs::symlink(tmp.path().join("ws"), &link).unwrap();
        assert_eq!(
            contains(&rt, &link.join(".omt")),
            Ok(true),
            "符号链接路径必须仍匹配"
        );

        // 损坏 → Err（fail closed）
        std::fs::write(crate::layout::rail_file(&rt), "{ not json").unwrap();
        assert!(contains(&rt, &ws).is_err(), "损坏文件必须拒绝");

        // 相对路径条目 → 视为不可用（fail closed）
        std::fs::write(
            crate::layout::rail_file(&rt),
            r#"{"paths": ["relative/.omt"]}"#,
        )
        .unwrap();
        assert!(contains(&rt, &ws).is_err(), "非绝对路径必须拒绝");
    }

    /// F-TERM-113：save 是幂等整写——重写后旧条目消失。
    #[test]
    fn save_replaces_the_whole_list() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path().join("runtime");
        std::fs::create_dir_all(&rt).unwrap();
        let a = home_dir(&tmp.path().join("a"));
        let b = home_dir(&tmp.path().join("b"));
        save(&rt, &[a.clone(), b.clone()]).unwrap();
        save(&rt, std::slice::from_ref(&a)).unwrap();
        assert_eq!(contains(&rt, &a), Ok(true));
        assert_eq!(contains(&rt, &b), Ok(false), "整写：被移除的条目不再放行");
    }
}
