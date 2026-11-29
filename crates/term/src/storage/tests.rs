use super::*;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use loupe_core::model::{Agent, Shelf, ThreadStorage};

const WAIT: Duration = Duration::from_secs(5);

fn agent(id: &str, project_id: &str, root: &Path, worktree: Option<&Path>) -> Agent {
    Agent {
        id: id.into(),
        title: format!("Thread {id}"),
        thread_id: id.into(),
        project: "Same title".into(),
        cwd: worktree.unwrap_or(root).to_str().unwrap().into(),
        storage: Some(ThreadStorage {
            project_id: project_id.into(),
            project_root: Some(root.to_str().unwrap().into()),
            worktree: worktree.map(|path| path.to_str().unwrap().into()),
        }),
        ..Agent::default()
    }
}

#[test]
fn owned_input_uses_local_thread_identity_and_only_explicit_worktrees() {
    let root = std::env::temp_dir();
    let main = Arc::new(agent("main", "one", &root.join("project"), None));
    let worktree = root.join("worktrees/child");
    let mut child = agent("child", "two", &root.join("other"), Some(&worktree));
    child.kind = "subagent".into();
    child.parent = Some("main".into());
    child.shelf = Some(Shelf {
        settled: true,
        ..Shelf::default()
    });
    let mut remote = agent("remote", "untrusted", &root, Some(&root.join("remote")));
    remote.remote = Some(loupe_core::model::AgentRemote::from_value(&serde_json::json!({"environmentId": "another-host", "threadId": "child"})));
    let input = StorageSource::Unavailable.input(&Snapshot {
        agents: vec![Arc::clone(&main), Arc::new(child), Arc::new(remote), main],
        ..Snapshot::default()
    });
    assert_eq!(
        input
            .projects
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert_eq!(
        input.threads.keys().map(String::as_str).collect::<Vec<_>>(),
        ["child", "main"]
    );
    assert_eq!(
        input.projects["one"].root.as_deref(),
        Some(root.join("project").as_path())
    );
    assert_eq!(input.threads["main"].worktree, None);
    assert_eq!(
        input.threads["child"].worktree.as_deref(),
        Some(worktree.as_path())
    );
    assert!(input.threads["child"].settled);
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn default_roots_follow_t3_home_and_platform_temp_rules() {
    let scratch = std::env::temp_dir();
    let data = scratch.join(".t3");
    let db = data.join("userdata").join("statev2.sqlite");
    let temp = scratch.join("temps");
    let source = disk_source(
        &db,
        None,
        Some(scratch.as_os_str()),
        Some(&scratch),
        temp.clone(),
        42,
    );
    assert_eq!(
        source,
        StorageSource::Disk(ScanRoots {
            worktrees: data.join("worktrees"),
            temp: temp.clone(),
            uid: 42
        })
    );

    let db = Path::new("custom").join("userdata").join("statev2.sqlite");
    let source = disk_source(
        &db,
        Some(OsStr::new("custom")),
        Some(scratch.as_os_str()),
        Some(&scratch),
        temp.clone(),
        42,
    );
    assert_eq!(
        source,
        StorageSource::Disk(ScanRoots {
            worktrees: scratch.join("custom").join("worktrees"),
            temp: temp.clone(),
            uid: 42
        })
    );
    let mismatched = disk_source(
        &db,
        Some(OsStr::new("other")),
        Some(scratch.as_os_str()),
        Some(&scratch),
        temp.clone(),
        42,
    );
    assert_eq!(mismatched, StorageSource::Unavailable);

    #[cfg(target_os = "linux")]
    {
        assert_eq!(
            unix_temp_dir([Some(temp.as_os_str()), Some(scratch.as_os_str()), None]),
            temp
        );
        assert_eq!(
            unix_temp_dir([
                Some(OsStr::new("")),
                Some(temp.as_os_str()),
                Some(scratch.as_os_str())
            ]),
            temp
        );
        assert_eq!(unix_temp_dir([None, None, Some(temp.as_os_str())]), temp);
    }

    #[cfg(windows)]
    {
        assert_eq!(
            windows_temp_dir([Some(temp.as_os_str()), Some(scratch.as_os_str()), None, None]),
            temp
        );
        assert_eq!(
            windows_temp_dir([
                Some(OsStr::new("")),
                Some(temp.as_os_str()),
                Some(scratch.as_os_str()),
                None
            ]),
            temp
        );
        assert_eq!(
            windows_temp_dir([None, None, Some(scratch.as_os_str()), None]),
            scratch.join("temp")
        );
        assert_eq!(
            windows_temp_dir([None, None, Some(OsStr::new("")), Some(scratch.as_os_str())]),
            scratch.join("temp")
        );
    }
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn explicit_db_needs_opt_in_to_scan_even_with_a_managed_looking_layout() {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let scratch =
        Scratch(std::env::temp_dir().join(format!("storage-adapter-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&scratch.0);
    std::fs::create_dir(&scratch.0).unwrap();
    let worktrees = scratch.0.join("worktrees");
    let checkout = worktrees.join("checkout");
    // Also place a linked-worktree marker in a known project root inside the managed
    // area. The fallback cwd must never make that checkout eligible for a scan.
    let project = worktrees.join("project");
    let temp = scratch.0.join("temp");
    #[cfg(target_os = "linux")]
    let claude = temp.join("claude-42");
    #[cfg(windows)]
    let claude = temp.join("claude");
    for dir in [&checkout, &project, &claude] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(".git"), "synthetic").unwrap();
    }
    let db = Database::Path {
        path: scratch.0.join("userdata/statev2.sqlite"),
        origin: Origin::Db,
    };
    let snapshot = Snapshot {
        agents: vec![
            Arc::new(agent("fallback", "p", &project, None)),
            Arc::new(agent("checkout", "p", &project, Some(&checkout))),
        ],
        ..Snapshot::default()
    };
    let automatic = StorageSource::for_database(&db);
    assert_eq!(automatic, StorageSource::Unavailable);
    assert_eq!(
        automatic.input(&snapshot).scan(|| false).unwrap(),
        Inventory::default()
    );

    let synthetic = StorageSource::Disk(ScanRoots {
        worktrees,
        temp,
        uid: 42,
    });
    let (wake, ready) = mpsc::channel();
    let mut worker = StorageWorker::new(move || {
        let _ = wake.send(());
    })
    .unwrap();
    worker.request(synthetic.input(&snapshot));
    ready.recv_timeout(WAIT).unwrap();
    assert!(worker.poll());
    let ScanState::Ready(result) = worker.state() else {
        panic!("inventory not ready")
    };
    assert_eq!(result.worktrees, Coverage::Complete);
    assert_eq!(result.claude, Coverage::Complete);
    assert_eq!(result.folders.len(), 1);
    assert_eq!(result.folders[0].path, checkout);
    assert_eq!(
        result.folders[0].owner,
        Owner::Thread {
            id: "checkout".into(),
            settled: false
        }
    );
    assert_eq!(result.threads["fallback"], Usage::default());
    // The scratch folder has no database beside its worktrees: the facts read fails and the
    // walk still completes.
    assert_eq!(result.facts, Facts::Failed);
}

#[test]
fn roots_name_t3s_data_folder_and_database() {
    let roots = ScanRoots {
        worktrees: PathBuf::from("/synthetic/t3/worktrees"),
        temp: PathBuf::from("/synthetic/tmp"),
        uid: 7,
    };
    assert_eq!(roots.data_folder(), Path::new("/synthetic/t3"));
    assert_eq!(roots.database(), Path::new("/synthetic/t3/userdata/statev2.sqlite"));
}

#[test]
fn demo_scan_carries_made_up_cleanup_folders_and_facts() {
    let base = 1_794_484_800_000.;
    let snapshot = loupe_core::demo::snapshot(base, base).unwrap();
    let scanned = StorageSource::Demo.input(&snapshot).scan_all(|| false).unwrap();
    assert_eq!(scanned.facts, Facts::Demo);
    for (name, project, ..) in cleanup_rules::DEMO_FOLDERS {
        let folder = scanned
            .folders
            .iter()
            .find(|f| f.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(folder.owner, Owner::Missing);
        assert_eq!(folder.project_id.as_deref(), *project, "{name}");
    }
    assert_eq!(
        scanned.total.total_bytes(),
        scanned.projects.values().map(|u| u.total_bytes()).sum::<u64>() + scanned.other.total_bytes()
    );
}

#[test]
fn demo_inventory_is_repeatable_and_has_no_disk_roots() {
    let base = 1_794_484_800_000.;
    let source = StorageSource::for_database(&Database::Demo);
    assert_eq!(source, StorageSource::Demo);
    let a = loupe_core::demo::snapshot(base, base).unwrap();
    let b = loupe_core::demo::snapshot(base + 5_000., base).unwrap();
    let first = source.input(&a);
    assert_eq!(first, source.input(&b));
    let result = first.scan(|| false).unwrap();
    assert_eq!(result, source.input(&b).scan(|| false).unwrap());
    assert!(result.threads["demo-checkout"].total_bytes() > 0);
    assert_eq!(
        result.total.total_bytes(),
        result
            .projects
            .values()
            .map(|u| u.total_bytes())
            .sum::<u64>()
            + result.other.total_bytes()
    );
    assert_eq!(first.scan(|| true), Err(Cancelled));
}

#[test]
fn worker_replaces_pending_input_and_never_publishes_a_stale_completion() {
    let (wake, ready) = mpsc::channel();
    let (started, starts) = mpsc::channel();
    let (release, unblocked) = mpsc::channel();
    let mut worker = StorageWorker::start(
        move || {
            let _ = wake.send(());
        },
        move |input, cancelled| {
            let path = input.threads["t"].worktree.clone().unwrap();
            started.send(path.clone()).unwrap();
            unblocked.recv_timeout(WAIT).unwrap();
            // An old syscall can return success even after cancellation.
            Ok(Inventory {
                total: Usage {
                    worktree_bytes: if cancelled() { 91 } else { 42 },
                    ..Usage::default()
                },
                ..Inventory::default()
            })
        },
    )
    .unwrap();
    let base = std::env::temp_dir();
    let input = |name: &str| {
        StorageSource::Unavailable.input(&Snapshot {
            agents: vec![Arc::new(agent("t", "p", &base, Some(&base.join(name))))],
            ..Snapshot::default()
        })
    };
    worker.request(input("old"));
    assert_eq!(starts.recv_timeout(WAIT).unwrap(), base.join("old"));
    worker.request(input("same-view-new-worktree"));
    worker.rescan(input("same-view-new-worktree"));
    worker.request(input("latest"));
    worker.request(input("latest"));
    assert!(matches!(worker.state(), ScanState::Scanning));
    release.send(()).unwrap();
    assert_eq!(starts.recv_timeout(WAIT).unwrap(), base.join("latest"));
    worker.request(input("latest"));
    assert!(!worker.poll());
    assert!(ready.try_recv().is_err());
    release.send(()).unwrap();
    ready.recv_timeout(WAIT).unwrap();
    assert!(worker.poll());
    let ScanState::Ready(result) = worker.state() else {
        panic!("inventory not ready")
    };
    assert_eq!(result.total.worktree_bytes, 42);
    assert_eq!(worker.input(), Some(&input("latest")));
    worker.request(input("latest"));
    assert!(matches!(worker.state(), ScanState::Ready(_)));
    worker.rescan(input("latest"));
    assert_eq!(starts.recv_timeout(WAIT).unwrap(), base.join("latest"));
    release.send(()).unwrap();
    ready.recv_timeout(WAIT).unwrap();
    worker.cancel(); // Cancel even a completed but unpolled result.
    assert!(!worker.poll());
    assert!(matches!(worker.state(), ScanState::Idle));
    assert!(worker.input().is_none());
}

#[test]
fn a_cancelled_rescan_does_not_replace_or_publish_the_last_completion() {
    use super::{Commit, Decision, Session};
    use std::time::Instant;
    use loupe_core::storage::Coverage;

    let base = std::env::temp_dir();
    let input = StorageSource::Unavailable.input(&Snapshot {
        agents: vec![Arc::new(agent("t", "p", &base, Some(&base.join("tree"))))],
        ..Snapshot::default()
    });
    let now = Instant::now();
    let mut session = Session::new(super::reentry::FRESH_FOR);
    let finished = Inventory {
        worktrees: Coverage::Complete,
        claude: Coverage::Complete,
        total: Usage {
            worktree_bytes: 10,
            ..Usage::default()
        },
        ..Inventory::default()
    };
    assert_eq!(session.commit(&input, &finished, now, 50), Commit::Fresh);

    let (release, unblocked) = mpsc::channel();
    let mut worker = StorageWorker::start(
        || {},
        move |_, cancelled| {
            unblocked.recv_timeout(WAIT).unwrap();
            if cancelled() {
                return Err(Cancelled);
            }
            Ok(Inventory {
                worktrees: Coverage::Complete,
                claude: Coverage::Complete,
                total: Usage {
                    worktree_bytes: 99,
                    ..Usage::default()
                },
                ..Inventory::default()
            })
        },
    )
    .unwrap();
    worker.rescan(input.clone());
    worker.cancel();
    release.send(()).unwrap();
    assert!(!worker.poll());
    assert!(matches!(worker.state(), ScanState::Idle));
    match session.decide(&input, now, false) {
        Decision::Keep { inventory, .. } => assert_eq!(inventory.total.worktree_bytes, 10),
        other => panic!("cancellation must keep the last completion, got {other:?}"),
    }
}

#[test]
fn dropping_worker_cancels_without_waiting_for_the_active_scan() {
    let (started, starts) = mpsc::channel();
    let (release, unblocked) = mpsc::channel();
    let (cancelled, stopped) = mpsc::channel();
    let mut worker = StorageWorker::start(
        || {},
        move |_, is_cancelled| {
            started.send(()).unwrap();
            unblocked.recv_timeout(WAIT).unwrap();
            cancelled.send(is_cancelled()).unwrap();
            Err::<Inventory, _>(Cancelled)
        },
    )
    .unwrap();
    worker.request(StorageSource::Unavailable.input(&Snapshot::default()));
    starts.recv_timeout(WAIT).unwrap();
    drop(worker);
    release.send(()).unwrap();
    assert!(stopped.recv_timeout(WAIT).unwrap());
    assert_eq!(
        stopped.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn storage_screen_renders_demo_and_synthetic_database_inventory() {
    use loupe_core::{
        headroom,
        model::State,
        source,
        storage_view::{
            StorageView, adapter,
            data::{Inventory as ViewInventory, Scan, ThreadState, VolumePath},
        },
        terminal::Palette,
    };
    use rusqlite::Connection;
    use serde_json::json;

    // 1. Demo mode end-to-end: StorageSource::Demo -> worker -> StorageView render.
    let now = 1_794_484_800_000.;
    let demo_snap = loupe_core::demo::snapshot(now, now).unwrap();
    let demo_source = StorageSource::for_database(&Database::Demo);
    let demo_input = demo_source.input(&demo_snap);
    let (wake_tx, wake_rx) = mpsc::channel();
    let mut worker = StorageWorker::new(move || {
        let _ = wake_tx.send(());
    })
    .unwrap();
    worker.request(demo_input.clone());
    wake_rx.recv_timeout(WAIT).unwrap();
    assert!(worker.poll());
    let ScanState::Ready(demo_inv) = worker.state() else {
        panic!("demo inventory not ready");
    };
    assert_eq!(demo_inv.worktrees, Coverage::Complete);
    assert_eq!(demo_inv.claude, Coverage::Complete);
    let demo_projects: Vec<_> = demo_input
        .projects
        .iter()
        .map(|(id, p)| adapter::ProjectMetadata {
            id,
            title: &p.title,
        })
        .collect();
    let demo_threads: Vec<_> = demo_input
        .threads
        .iter()
        .map(|(id, t)| adapter::ThreadMetadata {
            id,
            title: &t.title,
            state: if t.settled {
                ThreadState::Settled
            } else {
                ThreadState::Quiet
            },
            age: None,
        })
        .collect();
    let demo_display = adapter::convert(
        demo_inv,
        &demo_projects,
        &demo_threads,
        vec![VolumePath {
            label: "sample".into(),
            volume: Some(headroom::Volume {
                device: 0,
                available_bytes: 120_000_000_000,
                total_bytes: 500_000_000_000,
                is_tmpfs: Some(false),
            }),
        }],
        None,
        Scan::Finished {
            folders: demo_inv.folders.len(),
            incomplete: 0,
            elapsed: None,
            finished_at: None,
        },
    );
    let demo_state = State::new(demo_snap);
    let mut view = StorageView::default();
    let demo_canvas = view.render(&demo_display, &demo_state, 100, 30, &Palette::fallback());
    let demo_rows: Vec<String> = (0..30).map(|y| demo_canvas.row_text(y)).collect();
    let demo_text = demo_rows.join("\n");
    assert!(demo_text.contains("VOLUMES"), "{demo_text}");
    assert!(demo_text.contains("demo data"), "{demo_text}");
    assert!(demo_text.contains("free of"), "{demo_text}");
    assert!(demo_text.contains("BY PROJECT"), "{demo_text}");

    // 2. Synthetic T3 SQLite database + real scratch filesystem tree.
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(
        std::env::temp_dir().join(format!("loupe-storage-screen-{}", std::process::id())),
    );
    let _ = std::fs::remove_dir_all(&scratch.0);
    let t3_home = scratch.0.join("t3home");
    let userdata = t3_home.join("userdata");
    let worktrees = t3_home.join("worktrees");
    let project_root = scratch.0.join("checkout").join("demo-repo");
    let active_wt = worktrees.join("demo-repo").join("feat-active");
    let target_dir = active_wt.join("target");
    let temp = scratch.0.join("temp");
    #[cfg(target_os = "linux")]
    let claude_dir = temp.join("claude-42");
    #[cfg(windows)]
    let claude_dir = temp.join("claude");
    let encoded_active: String = active_wt
        .to_str()
        .unwrap()
        .encode_utf16()
        .map(|u| match u {
            48..=57 | 65..=90 | 97..=122 => char::from_u32(u32::from(u)).unwrap(),
            _ => '-',
        })
        .collect();
    let session_dir = claude_dir
        .join(&encoded_active)
        .join("11111111-1111-4111-8111-111111111111")
        .join("scratchpad");
    for dir in [&userdata, &project_root, &target_dir, &session_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(active_wt.join("main.rs"), vec![b'a'; 16 * 1024]).unwrap();
    std::fs::write(target_dir.join("build.bin"), vec![b'b'; 64 * 1024]).unwrap();
    std::fs::write(session_dir.join("notes.txt"), vec![b'c'; 8 * 1024]).unwrap();

    let db_path = userdata.join("statev2.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(include_str!("../../../../checks/fixtures/t3-schema.sql"))
        .unwrap();
    conn.execute(
        "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES('proj-1','Demo Repo',?,'[]','','')",
        [project_root.to_str().unwrap()],
    )
    .unwrap();
    let payload = json!({
        "id": "thread-1",
        "projectId": "proj-1",
        "title": "Build storage port",
        "worktreePath": active_wt.to_str().unwrap(),
    })
    .to_string();
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json) VALUES('thread-1','proj-1','Build storage port','claude','full-access','default','','',?)",
        [payload],
    )
    .unwrap();
    drop(conn);

    let snap = source::snapshot(&db_path, now).unwrap();
    let disk = disk_source(
        &db_path,
        Some(t3_home.as_os_str()),
        Some(scratch.0.as_os_str()),
        Some(&scratch.0),
        temp.clone(),
        42,
    );
    let StorageSource::Disk(ref roots) = disk else {
        panic!("expected Disk source, got {disk:?}");
    };
    let volumes = headroom::sample(
        &roots.worktrees,
        [active_wt.as_path()],
        &roots.temp,
    );
    assert!(!volumes.is_empty(), "headroom::sample must return local volume");
    assert!(volumes[0].volume.total_bytes > 0);

    let live_input = disk.input(&snap);
    worker.rescan(live_input.clone());
    wake_rx.recv_timeout(WAIT).unwrap();
    assert!(worker.poll());
    let ScanState::Ready(live_inv) = worker.state() else {
        panic!("live inventory not ready");
    };
    assert_eq!(live_inv.worktrees, Coverage::Complete);
    assert_eq!(live_inv.claude, Coverage::Complete);
    assert!(live_inv.threads["thread-1"].worktree_bytes >= 80 * 1024);
    assert!(live_inv.threads["thread-1"].dependency_bytes >= 64 * 1024);
    assert!(live_inv.threads["thread-1"].scratch_bytes >= 8 * 1024);

    let live_projects: Vec<_> = live_input
        .projects
        .iter()
        .map(|(id, p)| adapter::ProjectMetadata {
            id,
            title: &p.title,
        })
        .collect();
    let live_threads: Vec<_> = live_input
        .threads
        .iter()
        .map(|(id, t)| adapter::ThreadMetadata {
            id,
            title: &t.title,
            state: ThreadState::Quiet,
            age: None,
        })
        .collect();
    let worktree_volumes: Vec<_> = volumes
        .iter()
        .filter(|v| v.worktrees)
        .map(|v| VolumePath {
            label: v.worktree_mount.clone(),
            volume: Some(v.volume.clone()),
        })
        .collect();
    let temp_volume = volumes.iter().find(|v| v.temporary).map(|v| VolumePath {
        label: v.temp_mount.clone(),
        volume: Some(v.volume.clone()),
    });
    let live_display: ViewInventory = adapter::convert(
        live_inv,
        &live_projects,
        &live_threads,
        worktree_volumes,
        temp_volume,
        Scan::Finished {
            folders: live_inv.folders.len(),
            incomplete: 0,
            elapsed: None,
            finished_at: None,
        },
    );
    let mut live_state = State::new(snap);
    live_state.demo = false;
    live_state.headroom = volumes;
    let mut live_view = StorageView::default();
    let live_canvas = live_view.render(&live_display, &live_state, 120, 32, &Palette::fallback());
    let live_text = (0..32)
        .map(|y| live_canvas.row_text(y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(live_text.contains("VOLUMES"), "{live_text}");
    assert!(live_text.contains("worktrees + temp"), "{live_text}");
    assert!(live_text.contains("free of"), "{live_text}");
    assert!(live_text.contains("Demo Repo"), "{live_text}");
    assert!(live_text.contains("Build storage port"), "{live_text}");
    assert!(!live_text.contains("Headroom unavailable"), "{live_text}");
}
