//! omt-exec：执行面（设计 §3.1–§3.3）。agent 存储、MCP 注入、执行器内核；
//! 后续 Task 加入 launcher / shim / 控制与对账。daemon 代码路径不引用本 crate。

pub mod agents;
pub mod codex_master;
pub mod control;
pub mod daemon_link;
pub mod desktop_settings;
pub mod executor;
pub mod follow;
pub mod github;
pub mod grants;
pub mod launch;
pub mod layout;
pub mod local;
pub mod mcp_injection;
pub mod migrate;
pub mod policy;
pub mod pty_client;
pub mod pty_host;
pub mod pty_proto;
pub mod rail;
pub mod shim;
pub mod spec;

pub mod codex_session;
