//! Per-user runtime directory resolution — the single shared implementation
//! every local surface resolves through (CF7). The contract is authored in
//! `docs/runtime/config.md`; before this module existed, the desktop app
//! carried a drifting copy (blank `OMT_RUNTIME_DIR` treated as set, missing
//! `HOME` falling back to `/tmp` instead of `.`), so `<rt>`-keyed artifacts
//! (daemon socket, `exec/desktop.json`, `pty/*.sock`) could resolve to
//! different directories in one session. `omt-runtime::paths` and the
//! desktop `daemon::runtime_dir` both delegate here.

use std::path::PathBuf;

/// Resolve the per-user runtime dir. Precedence:
/// `--runtime-dir` argument > `OMT_RUNTIME_DIR` env > `~/.omt/run`.
///
/// A blank/whitespace-only `OMT_RUNTIME_DIR` counts as unset (a stray
/// `OMT_RUNTIME_DIR=" "` must not redirect everything into a `" "` dir);
/// a missing `HOME` falls back to `.` (cwd) — both pinned by
/// docs/runtime/config.md.
pub fn resolve(explicit: Option<&str>) -> PathBuf {
    if let Some(dir) = explicit {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = std::env::var("OMT_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".omt").join("run")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// env 是进程全局的：解析用例全部串行，并恢复原值。
    static ENV: Mutex<()> = Mutex::new(());

    fn with_env(runtime: Option<&str>, home: Option<&str>, f: impl FnOnce()) {
        let _guard = ENV.lock().unwrap();
        let saved_rt = std::env::var("OMT_RUNTIME_DIR").ok();
        let saved_home = std::env::var("HOME").ok();
        match runtime {
            Some(v) => std::env::set_var("OMT_RUNTIME_DIR", v),
            None => std::env::remove_var("OMT_RUNTIME_DIR"),
        }
        match home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        f();
        match saved_rt {
            Some(v) => std::env::set_var("OMT_RUNTIME_DIR", v),
            None => std::env::remove_var("OMT_RUNTIME_DIR"),
        }
        match saved_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }

    #[test]
    fn explicit_argument_wins_over_env() {
        with_env(Some("/env/rt"), Some("/users/x"), || {
            assert_eq!(resolve(Some("/explicit/rt")), PathBuf::from("/explicit/rt"));
        });
    }

    #[test]
    fn blank_runtime_env_counts_as_unset() {
        with_env(Some("   "), Some("/users/x"), || {
            assert_eq!(resolve(None), PathBuf::from("/users/x/.omt/run"));
        });
        with_env(Some(""), Some("/users/x"), || {
            assert_eq!(resolve(None), PathBuf::from("/users/x/.omt/run"));
        });
    }

    #[test]
    fn missing_home_falls_back_to_cwd() {
        with_env(None, None, || {
            assert_eq!(resolve(None), PathBuf::from("./.omt/run"));
        });
    }
}
