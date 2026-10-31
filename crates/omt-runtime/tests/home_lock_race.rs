//! F-TERM-181（P1）：home 锁竞争的真进程回归。
//!
//! §116 探针实证的两种失败形态：三方并发启动同一 home 时锁未被持有
//! （无人 flock 路径上的文件，甚至多个 daemon 各自持有已被删除的 inode），
//! 或无 daemon 存活。覆盖全新 home 与残留死 daemon 标记（重启后的形态）
//! 两种情形，断言：
//! - 竞争后恰好一个 daemon 存活（胜出者）；
//! - 胜出后 `home.lock` **被持有**（flock 探测为真）；
//! - 另一个 runtime dir 的 daemon 以 HOME_LOCKED / DAEMON_OWNS_HOME 被拒，
//!   不产生第二个持有者。

#![allow(dead_code)]

mod common;

use common::{DaemonProcess, TestCtx};
use std::time::{Duration, Instant};

fn bin_home(ctx: &TestCtx) -> std::path::PathBuf {
    ctx.home.clone()
}

/// 残留死 daemon 标记：pid 不可存活、无人 flock（重启后进程消失的形态）。
fn seed_dead_daemon_marker(home: &std::path::Path) {
    let marker = serde_json::json!({
        "schemaVersion": 1,
        "ownerKind": "daemon",
        "pid": 999_999,
        "hostname": "gone",
        "acquiredAt": "2026-10-01T00:00:00.000Z",
        "heartbeatAt": "2026-10-01T00:00:00.000Z",
        "token": "dead-daemon-token",
    });
    std::fs::write(home.join("home.lock"), marker.to_string()).expect("seed dead marker");
}

/// 一轮三方竞争：同一 runtime dir 起三个 daemon。返回 (存活进程下标, 全部进程)。
fn race_three(ctx: &TestCtx, deadline: Duration) -> (usize, Vec<DaemonProcess>) {
    let mut procs: Vec<DaemonProcess> = Vec::new();
    for _ in 0..3 {
        procs.push(DaemonProcess::spawn(ctx, &["--home", ctx.home_str()]));
    }
    let end = Instant::now() + deadline;
    loop {
        let alive: Vec<usize> = procs
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_alive())
            .map(|(i, _)| i)
            .collect();
        if alive.len() == 1 {
            return (alive[0], procs);
        }
        assert!(
            Instant::now() < end,
            "三方竞争未在 {} 内收敛到唯一存活者（alive={:?}）",
            deadline.as_secs(),
            alive
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 竞争后的公共断言：锁被持有 + 另一 runtime dir 的 daemon 被拒。
fn assert_lock_held_and_foreign_refused(ctx: &TestCtx, _procs: &mut [DaemonProcess]) {
    let home = bin_home(ctx);
    assert!(
        omt_storage::home_lock::inode_is_flocked_public(&home).unwrap_or(false),
        "胜出后 home.lock 必须被持有（flock 探测为真）：{}",
        home.display()
    );
    // 另一个 runtime dir 的 daemon：同一 home 已有持有者——必须被拒，
    // 不得成为第二个持有者
    let other = TestCtx::spawn_named("f181-foreign");
    let mut foreign = DaemonProcess::spawn(&other, &["--home", ctx.home_str()]);
    let exit = foreign
        .wait_with_timeout(Duration::from_secs(20))
        .expect("外来 daemon 必须在 20s 内退出（被拒），不得驻留");
    assert!(
        exit.code != Some(0),
        "外来 daemon 不得成功驻留同一 home（exit={:?}）\n{}",
        exit.code,
        foreign.stderr_text()
    );
    let stderr = foreign.stderr_text();
    assert!(
        stderr.contains("HOME_LOCKED") || stderr.contains("DAEMON_OWNS_HOME"),
        "拒绝原因必须是 HOME_LOCKED / DAEMON_OWNS_HOME：{stderr}"
    );
    // 被拒后锁仍由原持有者持有
    assert!(
        omt_storage::home_lock::inode_is_flocked_public(&home).unwrap_or(false),
        "外来 daemon 被拒后锁必须仍被持有"
    );
    foreign.kill();
    drop(other);
}

/// F-TERM-181：全新 home 的三方并发启动——多轮（每轮独立 home），每轮都要
/// 恰好一个持有者。基线在 ~22% 的轮次出多持有者/无持有者，8 轮必现。
#[test]
fn three_way_race_fresh_home_yields_exactly_one_flock_holder() {
    for round in 0..8 {
        let ctx = TestCtx::spawn_named(&format!("f181-fresh-{round}"));
        let (winner, mut procs) = race_three(&ctx, Duration::from_secs(20));
        assert!(procs[winner].is_alive(), "胜出者应存活");
        assert_lock_held_and_foreign_refused(&ctx, &mut procs);
        for p in procs.iter_mut() {
            p.kill();
        }
    }
}

/// F-TERM-181：残留死 daemon 标记（重启后形态）的三方并发启动——基线在
/// ~70% 的轮次失败，4 轮必现。
#[test]
fn three_way_race_residual_dead_marker_yields_exactly_one_flock_holder() {
    for round in 0..4 {
        let ctx = TestCtx::spawn_named(&format!("f181-residual-{round}"));
        seed_dead_daemon_marker(&ctx.home);
        let (winner, mut procs) = race_three(&ctx, Duration::from_secs(20));
        assert!(procs[winner].is_alive(), "胜出者应存活");
        assert_lock_held_and_foreign_refused(&ctx, &mut procs);
        for p in procs.iter_mut() {
            p.kill();
        }
    }
}
