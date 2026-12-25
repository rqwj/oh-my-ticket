//! Kernel home ownership (U4a/R2): the daemon-side layer over the U2b marker
//! contract (`src/host/home-lock.ts`), byte-compatible with it.
//!
//! Contract (locked cross-language):
//! - Path `<home>/home.lock`, JSON body
//!   `{schemaVersion:1, ownerKind:"ts-bridge"|"daemon", pid, hostname?,
//!   acquiredAt, heartbeatAt, token}` — field order preserved.
//! - Refusal matrix: `ownerKind:"daemon"` → `DAEMON_OWNS_HOME` ALWAYS (even
//!   stale); unknown/future `schemaVersion` → `HOME_LOCKED` fail closed,
//!   never stolen; live holder → `HOME_LOCKED {pid, acquiredAt}`; stale
//!   (>30 s silent) → steal; corrupt/empty body → mtime liveness fallback.
//! - Heartbeat every 10 s, stale window 30 s, injectable clock.
//!
//! Kernel layer (closing the documented U2b TOCTOU residual): after winning
//! the marker the owner takes an exclusive advisory flock ON THE SAME FILE
//! (fs4 `try_lock_exclusive`; the lease lives on the open file description
//! until release, so the handle keeps the fd for its whole lifetime).
//! Stealing a stale marker first probes that flock — a live daemon's lease
//! refuses the steal (`HOME_LOCKED`) even though its heartbeat went silent.
//! Heartbeats rewrite the body IN PLACE (inode-preserving) so the held flock
//! never detaches. Release unlinks only when the token still matches.
//!
//! F-TERM-181：并发安全的三道闸——创建方**先 flock 后 publish**（发布窗口
//! 内不再出现「无 flock 的 daemon 标记」可被误判墓碑）；所有回收路径
//! （acquire 的墓碑/steal/corrupt 分支、ownership 的死标记恢复）走
//! [`validated_unlink_public`]（flock + inode + token 三重校验后才 unlink）；
//! 创建方 WouldBlock 短重试后 fail closed，绝不裸删路径。

use crate::clock::{iso_from_ms, parse_iso_ms};
use crate::files::DiskFiles;
use crate::{Problem, Result};
use omt_domain::error;
use serde::{Deserialize, Serialize};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;

/// Cross-language fixed lock path inside the home.
pub const LOCK_FILE_NAME: &str = "home.lock";

/// Marker schema version written by this implementation.
pub const LOCK_SCHEMA_VERSION: i64 = 1;

/// A holder silent longer than this is dead (ms) — matches TS DEFAULT_STALE_MS.
pub const DEFAULT_STALE_MS: i64 = 30_000;

/// Heartbeat cadence while held (ms); 0 disables — matches TS.
pub const HEARTBEAT_INTERVAL_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerKind {
    TsBridge,
    Daemon,
}

impl OwnerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            OwnerKind::TsBridge => "ts-bridge",
            OwnerKind::Daemon => "daemon",
        }
    }
}

impl std::fmt::Display for OwnerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One owner-lock document. Field ORDER matters: serde serializes in
/// declaration order to stay byte-compatible with the TS writer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LockBody {
    #[serde(rename = "schemaVersion")]
    pub schema_version: i64,
    #[serde(rename = "ownerKind")]
    pub owner_kind: String,
    pub pid: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(rename = "acquiredAt")]
    pub acquired_at: String,
    #[serde(rename = "heartbeatAt")]
    pub heartbeat_at: String,
    pub token: String,
}

#[derive(Debug, Clone)]
pub struct LockConfig {
    pub owner_kind: OwnerKind,
    pub hostname: String,
    pub stale_ms: i64,
    pub heartbeat_ms: i64,
}

impl Default for LockConfig {
    fn default() -> Self {
        LockConfig {
            owner_kind: OwnerKind::Daemon,
            hostname: default_hostname(),
            stale_ms: DEFAULT_STALE_MS,
            heartbeat_ms: HEARTBEAT_INTERVAL_MS,
        }
    }
}

pub(crate) fn default_hostname() -> String {
    match std::env::var("HOSTNAME") {
        Ok(name) if !name.is_empty() => name,
        _ => "localhost".to_string(),
    }
}

enum Inspect {
    Gone,
    Empty,
    Corrupt,
    Body(LockBody),
}

fn inspect(files: &DiskFiles) -> Result<Inspect> {
    match files.read_optional(LOCK_FILE_NAME)? {
        None => Ok(Inspect::Gone),
        Some(raw) if raw.trim().is_empty() => Ok(Inspect::Empty),
        Some(raw) => match serde_json::from_str::<LockBody>(&raw) {
            Ok(body) => Ok(Inspect::Body(body)),
            Err(_) => Ok(Inspect::Corrupt),
        },
    }
}

fn parse_body(raw: Option<String>) -> Option<LockBody> {
    raw.and_then(|text| serde_json::from_str(&text).ok())
}

fn home_locked(home: &str, details: serde_json::Value) -> Problem {
    Problem {
        code: error::HOME_LOCKED,
        message: format!("home {home} is already owned by another writer"),
        details: Some(details),
    }
}

fn daemon_owns(home: &str, body: &LockBody) -> Problem {
    Problem {
        code: error::DAEMON_OWNS_HOME,
        message: format!(
            "home {} is owned by an omt-daemon (pid {:?}); close the daemon or remove its owner marker",
            home, body.pid
        ),
        details: Some(serde_json::json!({
            "owner": body,
            // TICKET-0124 acceptance 3: a post-takeover fence must tell a
            // legacy writer HOW to proceed, not just that it may not.
            "hint": "this home is managed by omt-daemon; upgrade your omt tooling (legacy bridge writers are no longer supported)",
        })),
    }
}

/// Acquire the home lock: marker semantics exactly like the TS bridge, then
/// the kernel flock layered on the same file. Stale ts-bridge markers are
/// stolen transparently; a stale marker whose inode is STILL flocked by a
/// living daemon fails closed instead of double-owning.
pub fn acquire(
    home: &std::path::Path,
    config: &LockConfig,
    clock: Arc<dyn crate::clock::MillisClock>,
) -> Result<HomeLockHandle> {
    std::fs::create_dir_all(home).map_err(|err| {
        Problem::with_details(
            error::IO,
            format!("cannot create home {}: {err}", home.display()),
            |d| {
                d.insert("home".into(), home.display().to_string().into());
            },
        )
    })?;
    acquire_existing(home, config, clock)
}

/// Used after storage preflight. A removed workspace must stay removed.
pub(crate) fn acquire_existing(
    home: &std::path::Path,
    config: &LockConfig,
    clock: Arc<dyn crate::clock::MillisClock>,
) -> Result<HomeLockHandle> {
    let home_text = home.to_string_lossy().into_owned();
    let files = DiskFiles::new(home);

    let mut steals = 0usize;
    let mut attempts = 0usize;
    while attempts < 200 {
        attempts += 1;
        if let Some(handle) = try_create(&files, config, &clock)? {
            return Ok(handle);
        }

        // Contender present: inspect and apply the refusal matrix.
        let mut verdict = inspect(&files)?;
        if matches!(verdict, Inspect::Gone) {
            continue;
        }
        // Empty body = a creator died between O_EXCL create and publish;
        // grace window, then judge by mtime like the TS reader.
        if matches!(verdict, Inspect::Empty) {
            for _ in 0..50 {
                std::thread::sleep(std::time::Duration::from_millis(2));
                verdict = inspect(&files)?;
                if !matches!(verdict, Inspect::Empty) {
                    break;
                }
            }
            match verdict {
                Inspect::Gone => continue,
                Inspect::Empty => verdict = Inspect::Corrupt,
                other => verdict = other,
            }
        }

        match verdict {
            Inspect::Body(ref body) if body.owner_kind == "daemon" => {
                // A LIVE daemon always holds the kernel flock; the flock,
                // not the pid, is the authority on liveness. Only the NEW
                // world (daemon/CLI acquirers) may probe-and-recover an
                // un-flocked TOMBSTONE (e.g. the TICKET-0124 takeover
                // fence): legacy ts-bridge writers cannot probe, so they
                // are fenced outright with upgrade guidance.
                match config.owner_kind {
                    OwnerKind::Daemon => {
                        if inode_is_flocked_public(home)? {
                            return Err(daemon_owns(&home_text, body));
                        }
                        // F-TERM-181：带校验的回收——探测与删除不再裸奔；
                        // 回收失败（活持有者抢占/文件被换）就回矩阵重判
                        validated_unlink(&files, Some(&body.token))?;
                        continue;
                    }
                    OwnerKind::TsBridge => return Err(daemon_owns(&home_text, body)),
                }
            }
            Inspect::Body(ref body) if body.schema_version != LOCK_SCHEMA_VERSION => {
                return Err(home_locked(
                    &home_text,
                    serde_json::json!({
                        "pid": body.pid,
                        "acquiredAt": body.acquired_at,
                        "schemaVersion": body.schema_version,
                    }),
                ));
            }
            Inspect::Body(ref body) => {
                // Live-holder decision on heartbeat age (injected clock).
                let age = clock
                    .now_ms()
                    .saturating_sub(parse_iso_ms(&body.heartbeat_at).unwrap_or(i64::MAX));
                if age <= config.stale_ms {
                    return Err(home_locked(
                        &home_text,
                        serde_json::json!({ "pid": body.pid, "acquiredAt": body.acquired_at }),
                    ));
                }
                // Stale marker: kernel probe BEFORE stealing. A surviving
                // flock means the previous daemon still lives — never
                // double-own behind its back (fail closed).
                if inode_is_flocked(&files)? {
                    return Err(home_locked(
                        &home_text,
                        serde_json::json!({
                            "pid": body.pid,
                            "acquiredAt": body.acquired_at,
                            "reason": "kernel-flock-held",
                        }),
                    ));
                }
                steals += 1;
                if steals > 8 {
                    return Err(home_locked(
                        &home_text,
                        serde_json::json!({ "pid": body.pid, "acquiredAt": body.acquired_at, "reason": "steal-thrash" }),
                    ));
                }
                // F-TERM-181：带校验的回收（token 以判定时为准）
                validated_unlink(&files, Some(&body.token))?;
            }
            corrupt_or_empty @ (Inspect::Corrupt | Inspect::Empty) => {
                let _ = corrupt_or_empty;
                // Corrupt/empty beyond grace: mtime liveness fallback.
                let mtime = crate::files::mtime_ms(&files, LOCK_FILE_NAME);
                let age = mtime.map_or(i64::MAX, |stamp| clock.now_ms().saturating_sub(stamp));
                if age <= config.stale_ms {
                    return Err(home_locked(
                        &home_text,
                        serde_json::json!({ "pid": serde_json::Value::Null, "acquiredAt": serde_json::Value::Null }),
                    ));
                }
                steals += 1;
                if steals > 8 {
                    return Err(home_locked(
                        &home_text,
                        serde_json::json!({ "pid": serde_json::Value::Null, "acquiredAt": serde_json::Value::Null, "reason": "steal-thrash" }),
                    ));
                }
                // F-TERM-181：corrupt 无可信 token——只剩 flock + inode 两道校验
                validated_unlink(&files, None)?;
            }
            Inspect::Gone => continue,
        }
    }
    Err(home_locked(
        &home_text,
        serde_json::json!({ "reason": "attempts-exhausted" }),
    ))
}

/// F-TERM-181：带校验的标记回收——只在**同时**满足以下条件时 unlink：
/// 1. 拿到该文件的排他 flock（有活持有者时 flock 会被拒——绝不删它）；
/// 2. 路径仍指向我们 flock 的这个 inode（探测与删除之间文件被换过则放弃）；
/// 3. body token 与判定回收时一致（expected 为 None 时不校验 token，
///    只剩 1/2 两道——corrupt 分支本就无可信 token）。
///
/// 返回是否真的删除。探测-删除不再原子的竞态由此闭合：删的永远只是
/// 「判过死刑的那一个文件」。
pub fn validated_unlink_public(
    home: &std::path::Path,
    expected_token: Option<&str>,
) -> Result<bool> {
    validated_unlink(&DiskFiles::new(home), expected_token)
}

fn validated_unlink(files: &DiskFiles, expected_token: Option<&str>) -> Result<bool> {
    use fs4::FileExt;
    let path = files.resolve(LOCK_FILE_NAME)?;
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(Problem::new(
                error::IO,
                format!("recovery open failed: {err}"),
            ))
        }
    };
    // 1. 排他 flock：活持有者在位则放弃（绝不删活锁）
    if FileExt::try_lock(&file).is_err() {
        return Ok(false);
    }
    // 2. inode 一致：flock 期间路径被换过则放弃
    let same_inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&path)
            .map(|meta| meta.ino() == file.metadata().map(|m| m.ino()).unwrap_or(0))
            .unwrap_or(false)
    };
    if !same_inode {
        drop(file); // 释放 flock
        return Ok(false);
    }
    // 3. token 一致：判定后 body 变了（新的持有周期）则放弃
    if let Some(expected) = expected_token {
        let mut text = String::new();
        use std::io::{Read, Seek, SeekFrom};
        let readable = file
            .seek(SeekFrom::Start(0))
            .and_then(|_| file.read_to_string(&mut text))
            .is_ok();
        let still = readable
            && serde_json::from_str::<LockBody>(&text)
                .map(|body| body.token == expected)
                .unwrap_or(false);
        if !still {
            drop(file);
            return Ok(false);
        }
    }
    let removed = std::fs::remove_file(&path).is_ok();
    drop(file); // 释放 flock（文件已 unlink 时仅剩 fd）
    Ok(removed)
}

/// F-TERM-187：创建方撤回自己**从未发布**的空锁文件——只在「路径仍指向
/// 本 fd 的 inode」且「body 仍为空」时删除。这是创建方所有权（create_new
/// 的胜者、尚未 publish）的撤回，不是对他人锁的回收：无人能凭空文件成为
/// 持有者，所以不要求 flock（外部探测者可能正短暂压着它）。
fn withdraw_unpublished(file: &std::fs::File, path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(ours) = file.metadata().map(|m| m.ino()).ok() else {
        return false;
    };
    let still_ours = std::fs::metadata(path)
        .map(|meta| meta.ino() == ours)
        .unwrap_or(false);
    if !still_ours {
        return false;
    }
    let mut text = String::new();
    let never_published = file
        .try_clone()
        .and_then(|mut clone| {
            use std::io::{Read, Seek};
            clone.seek(SeekFrom::Start(0))?;
            clone.read_to_string(&mut text)
        })
        .map(|_| text.trim().is_empty())
        .unwrap_or(false);
    if !never_published {
        return false;
    }
    std::fs::remove_file(path).is_ok()
}

/// Public probe for interop tests and takeover tooling: does any process
/// hold an advisory flock on `<home>/home.lock` right now?
pub fn inode_is_flocked_public(home: &std::path::Path) -> Result<bool> {
    inode_is_flocked(&DiskFiles::new(home))
}

/// True when some process holds an advisory flock on the CURRENT inode at the
/// lock path (non-blocking probe).
fn inode_is_flocked(files: &DiskFiles) -> Result<bool> {
    use fs4::{FileExt, TryLockError};
    let path = files.resolve(LOCK_FILE_NAME)?;
    let probe = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(Problem::new(
                error::IO,
                format!("lock probe open failed: {err}"),
            ))
        }
    };
    match FileExt::try_lock(&probe) {
        Ok(()) => Ok(false), // nobody else holds it (our probe just did)
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(err)) => {
            Err(Problem::new(error::IO, format!("lock probe failed: {err}")))
        }
    }
}

/// O_EXCL create + body publish + kernel flock + confirm-token, mirroring the
/// TS `tryCreate` plus U4a's flock layer.
fn try_create(
    files: &DiskFiles,
    config: &LockConfig,
    clock: &Arc<dyn crate::clock::MillisClock>,
) -> Result<Option<HomeLockHandle>> {
    use fs4::{FileExt, TryLockError};
    let token = crate::files::entropy_token();
    let path: PathBuf = files.resolve(LOCK_FILE_NAME)?;
    let now_text = iso_from_ms(clock.now_ms());
    let mut body = LockBody {
        schema_version: LOCK_SCHEMA_VERSION,
        owner_kind: config.owner_kind.as_str().to_string(),
        pid: Some(std::process::id() as i64),
        hostname: Some(config.hostname.clone()),
        acquired_at: now_text.clone(),
        heartbeat_at: now_text,
        token: token.clone(),
    };
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(err) => {
            return Err(Problem::new(
                error::IO,
                format!("lock create failed: {err}"),
            ))
        }
    };
    // F-TERM-181 (a)：**先 flock 后 publish**。先发布后加锁的窗口里竞争者
    // 会把「无 flock 的 daemon 标记」当墓碑回收删除，我们的锁落在已被
    // unlink 的 inode 上——多持有者由此而来。flock 先行后，窗口内读者只
    // 会看到 Empty（既有宽限等待）或已加锁的文件（拒绝/回收分支的 flock
    // 探测为真，不会删）。
    let mut locked = false;
    for attempt in 0.. {
        match FileExt::try_lock(&file) {
            Ok(()) => {
                locked = true;
                break;
            }
            // F-TERM-181 (c)：WouldBlock 大多来自探测者的瞬时 flock——短暂
            // 重试即可拿到；重试期间**不删除路径**（旧实现的盲删正是互删
            // 对方锁文件的来源）。重试耗尽按 fail closed 上报，绝不裸删。
            Err(TryLockError::WouldBlock) => {
                if attempt >= 100 {
                    // F-TERM-187：fail closed 前撤回自己的空文件——留在路径
                    // 上的新鲜 Empty 会让后续启动按 mtime 回退拒绝到
                    // stale_ms（30s）。
                    withdraw_unpublished(&file, &path);
                    drop(file);
                    return Err(home_locked(
                        &files.root().to_string_lossy(),
                        serde_json::json!({ "reason": "lock-contention" }),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(TryLockError::Error(err)) => {
                return Err(Problem::new(error::IO, format!("lock flock failed: {err}")))
            }
        }
    }
    debug_assert!(locked);
    let _ = locked;
    // 拿到租约后再发布 body（读者在此前只看到 Empty，宽限等待覆盖）。
    publish_body(&mut file, &body)?;

    // Confirm we still own the visible file (a stealer may have replaced it
    // between create and publish): the token must match.
    let current = parse_body(files.read_optional(LOCK_FILE_NAME)?);
    match current {
        Some(visible) if visible.token == token => {
            body.hostname = visible.hostname.clone();
            Ok(Some(HomeLockHandle {
                home: files.root().to_path_buf(),
                token,
                body: visible,
                file: Some(file),
                clock: std::sync::Arc::clone(clock),
                heartbeat_ms: config.heartbeat_ms,
                lost: std::sync::atomic::AtomicBool::new(false),
                released: std::sync::atomic::AtomicBool::new(false),
            }))
        }
        _ => {
            // Withdraw and retry. F-TERM-181：路径上的文件已不是我们的
            // （token 不符）——**不得 unlink**（可能删掉新持有者的锁），
            // 丢弃自己的 fd（inode 成孤儿，flock 随之消散）即可。
            drop(file);
            Ok(None)
        }
    }
}

/// Serialize the body into an ALREADY-OPEN file WITHOUT replacing the inode
/// (an atomic rename here would silently detach the held flock), then fsync.
fn publish_body(file: &mut std::fs::File, body: &LockBody) -> Result<()> {
    let text = serde_json::to_string(body)
        .map_err(|err| Problem::new(error::IO, format!("lock serialize: {err}")))?;
    file.seek(SeekFrom::Start(0))
        .and_then(|_| file.write_all(text.as_bytes()))
        .and_then(|_| file.set_len(text.len() as u64))
        .and_then(|_| file.sync_all())
        .map_err(|err| Problem::new(error::IO, format!("lock write failed: {err}")))
}

/// A held home ownership: marker + advisory flock on `<home>/home.lock`.
pub struct HomeLockHandle {
    home: PathBuf,
    token: String,
    body: LockBody,
    /// The locked open file description — holding this IS holding the flock.
    file: Option<std::fs::File>,
    clock: Arc<dyn crate::clock::MillisClock>,
    heartbeat_ms: i64,
    lost: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
}

impl HomeLockHandle {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn body(&self) -> &LockBody {
        &self.body
    }

    pub fn home(&self) -> &std::path::Path {
        &self.home
    }

    pub fn heartbeat_interval_ms(&self) -> i64 {
        self.heartbeat_ms
    }

    /// True once another writer replaced/removed our lock (refreshing stops).
    pub fn is_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Refresh `heartbeatAt` IN PLACE under the held fd — the inode (and thus
    /// our flock) survives. Silently becomes inert when ownership was lost,
    /// exactly like the TS handle.
    pub fn heartbeat(&mut self) -> Result<()> {
        if self.released.load(std::sync::atomic::Ordering::SeqCst)
            || self.lost.load(std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(());
        }
        let files = DiskFiles::new(&self.home);
        match parse_body(files.read_optional(LOCK_FILE_NAME)?) {
            Some(body) if body.token == self.token => {}
            _ => {
                self.lost.store(true, std::sync::atomic::Ordering::SeqCst);
                return Ok(());
            }
        }
        self.body.heartbeat_at = iso_from_ms(self.clock.now_ms());
        let Some(file) = self.file.as_mut() else {
            self.lost.store(true, std::sync::atomic::Ordering::SeqCst);
            return Ok(());
        };
        publish_body(file, &self.body)
    }

    /// Stop heartbeating; unlink ONLY when the on-disk body still carries our
    /// token (a successor's lock is never touched). Idempotent; dropping the
    /// fd releases the kernel flock.
    pub fn release(mut self) -> Result<()> {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(());
        }
        let files = DiskFiles::new(&self.home);
        let path = files.resolve(LOCK_FILE_NAME)?;
        let parsed = parse_body(std::fs::read_to_string(&path).ok());
        if parsed.is_some_and(|body| body.token == self.token) {
            let _ = std::fs::remove_file(&path);
        }
        self.file.take(); // close fd → kernel releases the flock
        Ok(())
    }
}

#[cfg(test)]
mod f181_tests {
    //! F-TERM-181：线程级抢锁压测——N 路线程对同一 home 并发 `acquire`，
    //! 每轮必须恰好一个持有者（基线在 ~50%/14% 的轮次出多持有者/无持有者，
    //! 残留死标记时更糟）。固定时钟避免 stale 窗口的干扰。

    use super::*;
    use std::sync::Arc;

    fn round(home: &std::path::Path, ways: usize, residual: bool) {
        if residual {
            std::fs::create_dir_all(home).unwrap();
            let marker = serde_json::json!({
                "schemaVersion": 1,
                "ownerKind": "daemon",
                "pid": 999_999,
                "acquiredAt": "2026-10-01T00:00:00.000Z",
                "heartbeatAt": "2026-10-01T00:00:00.000Z",
                "token": "dead-token",
            });
            std::fs::write(home.join(LOCK_FILE_NAME), marker.to_string()).unwrap();
        }
        let clock: Arc<dyn crate::clock::MillisClock> =
            Arc::new(crate::clock::FixedClock::at_ms(1_798_761_600_000));
        let barrier = Arc::new(std::sync::Barrier::new(ways));
        let home = home.to_path_buf();
        let handles: Vec<_> = (0..ways)
            .map(|_| {
                let barrier = barrier.clone();
                let clock = clock.clone();
                let home = home.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let config = LockConfig::default();
                    acquire(&home, &config, clock)
                })
            })
            .collect();
        // The start barrier does not guarantee every thread has tried to open
        // the marker by the time the first join returns. Keep every lease
        // alive until the last contender finishes, including on slow runners.
        let mut holders = Vec::new();
        for handle in handles {
            match handle.join().unwrap() {
                Ok(handle) => holders.push(handle),
                Err(problem) => {
                    // 被拒是合法的败者结局，但只能是 HOME_LOCKED/DAEMON_OWNS
                    assert!(
                        problem.code == error::HOME_LOCKED
                            || problem.code == error::DAEMON_OWNS_HOME,
                        "败者只能以 HOME_LOCKED / DAEMON_OWNS_HOME 退出：{problem:?}"
                    );
                }
            }
        }
        assert_eq!(
            holders.len(),
            1,
            "每轮必须恰好一个持有者（ways={ways}, residual={residual}）"
        );
        let winner = holders.pop().unwrap();
        assert!(inode_is_flocked_public(&home).unwrap());
        let marker: LockBody =
            serde_json::from_slice(&std::fs::read(home.join(LOCK_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(marker.token, winner.token());
        winner.release().unwrap();
        // 轮结束后锁文件应被释放方移除（token 校验的 unlink）
        assert!(
            !home.join(LOCK_FILE_NAME).exists(),
            "释放后锁文件应被移除（残留会污染下一轮的 fresh 判定）"
        );
    }

    /// F-TERM-181：3 路并发，全新 home × 300 轮。
    #[test]
    fn stress_three_way_fresh_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        for i in 0..300 {
            round(&home, 3, false);
            let _ = i;
        }
    }

    /// F-TERM-181：3 路并发，残留死 daemon 标记 × 300 轮（基线在此最糟）。
    #[test]
    fn stress_three_way_residual_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        for _ in 0..300 {
            round(&home, 3, true);
        }
    }

    /// F-TERM-181：6 路并发，残留死 daemon 标记 × 150 轮（§116 压测的最深形态）。
    #[test]
    fn stress_six_way_residual_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        for _ in 0..150 {
            round(&home, 6, true);
        }
    }
}

#[cfg(test)]
mod f187_tests {
    //! F-TERM-187：lock-contention 撤回——创建方的空 `home.lock` 在 flock
    //! 争抢超时后不得留在路径上（新鲜 Empty 文件会让后续启动按 mtime 回退
    //! 拒绝到 stale_ms=30s）。helper 三分支确定性单测 + 真并发触发用例。

    use super::*;

    /// 确定性单测：撤回只删「自己的 inode + 从未发布」的文件。
    #[test]
    fn withdraw_unpublished_only_removes_own_empty_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // ① 自己的空文件 → 删除
        let path = dir.join("a.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        assert!(withdraw_unpublished(&file, &path));
        assert!(!path.exists());
        // ② 自己的文件但 body 已发布 → 不删
        let path = dir.join("b.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        use std::io::Write;
        (&file).write_all(br#"{"schemaVersion":1}"#).unwrap();
        assert!(!withdraw_unpublished(&file, &path));
        assert!(path.exists(), "已发布的文件不得被撤回");
        // ③ 路径已指向别的 inode → 不删（我们的是孤儿）
        let path = dir.join("c.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "replaced").unwrap(); // 新 inode
        assert!(!withdraw_unpublished(&file, &path));
        assert!(path.exists(), "别人的文件不得被删");
    }

    /// 真并发触发：外部线程紧旋 flock 刚出现的文件，压住创建方超过 200ms
    /// 重试预算 → try_create 走 lock-contention 分支。撞上即断言错误返回
    /// 时**自己的空文件已被撤回**（基线残留），且持有者释放后下一次
    /// acquire 直接成功（不被新鲜 Empty 卡 30s）。
    #[test]
    fn lock_contention_withdraws_own_empty_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join(LOCK_FILE_NAME);
        let mut hit = false;
        for _ in 0..30 {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let holder = {
                let path = path.clone();
                let stop = stop.clone();
                std::thread::spawn(move || {
                    // 紧旋：文件一出现立刻抢排他 flock；抢到就压到 stop
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(3_000);
                    while !stop.load(std::sync::atomic::Ordering::SeqCst)
                        && std::time::Instant::now() < deadline
                    {
                        if let Ok(f) = std::fs::OpenOptions::new()
                            .read(true)
                            .write(true)
                            .open(&path)
                        {
                            use fs4::FileExt;
                            if FileExt::try_lock(&f).is_ok() {
                                while !stop.load(std::sync::atomic::Ordering::SeqCst)
                                    && std::time::Instant::now() < deadline
                                {
                                    std::thread::sleep(std::time::Duration::from_millis(5));
                                }
                                drop(f);
                                return;
                            }
                        }
                        std::thread::yield_now();
                    }
                })
            };
            let clock: Arc<dyn crate::clock::MillisClock> = Arc::new(crate::clock::SystemClock);
            let outcome = acquire(&home, &LockConfig::default(), clock);
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = holder.join();
            match outcome {
                Err(problem)
                    if problem
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(|r| r.as_str())
                        == Some("lock-contention") =>
                {
                    hit = true;
                    assert!(
                        !path.exists(),
                        "lock-contention 返回时自己的空文件必须已撤回（残留会让后续启动空转 30s）"
                    );
                    break;
                }
                Ok(handle) => {
                    handle.release().unwrap();
                }
                Err(other) => panic!("非预期的错误形态：{other:?}"),
            }
        }
        assert!(hit, "30 轮内应至少撞上一次 lock-contention 分支");
        // 持有者已退场、空文件已撤回：下一次 acquire 立即成功
        let clock: Arc<dyn crate::clock::MillisClock> = Arc::new(crate::clock::SystemClock);
        let handle =
            acquire(&home, &LockConfig::default(), clock).expect("撤回后下一次 acquire 应直接成功");
        handle.release().unwrap();
    }
}
