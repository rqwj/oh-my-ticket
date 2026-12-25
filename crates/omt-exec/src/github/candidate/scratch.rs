//! The shim owns a private, single-use directory under its registered agent.
//! The marker stays outside the payload so even an interrupted recursive
//! removal can be retried. A process may never supply a path to the sweeper.
use super::PRIVATE;
use crate::{agents, control, layout};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) struct Scratch {
    pub(super) root: PathBuf,
    marker: PathBuf,
    lease: File,
}

fn agent_dir(rt: &Path, home: &str, agent: &str, exec: &str) -> Option<PathBuf> {
    let id = exec.strip_prefix("exec-gh-")?;
    if id.len() != 24
        || !omt_domain::github::dispatch::hex(id)
        || agent != layout::new_agent_id(exec)
    {
        return None;
    }
    let dir = layout::agent_dir(&rt.canonicalize().ok()?, home, agent).ok()?;
    // Never follow a replaced home/agent directory into another execution.
    (dir.canonicalize().ok()? == dir).then_some(dir)
}

fn marker(dir: &Path, exec: &str, pid: u32) -> PathBuf {
    dir.join(format!("{exec}-{pid}.lock"))
}

impl Scratch {
    pub(super) fn create(
        rt: &Path,
        home: &str,
        agent: &str,
        exec: &str,
        repo: &Path,
    ) -> Result<Self, String> {
        let dir = agent_dir(rt, home, agent, exec).ok_or(PRIVATE)?;
        if dir.starts_with(repo) {
            return Err(PRIVATE.into());
        }
        Self::new(&dir, exec).map_err(|_| PRIVATE.into())
    }

    pub(super) fn new(dir: &Path, exec: &str) -> io::Result<Self> {
        let root = dir.join(layout::GITHUB_WORK);
        let marker = marker(dir, exec, std::process::id());
        // Establish the lease before creating any payload. A kill between
        // these operations can leave only an empty file in the agent dir.
        if root.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&marker)?;
        let lease = lock_marker(&marker)?;
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        Ok(Self {
            root,
            marker,
            lease,
        })
    }

    /// The child inherits only a read-only handle to an empty file. This
    /// closes the gap between fork and recording the child's kernel identity.
    pub(super) fn protect(&self, command: &mut Command) -> Result<(), String> {
        let file = self.lease.try_clone().map_err(|_| PRIVATE)?;
        // SAFETY: this only changes the child's descriptor flags, using the
        // async-signal-safe fcntl. The closure owns the file through spawn.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
}

fn lock_marker(path: &Path) -> io::Result<File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !meta.is_file()
        || meta.len() != 0
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.try_lock()?;
    Ok(file)
}

fn remove(root: &Path, marker: &Path) {
    if fs::remove_dir_all(root).is_ok() {
        let _ = fs::remove_file(marker);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        remove(&self.root, &self.marker);
    }
}

fn child_gone(exec: &agents::ExecRecord) -> bool {
    let Some(pid) = exec.pid else {
        return exec.process_start_id.is_none();
    };
    let Ok(group) = i32::try_from(pid) else {
        return false;
    };
    if group <= 1 || control::identity_alive(Some(pid), exec.process_start_id.as_deref()) {
        return false;
    }
    // No usable start ID is not proof of death. Even if the leader is
    // gone, its validator or worker descendants can still own the group.
    // SAFETY: signal zero probes existence only. Any uncertainty defers GC.
    unsafe {
        libc::kill(group, 0) == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            && libc::kill(-group, 0) == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
}

pub(crate) fn reconcile(rt: &Path, home: &str, agent: &str, exec: &agents::ExecRecord) {
    let Some(dir) = agent_dir(rt, home, agent, &exec.exec_id) else {
        return;
    };
    let root = dir.join(layout::GITHUB_WORK);
    let Ok(meta) = root.symlink_metadata() else {
        return;
    };
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return;
    }
    let Some(pid) = exec.shim_pid else { return };
    if pid <= 1
        || i32::try_from(pid).is_err()
        || exec.shim_start_id.is_none()
        || control::shim_maybe_alive(exec)
    {
        return;
    }
    let marker = marker(&dir, &exec.exec_id, pid);
    let Ok(_lease) = lock_marker(&marker) else {
        return;
    };
    // The shim may have replaced the worker PID with the validator's PID
    // after the startup scan. Read again once the owner is known to be gone.
    let Ok(Some(current)) = agents::get_agent(rt, home, agent) else {
        return;
    };
    if current.id == agent
        && current.execs.iter().any(|e| {
            e.exec_id == exec.exec_id
                && e.shim_pid == Some(pid)
                && e.shim_start_id == exec.shim_start_id
                && child_gone(e)
        })
    {
        remove(&root, &marker);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unregistered_child_keeps_the_lease_across_exec() {
        let dir = tempfile::tempdir().unwrap();
        let mut scratch = Scratch::new(dir.path(), "worker").unwrap();
        let mut command = Command::new("/bin/sleep");
        scratch.protect(&mut command).unwrap();
        let mut child = command.arg("10").spawn().unwrap();
        drop(command);
        // Simulate loss of the shim's descriptor just before PID persistence.
        scratch.lease = File::open(&scratch.marker).unwrap();
        let blocked = scratch.lease.try_lock().is_err();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(blocked);
        scratch.lease.try_lock().unwrap();
    }
}
