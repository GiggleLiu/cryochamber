use super::*;

fn state(pid: Option<u32>, instance_id: Option<&str>) -> CryoState {
    CryoState {
        session_number: 1,
        pid,
        agent_override: None,
        max_session_duration_override: None,
        instance_id: instance_id.map(str::to_string),
        run_id: None,
        session_active: false,
        previous_session_crashed: false,
    }
}

#[test]
fn restarted_state_requires_pid_or_instance_change() {
    let before = state(Some(10), Some("old"));

    assert!(!restarted_state(
        Some(&before),
        &state(Some(10), Some("old"))
    ));
    assert!(restarted_state(
        Some(&before),
        &state(Some(11), Some("old"))
    ));
    assert!(restarted_state(
        Some(&before),
        &state(Some(10), Some("new"))
    ));
}

#[test]
fn restarted_state_accepts_any_live_state_when_no_baseline_exists() {
    assert!(restarted_state(None, &state(Some(10), Some("new"))));
}

#[test]
fn stop_chamber_leaves_locked_but_unresponsive_pid_untouched() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // A real, live process with no cryo daemon answering on the socket is the
    // reboot / PID-reuse "stale" case. stop_chamber must NOT signal that PID
    // (it may now belong to an unrelated process) but must still null the pid.
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = child.id();

    let st = CryoState {
        session_number: 2,
        pid: Some(pid),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("stale".into()),
        run_id: None,
        session_active: true,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(dir.path()), &st).unwrap();

    stop_chamber(dir.path()).unwrap();

    // If the fix were wrong and stop_chamber terminated the PID, the child would
    // have exited. `try_wait` reaps and reports it regardless of zombie state.
    let exited = child.try_wait().unwrap().is_some();
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        !exited,
        "stop_chamber must not terminate a locked-but-unresponsive (stale) PID"
    );

    let after = state::load_state(&state::state_path(dir.path()))
        .unwrap()
        .unwrap();
    assert!(
        after.pid.is_none(),
        "stop_chamber should still null the stale pid"
    );
}

#[test]
fn archive_runtime_moves_calls_directory_into_history() {
    let dir = tempfile::tempdir().unwrap();
    let calls_dir = dir.path().join("calls");
    std::fs::create_dir_all(&calls_dir).unwrap();
    std::fs::write(calls_dir.join("2026-12-13_alice_abc.md"), "# Transcript\n").unwrap();

    let archive = archive_runtime(dir.path()).unwrap();

    assert!(
        !calls_dir.exists(),
        "live calls/ directory should be moved into archive on reset"
    );
    assert!(archive
        .join("calls")
        .join("2026-12-13_alice_abc.md")
        .is_file());
}

#[test]
fn prepare_start_refuses_when_daemon_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cryo.toml"), "agent = \"claude\"\n").unwrap();
    std::fs::write(dir.path().join("plan.md"), "# Plan\n").unwrap();
    let _held =
        crate::persistence::FileLock::lock_exclusive(&daemon_lock_path(dir.path())).unwrap();

    let err = prepare_start(dir.path(), StartOptions::default()).unwrap_err();
    assert!(err.to_string().contains("already running"), "{err}");
}

#[test]
fn stop_chamber_refuses_to_clear_pid_when_daemon_lock_is_held_and_ipc_unreachable() {
    let dir = tempfile::tempdir().unwrap();
    let _held =
        crate::persistence::FileLock::lock_exclusive(&daemon_lock_path(dir.path())).unwrap();
    let st = state(Some(std::process::id()), Some("live-daemon"));
    state::save_state(&state::state_path(dir.path()), &st).unwrap();

    let err = stop_chamber(dir.path()).unwrap_err();
    assert!(err.to_string().contains(".daemon.lock"), "{err}");

    let after = state::load_state(&state::state_path(dir.path()))
        .unwrap()
        .unwrap();
    assert_eq!(
        after.pid,
        Some(std::process::id()),
        "timer.json PID must remain untouched when daemon liveness is uncertain"
    );
}

#[test]
fn round50_p2_6_save_state_and_launch_daemon_direct_spawn_and_concurrent_lock() {
    use crate::test_support::EnvVarGuard;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let data_home = tmp.path().join("data");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&data_home).unwrap();

    let _env = EnvVarGuard::set_paths(&[
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("XDG_DATA_HOME", &data_home),
    ]);

    let missing_exe = tmp.path().join("definitely-missing-cryo-exe");
    let replacement = CryoState {
        session_number: 0,
        pid: None,
        agent_override: None,
        max_session_duration_override: None,
        instance_id: None,
        run_id: Some("new-run".into()),
        session_active: false,
        previous_session_crashed: false,
    };

    let init_chamber = |d: &std::path::Path| {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(d.join("plan.md"), "# Plan\n").unwrap();
    };

    // 1. Direct-spawn failure restores existing timer.json byte-for-byte.
    let dir_existing = tmp.path().join("chamber-existing");
    init_chamber(&dir_existing);
    let timer_existing = state::state_path(&dir_existing);
    let orig_bytes = br#"{"session_number":7,"pid":null,"agent_override":"keep-me","max_session_duration_override":90,"instance_id":null,"run_id":"orig-7","session_active":false,"previous_session_crashed":false}"#;
    std::fs::write(&timer_existing, orig_bytes).unwrap();
    let err1 = save_state_and_launch_daemon(&dir_existing, &missing_exe, &replacement).unwrap_err();
    assert!(
        format!("{err1:#}").contains("Failed to spawn daemon")
            || format!("{err1:#}").contains("No such file"),
        "expected spawn failure: {err1:#}"
    );
    assert_eq!(
        std::fs::read(&timer_existing).unwrap(),
        orig_bytes,
        "direct-spawn failure must restore prior timer.json byte-for-byte"
    );

    // 2. Direct-spawn failure removes previously absent timer.json cleanly.
    let dir_absent = tmp.path().join("chamber-absent");
    init_chamber(&dir_absent);
    let timer_absent = state::state_path(&dir_absent);
    assert!(!timer_absent.exists());
    let _err2 = save_state_and_launch_daemon(&dir_absent, &missing_exe, &replacement).unwrap_err();
    assert!(
        !timer_absent.exists(),
        "direct-spawn failure must remove previously absent timer.json"
    );

    // 3. Holding `.daemon.lock` prevents save_state_and_launch_daemon from mutating timer.json.
    let dir_locked = tmp.path().join("chamber-locked");
    init_chamber(&dir_locked);
    let timer_locked = state::state_path(&dir_locked);
    std::fs::write(&timer_locked, orig_bytes).unwrap();
    let _held =
        crate::persistence::FileLock::lock_exclusive(&daemon_lock_path(&dir_locked)).unwrap();
    let err3 = save_state_and_launch_daemon(&dir_locked, &missing_exe, &replacement).unwrap_err();
    assert!(
        format!("{err3:#}").contains("already running"),
        "held .daemon.lock must refuse before mutating timer.json: {err3:#}"
    );
    assert_eq!(
        std::fs::read(&timer_locked).unwrap(),
        orig_bytes,
        "held .daemon.lock must leave timer.json untouched"
    );

    // 3b. Round 59 P2-9: Missing `cryo.toml` MUST fail `save_state_and_launch_daemon`
    //     BEFORE publishing `timer.json`!
    let dir_missing_cfg = tmp.path().join("chamber-missing-cfg");
    std::fs::create_dir_all(&dir_missing_cfg).unwrap();
    std::fs::write(dir_missing_cfg.join("plan.md"), "# Plan\n").unwrap();
    let timer_missing_cfg = state::state_path(&dir_missing_cfg);
    let err_missing_cfg =
        save_state_and_launch_daemon(&dir_missing_cfg, &missing_exe, &replacement).unwrap_err();
    assert!(
        format!("{err_missing_cfg:#}").contains("cryo.toml"),
        "R59-P2-9: missing cryo.toml must fail before publishing timer.json: {err_missing_cfg:#}"
    );
    assert!(
        !timer_missing_cfg.exists(),
        "R59-P2-9: missing cryo.toml must NOT write timer.json"
    );

    // Exercise both rollback paths at the pinned timer boundary. Verify
    // the daemon lock is held while removing or restoring the published file,
    // including when an independent edit prevents rollback.
    #[cfg(unix)]
    {
        for (sync_failure, initially_present, concurrent_edit) in [
            (true, true, None),
            (true, false, None),
            (false, true, Some(false)),
            (false, true, Some(true)),
            (true, true, Some(false)),
            (true, true, Some(true)),
        ] {
            let chamber = tmp.path().join(format!(
                "timer-{sync_failure}-{initially_present}-{concurrent_edit:?}",
            ));
            init_chamber(&chamber);
            let path = state::state_path(&chamber);
            if initially_present {
                std::fs::write(&path, orig_bytes).unwrap();
            }
            let external_bytes = b"concurrent in-place edit";
            let published_bytes = serde_json::to_vec_pretty(&replacement).unwrap();
            TEST_FORCE_POST_RENAME_SYNC_EIO.with(|flag| flag.set(sync_failure));
            TEST_BEFORE_START_TIMER_ROLLBACK.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(move |dir| {
                    assert!(
                        crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(dir))
                            .unwrap()
                            .is_none(),
                        "daemon lock must cover timer rollback"
                    );
                    let timer = state::state_path(dir);
                    match concurrent_edit {
                        Some(true) => {
                            let new_timer = timer.with_extension("replacement");
                            std::fs::write(&new_timer, std::fs::read(&timer).unwrap()).unwrap();
                            std::fs::rename(&new_timer, &timer).unwrap();
                        }
                        Some(false) => std::fs::write(&timer, external_bytes).unwrap(),
                        None => {}
                    }
                }));
            });
            let err =
                save_state_and_launch_daemon(&chamber, &missing_exe, &replacement).unwrap_err();
            assert!(TEST_BEFORE_START_TIMER_ROLLBACK.with(|cell| cell.borrow().is_none()));
            let detail = format!("{err:#}");
            if sync_failure {
                assert!(
                    detail.contains("failed to sync startup timer directory"),
                    "{detail}"
                );
            }
            match concurrent_edit {
                Some(same_bytes) => {
                    assert!(detail.contains("rollback"), "{detail}");
                    let expected = if same_bytes {
                        &published_bytes[..]
                    } else {
                        &external_bytes[..]
                    };
                    assert_eq!(std::fs::read(&path).unwrap(), expected);
                }
                None if initially_present => assert_eq!(std::fs::read(&path).unwrap(), orig_bytes),
                None => assert!(!path.exists()),
            }
        }
    }
}

/// Round 55 P2-6 & P3-3:
/// 1. Readiness probes (`wait_for_live_daemon_until` and
///    `wait_for_restarted_daemon_until`) MUST enforce their outer deadline
///    across connect + write + read (never waiting past the deadline or
///    accepting a delayed ping that arrives after the deadline).
/// 2. `config::save_config`, `state::save_state`, and
///    `protocol::write_config_file` MUST reject serialized payloads exceeding
///    `MAX_CONFIG_FILE_BYTES` BEFORE touching disk, preserving prior files.
#[test]
fn round55_p2_6_and_p3_3_readiness_deadline_and_size_bounds() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Round 55 P2-6 & Round 56 P3-3: Delayed valid pong exceeding remaining
    //    readiness deadline, with bounded non-blocking accept wait on the fake
    //    server so scheduling delays can never hang `srv.join()`.
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        let dir = tmp.path().join("slow-pong-chamber");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        let sock_p = crate::socket::socket_path(&dir);
        let listener = UnixListener::bind(&sock_p).unwrap();
        listener.set_nonblocking(true).unwrap();

        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_srv = Arc::clone(&accepted);
        let srv = std::thread::spawn(move || {
            let accept_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break Some(stream),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= accept_deadline {
                            break None;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break None,
                }
            };
            if let Some(mut stream) = stream {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req = String::new();
                let n = reader
                    .read_line(&mut req)
                    .expect("Round 57 P3-10: failed reading readiness probe line");
                assert!(n > 0, "Round 57 P3-10: empty readiness probe line");
                let parsed: serde_json::Value = serde_json::from_str(req.trim())
                    .expect("Round 57 P3-10: readiness probe must be valid JSON");
                assert_eq!(
                    parsed.get("cmd").and_then(|v| v.as_str()),
                    Some("ping"),
                    "Round 57 P3-10: expected Ping request, got: {parsed}"
                );
                assert_eq!(
                    parsed.get("instance_id").and_then(|v| v.as_str()),
                    Some("slow-1"),
                    "Round 57 P3-10: expected instance_id 'slow-1', got: {parsed}"
                );
                accepted_srv.store(true, Ordering::SeqCst);
                // Delay 1.5s — well past the caller's 400ms deadline!
                std::thread::sleep(std::time::Duration::from_millis(1500));
                let _ = stream.write_all(b"{\"ok\":true,\"message\":\"pong\"}\n");
                let _ = stream.flush();
            }
        });

        // Write live timer.json pointing to our own PID so `is_locked` is true.
        let st = CryoState {
            session_number: 1,
            pid: Some(std::process::id()),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("slow-1".into()),
            run_id: Some("run-slow".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(&dir), &st).unwrap();

        let started = std::time::Instant::now();
        let deadline = started + std::time::Duration::from_millis(400);
        let err = wait_for_live_daemon_until(&dir, deadline).unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            format!("{err:#}").contains("did not start"),
            "Round 55 P2-6: expected deadline timeout error, got: {err:#}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(1100),
            "Round 55 P2-6: readiness probe must honor outer deadline instead of waiting 1.5s (took {elapsed:?})"
        );
        srv.join()
            .expect("Round 57 P3-10: fake daemon thread must complete without panicking");
        assert!(
            accepted.load(Ordering::SeqCst),
            "Round 56 P3-3 / Round 57 P3-10: fake daemon listener must have validated the expected Ping + instance_id probe"
        );
    }

    // 2. Round 55 P3-3: >1 MiB saves must fail BEFORE mutating existing files!
    {
        let huge = "a".repeat((crate::persistence::MAX_CONFIG_FILE_BYTES as usize) + 64);

        // (2a) config::save_config preserves existing cryo.toml
        let cfg_p = tmp.path().join("cryo.toml");
        let orig_cfg = "agent = \"echo ok\"\nmax_session_duration = 60\n";
        std::fs::write(&cfg_p, orig_cfg).unwrap();
        let big_cfg = crate::config::CryoConfig {
            agent: huge.clone(),
            ..Default::default()
        };
        let err_cfg = crate::config::save_config(&cfg_p, &big_cfg).unwrap_err();
        assert!(
            format!("{err_cfg:#}").contains("safety limit"),
            "Round 55 P3-3 (save_config): expected safety limit error, got: {err_cfg:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_p).unwrap(),
            orig_cfg,
            "Round 55 P3-3 (save_config): existing cryo.toml must be preserved untouched"
        );

        // (2b) state::save_state preserves existing timer.json
        let st_p = tmp.path().join("timer.json");
        let orig_st = r#"{"session_number":4,"pid":null,"session_active":false,"previous_session_crashed":false}"#;
        std::fs::write(&st_p, orig_st).unwrap();
        let big_st = CryoState {
            session_number: 5,
            pid: None,
            agent_override: Some(huge.clone()),
            max_session_duration_override: None,
            instance_id: None,
            run_id: None,
            session_active: false,
            previous_session_crashed: false,
        };
        let err_st = state::save_state(&st_p, &big_st).unwrap_err();
        assert!(
            format!("{err_st:#}").contains("safety limit"),
            "Round 55 P3-3 (save_state): expected safety limit error, got: {err_st:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&st_p).unwrap(),
            orig_st,
            "Round 55 P3-3 (save_state): existing timer.json must be preserved untouched"
        );

        // (2c) protocol::write_config_file refuses >1 MiB template output
        let init_dir = tmp.path().join("init-oversized");
        std::fs::create_dir_all(&init_dir).unwrap();
        let err_tpl = crate::protocol::write_config_file(&init_dir, &huge).unwrap_err();
        assert!(
            format!("{err_tpl:#}").contains("safety limit"),
            "Round 55 P3-3 (write_config_file): expected safety limit error, got: {err_tpl:#}"
        );
        assert!(
            !init_dir.join("cryo.toml").exists(),
            "Round 55 P3-3 (write_config_file): oversized template must not be created"
        );
    }
}

/// Round 57 P2-7: `stop_daemon_checked` MUST bind its IPC probe to the supplied
/// `CryoState` `(pid, instance_id)` snapshot and re-verify `timer.json` right
/// before signaling — never validating a newer replacement daemon while
/// signaling an older (possibly recycled) PID!
#[cfg(unix)]
#[test]
fn round57_p2_7_stop_daemon_checked_binds_probe_and_rechecks_instance_identity() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("r57-instance-swap");
    std::fs::create_dir_all(dir.join(".cryo")).unwrap();
    let _daemon_lock =
        crate::persistence::FileLock::lock_exclusive(&daemon_lock_path(&dir)).unwrap();

    // Start a harmless decoy process representing an OLD PID that MUST NEVER
    // receive SIGTERM!
    let mut decoy = std::process::Command::new("/bin/sh")
        .env("PATH", "/usr/bin:/bin")
        .args(["-c", "sleep 30"])
        .spawn()
        .unwrap();
    let decoy_pid = decoy.id();

    let sock_p = crate::socket::socket_path(&dir);
    let listener = UnixListener::bind(&sock_p).unwrap();
    listener.set_nonblocking(true).unwrap();

    // Replacement daemon already wrote `new-inst` into `timer.json`, while
    // `stop_daemon_checked` is called with the stale `old-inst` snapshot
    // referencing `decoy_pid`. The listener ONLY replies `ok: true` when
    // `instance_id == "new-inst"` (just like a real replacement daemon!).
    let newer_state = CryoState {
        session_number: 2,
        pid: Some(std::process::id()),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("new-inst".into()),
        run_id: Some("run-new".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&dir), &newer_state).unwrap();

    let saw_old_inst = Arc::new(AtomicBool::new(false));
    let saw_old_cb = Arc::clone(&saw_old_inst);
    let srv = std::thread::spawn(move || {
        let dl = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < dl {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() {
                        let v: serde_json::Value =
                            serde_json::from_str(line.trim()).unwrap_or_default();
                        let iid = v.get("instance_id").and_then(|x| x.as_str());
                        if iid == Some("old-inst") {
                            saw_old_cb.store(true, Ordering::SeqCst);
                            let _ = stream
                                .write_all(b"{\"ok\":false,\"message\":\"instance mismatch\"}\n");
                        } else {
                            let _ = stream.write_all(b"{\"ok\":true,\"message\":\"pong\"}\n");
                        }
                        let _ = stream.flush();
                    }
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let stale_state = CryoState {
        session_number: 1,
        pid: Some(decoy_pid),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("old-inst".into()),
        run_id: Some("run-old".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    let err = stop_daemon_checked(&dir, &stale_state).unwrap_err();
    srv.join().unwrap();

    let decoy_still_alive = decoy.try_wait().unwrap().is_none();
    let _ = decoy.kill();
    let _ = decoy.wait();

    assert!(
        saw_old_inst.load(Ordering::SeqCst),
        "R57-P2-7: stop_daemon_checked must send the supplied snapshot's instance_id ('old-inst') instead of reloading 'new-inst' from disk"
    );
    assert!(
        decoy_still_alive,
        "R57-P2-7: decoy old PID {decoy_pid} MUST NOT be signaled when a replacement daemon owns the chamber! (err: {err:#})"
    );
}

/// Round 58 P2-1: When `.daemon.lock` is initially FREE, a replacement daemon
/// starting DURING the IPC probe acquires `.daemon.lock`, updates `timer.json`
/// to `new-inst`, and causes an instance mismatch (`ProbeOutcome::NotReady`).
/// `stop_daemon_checked` MUST NOT return `ConfirmedStale` based on the stale
/// pre-probe lock observation — it must fail and leave the replacement daemon's
/// `timer.json` intact!
#[cfg(unix)]
#[test]
fn round58_p2_1_stale_probe_refuses_to_discard_replacement_daemon_state() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("r58-p2-1");
    std::fs::create_dir_all(dir.join(".cryo")).unwrap();

    // `.daemon.lock` is intentionally NOT held when `stop_daemon_checked` starts!
    let sock_path = crate::socket::socket_path(&dir);
    let listener = UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();

    let stale_state = CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("old-inst".into()),
        run_id: Some("run-old".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&dir), &stale_state).unwrap();

    let replacement_started = Arc::new(AtomicBool::new(false));
    let rep_cb = replacement_started.clone();
    let dir_srv = dir.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let srv = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut _held_lock: Option<crate::persistence::FileLock> = None;
        while std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut line = String::new();
                    let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                    // Replacement daemon acquires `.daemon.lock` AND writes its
                    // own `timer.json` DURING the probe, then rejects the old
                    // instance_id so the probe returns `NotReady`!
                    _held_lock = Some(
                        crate::persistence::FileLock::lock_exclusive(&daemon_lock_path(&dir_srv))
                            .unwrap(),
                    );
                    let replacement_state = CryoState {
                        session_number: 2,
                        pid: Some(std::process::id()),
                        agent_override: None,
                        max_session_duration_override: None,
                        instance_id: Some("new-inst".into()),
                        run_id: Some("run-new".into()),
                        session_active: false,
                        previous_session_crashed: false,
                    };
                    state::save_state(&state::state_path(&dir_srv), &replacement_state).unwrap();
                    rep_cb.store(true, Ordering::SeqCst);
                    let _ = stream.write_all(b"{\"ok\":false,\"message\":\"instance mismatch\"}\n");
                    let _ = stream.flush();
                    // Keep `_held_lock` alive until `stop_daemon_checked` finishes!
                    let _ = done_rx.recv_timeout(std::time::Duration::from_secs(5));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let err = stop_daemon_checked(&dir, &stale_state).unwrap_err();
    let _ = done_tx.send(());
    srv.join().unwrap();

    assert!(
        replacement_started.load(Ordering::SeqCst),
        "R58-P2-1: replacement daemon must have acquired lock during IPC probe"
    );
    assert!(
        format!("{err:#}").contains(".daemon.lock"),
        "R58-P2-1: expected refusal referencing .daemon.lock, got: {err:#}"
    );
    let kept = state::load_state(&state::state_path(&dir))
        .unwrap()
        .expect("R58-P2-1: replacement daemon's timer.json must remain on disk");
    assert_eq!(
        kept.instance_id.as_deref(),
        Some("new-inst"),
        "R58-P2-1: replacement daemon's timer.json must remain untouched"
    );
}

/// Round 59 P2-1: Both `reset_chamber` and `hub::lifecycle::delete_chamber`
/// MUST retain exclusive `.cryo/.daemon.lock` while blocked waiting on a
/// contended `.cryo/.reset.lock` so a replacement `cryo daemon` cannot race in
/// and publish live state that then gets archived or deleted!
#[cfg(unix)]
#[test]
fn round59_p2_1_reset_and_delete_hold_daemon_lock_across_reset_lock_contention() {
    use crate::test_support::EnvVarGuard;

    let tmp = tempfile::tempdir().unwrap();
    let empty_bin = tmp.path().join("no-svc-bin");
    let cfg_home = tmp.path().join("xdg-cfg");
    let state_home = tmp.path().join("xdg-state");
    let data_home = tmp.path().join("xdg-data");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&empty_bin).unwrap();
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&data_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    // Ensure `service::uninstall` finds no local service and sees no systemctl/launchctl.
    let _env = EnvVarGuard::set_paths(&[
        ("PATH", &empty_bin),
        ("HOME", &home),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("XDG_DATA_HOME", &data_home),
    ]);

    // 1. `reset_chamber` holds `.daemon.lock` continuously while waiting on `.reset.lock`.
    {
        let dir = tmp.path().join("r59-reset-chamber");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Plan\n").unwrap();
        let st = CryoState {
            session_number: 2,
            pid: None,
            agent_override: None,
            max_session_duration_override: None,
            instance_id: None,
            run_id: Some("r59-reset".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(&dir), &st).unwrap();

        let reset_lock = chamber_reset_lock(&dir).unwrap();
        let dir_bg = dir.clone();
        let handle = std::thread::spawn(move || reset_chamber(&dir_bg));

        // Wait until `reset_chamber` has acquired `.daemon.lock` and is blocked on `.reset.lock`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut saw_daemon_lock_held = false;
        while std::time::Instant::now() < deadline {
            if crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir))
                .unwrap()
                .is_none()
            {
                saw_daemon_lock_held = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            saw_daemon_lock_held,
            "R59-P2-1 (reset): .daemon.lock MUST stay held while reset_chamber waits on contended .reset.lock"
        );
        // Confirm it stays held across an additional dwell interval while `.reset.lock` is still contended.
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert!(
            crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir))
                .unwrap()
                .is_none(),
            "R59-P2-1 (reset): .daemon.lock must NOT be released before archival completes"
        );
        drop(reset_lock);
        let archive = handle.join().unwrap().unwrap();
        assert!(
            archive.join("timer.json").exists(),
            "R59-P2-1 (reset): timer.json should be cleanly archived once .reset.lock releases"
        );
    }

    // 2. `hub::lifecycle::delete_chamber` holds `.daemon.lock` continuously while waiting on `.reset.lock`.
    {
        let ws = tmp.path().join("r59-ws");
        let dir = ws.join("managed-chamber");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Plan\n").unwrap();

        let reset_lock = chamber_reset_lock(&dir).unwrap();
        let ws_bg = ws.clone();
        let dir_bg = dir.clone();
        let handle =
            std::thread::spawn(move || crate::hub::lifecycle::delete_chamber(&ws_bg, &dir_bg));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut saw_daemon_lock_held = false;
        while std::time::Instant::now() < deadline {
            if crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir))
                .unwrap()
                .is_none()
            {
                saw_daemon_lock_held = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            saw_daemon_lock_held,
            "R59-P2-1 (delete): .daemon.lock MUST stay held while delete_chamber waits on contended .reset.lock"
        );
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert!(
            crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir))
                .unwrap()
                .is_none(),
            "R59-P2-1 (delete): .daemon.lock must NOT be released before managed directory deletion completes"
        );
        drop(reset_lock);
        let outcome = handle.join().unwrap().unwrap();
        assert!(outcome.deleted_files);
        assert!(
            !dir.exists(),
            "R59-P2-1 (delete): managed chamber directory must be removed after .reset.lock releases"
        );
    }

    // 3. Round 60 P2-1: If the chamber directory is renamed aside and another
    //    directory takes its place at the same pathname during `.reset.lock`
    //    contention, BOTH `reset_chamber` and `hub::lifecycle::delete_chamber`
    //    MUST detect the directory-identity change and abort WITHOUT archiving
    //    or deleting the replacement directory!
    {
        // 3a. `reset_chamber` rejects replacement directory.
        let dir = tmp.path().join("r60-reset-swap");
        let moved_orig = tmp.path().join("r60-reset-orig-moved");
        let replacement = tmp.path().join("r60-reset-replacement-staging");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c orig\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Orig\n").unwrap();
        std::fs::write(dir.join("NOTES.md"), "orig notes\n").unwrap();

        std::fs::create_dir_all(replacement.join(".cryo")).unwrap();
        std::fs::write(
            replacement.join("cryo.toml"),
            "agent = \"/bin/sh -c replacement\"\n",
        )
        .unwrap();
        std::fs::write(replacement.join("plan.md"), "# Replacement\n").unwrap();
        std::fs::write(
            replacement.join("NOTES.md"),
            "replacement notes MUST survive\n",
        )
        .unwrap();

        let reset_lock = chamber_reset_lock(&dir).unwrap();
        let dir_bg = dir.clone();
        let handle = std::thread::spawn(move || reset_chamber(&dir_bg));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir))
                .unwrap()
                .is_none()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::rename(&dir, &moved_orig).unwrap();
        std::fs::rename(&replacement, &dir).unwrap();
        drop(reset_lock);

        let err = handle.join().unwrap().unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity"),
            "R60-P2-1 (reset): expected changed-identity error, got: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("NOTES.md")).unwrap(),
            "replacement notes MUST survive\n",
            "R60-P2-1 (reset): replacement chamber's NOTES.md must NOT be archived!"
        );
        assert!(
            !dir.join("history").exists(),
            "R60-P2-1 (reset): replacement chamber must NOT have a history/ directory created!"
        );
    }
    {
        // 3b. `hub::lifecycle::delete_chamber` rejects replacement directory.
        let ws = tmp.path().join("r60-delete-ws");
        let dir = ws.join("managed-swap");
        let moved_orig = tmp.path().join("r60-delete-orig-moved");
        let replacement = tmp.path().join("r60-delete-replacement-staging");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c orig\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Orig\n").unwrap();

        std::fs::create_dir_all(replacement.join(".cryo")).unwrap();
        std::fs::write(
            replacement.join("cryo.toml"),
            "agent = \"/bin/sh -c replacement\"\n",
        )
        .unwrap();
        std::fs::write(replacement.join("plan.md"), "# Replacement\n").unwrap();
        std::fs::write(replacement.join("KEEP.txt"), "must survive delete\n").unwrap();

        let reset_lock = chamber_reset_lock(&dir).unwrap();
        let ws_bg = ws.clone();
        let dir_bg = dir.clone();
        let handle =
            std::thread::spawn(move || crate::hub::lifecycle::delete_chamber(&ws_bg, &dir_bg));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir))
                .unwrap()
                .is_none()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::rename(&dir, &moved_orig).unwrap();
        std::fs::rename(&replacement, &dir).unwrap();
        drop(reset_lock);

        let err = handle.join().unwrap().unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity"),
            "R60-P2-1 (delete): expected changed-identity error, got: {err:#}"
        );
        assert!(
            dir.join("cryo.toml").is_file() && dir.join("KEEP.txt").is_file(),
            "R60-P2-1 (delete): replacement chamber's cryo.toml and files MUST survive untouched!"
        );
    }
}

/// Round 60 P3-2: `plan.md` validation MUST require a regular file and reject
/// directories and FIFOs in both `prepare_start` and `save_state_and_launch_daemon`.
#[cfg(unix)]
#[test]
fn round60_p3_2_plan_md_requires_regular_file() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let _env = EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
    ]);

    // 1. Directory named `plan.md` is rejected.
    let dir_plan = tmp.path().join("dir-plan");
    std::fs::create_dir_all(dir_plan.join("plan.md")).unwrap();
    std::fs::write(dir_plan.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    let err_dir = prepare_start(&dir_plan, StartOptions::default()).unwrap_err();
    assert!(
        format!("{err_dir:#}").contains("not a regular file"),
        "R60-P3-2: directory plan.md must be rejected, got: {err_dir:#}"
    );
    let dummy_state = CryoState {
        session_number: 0,
        pid: None,
        agent_override: None,
        max_session_duration_override: None,
        instance_id: None,
        run_id: Some("r60-p3-2".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    let err_dir_launch =
        save_state_and_launch_daemon(&dir_plan, std::path::Path::new("/bin/sh"), &dummy_state)
            .unwrap_err();
    assert!(
        format!("{err_dir_launch:#}").contains("not a regular file"),
        "R60-P3-2: save_state_and_launch_daemon must reject directory plan.md: {err_dir_launch:#}"
    );

    // 2. FIFO named `plan.md` is rejected without blocking.
    let fifo_plan = tmp.path().join("fifo-plan");
    std::fs::create_dir_all(&fifo_plan).unwrap();
    std::fs::write(fifo_plan.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    let c_fifo = std::ffi::CString::new(fifo_plan.join("plan.md").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let err_fifo = prepare_start(&fifo_plan, StartOptions::default()).unwrap_err();
    assert!(
        format!("{err_fifo:#}").contains("not a regular file"),
        "R60-P3-2: FIFO plan.md must be rejected, got: {err_fifo:#}"
    );
}

/// Round 60 P3-3: Chamber-specific agent validation MUST resolve relative
/// runner paths and relative/empty PATH entries against the chamber directory
/// `dir` (where sessions actually execute) rather than the caller's cwd.
#[cfg(unix)]
#[test]
fn round60_p3_3_agent_validation_resolves_against_chamber_dir() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let chamber_a = tmp.path().join("chamber-a");
    let chamber_b = tmp.path().join("chamber-b");
    std::fs::create_dir_all(chamber_a.join("local-bin")).unwrap();
    std::fs::create_dir_all(&chamber_b).unwrap();

    let rel_runner = chamber_a.join("run-agent");
    std::fs::write(&rel_runner, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&rel_runner, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_runner = chamber_a.join("local-bin/my-runner");
    std::fs::write(&path_runner, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&path_runner, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Relative path with separator resolves inside `chamber_a`, fails inside `chamber_b`.
    let resolved =
        resolve_agent_executable_in_dir(Some(&chamber_a), "./run-agent --flag", None, None)
            .expect("R60-P3-3: relative runner inside chamber_a must resolve against chamber_a");
    assert_eq!(resolved.path, chamber_a.join("./run-agent"));
    assert!(resolved.cwd_dependent);
    assert!(
        resolve_agent_executable_in_dir(Some(&chamber_b), "./run-agent --flag", None, None)
            .is_err(),
        "R60-P3-3: relative runner missing from chamber_b must fail against chamber_b"
    );

    // Relative PATH entry resolves inside `chamber_a`, fails inside `chamber_b`.
    let rel_path = std::ffi::OsStr::new("local-bin");
    let resolved_path =
        resolve_agent_executable_in_dir(Some(&chamber_a), "my-runner", None, Some(rel_path))
            .expect("R60-P3-3: relative PATH entry must resolve against chamber_a");
    assert_eq!(resolved_path.path, path_runner);
    assert!(resolved_path.cwd_dependent);
    assert!(
        resolve_agent_executable_in_dir(Some(&chamber_b), "my-runner", None, Some(rel_path))
            .is_err(),
        "R60-P3-3: relative PATH entry missing from chamber_b must fail against chamber_b"
    );
}

/// Round 60 P3-5: `spawn_daemon` MUST open `cryo.log` with `O_NOFOLLOW | O_NONBLOCK`
/// and reject a FIFO without blocking or spawning a daemon!
#[cfg(unix)]
#[test]
fn round60_p3_5_spawn_daemon_rejects_fifo_log_nonblocking() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("fifo-log-chamber");
    std::fs::create_dir_all(&dir).unwrap();
    let fifo = dir.join("cryo.log");
    let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

    let start = std::time::Instant::now();
    let err = crate::process::spawn_daemon(&dir, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "R60-P3-5: spawn_daemon MUST NOT block on FIFO cryo.log"
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("regular file") || msg.contains("cryo.log"),
        "R60-P3-5: expected non-regular cryo.log error, got: {msg}"
    );
}

/// Round 61 P2-3: Retargeting a symlinked `workspace_dir` to an external
/// chamber's parent directory during lifecycle-lock contention MUST NEVER
/// promote the initially external chamber into recursive deletion!
#[cfg(unix)]
#[test]
fn round61_p2_3_delete_chamber_never_promotes_external_to_managed_on_workspace_retarget() {
    use crate::test_support::EnvVarGuard;

    let tmp = tempfile::tempdir().unwrap();
    let empty_bin = tmp.path().join("no-svc-bin");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let data_home = tmp.path().join("data");
    let home = tmp.path().join("home");
    let other_ws = tmp.path().join("other-ws");
    let ext_parent = tmp.path().join("external-parent");
    let ext_chamber = ext_parent.join("user-repo");
    let ws_link = tmp.path().join("ws-link");
    std::fs::create_dir_all(&empty_bin).unwrap();
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&data_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&other_ws).unwrap();
    std::fs::create_dir_all(ext_chamber.join(".cryo")).unwrap();
    std::fs::write(
        ext_chamber.join("cryo.toml"),
        "agent = \"/bin/sh -c true\"\n",
    )
    .unwrap();
    std::fs::write(ext_chamber.join("KEEP.txt"), "external user data\n").unwrap();
    std::os::unix::fs::symlink(&other_ws, &ws_link).unwrap();

    let _env = EnvVarGuard::set_paths(&[
        ("PATH", &empty_bin),
        ("HOME", &home),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("XDG_DATA_HOME", &data_home),
    ]);

    // Hold `.lifecycle.lock` in `ext_chamber` so `delete_chamber` blocks after
    // capturing initial managed/external eligibility (`false`).
    let lc_lock = acquire_lifecycle_lock(&ext_chamber).unwrap();
    let ws_bg = ws_link.clone();
    let ch_bg = ext_chamber.clone();
    let handle = std::thread::spawn(move || crate::hub::lifecycle::delete_chamber(&ws_bg, &ch_bg));

    // Give `delete_chamber` time to capture initial classification and block on `.lifecycle.lock`.
    std::thread::sleep(std::time::Duration::from_millis(80));
    // Atomically retarget `ws_link` from `other_ws` -> `ext_parent`!
    let next_link = tmp.path().join(".ws-link-next");
    std::os::unix::fs::symlink(&ext_parent, &next_link).unwrap();
    std::fs::rename(&next_link, &ws_link).unwrap();
    drop(lc_lock);

    let outcome = handle.join().unwrap().unwrap();
    assert!(
        !outcome.deleted_files,
        "R61-P2-3: retargeting workspace symlink MUST NOT promote initially external chamber to managed deletion!"
    );
    assert!(
        ext_chamber.join("cryo.toml").is_file() && ext_chamber.join("KEEP.txt").is_file(),
        "R61-P2-3: external chamber files MUST remain completely intact!"
    );
}

/// Round 61 P2-11: `spawn_daemon` MUST explicitly set `CRYO_CHAMBER_DIR` to
/// the canonical target chamber directory so an inherited `CRYO_CHAMBER_DIR`
/// pointing elsewhere cannot redirect a direct-spawn child daemon!
#[cfg(unix)]
#[test]
fn round61_p2_11_spawn_daemon_overrides_inherited_cryo_chamber_dir() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let wrong_dir = tmp.path().join("wrong-chamber");
    let right_dir = tmp.path().join("right-chamber");
    std::fs::create_dir_all(&wrong_dir).unwrap();
    std::fs::create_dir_all(&right_dir).unwrap();
    let probe = tmp.path().join("probe-cryo");
    std::fs::write(
        &probe,
        "#!/bin/sh\nprintf 'PWD=%s\\nENV=%s\\n' \"$PWD\" \"$CRYO_CHAMBER_DIR\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = EnvVarGuard::set_path("CRYO_CHAMBER_DIR", &wrong_dir);
    crate::process::spawn_daemon(&right_dir, &probe).unwrap();

    let log_path = right_dir.join("cryo.log");
    let expected = right_dir.canonicalize().unwrap().display().to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut contents = String::new();
    while std::time::Instant::now() < deadline {
        contents = std::fs::read_to_string(&log_path).unwrap_or_default();
        if contents.contains("ENV=") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        contents.contains(&format!("PWD={expected}"))
            && contents.contains(&format!("ENV={expected}")),
        "R61-P2-11: spawned daemon must receive canonical target CRYO_CHAMBER_DIR ({expected}), got:\n{contents}"
    );
}

/// Round 61 P3-3: `restart_chamber` preflight MUST validate both a regular
/// `plan.md` AND the effective runner (honoring `timer.json`'s `agent_override`)
/// BEFORE stopping an already-running daemon!
#[cfg(unix)]
#[test]
fn round61_p3_3_restart_rejects_unusable_plan_or_runner_before_stopping_daemon() {
    use crate::test_support::EnvVarGuard;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let _env = EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
    ]);

    // 1. Missing `plan.md` is rejected before touching `.daemon.lock`.
    let dir1 = tmp.path().join("r61-p3-3-no-plan");
    std::fs::create_dir_all(dir1.join(".cryo")).unwrap();
    std::fs::write(dir1.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    let st1 = CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("r61-live-1".into()),
        run_id: Some("r61-run-1".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&dir1), &st1).unwrap();
    let _held1 = crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir1))
        .unwrap()
        .unwrap();
    let err1 = restart_chamber(&dir1, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err1:#}").contains("plan.md"),
        "R61-P3-3: restart must reject missing plan.md before stopping daemon: {err1:#}"
    );

    // 2. Unusable `agent_override` in `timer.json` is rejected before touching `.daemon.lock`.
    let dir2 = tmp.path().join("r61-p3-3-bad-override");
    std::fs::create_dir_all(dir2.join(".cryo")).unwrap();
    std::fs::write(dir2.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    std::fs::write(dir2.join("plan.md"), "# Plan\n").unwrap();
    let st2 = CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: Some("./definitely-missing-override-runner".into()),
        max_session_duration_override: None,
        instance_id: Some("r61-live-2".into()),
        run_id: Some("r61-run-2".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&dir2), &st2).unwrap();
    let _held2 = crate::persistence::FileLock::try_lock_exclusive(&daemon_lock_path(&dir2))
        .unwrap()
        .unwrap();
    let err2 = restart_chamber(&dir2, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err2:#}").contains("definitely-missing-override-runner"),
        "R61-P3-3: restart must reject unusable agent_override before stopping daemon: {err2:#}"
    );
}

/// Round 62 P2-1: `stop_chamber`, `restart_chamber`, and `hub::lifecycle::start_chamber`
/// MUST capture `ChamberDirPin` BEFORE waiting on `.lifecycle.lock` so swapping
/// a replacement chamber at the same pathname during lock contention fails
/// without mutating the replacement chamber!
#[cfg(unix)]
#[test]
fn round62_p2_1_start_stop_restart_reject_replacement_chamber_during_lock_wait() {
    use crate::test_support::EnvVarGuard;
    use std::sync::{Arc, Barrier};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let _env = EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
    ]);

    let make_chamber = |dir: &std::path::Path, run_id: &str| {
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Plan\n").unwrap();
        let st = CryoState {
            session_number: 7,
            pid: Some(999_999),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some(format!("inst-{run_id}")),
            run_id: Some(run_id.into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(dir), &st).unwrap();
    };

    for op in ["stop", "restart"] {
        let active_dir = tmp.path().join(format!("slot-{op}"));
        let moved_dir = tmp.path().join(format!("moved-{op}"));
        make_chamber(&active_dir, "orig-a");
        let lock_a = acquire_lifecycle_lock(&active_dir).unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let b_worker = Arc::clone(&barrier);
        let worker_dir = active_dir.clone();
        let handle = std::thread::spawn(move || {
            b_worker.wait();
            match op {
                "stop" => stop_chamber(&worker_dir),
                "restart" => {
                    restart_chamber(&worker_dir, std::path::Path::new("/bin/sh")).map(|_| ())
                }
                _ => unreachable!(),
            }
        });

        barrier.wait();
        // Give the worker thread a moment to capture ChamberDirPin and block on lock_a.
        std::thread::sleep(std::time::Duration::from_millis(80));
        // Swap original chamber A aside and put replacement chamber B at the exact same pathname.
        std::fs::rename(&active_dir, &moved_dir).unwrap();
        make_chamber(&active_dir, "replacement-b");
        let b_before = std::fs::read(state::state_path(&active_dir)).unwrap();
        drop(lock_a);

        let err = handle
            .join()
            .unwrap()
            .expect_err("R62-P2-1: operation waiting on A's lock must fail after replacement by B");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("replaced")
                || msg.contains("identity")
                || msg.contains("retarget")
                || msg.contains("no longer"),
            "R62-P2-1 ({op}): expected directory-pin rejection, got: {msg}"
        );
        assert_eq!(
            std::fs::read(state::state_path(&active_dir)).unwrap(),
            b_before,
            "R62-P2-1 ({op}): replacement chamber B's timer.json MUST remain untouched!"
        );
    }
}

/// Round 62 P2-5 and P2-7 (Linux systemd mock):
/// 1. `restart_chamber` validates the chamber runner against the INSTALLED
///    service unit's `PATH` and executable directory rather than the caller's
///    `PATH` (rejecting caller-only runners AND accepting installed-service-only
///    runners without false refusal).
/// 2. Generated chamber-scoped systemd units (`daemon`) explicitly pin
///    `CRYO_CHAMBER_DIR=<canonical dir>`.
#[cfg(target_os = "linux")]
#[test]
fn round62_p2_5_p2_7_installed_service_path_and_chamber_dir_env() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let unit_dir = cfg_home.join("systemd/user");
    let sc_bin = tmp.path().join("sc-bin");
    let svc_only_bin = tmp.path().join("svc-only-bin");
    let caller_only_bin = tmp.path().join("caller-only-bin");
    let ws = tmp.path().join("workspace");
    let chamber = ws.join("alpha");
    for d in [
        &unit_dir,
        &state_home,
        &sc_bin,
        &svc_only_bin,
        &caller_only_bin,
        &chamber.join(".cryo"),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }

    let svc_worker = svc_only_bin.join("r62-svc-worker");
    let caller_worker = caller_only_bin.join("r62-caller-worker");
    let svc_exe = svc_only_bin.join("cryo");
    for exe in [&svc_worker, &caller_worker, &svc_exe] {
        std::fs::write(exe, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let canon_chamber = chamber.canonicalize().unwrap();
    let daemon_label = crate::service::service_label("daemon", &canon_chamber);
    let daemon_unit = unit_dir.join(format!("{daemon_label}.service"));
    let sc_log = tmp.path().join("sc.log");

    // Mock systemctl that supports `show`, `restart`, `disable --now`, `daemon-reload`,
    // and `cat` without needing the caller's PATH.
    let mock_sc = sc_bin.join("systemctl");
    std::fs::write(
        &mock_sc,
        format!(
            r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    unit=""
    for arg in "$@"; do unit="$arg"; done
    ufile="{udir}/$unit.service"
    if [ -f "$ufile" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=active"
      echo "UnitFileState=enabled"
      echo "FragmentPath=$ufile"
      echo "DropInPaths="
      echo "MainPID=4242"
      echo "ControlGroup=/user.slice/test"
      echo "TasksCurrent=1"
      echo "NeedDaemonReload=no"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
    fi
    exit 0
    ;;
  *" restart "*)
    # Fail after logging so restart_chamber stops cleanly without waiting 10s for a real daemon.
    exit 9
    ;;
esac
exit 0
"#,
            log = sc_log.display(),
            udir = unit_dir.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_sc, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Mock `busctl` returning systemd's manager UnitPath + Properties.GetAll
    // (supporting optional `BUSCTL_OVERRIDE_PATH` so R63-P2-3 can verify stale
    // manager-loaded `PATH` is rejected even when `NeedDaemonReload=no`).
    let mock_busctl = sc_bin.join("busctl");
    let busctl_override_path_file = tmp.path().join("busctl-override-path");
    std::fs::write(
        &mock_busctl,
        format!(
            r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*)
    printf '{{"type":"as","data":["%s"]}}\n' "{udir}"
    exit 0
    ;;
  *"Manager Environment"*)
    printf '{{"type":"as","data":[]}}\n'
    exit 0
    ;;
  *"Properties GetAll"*)
    python3 - "{unit}" "{ovr}" <<'PY'
import json, os, shlex, sys
p, ovr = sys.argv[1], sys.argv[2]
exec_args, envs = [], []
for line in open(p):
    s = line.strip()
    if s.startswith("ExecStart="):
        exec_args = shlex.split(s[len("ExecStart="):])
    elif s.startswith("Environment="):
        envs.extend(shlex.split(s[len("Environment="):]))
if os.path.exists(ovr):
    fake_path = open(ovr).read().strip()
    envs = [e for e in envs if not e.startswith("PATH=")]
    envs.append(f"PATH={{fake_path}}")
empty_hook = {{"type": "a(sasbttttuii)", "data": []}}
print(json.dumps({{"type": "a{{sv}}", "data": [{{
    "ExecStartEx": {{"type": "a(sasasttttuii)", "data": [[exec_args[0], exec_args, [], 0, 0, 0, 0, 0, 0, 0]]}},
    "Environment": {{"type": "as", "data": envs}},
    "EnvironmentFiles": {{"type": "a(sb)", "data": []}},
    "UnsetEnvironment": {{"type": "as", "data": []}},
    "PassEnvironment": {{"type": "as", "data": []}},
    "ExecStartPre": empty_hook,
    "ExecStartPost": empty_hook,
    "ExecCondition": empty_hook,
    "ExecReload": empty_hook,
    "ExecStop": empty_hook,
    "ExecStopPost": empty_hook
}}]}}))
PY
    exit $?
    ;;
esac
exit 1
"#,
            log = sc_log.display(),
            udir = unit_dir.display(),
            unit = daemon_unit.display(),
            ovr = busctl_override_path_file.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Write installed daemon unit pinning `PATH` to `svc_only_bin` ONLY (no `caller_only_bin`).
    std::fs::write(
        &daemon_unit,
        format!(
            "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nEnvironment=\"XDG_CONFIG_HOME={xdg}\"\nEnvironment=\"CRYO_CHAMBER_DIR={dir}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
            dir = canon_chamber.display(),
            exe = svc_exe.display(),
            svc_path = svc_only_bin.display(),
            xdg = cfg_home.display(),
        ),
    )
    .unwrap();

    std::fs::write(canon_chamber.join("plan.md"), "# Plan\n").unwrap();
    let st = CryoState {
        session_number: 1,
        pid: Some(4242),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("r62-inst".into()),
        run_id: Some("r62-run".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&canon_chamber), &st).unwrap();

    let caller_path = format!(
        "{}:{}:/bin:/usr/bin",
        sc_bin.display(),
        caller_only_bin.display()
    );
    let _env = EnvVarGuard::set_paths(&[
        ("PATH", std::path::Path::new(&caller_path)),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    // 1a. Runner ONLY in caller's PATH (`r62-caller-worker`) MUST be rejected BEFORE `systemctl restart`!
    std::fs::write(
        canon_chamber.join("cryo.toml"),
        "agent = \"r62-caller-worker\"\n",
    )
    .unwrap();
    let err_caller_only =
        restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_caller_only:#}").contains("r62-caller-worker"),
        "R62-P2-5: runner missing from installed service PATH must be rejected: {err_caller_only:#}"
    );
    let log_after_caller = std::fs::read_to_string(&sc_log).unwrap_or_default();
    assert!(
        !log_after_caller.contains(" restart "),
        "R62-P2-5: rejected caller-only runner must NOT reach systemctl restart:\n{log_after_caller}"
    );

    // 1b. Runner ONLY in installed service's PATH (`r62-svc-worker`, absent from caller's PATH)
    //     MUST pass preflight and reach `systemctl restart`!
    std::fs::write(
        canon_chamber.join("cryo.toml"),
        "agent = \"r62-svc-worker\"\n",
    )
    .unwrap();
    let _ = std::fs::remove_file(&sc_log);
    let err_svc_only =
        restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_svc_only:#}").contains("systemctl restart failed"),
        "R62-P2-5: runner present in installed service PATH must pass preflight and reach systemctl restart, got: {err_svc_only:#}"
    );
    let log_after_svc = std::fs::read_to_string(&sc_log).unwrap_or_default();
    assert!(
        log_after_svc.contains(&format!("restart {daemon_label}")),
        "R62-P2-5: expected systemctl restart invocation for installed-service runner:\n{log_after_svc}"
    );

    // 1c. R63-P2-3: When systemd's manager-loaded `Environment` (reported by
    //     `busctl`) disagrees with the edited on-disk unit `PATH` (even with
    //     `NeedDaemonReload=no`), restart MUST fail closed BEFORE `systemctl restart`!
    std::fs::write(&busctl_override_path_file, "/stale/manager/path").unwrap();
    let _ = std::fs::remove_file(&sc_log);
    let err_stale_mgr =
        restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_stale_mgr:#}").contains("cached definition"),
        "R63-P2-3: stale systemd manager PATH must be rejected via busctl: {err_stale_mgr:#}"
    );
    let log_after_stale = std::fs::read_to_string(&sc_log).unwrap_or_default();
    assert!(
        !log_after_stale.contains(" restart "),
        "R63-P2-3: stale manager PATH must NOT reach systemctl restart:\n{log_after_stale}"
    );
    std::fs::remove_file(&busctl_override_path_file).unwrap();

    // 1d. R63-P2-3: When an installed unit omits `Environment="PATH=..."` and
    //     the chamber uses a bare runner present ONLY in caller's PATH,
    //     restart MUST fail closed instead of falling back to caller's PATH!
    std::fs::write(
        &daemon_unit,
        format!(
            "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"XDG_CONFIG_HOME={xdg}\"\nEnvironment=\"CRYO_CHAMBER_DIR={dir}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
            dir = canon_chamber.display(),
            exe = svc_exe.display(),
            xdg = cfg_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(
        canon_chamber.join("cryo.toml"),
        "agent = \"r62-caller-worker\"\n",
    )
    .unwrap();
    let _ = std::fs::remove_file(&sc_log);
    let err_no_path = restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_no_path:#}").contains("does not declare an explicit PATH"),
        "R63-P2-3: missing service PATH must fail closed for bare runner: {err_no_path:#}"
    );
    let log_after_no_path = std::fs::read_to_string(&sc_log).unwrap_or_default();
    assert!(
        !log_after_no_path.contains(" restart "),
        "R63-P2-3: unverifiable service PATH must NOT reach systemctl restart:\n{log_after_no_path}"
    );

    // A managed chamber must uninstall its daemon service before directory deletion.
    // Clear stale PID so stop_chamber sees no live daemon.
    let stopped_st = CryoState { pid: None, ..st };
    state::save_state(&state::state_path(&canon_chamber), &stopped_st).unwrap();

    // Update mock systemctl so disable --now removes active state cleanly.
    std::fs::write(
        &mock_sc,
        format!(
            r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" disable --now "*)
    unit=""
    for arg in "$@"; do unit="$arg"; done
    touch "{udir}/$unit.stopped"
    exit 0
    ;;
  *" show "*)
    unit=""
    for arg in "$@"; do unit="$arg"; done
    ufile="{udir}/$unit.service"
    if [ -f "$ufile" ] && [ ! -f "{udir}/$unit.stopped" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=active"
      echo "UnitFileState=enabled"
      echo "FragmentPath=$ufile"
      echo "DropInPaths="
      echo "MainPID=4243"
      echo "ControlGroup=/user.slice/test"
      echo "TasksCurrent=1"
      echo "NeedDaemonReload=no"
    elif [ -f "$ufile" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=inactive"
      echo "UnitFileState=disabled"
      echo "FragmentPath=$ufile"
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
    fi
    exit 0
    ;;
esac
exit 0
"#,
            log = sc_log.display(),
            udir = unit_dir.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_sc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let outcome = crate::hub::lifecycle::delete_chamber(&ws, &canon_chamber).unwrap();
    assert!(
        outcome.deleted_files,
        "R62-P2-8: managed chamber must be deleted"
    );
    assert!(
        !daemon_unit.exists(),
        "R62-P2-8: managed delete_chamber must uninstall the chamber's daemon service unit"
    );
    assert!(
        !canon_chamber.exists(),
        "R62-P2-8: managed chamber directory must be removed"
    );
    // 3. R63-P2-4: Even when `CRYO_NO_SERVICE=1` is set, managed `delete_chamber`
    //    MUST still uninstall any existing inactive `daemon` OS service!
    let chamber2 = ws.join("beta-nosvc");
    std::fs::create_dir_all(chamber2.join(".cryo")).unwrap();
    std::fs::write(chamber2.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    let canon_ch2 = chamber2.canonicalize().unwrap();
    let daemon2_label = crate::service::service_label("daemon", &canon_ch2);
    let daemon2_unit = unit_dir.join(format!("{daemon2_label}.service"));
    std::fs::write(
        &daemon2_unit,
        format!(
            "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nEnvironment=\"XDG_CONFIG_HOME={xdg}\"\nEnvironment=\"CRYO_CHAMBER_DIR={dir}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
            dir = canon_ch2.display(),
            exe = svc_exe.display(),
            svc_path = svc_only_bin.display(),
            xdg = cfg_home.display(),
        ),
    )
    .unwrap();
    drop(_env);
    let _env_no_svc = EnvVarGuard::set_paths(&[
        ("PATH", std::path::Path::new(&caller_path)),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
    ]);
    let outcome2 = crate::hub::lifecycle::delete_chamber(&ws, &canon_ch2).unwrap();
    assert!(outcome2.deleted_files);
    assert!(
        !daemon2_unit.exists(),
        "R63-P2-4: managed delete_chamber must uninstall daemon service even with CRYO_NO_SERVICE=1"
    );
}

/// Round 63 P2-1 and P2-2:
/// 1. R63-P2-1: `restart_chamber_with_pin` rejects a chamber replaced after
///    initial pre-IPC pin capture without mutating the replacement.
/// 2. R63-P2-2: Clean launch failure rollback in `save_state_and_launch_daemon_with_pin`
///    verifies `dir_pin` and NEVER recreates a deleted chamber directory via
///    `.daemon.lock`.
#[cfg(unix)]
#[test]
fn round63_p2_1_p2_2_pins_and_rollback() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let stub_bin = tmp.path().join("stub-bin");
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let stub_sc = stub_bin.join("systemctl");
    let stub_sc_log = tmp.path().join("r63-stub-sc.log");
    std::fs::write(
        &stub_sc,
        format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\necho 'LoadState=not-found'\necho 'ActiveState=inactive'\necho 'UnitFileState='\necho 'FragmentPath='\necho 'DropInPaths='\necho 'MainPID=0'\necho 'ControlGroup='\necho 'TasksCurrent=[not set]'\necho 'NeedDaemonReload=no'\nexit 0\n",
            stub_sc_log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let test_path = format!("{}:/bin:/usr/bin", stub_bin.display());
    let _env = EnvVarGuard::set_paths(&[
        ("PATH", std::path::Path::new(&test_path)),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
    ]);

    // 1. R63-P2-1: Pre-IPC pin passed to `restart_chamber_with_pin` rejects swap.
    {
        let slot = ws.join("p2-1-slot");
        let moved = tmp.path().join("p2-1-moved");
        std::fs::create_dir_all(slot.join(".cryo")).unwrap();
        std::fs::write(slot.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(slot.join("plan.md"), "# Plan\n").unwrap();
        let st_a = CryoState {
            session_number: 1,
            pid: Some(std::process::id()),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("a".into()),
            run_id: Some("run-a".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(&slot), &st_a).unwrap();
        let orig_pin = ChamberDirPin::capture(&slot).unwrap();

        std::fs::rename(&slot, &moved).unwrap();
        std::fs::create_dir_all(slot.join(".cryo")).unwrap();
        std::fs::write(slot.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(slot.join("plan.md"), "# Plan B\n").unwrap();
        let st_b = CryoState {
            session_number: 9,
            run_id: Some("run-b".into()),
            ..st_a
        };
        state::save_state(&state::state_path(&slot), &st_b).unwrap();
        let b_bytes = std::fs::read(state::state_path(&slot)).unwrap();

        let err = restart_chamber_with_pin(&orig_pin, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity")
                || format!("{err:#}").contains("disappeared"),
            "R63-P2-1: pre-IPC pin must reject swapped chamber: {err:#}"
        );
        assert_eq!(std::fs::read(state::state_path(&slot)).unwrap(), b_bytes);
    }

    // 2. R63-P2-2: Clean launch failure rollback MUST NOT recreate deleted chamber.
    {
        let ch = ws.join("p2-2-deleted");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let st = CryoState {
            session_number: 0,
            pid: None,
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("p2-2".into()),
            run_id: Some("p2-2-run".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        // Delete chamber BEFORE calling save_state_and_launch_daemon_with_pin;
        // verify neither preflight nor rollback recreates it, AND also verify
        // `try_lock_exclusive_in_existing_dir` returns NotFound without creating dirs.
        std::fs::remove_dir_all(&ch).unwrap();
        assert!(save_state_and_launch_daemon_with_pin(
            &pin,
            std::path::Path::new("/definitely-missing-cryo-exe"),
            &st,
        )
        .is_err());
        assert!(
            !ch.exists(),
            "R63-P2-2: failed start/rollback must never recreate deleted chamber directory"
        );
        let lock_err = crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            &ch,
            &daemon_lock_path(&ch),
        )
        .expect_err("missing root must return NotFound");
        assert_eq!(lock_err.kind(), std::io::ErrorKind::NotFound);
        assert!(!ch.exists());
    }
}

/// Round 64 regressions (P2-1, P2-2 Linux, P2-3 Linux, P2-7, P2-8):
/// 1. Legacy `main`-format Linux chamber systemd unit (only `PATH`, no
///    `XDG_CONFIG_HOME` or `CRYO_CHAMBER_DIR`) passes restart verification and
///    reaches `systemctl restart`.
/// 2. Missing or non-executable (`0644`) installed daemon binary is rejected
///    BEFORE `systemctl restart`.
/// 3. Mismatched `CRYO_CHAMBER_DIR`, mismatched `WorkingDirectory`, and stale
///    manager-loaded `WorkingDirectory` in `busctl` are all rejected BEFORE
///    `systemctl restart`.
/// 4. `lock_exclusive_in_existing_dir_with_timeout_and_cancel` aborts promptly
///    on cancellation during contention and never recreates a missing root.
/// 5. `ChamberDirPin::remove_child_file("cryo.toml")` unlinks strictly via the
///    pinned FD, leaving a replacement chamber's `cryo.toml` untouched.
#[cfg(target_os = "linux")]
#[test]
fn round64_linux_restart_and_pinned_filesystem_hardening() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    let chamber = ws.join("r64-chamber");
    let other_chamber = ws.join("r64-other");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let sc_bin = tmp.path().join("sc-bin");
    let svc_bin = tmp.path().join("svc-bin");
    let svc_exe_dir = tmp.path().join("svc-exe-dir");
    for d in [
        &chamber,
        &other_chamber,
        &cfg_home,
        &state_home,
        &sc_bin,
        &svc_bin,
        &svc_exe_dir,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    let canon_chamber = chamber.canonicalize().unwrap();
    let canon_other = other_chamber.canonicalize().unwrap();

    let worker = svc_bin.join("r64-worker");
    std::fs::write(&worker, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();

    let svc_exe = svc_exe_dir.join("cryo");
    std::fs::write(&svc_exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&svc_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(canon_chamber.join("cryo.toml"), "agent = \"r64-worker\"\n").unwrap();
    std::fs::write(canon_chamber.join("plan.md"), "# Plan\n").unwrap();
    let st = CryoState {
        session_number: 1,
        pid: Some(4242),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("r64-inst".into()),
        run_id: Some("r64-run".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&canon_chamber), &st).unwrap();

    let daemon_label = crate::service::service_label("daemon", &canon_chamber);
    let unit_dir = cfg_home.join("systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    let daemon_unit = unit_dir.join(format!("{daemon_label}.service"));
    let sc_log = tmp.path().join("sc.log");
    let busctl_wd_override = tmp.path().join("busctl-wd-override");
    let active_state_override = tmp.path().join("sc-active-state");
    let flip_deactivating_trigger = tmp.path().join("flip-deactivating-on-mgr-env");

    let mock_sc = sc_bin.join("systemctl");
    std::fs::write(
        &mock_sc,
        format!(
            r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    unit=""
    for arg in "$@"; do unit="$arg"; done
    ufile="{udir}/$unit.service"
    if [ -f "$ufile" ]; then
      astate="active"
      if [ -f "{astate_file}" ]; then
        astate="$(cat "{astate_file}")"
      fi
      echo "LoadState=loaded"
      echo "ActiveState=$astate"
      echo "UnitFileState=enabled"
      echo "FragmentPath=$ufile"
      echo "DropInPaths="
      echo "MainPID=4242"
      echo "ControlGroup=/user.slice/test"
      echo "TasksCurrent=1"
      echo "NeedDaemonReload=no"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
    fi
    exit 0
    ;;
  *" restart "*)
    echo "simulated restart sentinel" >&2
    exit 9
    ;;
esac
exit 0
"#,
            log = sc_log.display(),
            udir = unit_dir.display(),
            astate_file = active_state_override.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_sc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mock_busctl = sc_bin.join("busctl");
    std::fs::write(
        &mock_busctl,
        format!(
            r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*)
    printf '{{"type":"as","data":["%s"]}}\n' "{udir}"
    exit 0
    ;;
  *"Manager Environment"*)
    printf '{{"type":"as","data":[]}}\n'
    exit 0
    ;;
  *"Properties GetAll"*)
    python3 - "{unit}" "{wd_ovr}" <<'PY'
import json, shlex, sys
unit_path, wd_ovr = sys.argv[1], sys.argv[2]
exec_args = []
env_entries = []
wd = ""
with open(unit_path, "r", encoding="utf-8") as f:
    for line in f:
        s = line.strip()
        if s.startswith("ExecStart="):
            exec_args = shlex.split(s[len("ExecStart="):])
        elif s.startswith("WorkingDirectory="):
            wd = s[len("WorkingDirectory="):].replace("%%", "%")
        elif s.startswith("Environment="):
            env_entries.extend(shlex.split(s[len("Environment="):]))
try:
    with open(wd_ovr, "r", encoding="utf-8") as f:
        o = f.read().strip()
        if o:
            wd = o
except FileNotFoundError:
    pass
print(json.dumps({{
    "type": "a{{sv}}",
    "data": [{{
        "ExecStartEx": {{"type": "a(sasbttttuii)", "data": [[exec_args[0], exec_args, []]]}},
        "WorkingDirectory": {{"type": "s", "data": wd}},
        "Environment": {{"type": "as", "data": env_entries}},
        "EnvironmentFiles": {{"type": "a(sb)", "data": []}},
        "UnsetEnvironment": {{"type": "as", "data": []}},
        "PassEnvironment": {{"type": "as", "data": []}},
        "ExecStartPre": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStartPost": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecCondition": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecReload": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStop": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStopPost": {{"type": "a(sasbttttuii)", "data": []}},
    }}]
}}))
PY
    exit $?
    ;;
esac
exit 1
"#,
            log = sc_log.display(),
            udir = unit_dir.display(),
            unit = daemon_unit.display(),
            wd_ovr = busctl_wd_override.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let test_path = format!("{}:/bin:/usr/bin", sc_bin.display());
    {
        let _env = EnvVarGuard::set_paths(&[
            ("PATH", std::path::Path::new(&test_path)),
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);

        // 1. R64-P2-1: Legacy `main`-format chamber unit (ONLY `PATH`, NO
        //    `XDG_CONFIG_HOME` and NO `CRYO_CHAMBER_DIR`) MUST pass structured
        //    manager verification and reach `systemctl restart`!
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_legacy =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_legacy:#}").contains("systemctl restart failed"),
            "R64-P2-1: legacy main-format chamber unit without XDG_CONFIG_HOME must reach systemctl restart, got: {err_legacy:#}"
        );
        let log_legacy = std::fs::read_to_string(&sc_log).unwrap_or_default();
        assert!(
            log_legacy.contains(" restart "),
            "R64-P2-1: expected systemctl restart call for legacy chamber unit:\n{log_legacy}"
        );

        // 2a. R64-P2-2: Non-executable (`0644`) installed daemon binary MUST be
        //     rejected BEFORE `systemctl restart`.
        std::fs::set_permissions(&svc_exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_nonexec =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_nonexec:#}").contains("missing or not executable"),
            "R64-P2-2: non-executable installed daemon binary must be rejected: {err_nonexec:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R64-P2-2: non-executable daemon binary must NOT invoke systemctl restart"
        );

        // 2b. R64-P2-2: Missing installed daemon binary MUST be rejected BEFORE
        //     `systemctl restart`.
        std::fs::remove_file(&svc_exe).unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_missing =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_missing:#}").contains("missing or not executable"),
            "R64-P2-2: missing installed daemon binary must be rejected: {err_missing:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R64-P2-2: missing daemon binary must NOT invoke systemctl restart"
        );
        // Restore executable binary for R64-P2-3 checks.
        std::fs::write(&svc_exe, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&svc_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 3a. R64-P2-3: Unit declaring `CRYO_CHAMBER_DIR` pointing to ANOTHER
        //     chamber MUST be rejected BEFORE `systemctl restart`.
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nEnvironment=\"CRYO_CHAMBER_DIR={other}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                other = canon_other.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_bad_env =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_bad_env:#}").contains("CRYO_CHAMBER_DIR")
                && format!("{err_bad_env:#}").contains("does not match pinned chamber"),
            "R64-P2-3: mismatched CRYO_CHAMBER_DIR must be rejected: {err_bad_env:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R64-P2-3: mismatched CRYO_CHAMBER_DIR must NOT invoke systemctl restart"
        );

        // 3b. R64-P2-3: Unit declaring `WorkingDirectory` pointing to ANOTHER
        //     chamber MUST be rejected BEFORE `systemctl restart`.
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={other}\nEnvironment=\"PATH={svc_path}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                other = canon_other.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_bad_wd =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_bad_wd:#}").contains("WorkingDirectory")
                && format!("{err_bad_wd:#}").contains("does not match pinned chamber"),
            "R64-P2-3: mismatched WorkingDirectory must be rejected: {err_bad_wd:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R64-P2-3: mismatched WorkingDirectory must NOT invoke systemctl restart"
        );

        // 3c. R64-P2-3: On-disk `WorkingDirectory` matches, but `busctl`
        //     reports a stale cached `WorkingDirectory` pointing elsewhere ->
        //     MUST be rejected BEFORE `systemctl restart`!
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        std::fs::write(&busctl_wd_override, format!("{}\n", canon_other.display())).unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_stale_wd =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_stale_wd:#}").contains("WorkingDirectory")
                && format!("{err_stale_wd:#}").contains("does not match validated unit"),
            "R64-P2-3: stale manager-cached WorkingDirectory must be rejected: {err_stale_wd:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R64-P2-3: stale manager-cached WorkingDirectory must NOT invoke systemctl restart"
        );
        let _ = std::fs::remove_file(&busctl_wd_override);
    }

    // 6. R64-P2-7: `lock_exclusive_in_existing_dir_with_timeout_and_cancel`
    //    aborts promptly on cancel and never recreates a missing root dir.
    {
        let ch_cancel = ws.join("r64-cancel-lock");
        std::fs::create_dir_all(ch_cancel.join(".cryo")).unwrap();
        let lock_path = lifecycle_lock_path(&ch_cancel);
        let _holder =
            crate::persistence::FileLock::lock_exclusive_in_existing_dir(&ch_cancel, &lock_path)
                .unwrap();
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled_bg = std::sync::Arc::clone(&cancelled);
        let flipper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            cancelled_bg.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let started = std::time::Instant::now();
        let err =
            crate::persistence::FileLock::lock_exclusive_in_existing_dir_with_timeout_and_cancel(
                &ch_cancel,
                &lock_path,
                std::time::Duration::from_secs(5),
                || cancelled.load(std::sync::atomic::Ordering::SeqCst),
            )
            .unwrap_err();
        flipper.join().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "R64-P2-7: cancelled wait must abort promptly instead of blocking until timeout"
        );
        let missing_root = ws.join("r64-nonexistent-root");
        let err_missing =
            crate::persistence::FileLock::lock_exclusive_in_existing_dir_with_timeout_and_cancel(
                &missing_root,
                &lifecycle_lock_path(&missing_root),
                std::time::Duration::from_secs(1),
                || false,
            )
            .unwrap_err();
        assert_eq!(err_missing.kind(), std::io::ErrorKind::NotFound);
        assert!(
            !missing_root.exists(),
            "R64-P2-7: lock wait must never recreate a missing chamber root"
        );
    }

    // 7. R64-P2-8: `ChamberDirPin::remove_child_file("cryo.toml")` unlinks
    //    strictly from the retained FD and NEVER removes a replacement
    //    chamber's `cryo.toml`.
    {
        let slot = ws.join("r64-unlinkat-slot");
        let moved = tmp.path().join("r64-unlinkat-moved");
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("cryo.toml"), "agent = \"orig\"\n").unwrap();
        let orig_pin = ChamberDirPin::capture(&slot).unwrap();

        std::fs::rename(&slot, &moved).unwrap();
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("cryo.toml"), "agent = \"replacement\"\n").unwrap();

        orig_pin.remove_child_file("cryo.toml").unwrap();
        assert!(
            !moved.join("cryo.toml").exists(),
            "R64-P2-8: descriptor-relative unlink must remove original directory's cryo.toml"
        );
        assert_eq!(
            std::fs::read_to_string(slot.join("cryo.toml")).unwrap(),
            "agent = \"replacement\"\n",
            "R64-P2-8: replacement directory's cryo.toml MUST survive untouched!"
        );
    }

    // 8. R65-P2-7: Legacy Linux chamber unit (without explicit
    //    `CRYO_CHAMBER_DIR`) MUST inspect `systemd --user` Manager.Environment
    //    and reject an inherited `CRYO_CHAMBER_DIR` pointing at another dir!
    {
        let mgr_env_file = tmp.path().join("r65-mgr-env");
        std::fs::write(
            &mock_busctl,
            format!(
                r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*)
    printf '{{"type":"as","data":["%s"]}}\n' "{udir}"
    exit 0
    ;;
  *"Manager Environment"*)
    if [ -f "{flip_deact}" ]; then
      printf 'deactivating\n' > "{astate_file}"
    fi
    if [ -f "{menv}" ]; then
      cat "{menv}"
    else
      printf '{{"type":"as","data":[]}}\n'
    fi
    exit 0
    ;;
  *"Properties GetAll"*)
    python3 - "{unit}" <<'PY'
import json, shlex, sys
exec_args, env_entries, wd = [], [], ""
with open(sys.argv[1], "r", encoding="utf-8") as f:
    for line in f:
        s = line.strip()
        if s.startswith("ExecStart="):
            exec_args = shlex.split(s[len("ExecStart="):])
        elif s.startswith("WorkingDirectory="):
            wd = s[len("WorkingDirectory="):].replace("%%", "%")
        elif s.startswith("Environment="):
            env_entries.extend(shlex.split(s[len("Environment="):]))
print(json.dumps({{
    "type": "a{{sv}}",
    "data": [{{
        "ExecStartEx": {{"type": "a(sasbttttuii)", "data": [[exec_args[0], exec_args, []]]}},
        "WorkingDirectory": {{"type": "s", "data": wd}},
        "Environment": {{"type": "as", "data": env_entries}},
        "EnvironmentFiles": {{"type": "a(sb)", "data": []}},
        "UnsetEnvironment": {{"type": "as", "data": []}},
        "PassEnvironment": {{"type": "as", "data": []}},
        "ExecStartPre": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStartPost": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecCondition": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecReload": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStop": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStopPost": {{"type": "a(sasbttttuii)", "data": []}},
    }}]
}}))
PY
    exit $?
    ;;
esac
exit 1
"#,
                log = sc_log.display(),
                udir = unit_dir.display(),
                menv = mgr_env_file.display(),
                unit = daemon_unit.display(),
                flip_deact = flip_deactivating_trigger.display(),
                astate_file = active_state_override.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&mock_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

        let _env = EnvVarGuard::set_paths(&[
            ("PATH", std::path::Path::new(&test_path)),
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);

        // Legacy unit without explicit `CRYO_CHAMBER_DIR`, while systemd user
        // manager environment exports `CRYO_CHAMBER_DIR=<other>`.
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        std::fs::write(
            &mgr_env_file,
            format!(
                "{{\"type\":\"as\",\"data\":[\"CRYO_CHAMBER_DIR={}\"]}}\n",
                canon_other.display()
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_inherited =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_inherited:#}").contains("CRYO_CHAMBER_DIR")
                && format!("{err_inherited:#}").contains("does not match pinned chamber"),
            "R65-P2-7: inherited Manager.Environment CRYO_CHAMBER_DIR must be rejected: {err_inherited:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R65-P2-7: mismatched inherited CRYO_CHAMBER_DIR must NOT reach systemctl restart"
        );
        let _ = std::fs::remove_file(&mgr_env_file);

        // 8b. R66-P2-10 (Linux): Relative `XDG_STATE_HOME` / `XDG_DATA_HOME`
        //     (either declared explicitly in the unit OR inherited from
        //     `Manager.Environment` when omitted) MUST be rejected BEFORE
        //     `systemctl restart`!
        std::fs::write(
            &mgr_env_file,
            "{\"type\":\"as\",\"data\":[\"XDG_STATE_HOME=relative-state\"]}\n",
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_inh_state =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_inh_state:#}").contains("XDG_STATE_HOME")
                && format!("{err_inh_state:#}").contains("relative path"),
            "R66-P2-10: inherited relative XDG_STATE_HOME must be rejected: {err_inh_state:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R66-P2-10: inherited relative XDG_STATE_HOME must NOT invoke systemctl restart"
        );
        std::fs::write(
            &mgr_env_file,
            "{\"type\":\"as\",\"data\":[\"XDG_DATA_HOME=relative-data\"]}\n",
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_inh_data =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_inh_data:#}").contains("XDG_DATA_HOME")
                && format!("{err_inh_data:#}").contains("relative path"),
            "R66-P2-10: inherited relative XDG_DATA_HOME must be rejected: {err_inh_data:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R66-P2-10: inherited relative XDG_DATA_HOME must NOT invoke systemctl restart"
        );
        let _ = std::fs::remove_file(&mgr_env_file);

        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nEnvironment=\"CRYO_CHAMBER_DIR={dir}\"\nEnvironment=\"XDG_STATE_HOME=rel-unit-state\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_unit_state =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_unit_state:#}").contains("XDG_STATE_HOME")
                && format!("{err_unit_state:#}").contains("relative path"),
            "R66-P2-10: explicit relative XDG_STATE_HOME in unit must be rejected: {err_unit_state:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R66-P2-10: explicit relative XDG_STATE_HOME must NOT invoke systemctl restart"
        );

        // 9. R65-P2-9 (Linux): Unit invoking `cryo status` instead of `cryo daemon`
        //    MUST be rejected BEFORE `systemctl restart`!
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"status\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nEnvironment=\"CRYO_CHAMBER_DIR={dir}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_bad_argv =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_bad_argv:#}").contains("not a valid `cryo daemon` invocation"),
            "R65-P2-9: invalid chamber daemon argv (`cryo status`) must be rejected: {err_bad_argv:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R65-P2-9: invalid chamber daemon argv must NOT reach systemctl restart"
        );

        // 9b. R67-P2-15 (Linux): Symlinked `ExecStart` (`link_dir/cryo ->
        //     real_dir/cryo`) resolves bare agent runner beside `real_dir`
        //     (matching `std::env::current_exe()`), NOT `link_dir`!
        let real_exe_dir = tmp.path().join("r67-real-exe-dir");
        let link_exe_dir = tmp.path().join("r67-link-exe-dir");
        std::fs::create_dir_all(&real_exe_dir).unwrap();
        std::fs::create_dir_all(&link_exe_dir).unwrap();
        let real_cryo = real_exe_dir.join("cryo");
        let link_cryo = link_exe_dir.join("cryo");
        let sibling_agent = real_exe_dir.join("r67-sibling-agent");
        std::fs::write(&real_cryo, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&real_cryo, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&sibling_agent, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&sibling_agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&real_cryo, &link_cryo).unwrap();
        let prev_toml = std::fs::read_to_string(canon_chamber.join("cryo.toml")).unwrap();
        std::fs::write(
            canon_chamber.join("cryo.toml"),
            "agent = \"r67-sibling-agent\"\n",
        )
        .unwrap();
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={empty_path}\"\nEnvironment=\"CRYO_CHAMBER_DIR={dir}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = link_cryo.display(),
                empty_path = link_exe_dir.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_sym_runner =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_sym_runner:#}").contains("systemctl restart failed"),
            "R67-P2-15: symlinked ExecStart must find sibling runner beside canonical target and reach systemctl restart, got: {err_sym_runner:#}"
        );
        std::fs::write(canon_chamber.join("cryo.toml"), prev_toml).unwrap();

        // 9c. R67-P2-16 (Linux): Legacy PATH-only hub unit with relative
        //     `XDG_STATE_HOME` in `Manager.Environment` is rejected by
        //     `service::snapshot` BEFORE setup mutates anything!
        let hub_dir = tmp.path().join("r67-p2-16-hub-state");
        std::fs::create_dir_all(&hub_dir).unwrap();
        let hub_label = crate::service::service_label("hub", &hub_dir);
        let hub_unit = unit_dir.join(format!("{hub_label}.service"));
        std::fs::write(
            &hub_unit,
            format!(
                "[Unit]\nDescription=Cryohub\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nEnvironment=\"PATH={svc_path}\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        std::fs::write(
            &mgr_env_file,
            "{\"type\":\"as\",\"data\":[\"XDG_STATE_HOME=rel-hub-state\"]}\n",
        )
        .unwrap();
        let err_hub_snap = crate::service::snapshot("hub", &hub_dir).unwrap_err();
        assert!(
            format!("{err_hub_snap:#}").contains("XDG_STATE_HOME")
                && format!("{err_hub_snap:#}").contains("relative path"),
            "R67-P2-16: legacy PATH-only hub snapshot must reject relative Manager.Environment XDG_STATE_HOME: {err_hub_snap:#}"
        );
        let _ = std::fs::remove_file(&mgr_env_file);
        let _ = std::fs::remove_file(&hub_unit);

        // 9c.2. R67-P2-14 (Linux): Unit transitions to `deactivating` AFTER
        //       initial inspection (while querying Manager.Environment / runner
        //       preflight) -> post-preflight revalidation catches it and refuses
        //       BEFORE `systemctl restart`!
        std::fs::write(
            &daemon_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon ({dir})\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nWorkingDirectory={dir}\nEnvironment=\"PATH={svc_path}\"\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                dir = canon_chamber.display(),
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&active_state_override);
        std::fs::write(&flip_deactivating_trigger, "1").unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let err_deact =
            restart_chamber(&canon_chamber, std::path::Path::new("/bin/sh")).unwrap_err();
        let _ = std::fs::remove_file(&flip_deactivating_trigger);
        let _ = std::fs::remove_file(&active_state_override);
        assert!(
            format!("{err_deact:#}").contains("deactivating"),
            "R67-P2-14 (Linux): post-preflight transition to deactivating must be caught, got: {err_deact:#}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R67-P2-14 (Linux): post-preflight deactivating unit MUST NOT reach systemctl restart"
        );
    }

    // 9d. R67-P2-12: Direct restart (`CRYO_NO_SERVICE=1`) rejects symlinked
    //     `cryo.log` BEFORE stopping a healthy running daemon!
    {
        let ch = tmp.path().join("r67-p2-12-direct-symlink-log");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        let canon = ch.canonicalize().unwrap();
        std::fs::write(canon.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(canon.join("plan.md"), "# Plan\n").unwrap();
        let st_live = CryoState {
            session_number: 1,
            pid: Some(std::process::id()),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("r67-direct-inst".into()),
            run_id: Some("r67-direct-run".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(&canon), &st_live).unwrap();
        let outside_log = tmp.path().join("r67-outside.log");
        std::fs::write(&outside_log, "").unwrap();
        std::os::unix::fs::symlink(&outside_log, canon.join("cryo.log")).unwrap();

        let _env = EnvVarGuard::set_paths(&[
            ("CRYO_NO_SERVICE", std::path::Path::new("1")),
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);
        let err_log = restart_chamber(&canon, std::path::Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_log:#}").contains("cryo.log"),
            "R67-P2-12: symlinked cryo.log must be rejected before stopping daemon: {err_log:#}"
        );
        // `timer.json` PID must still be intact (stop_chamber was NEVER reached!).
        let after = state::load_state(&state::state_path(&canon))
            .unwrap()
            .unwrap();
        assert_eq!(
            after.pid,
            Some(std::process::id()),
            "R67-P2-12: healthy daemon PID must NOT be cleared/stopped when cryo.log is a symlink"
        );
    }

    // 10. R65-P2-10: Shared hub bind-host syntax validation rejects bracketed
    //     IPv6 (`[::1]`), whitespace-padded hosts (` 127.0.0.1 `), empty host,
    //     and `host:port`, while preserving bare IPv4/IPv6 and DNS hostnames.
    {
        for bad in [
            "[::1]",
            "[127.0.0.1]",
            " 127.0.0.1 ",
            "127.0.0.1 ",
            "",
            "127.0.0.1:8765",
            "http://127.0.0.1",
            "foo bar",
        ] {
            assert!(
                crate::hub::config::validate_bind_policy(bad, false).is_err(),
                "R65-P2-10: open-mode must reject invalid bind host '{bad}'"
            );
            assert!(
                crate::hub::config::validate_bind_policy(bad, true).is_err(),
                "R65-P2-10: public-mode must reject invalid bind host '{bad}'"
            );
        }
        for ok_open in ["127.0.0.1", "::1", "localhost"] {
            crate::hub::config::validate_bind_policy(ok_open, false).unwrap();
        }
        for ok_public in ["0.0.0.0", "::", "mybox.local", "hub.example.com"] {
            assert!(crate::hub::config::validate_bind_policy(ok_public, false).is_err());
            crate::hub::config::validate_bind_policy(ok_public, true).unwrap();
        }
    }

    // 11. R65-P2-11: `remove_owned_child_dir_all` propagates non-`NotFound`
    //     `openat` failures (such as a symlink or regular file replacing the
    //     child) instead of silently returning `Ok(())`.
    {
        let p211_ws = tmp.path().join("r65-p2-11-ws");
        std::fs::create_dir_all(&p211_ws).unwrap();
        let ws_pin = ChamberDirPin::capture(&p211_ws).unwrap();
        let child_pin = ws_pin
            .create_exclusive_child_with_hook("child", None)
            .unwrap();
        let child_path = p211_ws.join("child");

        // Replace directory with a regular file -> `openat(O_DIRECTORY)` fails
        // with ENOTDIR, which MUST propagate as Err (NOT Ok(())!) and leave
        // the file intact!
        std::fs::remove_dir(&child_path).unwrap();
        std::fs::write(&child_path, "keep-me").unwrap();
        let err_enotdir = ws_pin
            .remove_owned_child_dir_all(&child_pin, "child")
            .unwrap_err();
        assert!(
            format!("{err_enotdir:#}").contains("failed to open owned chamber directory"),
            "R65-P2-11: non-NotFound openat failure must propagate Err: {err_enotdir:#}"
        );
        assert_eq!(std::fs::read_to_string(&child_path).unwrap(), "keep-me");

        // Confirmed absence (ENOENT) still returns Ok(()).
        std::fs::remove_file(&child_path).unwrap();
        ws_pin
            .remove_owned_child_dir_all(&child_pin, "child")
            .unwrap();
    }

    // 12. R76-P2-3, R68-P2-13, R68-P2-18:
    //     - A failed archive preflight preserves the live runtime and its
    //       generation. A completed reset retires that generation.
    //     - `acquire_lifecycle_lock` and `chamber_reset_lock` NEVER recreate a
    //       deleted chamber directory!
    //     - Direct `restart_chamber` rejects a non-executable daemon binary
    //       BEFORE stopping a healthy running daemon!
    {
        // R68-P2-13: Missing chamber dir is NEVER recreated by lifecycle/reset locks.
        let gone = tmp.path().join("r68-p2-13-deleted-chamber");
        assert!(acquire_lifecycle_lock(&gone).is_err());
        assert!(
            !gone.exists(),
            "R68-P2-13: acquire_lifecycle_lock must NOT recreate deleted chamber"
        );
        assert!(chamber_reset_lock(&gone).is_err());
        assert!(
            !gone.exists(),
            "R68-P2-13: chamber_reset_lock must NOT recreate deleted chamber"
        );

        let ch_gen = tmp.path().join("r76-p2-3-gen-order");
        std::fs::create_dir_all(ch_gen.join(".cryo")).unwrap();
        std::fs::write(ch_gen.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(ch_gen.join("cryo.log"), b"live log").unwrap();
        std::fs::write(ch_gen.join("history"), "not-a-dir").unwrap();
        let old_generation = chamber_generation_checked(&ch_gen).unwrap();
        assert!(archive_runtime(&ch_gen).is_err());
        assert_eq!(chamber_generation_checked(&ch_gen).unwrap(), old_generation);
        assert_eq!(std::fs::read(ch_gen.join("cryo.log")).unwrap(), b"live log");

        std::fs::remove_file(ch_gen.join("history")).unwrap();
        let archive = archive_runtime(&ch_gen).unwrap();
        assert_ne!(chamber_generation_checked(&ch_gen).unwrap(), old_generation);
        assert_eq!(
            std::fs::read(archive.join("cryo.log")).unwrap(),
            b"live log"
        );
        assert!(!ch_gen.join("cryo.log").exists());

        // R68-P2-18: Direct restart rejects non-executable `cryo` binary BEFORE stopping live daemon!
        let ch_exe = tmp.path().join("r68-p2-18-nonexec-daemon");
        std::fs::create_dir_all(ch_exe.join(".cryo")).unwrap();
        let canon_exe_ch = ch_exe.canonicalize().unwrap();
        std::fs::write(
            canon_exe_ch.join("cryo.toml"),
            "agent = \"/bin/sh -c true\"\n",
        )
        .unwrap();
        std::fs::write(canon_exe_ch.join("plan.md"), "# Plan\n").unwrap();
        let live_st = CryoState {
            session_number: 2,
            pid: Some(std::process::id()),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("r68-nonexec-inst".into()),
            run_id: Some("r68-nonexec-run".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(&canon_exe_ch), &live_st).unwrap();
        let nonexec_cryo = tmp.path().join("nonexec-cryo");
        std::fs::write(&nonexec_cryo, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&nonexec_cryo, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _env = EnvVarGuard::set_paths(&[
            ("CRYO_NO_SERVICE", std::path::Path::new("1")),
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);
        let err_nonexec = restart_chamber(&canon_exe_ch, &nonexec_cryo).unwrap_err();
        assert!(
            format!("{err_nonexec:#}").contains("not executable"),
            "R68-P2-18: expected non-executable daemon binary error, got: {err_nonexec:#}"
        );
        let after_nonexec = state::load_state(&state::state_path(&canon_exe_ch))
            .unwrap()
            .unwrap();
        assert_eq!(
            after_nonexec.pid,
            Some(std::process::id()),
            "R68-P2-18: healthy daemon PID must NOT be touched when replacement binary is non-executable"
        );
    }

    // 13. R68-P2-23 (Linux): Partially-pinned hub unit (sets `XDG_CONFIG_HOME`
    //     explicitly, omits `XDG_STATE_HOME`) inheriting a relative
    //     `XDG_STATE_HOME` from systemd `Manager.Environment` MUST be rejected
    //     by `service::snapshot`!
    {
        let mgr_env_p23 = tmp.path().join("r68-p2-23-mgr-env");
        let hub_dir_p23 = tmp.path().join("r68-p2-23-hub");
        std::fs::create_dir_all(&hub_dir_p23).unwrap();
        let hub_label_p23 = crate::service::service_label("hub", &hub_dir_p23);
        let hub_unit_p23 = unit_dir.join(format!("{hub_label_p23}.service"));
        std::fs::write(
            &hub_unit_p23,
            format!(
                "[Unit]\nDescription=Cryohub\n\n[Service]\nExecStart=\"{exe}\" \"daemon\"\nEnvironment=\"PATH={svc_path}\"\nEnvironment=\"XDG_CONFIG_HOME={cfg}\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
                exe = svc_exe.display(),
                svc_path = svc_bin.display(),
                cfg = cfg_home.display(),
            ),
        )
        .unwrap();
        std::fs::write(
            &mgr_env_p23,
            "{\"type\":\"as\",\"data\":[\"XDG_STATE_HOME=rel-partial-state\"]}\n",
        )
        .unwrap();
        std::fs::write(
            &mock_busctl,
            format!(
                r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*) printf '{{"type":"as","data":["%s"]}}\n' "{udir}"; exit 0 ;;
  *"Manager Environment"*) cat "{menv}"; exit 0 ;;
  *"Properties GetAll"*)
    python3 - "{unit}" <<'PY'
import json, shlex, sys
exec_args = []
env_entries = []
with open(sys.argv[1], "r", encoding="utf-8") as f:
    for line in f:
        s = line.strip()
        if s.startswith("ExecStart="):
            exec_args = shlex.split(s[len("ExecStart="):])
        elif s.startswith("Environment="):
            env_entries.extend(shlex.split(s[len("Environment="):]))
print(json.dumps({{
    "type": "a{{sv}}",
    "data": [{{
        "ExecStartEx": {{"type": "a(sasbttttuii)", "data": [[exec_args[0], exec_args, []]]}},
        "WorkingDirectory": {{"type": "s", "data": ""}},
        "Environment": {{"type": "as", "data": env_entries}},
        "EnvironmentFiles": {{"type": "a(sb)", "data": []}},
        "UnsetEnvironment": {{"type": "as", "data": []}},
        "PassEnvironment": {{"type": "as", "data": []}},
        "ExecStartPre": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStartPost": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecCondition": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecReload": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStop": {{"type": "a(sasbttttuii)", "data": []}},
        "ExecStopPost": {{"type": "a(sasbttttuii)", "data": []}},
    }}]
}}))
PY
    exit $?
    ;;
esac
exit 1
"#,
                udir = unit_dir.display(),
                menv = mgr_env_p23.display(),
                unit = hub_unit_p23.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&mock_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _env = EnvVarGuard::set_paths(&[
            ("PATH", std::path::Path::new(&test_path)),
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);
        let err_partial = crate::service::snapshot("hub", &hub_dir_p23).unwrap_err();
        assert!(
            format!("{err_partial:#}").contains("XDG_STATE_HOME")
                && format!("{err_partial:#}").contains("relative path"),
            "R68-P2-23: partially-pinned hub snapshot must reject relative inherited XDG_STATE_HOME: {err_partial:#}"
        );
        let _ = std::fs::remove_file(&hub_unit_p23);
    }
}

#[cfg(unix)]
#[test]
fn round70_p2_14_p2_15_fallback_restore_and_undo_inplace_edit() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. R70-P2-14: When BOTH `renameat_dir_exchange` AND `renameat_dir_noreplace`
    //    return `ENOSYS`, a concurrent in-place edit to `.gitignore` between
    //    initial read and isolation MUST be restored via the hard-link fallback
    //    (NOT stranded under `.cryo-ciso.*` where a retry would see an absent
    //    `.gitignore` and wipe existing rules!).
    {
        let dir = tmp.path().join("r70-p2-14-gitignore");
        std::fs::create_dir_all(&dir).unwrap();
        let gi = dir.join(".gitignore");
        let orig = b"target/\n";
        std::fs::write(&gi, orig).unwrap();
        let pin = ChamberDirPin::capture(&dir).unwrap();
        let (read_bytes, orig_id, _) = pin
            .read_child_file_with_id_and_mode_bounded(".gitignore", 64 * 1024)
            .unwrap()
            .unwrap();
        assert_eq!(read_bytes.as_slice(), orig);

        // Concurrent user edit appended a rule in place before publication!
        let concurrent_edit = b"target/\nsecrets.env\n";
        std::fs::write(&gi, concurrent_edit).unwrap();

        struct EnosysGuard;
        impl Drop for EnosysGuard {
            fn drop(&mut self) {
                crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|c| c.set(false));
            }
        }
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|c| c.set(true));
        let _guard = EnosysGuard;

        let res = pin
            .publish_child_file_if_matches_with_sync(
                ".gitignore",
                Some((orig_id, orig)),
                b"target/\n.cryo/\n",
                0o644,
                &|p: &ChamberDirPin| p.sync_dir(),
            )
            .unwrap();
        assert!(
            res.is_none(),
            "R70-P2-14: concurrent edit must return Ok(None) after restoring .gitignore"
        );
        assert_eq!(
            std::fs::read(&gi).unwrap(),
            concurrent_edit,
            "R70-P2-14: .gitignore MUST be restored with concurrent user rules intact (not stranded in .cryo-ciso.*!)"
        );
        let stranded: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".cryo-ciso."))
            .collect();
        assert!(
            stranded.is_empty(),
            "R70-P2-14: no stranded .cryo-ciso.* file may remain after successful hard-link restore: {stranded:?}"
        );
    }

    // 2. R70-P2-15: `rollback_child_file_if_matches_with_hook` undo exchange
    //    MUST verify exact bytes (not just `(dev, ino)`) before unlinking `c_tmp`
    //    so an in-place edit arriving on the live file right after the first
    //    exchange is PRESERVED instead of deleted!
    {
        let dir = tmp.path().join("r70-p2-15-undo-inplace");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("config.toml");
        let orig = b"orig = 1\n";
        let published = b"pub  = 2\n";
        let pin = ChamberDirPin::capture(&dir).unwrap();
        let pub_id = pin
            .write_child_file_atomic_with_id("config.toml", published, 0o600)
            .unwrap();

        let target_before = target.clone();
        let target_after = target.clone();
        TEST_AFTER_ROLLBACK_EXCHANGE_HOOK.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |_| {
                // Modify live `config.toml` (which holds staged `orig`!) IN PLACE
                // right after the first exchange, BEFORE the undo exchange runs!
                // Same inode (`staged_id`), DIFFERENT bytes!
                std::fs::write(&target_after, b"inplace-edit-during-undo!\n").unwrap();
            }));
        });
        let err = pin
            .rollback_child_file_if_matches_with_hook(
                "config.toml",
                pub_id,
                published,
                Some(orig),
                0o600,
                Some(&|| {
                    // Cause the displaced live file to mismatch `published` so
                    // rollback takes the undo-exchange path!
                    std::fs::write(&target_before, b"external-concurrent-edit\n").unwrap();
                }),
            )
            .unwrap_err();
        assert!(format!("{err:#}").contains("changed"));
        assert!(
            format!("{err:#}").contains(".cryo-rbn."),
            "R72-P3-2: rollback exchange recovery error MUST report preserved .cryo-rbn.* path, got: {err:#}"
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"external-concurrent-edit\n",
            "R70-P2-15: external edit must be restored to live target"
        );
        // The in-place edit written to the staged rollback file BEFORE undo
        // exchange MUST be preserved in `.cryo-rbn.*` (NOT unlinked!).
        let preserved: Vec<Vec<u8>> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cryo-rbn."))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        assert_eq!(
            preserved,
            vec![b"inplace-edit-during-undo!\n".to_vec()],
            "R70-P2-15: undo exchange MUST NOT unlink c_tmp when its bytes were modified in place!"
        );
    }
}

#[cfg(unix)]
#[test]
fn round71_p2_5_launch_readiness_rejects_replacement_chamber_daemon() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::tempdir().unwrap();
    let live_dir = tmp.path().join("r71-p2-5-chamber");
    let moved_dir = tmp.path().join("r71-p2-5-moved");
    let repl_dir = tmp.path().join("r71-p2-5-repl");
    std::fs::create_dir_all(live_dir.join(".cryo")).unwrap();
    std::fs::create_dir_all(repl_dir.join(".cryo")).unwrap();

    // Capture the original chamber pin BEFORE replacement!
    let orig_pin = ChamberDirPin::capture(&live_dir).unwrap();

    // Prepare a replacement chamber with a live responding daemon socket + timer!
    let repl_state = CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("repl-inst".into()),
        run_id: Some("repl-run".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    state::save_state(&state::state_path(&repl_dir), &repl_state).unwrap();

    // Swap replacement chamber into `live_dir` BEFORE readiness completes!
    std::fs::rename(&live_dir, &moved_dir).unwrap();
    std::fs::rename(&repl_dir, &live_dir).unwrap();
    let sock_p = crate::socket::socket_path(&live_dir);
    let listener = UnixListener::bind(&sock_p).unwrap();
    listener.set_nonblocking(true).unwrap();
    let srv = std::thread::spawn(move || {
        let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < dl {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut r = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = r.read_line(&mut line);
                    let _ = stream.write_all(b"{\"ok\":true,\"message\":\"pong\"}\n");
                    let _ = stream.flush();
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let err = wait_for_live_daemon_with_pin_until(
        &orig_pin,
        Some("orig-run"),
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )
    .unwrap_err();
    let _ = srv.join();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("replaced") || msg.contains("retargeted") || msg.contains("changed"),
        "R71-P2-5: readiness polling MUST reject a replacement chamber swapped into the same pathname, got: {msg}"
    );

    // R72-P3-1: Even when `expected_run_id` is `None`, changing `timer.json.run_id`
    // between Ping and Pong (while keeping `instance_id` and live `pid` identical!)
    // MUST NOT satisfy readiness!
    {
        let r_dir = tmp.path().join("r72-p3-1-run-drift");
        std::fs::create_dir_all(r_dir.join(".cryo")).unwrap();
        let r_pin = ChamberDirPin::capture(&r_dir).unwrap();
        let st_initial = CryoState {
            session_number: 1,
            pid: Some(std::process::id()),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("same-inst".into()),
            run_id: Some("run-before-probe".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        state::save_state(&state::state_path(&r_dir), &st_initial).unwrap();
        let sock_p = crate::socket::socket_path(&r_dir);
        let listener = UnixListener::bind(&sock_p).unwrap();
        listener.set_nonblocking(true).unwrap();
        let r_dir_srv = r_dir.clone();
        let srv2 = std::thread::spawn(move || {
            let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut count = 0u32;
            while std::time::Instant::now() < dl {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        count += 1;
                        let _ = stream.set_nonblocking(false);
                        let mut r = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        let _ = r.read_line(&mut line);
                        // Mutate `run_id` on every Ping before sending Pong so
                        // `st2.run_id != st.run_id` while `instance_id` and
                        // `pid` stay unchanged!
                        let mutated = CryoState {
                            session_number: 1,
                            pid: Some(std::process::id()),
                            agent_override: None,
                            max_session_duration_override: None,
                            instance_id: Some("same-inst".into()),
                            run_id: Some(format!("run-mutated-{count}")),
                            session_active: false,
                            previous_session_crashed: false,
                        };
                        let _ = state::save_state(&state::state_path(&r_dir_srv), &mutated);
                        let _ = stream.write_all(b"{\"ok\":true,\"message\":\"pong\"}\n");
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        let err = wait_for_live_daemon_with_pin_until(
            &r_pin,
            None,
            std::time::Instant::now() + std::time::Duration::from_millis(600),
        )
        .unwrap_err();
        let _ = srv2.join();
        assert!(
            format!("{err:#}").contains("did not start"),
            "R72-P3-1: run_id drift across Ping/Pong must NOT be accepted even when expected_run_id is None, got: {err:#}"
        );
    }
}

#[cfg(unix)]
#[test]
fn round71_filesystem_recovery_isolation_undo_and_rollback_eio() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. R71-P2-13: Under `TEST_FORCE_RENAMEAT_FLAGS_ENOSYS = true`, live-source
    //    isolation captures via ONE atomic `renameat` into a private `.cryo-*`
    //    dir (NEVER `linkat`+`unlinkat` on a live source). Verify both CAS
    //    publish succeeds cleanly with zero leftover `.cryo-*`
    //    dirs, and concurrent replacement is preserved untouched.
    {
        let dir = tmp.path().join("r71-p2-13-enosys");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join(".gitignore");
        std::fs::write(&target, b"orig\n").unwrap();
        let pin = ChamberDirPin::capture(&dir).unwrap();
        let (orig_bytes, orig_id, orig_mode) = pin
            .read_child_file_with_id_and_mode_bounded(".gitignore", 64 * 1024)
            .unwrap()
            .unwrap();

        struct ResetFlags;
        impl Drop for ResetFlags {
            fn drop(&mut self) {
                crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(false));
            }
        }
        let _guard = ResetFlags;
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(true));

        // (a) Concurrent in-place edit before ENOSYS publish -> must restore edit
        //     and return `Ok(None)` with zero leftover `.cryo-ciso.*` dirs.
        std::fs::write(&target, b"editor-concurrent\n").unwrap();
        let res = pin
            .publish_child_file_if_matches_with_sync(
                ".gitignore",
                Some((orig_id, &orig_bytes)),
                b"orig\n.cryo/\n",
                orig_mode,
                &|p: &ChamberDirPin| p.sync_dir(),
            )
            .unwrap();
        assert!(res.is_none(), "R71-P2-13: mismatch must return Ok(None)");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"editor-concurrent\n",
            "R71-P2-13: concurrent edit must remain intact"
        );

        // (b) Clean publish under ENOSYS succeeds and removes private iso dir.
        let (cur_bytes, cur_id, cur_mode) = pin
            .read_child_file_with_id_and_mode_bounded(".gitignore", 64 * 1024)
            .unwrap()
            .unwrap();
        let pub_res = pin
            .publish_child_file_if_matches_with_sync(
                ".gitignore",
                Some((cur_id, &cur_bytes)),
                b"editor-concurrent\n.cryo/\n",
                cur_mode,
                &|p: &ChamberDirPin| p.sync_dir(),
            )
            .unwrap();
        assert!(pub_res.is_some());
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"editor-concurrent\n.cryo/\n"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cryo-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "R71-P2-13: no leftover .cryo-* isolation dirs after clean ENOSYS publish: {leftovers:?}"
        );
    }

    // 2. R71-P2-14: When atomic exchange discovers a concurrent in-place edit
    //    AND the undo exchange fails with `EIO`, `publish_child_file_if_matches_with_sync`
    //    MUST return an explicit recovery `Err` naming `.cryo-cas.*` (NEVER
    //    `Ok(None)`!) and preserve the displaced concurrent edit at `.cryo-cas.*`.
    {
        let dir = tmp.path().join("r71-p2-14-undo-eio");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join(".gitignore");
        std::fs::write(&target, b"orig\n").unwrap();
        let pin = ChamberDirPin::capture(&dir).unwrap();
        let (orig_bytes, orig_id, orig_mode) = pin
            .read_child_file_with_id_and_mode_bounded(".gitignore", 64 * 1024)
            .unwrap()
            .unwrap();
        // Modify IN PLACE (preserving inode!) so the first exchange runs and
        // discovers a content mismatch, triggering the undo exchange path!
        std::fs::write(&target, b"concurrent-inplace-edit\n").unwrap();
        TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
        let err = pin
            .publish_child_file_if_matches_with_sync(
                ".gitignore",
                Some((orig_id, &orig_bytes)),
                b"orig\n.cryo/\n",
                orig_mode,
                &|p: &ChamberDirPin| p.sync_dir(),
            )
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains(".cryo-cas."),
            "R71-P2-14: failed undo exchange MUST return Err naming preserved .cryo-cas.* file, got: {msg}"
        );
        let preserved: Vec<Vec<u8>> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cryo-cas."))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        assert_eq!(
            preserved,
            vec![b"concurrent-inplace-edit\n".to_vec()],
            "R71-P2-14: displaced concurrent edit MUST remain preserved at .cryo-cas.*"
        );
    }

    // 3. R71-P2-15: In non-exchange rollback fallback (`ENOSYS`), a publication
    //    error (`EIO`, NOT `AlreadyExists`) MUST NOT delete `c_tmp` (original
    //    rollback bytes) or leave destination missing without recovery: it must
    //    preserve `.cryo-rbn.*` intact, attempt safe restoration of the live
    //    staged file, and name the exact recovery path in `Err`.
    {
        let dir = tmp.path().join("r71-p2-15-rollback-pub-eio");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("config.toml");
        let orig = b"original-contents = 1\n";
        let staged = b"staged-contents = 2\n";
        let pin = ChamberDirPin::capture(&dir).unwrap();
        let pub_id = pin
            .write_child_file_atomic_with_id("config.toml", staged, 0o600)
            .unwrap();

        struct ResetFlags;
        impl Drop for ResetFlags {
            fn drop(&mut self) {
                crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(false));
                TEST_FORCE_ROLLBACK_PUBLISH_EIO.with(|f| f.set(false));
            }
        }
        let _guard = ResetFlags;
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(true));
        TEST_FORCE_ROLLBACK_PUBLISH_EIO.with(|f| f.set(true));

        let err = pin
            .rollback_child_file_if_matches("config.toml", pub_id, staged, Some(orig), 0o600)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains(".cryo-rbn."),
            "R71-P2-15: rollback publish EIO MUST report exact .cryo-rbn.* recovery path, got: {msg}"
        );
        // Live destination was restored to staged copy (not left absent!).
        assert_eq!(
            std::fs::read(&target).unwrap(),
            staged,
            "R71-P2-15: staged file should be safely restored to target on publish EIO"
        );
        // Original rollback copy MUST be preserved intact in `.cryo-rbn.*`!
        let preserved_orig: Vec<Vec<u8>> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cryo-rbn."))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        assert_eq!(
            preserved_orig,
            vec![orig.to_vec()],
            "R71-P2-15: original rollback copy MUST NOT be deleted on non-collision publish EIO!"
        );
    }

    // 4. R72-P2-13: Rapid multi-file rollback publish EIO inside the SAME
    //    directory MUST generate distinct `.cryo-rbn.*` staging names (monotonic
    //    seq + random UUID) with ZERO `EEXIST` collision!
    {
        let dir = tmp.path().join("r72-p2-13-multi-rbn");
        std::fs::create_dir_all(&dir).unwrap();
        let pin = ChamberDirPin::capture(&dir).unwrap();
        let id1 = pin
            .write_child_file_atomic_with_id("requests.json", b"staged-r", 0o600)
            .unwrap();
        let id2 = pin
            .write_child_file_atomic_with_id("service.toml", b"staged-c", 0o600)
            .unwrap();

        struct ResetFlags;
        impl Drop for ResetFlags {
            fn drop(&mut self) {
                crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(false));
                TEST_FORCE_ROLLBACK_PUBLISH_EIO.with(|f| f.set(false));
            }
        }
        let _guard = ResetFlags;
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(true));

        TEST_FORCE_ROLLBACK_PUBLISH_EIO.with(|f| f.set(true));
        let err1 = pin
            .rollback_child_file_if_matches(
                "requests.json",
                id1,
                b"staged-r",
                Some(b"orig-receipt"),
                0o600,
            )
            .unwrap_err();
        assert!(format!("{err1:#}").contains(".cryo-rbn."));

        TEST_FORCE_ROLLBACK_PUBLISH_EIO.with(|f| f.set(true));
        let err2 = pin
            .rollback_child_file_if_matches(
                "service.toml",
                id2,
                b"staged-c",
                Some(b"orig-rc"),
                0o600,
            )
            .unwrap_err();
        let msg2 = format!("{err2:#}");
        assert!(
            msg2.contains(".cryo-rbn.") && !msg2.contains("File exists"),
            "R72-P2-13: second rollback must NOT collide on staging filename (EEXIST), got: {msg2}"
        );
        let mut rbn_contents: Vec<Vec<u8>> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cryo-rbn."))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        rbn_contents.sort();
        assert_eq!(
            rbn_contents,
            vec![b"orig-rc".to_vec(), b"orig-receipt".to_vec()],
            "R72-P2-13: both original rollback copies must be preserved under distinct .cryo-rbn.* names"
        );
    }
}

#[test]
fn round76_startup_timer_snapshot_rejects_replaced_or_deleted_chamber() {
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("CRYO_NO_SERVICE", Path::new("1")),
        ("XDG_CONFIG_HOME", temp.path()),
        ("XDG_STATE_HOME", temp.path()),
    ]);
    for replace in [true, false] {
        let chamber = temp.path().join("chamber");
        let original = temp.path().join("original");
        std::fs::create_dir(&chamber).unwrap();
        std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(chamber.join("plan.md"), "# Plan\n").unwrap();
        let original_timer = serde_json::to_vec(&state(None, Some("original"))).unwrap();
        std::fs::write(chamber.join("timer.json"), &original_timer).unwrap();
        let pin = ChamberDirPin::capture(&chamber).unwrap();
        let original_for_hook = original.clone();
        let replacement_timer = serde_json::to_vec(&state(None, Some("replacement"))).unwrap();
        let replacement_for_hook = replacement_timer.clone();
        TEST_BEFORE_START_TIMER_SNAPSHOT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |dir| {
                if replace {
                    std::fs::rename(dir, original_for_hook).unwrap();
                    std::fs::create_dir(dir).unwrap();
                    std::fs::write(dir.join("timer.json"), replacement_for_hook).unwrap();
                } else {
                    std::fs::remove_dir_all(dir).unwrap();
                }
            }));
        });
        let err = save_state_and_launch_daemon_with_pin(
            &pin,
            Path::new("/bin/sh"),
            &state(None, Some("startup")),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("before taking startup timer snapshot"),
            "{err:#}"
        );
        if replace {
            assert_eq!(
                std::fs::read(chamber.join("timer.json")).unwrap(),
                replacement_timer
            );
            assert_eq!(
                std::fs::read(original.join("timer.json")).unwrap(),
                original_timer
            );
            std::fs::remove_dir_all(&chamber).unwrap();
        } else {
            assert!(!chamber.exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn round76_absent_cas_rolls_back_when_staged_unlink_fails() {
    let dir = tempfile::tempdir().unwrap();
    let pin = ChamberDirPin::capture(dir.path()).unwrap();
    crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|fault| fault.set(true));
    TEST_FORCE_STAGED_UNLINK_EIO.with(|fault| fault.set(true));
    let result = pin.publish_child_file_if_matches_with_sync(
        "target",
        None,
        b"contents",
        0o600,
        &ChamberDirPin::sync_dir,
    );
    crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|fault| fault.set(false));
    let err = result.unwrap_err();
    assert_eq!(
        err.downcast_ref::<std::io::Error>().unwrap().raw_os_error(),
        Some(libc::EIO)
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn round77_p3_4_hardlink_rollback_preserves_concurrent_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let pin = ChamberDirPin::capture(dir.path()).unwrap();
    let target = dir.path().join("target");
    let repl_src = dir.path().join(".winner-tmp");
    let target_hook = target.clone();
    let repl_hook = repl_src.clone();

    crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|fault| fault.set(true));
    TEST_FORCE_STAGED_UNLINK_EIO.with(|fault| fault.set(true));
    TEST_BEFORE_HARDLINK_ROLLBACK_HOOK.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move || {
            // Concurrent writer replaces `target` after `linkat`+failed staged
            // unlink and before rollback isolates `target`.
            std::fs::write(&repl_hook, b"concurrent-winner").unwrap();
            std::fs::rename(&repl_hook, &target_hook).unwrap();
        }));
    });

    let result = pin.publish_child_file_if_matches_with_sync(
        "target",
        None,
        b"staged-loser",
        0o600,
        &ChamberDirPin::sync_dir,
    );
    crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|fault| fault.set(false));

    let err = result.unwrap_err();
    assert_eq!(
        err.downcast_ref::<std::io::Error>().unwrap().raw_os_error(),
        Some(libc::EIO)
    );
    assert_eq!(
        std::fs::read(&target).unwrap(),
        b"concurrent-winner",
        "hard-link rollback must restore/preserve a concurrent destination replacement"
    );
}
