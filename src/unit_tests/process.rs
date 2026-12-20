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
