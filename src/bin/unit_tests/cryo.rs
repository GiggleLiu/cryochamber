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
