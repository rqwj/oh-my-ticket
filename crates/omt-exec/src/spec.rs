//! launch spec（P-4）：launcher 写、shim 读。只放重算启动参数所需的输入，
//! 不放 env 值（secrets 纪律）；shim 用 resolve_launch + compose_launch_args
//! 重新计算 argv 与 env。文件位置：`<agentDir>/<execId>.spec.json`（0600）。
//!
//! KTD4：v2 增加 `mode`（interactive 携带初始 cols/rows，shim 用 PTY 启动）
//! 与 `role`（master / takeover / worker）。v2 shim 读 v1 spec 会因版本不
//! 匹配精确失败；v1 shim 读 v2 同理拒绝（升级窗口内已在运行的旧 shim 不受
//! 影响——它们的 spec 已在启动时读完）。

use std::path::{Path, PathBuf};

use crate::agents::ExecRole;

pub const SPEC_SCHEMA_VERSION: u32 = 2;

/// KTD4：承载形态。headless=现有管道执行；interactive=PTY（初始尺寸由
/// 派发方给出——桌面端按当前面板大小，重连 resize 之后经 UDS 帧下发）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LaunchMode {
    #[default]
    Headless,
    /// Dedicated one-shot dispatch. Requires a proof over the launch pipe.
    GitHub,
    Interactive {
        cols: u16,
        rows: u16,
    },
}

impl LaunchMode {
    /// ExecRecord 的记录形态（不带尺寸）。
    pub fn exec_mode(self) -> crate::agents::ExecMode {
        match self {
            LaunchMode::Headless | LaunchMode::GitHub => crate::agents::ExecMode::Headless,
            LaunchMode::Interactive { .. } => crate::agents::ExecMode::Interactive,
        }
    }

    pub fn is_interactive(self) -> bool {
        matches!(self, LaunchMode::Interactive { .. })
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchSpec {
    pub schema_version: u32,
    pub home_id: String,
    /// `.omt` 目录（cwd = 其父目录，见 executor::workspace_root_of）
    pub home_path: PathBuf,
    pub agent_id: String,
    pub exec_id: String,
    pub harness: String,
    pub node_id: Option<String>,
    pub run_id: Option<String>,
    pub unattended: bool,
    pub model: Option<String>,
    pub resume_session: Option<String>,
    /// 渲染后的派发 prompt（模板 + run_id，非敏感）；interactive / Workspace
    /// 目标为空串（无 run 可认领，shim 不落 prompt 文件）
    pub prompt: String,
    /// KTD5：`None` = 不限时（交互式终端默认；watchdog 不启动）
    pub max_duration_secs: Option<u64>,
    /// MCP 桥二进制（omt）
    pub omt_path: PathBuf,
    /// KTD4：承载形态（v2）。serde default 让手写测试夹具可省略。
    #[serde(default)]
    pub mode: LaunchMode,
    /// KTD4：角色（v2）。
    #[serde(default)]
    pub role: ExecRole,
}

impl LaunchSpec {
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        omt_harness::atomic_json::write_atomic(path, &text)
    }

    /// F-TERM-33：对账与强制删除用的宽松读取——只要 `schemaVersion ∈ 1..=2`
    /// 且能取出 `homePath` 即可（升级前启动的 v1 exec 在升级后异常结束时，
    /// 租约释放不能因为 spec 版本被拒而永久卡住）。shim 的启动路径仍走
    /// 严格的 [`LaunchSpec::read`]。
    pub fn read_home_path_lenient(path: &Path) -> Result<PathBuf, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read spec {}: {e}", path.display()))?;
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("parse spec: {e}"))?;
        let version = value["schemaVersion"].as_u64().unwrap_or(0);
        if version == 0 || version > u64::from(SPEC_SCHEMA_VERSION) {
            return Err(format!(
                "spec schemaVersion {version} 不受支持（期望 1..={SPEC_SCHEMA_VERSION}）"
            ));
        }
        let home = value["homePath"].as_str().ok_or("spec 缺少 homePath")?;
        Ok(PathBuf::from(home))
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read spec {}: {e}", path.display()))?;
        let spec: Self = serde_json::from_str(&text).map_err(|e| format!("parse spec: {e}"))?;
        if spec.schema_version != SPEC_SCHEMA_VERSION {
            return Err(format!(
                "spec schemaVersion {} 不受支持（期望 {SPEC_SCHEMA_VERSION}）",
                spec.schema_version
            ));
        }
        Ok(spec)
    }
}

#[cfg(test)]
pub(crate) fn sample(home_path: &Path, omt_path: &Path) -> LaunchSpec {
    LaunchSpec {
        schema_version: SPEC_SCHEMA_VERSION,
        home_id: "h_test".into(),
        home_path: home_path.to_path_buf(),
        agent_id: "agent-exec-s".into(),
        exec_id: "exec-s".into(),
        harness: "pi".into(),
        node_id: None,
        run_id: None,
        unattended: true,
        model: None,
        resume_session: None,
        prompt: "do it".into(),
        max_duration_secs: Some(60),
        omt_path: omt_path.to_path_buf(),
        mode: LaunchMode::Headless,
        role: ExecRole::Worker,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_no_env_field() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("exec-s.spec.json");
        let spec = sample(&tmp.path().join(".omt"), Path::new("/bin/omt"));
        spec.write(&path).unwrap();
        assert_eq!(LaunchSpec::read(&path).unwrap(), spec);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("\"env"), "spec 不得含 env：{raw}");
    }

    /// F-TERM-33/80：宽松读取接受 v1/v2（对账 / 强制删除的租约释放不能因
    /// spec 版本被拒而漏掉），拒绝 v3 与缺 homePath 的形态——改回严格读取
    /// （只认 v2）时本测试失败。
    #[test]
    fn lenient_home_path_read_accepts_v1_and_v2() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("lenient.json");
        let spec = sample(tmp.path(), Path::new("/bin/omt"));
        spec.write(&path).unwrap();
        // v2（当前）——sample 的 home_path 就是下面传入的路径
        assert_eq!(
            LaunchSpec::read_home_path_lenient(&path).unwrap(),
            tmp.path()
        );
        // v1（升级窗口内在运行的旧 exec）
        std::fs::write(
            &path,
            serde_json::json!({
                "schemaVersion": 1,
                "homeId": "h_test", "homePath": "/old/ws/.omt",
                "agentId": "a", "execId": "e", "harness": "pi",
                "unattended": true, "prompt": "", "maxDurationSecs": 60,
                "omtPath": "/bin/omt",
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            LaunchSpec::read_home_path_lenient(&path).unwrap(),
            PathBuf::from("/old/ws/.omt")
        );
        // v3 / 缺 homePath 拒绝
        std::fs::write(&path, r#"{"schemaVersion": 3, "homePath": "/x"}"#).unwrap();
        assert!(LaunchSpec::read_home_path_lenient(&path).is_err());
        std::fs::write(&path, r#"{"schemaVersion": 1}"#).unwrap();
        assert!(LaunchSpec::read_home_path_lenient(&path).is_err());
    }

    #[test]
    fn rejects_unknown_schema_version() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.json");
        let mut spec = sample(tmp.path(), Path::new("/bin/omt"));
        spec.schema_version = 99;
        spec.write(&path).unwrap();
        assert!(LaunchSpec::read(&path)
            .unwrap_err()
            .contains("schemaVersion"));
    }

    /// KTD4：v2 的 interactive 形态（内部标签 kind + 尺寸）往返；v1 spec
    /// （无 mode/role 字段）被版本检查拒绝——新旧 shim 各自精确失败。
    #[test]
    fn interactive_mode_roundtrip_and_v1_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.json");
        let mut spec = sample(tmp.path(), Path::new("/bin/omt"));
        spec.mode = LaunchMode::Interactive {
            cols: 120,
            rows: 36,
        };
        spec.role = ExecRole::Master;
        spec.prompt = String::new();
        spec.write(&path).unwrap();
        let back = LaunchSpec::read(&path).unwrap();
        assert_eq!(
            back.mode,
            LaunchMode::Interactive {
                cols: 120,
                rows: 36
            }
        );
        assert_eq!(back.role, ExecRole::Master);
        assert!(back.mode.is_interactive());
        assert_eq!(back.mode.exec_mode(), crate::agents::ExecMode::Interactive);

        // 手写 v1 形态（schemaVersion 1、无新字段）：read 必须点名版本不匹配
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&serde_json::json!({
                "schemaVersion": 1,
                "homeId": "h_test", "homePath": tmp.path(), "agentId": "a", "execId": "e",
                "harness": "pi", "unattended": true, "prompt": "", "maxDurationSecs": 60,
                "omtPath": "/bin/omt",
            }))
            .unwrap(),
        )
        .unwrap();
        let err = LaunchSpec::read(&path).unwrap_err();
        assert!(
            err.contains("schemaVersion 1") && err.contains("2"),
            "{err}"
        );
    }
}
