//! KTD5：桌面端自有设置 `<runtime>/exec/desktop.json`。与 `policy.json`
//! 分开：policy 是 CLI / MCP / 终端主 agent 共用的派发闸门（旧版 omt CLI
//! 会读它，`deny_unknown_fields` 拒绝未知字段——新字段写进去会让全部
//! CLI / MCP 派发失败），这里只放桌面端自己的三项：
//!
//! - `desktopMaxDurationSec`：桌面端派发的时长上限，默认 7200（此前写死
//!   `DEFAULT_MAX_DURATION`）；
//! - `interactiveMaxDurationSec`：内嵌终端（交互式 exec）的时长上限，
//!   默认 null = 不限时（R24）；
//! - `terminalMasterDispatch`：终端主 agent 的派发授权开关（U11 接入闸门，
//!   不依赖全局 `allowFromMcp`）。
//!
//! 文件缺失或损坏时回落默认值并带一条警告（在派发策略页显示），**绝不
//! 阻塞桌面端启动 exec**；时长上限的修改只对新 exec 生效。

use std::path::Path;
use std::time::Duration;

use omt_domain::error::Problem;

/// 桌面端派发上限的出厂默认（R24：现在是写死的 120 分钟）。
pub const DEFAULT_DESKTOP_MAX_DURATION_SEC: u64 = 120 * 60;

/// F-TERM-46：时长上限（30 天）——超大值会让 `Instant + Duration` panic
///（shim 直接崩、waiter 线程死后 exec 永不进终态），正是 KTD5 要防的
/// 那类哨兵事故。
pub const MAX_DURATION_SEC: u64 = 30 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopSettings {
    /// None = 不限时（用户显式设为 null）
    pub desktop_max_duration_sec: Option<u64>,
    /// 默认 None（不限时）；R24 交互式终端
    pub interactive_max_duration_sec: Option<u64>,
    /// R27：终端主 agent 派发授权（U11 的闸门读取）
    pub terminal_master_dispatch: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            desktop_max_duration_sec: Some(DEFAULT_DESKTOP_MAX_DURATION_SEC),
            interactive_max_duration_sec: None,
            terminal_master_dispatch: false,
        }
    }
}

/// load 的结果：损坏时回落默认值 + 警告（不报错——绝不阻塞派发）。
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub settings: DesktopSettings,
    /// None = 正常（文件缺失或可读）；Some = 文件存在但无法使用
    pub warning: Option<String>,
}

pub fn load(runtime_dir: &Path) -> Loaded {
    let path = crate::layout::desktop_settings_file(runtime_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Loaded {
                settings: DesktopSettings::default(),
                warning: None,
            }
        }
        Err(err) => {
            return Loaded {
                settings: DesktopSettings::default(),
                warning: Some(format!("读取 {} 失败：{err}", path.display())),
            }
        }
    };
    match serde_json::from_str::<DesktopSettings>(&text) {
        Ok(settings) => match validate(&settings) {
            Ok(()) => Loaded {
                settings,
                warning: None,
            },
            Err(err) => Loaded {
                settings: DesktopSettings::default(),
                warning: Some(format!(
                    "{} 的 {} 无效：{}，已回落默认值",
                    path.display(),
                    err.0,
                    err.1
                )),
            },
        },
        Err(err) => Loaded {
            settings: DesktopSettings::default(),
            warning: Some(format!("{} 无法解析：{err}，已回落默认值", path.display())),
        },
    }
}

/// 校验失败的字段与原因（INVALID_INPUT 的载荷）。
pub struct InvalidField(pub &'static str, pub String);

fn check_duration(field: &'static str, secs: Option<u64>) -> Result<(), InvalidField> {
    if let Some(secs) = secs {
        if secs < crate::policy::MIN_DURATION_SEC {
            return Err(InvalidField(
                field,
                format!(
                    "不得小于 {} 秒（当前值 {secs}），null 表示不限时",
                    crate::policy::MIN_DURATION_SEC
                ),
            ));
        }
        if secs > MAX_DURATION_SEC {
            return Err(InvalidField(
                field,
                format!("不得大于 {MAX_DURATION_SEC} 秒（30 天，当前值 {secs}）"),
            ));
        }
    }
    Ok(())
}

pub fn validate(settings: &DesktopSettings) -> Result<(), InvalidField> {
    check_duration("desktopMaxDurationSec", settings.desktop_max_duration_sec)?;
    check_duration(
        "interactiveMaxDurationSec",
        settings.interactive_max_duration_sec,
    )?;
    Ok(())
}

pub fn save(runtime_dir: &Path, settings: &DesktopSettings) -> Result<(), String> {
    validate(settings).map_err(|e| format!("{}：{}", e.0, e.1))?;
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let path = crate::layout::desktop_settings_file(runtime_dir);
    let _lock = omt_harness::atomic_json::lock_exclusive(&path, Duration::from_secs(10))?;
    omt_harness::atomic_json::write_atomic(&path, &text)
}

/// 桌面端派发的实际上限：None = 不限时（watchdog 不启动，KTD5 禁止
/// `Duration::MAX` 哨兵——`Instant` 相加会 panic）。
pub fn desktop_max_duration(settings: &DesktopSettings) -> Option<Duration> {
    settings.desktop_max_duration_sec.map(Duration::from_secs)
}

/// 交互式 exec 的实际上限（默认 None = 不限时）。
pub fn interactive_max_duration(settings: &DesktopSettings) -> Option<Duration> {
    settings
        .interactive_max_duration_sec
        .map(Duration::from_secs)
}

const KNOWN_KEYS: [&str; 3] = [
    "desktopMaxDurationSec",
    "interactiveMaxDurationSec",
    "terminalMasterDispatch",
];

/// merge 语义的保存入口：只覆盖 `patch` 里出现的已知键，其余保留现值——
/// 旧前端整体反序列化再整体保存时，没带上的新字段不会被重置成默认值。
/// 未知键按 INVALID_INPUT 拒绝（拼错键名不该静默丢失）。
pub fn apply_patch(
    runtime_dir: &Path,
    patch: &serde_json::Value,
) -> Result<DesktopSettings, Problem> {
    let Some(obj) = patch.as_object() else {
        return Err(invalid(
            "desktopSettings",
            "patch 必须是 JSON 对象".to_string(),
        ));
    };
    for key in obj.keys() {
        if !KNOWN_KEYS.contains(&key.as_str()) {
            return Err(invalid("desktopSettings", format!("未知字段：{key}")));
        }
    }
    let current =
        serde_json::to_value(load(runtime_dir).settings).map_err(|e| io(e.to_string()))?;
    let mut merged = current;
    if let Some(merged_obj) = merged.as_object_mut() {
        for (key, value) in obj {
            merged_obj.insert(key.clone(), value.clone());
        }
    }
    let settings: DesktopSettings = serde_json::from_value(merged)
        .map_err(|e| invalid("desktopSettings", format!("值类型无效：{e}")))?;
    validate(&settings).map_err(|e| invalid(e.0, e.1))?;
    save(runtime_dir, &settings).map_err(io)?;
    Ok(settings)
}

fn invalid(field: &str, message: String) -> Problem {
    Problem::with_details("INVALID_INPUT", message, |d| {
        d.insert("field".into(), field.into());
    })
}

fn io(message: String) -> Problem {
    Problem::new("IO_ERROR", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_raw(rt: &Path, text: &str) {
        std::fs::create_dir_all(crate::layout::exec_dir(rt)).unwrap();
        std::fs::write(crate::layout::desktop_settings_file(rt), text).unwrap();
    }

    #[test]
    fn missing_file_yields_defaults_without_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let loaded = load(tmp.path());
        assert_eq!(loaded.settings, DesktopSettings::default());
        assert_eq!(
            loaded.settings.desktop_max_duration_sec,
            Some(DEFAULT_DESKTOP_MAX_DURATION_SEC)
        );
        assert_eq!(loaded.settings.interactive_max_duration_sec, None);
        assert!(!loaded.settings.terminal_master_dispatch);
        assert!(loaded.warning.is_none());
    }

    #[test]
    fn corrupt_file_falls_back_with_warning_not_error() {
        let tmp = tempfile::tempdir().unwrap();
        write_raw(tmp.path(), "{ not json");
        let loaded = load(tmp.path());
        assert_eq!(loaded.settings, DesktopSettings::default());
        let warning = loaded.warning.expect("损坏文件必须带警告");
        assert!(warning.contains("无法解析"), "{warning}");
        // 绝不阻塞：上限照常可取
        assert_eq!(
            desktop_max_duration(&loaded.settings),
            Some(Duration::from_secs(DEFAULT_DESKTOP_MAX_DURATION_SEC))
        );
    }

    #[test]
    fn invalid_saved_value_falls_back_with_warning() {
        let tmp = tempfile::tempdir().unwrap();
        // 手写绕过 save 校验的坏值：30 秒上限
        write_raw(tmp.path(), r#"{"desktopMaxDurationSec": 30}"#);
        let loaded = load(tmp.path());
        assert_eq!(loaded.settings, DesktopSettings::default());
        assert!(loaded.warning.unwrap().contains("desktopMaxDurationSec"));
    }

    #[test]
    fn oversized_duration_rejected_on_save() {
        let tmp = tempfile::tempdir().unwrap();
        let err = save(
            tmp.path(),
            &DesktopSettings {
                desktop_max_duration_sec: Some(u64::MAX),
                ..DesktopSettings::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("不得大于"), "{err}");
        let err = save(
            tmp.path(),
            &DesktopSettings {
                interactive_max_duration_sec: Some(10_000_000_000),
                ..DesktopSettings::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("30 天"), "{err}");
    }

    #[test]
    fn sub_minute_rejected_on_save() {
        let tmp = tempfile::tempdir().unwrap();
        let err = save(
            tmp.path(),
            &DesktopSettings {
                desktop_max_duration_sec: Some(30),
                ..DesktopSettings::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("desktopMaxDurationSec"), "{err}");
        assert!(err.contains("60"), "{err}");
    }

    #[test]
    fn null_means_unlimited() {
        let tmp = tempfile::tempdir().unwrap();
        save(
            tmp.path(),
            &DesktopSettings {
                desktop_max_duration_sec: None,
                interactive_max_duration_sec: Some(600),
                terminal_master_dispatch: true,
            },
        )
        .unwrap();
        let loaded = load(tmp.path());
        assert_eq!(desktop_max_duration(&loaded.settings), None);
        assert_eq!(
            interactive_max_duration(&loaded.settings),
            Some(Duration::from_secs(600))
        );
        assert!(loaded.settings.terminal_master_dispatch);
    }

    #[test]
    fn partial_file_keeps_defaults_for_missing_fields() {
        let tmp = tempfile::tempdir().unwrap();
        write_raw(tmp.path(), r#"{"terminalMasterDispatch": true}"#);
        let loaded = load(tmp.path());
        assert!(loaded.settings.terminal_master_dispatch);
        assert_eq!(
            loaded.settings.desktop_max_duration_sec,
            Some(DEFAULT_DESKTOP_MAX_DURATION_SEC)
        );
        assert!(loaded.warning.is_none());
    }

    #[test]
    fn apply_patch_merges_and_keeps_unspecified_fields() {
        let tmp = tempfile::tempdir().unwrap();
        save(
            tmp.path(),
            &DesktopSettings {
                desktop_max_duration_sec: Some(600),
                interactive_max_duration_sec: None,
                terminal_master_dispatch: false,
            },
        )
        .unwrap();
        // 「前端保存时没带上新字段」：patch 只有 interactiveMaxDurationSec
        let next = apply_patch(
            tmp.path(),
            &serde_json::json!({ "interactiveMaxDurationSec": 900 }),
        )
        .unwrap();
        assert_eq!(
            next.desktop_max_duration_sec,
            Some(600),
            "未提及的字段保留原值"
        );
        assert_eq!(next.interactive_max_duration_sec, Some(900));
        assert!(!next.terminal_master_dispatch);
    }

    #[test]
    fn apply_patch_rejects_unknown_keys_and_bad_values() {
        let tmp = tempfile::tempdir().unwrap();
        let err =
            apply_patch(tmp.path(), &serde_json::json!({ "desktopMaxDuration": 60 })).unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT");
        assert!(
            err.message.contains("desktopMaxDuration"),
            "{}",
            err.message
        );

        let err = apply_patch(
            tmp.path(),
            &serde_json::json!({ "desktopMaxDurationSec": 30 }),
        )
        .unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT");
        assert_eq!(
            err.details.as_ref().unwrap()["field"],
            "desktopMaxDurationSec"
        );
        assert!(
            !crate::layout::desktop_settings_file(tmp.path()).exists(),
            "拒绝时不得写文件"
        );
    }

    #[test]
    fn apply_patch_works_without_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let next = apply_patch(
            tmp.path(),
            &serde_json::json!({ "terminalMasterDispatch": true }),
        )
        .unwrap();
        assert!(next.terminal_master_dispatch);
        assert_eq!(
            next.desktop_max_duration_sec,
            Some(DEFAULT_DESKTOP_MAX_DURATION_SEC)
        );
    }
}
