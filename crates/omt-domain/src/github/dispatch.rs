//! Immutable L1 scope and evidence shared by the home actor and the launcher.
//! All providers, tools and delivery levels except the fixed Pi proposal
//! flow are deliberately absent from the wire contract.
use super::IssueSource;
use serde::{Deserialize, Serialize};

pub fn digest(value: &str) -> bool {
    value.len() == 64 && hex(value)
}

pub fn valid_attempt_id(value: &str) -> bool {
    value.len() == 24 && hex(value)
}

fn hex(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub fn validate_base(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && hex(value)
}

/// Proposal targets and the check script use a restricted literal syntax.
pub fn ordinary_path(path: &str) -> bool {
    path.len() <= 240
        && !omt_sanitize::has_github_credential(path)
        && path.split('/').all(|component| {
            !component.starts_with('-')
                && component
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
        && validator_path(path)
}

/// The validator reads pinned Git entries by their literal names, including
/// spaces and Unicode. Keep private paths out of both the tree and proposals.
pub fn validator_path(path: &str) -> bool {
    let path = path.to_lowercase();
    if path.split('/').any(|component| {
        component.is_empty()
            || component.starts_with('.')
            || component.starts_with("credentials.")
            || component.starts_with("secrets.")
            || matches!(
                component,
                "node_modules"
                    | "target"
                    | "id_rsa"
                    | "id_dsa"
                    | "id_ed25519"
                    | "id_ed25519_sk"
                    | "id_ecdsa"
                    | "id_ecdsa_sk"
                    | "id_xmss"
                    | "token.txt"
                    | "token.json"
                    | "tokens.json"
                    | "auth.yaml"
                    | "auth.toml"
                    | "credentials"
                    | "credentials.json"
                    | "auth.json"
                    | "secrets"
                    | "secrets.json"
                    | "kubeconfig"
            )
    }) {
        return false;
    }
    ![
        ".key",
        ".p12",
        ".pfx",
        ".pem",
        ".p8",
        ".jks",
        ".env",
        ".crt",
        ".keystore",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TicketSpec {
    pub goal: String,
    pub paths: Vec<String>,
    pub check: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub max_duration_sec: u64,
}
impl TicketSpec {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.goal.trim().is_empty()
            || self.goal.len() > 4096
            || self
                .goal
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err("请填写本地任务目标（最多 4096 字节）");
        }
        if !(60..=3600).contains(&self.max_duration_sec) {
            return Err("执行时限须在 60 至 3600 秒之间");
        }
        if self
            .model
            .as_deref()
            .is_some_and(|m| !omt_sanitize::valid_model_id(m))
        {
            return Err("无效的 Pi 模型 ID");
        }
        if omt_sanitize::sanitize_text(&self.goal) != self.goal
            || self
                .model
                .as_deref()
                .is_some_and(|m| omt_sanitize::sanitize_text(m) != m)
        {
            return Err("请从派工范围移除敏感值");
        }
        if !ordinary_path(&self.check) || !self.check.ends_with(".sh") {
            return Err("验收脚本须为基线里的 .sh 相对路径");
        }
        let mut seen = std::collections::BTreeSet::from([self.check.to_ascii_lowercase()]);
        if self.paths.is_empty()
            || self.paths.len() > 12
            || self
                .paths
                .iter()
                .any(|p| !ordinary_path(p) || !seen.insert(p.to_ascii_lowercase()))
        {
            return Err("请选 1 至 12 个不同的普通文件，不能包含验收脚本或隐藏目录");
        }
        Ok(())
    }
}

#[derive(Copy, Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Entry {
    Inbox,
    Ticket,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preview {
    pub home_id: String,
    pub preview_id: String,
    pub entry: Entry,
    pub project_revision: String,
    pub source: IssueSource,
    pub spec: TicketSpec,
    pub base: String,
    pub policy_hash: String,
    pub parent_id: String,
    pub target_id: String,
    pub revision: i64,
    pub target_hash: String,
    pub expires_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_attempt_id: Option<String>,
}

impl Preview {
    pub fn source_matches(&self, current: &IssueSource) -> bool {
        let labeled = self.entry == Entry::Inbox;
        current.open
            && (!labeled || current.ready)
            && self.source.number == current.number
            && self.source.same_revision(current, labeled)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Inbox {
    pub home_id: String,
    pub repository_id: String,
    pub sources: Vec<IssueSource>,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Queued,
    Running,
    Reported,
    Stopping,
    Unknown,
    Stopped,
    Failed,
    VerificationFailed,
    Verified,
}
impl Phase {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Failed | Self::VerificationFailed | Self::Verified
        )
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Evidence {
    pub attempt_id: String,
    pub base: String,
    pub candidate_hash: String,
    pub check: String,
    pub exit_code: i32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attempt {
    pub home_id: String,
    pub attempt_id: String,
    pub preview: Preview,
    pub node_id: String,
    pub run_id: String,
    pub exec_id: String,
    pub agent_id: String,
    pub approved_by: String,
    pub state: Phase,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
}

impl Attempt {
    pub fn accepts(&self, evidence: &Evidence) -> bool {
        self.state == Phase::Reported
            && evidence.attempt_id == self.attempt_id
            && self.candidate_hash.as_ref() == Some(&evidence.candidate_hash)
            && evidence.base == self.preview.base
            && evidence.check == self.preview.spec.check
    }
    pub fn deadline_ms(&self) -> i64 {
        self.created_at_ms
            .saturating_add((self.preview.spec.max_duration_sec as i64).saturating_mul(1000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_keys_and_common_credential_filenames_are_outside_a_proposal() {
        for p in [
            "src/id_ECDSA",
            "s/credentials.ini",
            "s/secrets.toml",
            "DEPLOY.p8",
            "backup/token.txt",
            "ci/.ssh/keys",
            "auth.json",
            "cert.jks",
            "abc/.env.local",
        ] {
            assert!(!ordinary_path(p), "{p}");
        }
        for p in [
            "src/auth.ts",
            "src/token.rs",
            "config.example.toml",
            "tests/auth.sh",
        ] {
            assert!(ordinary_path(p), "{p}");
        }
    }
}
