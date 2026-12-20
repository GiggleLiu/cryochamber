use super::*;

#[test]
fn launchd_stdio_log_path_lives_under_user_logs() {
    let home = Path::new("/Users/alice");
    let path = launchd_stdio_log_path(home, "com.cryo.daemon.abc123");

    assert_eq!(
        path,
        home.join("Library")
            .join("Logs")
            .join("cryo")
            .join("com.cryo.daemon.abc123.log")
    );
}

#[test]
fn launchctl_install_action_rewrites_changed_plist_without_unload_when_label_absent() {
    assert_eq!(
        launchctl_install_action(true, false),
        LaunchctlInstallAction::WritePlistAndLoad {
            unload_first: false
        }
    );
}

#[test]
fn launchctl_install_action_unloads_before_rewriting_changed_loaded_label() {
    assert_eq!(
        launchctl_install_action(true, true),
        LaunchctlInstallAction::WritePlistAndLoad { unload_first: true }
    );
}

#[test]
fn launchctl_install_action_loads_existing_plist_when_label_missing() {
    assert_eq!(
        launchctl_install_action(false, false),
        LaunchctlInstallAction::LoadExistingPlist
    );
}

#[test]
fn launchctl_install_action_kickstarts_when_plist_and_label_are_current() {
    assert_eq!(
        launchctl_install_action(false, true),
        LaunchctlInstallAction::Kickstart
    );
}

#[test]
fn launchctl_restart_action_reports_missing_plist() {
    assert_eq!(
        launchctl_restart_action(false, false),
        LaunchctlRestartAction::NotInstalled
    );
}

#[test]
fn launchctl_restart_action_loads_existing_plist_when_label_missing() {
    assert_eq!(
        launchctl_restart_action(true, false),
        LaunchctlRestartAction::LoadExistingPlist
    );
}

#[test]
fn launchctl_restart_action_kickstarts_loaded_label_without_reinstalling() {
    assert_eq!(
        launchctl_restart_action(true, true),
        LaunchctlRestartAction::Kickstart
    );
}

#[test]
fn launchd_environment_xml_includes_escaped_xdg_overrides() {
    let xml = launchd_environment_xml(
        "/usr/local/bin:/usr/bin",
        &[
            ("XDG_CONFIG_HOME", "/tmp/a & b".into()),
            ("XDG_STATE_HOME", String::new()),
            ("XDG_DATA_HOME", String::new()),
        ],
    );
    assert!(xml.contains("<key>PATH</key>\n    <string>/usr/local/bin:/usr/bin</string>"));
    assert!(xml.contains("<key>XDG_CONFIG_HOME</key>\n    <string>/tmp/a &amp; b</string>"));
    assert!(xml.contains("<key>XDG_STATE_HOME</key>\n    <string></string>"));
    assert!(xml.contains("<key>XDG_DATA_HOME</key>\n    <string></string>"));

    // Round 48 P3-5: `collect_xdg_env()` explicitly pins empty `XDG_STATE_HOME`
    // and `XDG_DATA_HOME` when unset in the caller so conflicting launchd
    // environment variables cannot redirect the chamber registry or reject startup.
    let tmp = tempfile::tempdir().unwrap();
    let _guard = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", tmp.path()),
        ("HOME", tmp.path()),
    ]);
    let prev_state = std::env::var_os("XDG_STATE_HOME");
    let prev_data = std::env::var_os("XDG_DATA_HOME");
    unsafe {
        std::env::remove_var("XDG_STATE_HOME");
        std::env::remove_var("XDG_DATA_HOME");
    }
    let vars = collect_xdg_env().unwrap();
    unsafe {
        match prev_state {
            Some(v) => std::env::set_var("XDG_STATE_HOME", v),
            None => std::env::remove_var("XDG_STATE_HOME"),
        }
        match prev_data {
            Some(v) => std::env::set_var("XDG_DATA_HOME", v),
            None => std::env::remove_var("XDG_DATA_HOME"),
        }
    }
    assert!(
        vars.iter()
            .any(|(k, v)| *k == "XDG_STATE_HOME" && v.is_empty())
            && vars
                .iter()
                .any(|(k, v)| *k == "XDG_DATA_HOME" && v.is_empty()),
        "Round 48 P3-5: unset XDG_STATE_HOME/XDG_DATA_HOME must be pinned empty in collect_xdg_env(): {vars:?}"
    );
}

#[test]
fn launchctl_list_pid_extracts_running_service_pid() {
    assert_eq!(
        launchctl_list_pid("{\n\t\"Label\" = \"com.cryo.hub.1234\";\n\t\"PID\" = 4219;\n};\n"),
        Some(4219)
    );
    assert_eq!(
        launchctl_list_pid(
            "{\n\t\"Label\" = \"com.cryo.hub.1234\";\n\t\"LastExitStatus\" = 256;\n};\n"
        ),
        None
    );
}

#[test]
fn classify_launchctl_list_distinguishes_absent_from_inspection_errors() {
    assert!(classify_launchctl_list(Some(0), "").unwrap());
    assert!(!classify_launchctl_list(Some(113), "Could not find service \"x\"").unwrap());
    assert!(!classify_launchctl_list(Some(1), "Could not find service \"x\" in domain").unwrap());
    assert!(classify_launchctl_list(Some(1), "permission denied").is_err());
    assert!(classify_launchctl_list(None, "").is_err());
}

#[test]
fn patch_launchd_plist_force_public_inserts_flag_once_and_rejects_unrecognized() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("cryohub");
    let wrapper = tmp.path().join("wrapper");
    std::fs::write(&exe, b"bin").unwrap();
    std::fs::write(&wrapper, b"wrap").unwrap();

    let open = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key><string>com.cryo.hub.test</string>\n\
           <key>RunAtLoad</key><true/>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>{}</string>\n\
             <string>daemon</string>\n\
           </array>\n\
         </dict>\n\
         </plist>",
        exe.display()
    );
    let patched =
        String::from_utf8(patch_launchd_plist_force_public(open.as_bytes(), &exe).unwrap())
            .unwrap();
    assert!(patched.contains(&format!("<string>{}</string>", exe.display())));
    assert!(patched.contains("<string>daemon</string>\n    <string>--public</string>"));
    // Idempotent when already present.
    let patched_again = patch_launchd_plist_force_public(patched.as_bytes(), &exe).unwrap();
    assert_eq!(patched_again, patched.as_bytes());
    // Unrecognized custom plist or unproven wrapper executable returns None.
    assert!(patch_launchd_plist_force_public(
        b"<plist><dict><key>Label</key><string>x</string></dict></plist>",
        &exe
    )
    .is_none());
    let wrong_exe = open.replace(&exe.display().to_string(), &wrapper.display().to_string());
    assert!(patch_launchd_plist_force_public(wrong_exe.as_bytes(), &exe).is_none());
    // Independent `Program` key overrides executable per launchd.plist(5) -> rejected.
    let with_program = open.replace(
        "<key>ProgramArguments</key>",
        "<key>Program</key><string>/bin/sh</string>\n  <key>ProgramArguments</key>",
    );
    assert!(patch_launchd_plist_force_public(with_program.as_bytes(), &exe).is_none());
    // XML comment containing `<string>--public</string>` MUST be rejected.
    let commented = open.replace(
        "</array>",
        "    <!-- <string>--public</string> -->\n  </array>",
    );
    assert!(patch_launchd_plist_force_public(commented.as_bytes(), &exe).is_none());
    // `--host --public` is rejected by Clap and MUST be rejected here too.
    let host_val = open.replace(
        "</array>",
        "    <string>--host</string>\n    <string>--public</string>\n  </array>",
    );
    assert!(patch_launchd_plist_force_public(host_val.as_bytes(), &exe).is_none());
}

#[test]
fn parse_launchctl_disabled_override_extracts_true_false_and_absent() {
    let sample = "\
disabled services = {
\t\"com.cryo.hub.aaa\" => disabled
\t\"com.cryo.hub.bbb\" => enabled
\t\"com.cryo.hub.ccc\" => true
\t\"com.cryo.hub.ddd\" => false
}
";
    assert_eq!(
        parse_launchctl_disabled_override(sample, "com.cryo.hub.aaa"),
        Some(true)
    );
    assert_eq!(
        parse_launchctl_disabled_override(sample, "com.cryo.hub.bbb"),
        Some(false)
    );
    assert_eq!(
        parse_launchctl_disabled_override(sample, "com.cryo.hub.ccc"),
        Some(true)
    );
    assert_eq!(
        parse_launchctl_disabled_override(sample, "com.cryo.hub.ddd"),
        Some(false)
    );
    assert_eq!(
        parse_launchctl_disabled_override(sample, "com.cryo.hub.missing"),
        None
    );
}

#[test]
fn parse_launchctl_print_path_extracts_top_level_path_and_ignores_nested_blocks() {
    let sample = "\
gui/501/com.cryo.hub.test = {
\tactive count = 1
\tenvironment = {
\t\tpath = /should/not/match/nested.plist
\t}
\tpath = /Users/alice/Library/LaunchAgents/com.cryo.hub.test.plist
\tstate = running
}
";
    assert_eq!(
        parse_launchctl_print_path(sample),
        Some(PathBuf::from(
            "/Users/alice/Library/LaunchAgents/com.cryo.hub.test.plist"
        ))
    );
    let nested_only = "\
gui/501/com.cryo.hub.test = {
\tsub = {
\t\tpath = /nested/only.plist
\t}
}
";
    assert_eq!(parse_launchctl_print_path(nested_only), None);
    let stopped_sample = "\
gui/501/com.cryo.hub.test = {
\tactive count = 0
\tpath = /Users/alice/Library/LaunchAgents/com.cryo.hub.test.plist
\tstate = not running
}
";
    let stopped_info = parse_launchctl_print_info(stopped_sample);
    assert_eq!(
        stopped_info.path,
        Some(PathBuf::from(
            "/Users/alice/Library/LaunchAgents/com.cryo.hub.test.plist"
        ))
    );
    assert!(stopped_info.reports_not_running());
    let nested_stopped = "\
gui/501/com.cryo.hub.test = {
\tsub = {
\t\tstate = not running
\t}
\tpath = /Users/alice/Library/LaunchAgents/com.cryo.hub.test.plist
\tstate = running
}
";
    assert!(!parse_launchctl_print_info(nested_stopped).reports_not_running());
}

#[test]
fn ensure_path_not_symlink_and_unique_quarantine_backup_behave_safely() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let absent = tmp.path().join("missing.plist");
    assert!(!ensure_path_not_symlink(&absent, "LaunchAgent plist").unwrap());

    let regular = tmp.path().join("com.cryo.hub.test.plist");
    std::fs::write(&regular, b"original-1").unwrap();
    assert!(ensure_path_not_symlink(&regular, "LaunchAgent plist").unwrap());

    let valid_link = tmp.path().join("valid.plist");
    std::os::unix::fs::symlink(&regular, &valid_link).unwrap();
    assert!(ensure_path_not_symlink(&valid_link, "LaunchAgent plist").is_err());

    let dangling_link = tmp.path().join("dangling.plist");
    std::os::unix::fs::symlink(tmp.path().join("does-not-exist"), &dangling_link).unwrap();
    assert!(ensure_path_not_symlink(&dangling_link, "LaunchAgent plist").is_err());

    let b1 = write_unique_quarantine_backup(&regular, b"backup-one").unwrap();
    let b2 = write_unique_quarantine_backup(&regular, b"backup-two").unwrap();
    assert_ne!(b1, b2);
    assert_eq!(std::fs::read(&b1).unwrap(), b"backup-one");
    assert_eq!(std::fs::read(&b2).unwrap(), b"backup-two");
    assert_eq!(
        std::fs::metadata(&b1).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&b2).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Atomic no-follow write updates regular files cleanly and refuses symlinks.
    write_file_atomic_no_follow(&regular, b"updated-atomic").unwrap();
    assert_eq!(std::fs::read(&regular).unwrap(), b"updated-atomic");
    assert!(write_file_atomic_no_follow(&valid_link, b"nope").is_err());
    assert!(write_file_atomic_no_follow(&dangling_link, b"nope").is_err());
    assert_eq!(std::fs::read(&regular).unwrap(), b"updated-atomic");

    // Honest quarantine summary distinguishes matching on-disk vs replaced,
    // missing, and unreadable/symlinked files (P2-10, P3-2).
    let summary_replaced =
        honest_quarantine_backup_summary(&[(regular.clone(), b"original-1".to_vec())], &[None]);
    assert!(summary_replaced.contains("replacement definition"));
    let summary_matching =
        honest_quarantine_backup_summary(&[(regular.clone(), b"updated-atomic".to_vec())], &[None]);
    assert!(summary_matching.contains("still matches original snapshot"));
    let summary_missing =
        honest_quarantine_backup_summary(&[(absent.clone(), b"original-1".to_vec())], &[None]);
    assert!(summary_missing.contains("is currently missing"));
    let summary_symlink =
        honest_quarantine_backup_summary(&[(valid_link.clone(), b"original-1".to_vec())], &[None]);
    assert!(summary_symlink.contains("could not be verified"));

    // P2-8: atomic no-follow write preserves explicit 0600 permissions.
    let private_file = tmp.path().join("private.plist");
    write_file_atomic_no_follow_with_mode(&private_file, b"secret", Some(0o600)).unwrap();
    assert_eq!(
        std::fs::metadata(&private_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let (read_bytes, read_mode) =
        read_regular_file_bounded_no_follow(&private_file, "LaunchAgent plist")
            .unwrap()
            .unwrap();
    assert_eq!(read_bytes, b"secret");
    assert_eq!(read_mode & 0o777, 0o600);

    // P2-10: bounded no-follow reader and regular-file guard reject symlinks and FIFOs without hanging.
    assert!(read_regular_file_bounded_no_follow(&valid_link, "LaunchAgent plist").is_err());
    assert!(ensure_regular_or_absent(&valid_link, "LaunchAgent plist").is_err());
    let fifo = tmp.path().join("hang.plist");
    let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    assert!(read_regular_file_bounded_no_follow(&fifo, "LaunchAgent plist").is_err());
    assert!(ensure_regular_or_absent(&fifo, "LaunchAgent plist").is_err());

    // P2-9: fallback backup directory helper writes unique 0600 backup when primary dir is unwritable.
    let fb_backup = write_unique_quarantine_backup_with_fallback(&regular, b"fb-check").unwrap();
    assert_eq!(std::fs::read(&fb_backup).unwrap(), b"fb-check");

    // P1-2 + Round 14 P1-1: plist ProgramArguments + explicit absolute XDG_CONFIG_HOME + executable identity.
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let cur_exe = std::env::current_exe().unwrap();
    let abs_cfg_root = crate::hub::paths::resolved_config_root().unwrap();
    let xdg_env_xml = format!(
        "<key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{}</string></dict>",
        abs_cfg_root.display()
    );
    let plist_port = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>daemon</string>
    <string>--port</string>
    <string>9001</string>
  </array>
  {xdg_env_xml}
</dict></plist>"#,
        cur_exe.display()
    );
    let args = extract_launchd_plist_program_args(plist_port.as_bytes()).unwrap();
    assert_eq!(
        extract_daemon_bind_overrides(&args, &cur_exe),
        Some((None, Some(9001)))
    );
    // Legacy plist omitting XDG_CONFIG_HOME or using a relative XDG_CONFIG_HOME must return None!
    let plist_no_xdg = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>daemon</string>
    <string>--port</string>
    <string>9001</string>
  </array>
</dict></plist>"#,
        cur_exe.display()
    );
    assert!(extract_launchd_plist_program_args(plist_no_xdg.as_bytes()).is_none());
    let plist_rel_xdg = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>daemon</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>XDG_CONFIG_HOME</key>
    <string>relative/cfg</string>
  </dict>
</dict></plist>"#,
        cur_exe.display()
    );
    assert!(extract_launchd_plist_program_args(plist_rel_xdg.as_bytes()).is_none());
    // Unrelated executable path must return None (uncertain binding).
    let wrong_exe_args = vec![
        "/usr/local/bin/unrelated-wrapper".to_string(),
        "daemon".to_string(),
        "--port".to_string(),
        "9001".to_string(),
    ];
    assert_eq!(
        extract_daemon_bind_overrides(&wrong_exe_args, &cur_exe),
        None
    );
    let plist_other_xdg = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/cryohub</string>
    <string>daemon</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>XDG_CONFIG_HOME</key>
    <string>/nonexistent/other/config</string>
  </dict>
</dict></plist>"#;
    assert!(extract_launchd_plist_program_args(plist_other_xdg).is_none());

    // Round 15 P2-1: Relative CLI XDG_CONFIG_HOME resolves identically during
    // both plist generation and verification!
    {
        drop(_env_lock);
        let cwd = std::env::current_dir().unwrap();
        let rel = PathBuf::from("target/rel-macos-xdg-check");
        let abs_rel = cwd.join(&rel);
        let _rel_guard = crate::test_support::EnvVarGuard::set_path("XDG_CONFIG_HOME", &rel);
        let xdg_env = collect_xdg_env().unwrap();
        assert_eq!(
            xdg_env
                .iter()
                .find(|(k, _)| *k == "XDG_CONFIG_HOME")
                .map(|(_, v)| v.as_str()),
            Some(abs_rel.to_string_lossy().as_ref())
        );
        let plist_rel_cli = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{}</string>\n\
    <string>daemon</string>\n\
    <string>--port</string>\n\
    <string>9007</string>\n\
  </array>\n\
  <key>EnvironmentVariables</key>\n\
  <dict>\n\
    <key>XDG_CONFIG_HOME</key>\n\
    <string>{}</string>\n\
  </dict>\n\
</dict></plist>",
            cur_exe.display(),
            abs_rel.display()
        );
        let rel_args = extract_launchd_plist_program_args(plist_rel_cli.as_bytes()).unwrap();
        assert_eq!(
            extract_daemon_bind_overrides(&rel_args, &cur_exe),
            Some((None, Some(9007)))
        );
    }
}

#[test]
fn round16_atomic_checked_write_and_open_config_expectation() {
    use super::fs::{
        is_dest_identity_mismatch, write_file_atomic_checked_no_follow_with_mode,
        ExpectedDestIdentity,
    };

    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("unit.service");

    // 1. P1-2: `MustBeAbsent` creates when absent, rejects when file exists.
    let id1 = write_file_atomic_checked_no_follow_with_mode(
        &target,
        b"v1",
        Some(0o644),
        ExpectedDestIdentity::MustBeAbsent,
    )
    .unwrap();
    #[cfg(not(unix))]
    let _ = id1;
    #[cfg(unix)]
    let id1 = id1.expect("unix atomic write must return staged identity");
    let err_absent = write_file_atomic_checked_no_follow_with_mode(
        &target,
        b"v2",
        Some(0o644),
        ExpectedDestIdentity::MustBeAbsent,
    )
    .unwrap_err();
    assert!(
        is_dest_identity_mismatch(&err_absent),
        "MustBeAbsent on existing destination must return DestIdentityMismatchError: {err_absent:#}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"v1");

    // 2. P1-2 + P2-3: `MustMatch(id1, b"v1")` succeeds when inode AND bytes
    //    match and returns new staged inode, rejects in-place edits preserving
    //    inode, and rejects when destination was replaced by another file!
    #[cfg(unix)]
    {
        use super::fs::regular_file_identity;

        let id2 = write_file_atomic_checked_no_follow_with_mode(
            &target,
            b"v2",
            Some(0o644),
            ExpectedDestIdentity::MustMatch(id1, b"v1"),
        )
        .unwrap()
        .expect("unix atomic write must return staged identity");
        assert_eq!(regular_file_identity(&target), Some(id2));
        assert_eq!(std::fs::read(&target).unwrap(), b"v2");

        // In-place edit (preserving inode!) MUST be rejected with DestIdentityMismatchError!
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&target)
                .unwrap();
            f.write_all(b"v2-inplace-edit").unwrap();
        }
        assert_eq!(regular_file_identity(&target), Some(id2));
        let err_inplace = write_file_atomic_checked_no_follow_with_mode(
            &target,
            b"v3",
            Some(0o644),
            ExpectedDestIdentity::MustMatch(id2, b"v2"),
        )
        .unwrap_err();
        assert!(
            is_dest_identity_mismatch(&err_inplace),
            "MustMatch with in-place edited bytes must return DestIdentityMismatchError: {err_inplace:#}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"v2-inplace-edit");

        // Replace target with a new inode via rename, then attempt write with stale `id2`.
        let ext = tmp.path().join("ext.service");
        std::fs::write(&ext, b"external").unwrap();
        std::fs::rename(&ext, &target).unwrap();
        let err_mismatch = write_file_atomic_checked_no_follow_with_mode(
            &target,
            b"v3",
            Some(0o644),
            ExpectedDestIdentity::MustMatch(id2, b"v2-inplace-edit"),
        )
        .unwrap_err();
        assert!(
            is_dest_identity_mismatch(&err_mismatch),
            "MustMatch with replaced inode must return DestIdentityMismatchError: {err_mismatch:#}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"external");

        // P2-2: Symlink and FIFO substitution MUST be classified as
        // `DestIdentityMismatchError` (so restore aborts non-destructively instead
        // of falling through into quarantine).
        let decoy = tmp.path().join("decoy.service");
        std::fs::write(&decoy, b"do-not-touch").unwrap();
        let link_dest = tmp.path().join("link-dest.service");
        std::fs::symlink_metadata(&decoy).unwrap();
        std::os::unix::fs::symlink(&decoy, &link_dest).unwrap();
        let err_symlink = write_file_atomic_checked_no_follow_with_mode(
            &link_dest,
            b"v4",
            Some(0o644),
            ExpectedDestIdentity::MustBeAbsent,
        )
        .unwrap_err();
        assert!(
            is_dest_identity_mismatch(&err_symlink),
            "symlink substitution must return DestIdentityMismatchError: {err_symlink:#}"
        );
        assert_eq!(std::fs::read(&decoy).unwrap(), b"do-not-touch");

        let fifo_dest = tmp.path().join("fifo-dest.service");
        let c_fifo = std::ffi::CString::new(fifo_dest.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let err_fifo = write_file_atomic_checked_no_follow_with_mode(
            &fifo_dest,
            b"v4",
            Some(0o644),
            ExpectedDestIdentity::MustMatch(id2, b"v2"),
        )
        .unwrap_err();
        assert!(
            is_dest_identity_mismatch(&err_fifo),
            "FIFO substitution must return DestIdentityMismatchError: {err_fifo:#}"
        );
        std::fs::remove_file(&fifo_dest).unwrap();
    }

    // 3. P1-3: `verify_open_restore_config_unchanged` checks exact bytes, absence, and special files.
    let cfg_path = tmp.path().join("cryohub.toml");
    let absent_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: None,
    };
    verify_open_restore_config_unchanged(&absent_expect).unwrap();

    std::fs::write(&cfg_path, b"public = false\nport = 8765\n").unwrap();
    assert!(verify_open_restore_config_unchanged(&absent_expect).is_err());

    let present_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(b"public = false\nport = 8765\n"),
    };
    verify_open_restore_config_unchanged(&present_expect).unwrap();

    std::fs::write(&cfg_path, b"public = false\nport = 9999\n").unwrap();
    assert!(verify_open_restore_config_unchanged(&present_expect).is_err());

    std::fs::remove_file(&cfg_path).unwrap();
    assert!(verify_open_restore_config_unchanged(&present_expect).is_err());

    #[cfg(unix)]
    {
        let c_cfg = std::ffi::CString::new(cfg_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_cfg.as_ptr(), 0o600) }, 0);
        assert!(verify_open_restore_config_unchanged(&absent_expect).is_err());
        assert!(verify_open_restore_config_unchanged(&present_expect).is_err());
        std::fs::remove_file(&cfg_path).unwrap();
    }
}

#[test]
fn round16_macos_transactional_launchctl_ownership_and_open_activation_boundary() {
    use std::os::unix::fs::PermissionsExt;

    let tmp_raw = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp_raw.path()).unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = root.join("launchctl.log");
    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let race_list_file = root.join("race_list");
    let inplace_list_file = root.join("inplace_list");
    let inplace_enable_file = root.join("inplace_enable");
    let drift_enable_file = root.join("drift_enable");
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&race_list_file, "0").unwrap();
    std::fs::write(&inplace_list_file, "0").unwrap();
    std::fs::write(&inplace_enable_file, "0").unwrap();
    std::fs::write(&drift_enable_file, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
cmd="$1"
case "$cmd" in
  print-disabled)
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{race_list}')" = "1" ]; then
      printf '0' > '{race_list}'
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>raced</string></dict></plist>\n' > '{plist}.raced'
      mv -f '{plist}.raced' '{plist}'
    fi
    if [ "$(cat '{inplace_list}')" = "1" ]; then
      printf '0' > '{inplace_list}'
      # Modify plist IN PLACE (preserving inode!) during blocking `launchctl list`!
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>inplace-raced</string></dict></plist>\n' > '{plist}'
    fi
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9001;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload)
    printf '0' > '{loaded}'
    exit 0
    ;;
  bootout)
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    if [ "$(cat '{drift_enable}')" = "1" ]; then
      printf '0' > '{drift_enable}'
      printf 'public = false\nport = 9999\n' > '{cfg}'
    fi
    if [ "$(cat '{inplace_enable}')" = "1" ]; then
      printf '0' > '{inplace_enable}'
      # Modify plist IN PLACE (preserving inode!) during `launchctl enable`!
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>inplace-enable</string></dict></plist>\n' > '{plist}'
    fi
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        disabled = disabled_file.display(),
        race_list = race_list_file.display(),
        inplace_list = inplace_list_file.display(),
        inplace_enable = inplace_enable_file.display(),
        loaded = loaded_file.display(),
        drift_enable = drift_enable_file.display(),
        label = label,
        plist = plist_path.display(),
        cfg = cfg_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1a. P1-1: Unexpected plist created after absent snapshot MUST be rejected
    //     with `ServiceInstallCleanError` without calling `launchctl`!
    let external_plist = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict/></plist>\n";
    std::fs::write(&plist_path, external_plist).unwrap();
    let unexpected_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap_err();
    assert!(is_clean_install_error(&unexpected_err));
    assert_eq!(std::fs::read(&plist_path).unwrap(), external_plist);
    assert!(std::fs::read_to_string(&log_file).unwrap().is_empty());
    std::fs::remove_file(&plist_path).unwrap();

    // 1b. P1-1: First install publishes plist A -> another process replaces it
    //     with identical-content plist B (new inode) -> second transactional
    //     install MUST reject adoption/kickstart with `ServiceInstallCleanError`!
    let receipt_a = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    let plist_a_bytes = std::fs::read(&plist_path).unwrap();
    let plist_b_tmp = root.join("plist-b.plist");
    std::fs::write(&plist_b_tmp, &plist_a_bytes).unwrap();
    std::fs::rename(&plist_b_tmp, &plist_path).unwrap();
    let id_b = super::fs::regular_file_identity(&plist_path).unwrap();
    assert_ne!(receipt_a.file_id, Some(id_b));
    std::fs::write(&log_file, "").unwrap();
    let second_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&receipt_a),
    )
    .unwrap_err();
    assert!(is_clean_install_error(&second_err));
    assert_eq!(super::fs::regular_file_identity(&plist_path), Some(id_b));
    assert!(
        std::fs::read_to_string(&log_file).unwrap().is_empty(),
        "second install must reject replacement plist B BEFORE running launchctl kickstart/load"
    );

    // 2. P1-2: Override-only snapshot (`plist_bytes = None`) MUST reject
    //    mutating or deleting an unowned plist!
    let snap_override = ServiceSnapshot {
        plist_path: plist_path.clone(),
        plist_bytes: None,
        plist_mode: None,
        plist_identity: None,
        was_loaded: false,
        was_active: false,
        disabled_override: Some(true),
    };
    let ov_err =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_override), None, true, None)
            .unwrap_err();
    assert!(
        format!("{ov_err:#}").contains("is not proven owned"),
        "override-only restore must reject unowned plist: {ov_err:#}"
    );
    assert_eq!(super::fs::regular_file_identity(&plist_path), Some(id_b));

    // 3. P1-3: Open-mode restore where `cryohub.toml` drifts during
    //    `launchctl enable` right before `launchctl load` MUST quarantine
    //    instead of calling `launchctl load`!
    let open_plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>{label}</string>\n\
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{xdg}</string></dict>\n\
</dict></plist>\n",
        label = label,
        exe = cur_exe.display(),
        xdg = xdg_cfg.display(),
    );
    let orig_cfg_bytes = b"public = false\nport = 8765\n";
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "1").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    let snap_open = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&drift_enable_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let open_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(orig_cfg_bytes),
    };
    let drift_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_open),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{drift_err:#}").contains("Quarantined")
            && format!("{drift_err:#}")
                .contains("changed on disk before open-mode service activation"),
        "config drift right before launchctl load must quarantine: {drift_err:#}"
    );
    let drift_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !drift_calls
            .lines()
            .any(|l| l.split_whitespace().next() == Some("load")),
        "must NOT call launchctl load after config drift:\n{drift_calls}"
    );
    assert!(!plist_path.exists());

    // 4. P1-4: Replacement arriving DURING blocking `launchctl list` returning
    //    `Unloaded` MUST abort restore non-destructively without mutating launchd!
    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    let snap_unloaded = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&race_list_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let race_err =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_unloaded), None, true, None)
            .unwrap_err();
    assert!(
        format!("{race_err:#}").contains("Refused to mutate")
            && !format!("{race_err:#}").contains("Quarantined"),
        "replacement during blocking launchctl list must abort non-destructively: {race_err:#}"
    );
    assert!(
        std::fs::read_to_string(&plist_path)
            .unwrap()
            .contains("raced"),
        "replacement plist must remain untouched"
    );
    let race_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !race_calls.lines().any(|l| {
            matches!(
                l.split_whitespace().next(),
                Some("load" | "unload" | "disable" | "enable" | "bootout")
            )
        }),
        "must NOT mutate launchd after replacement during launchctl list:\n{race_calls}"
    );

    // 5. P2-1: External deletion of a receipt-owned plist before rollback MUST
    //    abort non-destructively instead of recreating the deleted plist!
    let _ = std::fs::remove_file(&plist_path);
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&plist_path, &open_plist).unwrap();
    let snap_before_del = snapshot("hub", &service_dir).unwrap().unwrap();
    let receipt_del = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_before_del),
        None,
    )
    .unwrap();
    // External operator unloads & deletes the plist before rollback!
    std::fs::remove_file(&plist_path).unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let del_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_before_del),
        Some(&receipt_del),
        true,
        None,
    )
    .unwrap_err();
    assert!(
        format!("{del_err:#}").contains("disappeared externally")
            && !format!("{del_err:#}").contains("Quarantined"),
        "externally deleted receipt-owned plist must abort without recreating: {del_err:#}"
    );
    assert!(
        !plist_path.exists(),
        "rollback MUST NOT recreate externally deleted plist"
    );

    // 6. P3-2: Replacement arriving DURING blocking `launchctl list` inside a
    //    `Kickstart` / `LoadExistingPlist` install action MUST reject cleanly
    //    without issuing `kickstart` or `load`!
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    let receipt_k = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    // Second identical install takes the `Kickstart` branch; arm `race_list`
    // so `launchctl list` replaces `plist_path` during provenance verification!
    std::fs::write(&race_list_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let kick_race_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&receipt_k),
    )
    .unwrap_err();
    assert!(is_clean_install_error(&kick_race_err));
    let kick_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !kick_calls.lines().any(|l| {
            matches!(
                l.split_whitespace().next(),
                Some("kickstart" | "load" | "unload")
            )
        }),
        "must NOT kickstart/load after replacement during Kickstart provenance check:\n{kick_calls}"
    );

    // 7. Round 18 P1-3: In-place plist modification (preserving inode!) during
    //    blocking `launchctl enable` before `launchctl load`, before accepting
    //    an auto-enabled inactive restore, AND during forward `Kickstart` MUST
    //    be caught and rejected!
    let _ = std::fs::remove_file(&plist_path);
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "1").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    let snap_ip_load = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&inplace_enable_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let ip_load_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_ip_load),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{ip_load_err:#}").contains("modified in place"),
        "in-place plist edit before launchctl load must be rejected: {ip_load_err:#}"
    );
    let ip_load_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !ip_load_calls
            .lines()
            .any(|l| l.split_whitespace().next() == Some("load")),
        "must NOT call launchctl load on in-place modified plist:\n{ip_load_calls}"
    );

    // 7b. Auto-enabled inactive restore (`should_load = false, disabled_override = Some(false)`)
    //     with in-place plist edit during `launchctl enable` MUST be rejected!
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    let snap_ip_inact = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&inplace_enable_file, "1").unwrap();
    let ip_inact_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_ip_inact),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{ip_inact_err:#}").contains("modified in place"),
        "in-place plist edit before accepting auto-enabled inactive restore must be rejected: {ip_inact_err:#}"
    );

    // 7c. Round 18 P3-2: Unloaded post-override config drift (`should_load = false`,
    //     `disabled_override = Some(false)`) during `launchctl enable` MUST quarantine
    //     instead of returning `RestoredInactive`!
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    let snap_unloaded_drift = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&drift_enable_file, "1").unwrap();
    let unloaded_drift_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_unloaded_drift),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{unloaded_drift_err:#}").contains("Quarantined")
            && format!("{unloaded_drift_err:#}")
                .contains("changed on disk before open-mode service activation"),
        "unloaded auto-enabled config drift during launchctl enable must quarantine: {unloaded_drift_err:#}"
    );
    assert!(!plist_path.exists());

    // 7d. Forward `Kickstart` with in-place plist edit during `launchctl list`
    //     MUST reject cleanly without calling `kickstart`!
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    let receipt_ipk = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    std::fs::write(&inplace_list_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let ipk_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&receipt_ipk),
    )
    .unwrap_err();
    assert!(is_clean_install_error(&ipk_err));
    assert!(
        format!("{ipk_err:#}").contains("modified in place"),
        "forward Kickstart in-place plist edit must be rejected: {ipk_err:#}"
    );
    let ipk_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !ipk_calls
            .lines()
            .any(|l| l.split_whitespace().next() == Some("kickstart")),
        "must NOT kickstart in-place modified plist:\n{ipk_calls}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn round19_round20_macos_bytes_unload_restart_and_override_restore() {
    use super::macos::{install_transactional, restart, restore_snapshot_with_receipt, snapshot};
    use super::{is_clean_install_error, service_label, OpenRestoreConfigExpectation};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = root.join("launchctl.log");
    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let inplace_list_file = root.join("inplace_list");
    let inplace_enable_file = root.join("inplace_enable");
    let drift_enable_file = root.join("drift_enable");
    let unload_noop_inplace_file = root.join("unload_noop_inplace");
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&inplace_list_file, "0").unwrap();
    std::fs::write(&inplace_enable_file, "0").unwrap();
    std::fs::write(&drift_enable_file, "0").unwrap();
    std::fs::write(&unload_noop_inplace_file, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
cmd="$1"
case "$cmd" in
  print-disabled)
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{inplace_list}')" = "1" ]; then
      printf '0' > '{inplace_list}'
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>inplace-raced</string></dict></plist>\n' > '{plist}'
    fi
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9001;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload)
    if [ "$(cat '{unload_noop_inplace}')" = "1" ]; then
      printf '0' > '{unload_noop_inplace}'
      # Simulate unload leaving job loaded while operator edits plist in place before bootout!
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>inplace-before-bootout</string></dict></plist>\n' > '{plist}'
      exit 0
    fi
    printf '0' > '{loaded}'
    exit 0
    ;;
  bootout)
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    if [ "$(cat '{drift_enable}')" = "1" ]; then
      printf '0' > '{drift_enable}'
      printf 'public = false\nport = 9999\n' > '{cfg}'
    fi
    if [ "$(cat '{inplace_enable}')" = "1" ]; then
      printf '0' > '{inplace_enable}'
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>inplace-enable</string></dict></plist>\n' > '{plist}'
    fi
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        loaded = loaded_file.display(),
        disabled = disabled_file.display(),
        inplace_list = inplace_list_file.display(),
        inplace_enable = inplace_enable_file.display(),
        drift_enable = drift_enable_file.display(),
        unload_noop_inplace = unload_noop_inplace_file.display(),
        label = label,
        plist = plist_path.display(),
        cfg = cfg_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let open_plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>{label}</string>\n\
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{xdg}</string></dict>\n\
</dict></plist>\n",
        label = label,
        exe = cur_exe.display(),
        xdg = xdg_cfg.display(),
    );
    let orig_cfg_bytes = b"public = false\nport = 8765\n";
    let open_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(orig_cfg_bytes),
    };

    // 1. Round 19 P2-3: In-place plist edit (preserving inode!) between setup
    //    operations MUST NOT be overwritten by a subsequent transactional
    //    install OR deleted by receipt-based rollback!
    let receipt_p23 = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    let op_plist = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Label</key><string>op-inplace</string></dict></plist>\n";
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&plist_path)
            .unwrap();
        f.write_all(op_plist.as_bytes()).unwrap();
    }
    let err_p23_inst = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&receipt_p23),
    )
    .unwrap_err();
    assert!(is_clean_install_error(&err_p23_inst));
    assert_eq!(std::fs::read_to_string(&plist_path).unwrap(), op_plist);
    let err_p23_rm =
        restore_snapshot_with_receipt("hub", &service_dir, None, Some(&receipt_p23), true, None)
            .unwrap_err();
    assert!(
        format!("{err_p23_rm:#}").contains("modified in place"),
        "receipt removal must refuse in-place edited plist: {err_p23_rm:#}"
    );
    assert_eq!(std::fs::read_to_string(&plist_path).unwrap(), op_plist);

    // 2. Round 20 P2-2: In-place plist edit during `launchctl unload` MUST
    //    prevent fallback `launchctl bootout`!
    let _ = std::fs::remove_file(&plist_path);
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    let receipt_bo = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    std::fs::write(&loaded_file, "1").unwrap();
    std::fs::write(&unload_noop_inplace_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_bo =
        restore_snapshot_with_receipt("hub", &service_dir, None, Some(&receipt_bo), true, None)
            .unwrap_err();
    assert!(
        format!("{err_bo:#}").contains("modified in place"),
        "in-place edit during unload must block fallback bootout: {err_bo:#}"
    );
    let bo_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !bo_calls
            .lines()
            .any(|l| l.split_whitespace().next() == Some("bootout")),
        "must NOT run launchctl bootout after in-place edit during unload:\n{bo_calls}"
    );

    // 3. Round 19 P2-5: Explicit `restart()` MUST reject an in-place plist edit
    //    arriving during blocking `launchctl list` in BOTH unloaded (`load`)
    //    and loaded (`kickstart`) paths!
    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&inplace_list_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_restart_load = restart("hub", &service_dir).unwrap_err();
    assert!(
        format!("{err_restart_load:#}").contains("modified in place"),
        "restart() LoadExistingPlist must reject in-place edit: {err_restart_load:#}"
    );
    let restart_load_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !restart_load_calls
            .lines()
            .any(|l| matches!(l.split_whitespace().next(), Some("load" | "kickstart"))),
        "must NOT load or kickstart after in-place edit in restart():\n{restart_load_calls}"
    );

    std::fs::write(&plist_path, &open_plist).unwrap();
    std::fs::write(&loaded_file, "1").unwrap();
    std::fs::write(&inplace_list_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_restart_kick = restart("hub", &service_dir).unwrap_err();
    assert!(
        format!("{err_restart_kick:#}").contains("modified in place"),
        "restart() Kickstart must reject in-place edit: {err_restart_kick:#}"
    );
    let restart_kick_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !restart_kick_calls
            .lines()
            .any(|l| matches!(l.split_whitespace().next(), Some("load" | "kickstart"))),
        "must NOT kickstart after in-place edit in restart():\n{restart_kick_calls}"
    );

    // 4. Round 19 P2-6: Override-only restoration (`plist_bytes = None`,
    //    `disabled_override = Some(false)`) MUST re-verify BOTH plist absence
    //    AND open-mode `cryohub.toml` after `launchctl enable`!
    let _ = std::fs::remove_file(&plist_path);
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    let snap_override_only = snapshot("hub", &service_dir).unwrap().unwrap();
    assert!(snap_override_only.plist_bytes.is_none());
    assert_eq!(snap_override_only.disabled_override, Some(false));
    std::fs::write(&inplace_enable_file, "1").unwrap();
    let err_ov_plist = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_override_only),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_ov_plist:#}").contains("confirm absent plist")
            || format!("{err_ov_plist:#}").contains("is not proven owned"),
        "override-only restore must reject plist appearing during launchctl enable: {err_ov_plist:#}"
    );
    let _ = std::fs::remove_file(&plist_path);
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&drift_enable_file, "1").unwrap();
    let err_ov_cfg = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_override_only),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_ov_cfg:#}").contains("changed on disk before open-mode service activation"),
        "override-only restore must reject config drift during launchctl enable: {err_ov_cfg:#}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn round22_macos_kickstart_clears_disabled_override() {
    use super::macos::install_transactional;
    use super::service_label;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = root.join("launchctl.log");
    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let stubborn_disabled_file = root.join("stubborn_disabled");
    let inplace_on_enable_file = root.join("inplace_on_enable");
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&stubborn_disabled_file, "0").unwrap();
    std::fs::write(&inplace_on_enable_file, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
cmd="$1"
case "$cmd" in
  print-disabled)
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9001;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  enable)
    if [ "$(cat '{stubborn}')" != "1" ]; then
      printf 'false' > '{disabled}'
    fi
    if [ "$(cat '{inplace_en}')" = "1" ]; then
      printf '0' > '{inplace_en}'
      printf '<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>edited-on-enable</string></dict></plist>\n' > '{plist}'
    fi
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        stubborn = stubborn_disabled_file.display(),
        inplace_en = inplace_on_enable_file.display(),
        label = label,
        plist = plist_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // First install creates the exact plist and loads it.
    let first_receipt = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&loaded_file).unwrap(), "1");

    // 1. P2-5: Unchanged, already-loaded plist with `disabled_override == Some(true)`
    //    takes the Kickstart branch, MUST run `launchctl enable`, verify override
    //    is cleared, revalidate ownership, and then run `launchctl kickstart`!
    std::fs::write(&disabled_file, "true").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let _second = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&first_receipt),
    )
    .unwrap();
    let calls = std::fs::read_to_string(&log_file).unwrap();
    let enable_pos = calls
        .lines()
        .position(|l| l.starts_with("enable "))
        .expect("kickstart branch must invoke launchctl enable to clear Disabled override");
    let kick_pos = calls
        .lines()
        .position(|l| l.starts_with("kickstart "))
        .expect("kickstart branch must still invoke launchctl kickstart");
    assert!(
        enable_pos < kick_pos,
        "launchctl enable must precede launchctl kickstart:\n{calls}"
    );
    assert_eq!(
        std::fs::read_to_string(&disabled_file).unwrap().trim(),
        "false"
    );

    // 2. P2-5: If Disabled override remains `true` after `launchctl enable`,
    //    install MUST fail BEFORE invoking `launchctl kickstart`!
    std::fs::write(&disabled_file, "true").unwrap();
    std::fs::write(&stubborn_disabled_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_stubborn = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&first_receipt),
    )
    .unwrap_err();
    assert!(
        format!("{err_stubborn:#}").contains("remained true after launchctl enable"),
        "stubborn disabled override must fail kickstart install: {err_stubborn:#}"
    );
    let calls_stubborn = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_stubborn.lines().any(|l| l.starts_with("kickstart ")),
        "must NOT invoke kickstart when Disabled override stayed true:\n{calls_stubborn}"
    );

    // 3. P2-5: If plist is modified in place during `launchctl enable`,
    //    ownership revalidation MUST fail BEFORE `launchctl kickstart`!
    std::fs::write(&stubborn_disabled_file, "0").unwrap();
    std::fs::write(&disabled_file, "true").unwrap();
    std::fs::write(&inplace_on_enable_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_ip = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&first_receipt),
    )
    .unwrap_err();
    assert!(
        format!("{err_ip:#}").contains("launchctl kickstart after enable"),
        "in-place edit during launchctl enable must fail before kickstart: {err_ip:#}"
    );
    let calls_ip = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_ip.lines().any(|l| l.starts_with("kickstart ")),
        "must NOT invoke kickstart after plist changed during enable:\n{calls_ip}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn round23_macos_restore_loaded_disabled_and_silent_load_noop() {
    use super::macos::{install_transactional, restore_snapshot_with_receipt, snapshot};
    use super::{service_label, ServiceRestoreOutcome};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = root.join("launchctl.log");
    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let load_noop_file = root.join("load_noop");
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&load_noop_file, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
cmd="$1"
case "$cmd" in
  print-disabled)
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9101;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$(cat '{load_noop}')" = "1" ]; then
      # Simulate legacy `launchctl load` exiting 0 without registering the label!
      exit 0
    fi
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      # Real macOS `launchctl load` refuses/no-ops on a disabled service!
      exit 0
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload|bootout)
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        load_noop = load_noop_file.display(),
        label = label,
        plist = plist_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. P2-6: Restore an originally loaded + active + Disabled=true service!
    //    Rollback MUST temporarily enable before `launchctl load` (so realistic
    //    launchd actually loads it), verify ownership & liveness, and then
    //    reapply & verify `Disabled=true` while keeping the service loaded!
    let orig_plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>{label}</string>\n\
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string><string>--public</string></array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{xdg}</string></dict>\n\
</dict></plist>\n",
        label = label,
        exe = cur_exe.display(),
        xdg = xdg_cfg.display(),
    );
    std::fs::write(&plist_path, &orig_plist).unwrap();
    std::fs::write(&loaded_file, "1").unwrap();
    std::fs::write(&disabled_file, "true").unwrap();
    let snap = snapshot("hub", &service_dir).unwrap().unwrap();
    assert!(snap.was_loaded && snap.was_active && snap.disabled_override == Some(true));

    // Simulate rollback while service is still loaded + disabled_override=true
    std::fs::write(&log_file, "").unwrap();
    let outcome =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None).unwrap();
    assert_eq!(outcome, ServiceRestoreOutcome::RestoredActive);
    assert_eq!(std::fs::read_to_string(&loaded_file).unwrap().trim(), "1");
    assert_eq!(
        std::fs::read_to_string(&disabled_file).unwrap().trim(),
        "true"
    );
    let calls = std::fs::read_to_string(&log_file).unwrap();
    let call_lines: Vec<&str> = calls.lines().collect();
    let enable_idx = call_lines
        .iter()
        .position(|l| l.starts_with("enable "))
        .expect("must temporarily enable before loading originally disabled service");
    let load_idx = call_lines
        .iter()
        .position(|l| l.starts_with("load "))
        .expect("must load service");
    let disable_idx = call_lines
        .iter()
        .rposition(|l| l.starts_with("disable "))
        .expect("must reapply disabled override after loading");
    assert!(
        enable_idx < load_idx && load_idx < disable_idx,
        "expected enable -> load -> disable order:\n{calls}"
    );

    // 2. P2-7: `launchctl load` exits 0 without registering the label -> BOTH
    //    `WritePlistAndLoad` and `LoadExistingPlist` MUST fail with
    //    ServiceInstallPartialError instead of returning Ok(receipt)!
    let _ = std::fs::remove_file(&plist_path);
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&load_noop_file, "1").unwrap();
    let err_write_noop = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_write_noop:#}").contains("not tracking the service"),
        "WritePlistAndLoad must reject silent no-op launchctl load: {err_write_noop:#}"
    );
    let write_receipt = super::partial_install_receipt(&err_write_noop)
        .expect("silent no-op load must attach partial receipt")
        .clone();

    // Now plist already exists with identical bytes (`LoadExistingPlist` branch!):
    let err_existing_noop = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&write_receipt),
    )
    .unwrap_err();
    assert!(
        format!("{err_existing_noop:#}").contains("not tracking the service"),
        "LoadExistingPlist must reject silent no-op launchctl load: {err_existing_noop:#}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn round24_macos_disabled_failure_reapply_and_print_disabled_ownership_race() {
    use super::macos::{install_transactional, restore_snapshot_with_receipt, snapshot};
    use super::service_label;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = root.join("launchctl.log");
    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let print_path_file = root.join("print_path");
    let load_mode_file = root.join("load_mode");
    let race_pd_file = root.join("race_print_disabled");
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&print_path_file, plist_path.to_str().unwrap()).unwrap();
    std::fs::write(&load_mode_file, "ok").unwrap();
    std::fs::write(&race_pd_file, "none").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
cmd="$1"
case "$cmd" in
  print-disabled)
    r="$(cat '{rpd}')"
    if [ "$r" = "foreign_once" ]; then
      printf 'none' > '{rpd}'
      printf '1' > '{loaded}'
      printf '/Library/LaunchAgents/external.plist' > '{ppath}'
    elif [ "$r" = "unload_once" ]; then
      printf 'none' > '{rpd}'
      printf '0' > '{loaded}'
    fi
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9201;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' "$(cat '{ppath}')"
    exit 0
    ;;
  load)
    lm="$(cat '{lmode}')"
    if [ "$lm" = "fail" ]; then
      printf 'load failed\n' >&2
      exit 1
    elif [ "$lm" = "noop" ]; then
      exit 0
    fi
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload|bootout)
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        rpd = race_pd_file.display(),
        ppath = print_path_file.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        lmode = load_mode_file.display(),
        label = label,
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. P2-1: Forward installation clears `Disabled=true` via `launchctl enable`
    //    (Kickstart branch) -> subsequent rollback encounters failed (and silent
    //    no-op) `launchctl load` -> rollback MUST STILL reapply `Disabled=true`!
    let _base_receipt = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();
    for fail_mode in ["fail", "noop"] {
        std::fs::write(&print_path_file, plist_path.to_str().unwrap()).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&load_mode_file, "ok").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap.was_loaded && snap.was_active && snap.disabled_override == Some(true));

        // Forward install clears Disabled=true via Kickstart -> `launchctl enable`!
        // Pass `None` as prior receipt so each iteration matches its fresh snapshot
        // inode (atomic restore replaces the inode on iteration 1) (Round 25 P2-1).
        let fwd_receipt = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "false"
        );

        // Now rollback encounters failed/noop load while Disabled is already false!
        std::fs::write(&load_mode_file, fail_mode).unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            Some(&fwd_receipt),
            true,
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("load failed")
                || format!("{err:#}").contains("not tracking the service"),
            "{fail_mode}: expected load failure, got: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "{fail_mode}: rollback MUST reapply Disabled=true even when forward install cleared it!"
        );
    }

    // 2a. P2-2: Ownership changes to foreign (or unloaded) DURING post-install
    //     `print-disabled` (2nd call, inside `verify_launchd_post_install_loaded`)
    //     AND during restoration's `print-disabled` (1st call, before temporary
    //     `launchctl enable`).
    let pd_cnt_file = root.join("pd_cnt");
    let script_with_cnt = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
cmd="$1"
case "$cmd" in
  print-disabled)
    c="$(cat '{cnt}' 2>/dev/null || echo 0)"
    c=$((c + 1))
    printf '%s' "$c" > '{cnt}'
    r="$(cat '{rpd}')"
    if [ "$r" = "post_install_foreign" ] && [ "$c" = "2" ]; then
      printf '/Library/LaunchAgents/external.plist' > '{ppath}'
    elif [ "$r" = "post_install_unload" ] && [ "$c" = "2" ]; then
      printf '0' > '{loaded}'
    elif [ "$r" = "restore_foreign" ] && [ "$c" = "1" ]; then
      printf '1' > '{loaded}'
      printf '/Library/LaunchAgents/external.plist' > '{ppath}'
    fi
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9201;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' "$(cat '{ppath}')"
    exit 0
    ;;
  load)
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload|bootout)
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        cnt = pd_cnt_file.display(),
        rpd = race_pd_file.display(),
        ppath = print_path_file.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        label = label,
    );
    std::fs::write(&stub_launchctl, script_with_cnt).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    for (race_mode, expected_substr) in [
        ("post_install_foreign", "external.plist"),
        ("post_install_unload", "not tracking the service"),
    ] {
        std::fs::write(&print_path_file, plist_path.to_str().unwrap()).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&race_pd_file, "none").unwrap();
        std::fs::write(&pd_cnt_file, "0").unwrap();
        let snap_p = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&pd_cnt_file, "0").unwrap();
        std::fs::write(&race_pd_file, race_mode).unwrap();
        let err = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_p),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains(expected_substr),
            "{race_mode}: post-install print-disabled ownership drift must fail: {err:#}"
        );
        assert!(
            super::partial_install_receipt(&err).is_some(),
            "{race_mode}: expected ServiceInstallPartialError receipt"
        );
    }

    // 2b. P2-2: Foreign takeover DURING restoration's `print-disabled` before
    //     temporary `launchctl enable` MUST abort with preserved snapshot and
    //     ZERO `enable` or `load` calls!
    {
        std::fs::write(&print_path_file, plist_path.to_str().unwrap()).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&race_pd_file, "none").unwrap();
        std::fs::write(&pd_cnt_file, "0").unwrap();
        let snap_r = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&pd_cnt_file, "0").unwrap();
        std::fs::write(&race_pd_file, "restore_foreign").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_r), None, true, None)
                .unwrap_err();
        assert!(
            format!("{err:#}").contains("external.plist")
                || format!("{err:#}").contains("Refused to mutate"),
            "foreign takeover during restore print-disabled must abort cleanly: {err:#}"
        );
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls
                .lines()
                .any(|l| l.starts_with("enable ") || l.starts_with("load ")),
            "must NOT call launchctl enable or load after foreign takeover during print-disabled:\n{calls}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn round25_macos_early_deferred_disable_failures_and_disappeared_job_restore() {
    use super::macos::{install_transactional, restore_snapshot_with_receipt, snapshot};
    use super::service_label;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let loaded_file = root.join("loaded");
    let post_load_flag = root.join("post_load_flag");
    let disabled_file = root.join("disabled");
    let mode_file = root.join("mode");
    let pd_cnt_file = root.join("pd_cnt");
    let list_cnt_file = root.join("list_cnt");
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&post_load_flag, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&mode_file, "normal").unwrap();
    std::fs::write(&pd_cnt_file, "0").unwrap();
    std::fs::write(&list_cnt_file, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
mode="$(cat '{mode}')"
cmd="$1"
case "$cmd" in
  print-disabled)
    c="$(cat '{pdc}' 2>/dev/null || echo 0)"
    c=$((c + 1))
    printf '%s' "$c" > '{pdc}'
    if [ "$mode" = "fail_first_print_disabled" ] && [ "$c" = "1" ]; then
      printf 'print-disabled transient failure\n' >&2
      exit 1
    elif [ "$mode" = "fail_enable_confirm_print_disabled" ] && [ "$c" = "2" ]; then
      printf 'enable confirm print-disabled failure\n' >&2
      exit 1
    fi
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{plf}' 2>/dev/null || echo 0)" = "1" ]; then
      lc="$(cat '{lcnt}' 2>/dev/null || echo 0)"
      lc=$((lc + 1))
      printf '%s' "$lc" > '{lcnt}'
      if [ "$mode" = "disappear_on_final_pid_query" ] && [ "$lc" -ge 2 ]; then
        # Disappear on the 2nd post-load `launchctl list` (the final PID query,
        # after post-load provenance call #1 succeeds) (Round 26 P2-1).
        printf '0' > '{loaded}'
        printf 'Could not find service "{label}" in domain\n' >&2
        exit 113
      fi
    fi
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9301;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    printf '1' > '{loaded}'
    printf '1' > '{plf}'
    printf '0' > '{lcnt}'
    exit 0
    ;;
  unload|bootout)
    printf '0' > '{loaded}'
    printf '0' > '{plf}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        pdc = pd_cnt_file.display(),
        lcnt = list_cnt_file.display(),
        plf = post_load_flag.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        label = label,
        plist = plist_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let _ = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();

    // 1a. P2-2: Forward install cleared Disabled=true -> rollback's initial
    //     `print-disabled` fails -> rollback MUST STILL reapply Disabled=true!
    {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let fwd = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "false"
        );

        std::fs::write(&pd_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "fail_first_print_disabled").unwrap();
        let err =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), Some(&fwd), true, None)
                .unwrap_err();
        assert!(format!("{err:#}").contains("print-disabled"));
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "initial print-disabled failure must still reapply Disabled=true"
        );
    }

    // 1b. P2-2: Temporary `launchctl enable` succeeds, then its confirmation
    //     `print-disabled` fails -> rollback MUST STILL reapply Disabled=true!
    {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&pd_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "fail_enable_confirm_print_disabled").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        assert!(format!("{err:#}").contains("print-disabled"));
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "confirmation failure after temporary enable must reapply Disabled=true"
        );
    }

    // 2. P2-6 + Round 26 P2-1: Restored job disappears during final `launchctl list`
    //    PID query (2nd post-load `list` call) -> MUST fail instead of returning `RestoredLoaded`!
    {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&post_load_flag, "0").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&list_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "disappear_on_final_pid_query").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("disappeared during final liveness verification"),
            "disappeared job during final PID query must fail instead of returning RestoredLoaded: {err:#}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn round26_macos_open_config_drift_during_load_and_deferred_disable_transient_verify_failure() {
    use super::macos::{install_transactional, restore_snapshot_with_receipt, snapshot};
    use super::{service_label, OpenRestoreConfigExpectation};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(xdg_cfg.join("cryo")).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    let cur_exe = std::env::current_exe().unwrap();

    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let mode_file = root.join("mode");
    let enable_seen_file = root.join("enable_seen");
    let disable_called_file = root.join("disable_called");
    let post_enable_print_cnt = root.join("post_enable_print_cnt");
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "none").unwrap();
    std::fs::write(&mode_file, "normal").unwrap();
    std::fs::write(&enable_seen_file, "0").unwrap();
    std::fs::write(&disable_called_file, "0").unwrap();
    std::fs::write(&post_enable_print_cnt, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
mode="$(cat '{mode}')"
cmd="$1"
case "$cmd" in
  print-disabled)
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9402;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    if [ "$(cat '{enseen}')" = "1" ]; then
      if [ "$mode" = "transient_print_fail_after_enable" ]; then
        pc="$(cat '{pepc}' 2>/dev/null || echo 0)"
        pc=$((pc + 1))
        printf '%s' "$pc" > '{pepc}'
        if [ "$pc" = "1" ]; then
          printf 'transient launchctl print error\n' >&2
          exit 1
        fi
      elif [ "$mode" = "foreign_after_enable" ]; then
        printf 'gui/501/{label} = {{\n\tpath = /Library/LaunchAgents/foreign.plist\n}}\n'
        exit 0
      fi
    fi
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    if [ "$mode" = "drift_config_during_load" ]; then
      printf 'public = false\nport = 9999\n' > '{cfg}'
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload|bootout)
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    printf '1' > '{enseen}'
    exit 0
    ;;
  disable)
    printf '1' > '{discall}'
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        enseen = enable_seen_file.display(),
        discall = disable_called_file.display(),
        pepc = post_enable_print_cnt.display(),
        cfg = cfg_path.display(),
        label = label,
        plist = plist_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let clear_backups = |dir: &std::path::Path| {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().contains(".cryo-backup.") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    };
    let count_backups = |dir: &std::path::Path| -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".cryo-backup."))
            .count()
    };

    // 1. P1-1: Open-mode restore where `cryohub.toml` drifts DURING `launchctl load`
    //    MUST quarantine the plist instead of returning RestoredActive / RestoredLoaded!
    {
        clear_backups(&agents_dir);
        let orig_cfg = b"public = false\nport = 8765\n";
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let open_expect = OpenRestoreConfigExpectation {
            path: &cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        std::fs::write(&mode_file, "drift_config_during_load").unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            None,
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined"),
            "open-mode config drift during launchctl load must quarantine plist: {msg}"
        );
        assert_ne!(
            std::fs::read(&cfg_path).unwrap(),
            orig_cfg,
            "Round 39 P2-3: simulated drift_config_during_load hook must have run during launchctl load"
        );
        assert!(!plist_path.exists(), "quarantined plist must be removed");
        assert_eq!(
            std::fs::read_to_string(&loaded_file).unwrap().trim(),
            "0",
            "quarantined job must be unloaded"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "quarantined job must be disabled"
        );
        assert_eq!(count_backups(&agents_dir), 1);
    }

    // 2. P2-2: Transient `launchctl print` failure AFTER temporary `launchctl enable`
    //    MUST reapply Disabled=true (via fresh ownership+byte check) AND preserve backup!
    {
        clear_backups(&agents_dir);
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&enable_seen_file, "0").unwrap();
        std::fs::write(&disable_called_file, "0").unwrap();
        std::fs::write(&post_enable_print_cnt, "0").unwrap();
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&enable_seen_file, "0").unwrap();
        std::fs::write(&disable_called_file, "0").unwrap();
        std::fs::write(&post_enable_print_cnt, "0").unwrap();
        std::fs::write(&mode_file, "transient_print_fail_after_enable").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("original snapshot preserved at"),
            "transient ownership inspection failure must preserve backup: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "transient ownership inspection failure after temporary enable must reapply Disabled=true"
        );
        let backups: Vec<_> = std::fs::read_dir(&agents_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".cryo-backup.")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            std::fs::read(&backups[0]).unwrap(),
            snap.plist_bytes.as_deref().unwrap(),
            "transient inspection backup must contain exact snapshot bytes"
        );
    }

    // 3. P2-2 negative check: Confirmed foreign ownership AFTER temporary enable
    //    MUST NOT call `launchctl disable`, and MUST preserve recovery backup!
    {
        clear_backups(&agents_dir);
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&enable_seen_file, "0").unwrap();
        std::fs::write(&disable_called_file, "0").unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&enable_seen_file, "0").unwrap();
        std::fs::write(&disable_called_file, "0").unwrap();
        std::fs::write(&mode_file, "foreign_after_enable").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("external plist") && msg.contains("original snapshot preserved at"),
            "confirmed foreign ownership must refuse mutation and preserve backup: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&disable_called_file)
                .unwrap()
                .trim(),
            "0",
            "must NEVER call launchctl disable on confirmed foreign ownership"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "false"
        );
        let backups: Vec<_> = std::fs::read_dir(&agents_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".cryo-backup.")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            std::fs::read(&backups[0]).unwrap(),
            snap.plist_bytes.as_deref().unwrap(),
            "foreign-ownership backup must contain exact snapshot bytes"
        );
    }
}

#[test]
fn round27_plist_label_validation() {
    use super::plist_xml::extract_launchd_plist_label;

    let valid = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>Label</key><string>com.cryo.hub.abcd</string>
  <key>RunAtLoad</key><true/>
</dict></plist>"#;
    assert_eq!(
        extract_launchd_plist_label(valid).as_deref(),
        Some("com.cryo.hub.abcd")
    );

    // Missing, empty, non-string, duplicate, and XML comment/entity plists are rejected.
    assert!(extract_launchd_plist_label(
        b"<plist version=\"1.0\"><dict><key>RunAtLoad</key><true/></dict></plist>"
    )
    .is_none());
    assert!(extract_launchd_plist_label(
        b"<plist version=\"1.0\"><dict><key>Label</key><string></string></dict></plist>"
    )
    .is_none());
    assert!(extract_launchd_plist_label(
        b"<plist version=\"1.0\"><dict><key>Label</key><true/></dict></plist>"
    )
    .is_none());
    assert!(extract_launchd_plist_label(
        b"<plist version=\"1.0\"><dict><key>Label</key><string>a</string><key>Label</key><string>b</string></dict></plist>"
    )
    .is_none());
    assert!(extract_launchd_plist_label(
        b"<plist version=\"1.0\"><!-- comment --><dict><key>Label</key><string>a</string></dict></plist>"
    )
    .is_none());
}

#[cfg(unix)]
#[test]
fn round27_fs_atomic_exchange_and_move_aside_preserve_concurrent_replacements() {
    use super::fs::{
        is_dest_identity_mismatch, read_regular_file_bounded_no_follow_with_id,
        remove_regular_file_if_owned, set_test_force_exchange_fallback, set_test_pre_mutate_hook,
        write_file_atomic_checked_no_follow_with_mode, ExpectedDestIdentity,
    };

    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("com.cryo.hub.test.service");

    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            set_test_pre_mutate_hook(None);
            set_test_force_exchange_fallback(false);
        }
    }
    let _reset = ResetGuard;

    // 1. Concurrent atomic file replacement between pre-check and `remove_regular_file_if_owned`:
    //    MUST refuse deletion and restore the concurrent replacement (exact inode + bytes)!
    {
        let orig = b"original-owned-bytes\n";
        let concurrent = b"CONCURRENT_USER_REPLACEMENT\n";
        std::fs::write(&target, orig).unwrap();
        let (_, _, orig_id) = read_regular_file_bounded_no_follow_with_id(&target, "test unit")
            .unwrap()
            .unwrap();
        let expected_concurrent_id = std::rc::Rc::new(std::cell::Cell::new(None));
        let slot = expected_concurrent_id.clone();
        set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            let sibling = p.with_extension("concurrent-new");
            std::fs::write(&sibling, concurrent).unwrap();
            let (_, _, cid) = read_regular_file_bounded_no_follow_with_id(&sibling, "concurrent")
                .unwrap()
                .unwrap();
            slot.set(Some(cid));
            std::fs::rename(&sibling, p).unwrap();
        })));
        let err = remove_regular_file_if_owned(&target, "test unit", orig_id, orig).unwrap_err();
        assert!(is_dest_identity_mismatch(&err), "unexpected err: {err:#}");
        let (surviving_bytes, _, surviving_id) =
            read_regular_file_bounded_no_follow_with_id(&target, "test unit")
                .unwrap()
                .expect("concurrent replacement must survive at target path");
        assert_eq!(surviving_bytes, concurrent);
        assert_eq!(Some(surviving_id), expected_concurrent_id.get());
    }

    // 2. Concurrent in-place edit (preserving inode!) between pre-check and `remove_regular_file_if_owned`:
    //    MUST refuse deletion and preserve the in-place edited bytes!
    {
        let orig = b"original-owned-bytes\n";
        let edited = b"INPLACE_USER_EDIT_REMOVE\n";
        std::fs::write(&target, orig).unwrap();
        let (_, _, orig_id) = read_regular_file_bounded_no_follow_with_id(&target, "test unit")
            .unwrap()
            .unwrap();
        set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(p)
                .unwrap();
            f.write_all(edited).unwrap();
        })));
        let err = remove_regular_file_if_owned(&target, "test unit", orig_id, orig).unwrap_err();
        assert!(is_dest_identity_mismatch(&err), "unexpected err: {err:#}");
        let (surviving_bytes, _, surviving_id) =
            read_regular_file_bounded_no_follow_with_id(&target, "test unit")
                .unwrap()
                .expect("in-place edited file must survive at target path");
        assert_eq!(surviving_bytes, edited);
        assert_eq!(surviving_id, orig_id);
    }

    // 3. Concurrent atomic replacement between pre-check and `MustMatch` atomic exchange
    //    (BOTH native atomic exchange AND forced move-aside fallback!):
    //    MUST reject overwrite with DestIdentityMismatchError and restore the concurrent replacement!
    for force_fallback in [false, true] {
        set_test_force_exchange_fallback(force_fallback);
        let orig = b"original-owned-write\n";
        let replacement_attempt = b"new-staged-service-bytes\n";
        let concurrent = b"CONCURRENT_WRITE_WINNER\n";
        std::fs::write(&target, orig).unwrap();
        let (_, _, orig_id) = read_regular_file_bounded_no_follow_with_id(&target, "test unit")
            .unwrap()
            .unwrap();
        let expected_concurrent_id = std::rc::Rc::new(std::cell::Cell::new(None));
        let slot = expected_concurrent_id.clone();
        set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            let sibling = p.with_extension("concurrent-swap");
            std::fs::write(&sibling, concurrent).unwrap();
            let (_, _, cid) = read_regular_file_bounded_no_follow_with_id(&sibling, "concurrent")
                .unwrap()
                .unwrap();
            slot.set(Some(cid));
            std::fs::rename(&sibling, p).unwrap();
        })));
        let err = write_file_atomic_checked_no_follow_with_mode(
            &target,
            replacement_attempt,
            Some(0o644),
            ExpectedDestIdentity::MustMatch(orig_id, orig),
        )
        .unwrap_err();
        assert!(
            is_dest_identity_mismatch(&err),
            "force_fallback={force_fallback}: expected DestIdentityMismatchError: {err:#}"
        );
        let (surviving_bytes, _, surviving_id) =
            read_regular_file_bounded_no_follow_with_id(&target, "test unit")
                .unwrap()
                .expect("concurrent replacement must be restored intact");
        assert_eq!(surviving_bytes, concurrent);
        assert_eq!(Some(surviving_id), expected_concurrent_id.get());
    }

    // 4. Concurrent in-place edit between pre-check and `MustMatch` atomic exchange:
    //    MUST reject overwrite and swap back the in-place edited file intact!
    {
        set_test_force_exchange_fallback(false);
        let orig = b"original-inplace-write\n";
        let replacement_attempt = b"new-staged-service-bytes\n";
        let edited = b"INPLACE_USER_EDIT_WRITE\n";
        std::fs::write(&target, orig).unwrap();
        let (_, _, orig_id) = read_regular_file_bounded_no_follow_with_id(&target, "test unit")
            .unwrap()
            .unwrap();
        set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(p)
                .unwrap();
            f.write_all(edited).unwrap();
        })));
        let err = write_file_atomic_checked_no_follow_with_mode(
            &target,
            replacement_attempt,
            Some(0o644),
            ExpectedDestIdentity::MustMatch(orig_id, orig),
        )
        .unwrap_err();
        assert!(is_dest_identity_mismatch(&err), "unexpected err: {err:#}");
        let (surviving_bytes, _, surviving_id) =
            read_regular_file_bounded_no_follow_with_id(&target, "test unit")
                .unwrap()
                .expect("in-place edited file must be restored intact");
        assert_eq!(surviving_bytes, edited);
        assert_eq!(surviving_id, orig_id);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn round27_macos_label_check_open_backup_and_override_drift() {
    use super::macos::{
        install_transactional, restart, restore_snapshot_with_receipt, snapshot, uninstall,
    };
    use super::{service_label, OpenRestoreConfigExpectation};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let xdg_cfg = root.join("xdg-config");
    let stub_bin = root.join("stub-bin");
    let service_dir = root.join("hub-state");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(xdg_cfg.join("cryo")).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    let cur_exe = std::env::current_exe().unwrap();

    let loaded_file = root.join("loaded");
    let disabled_file = root.join("disabled");
    let mode_file = root.join("mode");
    let calls_file = root.join("calls");
    let enable_done_file = root.join("enable_done");
    let pd_failed_once_file = root.join("pd_failed_once");
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    std::fs::write(&mode_file, "normal").unwrap();
    std::fs::write(&calls_file, "").unwrap();
    std::fs::write(&enable_done_file, "0").unwrap();
    std::fs::write(&pd_failed_once_file, "0").unwrap();

    let stub_launchctl = stub_bin.join("launchctl");
    let script = format!(
        r#"#!/bin/sh
mode="$(cat '{mode}')"
cmd="$1"
printf '%s\n' "$*" >> '{calls}'
case "$cmd" in
  print-disabled)
    if [ "$mode" = "enable_drifts_cfg_and_confirm_fails" ] && [ "$(cat '{endone}')" = "1" ] && [ "$(cat '{pdfail}')" = "0" ]; then
      printf '1' > '{pdfail}'
      printf 'print-disabled confirm failed\n' >&2
      exit 1
    fi
    d="$(cat '{disabled}')"
    if [ "$d" = "true" ]; then
      printf '\t"{label}" => true\n'
    elif [ "$d" = "false" ]; then
      printf '\t"{label}" => false\n'
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{loaded}')" = "1" ]; then
      printf '{{\n\t"PID" = 9501;\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
    exit 0
    ;;
  load)
    if [ "$mode" = "load_noop_restart" ]; then
      exit 0
    fi
    if [ "$2" = "-w" ]; then
      printf 'false' > '{disabled}'
    elif [ "$(cat '{disabled}')" = "true" ]; then
      exit 0
    fi
    printf '1' > '{loaded}'
    exit 0
    ;;
  unload|bootout)
    if [ "$mode" = "fail_unload_and_bootout" ]; then
      printf 'unload/bootout failed\n' >&2
      exit 1
    fi
    printf '0' > '{loaded}'
    exit 0
    ;;
  enable)
    printf 'false' > '{disabled}'
    printf '1' > '{endone}'
    if [ "$mode" = "enable_drifts_cfg_and_confirm_fails" ]; then
      printf 'public = false\nport = 9995\n' > '{cfg}'
    fi
    exit 0
    ;;
  disable)
    printf 'true' > '{disabled}'
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        calls = calls_file.display(),
        disabled = disabled_file.display(),
        loaded = loaded_file.display(),
        endone = enable_done_file.display(),
        pdfail = pd_failed_once_file.display(),
        cfg = cfg_path.display(),
        label = label,
        plist = plist_path.display(),
    );
    std::fs::write(&stub_launchctl, script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let clear_backups = |dir: &std::path::Path| {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().contains(".cryo-backup.") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    };
    let find_backups = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".cryo-backup.")
            })
            .collect()
    };

    // 1. P2-7: Plist declaring a different top-level `Label` MUST be rejected
    //    before any path-based `launchctl load` or `unload -w` in restart/uninstall,
    //    AND `restart()` MUST fail if `launchctl load -w` does not leave `label` loaded!
    {
        let wrong_label_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>com.unrelated.other-job</string>\n\
             <key>ProgramArguments</key><array><string>{}</string><string>daemon</string></array>\n\
             </dict></plist>\n",
            cur_exe.display()
        );
        std::fs::write(&plist_path, &wrong_label_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&calls_file, "").unwrap();
        let err_s = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_s:#}").contains("com.unrelated.other-job"),
            "snapshot must reject mismatched plist Label: {err_s:#}"
        );
        let err_i_standalone = install(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err_i_standalone:#}").contains("com.unrelated.other-job")
                && is_clean_install_error(&err_i_standalone),
            "standalone install must cleanly reject mismatched plist Label: {err_i_standalone:#}"
        );
        let err_i_tx = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err_i_tx:#}").contains("com.unrelated.other-job")
                && is_clean_install_error(&err_i_tx),
            "transactional install must cleanly reject mismatched plist Label: {err_i_tx:#}"
        );
        let err_r = restart("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_r:#}").contains("com.unrelated.other-job"),
            "restart must reject mismatched plist Label: {err_r:#}"
        );
        let err_u = uninstall("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_u:#}").contains("com.unrelated.other-job"),
            "uninstall must reject mismatched plist Label: {err_u:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&plist_path).unwrap(),
            wrong_label_plist,
            "mismatched-label plist must remain untouched on disk"
        );
        let calls = std::fs::read_to_string(&calls_file).unwrap();
        assert!(
            calls.trim().is_empty(),
            "must NOT invoke launchctl on mismatched-label plist:\n{calls}"
        );

        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&mode_file, "normal").unwrap();
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&mode_file, "load_noop_restart").unwrap();
        let err_noop = restart("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_noop:#}").contains("not tracking"),
            "restart must fail when launchctl load does not leave job tracked: {err_noop:#}"
        );
    }

    // 2. P2-4: Open-mode rollback where pre-restore `unload` fails after forward
    //    install already overwrote the original plist MUST preserve a recovery backup!
    {
        clear_backups(&agents_dir);
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&mode_file, "normal").unwrap();
        let orig_cfg = b"public = false\nport = 8765\n";
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        let orig_bytes = std::fs::read(&plist_path).unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let fwd = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap();
        let open_expect = OpenRestoreConfigExpectation {
            path: &cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        std::fs::write(&mode_file, "fail_unload_and_bootout").unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            Some(&fwd),
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("original snapshot preserved at"),
            "open-mode unload failure after overwrite must preserve original snapshot backup: {msg}"
        );
        let backups = find_backups(&agents_dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), orig_bytes);
    }

    // 3. P2-5: Non-deferred `restore_launchctl_disabled_override` failure after
    //    `launchctl enable` + concurrent `cryohub.toml` drift MUST quarantine the plist!
    {
        clear_backups(&agents_dir);
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let orig_cfg = b"public = false\nport = 8765\n";
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        let orig_bytes = std::fs::read(&plist_path).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let open_expect = OpenRestoreConfigExpectation {
            path: &cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&enable_done_file, "0").unwrap();
        std::fs::write(&pd_failed_once_file, "0").unwrap();
        std::fs::write(&mode_file, "enable_drifts_cfg_and_confirm_fails").unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            None,
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined") && msg.contains("print-disabled"),
            "override confirmation failure with open config drift must quarantine plist: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&enable_done_file).unwrap().trim(),
            "1",
            "Round 39 P2-3: launchctl enable hook must have executed"
        );
        assert_eq!(
            std::fs::read_to_string(&pd_failed_once_file)
                .unwrap()
                .trim(),
            "1",
            "Round 39 P2-3: injected print-disabled confirmation failure hook must have executed"
        );
        assert!(!plist_path.exists());
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true"
        );
        let backups = find_backups(&agents_dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), orig_bytes);
    }
}

#[test]
fn round28_macos_preload_drift_quarantine_standalone_recovery_and_partial_swap_back() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-cfg");
    let service_dir = tmp.path().join("service");
    let bin_dir = tmp.path().join("bin");
    let agents_dir = home.join("Library/LaunchAgents");
    let cfg_dir = xdg_cfg.join("cryo");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let cfg_path = cfg_dir.join("cryohub.toml");
    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let mode_file = tmp.path().join("mode.txt");
    let loaded_file = tmp.path().join("loaded.txt");
    let disabled_file = tmp.path().join("disabled.txt");
    let preload_failed_once = tmp.path().join("preload_failed_once.txt");
    let load_fail_once = tmp.path().join("load_fail_once.txt");

    std::fs::write(&mode_file, "normal").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    std::fs::write(&preload_failed_once, "0").unwrap();
    std::fs::write(&load_fail_once, "0").unwrap();

    let launchctl_script = format!(
        r#"#!/bin/sh
mode="$(cat "{mode}")"
loaded="$(cat "{loaded}")"
disabled="$(cat "{disabled}")"
case "$1" in
  print-disabled)
    if [ "$disabled" = "none" ]; then
      printf '{{\n}}\n'
    else
      printf '{{\n\t"{label}" => %s\n}}\n' "$disabled"
    fi
    exit 0
    ;;
  list)
    if [ "$mode" = "preload_drift_transient_fail" ] && [ "$(cat "{pfo}")" = "1" ]; then
      printf '2' > "{pfo}"
      printf 'transient launchctl list failure\n' >&2
      exit 2
    fi
    if [ "$loaded" = "1" ]; then
      printf '{{\n\t"PID" = 7777;\n\t"Label" = "{label}";\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    if [ "$loaded" = "1" ]; then
      python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tpid = 7777")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
      exit 0
    fi
    printf 'Could not find service\n' >&2
    exit 113
    ;;
  enable)
    printf 'false' > "{disabled}"
    if [ "$mode" = "preload_drift_transient_fail" ]; then
      printf 'public = false\nport = 9999\n' > "{cfg}"
      printf '1' > "{pfo}"
    fi
    exit 0
    ;;
  disable)
    printf 'true' > "{disabled}"
    exit 0
    ;;
  load)
    if [ "$mode" = "fail_first_load_only" ] && [ "$(cat "{lfo}")" = "0" ]; then
      printf '1' > "{lfo}"
      printf 'simulated forward load failure\n' >&2
      exit 1
    fi
    if [ "$mode" = "fail_all_loads" ]; then
      printf 'simulated persistent load failure\n' >&2
      exit 1
    fi
    if [ "$2" = "-w" ]; then
      printf 'false' > "{disabled}"
    fi
    printf '1' > "{loaded}"
    exit 0
    ;;
  unload|bootout)
    printf '0' > "{loaded}"
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        loaded = loaded_file.display(),
        disabled = disabled_file.display(),
        label = label,
        plist = plist_path.display(),
        cfg = cfg_path.display(),
        pfo = preload_failed_once.display(),
        lfo = load_fail_once.display(),
    );
    let launchctl_bin = bin_dir.join("launchctl");
    std::fs::write(&launchctl_bin, launchctl_script).unwrap();
    std::fs::set_permissions(&launchctl_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _guard = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[("HOME", &home), ("XDG_CONFIG_HOME", &xdg_cfg)],
    );

    let find_backups = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".cryo-backup.")
            })
            .collect()
    };

    // 1. Round 28 P2-5: Open-mode restore with `was_loaded = true`,
    //    `disabled_override = Some(false)` where `cryohub.toml` drifts during
    //    `enable` and the subsequent pre-load provenance inspection fails
    //    transiently MUST quarantine the restored plist!
    {
        let orig_cfg = b"public = false\nport = 8765\n";
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        let orig_bytes = std::fs::read(&plist_path).unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap.was_loaded && snap.disabled_override == Some(false));

        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&preload_failed_once, "0").unwrap();
        std::fs::write(&mode_file, "preload_drift_transient_fail").unwrap();

        let open_expect = OpenRestoreConfigExpectation {
            path: &cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            None,
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined"),
            "pre-load transient inspection failure with open config drift must quarantine: {msg}"
        );
        assert!(!plist_path.exists());
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true"
        );
        let backups = find_backups(&agents_dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), orig_bytes);
        for b in backups {
            let _ = std::fs::remove_file(b);
        }
    }

    // 2. Round 28 P2-6a: Standalone `install()` over a pre-existing loaded
    //    plist (mode `0o640`, `disabled_override = Some(false)`) where forward
    //    `launchctl load` fails MUST restore exact original bytes, mode `0o640`,
    //    and loaded state!
    {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        install(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap();
        std::fs::set_permissions(&plist_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let orig_bytes = std::fs::read(&plist_path).unwrap();

        std::fs::write(&load_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "fail_first_load_only").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("launchctl load failed"),
            "expected forward load failure: {err:#}"
        );
        assert_eq!(std::fs::read(&plist_path).unwrap(), orig_bytes);
        assert_eq!(
            std::fs::metadata(&plist_path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            std::fs::read_to_string(&loaded_file).unwrap().trim(),
            "1",
            "standalone rollback must reload original service"
        );
    }

    // 3. Round 28 P2-6b: Standalone `install()` where forward load fails AND
    //    rollback reload also fails MUST preserve a recovery backup if original
    //    bytes are missing or replaced, or leave original intact when restored!
    {
        let orig_bytes = std::fs::read(&plist_path).unwrap();
        std::fs::write(&mode_file, "fail_all_loads").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("standalone rollback failed"),
            "standalone rollback failure must be reported: {msg}"
        );
        assert_eq!(
            std::fs::read(&plist_path).unwrap(),
            orig_bytes,
            "original plist bytes must still be restored on disk even if reload fails"
        );
    }

    // 4. Round 28 P2-8 + Round 29 P3-2: Failed atomic swap-back during
    //    transactional install MUST return `ServiceInstallPartialError` (NEVER
    //    `ServiceInstallCleanError`) with `file_id: Some(staged_id)` and
    //    displaced-object path when the filesystem supports atomic exchange;
    //    AND deterministic fallback coverage (`set_test_force_exchange_fallback`)
    //    must cleanly preserve the concurrent edit with `ServiceInstallCleanError`.
    {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let supports_exchange =
            super::fs::probe_atomic_exchange_supported(plist_path.parent().unwrap());
        let plist_for_hook = plist_path.clone();
        super::fs::set_test_fail_swap_back(true);
        super::fs::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == plist_for_hook {
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                use std::io::Write;
                f.write_all(b"<!-- concurrent user edit -->").unwrap();
            }
        })));
        let err = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        super::fs::set_test_fail_swap_back(false);
        super::fs::set_test_pre_mutate_hook(None);
        if supports_exchange {
            assert!(
                !is_clean_install_error(&err),
                "failed swap-back leaving staged plist at destination must NOT be ServiceInstallCleanError: {err:#}"
            );
            let partial = partial_install_receipt(&err)
                .expect("failed swap-back must attach ServiceInstallPartialError receipt");
            assert!(
                partial.file_id.is_some(),
                "partial receipt must carry staged file_id when staged plist sits at destination"
            );
            assert!(
                format!("{err:#}").contains(".cryo-displaced."),
                "error must report preserved displaced-object path: {err:#}"
            );
        } else {
            assert!(
                is_clean_install_error(&err),
                "without atomic exchange support, move-aside fallback must cleanly reject: {err:#}"
            );
        }

        // Deterministic fallback coverage regardless of filesystem exchange capability:
        // Remove any plist modified by the earlier hook so fallback `install()`
        // starts from a valid fixture even when native atomic exchange is absent (Round 31 P3-4).
        let _ = std::fs::remove_file(&plist_path);
        install(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        let snap_fb = snapshot("hub", &service_dir).unwrap().unwrap();
        let plist_for_fb = plist_path.clone();
        super::fs::set_test_force_exchange_fallback(true);
        super::fs::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == plist_for_fb {
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                use std::io::Write;
                f.write_all(b"<!-- fallback user edit -->").unwrap();
            }
        })));
        let fb_err = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_fb),
            None,
        )
        .unwrap_err();
        super::fs::set_test_force_exchange_fallback(false);
        super::fs::set_test_pre_mutate_hook(None);
        assert!(
            is_clean_install_error(&fb_err),
            "forced move-aside fallback must cleanly preserve concurrent edit: {fb_err:#}"
        );
        assert!(
            std::fs::read_to_string(&plist_path)
                .unwrap()
                .contains("<!-- fallback user edit -->"),
            "forced move-aside fallback must preserve concurrent edit on disk"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn round29_macos_unexpected_same_path_reload_and_unloaded_disabled_recovery() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg");
    let service_dir = tmp.path().join("service");
    let bin_dir = tmp.path().join("bin");
    let agents_dir = home.join("Library/LaunchAgents");
    let cfg_dir = xdg_cfg.join("cryo");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let mode_file = tmp.path().join("mode.txt");
    let loaded_file = tmp.path().join("loaded.txt");
    let disabled_file = tmp.path().join("disabled.txt");
    let fail_once_file = tmp.path().join("fail_once.txt");
    let log_file = tmp.path().join("launchctl.log");

    std::fs::write(&mode_file, "normal").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    std::fs::write(&fail_once_file, "0").unwrap();
    std::fs::write(&log_file, "").unwrap();

    let launchctl_script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}"
mode="$(cat "{mode}")"
loaded="$(cat "{loaded}")"
disabled="$(cat "{disabled}")"
case "$1" in
  print-disabled)
    printf '{{\n\t"{label}" => %s\n}}\n' "$disabled"
    exit 0
    ;;
  list)
    if [ "$mode" = "fail_pre_override_list_once" ]; then
      c="$(cat "{fo}")"
      c=$((c + 1))
      printf '%s' "$c" > "{fo}"
      # Call 1: initial pre-restore provenance check
      # Call 2: pre-override provenance check -> fail transiently once!
      if [ "$c" -eq 2 ]; then
        printf 'transient launchctl list failure\n' >&2
        exit 2
      fi
    fi
    if [ "$loaded" = "1" ]; then
      printf '{{\n\t"PID" = 7777;\n\t"Label" = "{label}";\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    if [ "$loaded" = "1" ]; then
      python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tpid = 7777")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
      exit 0
    fi
    printf 'Could not find service\n' >&2
    exit 113
    ;;
  enable)
    printf 'false' > "{disabled}"
    if [ "$mode" = "reload_same_path_on_enable" ]; then
      # Simulate concurrent external same-path reload right before `launchctl load`!
      printf '1' > "{loaded}"
    fi
    exit 0
    ;;
  disable)
    printf 'true' > "{disabled}"
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > "{disabled}"
    fi
    printf '1' > "{loaded}"
    exit 0
    ;;
  unload|bootout)
    printf '0' > "{loaded}"
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        loaded = loaded_file.display(),
        disabled = disabled_file.display(),
        fo = fail_once_file.display(),
        label = label,
        plist = plist_path.display(),
    );
    let launchctl_bin = bin_dir.join("launchctl");
    std::fs::write(&launchctl_bin, launchctl_script).unwrap();
    std::fs::set_permissions(&launchctl_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _guard = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[("HOME", &home), ("XDG_CONFIG_HOME", &xdg_cfg)],
    );

    // 1. Round 29 P2-4: Same-path unexpected reload arriving right before
    //    restoration `launchctl load` MUST be rejected WITHOUT calling legacy
    //    `launchctl load`!
    {
        let _ = install_transactional(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap.was_loaded && snap.disabled_override == Some(false));

        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "reload_same_path_on_enable").unwrap();

        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("unexpectedly reloaded"),
            "P2-4: same-path reload before restoration load must fail explicitly: {msg}"
        );
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls.lines().any(|l| l.starts_with("load ")),
            "P2-4: must NOT invoke legacy `launchctl load` when job was reloaded concurrently:\n{calls}"
        );
    }

    // 2. Round 29 P2-5: Originally unloaded + disabled (`was_loaded = false,
    //    was_active = false, disabled_override = Some(true)`) snapshot whose
    //    override was cleared during forward install, encountering a transient
    //    pre-override inspection failure during rollback -> MUST still reapply
    //    `Disabled = true` via guarded recovery!
    {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(!snap.was_loaded && !snap.was_active && snap.disabled_override == Some(true));

        // Simulate forward install having cleared the disabled override, then
        // rollback hitting a transient pre-override `launchctl list` error.
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&fail_once_file, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "fail_pre_override_list_once").unwrap();

        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("before restoring disabled override"),
            "P2-5: expected pre-override inspection error, got: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "P2-5: originally unloaded+disabled service MUST recover Disabled=true on transient failure"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn round30_macos_standalone_restart_unloaded_guard_and_early_disabled_recovery() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg");
    let service_dir = tmp.path().join("service");
    let bin_dir = tmp.path().join("bin");
    let agents_dir = home.join("Library/LaunchAgents");
    let cfg_dir = xdg_cfg.join("cryo");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cur_exe = std::env::current_exe().unwrap();

    let mode_file = tmp.path().join("mode.txt");
    let loaded_file = tmp.path().join("loaded.txt");
    let disabled_file = tmp.path().join("disabled.txt");
    let list_cnt_file = tmp.path().join("list_cnt.txt");
    let log_file = tmp.path().join("launchctl.log");

    std::fs::write(&mode_file, "normal").unwrap();
    std::fs::write(&loaded_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    std::fs::write(&list_cnt_file, "0").unwrap();
    std::fs::write(&log_file, "").unwrap();

    let launchctl_script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}"
mode="$(cat "{mode}")"
loaded="$(cat "{loaded}")"
disabled="$(cat "{disabled}")"
case "$1" in
  print-disabled)
    printf '{{\n\t"{label}" => %s\n}}\n' "$disabled"
    exit 0
    ;;
  list)
    if [ "$mode" = "restart_reload_race" ]; then
      c="$(cat "{lc}")"
      c=$((c + 1))
      printf '%s' "$c" > "{lc}"
      # Call 1 (initial provenance): Unloaded -> chooses LoadExistingPlist.
      # Call 2 (final pre-load check): concurrently loaded from same plist path!
      if [ "$c" -ge 2 ]; then
        printf '{{\n\t"PID" = 7777;\n\t"Label" = "{label}";\n}};\n'
        exit 0
      fi
      printf 'Could not find service "{label}" in domain\n' >&2
      exit 113
    fi
    if [ "$loaded" = "1" ]; then
      printf '{{\n\t"PID" = 7777;\n\t"Label" = "{label}";\n}};\n'
      exit 0
    fi
    printf 'Could not find service "{label}" in domain\n' >&2
    exit 113
    ;;
  print)
    if [ "$mode" = "restart_reload_race" ] || [ "$loaded" = "1" ]; then
      python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tpid = 7777")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
      exit 0
    fi
    printf 'Could not find service\n' >&2
    exit 113
    ;;
  disable)
    if [ "$mode" = "early_write_fail_and_disable_fail" ]; then
      printf 'simulated disable failure\n' >&2
      exit 1
    fi
    printf 'true' > "{disabled}"
    exit 0
    ;;
  enable)
    printf 'false' > "{disabled}"
    exit 0
    ;;
  load)
    if [ "$2" = "-w" ]; then
      printf 'false' > "{disabled}"
    fi
    printf '1' > "{loaded}"
    exit 0
    ;;
  unload|bootout)
    printf '0' > "{loaded}"
    exit 0
    ;;
  kickstart)
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        loaded = loaded_file.display(),
        disabled = disabled_file.display(),
        lc = list_cnt_file.display(),
        label = label,
        plist = plist_path.display(),
    );
    let launchctl_bin = bin_dir.join("launchctl");
    std::fs::write(&launchctl_bin, launchctl_script).unwrap();
    std::fs::set_permissions(&launchctl_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _guard = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[("HOME", &home), ("XDG_CONFIG_HOME", &xdg_cfg)],
    );

    // Install a valid plist first.
    let _ = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap();

    // 1. Round 30 P2-5: Standalone `restart()` selecting `LoadExistingPlist`
    //    when launchd concurrently loads the same-path job before `launchctl load`
    //    MUST fail with `"unexpectedly reloaded"` and ZERO `launchctl load` calls!
    {
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&list_cnt_file, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "restart_reload_race").unwrap();
        let err = restart("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err:#}").contains("unexpectedly reloaded"),
            "P2-5: standalone restart must reject concurrently reloaded job: {err:#}"
        );
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls.lines().any(|l| l.starts_with("load ")),
            "P2-5: standalone restart must NOT call legacy `launchctl load` after reload race:\n{calls}"
        );
    }

    // 2. Round 30 P2-6: Early rollback failure (writing original plist fails
    //    in open mode while `Agents` dir is read-only) on an originally disabled
    //    service MUST still reapply `Disabled = true`, AND when `launchctl disable`
    //    fails, report the override recovery failure in the error!
    if unsafe { libc::geteuid() } != 0 {
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert_eq!(snap.disabled_override, Some(true));

        // Simulate forward install having cleared Disabled=false, then dir becomes read-only
        // so writing the original plist fails with PermissionDenied before the post-write phase.
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::set_permissions(&agents_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err_ok_dis =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, false, None)
                .unwrap_err();
        std::fs::set_permissions(&agents_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            format!("{err_ok_dis:#}").contains("stage")
                || format!("{err_ok_dis:#}").contains("Permission"),
            "expected write failure on read-only dir: {err_ok_dis:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "P2-6: early plist-write failure MUST still recover Disabled=true override!"
        );

        // And when `launchctl disable` itself fails during early recovery, the error MUST report it!
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "early_write_fail_and_disable_fail").unwrap();
        std::fs::set_permissions(&agents_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err_bad_dis =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, false, None)
                .unwrap_err();
        std::fs::set_permissions(&agents_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            format!("{err_bad_dis:#}").contains("also failed to restore Disabled=true override"),
            "P2-6: failed early Disabled=true recovery MUST be reported in error: {err_bad_dis:#}"
        );
    }
}

#[test]
fn round31_macos_open_restore_xdg_symlink_repoint_and_disabled_override_recovery() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cli_xdg = tmp.path().join("cli-xdg");
    let evil_xdg = tmp.path().join("evil-xdg");
    let link_xdg = tmp.path().join("plist-xdg-link");
    let service_dir = tmp.path().join("service-dir");
    let bin_dir = tmp.path().join("bin");
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(cli_xdg.join("cryo")).unwrap();
    std::fs::create_dir_all(evil_xdg.join("cryo")).unwrap();
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();

    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let cfg_path = cli_xdg.join("cryo/cryohub.toml");
    let cur_exe = std::env::current_exe().unwrap();

    let mode_file = tmp.path().join("mode.txt");
    let loaded_file = tmp.path().join("loaded.txt");
    let running_file = tmp.path().join("running.txt");
    let disabled_file = tmp.path().join("disabled.txt");
    let log_file = tmp.path().join("launchctl.log");
    std::fs::write(&running_file, "1").unwrap();

    let launchctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo normal)"
loaded="$(cat "{loaded}" 2>/dev/null || echo 0)"
running="$(cat "{running}" 2>/dev/null || echo 1)"
dis="$(cat "{dis}" 2>/dev/null || echo none)"
case "$1" in
  list)
    if [ "$loaded" = "1" ]; then
      if [ "$running" = "1" ]; then
        printf '{{\n\t"PID" = 4242;\n\t"Label" = "{label}";\n}};\n'
        if [ "$mode" = "arm_drop_running_after_post_load_list" ]; then
          echo "drop_running_after_next_list" > "{mode}"
        elif [ "$mode" = "drop_running_after_next_list" ]; then
          echo "0" > "{running}"
          echo "dropped_before_final_list" > "{mode}"
        fi
      else
        printf '{{\n\t"Label" = "{label}";\n}};\n'
        if [ "$mode" = "arm_start_before_pre_kickstart_list" ]; then
          echo "start_on_next_list_after_liveness" > "{mode}"
        elif [ "$mode" = "start_on_next_list_after_liveness" ]; then
          echo "1" > "{running}"
          echo "started_before_pre_kickstart" > "{mode}"
        fi
      fi
      exit 0
    fi
    exit 113
    ;;
  print)
    if [ "$loaded" = "1" ]; then
      if [ "$mode" = "arm_pre_kickstart_print" ]; then
        echo "repoint_on_this_print" > "{mode}"
      elif [ "$mode" = "repoint_on_this_print" ]; then
        rm -f "{link}"
        ln -s "{evil}" "{link}"
        echo "repoint_fired" > "{mode}"
      elif [ "$mode" = "arm_print_not_running_after_post_load" ]; then
        echo "print_not_running_on_next_print" > "{mode}"
      elif [ "$mode" = "print_not_running_on_next_print" ]; then
        echo "printed_not_running" > "{mode}"
        python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = not running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
        exit 0
      fi
      python3 -c 'import os,plistlib,sys
lbl,p=sys.argv[1],sys.argv[2]
print("gui/501/" + lbl + " = {{")
print(f"\tpath = {{p}}")
print("\tstate = running")
try:
 d=plistlib.load(open(p,"rb"))
 a=d.get("ProgramArguments")
 if isinstance(a,list) and a:
  print(f"\tprogram = {{a[0]}}")
  print("\targuments = {{")
  for x in a: print(f"\t\t{{x}}")
  print("\t}}")
 e=d.get("EnvironmentVariables") or {{}}
 if isinstance(e,dict):
  print("\tenvironment = {{")
  for k,v in e.items(): print(f"\t\t{{k}} => {{v}}")
  print("\t}}")
except Exception:
 pass
print("}}")' '{label}' '{plist}'
      exit 0
    fi
    exit 113
    ;;
  print-disabled)
    if [ "$dis" = "true" ]; then
      printf '\t"{label}" => disabled\n'
    elif [ "$dis" = "false" ]; then
      printf '\t"{label}" => enabled\n'
    fi
    exit 0
    ;;
  enable)
    echo "false" > "{dis}"
    if [ "$mode" = "repoint_before_load" ]; then
      rm -f "{link}"
      ln -s "{evil}" "{link}"
    fi
    exit 0
    ;;
  disable)
    echo "true" > "{dis}"
    exit 0
    ;;
  unload|bootout)
    echo "0" > "{loaded}"
    echo "0" > "{running}"
    exit 0
    ;;
  load)
    if [ "$mode" = "load_fail" ]; then
      echo "simulated launchctl load failure" >&2
      exit 1
    elif [ "$mode" = "fail_first_load_then_no_run_at_load" ]; then
      echo "load_no_run_at_load" > "{mode}"
      echo "simulated forward launchctl load failure" >&2
      exit 1
    fi
    echo "1" > "{loaded}"
    if [ "$mode" = "load_no_run_at_load" ] || [ "$mode" = "load_no_pid_even_after_kickstart" ] || [ "$mode" = "kickstart_then_exit_before_final_list" ] || [ "$mode" = "kickstart_then_print_not_running" ]; then
      echo "0" > "{running}"
    elif [ "$mode" = "start_before_pre_kickstart_list" ]; then
      echo "0" > "{running}"
      echo "arm_start_before_pre_kickstart_list" > "{mode}"
    elif [ "$mode" = "repoint_on_pre_kickstart_print" ]; then
      echo "0" > "{running}"
      echo "arm_pre_kickstart_print" > "{mode}"
    elif [ "$mode" = "run_at_load_then_exit_before_final_list" ]; then
      echo "1" > "{running}"
      echo "arm_drop_running_after_post_load_list" > "{mode}"
    elif [ "$mode" = "run_at_load_then_print_not_running" ]; then
      echo "1" > "{running}"
      echo "arm_print_not_running_after_post_load" > "{mode}"
    else
      echo "1" > "{running}"
    fi
    if [ "$mode" = "repoint_during_load" ]; then
      rm -f "{link}"
      ln -s "{evil}" "{link}"
    fi
    exit 0
    ;;
  kickstart)
    if [ "$loaded" != "1" ]; then
      exit 113
    fi
    if [ "$mode" = "kickstart_then_exit_before_final_list" ]; then
      echo "1" > "{running}"
      echo "drop_running_after_next_list" > "{mode}"
    elif [ "$mode" = "kickstart_then_print_not_running" ]; then
      echo "1" > "{running}"
      echo "print_not_running_on_next_print" > "{mode}"
    elif [ "$mode" != "load_no_pid_even_after_kickstart" ]; then
      echo "1" > "{running}"
    fi
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        loaded = loaded_file.display(),
        running = running_file.display(),
        dis = disabled_file.display(),
        label = label,
        plist = plist_path.display(),
        link = link_xdg.display(),
        evil = evil_xdg.display(),
    );
    let stub_launchctl = bin_dir.join("launchctl");
    std::fs::write(&stub_launchctl, launchctl_script).unwrap();
    std::fs::set_permissions(&stub_launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", cli_xdg.as_path()),
        ],
    );

    let orig_cfg = b"public = false\nport = 8765\n";
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    let open_plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>{label}</string>\n\
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{xdg}</string></dict>\n\
</dict></plist>\n",
        label = label,
        exe = cur_exe.display(),
        xdg = link_xdg.display(),
    );
    let open_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(orig_cfg),
    };

    // 1a. P1-2: Repointing the plist's `XDG_CONFIG_HOME` symlink right BEFORE
    //     `launchctl load` (while plist bytes & CLI cryohub.toml stay identical)
    //     MUST quarantine instead of loading!
    {
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();

        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "repoint_before_load").unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            None,
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined") && msg.contains("XDG_CONFIG_HOME"),
            "P1-2a: repointed XDG_CONFIG_HOME symlink before load must quarantine: {msg}"
        );
        assert!(!plist_path.exists());
        assert_eq!(std::fs::read_to_string(&loaded_file).unwrap().trim(), "0");
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls.lines().any(|l| l.starts_with("load ")),
            "P1-2a: must NOT call launchctl load when XDG_CONFIG_HOME symlink changed:\n{calls}"
        );
    }

    // 1b. P1-2: Repointing the plist's `XDG_CONFIG_HOME` symlink DURING
    //     `launchctl load` MUST quarantine after activation instead of
    //     returning `RestoredActive`!
    {
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();

        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "repoint_during_load").unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            None,
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined") && msg.contains("XDG_CONFIG_HOME"),
            "P1-2b: repointed XDG_CONFIG_HOME symlink during load must quarantine: {msg}"
        );
        assert!(!plist_path.exists());
        assert_eq!(std::fs::read_to_string(&loaded_file).unwrap().trim(), "0");
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true"
        );
    }

    // 2. P2-4: Rollback on an originally `Disabled = true` service:
    //    (a) When `write_file_atomic_checked_no_follow_with_mode` hits a partial
    //        publish leaving `staged_still_at_dest`, rollback MUST still recover
    //        `Disabled = true` using that verified staged identity!
    //    (b) When local tampering prevents `launchctl disable`, rollback MUST
    //        NOT mutate the foreign/tampered job AND MUST explicitly report
    //        `"refused to restore Disabled=true override"`!
    {
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert_eq!(snap.disabled_override, Some(true));

        let supports_exchange = super::fs::probe_atomic_exchange_supported(&agents_dir);
        let plist_for_hook = plist_path.clone();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&log_file, "").unwrap();
        super::fs::set_test_fail_swap_back(true);
        super::fs::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == plist_for_hook {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.write_all(b"<!-- tampered -->").unwrap();
            }
        })));
        let err =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, false, None)
                .unwrap_err();
        super::fs::set_test_fail_swap_back(false);
        super::fs::set_test_pre_mutate_hook(None);
        let msg = format!("{err:#}");
        if supports_exchange {
            // Partial publish left our restored staged plist at dest -> recovered Disabled=true!
            assert_eq!(
                std::fs::read_to_string(&disabled_file).unwrap().trim(),
                "true",
                "P2-4a: partial publish with staged_still_at_dest must recover Disabled=true: {msg}"
            );
        } else {
            // Fallback rejected cleanly on local tamper -> must refuse disable AND report it!
            assert_eq!(
                std::fs::read_to_string(&disabled_file).unwrap().trim(),
                "false"
            );
            assert!(
                msg.contains("refused to restore Disabled=true override"),
                "P2-4b: tamper refusal must explicitly report unresolved Disabled=true override: {msg}"
            );
        }

        // Deterministic local-tamper refusal check (even on APFS with exchange support!):
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        let snap2 = snapshot("hub", &service_dir).unwrap().unwrap();
        let plist_for_fb = plist_path.clone();
        std::fs::write(&disabled_file, "false").unwrap();
        super::fs::set_test_force_exchange_fallback(true);
        super::fs::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == plist_for_fb {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.write_all(b"<!-- tampered-fallback -->").unwrap();
            }
        })));
        let err_tamper =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap2), None, false, None)
                .unwrap_err();
        super::fs::set_test_force_exchange_fallback(false);
        super::fs::set_test_pre_mutate_hook(None);
        let msg_tamper = format!("{err_tamper:#}");
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "false",
            "P2-4b: must NOT call launchctl disable on locally tampered plist"
        );
        assert!(
            msg_tamper.contains("refused to restore Disabled=true override"),
            "P2-4b: must explicitly report refusal to restore Disabled=true override: {msg_tamper}"
        );
    }

    // 3. Round 32 P2-9: Relative CLI `XDG_CONFIG_HOME` with a valid LaunchAgent
    //    plist pinning the resolved absolute config root MUST restore cleanly
    //    (`RestoredActive`) instead of quarantining!
    {
        let rel_base = std::env::current_dir().unwrap();
        let rel_tmp = tempfile::tempdir_in(&rel_base).unwrap();
        let rel_name = rel_tmp.path().file_name().unwrap().to_os_string();
        let rel_xdg = std::path::PathBuf::from(&rel_name);
        let abs_xdg = rel_tmp.path().to_path_buf();
        std::fs::create_dir_all(abs_xdg.join("cryo")).unwrap();
        let rel_cfg_path = rel_xdg.join("cryo/cryohub.toml");
        let abs_cfg_path = abs_xdg.join("cryo/cryohub.toml");
        std::fs::write(&abs_cfg_path, orig_cfg).unwrap();

        let rel_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>{label}</string>\n\
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{xdg}</string></dict>\n\
</dict></plist>\n",
            label = label,
            exe = cur_exe.display(),
            xdg = abs_xdg.display(),
        );
        std::fs::write(&plist_path, &rel_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        // Safety: `_env` already holds the process-wide env-var test mutex.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &rel_xdg);
        }
        let snap_rel = snapshot("hub", &service_dir).unwrap().unwrap();
        let rel_expect = OpenRestoreConfigExpectation {
            path: &rel_cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        let outcome = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_rel),
            None,
            false,
            Some(&rel_expect),
        );
        unsafe {
            match prev_xdg {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }
        assert_eq!(
            outcome.unwrap(),
            ServiceRestoreOutcome::RestoredActive,
            "P2-9: relative CLI XDG_CONFIG_HOME must match resolved absolute plist XDG_CONFIG_HOME"
        );
    }

    // 4. Round 32 P3-2: Early pre-restore ownership/integrity failure on an
    //    originally `Disabled = true` snapshot MUST remain non-mutating AND
    //    explicitly report the unresolved Disabled=true override!
    {
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_early = snapshot("hub", &service_dir).unwrap().unwrap();
        // Simulate external plist modification BEFORE restore_snapshot_with_receipt starts!
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&plist_path, b"<!-- external edit -->").unwrap();
        let err_early = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_early),
            None,
            false,
            None,
        )
        .unwrap_err();
        let msg_early = format!("{err_early:#}");
        assert!(
            msg_early.contains("refused to restore Disabled=true override"),
            "P3-2: early pre-restore integrity refusal must report unresolved Disabled=true override: {msg_early}"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "false",
            "P3-2: early pre-restore refusal must remain non-mutating"
        );
    }

    // 5. Round 37 P3-1: Snapshot with `plist_bytes = None` and
    //    `disabled_override = Some(true)` (pre-existing disabled override with
    //    no plist) where rollback removes the newly created plist cleanly but
    //    hits a post-removal finalization failure (parent-dir sync EIO) ->
    //    MUST still verify absence + Unloaded and reapply `Disabled = true`
    //    while preserving the post-removal finalization error!
    {
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_no_plist = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_no_plist.plist_bytes.is_none());
        assert_eq!(snap_no_plist.disabled_override, Some(true));

        // Simulate install created a plist and cleared the disabled override.
        std::fs::write(&plist_path, &open_plist).unwrap();
        let (created_bytes, _, created_id) =
            super::fs::read_regular_file_bounded_no_follow_with_id(
                &plist_path,
                "LaunchAgent plist",
            )
            .unwrap()
            .unwrap();
        let receipt = ServiceInstallReceipt {
            unit_path: Some(plist_path.clone()),
            file_id: Some(created_id),
            file_bytes: Some(created_bytes),
        };
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();

        crate::persistence::set_test_fail_parent_dir_sync(true);
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_no_plist),
            Some(&receipt),
            false,
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_fail_parent_dir_sync(false);
        let msg = format!("{err:#}");
        assert!(
            crate::persistence::is_post_removal_finalization_error(&err)
                && msg.contains("failed to sync parent directory"),
            "P3-1: must preserve post-removal finalization error: {msg}"
        );
        assert!(
            !msg.contains("refused to restore Disabled=true override"),
            "P3-1: must not misclassify completed plist deletion as external disappearance: {msg}"
        );
        assert!(
            !plist_path.exists(),
            "P3-1: newly created plist must have been removed"
        );
        assert_eq!(
            std::fs::read_to_string(&disabled_file).unwrap().trim(),
            "true",
            "P3-1: pre-existing Disabled=true override MUST be reapplied after post-removal finalization error"
        );
    }

    // 6. Round 38 P2-3 + Round 39 P2-2: Originally active, loaded LaunchAgent
    //    plist where restoration republishes the previous plist cleanly but hits
    //    parent-dir sync EIO -> MUST continue the guarded override, load, and
    //    kickstart sequence (leaving the service loaded & active without
    //    unnecessary recovery backups or false unverified-ownership attribution)
    //    while still returning the preserved post-publish finalization error!
    {
        for entry in std::fs::read_dir(&agents_dir).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".cryo-backup."))
            {
                let _ = std::fs::remove_file(p);
            }
        }
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_active = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_active.was_loaded && snap_active.was_active);

        // Simulate install replaced the plist with a valid updated plist (no
        // XML comments, which `plist_xml` strictly rejects).
        let replaced_plist = open_plist.replace(
            "<string>daemon</string>",
            "<string>daemon</string><string>--public</string>",
        );
        std::fs::write(&plist_path, &replaced_plist).unwrap();
        let (rep_bytes, _, rep_id) = super::fs::read_regular_file_bounded_no_follow_with_id(
            &plist_path,
            "LaunchAgent plist",
        )
        .unwrap()
        .unwrap();
        let rep_receipt = ServiceInstallReceipt {
            unit_path: Some(plist_path.clone()),
            file_id: Some(rep_id),
            file_bytes: Some(rep_bytes),
        };

        let plist_for_p23 = plist_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == plist_for_p23 {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_p23 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_active),
            Some(&rep_receipt),
            false,
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        let msg_p23 = format!("{err_p23:#}");
        assert!(
            crate::persistence::partial_publish_mismatch(&err_p23).is_some()
                && msg_p23.contains("failed to sync parent directory"),
            "Round 38 P2-3: must preserve post-publish finalization error: {msg_p23}"
        );
        assert!(
            !msg_p23.contains("unverified") && !msg_p23.contains("backup saved to"),
            "Round 38 P2-3: must not misattribute clean publish sync failure to unverified ownership or create unnecessary backup: {msg_p23}"
        );
        assert_eq!(
            std::fs::read_to_string(&plist_path).unwrap(),
            open_plist,
            "Round 38 P2-3: original plist bytes must remain restored on disk"
        );
        assert_eq!(
            std::fs::read_to_string(&loaded_file).unwrap().trim(),
            "1",
            "Round 38 P2-3: originally active, loaded service MUST be reloaded instead of abandoned unloaded"
        );
        assert_eq!(
            std::fs::read_to_string(&running_file).unwrap().trim(),
            "1",
            "Round 38 P2-3: originally active service MUST remain running"
        );
        let stray_backups: Vec<_> = std::fs::read_dir(&agents_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".cryo-backup."))
            .collect();
        assert!(
            stray_backups.is_empty(),
            "Round 38 P2-3: must not create unnecessary recovery backups: {stray_backups:?}"
        );
    }

    // 7. Round 39 P2-1 + P3-1:
    //    (7a) Originally active job without RunAtLoad (`load` leaves it loaded
    //         with no PID) MUST invoke guarded `launchctl kickstart` and return
    //         `RestoredActive` (both transactional and standalone install rollback!),
    //         and MUST fail if no PID appears even after kickstart!
    //    (7b) Compound failure (restoration-write sync EIO followed by `load`
    //         failure) MUST preserve BOTH the primary `PartialPublishMismatchError`
    //         cause chain AND the subsequent `launchctl load` failure!
    {
        // (7a-1) Transactional restore of active job without RunAtLoad:
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_no_ral = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_no_ral.was_loaded && snap_no_ral.was_active);

        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "load_no_run_at_load").unwrap();
        let outcome = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_no_ral),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            outcome,
            ServiceRestoreOutcome::RestoredActive,
            "Round 39 P2-1: active job loaded without PID must be kickstarted to RestoredActive"
        );
        assert_eq!(std::fs::read_to_string(&running_file).unwrap().trim(), "1");
        let calls_7a = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_7a.contains("kickstart gui/") && !calls_7a.contains("kickstart -k"),
            "Round 39 P2-1 + Round 41 P2-3: rollback must invoke non-killing `launchctl kickstart gui/...`:\n{calls_7a}"
        );

        // (7a-2) If kickstart still produces no PID, rollback MUST error rather
        //        than silently degrading to RestoredLoaded!
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        let snap_no_pid = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, "load_no_pid_even_after_kickstart").unwrap();
        let err_no_pid = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_no_pid),
            None,
            false,
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err_no_pid:#}")
                .contains("remained loaded without a running PID after launchctl kickstart"),
            "Round 39 P2-1: missing PID after kickstart must return an error: {err_no_pid:#}"
        );

        // (7a-3) Standalone `install()` captures actual `was_active = true` and
        //        kickstarts the restored job when forward load fails!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "fail_first_load_then_no_run_at_load").unwrap();
        let err_sa = super::macos::install(
            "hub",
            &service_dir,
            &cur_exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err_sa:#}").contains("launchctl load"),
            "Round 39 P2-1 (standalone): expected forward load error: {err_sa:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&running_file).unwrap().trim(),
            "1",
            "Round 39 P2-1 (standalone): rollback must capture was_active=true and kickstart restored job"
        );
        let calls_sa = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_sa.contains("kickstart gui/") && !calls_sa.contains("kickstart -k"),
            "Round 39 P2-1 + Round 41 P2-3 (standalone): rollback must invoke non-killing `launchctl kickstart gui/...`:\n{calls_sa}"
        );

        // (7a-4) Round 40 P2-1: Open-mode symlink/config drift occurring DURING
        //        the blocking pre-kickstart `launchctl print` MUST quarantine
        //        with exactly one backup and NEVER execute `launchctl kickstart`!
        for entry in std::fs::read_dir(&agents_dir).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".cryo-backup."))
            {
                let _ = std::fs::remove_file(p);
            }
        }
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_pre_ks = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_pre_ks.was_loaded && snap_pre_ks.was_active);
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "repoint_on_pre_kickstart_print").unwrap();
        let err_pre_ks = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_pre_ks),
            None,
            false,
            Some(&open_expect),
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "repoint_fired",
            "Round 40 P2-1: pre-kickstart print repoint hook must have executed"
        );
        let calls_pre_ks = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_pre_ks.contains("kickstart"),
            "Round 40 P2-1: kickstart MUST NOT run after pre-kickstart open-config drift:\n{calls_pre_ks}"
        );
        assert!(
            format!("{err_pre_ks:#}").contains("Quarantined"),
            "Round 40 P2-1: pre-kickstart open-config drift must quarantine: {err_pre_ks:#}"
        );
        let backups_pre_ks: Vec<_> = std::fs::read_dir(&agents_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".cryo-backup."))
            .collect();
        assert_eq!(
            backups_pre_ks.len(),
            1,
            "Round 40 P2-1: pre-kickstart drift quarantine must write exactly one backup: {backups_pre_ks:?}"
        );
        // Restore link_xdg back to cli_xdg for subsequent assertions.
        let _ = std::fs::remove_file(&link_xdg);
        std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();

        // (7a-5) Round 40 P2-2 (kickstart path): A restored process that has a
        //        PID on the first post-kickstart `launchctl list` but exits
        //        before final ownership verification MUST return an error rather
        //        than reporting `RestoredActive` from a stale PID!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_exit_ks = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "kickstart_then_exit_before_final_list").unwrap();
        let err_exit_ks = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_exit_ks),
            None,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "dropped_before_final_list",
            "Round 40 P2-2 (kickstart): stub must have dropped PID between post-kickstart list and final list"
        );
        assert!(
            format!("{err_exit_ks:#}")
                .contains("exited before final ownership verification completed"),
            "Round 40 P2-2 (kickstart): stale PID must not produce RestoredActive: {err_exit_ks:#}"
        );

        // (7a-6) Round 40 P2-2 (ordinary RunAtLoad path): Same stale-PID check
        //        when `launchctl load` starts a PID that exits before final
        //        ownership verification!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_exit_ral = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "run_at_load_then_exit_before_final_list").unwrap();
        let err_exit_ral = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_exit_ral),
            None,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "dropped_before_final_list",
            "Round 40 P2-2 (RunAtLoad): stub must have dropped PID before final ownership list"
        );
        let calls_exit_ral = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_exit_ral.contains("kickstart"),
            "Round 40 P2-2 (RunAtLoad): ordinary RunAtLoad path should not invoke kickstart:\n{calls_exit_ral}"
        );
        assert!(
            format!("{err_exit_ral:#}")
                .contains("exited before final ownership verification completed"),
            "Round 40 P2-2 (RunAtLoad): stale PID must not produce RestoredActive: {err_exit_ral:#}"
        );

        // (7a-7) Round 41 P2-3: When the initial liveness query is PID-less,
        //        but launchd starts the job before pre-kickstart verification,
        //        rollback MUST skip `launchctl kickstart` and still complete
        //        final verification to return `RestoredActive`!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_already_started = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "start_before_pre_kickstart_list").unwrap();
        let outcome_already_started = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_already_started),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            outcome_already_started,
            ServiceRestoreOutcome::RestoredActive,
            "Round 41 P2-3: job started before pre-kickstart check must return RestoredActive"
        );
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "started_before_pre_kickstart",
            "Round 41 P2-3: stub must have transitioned to running before pre-kickstart verification"
        );
        let calls_already_started = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_already_started.contains("kickstart"),
            "Round 41 P2-3: rollback MUST NOT kickstart an already-started job:\n{calls_already_started}"
        );

        // (7a-8) Round 41 P2-2 (kickstart path): Process exits AFTER final
        //        `launchctl list` (which reported PID 4242) and BEFORE final
        //        `launchctl print` (which reports `state = not running`) ->
        //        MUST error rather than reporting `RestoredActive`!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_p22_ks = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "kickstart_then_print_not_running").unwrap();
        let err_p22_ks = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_p22_ks),
            None,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "printed_not_running",
            "Round 41 P2-2 (kickstart): final launchctl print must have reported state = not running"
        );
        assert!(
            format!("{err_p22_ks:#}")
                .contains("exited before final ownership verification completed"),
            "Round 41 P2-2 (kickstart): state=not running in final print must error: {err_p22_ks:#}"
        );

        // (7a-9) Round 41 P2-2 (ordinary RunAtLoad path): Same post-list /
        //        pre-print exit caught on ordinary load without kickstart!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_p22_ral = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "run_at_load_then_print_not_running").unwrap();
        let err_p22_ral = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_p22_ral),
            None,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "printed_not_running",
            "Round 41 P2-2 (RunAtLoad): final launchctl print must have reported state = not running"
        );
        let calls_p22_ral = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_p22_ral.contains("kickstart"),
            "Round 41 P2-2 (RunAtLoad): ordinary RunAtLoad path should not call kickstart:\n{calls_p22_ral}"
        );
        assert!(
            format!("{err_p22_ral:#}")
                .contains("exited before final ownership verification completed"),
            "Round 41 P2-2 (RunAtLoad): state=not running in final print must error: {err_p22_ral:#}"
        );

        // (7b) Compound failure: restoration-write sync EIO followed by `load`
        //      failure preserves BOTH errors and the typed primary cause chain!
        std::fs::write(&plist_path, &open_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&running_file, "1").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_cmp = snapshot("hub", &service_dir).unwrap().unwrap();
        let plist_for_7b = plist_path.clone();
        std::fs::write(&mode_file, "load_fail").unwrap();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == plist_for_7b {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_7b =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_cmp), None, false, None)
                .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        let msg_7b = format!("{err_7b:#}");
        assert!(
            crate::persistence::partial_publish_mismatch(&err_7b).is_some()
                && msg_7b.contains("failed to sync parent directory")
                && msg_7b.contains("subsequent restoration failure")
                && msg_7b.contains("launchctl load"),
            "Round 39 P3-1 (macOS): compound failure must preserve BOTH sync EIO and load failure: {msg_7b}"
        );
    }
}

#[test]
fn round50_p2_4_p2_5_p2_7_plist_and_launchctl_print_parsing() {
    use super::plist_xml::{
        extract_launchd_plist_installed_daemon_config, parse_launchctl_print_info,
    };

    // 1. `parse_launchctl_print_info` parses path, state, program, arguments, and environment.
    let sample_print = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tactive count = 1\n",
        "\tpath = /Users/alice/Library/LaunchAgents/com.cryo.hub.abcd.plist\n",
        "\tstate = running\n",
        "\tprogram = /usr/local/bin/cryohub\n",
        "\targuments = {\n",
        "\t\t/usr/local/bin/cryohub\n",
        "\t\tdaemon\n",
        "\t\t--public\n",
        "\t}\n",
        "\tenvironment = {\n",
        "\t\tXPC_SERVICE_NAME => com.cryo.hub.abcd\n",
        "\t\tXDG_CONFIG_HOME => /Users/alice/.config\n",
        "\t\tXDG_STATE_HOME => \n",
        "\t\tXDG_DATA_HOME => /Users/alice/.local/share\n",
        "\t}\n",
        "}\n",
    );
    let info = parse_launchctl_print_info(sample_print);
    assert_eq!(
        info.path.as_deref(),
        Some(Path::new(
            "/Users/alice/Library/LaunchAgents/com.cryo.hub.abcd.plist"
        ))
    );
    assert_eq!(info.state.as_deref(), Some("running"));
    assert_eq!(info.program.as_deref(), Some("/usr/local/bin/cryohub"));
    assert_eq!(
        info.arguments.as_deref(),
        Some(
            &[
                "/usr/local/bin/cryohub".to_string(),
                "daemon".to_string(),
                "--public".to_string()
            ][..]
        )
    );
    let env_map = info.environment.as_ref().expect("parsed environment block");
    assert_eq!(
        env_map.get("XDG_CONFIG_HOME").map(String::as_str),
        Some("/Users/alice/.config")
    );
    assert_eq!(env_map.get("XDG_STATE_HOME").map(String::as_str), Some(""));
    assert_eq!(
        env_map.get("XDG_DATA_HOME").map(String::as_str),
        Some("/Users/alice/.local/share")
    );

    // Malformed / duplicate environment block fails closed (`None`).
    let dup_env = "\
gui/501/com.cryo.hub.abcd = {
\tpath = /tmp/a.plist
\tenvironment = {
\t\tXDG_CONFIG_HOME => /a
\t\tXDG_CONFIG_HOME => /b
\t}
}
";
    assert!(parse_launchctl_print_info(dup_env).environment.is_none());

    // 2. `extract_launchd_plist_installed_daemon_config` validates pinned XDG & daemon args.
    let valid_plist = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\"><dict>
  <key>Label</key><string>com.cryo.hub.test</string>
  <key>ProgramArguments</key><array>
    <string>/usr/local/bin/cryohub</string>
    <string>daemon</string>
    <string>--host</string><string>0.0.0.0</string>
    <string>--port</string><string>9123</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>XDG_CONFIG_HOME</key><string>/Users/alice/.config</string>
    <key>XDG_STATE_HOME</key><string></string>
    <key>XDG_DATA_HOME</key><string>/Users/alice/.local/share</string>
  </dict>
</dict></plist>";
    let spec = extract_launchd_plist_installed_daemon_config(valid_plist).unwrap();
    assert_eq!(
        spec.daemon_config.config_root,
        PathBuf::from("/Users/alice/.config")
    );
    assert_eq!(spec.daemon_config.host_override.as_deref(), Some("0.0.0.0"));
    assert_eq!(spec.daemon_config.port_override, Some(9123));
    assert_eq!(spec.daemon_config.public_override, None);
    assert_eq!(
        spec.env_vars.get("XDG_STATE_HOME").map(String::as_str),
        Some("")
    );
    assert_eq!(
        spec.env_vars.get("XDG_DATA_HOME").map(String::as_str),
        Some("/Users/alice/.local/share")
    );
    assert_eq!(spec.program_args.len(), 6);

    // Duplicate `path =`, duplicate `program =`, duplicate `environment = {`,
    // and unclosed brace ALL fail closed (`None`) (Round 51 P2-6).
    let dup_prog = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tprogram = /a\n",
        "\tprogram = /b\n",
        "}\n",
    );
    assert!(parse_launchctl_print_info(dup_prog).program.is_none());
    let dup_path = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tpath = /tmp/b.plist\n",
        "}\n",
    );
    assert!(parse_launchctl_print_info(dup_path).path.is_none());
    let dup_env_block = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tenvironment = {\n\t\tPATH => /usr/bin\n\t}\n",
        "\tenvironment = {\n\t\tPATH => /bin\n\t}\n",
        "}\n",
    );
    assert!(parse_launchctl_print_info(dup_env_block)
        .environment
        .is_none());
    let unclosed = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tprogram = /a\n",
    );
    let unclosed_info = parse_launchctl_print_info(unclosed);
    assert!(unclosed_info.path.is_none() && unclosed_info.program.is_none());

    // Round 52 P3-2: Literal braces inside `arguments` and `environment` values
    // (such as `PATH => /opt/{stable}/bin:/usr/bin` or `--fmt={x}`) MUST parse
    // cleanly, while `}}` on one closing line MUST fail closed!
    let literal_braces = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tstate = running\n",
        "\tprogram = /usr/local/bin/cryohub\n",
        "\targuments = {\n",
        "\t\t/usr/local/bin/cryohub\n",
        "\t\tdaemon\n",
        "\t\t--fmt={x}\n",
        "\t}\n",
        "\tenvironment = {\n",
        "\t\tPATH => /opt/{stable}/bin:/usr/bin\n",
        "\t\tXDG_CONFIG_HOME => /Users/alice/.config\n",
        "\t}\n",
        "}\n",
    );
    let lb_info = parse_launchctl_print_info(literal_braces);
    assert_eq!(
        lb_info.arguments.as_deref(),
        Some(
            &[
                "/usr/local/bin/cryohub".to_string(),
                "daemon".to_string(),
                "--fmt={x}".to_string(),
            ][..]
        )
    );
    assert_eq!(
        lb_info
            .environment
            .as_ref()
            .and_then(|e| e.get("PATH"))
            .map(String::as_str),
        Some("/opt/{stable}/bin:/usr/bin")
    );
    let double_close = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tprogram = /usr/local/bin/cryohub\n",
        "\targuments = {\n",
        "\t\t/usr/local/bin/cryohub\n",
        "\t}}\n",
        "\t}\n",
        "}\n",
    );
    let dc_info = parse_launchctl_print_info(double_close);
    assert!(
        dc_info.path.is_none()
            && dc_info.program.is_none()
            && dc_info.arguments.is_none()
            && dc_info.environment.is_none(),
        "Round 52 P3-2 / Round 53 P3-4: single-indented `}}` even with valid trailing braces must fail closed: {dc_info:?}"
    );
    let literal_double_brace_arg = concat!(
        "gui/501/com.cryo.hub.abcd = {\n",
        "\tpath = /tmp/a.plist\n",
        "\tstate = running\n",
        "\tprogram = /usr/local/bin/cryohub\n",
        "\targuments = {\n",
        "\t\t/usr/local/bin/cryohub\n",
        "\t\t}}\n",
        "\t}\n",
        "\tenvironment = {\n",
        "\t\tPATH => /usr/bin:/bin\n",
        "\t}\n",
        "}\n",
    );
    let ldb_info = parse_launchctl_print_info(literal_double_brace_arg);
    assert_eq!(
        ldb_info.arguments.as_deref(),
        Some(&["/usr/local/bin/cryohub".to_string(), "}}".to_string()][..]),
        "Round 53 P3-4: properly double-tabbed literal `}}` argument must be preserved"
    );

    // Omitted XDG_CONFIG_HOME, omitted XDG_STATE_HOME alone, and omitted
    // XDG_DATA_HOME alone ALL fail closed (R50-P2-4, R51 coverage).
    let omitted_xdg = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\"><dict>
  <key>Label</key><string>com.cryo.hub.test</string>
  <key>ProgramArguments</key><array>
    <string>/usr/local/bin/cryohub</string><string>daemon</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>XDG_STATE_HOME</key><string></string>
    <key>XDG_DATA_HOME</key><string></string>
  </dict>
</dict></plist>";
    assert!(extract_launchd_plist_installed_daemon_config(omitted_xdg).is_err());

    let omitted_state = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\"><dict>
  <key>Label</key><string>com.cryo.hub.test</string>
  <key>ProgramArguments</key><array>
    <string>/usr/local/bin/cryohub</string><string>daemon</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>XDG_CONFIG_HOME</key><string>/Users/alice/.config</string>
    <key>XDG_DATA_HOME</key><string></string>
  </dict>
</dict></plist>";
    assert!(extract_launchd_plist_installed_daemon_config(omitted_state).is_err());

    let omitted_data = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\"><dict>
  <key>Label</key><string>com.cryo.hub.test</string>
  <key>ProgramArguments</key><array>
    <string>/usr/local/bin/cryohub</string><string>daemon</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>XDG_CONFIG_HOME</key><string>/Users/alice/.config</string>
    <key>XDG_STATE_HOME</key><string></string>
  </dict>
</dict></plist>";
    assert!(extract_launchd_plist_installed_daemon_config(omitted_data).is_err());

    // Relative XDG_DATA_HOME fails closed (R50-P2-7).
    let rel_data = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\"><dict>
  <key>Label</key><string>com.cryo.hub.test</string>
  <key>ProgramArguments</key><array>
    <string>/usr/local/bin/cryohub</string><string>daemon</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>XDG_CONFIG_HOME</key><string>/Users/alice/.config</string>
    <key>XDG_STATE_HOME</key><string></string>
    <key>XDG_DATA_HOME</key><string>rel-data</string>
  </dict>
</dict></plist>";
    assert!(extract_launchd_plist_installed_daemon_config(rel_data).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn round50_macos_preflight_and_restart_cached_job_checks() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_a = tmp.path().join("cfg-a");
    let cfg_b = tmp.path().join("cfg-b");
    let state_home = tmp.path().join("state");
    let empty_xdg = PathBuf::new();
    let service_dir = state_home.join("cryo/hub");
    let agents_dir = home.join("Library/LaunchAgents");
    let empty_bin = tmp.path().join("empty-bin");
    let stub_bin = tmp.path().join("stub-bin");
    for d in [
        &home,
        &cfg_a,
        &cfg_b,
        &state_home,
        &service_dir,
        &agents_dir,
        &empty_bin,
        &stub_bin,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    let label = service_label("hub", &service_dir);
    let plist_path = agents_dir.join(format!("{label}.plist"));

    // 1. R50-P2-2 / R50-P3-1: `preflight_install` MUST fail when `launchctl` is absent!
    {
        let _env = EnvVarGuard::set_paths(&[
            ("PATH", &empty_bin),
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &cfg_b),
            ("XDG_STATE_HOME", &state_home),
            ("XDG_DATA_HOME", &empty_xdg),
        ]);
        let err = super::preflight_install("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err:#}").contains("launchctl"),
            "R50-P2-2: macOS preflight_install must fail when launchctl is missing: {err:#}"
        );
    }

    // 2. R50-P2-5 & R51-P2-5/P2-6: `restart_with_config_check` rejects stale
    //    cached XDG_CONFIG_HOME, stale arguments, missing `program = ...`, and
    //    stale `PATH`, AND `service::install` (`cryohub start` recovery)
    //    unloads + reloads instead of kickstarting a stale cached job!
    let cmd_log = tmp.path().join("launchctl.log");
    let loaded_file = tmp.path().join("loaded");
    let cached_print_file = tmp.path().join("cached_print.txt");
    let kickstart_poison_file = tmp.path().join("kickstart_poison");
    let load_poison_file = tmp.path().join("load_poison");
    let getenv_xdg_file = tmp.path().join("getenv_xdg");
    let preload_unexpected_loaded_file = tmp.path().join("preload_unexpected_loaded");
    let extra_env_file = tmp.path().join("extra_env");
    let drift_target_file = tmp.path().join("drift_target");
    let drift_payload_file = tmp.path().join("drift_payload");
    let drift_fired_file = tmp.path().join("drift_fired");
    let drift_skip_file = tmp.path().join("drift_skip");
    let pid_mode_file = tmp.path().join("pid_mode");
    let retarget_link_file = tmp.path().join("retarget_link");
    let retarget_dest_file = tmp.path().join("retarget_dest");
    let retarget_fired_file = tmp.path().join("retarget_fired");
    let load_fail_once_file = tmp.path().join("load_fail_once");
    let disabled_file = tmp.path().join("disabled_override");
    std::fs::write(&loaded_file, "1").unwrap();
    std::fs::write(&kickstart_poison_file, "0").unwrap();
    std::fs::write(&load_poison_file, "0").unwrap();
    std::fs::write(&getenv_xdg_file, "").unwrap();
    std::fs::write(&preload_unexpected_loaded_file, "0").unwrap();
    std::fs::write(&extra_env_file, "").unwrap();
    std::fs::write(&pid_mode_file, "has_pid").unwrap();
    std::fs::write(&load_fail_once_file, "0").unwrap();
    std::fs::write(&disabled_file, "false").unwrap();
    let lc_stub = stub_bin.join("launchctl");
    std::fs::write(
        &lc_stub,
        format!(
            r#"#!/bin/sh
echo "launchctl $*" >> "{log}"
case "$1" in
  print-disabled)
    if [ "$(cat '{pmode}')" = "slow_post_load_disabled_active" ]; then
      printf 'post-load inspection started\n' >> '{log}'
      sleep 2.2
      printf 'post-load inspection completed\n' >> '{log}'
    fi
    dis_val="$(cat '{dis}' 2>/dev/null || echo false)"
    echo "\"{label}\" => $dis_val"
    exit 0
    ;;
  getenv)
    if [ "$2" = "XDG_CONFIG_HOME" ]; then
      cat "{gx}"
    elif [ "$2" = "HOME" ]; then
      printf '%s\n' "{home_dir}"
    fi
    exit 0
    ;;
  list)
    if [ "$(cat '{pul}')" = "1" ] && [ -f "{plist}" ]; then
      printf '0' > '{pul}'
      echo '"PID" = 4242;'
      exit 0
    fi
    if [ "$(cat '{loaded}')" = "1" ]; then
      pmode="$(cat '{pmode}')"
      if [ "$pmode" = "no_pid" ] || [ "$pmode" = "never_pid" ]; then
        echo '"Label" = "{label}";'
      else
        echo '"PID" = 4242;'
      fi
      exit 0
    fi
    echo "Could not find service" >&2
    exit 113
    ;;
  print)
    if [ "$(cat '{loaded}')" = "1" ]; then
      if [ "$(cat '{pmode}')" = "slow_post_print_active" ]; then
        printf 'post-restart inspection started\n' >> '{log}'
        sleep 2.2
        printf 'post-restart inspection completed\n' >> '{log}'
      fi
      if [ -f "{dtgt}" ] && [ -f "{dpay}" ]; then
        skip_cnt=0
        if [ -f "{dskip}" ]; then
          skip_cnt="$(cat '{dskip}')"
        fi
        if [ "$skip_cnt" -gt 0 ]; then
          printf '%s' "$((skip_cnt - 1))" > '{dskip}'
        else
          tgt="$(cat '{dtgt}')"
          cp "{dpay}" "$tgt"
          rm -f "{dtgt}"
          touch "{dfired}"
        fi
      fi
      if [ -f "{rlink}" ] && [ -f "{rdest}" ]; then
        lnk="$(cat '{rlink}')"
        dst="$(cat '{rdest}')"
        rm -f "$lnk"
        ln -s "$dst" "$lnk"
        rm -f "{rlink}"
        touch "{rfired}"
      fi
      cat "{pfile}"
      exit 0
    fi
    echo "Could not find service" >&2
    exit 113
    ;;
  unload)
    printf '0' > '{loaded}'
    exit 0
    ;;
  load)
    if [ "$(cat '{lfail}')" = "1" ]; then
      printf '0' > '{lfail}'
      echo "simulated launchctl load failure" >&2
      exit 1
    fi
    printf '1' > '{loaded}'
    pmode="$(cat '{pmode}')"
    if [ "$pmode" = "slow_post_load_disabled" ]; then
      printf 'slow_post_load_disabled_active' > '{pmode}'
    fi
    st_line="running"
    if [ "$pmode" = "no_pid" ] || [ "$pmode" = "never_pid" ] || [ "$pmode" = "not_running_print" ]; then
      st_line="not running"
    fi
    python3 -c 'import os,plistlib,sys
lbl,p,out,poison,extra_p,st_line=sys.argv[1],sys.argv[2],sys.argv[3],sys.argv[4],sys.argv[5],sys.argv[6]
lines=["gui/501/" + lbl + " = {{", "\tpath = " + p, "\tstate = " + st_line]
d=plistlib.load(open(p,"rb"))
a=d.get("ProgramArguments",[])
if a:
 lines.append(f"\tprogram = {{a[0]}}")
 lines.append("\targuments = {{")
 for x in a: lines.append(f"\t\t{{x}}")
 lines.append("\t}}")
e=d.get("EnvironmentVariables",{{}})
lines.append("\tenvironment = {{")
for k,v in e.items():
 if poison == "1" and k == "PATH":
  v = "/poisoned/on/restore/load"
 elif poison == "secret" and k == "CUSTOM_API_SECRET":
  v = "sk-cached-secret-888"
 lines.append(f"\t\t{{k}} => {{v}}")
if os.path.exists(extra_p):
 for raw in open(extra_p):
  s = raw.strip()
  if s:
   lines.append(f"\t\t{{s}}")
lines.append("\t}}")
lines.append("}}")
open(out,"w").write("\n".join(lines)+"\n")' '{label}' '{plist}' '{pfile}' "$(cat '{lpoison}')" '{xenv}' "$st_line"
    exit 0
    ;;
  kickstart)
    if [ "$(cat '{kpoison}')" = "1" ]; then
      python3 -c 'import sys
p=sys.argv[1]
s=open(p).read().replace("PATH => /usr/bin:/bin","PATH => /mutated/during/kickstart")
open(p,"w").write(s)' '{pfile}'
    fi
    pmode="$(cat '{pmode}')"
    if [ "$pmode" = "no_pid" ]; then
      printf 'has_pid' > '{pmode}'
      sed 's/state = not running/state = running/' '{pfile}' > '{pfile}.tmp' && mv -f '{pfile}.tmp' '{pfile}'
    elif [ "$pmode" = "not_running_after_kickstart" ]; then
      sed 's/state = running/state = not running/' '{pfile}' > '{pfile}.tmp' && mv -f '{pfile}.tmp' '{pfile}'
    elif [ "$pmode" = "slow_post_print" ]; then
      printf 'slow_post_print_active' > '{pmode}'
    fi
    exit 0
    ;;
esac
exit 0
"#,
            log = cmd_log.display(),
            label = label,
            loaded = loaded_file.display(),
            pfile = cached_print_file.display(),
            plist = plist_path.display(),
            kpoison = kickstart_poison_file.display(),
            lpoison = load_poison_file.display(),
            gx = getenv_xdg_file.display(),
            home_dir = home.display(),
            pul = preload_unexpected_loaded_file.display(),
            xenv = extra_env_file.display(),
            dtgt = drift_target_file.display(),
            dpay = drift_payload_file.display(),
            dfired = drift_fired_file.display(),
            dskip = drift_skip_file.display(),
            pmode = pid_mode_file.display(),
            dis = disabled_file.display(),
            rlink = retarget_link_file.display(),
            rdest = retarget_dest_file.display(),
            rfired = retarget_fired_file.display(),
            lfail = load_fail_once_file.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&lc_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let disk_plist_b = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>{label}</string>\n\
             <key>ProgramArguments</key><array>\n\
               <string>/usr/local/bin/cryohub</string>\n\
               <string>daemon</string>\n\
               <string>--public</string>\n\
             </array>\n\
             <key>EnvironmentVariables</key><dict>\n\
               <key>PATH</key><string>/usr/bin:/bin</string>\n\
               <key>XDG_CONFIG_HOME</key><string>{}</string>\n\
               <key>XDG_STATE_HOME</key><string>{}</string>\n\
               <key>XDG_DATA_HOME</key><string></string>\n\
             </dict>\n\
             </dict></plist>\n",
        cfg_b.display(),
        state_home.display(),
    );
    std::fs::write(&plist_path, &disk_plist_b).unwrap();

    let _env = EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &cfg_b),
            ("XDG_STATE_HOME", &state_home),
            ("XDG_DATA_HOME", &empty_xdg),
        ],
    );

    // (2a) Cached job still has cfg_a!
    std::fs::write(
        &cached_print_file,
        format!(
            "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \tprogram = /usr/local/bin/cryohub\n\
                 \targuments = {{\n\
                 \t\t/usr/local/bin/cryohub\n\
                 \t\tdaemon\n\
                 \t\t--public\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /usr/bin:/bin\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
            plist_path.display(),
            cfg_a.display(),
            state_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(&cmd_log, "").unwrap();
    let err_stale_env =
        super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
    assert!(
        format!("{err_stale_env:#}").contains("stale cached job")
            && format!("{err_stale_env:#}").contains("XDG_CONFIG_HOME"),
        "R50-P2-5: stale cached launchd XDG_CONFIG_HOME must be rejected: {err_stale_env:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap()
            .contains("kickstart"),
        "R50-P2-5: stale cached job must NOT be kickstarted"
    );

    // (2b) Stale cached arguments (cached `--host 0.0.0.0`, disk has `--public`).
    std::fs::write(
        &cached_print_file,
        format!(
            "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \tprogram = /usr/local/bin/cryohub\n\
                 \targuments = {{\n\
                 \t\t/usr/local/bin/cryohub\n\
                 \t\tdaemon\n\
                 \t\t--host\n\
                 \t\t0.0.0.0\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /usr/bin:/bin\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
            plist_path.display(),
            cfg_b.display(),
            state_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(&cmd_log, "").unwrap();
    let err_stale_args =
        super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
    assert!(
        format!("{err_stale_args:#}").contains("stale cached job")
            && format!("{err_stale_args:#}").contains("arguments"),
        "R50-P2-5: stale cached launchd arguments must be rejected: {err_stale_args:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap()
            .contains("kickstart"),
        "R50-P2-5: stale cached arguments must NOT be kickstarted"
    );

    // (2c) R51-P2-6: Missing `program = ...` MUST be rejected!
    std::fs::write(
        &cached_print_file,
        format!(
            "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \targuments = {{\n\
                 \t\t/usr/local/bin/cryohub\n\
                 \t\tdaemon\n\
                 \t\t--public\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /usr/bin:/bin\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
            plist_path.display(),
            cfg_b.display(),
            state_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(&cmd_log, "").unwrap();
    let err_missing_prog =
        super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
    assert!(
        format!("{err_missing_prog:#}").contains("program"),
        "R51-P2-6: missing program property must be rejected: {err_missing_prog:#}"
    );
    assert!(!std::fs::read_to_string(&cmd_log)
        .unwrap()
        .contains("kickstart"));

    // (2d) R51-P2-6: Stale cached `PATH` MUST be rejected!
    std::fs::write(
        &cached_print_file,
        format!(
            "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \tprogram = /usr/local/bin/cryohub\n\
                 \targuments = {{\n\
                 \t\t/usr/local/bin/cryohub\n\
                 \t\tdaemon\n\
                 \t\t--public\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /stale/bin\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
            plist_path.display(),
            cfg_b.display(),
            state_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(&cmd_log, "").unwrap();
    let err_stale_path =
        super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
    assert!(
        format!("{err_stale_path:#}").contains("PATH")
            && format!("{err_stale_path:#}").contains("stale cached job"),
        "R51-P2-6: stale cached PATH must be rejected: {err_stale_path:#}"
    );
    assert!(!std::fs::read_to_string(&cmd_log)
        .unwrap()
        .contains("kickstart"));

    // (2e) Matching cached job (including matching PATH & program) succeeds and runs kickstart!
    std::fs::write(
        &cached_print_file,
        format!(
            "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \tprogram = /usr/local/bin/cryohub\n\
                 \targuments = {{\n\
                 \t\t/usr/local/bin/cryohub\n\
                 \t\tdaemon\n\
                 \t\t--public\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /usr/bin:/bin\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
            plist_path.display(),
            cfg_b.display(),
            state_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(&cmd_log, "").unwrap();
    assert!(super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap());
    assert!(
        std::fs::read_to_string(&cmd_log)
            .unwrap()
            .contains("kickstart"),
        "matching cached launchd job must kickstart cleanly"
    );

    // (2f) R52-P2-4: If launchd's cached job definition (PATH) mutates DURING
    //      `kickstart` while the on-disk plist stays untouched, post-kickstart
    //      cached-job verification MUST catch the divergence and fail!
    std::fs::write(&kickstart_poison_file, "1").unwrap();
    let err_post_ks =
        super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
    std::fs::write(&kickstart_poison_file, "0").unwrap();
    assert!(
        format!("{err_post_ks:#}").contains("PATH")
            && format!("{err_post_ks:#}").contains("stale cached job"),
        "R52-P2-4: post-kickstart cached PATH divergence must fail restart: {err_post_ks:#}"
    );

    // 3. R51-P2-5: `service::install` (`cryohub start` recovery) when the
    //    on-disk plist ALREADY matches the generated bytes while launchd's
    //    cached job is stale MUST unload + reload (ZERO `kickstart`!) and
    //    verify the refreshed cached definition!
    let exe = std::env::current_exe().unwrap();
    let log_file = service_dir.join("cryohub.log");
    std::fs::write(&loaded_file, "0").unwrap();
    let _ = std::fs::remove_file(&plist_path);
    super::install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &log_file,
        true,
    )
    .unwrap();
    // Now plist on disk equals generated bytes, and job is loaded — poison
    // cached_print_file with a stale XDG_CONFIG_HOME & stale PATH!
    std::fs::write(
        &cached_print_file,
        format!(
            "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \tprogram = {}\n\
                 \targuments = {{\n\
                 \t\t{}\n\
                 \t\tdaemon\n\
                 \t\t--public\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /stale/old/path\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
            plist_path.display(),
            exe.display(),
            exe.display(),
            cfg_a.display(),
            state_home.display(),
        ),
    )
    .unwrap();
    std::fs::write(&cmd_log, "").unwrap();
    super::install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &log_file,
        true,
    )
    .unwrap();
    let recovery_calls = std::fs::read_to_string(&cmd_log).unwrap();
    assert!(
        recovery_calls.contains("launchctl unload ")
            && recovery_calls.contains("launchctl load ")
            && !recovery_calls.contains("kickstart"),
        "R51-P2-5: install recovery on stale cached job must unload + reload instead of kickstarting:\n{recovery_calls}"
    );
    let refreshed_print = std::fs::read_to_string(&cached_print_file).unwrap();
    assert!(
        refreshed_print.contains(&cfg_b.display().to_string())
            && !refreshed_print.contains("/stale/old/path"),
        "R51-P2-5: reloaded cached job must reflect fresh plist environment:\n{refreshed_print}"
    );

    // 4. R53-P2-6: Standalone pre-load failure AFTER plist write (activation
    //    never attempted) with clean restoration MUST classify as
    //    `ServiceInstallCleanError` for BOTH absent and existing stopped plists!
    {
        // (4a) Previously absent plist:
        std::fs::write(&loaded_file, "0").unwrap();
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&preload_unexpected_loaded_file, "1").unwrap();
        let err_pre_absent = super::install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
        )
        .unwrap_err();
        std::fs::write(&preload_unexpected_loaded_file, "0").unwrap();
        assert!(
            super::is_clean_install_error(&err_pre_absent),
            "R53-P2-6 (absent): verified pre-load recovery must classify as ServiceInstallCleanError: {err_pre_absent:#}"
        );
        assert!(
            !plist_path.exists(),
            "R53-P2-6 (absent): newly written plist must be removed on pre-load rollback"
        );

        // (4b) Previously existing unloaded plist:
        let prev_stopped_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>Label</key><string>{label}</string>\
             <key>ProgramArguments</key><array><string>/old/cryohub</string><string>daemon</string></array>\
             </dict></plist>\n"
        );
        std::fs::write(&plist_path, &prev_stopped_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        let prev_cnt = tmp.path().join("preload-exist-cnt");
        std::fs::write(&prev_cnt, "0").unwrap();
        let list_wrap = stub_bin.join("launchctl");
        let orig_lc = std::fs::read_to_string(&list_wrap).unwrap();
        let patched_lc = orig_lc.replace(
            "  list)\n",
            &format!(
                "  list)\n    if [ -f '{cnt}' ]; then\n      c=$(cat '{cnt}')\n      c=$((c + 1))\n      echo \"$c\" > '{cnt}'\n      if [ \"$c\" -eq 3 ]; then\n        echo '\"PID\" = 4242;'\n        exit 0\n      fi\n    fi\n",
                cnt = prev_cnt.display(),
            ),
        );
        std::fs::write(&list_wrap, &patched_lc).unwrap();
        let err_pre_exist = super::install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&prev_cnt);
        std::fs::write(&list_wrap, &orig_lc).unwrap();
        assert!(
            super::is_clean_install_error(&err_pre_exist),
            "R53-P2-6 (existing stopped): verified pre-load recovery must classify as ServiceInstallCleanError: {err_pre_exist:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&plist_path).unwrap(),
            prev_stopped_plist,
            "R53-P2-6 (existing stopped): original stopped plist must be restored intact"
        );
    }

    // 5. R53-P2-7: Snapshot restoration (`restore_snapshot_with_receipt` AND
    //    `restore_snapshot_for_standalone_start`) MUST reject a cached PATH
    //    mismatch after `launchctl load`!
    {
        std::fs::write(&loaded_file, "0").unwrap();
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&load_poison_file, "0").unwrap();
        let receipt_5 = super::install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
            None,
            None,
        )
        .unwrap();
        let snap_5 = super::snapshot("hub", &service_dir).unwrap().unwrap();
        let cfg_b_file = cfg_b.join("cryo/cryohub.toml");
        std::fs::create_dir_all(cfg_b_file.parent().unwrap()).unwrap();
        let cfg_b_bytes = b"host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
        std::fs::write(&cfg_b_file, cfg_b_bytes).unwrap();
        let cfg_expect = super::OpenRestoreConfigExpectation {
            path: &cfg_b_file,
            expected_bytes: Some(cfg_b_bytes),
        };
        std::fs::write(&load_poison_file, "1").unwrap();
        let err_r5_standalone = super::restore_snapshot_for_standalone_start(
            "hub",
            &service_dir,
            Some(&snap_5),
            Some(&receipt_5),
            Some(&cfg_expect),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err_r5_standalone:#}").contains("PATH")
                && format!("{err_r5_standalone:#}").contains("stale cached job"),
            "R53-P2-7 (standalone restore): mismatched cached PATH must fail closed: {err_r5_standalone:#}"
        );

        std::fs::write(&load_poison_file, "0").unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        let _ = std::fs::remove_file(&plist_path);
        let receipt_5b = super::install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
            None,
            None,
        )
        .unwrap();
        let snap_5b = super::snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&load_poison_file, "1").unwrap();
        let err_r5_tx = super::restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5b),
            Some(&receipt_5b),
            true,
            None,
        )
        .unwrap_err();
        std::fs::write(&load_poison_file, "0").unwrap();
        assert!(
            format!("{err_r5_tx:#}").contains("PATH")
                && format!("{err_r5_tx:#}").contains("stale cached job"),
            "R53-P2-7 (tx restore): mismatched cached PATH must fail closed: {err_r5_tx:#}"
        );
    }

    // 6. R53-P2-8: Legacy `main`-format macOS plist (declaring ONLY `PATH`, no
    //    `XDG_CONFIG_HOME`) during `restore_snapshot_for_standalone_start`:
    //    - Matching `launchctl getenv XDG_CONFIG_HOME` (`cfg_b`) succeeds!
    //    - Mismatched `launchctl getenv XDG_CONFIG_HOME` (`cfg_a`) fails closed!
    {
        let legacy_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>Label</key><string>{label}</string>\
             <key>ProgramArguments</key><array><string>{}</string><string>daemon</string><string>--public</string></array>\
             <key>EnvironmentVariables</key><dict><key>PATH</key><string>/usr/bin:/bin</string></dict>\
             </dict></plist>\n",
            exe.display()
        );
        let cfg_b_file = cfg_b.join("cryo/cryohub.toml");
        let cfg_b_bytes = b"host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
        std::fs::write(&cfg_b_file, cfg_b_bytes).unwrap();
        let cfg_expect = super::OpenRestoreConfigExpectation {
            path: &cfg_b_file,
            expected_bytes: Some(cfg_b_bytes),
        };
        std::fs::write(&plist_path, &legacy_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&load_poison_file, "0").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();
        let snap_leg = super::snapshot("hub", &service_dir).unwrap().unwrap();

        std::fs::write(&getenv_xdg_file, format!("{}\n", cfg_b.display())).unwrap();
        let res_match = super::restore_snapshot_for_standalone_start(
            "hub",
            &service_dir,
            Some(&snap_leg),
            None,
            Some(&cfg_expect),
            true,
        )
        .unwrap();
        assert_eq!(res_match, super::ServiceRestoreOutcome::RestoredActive);

        std::fs::write(&getenv_xdg_file, format!("{}\n", cfg_a.display())).unwrap();
        let snap_leg2 = super::snapshot("hub", &service_dir).unwrap().unwrap();
        let err_mismatch = super::restore_snapshot_for_standalone_start(
            "hub",
            &service_dir,
            Some(&snap_leg2),
            None,
            Some(&cfg_expect),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err_mismatch:#}").contains("inherited configuration root"),
            "R53-P2-8 (macOS): mismatched launchd inherited config root must fail closed: {err_mismatch:#}"
        );

        // 6b. R54-P2-2: Matching `launchctl getenv XDG_CONFIG_HOME` (`cfg_b`)
        //     on a legacy plist WITHOUT `XDG_CONFIG_HOME`, while launchd's
        //     cached job injects a conflicting job-specific `XDG_CONFIG_HOME`
        //     (`cfg_a`) -> MUST fail closed!
        std::fs::write(&plist_path, &legacy_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&extra_env_file, "").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();
        let snap_leg3 = super::snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&getenv_xdg_file, format!("{}\n", cfg_b.display())).unwrap();
        std::fs::write(
            &extra_env_file,
            format!("XDG_CONFIG_HOME => {}\n", cfg_a.display()),
        )
        .unwrap();
        let err_extra_xdg = super::restore_snapshot_for_standalone_start(
            "hub",
            &service_dir,
            Some(&snap_leg3),
            None,
            Some(&cfg_expect),
            true,
        )
        .unwrap_err();
        std::fs::write(&extra_env_file, "").unwrap();
        assert!(
            format!("{err_extra_xdg:#}").contains("unexpectedly overrides XDG_CONFIG_HOME"),
            "R54-P2-2: unexpected job-specific cached XDG_CONFIG_HOME on legacy plist must be rejected: {err_extra_xdg:#}"
        );
    }

    // 7. R54-P2-3 (macOS): Configuration drift injected inside the last
    //    `launchctl print` MUST block `restart_with_config_check` (ZERO
    //    `kickstart` calls!) AND block final restoration acceptance!
    {
        let cfg_b_file = cfg_b.join("cryo/cryohub.toml");
        let valid_cfg = b"host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
        let drifted_cfg = b"host = \"127.0.0.1\"\nport = 9999\npublic = true\n";
        std::fs::write(&cfg_b_file, valid_cfg).unwrap();
        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&load_poison_file, "0").unwrap();
        std::fs::write(&extra_env_file, "").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();

        // (7a) `restart_with_config_check`: drift during `launchctl print`!
        let _ = std::fs::remove_file(&drift_fired_file);
        std::fs::write(&drift_payload_file, drifted_cfg).unwrap();
        std::fs::write(&drift_target_file, cfg_b_file.display().to_string()).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let err_restart_drift =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        let _ = std::fs::remove_file(&drift_target_file);
        assert!(
            drift_fired_file.exists(),
            "R54-P2-3 (macOS restart): print drift hook must have fired"
        );
        assert!(
            format!("{err_restart_drift:#}").contains("changed during restart verification"),
            "R54-P2-3 (macOS restart): config drift during launchctl print must be rejected: {err_restart_drift:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap()
                .contains("kickstart"),
            "R54-P2-3 (macOS restart): config drift during launchctl print must invoke ZERO kickstart calls"
        );

        // (7b) `restore_snapshot_for_standalone_start`: drift during final `launchctl print`!
        std::fs::write(&cfg_b_file, valid_cfg).unwrap();
        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        let snap_drift = super::snapshot("hub", &service_dir).unwrap().unwrap();
        let cfg_expect = super::OpenRestoreConfigExpectation {
            path: &cfg_b_file,
            expected_bytes: Some(valid_cfg),
        };
        let _ = std::fs::remove_file(&drift_fired_file);
        std::fs::write(&drift_payload_file, drifted_cfg).unwrap();
        std::fs::write(&drift_target_file, cfg_b_file.display().to_string()).unwrap();
        let err_restore_drift = super::restore_snapshot_for_standalone_start(
            "hub",
            &service_dir,
            Some(&snap_drift),
            None,
            Some(&cfg_expect),
            true,
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&drift_target_file);
        assert!(
            drift_fired_file.exists(),
            "R54-P2-3 (macOS restore): print drift hook must have fired"
        );
        assert!(
            format!("{err_restore_drift:#}").contains("changed on disk"),
            "R54-P2-3 (macOS restore): config drift during launchctl print must fail closed: {err_restore_drift:#}"
        );
    }

    // 8. R54-P2-8 (macOS): Absent local plist with an active launchd job MUST
    //    cause `service::uninstall` to fail closed instead of returning `Ok(false)`!
    {
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&loaded_file, "1").unwrap();
        let err_orphan = super::uninstall("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_orphan:#}").contains("launchd still tracks"),
            "R54-P2-8 (macOS): absent local plist with active launchd job must refuse cleanup: {err_orphan:#}"
        );
        std::fs::write(&loaded_file, "0").unwrap();
        assert!(
            !super::uninstall("hub", &service_dir).unwrap(),
            "R54-P2-8 (macOS): absent local plist with untracked launchd job returns Ok(false)"
        );
    }

    // 9. R54-P2-9 (macOS): Custom plist containing synthetic secret environment
    //    variable values MUST NOT expose either the expected or cached secret
    //    value anywhere in restart or rollback error chains!
    {
        let expected_secret = "sk-expected-secret-999";
        let cached_secret = "sk-cached-secret-888";
        let secret_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>Label</key><string>{label}</string>\
             <key>ProgramArguments</key><array><string>{}</string><string>daemon</string><string>--public</string></array>\
             <key>EnvironmentVariables</key><dict>\
               <key>PATH</key><string>/usr/bin:/bin</string>\
               <key>XDG_CONFIG_HOME</key><string>{}</string>\
               <key>XDG_STATE_HOME</key><string>{}</string>\
               <key>XDG_DATA_HOME</key><string></string>\
               <key>CUSTOM_API_SECRET</key><string>{expected_secret}</string>\
             </dict></dict></plist>\n",
            exe.display(),
            cfg_b.display(),
            state_home.display(),
        );
        let cfg_b_file = cfg_b.join("cryo/cryohub.toml");
        let valid_cfg = b"host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
        std::fs::write(&cfg_b_file, valid_cfg).unwrap();
        std::fs::write(&plist_path, &secret_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&load_poison_file, "secret").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();

        let err_restart_sec =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        let msg_restart_sec = format!("{err_restart_sec:#}");
        assert!(
            msg_restart_sec.contains("CUSTOM_API_SECRET")
                && !msg_restart_sec.contains(expected_secret)
                && !msg_restart_sec.contains(cached_secret),
            "R54-P2-9 (restart): must name env key without leaking secret values:\n{msg_restart_sec}"
        );

        let snap_sec = super::snapshot("hub", &service_dir).unwrap().unwrap();
        let cfg_expect = super::OpenRestoreConfigExpectation {
            path: &cfg_b_file,
            expected_bytes: Some(valid_cfg),
        };
        let err_restore_sec = super::restore_snapshot_for_standalone_start(
            "hub",
            &service_dir,
            Some(&snap_sec),
            None,
            Some(&cfg_expect),
            true,
        )
        .unwrap_err();
        std::fs::write(&load_poison_file, "0").unwrap();
        let msg_restore_sec = format!("{err_restore_sec:#}");
        assert!(
            msg_restore_sec.contains("CUSTOM_API_SECRET")
                && !msg_restore_sec.contains(expected_secret)
                && !msg_restore_sec.contains(cached_secret),
            "R54-P2-9 (restore): must name env key without leaking secret values:\n{msg_restore_sec}"
        );

        // 9b. R55-P3-4: Specialized XDG_CONFIG_HOME, XDG_STATE_HOME,
        //     XDG_DATA_HOME, and HOME mismatch diagnostics must ALSO redact
        //     cached/expected values (variable name only!).
        for (var_name, leaked_needle, extra_block) in [
            (
                "XDG_CONFIG_HOME",
                "synth-xdg-cfg-secret-1",
                format!(
                    "\t\tPATH => /usr/bin:/bin\n\
                     \t\tXDG_CONFIG_HOME => /tmp/synth-xdg-cfg-secret-1\n\
                     \t\tXDG_STATE_HOME => {}\n\
                     \t\tXDG_DATA_HOME => \n",
                    state_home.display()
                ),
            ),
            (
                "XDG_STATE_HOME",
                "synth-xdg-state-secret-2",
                format!(
                    "\t\tPATH => /usr/bin:/bin\n\
                     \t\tXDG_CONFIG_HOME => {}\n\
                     \t\tXDG_STATE_HOME => /tmp/synth-xdg-state-secret-2\n\
                     \t\tXDG_DATA_HOME => \n",
                    cfg_b.display()
                ),
            ),
            (
                "XDG_DATA_HOME",
                "synth-xdg-data-secret-3",
                format!(
                    "\t\tPATH => /usr/bin:/bin\n\
                     \t\tXDG_CONFIG_HOME => {}\n\
                     \t\tXDG_STATE_HOME => {}\n\
                     \t\tXDG_DATA_HOME => /tmp/synth-xdg-data-secret-3\n",
                    cfg_b.display(),
                    state_home.display()
                ),
            ),
            (
                "HOME",
                "synth-home-secret-4",
                format!(
                    "\t\tPATH => /usr/bin:/bin\n\
                     \t\tXDG_CONFIG_HOME => {}\n\
                     \t\tXDG_STATE_HOME => {}\n\
                     \t\tXDG_DATA_HOME => \n\
                     \t\tHOME => /tmp/synth-home-secret-4\n",
                    cfg_b.display(),
                    state_home.display()
                ),
            ),
        ] {
            std::fs::write(&plist_path, &disk_plist_b).unwrap();
            std::fs::write(&loaded_file, "1").unwrap();
            std::fs::write(
                &cached_print_file,
                format!(
                    "gui/501/{label} = {{\n\
                     \tpath = {}\n\
                     \tstate = running\n\
                     \tprogram = /usr/local/bin/cryohub\n\
                     \targuments = {{\n\
                     \t\t/usr/local/bin/cryohub\n\
                     \t\tdaemon\n\
                     \t\t--public\n\
                     \t}}\n\
                     \tenvironment = {{\n\
                     {extra_block}\
                     \t}}\n\
                     }}\n",
                    plist_path.display(),
                ),
            )
            .unwrap();
            let err_var =
                super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
            let msg_var = format!("{err_var:#}");
            assert!(
                msg_var.contains(var_name) && !msg_var.contains(leaked_needle),
                "R55-P3-4 ({var_name}): must report variable name without interpolating value:\n{msg_var}"
            );
        }
    }

    // 10. R55-P2-2: Stale `launchctl list` PID (4242) with `launchctl print`
    //     reporting `state = not running` during snapshot capture & standalone
    //     install MUST record `was_active = false`, and rollback MUST NOT
    //     kickstart the previously stopped job!
    {
        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "not_running_print").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();
        let snap_stopped = super::snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(
            snap_stopped.was_loaded && !snap_stopped.was_active,
            "R55-P2-2: stale list PID with state = not running in print must capture was_active=false"
        );
        // Standalone install with forced `launchctl load` failure must roll back
        // without calling `kickstart`!
        std::fs::write(&cmd_log, "").unwrap();
        std::fs::write(&load_fail_once_file, "1").unwrap();
        let _ = super::install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public", "--port", "9999"],
            &log_file,
            true,
        )
        .unwrap_err();
        let calls_r55_p22 = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            !calls_r55_p22.contains("kickstart"),
            "R55-P2-2: rollback of previously stopped job MUST NOT kickstart it:\n{calls_r55_p22}"
        );
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
    }

    // 11. R55-P2-3: `restart_with_config_check` must confirm a running process!
    //     (a) Unloaded plist without RunAtLoad (`no_pid` on load -> non-killing
    //         kickstart starts it -> succeeds!).
    //     (b) Unloaded plist that never starts (`never_pid` -> fails!).
    //     (c) Loaded plist whose post-kickstart `launchctl print` reports
    //         `state = not running` -> fails!
    {
        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        // (11a) Unloaded -> load leaves no PID -> non-killing kickstart starts it -> Ok(true)!
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "no_pid").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let restarted_11a =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap();
        assert!(restarted_11a);
        let calls_11a = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            calls_11a.contains("launchctl load -w")
                && calls_11a.contains("launchctl kickstart gui/")
                && !calls_11a.contains("kickstart -k"),
            "R55-P2-3 (11a): unloaded plist without RunAtLoad must issue non-killing kickstart:\n{calls_11a}"
        );

        // (11b) Unloaded -> never gets a PID -> Err!
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "never_pid").unwrap();
        let err_11b =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        assert!(
            format!("{err_11b:#}").contains("no running process was confirmed"),
            "R55-P2-3 (11b): unloaded plist failing to start must error: {err_11b:#}"
        );

        // (11c) Loaded -> kickstart leaves `state = not running` -> Err!
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();
        std::fs::write(&pid_mode_file, "not_running_after_kickstart").unwrap();
        let err_11c =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        assert!(
            format!("{err_11c:#}").contains("no running process was confirmed"),
            "R55-P2-3 (11c): post-kickstart state = not running must error: {err_11c:#}"
        );
    }

    // 12. R55-P2-4 (macOS): Retargeting `$XDG_CONFIG_HOME/cryo` symlink from
    //     dir A -> dir B (with BYTE-IDENTICAL `cryohub.toml`!) during blocking
    //     `launchctl print` MUST block `restart_with_config_check` (ZERO
    //     `kickstart` calls)!
    {
        let dir_a = tmp.path().join("r55-cfg-dir-a");
        let dir_b = tmp.path().join("r55-cfg-dir-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let same_toml = b"host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
        std::fs::write(dir_a.join("cryohub.toml"), same_toml).unwrap();
        std::fs::write(dir_b.join("cryohub.toml"), same_toml).unwrap();
        let cryo_link = cfg_b.join("cryo");
        let _ = std::fs::remove_dir_all(&cryo_link);
        let _ = std::fs::remove_file(&cryo_link);
        std::os::unix::fs::symlink(&dir_a, &cryo_link).unwrap();

        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();

        let _ = std::fs::remove_file(&retarget_fired_file);
        std::fs::write(&retarget_dest_file, dir_b.display().to_string()).unwrap();
        std::fs::write(&retarget_link_file, cryo_link.display().to_string()).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let err_retarget =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        let _ = std::fs::remove_file(&retarget_link_file);
        assert!(
            retarget_fired_file.exists(),
            "R55-P2-4 (macOS): symlink retarget hook inside launchctl print must have fired"
        );
        assert!(
            format!("{err_retarget:#}").contains("changed identity during restart verification"),
            "R55-P2-4 (macOS): retargeted config dir symlink must be rejected: {err_retarget:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap()
                .contains("kickstart"),
            "R55-P2-4 (macOS): retargeted config dir symlink must invoke ZERO kickstart calls"
        );
    }

    // 13. R56-P3-1 (macOS): Post-restart convergence MUST pass the remaining
    //     deadline budget into `launchctl` inspections and reject a valid PID
    //     arriving after the 1000ms test convergence deadline!
    {
        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();

        std::fs::write(&pid_mode_file, "slow_post_print").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let err_slow =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let calls = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            calls.contains("post-restart inspection started")
                && !calls.contains("post-restart inspection completed"),
            "deadline must interrupt the actual slow launchctl inspection: {calls}"
        );
        let msg = format!("{err_slow:#}");
        assert!(
            msg.contains("timed out") || msg.contains("exceeded"),
            "R56-P3-1 (macOS): expected convergence timeout error, got: {msg}"
        );
    }

    // 14. R57-P2-10 (macOS): Rollback of a previously loaded-but-inactive
    //     auto-starting plist (`RunAtLoad=true`, e.g. completed chamber plist
    //     with `KeepAlive.SuccessfulExit=false`) MUST NOT call `launchctl load`
    //     (which would reactivate it!); it must restore the plist on disk,
    //     leave the job unloaded, and explicitly return
    //     `ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity`!
    {
        let auto_start_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>{label}</string>\n\
             <key>ProgramArguments</key><array>\n\
               <string>/usr/local/bin/cryohub</string>\n\
               <string>daemon</string>\n\
               <string>--public</string>\n\
             </array>\n\
             <key>EnvironmentVariables</key><dict>\n\
               <key>PATH</key><string>/usr/bin:/bin</string>\n\
               <key>XDG_CONFIG_HOME</key><string>{}</string>\n\
               <key>XDG_STATE_HOME</key><string>{}</string>\n\
               <key>XDG_DATA_HOME</key><string></string>\n\
             </dict>\n\
             <key>RunAtLoad</key><true/>\n\
             <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
             </dict></plist>\n",
            cfg_b.display(),
            state_home.display(),
        );
        std::fs::write(&plist_path, &auto_start_plist).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "not_running_print").unwrap();
        let _ = std::process::Command::new(&lc_stub)
            .args(["load", &plist_path.to_string_lossy()])
            .status()
            .unwrap();
        let snap_auto_stopped = super::snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(
            snap_auto_stopped.was_loaded && !snap_auto_stopped.was_active,
            "R57-P2-10: completed RunAtLoad plist must snapshot as loaded + inactive"
        );
        // Simulate installation having unloaded the prior job before failing.
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let outcome = super::restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_auto_stopped),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            outcome,
            super::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity,
            "R57-P2-10: rollback of loaded-but-stopped RunAtLoad plist must report degraded unloaded outcome"
        );
        let calls_r57_p210 = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            !calls_r57_p210.contains("launchctl load")
                && !calls_r57_p210.contains("launchctl kickstart"),
            "R57-P2-10: rollback MUST NOT reload or kickstart a stopped RunAtLoad plist:\n{calls_r57_p210}"
        );
        assert_eq!(
            std::fs::read_to_string(&plist_path).unwrap(),
            auto_start_plist,
            "R57-P2-10: original plist bytes must be restored intact on disk"
        );
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
    }

    // 15. R57-P2-11 (macOS): On the unchanged-plist `LaunchctlInstallAction::Kickstart`
    //     path, a concurrent local plist modification arriving DURING `launchctl print`
    //     MUST be caught cleanly with ZERO `launchctl kickstart` calls!
    {
        // First perform a clean install so `plist_path` matches the exact generated plist bytes.
        std::fs::write(&loaded_file, "0").unwrap();
        let _ = std::fs::remove_file(&plist_path);
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        super::install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
        )
        .unwrap();
        let snap_p211 = super::snapshot("hub", &service_dir).unwrap();
        assert!(
            snap_p211.is_some(),
            "R57-P2-11: clean install must produce a restorable snapshot"
        );
        let installed_bytes = std::fs::read(&plist_path).unwrap();
        let tampered_payload = tmp.path().join("r57-p2-11-tampered.plist");
        let mut tampered_bytes = installed_bytes.clone();
        tampered_bytes.extend_from_slice(b"\n");
        std::fs::write(&tampered_payload, &tampered_bytes).unwrap();
        let _ = std::fs::remove_file(&drift_fired_file);
        std::fs::write(&drift_skip_file, "1").unwrap();
        std::fs::write(&drift_payload_file, &tampered_bytes).unwrap();
        std::fs::write(&drift_target_file, plist_path.display().to_string()).unwrap();
        std::fs::write(&cmd_log, "").unwrap();

        let err_r57_p211 = super::install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
            snap_p211.as_ref(),
            None,
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&drift_target_file);
        let _ = std::fs::remove_file(&drift_skip_file);
        assert!(
            drift_fired_file.exists(),
            "R57-P2-11: plist-tamper hook inside Kickstart launchctl print must have fired"
        );
        assert!(
            super::is_clean_install_error(&err_r57_p211),
            "R57-P2-11: local plist change during unchanged-plist inspection must fail cleanly before kickstart: {err_r57_p211:#}"
        );
        let calls_r57_p211 = std::fs::read_to_string(&cmd_log).unwrap();
        assert_eq!(
            calls_r57_p211.matches("launchctl print ").count(),
            2,
            "R57-P2-11: tamper must fire specifically on the 2nd launchctl print (inside Kickstart):\n{calls_r57_p211}"
        );
        assert!(
            !calls_r57_p211.contains("launchctl kickstart")
                && !calls_r57_p211.contains("launchctl unload"),
            "R57-P2-11: tampered local plist during inspection must invoke ZERO kickstart/unload calls:\n{calls_r57_p211}"
        );
    }

    // 16. R57-P3-4 (macOS): On the unloaded restart path, a slow post-load
    //     `launchctl print-disabled` inspection MUST honor the single shared
    //     post-load convergence deadline (1000ms in tests) instead of running
    //     with an independent 30s timeout!
    {
        std::fs::write(&plist_path, &disk_plist_b).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&pid_mode_file, "slow_post_load_disabled").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let err_unloaded_slow =
            super::restart_with_config_check("hub", &service_dir, |_| Ok(())).unwrap_err();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let calls = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            calls.contains("post-load inspection started")
                && !calls.contains("post-load inspection completed"),
            "deadline must interrupt the actual slow launchctl inspection: {calls}"
        );
        assert!(
            format!("{err_unloaded_slow:#}").contains("timed out"),
            "R57-P3-4 (macOS): expected post-load convergence timeout error, got: {err_unloaded_slow:#}"
        );
    }

    // 17. R58-P2-6 & R58-P2-7 (macOS):
    //     (a) A previously loaded-but-stopped plist with conditional
    //         `KeepAlive = { SuccessfulExit = false }` and NO `RunAtLoad` MUST
    //         be treated conservatively as auto-starting on load and left
    //         unloaded (`RestoredUnloadedToPreserveInactivity`).
    //     (b) On standalone `service::install` unloading that previously
    //         inactive auto-starting service and failing BEFORE `launchctl load`
    //         (activation never attempted), rollback MUST restore the original
    //         plist intact, leave it unloaded, preserve the explicit
    //         `degraded rollback` warning, AND classify as
    //         `ServiceInstallCleanError` so `start_chamber` can safely restore
    //         previous `timer.json`!
    {
        let cond_keepalive_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>{label}</string>\n\
             <key>ProgramArguments</key><array>\n\
               <string>/usr/local/bin/cryohub</string>\n\
               <string>daemon</string>\n\
               <string>--public</string>\n\
             </array>\n\
             <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
             <key>EnvironmentVariables</key><dict>\n\
               <key>PATH</key><string>/usr/bin:/bin</string>\n\
               <key>XDG_CONFIG_HOME</key><string>{}</string>\n\
               <key>XDG_STATE_HOME</key><string>{}</string>\n\
               <key>XDG_DATA_HOME</key><string></string>\n\
             </dict>\n\
             </dict></plist>\n",
            cfg_b.display(),
            state_home.display(),
        );
        std::fs::write(&plist_path, &cond_keepalive_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&pid_mode_file, "no_pid").unwrap();
        std::fs::write(
            &cached_print_file,
            format!(
                "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = not running\n\
                 \tprogram = /usr/local/bin/cryohub\n\
                 \targuments = {{\n\
                 \t\t/usr/local/bin/cryohub\n\
                 \t\tdaemon\n\
                 \t\t--public\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 \t\tPATH => /usr/bin:/bin\n\
                 \t\tXDG_CONFIG_HOME => {}\n\
                 \t\tXDG_STATE_HOME => {}\n\
                 \t\tXDG_DATA_HOME => \n\
                 \t}}\n\
                 }}\n",
                plist_path.display(),
                cfg_b.display(),
                state_home.display(),
            ),
        )
        .unwrap();
        let snap_cond = super::snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_cond.was_loaded && !snap_cond.was_active);
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let outcome_cond = super::restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_cond),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            outcome_cond,
            super::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity,
            "R58-P2-6: conditional KeepAlive={{SuccessfulExit=false}} without RunAtLoad must be treated as auto-starting on load"
        );
        let calls_cond = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            !calls_cond.contains("launchctl load") && !calls_cond.contains("launchctl kickstart"),
            "R58-P2-6: rollback MUST NOT reload/kickstart conditional KeepAlive plist:\n{calls_cond}"
        );

        // (17b) R58-P2-7: Standalone `super::install` unloads the previously
        //       inactive auto-starting plist, writes the replacement, and then
        //       fails at `pre_load` (via `preload_unexpected_loaded_file = 1`
        //       causing `launchctl list` to report unexpected loaded right
        //       before `launchctl load`!). Rollback restores the original plist
        //       intact, leaves it unloaded, preserves the degradation warning,
        //       AND classifies as `ServiceInstallCleanError`!
        std::fs::write(&plist_path, &cond_keepalive_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&pid_mode_file, "no_pid").unwrap();
        // Arm a targeted 4th-call `launchctl list` anomaly (after initial check,
        // unload check, and pre-write check) so `pre_load` fails right before
        // `launchctl load`!
        let pre_load_cnt = tmp.path().join("r58-p2-7-list-cnt");
        std::fs::write(&pre_load_cnt, "0").unwrap();
        let orig_lc_r58 = std::fs::read_to_string(&lc_stub).unwrap();
        let patched_lc_r58 = orig_lc_r58.replace(
            "  list)\n",
            &format!(
                "  list)\n    if [ -f '{cnt}' ]; then\n      c=$(cat '{cnt}')\n      c=$((c + 1))\n      echo \"$c\" > '{cnt}'\n      if [ \"$c\" -eq 5 ]; then\n        printf '1' > '{loaded}'\n        echo '\"Label\" = \"{label}\";'\n        exit 0\n      fi\n    fi\n",
                cnt = pre_load_cnt.display(),
                loaded = loaded_file.display(),
                label = label,
            ),
        );
        std::fs::write(&lc_stub, &patched_lc_r58).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let err_r58_p27 = super::install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&pre_load_cnt);
        std::fs::write(&lc_stub, &orig_lc_r58).unwrap();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let msg_p27 = format!("{err_r58_p27:#}");
        assert!(
            msg_p27.contains("degraded rollback"),
            "R58-P2-7: degraded rollback warning must be preserved in error: {msg_p27}"
        );
        assert!(
            super::is_clean_install_error(&err_r58_p27),
            "R58-P2-7: verified pre-load degraded inactivity rollback must classify as ServiceInstallCleanError so start_chamber restores timer.json: {msg_p27}"
        );
        assert_eq!(
            std::fs::read_to_string(&plist_path).unwrap(),
            cond_keepalive_plist,
            "R58-P2-7: original conditional KeepAlive plist must be restored intact on disk"
        );
        let calls_p27 = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            !calls_p27.contains("launchctl load "),
            "R58-P2-7: activation (`launchctl load`) must NEVER have been attempted:\n{calls_p27}"
        );
    }

    // 18. Round 61 P2-6 & P2-7:
    //     (18a) R61-P2-6: `install_with_preflight` in `WritePlistAndLoad { unload_first: true }`
    //           MUST re-run caller preflight right before `launchctl unload`, returning
    //           `ServiceInstallCleanError` with ZERO `launchctl unload` and ZERO plist write!
    //     (18b) R61-P2-6: `install_with_preflight` in `Kickstart` with a Disabled override
    //           MUST re-run caller preflight right before `launchctl enable`, returning
    //           `ServiceInstallCleanError` with ZERO `launchctl enable` and ZERO `kickstart`!
    //     (18c) R61-P2-7: `install_transactional(..., keep_alive = true)` MUST require
    //           bounded convergence to a running PID; a loaded job reporting no PID /
    //           `state = not running` MUST fail instead of reporting success!
    {
        // 18a: WritePlistAndLoad { unload_first: true } — preflight fails on 2nd call
        // (after initial preflight and initial `verify_launchd_owned_and_local_id`,
        // right before `launchctl unload`).
        let old_plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>{label}</string>\n\
  <key>ProgramArguments</key><array><string>{}</string><string>daemon</string></array>\n\
  <key>WorkingDirectory</key><string>{}</string>\n\
  <key>RunAtLoad</key><true/>\n\
  <key>KeepAlive</key><false/>\n\
</dict></plist>\n",
            exe.display(),
            service_dir.display(),
        );
        std::fs::write(&plist_path, &old_plist).unwrap();
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&cached_print_file, "").unwrap();
        std::fs::write(&cmd_log, "").unwrap();

        let preflight_calls = std::cell::Cell::new(0usize);
        let preflight_fail_2nd = || -> anyhow::Result<()> {
            let n = preflight_calls.get() + 1;
            preflight_calls.set(n);
            if n >= 2 {
                anyhow::bail!("chamber config disappeared during macOS pre-unload inspection");
            }
            Ok(())
        };
        let err_18a = super::install_with_preflight(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
            Some(&preflight_fail_2nd),
        )
        .unwrap_err();
        assert!(
            super::is_clean_install_error(&err_18a),
            "R61-P2-6 (18a): pre-unload preflight failure must return ServiceInstallCleanError: {err_18a:#}"
        );
        let calls_18a = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            !calls_18a.contains("launchctl unload") && !calls_18a.contains("launchctl load"),
            "R61-P2-6 (18a): pre-unload preflight failure must NOT invoke launchctl unload or load:\n{calls_18a}"
        );
        assert_eq!(
            std::fs::read_to_string(&plist_path).unwrap(),
            old_plist,
            "R61-P2-6 (18a): existing plist must remain untouched"
        );

        // 18b: Kickstart with Disabled override — preflight fails right before `launchctl enable`.
        // First install cleanly so `plist_path` matches the exact generated bytes.
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        super::install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
        )
        .unwrap();
        // Now simulate a Disabled override on the already-loaded matching plist.
        std::fs::write(&loaded_file, "1").unwrap();
        std::fs::write(&disabled_file, "true").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let preflight_calls_b = std::cell::Cell::new(0usize);
        let preflight_fail_enable = || -> anyhow::Result<()> {
            let n = preflight_calls_b.get() + 1;
            preflight_calls_b.set(n);
            if n >= 2 {
                anyhow::bail!("chamber config disappeared before launchctl enable");
            }
            Ok(())
        };
        let err_18b = super::install_with_preflight(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
            Some(&preflight_fail_enable),
        )
        .unwrap_err();
        assert!(
            super::is_clean_install_error(&err_18b),
            "R61-P2-6 (18b): pre-enable preflight failure must return ServiceInstallCleanError: {err_18b:#}"
        );
        let calls_18b = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            !calls_18b.contains("launchctl enable") && !calls_18b.contains("launchctl kickstart"),
            "R61-P2-6 (18b): pre-enable preflight failure must NOT invoke launchctl enable or kickstart:\n{calls_18b}"
        );

        // 18c: R61-P2-7 — `install_transactional(..., keep_alive = true)` with
        // launchctl reporting loaded plist but NO running PID (`no_pid`) MUST fail!
        std::fs::remove_file(&plist_path).unwrap();
        std::fs::write(&loaded_file, "0").unwrap();
        std::fs::write(&disabled_file, "false").unwrap();
        std::fs::write(&pid_mode_file, "no_pid").unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let err_18c = super::install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &log_file,
            true,
            None,
            None,
        )
        .unwrap_err();
        std::fs::write(&pid_mode_file, "has_pid").unwrap();
        let msg_18c = format!("{err_18c:#}");
        assert!(
            msg_18c.contains("no running process was confirmed") || msg_18c.contains("exceeded"),
            "R61-P2-7 (18c): macOS hub install with no running PID must fail convergence check: {msg_18c}"
        );
    }
}

/// Round 64 regressions on macOS (R64-P2-2 & R64-P2-3):
/// `restart_chamber` validates that the installed LaunchAgent executable exists
/// and is executable, AND that BOTH `CRYO_CHAMBER_DIR` and `WorkingDirectory`
/// (including launchd's cached `working directory` and unexpected cached
/// `CRYO_CHAMBER_DIR`) target the pinned chamber BEFORE invoking `launchctl
/// kickstart` or `launchctl load`.
#[test]
fn round64_macos_chamber_restart_validates_daemon_exe_and_target_chamber() {
    use crate::test_support::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let stub_bin = tmp.path().join("stub-bin");
    let svc_bin = tmp.path().join("svc-bin");
    let exe_dir = tmp.path().join("exe-dir");
    let chamber = tmp.path().join("chamber-a");
    let other_chamber = tmp.path().join("chamber-b");
    let launch_agents = home.join("Library/LaunchAgents");
    for d in [
        &home,
        &cfg_home,
        &state_home,
        &stub_bin,
        &svc_bin,
        &exe_dir,
        &chamber,
        &other_chamber,
        &launch_agents,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    let canon_chamber = chamber.canonicalize().unwrap();
    let canon_other = other_chamber.canonicalize().unwrap();

    let worker = svc_bin.join("r64-mac-worker");
    std::fs::write(&worker, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();

    let svc_exe = exe_dir.join("cryo");
    std::fs::write(&svc_exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&svc_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        canon_chamber.join("cryo.toml"),
        "agent = \"r64-mac-worker\"\n",
    )
    .unwrap();
    std::fs::write(canon_chamber.join("plan.md"), "# Plan\n").unwrap();
    let st = crate::state::CryoState {
        session_number: 1,
        pid: Some(4242),
        agent_override: None,
        max_session_duration_override: None,
        instance_id: Some("r64-mac-inst".into()),
        run_id: Some("r64-mac-run".into()),
        session_active: false,
        previous_session_crashed: false,
    };
    crate::state::save_state(&crate::state::state_path(&canon_chamber), &st).unwrap();

    let label = super::service_label("daemon", &canon_chamber);
    let plist_path = launch_agents.join(format!("{label}.plist"));
    let cmd_log = tmp.path().join("launchctl.log");
    let cached_print = tmp.path().join("cached_print.txt");
    let loaded_flag = tmp.path().join("loaded_flag.txt");
    let getenv_dir = tmp.path().join("getenv_vars");
    std::fs::create_dir_all(&getenv_dir).unwrap();
    std::fs::write(&loaded_flag, "1").unwrap();

    let lc_stub = stub_bin.join("launchctl");
    std::fs::write(
        &lc_stub,
        format!(
            r#"#!/bin/sh
echo "launchctl $*" >> "{log}"
case "$1" in
  list)
    if [ "$(cat "{loaded}")" = "1" ]; then
      echo '"PID" = 4242;'
      exit 0
    fi
    echo "Could not find service in domain" >&2
    exit 113
    ;;
  print)
    cat "{cp}"
    exit 0
    ;;
  getenv)
    if [ -f "{gdir}/unload_on_getenv" ]; then
      printf '0' > "{loaded}"
      rm -f "{gdir}/unload_on_getenv"
    fi
    if [ -f "{gdir}/$2" ]; then
      cat "{gdir}/$2"
    fi
    exit 0
    ;;
  load)
    echo "simulated load sentinel" >&2
    exit 1
    ;;
  kickstart)
    echo "simulated kickstart sentinel" >&2
    exit 1
    ;;
esac
exit 0
"#,
            log = cmd_log.display(),
            loaded = loaded_flag.display(),
            cp = cached_print.display(),
            gdir = getenv_dir.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&lc_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let write_plist_and_print =
        |wd: &Path,
         chamber_env: Option<&Path>,
         cached_wd: &Path,
         cached_extra_env: Option<(&str, &str)>| {
            let env_chamber_xml = chamber_env
                .map(|p| {
                    format!(
                        "    <key>CRYO_CHAMBER_DIR</key><string>{}</string>\n",
                        p.display()
                    )
                })
                .unwrap_or_default();
            std::fs::write(
            &plist_path,
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>Label</key><string>{label}</string>\n\
                 <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>\n\
                 <key>WorkingDirectory</key><string>{wd}</string>\n\
                 <key>EnvironmentVariables</key><dict>\n\
                   <key>PATH</key><string>{svc_path}</string>\n\
                   {env_chamber_xml}\
                 </dict>\n\
                 </dict></plist>\n",
                exe = svc_exe.display(),
                wd = wd.display(),
                svc_path = svc_bin.display(),
            ),
        )
        .unwrap();
            let mut cached_env_lines = format!("\t\tPATH => {}\n", svc_bin.display());
            if let Some(p) = chamber_env {
                cached_env_lines.push_str(&format!("\t\tCRYO_CHAMBER_DIR => {}\n", p.display()));
            }
            if let Some((k, v)) = cached_extra_env {
                cached_env_lines.push_str(&format!("\t\t{k} => {v}\n"));
            }
            std::fs::write(
                &cached_print,
                format!(
                    "gui/501/{label} = {{\n\
                 \tpath = {}\n\
                 \tstate = running\n\
                 \tprogram = {}\n\
                 \tworking directory = {}\n\
                 \targuments = {{\n\
                 \t\t{}\n\
                 \t\tdaemon\n\
                 \t}}\n\
                 \tenvironment = {{\n\
                 {cached_env_lines}\
                 \t}}\n\
                 }}\n",
                    plist_path.display(),
                    svc_exe.display(),
                    cached_wd.display(),
                    svc_exe.display(),
                ),
            )
            .unwrap();
        };

    let _env = EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ],
    );

    // 1. Valid legacy plist (WorkingDirectory matches, no CRYO_CHAMBER_DIR)
    //    passes preflight and reaches `launchctl kickstart`.
    write_plist_and_print(&canon_chamber, None, &canon_chamber, None);
    let _ = std::fs::remove_file(&cmd_log);
    let err_ok =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_ok:#}").contains("simulated kickstart sentinel"),
        "R64 macOS baseline: expected kickstart sentinel, got: {err_ok:#}"
    );
    assert!(
        std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("launchctl kickstart"),
        "R64 macOS baseline: valid chamber plist should reach launchctl kickstart"
    );

    // 2a. R64-P2-2: Non-executable (`0644`) installed daemon binary rejected
    //     BEFORE `launchctl kickstart`.
    std::fs::set_permissions(&svc_exe, std::fs::Permissions::from_mode(0o644)).unwrap();
    let _ = std::fs::remove_file(&cmd_log);
    let err_nonexec =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_nonexec:#}").contains("missing or not executable"),
        "R64-P2-2 (macOS): non-executable binary must be rejected: {err_nonexec:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R64-P2-2 (macOS): non-executable binary must NOT invoke launchctl kickstart"
    );

    // 2b. R64-P2-2: Missing installed daemon binary rejected BEFORE kickstart.
    std::fs::remove_file(&svc_exe).unwrap();
    let _ = std::fs::remove_file(&cmd_log);
    let err_missing =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_missing:#}").contains("missing or not executable"),
        "R64-P2-2 (macOS): missing binary must be rejected: {err_missing:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R64-P2-2 (macOS): missing binary must NOT invoke launchctl kickstart"
    );
    std::fs::write(&svc_exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&svc_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 3a. R64-P2-3: Mismatched `CRYO_CHAMBER_DIR` rejected BEFORE kickstart.
    write_plist_and_print(&canon_chamber, Some(&canon_other), &canon_chamber, None);
    let _ = std::fs::remove_file(&cmd_log);
    let err_bad_env =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_bad_env:#}").contains("CRYO_CHAMBER_DIR")
            && format!("{err_bad_env:#}").contains("does not match pinned chamber"),
        "R64-P2-3 (macOS): mismatched CRYO_CHAMBER_DIR must be rejected: {err_bad_env:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R64-P2-3 (macOS): mismatched CRYO_CHAMBER_DIR must NOT invoke launchctl kickstart"
    );

    // 3b. R64-P2-3: Mismatched `WorkingDirectory` rejected BEFORE kickstart.
    write_plist_and_print(&canon_other, None, &canon_other, None);
    let _ = std::fs::remove_file(&cmd_log);
    let err_bad_wd =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_bad_wd:#}").contains("WorkingDirectory")
            && format!("{err_bad_wd:#}").contains("does not match pinned chamber"),
        "R64-P2-3 (macOS): mismatched WorkingDirectory must be rejected: {err_bad_wd:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R64-P2-3 (macOS): mismatched WorkingDirectory must NOT invoke launchctl kickstart"
    );

    // 3c. R64-P2-3: Stale launchd-cached `working directory` pointing elsewhere
    //     rejected BEFORE kickstart.
    write_plist_and_print(&canon_chamber, None, &canon_other, None);
    let _ = std::fs::remove_file(&cmd_log);
    let err_stale_wd =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_stale_wd:#}").contains("cached working directory"),
        "R64-P2-3 (macOS): stale cached working directory must be rejected: {err_stale_wd:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R64-P2-3 (macOS): stale cached working directory must NOT invoke launchctl kickstart"
    );

    // 3d. R64-P2-3: Unexpected cached `CRYO_CHAMBER_DIR` not in plist rejected
    //     BEFORE kickstart.
    let other_str = canon_other.to_string_lossy().to_string();
    write_plist_and_print(
        &canon_chamber,
        None,
        &canon_chamber,
        Some(("CRYO_CHAMBER_DIR", &other_str)),
    );
    let _ = std::fs::remove_file(&cmd_log);
    let err_extra_env =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_extra_env:#}").contains("unexpectedly overrides CRYO_CHAMBER_DIR"),
        "R64-P2-3 (macOS): unexpected cached CRYO_CHAMBER_DIR must be rejected: {err_extra_env:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R64-P2-3 (macOS): unexpected cached CRYO_CHAMBER_DIR must NOT invoke launchctl kickstart"
    );

    // 4. R65-P2-8 (macOS): Legacy job without `CRYO_CHAMBER_DIR` MUST reject
    //    missing, `(null)`, and duplicate `working directory = ...` in
    //    `launchctl print` BEFORE `launchctl kickstart`!
    write_plist_and_print(&canon_chamber, None, &canon_chamber, None);
    let base_print = std::fs::read_to_string(&cached_print).unwrap();
    let wd_line = format!("\tworking directory = {}\n", canon_chamber.display());
    for (case_label, mutated_print) in [
        (
            "missing working directory",
            base_print.replace(&wd_line, ""),
        ),
        (
            "null working directory",
            base_print.replace(&wd_line, "\tworking directory = (null)\n"),
        ),
        (
            "duplicate working directory",
            base_print.replace(&wd_line, &format!("{wd_line}{wd_line}")),
        ),
    ] {
        std::fs::write(&cached_print, &mutated_print).unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("working directory"),
            "R65-P2-8 ({case_label}): expected working-directory rejection, got: {msg}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("kickstart"),
            "R65-P2-8 ({case_label}): must NOT invoke launchctl kickstart"
        );
    }

    // 5. R65-P2-9 (macOS): Plist invoking `cryo status` instead of `cryo daemon`
    //    (matching cached `launchctl print`) MUST be rejected BEFORE kickstart!
    std::fs::write(
        &plist_path,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>{label}</string>\n\
             <key>ProgramArguments</key><array><string>{exe}</string><string>status</string></array>\n\
             <key>WorkingDirectory</key><string>{wd}</string>\n\
             <key>EnvironmentVariables</key><dict>\n\
               <key>PATH</key><string>{svc_path}</string>\n\
               <key>CRYO_CHAMBER_DIR</key><string>{wd}</string>\n\
             </dict>\n\
             </dict></plist>\n",
            exe = svc_exe.display(),
            wd = canon_chamber.display(),
            svc_path = svc_bin.display(),
        ),
    )
    .unwrap();
    std::fs::write(
        &cached_print,
        format!(
            "gui/501/{label} = {{\n\
             \tpath = {}\n\
             \tstate = running\n\
             \tprogram = {}\n\
             \tworking directory = {}\n\
             \targuments = {{\n\
             \t\t{}\n\
             \t\tstatus\n\
             \t}}\n\
             \tenvironment = {{\n\
             \t\tPATH => {}\n\
             \t\tCRYO_CHAMBER_DIR => {}\n\
             \t}}\n\
             }}\n",
            plist_path.display(),
            svc_exe.display(),
            canon_chamber.display(),
            svc_exe.display(),
            svc_bin.display(),
            canon_chamber.display(),
        ),
    )
    .unwrap();
    let _ = std::fs::remove_file(&cmd_log);
    let err_bad_argv =
        crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
    assert!(
        format!("{err_bad_argv:#}").contains("not a valid `cryo daemon` invocation"),
        "R65-P2-9 (macOS): invalid chamber daemon argv (`cryo status`) must be rejected: {err_bad_argv:#}"
    );
    assert!(
        !std::fs::read_to_string(&cmd_log)
            .unwrap_or_default()
            .contains("kickstart"),
        "R65-P2-9 (macOS): invalid chamber daemon argv must NOT invoke launchctl kickstart"
    );

    // 7. R66-P2-9 (macOS): Conflicting inherited `CRYO_CHAMBER_DIR` (both via
    //    `launchctl print`'s `inherited environment = { ... }` on loaded legacy
    //    jobs AND via `launchctl getenv CRYO_CHAMBER_DIR` on unloaded legacy
    //    jobs) MUST be rejected BEFORE kickstart/load!
    {
        write_plist_and_print(&canon_chamber, None, &canon_chamber, None);
        let base_print = std::fs::read_to_string(&cached_print).unwrap();
        let with_inherited_chamber = base_print.replacen(
            "\tenvironment = {",
            &format!(
                "\tinherited environment = {{\n\t\tCRYO_CHAMBER_DIR => {}\n\t}}\n\tenvironment = {{",
                canon_other.display()
            ),
            1,
        );
        std::fs::write(&cached_print, &with_inherited_chamber).unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err_inh_loaded =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_inh_loaded:#}").contains("CRYO_CHAMBER_DIR")
                && format!("{err_inh_loaded:#}").contains("does not match pinned chamber"),
            "R66-P2-9 (loaded inherited environment): must reject conflicting CRYO_CHAMBER_DIR: {err_inh_loaded:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("kickstart"),
            "R66-P2-9 (loaded): must NOT invoke launchctl kickstart"
        );

        // Unloaded legacy plist inheriting conflicting CRYO_CHAMBER_DIR via launchctl getenv:
        std::fs::write(&loaded_flag, "0").unwrap();
        std::fs::write(
            getenv_dir.join("CRYO_CHAMBER_DIR"),
            format!("{}\n", canon_other.display()),
        )
        .unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err_inh_unloaded =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_inh_unloaded:#}").contains("CRYO_CHAMBER_DIR")
                && format!("{err_inh_unloaded:#}").contains("does not match pinned chamber"),
            "R66-P2-9 (unloaded launchctl getenv): must reject conflicting CRYO_CHAMBER_DIR: {err_inh_unloaded:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("launchctl load"),
            "R66-P2-9 (unloaded): must NOT invoke launchctl load"
        );
        let _ = std::fs::remove_file(getenv_dir.join("CRYO_CHAMBER_DIR"));
    }

    // 8. R66-P2-10 (macOS): Relative `XDG_STATE_HOME` / `XDG_DATA_HOME`
    //    (inherited on unloaded jobs via `launchctl getenv` AND on loaded jobs
    //    via `inherited environment = { ... }`) MUST be rejected BEFORE
    //    load/kickstart!
    {
        std::fs::write(&loaded_flag, "0").unwrap();
        write_plist_and_print(&canon_chamber, None, &canon_chamber, None);
        std::fs::write(getenv_dir.join("XDG_STATE_HOME"), "rel-mac-state\n").unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err_rel_unloaded =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_rel_unloaded:#}").contains("XDG_STATE_HOME")
                && format!("{err_rel_unloaded:#}").contains("relative path"),
            "R66-P2-10 (unloaded macOS): relative XDG_STATE_HOME must be rejected: {err_rel_unloaded:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("launchctl load"),
            "R66-P2-10 (unloaded macOS): must NOT invoke launchctl load"
        );
        let _ = std::fs::remove_file(getenv_dir.join("XDG_STATE_HOME"));

        std::fs::write(&loaded_flag, "1").unwrap();
        let base_print = std::fs::read_to_string(&cached_print).unwrap();
        let with_rel_data = base_print.replacen(
            "\tenvironment = {",
            "\tinherited environment = {\n\t\tXDG_DATA_HOME => rel-mac-data\n\t}\n\tenvironment = {",
            1,
        );
        std::fs::write(&cached_print, &with_rel_data).unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err_rel_loaded =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_rel_loaded:#}").contains("XDG_DATA_HOME")
                && format!("{err_rel_loaded:#}").contains("relative path"),
            "R66-P2-10 (loaded macOS): relative inherited XDG_DATA_HOME must be rejected: {err_rel_loaded:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("kickstart"),
            "R66-P2-10 (loaded macOS): must NOT invoke launchctl kickstart"
        );
    }

    // 9. R66-P3-2 (macOS): Empty `working directory =` with NO trailing space
    //    must set `working_directory_invalid` and reject BEFORE kickstart even
    //    when explicit `CRYO_CHAMBER_DIR` IS present in the plist!
    {
        std::fs::write(&loaded_flag, "1").unwrap();
        write_plist_and_print(&canon_chamber, Some(&canon_chamber), &canon_chamber, None);
        let wd_line = format!("\tworking directory = {}\n", canon_chamber.display());
        let empty_no_space = std::fs::read_to_string(&cached_print)
            .unwrap()
            .replace(&wd_line, "\tworking directory =\n");
        let parsed = super::parse_launchctl_print_info(&empty_no_space);
        assert!(
            parsed.working_directory_invalid && parsed.working_directory.is_none(),
            "R66-P3-2: parser must flag `working directory =` without trailing space as invalid: {parsed:?}"
        );
        std::fs::write(&cached_print, &empty_no_space).unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err_empty_wd =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_empty_wd:#}").contains("working directory"),
            "R66-P3-2: empty `working directory =` (no trailing space) must be rejected even with CRYO_CHAMBER_DIR: {err_empty_wd:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("kickstart"),
            "R66-P3-2: empty `working directory =` must NOT invoke launchctl kickstart"
        );
    }

    // 10. R67-P2-14 (macOS): Service unloaded during blocking `launchctl getenv`
    //     must be caught by post-env launchd provenance refresh BEFORE
    //     `launchctl kickstart`!
    {
        std::fs::write(&loaded_flag, "1").unwrap();
        write_plist_and_print(&canon_chamber, None, &canon_chamber, None);
        std::fs::write(getenv_dir.join("unload_on_getenv"), "1").unwrap();
        let _ = std::fs::remove_file(&cmd_log);
        let err_unloaded =
            crate::lifecycle::restart_chamber(&canon_chamber, Path::new("/bin/sh")).unwrap_err();
        assert!(
            format!("{err_unloaded:#}").contains("stopped tracking"),
            "R67-P2-14 (macOS): job unloaded during launchctl getenv must abort before kickstart: {err_unloaded:#}"
        );
        assert!(
            !std::fs::read_to_string(&cmd_log)
                .unwrap_or_default()
                .contains("kickstart"),
            "R67-P2-14 (macOS): must NOT invoke launchctl kickstart after job unloaded during getenv"
        );
    }

    // 11. R68-P2-23 (macOS): Partially-pinned hub plist (sets `XDG_CONFIG_HOME`
    //     explicitly, omits `XDG_STATE_HOME`) inheriting a relative
    //     `XDG_STATE_HOME` via `launchctl getenv` MUST be rejected by
    //     `service::snapshot`!
    {
        let hub_dir = tmp.path().join("r68-p2-23-mac-hub");
        std::fs::create_dir_all(&hub_dir).unwrap();
        let hub_label = service_label("hub", &hub_dir);
        let hub_plist = launch_agents.join(format!("{hub_label}.plist"));
        let hub_plist_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
               <key>Label</key><string>{hub_label}</string>\n\
               <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>\n\
               <key>EnvironmentVariables</key><dict>\n\
                 <key>PATH</key><string>{svc_path}</string>\n\
                 <key>XDG_CONFIG_HOME</key><string>{cfg}</string>\n\
               </dict>\n\
             </dict></plist>\n",
            exe = svc_exe.display(),
            svc_path = svc_bin.display(),
            cfg = cfg_home.display(),
        );
        std::fs::write(&hub_plist, &hub_plist_xml).unwrap();
        std::fs::write(getenv_dir.join("XDG_STATE_HOME"), "rel-mac-hub-state\n").unwrap();
        let err_mac_hub = snapshot("hub", &hub_dir).unwrap_err();
        let _ = std::fs::remove_file(getenv_dir.join("XDG_STATE_HOME"));
        let _ = std::fs::remove_file(&hub_plist);
        assert!(
            format!("{err_mac_hub:#}").contains("XDG_STATE_HOME")
                && format!("{err_mac_hub:#}").contains("relative path"),
            "R68-P2-23 (macOS): partially-pinned hub snapshot must reject relative inherited XDG_STATE_HOME: {err_mac_hub:#}"
        );
    }
}
