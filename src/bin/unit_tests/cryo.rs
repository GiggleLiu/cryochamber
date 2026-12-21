use super::*;

#[test]
fn terminate_daemon_if_reachable_refuses_when_daemon_lock_held_and_ipc_unreachable() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = cryochamber::persistence::FileLock::lock_exclusive(&lifecycle::daemon_lock_path(
        dir.path(),
    ))
    .unwrap();
    let st = CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("live".into()),
        run_id: None,
        session_active: false,
        previous_session_crashed: false,
    };

    let err = terminate_daemon_if_reachable(dir.path(), &st).unwrap_err();
    assert!(
        err.to_string().contains(".daemon.lock"),
        "expected lock refusal error, got: {err}"
    );
}

#[test]
fn terminate_daemon_if_reachable_accepts_stale_pid_when_lock_free() {
    let dir = tempfile::tempdir().unwrap();
    let st = CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("stale".into()),
        run_id: None,
        session_active: false,
        previous_session_crashed: false,
    };

    terminate_daemon_if_reachable(dir.path(), &st).unwrap();
}

#[test]
fn removed_zulip_sync_notice_is_emitted_once_and_preserves_legacy_files() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("zulip-sync.json");
    let credentials = dir.path().join(".cryo/zuliprc");
    std::fs::create_dir(credentials.parent().unwrap()).unwrap();

    let notice = |expected| {
        let mut stderr = Vec::new();
        write_removed_zulip_sync_notice(dir.path(), &mut stderr);
        assert_eq!(String::from_utf8(stderr).unwrap(), expected);
    };
    let expected = "note: Zulip sync has been removed. If you previously enabled it, run `cryo-zulip unsync` in this chamber to stop the legacy service before deleting zulip-sync.json and .cryo/zuliprc.\n";
    notice("");
    std::fs::write(&state, "legacy state").unwrap();
    notice(expected);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "legacy state");
    std::fs::remove_file(&state).unwrap();
    std::fs::write(&credentials, "legacy credentials").unwrap();
    notice(expected);
    std::fs::write(&state, "legacy state").unwrap();
    notice(expected);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "legacy state");
    assert_eq!(
        std::fs::read_to_string(&credentials).unwrap(),
        "legacy credentials"
    );
}
