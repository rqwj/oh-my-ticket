//! Read raw Git blobs, not checkout/filter output. Even a status/diff-files
//! probe can run a repository's clean filters against local changes.
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path};
use std::process::Stdio;
use std::time::{Duration, Instant};

use omt_domain::github::dispatch::{validate_base, validator_path, TicketSpec};

use super::{sandbox_available, system_git, Scratch};
use crate::github::{cli_canceled, wait_output};

const MAX_META: usize = 4 * 1024 * 1024;
const MAX_TREE: usize = 64 * 1024 * 1024;
const MAX_SOURCE: usize = 256 * 1024;
const DIRTY: &str = "请使用基线一致、无本地改动的 Git 工作区";
const UNSUPPORTED: &str = "基线包含不支持的文件、路径或超出大小限制";
const GIT_ERROR: &str = "无法安全读取 Git 基线或生成候选补丁";

pub(super) struct File {
    pub bytes: Vec<u8>,
    pub executable: bool,
}

pub(super) struct Snapshot {
    pub base: String,
    pub files: BTreeMap<String, File>,
}

fn git(
    root: &Path,
    args: &[&str],
    input: Vec<u8>,
    limit: usize,
    exit: i32,
    scratch: Option<&Scratch>,
) -> Result<Vec<u8>, String> {
    if cli_canceled() {
        return Err(GIT_ERROR.into());
    }
    let mut command = system_git();
    if let Some(scratch) = scratch {
        scratch.protect(&mut command)?;
    }
    let mut child = command
        .current_dir(root)
        .env("GIT_CEILING_DIRECTORIES", root.parent().ok_or(GIT_ERROR)?)
        .args([
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.excludesFile=/dev/null",
            "-c",
            "core.attributesFile=/dev/null",
        ])
        .args(args)
        .process_group(0)
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| GIT_ERROR)?;
    let collect = || {
        let start = Instant::now();
        let timeout = Duration::from_secs(15);
        if let Some(mut stdin) = child.stdin.take() {
            // cat-file reads a bounded list of object IDs. Missing output or
            // any mismatched header is rejected by the caller.
            std::thread::Builder::new()
                .spawn(move || {
                    let _ = stdin.write_all(&input);
                })
                .map_err(|_| GIT_ERROR)?;
        }
        let stdout = child.stdout.take().ok_or(GIT_ERROR)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let mut bytes = Vec::new();
                let read = stdout.take(limit as u64 + 1).read_to_end(&mut bytes);
                let _ = tx.send(read.map(|_| bytes));
            })
            .map_err(|_| GIT_ERROR)?;
        let bytes = wait_output(rx, start + timeout)
            .ok_or(GIT_ERROR)?
            .map_err(|_| GIT_ERROR)?;
        if bytes.len() > limit {
            return Err(UNSUPPORTED);
        }
        loop {
            if cli_canceled() {
                return Err(GIT_ERROR);
            }
            if let Some(status) = child.try_wait().map_err(|_| GIT_ERROR)? {
                return Ok((status.code(), bytes));
            }
            if start.elapsed() >= timeout {
                return Err(GIT_ERROR);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let (status, bytes) = collect().inspect_err(|_| {
        // An error before reaping the leader still owns this process group.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
    })?;
    if status != Some(exit) {
        return Err(GIT_ERROR.into());
    }
    Ok(bytes)
}

pub(super) fn patch(dir: &Path, scratch: &Scratch) -> Result<Vec<u8>, String> {
    git(
        dir,
        &[
            "diff",
            "--no-index",
            "--no-prefix",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--",
            "a",
            "b",
        ],
        vec![],
        MAX_META,
        1,
        Some(scratch),
    )
}

fn read(root: &Path, args: &[&str]) -> Result<String, String> {
    String::from_utf8(git(root, args, vec![], MAX_META, 0, None)?).map_err(|_| UNSUPPORTED.into())
}

fn head(repo: &Path) -> Result<String, String> {
    let output = read(repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let base = output.trim_end();
    if !validate_base(base) {
        return Err(GIT_ERROR.into());
    }
    Ok(base.into())
}

fn clean(path: &Path, expected: &[u8], executable: bool) -> Result<(), String> {
    // Protect every ancestor as well as the leaf against symlink swaps.
    #[cfg(target_os = "macos")]
    let nofollow = libc::O_NOFOLLOW_ANY;
    #[cfg(not(target_os = "macos"))]
    let nofollow = libc::O_NOFOLLOW;
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(DIRTY.into());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nofollow | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| DIRTY)?;
    let metadata = file.metadata().map_err(|_| DIRTY)?;
    if !metadata.is_file()
        || metadata.len() != expected.len() as u64
        || (metadata.permissions().mode() & 0o100 != 0) != executable
    {
        return Err(DIRTY.into());
    }
    let mut disk = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut disk)
        .map_err(|_| DIRTY)?;
    if disk != expected {
        return Err(DIRTY.into());
    }
    Ok(())
}

fn metadata_path(path: &str) -> bool {
    path == ".omt" || path.starts_with(".omt/")
}

pub(super) enum Retain {
    Approved,
    ValidatorTree,
}

pub(super) fn snapshot(repo: &Path, spec: &TicketSpec, retain: Retain) -> Result<Snapshot, String> {
    spec.validate()?;
    sandbox_available()?;
    if !repo.is_absolute()
        || fs::canonicalize(repo).as_deref().ok() != Some(repo)
        || read(repo, &["rev-parse", "--show-toplevel"])?
            != format!("{}\n", repo.to_str().ok_or(DIRTY)?)
    {
        return Err(DIRTY.into());
    }
    let base = head(repo)?;
    let listing = read(repo, &["ls-tree", "-rlz", "--full-tree", &base])?;
    let mut index = String::new();
    let mut batch = String::new();
    let mut entries = Vec::new();
    let mut size = 0usize;
    for line in listing.split_terminator('\0') {
        let (info, path) = line.split_once('\t').ok_or(GIT_ERROR)?;
        let info: Vec<_> = info.split_ascii_whitespace().collect();
        let [mode, "blob", oid, len] = *info.as_slice() else {
            return Err(UNSUPPORTED.into());
        };
        if !matches!(mode, "100644" | "100755")
            || !validate_base(oid)
            || !Path::new(path)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(UNSUPPORTED.into());
        }
        let len = len.parse::<usize>().map_err(|_| UNSUPPORTED)?;
        size = size.checked_add(len).ok_or(UNSUPPORTED)?;
        if size > MAX_TREE || entries.len() >= 20000 {
            return Err(UNSUPPORTED.into());
        }
        index.push_str(&format!("{mode} {oid} 0\t{path}\0"));
        if !metadata_path(path) {
            batch.push_str(oid);
            batch.push('\n');
            entries.push((path, mode == "100755", oid, len));
        }
    }
    if read(repo, &["ls-files", "--stage", "-z"])? != index
        || read(repo, &["ls-files", "--others", "--exclude-standard", "-z"])?
            .split_terminator('\0')
            .any(|path| !metadata_path(path))
    {
        return Err(DIRTY.into());
    }
    let raw = git(
        repo,
        &["cat-file", "--batch"],
        batch.into_bytes(),
        size + MAX_META,
        0,
        None,
    )?;
    let mut blobs = raw.as_slice();
    let mut files = BTreeMap::new();
    for (path, executable, oid, len) in entries {
        if cli_canceled() {
            return Err(GIT_ERROR.into());
        }
        blobs = blobs
            .strip_prefix(format!("{oid} blob {len}\n").as_bytes())
            .ok_or(GIT_ERROR)?;
        let (bytes, tail) = blobs.split_at_checked(len).ok_or(GIT_ERROR)?;
        blobs = tail.strip_prefix(b"\n").ok_or(GIT_ERROR)?;
        clean(&repo.join(path), bytes, executable)?;
        // A baseline probe still validates every entry but needs no second
        // copy of the full validator tree.
        if validator_path(path)
            && (matches!(retain, Retain::ValidatorTree)
                || path == spec.check
                || spec.paths.iter().any(|p| p == path))
        {
            files.insert(
                path.to_owned(),
                File {
                    bytes: bytes.to_vec(),
                    executable,
                },
            );
        }
    }
    if !blobs.is_empty() || head(repo)? != base {
        return Err(DIRTY.into());
    }
    let mut approved = 0;
    for path in spec.paths.iter().chain([&spec.check]) {
        let file = files.get(path).ok_or(UNSUPPORTED)?;
        let text = std::str::from_utf8(&file.bytes).map_err(|_| UNSUPPORTED)?;
        if file.bytes.contains(&0) {
            return Err(UNSUPPORTED.into());
        }
        if omt_harness::sanitize::has_github_credential(text) {
            return Err("选定文件可能包含 GitHub 凭据，请先移除再预览".into());
        }
        approved += file.bytes.len();
    }
    if approved > MAX_SOURCE {
        return Err(UNSUPPORTED.into());
    }
    Ok(Snapshot { base, files })
}
