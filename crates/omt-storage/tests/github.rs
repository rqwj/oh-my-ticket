//! GitHub source bindings cannot be silently lost or recreated from shared Markdown.
mod common;

use common::*;
use omt_storage::{files::sha256_hex, reindex, store, FileOp};

#[test]
fn copied_marker_blocks_reindex_before_any_import() {
    let clock = fixed_clock();
    let (_dir, home) = temp_home();
    let storage = open_storage(&home, &clock);
    let mut conn = rusqlite::Connection::open(home.join("omt.db")).unwrap();
    for i in 1..=2 {
        let path = home.join(format!("tickets/TICKET-{i:04}-local"));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("ticket.md"),
            format!("---\nid: TICKET-{i:04}\ntype: ticket\ntitle: local\ngithubIssue: v1:linked:{}:{}\n---\nnotes", "0".repeat(64), "1".repeat(64)),
        ).unwrap();
    }
    let plan = reindex::dry_run(storage.conn(), storage.files()).unwrap();
    assert!(
        !plan.conflicts.is_empty(),
        "copied markers must be reported"
    );
    assert!(reindex::execute(&mut conn, storage.files(), &plan, clock.as_ref()).is_err());
    assert_eq!(store::get_user_version(storage.conn()).unwrap(), 4);
    assert!(store::list_nodes(storage.conn(), None, None)
        .unwrap()
        .is_empty());
}

use omt_domain::{github::IssueSource, types::NodeRow};
use omt_storage::{backup, github, migrate, FaultSchedule, PreparedMutation, Storage};

fn source() -> IssueSource {
    IssueSource {
        repository_id: "777888999".into(),
        issue_id: "9007199254740993".into(),
        repository: "acme/private-repo".into(),
        number: 33001,
        open: true,
        ready: false,
        private: true,
        content_hash: "ab".repeat(32),
    }
}

fn ticket(i: usize) -> NodeRow {
    let id = format!("TICKET-{i:04}");
    let path = omt_domain::markdown::path_for("ticket", &id, "local", None);
    node_row(&id, "ticket", "local", "open", &path)
}

#[test]
fn v4_create_preserves_unindexed_checkout_before_journaling_and_during_recovery() {
    let clock = fixed_clock();
    let node = ticket(1);
    let original = format!(
        "---\nid: TICKET-0001\ntype: ticket\ntitle: local\ngithubIssue: v1:linked:{}:{}\n---\nlocal notes",
        "0".repeat(64), "1".repeat(64)
    );
    assert!(github::marked(&original).unwrap());
    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &clock);
    let plan = s.plan_create("local", &node, None, "new", true).unwrap();
    s.files()
        .atomic_write(&node.path, &original, "checkout")
        .unwrap();
    expect_problem(s.execute(&plan), "REINDEX_REQUIRED");
    assert_eq!(s.files().read(&node.path).unwrap(), original);
    assert_eq!(
        s.conn()
            .query_row("SELECT count(*) FROM journal", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(store::get_user_version(s.conn()).unwrap(), 4);
    assert!(store::get_node(s.conn(), &node.id).unwrap().is_none());

    // A checkout can also land between the preflight and the file publication.
    let dest = home.join(&node.path);
    std::fs::remove_file(&dest).unwrap();
    let prepared = std::cell::Cell::new(false);
    expect_problem(
        s.execute_cancellable(&plan, &|| {
            if prepared.replace(true) {
                std::fs::write(&dest, &original).unwrap();
            }
            false
        }),
        "REINDEX_REQUIRED",
    );
    assert_eq!(s.files().read(&node.path).unwrap(), original);
    drop(s);
    expect_problem(
        Storage::open(omt_storage::OpenConfig::new(&home)),
        "REINDEX_REQUIRED",
    );
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), original);
    std::fs::remove_file(&dest).unwrap();
    let mut s = open_storage(&home, &clock);
    assert_eq!(
        store::get_node(s.conn(), &node.id).unwrap(),
        Some(node.clone())
    );
    // Lost acknowledgement retries must still succeed with an occupied path.
    s.execute(&plan).unwrap();
    assert_eq!(store::counter_value_of(s.conn(), "TICKET").unwrap(), 1);
}

fn create(storage: &Storage, key: &str, node: &NodeRow, issue: &IssueSource) -> PreparedMutation {
    let mut plan = storage
        .plan_create(key, node, None, "local notes", true)
        .unwrap();
    github::attach(storage, &mut plan, node, issue, false).unwrap();
    plan
}

fn update(storage: &Storage, key: &str, node: &NodeRow, body: Option<String>) -> PreparedMutation {
    storage
        .plan_update(
            key,
            node,
            None,
            None,
            None,
            None,
            body,
            None,
            None,
            vec![],
            serde_json::json!({}),
        )
        .unwrap()
}

fn assert_bound(s: &Storage, node: &NodeRow, issue: &IssueSource, detached: bool) {
    let binding = github::find(s.conn(), issue).unwrap().unwrap();
    assert_eq!(binding.node_id, node.id);
    assert_eq!(binding.detached, detached);
    assert_eq!(binding.source, Some(issue.clone()));
    github::verify(s, &binding).unwrap();
    assert_eq!(github::for_node(s.conn(), &node.id).unwrap(), Some(binding));
    let file = s.files().read(&node.path).unwrap();
    assert!(github::marked(&file).unwrap());
    assert_eq!(file.matches("\ngithubIssue:").count(), 1);
    assert!(file.contains("local notes"));
    for forbidden in [
        &issue.repository,
        &issue.repository_id,
        &issue.issue_id,
        &issue.content_hash,
        &format!("#{}", issue.number),
    ] {
        assert!(!file.contains(forbidden), "private metadata in Markdown");
    }
}

#[test]
fn link_and_inbox_creation_write_the_committed_story_children() {
    use omt_domain::markdown::{parse_node_file, path_for};

    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &fixed_clock());
    github::enable(s.conn()).unwrap();
    let epic = node_row(
        "EPIC-0001",
        "epic",
        "root",
        "open",
        "tickets/EPIC-0001-root/epic.md",
    );
    let story = node_row(
        "STORY-0001",
        "story",
        "story",
        "open",
        &path_for("story", "STORY-0001", "story", Some(&epic.path)),
    );
    execute_simple(&mut s, "epic", &epic, None, "epic notes");
    execute_simple(&mut s, "story", &story, Some(&epic), "story notes");
    let mut issue = source();
    for (i, command) in [(1, "link"), (2, "inbox")] {
        let mut node = ticket(i);
        node.title = issue.ticket_title();
        node.path = path_for("ticket", &node.id, &node.title, Some(&story.path));
        let mut plan = s
            .plan_create(command, &node, Some(&story), "local notes", true)
            .unwrap();
        github::attach(&s, &mut plan, &node, &issue, false).unwrap();
        if command == "inbox" {
            // The inbox confirmation embeds the ticket writes in a Run plan.
            let run = run_row("RUN-0001", "pending");
            let item = item_row(&run.id, &node.id, 0);
            let mut dispatch = s
                .plan_run_create("dispatch", &run, &[item], s.home_id().unwrap())
                .unwrap();
            dispatch.files = plan.files;
            dispatch.changes.extend(plan.changes);
            dispatch.events.extend(plan.events);
            plan = dispatch;
        }
        s.execute(&plan).unwrap();
        assert_bound(&s, &node, &issue, false);
        let parent = parse_node_file(&s.files().read(&story.path).unwrap()).unwrap();
        assert_eq!(parent.attrs.parent.as_deref(), Some(epic.id.as_str()));
        assert!(parent.body.contains("story notes"));
        assert!(parent
            .body
            .contains(&s.render_children_block_for(&story).unwrap()));
        assert_eq!(parent.body.matches(&format!("[{} ", node.id)).count(), 1);
        if command == "link" {
            // Existing ordinals may have gaps after siblings move away.
            store::insert_edge(s.conn(), &story.id, &node.id, 7).unwrap();
            issue.issue_id = "9007199254740994".into();
            issue.number += 1;
        }
    }
}

#[test]
fn explicit_opt_in_fences_old_readers_and_survives_restore() {
    let clock = fixed_clock();
    let (dir, home) = temp_home();
    let mut s = open_storage(&home, &clock);
    assert!(!github::enabled(s.conn()).unwrap());
    assert!(!github::protected(s.conn(), "TICKET-0001").unwrap());
    assert!(!github::protected_run(s.conn(), "RUN-0001").unwrap());
    assert!(github::find(s.conn(), &source()).unwrap().is_none());
    assert!(github::list(s.conn()).unwrap().is_empty());
    assert_eq!(store::get_user_version(s.conn()).unwrap(), 4);
    github::enable(s.conn()).unwrap();
    github::enable(s.conn()).unwrap();
    assert_eq!(store::get_user_version(s.conn()).unwrap(), 5);
    assert_eq!(
        store::get_meta(s.conn(), "schema_version")
            .unwrap()
            .as_deref(),
        Some("5")
    );
    assert_eq!(
        migrate::preflight_read_only(&home.join("omt.db")).unwrap(),
        migrate::DetectedVersion::Current
    );
    let n = ticket(1);
    s.execute(&create(&s, "create", &n, &source())).unwrap();
    store::rebuild(s.conn(), std::slice::from_ref(&n), &[], &[], &s.now_iso()).unwrap();
    let id = s.home_id().unwrap().to_owned();
    drop(s);
    let dest = dir.path().join("backup");
    backup::backup_home(&home, &dest, clock.as_ref()).unwrap();
    let restored = dir.path().join("restored");
    backup::restore_home(&dest, &restored).unwrap();
    let restored =
        Storage::open_checked(omt_storage::OpenConfig::new(restored), Some(&id), || Ok(()))
            .unwrap();
    assert_bound(&restored, &n, &source(), false);
}

#[test]
fn unknown_or_partial_schema_fails_closed() {
    for (enable, sql) in [
        (false, "PRAGMA user_version=5"),
        (true, "PRAGMA user_version=4"),
        (true, "DELETE FROM migrations_ledger WHERE version=51"),
        (true, "DROP TABLE github_bindings"),
        (
            true,
            "UPDATE meta SET value = '4' WHERE key = 'schema_version'",
        ),
    ] {
        let (_dir, home) = temp_home();
        let s = open_storage(&home, &fixed_clock());
        if enable {
            github::enable(s.conn()).unwrap();
        }
        s.conn().execute_batch(sql).unwrap();
        drop(s);
        expect_problem(
            migrate::preflight_read_only(&home.join("omt.db")),
            "SCHEMA_TOO_NEW",
        );
    }
}

#[test]
fn import_and_detach_recover_at_every_journal_boundary() {
    let clock = fixed_clock();
    let issue = source();
    let node = ticket(1);
    for detach in [false, true] {
        for phase in 0..7 {
            let (_dir, home) = temp_home();
            let mut s = open_storage(&home, &clock);
            github::enable(s.conn()).unwrap();
            if detach {
                s.execute(&create(&s, "seed", &node, &issue)).unwrap();
            }
            drop(s);
            let mut s = open_storage_armed(&home, &clock, FaultSchedule::at(phase));
            let plan = if detach {
                let mut p = update(&s, "op", &node, None);
                github::attach(&s, &mut p, &node, &issue, true).unwrap();
                p
            } else {
                create(&s, "op", &node, &issue)
            };
            assert_eq!(plan.step_count(), 7);
            expect_problem(s.execute(&plan), "IO");
            drop(s);
            let mut s = open_storage(&home, &clock);
            assert_bound(&s, &node, &issue, detach);
            s.execute(&plan).unwrap();
            assert_eq!(github::list(s.conn()).unwrap().len(), 1);
            assert_eq!(store::list_nodes(s.conn(), None, None).unwrap().len(), 1);
            assert!(store::list_runs(s.conn(), &[]).unwrap().is_empty());
        }
    }
}

#[test]
fn uniqueness_survives_stale_plans_location_reuse_and_transfer() {
    let clock = fixed_clock();
    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &clock);
    github::enable(s.conn()).unwrap();
    let issue = source();
    let n = ticket(1);
    let other = ticket(2);
    let stale = create(&s, "stale", &other, &issue);
    s.execute(&create(&s, "first", &n, &issue)).unwrap();
    expect_problem(s.execute(&stale), "CONFLICT");
    assert!(!home.join(&other.path).exists());
    let mut conflict = issue.clone();
    conflict.repository_id = "777888111".into();
    expect_problem(github::find(s.conn(), &conflict), "CONFLICT");
    conflict = issue.clone();
    conflict.issue_id = "7007199254740993".into();
    expect_problem(github::find(s.conn(), &conflict), "CONFLICT");
    conflict.repository_id = "777888111".into();
    conflict.repository = "acme/b".into();
    let mut attempt = update(&s, "forbidden", &n, None);
    expect_problem(
        github::attach(&s, &mut attempt, &n, &conflict, false),
        "CONFLICT",
    );
    s.execute(&create(&s, "other-repo", &other, &conflict))
        .unwrap();
    assert_bound(&s, &n, &issue, false);
    assert_bound(&s, &other, &conflict, false);
    assert_eq!(github::list(s.conn()).unwrap().len(), 2);
}

#[test]
fn link_refresh_detach_relink_and_confirmed_local_rewrite() {
    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &fixed_clock());
    github::enable(s.conn()).unwrap();
    let mut issue = source();
    let n = ticket(1);
    execute_simple(&mut s, "existing", &n, None, "local notes");
    let mut p = update(&s, "link", &n, None);
    github::attach(&s, &mut p, &n, &issue, false).unwrap();
    s.execute(&p).unwrap();
    expect_problem(
        github::release_detached(
            &s,
            &mut update(&s, "release", &n, None),
            &n,
            &s.files().hash_current(&n.path).unwrap().unwrap(),
        ),
        "CONFLICT",
    );
    s.execute(&update(&s, "edit", &n, Some("local notes edited".into())))
        .unwrap();
    issue.repository = "acme/renamed".into();
    issue.content_hash = "cd".repeat(32);
    for (key, detached) in [
        ("refresh", false),
        ("detach", true),
        ("relink", false),
        ("detach-2", true),
    ] {
        let mut p = update(&s, key, &n, None);
        github::attach(&s, &mut p, &n, &issue, detached).unwrap();
        s.execute(&p).unwrap();
        assert_bound(&s, &n, &issue, detached);
        assert!(s
            .files()
            .read(&n.path)
            .unwrap()
            .contains("local notes edited"));
        assert!(github::protected(s.conn(), &n.id).unwrap());
    }
    let reviewed = s.files().hash_current(&n.path).unwrap().unwrap();
    let mut p = update(&s, "local", &n, Some("approved local replacement".into()));
    // The release checks the planned preimage independently of the
    // currently matching file and marker on disk.
    let mut stale = p.clone();
    let omt_storage::FileOp::Write { before_sha, .. } = &mut stale.files[0] else {
        panic!("expected ticket write");
    };
    *before_sha = Some("ab".repeat(32));
    expect_problem(
        github::release_detached(&s, &mut stale, &n, &reviewed),
        "CONFLICT",
    );
    github::release_detached(&s, &mut p, &n, &reviewed).unwrap();
    s.execute(&p).unwrap();
    assert!(github::find(s.conn(), &issue).unwrap().is_none());
    assert!(!github::protected(s.conn(), &n.id).unwrap());
    let file = s.files().read(&n.path).unwrap();
    assert!(!file.contains("githubIssue"));
    assert!(file.contains("approved local replacement"));
}

#[test]
fn checkout_and_fresh_reindex_restore_only_a_guard_not_an_approval() {
    let clock = fixed_clock();
    let (_dir, home) = temp_home();
    let mut first = open_storage(&home, &clock);
    github::enable(first.conn()).unwrap();
    let n = ticket(1);
    let issue = source();
    first.execute(&create(&first, "first", &n, &issue)).unwrap();
    let original = first.files().read(&n.path).unwrap();
    for (already_indexed, bom, newline) in [
        (true, "", "\n"),
        (false, "", "\n"),
        (true, "", "\r\n"),
        (true, "\u{feff}", "\n"),
        (false, "\u{feff}", "\r\n"),
    ] {
        let original = format!("{bom}{}", original.replace('\n', newline));
        assert!(github::marked(&original).unwrap());
        let (_dir, home) = temp_home();
        let mut other = open_storage(&home, &clock);
        if already_indexed {
            execute_simple(&mut other, "local", &n, None, "local notes");
        }
        let mut conn = rusqlite::Connection::open(home.join("omt.db")).unwrap();
        other
            .files()
            .atomic_write(&n.path, &original, "checkout")
            .unwrap();
        if already_indexed {
            expect_problem(
                other.plan_update(
                    "strip",
                    &n,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    vec![],
                    serde_json::json!({}),
                ),
                "CONFLICT",
            );
        }
        let plan = reindex::dry_run(&conn, other.files()).unwrap();
        assert!(!plan.is_empty());
        assert!(plan.conflicts.is_empty());
        assert_eq!(plan.github_markers.len(), 1);
        assert_eq!(store::get_user_version(&conn).unwrap(), 4);
        other
            .files()
            .atomic_write(
                &n.path,
                &original.replace("v1:linked:", "v1:detached:"),
                "drift",
            )
            .unwrap();
        expect_problem(
            reindex::execute(&mut conn, other.files(), &plan, clock.as_ref()),
            "REINDEX_REQUIRED",
        );
        assert_eq!(store::get_user_version(&conn).unwrap(), 4);
        other
            .files()
            .atomic_write(&n.path, &original, "restore")
            .unwrap();
        reindex::execute(&mut conn, other.files(), &plan, clock.as_ref()).unwrap();
        assert!(reindex::dry_run(&conn, other.files()).unwrap().is_empty());
        assert_eq!(store::get_user_version(&conn).unwrap(), 5);
        let restored = github::find(&conn, &issue).unwrap().unwrap();
        assert_eq!(restored.node_id, n.id);
        assert!(restored.source.is_none());
        assert!(github::protected(&conn, &n.id).unwrap());
        github::verify(&other, &restored).unwrap();
        assert!(store::list_runs(&conn, &[]).unwrap().is_empty());
        assert_eq!(
            conn.query_row("SELECT count(*) FROM leases", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        // Recovery leaves the checkout bytes untouched. The next ordinary
        // rewrite must compare the raw file hash and keep exactly one marker.
        assert_eq!(other.files().read(&n.path).unwrap(), original);
        let edit = update(&other, "edit", &n, None);
        assert!(matches!(&edit.files[0],
            FileOp::Write { before_sha: Some(hash), .. } if *hash == sha256_hex(&original)
        ));
        other.execute(&edit).unwrap();
        let rewritten = other.files().read(&n.path).unwrap();
        assert_eq!(rewritten.matches("githubIssue:").count(), 1);
        assert!(rewritten.contains(&format!("---\n\nlocal notes{newline}")));
        github::verify(&other, &restored).unwrap();

        let mut p = update(&other, "explicit-relink", &n, None);
        github::attach(&other, &mut p, &n, &issue, false).unwrap();
        other.execute(&p).unwrap();
        assert_bound(&other, &n, &issue, false);
    }
}

#[test]
fn checkout_marker_validation_is_limited_to_frontmatter() {
    let marker = format!(
        "githubIssue: v1:linked:{}:{}",
        "0".repeat(64),
        "1".repeat(64)
    );
    let header = "\u{feff}---\r\nid: TICKET-0001\r\ntype: ticket\r\n";
    assert!(!github::marked(&format!("{header}---\r\n{marker}")).unwrap());
    for invalid in [
        marker.replace("v1:", "v2:"),
        format!("{marker}\r\n{marker}"),
    ] {
        expect_problem(
            github::marked(&format!("{header}{invalid}\r\n---\r\n")),
            "CONFLICT",
        );
    }
}

#[test]
fn missing_and_tampered_markers_do_not_free_or_replace_reservations() {
    let clock = fixed_clock();
    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &clock);
    github::enable(s.conn()).unwrap();
    let issue = source();
    let n = ticket(1);
    s.execute(&create(&s, "seed", &n, &issue)).unwrap();
    let original = s.files().read(&n.path).unwrap();
    let marker = original
        .lines()
        .find(|l| l.starts_with("githubIssue: "))
        .unwrap();
    let mut conn = rusqlite::Connection::open(home.join("omt.db")).unwrap();
    let binding = github::find(&conn, &issue).unwrap().unwrap();
    let empty_plan = reindex::dry_run(&conn, s.files()).unwrap();
    assert!(empty_plan.is_empty());
    for edit in [
        original.replace(marker, ""),
        original.replace(marker, &format!("{marker}\n{marker}")),
        original.replace("v1:linked:", "v1:detached:"),
        original.replace("v1:linked:", "v2:linked:"),
    ] {
        s.files().atomic_write(&n.path, &edit, "edit").unwrap();
        expect_problem(github::verify(&s, &binding), "CONFLICT");
        assert!(!reindex::dry_run(&conn, s.files())
            .unwrap()
            .conflicts
            .is_empty());
        expect_problem(
            reindex::execute(&mut conn, s.files(), &empty_plan, clock.as_ref()),
            "REINDEX_REQUIRED",
        );
        let p = update(&s, "deny", &n, None);
        expect_problem(s.execute(&p), "CONFLICT");
        assert_eq!(s.files().read(&n.path).unwrap(), edit);
    }
    std::fs::remove_file(home.join(&n.path)).unwrap();
    expect_problem(github::verify(&s, &binding), "CONFLICT");
    let plan = reindex::dry_run(&conn, s.files()).unwrap();
    assert_eq!(plan.quarantines.len(), 1);
    reindex::execute(&mut conn, s.files(), &plan, clock.as_ref()).unwrap();
    assert_eq!(github::find(&conn, &issue).unwrap(), Some(binding.clone()));
    expect_problem(github::verify(&s, &binding), "CONFLICT");
    assert!(store::get_node(&conn, &n.id).unwrap().is_none());
    let mut replacement = s
        .plan_create("try-again", &ticket(2), None, "notes", true)
        .unwrap();
    expect_problem(
        github::attach(&s, &mut replacement, &ticket(2), &issue, false),
        "CONFLICT",
    );
    s.files()
        .atomic_write(&n.path, &original, "resurrect")
        .unwrap();
    assert!(!reindex::dry_run(&conn, s.files())
        .unwrap()
        .conflicts
        .is_empty());
}

#[test]
fn child_and_run_guards_follow_the_parent_and_markers_survive_moves() {
    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &fixed_clock());
    github::enable(s.conn()).unwrap();
    let mut one = ticket(1);
    let two = ticket(2);
    let issue = source();
    s.execute(&create(&s, "seed", &one, &issue)).unwrap();
    execute_simple(&mut s, "free", &two, None, "other");
    let path = |parent: &NodeRow| {
        omt_domain::markdown::path_for("subticket", "SUBTICKET-0001", "work", Some(&parent.path))
    };
    let child = node_row("SUBTICKET-0001", "subticket", "work", "open", &path(&one));
    execute_simple(&mut s, "child", &child, Some(&one), "child notes");
    assert_bound(&s, &one, &issue, false);
    assert!(github::protected(s.conn(), &child.id).unwrap());
    assert!(!github::protected(s.conn(), &two.id).unwrap());
    for (run, node) in [("RUN-0001", &one), ("RUN-0002", &child), ("RUN-0003", &two)] {
        store::insert_run(s.conn(), &run_row(run, "running")).unwrap();
        store::insert_run_item(s.conn(), &item_row(run, &node.id, 0)).unwrap();
    }
    assert!(github::protected_run(s.conn(), "RUN-0001").unwrap());
    assert!(github::protected_run(s.conn(), "RUN-0002").unwrap());
    assert!(!github::protected_run(s.conn(), "RUN-0003").unwrap());
    let plan = s
        .plan_move(
            "move-child",
            &child,
            &two,
            Some(&one),
            std::slice::from_ref(&child),
            &|_| Some(path(&two)),
            vec![],
        )
        .unwrap();
    s.execute(&plan).unwrap();
    assert_bound(&s, &one, &issue, false);
    assert!(!github::protected(s.conn(), &child.id).unwrap());
    assert!(!github::protected_run(s.conn(), "RUN-0002").unwrap());
    let story = node_row(
        "STORY-0001",
        "story",
        "story",
        "open",
        "tickets/STORY-0001-story/story.md",
    );
    execute_simple(&mut s, "story", &story, None, "story");
    let dest = omt_domain::markdown::path_for("ticket", &one.id, "local", Some(&story.path));
    let plan = s
        .plan_move(
            "move-ticket",
            &one,
            &story,
            None,
            std::slice::from_ref(&one),
            &|_| Some(dest.clone()),
            vec![],
        )
        .unwrap();
    s.execute(&plan).unwrap();
    one.path = dest;
    assert_bound(&s, &one, &issue, false);
}

#[test]
fn unindexed_marker_and_pending_journal_cannot_be_bypassed_by_another_import() {
    let clock = fixed_clock();
    let (_dir, home) = temp_home();
    let mut s = open_storage(&home, &clock);
    github::enable(s.conn()).unwrap();
    let issue = source();
    s.execute(&create(&s, "seed", &ticket(1), &issue)).unwrap();
    let (_dir2, second) = temp_home();
    let mut target = open_storage(&second, &clock);
    github::enable(target.conn()).unwrap();
    let p = create(&target, "other", &ticket(2), &issue);
    target
        .files()
        .atomic_write(
            &ticket(1).path,
            &s.files().read(&ticket(1).path).unwrap(),
            "checkout",
        )
        .unwrap();
    expect_problem(target.execute(&p), "REINDEX_REQUIRED");
    assert!(!second.join(ticket(2).path).exists());
    let (_dir3, third) = temp_home();
    let mut target = open_storage_armed(&third, &clock, FaultSchedule::at(0));
    github::enable(target.conn()).unwrap();
    let first = create(&target, "first", &ticket(1), &issue);
    let second = create(&target, "second", &ticket(2), &issue);
    expect_problem(target.execute(&first), "IO");
    expect_problem(target.execute(&second), "CONFLICT");
    drop(target);
    let target = open_storage(&third, &clock);
    assert_bound(&target, &ticket(1), &issue, false);
    assert!(!third.join(ticket(2).path).exists());
}
