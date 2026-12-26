pub mod candidate;
pub(crate) mod managed;
pub mod operator;
pub mod remote;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

// Only the single-command CLI installs this callback. A desktop process or
// a separately exec'd shim never shares the CLI's cancellation state.
static CLI_CANCELED: AtomicBool = AtomicBool::new(false);

pub fn cancel_cli() {
    CLI_CANCELED.store(true, Ordering::SeqCst);
}

fn cli_canceled() -> bool {
    CLI_CANCELED.load(Ordering::SeqCst)
}

// Both gh and Git can block with their stdout pipe still open. Keep the
// original deadline while letting each owner abort and reap its own group.
fn wait_output<T>(rx: Receiver<T>, deadline: Instant) -> Option<T> {
    while !cli_canceled() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(25))) {
            Ok(value) => return Some(value),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
