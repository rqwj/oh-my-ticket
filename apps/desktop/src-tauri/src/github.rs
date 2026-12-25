//! Native front doors share one local operator. They accept only a selected,
//! already-open home and never forward arbitrary GitHub RPCs or renderer PIDs.
use crate::daemon;
use omt_exec::{github::operator, local};
use serde_json::Value;
use std::path::Path;

pub struct Request(Value);
impl Request {
    pub fn for_home(homes: &Value, params: Value) -> Result<Self, String> {
        let Some(id) = params["homeId"].as_str() else {
            return Err("请选择工单工作区".into());
        };
        if params.get("home").is_some()
            || !homes
                .as_array()
                .is_some_and(|v| v.iter().any(|h| h["homeId"] == id))
        {
            return Err("工单工作区不在当前桌面会话中".into());
        }
        if params.to_string().len() > 1024 * 1024 {
            return Err("GitHub 请求过大".into());
        }
        operator::validate_request(&params).map_err(|e| e.message)?;
        Ok(Self(params))
    }

    // NSH can reserve a separate bounded queue for local controls.
    pub fn local(&self) -> bool {
        matches!(
            self.0["action"].as_str(),
            Some("state" | "status" | "stop" | "discard" | "disable" | "unlink" | "localize")
        )
    }

    pub fn execute(self, rt: &Path) -> Result<Value, String> {
        static REMOTE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _read = if self.local() {
            None
        } else {
            Some(REMOTE.try_lock().map_err(|_| "GitHub 读取中，请稍后重试")?)
        };
        let context = local::Ctx {
            runtime_dir: rt.to_owned(),
            omt_bin: daemon::omt_sidecar_path()?,
            daemon_bin: daemon::sidecar_path("omt-daemon").ok(),
        };
        operator::call(&context, self.0).map_err(|p| format!("{} ({})", p.message, p.code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn github_desktop_cannot_forward_raw_rpc_select_a_path_or_supply_process_identity() {
        let homes = json!([{"homeId":"h_open"}]);
        let req = |args| Request::for_home(&homes, args);
        for v in [
            json!({"homeId":"h_other","action":"state"}),
            json!({"homeId":"h_open","home":"/tmp/home","action":"state"}),
            json!({"homeId":"h_open","action":"github/confirm"}),
            json!({"homeId":"h_open","action":"disable","repository":"acme/app","confirm":true}),
            json!({"homeId":"h_open","action":"localize","nodeId":"TICKET-0001","confirm":true}),
            json!({"homeId":"h_open","action":"verify","proof":"abc"}),
            json!({"homeId":"h_open","action":"stop","confirm":true,"previewId":"0".repeat(24),"pid":1}),
            json!({"homeId":"h_open","action":"run","previewId":"0".repeat(24)}),
        ] {
            assert!(req(v).is_err());
        }
        assert!(req(
            json!({"homeId":"h_open","action":"stop","confirm":true,"previewId":"0".repeat(24)})
        )
        .unwrap()
        .local());
        assert!(
            !req(json!({"homeId":"h_open","action":"inbox","repository":"acme/app"}))
                .unwrap()
                .local()
        );
    }
}
