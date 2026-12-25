//! Identity and enrollment (R12, KTD9): OS-peer-credential-checked
//! handshake issuing short-lived scoped credentials from an in-memory
//! registry.
//!
//! Contract (U5a locked):
//! - Same-uid enforcement at connect: other-uid connections are closed.
//! - Handshake derives {token(32B hex), principalId "<kind>:<pid>",
//!   actorNamespace ("<kind>:<pid>" unless a scoped grant is requested),
//!   homes[], operations[], expiresAt = now + 12h}.
//! - actorNamespace grants: honored ONLY when equal to the server-assigned
//!   base or nested under it ("<base>/<suffix>") — a client can never mint
//!   another principal's namespace.
//! - Administrator capability: boolean, read fresh on every check from the
//!   out-of-band file `<runtime-dir>/admin-grants.json`
//!   {"principalIds":[...]}. Never delegable through the protocol.
//! - Credentials live in memory only — they die with the generation.

use crate::ipc::PeerId;
use crate::problem::entropy;
use omt_storage::clock::{iso_from_ms, MillisClock};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const PROTOCOL_MAJOR: i64 = 1;
pub const PROTOCOL_MINOR: i64 = 0;
/// Credential lifetime.
pub const CREDENTIAL_TTL_MS: i64 = 12 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientKind {
    Dsh,
    Cli,
    Desktop,
    Mcp,
    External,
}

impl ClientKind {
    pub fn parse(raw: &str) -> Option<ClientKind> {
        match raw {
            "dsh" => Some(ClientKind::Dsh),
            "cli" => Some(ClientKind::Cli),
            "desktop" => Some(ClientKind::Desktop),
            "mcp" => Some(ClientKind::Mcp),
            "external" => Some(ClientKind::External),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ClientKind::Dsh => "dsh",
            ClientKind::Cli => "cli",
            ClientKind::Desktop => "desktop",
            ClientKind::Mcp => "mcp",
            ClientKind::External => "external",
        }
    }

    /// Adapter-channel principals (parity `adapter_only`).
    pub fn is_adapter(&self) -> bool {
        matches!(self, ClientKind::Dsh | ClientKind::Desktop)
    }
}

/// One issued connection credential. The token lives ONLY in the registry
/// key; this view carried into dispatch deliberately excludes it so no
/// handler can accidentally log or echo a secret.
#[derive(Debug, Clone)]
pub struct Credential {
    pub principal_id: String,
    pub actor_namespace: String,
    /// The requested delegation survives even when the bounded namespace
    /// grant falls back to the principal. Only the registry sets this bit.
    delegated: bool,
    pub kind: ClientKind,
    pub homes: Vec<String>,
    pub operations: Vec<String>,
    /// Milliseconds-since-epoch expiry (injectable clock domain).
    pub expires_at_ms: i64,
}

impl Credential {
    /// Top-level user surfaces only. An enrolled MCP, DSH adapter or delegated
    /// exec namespace cannot administer a project or approve an issue.
    pub fn local_operator(&self) -> bool {
        matches!(self.kind, ClientKind::Cli | ClientKind::Desktop)
            && !self.delegated
            && self.principal_id == self.actor_namespace
    }

    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_at_ms
    }

    pub fn home_allowed(&self, home_id: &str) -> bool {
        self.homes.iter().any(|h| h == home_id)
    }

    /// Operation-family scope: "*" grants everything; otherwise the exact
    /// method namespace ("node", "run", "events", "ui", "home") must be
    /// enumerated.
    pub fn operation_allowed(&self, method: &str) -> bool {
        if self.operations.iter().any(|op| op == "*") {
            return true;
        }
        let family = method.split('/').next().unwrap_or_default();
        self.operations.iter().any(|op| op == family)
    }
}

/// In-memory credential registry keyed by token. Entries die with the
/// process (generation rotation) or at expiry.
#[derive(Default)]
pub struct Registry {
    inner: std::sync::Mutex<HashMap<String, Credential>>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    pub fn issue(
        &self,
        peer: PeerId,
        kind: ClientKind,
        requested: &Value,
        open_home_ids: &[String],
        clock: &Arc<dyn MillisClock>,
    ) -> Result<(String, Credential), omt_storage::Problem> {
        self.issue_with_session(peer, kind, requested, None, open_home_ids, clock)
    }

    pub(crate) fn issue_with_session(
        &self,
        peer: PeerId,
        kind: ClientKind,
        requested: &Value,
        session_id: Option<&Value>,
        open_home_ids: &[String],
        clock: &Arc<dyn MillisClock>,
    ) -> Result<(String, Credential), omt_storage::Problem> {
        let base = format!("{}:{}", kind.as_str(), peer.pid);
        let requested_actor = requested.get("actorNamespace");
        // A top-level CLI may explicitly request its own base. Any other
        // actor or a session (even malformed) must never elevate on fallback.
        let delegated = session_id.is_some()
            || requested_actor.is_some_and(|actor| actor.as_str() != Some(base.as_str()));

        // A valid session takes precedence over the requested actor. Its
        // suffix and the complete grant have independent 64-byte limits.
        let nested = format!("{base}/");
        let session_namespace = session_id
            .and_then(Value::as_str)
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 64
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            })
            .map(|id| format!("{nested}{id}"));
        let actor_namespace = session_namespace
            .as_deref()
            .or_else(|| requested_actor.and_then(Value::as_str))
            .filter(|ns| ns.len() <= 64 && ns.starts_with(&nested))
            .unwrap_or(&base)
            .to_owned();

        // Home scope: explicit list ∩ currently-open homes; omitted/empty →
        // all open homes (recorded explicitly on the credential).
        let mut homes: Vec<String> = Vec::new();
        let requested_homes: Vec<String> = requested
            .get("homes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|h| h.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if requested_homes.is_empty() {
            homes.extend(open_home_ids.iter().cloned());
        } else {
            let open: HashSet<&String> = open_home_ids.iter().collect();
            for home in requested_homes {
                if open.contains(&home) {
                    homes.push(home);
                }
            }
        }

        // Operation scope: default wildcard within parity limits.
        let operations: Vec<String> = requested
            .get("operations")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|op| op.as_str().map(str::to_string))
                    .collect()
            })
            .filter(|list: &Vec<String>| !list.is_empty())
            .unwrap_or_else(|| vec!["*".to_string()]);

        let token = entropy::token_hex();
        let credential = Credential {
            principal_id: base,
            actor_namespace,
            delegated,
            kind,
            homes,
            operations,
            expires_at_ms: clock.now_ms() + CREDENTIAL_TTL_MS,
        };
        self.inner
            .lock()
            .expect("registry")
            .insert(token.clone(), credential.clone());
        Ok((token, credential))
    }

    /// Validate a presented token: known AND unexpired. Expired entries are
    /// evicted lazily. Error carries UNAUTHORIZED with details.reason.
    pub fn validate(
        &self,
        token: &str,
        clock: &Arc<dyn MillisClock>,
    ) -> Result<Credential, omt_storage::Problem> {
        let mut map = self.inner.lock().expect("registry");
        let now_ms = clock.now_ms();
        // Lazy sweep of everything already expired.
        map.retain(|_, credential| !credential.expired(now_ms));
        match map.get(token) {
            Some(credential) => Ok(credential.clone()),
            None => {
                // Distinguish missing vs expired for actionable details
                // without keeping any state after eviction.
                Err(unauthorized("unknown-credential"))
            }
        }
    }

    /// U5b's janitor wiring calls this on an interval; kept public now.
    #[allow(dead_code)]
    pub fn revoke_expired(&self, clock: &Arc<dyn MillisClock>) {
        let now_ms = clock.now_ms();
        self.inner
            .lock()
            .expect("registry")
            .retain(|_, c| !c.expired(now_ms));
    }
}

pub fn unauthorized(reason: &str) -> omt_storage::Problem {
    omt_storage::Problem::with_details(
        crate::problem::UNAUTHORIZED,
        format!("credential rejected: {reason}"),
        |d| {
            d.insert("reason".into(), reason.into());
        },
    )
}

pub fn forbidden(reason: &str, extra: Value) -> omt_storage::Problem {
    omt_storage::Problem::with_details(
        crate::problem::FORBIDDEN,
        format!("principal not authorized for this action: {reason}"),
        |d| {
            d.insert("reason".into(), reason.into());
            if let Value::Object(map) = extra {
                for (key, value) in map {
                    d.insert(key, value);
                }
            }
        },
    )
}

/// Extract the presented token from params.credential.token.
pub fn presented_token(params: &Value) -> Result<String, omt_storage::Problem> {
    let token = params
        .get("credential")
        .and_then(|credential| credential.get("token"))
        .and_then(|token| token.as_str());
    match token {
        Some(token) if !token.is_empty() => Ok(token.to_string()),
        _ => Err(unauthorized("missing-credential")),
    }
}

// ── same-uid gate ───────────────────────────────────────────────────────

/// Current process effective uid (unix).
#[cfg(unix)]
fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

/// Enforce same-user connections. Returns Err(problem) when the peer runs
/// as another uid — the connection must be closed before any protocol
/// exchange. Always Ok on windows (ACL-based isolation documented instead).
pub fn enforce_same_user(peer: PeerId) -> Result<(), omt_storage::Problem> {
    #[cfg(unix)]
    {
        if let Some(uid) = peer.uid {
            if uid != effective_uid() {
                return Err(forbidden("cross-uid-connection", json!({ "peerUid": uid })));
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let _ = peer;
        Ok(())
    }
}

// ── administrator grants (out-of-band file) ─────────────────────────────

/// Read `<runtime-dir>/admin-grants.json` FRESH each time (small file;
/// out-of-band edits take effect without restart). Unreadable/corrupt →
/// empty set (fail closed).
pub fn admin_principals(runtime_dir: &std::path::Path) -> HashSet<String> {
    let path: PathBuf = runtime_dir.join(crate::paths::ADMIN_GRANTS_FILE);
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return HashSet::new(),
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(value) => value
            .get("principalIds")
            .and_then(|ids| ids.as_array())
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| id.as_str().map(str::to_string))
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default(),
        Err(_) => HashSet::new(),
    }
}

pub fn is_administrator(runtime_dir: &std::path::Path, credential: &Credential) -> bool {
    admin_principals(runtime_dir).contains(&credential.principal_id)
}

/// Human-readable ISO expiry for the wire.
pub fn expires_iso(expires_at_ms: i64) -> String {
    iso_from_ms(expires_at_ms)
}

/// Duration used nowhere yet but kept beside TTL for U5b config wiring.
#[allow(dead_code)]
pub fn ttl() -> Duration {
    Duration::from_millis(CREDENTIAL_TTL_MS.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use omt_storage::clock::FixedClock;
    use std::sync::Arc;

    fn clock() -> Arc<dyn MillisClock> {
        Arc::new(FixedClock::at_ms(0))
    }

    /// F-U3-2: this is the daemon-side half of the mcp.rs `enroll_identity`
    /// fix — a nested actor namespace under the server-assigned base is
    /// accepted verbatim, so `omt --actor exec:<id> mcp` (which sends
    /// `mcp:<pid>/exec:<id>`) actually gets that identity, not a silent
    /// downgrade.
    #[test]
    fn issue_accepts_nested_actor_namespace_under_base() {
        let registry = Registry::new();
        let peer = PeerId {
            pid: 4242,
            uid: None,
        };
        let requested = json!({ "actorNamespace": "mcp:4242/exec:e1" });
        let (_, credential) = registry
            .issue(peer, ClientKind::Mcp, &requested, &[], &clock())
            .unwrap();
        assert_eq!(credential.actor_namespace, "mcp:4242/exec:e1");
        assert_eq!(credential.principal_id, "mcp:4242");
    }

    #[test]
    fn fallback_cannot_share_operator_authority_with_a_sibling_token() {
        let registry = Registry::new();
        let peer = PeerId {
            pid: 4242,
            uid: None,
        };
        let clock = clock();
        let (operator, _) = registry
            .issue(peer, ClientKind::Cli, &Value::Null, &[], &clock)
            .unwrap();
        let (session, _) = registry
            .issue_with_session(
                peer,
                ClientKind::Cli,
                &Value::Null,
                Some(&json!("s".repeat(64))),
                &[],
                &clock,
            )
            .unwrap();
        let operator = registry.validate(&operator, &clock).unwrap();
        let session = registry.validate(&session, &clock).unwrap();
        assert_eq!(session.actor_namespace, operator.actor_namespace);
        assert!(operator.local_operator());
        assert!(!session.local_operator());
    }

    /// A foreign top-level namespace (not equal to base, not nested under
    /// it) is silently downgraded to base — the daemon never errors, it
    /// just doesn't grant what was asked. Callers must nest, not replace.
    #[test]
    fn issue_downgrades_foreign_actor_namespace_to_base() {
        let registry = Registry::new();
        let peer = PeerId {
            pid: 4242,
            uid: None,
        };
        let requested = json!({ "actorNamespace": "exec:e1" });
        let (_, credential) = registry
            .issue(peer, ClientKind::Mcp, &requested, &[], &clock())
            .unwrap();
        assert_eq!(credential.actor_namespace, "mcp:4242");
    }
}
