use super::*;

#[test]
fn invalid_process_ids_never_reach_signal_syscalls() {
    for pid in [0, i32::MAX as u32 + 1, u32::MAX] {
        // Probe only: this regression check is safe even before the fix.
        assert!(!send_signal(pid, 0));
        assert!(!send_signal_group(pid, 0));
        assert!(!is_pid_alive(pid));
        assert!(terminate_pid(pid).is_err());
    }
    assert!(!send_signal_group(1, 0));
    assert!(is_pid_alive(std::process::id()));
}

#[test]
fn pid_probe_indicates_alive_for_live_process() {
    assert!(pid_probe_indicates_alive(0, 0));
}

#[test]
fn pid_probe_indicates_alive_when_permission_denied() {
    assert!(pid_probe_indicates_alive(-1, libc::EPERM));
}

#[test]
fn pid_probe_indicates_dead_for_missing_process() {
    assert!(!pid_probe_indicates_alive(-1, libc::ESRCH));
}

#[test]
fn send_signal_group_null_signal_probes_own_group() {
    // Signal 0 is the POSIX existence/permission probe — no signal is
    // delivered. Targeting our own process group (a live group we belong to)
    // must succeed, proving the negative-pid group addressing is well-formed.
    let pgid = unsafe { libc::getpgrp() } as u32;
    assert!(send_signal_group(pgid, 0));
}

#[test]
fn send_signal_group_kills_group_leader() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    // Spawn a child in its own process group (pgid == child pid), exactly how
    // `spawn_agent` launches the agent. Signaling the group must reach it.
    // Use an absolute binary path so parallel tests that isolate process-wide
    // PATH never cause scheduling-dependent ENOENT flakes (Round 52 P3-4).
    let sleep_bin = if std::path::Path::new("/bin/sleep").exists() {
        "/bin/sleep"
    } else {
        "/usr/bin/sleep"
    };
    let mut child = Command::new(sleep_bin)
        .arg("30")
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let pgid = child.id();

    // The live group is signalable via the negative-pid form.
    assert!(
        send_signal_group(pgid, 0),
        "live group should be signalable"
    );

    // SIGKILL the whole group and confirm the leader actually died from it.
    assert!(send_signal_group(pgid, libc::SIGKILL));
    let status = child.wait().expect("wait for killed child");
    assert_eq!(
        status.signal(),
        Some(libc::SIGKILL),
        "group SIGKILL should terminate the group leader"
    );
}

#[test]
fn round31_command_capture_limit_kills_descendant_process_group() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("descendant.pid");
    // Spawn a background descendant that closes stdout (so stdout hits EOF as
    // soon as dd exits) while holding stderr open, then emit > MAX_CMD_OUTPUT_BYTES
    // to stdout so `drain_pipe` hits the capture-limit error (Round 31 P2-11).
    let script = format!(
        "sleep 30 >/dev/null &\nprintf '%s\\n' \"$!\" > '{}'\ndd if=/dev/zero bs=65536 count=20 2>/dev/null\n",
        pid_file.display()
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.env("PATH", "/usr/bin:/bin");
    cmd.args(["-c", &script]);

    let start = Instant::now();
    let err = run_command_with_timeout(
        &mut cmd,
        Duration::from_secs(10),
        false,
        false,
        "oversized-output-with-descendant",
    )
    .err()
    .expect("oversized stdout must fail capture limit");
    assert!(
        format!("{err:#}").contains("capture limit"),
        "P2-11: expected capture limit error, got: {err:#}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "P2-11: oversized output with live stderr-holding descendant must not hang: {:?}",
        start.elapsed()
    );

    let descendant_pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let reap_deadline = Instant::now() + Duration::from_secs(2);
    while is_pid_alive(descendant_pid) && Instant::now() < reap_deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !is_pid_alive(descendant_pid),
        "P2-11: background descendant pid {descendant_pid} must be terminated on capture-limit failure"
    );
}

#[cfg(unix)]
#[test]
fn round57_p3_3_pipe_drain_honors_shared_deadline_and_kills_descendant() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("holder.pid");
    // Child exits immediately while a background descendant holds stdout open
    // for 10s. With a 300ms timeout, `run_command_with_timeout` must fail
    // promptly under the SAME 300ms deadline instead of granting an extra 1s+
    // per pipe after exit (Round 57 P3-3)!
    let script = format!(
        "sleep 10 &\nprintf '%s\\n' \"$!\" > '{}'\necho early-exit\nexit 0\n",
        pid_file.display()
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.env("PATH", "/usr/bin:/bin");
    cmd.args(["-c", &script]);

    let started = Instant::now();
    let err = run_command_with_timeout(
        &mut cmd,
        Duration::from_millis(300),
        false,
        false,
        "descendant-holds-pipe",
    )
    .err()
    .expect("descendant holding stdout past 300ms deadline must fail");
    let elapsed = started.elapsed();
    assert!(
        format!("{err:#}").contains("timed out draining"),
        "R57-P3-3: expected drain timeout error, got: {err:#}"
    );
    assert!(
        elapsed < Duration::from_millis(900),
        "R57-P3-3: pipe drain must share the 300ms deadline instead of adding 1s+ per pipe (took {elapsed:?})"
    );
    if let Ok(raw) = std::fs::read_to_string(&pid_file) {
        if let Ok(dpid) = raw.trim().parse::<u32>() {
            let dl = Instant::now() + Duration::from_secs(2);
            while is_pid_alive(dpid) && Instant::now() < dl {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                !is_pid_alive(dpid),
                "R57-P3-3: descendant pid {dpid} holding pipe open must be killed on drain timeout"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn spawn_sync_with_retry_recovers_from_transient_etxtbsy() {
    let mut attempts = 0usize;
    let res = spawn_sync_with_retry(|| {
        attempts += 1;
        if attempts < 3 {
            Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
        } else {
            Ok(42usize)
        }
    });
    assert_eq!(res.unwrap(), 42);
    assert_eq!(attempts, 3);
}

#[cfg(unix)]
#[test]
fn spawn_sync_with_retry_does_not_retry_other_errors() {
    let mut attempts = 0usize;
    let err = spawn_sync_with_retry::<()>(|| {
        attempts += 1;
        Err(std::io::Error::from_raw_os_error(libc::ENOENT))
    })
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ENOENT));
    assert_eq!(attempts, 1);
}

#[cfg(unix)]
#[test]
fn spawn_sync_with_retry_gives_up_after_retry_budget() {
    let mut attempts = 0usize;
    let err = spawn_sync_with_retry::<()>(|| {
        attempts += 1;
        Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
    })
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ETXTBSY));
    assert_eq!(attempts, 1 + ETXTBSY_RETRY_DELAYS_MS.len());
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_async_with_retry_recovers_from_transient_etxtbsy() {
    let mut attempts = 0usize;
    let res = spawn_async_with_retry(|| {
        attempts += 1;
        if attempts < 3 {
            Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
        } else {
            Ok(7usize)
        }
    })
    .await;
    assert_eq!(res.unwrap(), 7);
    assert_eq!(attempts, 3);

    let mut enoent_attempts = 0usize;
    let err = spawn_async_with_retry::<()>(|| {
        enoent_attempts += 1;
        Err(std::io::Error::from_raw_os_error(libc::ENOENT))
    })
    .await
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ENOENT));
    assert_eq!(enoent_attempts, 1);
}

#[cfg(unix)]
#[test]
fn spawn_with_etxtbsy_retry_handles_brief_write_handle_and_preserves_stdout() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("probe.sh");
    std::fs::write(&script, "#!/bin/sh\necho recovered-sync\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&script)
        .unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        drop(writer);
    });

    let log_path = tmp.path().join("out.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut cmd = std::process::Command::new(&script);
    cmd.stdout(log_file);

    let spawn_res = spawn_with_etxtbsy_retry(&mut cmd);
    releaser.join().unwrap();
    let mut child = spawn_res.expect("spawn should recover from transient ETXTBSY");
    let status = child.wait().unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(&log_path).unwrap().trim(),
        "recovered-sync"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_tokio_with_etxtbsy_retry_handles_brief_write_handle_and_preserves_stdout() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("probe.sh");
    std::fs::write(&script, "#!/bin/sh\necho recovered-async\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&script)
        .unwrap();
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(15)).await;
        drop(writer);
    });

    let log_path = tmp.path().join("out.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut cmd = tokio::process::Command::new(&script);
    cmd.stdout(log_file);

    let spawn_res = spawn_tokio_with_etxtbsy_retry(&mut cmd).await;
    releaser.await.unwrap();
    let mut child = spawn_res.expect("tokio spawn should recover from transient ETXTBSY");
    let status = child.wait().await.unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(&log_path).unwrap().trim(),
        "recovered-async"
    );
}
