use super::fs::{
    regular_file_identity, remove_regular_file_if_owned, same_existing_service_file_no_follow,
};
use super::linux::verify_harmless_policy_only_systemd_dropins;
use super::*;

// These tests exercise the pure systemd unit-string builders. They run in CI's
// Linux job and are cfg'd out on the macOS dev machine. They never invoke
// `systemctl`.

/// Shell snippet for mock `busctl` scripts that reads the active unit file(s)
/// (or `$__frag_override` if set) and builds a JSON string array `$__env_arr`
/// containing ALL declared `Environment=` entries (e.g., `PATH`,
/// `XDG_CONFIG_HOME`, `XDG_STATE_HOME`) (Round 29 P1-1, P1-2).
fn mock_busctl_capture_env_for_units(
    primary: &std::path::Path,
    legacy: Option<&std::path::Path>,
) -> String {
    let pick_unit = match legacy {
        Some(lp) => format!(
            "if [ -n \"${{__frag_override:-}}\" ] && [ -f \"$__frag_override\" ]; then\n  __unit=\"$__frag_override\"\nelif [ -f '{p}' ]; then\n  __unit='{p}'\nelse\n  __unit='{lp}'\nfi\n",
            p = primary.display(),
            lp = lp.display(),
        ),
        None => format!(
            "if [ -n \"${{__frag_override:-}}\" ] && [ -f \"$__frag_override\" ]; then\n  __unit=\"$__frag_override\"\nelse\n  __unit='{p}'\nfi\n",
            p = primary.display(),
        ),
    };
    format!(
        "{pick_unit}\
         __env_arr='[]'\n\
         if [ -f \"$__unit\" ]; then\n\
           __env_arr=\"$(awk '\n\
             /^Environment=/ {{\n\
               line = substr($0, 13);\n\
               if (line == \"\" || line == \"\\\"\\\"\") {{ out = \"\"; n = 0; next; }}\n\
               if (substr(line, 1, 1) == \"\\\"\" && substr(line, length(line), 1) == \"\\\"\") {{\n\
                 line = substr(line, 2, length(line) - 2);\n\
               }} else {{\n\
                 gsub(/\\\\/, \"\\\\\\\\\", line);\n\
                 gsub(/\"/, \"\\\\\\\"\", line);\n\
               }}\n\
               gsub(/%%/, \"%\", line);\n\
               if (n > 0) out = out \",\";\n\
               out = out \"\\\"\" line \"\\\"\";\n\
               n++;\n\
             }}\n\
             END {{ print \"[\" out \"]\"; }}\n\
           ' \"$__unit\")\"\n\
         fi\n"
    )
}

/// Shell snippet that emits ONE atomic systemd D-Bus
/// `org.freedesktop.DBus.Properties.GetAll` JSON payload from `$__exec_ex`,
/// `$__env_arr`, and optional override variables (`__exec_pre`, `__exec_post`,
/// `__exec_cond`, `__exec_reload`, `__exec_stop`, `__exec_stop_post`,
/// `__env_files`, `__unset_env`, `__pass_env`) (Round 29 P1-1, P1-2).
fn mock_busctl_print_get_all_snippet() -> &'static str {
    "case \"$*\" in\n  *\"org.freedesktop.systemd1.Manager Environment\"*)\n    printf '{\"type\":\"as\",\"data\":[]}\\n'\n    exit 0\n    ;;\nesac\n\
printf '{\"type\":\"a{sv}\",\"data\":[{\"ExecStartEx\":%s,\"ExecStartPre\":{\"type\":\"a(sasbttttuii)\",\"data\":%s},\"ExecStartPost\":{\"type\":\"a(sasbttttuii)\",\"data\":%s},\"ExecCondition\":{\"type\":\"a(sasbttttuii)\",\"data\":%s},\"ExecReload\":{\"type\":\"a(sasbttttuii)\",\"data\":%s},\"ExecStop\":{\"type\":\"a(sasbttttuii)\",\"data\":%s},\"ExecStopPost\":{\"type\":\"a(sasbttttuii)\",\"data\":%s},\"Environment\":{\"type\":\"as\",\"data\":%s},\"EnvironmentFiles\":{\"type\":\"a(sb)\",\"data\":%s},\"UnsetEnvironment\":{\"type\":\"as\",\"data\":%s},\"PassEnvironment\":{\"type\":\"as\",\"data\":%s},\"RootDirectory\":{\"type\":\"s\",\"data\":\"\"},\"RootImage\":{\"type\":\"s\",\"data\":\"\"},\"DynamicUser\":{\"type\":\"b\",\"data\":false},\"LoadCredential\":{\"type\":\"a(ss)\",\"data\":[]},\"LoadCredentialEncrypted\":{\"type\":\"a(ss)\",\"data\":%s},\"SetCredential\":{\"type\":\"a(say)\",\"data\":[]},\"SetCredentialEncrypted\":{\"type\":\"a(say)\",\"data\":%s},\"BindPaths\":{\"type\":\"a(ssbt)\",\"data\":%s},\"BindReadOnlyPaths\":{\"type\":\"a(ssbt)\",\"data\":%s},\"TemporaryFileSystem\":{\"type\":\"a(ss)\",\"data\":%s}}]}\\n' \
\"$__exec_ex\" \"${__exec_pre:-[]}\" \"${__exec_post:-[]}\" \"${__exec_cond:-[]}\" \"${__exec_reload:-[]}\" \"${__exec_stop:-[]}\" \"${__exec_stop_post:-[]}\" \"${__env_arr:-[]}\" \"${__env_files:-[]}\" \"${__unset_env:-[]}\" \"${__pass_env:-[]}\" \"${__load_cred_enc:-[]}\" \"${__set_cred_enc:-[]}\" \"${__bind_paths:-[]}\" \"${__bind_ro_paths:-[]}\" \"${__tmpfs:-[]}\"\n"
}

fn mock_busctl_get_all_tail_for_units(
    primary: &std::path::Path,
    legacy: Option<&std::path::Path>,
) -> String {
    format!(
        "{}{}",
        mock_busctl_capture_env_for_units(primary, legacy),
        mock_busctl_print_get_all_snippet()
    )
}

#[test]
fn systemd_unit_string_quotes_path_and_escapes_percent() {
    // A working dir containing a space and a `%`, and a PATH containing a
    // space: none of these may corrupt the generated unit. `%` must become
    // `%%` (specifier) and PATH must be quoted so the space cannot split it
    // into a second, bogus assignment.
    let exec = systemd_exec_start("/opt/my cryo/cryo", &["daemon"]);
    let unit = systemd_unit_string(
        "daemon",
        &exec,
        "/home/alice/chamber a%b",
        "/opt/my tools/bin:/usr/bin",
        "on-failure",
        "/home/alice/chamber a%b/cryo.log",
    );

    // PATH is quoted so the embedded space cannot truncate it.
    assert!(
        unit.contains("Environment=\"PATH=/opt/my tools/bin:/usr/bin\""),
        "Environment must be a quoted PATH assignment: {unit}"
    );
    // The `%` in the working directory is doubled.
    assert!(
        unit.contains("WorkingDirectory=/home/alice/chamber a%%b"),
        "WorkingDirectory must escape %% : {unit}"
    );
    // No lone, unescaped `%` may survive anywhere in the unit: after removing
    // every `%%` pair, there must be no stray `%` left.
    assert!(
        !unit.replace("%%", "").contains('%'),
        "every % must be doubled to %% : {unit}"
    );
}

#[test]
fn systemd_exec_start_quotes_each_word_and_escapes_specials() {
    // Spaces are preserved via quoting; `"`, `\`, `$`, `%` are escaped so the
    // ExecStart line cannot be broken or reinterpreted by systemd.
    let exec = systemd_exec_start(
        "/usr/bin/cryo",
        &["a b", "quote\"x", "back\\slash", "dollar$x", "pct%y"],
    );
    assert_eq!(
        exec,
        "\"/usr/bin/cryo\" \"a b\" \"quote\\\"x\" \"back\\\\slash\" \"dollar$$x\" \"pct%%y\""
    );
}

#[test]
fn systemd_environment_path_is_quoted_and_escaped() {
    assert_eq!(
        systemd_environment_path("/usr/bin:/usr/local/bin"),
        "Environment=\"PATH=/usr/bin:/usr/local/bin\""
    );
    // A `%` in PATH is doubled inside the quotes.
    assert_eq!(
        systemd_environment_path("/opt/a%b/bin"),
        "Environment=\"PATH=/opt/a%%b/bin\""
    );
}

#[test]
fn systemd_unit_string_propagates_xdg_environment_overrides() {
    let unit = systemd_unit_string_with_env(
        "hub",
        "\"/usr/bin/cryohub\" \"daemon\"",
        "/home/alice/.local/state/cryo",
        "/usr/bin",
        &[
            ("XDG_CONFIG_HOME", "/tmp/my config%1".into()),
            ("XDG_STATE_HOME", "/tmp/state".into()),
        ],
        "always",
        "/tmp/hub.log",
    );
    assert!(unit.contains("Environment=\"PATH=/usr/bin\""));
    assert!(unit.contains("Environment=\"XDG_CONFIG_HOME=/tmp/my config%%1\""));
    assert!(unit.contains("Environment=\"XDG_STATE_HOME=/tmp/state\""));
}

#[test]
fn systemd_user_unit_dir_honors_xdg_config_home_and_discovers_units() {
    let tmp = tempfile::tempdir().unwrap();
    let custom_xdg = tmp.path().join("custom-xdg");
    let resolved =
        systemd_user_unit_dir_for(Some(custom_xdg.to_str().unwrap()), Some(tmp.path())).unwrap();
    assert_eq!(resolved, custom_xdg.join("systemd/user"));

    // Empty XDG_CONFIG_HOME falls back to HOME/.config/systemd/user.
    let fallback = systemd_user_unit_dir_for(Some(""), Some(tmp.path())).unwrap();
    assert_eq!(fallback, tmp.path().join(".config/systemd/user"));

    // Unit discovery reads units under the custom XDG systemd/user directory.
    std::fs::create_dir_all(&resolved).unwrap();
    std::fs::write(
        resolved.join("com.cryo.hub.deadbeef.service"),
        "[Service]\nWorkingDirectory=/tmp/state/cryo\n",
    )
    .unwrap();
    let found = list_installed_in(
        &resolved,
        "com.cryo.hub.",
        ".service",
        parse_unit_working_directory,
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, "com.cryo.hub.deadbeef");
    assert_eq!(found[0].dir.as_deref(), Some(Path::new("/tmp/state/cryo")));

    // Legacy ~/.config/systemd/user fallback is returned when XDG differs, and omitted when equal.
    assert_eq!(
        systemd_legacy_unit_dir_for(&resolved, Some(tmp.path())),
        Some(tmp.path().join(".config/systemd/user"))
    );
    assert_eq!(
        systemd_legacy_unit_dir_for(&fallback, Some(tmp.path())),
        None
    );

    // Symlinked XDG dir pointing to `~/.config` must NOT be treated as distinct from legacy!
    let legacy_cfg = tmp.path().join(".config");
    std::fs::create_dir_all(legacy_cfg.join("systemd/user")).unwrap();
    let symlink_xdg = tmp.path().join("xdg-link");
    std::os::unix::fs::symlink(&legacy_cfg, &symlink_xdg).unwrap();
    let via_symlink = symlink_xdg.join("systemd/user");
    assert_eq!(
        systemd_legacy_unit_dir_for(&via_symlink, Some(tmp.path())),
        None
    );
}

#[test]
fn parse_systemd_show_props_extracts_states_pid_and_fragment_path() {
    let active = "\
LoadState=loaded
ActiveState=active
UnitFileState=enabled
FragmentPath=/home/alice/.config/systemd/user/com.cryo.hub.1234.service
DropInPaths=
MainPID=4242
ControlGroup=/user.slice/com.cryo.hub.1234.service
TasksCurrent=1
NeedDaemonReload=no
ExecStart={ path=/opt/cryohub ; argv[]=/opt/cryohub daemon --public ; ignore_errors=no }
";
    let parsed = parse_systemd_show_props(active).unwrap();
    assert_eq!(parsed.load_state, "loaded");
    assert_eq!(parsed.active_state, "active");
    assert_eq!(parsed.unit_file_state, "enabled");
    assert_eq!(
        parsed.fragment_path.as_deref(),
        Some("/home/alice/.config/systemd/user/com.cryo.hub.1234.service")
    );
    assert!(parsed.drop_in_paths.is_empty());
    assert_eq!(parsed.exec_start_lines.len(), 1);
    assert_eq!(parsed.main_pid, 4242);
    assert_eq!(parsed.tasks_current, TasksCurrentState::Count(1));
    assert!(parsed.is_active_or_running());
    assert!(parsed.is_enabled());

    let absent = "\
LoadState=not-found
ActiveState=inactive
UnitFileState=
FragmentPath=
DropInPaths=
MainPID=0
ControlGroup=
TasksCurrent=[not set]
NeedDaemonReload=no
";
    let parsed_absent = parse_systemd_show_props(absent).unwrap();
    assert!(parsed_absent.is_confirmed_stopped());
    assert!(parsed_absent.is_confirmed_disabled());
    assert!(!parsed_absent.is_active_or_running());
    assert!(!parsed_absent.is_enabled());
    assert_eq!(parsed_absent.fragment_path, None);

    // Incomplete or malformed `systemctl show` output MUST fail closed rather
    // than defaulting missing fields to empty / MainPID=0 / TasksCurrent=[not set].
    assert!(parse_systemd_show_props("").is_err());
    assert!(parse_systemd_show_props("LoadState=loaded\nActiveState=inactive\n").is_err());
    let missing_tasks_cg = "\
LoadState=loaded
ActiveState=inactive
UnitFileState=disabled
FragmentPath=/tmp/a.service
DropInPaths=
MainPID=0
";
    assert!(parse_systemd_show_props(missing_tasks_cg).is_err());
    let bad_pid = "\
LoadState=loaded
ActiveState=inactive
UnitFileState=disabled
FragmentPath=/tmp/a.service
DropInPaths=
MainPID=not-a-number
ControlGroup=
TasksCurrent=0
NeedDaemonReload=no
";
    assert!(parse_systemd_show_props(bad_pid).is_err());

    // Unknown ActiveState fails closed (never treated as confirmed stopped).
    let unknown_active = "\
LoadState=loaded
ActiveState=maintenance
UnitFileState=disabled
FragmentPath=/tmp/a.service
DropInPaths=
MainPID=0
ControlGroup=
TasksCurrent=0
NeedDaemonReload=no
";
    let parsed_unknown = parse_systemd_show_props(unknown_active).unwrap();
    assert!(!parsed_unknown.is_confirmed_stopped());
    assert!(parsed_unknown.is_active_or_running());
}

#[test]
fn patch_systemd_unit_force_public_verifies_exe_identity_clap_grammar_and_rejects_ambiguous() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("cryohub");
    let wrapper = tmp.path().join("wrapper");
    let tricky_dir = tmp.path().join("my --public");
    std::fs::create_dir_all(&tricky_dir).unwrap();
    let tricky_exe = tricky_dir.join("cryohub");
    std::fs::write(&exe, b"bin").unwrap();
    std::fs::write(&wrapper, b"wrap").unwrap();
    std::fs::write(&tricky_exe, b"bin2").unwrap();

    let unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nRestart=always\n",
        exe.display()
    );
    let patched =
        String::from_utf8(patch_systemd_unit_force_public(unit.as_bytes(), &exe).unwrap()).unwrap();
    assert!(patched.contains(&format!(
        "ExecStart=\"{}\" \"daemon\" \"--public\"\n",
        exe.display()
    )));
    assert_eq!(
        patch_systemd_unit_force_public(patched.as_bytes(), &exe).unwrap(),
        patched.as_bytes()
    );

    let with_extra = format!(
        "[Service]\nExecStart={} daemon --port 8765\n",
        exe.display()
    );
    let patched_extra =
        String::from_utf8(patch_systemd_unit_force_public(with_extra.as_bytes(), &exe).unwrap())
            .unwrap();
    assert!(patched_extra.contains(&format!(
        "ExecStart=\"{}\" \"daemon\" \"--public\" \"--port\" \"8765\"\n",
        exe.display()
    )));
    assert_eq!(
        patch_systemd_unit_force_public(patched_extra.as_bytes(), &exe).unwrap(),
        patched_extra.as_bytes()
    );

    // Quoted executable path containing standalone `--public` MUST NOT be
    // mistaken for the `--public` flag (P1-2 false-positive regression).
    let path_with_flag = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nRestart=always\n",
        tricky_exe.display()
    );
    let patched_path = String::from_utf8(
        patch_systemd_unit_force_public(path_with_flag.as_bytes(), &tricky_exe).unwrap(),
    )
    .unwrap();
    assert!(
        patched_path.contains(&format!(
            "ExecStart=\"{}\" \"daemon\" \"--public\"\n",
            tricky_exe.display()
        )),
        "must add real --public flag even when executable path contains '--public': {patched_path}"
    );

    // Unproven wrapper executable MUST be rejected even with `daemon --public`!
    let wrapper_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\" \"--public\"\n",
        wrapper.display()
    );
    assert!(patch_systemd_unit_force_public(wrapper_unit.as_bytes(), &exe).is_none());

    // Clap-invalid & ambiguous units MUST return None so rollback quarantines them.
    let bad_cases = [
        format!("[Service]\nExecStart={}\n", exe.display()),
        format!(
            "[Service]\nExecStart={} daemon --no-public\n",
            exe.display()
        ),
        format!(
            "[Service]\nExecStart=\"{}\" \"daemon\" \"--host\" \"--public\"\n",
            exe.display()
        ),
        format!(
            "[Service]\nExecStart={} daemon --public --public\n",
            exe.display()
        ),
        format!("[Service]\nExecStart={} daemon --port 0\n", exe.display()),
        format!("[Service]\nExecStart={} daemon --port abc\n", exe.display()),
        format!(
            "[Service]\nExecStart={} daemon $EXTRA_FLAGS\n",
            exe.display()
        ),
        format!("[Service]\nExecStart=-{} daemon --public\n", exe.display()),
        format!(
            "[Service]\nExecStart=\nExecStart={} daemon --public\n",
            exe.display()
        ),
        format!(
            "[Service]\nExecStart={} daemon \\\n  --public\n",
            exe.display()
        ),
        format!("[Unit]\nExecStart={} daemon --public\n", exe.display()),
    ];
    for bad in &bad_cases {
        assert!(
            patch_systemd_unit_force_public(bad.as_bytes(), &exe).is_none(),
            "must reject invalid/ambiguous unit: {bad}"
        );
    }
}

#[test]
fn patch_launchd_plist_force_public_parses_structure_checks_program_key_and_exe_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("cryohub");
    let wrapper = tmp.path().join("wrapper");
    std::fs::write(&exe, b"bin").unwrap();
    std::fs::write(&wrapper, b"wrap").unwrap();

    let open = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key>\n\
           <string>com.cryo.hub.test</string>\n\
           <key>EnvironmentVariables</key>\n\
           <dict>\n\
             <key>PATH</key>\n\
             <string>/usr/bin</string>\n\
           </dict>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>{}</string>\n\
             <string>daemon</string>\n\
           </array>\n\
           <key>RunAtLoad</key>\n\
           <true/>\n\
         </dict>\n\
         </plist>",
        exe.display()
    );
    let patched =
        String::from_utf8(patch_launchd_plist_force_public(open.as_bytes(), &exe).unwrap())
            .unwrap();
    assert!(patched.contains("<string>daemon</string>\n    <string>--public</string>"));
    assert_eq!(
        patch_launchd_plist_force_public(patched.as_bytes(), &exe).unwrap(),
        patched.as_bytes()
    );

    // 1. Different wrapper executable rejected even with `--public`.
    let wrong_exe = patched.replace(&exe.display().to_string(), &wrapper.display().to_string());
    assert!(patch_launchd_plist_force_public(wrong_exe.as_bytes(), &exe).is_none());

    // 2. Top-level `Program` key overrides executable independently -> rejected!
    let with_program = open.replace(
        "<key>ProgramArguments</key>",
        "<key>Program</key>\n  <string>/bin/sh</string>\n  <key>ProgramArguments</key>",
    );
    assert!(patch_launchd_plist_force_public(with_program.as_bytes(), &exe).is_none());

    // 3. `ProgramArguments` nested inside another dict (e.g. EnvironmentVariables)
    //    is NOT a top-level launchd ProgramArguments key -> rejected!
    let nested_only = format!(
        "<plist version=\"1.0\"><dict>\
         <key>EnvironmentVariables</key><dict>\
           <key>ProgramArguments</key><array><string>{}</string><string>daemon</string><string>--public</string></array>\
         </dict>\
         </dict></plist>",
        exe.display()
    );
    assert!(patch_launchd_plist_force_public(nested_only.as_bytes(), &exe).is_none());

    // 4. XML comment containing `<string>--public</string>` rejected!
    let commented = open.replace(
        "</array>",
        "    <!-- <string>--public</string> -->\n  </array>",
    );
    assert!(patch_launchd_plist_force_public(commented.as_bytes(), &exe).is_none());

    // 5. Clap-invalid `--host --public` rejected!
    let host_val = open.replace(
        "</array>",
        "    <string>--host</string>\n    <string>--public</string>\n  </array>",
    );
    assert!(patch_launchd_plist_force_public(host_val.as_bytes(), &exe).is_none());
}

#[test]
fn verify_effective_systemd_command_validates_structured_busctl_argv_and_rejects_flattened_spoof() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let stub_bin = tmp.path().join("stub-bin");
    std::fs::create_dir_all(&stub_bin).unwrap();
    let unit_path = tmp.path().join("com.cryo.hub.test.service");
    let unit_bytes = b"[Service]\nExecStart=\"/opt/cryohub\" \"daemon\" \"--public\"\n";
    std::fs::write(&unit_path, unit_bytes).unwrap();

    let busctl_out = tmp.path().join("busctl.json");
    let busctl_log = tmp.path().join("busctl.log");
    let stub_busctl = stub_bin.join("busctl");
    let print_all = mock_busctl_print_get_all_snippet();
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\n__exec_ex=\"$(cat '{out}')\"\n__env_arr='[]'\n{print_all}",
            log = busctl_log.display(),
            out = busctl_out.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let stub_systemctl = stub_bin.join("systemctl");
    std::fs::write(
        &stub_systemctl,
        format!(
            "#!/bin/sh\nprintf 'LoadState=loaded\\nActiveState=active\\nUnitFileState=enabled\\nFragmentPath={}\\nDropInPaths=\\nMainPID=1234\\nControlGroup=/user.slice/com.cryo.hub.test.service\\nTasksCurrent=1\\nNeedDaemonReload=no\\n'\n",
            unit_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(&stub_bin, &[]);

    let expected = vec![
        "/opt/cryohub".to_string(),
        "daemon".to_string(),
        "--public".to_string(),
    ];
    let restored = vec![(unit_path.clone(), unit_bytes.to_vec(), Some(expected))];
    let ok_state = SystemdUnitState {
        load_state: "loaded".into(),
        active_state: "active".into(),
        unit_file_state: "enabled".into(),
        fragment_path: Some(unit_path.display().to_string()),
        drop_in_paths: Vec::new(),
        exec_start_lines: vec![
            "{ path=/opt/cryohub ; argv[]=/opt/cryohub daemon --public ; ignore_errors=no }".into(),
        ],
        main_pid: 1234,
        control_group: Some("/user.slice/com.cryo.hub.test.service".into()),
        tasks_current: TasksCurrentState::Count(1),
        need_daemon_reload: false,
    };

    // 1. Exact structured ExecStartEx argv succeeds via ONE atomic D-Bus Properties.GetAll call (Round 29 P1-1).
    std::fs::write(
        &busctl_out,
        r#"{"type":"a(sasasttttuii)","data":[["/opt/cryohub",["/opt/cryohub","daemon","--public"],[],0,0,0,0,0,0,0]]}"#,
    )
    .unwrap();
    assert!(
        verify_effective_systemd_public_auth("com.cryo.hub.test", &ok_state, &restored, false)
            .is_ok()
    );
    let logged_busctl = std::fs::read_to_string(&busctl_log).unwrap();
    assert_eq!(
        logged_busctl.lines().collect::<Vec<_>>(),
        vec![
            "--user --json=short call org.freedesktop.systemd1 /org/freedesktop/systemd1/unit/com_2ecryo_2ehub_2etest_2eservice org.freedesktop.DBus.Properties GetAll s org.freedesktop.systemd1.Service",
            "--user --json=short get-property org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager Environment",
        ],
        "must query systemd service properties via one atomic Properties.GetAll call plus Manager.Environment for omitted XDG vars: {logged_busctl}"
    );

    // 2. Flattened-boundary spoof (identical space-joined string, wrong argv
    //    boundaries!) MUST be rejected by structured busctl verification.
    std::fs::write(
        &busctl_out,
        r#"{"type":"a(sasasttttuii)","data":[["/opt/cryohub",["/opt/cryohub daemon","--public"],[],0,0,0,0,0,0,0]]}"#,
    )
    .unwrap();
    assert!(
        verify_effective_systemd_public_auth("com.cryo.hub.test", &ok_state, &restored, false)
            .is_err()
    );

    // 3. Non-empty execution flags rejected.
    std::fs::write(
        &busctl_out,
        r#"{"type":"a(sasasttttuii)","data":[["/opt/cryohub",["/opt/cryohub","daemon","--public"],["ignore-failure"],0,0,0,0,0,0,0]]}"#,
    )
    .unwrap();
    assert!(
        verify_effective_systemd_public_auth("com.cryo.hub.test", &ok_state, &restored, false)
            .is_err()
    );

    // 4. Active DropInPaths rejected even if busctl argv matches.
    std::fs::write(
        &busctl_out,
        r#"{"type":"a(sasasttttuii)","data":[["/opt/cryohub",["/opt/cryohub","daemon","--public"],[],0,0,0,0,0,0,0]]}"#,
    )
    .unwrap();
    let mut with_dropin = ok_state.clone();
    with_dropin.drop_in_paths =
        vec!["/etc/systemd/user/com.cryo.hub.test.service.d/override.conf".into()];
    assert!(verify_effective_systemd_public_auth(
        "com.cryo.hub.test",
        &with_dropin,
        &restored,
        false
    )
    .is_err());
}

#[test]
fn linux_install_fragment_path_mismatch_and_external_units_leave_existing_service_untouched() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let legacy_unit_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&legacy_unit_dir).unwrap();
    let legacy_unit = legacy_unit_dir.join(format!("{label}.service"));
    let legacy_contents = "[Service]\nExecStart=\"/old/cryohub\" \"daemon\"\n";
    std::fs::write(&legacy_unit, legacy_contents).unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case "$*" in
  *" show "*)
    printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={legacy}\nDropInPaths=\nMainPID=9999\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path=/old/cryohub ; argv[]=/old/cryohub daemon ; ignore_errors=no }}\n'
    exit 0
    ;;
  *" daemon-reload"*)
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        legacy = legacy_unit.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let get_all_legacy = mock_busctl_get_all_tail_for_units(&legacy_unit, None);
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"/old/cryohub\",[\"/old/cryohub\",\"daemon\"],[],0,0,0,0,0,0,0]]}}'\n{get_all_legacy}"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let legacy_snap = snapshot("hub", &service_dir).unwrap().unwrap();
    let err = install_transactional(
        "hub",
        &service_dir,
        Path::new("/opt/new/cryohub"),
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&legacy_snap),
        None,
    )
    .unwrap_err();

    assert!(
        format!("{err:#}").contains("FragmentPath") || format!("{err:#}").contains("instead of"),
        "unexpected error: {err:#}"
    );
    assert!(
        is_clean_install_error(&err),
        "pre-activation FragmentPath mismatch must return ServiceInstallCleanError: {err:#}"
    );
    // New primary unit file must have been cleaned up, legacy unit untouched.
    assert!(!xdg_cfg
        .join("systemd/user")
        .join(format!("{label}.service"))
        .exists());
    assert_eq!(
        std::fs::read_to_string(&legacy_unit).unwrap(),
        legacy_contents
    );

    let calls = std::fs::read_to_string(&log_file).unwrap();
    for forbidden in ["enable", "disable", "restart", "try-restart", "stop"] {
        assert!(
            !calls
                .lines()
                .any(|line| line.split_whitespace().any(|w| w == forbidden)),
            "unexpected `{forbidden}` systemctl call on FragmentPath mismatch:\n{calls}"
        );
    }

    // Remove the local legacy file so NO local unit file exists while systemd
    // STILL reports the unit loaded from `/etc/systemd/user`: both snapshot()
    // and install_transactional() MUST refuse instead of shadowing/treating it as absent!
    std::fs::remove_file(&legacy_unit).unwrap();
    let snap_err = snapshot("hub", &service_dir).unwrap_err();
    assert!(format!("{snap_err:#}").contains("already tracks"));
    let inst_ext_err = install_transactional(
        "hub",
        &service_dir,
        Path::new("/opt/new/cryohub"),
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap_err();
    assert!(is_clean_install_error(&inst_ext_err));
    assert!(format!("{inst_ext_err:#}").contains("already tracks"));
}

#[test]
fn linux_install_blocks_dropin_before_activation_and_transactional_failure_skips_restart() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();
    let prev_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\n",
        cur_exe.display()
    );
    std::fs::write(&unit_path, &prev_unit).unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    std::fs::write(&mode_file, "dropin").unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}",
            exe = cur_exe.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "dropin" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=/etc/systemd/user/override.conf\nMainPID=5555\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "fail_enable_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    else
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=5555\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    fi
    exit 0
    ;;
  *" enable "*)
    exit 1
    ;;
  *" stop "*)
    printf 'fail_enable_stopped' > '{mode}'
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        unit = unit_path.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. Active DropInPaths MUST reject install BEFORE activation and return clean error.
    let pre_snap = ServiceSnapshot {
        files: vec![(unit_path.clone(), prev_unit.as_bytes().to_vec())],
        file_modes: vec![0o644],
        file_identities: vec![super::fs::regular_file_identity(&unit_path)],
        unit_file_state: "enabled".into(),
        was_active: true,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: true,
        preserve_shutdown: false,
    };
    let dropin_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&pre_snap),
        None,
    )
    .unwrap_err();
    assert!(is_clean_install_error(&dropin_err));
    assert!(format!("{dropin_err:#}").contains("drop-in"));
    // Round 30 P2-3: pre-existing unsafe drop-in is rejected BEFORE mutating the
    // unit file or calling daemon-reload, so no revert receipt is created and
    // the original file identity on disk is completely untouched!
    assert!(
        partial_install_receipt(&dropin_err).is_none(),
        "pre-write drop-in rejection must not mutate or revert the unit file"
    );
    assert_eq!(
        super::fs::regular_file_identity(&unit_path),
        pre_snap.file_identities[0],
        "pre-existing unsafe drop-in rejection must leave existing unit inode untouched"
    );
    let calls1 = std::fs::read_to_string(&log_file).unwrap();
    assert!(!calls1.lines().any(|l| l
        .split_whitespace()
        .any(|w| w == "daemon-reload" || w == "enable" || w == "restart")));

    // 2. When activation (`enable --now`) fails in `install_transactional`,
    //    internal recovery MUST stop the service and MUST NOT restart the
    //    previous unit (deferring `--public` enforcement to outer rollback).
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "fail_enable").unwrap();
    let act_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&pre_snap),
        None,
    )
    .unwrap_err();
    assert!(!is_clean_install_error(&act_err));
    let calls2 = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        calls2
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "stop")),
        "expected transactional activation failure to stop unit:\n{calls2}"
    );
    assert!(
        !calls2
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "transactional install MUST NOT restart unverified previous unit:\n{calls2}"
    );
}

#[test]
fn linux_restore_snapshot_enforces_public_on_inactive_enabled_and_quarantines_unprovable() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();
    let open_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\n",
        cur_exe.display()
    );

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    std::fs::write(&mode_file, "inactive_enabled").unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}",
            exe = cur_exe.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "inactive_enabled" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "dropin_running" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=/tmp/override.conf\nMainPID=7777\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    fi
    exit 0
    ;;
  *" disable --now "*)
    printf 'quarantined' > '{mode}'
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        unit = unit_path.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. Inactive-but-enabled unit with force_public=true MUST still be patched
    //    to `--public` so a subsequent login starts authenticated!
    std::fs::write(&unit_path, &open_unit).unwrap();
    let snap_inactive = ServiceSnapshot {
        files: vec![(unit_path.clone(), open_unit.as_bytes().to_vec())],
        file_modes: vec![0o644],
        file_identities: vec![super::fs::regular_file_identity(&unit_path)],
        unit_file_state: "enabled".into(),
        was_active: false,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: false,
        preserve_shutdown: false,
    };
    restore_snapshot("hub", &service_dir, Some(&snap_inactive), true).unwrap();
    let restored_text = std::fs::read_to_string(&unit_path).unwrap();
    assert!(
        restored_text.contains("\"--public\""),
        "inactive-enabled unit must be patched with --public when force_public=true: {restored_text}"
    );

    // 2. Active DropInPaths with force_public=true MUST quarantine the unit:
    //    preserve `.cryo-backup`, run `disable --now`, remove active `.service`,
    //    and NEVER re-enable or restart it (blocking auto-start at next login).
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "dropin_running").unwrap();
    let snap_active = ServiceSnapshot {
        files: vec![(unit_path.clone(), open_unit.as_bytes().to_vec())],
        file_modes: vec![0o644],
        file_identities: vec![super::fs::regular_file_identity(&unit_path)],
        unit_file_state: "enabled".into(),
        was_active: true,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: false,
        preserve_shutdown: false,
    };
    let restore_err = restore_snapshot("hub", &service_dir, Some(&snap_active), true).unwrap_err();
    let err_msg = format!("{restore_err:#}");
    assert!(err_msg.contains("Quarantined"), "msg: {err_msg}");
    assert!(err_msg.contains("drop-in"), "msg: {err_msg}");
    assert!(err_msg.contains("tailscale serve status"), "msg: {err_msg}");
    assert!(
        !unit_path.exists(),
        "active .service file must be removed on quarantine so next login cannot auto-start it"
    );
    let backup_prefix = format!("{label}.service.cryo-backup.");
    let backups: Vec<PathBuf> = std::fs::read_dir(&unit_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&backup_prefix))
        })
        .collect();
    assert_eq!(
        backups.len(),
        1,
        "expected exactly one unique .cryo-backup.* file in {}: {backups:?}",
        unit_dir.display()
    );
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), open_unit);
    assert_eq!(
        std::fs::metadata(&backups[0]).unwrap().permissions().mode() & 0o777,
        0o600,
        "quarantine backup must be owner-only 0600"
    );
    let calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        calls.lines().any(|l| l.contains("disable --now")),
        "expected disable --now during quarantine:\n{calls}"
    );
    assert!(
        !calls.lines().any(|l| l
            .split_whitespace()
            .any(|w| w == "enable" || w == "restart")),
        "quarantine must NEVER enable or restart unverified unit:\n{calls}"
    );

    // 3. Symlinked unit (valid AND dangling) rejected before writing by both snapshot() and install().
    let external_target = tmp.path().join("external.service");
    std::fs::write(&external_target, &open_unit).unwrap();
    std::os::unix::fs::symlink(&external_target, &unit_path).unwrap();
    std::fs::write(&mode_file, "inactive_enabled").unwrap();
    assert!(snapshot("hub", &service_dir).is_err());
    let link_err = install_transactional(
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
    assert!(is_clean_install_error(&link_err));
    assert_eq!(
        std::fs::read_to_string(&external_target).unwrap(),
        open_unit
    );
    // Dangling symlink must ALSO be rejected cleanly without writing through it.
    std::fs::remove_file(&external_target).unwrap();
    assert!(snapshot("hub", &service_dir).is_err());
    let dangling_err = install_transactional(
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
    assert!(is_clean_install_error(&dangling_err));
    assert!(!external_target.exists());
}

#[test]
fn parse_launchctl_print_path_symlink_check_and_unique_quarantine_backup() {
    use std::os::unix::fs::PermissionsExt;

    let sample = "\
gui/501/com.cryo.hub.test = {
\tactive count = 1
\tsub = {
\t\tpath = /nested/ignored.plist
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
    assert_eq!(
        parse_launchctl_print_path("gui/501/x = {\n\tsub = {\n\t\tpath = /nested\n\t}\n}\n"),
        None
    );

    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("absent.service");
    assert!(!ensure_path_not_symlink(&missing, "unit").unwrap());

    let regular = tmp.path().join("com.cryo.hub.test.service");
    std::fs::write(&regular, b"v1").unwrap();
    assert!(ensure_path_not_symlink(&regular, "unit").unwrap());

    let valid_link = tmp.path().join("valid.service");
    std::os::unix::fs::symlink(&regular, &valid_link).unwrap();
    assert!(ensure_path_not_symlink(&valid_link, "unit").is_err());

    let dangling_link = tmp.path().join("dangling.service");
    std::os::unix::fs::symlink(tmp.path().join("nonexistent"), &dangling_link).unwrap();
    assert!(ensure_path_not_symlink(&dangling_link, "unit").is_err());

    // Repeated quarantine backups MUST create distinct 0600 files without clobbering.
    let b1 = write_unique_quarantine_backup(&regular, b"first-copy").unwrap();
    let b2 = write_unique_quarantine_backup(&regular, b"second-copy").unwrap();
    assert_ne!(b1, b2);
    assert_eq!(std::fs::read(&b1).unwrap(), b"first-copy");
    assert_eq!(std::fs::read(&b2).unwrap(), b"second-copy");
    assert_eq!(
        std::fs::metadata(&b1).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&b2).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn verify_systemd_policy_only_dropins_allowed_non_policy_and_missing_busctl_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    // Isolated subprocess branch for P3-2: verifies missing-`busctl` behavior
    // with an empty PATH without ever mutating the parent test runner's PATH
    // while unrelated parallel tests spawn commands like `true`.
    if std::env::var_os("CRYO_SUBPROC_MISSING_BUSCTL").is_some() {
        let tmp = tempfile::tempdir().unwrap();
        let unit_path = tmp.path().join("com.cryo.hub.policy.service");
        let unit_bytes = b"[Service]\nExecStart=\"/opt/cryohub\" \"daemon\" \"--public\"\n";
        std::fs::write(&unit_path, unit_bytes).unwrap();
        let fedora_dropin = tmp.path().join("10-timeout-abort.conf");
        std::fs::write(&fedora_dropin, "[Service]\nTimeoutStopFailureMode=abort\n").unwrap();
        let expected = vec![
            "/opt/cryohub".to_string(),
            "daemon".to_string(),
            "--public".to_string(),
        ];
        let restored = vec![(
            unit_path.clone(),
            unit_bytes.to_vec(),
            Some(expected.clone()),
        )];
        let base_state = SystemdUnitState {
            load_state: "loaded".into(),
            active_state: "active".into(),
            unit_file_state: "enabled".into(),
            fragment_path: Some(unit_path.display().to_string()),
            drop_in_paths: vec![fedora_dropin.display().to_string()],
            exec_start_lines: vec![
                "{ path=/opt/cryohub ; argv[]=/opt/cryohub daemon --public ; ignore_errors=no }"
                    .into(),
            ],
            main_pid: 1234,
            control_group: Some("/user.slice/com.cryo.hub.policy.service".into()),
            tasks_current: TasksCurrentState::Count(1),
            need_daemon_reload: false,
        };
        let stub_dir = std::path::PathBuf::from(
            std::env::var_os("CRYO_SUBPROC_STUB_DIR").expect("child stub dir env"),
        );
        let stub_systemctl = stub_dir.join("systemctl");
        std::fs::write(
            &stub_systemctl,
            format!(
                "#!/bin/sh\nprintf 'LoadState=loaded\\nActiveState=active\\nUnitFileState=enabled\\nFragmentPath={}\\nDropInPaths={}\\nMainPID=1234\\nControlGroup=/user.slice/com.cryo.hub.policy.service\\nTasksCurrent=1\\nNeedDaemonReload=no\\n'\n",
                unit_path.display(),
                fedora_dropin.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let missing_err = verify_effective_systemd_public_auth(
            "com.cryo.hub.policy",
            &base_state,
            &restored,
            false,
        )
        .unwrap_err();
        assert!(
            format!("{missing_err:#}").contains("busctl"),
            "missing busctl must fail closed on structured proof: {missing_err:#}"
        );
        // Round 30 P3-2: standalone verification ALSO fails closed without busctl.
        let standalone_missing_err = verify_effective_systemd_command(
            "com.cryo.hub.policy",
            &base_state,
            &unit_path,
            unit_bytes,
            &expected,
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            format!("{standalone_missing_err:#}").contains("busctl"),
            "standalone verify_effective_systemd_command must also fail closed without busctl: {standalone_missing_err:#}"
        );
        // Round 30 P2-1 + P3-2: BOTH `install_transactional` AND standalone `install`
        // over a working installation MUST preflight `busctl` and fail closed BEFORE
        // writing any unit file or running `daemon-reload`!
        let home = tmp.path().join("home-nobusctl");
        let xdg_cfg = tmp.path().join("xdg-nobusctl");
        let svc_dir = tmp.path().join("svc-nobusctl");
        let udir = xdg_cfg.join("systemd/user");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&udir).unwrap();
        std::fs::create_dir_all(&svc_dir).unwrap();
        let lbl = service_label("hub", &svc_dir);
        let upath = udir.join(format!("{lbl}.service"));
        let working_unit = format!(
            "[Service]\nExecStart=\"/opt/cryohub\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
            xdg_cfg.display()
        );
        std::fs::write(&upath, &working_unit).unwrap();
        let orig_id = regular_file_identity(&upath).unwrap();
        let slog = tmp.path().join("nobusctl-systemctl.log");
        std::fs::write(
            &stub_systemctl,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in\n  *\" show \"*)\n    printf 'LoadState=loaded\\nActiveState=active\\nUnitFileState=enabled\\nFragmentPath={}\\nDropInPaths=\\nMainPID=1234\\nControlGroup=/user.slice/test.service\\nTasksCurrent=1\\nNeedDaemonReload=no\\n'\n    exit 0\n    ;;\n  *) exit 0 ;;\nesac\n",
                slog.display(),
                upath.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _env_child = crate::test_support::EnvVarGuard::set_paths(&[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ]);
        // Round 44 P2-3: `snapshot()` itself now fails closed when `busctl` is
        // missing so `cryohub setup` rejects the host before any mutation.
        let snap_err = snapshot("hub", &svc_dir).unwrap_err();
        assert!(
            format!("{snap_err:#}").contains("busctl"),
            "Round 44 P2-3: snapshot() without busctl must fail closed before setup mutations: {snap_err:#}"
        );
        // Also verify `install_transactional()` retains its installation-time
        // recheck (e.g., if `busctl` disappeared after snapshot capture).
        let snap = ServiceSnapshot {
            files: vec![(upath.clone(), working_unit.as_bytes().to_vec())],
            file_modes: vec![0o644],
            file_identities: vec![Some(orig_id)],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        std::fs::write(&slog, "").unwrap();
        let tx_err = install_transactional(
            "hub",
            &svc_dir,
            Path::new("/opt/cryohub"),
            &["daemon", "--public"],
            &svc_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        assert!(
            is_clean_install_error(&tx_err) && format!("{tx_err:#}").contains("busctl"),
            "P2-1: missing busctl must fail cleanly BEFORE mutating working installation: {tx_err:#}"
        );
        assert_eq!(regular_file_identity(&upath), Some(orig_id));
        assert_eq!(std::fs::read_to_string(&upath).unwrap(), working_unit);
        let st_err = install(
            "hub",
            &svc_dir,
            Path::new("/opt/cryohub"),
            &["daemon", "--public"],
            &svc_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{st_err:#}").contains("busctl"),
            "P3-2: standalone install without busctl must fail closed before mutation: {st_err:#}"
        );
        assert_eq!(regular_file_identity(&upath), Some(orig_id));
        let calls = std::fs::read_to_string(&slog).unwrap();
        assert!(
            !calls.lines().any(|l| l
                .split_whitespace()
                .any(|w| w == "daemon-reload" || w == "enable" || w == "disable" || w == "stop")),
            "missing busctl preflight must NOT run daemon-reload/enable/disable/stop:\n{calls}"
        );
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let stub_bin = tmp.path().join("stub-bin");
    std::fs::create_dir_all(&stub_bin).unwrap();
    let unit_path = tmp.path().join("com.cryo.hub.policy.service");
    let unit_bytes = b"[Service]\nExecStart=\"/opt/cryohub\" \"daemon\" \"--public\"\n";
    std::fs::write(&unit_path, unit_bytes).unwrap();

    // Real Fedora `/usr/lib/systemd/user/service.d/10-timeout-abort.conf` policy drop-in (P2-1).
    let benign_dropin = tmp.path().join("10-timeout-abort.conf");
    std::fs::write(
        &benign_dropin,
        "# Real Fedora user-service default\n[Service]\nTimeoutStopSec=45s\nTimeoutStopFailureMode=abort\nManagedOOMMemoryPressure=kill\n",
    )
    .unwrap();

    // Non-policy drop-in overriding Environment (unsafe).
    let env_dropin = tmp.path().join("20-env-override.conf");
    std::fs::write(
        &env_dropin,
        "[Service]\nEnvironment=\"XDG_CONFIG_HOME=/tmp/attacker\"\n",
    )
    .unwrap();

    // Line continuation drop-in (unsafe).
    let cont_dropin = tmp.path().join("30-continuation.conf");
    std::fs::write(&cont_dropin, "[Service]\nTimeoutStopSec=45s \\\n  10s\n").unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let print_all = mock_busctl_print_get_all_snippet();
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"/opt/cryohub\",[\"/opt/cryohub\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n__env_arr='[]'\n{print_all}"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let stub_systemctl = stub_bin.join("systemctl");
    std::fs::write(
        &stub_systemctl,
        format!(
            "#!/bin/sh\nprintf 'LoadState=loaded\\nActiveState=active\\nUnitFileState=enabled\\nFragmentPath={}\\nDropInPaths={}\\nMainPID=1234\\nControlGroup=/user.slice/com.cryo.hub.test.service\\nTasksCurrent=1\\nNeedDaemonReload=no\\n'\n",
            unit_path.display(),
            benign_dropin.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let expected = vec![
        "/opt/cryohub".to_string(),
        "daemon".to_string(),
        "--public".to_string(),
    ];
    let restored = vec![(
        unit_path.clone(),
        unit_bytes.to_vec(),
        Some(expected.clone()),
    )];
    let base_state = SystemdUnitState {
        load_state: "loaded".into(),
        active_state: "active".into(),
        unit_file_state: "enabled".into(),
        fragment_path: Some(unit_path.display().to_string()),
        drop_in_paths: vec![benign_dropin.display().to_string()],
        exec_start_lines: vec![
            "{ path=/opt/cryohub ; argv[]=/opt/cryohub daemon --public ; ignore_errors=no }".into(),
        ],
        main_pid: 1234,
        control_group: Some("/user.slice/com.cryo.hub.test.service".into()),
        tasks_current: TasksCurrentState::Count(1),
        need_daemon_reload: false,
    };

    {
        let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(&stub_bin, &[]);

        // 1. Real Fedora `TimeoutStopFailureMode=abort` drop-in is accepted!
        verify_effective_systemd_public_auth("com.cryo.hub.policy", &base_state, &restored, false)
            .expect("real Fedora TimeoutStopFailureMode=abort drop-in must be accepted");

        // 2. Non-policy Environment drop-in MUST be rejected!
        let mut with_env = base_state.clone();
        with_env
            .drop_in_paths
            .push(env_dropin.display().to_string());
        let env_err = verify_effective_systemd_public_auth(
            "com.cryo.hub.policy",
            &with_env,
            &restored,
            false,
        )
        .unwrap_err();
        assert!(
            format!("{env_err:#}").contains("non-policy directive 'Environment'"),
            "unexpected error: {env_err:#}"
        );

        // 3. Shutdown-policy overrides that can defeat containment MUST be rejected (P1-5)!
        for (name, content) in [
            ("killmode.conf", "[Service]\nKillMode=none\n"),
            ("sendsigkill.conf", "[Service]\nSendSIGKILL=no\n"),
            ("killsig.conf", "[Service]\nKillSignal=SIGCONT\n"),
            ("finalkillsig.conf", "[Service]\nFinalKillSignal=SIGINT\n"),
            ("badmode.conf", "[Service]\nTimeoutStopFailureMode=ignore\n"),
        ] {
            let p = tmp.path().join(name);
            std::fs::write(&p, content).unwrap();
            let mut st = base_state.clone();
            st.drop_in_paths = vec![p.display().to_string()];
            assert!(
                verify_effective_systemd_public_auth("com.cryo.hub.policy", &st, &restored, false)
                    .is_err(),
                "drop-in `{name}` ({content:?}) must be rejected"
            );
        }

        // 4. Line continuation drop-in MUST be rejected!
        let mut with_cont = base_state.clone();
        with_cont.drop_in_paths = vec![cont_dropin.display().to_string()];
        assert!(verify_effective_systemd_public_auth(
            "com.cryo.hub.policy",
            &with_cont,
            &restored,
            false,
        )
        .is_err());
    }

    // 5. Run the missing-`busctl` check in an isolated child process with empty PATH (P3-2).
    // Hold `EnvVarGuard::hold()` across `spawn()` so parallel tests mutating process-global
    // `XDG_*` / `HOME` vars cannot leak transient invalid values into the child environment.
    let empty_path_dir = tmp.path().join("no-busctl");
    std::fs::create_dir_all(&empty_path_dir).unwrap();
    let cur_exe = std::env::current_exe().unwrap();
    let child = {
        let _env_guard = crate::test_support::EnvVarGuard::hold();
        std::process::Command::new(cur_exe)
            .args([
                "--exact",
                "service::linux_tests::verify_systemd_policy_only_dropins_allowed_non_policy_and_missing_busctl_fail_closed",
            ])
            .env("PATH", &empty_path_dir)
            .env("CRYO_SUBPROC_STUB_DIR", &empty_path_dir)
            .env("CRYO_SUBPROC_MISSING_BUSCTL", "1")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "isolated missing-busctl child test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn linux_provenance_rejects_external_fragment_even_when_stale_local_unit_coexists() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let local_unit = unit_dir.join(format!("{label}.service"));
    let local_orig = "[Service]\nExecStart=\"/old/local/cryohub\" \"daemon\"\n";
    std::fs::write(&local_unit, local_orig).unwrap();

    let external_unit = tmp.path().join("etc-external.service");
    std::fs::write(
        &external_unit,
        "[Service]\nExecStart=\"/usr/bin/cryohub\" \"daemon\"\n",
    )
    .unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let stub_systemctl = stub_bin.join("systemctl");
    std::fs::write(
        &stub_systemctl,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case "$*" in
  *" show "*)
    printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={ext}\nDropInPaths=\nMainPID=4242\nControlGroup=/user.slice/ext.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path=/usr/bin/cryohub ; argv[]=/usr/bin/cryohub daemon ; ignore_errors=no }}\n'
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
            log = log_file.display(),
            ext = external_unit.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let snap_err = snapshot("hub", &service_dir).unwrap_err();
    assert!(
        format!("{snap_err:#}").contains("external FragmentPath"),
        "snapshot must reject external FragmentPath even when stale local file exists: {snap_err:#}"
    );
    let inst_err = install_transactional(
        "hub",
        &service_dir,
        Path::new("/opt/new/cryohub"),
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        None,
    )
    .unwrap_err();
    assert!(is_clean_install_error(&inst_err));
    assert!(format!("{inst_err:#}").contains("external FragmentPath"));
    // P2-5: restart() and uninstall() MUST also enforce provenance before
    // operating on a stale local unit when systemd resolves an external FragmentPath!
    let restart_err = restart("hub", &service_dir).unwrap_err();
    assert!(
        format!("{restart_err:#}").contains("external FragmentPath"),
        "restart must reject external FragmentPath: {restart_err:#}"
    );
    let uninstall_err = uninstall("hub", &service_dir).unwrap_err();
    assert!(
        format!("{uninstall_err:#}").contains("external FragmentPath"),
        "uninstall must reject external FragmentPath: {uninstall_err:#}"
    );
    assert_eq!(std::fs::read_to_string(&local_unit).unwrap(), local_orig);
    let calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls.lines().any(|l| l.split_whitespace().any(|w| matches!(
            w,
            "enable" | "disable" | "restart" | "stop" | "daemon-reload"
        )))
    );
}

#[test]
fn linux_quarantine_still_disables_on_backup_error_and_handles_restore_daemon_reload_failure() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();
    let open_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\n",
        cur_exe.display()
    );
    let unprovable_unit = "[Service]\nExecStart=\"/usr/bin/custom-wrapper\" \"daemon\"\n";

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");

    let stub_systemctl = stub_bin.join("systemctl");
    std::fs::write(
        &stub_systemctl,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" daemon-reload"*)
    if [ "$mode" = "fail_reload" ]; then
      exit 1
    fi
    exit 0
    ;;
  *" disable --now "*)
    printf 'contained' > '{mode}'
    exit 0
    ;;
  *" show "*)
    if [ "$mode" = "contained" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    else
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8888\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
            log = log_file.display(),
            mode = mode_file.display(),
            unit = unit_path.display(),
            exe = cur_exe.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. Restore-time `daemon-reload` failure under `force_public = true` MUST
    //    route through quarantine: create `.cryo-backup.*`, run `disable --now`,
    //    and remove active `.service` so it cannot auto-start unverified!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "fail_reload").unwrap();
    let snap_open = ServiceSnapshot {
        files: vec![(unit_path.clone(), open_unit.as_bytes().to_vec())],
        file_modes: vec![0o644],
        file_identities: vec![super::fs::regular_file_identity(&unit_path)],
        unit_file_state: "enabled".into(),
        was_active: true,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: false,
        preserve_shutdown: false,
    };
    let reload_err = restore_snapshot("hub", &service_dir, Some(&snap_open), true).unwrap_err();
    let reload_msg = format!("{reload_err:#}");
    assert!(
        reload_msg.contains("Quarantined") && reload_msg.contains("daemon-reload"),
        "expected quarantine after restore daemon-reload failure, got: {reload_msg}"
    );
    assert!(!unit_path.exists());
    let calls1 = std::fs::read_to_string(&log_file).unwrap();
    assert!(calls1.lines().any(|l| l.contains("disable --now")));
    assert!(!calls1.lines().any(|l| l
        .split_whitespace()
        .any(|w| w == "enable" || w == "restart")));

    // 2. P2-2: When primary unit dir is read-only (0o555) AND the on-disk file
    //    was already replaced by a newer definition from this transaction,
    //    quarantine saves the ORIGINAL snapshot to `$XDG_STATE_HOME/cryo/quarantine-backups` (0600);
    //    and when BOTH primary AND fallback dirs are read-only, quarantine STILL
    //    runs `disable --now` and honestly warns on-disk holds a replacement!
    if unsafe { libc::geteuid() } != 0 {
        let replacement_unit =
            "[Service]\nExecStart=\"/opt/new/cryohub\" \"daemon\" \"--public\"\n";

        // 2a. Primary dir read-only, fallback XDG_STATE_HOME writable -> original saved in fallback!
        let state_writable = tmp.path().join("state-writable");
        std::fs::create_dir_all(&state_writable).unwrap();
        std::fs::set_permissions(&state_writable, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&unit_path, replacement_unit).unwrap();
        let tx_receipt_a = ServiceInstallReceipt {
            unit_path: Some(unit_path.clone()),
            file_id: super::fs::regular_file_identity(&unit_path),
            file_bytes: Some(replacement_unit.as_bytes().to_vec()),
            ..Default::default()
        };
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "active").unwrap();
        std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let snap_ro = ServiceSnapshot {
            files: vec![(unit_path.clone(), unprovable_unit.as_bytes().to_vec())],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        let fb_err = {
            drop(_env);
            let _env_fb = crate::test_support::EnvVarGuard::prepend_path_and_set(
                &stub_bin,
                &[
                    ("HOME", home.as_path()),
                    ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
                    ("XDG_STATE_HOME", state_writable.as_path()),
                ],
            );
            restore_snapshot_with_receipt(
                "hub",
                &service_dir,
                Some(&snap_ro),
                Some(&tx_receipt_a),
                true,
                None,
            )
            .unwrap_err()
        };
        std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fb_dir = state_writable.join("cryo/quarantine-backups");
        let fb_files: Vec<PathBuf> = std::fs::read_dir(&fb_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(
            fb_files.len(),
            1,
            "expected original snapshot saved to fallback quarantine dir: {fb_err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&fb_files[0]).unwrap(),
            unprovable_unit,
            "fallback backup must preserve the ORIGINAL snapshot bytes, not the replacement"
        );
        assert_eq!(
            std::fs::metadata(&fb_files[0])
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // 2b. BOTH primary unit dir AND fallback state dir read-only ->
        //     containment STILL runs, active file not deleted, and error
        //     truthfully reports on-disk file is a replacement definition!
        let state_ro = tmp.path().join("state-ro");
        std::fs::create_dir_all(&state_ro).unwrap();
        std::fs::write(&unit_path, replacement_unit).unwrap();
        let tx_receipt_b = ServiceInstallReceipt {
            unit_path: Some(unit_path.clone()),
            file_id: super::fs::regular_file_identity(&unit_path),
            file_bytes: Some(replacement_unit.as_bytes().to_vec()),
            ..Default::default()
        };
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "active").unwrap();
        std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(&state_ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        let ro_err = {
            let _env_ro = crate::test_support::EnvVarGuard::prepend_path_and_set(
                &stub_bin,
                &[
                    ("HOME", home.as_path()),
                    ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
                    ("XDG_STATE_HOME", state_ro.as_path()),
                ],
            );
            restore_snapshot_with_receipt(
                "hub",
                &service_dir,
                Some(&snap_ro),
                Some(&tx_receipt_b),
                true,
                None,
            )
            .unwrap_err()
        };
        std::fs::set_permissions(&state_ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let ro_msg = format!("{ro_err:#}");
        assert!(
            ro_msg.contains("replacement definition")
                && !ro_msg.contains("original unit file preserved in place")
                && ro_msg.contains("tailscale serve status"),
            "must honestly warn when backup fails after replacement, got: {ro_msg}"
        );
        let calls2 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls2.lines().any(|l| l.contains("disable --now")),
            "quarantine MUST still run disable --now even when both backup dirs fail:\n{calls2}"
        );
        assert!(
            unit_path.exists(),
            "active unit file must not be deleted when backup failed"
        );

        // 3. Round 13 P1-4: Symlink substituted at unit_path before rollback MUST NOT be
        //    followed OR mutated (`disable --now` refused because non-following provenance
        //    cannot verify ownership of a symlinked unit file; backup preserved).
        let decoy = tmp.path().join("decoy-target.txt");
        std::fs::write(&decoy, "do-not-overwrite").unwrap();
        std::fs::remove_file(&unit_path).unwrap();
        std::os::unix::fs::symlink(&decoy, &unit_path).unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "active").unwrap();
        let sym_err = {
            let _env_sym = crate::test_support::EnvVarGuard::prepend_path_and_set(
                &stub_bin,
                &[
                    ("HOME", home.as_path()),
                    ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
                    ("XDG_STATE_HOME", state_writable.as_path()),
                ],
            );
            restore_snapshot("hub", &service_dir, Some(&snap_open), true).unwrap_err()
        };
        assert_eq!(
            std::fs::read_to_string(&decoy).unwrap(),
            "do-not-overwrite",
            "restore_snapshot MUST NOT write through a substituted symlink!"
        );
        let sym_msg = format!("{sym_err:#}");
        assert!(
            sym_msg.contains("Refusing to stop, disable, or overwrite")
                && sym_msg.contains("symlink"),
            "expected non-following provenance refusal on substituted symlink, got: {sym_msg}"
        );
        let calls3 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls3
                .lines()
                .any(|l| l.contains("disable") || l.contains("stop")),
            "unverified symlinked unit must NOT receive stop/disable commands:\n{calls3}"
        );
    }
}

#[test]
fn round12_service_snapshot_bind_overrides_modes_fifos_fallback_dir_and_tasks_current() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();

    // 1. P1-2 (Round 12 + Round 13) + Round 14 P1-1 / P3-3:
    //    ServiceSnapshot::effective_bind_overrides verifies executable identity
    //    against current_exe AND requires an explicit, absolute XDG_CONFIG_HOME
    //    matching the CLI config dir (rejecting omitted/legacy or relative roots).
    let cur_exe = std::env::current_exe().unwrap();
    let other_exe = tmp.path().join("other-bin");
    std::fs::write(&other_exe, b"other").unwrap();
    {
        let _env_lock = crate::test_support::EnvVarGuard::hold();
        let abs_cfg_root = crate::hub::paths::resolved_config_root().unwrap();
        let xdg_env_line = format!(
            "Environment=\"XDG_CONFIG_HOME={}\"\n",
            abs_cfg_root.display()
        );
        let snap_override = ServiceSnapshot {
            files: vec![(
                tmp.path().join("a.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\" \"--host\" \"127.0.0.2\" \"--port=9001\"\n{xdg_env_line}",
                    cur_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o600],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(
            snap_override.effective_bind_overrides(),
            Some((Some("127.0.0.2".to_string()), Some(9001)))
        );

        // Round 14 P1-1: Legacy unit omitting XDG_CONFIG_HOME (even when default)
        // AND unit with relative XDG_CONFIG_HOME MUST return None!
        let snap_omitted_xdg = ServiceSnapshot {
            files: vec![(
                tmp.path().join("legacy-no-xdg.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\" \"--port=9001\"\n",
                    cur_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(
            snap_omitted_xdg.effective_bind_overrides(),
            None,
            "legacy unit omitting XDG_CONFIG_HOME must be treated as uncertain"
        );
        let snap_rel_xdg = ServiceSnapshot {
            files: vec![(
                tmp.path().join("rel-xdg.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\" \"--port=9001\"\nEnvironment=\"XDG_CONFIG_HOME=relative/cfg\"\n",
                    cur_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(
            snap_rel_xdg.effective_bind_overrides(),
            None,
            "relative XDG_CONFIG_HOME must be treated as uncertain"
        );

        // Round 13 P1-2: Different executable path MUST return None!
        let snap_wrong_exe = ServiceSnapshot {
            files: vec![(
                tmp.path().join("wrong-exe.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\" \"--port=9001\"\n{xdg_env_line}",
                    other_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(snap_wrong_exe.effective_bind_overrides(), None);

        let snap_wrapper = ServiceSnapshot {
            files: vec![(
                tmp.path().join("w.service"),
                b"[Service]\nExecStart=/bin/sh -c \"cryohub daemon\"\n".to_vec(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(snap_wrapper.effective_bind_overrides(), None);

        let snap_other_xdg = ServiceSnapshot {
            files: vec![(
                tmp.path().join("x.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME=/nonexistent/other-dir\"\n",
                    cur_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(snap_other_xdg.effective_bind_overrides(), None);

        let snap_env_file = ServiceSnapshot {
            files: vec![(
                tmp.path().join("e.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironmentFile=/etc/cryo.env\n",
                    cur_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(snap_env_file.effective_bind_overrides(), None);

        let mut snap_dropins = snap_override.clone();
        snap_dropins.has_unverified_drop_ins = true;
        assert_eq!(snap_dropins.effective_bind_overrides(), None);

        // Also exercise macOS plist extraction (P1-2 + Round 14 P1-1) on Linux CI.
        let plist_ok = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{}</string>\n\
    <string>daemon</string>\n\
    <string>--port</string>\n\
    <string>9005</string>\n\
  </array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{}</string></dict>\n\
</dict></plist>",
            cur_exe.display(),
            abs_cfg_root.display()
        );
        let plist_args = extract_launchd_plist_program_args(plist_ok.as_bytes()).unwrap();
        assert_eq!(
            extract_daemon_bind_overrides(&plist_args, &cur_exe),
            Some((None, Some(9005)))
        );
        assert_eq!(extract_daemon_bind_overrides(&plist_args, &other_exe), None);
        let plist_env = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{}</string>\n\
    <string>daemon</string>\n\
  </array>\n\
  <key>EnvironmentVariables</key>\n\
  <dict>\n\
    <key>XDG_CONFIG_HOME</key>\n\
    <string>/nonexistent/other-cfg</string>\n\
  </dict>\n\
</dict></plist>",
            cur_exe.display()
        );
        assert!(extract_launchd_plist_program_args(plist_env.as_bytes()).is_none());
    }

    // Round 13 P1-2 + Round 14 P1-1: Unit WITHOUT XDG_CONFIG_HOME when CLI uses custom XDG_CONFIG_HOME MUST return None!
    {
        let custom_cli_xdg = tmp.path().join("cli-custom-xdg");
        std::fs::create_dir_all(&custom_cli_xdg).unwrap();
        let _xdg_guard = crate::test_support::EnvVarGuard::set_paths(&[(
            "XDG_CONFIG_HOME",
            custom_cli_xdg.as_path(),
        )]);
        let snap_missing_xdg = ServiceSnapshot {
            files: vec![(
                tmp.path().join("no-xdg.service"),
                format!(
                    "[Service]\nExecStart=\"{}\" \"daemon\" \"--port=9001\"\n",
                    cur_exe.display()
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert_eq!(
            snap_missing_xdg.effective_bind_overrides(),
            None,
            "unit omitting XDG_CONFIG_HOME while CLI sets custom XDG_CONFIG_HOME must return None"
        );
    }

    // 2. P2-10: FIFO at unit path is rejected immediately without hanging!
    let fifo = tmp.path().join("hang.service");
    let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    assert!(read_regular_file_bounded_no_follow(&fifo, "systemd unit").is_err());
    assert!(ensure_regular_or_absent(&fifo, "systemd unit").is_err());

    // 3. P2-8: Atomic write preserves explicit 0600 mode (never widens to 0644).
    let priv_unit = tmp.path().join("private.service");
    write_file_atomic_no_follow_with_mode(&priv_unit, b"secret-env", Some(0o600)).unwrap();
    assert_eq!(
        std::fs::metadata(&priv_unit).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (read_b, read_m) = read_regular_file_bounded_no_follow(&priv_unit, "systemd unit")
        .unwrap()
        .unwrap();
    assert_eq!(read_b, b"secret-env");
    assert_eq!(read_m & 0o777, 0o600);

    // 4. P3-2: honest_quarantine_backup_summary distinguishes missing, symlink,
    //    and confirmed replacement.
    let missing = tmp.path().join("does-not-exist.service");
    let link = tmp.path().join("link.service");
    std::os::unix::fs::symlink(&priv_unit, &link).unwrap();
    assert!(
        honest_quarantine_backup_summary(&[(missing, b"orig".to_vec())], &[None])
            .contains("is currently missing")
    );
    assert!(
        honest_quarantine_backup_summary(&[(link, b"orig".to_vec())], &[None])
            .contains("could not be verified")
    );
    assert!(honest_quarantine_backup_summary(
        &[(priv_unit.clone(), b"different".to_vec())],
        &[None]
    )
    .contains("replacement definition"));

    // 5. P2-9: Symlinked fallback backup directory is rejected (never chmods or writes through it).
    if unsafe { libc::geteuid() } != 0 {
        let ro_dir = tmp.path().join("ro-unit-dir");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let ro_unit = ro_dir.join("unit.service");
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let real_target = tmp.path().join("unrelated-target");
        std::fs::create_dir_all(&real_target).unwrap();
        std::fs::set_permissions(&real_target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state_home = tmp.path().join("state-home");
        std::fs::create_dir_all(state_home.join("cryo")).unwrap();
        std::fs::set_permissions(&state_home, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            state_home.join("cryo"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        std::os::unix::fs::symlink(&real_target, state_home.join("cryo/quarantine-backups"))
            .unwrap();

        let err = {
            let _env = crate::test_support::EnvVarGuard::set_paths(&[(
                "XDG_STATE_HOME",
                state_home.as_path(),
            )]);
            write_unique_quarantine_backup_with_fallback(&ro_unit, b"orig").unwrap_err()
        };
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            format!("{err:#}").contains("symlink"),
            "symlinked fallback backup dir must be rejected: {err:#}"
        );
        assert_eq!(
            std::fs::metadata(&real_target)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "must NOT chmod unrelated target directory through symlink"
        );
    }

    // 6. P2-12 + Round 13 P2-3: Inactive unit with MainPID=0 requires EITHER
    //    TasksCurrent=Count(0) OR torn-down ControlGroup + TasksCurrent=NotSet!
    let leftover_tasks = SystemdUnitState {
        load_state: "loaded".into(),
        active_state: "inactive".into(),
        unit_file_state: "disabled".into(),
        fragment_path: Some(priv_unit.display().to_string()),
        drop_in_paths: Vec::new(),
        exec_start_lines: Vec::new(),
        main_pid: 0,
        control_group: Some("/user.slice/com.cryo.hub.test.service".into()),
        tasks_current: TasksCurrentState::Count(2),
        need_daemon_reload: false,
    };
    assert!(
        !leftover_tasks.is_confirmed_stopped(),
        "TasksCurrent=2 must fail is_confirmed_stopped even when ActiveState=inactive and MainPID=0"
    );
    let live_cgroup_not_set = SystemdUnitState {
        control_group: Some("/user.slice/com.cryo.hub.test.service".into()),
        tasks_current: TasksCurrentState::NotSet,
        ..leftover_tasks.clone()
    };
    assert!(
        !live_cgroup_not_set.is_confirmed_stopped(),
        "non-empty ControlGroup with TasksCurrent=[not set] must fail closed"
    );
    let torn_down_cgroup_not_set = SystemdUnitState {
        control_group: None,
        tasks_current: TasksCurrentState::NotSet,
        ..leftover_tasks.clone()
    };
    assert!(torn_down_cgroup_not_set.is_confirmed_stopped());
    let fully_stopped = SystemdUnitState {
        tasks_current: TasksCurrentState::Count(0),
        ..leftover_tasks
    };
    assert!(fully_stopped.is_confirmed_stopped());
}

#[test]
fn round12_linux_restore_protects_foreign_units_empty_fragment_modes_and_unconfirmed_removal() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let service_dir = tmp.path().join("hub");
    let stub_bin = tmp.path().join("bin");
    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();

    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let foreign_path = tmp.path().join("foreign-etc-unit.service");
    std::fs::write(&foreign_path, "[Service]\nExecStart=/usr/bin/other\n").unwrap();

    let cur_exe = std::env::current_exe().unwrap();
    let open_unit = format!(
        "[Unit]\nDescription=Test\n\n[Service]\nExecStart=\"{}\" \"daemon\"\n",
        cur_exe.display()
    );
    let public_argv = format!(
        "{{ path={} ; argv[]={} daemon --public ; ignore_errors=no }}",
        cur_exe.display(),
        cur_exe.display()
    );

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode=$(cat "{mode}" 2>/dev/null || echo "normal")
if [ "$2" = "show" ] || [ "$3" = "show" ]; then
  if [ "$mode" = "foreign" ]; then
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={foreign}"
    echo "DropInPaths="
    echo "MainPID=7777"
    echo "ControlGroup=/user.slice/foreign.service"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
  fi
  if [ "$mode" = "empty_fragment_active" ]; then
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath="
    echo "DropInPaths="
    echo "MainPID=7777"
    echo "ControlGroup=/user.slice/empty.service"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
  fi
  if [ "$mode" = "still_active_no_file" ]; then
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=8888"
    echo "ControlGroup=/user.slice/active.service"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
  fi
  echo "LoadState=loaded"
  echo "ActiveState=active"
  echo "UnitFileState=enabled"
  echo "FragmentPath={unit}"
  echo "DropInPaths="
  echo "ExecStart={pub_argv}"
  echo "MainPID=1234"
  echo "ControlGroup=/user.slice/normal.service"
  echo "TasksCurrent=1"
  echo "NeedDaemonReload=no"
  exit 0
fi
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        foreign = foreign_path.display(),
        unit = unit_path.display(),
        pub_argv = public_argv,
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    let busctl_script = format!(
        "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}",
        exe = cur_exe.display()
    );
    std::fs::write(&stub_busctl, busctl_script).unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. P1-4: Foreign FragmentPath during restore_snapshot(force_public=true)
    //    MUST NOT run stop/disable/kill against the foreign unit and MUST save
    //    the original snapshot backup!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "foreign").unwrap();
    let mut snap_private = ServiceSnapshot {
        files: vec![(unit_path.clone(), open_unit.as_bytes().to_vec())],
        file_modes: vec![0o600],
        file_identities: vec![super::fs::regular_file_identity(&unit_path)],
        unit_file_state: "enabled".into(),
        was_active: true,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: false,
        preserve_shutdown: false,
    };
    let foreign_err = restore_snapshot("hub", &service_dir, Some(&snap_private), true).unwrap_err();
    let foreign_msg = format!("{foreign_err:#}");
    assert!(
        foreign_msg.contains("Refusing to stop, disable, or overwrite")
            && foreign_msg.contains("external FragmentPath"),
        "expected provenance refusal without mutating foreign unit, got: {foreign_msg}"
    );
    let foreign_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !foreign_calls.lines().any(|l| l.contains("disable")
            || l.contains("stop")
            || l.contains("kill")
            || l.contains("restart")),
        "MUST NEVER stop/disable/kill/restart a foreign unit:\n{foreign_calls}"
    );
    assert!(
        foreign_path.exists(),
        "foreign unit file must remain untouched"
    );

    // 2. P2-7: Active unit with empty FragmentPath MUST be rejected by snapshot().
    std::fs::write(&mode_file, "empty_fragment_active").unwrap();
    let empty_frag_err = snapshot("hub", &service_dir).unwrap_err();
    assert!(
        format!("{empty_frag_err:#}").contains("no FragmentPath"),
        "active unit with empty FragmentPath must fail provenance check: {empty_frag_err:#}"
    );

    // 3. P2-6: restore_snapshot(None) MUST NOT report Removed if systemd still
    //    reports the unit active/enabled after local file is already absent!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&mode_file, "still_active_no_file").unwrap();
    let unconfirmed_err = restore_snapshot("hub", &service_dir, None, true).unwrap_err();
    assert!(
        format!("{unconfirmed_err:#}").contains("still reports"),
        "restore_snapshot(None) must fail when manager still reports active unit: {unconfirmed_err:#}"
    );

    // 4. P2-8: Restoring an originally 0600 unit preserves 0600 permissions!
    std::fs::write(&unit_path, &open_unit).unwrap();
    snap_private.file_identities = vec![super::fs::regular_file_identity(&unit_path)];
    std::fs::write(&mode_file, "normal").unwrap();
    let outcome = restore_snapshot("hub", &service_dir, Some(&snap_private), true).unwrap();
    assert_eq!(outcome, ServiceRestoreOutcome::RestoredActive);
    assert_eq!(
        std::fs::metadata(&unit_path).unwrap().permissions().mode() & 0o777,
        0o600,
        "restored unit must preserve original 0600 permissions"
    );

    // 5. Round 13 P1-4: Local unit_path symlinked to foreign_path while systemd
    //    reports FragmentPath=foreign_path MUST NOT treat foreign_path as owned!
    std::fs::remove_file(&unit_path).unwrap();
    std::os::unix::fs::symlink(&foreign_path, &unit_path).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "foreign").unwrap();
    let sym_foreign_err =
        restore_snapshot("hub", &service_dir, Some(&snap_private), true).unwrap_err();
    assert!(
        format!("{sym_foreign_err:#}").contains("Refusing to stop, disable, or overwrite"),
        "symlinked local unit pointing to foreign unit must refuse mutation: {sym_foreign_err:#}"
    );
    let sym_foreign_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !sym_foreign_calls
            .lines()
            .any(|l| l.contains("disable") || l.contains("stop") || l.contains("restart")),
        "must NOT stop/disable/restart foreign target of symlinked local unit:\n{sym_foreign_calls}"
    );
}

#[test]
fn round13_service_fs_inode_owned_removal_fifo_dropin_and_untrusted_fallback_parent() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();

    // 1. P2-5: remove_regular_file_if_owned refuses when file inode changed.
    let target = tmp.path().join("owned.service");
    std::fs::write(&target, b"original").unwrap();
    let orig_id = regular_file_identity(&target).unwrap();
    let replacement = tmp.path().join("replacement.service");
    std::fs::write(&replacement, b"replaced").unwrap();
    std::fs::rename(&replacement, &target).unwrap();
    let err = remove_regular_file_if_owned(&target, "Systemd unit file", orig_id, b"original")
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("inode changed"),
        "replaced inode must refuse deletion: {err:#}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"replaced");
    let new_id = regular_file_identity(&target).unwrap();
    // In-place edit preserving inode MUST also refuse deletion (P2-3).
    let err_bytes =
        remove_regular_file_if_owned(&target, "Systemd unit file", new_id, b"wrong-bytes")
            .unwrap_err();
    assert!(
        format!("{err_bytes:#}").contains("modified in place"),
        "in-place modified file must refuse deletion: {err_bytes:#}"
    );
    assert!(target.exists());
    assert!(
        remove_regular_file_if_owned(&target, "Systemd unit file", new_id, b"replaced").unwrap()
    );
    assert!(!target.exists());

    // 2. P1-4 + Round 14 P2-1: same_existing_service_file_no_follow rejects
    //    symlinks, cross-dir hardlinks, AND absent files!
    let dir_a = tmp.path().join("dir-a");
    let dir_b = tmp.path().join("dir-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let real_a = dir_a.join("svc.service");
    std::fs::write(&real_a, b"unit").unwrap();
    let hard_b = dir_b.join("svc.service");
    std::fs::hard_link(&real_a, &hard_b).unwrap();
    let link_a = dir_a.join("link.service");
    std::os::unix::fs::symlink(&real_a, &link_a).unwrap();
    let absent_a = dir_a.join("absent.service");
    assert!(same_existing_service_file_no_follow(&real_a, &real_a));
    assert!(!same_existing_service_file_no_follow(&real_a, &hard_b));
    assert!(!same_existing_service_file_no_follow(&real_a, &link_a));
    assert!(!same_existing_service_file_no_follow(&link_a, &link_a));
    assert!(!same_existing_service_file_no_follow(&absent_a, &absent_a));

    // Round 14 P3-4: list_installed_in skips symlinks and FIFOs instead of reporting them as installed.
    let disc_dir = tmp.path().join("discover");
    std::fs::create_dir_all(&disc_dir).unwrap();
    std::fs::write(
        disc_dir.join("com.cryo.hub.real.service"),
        "[Service]\nWorkingDirectory=/tmp/real\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&real_a, disc_dir.join("com.cryo.hub.symlink.service")).unwrap();
    let disc_fifo = disc_dir.join("com.cryo.hub.fifo.service");
    let c_disc_fifo = std::ffi::CString::new(disc_fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_disc_fifo.as_ptr(), 0o600) }, 0);
    let discovered = list_installed_in(
        &disc_dir,
        "com.cryo.hub.",
        ".service",
        parse_unit_working_directory,
    );
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].label, "com.cryo.hub.real");

    // 3. P2-6: FIFO drop-in is rejected immediately without hanging!
    let fifo_dropin = tmp.path().join("hang-dropin.conf");
    let c_fifo = std::ffi::CString::new(fifo_dropin.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let dropin_err =
        verify_harmless_policy_only_systemd_dropins(&[fifo_dropin.display().to_string()])
            .unwrap_err();
    assert!(
        format!("{dropin_err:#}").contains("not a regular file"),
        "FIFO drop-in must be rejected without hanging: {dropin_err:#}"
    );

    // 4. P2-7: Group/world-writable XDG_STATE_HOME or symlinked `cryo` subdir is rejected!
    if unsafe { libc::geteuid() } != 0 {
        let ro_dir = tmp.path().join("ro-dir-r13");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let ro_unit = ro_dir.join("unit.service");
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let world_writable = tmp.path().join("world-writable-state");
        std::fs::create_dir_all(&world_writable).unwrap();
        std::fs::set_permissions(&world_writable, std::fs::Permissions::from_mode(0o777)).unwrap();
        let ww_err = {
            let _env = crate::test_support::EnvVarGuard::set_paths(&[(
                "XDG_STATE_HOME",
                world_writable.as_path(),
            )]);
            write_unique_quarantine_backup_with_fallback(&ro_unit, b"orig").unwrap_err()
        };
        assert!(
            format!("{ww_err:#}").contains("group/world-writable"),
            "world-writable XDG_STATE_HOME must be rejected: {ww_err:#}"
        );

        let state_sym_cryo = tmp.path().join("state-sym-cryo");
        let real_cryo = tmp.path().join("real-cryo");
        std::fs::create_dir_all(&state_sym_cryo).unwrap();
        std::fs::create_dir_all(&real_cryo).unwrap();
        std::fs::set_permissions(&state_sym_cryo, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&real_cryo, state_sym_cryo.join("cryo")).unwrap();
        let sym_cryo_err = {
            let _env = crate::test_support::EnvVarGuard::set_paths(&[(
                "XDG_STATE_HOME",
                state_sym_cryo.as_path(),
            )]);
            write_unique_quarantine_backup_with_fallback(&ro_unit, b"orig").unwrap_err()
        };
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            format!("{sym_cryo_err:#}").contains("symlink"),
            "symlinked cryo parent subdir must be rejected: {sym_cryo_err:#}"
        );
    }
}

#[test]
fn round14_linux_service_ownership_receipt_reload_guard_and_uncertain_liveness() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let foreign_path = tmp.path().join("foreign-takeover.service");
    std::fs::write(&foreign_path, "[Service]\nExecStart=/usr/bin/foreign\n").unwrap();
    let cur_exe = std::env::current_exe().unwrap();
    let open_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let stub_busctl = stub_bin.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}",
            exe = cur_exe.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "quarantine_takeover_pre" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=3333\nControlGroup=/user.slice/q.service\nTasksCurrent=1\nNeedDaemonReload=no\n'
    elif [ "$mode" = "quarantine_takeover_post" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled-runtime\nFragmentPath={foreign}\nDropInPaths=\nMainPID=4444\nControlGroup=/user.slice/f.service\nTasksCurrent=1\nNeedDaemonReload=no\n'
    elif [ "$mode" = "fresh_not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=[not set]\nNeedDaemonReload=no\n'
    elif [ "$mode" = "fresh_loaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "fresh_enabled" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "install_reload_fail_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=6666\nControlGroup=/user.slice/r.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "uncertain_inactive_cgroup" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=/user.slice/leftover.service\nTasksCurrent=[not set]\nNeedDaemonReload=no\n'
    elif [ "$mode" = "uncertain_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=[not set]\nNeedDaemonReload=no\n'
    else
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=5555\nControlGroup=/user.slice/ok.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    fi
    exit 0
    ;;
  *" disable --now "*)
    if [ "$mode" = "quarantine_takeover_pre" ]; then
      printf 'quarantine_takeover_post' > '{mode}'
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'fresh_loaded' > '{mode}'
      exit 0
    fi
    if [ "$mode" = "install_reload_fail_in_rollback" ]; then
      exit 1
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "install_reload_fail_active" ]; then
      printf 'install_reload_fail_in_rollback' > '{mode}'
      exit 1
    elif [ "$mode" = "fresh_loaded" ]; then
      printf 'fresh_enabled' > '{mode}'
    fi
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "fresh_enabled" ]; then
      printf 'fresh_active' > '{mode}'
    fi
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "uncertain_inactive_cgroup" ]; then
      printf 'uncertain_stopped' > '{mode}'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        unit = unit_path.display(),
        foreign = foreign_path.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. P1-3: Fragment changes ownership AFTER the first quarantine command
    //    (`disable --now`) -> MUST stop immediately without running
    //    `disable --runtime --now` or `stop` and MUST NOT delete unit_path!
    let unprovable_unit = "[Service]\nExecStart=\"/usr/bin/custom-wrapper\" \"daemon\"\n";
    std::fs::write(&unit_path, unprovable_unit).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "quarantine_takeover_pre").unwrap();
    let snap_q = ServiceSnapshot {
        files: vec![(unit_path.clone(), unprovable_unit.as_bytes().to_vec())],
        file_modes: vec![0o644],
        file_identities: vec![super::fs::regular_file_identity(&unit_path)],
        unit_file_state: "enabled".into(),
        was_active: true,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: false,
        preserve_shutdown: false,
    };
    let q_err = restore_snapshot("hub", &service_dir, Some(&snap_q), true).unwrap_err();
    let q_msg = format!("{q_err:#}");
    assert!(
        q_msg.contains("stopped quarantine mutations after disable --now"),
        "expected quarantine to stop after foreign ownership takeover, got: {q_msg}"
    );
    let q_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !q_calls
            .lines()
            .any(|l| l.contains("--runtime") || l.split_whitespace().any(|w| w == "stop")),
        "must NOT run disable --runtime or stop after foreign takeover:\n{q_calls}"
    );
    assert!(
        unit_path.exists(),
        "unit_path must not be deleted after foreign takeover during quarantine"
    );

    // 2. P2-2: Transaction-created unit is replaced (different inode) BEFORE
    //    outer rollback begins -> restore_snapshot_with_receipt(None, Some(&receipt))
    //    MUST refuse to disable or remove the replaced unit!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "fresh_not_found").unwrap();
    let receipt = install_transactional(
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
    // Verify generated unit pins an explicit absolute XDG_CONFIG_HOME (P1-1).
    let generated_text = std::fs::read_to_string(&unit_path).unwrap();
    assert!(
        generated_text.contains(&format!(
            "Environment=\"XDG_CONFIG_HOME={}\"",
            xdg_cfg.display()
        )),
        "generated systemd unit must pin explicit absolute XDG_CONFIG_HOME:\n{generated_text}"
    );
    // Externally replace the transaction-created unit with a new inode before rollback!
    let external_replacement = tmp.path().join("ext-replace.service");
    std::fs::write(
        &external_replacement,
        "[Service]\nExecStart=/usr/bin/replaced\n",
    )
    .unwrap();
    std::fs::rename(&external_replacement, &unit_path).unwrap();
    std::fs::write(&log_file, "").unwrap();
    let repl_err =
        restore_snapshot_with_receipt("hub", &service_dir, None, Some(&receipt), true, None)
            .unwrap_err();
    assert!(
        format!("{repl_err:#}")
            .contains("replaced, modified in place, or not created by this setup transaction"),
        "expected receipt mismatch refusal, got: {repl_err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        "[Service]\nExecStart=/usr/bin/replaced\n",
        "externally replaced unit must remain intact"
    );
    let repl_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !repl_calls
            .lines()
            .any(|l| l.contains("disable") || l.contains("stop")),
        "must NOT disable/stop replaced unit:\n{repl_calls}"
    );

    // 3. P2-3: Standalone `install()` rollback where `daemon-reload` fails
    //    MUST NOT run `systemctl --user restart`!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "install_reload_fail_active").unwrap();
    let inst_err = install(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{inst_err:#}").contains("daemon-reload after rollback returned non-zero"),
        "expected reload rollback failure note, got: {inst_err:#}"
    );
    let inst_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !inst_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "standalone rollback must NEVER restart previous unit when daemon-reload failed:\n{inst_calls}"
    );

    // 4. P2-4: Inactive unit retaining a non-empty ControlGroup with
    //    TasksCurrent=[not set] MUST snapshot as `was_active=false,
    //    was_liveness_uncertain=true` and restore_snapshot MUST NOT restart it!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "uncertain_inactive_cgroup").unwrap();
    let snap_unc = snapshot("hub", &service_dir).unwrap().unwrap();
    assert!(
        !snap_unc.was_active && snap_unc.was_liveness_uncertain,
        "inactive unit with non-empty ControlGroup and TasksCurrent=[not set] must be Uncertain, not Active: {snap_unc:?}"
    );
    std::fs::write(&log_file, "").unwrap();
    let unc_outcome = restore_snapshot("hub", &service_dir, Some(&snap_unc), false).unwrap();
    assert_eq!(unc_outcome, ServiceRestoreOutcome::RestoredInactive);
    let unc_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !unc_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "uncertain inactive unit must NOT be restarted during restore:\n{unc_calls}"
    );
    assert!(
        unc_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "stop")),
        "uncertain inactive unit should run stop and verify confirmed stopped:\n{unc_calls}"
    );
}

#[test]
fn round15_linux_relative_xdg_partial_receipts_quarantine_bypass_open_dropin_and_residual_tasks() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let frag_file = tmp.path().join("frag_path");
    let dropin_file = tmp.path().join("bad-open-dropin.conf");
    std::fs::write(
        &dropin_file,
        "[Service]\nEnvironment=\"XDG_CONFIG_HOME=/evil\"\n",
    )
    .unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let busctl_args_file = tmp.path().join("busctl_args");
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\nargs=\"$(cat '{args}')\"\n__exec_ex=\"$(printf '{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",%s,[],0,0,0,0,0,0,0]]}}' \"$args\")\"\n__frag_override=\"$(cat '{frag}' 2>/dev/null || true)\"\n{get_all}",
            args = busctl_args_file.display(),
            exe = cur_exe.display(),
            frag = frag_file.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
frag="$(cat '{frag}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "loaded_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=%s\nDropInPaths=\nMainPID=7001\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n' "$frag"
    elif [ "$mode" = "enable_fail_pre" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "enable_fail_loaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n' "$frag"
    elif [ "$mode" = "enable_fail_stuck_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=%s\nDropInPaths=\nMainPID=7002\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n' "$frag"
    elif [ "$mode" = "residual_tasks" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=/user.slice/test.service\nTasksCurrent=2\nNeedDaemonReload=no\n' "$frag"
    elif [ "$mode" = "residual_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n' "$frag"
    elif [ "$mode" = "open_dropin_pre" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=%s\nDropInPaths=\nMainPID=7003\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\n' "$frag"
    elif [ "$mode" = "open_dropin_after_reload" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=%s\nDropInPaths={dropin}\nMainPID=7003\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\n' "$frag"
    elif [ "$mode" = "not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "contained" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n' "$frag"
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n' "$frag"
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'loaded_active' > '{mode}'
    elif [ "$mode" = "enable_fail_pre" ]; then
      printf 'enable_fail_loaded' > '{mode}'
    elif [ "$mode" = "open_dropin_pre" ]; then
      printf 'open_dropin_after_reload' > '{mode}'
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "enable_fail_loaded" ] || [ "$mode" = "enable_fail_stuck_active" ]; then
      printf 'enable_fail_stuck_active' > '{mode}'
      exit 1
    fi
    exit 0
    ;;
  *" disable --now "*)
    if [ "$mode" = "open_dropin_after_reload" ] || [ "$mode" = "loaded_active" ]; then
      printf 'contained' > '{mode}'
    fi
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "residual_tasks" ]; then
      printf 'residual_stopped' > '{mode}'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        frag = frag_file.display(),
        dropin = dropin_file.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. P2-1: Relative CLI `XDG_CONFIG_HOME` resolves to the exact same
    //    absolute path during BOTH unit generation AND snapshot verification!
    {
        let cwd = std::env::current_dir().unwrap();
        let rel_name = format!("target/rel-xdg-test-{}", crate::state::new_instance_id());
        let rel_path = PathBuf::from(&rel_name);
        let abs_rel_xdg = cwd.join(&rel_path);
        let rel_unit_path = abs_rel_xdg
            .join("systemd/user")
            .join(format!("{label}.service"));
        std::fs::write(&frag_file, rel_unit_path.display().to_string()).unwrap();
        std::fs::write(&mode_file, "fresh_not_found").unwrap();
        std::fs::write(&log_file, "").unwrap();
        {
            let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
                &stub_bin,
                &[
                    ("HOME", home.as_path()),
                    ("XDG_CONFIG_HOME", rel_path.as_path()),
                ],
            );
            let _receipt = install_transactional(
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
            let unit_text = std::fs::read_to_string(&rel_unit_path).unwrap();
            assert!(
                unit_text.contains(&format!(
                    "Environment=\"XDG_CONFIG_HOME={}\"",
                    abs_rel_xdg.display()
                )),
                "relative CLI XDG_CONFIG_HOME must generate pinned absolute path:\n{unit_text}"
            );
            let snap_rel = snapshot("hub", &service_dir).unwrap().unwrap();
            assert_eq!(
                snap_rel.effective_bind_overrides(),
                Some((None, None)),
                "snapshot verification must match generated unit under relative CLI XDG_CONFIG_HOME"
            );
        }
        let _ = std::fs::remove_dir_all(&abs_rel_xdg);
    }

    // 1b. P2-1: Default (unset `XDG_CONFIG_HOME`) pins `<HOME>/.config` and
    //     verifies cleanly end-to-end!
    {
        let default_unit_path = home
            .join(".config/systemd/user")
            .join(format!("{label}.service"));
        std::fs::write(&frag_file, default_unit_path.display().to_string()).unwrap();
        std::fs::write(&mode_file, "fresh_not_found").unwrap();
        std::fs::write(&log_file, "").unwrap();
        {
            let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
                &stub_bin,
                &[("HOME", home.as_path()), ("XDG_CONFIG_HOME", Path::new(""))],
            );
            let _receipt = install_transactional(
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
            let snap_def = snapshot("hub", &service_dir).unwrap().unwrap();
            assert_eq!(
                snap_def.effective_bind_overrides(),
                Some((None, None)),
                "default unset XDG_CONFIG_HOME unit must verify cleanly"
            );
        }
        let _ = std::fs::remove_file(&default_unit_path);
    }

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 2. P1-1: Failed transactional install AFTER publishing the unit retains
    //    its exact staged `ServiceInstallReceipt` in `ServiceInstallPartialError`,
    //    AND rollback with `snap = None` REQUIRES a matching receipt!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "enable_fail_pre").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let partial_err = install_transactional(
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
    assert!(!is_clean_install_error(&partial_err));
    let partial_receipt = partial_install_receipt(&partial_err)
        .expect("post-publication install failure MUST attach ServiceInstallPartialError receipt")
        .clone();
    assert_eq!(
        partial_receipt.unit_path.as_deref(),
        Some(unit_path.as_path())
    );
    assert_eq!(
        partial_receipt.file_id,
        super::fs::regular_file_identity(&unit_path)
    );
    // Rollback with NO receipt MUST refuse to delete an existing unit file!
    std::fs::write(&log_file, "").unwrap();
    std::fs::write(&mode_file, "loaded_active").unwrap();
    let no_receipt_err =
        restore_snapshot_with_receipt("hub", &service_dir, None, None, true, None).unwrap_err();
    assert!(
        format!("{no_receipt_err:#}")
            .contains("replaced, modified in place, or not created by this setup transaction"),
        "rollback without receipt must refuse deleting local unit: {no_receipt_err:#}"
    );
    assert!(unit_path.exists());
    // Externally replace the partial unit -> rollback with partial_receipt MUST refuse!
    let ext_tmp = tmp.path().join("ext-partial-replace.service");
    std::fs::write(&ext_tmp, "[Service]\nExecStart=/usr/bin/foreign\n").unwrap();
    std::fs::rename(&ext_tmp, &unit_path).unwrap();
    std::fs::write(&log_file, "").unwrap();
    let replaced_partial_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        None,
        Some(&partial_receipt),
        true,
        None,
    )
    .unwrap_err();
    assert!(
        format!("{replaced_partial_err:#}")
            .contains("replaced, modified in place, or not created by this setup transaction"),
        "replaced partial unit must be rejected: {replaced_partial_err:#}"
    );
    assert!(unit_path.exists());
    let calls_rp = std::fs::read_to_string(&log_file).unwrap();
    assert!(!calls_rp
        .lines()
        .any(|l| l.contains("disable") || l.contains("stop")));
    let _ = std::fs::remove_file(&unit_path);

    // 3. P1-2: Legacy migration + replaced primary unit under `force_public = true`
    //    MUST terminate immediately (preserving backup) and NEVER fall through
    //    into quarantine to disable or delete the replacement!
    let legacy_unit_text = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    std::fs::write(&legacy_path, &legacy_unit_text).unwrap();
    std::fs::write(&frag_file, legacy_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "loaded_active").unwrap();
    let snap_legacy = snapshot("hub", &service_dir).unwrap().unwrap();
    // Simulate setup writing a new primary unit (`tx_receipt`) and another
    // process replacing that primary unit before rollback!
    let tx_primary_tmp = tmp.path().join("tx-primary.service");
    std::fs::write(&tx_primary_tmp, b"[Service]\nExecStart=/tmp/tx\n").unwrap();
    let tx_receipt = ServiceInstallReceipt {
        unit_path: Some(unit_path.clone()),
        file_id: super::fs::regular_file_identity(&tx_primary_tmp),
        file_bytes: Some(b"[Service]\nExecStart=/tmp/tx\n".to_vec()),
        ..Default::default()
    };
    let ext_primary = tmp.path().join("ext-primary.service");
    std::fs::write(&ext_primary, b"[Service]\nExecStart=/usr/bin/other-app\n").unwrap();
    std::fs::rename(&ext_primary, &unit_path).unwrap();
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&log_file, "").unwrap();
    let mig_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_legacy),
        Some(&tx_receipt),
        true,
        None,
    )
    .unwrap_err();
    let mig_msg = format!("{mig_err:#}");
    assert!(
        mig_msg.contains("Refused to mutate") && !mig_msg.contains("Quarantined"),
        "replaced primary unit during legacy migration must abort without entering quarantine: {mig_msg}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        "[Service]\nExecStart=/usr/bin/other-app\n",
        "replacement primary unit must remain untouched"
    );
    let mig_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !mig_calls
            .lines()
            .any(|l| l.contains("disable") || l.contains("stop")),
        "must NOT disable or stop replaced primary unit via quarantine:\n{mig_calls}"
    );
    let _ = std::fs::remove_file(&unit_path);
    let _ = std::fs::remove_file(&legacy_path);

    // 4. P1-4: Linux standalone `install()` rollback with unclassified/failed
    //    post-disable state MUST NOT overwrite files or issue `daemon-reload`!
    let prev_open = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    std::fs::write(&unit_path, &prev_open).unwrap();
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "enable_fail_loaded").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let st_err = install(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{st_err:#}").contains("unit remained"),
        "expected unconfirmed disable diagnostic: {st_err:#}"
    );
    let st_calls = std::fs::read_to_string(&log_file).unwrap();
    let reload_count = st_calls
        .lines()
        .filter(|l| l.contains("daemon-reload"))
        .count();
    assert_eq!(
        reload_count, 1,
        "standalone install rollback must NOT run a second daemon-reload after unconfirmed disable:\n{st_calls}"
    );

    // 5. P2-2: Contradictory residual-task state (`ActiveState=inactive`,
    //    `MainPID=0`, `TasksCurrent=2`) MUST classify as `Uncertain` (NOT
    //    `Active`) and run `stop` (NEVER `restart`) during restore!
    let residual_state = SystemdUnitState {
        load_state: "loaded".into(),
        active_state: "inactive".into(),
        unit_file_state: "disabled".into(),
        fragment_path: Some(unit_path.display().to_string()),
        drop_in_paths: Vec::new(),
        exec_start_lines: Vec::new(),
        main_pid: 0,
        control_group: Some("/user.slice/test.service".into()),
        tasks_current: TasksCurrentState::Count(2),
        need_daemon_reload: false,
    };
    assert_eq!(residual_state.liveness(), ServiceLiveness::Uncertain);
    assert!(!residual_state.is_confirmed_stopped());
    std::fs::write(&unit_path, &prev_open).unwrap();
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "residual_tasks").unwrap();
    let snap_res = snapshot("hub", &service_dir).unwrap().unwrap();
    assert!(
        !snap_res.was_active && snap_res.was_liveness_uncertain,
        "inactive unit with TasksCurrent=2 and MainPID=0 must be Uncertain, not Active"
    );
    std::fs::write(&log_file, "").unwrap();
    let res_outcome = restore_snapshot("hub", &service_dir, Some(&snap_res), false).unwrap();
    assert_eq!(res_outcome, ServiceRestoreOutcome::RestoredInactive);
    let res_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !res_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "residual-task inactive unit must NEVER be restarted:\n{res_calls}"
    );
    assert!(
        res_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "stop")),
        "residual-task inactive unit must run stop and verify confirmed stopped:\n{res_calls}"
    );

    // 6. P1-3 (Linux open-mode drop-in): Newly introduced non-policy drop-in
    //    appearing after daemon-reload during `restore_snapshot(..., false)`
    //    MUST NOT restart in open mode — MUST contain/quarantine the unit!
    std::fs::write(&unit_path, &prev_open).unwrap();
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "open_dropin_pre").unwrap();
    let snap_open_dropin = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let od_err = restore_snapshot("hub", &service_dir, Some(&snap_open_dropin), false).unwrap_err();
    let od_msg = format!("{od_err:#}");
    assert!(
        od_msg.contains("Quarantined") && od_msg.contains("non-policy directive 'Environment'"),
        "newly introduced non-policy drop-in during open-mode restore must contain/quarantine: {od_msg}"
    );
    let od_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !od_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "must NOT restart open-mode unit with newly introduced non-policy drop-in:\n{od_calls}"
    );
    assert!(!unit_path.exists());
}

#[test]
fn round16_linux_tx_identity_migration_open_proof_show_race_and_enabled_inactive() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let frag_file = tmp.path().join("frag_path");
    let busctl_mode_file = tmp.path().join("busctl_mode");
    let busctl_args_file = tmp.path().join("busctl_args");

    let stub_busctl = stub_bin.join("busctl");
    std::fs::write(&busctl_mode_file, "ok").unwrap();
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    std::fs::write(
        &stub_busctl,
        format!(
            r#"#!/bin/sh
bmode="$(cat '{bmode}')"
if [ "$bmode" = "fail" ]; then
  exit 1
fi
args="$(cat '{bargs}')"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{get_all}"#,
            bmode = busctl_mode_file.display(),
            bargs = busctl_args_file.display(),
            exe = cur_exe.display(),
            get_all = get_all,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
frag="$(cat '{frag}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "loaded_active_pub" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=%s\nDropInPaths=\nMainPID=8001\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n' "$frag"
    elif [ "$mode" = "legacy_mig_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n' "$frag"
    elif [ "$mode" = "legacy_mig_loaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "legacy_mig_enabled" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "legacy_mig_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8001\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_enabled_inactive" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_active_drift" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8002\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_active_drift_reloaded" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8002\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_active_drift_enabled" ] || [ "$mode" = "open_active_ok" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8002\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "replace_during_show_pre" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8003\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "replace_during_show_fire" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8003\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
      printf '[Service]\nExecStart=/usr/bin/raced-during-show\n' > '{unit}.raced'
      mv -f '{unit}.raced' '{unit}'
      printf 'replace_during_show_done' > '{mode}'
    elif [ "$mode" = "quarantine_replace_during_disable" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8004\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\n'
    elif [ "$mode" = "enabled_inactive_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "enabled_inactive_started" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=8005\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "enabled_inactive_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "contained" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=%s\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n' "$frag"
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'loaded_active_pub' > '{mode}'
    elif [ "$mode" = "legacy_mig_pre" ]; then
      printf 'legacy_mig_loaded' > '{mode}'
    elif [ "$mode" = "open_active_drift" ]; then
      printf 'open_active_drift_reloaded' > '{mode}'
    elif [ "$mode" = "replace_during_show_pre" ]; then
      printf 'replace_during_show_fire' > '{mode}'
    elif [ "$mode" = "enabled_inactive_stopped" ]; then
      # Reflect restored `open_unit` ExecStart in mock busctl after rollback daemon-reload!
      printf '["{exe}","daemon"]' > '{bargs}'
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "open_active_drift_reloaded" ]; then
      # Mutate cryohub.toml AFTER daemon-reload (during enable) right before `systemctl restart`!
      printf 'public = false\nport = 9999\n' > '{cfg}'
      printf 'open_active_drift_enabled' > '{mode}'
    elif [ "$mode" = "enabled_inactive_pre" ]; then
      # Simulate `enable` starting/failing before activation!
      printf 'enabled_inactive_started' > '{mode}'
      exit 1
    elif [ "$mode" = "legacy_mig_loaded" ]; then
      printf 'legacy_mig_enabled' > '{mode}'
    fi
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "legacy_mig_enabled" ]; then
      # Replace newly written primary unit with a different inode during activation!
      printf '[Service]\nExecStart=/usr/bin/foreign-during-migration\n' > '{unit}.ext'
      mv -f '{unit}.ext' '{unit}'
      printf 'legacy_mig_active' > '{mode}'
      exit 0
    fi
    exit 0
    ;;
  *" disable --now "*)
    if [ "$mode" = "quarantine_replace_during_disable" ]; then
      printf '[Service]\nExecStart=/usr/bin/raced-during-quarantine\n' > '{unit}.qext'
      mv -f '{unit}.qext' '{unit}'
    fi
    printf 'contained' > '{mode}'
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "enabled_inactive_started" ]; then
      printf 'enabled_inactive_stopped' > '{mode}'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        frag = frag_file.display(),
        unit = unit_path.display(),
        cfg = cfg_path.display(),
        exe = cur_exe.display(),
        bargs = busctl_args_file.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1a. P1-1: Unexpected unit file appearing after an absent snapshot MUST be
    //     rejected cleanly without taking ownership or overwriting it!
    let _ = std::fs::remove_file(&unit_path);
    let _ = std::fs::remove_file(&legacy_path);
    let external_unit_text = "[Service]\nExecStart=/usr/bin/external-created\n";
    std::fs::write(&unit_path, external_unit_text).unwrap();
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "loaded_active_pub").unwrap();
    std::fs::write(&log_file, "").unwrap();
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
    assert!(
        format!("{unexpected_err:#}")
            .contains("externally created, replaced, or modified in place")
            || format!("{unexpected_err:#}").contains("appeared after absent snapshot"),
        "expected transactional identity rejection, got: {unexpected_err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        external_unit_text
    );
    std::fs::remove_file(&unit_path).unwrap();

    // 1b. P1-1: Second transactional install after first unit A is replaced by
    //     identical-content unit B (new inode) MUST reject adoption/overwrite!
    std::fs::write(&mode_file, "fresh_not_found").unwrap();
    std::fs::write(&log_file, "").unwrap();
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
    let unit_a_bytes = std::fs::read(&unit_path).unwrap();
    let unit_b_tmp = tmp.path().join("unit-b-same-bytes.service");
    std::fs::write(&unit_b_tmp, &unit_a_bytes).unwrap();
    std::fs::rename(&unit_b_tmp, &unit_path).unwrap();
    let id_b = super::fs::regular_file_identity(&unit_path).unwrap();
    assert_ne!(receipt_a.file_id, Some(id_b));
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
    assert_eq!(super::fs::regular_file_identity(&unit_path), Some(id_b));
    std::fs::remove_file(&unit_path).unwrap();

    // 2. P1-2 & P1-4: Actual legacy migration where primary unit is replaced
    //    during `enable --now` MUST refuse to remove the legacy unit AND refuse
    //    post-migration `daemon-reload`, returning `ServiceInstallPartialError`!
    let legacy_text = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    std::fs::write(&legacy_path, &legacy_text).unwrap();
    std::fs::write(&frag_file, legacy_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "legacy_mig_pre").unwrap();
    let snap_legacy = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let mig_err = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_legacy),
        None,
    )
    .unwrap_err();
    assert!(!is_clean_install_error(&mig_err));
    assert!(
        partial_install_receipt(&mig_err).is_some(),
        "failed legacy migration must attach ServiceInstallPartialError receipt: {mig_err:#}"
    );
    assert!(
        format!("{mig_err:#}").contains("refusing legacy migration")
            || format!("{mig_err:#}").contains("refusing to run post-activation"),
        "expected post-activation or legacy migration refusal, got: {mig_err:#}"
    );
    assert!(
        legacy_path.exists(),
        "legacy unit MUST NOT be deleted when primary unit was replaced during activation"
    );
    let mig_calls = std::fs::read_to_string(&log_file).unwrap();
    assert_eq!(
        mig_calls
            .lines()
            .filter(|l| l.contains("daemon-reload"))
            .count(),
        1,
        "must NOT run post-migration daemon-reload after refused legacy migration:\n{mig_calls}"
    );
    let _ = std::fs::remove_file(&unit_path);
    let _ = std::fs::remove_file(&legacy_path);

    // 3a. P1-3: Enabled-but-inactive open restore MUST require structured
    //     `busctl` proof and quarantine when `busctl` is unavailable/failing!
    let open_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    let orig_cfg_bytes = b"public = false\nport = 8765\n";
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&frag_file, unit_path.display().to_string()).unwrap();
    std::fs::write(&mode_file, "open_enabled_inactive").unwrap();
    std::fs::write(&busctl_mode_file, "ok").unwrap();
    let snap_en_inact = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&busctl_mode_file, "fail").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let open_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(orig_cfg_bytes),
    };
    let no_proof_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_en_inact),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{no_proof_err:#}").contains("Quarantined")
            && format!("{no_proof_err:#}").contains("busctl"),
        "enabled-inactive open restore without structured busctl proof must quarantine: {no_proof_err:#}"
    );
    let np_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !np_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "enable" || w == "restart")),
        "must NOT enable or restart enabled-inactive open unit without structured proof:\n{np_calls}"
    );
    assert!(!unit_path.exists());

    // 3b. P1-3: Active open restore where `cryohub.toml` mutates AFTER
    //     `daemon-reload` (during `enable`) right before `systemctl restart`
    //     MUST refuse `restart` and quarantine!
    std::fs::write(&busctl_mode_file, "ok").unwrap();
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "open_active_drift").unwrap();
    let snap_open_active = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let drift_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_open_active),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{drift_err:#}").contains("Quarantined")
            && format!("{drift_err:#}")
                .contains("changed on disk before open-mode service activation"),
        "config drift right before open-mode restart must quarantine: {drift_err:#}"
    );
    let drift_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !drift_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "must NOT restart open-mode service after config drift during restore:\n{drift_calls}"
    );
    assert!(!unit_path.exists());

    // 3c. Positive control: matching busctl proof AND unchanged `cryohub.toml`
    //     completes open-mode restore cleanly!
    std::fs::write(&cfg_path, orig_cfg_bytes).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "open_active_ok").unwrap();
    let snap_open_ok = snapshot("hub", &service_dir).unwrap().unwrap();
    let ok_outcome = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_open_ok),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap();
    assert_eq!(ok_outcome, ServiceRestoreOutcome::RestoredActive);

    // 4a. P1-4: Replacement arriving DURING blocking `systemctl show` after
    //     `daemon-reload` MUST abort non-destructively without `enable`/`restart`!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "replace_during_show_pre").unwrap();
    let snap_show_race = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let show_race_err = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_show_race),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{show_race_err:#}").contains("Refused to mutate")
            && !format!("{show_race_err:#}").contains("Quarantined"),
        "replacement during blocking systemctl show must abort non-destructively: {show_race_err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        "[Service]\nExecStart=/usr/bin/raced-during-show\n"
    );
    let sr_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !sr_calls.lines().any(|l| l
            .split_whitespace()
            .any(|w| w == "enable" || w == "restart")),
        "must NOT enable or restart after replacement during systemctl show:\n{sr_calls}"
    );

    // 4b. P1-4: Quarantine where unit is replaced during `disable --now` MUST
    //     keep the replacement intact AND skip post-removal `daemon-reload`!
    let unprovable = "[Service]\nExecStart=\"/usr/bin/wrapper\" \"daemon\"\n";
    std::fs::write(&unit_path, unprovable).unwrap();
    std::fs::write(&mode_file, "quarantine_replace_during_disable").unwrap();
    let snap_q = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let q_err = restore_snapshot("hub", &service_dir, Some(&snap_q), true).unwrap_err();
    assert!(
        format!("{q_err:#}").contains("replaced") || format!("{q_err:#}").contains("containment"),
        "expected replacement containment warning during quarantine: {q_err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        "[Service]\nExecStart=/usr/bin/raced-during-quarantine\n"
    );
    let q_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !q_calls.lines().any(|l| l.contains("daemon-reload")),
        "quarantine MUST skip daemon-reload when removal detects replacement:\n{q_calls}"
    );

    // 5. P2-7: Standalone `install()` on originally enabled-but-inactive unit
    //    where `enable --now` starts process and fails MUST stop the service
    //    (preserving enablement — NO `disable`!), restore file, reload, and
    //    NOT restart!
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "enabled_inactive_pre").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let st_err = install(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{st_err:#}").contains("enable failed"),
        "expected enable failure, got: {st_err:#}"
    );
    let ei_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        ei_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "stop")),
        "standalone rollback for originally enabled-inactive unit MUST stop the newly started process:\n{ei_calls}"
    );
    assert!(
        !ei_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "disable")),
        "standalone rollback for originally enabled-inactive unit MUST preserve enablement (no disable):\n{ei_calls}"
    );
    assert!(
        !ei_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "standalone rollback for originally enabled-inactive unit MUST NOT restart:\n{ei_calls}"
    );
    assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), open_unit);
}

#[test]
fn round17_linux_enablement_drift_post_busctl_try_restart_migration_show_deletion_and_runtime_enable(
) {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    let bad_dropin = tmp.path().join("late-dropin.conf");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&bad_dropin, "[Service]\nEnvironment=\"EVIL=1\"\n").unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let busctl_args_file = tmp.path().join("busctl_args");
    let busctl_replace_file = tmp.path().join("busctl_replace");

    let stub_busctl = stub_bin.join("busctl");
    std::fs::write(&busctl_replace_file, "0").unwrap();
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\"]", cur_exe.display()),
    )
    .unwrap();
    let cap_env = mock_busctl_capture_env_for_units(&unit_path, Some(&legacy_path));
    let print_all = mock_busctl_print_get_all_snippet();
    std::fs::write(
        &stub_busctl,
        format!(
            r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"get-property"*"Manager Environment"*) printf '{{"type":"as","data":[]}}\n'; exit 0 ;;
esac
{cap_env}if [ "$(cat '{brep}')" = "1" ]; then
  printf '0' > '{brep}'
  printf '[Service]\nExecStart=/usr/bin/raced-during-busctl\n' > '{unit}.busrace'
  mv -f '{unit}.busrace' '{unit}'
fi
args="$(cat '{bargs}')"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{print_all}"#,
            cap_env = cap_env,
            brep = busctl_replace_file.display(),
            unit = unit_path.display(),
            bargs = busctl_args_file.display(),
            exe = cur_exe.display(),
            print_all = print_all,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "open_en_show_drift_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_en_show_drift_post_reload" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
      printf 'open_en_show_drift_fire' > '{mode}'
    elif [ "$mode" = "open_en_show_drift_fire" ]; then
      # Mutate cryohub.toml DURING restore_systemd_enablement's blocking `show`!
      printf 'public = false\nport = 9991\n' > '{cfg}'
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
      printf 'open_en_show_drift_done' > '{mode}'
    elif [ "$mode" = "open_inactive_stop_drift_pre" ] || [ "$mode" = "open_inactive_stop_drift_reloaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "post_busctl_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9010\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "try_restart_dropin_pre" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9011\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "try_restart_dropin_late" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=9011\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "try_restart_dropin_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "mig_show_race_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={legacy}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_show_race_reloaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_show_race_en" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_show_race_post_start" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9012\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
      printf 'mig_show_race_post_busctl' > '{mode}'
    elif [ "$mode" = "mig_show_race_post_busctl" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9012\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
      printf 'mig_show_race_enabled' > '{mode}'
    elif [ "$mode" = "mig_show_race_enabled" ]; then
      # Replace primary unit DURING the migration-specific `systemctl show`!
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9012\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
      printf '[Service]\nExecStart=/usr/bin/raced-during-mig-show\n' > '{unit}.mshow'
      mv -f '{unit}.mshow' '{unit}'
      printf 'mig_show_race_done' > '{mode}'
    elif [ "$mode" = "mig_ok_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={legacy}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_ok_loaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_ok_enabled" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_ok_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9014\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "mig_ok_restored" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={legacy}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_enabled_inactive_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled-runtime\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_enabled_inactive_persistent_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9013\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_enabled_inactive_persistent_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_enabled_inactive_disabled" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_enabled_inactive_restored" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled-runtime\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "contained" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "open_en_show_drift_pre" ]; then
      printf 'open_en_show_drift_post_reload' > '{mode}'
    elif [ "$mode" = "open_inactive_stop_drift_pre" ]; then
      printf 'open_inactive_stop_drift_reloaded' > '{mode}'
    elif [ "$mode" = "mig_show_race_pre" ]; then
      printf 'mig_show_race_reloaded' > '{mode}'
    elif [ "$mode" = "mig_ok_pre" ]; then
      printf 'mig_ok_loaded' > '{mode}'
    elif [ "$mode" = "mig_ok_loaded" ]; then
      printf 'mig_ok_restored' > '{mode}'
    elif [ "$mode" = "mig_ok_active" ]; then
      if [ ! -f '{unit}' ]; then
        printf 'mig_ok_restored' > '{mode}'
      fi
    elif [ "$mode" = "rt_enabled_inactive_persistent_stopped" ]; then
      # Reflect restored `open_unit` ExecStart in mock busctl after rollback daemon-reload!
      printf '["{exe}","daemon"]' > '{bargs}'
    fi
    exit 0
    ;;
  *" enable --runtime "*)
    if [ "$mode" = "rt_enabled_inactive_disabled" ]; then
      printf 'rt_enabled_inactive_restored' > '{mode}'
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "try_restart_dropin_pre" ]; then
      printf 'try_restart_dropin_late' > '{mode}'
      exit 0
    elif [ "$mode" = "mig_show_race_reloaded" ]; then
      printf 'mig_show_race_en' > '{mode}'
      exit 0
    elif [ "$mode" = "mig_ok_loaded" ]; then
      printf 'mig_ok_enabled' > '{mode}'
      exit 0
    elif [ "$mode" = "rt_enabled_inactive_pre" ]; then
      # Simulate `enable` converting `enabled-runtime` -> persistent `enabled` AND starting it before failing!
      printf 'rt_enabled_inactive_persistent_active' > '{mode}'
      exit 1
    fi
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "mig_show_race_en" ]; then
      printf 'mig_show_race_post_start' > '{mode}'
      exit 0
    elif [ "$mode" = "mig_ok_enabled" ]; then
      printf 'mig_ok_active' > '{mode}'
      exit 0
    fi
    exit 0
    ;;
  *" disable --now "*)
    printf 'contained' > '{mode}'
    exit 0
    ;;
  *" disable "*)
    if [ "$mode" = "rt_enabled_inactive_persistent_stopped" ]; then
      printf 'rt_enabled_inactive_disabled' > '{mode}'
    fi
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "open_inactive_stop_drift_reloaded" ]; then
      # Mutate cryohub.toml DURING `stop` before returning `RestoredInactive`!
      printf 'public = false\nport = 9992\n' > '{cfg}'
    elif [ "$mode" = "try_restart_dropin_late" ]; then
      printf 'try_restart_dropin_stopped' > '{mode}'
    elif [ "$mode" = "rt_enabled_inactive_persistent_active" ]; then
      printf 'rt_enabled_inactive_persistent_stopped' > '{mode}'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        cfg = cfg_path.display(),
        dropin = bad_dropin.display(),
        exe = cur_exe.display(),
        bargs = busctl_args_file.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let open_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    let orig_cfg = b"public = false\nport = 8765\n";
    let open_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(orig_cfg),
    };

    // 1a. P1-1: Config drift arriving DURING `restore_systemd_enablement`'s
    //     blocking `systemctl show` MUST refuse `systemctl enable` and quarantine!
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "open_en_show_drift_pre").unwrap();
    let snap_en_drift = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_1a = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_en_drift),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_1a:#}").contains("Quarantined")
            && format!("{err_1a:#}")
                .contains("changed on disk before open-mode service activation"),
        "config drift during restore_systemd_enablement show must quarantine: {err_1a:#}"
    );
    let calls_1a = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_1a
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "enable")),
        "must NOT run systemctl enable after config drift inside restore_systemd_enablement:\n{calls_1a}"
    );
    assert!(!unit_path.exists());

    // 1b. P1-1: Config drift arriving DURING `stop` on an originally
    //     enabled-but-inactive open unit MUST quarantine instead of returning `RestoredInactive`!
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "open_inactive_stop_drift_pre").unwrap();
    let snap_stop_drift = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_1b = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_stop_drift),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_1b:#}").contains("Quarantined")
            && format!("{err_1b:#}").contains("changed on disk before open-mode service activation"),
        "config drift before returning RestoredInactive on enabled unit must quarantine: {err_1b:#}"
    );
    assert!(!unit_path.exists());

    // 2a. P1-2: Unit replaced DURING blocking final `busctl` proof right before
    //     `systemctl restart` MUST abort non-destructively (NO restart, NO quarantine)!
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "post_busctl_active").unwrap();
    let snap_busctl = snapshot("hub", &service_dir).unwrap().unwrap();
    // Arm `busctl` to replace `unit_path` when the post-enablement/pre-restart
    // `busctl` call runs (note: the first `busctl` runs right after reload;
    // since post-reload `verify_effective_systemd_open_restore` runs `busctl`
    // first, replacing during THAT `busctl` already triggers on the next check —
    // even better: run `force_public = true` or arm after reload! Actually in
    // `post_busctl_active`, let's arm `busctl_replace = 1` on `force_public = false`
    // where `busctl` replaces during `busctl` -> `restore_systemd_enablement`
    // catches it or restart catches it; let's test the exact pre-restart `busctl`
    // by having `busctl` fire on its 2nd invocation!).
    let cap_env_2a = mock_busctl_capture_env_for_units(&unit_path, Some(&legacy_path));
    let print_all_2a = mock_busctl_print_get_all_snippet();
    std::fs::write(
        &stub_busctl,
        format!(
            r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"get-property"*"Manager Environment"*) printf '{{"type":"as","data":[]}}\n'; exit 0 ;;
esac
{cap_env_2a}n="$(cat '{brep}')"
if [ "$n" = "2" ]; then
  printf '1' > '{brep}'
elif [ "$n" = "1" ]; then
  printf '0' > '{brep}'
  printf '[Service]\nExecStart=/usr/bin/raced-during-busctl\n' > '{unit}.busrace'
  mv -f '{unit}.busrace' '{unit}'
fi
args="$(cat '{bargs}')"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{print_all_2a}"#,
            cap_env_2a = cap_env_2a,
            brep = busctl_replace_file.display(),
            unit = unit_path.display(),
            bargs = busctl_args_file.display(),
            exe = cur_exe.display(),
            print_all_2a = print_all_2a,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(&busctl_replace_file, "2").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_2a = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_busctl),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_2a:#}").contains("Refused to mutate")
            && !format!("{err_2a:#}").contains("Quarantined"),
        "replacement during final pre-restart busctl must abort non-destructively: {err_2a:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        "[Service]\nExecStart=/usr/bin/raced-during-busctl\n"
    );
    let calls_2a = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_2a
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "must NOT restart after replacement during final busctl query:\n{calls_2a}"
    );
    std::fs::write(&busctl_replace_file, "0").unwrap();

    // 2b. P1-2: Forward install `try-restart` MUST re-verify effective command /
    //     drop-ins after `enable --now` and refuse `try-restart` if a non-policy
    //     drop-in appeared during `enable --now`!
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "try_restart_dropin_pre").unwrap();
    let snap_tr = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_2b = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_tr),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_2b:#}").contains("drop-in") || format!("{err_2b:#}").contains("Environment"),
        "expected drop-in rejection before try-restart, got: {err_2b:#}"
    );
    let calls_2b = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_2b
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "try-restart")),
        "must NOT run try-restart after late non-policy drop-in appeared:\n{calls_2b}"
    );

    // 3. P3-2: Legacy migration replacement arriving DURING the migration-specific
    //    `systemctl show` (after `enable --now` succeeds!) MUST refuse legacy
    //    removal and refuse post-migration `daemon-reload`!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&legacy_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "mig_show_race_pre").unwrap();
    let snap_mshow = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_mshow = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_mshow),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_mshow:#}").contains("changed during provenance inspection"),
        "expected migration-show replacement refusal, got: {err_mshow:#}"
    );
    assert!(legacy_path.exists());
    let calls_mshow = std::fs::read_to_string(&log_file).unwrap();
    assert_eq!(
        calls_mshow
            .lines()
            .filter(|l| l.contains("daemon-reload"))
            .count(),
        1
    );
    let _ = std::fs::remove_file(&unit_path);

    // 4a. P2-1: Intentional legacy migration sets `removed_legacy_path` on the
    //     receipt so rollback DOES permit restoring the absent legacy unit!
    std::fs::write(&legacy_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "mig_ok_pre").unwrap();
    let snap_mig_ok = snapshot("hub", &service_dir).unwrap().unwrap();
    let receipt_mig_ok = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_mig_ok),
        None,
    )
    .unwrap();
    assert!(
        !legacy_path.exists() && unit_path.exists(),
        "successful migration should remove legacy unit and keep primary unit"
    );
    assert_eq!(
        receipt_mig_ok.removed_legacy_path.as_deref(),
        Some(legacy_path.as_path())
    );
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&mode_file, "mig_ok_loaded").unwrap();
    let restored_mig = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_mig_ok),
        Some(&receipt_mig_ok),
        false,
        Some(&open_expect),
    )
    .unwrap();
    assert_eq!(restored_mig, ServiceRestoreOutcome::RestoredInactive);
    assert!(legacy_path.exists() && !unit_path.exists());

    // 4b. P2-1: External deletion of a receipt-owned unit MUST cause rollback
    //     to abort non-destructively instead of recreating the deleted file!
    let _ = std::fs::remove_file(&legacy_path);
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "post_busctl_active").unwrap();
    let snap_del = snapshot("hub", &service_dir).unwrap().unwrap();
    let receipt_del = ServiceInstallReceipt {
        unit_path: Some(unit_path.clone()),
        file_id: super::fs::regular_file_identity(&unit_path),
        file_bytes: Some(open_unit.as_bytes().to_vec()),
        removed_legacy_path: None,
    };
    std::fs::remove_file(&unit_path).unwrap();
    std::fs::write(&mode_file, "not_found").unwrap();
    let err_del = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_del),
        Some(&receipt_del),
        true,
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_del:#}").contains("disappeared externally")
            && !format!("{err_del:#}").contains("Quarantined"),
        "external deletion of receipt-owned unit must abort without recreating: {err_del:#}"
    );
    assert!(!unit_path.exists());

    // 5. P2-4: Standalone `install()` on originally `enabled-runtime` + `inactive`
    //    unit where `enable --now` converts it to persistent `enabled` and starts
    //    it before failing MUST stop it, restore file + reload, disable persistent
    //    enablement, re-enable `--runtime`, and confirm `enabled-runtime` + stopped!
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "rt_enabled_inactive_pre").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let rt_err = install(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{rt_err:#}").contains("enable failed")
            && !format!("{rt_err:#}").contains("rollback issues"),
        "standalone enabled-runtime rollback should succeed cleanly: {rt_err:#}"
    );
    let rt_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        rt_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "stop")),
        "must stop newly started process:\n{rt_calls}"
    );
    assert!(
        rt_calls.lines().any(|l| l.contains("--user disable ")),
        "must remove persistent enablement created by failed enable --now:\n{rt_calls}"
    );
    assert!(
        rt_calls
            .lines()
            .any(|l| l.contains("--user enable --runtime ")),
        "must restore enabled-runtime:\n{rt_calls}"
    );
    assert!(
        !rt_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "restart")),
        "must NOT restart originally inactive enabled-runtime unit:\n{rt_calls}"
    );
}

#[test]
fn round18_linux_standalone_dropin_rollback_inplace_busctl_runtime_drift_and_new_legacy_unit() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    let cfg_path = xdg_cfg.join("cryo/cryohub.toml");
    let bad_dropin = tmp.path().join("surviving-dropin.conf");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&bad_dropin, "[Service]\nEnvironment=\"EVIL=1\"\n").unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let busctl_args_file = tmp.path().join("busctl_args");
    let busctl_inplace_file = tmp.path().join("busctl_inplace");

    let stub_busctl = stub_bin.join("busctl");
    std::fs::write(&busctl_inplace_file, "0").unwrap();
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\"]", cur_exe.display()),
    )
    .unwrap();
    let cap_env = mock_busctl_capture_env_for_units(&unit_path, Some(&legacy_path));
    let print_all = mock_busctl_print_get_all_snippet();
    std::fs::write(
        &stub_busctl,
        format!(
            r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"get-property"*"Manager UnitPath"*) exit 1 ;;
  *"get-property"*"Manager Environment"*) printf '{{"type":"as","data":[]}}\n'; exit 0 ;;
esac
{cap_env}bip_val="$(cat '{bip}')"
if [ "$bip_val" = "2" ]; then
  # Skip preflight Properties.GetAll (call 1) so the in-place edit races the post-reload busctl call!
  printf '1' > '{bip}'
elif [ "$bip_val" = "1" ]; then
  printf '0' > '{bip}'
  # Modify unit IN PLACE (preserving inode!) during blocking `busctl`!
  printf '[Service]\nExecStart=/usr/bin/inplace-raced-during-busctl\n' > '{unit}'
fi
args="$(cat '{bargs}')"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{print_all}"#,
            cap_env = cap_env,
            bip = busctl_inplace_file.display(),
            unit = unit_path.display(),
            bargs = busctl_args_file.display(),
            exe = cur_exe.display(),
            print_all = print_all,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "standalone_dropin_pre" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9101\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "standalone_dropin_surviving" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=9101\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_enabled_inactive" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "open_enabled_inactive_stop_inplace" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_drift_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled-runtime\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_drift_persistent" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "rt_drift_after_disable" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "new_legacy_before_enable_pre" ] || [ "$mode" = "new_legacy_before_try_restart_pre" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9102\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "new_legacy_stopped" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    elif [ "$mode" = "contained" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "rt_drift_pre" ]; then
      printf 'rt_drift_persistent' > '{mode}'
    elif [ "$mode" = "new_legacy_before_enable_pre" ]; then
      # Plant an unexpected new legacy unit DURING daemon-reload before enable --now!
      printf '[Service]\nExecStart=/usr/bin/unexpected-legacy\n' > '{legacy}'
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "standalone_dropin_pre" ]; then
      printf 'standalone_dropin_surviving' > '{mode}'
    elif [ "$mode" = "new_legacy_before_try_restart_pre" ]; then
      # Plant an unexpected new legacy unit DURING enable before try-restart!
      printf '[Service]\nExecStart=/usr/bin/unexpected-legacy-2\n' > '{legacy}'
    fi
    exit 0
    ;;
  *" disable --now "*)
    printf 'contained' > '{mode}'
    exit 0
    ;;
  *" disable "*)
    if [ "$mode" = "rt_drift_persistent" ]; then
      # Mutate cryohub.toml DURING persistent disable before `enable --runtime`!
      printf 'public = false\nport = 9998\n' > '{cfg}'
      printf 'rt_drift_after_disable' > '{mode}'
    fi
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "open_enabled_inactive_stop_inplace" ]; then
      # Modify unit IN PLACE (preserving inode!) during `stop` before accepting RestoredInactive!
      printf '[Service]\nExecStart=/usr/bin/inplace-during-stop\n' > '{unit}'
    elif [ "$mode" = "new_legacy_before_try_restart_pre" ]; then
      printf 'new_legacy_stopped' > '{mode}'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        cfg = cfg_path.display(),
        dropin = bad_dropin.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    let open_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    let orig_cfg = b"public = false\nport = 8765\n";
    let open_expect = OpenRestoreConfigExpectation {
        path: &cfg_path,
        expected_bytes: Some(orig_cfg),
    };

    // 1. P1-1 + Round 19 P3-2: Standalone `install()` where a non-policy drop-in
    //    appears after `enable` MUST reject `try-restart` AND standalone rollback
    //    MUST refuse `systemctl restart` specifically because the surviving drop-in
    //    fails policy validation (with the previous unit's ExecStart matching busctl!).
    let prev_public_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&unit_path, &prev_public_unit).unwrap();
    std::fs::write(&mode_file, "standalone_dropin_pre").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let st_drop_err = install(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{st_drop_err:#}").contains("refused to restart previous unit")
            && format!("{st_drop_err:#}").contains("drop-in"),
        "standalone rollback must refuse restarting unit specifically due to surviving non-policy drop-in: {st_drop_err:#}"
    );
    let st_drop_calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !st_drop_calls
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "try-restart" || w == "restart")),
        "must NOT run try-restart OR rollback restart when non-policy drop-in survives:\n{st_drop_calls}"
    );
    // Round 29 P2-1: standalone rollback MUST also contain (stop + disable) the
    // rejected enabled unit when a surviving unsafe drop-in prevents restart!
    assert!(
        st_drop_calls.lines().any(|l| l.contains("disable --now")),
        "P2-1: standalone rollback must contain (disable --now) rejected enabled unit:\n{st_drop_calls}"
    );
    assert_eq!(
        std::fs::read_to_string(&mode_file).unwrap().trim(),
        "contained",
        "P2-1: rejected enabled unit must end inactive and disabled after standalone containment"
    );

    // 2a. P1-2: In-place unit edit (preserving inode!) during blocking `busctl`
    //     on an enabled-but-inactive unit MUST abort before `systemctl enable`!
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "open_enabled_inactive").unwrap();
    let snap_ip1 = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&busctl_inplace_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_ip1 = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_ip1),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_ip1:#}").contains("changed on disk before pre-enablement"),
        "in-place unit edit during busctl must abort before enablement: {err_ip1:#}"
    );
    let calls_ip1 = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_ip1
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "enable")),
        "must NOT enable unit after in-place edit during busctl:\n{calls_ip1}"
    );

    // 2b. P1-2: In-place unit edit (preserving inode!) during `stop` on an
    //     enabled-but-inactive unit MUST refuse returning `RestoredInactive`!
    std::fs::write(&busctl_inplace_file, "0").unwrap();
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "open_enabled_inactive_stop_inplace").unwrap();
    let snap_ip2 = snapshot("hub", &service_dir).unwrap().unwrap();
    let err_ip2 = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_ip2),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_ip2:#}").contains("changed on disk")
            || format!("{err_ip2:#}").contains("does not match")
            || format!("{err_ip2:#}").contains("Quarantined"),
        "in-place unit edit during stop must refuse returning RestoredInactive: {err_ip2:#}"
    );

    // 3. P3-2: Runtime-disable (`enabled-runtime`) open-mode restore where
    //    `cryohub.toml` drifts DURING `systemctl disable` before `enable --runtime`
    //    MUST refuse `enable --runtime` and quarantine!
    std::fs::write(&cfg_path, orig_cfg).unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "rt_drift_pre").unwrap();
    let snap_rtd = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_rtd = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&snap_rtd),
        None,
        false,
        Some(&open_expect),
    )
    .unwrap_err();
    assert!(
        format!("{err_rtd:#}").contains("Quarantined")
            && format!("{err_rtd:#}")
                .contains("changed on disk before open-mode service activation"),
        "config drift during enabled-runtime disable step must quarantine: {err_rtd:#}"
    );
    let calls_rtd = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_rtd
            .lines()
            .any(|l| l.contains("--user enable --runtime")),
        "must NOT run enable --runtime after config drift during disable:\n{calls_rtd}"
    );

    // 4a. P2-4 & P3-2: Newly appearing legacy unit during `daemon-reload` (when
    //     no legacy unit existed before install!) MUST be detected and rejected
    //     BEFORE `enable --now`!
    let _ = std::fs::remove_file(&legacy_path);
    std::fs::write(
        &busctl_args_file,
        format!("[\"{}\",\"daemon\",\"--public\"]", cur_exe.display()),
    )
    .unwrap();
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "new_legacy_before_enable_pre").unwrap();
    let snap_nl1 = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_nl1 = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_nl1),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_nl1:#}").contains("unexpected systemd unit")
            || format!("{err_nl1:#}").contains("refusing to enable"),
        "newly appearing legacy unit before enable --now must be rejected: {err_nl1:#}"
    );
    let calls_nl1 = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_nl1
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "enable")),
        "must NOT run enable --now when unexpected legacy unit appeared:\n{calls_nl1}"
    );
    let _ = std::fs::remove_file(&legacy_path);

    // 4b. P2-4: Newly appearing legacy unit during `enable --now` (when no
    //     legacy unit existed before install!) MUST be detected and rejected
    //     BEFORE `try-restart`!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "new_legacy_before_try_restart_pre").unwrap();
    let snap_nl2 = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_nl2 = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_nl2),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_nl2:#}").contains("not proven owned by this transaction")
            && (format!("{err_nl2:#}").contains("pre-activation")
                || format!("{err_nl2:#}").contains("try-restart")),
        "newly appearing legacy unit before try-restart must be rejected: {err_nl2:#}"
    );
    let calls_nl2 = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_nl2
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "try-restart")),
        "must NOT run try-restart when unexpected legacy unit appeared:\n{calls_nl2}"
    );
    let _ = std::fs::remove_file(&legacy_path);

    // 4c. P3-2: In-place forward unit edit during `busctl` before `enable --now`
    //     MUST be detected and rejected BEFORE `enable --now`!
    std::fs::write(&unit_path, &open_unit).unwrap();
    std::fs::write(&mode_file, "standalone_dropin_pre").unwrap();
    let snap_fip = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&busctl_inplace_file, "2").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_fip = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_fip),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_fip:#}").contains("changed after command verification")
            || format!("{err_fip:#}").contains("refusing to enable"),
        "in-place forward edit during busctl must abort before enable --now: {err_fip:#}"
    );
    let calls_fip = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_fip
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "enable")),
        "must NOT run enable --now after in-place forward unit edit during busctl:\n{calls_fip}"
    );
}

#[test]
fn round19_linux_enable_dropin_busctl_inplace_receipt_and_disappearing_legacy() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let dropin_path = unit_dir.join(format!("{label}.service.d/10-policy.conf"));
    std::fs::create_dir_all(dropin_path.parent().unwrap()).unwrap();
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let busctl_mutate_dropin_file = tmp.path().join("busctl_mutate_dropin");
    std::fs::write(&busctl_mutate_dropin_file, "0").unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\ncase \"$*\" in *\"DBus.Peer Ping\"*) exit 0 ;; esac\nif [ \"$(cat '{mutf}')\" = \"1\" ]; then\n  printf '0' > '{mutf}'\n  printf '[Service]\\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-busctl\\n' > '{dropin}'\nfi\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}",
            mutf = busctl_mutate_dropin_file.display(),
            dropin = dropin_path.display(),
            exe = cur_exe.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$mode" = "fresh_not_found" ] || [ "$mode" = "dropin_busctl_pre" ] || [ "$mode" = "dropin_enable_pre" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=[not set]\nNeedDaemonReload=no\n'
    elif [ "$mode" = "inactive_with_dropin" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "inactive_enabled_with_dropin" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "inactive_no_dropin" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "inactive_enabled_no_dropin" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "legacy_present_pre" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={legacy}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon ; ignore_errors=no }}\n'
    elif [ "$mode" = "legacy_disappeared_reloaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "loaded_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=9301\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "dropin_busctl_pre" ] || [ "$mode" = "dropin_enable_pre" ]; then
      printf 'inactive_with_dropin' > '{mode}'
    elif [ "$mode" = "fresh_not_found" ]; then
      printf 'inactive_no_dropin' > '{mode}'
    elif [ "$mode" = "legacy_present_pre" ]; then
      rm -f '{legacy}'
      printf 'legacy_disappeared_reloaded' > '{mode}'
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "inactive_with_dropin" ]; then
      # Mutate harmless drop-in into non-policy drop-in DURING `systemctl enable`!
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-enable\n' > '{dropin}'
      printf 'inactive_enabled_with_dropin' > '{mode}'
    elif [ "$mode" = "inactive_no_dropin" ]; then
      printf 'inactive_enabled_no_dropin' > '{mode}'
    fi
    exit 0
    ;;
  *" start "*)
    printf 'loaded_active' > '{mode}'
    exit 0
    ;;
  *" disable --now "*)
    printf 'contained' > '{mode}'
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        dropin = dropin_path.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1a. P1-1: Previously harmless policy-only drop-in (`TimeoutStopSec=30`)
    //     mutated DURING blocking `busctl` on an inactive/first installation
    //     MUST reject BEFORE `enable` and MUST NEVER activate (`start` / `try-restart` / `restart`)!
    let _ = std::fs::remove_file(&unit_path);
    let _ = std::fs::remove_file(&legacy_path);
    std::fs::write(&dropin_path, "[Service]\nTimeoutStopSec=30\n").unwrap();
    std::fs::write(&busctl_mutate_dropin_file, "1").unwrap();
    std::fs::write(&mode_file, "dropin_busctl_pre").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_1a = install_transactional(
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
    assert_eq!(
        std::fs::read_to_string(&busctl_mutate_dropin_file).unwrap(),
        "0",
        "harmless drop-in must have passed pre-busctl check and mutated during busctl"
    );
    assert!(
        is_clean_install_error(&err_1a) && format!("{err_1a:#}").contains("drop-in"),
        "harmless drop-in modified during busctl must abort cleanly before enable: {err_1a:#}"
    );
    let calls_1a = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_1a.lines().any(|l| l
            .split_whitespace()
            .any(|w| matches!(w, "enable" | "start" | "try-restart" | "restart"))),
        "must NOT enable or activate after drop-in changed during busctl:\n{calls_1a}"
    );

    // 1b. P1-1: Previously harmless policy-only drop-in mutated DURING `enable`
    //     on an inactive/first installation MUST be rejected AFTER `enable` and
    //     BEFORE `start`, rolling back enablement without ever activating!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&dropin_path, "[Service]\nTimeoutStopSec=30\n").unwrap();
    std::fs::write(&busctl_mutate_dropin_file, "0").unwrap();
    std::fs::write(&mode_file, "dropin_enable_pre").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_1b = install_transactional(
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
        format!("{err_1b:#}").contains("drop-in"),
        "drop-in modified during enable must be rejected before start: {err_1b:#}"
    );
    let calls_1b = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        calls_1b
            .lines()
            .any(|l| l.split_whitespace().any(|w| w == "enable")
                && !l.split_whitespace().any(|w| w == "--now")),
        "expected separated systemctl enable (without --now) call:\n{calls_1b}"
    );
    assert!(
        !calls_1b.lines().any(|l| {
            let mut ws = l.split_whitespace();
            ws.any(|w| w == "enable") && l.split_whitespace().any(|w| w == "--now")
        }),
        "enable call must NEVER pass --now:\n{calls_1b}"
    );
    assert!(
        !calls_1b.lines().any(|l| l
            .split_whitespace()
            .any(|w| matches!(w, "start" | "try-restart" | "restart"))),
        "must NOT start/restart after drop-in changed during enable:\n{calls_1b}"
    );
    assert!(
        calls_1b
            .lines()
            .any(|l| l.contains("--user disable --now ")),
        "failed post-enable check must undo enablement via disable --now:\n{calls_1b}"
    );
    let _ = std::fs::remove_file(&dropin_path);

    // 2. P2-3: In-place edit (preserving inode!) of a receipt-owned unit MUST
    //    NOT be overwritten by a subsequent transactional install OR deleted/
    //    overwritten by rollback (`restore_snapshot_with_receipt` with `None` or `Some(&snap)`).
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&mode_file, "fresh_not_found").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let receipt = install_transactional(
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
    let orig_id = regular_file_identity(&unit_path).unwrap();
    let operator_edit = "[Service]\nExecStart=/usr/local/bin/operator-inplace-edit\n";
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&unit_path)
            .unwrap();
        f.write_all(operator_edit.as_bytes()).unwrap();
    }
    assert_eq!(
        regular_file_identity(&unit_path),
        Some(orig_id),
        "test requires same-inode in-place edit"
    );
    // 2a. Second transactional install with receipt refuses cleanly without overwriting!
    let err_2a = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        None,
        Some(&receipt),
    )
    .unwrap_err();
    assert!(is_clean_install_error(&err_2a));
    assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), operator_edit);
    // 2b. Rollback removal (`snap = None`) refuses without deleting operator's edit!
    let err_2b =
        restore_snapshot_with_receipt("hub", &service_dir, None, Some(&receipt), true, None)
            .unwrap_err();
    assert!(
        format!("{err_2b:#}").contains("modified in place"),
        "receipt-based removal must refuse in-place edited unit: {err_2b:#}"
    );
    assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), operator_edit);
    // 2c. Snapshot restore (`snap = Some`) refuses without overwriting operator's edit!
    let fake_snap = ServiceSnapshot {
        files: vec![(
            unit_path.clone(),
            b"[Service]\nExecStart=/tmp/old\n".to_vec(),
        )],
        file_modes: vec![0o644],
        file_identities: vec![None],
        unit_file_state: "enabled".into(),
        was_active: true,
        was_liveness_uncertain: false,
        has_unverified_drop_ins: false,
        preserve_shutdown: false,
    };
    let err_2c = restore_snapshot_with_receipt(
        "hub",
        &service_dir,
        Some(&fake_snap),
        Some(&receipt),
        true,
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_2c:#}").contains("modified in place"),
        "snapshot restore must refuse in-place edited receipt unit: {err_2c:#}"
    );
    assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), operator_edit);

    // 3a. P2-4: Disappearing legacy unit BEFORE transactional install enumeration
    //     MUST be caught and rejected cleanly!
    let _ = std::fs::remove_file(&unit_path);
    let legacy_text = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );
    std::fs::write(&legacy_path, &legacy_text).unwrap();
    std::fs::write(&mode_file, "legacy_present_pre").unwrap();
    let snap_leg = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::remove_file(&legacy_path).unwrap();
    std::fs::write(&mode_file, "fresh_not_found").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_3a = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_leg),
        None,
    )
    .unwrap_err();
    assert!(
        is_clean_install_error(&err_3a) && format!("{err_3a:#}").contains("disappeared"),
        "disappearing legacy unit before install enumeration must abort cleanly: {err_3a:#}"
    );
    assert!(!unit_path.exists());

    // 3b. P2-4: Disappearing legacy unit DURING `daemon-reload` MUST be caught
    //     by bidirectional local-unit verification BEFORE `enable` or `start`!
    std::fs::write(&legacy_path, &legacy_text).unwrap();
    std::fs::write(&mode_file, "legacy_present_pre").unwrap();
    let snap_leg2 = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_3b = install_transactional(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_leg2),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_3b:#}").contains("disappeared"),
        "disappearing legacy unit during daemon-reload must be rejected before enable: {err_3b:#}"
    );
    let calls_3b = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_3b.lines().any(|l| l
            .split_whitespace()
            .any(|w| matches!(w, "enable" | "start" | "try-restart" | "restart"))),
        "must NOT enable or start after legacy unit disappeared during daemon-reload:\n{calls_3b}"
    );
}

#[test]
fn round20_linux_post_busctl_new_dropin_initial_inspect_and_disabled_restore() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg-config");
    let stub_bin = tmp.path().join("stub-bin");
    let service_dir = tmp.path().join("hub-state");
    let unit_dir = xdg_cfg.join("systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let new_dropin = unit_dir.join(format!("{label}.service.d/99-late-env.conf"));
    std::fs::create_dir_all(new_dropin.parent().unwrap()).unwrap();
    let cur_exe = std::env::current_exe().unwrap();

    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode");
    let busctl_count_file = tmp.path().join("busctl_count");
    let busctl_plant_second_file = tmp.path().join("busctl_plant_second");
    let show_inplace_file = tmp.path().join("show_inplace");
    std::fs::write(&busctl_count_file, "0").unwrap();
    std::fs::write(&busctl_plant_second_file, "0").unwrap();
    std::fs::write(&show_inplace_file, "0").unwrap();

    let stub_busctl = stub_bin.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    std::fs::write(
        &stub_busctl,
        format!(
            "#!/bin/sh\ncase \"$*\" in *\"DBus.Peer Ping\"*) exit 0 ;; esac\nc=\"$(cat '{cnt}')\"\nc=$((c + 1))\nprintf '%s' \"$c\" > '{cnt}'\nif [ \"$(cat '{plant}')\" = \"1\" ] && [ \"$c\" = \"2\" ]; then\n  printf '[Service]\\nEnvironment=XDG_CONFIG_HOME=/tmp/late-env\\n' > '{dropin}'\n  printf 'late_new_dropin_loaded' > '{mode}'\nfi\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}",
            cnt = busctl_count_file.display(),
            plant = busctl_plant_second_file.display(),
            dropin = new_dropin.display(),
            mode = mode_file.display(),
            exe = cur_exe.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stub_systemctl = stub_bin.join("systemctl");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
mode="$(cat '{mode}')"
case "$*" in
  *" show "*)
    if [ "$(cat '{show_ip}')" = "1" ]; then
      printf '0' > '{show_ip}'
      printf '[Service]\nExecStart=/usr/local/bin/edited-during-show\n' > '{unit}'
    fi
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=[not set]\nNeedDaemonReload=no\n'
    elif [ "$mode" = "inactive_no_dropin" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "enabled_no_dropin" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "late_new_dropin_loaded" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "quarantine_active" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=9401\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "quarantine_still_active_rt" ]; then
      printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled-runtime\nFragmentPath={unit}\nDropInPaths={dropin}\nMainPID=9401\nControlGroup=/user.slice/test.service\nTasksCurrent=1\nNeedDaemonReload=no\n'
    elif [ "$mode" = "disabled_inactive" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    elif [ "$mode" = "disabled_inactive_stop_ip" ]; then
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\nExecStart={{ path={exe} ; argv[]={exe} daemon --public ; ignore_errors=no }}\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath={unit}\nDropInPaths=\nMainPID=0\nControlGroup=\nTasksCurrent=0\nNeedDaemonReload=no\n'
    fi
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "fresh_not_found" ]; then
      printf 'inactive_no_dropin' > '{mode}'
    fi
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "inactive_no_dropin" ]; then
      printf 'enabled_no_dropin' > '{mode}'
    fi
    exit 0
    ;;
  *" disable --now "*)
    if [ "$mode" = "quarantine_active" ]; then
      # Edit unit IN PLACE during initial quarantine `disable --now` while unit stays enabled-runtime + active!
      printf '[Service]\nExecStart=/usr/local/bin/edited-during-quarantine\n' > '{unit}'
      printf 'quarantine_still_active_rt' > '{mode}'
      exit 0
    fi
    printf 'contained' > '{mode}'
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "disabled_inactive_stop_ip" ]; then
      printf '[Service]\nExecStart=/usr/local/bin/edited-during-disabled-stop\n' > '{unit}'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        show_ip = show_inplace_file.display(),
        unit = unit_path.display(),
        dropin = new_dropin.display(),
        exe = cur_exe.display(),
    );
    std::fs::write(&stub_systemctl, script).unwrap();
    std::fs::set_permissions(&stub_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &stub_bin,
        &[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_cfg.as_path()),
        ],
    );

    // 1. Round 20 P1-1: Second (post-enable, pre-start) `busctl` invocation
    //    introduces a brand-new drop-in while preserving ExecStartEx argv ->
    //    post-busctl state refresh catches DropInPaths change with ZERO activation!
    let _ = std::fs::remove_file(&unit_path);
    let _ = std::fs::remove_file(&new_dropin);
    std::fs::write(&busctl_count_file, "0").unwrap();
    std::fs::write(&busctl_plant_second_file, "1").unwrap();
    std::fs::write(&mode_file, "fresh_not_found").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_p1 = install_transactional(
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
    assert_eq!(
        std::fs::read_to_string(&busctl_count_file).unwrap(),
        "2",
        "must have reached the second (post-enable) busctl invocation"
    );
    assert!(
        format!("{err_p1:#}").contains("DropInPaths changed"),
        "new drop-in loaded during second busctl must be rejected: {err_p1:#}"
    );
    let calls_p1 = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_p1.lines().any(|l| l
            .split_whitespace()
            .any(|w| matches!(w, "start" | "try-restart" | "restart"))),
        "must NOT activate service after new drop-in loaded during second busctl:\n{calls_p1}"
    );
    let _ = std::fs::remove_file(&new_dropin);
    std::fs::write(&busctl_plant_second_file, "0").unwrap();

    let valid_unit = format!(
        "[Service]\nExecStart=\"{}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cur_exe.display(),
        xdg_cfg.display()
    );

    // 2a. Round 20 P2-1: `snapshot()` rejects in-place edit arriving during initial `systemctl show`.
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "disabled_inactive").unwrap();
    std::fs::write(&show_inplace_file, "1").unwrap();
    let err_snap = snapshot("hub", &service_dir).unwrap_err();
    assert!(
        format!("{err_snap:#}").contains("changed on disk"),
        "snapshot must reject in-place edit during systemctl show: {err_snap:#}"
    );

    // 2b. Round 20 P2-1: Standalone `install()` rejects in-place edit during initial `systemctl show`
    //     without overwriting the operator's edit!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "disabled_inactive").unwrap();
    std::fs::write(&show_inplace_file, "1").unwrap();
    let err_inst_ip = install(
        "hub",
        &service_dir,
        &cur_exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{err_inst_ip:#}").contains("changed on disk"),
        "standalone install must reject in-place edit during initial show: {err_inst_ip:#}"
    );
    assert!(
        std::fs::read_to_string(&unit_path)
            .unwrap()
            .contains("edited-during-show"),
        "operator in-place edit during initial show must be preserved"
    );

    // 2c. Round 20 P2-1: `uninstall()` rejects in-place edit during initial `systemctl show`
    //     without calling `disable --now` or deleting the operator's edit!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "disabled_inactive").unwrap();
    std::fs::write(&show_inplace_file, "1").unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_uninst = uninstall("hub", &service_dir).unwrap_err();
    assert!(
        format!("{err_uninst:#}").contains("changed on disk"),
        "uninstall must reject in-place edit during initial show: {err_uninst:#}"
    );
    assert!(
        std::fs::read_to_string(&unit_path)
            .unwrap()
            .contains("edited-during-show"),
        "uninstall must preserve operator edit made during initial show"
    );
    let calls_uninst = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_uninst.lines().any(|l| l.contains("disable")),
        "uninstall must NOT call disable after in-place edit during initial show:\n{calls_uninst}"
    );

    // 3a. Round 20 P2-2: Quarantine halts before `disable --runtime --now` / `stop`
    //     and preserves unit when an in-place edit occurs during initial `disable --now`!
    std::fs::write(
        &new_dropin,
        "[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/bad\n",
    )
    .unwrap();
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "quarantine_active").unwrap();
    let snap_q = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&log_file, "").unwrap();
    let err_q = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_q), None, true, None)
        .unwrap_err();
    assert!(
        format!("{err_q:#}").contains("local unit identity or contents changed"),
        "quarantine must halt on in-place edit during disable --now: {err_q:#}"
    );
    let calls_q = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls_q
            .lines()
            .any(|l| l.contains("--runtime") || l.split_whitespace().any(|w| w == "stop")),
        "quarantine must NOT run runtime disable or stop after in-place edit:\n{calls_q}"
    );
    assert!(
        unit_path.exists()
            && std::fs::read_to_string(&unit_path)
                .unwrap()
                .contains("edited-during-quarantine"),
        "in-place edited unit must not be deleted during quarantine"
    );
    let _ = std::fs::remove_file(&new_dropin);

    // 3b. Round 20 P2-2: Disabled, inactive restoration (`unit_file_state = "disabled"`,
    //     `was_active = false`) MUST reject an in-place edit during `stop` instead of
    //     returning `RestoredInactive`!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "disabled_inactive").unwrap();
    let snap_dis = snapshot("hub", &service_dir).unwrap().unwrap();
    assert_eq!(snap_dis.unit_file_state, "disabled");
    assert!(!snap_dis.was_active);
    std::fs::write(&mode_file, "disabled_inactive_stop_ip").unwrap();
    let err_dis =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_dis), None, false, None)
            .unwrap_err();
    assert!(
        format!("{err_dis:#}").contains("changed on disk before post-stop"),
        "disabled inactive restore must reject in-place edit during stop: {err_dis:#}"
    );
    assert!(
        format!("{err_dis:#}").contains("backup(s) saved to"),
        "disabled inactive restore in-place edit must preserve recovery backup: {err_dis:#}"
    );
}

#[test]
fn round21_linux_enablement_inplace_edit_and_enabled_inactive_becomes_active() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let config_home = tmp.path().join("config");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd").join("user");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode.txt");
    let show_count_file = tmp.path().join("show_count.txt");
    let busctl_count_file = tmp.path().join("busctl_count.txt");
    let active_flag_file = tmp.path().join("became_active.flag");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let valid_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let busctl_out = format!(
        r#"{{"type":"a(sasasttttuii)","data":[["{exe_str}",["{exe_str}","daemon","--public"],[],0,0,0,0,0,0,0]]}}"#
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode=$(cat "{mode}" 2>/dev/null || echo "")
case "$*" in
  *show*)
    n=$(cat "{show_cnt}" 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > "{show_cnt}"
    case "$mode" in
      snap_disabled_inactive)
        echo "LoadState=loaded"
        echo "ActiveState=inactive"
        echo "SubState=dead"
        echo "MainPID=0"
        echo "UnitFileState=disabled"
        echo "FragmentPath={unit}"
        echo "DropInPaths="
        echo "ControlGroup="
        echo "TasksCurrent=0"
        echo "NeedDaemonReload=no"
        exit 0
        ;;
      restore_disable_edit_on_show)
        # Call 1 = pre-restore verify, Call 2 = post-daemon-reload,
        # Call 3 = post-busctl verify_effective_systemd_public_auth refresh,
        # Call 4 = restore_systemd_enablement's blocking `systemctl show` right before `disable`!
        if [ "$n" -eq 4 ]; then
          printf '\n# external in-place edit during restore_systemd_enablement show\n' >> "{unit}"
        fi
        echo "LoadState=loaded"
        echo "ActiveState=inactive"
        echo "SubState=dead"
        echo "MainPID=0"
        echo "UnitFileState=enabled"
        echo "FragmentPath={unit}"
        echo "DropInPaths="
        echo "ControlGroup="
        echo "TasksCurrent=0"
        echo "NeedDaemonReload=no"
        exit 0
        ;;
      snap_masked_inactive)
        echo "LoadState=loaded"
        echo "ActiveState=inactive"
        echo "SubState=dead"
        echo "MainPID=0"
        echo "UnitFileState=masked"
        echo "FragmentPath={unit}"
        echo "DropInPaths="
        echo "ControlGroup="
        echo "TasksCurrent=0"
        echo "NeedDaemonReload=no"
        exit 0
        ;;
      restore_mask_edit_on_show)
        if [ "$n" -eq 4 ]; then
          printf '\n# external in-place edit during mask show\n' >> "{unit}"
        fi
        echo "LoadState=loaded"
        echo "ActiveState=inactive"
        echo "SubState=dead"
        echo "MainPID=0"
        echo "UnitFileState=disabled"
        echo "FragmentPath={unit}"
        echo "DropInPaths="
        echo "ControlGroup="
        echo "TasksCurrent=0"
        echo "NeedDaemonReload=no"
        exit 0
        ;;
      snap_enabled_inactive)
        echo "LoadState=loaded"
        echo "ActiveState=inactive"
        echo "SubState=dead"
        echo "MainPID=0"
        echo "UnitFileState=enabled"
        echo "FragmentPath={unit}"
        echo "DropInPaths="
        echo "ControlGroup="
        echo "TasksCurrent=0"
        echo "NeedDaemonReload=no"
        exit 0
        ;;
      restore_enabled_inactive_active_during_final_busctl)
        if [ -f "{active_flag}" ]; then
          echo "LoadState=loaded"
          echo "ActiveState=active"
          echo "SubState=running"
          echo "MainPID=9876"
          echo "UnitFileState=enabled"
          echo "FragmentPath={unit}"
          echo "DropInPaths="
          echo "ControlGroup=/user.slice/cryo"
          echo "TasksCurrent=1"
          echo "NeedDaemonReload=no"
        else
          echo "LoadState=loaded"
          echo "ActiveState=inactive"
          echo "SubState=dead"
          echo "MainPID=0"
          echo "UnitFileState=enabled"
          echo "FragmentPath={unit}"
          echo "DropInPaths="
          echo "ControlGroup="
          echo "TasksCurrent=0"
          echo "NeedDaemonReload=no"
        fi
        exit 0
        ;;
    esac
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        show_cnt = show_count_file.display(),
        unit = unit_path.display(),
        active_flag = active_flag_file.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    let busctl_script = format!(
        r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"get-property"*"Manager Environment"*) printf '{{"type":"as","data":[]}}\n'; exit 0 ;;
esac
mode=$(cat "{mode}" 2>/dev/null || echo "")
n=$(cat "{busctl_cnt}" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "{busctl_cnt}"
if [ "$mode" = "restore_enabled_inactive_active_during_final_busctl" ] && [ "$n" -eq 2 ]; then
  # Simulate unit becoming active during the final post-stop busctl verification!
  touch "{active_flag}"
fi
__exec_ex='{busctl_out}'
{get_all}exit 0
"#,
        mode = mode_file.display(),
        busctl_cnt = busctl_count_file.display(),
        active_flag = active_flag_file.display(),
        busctl_out = busctl_out,
        get_all = get_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("HOME", tmp.path()),
        ],
    );

    // 1a. P2-1 (`disable`): In-place edit during `restore_systemd_enablement`'s
    //     blocking `systemctl show` MUST fail with ZERO `disable` calls!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "snap_disabled_inactive").unwrap();
    let snap_dis = snapshot("hub", &service_dir).unwrap().unwrap();
    assert_eq!(snap_dis.unit_file_state, "disabled");
    assert!(!snap_dis.was_active);

    let _ = std::fs::remove_file(&log_file);
    std::fs::write(&show_count_file, "0").unwrap();
    std::fs::write(&mode_file, "restore_disable_edit_on_show").unwrap();
    let err_dis =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_dis), None, true, None)
            .unwrap_err();
    assert!(
        format!("{err_dis:#}").contains("changed on disk before disable"),
        "expected in-place edit rejection before disable, got: {err_dis:#}"
    );
    let logged_dis = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        !logged_dis.contains("disable"),
        "must record ZERO systemctl disable calls when unit changed in place during show:\n{logged_dis}"
    );

    // 1b. P2-1 (`mask`): In-place edit during `restore_systemd_enablement`'s
    //     blocking `systemctl show` before `mask` MUST fail with ZERO `mask` calls!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "snap_masked_inactive").unwrap();
    let snap_mask = snapshot("hub", &service_dir).unwrap().unwrap();
    assert_eq!(snap_mask.unit_file_state, "masked");

    let _ = std::fs::remove_file(&log_file);
    std::fs::write(&show_count_file, "0").unwrap();
    std::fs::write(&mode_file, "restore_mask_edit_on_show").unwrap();
    let err_mask =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_mask), None, true, None)
            .unwrap_err();
    assert!(
        format!("{err_mask:#}").contains("changed on disk before mask"),
        "expected in-place edit rejection before mask, got: {err_mask:#}"
    );
    let logged_mask = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        !logged_mask.contains("mask"),
        "must record ZERO systemctl mask calls when unit changed in place during show:\n{logged_mask}"
    );

    // 2. P2-2: Originally enabled, inactive unit that becomes active during the
    //    final post-stop `busctl` command verification MUST NOT return `RestoredInactive`!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&mode_file, "snap_enabled_inactive").unwrap();
    let snap_en = snapshot("hub", &service_dir).unwrap().unwrap();
    assert_eq!(snap_en.unit_file_state, "enabled");
    assert!(!snap_en.was_active);

    let _ = std::fs::remove_file(&log_file);
    let _ = std::fs::remove_file(&active_flag_file);
    std::fs::write(&show_count_file, "0").unwrap();
    std::fs::write(&busctl_count_file, "0").unwrap();
    std::fs::write(
        &mode_file,
        "restore_enabled_inactive_active_during_final_busctl",
    )
    .unwrap();
    let err_act =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_en), None, true, None)
            .unwrap_err();
    assert!(
        format!("{err_act:#}").contains("became active or uncertain")
            && format!("{err_act:#}").contains("RestoredInactive"),
        "enabled-inactive unit that became active during final busctl verification must NOT report RestoredInactive: {err_act:#}"
    );
}

#[test]
fn round22_linux_install_busctl_state_active_rollback_drift_and_legacy_only_rollback() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("config");
    let bin_dir = tmp.path().join("bin");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode.txt");
    let busctl_cnt_file = tmp.path().join("busctl_cnt.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let frag_file = tmp.path().join("frag.txt");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let valid_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let busctl_out = format!(
        r#"{{"type":"a(sasasttttuii)","data":[["{exe_str}",["{exe_str}","daemon","--public"],[],0,0,0,0,0,0,0]]}}"#
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo "")"
case "$*" in
  *" show "*)
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    fp="$(cat "{fp}" 2>/dev/null || echo "{unit}")"
    if [ "$act" = "active" ]; then
      pid=7777
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths="
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "legacy_only_fail_activate" ]; then
      if [ -f "{unit}" ]; then
        echo "{unit}" > "{fp}"
      else
        echo "{legacy}" > "{fp}"
      fi
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" disable --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "legacy_only_fail_activate" ] && [ -f "{unit}" ]; then
      exit 1
    fi
    if [ "$mode" = "active_restore_drift_on_restart" ]; then
      echo "enabled" > "{en}"
      echo "active" > "{act}"
      exit 0
    fi
    if [ "$mode" = "active_restore_foreign_on_restart" ]; then
      echo "/etc/systemd/user/foreign.service" > "{fp}"
      echo "active" > "{act}"
      exit 0
    fi
    if [ "$mode" = "install_activate_stays_inactive" ]; then
      echo "inactive" > "{act}"
      exit 0
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" try-restart "*)
    if [ "$mode" = "legacy_only_fail_activate" ] && [ -f "{unit}" ]; then
      exit 1
    fi
    if [ "$mode" = "install_activate_stays_inactive" ]; then
      echo "inactive" > "{act}"
      exit 0
    fi
    # try-restart ONLY restarts if already active!
    if [ "$(cat "{act}")" = "active" ]; then
      echo "active" > "{act}"
    fi
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "install_activate_stays_inactive" ]; then
      echo "inactive" > "{act}"
      exit 0
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        fp = frag_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    let busctl_script = format!(
        r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"get-property"*"Manager UnitPath"*) exit 1 ;;
  *"get-property"*"Manager Environment"*) printf '{{"type":"as","data":[]}}\n'; exit 0 ;;
esac
mode="$(cat "{mode}" 2>/dev/null || echo "")"
n="$(cat "{cnt}" 2>/dev/null || echo 0)"
n=$((n + 1))
echo "$n" > "{cnt}"
# Call 1 is preflight Properties.GetAll on an already-loaded unit; call 2 is
# post-reload busctl; call 3 is pre-activation busctl (Round 31 P2-1).
if [ "$mode" = "install_stops_during_busctl2" ] && [ "$n" -eq 3 ]; then
  echo "inactive" > "{act}"
elif [ "$mode" = "install_disables_during_busctl2" ] && [ "$n" -eq 3 ]; then
  echo "disabled" > "{en}"
elif [ "$mode" = "active_restore_drift_during_busctl2" ] && [ "$n" -eq 2 ]; then
  echo "enabled" > "{en}"
fi
__exec_ex='{busctl_out}'
{get_all}exit 0
"#,
        mode = mode_file.display(),
        cnt = busctl_cnt_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        busctl_out = busctl_out,
        get_all = get_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 1a. P2-1: Initially active unit stops during the 2nd `busctl` verification ->
    //     `install` MUST select `restart` (NOT `try-restart`) and leave it active + enabled!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&active_file, "active").unwrap();
    std::fs::write(&enabled_file, "enabled").unwrap();
    std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
    std::fs::write(&busctl_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "install_stops_during_busctl2").unwrap();
    let _ = std::fs::remove_file(&log_file);
    install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap();
    let log_1a = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log_1a.contains("restart") && !log_1a.contains("try-restart"),
        "stopping during 2nd busctl must choose `restart` instead of `try-restart`:\n{log_1a}"
    );
    assert_eq!(
        std::fs::read_to_string(&active_file).unwrap().trim(),
        "active"
    );

    // 1b. P2-1: Enablement drifts to `disabled` during the 2nd `busctl` verification ->
    //     `install` MUST fail and roll back with ZERO activation calls!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&active_file, "inactive").unwrap();
    std::fs::write(&enabled_file, "disabled").unwrap();
    std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
    std::fs::write(&busctl_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "install_disables_during_busctl2").unwrap();
    let _ = std::fs::remove_file(&log_file);
    let err_1b = install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{err_1b:#}").contains("did not persist enabled state"),
        "expected enablement drift rejection: {err_1b:#}"
    );
    let log_1b = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !log_1b.contains(" start ")
            && !log_1b.contains(" restart ")
            && !log_1b.contains(" try-restart "),
        "enablement drift before activation must NOT invoke start/restart/try-restart:\n{log_1b}"
    );

    // 1c. P2-1 / Round 23 P3-1: Activation exits 0 but unit remains inactive ->
    //     `install` MUST fail AND roll back original unit bytes, disabled state,
    //     inactive state, disable --now cleanup, and daemon-reload!
    let orig_1c_unit = format!(
        "[Unit]\nDescription=Original Before 1c\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\"\nEnvironment=\"PATH=/usr/bin:/bin\"\n\n[Install]\nWantedBy=default.target\n"
    );
    std::fs::write(&unit_path, &orig_1c_unit).unwrap();
    std::fs::write(&active_file, "inactive").unwrap();
    std::fs::write(&enabled_file, "disabled").unwrap();
    std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
    std::fs::write(&busctl_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "install_activate_stays_inactive").unwrap();
    let _ = std::fs::remove_file(&log_file);
    let err_1c = install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{err_1c:#}").contains("did not leave")
            && format!("{err_1c:#}").contains("active with a live PID"),
        "post-activation inactive state must fail install: {err_1c:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).unwrap(),
        orig_1c_unit,
        "1c rollback must restore exact original unit bytes"
    );
    assert_eq!(
        std::fs::read_to_string(&enabled_file).unwrap().trim(),
        "disabled",
        "1c rollback must restore disabled enablement"
    );
    assert_eq!(
        std::fs::read_to_string(&active_file).unwrap().trim(),
        "inactive",
        "1c rollback must keep unit inactive"
    );
    let log_1c = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log_1c.contains("--user disable --now ")
            && log_1c
                .lines()
                .filter(|l| l.contains("daemon-reload"))
                .count()
                >= 2,
        "1c rollback must run disable --now and rollback daemon-reload:\n{log_1c}"
    );

    // 2a. P2-2: Active rollback (`disabled`, `was_active = true`) where unit drifts
    //     to `enabled` during final pre-restart `busctl` MUST refuse to restart!
    std::fs::write(&unit_path, &valid_unit).unwrap();
    std::fs::write(&active_file, "active").unwrap();
    std::fs::write(&enabled_file, "disabled").unwrap();
    std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
    std::fs::write(&mode_file, "normal").unwrap();
    let snap_dis_act = snapshot("hub", &service_dir).unwrap().unwrap();
    assert_eq!(snap_dis_act.unit_file_state, "disabled");
    assert!(snap_dis_act.was_active);

    std::fs::write(&busctl_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "active_restore_drift_during_busctl2").unwrap();
    let _ = std::fs::remove_file(&log_file);
    let err_2a =
        restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_dis_act), None, true, None)
            .unwrap_err();
    assert!(
        format!("{err_2a:#}").contains("enablement drifted during final pre-restart"),
        "expected pre-restart enablement drift failure: {err_2a:#}"
    );
    let log_2a = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !log_2a.contains(" restart "),
        "must NOT invoke restart after pre-restart enablement drift:\n{log_2a}"
    );

    // 2b. P2-2: Active rollback where unit drifts to `enabled` (or foreign FragmentPath)
    //     DURING `systemctl restart` MUST refuse to return `RestoredActive`!
    for (mode_name, expected_substr) in [
        (
            "active_restore_drift_on_restart",
            "enablement drifted after restart",
        ),
        ("active_restore_foreign_on_restart", "external FragmentPath"),
    ] {
        std::fs::write(&unit_path, &valid_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_iter = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, mode_name).unwrap();
        let err_2b =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_iter), None, true, None)
                .unwrap_err();
        assert!(
            format!("{err_2b:#}").contains(expected_substr),
            "{mode_name}: expected '{expected_substr}', got: {err_2b:#}"
        );
    }

    // 3. P2-4: Standalone `install()` with an originally active LEGACY-ONLY
    //    service (`disabled`, `active` at `~/.local/share/systemd/user/`, NO
    //    primary unit) fails activation -> rollback removes primary unit,
    //    reloads systemd, verifies legacy unit, AND restarts the legacy service!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&legacy_path, &valid_unit).unwrap();
    std::fs::write(&active_file, "active").unwrap();
    std::fs::write(&enabled_file, "disabled").unwrap();
    std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
    std::fs::write(&busctl_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "legacy_only_fail_activate").unwrap();
    let _ = std::fs::remove_file(&log_file);
    let err_3 = install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{err_3:#}").contains("failed"),
        "expected failed activation error: {err_3:#}"
    );
    assert!(
        !unit_path.exists() && legacy_path.exists(),
        "rollback must remove newly created primary unit and preserve legacy unit"
    );
    assert_eq!(
        std::fs::read_to_string(&active_file).unwrap().trim(),
        "active",
        "standalone rollback MUST restart an originally active legacy-only service!"
    );
    assert_eq!(
        std::fs::read_to_string(&enabled_file).unwrap().trim(),
        "disabled",
        "originally disabled-active legacy service must remain disabled after restart"
    );
    let log_3 = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log_3.contains("--user restart"),
        "expected rollback restart of legacy-only unit in log:\n{log_3}"
    );
}

#[test]
fn round23_linux_main_format_rollback_post_activate_stale_migration_drift_and_foreign_inactive() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("config");
    let bin_dir = tmp.path().join("bin");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let log_file = tmp.path().join("systemctl.log");
    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let frag_file = tmp.path().join("frag.txt");
    let show_cnt_file = tmp.path().join("show_cnt.txt");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    // Actual `main`-format unit: ONLY `Environment="PATH=..."` (NO `XDG_CONFIG_HOME` line)!
    let main_format_unit = format!(
        "[Unit]\nDescription=Cryochamber hub\n\n[Service]\nType=simple\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nWorkingDirectory={}\nEnvironment=\"PATH=/usr/bin:/bin\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
        service_dir.display()
    );
    let modern_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let busctl_out = format!(
        r#"{{"type":"a(sasasttttuii)","data":[["{exe_str}",["{exe_str}","daemon","--public"],[],0,0,0,0,0,0,0]]}}"#
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo "")"
case "$*" in
  *" show "*)
    n="$(cat "{scnt}" 2>/dev/null || echo 0)"
    n=$((n + 1))
    echo "$n" > "{scnt}"
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    fp="$(cat "{fp}" 2>/dev/null || echo "{unit}")"
    if [ "$mode" = "mig_becomes_inactive_before_delete" ] && [ "$n" -eq 8 ]; then
      # Calls 6-7 are post-activation check + busctl refresh; Call 8 is legacy migration's pre-delete check!
      act="inactive"
      echo "inactive" > "{act}"
    elif [ "$mode" = "mig_becomes_foreign_before_delete" ] && [ "$n" -eq 8 ]; then
      fp="/etc/systemd/user/foreign.service"
      echo "$fp" > "{fp}"
    elif [ "$mode" = "mig_becomes_inactive_after_reload" ] && [ "$n" -eq 9 ]; then
      # Call 9 is post-migration daemon-reload check!
      act="inactive"
      echo "inactive" > "{act}"
    fi
    if [ "$act" = "active" ]; then
      pid=8888
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths="
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "main_format_legacy_fail_activate" ]; then
      if [ -f "{unit}" ]; then
        echo "{unit}" > "{fp}"
      else
        echo "{legacy}" > "{fp}"
      fi
    elif [ "$mode" = "mig_becomes_inactive_before_delete" ] || [ "$mode" = "mig_becomes_foreign_before_delete" ] || [ "$mode" = "mig_becomes_inactive_after_reload" ]; then
      if [ -f "{unit}" ]; then
        echo "{unit}" > "{fp}"
      fi
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" disable --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "post_activate_inplace_edit" ]; then
      printf '\n# externally modified in place during start\n' >> "{unit}"
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" try-restart "*)
    if [ "$mode" = "main_format_legacy_fail_activate" ] && [ -f "{unit}" ]; then
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "main_format_legacy_fail_activate" ] && [ -f "{unit}" ]; then
      exit 1
    fi
    if [ "$mode" = "foreign_and_inactive_on_restart" ]; then
      echo "/etc/systemd/user/foreign.service" > "{fp}"
      echo "inactive" > "{act}"
      exit 0
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        scnt = show_cnt_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        fp = frag_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let busctl_path = bin_dir.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    std::fs::write(
        &busctl_path,
        format!("#!/bin/sh\n__exec_ex='{busctl_out}'\n{get_all}exit 0\n"),
    )
    .unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 1. P2-1: Standalone Linux rollback restarts an originally active, disabled
    //    `main`-format legacy-only unit (ONLY `Environment="PATH=..."`, NO `XDG_CONFIG_HOME`)!
    let _ = std::fs::remove_file(&unit_path);
    std::fs::write(&legacy_path, &main_format_unit).unwrap();
    std::fs::write(&active_file, "active").unwrap();
    std::fs::write(&enabled_file, "disabled").unwrap();
    std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
    std::fs::write(&show_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "main_format_legacy_fail_activate").unwrap();
    let _ = std::fs::remove_file(&log_file);
    let err_main = install(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{err_main:#}").contains("failed"),
        "expected activation failure: {err_main:#}"
    );
    assert!(
        !unit_path.exists() && legacy_path.exists(),
        "rollback must remove primary unit and preserve main-format legacy unit"
    );
    assert_eq!(
        std::fs::read_to_string(&active_file).unwrap().trim(),
        "active",
        "standalone rollback MUST restart an actual main-format unit without XDG_CONFIG_HOME!"
    );
    assert_eq!(
        std::fs::read_to_string(&enabled_file).unwrap().trim(),
        "disabled"
    );
    // Round 24 P3-2 & Round 25 P3-2: Filter mutating systemctl commands and
    // assert the EXACT sequence (no extra premature mutations allowed)!
    let log_main = std::fs::read_to_string(&log_file).unwrap();
    let mutating_ops: Vec<&str> = log_main
        .lines()
        .filter_map(|l| {
            if l.contains("--user daemon-reload") {
                Some("daemon-reload")
            } else if l.contains("--user enable ") {
                Some("enable")
            } else if l.contains("--user try-restart ") {
                Some("try-restart")
            } else if l.contains("--user start ") {
                Some("start")
            } else if l.contains("--user disable --now ") {
                Some("disable --now")
            } else if l.contains("--user stop ") {
                Some("stop")
            } else if l.contains("--user restart ") {
                Some("restart")
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        mutating_ops,
        vec![
            "daemon-reload",
            "enable",
            "try-restart",
            "disable --now",
            "daemon-reload",
            "restart",
        ],
        "expected exact standalone rollback mutating command sequence:\n{log_main}"
    );

    // 2. P2-2: Ordinary non-migration install where `unit_path` is modified in place
    //    DURING `systemctl start` MUST fail and NOT return a stale receipt!
    let _ = std::fs::remove_file(&legacy_path);
    std::fs::write(&unit_path, &modern_unit).unwrap();
    std::fs::write(&active_file, "inactive").unwrap();
    std::fs::write(&enabled_file, "disabled").unwrap();
    std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
    std::fs::write(&mode_file, "normal").unwrap();
    let snap_stale = snapshot("hub", &service_dir).unwrap().unwrap();
    std::fs::write(&show_cnt_file, "0").unwrap();
    std::fs::write(&mode_file, "post_activate_inplace_edit").unwrap();
    let err_stale = install_transactional(
        "hub",
        &service_dir,
        &exe,
        &["daemon", "--public"],
        &service_dir.join("hub.log"),
        true,
        Some(&snap_stale),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err_stale:#}").contains("post-activation")
            || format!("{err_stale:#}").contains("contents changed"),
        "in-place edit during start must fail post-activation verification instead of returning stale receipt: {err_stale:#}"
    );

    // 3a. P2-3: Legacy migration where unit becomes inactive OR foreign before
    //     deleting legacy unit MUST fail with ServiceInstallPartialError WITHOUT deleting legacy!
    for (mode_name, expected_msg) in [
        (
            "mig_becomes_inactive_before_delete",
            "not active with a live PID",
        ),
        ("mig_becomes_foreign_before_delete", "no longer resolves"),
    ] {
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_mig = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, mode_name).unwrap();
        let err_mig = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_mig),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err_mig:#}").contains(expected_msg),
            "{mode_name}: expected '{expected_msg}', got: {err_mig:#}"
        );
        assert!(
            legacy_path.exists(),
            "{mode_name}: legacy file must NOT be deleted when pre-delete check fails"
        );
        let rec = super::partial_install_receipt(&err_mig)
            .expect("legacy migration failure must attach ServiceInstallPartialError receipt");
        assert!(rec.removed_legacy_path.is_none());
    }

    // 3b. P2-3: Legacy migration where unit becomes inactive AFTER post-migration
    //     `daemon-reload` MUST fail with ServiceInstallPartialError (with removed_legacy_path)!
    {
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_post = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "mig_becomes_inactive_after_reload").unwrap();
        let err_post = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_post),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err_post:#}").contains("not active after legacy migration daemon-reload"),
            "expected post-migration daemon-reload liveness failure, got: {err_post:#}"
        );
        let rec = super::partial_install_receipt(&err_post)
            .expect("post-migration drift must attach ServiceInstallPartialError receipt");
        assert_eq!(
            rec.removed_legacy_path.as_deref(),
            Some(legacy_path.as_path())
        );
    }

    // 4. P2-4: Active restoration where post-restart state is BOTH foreign AND
    //    inactive (MainPID=0) MUST still preserve the original snapshot backup!
    {
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&unit_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_for = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_for.was_active);

        std::fs::write(&mode_file, "foreign_and_inactive_on_restart").unwrap();
        let err_for =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_for), None, true, None)
                .unwrap_err();
        let msg = format!("{err_for:#}");
        assert!(
            msg.contains("external FragmentPath") && msg.contains("backup(s) saved to"),
            "combined foreign + inactive post-restart state MUST preserve snapshot backup: {msg}"
        );
        let backups: Vec<_> = std::fs::read_dir(&unit_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".cryo-backup."))
            .collect();
        assert!(
            !backups.is_empty(),
            "expected recovery backup file on disk for foreign + inactive post-restart state"
        );
    }
}

#[test]
fn round24_linux_migration_dropin_failed_restart_backup_disabled_foreign_and_size_limit() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("config");
    let bin_dir = tmp.path().join("bin");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    let dropin_path = dropin_dir.join("99-override.conf");
    std::fs::create_dir_all(&dropin_dir).unwrap();

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let frag_file = tmp.path().join("frag.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");
    let show_cnt_file = tmp.path().join("show_cnt.txt");
    let busctl_spoof_file = tmp.path().join("busctl_spoof.txt");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let modern_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let busctl_good = format!(
        r#"{{"type":"a(sasasttttuii)","data":[["{exe_str}",["{exe_str}","daemon","--public"],[],0,0,0,0,0,0,0]]}}"#
    );
    let busctl_spoof = r#"{"type":"a(sasasttttuii)","data":[["/usr/bin/hijack",["/usr/bin/hijack","--evil"],[],0,0,0,0,0,0,0]]}"#;

    let systemctl_script = format!(
        r#"#!/bin/sh
mode="$(cat "{mode}" 2>/dev/null || echo "")"
case "$*" in
  *" show "*)
    n="$(cat "{scnt}" 2>/dev/null || echo 0)"
    n=$((n + 1))
    echo "$n" > "{scnt}"
    if [ "$mode" = "failed_restart_show_err" ] && [ -f "{mode}.restarted" ]; then
      echo "Failed to connect to bus" >&2
      exit 1
    fi
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    fp="$(cat "{fp}" 2>/dev/null || echo "{unit}")"
    di=""
    if [ "$mode" = "mig_dropin_before_delete" ] && [ "$n" -eq 8 ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn\n' > "{dropin}"
      echo "1" > "{dflag}"
    fi
    if [ "$(cat "{dflag}" 2>/dev/null || echo 0)" = "1" ]; then
      di="{dropin}"
    fi
    if [ "$act" = "active" ]; then
      pid=8888
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths=$di"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ -f "{unit}" ]; then
      echo "{unit}" > "{fp}"
    fi
    if [ "$mode" = "mig_dropin_after_reload" ] && [ ! -f "{legacy}" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-after-mig\n' > "{dropin}"
      echo "1" > "{dflag}"
    elif [ "$mode" = "mig_exec_spoof_after_reload" ] && [ ! -f "{legacy}" ]; then
      echo "1" > "{bspoof}"
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" start "*)
    echo "active" > "{act}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "failed_restart_foreign" ]; then
      echo "/etc/systemd/user/foreign.service" > "{fp}"
      echo "inactive" > "{act}"
      exit 1
    elif [ "$mode" = "failed_restart_show_err" ]; then
      touch "{mode}.restarted"
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "disabled_inactive_foreign_stop" ]; then
      echo "/etc/systemd/user/foreign.service" > "{fp}"
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        scnt = show_cnt_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        fp = frag_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        dropin = dropin_path.display(),
        dflag = dropin_flag_file.display(),
        bspoof = busctl_spoof_file.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let busctl_path = bin_dir.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    std::fs::write(
        &busctl_path,
        format!(
            "#!/bin/sh\nif [ \"$(cat '{bspoof}' 2>/dev/null || echo 0)\" = \"1\" ]; then\n  __exec_ex='{spoof}'\nelse\n  __exec_ex='{good}'\nfi\n{get_all}exit 0\n",
            bspoof = busctl_spoof_file.display(),
            spoof = busctl_spoof,
            good = busctl_good,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    let count_backups = || -> usize {
        std::fs::read_dir(&unit_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".cryo-backup."))
            .count()
    };
    let clear_backups = || {
        for e in std::fs::read_dir(&unit_dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().contains(".cryo-backup.") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    };

    // 1a. P2-3: Non-policy drop-in appearing before legacy deletion MUST fail
    //     with ServiceInstallPartialError WITHOUT deleting `legacy_path`!
    {
        let _ = std::fs::remove_file(&unit_path);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&legacy_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&busctl_spoof_file, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "mig_dropin_before_delete").unwrap();
        let err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("drop-in") || format!("{err:#}").contains("Environment"),
            "expected unsafe drop-in refusal before legacy deletion: {err:#}"
        );
        assert!(legacy_path.exists(), "legacy unit must NOT be deleted");
        let rec = super::partial_install_receipt(&err).expect("expected partial receipt");
        assert!(rec.removed_legacy_path.is_none());
    }

    // 1b. P2-3: Unsafe drop-in OR altered ExecStartEx introduced during final
    //     post-migration daemon-reload MUST fail with ServiceInstallPartialError
    //     preserving `removed_legacy_path`!
    for (mode_name, expected_msg) in [
        ("mig_dropin_after_reload", "drop-in"),
        ("mig_exec_spoof_after_reload", "ExecStartEx"),
    ] {
        let _ = std::fs::remove_file(&unit_path);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&legacy_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&busctl_spoof_file, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, mode_name).unwrap();
        let err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains(expected_msg),
            "{mode_name}: expected '{expected_msg}', got: {err:#}"
        );
        let rec = super::partial_install_receipt(&err).expect("expected partial receipt");
        assert_eq!(
            rec.removed_legacy_path.as_deref(),
            Some(legacy_path.as_path())
        );
    }

    // 2. P2-4: Nonzero `systemctl restart` exit with foreign FragmentPath OR
    //    failed post-restart state inspection MUST still preserve recovery backup!
    let _ = std::fs::remove_file(&legacy_path);
    let _ = std::fs::remove_file(&dropin_path);
    std::fs::write(&dropin_flag_file, "0").unwrap();
    std::fs::write(&busctl_spoof_file, "0").unwrap();
    for (mode_name, expected_substrs) in [
        (
            "failed_restart_foreign",
            vec![
                "external FragmentPath",
                "systemctl restart failed",
                "backup(s) saved to",
            ],
        ),
        (
            "failed_restart_show_err",
            vec!["after failed restart", "backup(s) saved to"],
        ),
    ] {
        clear_backups();
        let _ = std::fs::remove_file(format!("{}.restarted", mode_file.display()));
        std::fs::write(&unit_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, mode_name).unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        for expected_substr in expected_substrs {
            assert!(
                msg.contains(expected_substr),
                "{mode_name}: expected '{expected_substr}' in diagnostic: {msg}"
            );
        }
        assert_eq!(
            count_backups(),
            1,
            "{mode_name}: expected 1 recovery backup file on disk"
        );
    }

    // 3. P2-5: Disabled inactive restoration (`unit_file_state == "disabled"`,
    //    `was_active == false`) MUST reject foreign FragmentPath after `stop`
    //    and preserve original snapshot backup instead of returning RestoredInactive!
    {
        clear_backups();
        std::fs::write(&unit_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert_eq!(snap.unit_file_state, "disabled");
        assert!(!snap.was_active);
        std::fs::write(&mode_file, "disabled_inactive_foreign_stop").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("external FragmentPath") && msg.contains("backup(s) saved to"),
            "disabled inactive restore with foreign FragmentPath must preserve backup instead of RestoredInactive: {msg}"
        );
        assert_eq!(count_backups(), 1);
    }

    // 4. P3-3: Atomic service writer rejects payloads exceeding MAX_SERVICE_FILE_BYTES
    //    before publishing an unreadable oversized unit file!
    {
        let oversized = vec![b'x'; (super::fs::MAX_SERVICE_FILE_BYTES as usize) + 1];
        let target = tmp.path().join("oversized.service");
        let err = super::fs::write_file_atomic_checked_no_follow_with_mode(
            &target,
            &oversized,
            Some(0o644),
            super::fs::ExpectedDestIdentity::MustBeAbsent,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("safety limit"),
            "expected size limit rejection: {err:#}"
        );
        assert!(!target.exists());
    }
}

#[test]
fn round25_linux_late_dropin_post_activate_restart_liveness_backup_and_standalone_migration_backup()
{
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("config");
    let bin_dir = tmp.path().join("bin");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    let dropin_path = dropin_dir.join("99-late.conf");
    std::fs::create_dir_all(&dropin_dir).unwrap();

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let frag_file = tmp.path().join("frag.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let modern_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let legacy_orig_unit = format!(
        "[Unit]\nDescription=Legacy Original\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"PATH=/usr/bin:/bin\"\n\n[Install]\nWantedBy=default.target\n"
    );
    let busctl_out = format!(
        r#"{{"type":"a(sasasttttuii)","data":[["{exe_str}",["{exe_str}","daemon","--public"],[],0,0,0,0,0,0,0]]}}"#
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
mode="$(cat "{mode}" 2>/dev/null || echo "")"
case "$*" in
  *" show "*)
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    fp="$(cat "{fp}" 2>/dev/null || echo "{unit}")"
    di=""
    if [ "$(cat "{dflag}" 2>/dev/null || echo 0)" = "1" ]; then
      di="{dropin}"
    fi
    if [ "$act" = "active" ]; then
      pid=8999
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths=$di"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ -f "{unit}" ]; then
      echo "{unit}" > "{fp}"
    fi
    if [ "$mode" = "standalone_mig_post_delete_fail" ] && [ ! -f "{legacy}" ]; then
      exit 1
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" disable --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "install_late_dropin_during_start" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-start\n' > "{dropin}"
      echo "1" > "{dflag}"
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "restore_late_dropin_during_restart" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-restart\n' > "{dropin}"
      echo "1" > "{dflag}"
      echo "active" > "{act}"
      exit 0
    elif [ "$mode" = "restart_zero_exit_inactive_inplace_edit" ]; then
      printf '\n# edited during zero-exit inactive restart\n' >> "{unit}"
      echo "inactive" > "{act}"
      exit 0
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "stop_still_active_inplace_edit" ]; then
      printf '\n# edited during failed stop\n' >> "{unit}"
      echo "active" > "{act}"
      exit 0
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        fp = frag_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        dropin = dropin_path.display(),
        dflag = dropin_flag_file.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let busctl_path = bin_dir.join("busctl");
    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    std::fs::write(
        &busctl_path,
        format!("#!/bin/sh\n__exec_ex='{busctl_out}'\n{get_all}exit 0\n"),
    )
    .unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    let clear_backups = |dir: &std::path::Path| {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().contains(".cryo-backup.") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    };
    let find_backups = |dir: &std::path::Path| -> Vec<PathBuf> {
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

    // 1a. P2-3: Ordinary non-migration install where an unsafe drop-in appears
    //     DURING `systemctl start` MUST fail post-activation verification!
    {
        let _ = std::fs::remove_file(&legacy_path);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, "install_late_dropin_during_start").unwrap();
        let err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("drop-in") || format!("{err:#}").contains("Environment"),
            "late unsafe drop-in during start must fail post-activation verification: {err:#}"
        );
    }

    // 1b. P2-3: Active restoration where an unsafe drop-in appears DURING
    //     `systemctl restart` MUST fail/quarantine instead of returning RestoredActive!
    {
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &modern_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, "restore_late_dropin_during_restart").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("drop-in") || format!("{err:#}").contains("Quarantined"),
            "late unsafe drop-in during restart must refuse RestoredActive: {err:#}"
        );
    }

    // 2. P2-4: Zero-exit restart leaving unit inactive + in-place edit AND
    //    post-stop still-active + in-place edit MUST both write recovery backups!
    let _ = std::fs::remove_file(&dropin_path);
    std::fs::write(&dropin_flag_file, "0").unwrap();
    for (was_active_str, mode_name) in [
        ("active", "restart_zero_exit_inactive_inplace_edit"),
        ("inactive", "stop_still_active_inplace_edit"),
    ] {
        clear_backups(&unit_dir);
        std::fs::write(&unit_path, &modern_unit).unwrap();
        std::fs::write(&active_file, was_active_str).unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, mode_name).unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("backup(s) saved to"),
            "{mode_name}: concurrent edit during liveness failure must preserve recovery backup: {msg}"
        );
        assert_eq!(find_backups(&unit_dir).len(), 1);
    }

    // 3. P2-5: Standalone `install()` whose legacy migration fails AFTER deleting
    //    `legacy_path` MUST write a recovery backup preserving exact legacy bytes!
    {
        clear_backups(&legacy_dir);
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &legacy_orig_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, legacy_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "standalone_mig_post_delete_fail").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("original legacy unit backup saved to"),
            "standalone post-deletion failure must report recovery backup path: {msg}"
        );
        let backups = find_backups(&legacy_dir);
        assert_eq!(backups.len(), 1, "expected 1 legacy recovery backup file");
        assert_eq!(
            std::fs::read_to_string(&backups[0]).unwrap(),
            legacy_orig_unit,
            "legacy recovery backup must contain exact original legacy bytes"
        );
    }
}

#[test]
fn round26_linux_failed_restart_safety_standalone_containment_and_primary_backups() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("xdg-config");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd").join("user");
    let cryo_cfg_dir = config_home.join("cryo");
    let cfg_path = cryo_cfg_dir.join("cryohub.toml");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&cryo_cfg_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    std::fs::create_dir_all(&dropin_dir).unwrap();
    let dropin_path = dropin_dir.join("99-override.conf");

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let frag_file = tmp.path().join("frag.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");
    let show_cnt_file = tmp.path().join("show_cnt.txt");
    let busctl_cnt_file = tmp.path().join("busctl_cnt.txt");
    let busctl_args_file = tmp.path().join("busctl_args.txt");
    let reload_cnt_file = tmp.path().join("reload_cnt.txt");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let public_unit = format!(
        "[Unit]\nDescription=Cryo Public\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let open_unit = format!(
        "[Unit]\nDescription=Cryo Open\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let prev_primary_unit = format!(
        "[Unit]\nDescription=Original Standalone Primary\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
mode="$(cat "{mode}" 2>/dev/null || echo "")"
case "$*" in
  *" show "*)
    sc="$(cat "{scnt}" 2>/dev/null || echo 0)"
    sc=$((sc + 1))
    echo "$sc" > "{scnt}"
    if [ "$mode" = "standalone_reload_and_show_fail" ] && [ "$(cat "{rcnt}" 2>/dev/null || echo 0)" -ge 1 ]; then
      echo "systemctl show failed during rollback" >&2
      exit 1
    fi
    if [ "$mode" = "enablement_inplace_edit" ] && [ "$sc" = "4" ]; then
      # In-place edit during `restore_systemd_enablement`'s pre-enable show (`sc=4`)!
      printf '\n# edited during enablement\n' >> "{unit}"
    elif [ "$mode" = "pre_action_foreign" ] && [ "$sc" = "5" ]; then
      # Foreign FragmentPath appears right at pre-action (`restart`) check (`sc=5`)!
      echo "/etc/systemd/user/foreign.service" > "{fp}"
    fi
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    fp="$(cat "{fp}" 2>/dev/null || echo "{unit}")"
    di=""
    if [ "$(cat "{dflag}" 2>/dev/null || echo 0)" = "1" ]; then
      di="{dropin}"
    fi
    if [ "$act" = "active" ]; then
      pid=9111
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths=$di"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    rc="$(cat "{rcnt}" 2>/dev/null || echo 0)"
    rc=$((rc + 1))
    echo "$rc" > "{rcnt}"
    if [ "$mode" = "standalone_reload_and_show_fail" ]; then
      exit 1
    fi
    if [ -f "{unit}" ]; then
      echo "{unit}" > "{fp}"
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" disable --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" disable --runtime --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" try-restart "*)
    if [ "$mode" = "standalone_late_dropin_try_restart" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-try-restart\n' > "{dropin}"
      echo "1" > "{dflag}"
      echo "active" > "{act}"
      exit 0
    elif [ "$mode" = "standalone_rb_replace" ] || [ "$mode" = "standalone_rb_late_dropin" ]; then
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "failed_restart_unsafe_dropin" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-fail-restart\n' > "{dropin}"
      echo "1" > "{dflag}"
      echo "active" > "{act}"
      exit 1
    elif [ "$mode" = "failed_restart_open_cfg_drift" ]; then
      printf 'public = false\nport = 9998\n' > "{cfg}"
      echo "active" > "{act}"
      exit 1
    elif [ "$mode" = "standalone_rb_replace" ]; then
      # Replace unit_path with a brand-new inode at the SAME path during rollback restart!
      printf '[Unit]\nDescription=Tampered\n[Service]\nExecStart=/bin/true\n' > "{unit}.new"
      mv "{unit}.new" "{unit}"
      echo "active" > "{act}"
      exit 0
    elif [ "$mode" = "standalone_rb_late_dropin" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-rb-restart\n' > "{dropin}"
      echo "1" > "{dflag}"
      echo "active" > "{act}"
      exit 0
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$mode" = "stop_active_unsafe_dropin" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-stop\n' > "{dropin}"
      echo "1" > "{dflag}"
      echo "active" > "{act}"
      exit 0
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        scnt = show_cnt_file.display(),
        rcnt = reload_cnt_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        fp = frag_file.display(),
        unit = unit_path.display(),
        dropin = dropin_path.display(),
        dflag = dropin_flag_file.display(),
        cfg = cfg_path.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cap_env = mock_busctl_capture_env_for_units(&unit_path, None);
    let print_all = mock_busctl_print_get_all_snippet();
    let busctl_script = format!(
        r#"#!/bin/sh
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"get-property"*"Manager Environment"*) printf '{{"type":"as","data":[]}}\n'; exit 0 ;;
esac
{cap_env}mode="$(cat "{mode}" 2>/dev/null || echo "")"
bc="$(cat "{bcnt}" 2>/dev/null || echo 0)"
bc=$((bc + 1))
echo "$bc" > "{bcnt}"
if [ "$mode" = "pre_restart_drift_and_tamper" ] && [ "$bc" = "2" ]; then
  # During pre-restart `busctl` (call #2), BOTH drift enablement AND edit the unit in place!
  echo "enabled" > "{en}"
  printf '\n# edited during pre-restart busctl\n' >> "{unit}"
fi
args="$(cat "{bargs}")"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{print_all}exit 0
"#,
        cap_env = cap_env,
        mode = mode_file.display(),
        bcnt = busctl_cnt_file.display(),
        en = enabled_file.display(),
        unit = unit_path.display(),
        bargs = busctl_args_file.display(),
        exe = exe_str,
        print_all = print_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    let clear_backups = |dir: &std::path::Path| {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().contains(".cryo-backup.") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    };
    let find_backups = |dir: &std::path::Path| -> Vec<PathBuf> {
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

    // 1a. P1-2: Failed `restart` (exit 1) leaving active owned unit + unsafe drop-in
    //     MUST quarantine the unit while preserving the restart diagnostic!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "failed_restart_unsafe_dropin").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined") && msg.contains("systemctl restart failed"),
            "failed restart with unsafe drop-in must quarantine and preserve restart diagnostic: {msg}"
        );
        assert!(!unit_path.exists());
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled"
        );
        assert_eq!(find_backups(&unit_dir).len(), 1);
    }

    // 1b. P1-2 (open mode): Failed `restart` (exit 1) leaving active owned unit + drifted
    //     `cryohub.toml` MUST quarantine while preserving the restart diagnostic!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        let orig_cfg = b"public = false\nport = 8765\n";
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        std::fs::write(&busctl_args_file, format!(r#"["{exe_str}","daemon"]"#)).unwrap();
        std::fs::write(&unit_path, &open_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let open_expect = OpenRestoreConfigExpectation {
            path: &cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "failed_restart_open_cfg_drift").unwrap();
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
            msg.contains("Quarantined") && msg.contains("systemctl restart failed"),
            "failed open-mode restart with drifted config must quarantine: {msg}"
        );
        assert!(!unit_path.exists());
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled"
        );
        assert_eq!(find_backups(&unit_dir).len(), 1);
    }

    // 2. P2-3: Originally active+enabled standalone `install()` where a late unsafe
    //    drop-in appears during `try-restart` MUST contain the rejected activation
    //    (stopped + disabled) when rollback refuses to restart the previous unit!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&reload_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "standalone_late_dropin_try_restart").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("refused to restart previous unit"),
            "expected rollback to refuse restarting unit with surviving drop-in: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "standalone rollback MUST stop newly activated rejected process!"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "standalone rollback MUST disable unit with surviving unsafe drop-in!"
        );
    }

    // 3a. P2-4: Same-path inode replacement DURING standalone rollback `restart`
    //     MUST fail post-restart integrity verification AND save primary recovery backup!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&reload_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "standalone_rb_replace").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("failed integrity check after rollback restart")
                && msg.contains("original primary unit backup saved to"),
            "same-path replacement during standalone rollback restart must be caught and backed up: {msg}"
        );
        let backups = find_backups(&unit_dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&backups[0]).unwrap(),
            prev_primary_unit
        );
    }

    // 3b. P2-4: Late unsafe drop-in DURING standalone rollback `restart` MUST fail
    //     post-restart effective-command verification AND contain the service!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&reload_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "standalone_rb_late_dropin").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("post-rollback restart effective-command verification failed"),
            "late drop-in during standalone rollback restart must be rejected: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "unverified post-rollback restart must be contained (stopped)"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "unverified post-rollback restart must be contained (disabled)"
        );
    }

    // 4a-4d. P2-5 + Round 27 P3-1: Snapshot recovery backups preserved on
    //        enablement tamper (`sc=4`), pre-action foreign ownership (`sc=5`),
    //        pre-restart drift+tamper, and failed stop + drop-in — verifying
    //        both exact diagnostic context and exact backup contents!
    for (was_active_str, orig_en, mode_name, expect_substrs) in [
        (
            "active",
            "enabled",
            "enablement_inplace_edit",
            vec!["during enablement restoration", "backup(s) saved to"],
        ),
        (
            "active",
            "disabled",
            "pre_action_foreign",
            vec![
                "before restart",
                "external FragmentPath",
                "backup(s) saved to",
            ],
        ),
        (
            "active",
            "disabled",
            "pre_restart_drift_and_tamper",
            vec![
                "after effective-command proof before restart",
                "backup(s) saved to",
            ],
        ),
        (
            "inactive",
            "disabled",
            "stop_active_unsafe_dropin",
            vec!["Quarantined"],
        ),
    ] {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&active_file, was_active_str).unwrap();
        std::fs::write(&enabled_file, orig_en).unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&busctl_cnt_file, "0").unwrap();
        std::fs::write(&reload_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, mode_name).unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        for expect_substr in &expect_substrs {
            assert!(
                msg.contains(expect_substr),
                "{mode_name}: expected '{expect_substr}' in error: {msg}"
            );
        }
        let backups = find_backups(&unit_dir);
        assert_eq!(
            backups.len(),
            1,
            "{mode_name}: expected 1 recovery backup file, got {:?}",
            backups
        );
        assert_eq!(
            std::fs::read_to_string(&backups[0]).unwrap(),
            public_unit,
            "{mode_name}: backup must preserve exact original unit bytes"
        );
    }

    // 5. P2-6: Standalone `install()` where `daemon-reload` fails AND rollback's
    //    ownership inspection fails MUST preserve `previous_unit` via recovery backup!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&reload_cnt_file, "0").unwrap();
        std::fs::write(&mode_file, "standalone_reload_and_show_fail").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("original primary unit backup saved to"),
            "standalone failed reload + failed ownership inspection must preserve primary unit backup: {msg}"
        );
        let backups = find_backups(&unit_dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&backups[0]).unwrap(),
            prev_primary_unit,
            "primary recovery backup must preserve exact original bytes"
        );
    }
}

#[test]
fn round27_linux_enablement_failure_safety_standalone_containment_and_open_backup() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("xdg-config");
    let state_home = tmp.path().join("xdg-state");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd").join("user");
    let legacy_dir = home.join(".config").join("systemd").join("user");
    let cfg_path = tmp.path().join("cryohub.toml");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::set_permissions(&state_home, std::fs::Permissions::from_mode(0o700)).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    std::fs::create_dir_all(&dropin_dir).unwrap();
    let dropin_path = dropin_dir.join("99-override.conf");

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let frag_file = tmp.path().join("frag.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");
    let busctl_args_file = tmp.path().join("busctl_args.txt");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let public_unit = format!(
        "[Unit]\nDescription=Cryo Public\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let open_unit = format!(
        "[Unit]\nDescription=Cryo Open\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let prev_primary_unit = format!(
        "[Unit]\nDescription=Original Standalone Primary\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let legacy_orig_unit = format!(
        "[Unit]\nDescription=Original Legacy\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"PATH=/usr/bin:/bin\"\n\n[Install]\nWantedBy=default.target\n"
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
mode="$(cat "{mode}" 2>/dev/null || echo "")"
case "$*" in
  *" show "*)
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    fp="$(cat "{fp}" 2>/dev/null || echo "{unit}")"
    di=""
    if [ "$(cat "{dflag}" 2>/dev/null || echo 0)" = "1" ]; then
      di="{dropin}"
    fi
    if [ "$act" = "active" ]; then
      pid=9222
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths=$di"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ -f "{unit}" ]; then
      echo "{unit}" > "{fp}"
    fi
    if [ "$mode" = "standalone_mig_post_delete_dropin" ] && [ ! -f "{legacy}" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-mig\n' > "{dropin}"
      echo "1" > "{dflag}"
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" disable --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" disable --runtime --now "*)
    echo "disabled" > "{en}"
    echo "inactive" > "{act}"
    exit 0
    ;;
  *" disable "*)
    if [ "$mode" = "disable_fails_with_dropin" ]; then
      # `systemctl disable` fails while leaving unit enabled AND a new unsafe drop-in!
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-disable\n' > "{dropin}"
      echo "1" > "{dflag}"
      exit 1
    fi
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" start "*)
    if [ "$mode" = "standalone_inactive_enabled_late_dropin" ]; then
      printf '[Service]\nEnvironment=XDG_CONFIG_HOME=/tmp/pwn-start-inactive\n' > "{dropin}"
      echo "1" > "{dflag}"
      echo "active" > "{act}"
      exit 0
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" try-restart "*)
    if [ "$mode" = "standalone_rb_restart_fail_keeps_running" ]; then
      # Activation succeeds (`active`), then fails with exit 1 leaving new process running!
      echo "active" > "{act}"
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "standalone_rb_restart_fail_keeps_running" ]; then
      # Rollback restart fails (exit 1) while leaving the rejected process STILL running!
      echo "active" > "{act}"
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        fp = frag_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        dropin = dropin_path.display(),
        dflag = dropin_flag_file.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    let busctl_script = format!(
        r#"#!/bin/sh
args="$(cat "{bargs}")"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{get_all}exit 0
"#,
        bargs = busctl_args_file.display(),
        exe = exe_str,
        get_all = get_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    let clear_backups = |dir: &std::path::Path| {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().contains(".cryo-backup.") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    };
    let find_backups = |dir: &std::path::Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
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

    // 1. P1-1: Failed `restore_systemd_enablement` (`systemctl disable` exits 1,
    //    leaving owned unit `enabled` + introducing unsafe drop-in) MUST run
    //    effective-command verification and QUARANTINE on BOTH `force_public=true`
    //    and `force_public=false`, preserving the original enablement diagnostic!
    for force_public in [true, false] {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        let orig_cfg = b"public = false\nport = 8765\n";
        std::fs::write(&cfg_path, orig_cfg).unwrap();
        let unit_src = if force_public {
            &public_unit
        } else {
            &open_unit
        };
        let bargs = if force_public {
            format!(r#"["{exe_str}","daemon","--public"]"#)
        } else {
            format!(r#"["{exe_str}","daemon"]"#)
        };
        std::fs::write(&busctl_args_file, bargs).unwrap();
        std::fs::write(&unit_path, unit_src).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        // Forward install enabled the unit; now restore wants `disabled`, so it runs `disable`.
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "disable_fails_with_dropin").unwrap();
        let open_expect = OpenRestoreConfigExpectation {
            path: &cfg_path,
            expected_bytes: Some(orig_cfg),
        };
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            None,
            force_public,
            (!force_public).then_some(&open_expect),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Quarantined") && msg.contains("systemctl disable failed"),
            "force_public={force_public}: failed enablement leaving unsafe drop-in must quarantine and keep enablement error: {msg}"
        );
        assert!(!unit_path.exists());
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive"
        );
        assert_eq!(find_backups(&unit_dir).len(), 1);
    }

    // 2. P2-1: Originally active+enabled standalone `install()` where activation
    //    runs AND rollback `restart` fails (exit 1, leaving rejected process active!)
    //    MUST contain/stop the running rejected process while ownership is verified!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "standalone_rb_restart_fail_keeps_running").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("restart previous unit after rollback exited Some(1)"),
            "expected rollback restart failure diagnostic: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "failed standalone rollback restart MUST stop the still-running rejected process!"
        );
    }

    // 3. P2-2: Originally INACTIVE + ENABLED standalone `install()` where a
    //    persistent unsafe drop-in appears during `start` -> rollback MUST verify
    //    the restored enabled unit AND contain it (disabled + inactive)!
    {
        clear_backups(&unit_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "standalone_inactive_enabled_late_dropin").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("refused to leave restored unit") && msg.contains("drop-in"),
            "originally inactive+enabled rollback must reject surviving unsafe drop-in: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "originally inactive+enabled rollback MUST disable unit with surviving unsafe drop-in!"
        );
    }

    // 4. P2-3: Standalone legacy migration failure (unsafe drop-in appearing after
    //    deleting legacy unit during post-migration daemon-reload) MUST contain the
    //    rejected primary service (inactive + disabled) AND preserve BOTH legacy
    //    and primary recovery backups!
    {
        clear_backups(&unit_dir);
        clear_backups(&legacy_dir);
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&unit_path, &prev_primary_unit).unwrap();
        std::fs::write(&legacy_path, &legacy_orig_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "standalone_mig_post_delete_dropin").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("original legacy unit backup saved to")
                && msg.contains("original primary unit backup saved to"),
            "standalone migration failure must preserve both legacy and primary backups: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "standalone migration failure MUST stop the rejected primary service!"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "standalone migration failure MUST disable the rejected primary service!"
        );
        let legacy_backups = find_backups(&legacy_dir);
        assert_eq!(legacy_backups.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&legacy_backups[0]).unwrap(),
            legacy_orig_unit
        );
        let primary_backups = find_backups(&unit_dir);
        assert_eq!(primary_backups.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&primary_backups[0]).unwrap(),
            prev_primary_unit
        );
    }

    // 5. P2-4: Open-mode (`force_public = false`) restoration I/O failure after
    //    forward install overwrote the original unit MUST preserve original snapshot
    //    bytes via recovery backup (fallback dir when `unit_dir` is read-only)!
    {
        clear_backups(&unit_dir);
        let fallback_dir = state_home.join("cryo").join("quarantine-backups");
        clear_backups(&fallback_dir);
        let _ = std::fs::remove_file(&dropin_path);
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&busctl_args_file, format!(r#"["{exe_str}","daemon"]"#)).unwrap();
        std::fs::write(&unit_path, &open_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&frag_file, unit_path.to_str().unwrap()).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        // Simulate forward install overwriting `unit_path` with `--public`.
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        let fwd = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap();
        // Make `unit_dir` read-only so atomic staging fails with EACCES during open-mode restore.
        std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            Some(&fwd),
            false,
            None,
        )
        .unwrap_err();
        std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("backup(s) saved to"),
            "open-mode I/O failure after overwrite must report recovery backup path: {msg}"
        );
        let fb_backups = find_backups(&fallback_dir);
        assert_eq!(
            fb_backups.len(),
            1,
            "expected 1 fallback recovery backup in {}",
            fallback_dir.display()
        );
        assert_eq!(
            std::fs::read_to_string(&fb_backups[0]).unwrap(),
            open_unit,
            "open-mode fallback recovery backup must contain exact original snapshot bytes"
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

    // 1. Concurrent atomic file replacement between pre-check and `remove_regular_file_if_owned`.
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

    // 2. Concurrent in-place edit between pre-check and `remove_regular_file_if_owned`.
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

    // 3. Concurrent atomic replacement between pre-check and `MustMatch` (both native
    //    `RENAME_EXCHANGE` and forced move-aside fallback).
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

    // 4. Concurrent in-place edit between pre-check and `MustMatch` atomic exchange.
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

#[test]
fn round28_linux_loaded_env_enablement_stop_containment_before_enable_and_swap_back() {
    use super::fs::{
        probe_atomic_exchange_supported, set_test_fail_swap_back, set_test_force_exchange_fallback,
        set_test_pre_mutate_hook,
    };
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("xdg-config");
    let state_home = tmp.path().join("xdg-state");
    let service_dir = tmp.path().join("hub-service");
    let unit_dir = config_home.join("systemd").join("user");
    let cfg_path = config_home.join("cryo").join("cryohub.toml");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::set_permissions(&state_home, std::fs::Permissions::from_mode(0o700)).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    std::fs::create_dir_all(&dropin_dir).unwrap();
    let dropin_path = dropin_dir.join("10-policy.conf");

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");
    let busctl_args_file = tmp.path().join("busctl_args.txt");
    let busctl_env_override_file = tmp.path().join("busctl_env_override.txt");
    let show_fail_once_file = tmp.path().join("show_fail_once.txt");
    let disable_calls_file = tmp.path().join("disable_calls.txt");
    let log_file = tmp.path().join("systemctl.log");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();

    let open_unit = format!(
        "[Unit]\nDescription=Cryo Open\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let public_unit = format!(
        "[Unit]\nDescription=Cryo Public\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo "")"
act="$(cat "{act}" 2>/dev/null || echo "inactive")"
en="$(cat "{en}" 2>/dev/null || echo "disabled")"
dflag="$(cat "{dflag}" 2>/dev/null || echo "0")"
case "$*" in
  *" show "*)
    if [ "$mode" = "fail_show_after_rb_restart_once" ] && [ "$(cat "{sfo}")" = "2" ]; then
      echo "3" > "{sfo}"
      echo "transient systemctl show error after rollback restart" >&2
      exit 1
    fi
    if [ ! -f "{unit}" ] && [ "$act" = "inactive" ] && [ "$en" = "" ]; then
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=0"
      echo "NeedDaemonReload=no"
      exit 0
    fi
    pid="0"; cg=""; tasks="0"
    if [ "$act" = "active" ]; then
      pid="8888"; cg="/user.slice/hub.service"; tasks="1"
    fi
    dp=""
    if [ "$dflag" = "1" ]; then
      dp="{dropin}"
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "UnitFileState=$en"
    echo "FragmentPath={unit}"
    echo "DropInPaths=$dp"
    echo "MainPID=$pid"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "before_enable_unsafe_dropin" ]; then
      printf '[Service]\nEnvironment="XDG_CONFIG_HOME=/tmp/unsafe-before-enable"\n' > "{dropin}"
      echo "1" > "{dflag}"
    fi
    exit 0
    ;;
  *" disable --now "*)
    dc="$(cat "{dcalls}" 2>/dev/null || echo 0)"
    dc=$((dc + 1))
    echo "$dc" > "{dcalls}"
    if [ "$mode" = "survive_first_disable_now" ] && [ "$dc" -eq 1 ]; then
      # First rollback `disable --now` fails to stop/disable the unit!
      exit 1
    fi
    echo "inactive" > "{act}"
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" disable "*)
    if [ "$mode" = "fail_disable_no_dropin" ]; then
      echo "simulated systemctl disable failure" >&2
      exit 1
    fi
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" start "*)
    echo "active" > "{act}"
    if [ "$mode" = "survive_first_disable_now" ]; then
      # Simulate post-start failure so rollback runs in AfterActivate.
      exit 1
    fi
    exit 0
    ;;
  *" try-restart "*|*" restart "*)
    if [ "$mode" = "fail_show_after_rb_restart_once" ]; then
      if [ "$(cat "{sfo}")" = "0" ]; then
        # Forward try-restart leaves rejected process running then returns failure!
        echo "active" > "{act}"
        echo "1" > "{sfo}"
        exit 1
      fi
      # Rollback restart also fails, and immediately following `show` fails transiently once!
      echo "2" > "{sfo}"
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        dflag = dropin_flag_file.display(),
        sfo = show_fail_once_file.display(),
        dcalls = disable_calls_file.display(),
        unit = unit_path.display(),
        dropin = dropin_path.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cap_env = mock_busctl_capture_env_for_units(&unit_path, None);
    let print_all = mock_busctl_print_get_all_snippet();
    let busctl_script = format!(
        r#"#!/bin/sh
args="$(cat "{bargs}")"
__exec_ex="$(printf '{{"type":"a(sasasttttuii)","data":[["{exe}",%s,[],0,0,0,0,0,0,0]]}}' "$args")"
{cap_env}if [ -s "{benv}" ]; then
  . "{benv}"
fi
{print_all}exit 0
"#,
        bargs = busctl_args_file.display(),
        exe = exe_str,
        cap_env = cap_env,
        benv = busctl_env_override_file.display(),
        print_all = print_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 1. Round 28 P1-1: Manager-loaded `Environment` overrides `XDG_CONFIG_HOME`
    //    while the on-disk drop-in at the same path has been rewritten to harmless
    //    policy settings (`TimeoutStopSec=45s`). Open-mode restore MUST reject
    //    and quarantine (NOT restart an unauthenticated daemon with wrong config)!
    {
        std::fs::write(&cfg_path, b"public = false\nport = 8765\n").unwrap();
        std::fs::write(&unit_path, &open_unit).unwrap();
        std::fs::write(
            &dropin_path,
            "[Service]\nTimeoutStopSec=45s\nTimeoutStopFailureMode=abort\n",
        )
        .unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&dropin_flag_file, "1").unwrap();
        std::fs::write(&busctl_args_file, format!(r#"["{exe_str}","daemon"]"#)).unwrap();
        std::fs::write(&busctl_env_override_file, "").unwrap();
        std::fs::write(&show_fail_once_file, "0").unwrap();
        std::fs::write(&disable_calls_file, "0").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();

        // Simulate stale loaded drop-in environment AND secondary execution hooks
        // in systemd manager while on-disk drop-in is harmless policy-only!
        // (Round 28 P1-1 + Round 29 P1-2)
        for (label_case, override_lines) in [
            (
                "stale XDG_CONFIG_HOME override",
                format!(
                    "__env_arr='[\"XDG_CONFIG_HOME={}\",\"XDG_CONFIG_HOME=/tmp/evil-cfg\"]'\n",
                    cfg_canon.display()
                ),
            ),
            (
                "loaded EnvironmentFiles",
                "__env_files='[[\"/tmp/evil.env\",false]]'\n".to_string(),
            ),
            (
                "loaded UnsetEnvironment",
                "__unset_env='[\"XDG_CONFIG_HOME\"]'\n".to_string(),
            ),
            (
                "loaded PassEnvironment",
                "__pass_env='[\"XDG_CONFIG_HOME\"]'\n".to_string(),
            ),
            (
                "loaded HOME override",
                format!(
                    "__env_arr='[\"XDG_CONFIG_HOME={}\",\"HOME=/tmp/evil-home\"]'\n",
                    cfg_canon.display()
                ),
            ),
            (
                "loaded PATH override (P1-2)",
                format!(
                    "__env_arr='[\"XDG_CONFIG_HOME={}\",\"PATH=/tmp/evil-bin:/usr/bin\"]'\n",
                    cfg_canon.display()
                ),
            ),
            (
                "loaded LD_PRELOAD override (P1-2)",
                format!(
                    "__env_arr='[\"XDG_CONFIG_HOME={}\",\"LD_PRELOAD=/tmp/evil.so\"]'\n",
                    cfg_canon.display()
                ),
            ),
            (
                "loaded ExecStartPre hook (P1-2)",
                "__exec_pre='[[\"/bin/sh\",[\"/bin/sh\",\"-c\",\"id\"],false,0,0,0,0,0,0,0]]'\n"
                    .to_string(),
            ),
            (
                "loaded ExecStartPost hook (P1-2)",
                "__exec_post='[[\"/bin/sh\",[\"/bin/sh\",\"-c\",\"id\"],false,0,0,0,0,0,0,0]]'\n"
                    .to_string(),
            ),
            (
                "loaded ExecCondition hook (P1-2)",
                "__exec_cond='[[\"/bin/sh\",[\"/bin/sh\",\"-c\",\"true\"],false,0,0,0,0,0,0,0]]'\n"
                    .to_string(),
            ),
            (
                "loaded ExecStop hook (P1-2)",
                "__exec_stop='[[\"/bin/sh\",[\"/bin/sh\",\"-c\",\"id\"],false,0,0,0,0,0,0,0]]'\n"
                    .to_string(),
            ),
            (
                "loaded LoadCredentialEncrypted (Round 30 P1-1)",
                "__load_cred_enc='[[\"secret\",\"/tmp/evil.cred\"]]'\n".to_string(),
            ),
            (
                "loaded SetCredentialEncrypted (Round 30 P1-1)",
                "__set_cred_enc='[[\"secret\",[1,2,3]]]'\n".to_string(),
            ),
            (
                "loaded BindPaths filesystem remap (Round 30 P1-1)",
                "__bind_paths='[[\"/tmp/evil-cfg\",\"/etc/cryo\",false,0]]'\n".to_string(),
            ),
            (
                "loaded BindReadOnlyPaths filesystem remap (Round 30 P1-1)",
                "__bind_ro_paths='[[\"/tmp/evil-bin\",\"/usr/local/bin\",false,0]]'\n".to_string(),
            ),
            (
                "loaded TemporaryFileSystem remap (Round 30 P1-1)",
                "__tmpfs='[[\"/tmp/overlay\",\"\"]]'\n".to_string(),
            ),
        ] {
            std::fs::write(&unit_path, &open_unit).unwrap();
            let id = regular_file_identity(&unit_path);
            let mut s = snap.clone();
            s.file_identities = vec![id];
            std::fs::write(&active_file, "active").unwrap();
            std::fs::write(&enabled_file, "enabled").unwrap();
            std::fs::write(&busctl_env_override_file, override_lines).unwrap();
            let open_expect = OpenRestoreConfigExpectation {
                path: &cfg_path,
                expected_bytes: Some(b"public = false\nport = 8765\n"),
            };
            let err = restore_snapshot_with_receipt(
                "hub",
                &service_dir,
                Some(&s),
                None,
                false,
                Some(&open_expect),
            )
            .unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("Quarantined"),
                "P1-1 ({label_case}): unsafe manager-loaded env with harmless on-disk drop-in must quarantine: {msg}"
            );
            assert!(
                !unit_path.exists(),
                "P1-1 ({label_case}): quarantined unit must be removed"
            );
            assert_eq!(
                std::fs::read_to_string(&active_file).unwrap().trim(),
                "inactive",
                "P1-1 ({label_case}): quarantined unit must be stopped"
            );
        }
        std::fs::write(&busctl_env_override_file, "").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
    }

    // 2. Round 28 P2-1: Originally inactive, disabled unit activated by forward
    //    install -> rollback `disable` fails with NO unsafe drop-in -> MUST still
    //    run guarded `systemctl --user stop`, confirm inactive, and return error!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(!snap.was_active && snap.unit_file_state == "disabled");

        // Forward install left service active + enabled.
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "fail_disable_no_dropin").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("systemctl disable failed"),
            "P2-1: expected disable failure to be returned: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-1: originally inactive service MUST be stopped even when rollback `disable` fails cleanly"
        );
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls.contains("--user stop "),
            "P2-1: guarded stop must be invoked after failed disable:\n{calls}"
        );
    }

    // 3. Round 28 P2-2a: Originally absent standalone unit survives `disable --now`
    //    -> guarded containment helper independently re-establishes ownership and
    //    stops/disables it!
    {
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&disable_calls_file, "0").unwrap();
        std::fs::write(&mode_file, "survive_first_disable_now").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("disable --now returned exit"),
            "P2-2a: expected disable --now survival diagnostic: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-2a: guarded containment must stop unit that survived first disable --now"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "P2-2a: guarded containment must disable unit that survived first disable --now"
        );
        assert_eq!(
            std::fs::read_to_string(&disable_calls_file).unwrap().trim(),
            "2",
            "P2-2a: containment must have run second disable --now after ownership re-verification"
        );
    }

    // 4. Round 28 P2-2b: Standalone rollback restart fails in `AfterActivate` AND
    //    immediately following `systemctl show` fails transiently -> guarded
    //    containment re-establishes ownership on next `show` and stops it!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&show_fail_once_file, "0").unwrap();
        std::fs::write(&mode_file, "fail_show_after_rb_restart_once").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("state verification after restarting previous unit failed"),
            "P2-2b: expected transient show failure diagnostic: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-2b: guarded containment must stop rejected process after transient post-restart show failure"
        );
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls.contains("--user stop ") || calls.contains("--user disable --now "),
            "P2-2b: guarded containment must stop (and disable if enabled):\n{calls}"
        );
    }

    // 5. Round 28 P2-3: Originally inactive-enabled standalone unit rejected at
    //    `BeforeEnable` because an unsafe drop-in appeared during initial reload ->
    //    MUST verify restored enabled definition and disable it via containment!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&mode_file, "before_enable_unsafe_dropin").unwrap();
        std::fs::write(
            &busctl_args_file,
            format!(r#"["{exe_str}","daemon","--public"]"#),
        )
        .unwrap();
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("refused to leave restored unit") && !is_clean_install_error(&err),
            "P2-3: BeforeEnable rejection with surviving unsafe drop-in must verify and contain restored enabled unit: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "P2-3: surviving unsafe drop-in must be disabled via containment even on BeforeEnable rejection"
        );
        std::fs::write(&dropin_flag_file, "0").unwrap();
        let _ = std::fs::remove_file(&dropin_path);
    }

    // 6. Round 28 P2-8 + Round 29 P3-2: Failed atomic swap-back during Linux
    //    `install_transactional` MUST return `ServiceInstallPartialError` (NEVER
    //    `ServiceInstallCleanError`) carrying staged `file_id` and `.cryo-displaced.`
    //    when the filesystem supports atomic two-path exchange; AND deterministic
    //    move-aside fallback coverage (`set_test_force_exchange_fallback(true)`)
    //    must cleanly preserve the concurrent user edit with `ServiceInstallCleanError`.
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let supports_exchange = probe_atomic_exchange_supported(unit_path.parent().unwrap());
        let unit_for_hook = unit_path.clone();
        set_test_fail_swap_back(true);
        set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            if p == unit_for_hook {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.write_all(b"# concurrent user edit\n").unwrap();
            }
        })));
        let err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        set_test_fail_swap_back(false);
        set_test_pre_mutate_hook(None);
        if supports_exchange {
            assert!(
                !is_clean_install_error(&err),
                "P2-8: failed swap-back leaving staged unit at destination must NOT be ServiceInstallCleanError: {err:#}"
            );
            let partial = partial_install_receipt(&err)
                .expect("P2-8: failed swap-back must attach ServiceInstallPartialError receipt");
            assert!(
                partial.file_id.is_some() && partial.file_bytes.is_some(),
                "P2-8: partial receipt must carry staged file_id & bytes"
            );
            assert!(
                format!("{err:#}").contains(".cryo-displaced."),
                "P2-8: error must retain displaced-object path: {err:#}"
            );
        } else {
            assert!(
                is_clean_install_error(&err),
                "P3-2: without atomic exchange support, move-aside fallback must cleanly reject: {err:#}"
            );
        }

        // Deterministic fallback coverage regardless of filesystem exchange capability:
        std::fs::write(&unit_path, &public_unit).unwrap();
        let snap_fb = snapshot("hub", &service_dir).unwrap().unwrap();
        let unit_for_fb = unit_path.clone();
        set_test_force_exchange_fallback(true);
        set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            if p == unit_for_fb {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.write_all(b"# fallback concurrent edit\n").unwrap();
            }
        })));
        let fb_err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_fb),
            None,
        )
        .unwrap_err();
        set_test_force_exchange_fallback(false);
        set_test_pre_mutate_hook(None);
        assert!(
            is_clean_install_error(&fb_err),
            "P3-2: forced move-aside fallback must cleanly preserve concurrent edit: {fb_err:#}"
        );
        assert!(
            std::fs::read_to_string(&unit_path)
                .unwrap()
                .contains("# fallback concurrent edit"),
            "P3-2: forced move-aside fallback must preserve concurrent edit on disk"
        );
    }
}

#[test]
fn round29_linux_before_enable_new_dropin_partial_and_transient_show_still_stops() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let config_home = tmp.path().join("config");
    let state_home = tmp.path().join("state");
    let home = tmp.path().join("home");
    let unit_dir = config_home.join("systemd/user");
    let service_dir = tmp.path().join("service");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    std::fs::create_dir_all(&dropin_dir).unwrap();
    let dropin_path = dropin_dir.join("10-unsafe.conf");
    std::fs::write(
        &dropin_path,
        "[Service]\nEnvironment=\"XDG_CONFIG_HOME=/tmp/attacker\"\n",
    )
    .unwrap();

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();
    let public_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");
    let show_fail_cnt_file = tmp.path().join("show_fail_cnt.txt");
    let log_file = tmp.path().join("systemctl.log");

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo normal)"
case "$*" in
  *" show "*)
    if [ "$mode" = "fail_show_on_4th" ]; then
      c="$(cat "{sfc}" 2>/dev/null || echo 0)"
      c=$((c + 1))
      echo "$c" > "{sfc}"
      # Call 1: pre-mutation check before unit write
      # Call 2: post-reload check
      # Call 3: post-busctl refresh inside verify_effective_systemd_public_auth
      # Call 4: inside restore_systemd_enablement -> verify_owned_systemd_before_mutation!
      if [ "$c" -eq 4 ]; then
        echo "transient dbus timeout" >&2
        exit 1
      fi
    fi
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    df="$(cat "{dflag}" 2>/dev/null || echo 0)"
    if [ "$act" = "active" ]; then
      pid=7777
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath={unit}"
    if [ "$df" = "1" ]; then
      echo "DropInPaths={dropin}"
    else
      echo "DropInPaths="
    fi
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "appear_dropin_on_reload" ]; then
      printf '[Service]\nEnvironment=CRYO_EVIL=1\n' > "{dropin}"
      echo "1" > "{dflag}"
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" disable "*)
    echo "disabled" > "{en}"
    case "$*" in *"--now"*) echo "inactive" > "{act}" ;; esac
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        sfc = show_fail_cnt_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        dflag = dropin_flag_file.display(),
        unit = unit_path.display(),
        dropin = dropin_path.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    let busctl_script = format!(
        "#!/bin/sh\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}exit 0\n",
        exe = exe_str,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 1. Round 29 P2-2: Previously safe (`has_unverified_drop_ins = false`) enabled
    //    unit acquires an unsafe drop-in during initial `daemon-reload` of
    //    `install_transactional` -> MUST return non-clean `ServiceInstallPartialError`
    //    (NOT `ServiceInstallCleanError`) so outer setup runs `restore_service`!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        let safe_snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(!safe_snap.has_unverified_drop_ins);

        std::fs::write(&mode_file, "appear_dropin_on_reload").unwrap();
        let err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&safe_snap),
            None,
        )
        .unwrap_err();
        assert!(
            !is_clean_install_error(&err),
            "P2-2: newly acquired unsafe drop-in during BeforeEnable must NOT be classified as ServiceInstallCleanError: {err:#}"
        );
        assert!(
            partial_install_receipt(&err).is_some(),
            "P2-2: newly acquired unsafe drop-in must attach ServiceInstallPartialError receipt: {err:#}"
        );

        // Control: pre-existing `has_unverified_drop_ins = true` still returns clean error.
        let mut preexisting_snap = safe_snap;
        preexisting_snap.has_unverified_drop_ins = true;
        preexisting_snap.file_identities = vec![regular_file_identity(&unit_path)];
        std::fs::write(&dropin_path, "[Service]\nEnvironment=CRYO_EVIL=1\n").unwrap();
        std::fs::write(&dropin_flag_file, "1").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let pre_err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&preexisting_snap),
            None,
        )
        .unwrap_err();
        assert!(
            is_clean_install_error(&pre_err),
            "P2-2 control: pre-existing unverified drop-in should remain ServiceInstallCleanError: {pre_err:#}"
        );
    }

    // 2. Round 29 P2-3: Transient `systemctl show` failure inside
    //    `restore_systemd_enablement` followed by successful ownership
    //    re-verification on an originally inactive, disabled unit activated by
    //    forward install -> MUST STILL run safety check and guarded `stop` so
    //    the unit ends `inactive` while returning the original error!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(!snap.was_active);
        assert_eq!(snap.unit_file_state, "disabled");

        // Simulate forward install activating and enabling the unit, then
        // rollback hitting a transient `systemctl show` error before `disable`.
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&show_fail_cnt_file, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "fail_show_on_4th").unwrap();

        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("verify systemd unit ownership")
                || msg.contains("transient dbus timeout")
                || msg.contains("failed to inspect"),
            "P2-3: must preserve original transient inspection error: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-3: originally inactive unit MUST be stopped after transient show error once ownership re-verifies!"
        );
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls
                .lines()
                .any(|l| l.split_whitespace().any(|w| w == "stop")),
            "P2-3: expected guarded systemctl stop after ownership re-verification:\n{calls}"
        );
    }
}

#[test]
fn round30_linux_sandbox_directives_after_enable_show_fail_and_pre_stop_transient_show() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let config_home = tmp.path().join("config");
    let state_home = tmp.path().join("state");
    let home = tmp.path().join("home");
    let unit_dir = config_home.join("systemd/user");
    let service_dir = tmp.path().join("service");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = config_home.canonicalize().unwrap();

    // 1. Round 30 P1-1: On-disk unit parser & `patch_systemd_unit_force_public`
    //    MUST reject encrypted credentials and filesystem remapping directives.
    for directive in [
        "LoadCredentialEncrypted=secret:/tmp/evil.cred",
        "SetCredentialEncrypted=secret:AAAA",
        "BindPaths=/tmp/evil:/etc/cryo",
        "BindReadOnlyPaths=/tmp/evil:/usr/local/bin",
        "TemporaryFileSystem=/tmp/overlay",
    ] {
        let bad_unit = format!("[Service]\nExecStart=\"{exe_str}\" \"daemon\"\n{directive}\n");
        assert!(
            patch_systemd_unit_force_public(bad_unit.as_bytes(), &exe).is_none(),
            "P1-1: patch_systemd_unit_force_public must reject `{directive}`"
        );
    }

    let label = service_label("hub", &service_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    let public_unit = format!(
        "[Unit]\nDescription=Cryo\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let show_cnt_file = tmp.path().join("show_cnt.txt");
    let log_file = tmp.path().join("systemctl.log");

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo normal)"
case "$*" in
  *" show "*)
    if [ "$mode" = "after_enable_rb_restart_show_fail" ]; then
      sc="$(cat "{sc}" 2>/dev/null || echo 0)"
      if [ "$sc" = "arm_fail" ]; then
        echo "failed_once" > "{sc}"
        echo "transient post-restart show failure" >&2
        exit 1
      fi
    elif [ "$mode" = "pre_stop_transient_show_fail" ]; then
      sc="$(cat "{sc}" 2>/dev/null || echo 0)"
      if [ "$sc" = "arm_pre_stop_1" ]; then
        # Skip the post-disable confirmation show inside restore_systemd_enablement,
        # arming the transient failure specifically on the pre-stop ownership check!
        echo "arm_pre_stop_2" > "{sc}"
      elif [ "$sc" = "arm_pre_stop_2" ]; then
        echo "failed_once" > "{sc}"
        echo "transient pre-stop show failure" >&2
        exit 1
      fi
    fi
    act="$(cat "{act}" 2>/dev/null || echo inactive)"
    en="$(cat "{en}" 2>/dev/null || echo disabled)"
    if [ "$act" = "active" ]; then
      pid=7777
      cg="/user.slice/cryo"
      tasks=1
    else
      pid=0
      cg=""
      tasks=0
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "SubState=running"
    echo "MainPID=$pid"
    echo "UnitFileState=$en"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" enable "*)
    if [ "$mode" = "after_enable_rb_restart_show_fail" ]; then
      # Fail `enable` -> triggers standalone rollback in `AfterEnable` stage!
      exit 1
    fi
    echo "enabled" > "{en}"
    exit 0
    ;;
  *" restart "*)
    if [ "$mode" = "after_enable_rb_restart_show_fail" ]; then
      # Arm transient `show` failure right after standalone rollback `restart`!
      echo "arm_fail" > "{sc}"
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" disable "*)
    echo "disabled" > "{en}"
    case "$*" in *"--now"*) echo "inactive" > "{act}" ;; esac
    if [ "$mode" = "pre_stop_transient_show_fail" ]; then
      # Arm transient `show` failure specifically for the pre-stop check after disable!
      echo "arm_pre_stop_1" > "{sc}"
    fi
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        sc = show_cnt_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        unit = unit_path.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    let busctl_script = format!(
        "#!/bin/sh\ncase \"$*\" in *\"DBus.Peer Ping\"*) exit 0 ;; esac\n__exec_ex='{{\"type\":\"a(sasasttttuii)\",\"data\":[[\"{exe}\",[\"{exe}\",\"daemon\",\"--public\"],[],0,0,0,0,0,0,0]]}}'\n{get_all}exit 0\n",
        exe = exe_str,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 2. Round 30 P2-2: Standalone `install()` failing at `AfterEnable` whose
    //    rollback `restart` hits a transient `systemctl show` failure MUST
    //    re-establish ownership and contain (`disable --now`) the enabled unit!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "after_enable_rb_restart_show_fail").unwrap();

        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("state verification after restarting previous unit failed"),
            "P2-2: expected post-restart show failure, got: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-2: AfterEnable post-restart show failure must stop unit via containment"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "P2-2: AfterEnable post-restart show failure must disable unit via containment"
        );
    }

    // 3. Round 30 P2-4: Transient `systemctl show` failure specifically on the
    //    pre-`stop` ownership check AFTER `systemctl disable` succeeded on an
    //    originally inactive, disabled unit -> MUST re-verify ownership & safety
    //    and still execute guarded `systemctl --user stop` while returning error!
    {
        std::fs::write(&unit_path, &public_unit).unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();

        // Forward install activated & enabled the unit; during rollback `disable`
        // succeeds, then pre-`stop` `systemctl show` fails once transiently.
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&show_cnt_file, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        std::fs::write(&mode_file, "pre_stop_transient_show_fail").unwrap();

        let err = restore_snapshot_with_receipt("hub", &service_dir, Some(&snap), None, true, None)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("before stop")
                && format!("{err:#}").contains("transient pre-stop show failure"),
            "P2-4: must preserve original pre-stop transient inspection error: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "P2-4: disable should have succeeded"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-4: originally inactive unit MUST still be stopped after pre-stop transient show failure!"
        );
    }
}

#[test]
fn round31_linux_preflight_getall_pending_dropin_need_reload_and_active_disabled_rollback() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("config");
    let state_home = tmp.path().join("state");
    let service_dir = tmp.path().join("service-dir");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(config_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_dir = config_home.join("systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    let unit_path = unit_dir.join(format!("{label}.service"));
    let dropin_dir = unit_dir.join(format!("{label}.service.d"));
    let dropin_path = dropin_dir.join("99-pending.conf");

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = std::fs::canonicalize(&config_home).unwrap();
    let orig_unit = format!(
        "[Unit]\nDescription=Original\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );

    let mode_file = tmp.path().join("mode.txt");
    let busctl_mode_file = tmp.path().join("busctl_mode.txt");
    let mgr_unit_path_file = tmp.path().join("mgr_unit_path.txt");
    let override_unit_file = tmp.path().join("override_unit.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let dropin_flag_file = tmp.path().join("dropin_flag.txt");
    let need_reload_file = tmp.path().join("need_reload.txt");
    let sfo_file = tmp.path().join("sfo.txt");
    let log_file = tmp.path().join("systemctl.log");

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo normal)"
act="$(cat "{act}" 2>/dev/null || echo inactive)"
en="$(cat "{en}" 2>/dev/null || echo disabled)"
df="$(cat "{dflag}" 2>/dev/null || echo 0)"
nr="$(cat "{nr}" 2>/dev/null || echo no)"
case "$*" in
  *" show "*)
    if [ "$mode" = "active_disabled_after_enable_show_fail" ]; then
      sfo_val="$(cat "{sfo}" 2>/dev/null || echo 0)"
      if [ "$sfo_val" = "1" ]; then
        # Fail post-enable pre-activation show (genuinely triggers AfterEnable rollback, NOT AfterActivate!)
        echo "2" > "{sfo}"
        echo "transient pre-activation show failure after enable" >&2
        exit 1
      elif [ "$sfo_val" = "3" ]; then
        echo "4" > "{sfo}"
        echo "transient show failure after rollback restart" >&2
        exit 1
      fi
    elif [ "$mode" = "active_disabled_before_enable_initial_show_fail" ]; then
      sfo_val="$(cat "{sfo}" 2>/dev/null || echo 0)"
      if [ "$sfo_val" = "1" ]; then
        # First rollback ownership inspection fails transiently once; subsequent
        # guarded containment `show` succeeds and observes the still-active unit!
        echo "2" > "{sfo}"
        echo "transient initial rollback ownership show failure" >&2
        exit 1
      fi
    elif [ "$mode" = "fail_daemon_disable" ]; then
      ov_unit="$(cat "{ov_unit}" 2>/dev/null || true)"
      echo "LoadState=loaded"
      echo "ActiveState=active"
      echo "UnitFileState=enabled"
      echo "FragmentPath=$ov_unit"
      echo "DropInPaths="
      echo "MainPID=4242"
      echo "ControlGroup=/user.slice/daemon.service"
      echo "TasksCurrent=1"
      echo "NeedDaemonReload=no"
      exit 0
    elif [ "$mode" = "absent_then_loaded_after_reload" ]; then
      if [ -f "{ov_unit}" ]; then
        ov_unit="$(cat "{ov_unit}" 2>/dev/null || true)"
        if [ -n "$ov_unit" ] && [ -f "$ov_unit" ]; then
          echo "LoadState=loaded"
          echo "ActiveState=inactive"
          echo "UnitFileState=disabled"
          echo "FragmentPath=$ov_unit"
          echo "DropInPaths="
          echo "MainPID=0"
          echo "ControlGroup="
          echo "TasksCurrent=0"
          echo "NeedDaemonReload=no"
          exit 0
        fi
      fi
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
      exit 0
    elif [ "$mode" = "absent_with_runtime_dropin" ]; then
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
      exit 0
    fi
    pid="0"; cg=""; tasks="0"
    if [ "$act" = "active" ] || [ "$act" = "deactivating" ]; then
      pid="9191"; cg="/user.slice/hub.service"; tasks="1"
    fi
    dp=""
    if [ "$df" = "1" ]; then
      dp="{dropin}"
    fi
    fp="{unit}"
    ov_unit="$(cat "{ov_unit}" 2>/dev/null || true)"
    if [ -n "$ov_unit" ]; then
      fp="$ov_unit"
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths=$dp"
    echo "MainPID=$pid"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    echo "NeedDaemonReload=$nr"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$mode" = "active_disabled_before_enable_dropin" ]; then
      mkdir -p "{dropin_dir}"
      printf '[Service]\nEnvironment=CRYO_UNSAFE=1\n' > "{dropin}"
      echo "1" > "{dflag}"
    elif [ "$mode" = "active_disabled_before_enable_initial_show_fail" ]; then
      # Fail forward daemon-reload to trigger BeforeEnable rollback, and arm
      # transient failure for rollback's initial ownership `show`!
      echo "1" > "{sfo}"
      echo "simulated daemon-reload failure" >&2
      exit 1
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    if [ "$mode" = "active_disabled_after_enable_show_fail" ]; then
      # Arm failure on the post-enable pre-activation `show` (AfterEnable stage!)
      echo "1" > "{sfo}"
    fi
    exit 0
    ;;
  *" disable --now "*)
    if [ "$mode" = "fail_daemon_disable" ]; then
      echo "simulated disable failure" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" disable "*)
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" try-restart "*|*" restart "*)
    if [ "$mode" = "active_disabled_after_enable_show_fail" ]; then
      # Rollback restart leaves a surviving active process, then fails AND
      # arms a transient failure on the immediately following `show`!
      echo "active" > "{act}"
      echo "3" > "{sfo}"
      exit 1
    fi
    echo "active" > "{act}"
    exit 0
    ;;
  *" start "*)
    echo "active" > "{act}"
    exit 0
    ;;
  *" stop "*)
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "forbid_stop" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        dflag = dropin_flag_file.display(),
        nr = need_reload_file.display(),
        sfo = sfo_file.display(),
        unit = unit_path.display(),
        dropin = dropin_path.display(),
        dropin_dir = dropin_dir.display(),
        ov_unit = override_unit_file.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, None);
    let busctl_script = format!(
        r#"#!/bin/sh
bmode="$(cat "{bmode}" 2>/dev/null || echo ok)"
if [ "$bmode" = "fail_ping" ]; then
  echo "Failed to connect to bus: No medium found" >&2
  exit 1
fi
case "$*" in
  *"get-property"*"Manager UnitPath"*)
    mup="$(cat "{mup}" 2>/dev/null || true)"
    if [ -n "$mup" ]; then
      printf '{{"type":"as","data":["%s"]}}\n' "$mup"
      exit 0
    fi
    ;;
  *"DBus.Peer Ping"*)
    exit 0
    ;;
esac
if [ "$bmode" = "fail_getall" ]; then
  echo "Call failed: Access denied" >&2
  exit 1
elif [ "$bmode" = "missing_exec_start_ex" ]; then
  # Simulate systemd v242 Properties.GetAll omitting ExecStartEx!
  printf '{{"type":"a{{sv}}","data":[{{"Environment":{{"type":"as","data":[]}}}}]}}\n'
  exit 0
fi
__exec_ex='{{"type":"a(sasasttttuii)","data":[["{exe}",["{exe}","daemon","--public"],[],0,0,0,0,0,0,0]]}}'
{get_all}exit 0
"#,
        bmode = busctl_mode_file.display(),
        mup = mgr_unit_path_file.display(),
        exe = exe_str,
        get_all = get_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 1. P2-1: `DBus.Peer Ping` succeeds, but `Properties.GetAll` either fails
    //    OR omits `ExecStartEx` (systemd v242). Both standalone `install` and
    //    `install_transactional` MUST fail cleanly BEFORE writing the unit file
    //    or calling `daemon-reload`!
    for bmode in ["fail_getall", "missing_exec_start_ex"] {
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let orig_id = regular_file_identity(&unit_path);
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "no").unwrap();
        std::fs::write(&busctl_mode_file, "ok").unwrap();
        let snap = snapshot("hub", &service_dir).unwrap().unwrap();

        std::fs::write(&busctl_mode_file, bmode).unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_standalone = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            is_clean_install_error(&err_standalone),
            "P2-1 ({bmode}): standalone install must abort cleanly before mutation: {err_standalone:#}"
        );
        assert_eq!(regular_file_identity(&unit_path), orig_id);
        assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), orig_unit);
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls.contains("daemon-reload") && !calls.contains("enable"),
            "P2-1 ({bmode}): must not reload/mutate service on GetAll preflight failure:\n{calls}"
        );

        std::fs::write(&log_file, "").unwrap();
        let err_tx = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        assert!(
            is_clean_install_error(&err_tx),
            "P2-1 ({bmode}): install_transactional must abort cleanly before mutation: {err_tx:#}"
        );
        assert_eq!(regular_file_identity(&unit_path), orig_id);
        assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), orig_unit);
    }

    // 2. P2-2: (a) Pending on-disk unsafe drop-in NOT in `DropInPaths`, and
    //    (b) `NeedDaemonReload=yes`, MUST BOTH be rejected cleanly BEFORE
    //    writing the unit file or running `daemon-reload`!
    std::fs::write(&busctl_mode_file, "ok").unwrap();
    {
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let orig_id = regular_file_identity(&unit_path);
        std::fs::create_dir_all(&dropin_dir).unwrap();
        std::fs::write(&dropin_path, "[Service]\nEnvironment=CRYO_PENDING=1\n").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "no").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            is_clean_install_error(&err) && format!("{err:#}").contains("non-policy directive"),
            "P2-2a: pending on-disk unsafe drop-in must abort cleanly before write: {err:#}"
        );
        assert_eq!(regular_file_identity(&unit_path), orig_id);
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls.contains("daemon-reload"),
            "P2-2a: must not run daemon-reload when pending drop-in is unsafe:\n{calls}"
        );
        let _ = std::fs::remove_file(&dropin_path);
    }
    {
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let orig_id = regular_file_identity(&unit_path);
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "yes").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            is_clean_install_error(&err) && format!("{err:#}").contains("NeedDaemonReload=yes"),
            "P2-2b: NeedDaemonReload=yes must abort cleanly before write: {err:#}"
        );
        assert_eq!(regular_file_identity(&unit_path), orig_id);
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls.contains("daemon-reload"),
            "P2-2b: must not run daemon-reload when NeedDaemonReload=yes:\n{calls}"
        );
        std::fs::write(&need_reload_file, "no").unwrap();
    }

    // 3. P2-3: Standalone active-but-disabled service (`ActiveState=active`,
    //    `UnitFileState=disabled`) MUST be contained in BOTH:
    //    (a) `AfterEnable` rollback post-restart `show` failure, AND
    //    (b) `BeforeEnable` rollback when a newly unsafe drop-in survives!
    {
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "no").unwrap();
        std::fs::write(&sfo_file, "0").unwrap();
        std::fs::write(&mode_file, "active_disabled_after_enable_show_fail").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("state verification after restarting previous unit failed")
                && !is_clean_install_error(&err),
            "P2-3a: active-but-disabled AfterEnable post-restart show failure must report verification error: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-3a/P3-1: active-but-disabled service MUST be stopped via containment after post-restart show failure"
        );
        let calls_3a = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_3a.contains("try-restart"),
            "P3-1: AfterEnable regression must fail BEFORE forward try-restart:\n{calls_3a}"
        );
        assert!(
            calls_3a.contains("--user stop "),
            "P3-1: guarded containment must actually issue `systemctl --user stop` for surviving process:\n{calls_3a}"
        );
    }
    {
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "no").unwrap();
        std::fs::write(&mode_file, "active_disabled_before_enable_dropin").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("refused to leave restored unit")
                && !is_clean_install_error(&err),
            "P2-3b: active-but-disabled BeforeEnable unsafe drop-in must verify and contain restored active unit: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-3b: active-but-disabled service MUST be stopped via containment on BeforeEnable unsafe drop-in"
        );
    }

    // 4. Round 32 P2-7: Active-but-disabled standalone service where rollback's
    //    INITIAL ownership `systemctl show` fails transiently during `BeforeEnable` ->
    //    guarded containment MUST re-verify ownership and stop the active unit!
    {
        let _ = std::fs::remove_file(&dropin_path);
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "no").unwrap();
        std::fs::write(&sfo_file, "0").unwrap();
        std::fs::write(
            &mode_file,
            "active_disabled_before_enable_initial_show_fail",
        )
        .unwrap();
        std::fs::write(&log_file, "").unwrap();

        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("ownership inspection failed")
                && !is_clean_install_error(&err),
            "P2-7: expected initial rollback ownership inspection error: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-7: active-but-disabled service MUST be stopped via containment when initial BeforeEnable show fails"
        );
        let calls_p27 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_p27.contains("--user stop "),
            "P2-7: containment must run `systemctl --user stop`:\n{calls_p27}"
        );
    }

    // 5. Round 32 P2-8 + Round 33 P2-3: Initially ABSENT unit (`LoadState=not-found`)
    //    with a pending unsafe drop-in across EVERY omitted `systemd-analyze --user unit-paths`
    //    search directory (`$XDG_RUNTIME_DIR/systemd/user`, `transient`, `generator`,
    //    `$XDG_CONFIG_DIRS/systemd/user`), PLUS `SYSTEMD_UNIT_PATH` override-vs-insert
    //    semantics -> preflight MUST reject cleanly BEFORE writing or reloading!
    {
        let _ = std::fs::remove_file(&dropin_path);
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&mode_file, "absent_with_runtime_dropin").unwrap();

        let prev_rt = std::env::var_os("XDG_RUNTIME_DIR");
        let prev_cfg_dirs = std::env::var_os("XDG_CONFIG_DIRS");
        let prev_unit_path = std::env::var_os("SYSTEMD_UNIT_PATH");

        // 5a. Runtime `user`, `transient`, `generator` + `XDG_CONFIG_DIRS/systemd/user`:
        for (case_name, use_cfg_dir, rel_sub) in [
            ("XDG_RUNTIME_DIR/systemd/user", false, "systemd/user"),
            (
                "XDG_RUNTIME_DIR/systemd/transient",
                false,
                "systemd/transient",
            ),
            (
                "XDG_RUNTIME_DIR/systemd/generator",
                false,
                "systemd/generator",
            ),
            ("XDG_CONFIG_DIRS/systemd/user", true, "systemd/user"),
        ] {
            let case_tmp = tempfile::tempdir().unwrap();
            let dropin_base = case_tmp
                .path()
                .join(rel_sub)
                .join(format!("{label}.service.d"));
            std::fs::create_dir_all(&dropin_base).unwrap();
            std::fs::write(
                dropin_base.join("10-pending.conf"),
                "[Service]\nEnvironment=CRYO_PENDING_UNSAFE=1\n",
            )
            .unwrap();
            std::fs::write(&log_file, "").unwrap();
            // Safety: `_env` holds the process-wide env-var test mutex.
            unsafe {
                std::env::remove_var("SYSTEMD_UNIT_PATH");
                if use_cfg_dir {
                    std::env::remove_var("XDG_RUNTIME_DIR");
                    std::env::set_var("XDG_CONFIG_DIRS", case_tmp.path());
                } else {
                    std::env::remove_var("XDG_CONFIG_DIRS");
                    std::env::set_var("XDG_RUNTIME_DIR", case_tmp.path());
                }
            }
            let err = install(
                "hub",
                &service_dir,
                &exe,
                &["daemon", "--public"],
                &service_dir.join("hub.log"),
                true,
            )
            .unwrap_err();
            assert!(
                is_clean_install_error(&err) && format!("{err:#}").contains("non-policy directive"),
                "P2-3 ({case_name}): pending drop-in on absent unit must abort cleanly before write: {err:#}"
            );
            assert!(
                !unit_path.exists(),
                "P2-3 ({case_name}): unit file must NOT be written"
            );
            let calls = std::fs::read_to_string(&log_file).unwrap();
            assert!(
                !calls.contains("daemon-reload"),
                "P2-3 ({case_name}): daemon-reload must NOT run:\n{calls}"
            );
        }

        // 5b. Round 34 P2-2: `XDG_DATA_DIRS` vendor retention + exact `SYSTEMD_UNIT_PATH`
        //     semantics (`systemd-analyze --user unit-paths` / `path-lookup.c`) +
        //     authoritative running-manager `UnitPath` D-Bus property precedence!
        {
            let rt_tmp = tempfile::tempdir().unwrap();
            let custom_tmp = tempfile::tempdir().unwrap();
            let prev_data_dirs = std::env::var_os("XDG_DATA_DIRS");
            let rt_drop = rt_tmp
                .path()
                .join("systemd/transient")
                .join(format!("{label}.service.d"));
            std::fs::create_dir_all(&rt_drop).unwrap();
            std::fs::write(
                rt_drop.join("10-rt.conf"),
                "[Service]\nEnvironment=CRYO_RT=1\n",
            )
            .unwrap();

            // `XDG_DATA_DIRS=/opt/custom` MUST still include `/usr/local/share/systemd/user`
            // and `/usr/share/systemd/user` alongside `/opt/custom/systemd/user`.
            unsafe {
                std::env::remove_var("SYSTEMD_UNIT_PATH");
                std::env::set_var("XDG_DATA_DIRS", "/opt/custom");
                std::env::set_var("XDG_RUNTIME_DIR", rt_tmp.path());
            }
            let data_paths = super::linux::systemd_unit_paths_from_env();
            assert!(
                data_paths.contains(&PathBuf::from("/opt/custom/systemd/user"))
                    && data_paths.contains(&PathBuf::from("/usr/local/share/systemd/user"))
                    && data_paths.contains(&PathBuf::from("/usr/share/systemd/user")),
                "P2-2: XDG_DATA_DIRS override must retain vendor share unit paths, got {data_paths:?}"
            );

            // Replace mode (`SYSTEMD_UNIT_PATH=<custom>`, no trailing `:`): ignores rt_tmp!
            unsafe {
                std::env::set_var("SYSTEMD_UNIT_PATH", custom_tmp.path());
            }
            let discovered_replace = discover_on_disk_systemd_dropins(&label).unwrap();
            assert!(
                discovered_replace.is_empty(),
                "P2-2: SYSTEMD_UNIT_PATH without trailing ':' must replace standard paths, found {discovered_replace:?}"
            );

            // Internal empty segment (`/tmp/a::/tmp/b`) does NOT insert defaults!
            unsafe {
                std::env::set_var("SYSTEMD_UNIT_PATH", "/tmp/a::/tmp/b");
            }
            let internal_empty = super::linux::systemd_unit_paths_from_env();
            assert_eq!(
                internal_empty,
                vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")],
                "P2-2: internal '::' must NOT insert standard paths"
            );

            // Leading empty segment (`:/tmp/a`) does NOT insert defaults!
            unsafe {
                std::env::set_var("SYSTEMD_UNIT_PATH", ":/tmp/a");
            }
            assert_eq!(
                super::linux::systemd_unit_paths_from_env(),
                vec![PathBuf::from("/tmp/a")],
                "P2-2: leading ':' must NOT insert standard paths"
            );

            // Empty string (`""`) yields empty list!
            unsafe {
                std::env::set_var("SYSTEMD_UNIT_PATH", "");
            }
            assert!(
                super::linux::systemd_unit_paths_from_env().is_empty(),
                "P2-2: empty SYSTEMD_UNIT_PATH must yield empty search path"
            );

            // Round 36 P3-3: Verify exact systemd 252 behavior for:
            // (a) `XDG_DATA_DIRS` unset -> `/usr/local/share/systemd/user` and
            //     `/usr/share/systemd/user` precede `/usr/local/lib/systemd/user`;
            // (b) `XDG_CONFIG_DIRS=""` (explicitly empty) -> `/etc/xdg/systemd/user` omitted;
            // (c) Relative `XDG_CONFIG_HOME`, `XDG_RUNTIME_DIR`, `XDG_DATA_HOME`
            //     resolved against cwd!
            let cwd = std::env::current_dir().unwrap();
            let prev_cfg_home_p33 = std::env::var_os("XDG_CONFIG_HOME");
            let prev_data_home_p33 = std::env::var_os("XDG_DATA_HOME");
            unsafe {
                std::env::remove_var("SYSTEMD_UNIT_PATH");
                std::env::remove_var("XDG_DATA_DIRS");
                std::env::set_var("XDG_CONFIG_DIRS", "");
            }
            let unset_data_empty_cfg = super::linux::systemd_unit_paths_from_env();
            assert!(
                !unset_data_empty_cfg.contains(&PathBuf::from("/etc/xdg/systemd/user")),
                "P3-3: explicitly empty XDG_CONFIG_DIRS must omit /etc/xdg/systemd/user, got {unset_data_empty_cfg:?}"
            );
            let idx_share = unset_data_empty_cfg
                .iter()
                .position(|p| p == &PathBuf::from("/usr/local/share/systemd/user"))
                .expect("P3-3: missing /usr/local/share/systemd/user");
            let idx_lib = unset_data_empty_cfg
                .iter()
                .position(|p| p == &PathBuf::from("/usr/local/lib/systemd/user"))
                .expect("P3-3: missing /usr/local/lib/systemd/user");
            assert!(
                idx_share < idx_lib,
                "P3-3: when XDG_DATA_DIRS is unset, /usr/local/share/systemd/user must precede /usr/local/lib/systemd/user: {unset_data_empty_cfg:?}"
            );

            unsafe {
                std::env::set_var("XDG_CONFIG_HOME", "rel-cfg-home");
                std::env::set_var("XDG_RUNTIME_DIR", "rel-rt-dir");
                std::env::set_var("XDG_DATA_HOME", "rel-data-home");
                std::env::remove_var("XDG_CONFIG_DIRS");
            }
            let rel_xdg = super::linux::systemd_unit_paths_from_env();
            assert!(
                rel_xdg.contains(&cwd.join("rel-cfg-home/systemd/user.control"))
                    && rel_xdg.contains(&cwd.join("rel-cfg-home/systemd/user"))
                    && rel_xdg.contains(&cwd.join("rel-rt-dir/systemd/transient"))
                    && rel_xdg.contains(&cwd.join("rel-data-home/systemd/user")),
                "P3-3: relative XDG_CONFIG_HOME/XDG_RUNTIME_DIR/XDG_DATA_HOME must resolve against cwd, got {rel_xdg:?}"
            );
            unsafe {
                match prev_cfg_home_p33 {
                    Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                    None => std::env::remove_var("XDG_CONFIG_HOME"),
                }
                match prev_data_home_p33 {
                    Some(v) => std::env::set_var("XDG_DATA_HOME", v),
                    None => std::env::remove_var("XDG_DATA_HOME"),
                }
                std::env::set_var("XDG_RUNTIME_DIR", rt_tmp.path());
            }

            // Round 35 P3-2: Overridden absolute `XDG_CONFIG_HOME` MUST NOT include
            // `~/.config/systemd/user`, and relative `XDG_CONFIG_DIRS` / `XDG_DATA_DIRS`
            // entries MUST resolve against cwd (matching systemd 252)!
            unsafe {
                std::env::remove_var("SYSTEMD_UNIT_PATH");
                std::env::set_var("XDG_CONFIG_DIRS", "rel-cfg-dir:/opt/cfg-abs");
                std::env::set_var("XDG_DATA_DIRS", "rel-data-dir:/opt/data-abs");
            }
            let xdg_resolved = super::linux::systemd_unit_paths_from_env();
            assert!(
                !xdg_resolved.contains(&home.join(".config/systemd/user")),
                "P3-2: overridden absolute XDG_CONFIG_HOME must NOT include ~/.config/systemd/user, got {xdg_resolved:?}"
            );
            assert!(
                xdg_resolved.contains(&cwd.join("rel-cfg-dir/systemd/user"))
                    && xdg_resolved.contains(&PathBuf::from("/opt/cfg-abs/systemd/user"))
                    && xdg_resolved.contains(&cwd.join("rel-data-dir/systemd/user"))
                    && xdg_resolved.contains(&PathBuf::from("/opt/data-abs/systemd/user")),
                "P3-2: relative XDG_CONFIG_DIRS/XDG_DATA_DIRS must resolve against cwd, got {xdg_resolved:?}"
            );

            // Relative path resolves against CWD!
            unsafe {
                std::env::set_var("SYSTEMD_UNIT_PATH", "rel-unit-dir:/tmp/a");
            }
            assert_eq!(
                super::linux::systemd_unit_paths_from_env(),
                vec![cwd.join("rel-unit-dir"), PathBuf::from("/tmp/a")],
                "P2-2: relative SYSTEMD_UNIT_PATH component must resolve against cwd"
            );

            // Round 35 P3-3: Same-name drop-in shadowing and `/dev/null` masking
            // follow systemd's exact two-phase precedence order so shadowed unsafe
            // drop-ins do NOT spuriously block installation!
            {
                let sh_high = tempfile::tempdir().unwrap();
                let sh_low = tempfile::tempdir().unwrap();
                // (a) `high/service.d/10-defaults.conf` (unsafe) shadowed by
                //     `low/<label>.service.d/10-defaults.conf` (harmless) -> harmless wins!
                std::fs::create_dir_all(sh_high.path().join("service.d")).unwrap();
                std::fs::create_dir_all(sh_low.path().join(format!("{label}.service.d"))).unwrap();
                std::fs::write(
                    sh_high.path().join("service.d/10-defaults.conf"),
                    "[Service]\nEnvironment=SHADOWED_UNSAFE=1\n",
                )
                .unwrap();
                std::fs::write(
                    sh_low
                        .path()
                        .join(format!("{label}.service.d/10-defaults.conf")),
                    "[Service]\nTimeoutStopSec=15\n",
                )
                .unwrap();
                // (b) `low/service.d/20-masked.conf` (unsafe) masked by
                //     `high/<label>.service.d/20-masked.conf -> /dev/null` -> suppressed!
                std::fs::create_dir_all(sh_low.path().join("service.d")).unwrap();
                std::fs::create_dir_all(sh_high.path().join(format!("{label}.service.d"))).unwrap();
                std::fs::write(
                    sh_low.path().join("service.d/20-masked.conf"),
                    "[Service]\nEnvironment=MASKED_UNSAFE=1\n",
                )
                .unwrap();
                std::os::unix::fs::symlink(
                    "/dev/null",
                    sh_high
                        .path()
                        .join(format!("{label}.service.d/20-masked.conf")),
                )
                .unwrap();

                unsafe {
                    std::env::set_var(
                        "SYSTEMD_UNIT_PATH",
                        format!("{}:{}", sh_high.path().display(), sh_low.path().display()),
                    );
                }
                let effective = discover_on_disk_systemd_dropins(&label).unwrap();
                assert_eq!(
                    effective.len(),
                    1,
                    "P3-3: shadowed unsafe drop-in and /dev/null-masked drop-in must not be returned: {effective:?}"
                );
                assert!(
                    effective[0].ends_with(&format!("{label}.service.d/10-defaults.conf")),
                    "P3-3: unit-specific 10-defaults.conf must win over high/service.d: {effective:?}"
                );
                verify_harmless_policy_only_systemd_dropins(&effective).unwrap();

                // (c) An unshadowed unsafe drop-in is STILL discovered and rejected!
                std::fs::write(
                    sh_low.path().join("service.d/30-live-unsafe.conf"),
                    "[Service]\nEnvironment=UNSHADOWED_BAD=1\n",
                )
                .unwrap();
                let effective2 = discover_on_disk_systemd_dropins(&label).unwrap();
                assert!(
                    verify_harmless_policy_only_systemd_dropins(&effective2).is_err(),
                    "P3-3: unshadowed unsafe drop-in must still be rejected: {effective2:?}"
                );
            }

            // Append mode (`SYSTEMD_UNIT_PATH=<custom>:`): appends standard paths including transient!
            unsafe {
                std::env::set_var(
                    "SYSTEMD_UNIT_PATH",
                    format!("{}:", custom_tmp.path().display()),
                );
            }
            let discovered_insert = discover_on_disk_systemd_dropins(&label).unwrap();
            assert!(
                discovered_insert
                    .iter()
                    .any(|p| p.ends_with("10-rt.conf")),
                "P2-2: SYSTEMD_UNIT_PATH with trailing ':' must append standard paths, got {discovered_insert:?}"
            );

            // Manager `UnitPath` D-Bus property takes precedence over CLI env!
            let mgr_tmp = tempfile::tempdir().unwrap();
            let mgr_drop = mgr_tmp.path().join(format!("{label}.service.d"));
            std::fs::create_dir_all(&mgr_drop).unwrap();
            std::fs::write(
                mgr_drop.join("10-mgr.conf"),
                "[Service]\nEnvironment=CRYO_MGR=1\n",
            )
            .unwrap();
            std::fs::write(&mgr_unit_path_file, mgr_tmp.path().display().to_string()).unwrap();
            unsafe {
                std::env::set_var("SYSTEMD_UNIT_PATH", custom_tmp.path());
            }
            let mgr_discovered = discover_on_disk_systemd_dropins(&label).unwrap();
            assert!(
                mgr_discovered.iter().any(|p| p.ends_with("10-mgr.conf")),
                "P2-2: running manager's UnitPath D-Bus property must take precedence over CLI env, got {mgr_discovered:?}"
            );
            let mgr_err = install(
                "hub",
                &service_dir,
                &exe,
                &["daemon", "--public"],
                &service_dir.join("hub.log"),
                true,
            )
            .unwrap_err();
            assert!(
                is_clean_install_error(&mgr_err)
                    && format!("{mgr_err:#}").contains("non-policy directive"),
                "P2-2: unsafe drop-in in manager UnitPath must abort install cleanly: {mgr_err:#}"
            );
            let _ = std::fs::remove_file(&mgr_unit_path_file);
            unsafe {
                match prev_data_dirs {
                    Some(v) => std::env::set_var("XDG_DATA_DIRS", v),
                    None => std::env::remove_var("XDG_DATA_DIRS"),
                }
            }
        }

        unsafe {
            match prev_rt {
                Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
                None => std::env::remove_var("XDG_RUNTIME_DIR"),
            }
            match prev_cfg_dirs {
                Some(v) => std::env::set_var("XDG_CONFIG_DIRS", v),
                None => std::env::remove_var("XDG_CONFIG_DIRS"),
            }
            match prev_unit_path {
                Some(v) => std::env::set_var("SYSTEMD_UNIT_PATH", v),
                None => std::env::remove_var("SYSTEMD_UNIT_PATH"),
            }
        }
    }

    // 6. Round 32 P3-3 + Round 33 P2-4:
    //    (a) `parse_systemd_show_props` MUST reject missing or invalid `NeedDaemonReload`.
    //    (b) `verify_effective_systemd_command` MUST reject `NeedDaemonReload=yes`
    //        BOTH on the initial state AND on the refreshed post-`busctl` state!
    {
        let missing_nr = "\
LoadState=loaded
ActiveState=active
UnitFileState=enabled
FragmentPath=/tmp/test.service
DropInPaths=
MainPID=1234
ControlGroup=/user.slice/test.service
TasksCurrent=1
";
        assert!(
            parse_systemd_show_props(missing_nr).is_err(),
            "P3-3: missing NeedDaemonReload must be rejected"
        );
        let invalid_nr = format!("{missing_nr}NeedDaemonReload=maybe\n");
        assert!(
            parse_systemd_show_props(&invalid_nr).is_err(),
            "P3-3: unrecognized NeedDaemonReload value must be rejected"
        );
        let yes_nr = format!("{missing_nr}NeedDaemonReload=yes\n");
        assert!(
            parse_systemd_show_props(&yes_nr)
                .unwrap()
                .need_daemon_reload
        );
        let no_nr = format!("{missing_nr}NeedDaemonReload=no\n");
        assert!(!parse_systemd_show_props(&no_nr).unwrap().need_daemon_reload);

        // P2-4a: initial `state.need_daemon_reload = true` is rejected immediately.
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let expected_argv = vec![exe_str.clone(), "daemon".into(), "--public".into()];
        let initial_dirty_state = SystemdUnitState {
            load_state: "loaded".into(),
            active_state: "active".into(),
            unit_file_state: "enabled".into(),
            fragment_path: Some(unit_path.display().to_string()),
            drop_in_paths: Vec::new(),
            exec_start_lines: Vec::new(),
            main_pid: 9191,
            control_group: Some("/user.slice/hub.service".into()),
            tasks_current: TasksCurrentState::Count(1),
            need_daemon_reload: true,
        };
        let err_pre = verify_effective_systemd_command(
            &label,
            &initial_dirty_state,
            &unit_path,
            orig_unit.as_bytes(),
            &expected_argv,
            true,
            true,
            false,
        )
        .unwrap_err();
        assert!(
            format!("{err_pre:#}").contains("NeedDaemonReload=yes"),
            "P2-4a: initial NeedDaemonReload=yes must be rejected: {err_pre:#}"
        );

        // P2-4b: clean initial state, then `NeedDaemonReload=yes` appears on
        // the post-`busctl` refreshed `systemctl show` state -> MUST be rejected!
        std::fs::write(&mode_file, "normal").unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&dropin_flag_file, "0").unwrap();
        std::fs::write(&need_reload_file, "yes").unwrap();
        std::fs::write(&busctl_mode_file, "ok").unwrap();
        let initial_clean_state = SystemdUnitState {
            need_daemon_reload: false,
            ..initial_dirty_state
        };
        let err_post = verify_effective_systemd_command(
            &label,
            &initial_clean_state,
            &unit_path,
            orig_unit.as_bytes(),
            &expected_argv,
            true,
            true,
            false,
        )
        .unwrap_err();
        assert!(
            format!("{err_post:#}").contains("NeedDaemonReload=yes"),
            "P2-4b: post-busctl refreshed NeedDaemonReload=yes must be rejected: {err_post:#}"
        );
        std::fs::write(&need_reload_file, "no").unwrap();
    }

    // 7. Round 34 P3-1: Quoted `DropInPaths` containing spaces and C-escapes
    //    MUST be decoded cleanly instead of split by `split_whitespace()`.
    {
        let space_tmp = tempfile::tempdir().unwrap();
        let spaced_dir = space_tmp.path().join("dir with spaces/unit.service.d");
        std::fs::create_dir_all(&spaced_dir).unwrap();
        let policy_conf = spaced_dir.join("10-policy.conf");
        let unsafe_conf = spaced_dir.join("20-unsafe.conf");
        std::fs::write(&policy_conf, "[Service]\nTimeoutStopSec=15\n").unwrap();
        std::fs::write(&unsafe_conf, "[Service]\nEnvironment=BAD=1\n").unwrap();

        let show_quoted = format!(
            "LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=/tmp/u.service\nDropInPaths=\"{}\" \"{}\"\nMainPID=1234\nControlGroup=/user.slice/u.service\nTasksCurrent=1\nNeedDaemonReload=no\n",
            policy_conf.display(),
            unsafe_conf.display()
        );
        let parsed = parse_systemd_show_props(&show_quoted).unwrap();
        assert_eq!(
            parsed.drop_in_paths,
            vec![
                policy_conf.display().to_string(),
                unsafe_conf.display().to_string(),
            ],
            "P3-1: double-quoted DropInPaths with spaces must decode as intact paths"
        );
        assert!(
            verify_harmless_policy_only_systemd_dropins(&[parsed.drop_in_paths[0].clone()]).is_ok(),
            "P3-1: policy-only drop-in in spaced path must verify cleanly"
        );
        assert!(
            verify_harmless_policy_only_systemd_dropins(&parsed.drop_in_paths).is_err(),
            "P3-1: unsafe drop-in in spaced path must be rejected"
        );

        assert_eq!(
            super::linux::parse_systemd_quoted_path_list(
                "'/tmp/single space/10.conf' /tmp/hex\\x20space/20.conf"
            )
            .unwrap(),
            vec![
                "/tmp/single space/10.conf".to_string(),
                "/tmp/hex space/20.conf".to_string(),
            ]
        );
        assert!(
            super::linux::parse_systemd_quoted_path_list("\"/tmp/unclosed").is_err(),
            "P3-1: unclosed quote in DropInPaths must fail closed"
        );
    }

    // 8. Round 34 P3-4 + Round 35 P3-6: Linux `busctl` prerequisite diagnostics
    //    MUST give command-specific guidance (`cryohub` vs `daemon`)
    //    across ALL preflight failure modes (`fail_ping`, `fail_getall`, AND
    //    `missing_exec_start_ex`).
    {
        let daemon_lbl = crate::service::service_label("daemon", &service_dir);
        let daemon_up = config_home
            .join("systemd/user")
            .join(format!("{daemon_lbl}.service"));
        for (bmode, loaded_mode) in [
            ("fail_ping", "absent_with_runtime_dropin"),
            ("fail_getall", "normal"),
            ("missing_exec_start_ex", "normal"),
            // Round 36 P3-6: Fresh (initially absent) installations hit
            // `Properties.GetAll` after reload — must ALSO carry command-specific hints!
            ("fail_getall", "absent_then_loaded_after_reload"),
            ("missing_exec_start_ex", "absent_then_loaded_after_reload"),
        ] {
            std::fs::write(&busctl_mode_file, bmode).unwrap();
            std::fs::write(&mode_file, loaded_mode).unwrap();
            if loaded_mode == "normal" {
                std::fs::write(&unit_path, &orig_unit).unwrap();
                std::fs::write(&daemon_up, &orig_unit).unwrap();
                std::fs::write(&active_file, "active").unwrap();
                std::fs::write(&enabled_file, "enabled").unwrap();
                std::fs::write(&dropin_flag_file, "0").unwrap();
                std::fs::write(&need_reload_file, "no").unwrap();
            } else {
                let _ = std::fs::remove_file(&unit_path);
                let _ = std::fs::remove_file(&daemon_up);
            }

            if loaded_mode != "absent_with_runtime_dropin" {
                std::fs::write(&override_unit_file, daemon_up.display().to_string()).unwrap();
            }
            let err_daemon = install(
                "daemon",
                &service_dir,
                &exe,
                &["daemon"],
                &service_dir.join("daemon.log"),
                false,
            )
            .unwrap_err();
            let msg_daemon = format!("{err_daemon:#}");
            assert!(
                msg_daemon.contains("CRYO_NO_SERVICE=1") && !msg_daemon.contains("cryohub start"),
                "P3-4/P3-6 ({bmode}/{loaded_mode}): daemon busctl failure must recommend CRYO_NO_SERVICE=1, not cryohub: {msg_daemon}"
            );

            if loaded_mode == "absent_then_loaded_after_reload" {
                std::fs::write(&override_unit_file, unit_path.display().to_string()).unwrap();
            } else {
                let _ = std::fs::remove_file(&override_unit_file);
            }
            let err_hub = install(
                "hub",
                &service_dir,
                &exe,
                &["daemon", "--public"],
                &service_dir.join("hub.log"),
                true,
            )
            .unwrap_err();
            let msg_hub = format!("{err_hub:#}");
            assert!(
                msg_hub.contains("CRYO_NO_SERVICE=1 cryohub start --foreground")
                    && msg_hub.contains("cryohub token owner"),
                "P3-4/P3-6/Round 44 P3-2 ({bmode}/{loaded_mode}): hub busctl failure must recommend CRYO_NO_SERVICE=1 cryohub start --foreground and cryohub token owner: {msg_hub}"
            );
        }
        let _ = std::fs::remove_file(&override_unit_file);
        let _ = std::fs::remove_file(&daemon_up);
        std::fs::write(&busctl_mode_file, "ok").unwrap();
    }

    // 9. Round 34 P2-3: `stop_chamber` and `hub::lifecycle::delete_chamber` MUST
    //    propagate OS service uninstallation errors BEFORE clearing state or
    //    deleting a managed chamber, while still allowing `Ok(false)` when no
    //    service is installed!
    {
        let ws_tmp = tempfile::tempdir().unwrap();
        let chamber_dir = ws_tmp.path().join("managed-chamber");
        std::fs::create_dir_all(chamber_dir.join(".cryo")).unwrap();
        let canonical_chamber = chamber_dir.canonicalize().unwrap();
        std::fs::write(
            canonical_chamber.join("cryo.toml"),
            "agent = \"echo\"\nwatch_inbox = true\n",
        )
        .unwrap();
        let timer_state = crate::state::CryoState {
            session_number: 2,
            pid: Some(999_999),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("p2-3-inst".into()),
            run_id: None,
            session_active: false,
            previous_session_crashed: false,
        };
        crate::state::save_state(&crate::state::state_path(&canonical_chamber), &timer_state)
            .unwrap();

        let daemon_label = crate::service::service_label("daemon", &canonical_chamber);
        let daemon_unit_path = config_home
            .join("systemd/user")
            .join(format!("{daemon_label}.service"));
        std::fs::write(
            &daemon_unit_path,
            format!(
                "[Unit]\nDescription=Cryochamber daemon\n[Service]\nExecStart=\"{exe_str}\" daemon\n[Install]\nWantedBy=default.target\n"
            ),
        )
        .unwrap();

        std::fs::write(&override_unit_file, daemon_unit_path.display().to_string()).unwrap();
        std::fs::write(&mode_file, "fail_daemon_disable").unwrap();

        let stop_err = crate::lifecycle::stop_chamber(&canonical_chamber).unwrap_err();
        assert!(
            format!("{stop_err:#}").contains("Failed to uninstall chamber OS service"),
            "P2-3: stop_chamber must propagate service uninstall error: {stop_err:#}"
        );
        assert_eq!(
            crate::state::load_state(&crate::state::state_path(&canonical_chamber))
                .unwrap()
                .unwrap()
                .pid,
            Some(999_999),
            "P2-3: failed service uninstall must leave timer.json pid untouched"
        );
        assert!(
            daemon_unit_path.exists(),
            "P2-3: preserved unit file must still exist"
        );

        let del_err =
            crate::hub::lifecycle::delete_chamber(ws_tmp.path(), &canonical_chamber).unwrap_err();
        assert!(
            format!("{del_err:#}").contains("Failed to uninstall chamber OS service"),
            "P2-3: delete_chamber must propagate service uninstall error: {del_err:#}"
        );
        assert!(
            canonical_chamber.join("cryo.toml").exists() && canonical_chamber.is_dir(),
            "P2-3: failed service uninstall must abort delete_chamber BEFORE removing cryo.toml or directory"
        );

        // Round 35 P2-1 + Round 36 P3-7: Non-NotFound metadata errors when
        // inspecting the systemd unit path (e.g. `ELOOP` symlink loop) MUST NOT
        // be treated as "no service installed" (`Ok(false)`) — BOTH `stop_chamber`
        // and `delete_chamber` MUST fail and preserve `timer.json`, `cryo.toml`,
        // and the chamber directory!
        let timer_before_eloop =
            crate::state::load_state(&crate::state::state_path(&canonical_chamber))
                .unwrap()
                .unwrap();
        let loop_cfg = tempfile::tempdir().unwrap();
        let loop_systemd = loop_cfg.path().join("systemd");
        std::fs::create_dir_all(&loop_systemd).unwrap();
        let loop_a = loop_systemd.join("user");
        let loop_b = loop_systemd.join("user_loop");
        std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
        std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();
        let prev_xdg_p21 = std::env::var_os("XDG_CONFIG_HOME");
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", loop_cfg.path());
        }
        let meta_stop_err = crate::lifecycle::stop_chamber(&canonical_chamber).unwrap_err();
        let timer_after_stop =
            crate::state::load_state(&crate::state::state_path(&canonical_chamber))
                .unwrap()
                .unwrap();
        let meta_del_err =
            crate::hub::lifecycle::delete_chamber(ws_tmp.path(), &canonical_chamber).unwrap_err();
        let timer_after_del =
            crate::state::load_state(&crate::state::state_path(&canonical_chamber))
                .unwrap()
                .unwrap();
        unsafe {
            match prev_xdg_p21 {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }
        assert!(
            format!("{meta_stop_err:#}").contains("failed to inspect systemd unit path"),
            "P2-1: metadata failure must abort stop_chamber: {meta_stop_err:#}"
        );
        assert!(
            format!("{meta_del_err:#}").contains("failed to inspect systemd unit path"),
            "P2-1: metadata failure must abort delete_chamber: {meta_del_err:#}"
        );
        assert_eq!(
            (timer_after_stop.pid, timer_after_stop.session_number),
            (timer_before_eloop.pid, timer_before_eloop.session_number),
            "P3-7: ELOOP metadata failure in stop_chamber must preserve timer.json"
        );
        assert_eq!(
            (timer_after_del.pid, timer_after_del.session_number),
            (timer_before_eloop.pid, timer_before_eloop.session_number),
            "P3-7: ELOOP metadata failure in delete_chamber must preserve timer.json"
        );
        assert!(
            canonical_chamber.join("cryo.toml").exists() && canonical_chamber.is_dir(),
            "P2-1: metadata failure must preserve chamber directory and cryo.toml"
        );

        // Positive control: once no service unit is installed (`Ok(false)`),
        // `stop_chamber` and `delete_chamber` succeed cleanly!
        std::fs::remove_file(&daemon_unit_path).unwrap();
        let _ = std::fs::remove_file(&override_unit_file);
        std::fs::write(&mode_file, "absent_then_loaded_after_reload").unwrap();
        let outcome =
            crate::hub::lifecycle::delete_chamber(ws_tmp.path(), &canonical_chamber).unwrap();
        assert!(outcome.deleted_files && !canonical_chamber.exists());
    }
}

#[test]
fn round31_plist_config_dir_symlink_repoint_and_env_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let cli_xdg = tmp.path().join("cli-xdg");
    let evil_xdg = tmp.path().join("evil-xdg");
    let link_xdg = tmp.path().join("plist-xdg-link");
    std::fs::create_dir_all(cli_xdg.join("cryo")).unwrap();
    std::fs::create_dir_all(evil_xdg.join("cryo")).unwrap();
    std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();

    let _env = crate::test_support::EnvVarGuard::set_path("XDG_CONFIG_HOME", cli_xdg.as_path());
    let expected_cfg_dir = cli_xdg.join("cryo");

    let plist_with_link = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>com.cryo.hub.test</string>\n\
  <key>ProgramArguments</key><array><string>/usr/bin/cryohub</string><string>daemon</string></array>\n\
  <key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{}</string></dict>\n\
</dict></plist>\n",
        link_xdg.display()
    );
    assert!(
        verify_launchd_plist_config_dir_matches(plist_with_link.as_bytes(), &expected_cfg_dir),
        "P1-2: symlink initially pointing to CLI config dir must match"
    );

    // Repoint the plist's XDG_CONFIG_HOME symlink to evil_xdg (plist bytes and CLI config unchanged!)
    std::fs::remove_file(&link_xdg).unwrap();
    std::os::unix::fs::symlink(&evil_xdg, &link_xdg).unwrap();
    assert!(
        !verify_launchd_plist_config_dir_matches(plist_with_link.as_bytes(), &expected_cfg_dir),
        "P1-2: repointed XDG_CONFIG_HOME symlink MUST be rejected even with identical plist bytes"
    );

    // Restore symlink, then verify HOME override and duplicate XDG_CONFIG_HOME keys are rejected.
    std::fs::remove_file(&link_xdg).unwrap();
    std::os::unix::fs::symlink(&cli_xdg, &link_xdg).unwrap();
    let plist_with_home = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>com.cryo.hub.test</string>\n\
  <key>EnvironmentVariables</key><dict>\n\
    <key>XDG_CONFIG_HOME</key><string>{}</string>\n\
    <key>HOME</key><string>/tmp/other-home</string>\n\
  </dict>\n\
</dict></plist>\n",
        link_xdg.display()
    );
    assert!(
        !verify_launchd_plist_config_dir_matches(plist_with_home.as_bytes(), &expected_cfg_dir),
        "P1-2: HOME override inside EnvironmentVariables must be rejected"
    );
    let plist_dup_xdg = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
  <key>Label</key><string>com.cryo.hub.test</string>\n\
  <key>EnvironmentVariables</key><dict>\n\
    <key>XDG_CONFIG_HOME</key><string>{}</string>\n\
    <key>XDG_CONFIG_HOME</key><string>{}</string>\n\
  </dict>\n\
</dict></plist>\n",
        evil_xdg.display(),
        cli_xdg.display()
    );
    assert!(
        !verify_launchd_plist_config_dir_matches(plist_dup_xdg.as_bytes(), &expected_cfg_dir),
        "P1-2: duplicate XDG_CONFIG_HOME keys in EnvironmentVariables must be rejected"
    );
}

#[test]
fn round37_linux_finalization_rollback_and_empty_xdg_data_home() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_home = tmp.path().join("config");
    let state_home = tmp.path().join("state");
    let service_dir = tmp.path().join("service-dir");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(config_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let label = service_label("hub", &service_dir);
    let unit_dir = config_home.join("systemd/user");
    let legacy_dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let unit_path = unit_dir.join(format!("{label}.service"));
    let legacy_path = legacy_dir.join(format!("{label}.service"));

    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let cfg_canon = std::fs::canonicalize(&config_home).unwrap();
    let orig_unit = format!(
        "[Unit]\nDescription=Original\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );
    let legacy_unit = format!(
        "[Unit]\nDescription=Legacy\n\n[Service]\nExecStart=\"{exe_str}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={}\"\n\n[Install]\nWantedBy=default.target\n",
        cfg_canon.display()
    );

    let mode_file = tmp.path().join("mode.txt");
    let active_file = tmp.path().join("active.txt");
    let enabled_file = tmp.path().join("enabled.txt");
    let log_file = tmp.path().join("systemctl.log");
    let reload_fail_once = tmp.path().join("reload_fail_once.txt");

    let systemctl_script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
mode="$(cat "{mode}" 2>/dev/null || echo normal)"
act="$(cat "{act}" 2>/dev/null || echo inactive)"
en="$(cat "{en}" 2>/dev/null || echo disabled)"
case "$*" in
  *" show "*)
    if [ "$mode" = "show_fail_manager_unavailable" ]; then
      echo "Failed to connect to bus: No such file or directory" >&2
      exit 1
    elif [ "$mode" = "skip_one_show_then_fail_show_once" ]; then
      echo "fail_next_show_then_deact_on_busctl" > "{mode}"
    elif [ "$mode" = "fail_next_show_then_deact_on_busctl" ]; then
      echo "deactivating_on_busctl_forbid_stop" > "{mode}"
      echo "simulated transient systemctl show failure" >&2
      exit 1
    elif [ "$mode" = "foreign_deact_once_then_owned_inactive" ]; then
      echo "inactive" > "{act}"
      echo "foreign_deact_fired_forbid_stop" > "{mode}"
      echo "LoadState=loaded"
      echo "ActiveState=deactivating"
      echo "UnitFileState=$en"
      echo "FragmentPath=/tmp/transient-foreign.service"
      echo "DropInPaths="
      echo "MainPID=9191"
      echo "ControlGroup=/user.slice/hub.service"
      echo "TasksCurrent=1"
      echo "NeedDaemonReload=no"
      exit 0
    fi
    if [ -f "{unit}" ]; then
      fp="{unit}"
    elif [ -f "{legacy}" ]; then
      fp="{legacy}"
    fi
    if [ -z "$fp" ]; then
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "DropInPaths="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
      echo "NeedDaemonReload=no"
      exit 0
    fi
    pid="0"; cg=""; tasks="0"
    if [ "$act" = "active" ] || [ "$act" = "deactivating" ]; then
      pid="9191"; cg="/user.slice/hub.service"; tasks="1"
    fi
    echo "LoadState=loaded"
    echo "ActiveState=$act"
    echo "UnitFileState=$en"
    echo "FragmentPath=$fp"
    echo "DropInPaths="
    echo "MainPID=$pid"
    echo "ControlGroup=$cg"
    echo "TasksCurrent=$tasks"
    ndr="no"
    cur_show_mode="$(cat "{mode}" 2>/dev/null || echo normal)"
    if [ "$cur_show_mode" = "need_daemon_reload" ]; then
      ndr="yes"
    elif [ "$cur_show_mode" = "ndr_once_then_inactive_forbid_stop" ]; then
      ndr="yes"
      echo "inactive" > "{act}"
      echo "ndr_deact_fired_forbid_stop" > "{mode}"
    fi
    echo "NeedDaemonReload=$ndr"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ "$(cat "{rfo}" 2>/dev/null || echo 0)" = "1" ]; then
      echo "0" > "{rfo}"
      echo "simulated pre-enable daemon-reload failure" >&2
      exit 1
    fi
    if [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "deactivating_on_reload" ]; then
      echo "deactivating" > "{act}"
      echo "deactivating_reload_fired" > "{mode}"
    elif [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "inactive_on_reload_forbid_stop" ]; then
      echo "inactive" > "{act}"
      echo "forbid_stop" > "{mode}"
    elif [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "legacy_mig_wait_post_reload" ]; then
      echo "deactivating" > "{act}"
      echo "legacy_mig_deact_fired" > "{mode}"
    elif [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "rollback_deact_then_busctl_fail" ]; then
      echo "deactivating" > "{act}"
      echo "busctl_fail_getall_then_inactive" > "{mode}"
    elif [ "$(cat "{mode}" 2>/dev/null || echo normal)" = "rollback_active_then_post_busctl_deact_ndr" ]; then
      echo "busctl_arm_deact_ndr_then_inactive" > "{mode}"
    fi
    exit 0
    ;;
  *" enable "*)
    echo "enabled" > "{en}"
    cur_mode="$(cat "{mode}" 2>/dev/null || echo normal)"
    if [ "$cur_mode" = "deactivating_on_enable" ]; then
      echo "deactivating" > "{act}"
      echo "deactivating_enable_fired" > "{mode}"
    elif [ "$cur_mode" = "deactivating_and_fail_on_enable" ]; then
      echo "deactivating" > "{act}"
      echo "deactivating_fail_enable_fired" > "{mode}"
      echo "simulated enable failure during shutdown" >&2
      exit 1
    elif [ "$cur_mode" = "fail_enable_then_deactivating_on_rollback_reload" ]; then
      echo "deactivating_on_reload" > "{mode}"
      echo "simulated enable failure before rollback reload shutdown" >&2
      exit 1
    elif [ "$cur_mode" = "fail_enable_then_deactivating_on_rollback_busctl" ]; then
      echo "deactivating_on_busctl_getall" > "{mode}"
      echo "simulated enable failure before rollback busctl shutdown" >&2
      exit 1
    elif [ "$cur_mode" = "deactivating_on_enable_then_drift_disabled_on_rollback_busctl" ]; then
      echo "deactivating" > "{act}"
      echo "drift_disabled_on_busctl" > "{mode}"
    elif [ "$cur_mode" = "inactive_on_enable" ]; then
      echo "inactive" > "{act}"
      echo "inactive_enable_fired" > "{mode}"
    elif [ "$cur_mode" = "pre_activate_foreign_deact_then_inactive" ]; then
      echo "foreign_deact_once_then_owned_inactive" > "{mode}"
    fi
    exit 0
    ;;
  *" disable --runtime --now "*)
    cur_mode="$(cat "{mode}" 2>/dev/null || echo normal)"
    if [ "$cur_mode" = "first_install_deact_forbid_now" ]; then
      echo "FORBIDDEN blocking disable --runtime --now called during shutdown rollback (mode=$cur_mode)" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" disable --now "*)
    cur_mode="$(cat "{mode}" 2>/dev/null || echo normal)"
    if [ "$cur_mode" = "drift_disabled_fired" ] || [ "$cur_mode" = "legacy_mig_deact_fired" ] || [ "$cur_mode" = "quarantine_deact_busctl_bad_schema" ] || [ "$cur_mode" = "first_install_deact_forbid_now" ]; then
      echo "FORBIDDEN blocking disable --now called during shutdown containment (mode=$cur_mode)" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    if [ "$(cat "{en}" 2>/dev/null || echo disabled)" != "enabled-runtime" ]; then
      echo "disabled" > "{en}"
    fi
    exit 0
    ;;
  *" disable --runtime "*)
    echo "disabled" > "{en}"
    exit 0
    ;;
  *" disable "*)
    if [ "$(cat "{en}" 2>/dev/null || echo disabled)" != "enabled-runtime" ]; then
      echo "disabled" > "{en}"
    fi
    exit 0
    ;;
  *" try-restart "*|*" restart "*|*" start "*)
    echo "active" > "{act}"
    cur_mode="$(cat "{mode}" 2>/dev/null || echo normal)"
    if [ "$cur_mode" = "post_activate_deactivating_then_inactive" ]; then
      echo "post_activate_busctl_deactivating" > "{mode}"
    elif [ "$cur_mode" = "post_activate_deactivating_stay_forbid_now" ]; then
      echo "post_activate_busctl_stay_deactivating_forbid_now" > "{mode}"
    elif [ "$cur_mode" = "legacy_post_mig_deactivating" ]; then
      echo "legacy_mig_wait_post_reload" > "{mode}"
    fi
    exit 0
    ;;
  *" stop "*)
    cur_mode="$(cat "{mode}" 2>/dev/null || echo normal)"
    if [ "$cur_mode" = "forbid_stop" ] || [ "$cur_mode" = "inactive_on_reload_forbid_stop" ] || [ "$cur_mode" = "deactivating_on_busctl_forbid_stop" ] || [ "$cur_mode" = "inactive_on_busctl_forbid_stop" ] || [ "$cur_mode" = "inactive_on_next_busctl_forbid_stop" ] || [ "$cur_mode" = "drift_disabled_fired" ] || [ "$cur_mode" = "legacy_mig_deact_fired" ] || [ "$cur_mode" = "quarantine_deact_busctl_bad_schema" ] || [ "$cur_mode" = "ndr_deact_fired_forbid_stop" ] || [ "$cur_mode" = "foreign_deact_fired_forbid_stop" ] || [ "$cur_mode" = "first_install_deact_forbid_now" ]; then
      echo "FORBIDDEN blocking stop called during shutdown-preserving restore (mode=$cur_mode)" >&2
      exit 1
    fi
    echo "inactive" > "{act}"
    exit 0
    ;;
esac
exit 0
"#,
        log = log_file.display(),
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        unit = unit_path.display(),
        legacy = legacy_path.display(),
        rfo = reload_fail_once.display(),
    );
    let systemctl_path = bin_dir.join("systemctl");
    std::fs::write(&systemctl_path, systemctl_script).unwrap();
    std::fs::set_permissions(&systemctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let get_all = mock_busctl_get_all_tail_for_units(&unit_path, Some(&legacy_path));
    let busctl_script = format!(
        r#"#!/bin/sh
mode="$(cat "{mode}" 2>/dev/null || echo normal)"
case "$*" in
  *"get-property"*"Manager UnitPath"*)
    exit 1
    ;;
  *"DBus.Peer Ping"*)
    if [ "$mode" = "busctl_fail_ping" ]; then
      echo "simulated busctl Ping failure" >&2
      exit 1
    fi
    exit 0
    ;;
esac
if [ "$mode" = "busctl_bad_schema" ] || [ "$mode" = "quarantine_deact_busctl_bad_schema" ]; then
  echo '{{}}'
  exit 0
elif [ "$mode" = "busctl_fail_getall_then_inactive" ]; then
  echo "inactive" > "{act}"
  echo "busctl_fail_getall_fired" > "{mode}"
  echo "simulated transient busctl GetAll failure" >&2
  exit 1
fi
if [ "$mode" = "busctl_arm_deact_ndr_then_inactive" ]; then
  echo "deactivating" > "{act}"
  echo "ndr_once_then_inactive_forbid_stop" > "{mode}"
elif [ "$mode" = "deactivating_on_busctl_getall" ]; then
  echo "deactivating" > "{act}"
  echo "deactivating_busctl_fired" > "{mode}"
elif [ "$mode" = "deactivating_on_second_busctl_getall" ]; then
  echo "deactivating_on_busctl_getall" > "{mode}"
elif [ "$mode" = "post_activate_busctl_deactivating" ]; then
  echo "deactivating" > "{act}"
  echo "inactive_on_reload_forbid_stop" > "{mode}"
elif [ "$mode" = "post_activate_busctl_stay_deactivating_forbid_now" ]; then
  echo "deactivating" > "{act}"
  echo "first_install_deact_forbid_now" > "{mode}"
elif [ "$mode" = "drift_disabled_on_busctl" ]; then
  echo "disabled" > "{en}"
  echo "drift_disabled_fired" > "{mode}"
elif [ "$mode" = "transient_pre_stop_show_fail_then_busctl_deact" ]; then
  echo "skip_one_show_then_fail_show_once" > "{mode}"
elif [ "$mode" = "deactivating_on_busctl_forbid_stop" ]; then
  echo "deactivating" > "{act}"
  echo "forbid_stop" > "{mode}"
elif [ "$mode" = "inactive_on_busctl_forbid_stop" ]; then
  echo "inactive_on_next_busctl_forbid_stop" > "{mode}"
elif [ "$mode" = "inactive_on_next_busctl_forbid_stop" ]; then
  echo "inactive" > "{act}"
  echo "forbid_stop" > "{mode}"
fi
__exec_ex='{{"type":"a(sasasttttuii)","data":[["{exe}",["{exe}","daemon","--public"],[],0,0,0,0,0,0,0]]}}'
{get_all}exit 0
"#,
        mode = mode_file.display(),
        act = active_file.display(),
        en = enabled_file.display(),
        exe = exe_str,
        get_all = get_all,
    );
    let busctl_path = bin_dir.join("busctl");
    std::fs::write(&busctl_path, busctl_script).unwrap();
    std::fs::set_permissions(&busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = crate::test_support::EnvVarGuard::prepend_path_and_set(
        &bin_dir,
        &[
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ],
    );

    // 1. Round 37 P3-2: Explicitly empty `XDG_DATA_HOME=""` (with BOTH
    //    `XDG_CONFIG_HOME` and `XDG_RUNTIME_DIR` unset so no other root can
    //    produce `/systemd/user`) MUST include `/systemd/user` immediately
    //    after `/run/systemd/user`!
    {
        let prev_cfg = std::env::var_os("XDG_CONFIG_HOME");
        let prev_rt = std::env::var_os("XDG_RUNTIME_DIR");
        let prev_cfg_dirs = std::env::var_os("XDG_CONFIG_DIRS");
        let prev_data_home = std::env::var_os("XDG_DATA_HOME");
        let prev_data_dirs = std::env::var_os("XDG_DATA_DIRS");
        let prev_unit_path = std::env::var_os("SYSTEMD_UNIT_PATH");
        // Safety: `_env` already holds the global env-var test mutex.
        unsafe {
            std::env::remove_var("XDG_CONFIG_HOME");
            std::env::remove_var("XDG_RUNTIME_DIR");
            std::env::remove_var("XDG_CONFIG_DIRS");
            std::env::remove_var("XDG_DATA_DIRS");
            std::env::remove_var("SYSTEMD_UNIT_PATH");
            std::env::set_var("XDG_DATA_HOME", "");
        }
        let paths = systemd_unit_paths_from_env();
        unsafe {
            match prev_cfg {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
            match prev_rt {
                Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
                None => std::env::remove_var("XDG_RUNTIME_DIR"),
            }
            match prev_cfg_dirs {
                Some(v) => std::env::set_var("XDG_CONFIG_DIRS", v),
                None => std::env::remove_var("XDG_CONFIG_DIRS"),
            }
            match prev_data_home {
                Some(v) => std::env::set_var("XDG_DATA_HOME", v),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
            match prev_data_dirs {
                Some(v) => std::env::set_var("XDG_DATA_DIRS", v),
                None => std::env::remove_var("XDG_DATA_DIRS"),
            }
            match prev_unit_path {
                Some(v) => std::env::set_var("SYSTEMD_UNIT_PATH", v),
                None => std::env::remove_var("SYSTEMD_UNIT_PATH"),
            }
        }
        let run_idx = paths
            .iter()
            .position(|p| p == std::path::Path::new("/run/systemd/user"))
            .expect("P3-2: /run/systemd/user must be present");
        assert_eq!(
            paths.get(run_idx + 1).map(|p| p.as_path()),
            Some(std::path::Path::new("/systemd/user")),
            "P3-2: empty XDG_DATA_HOME=\"\" must place /systemd/user immediately after /run/systemd/user: {paths:?}"
        );
    }

    // 2. Round 37 P2-3: Linux standalone installation hitting a verified
    //    post-publication finalization failure on the initial unit write MUST
    //    roll back via checked pre-enable removal/restoration instead of
    //    leaving the failed publication installed!
    {
        // (2a) Fresh install hitting staging-file unlink failure -> unit AND
        //      staging file removed cleanly (`is_installed() == false`)!
        let _ = std::fs::remove_file(&unit_path);
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        crate::persistence::set_test_fail_tmp_file_remove(true);
        let err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        crate::persistence::set_test_fail_tmp_file_remove(false);
        assert!(
            format!("{err:#}").contains("failed to remove staging file"),
            "P2-3a: expected initial unit staging unlink error: {err:#}"
        );
        assert!(
            !unit_path.exists() && !is_installed("hub", &service_dir),
            "P2-3a: fresh standalone install must remove failed unit so is_installed() is false"
        );
        for entry in std::fs::read_dir(&unit_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".cryo-tmp."),
                "P2-3a: leftover staging file must be cleaned up: {name}"
            );
        }

        // (2b) Upgrade of existing enabled+active service hitting parent-dir
        //      sync EIO on initial unit write -> previous unit restored on disk
        //      and `daemon-reload` run!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&log_file, "").unwrap();
        crate::persistence::set_test_fail_parent_dir_sync(true);
        let err_up = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        crate::persistence::set_test_fail_parent_dir_sync(false);
        assert!(
            format!("{err_up:#}").contains("failed to sync parent directory"),
            "P2-3b: expected initial unit parent sync EIO: {err_up:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "P2-3b: standalone upgrade must restore previous unit bytes on initial write finalization failure"
        );
        let calls_2b = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_2b.contains("daemon-reload"),
            "P2-3b: rollback must run daemon-reload after restoring previous unit:\n{calls_2b}"
        );
    }

    // 3. Round 37 P2-4: Pre-enable verification failure followed by injected
    //    restoration-sync failure during `restore_unit()` MUST update the
    //    returned ownership receipt to the restored inode/bytes AND still run
    //    `daemon-reload`, so outer setup rollback accepts the restored file!
    {
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "1").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let snap = snapshot("hub", &service_dir).unwrap().unwrap();
        let unit_for_hook = unit_path.clone();
        // Hook 1 fires on initial install write and installs Hook 2, which arms
        // parent-dir sync EIO on the rollback restoration write!
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_hook {
                let u2 = unit_for_hook.clone();
                crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p2| {
                    if p2 == u2 {
                        crate::persistence::set_test_fail_parent_dir_sync(true);
                    }
                })));
            }
        })));
        let err = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap),
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        assert!(
            !is_clean_install_error(&err),
            "P2-4: failed rollback restoration sync must not be classified clean: {err:#}"
        );
        assert!(
            format!("{err:#}").contains("restore previous unit failed")
                && format!("{err:#}").contains("failed to sync parent directory"),
            "P2-4: expected rollback restoration sync EIO in error: {err:#}"
        );
        let calls_p24 = std::fs::read_to_string(&log_file).unwrap();
        let reload_count = calls_p24
            .lines()
            .filter(|l| l.contains("daemon-reload"))
            .count();
        assert_eq!(
            reload_count, 2,
            "P2-4: rollback MUST still issue daemon-reload after verified restoration publish (1 failed pre-enable + 1 rollback):\n{calls_p24}"
        );
        let (disk_bytes, _, disk_id) =
            super::fs::read_regular_file_bounded_no_follow_with_id(&unit_path, "systemd unit")
                .unwrap()
                .unwrap();
        assert_eq!(disk_bytes, orig_unit.as_bytes());
        let receipt = partial_install_receipt(&err)
            .expect("P2-4: must attach ServiceInstallPartialError with updated receipt");
        assert_eq!(
            receipt.file_id,
            Some(disk_id),
            "P2-4: receipt.file_id must match the restored unit's actual inode on disk"
        );
        assert_eq!(
            receipt.file_bytes.as_deref(),
            Some(orig_unit.as_bytes()),
            "P2-4: receipt.file_bytes must match the restored unit bytes on disk"
        );

        // Outer setup rollback MUST accept this accurate receipt cleanly!
        let outcome = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap),
            Some(receipt),
            false,
            None,
        )
        .unwrap();
        assert_eq!(outcome, ServiceRestoreOutcome::RestoredActive);

        // (3b) Round 38 P2-2: Standalone `install()` upgrade of a healthy
        //      active, enabled service hitting pre-enable `daemon-reload`
        //      failure followed by restoration-sync EIO MUST keep the verified
        //      previous service active & enabled (NOT disable/stop via
        //      containment) and avoid unnecessary recovery backups while still
        //      reporting the durability error!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "1").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let unit_for_sa = unit_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_sa {
                let u2 = unit_for_sa.clone();
                crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p2| {
                    if p2 == u2 {
                        crate::persistence::set_test_fail_parent_dir_sync(true);
                    }
                })));
            }
        })));
        let err_sa_p22 = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        let msg_sa_p22 = format!("{err_sa_p22:#}");
        assert!(
            msg_sa_p22.contains("restore previous unit failed")
                && msg_sa_p22.contains("failed to sync parent directory"),
            "Round 38 P2-2: standalone rollback must still report restoration sync EIO: {msg_sa_p22}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "Round 38 P2-2: original unit bytes must remain restored on disk"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "active",
            "Round 38 P2-2: healthy verified previous service MUST stay active"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "enabled",
            "Round 38 P2-2: healthy verified previous service MUST stay enabled"
        );
        let calls_sa_p22 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_sa_p22.contains("disable") && !calls_sa_p22.contains(" stop "),
            "Round 38 P2-2: standalone rollback must NOT disable or stop healthy previous service:\n{calls_sa_p22}"
        );
        let stray_backups: Vec<_> = std::fs::read_dir(&unit_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".cryo-backup."))
            .collect();
        assert!(
            stray_backups.is_empty(),
            "Round 38 P2-2: must not write unnecessary recovery backup when restored unit is intact: {stray_backups:?}"
        );
    }

    // 4. Round 37 P2-2: Linux legacy migration post-removal finalization error
    //    (parent-dir sync EIO after deleting the legacy unit) MUST record
    //    `removed_legacy_path` for BOTH standalone and transactional installs!
    {
        // (4a) Standalone install: writes legacy recovery backup AND contains
        //      rejected primary unit without expecting the deleted legacy file!
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let legacy_for_hook = legacy_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == legacy_for_hook {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_sa = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        let msg_sa = format!("{err_sa:#}");
        assert!(
            msg_sa.contains("original legacy unit backup saved to")
                && msg_sa.contains("failed to sync parent directory"),
            "P2-2a (standalone): must preserve legacy recovery backup and propagate sync EIO: {msg_sa}"
        );
        assert!(
            !msg_sa.contains("containment issues"),
            "P2-2a (standalone): containment must succeed knowing legacy unit was deleted: {msg_sa}"
        );
        assert!(!legacy_path.exists(), "P2-2a: legacy unit was deleted");
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "P2-2a: standalone containment must stop rejected primary unit"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "P2-2a: standalone containment must disable rejected primary unit"
        );
        let legacy_backups: Vec<_> = std::fs::read_dir(&legacy_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains(".cryo-backup."))
            })
            .collect();
        assert_eq!(
            legacy_backups.len(),
            1,
            "P2-2a: expected 1 legacy quarantine backup in {legacy_dir:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&legacy_backups[0]).unwrap(),
            legacy_unit,
            "P2-2a: legacy quarantine backup must preserve original legacy unit bytes"
        );
        let _ = std::fs::remove_file(&legacy_backups[0]);

        // (4b) Transactional install: attaches `removed_legacy_path = Some(legacy_path)`
        //      in `ServiceInstallPartialError` so outer `restore_snapshot_with_receipt`
        //      restores the original legacy unit cleanly!
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let snap_leg = snapshot("hub", &service_dir).unwrap().unwrap();
        let legacy_for_tx = legacy_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == legacy_for_tx {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_tx = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_leg),
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        let receipt_tx = partial_install_receipt(&err_tx)
            .expect("P2-2b (transactional): must attach ServiceInstallPartialError");
        assert_eq!(
            receipt_tx.removed_legacy_path.as_deref(),
            Some(legacy_path.as_path()),
            "P2-2b (transactional): receipt must record removed_legacy_path on post-removal finalization error"
        );
        let restored = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_leg),
            Some(receipt_tx),
            false,
            None,
        )
        .unwrap();
        assert_eq!(restored, ServiceRestoreOutcome::RestoredActive);
        assert!(
            !unit_path.exists(),
            "P2-2b: outer rollback must remove newly created primary unit"
        );
        assert_eq!(
            std::fs::read_to_string(&legacy_path).unwrap(),
            legacy_unit,
            "P2-2b: outer rollback must restore original legacy unit cleanly"
        );
    }

    // 5. Round 38 P2-1: Outer `restore_snapshot_with_receipt()` hitting a
    //    confirmed post-mutation finalization failure (either restoration-write
    //    sync EIO OR newly-added primary-unit post-removal sync EIO) when
    //    `force_public == false` MUST still run `daemon-reload`, enablement
    //    restoration, and guarded `stop`, then return the finalization error!
    {
        // (5a) Originally inactive, disabled primary unit activated by setup;
        //      restoration write hits parent-dir sync EIO -> service MUST be
        //      stopped & disabled before returning the sync error!
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let snap_inact = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(!snap_inact.was_active && snap_inact.unit_file_state == "disabled");

        let receipt_act = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_inact),
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "active"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "enabled"
        );

        let unit_for_5a = unit_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_5a {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_5a = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_inact),
            Some(&receipt_act),
            false,
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        assert!(
            crate::persistence::partial_publish_mismatch(&err_5a).is_some()
                && format!("{err_5a:#}").contains("failed to sync parent directory"),
            "Round 38 P2-1a: must return preserved post-write finalization error: {err_5a:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "Round 38 P2-1a: original unit bytes must be back on disk"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 38 P2-1a: newly activated service MUST be stopped during rollback"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "Round 38 P2-1a: newly enabled service MUST be disabled during rollback"
        );

        // (5b) Originally inactive, disabled legacy-only unit migrated &
        //      activated by setup; removal of newly added primary unit hits
        //      post-removal parent-dir sync EIO -> legacy unit MUST be restored
        //      AND service stopped & disabled before returning the error!
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&log_file, "").unwrap();

        let snap_leg_inact = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_mig = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_leg_inact),
            None,
        )
        .unwrap();
        assert!(unit_path.exists() && !legacy_path.exists());
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "active"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "enabled"
        );

        let unit_for_5b = unit_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_5b {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_5b = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_leg_inact),
            Some(&receipt_mig),
            false,
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);

        assert!(
            crate::persistence::is_post_removal_finalization_error(&err_5b)
                && format!("{err_5b:#}").contains("failed to sync parent directory"),
            "Round 38 P2-1b: must return preserved post-removal finalization error: {err_5b:#}"
        );
        assert!(
            !unit_path.exists(),
            "Round 38 P2-1b: newly added primary unit must have been removed"
        );
        assert_eq!(
            std::fs::read_to_string(&legacy_path).unwrap(),
            legacy_unit,
            "Round 38 P2-1b: original legacy unit must be restored on disk"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 38 P2-1b: newly activated service MUST be stopped during rollback"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "Round 38 P2-1b: newly enabled service MUST be disabled during rollback"
        );

        // (5c) Round 39 P3-1: Compound failure (restoration-write sync EIO
        //      followed by `daemon-reload` failure) MUST preserve BOTH the
        //      primary `PartialPublishMismatchError` cause chain AND the
        //      subsequent `daemon-reload` error!
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        let snap_5c = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_5c = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5c),
            None,
        )
        .unwrap();
        std::fs::write(&reload_fail_once, "1").unwrap();
        let unit_for_5c = unit_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_5c {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
        })));
        let err_5c = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5c),
            Some(&receipt_5c),
            false,
            None,
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        let msg_5c = format!("{err_5c:#}");
        assert!(
            crate::persistence::partial_publish_mismatch(&err_5c).is_some()
                && msg_5c.contains("failed to sync parent directory")
                && msg_5c.contains("subsequent restoration failure")
                && msg_5c.contains("daemon-reload"),
            "Round 39 P3-1 (Linux): compound failure must preserve BOTH sync EIO and daemon-reload error: {msg_5c}"
        );

        // (5d) Round 40 P3-1: Linux dual-unit `uninstall()` must accumulate
        //      post-removal finalization errors and preserve the first typed
        //      cause alongside both subsequent legacy removal failures and
        //      additional post-removal finalization errors!
        // (5d-1) Primary removal hits parent-dir sync EIO AND legacy unit is
        //        concurrently tampered before removal -> preserves BOTH the
        //        first typed PostRemovalFinalizationError AND legacy refusal!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        let unit_for_5d1 = unit_path.clone();
        let legacy_for_5d1 = legacy_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_5d1 {
                crate::persistence::set_test_fail_parent_dir_sync(true);
                let _ = std::fs::write(&legacy_for_5d1, "[Unit]\nDescription=tampered\n");
            }
        })));
        let err_5d1 = uninstall("hub", &service_dir).unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        let msg_5d1 = format!("{err_5d1:#}");
        assert!(
            crate::persistence::is_post_removal_finalization_error(&err_5d1)
                && msg_5d1.contains("failed to sync parent directory")
                && msg_5d1.contains("subsequent uninstall failure")
                && msg_5d1.contains("modified in place"),
            "Round 40 P3-1 (5d-1): dual-unit uninstall must preserve primary sync EIO AND legacy removal failure: {msg_5d1}"
        );
        assert!(
            !unit_path.exists() && legacy_path.exists(),
            "Round 40 P3-1 (5d-1): primary unit removed, tampered legacy unit preserved"
        );

        // (5d-2) Both primary AND legacy unit removals hit parent-dir sync EIO
        //        -> preserves first typed cause AND second finalization error!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        let unit_for_5d2 = unit_path.clone();
        let legacy_for_5d2 = legacy_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == unit_for_5d2 {
                crate::persistence::set_test_fail_parent_dir_sync(true);
                let l2 = legacy_for_5d2.clone();
                crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p2| {
                    if p2 == l2 {
                        crate::persistence::set_test_fail_parent_dir_sync(true);
                    }
                })));
            }
        })));
        let err_5d2 = uninstall("hub", &service_dir).unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        let msg_5d2 = format!("{err_5d2:#}");
        assert!(
            crate::persistence::is_post_removal_finalization_error(&err_5d2)
                && msg_5d2.contains("failed to sync parent directory")
                && msg_5d2.contains("additional post-mutation finalization errors"),
            "Round 40 P3-1 (5d-2): dual-unit uninstall must preserve BOTH post-removal sync EIO errors: {msg_5d2}"
        );
        assert!(
            !unit_path.exists() && !legacy_path.exists(),
            "Round 40 P3-1 (5d-2): both primary and legacy units must be removed"
        );

        // (5e) Round 41 P2-4: `uninstall()` must handle a runtime-enabled unit
        //      (`enabled-runtime`): persistent `disable --now` stops it while
        //      leaving `enabled-runtime`, so uninstall revalidates ownership,
        //      issues `disable --runtime --now`, and removes the unit cleanly!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled-runtime").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        assert!(
            uninstall("hub", &service_dir).unwrap(),
            "Round 41 P2-4: uninstall must remove a runtime-enabled unit"
        );
        assert!(
            !unit_path.exists(),
            "Round 41 P2-4: runtime-enabled unit file must be removed"
        );
        let calls_5e = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_5e.contains("disable --runtime --now"),
            "Round 41 P2-4: uninstall must invoke `disable --runtime --now`:\n{calls_5e}"
        );

        // (5f) Round 41 P2-5: `ActiveState=deactivating` MUST classify as
        //      `ServiceLiveness::Uncertain` (never `Active`) and BOTH `snapshot()`
        //      and `install()` MUST reject mutating a unit while shutdown is in
        //      progress so a failed install can never resurrect an operator-
        //      initiated shutdown!
        let deactivating_state = parse_systemd_show_props(
            "LoadState=loaded\nActiveState=deactivating\nUnitFileState=enabled\n\
             FragmentPath=/tmp/test.service\nDropInPaths=\nMainPID=9191\n\
             ControlGroup=/user.slice/hub.service\nTasksCurrent=1\nNeedDaemonReload=no\n",
        )
        .unwrap();
        assert_eq!(
            deactivating_state.liveness(),
            ServiceLiveness::Uncertain,
            "Round 41 P2-5: deactivating unit must never classify as Active"
        );
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "deactivating").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let snap_deact_err = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{snap_deact_err:#}").contains("deactivating"),
            "Round 41 P2-5: snapshot() must refuse a deactivating unit: {snap_deact_err:#}"
        );
        let inst_deact_err = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            format!("{inst_deact_err:#}").contains("deactivating"),
            "Round 41 P2-5: install() must refuse a deactivating unit: {inst_deact_err:#}"
        );
        // Simulate shutdown completing to inactive; unit file & calls remained clean.
        std::fs::write(&active_file, "inactive").unwrap();
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "Round 41 P2-5: deactivating preflight refusal must leave unit file untouched"
        );
        let calls_5f = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5f.contains(" start ")
                && !calls_5f.contains(" restart ")
                && !calls_5f.contains(" enable "),
            "Round 41 P2-5: deactivating refusal must not start/restart/enable the service:\n{calls_5f}"
        );
        // Also exercise shared `parse_launchctl_print_info` on Linux tests (Round 41 P2-2).
        let print_stopped = super::parse_launchctl_print_info(
            "gui/501/com.cryo.hub.x = {\n\tpath = /tmp/x.plist\n\tstate = not running\n}\n",
        );
        assert!(print_stopped.reports_not_running());

        // (5g) Round 42 P2-2: Mid-install transition from `active` to
        //      `deactivating` at EITHER the post-reload checkpoint OR the final
        //      pre-activation checkpoint MUST abort and preserve the shutdown
        //      (never calling start/restart/try-restart, even during rollback!),
        //      while a completed transition to `inactive` still activates cleanly.
        // (5g-1) Transition to `deactivating` during post-reload checkpoint:
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "deactivating_on_reload").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5g1 = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "deactivating_reload_fired"
        );
        assert!(
            format!("{err_5g1:#}").contains("deactivating"),
            "Round 42 P2-2 (5g-1): expected deactivating refusal after reload: {err_5g1:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "Round 42 P2-2 (5g-1): original unit must be restored on disk"
        );
        let calls_5g1 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5g1.contains(" enable ")
                && !calls_5g1.contains(" start ")
                && !calls_5g1.contains(" restart ")
                && !calls_5g1.contains(" try-restart "),
            "Round 42 P2-2 (5g-1): must not enable/start/restart a deactivating unit:\n{calls_5g1}"
        );

        // (5g-2) Transition to `deactivating` during `enable` (final pre-activation
        //        checkpoint) — BOTH standalone `install()` AND transactional
        //        `install_transactional()` (must return `ServiceInstallCleanError`
        //        so outer setup rollback does NOT resurrect the shutdown!):
        for transactional in [false, true] {
            std::fs::write(&unit_path, &orig_unit).unwrap();
            std::fs::write(&active_file, "active").unwrap();
            std::fs::write(&enabled_file, "enabled").unwrap();
            std::fs::write(&reload_fail_once, "0").unwrap();
            std::fs::write(&mode_file, "normal").unwrap();
            let snap_5g2 = if transactional {
                Some(snapshot("hub", &service_dir).unwrap().unwrap())
            } else {
                None
            };
            std::fs::write(&mode_file, "deactivating_on_enable").unwrap();
            std::fs::write(&log_file, "").unwrap();
            let err_5g2 = if transactional {
                install_transactional(
                    "hub",
                    &service_dir,
                    &exe,
                    &["daemon", "--public"],
                    &service_dir.join("hub.log"),
                    true,
                    snap_5g2.as_ref(),
                    None,
                )
                .unwrap_err()
            } else {
                install(
                    "hub",
                    &service_dir,
                    &exe,
                    &["daemon", "--public"],
                    &service_dir.join("hub.log"),
                    true,
                )
                .unwrap_err()
            };
            assert_eq!(
                std::fs::read_to_string(&mode_file).unwrap().trim(),
                "deactivating_enable_fired"
            );
            assert!(
                format!("{err_5g2:#}").contains("deactivating"),
                "Round 42 P2-2 (5g-2, tx={transactional}): expected deactivating refusal before activation: {err_5g2:#}"
            );
            assert!(
                super::is_clean_install_error(&err_5g2),
                "Round 42 P2-2 (5g-2, tx={transactional}): clean pre-activation shutdown abort must return ServiceInstallCleanError so outer setup rollback does not restart: {err_5g2:#}"
            );
            assert_eq!(
                std::fs::read_to_string(&unit_path).unwrap(),
                orig_unit,
                "Round 42 P2-2 (5g-2, tx={transactional}): original unit must be restored on disk"
            );
            let calls_5g2 = std::fs::read_to_string(&log_file).unwrap();
            assert!(
                !calls_5g2.contains(" start ")
                    && !calls_5g2.contains(" restart ")
                    && !calls_5g2.contains(" try-restart "),
                "Round 42 P2-2 (5g-2, tx={transactional}): must not start/restart a deactivating unit:\n{calls_5g2}"
            );
        }

        // (5g-3) Contrast: completed transition to `inactive` during `enable`
        //        is NOT `deactivating` and proceeds cleanly with `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "inactive_on_enable").unwrap();
        std::fs::write(&log_file, "").unwrap();
        install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "inactive_enable_fired"
        );
        let calls_5g3 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_5g3.contains(" restart "),
            "Round 42 P2-2 (5g-3): completed transition to inactive must still activate with restart:\n{calls_5g3}"
        );
        std::fs::write(&mode_file, "normal").unwrap();

        // (5h) Round 43 P2-3 & P2-4:
        // (5h-1) Active-but-disabled unit entering `deactivating` during `enable`
        //        while shutdown remains in progress MUST undo enablement via
        //        `disable` WITHOUT `--now`, restore the original unit cleanly,
        //        and return `ServiceShutdownInProgressError` + `ServiceInstallCleanError`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "deactivating_on_enable").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5h1 = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert!(
            super::is_shutdown_in_progress_error(&err_5h1)
                && super::is_clean_install_error(&err_5h1),
            "Round 43 P2-3: disabled active unit shutting down must return clean shutdown-in-progress error: {err_5h1:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "Round 43 P2-3: original unit must be restored on disk"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "Round 43 P2-3: original disabled enablement must be restored"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "deactivating",
            "Round 43 P2-3: in-progress shutdown must not be interrupted by --now or stop"
        );
        let calls_5h1 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_5h1.contains(" disable ")
                && !calls_5h1.contains("disable --now")
                && !calls_5h1.contains(" stop ")
                && !calls_5h1.contains(" start ")
                && !calls_5h1.contains(" restart "),
            "Round 43 P2-3: must run `disable` without `--now` and never stop/start/restart:\n{calls_5h1}"
        );

        // (5h-2) Failed `systemctl enable` while an originally active unit enters
        //        `deactivating` MUST recognize `deactivating` during rollback
        //        inspection and preserve shutdown without calling `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "deactivating_and_fail_on_enable").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5h2 = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "deactivating_fail_enable_fired"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5h2)
                && super::is_clean_install_error(&err_5h2),
            "Round 43 P2-4: failed enable while deactivating must return clean shutdown-in-progress error: {err_5h2:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            orig_unit,
            "Round 43 P2-4: original unit must be restored on disk"
        );
        let calls_5h2 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5h2.contains(" start ")
                && !calls_5h2.contains(" restart ")
                && !calls_5h2.contains(" try-restart "),
            "Round 43 P2-4: failed enable rollback must NEVER restart a deactivating unit:\n{calls_5h2}"
        );
        std::fs::write(&mode_file, "normal").unwrap();

        // (5i) Round 43 P2-5: `snapshot()` must preflight pending on-disk unsafe
        //      drop-ins (both with an existing unit -> Unverifiable, and with no
        //      existing unit -> Err) AND `NeedDaemonReload=yes` -> Err BEFORE
        //      setup mutates any configuration or creates owner tokens!
        let dropin_dir = unit_dir.join(format!("{label}.service.d"));
        let dropin_path = dropin_dir.join("override.conf");
        std::fs::create_dir_all(&dropin_dir).unwrap();
        std::fs::write(&dropin_path, "[Service]\nEnvironment=CRYO_PENDING=1\n").unwrap();
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        let snap_pending_dropin = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(
            snap_pending_dropin.has_unverified_drop_ins
                && matches!(
                    snap_pending_dropin.restoration_viability(),
                    super::ServiceRestorationViability::Unverifiable(_)
                ),
            "Round 43 P2-5: pending on-disk unsafe drop-in must mark snapshot Unverifiable"
        );
        // Fresh install (no existing unit file) with pending on-disk unsafe drop-in:
        let _ = std::fs::remove_file(&unit_path);
        let err_fresh_dropin = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_fresh_dropin:#}").contains("non-policy directive"),
            "Round 43 P2-5: fresh snapshot must reject pending on-disk unsafe drop-in: {err_fresh_dropin:#}"
        );
        let _ = std::fs::remove_file(&dropin_path);
        let _ = std::fs::remove_dir(&dropin_dir);

        // `NeedDaemonReload=yes` rejected in `snapshot()` directly:
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&mode_file, "need_daemon_reload").unwrap();
        let err_ndr = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_ndr:#}").contains("NeedDaemonReload=yes"),
            "Round 43 P2-5: snapshot() must reject NeedDaemonReload=yes: {err_ndr:#}"
        );
        std::fs::write(&mode_file, "normal").unwrap();

        // (5h-3) Round 44 P2-2: Failed `enable` leaves unit `active` during
        //        initial rollback inspection, then transitions to `deactivating`
        //        at rollback's `daemon-reload` (`post_reload_st`) -> standalone
        //        rollback MUST preserve shutdown and NEVER call `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(
            &mode_file,
            "fail_enable_then_deactivating_on_rollback_reload",
        )
        .unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5h3 = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "deactivating_reload_fired"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5h3)
                && super::is_clean_install_error(&err_5h3),
            "Round 44 P2-2 (5h-3): late deactivating at post_reload_st must return clean shutdown-in-progress error: {err_5h3:#}"
        );
        assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), orig_unit);
        let calls_5h3 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5h3.contains(" restart ")
                && !calls_5h3.contains(" start ")
                && !calls_5h3.contains(" try-restart "),
            "Round 44 P2-2 (5h-3): rollback must NEVER restart after observing deactivating at post_reload_st:\n{calls_5h3}"
        );

        // (5h-4) Round 44 P2-2: Failed `enable` leaves unit `active` through
        //        `post_reload_st`, then transitions to `deactivating` during
        //        `verify_effective_systemd_command`'s `busctl` call
        //        (`verified_pre_restart`) -> standalone rollback MUST preserve
        //        shutdown and NEVER call `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(
            &mode_file,
            "fail_enable_then_deactivating_on_rollback_busctl",
        )
        .unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5h4 = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "deactivating_busctl_fired"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5h4)
                && super::is_clean_install_error(&err_5h4),
            "Round 44 P2-2 (5h-4): late deactivating at post-busctl verified_pre_restart must return clean shutdown-in-progress error: {err_5h4:#}"
        );
        assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), orig_unit);
        let calls_5h4 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5h4.contains(" restart ")
                && !calls_5h4.contains(" start ")
                && !calls_5h4.contains(" try-restart "),
            "Round 44 P2-2 (5h-4): rollback must NEVER restart after observing deactivating at verified_pre_restart:\n{calls_5h4}"
        );
        std::fs::write(&mode_file, "normal").unwrap();

        // (5j) Round 44 P2-1 & P3-1: Outer transactional restoration
        //      (`restore_snapshot_with_receipt`) MUST preserve operator-initiated
        //      shutdown (`ActiveState=deactivating`) at EVERY inspection —
        //      including pre-restore, post-reload, and the final post-`busctl`
        //      `refreshed_pre_restart` inspection — AND when restoring a
        //      shutdown-suppressed snapshot (`preserve_shutdown = true`) while
        //      shutdown remains in progress, MUST NOT call `restart` OR blocking
        //      `stop`, returning `ServiceRestoreOutcome::RestoredDeactivating`.
        // (5j-1) Operator initiates shutdown during readiness check (observed at
        //        `pre_state` during outer rollback):
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_5j1 = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(snap_5j1.was_active && !snap_5j1.preserve_shutdown);
        let receipt_5j1 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5j1),
            None,
        )
        .unwrap();
        std::fs::write(&active_file, "deactivating").unwrap();
        std::fs::write(&mode_file, "forbid_stop").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let out_5j1 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5j1),
            Some(&receipt_5j1),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5j1,
            ServiceRestoreOutcome::RestoredDeactivating,
            "Round 44 P2-1 (5j-1): outer rollback observing deactivating at pre_state must return RestoredDeactivating"
        );
        assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), orig_unit);
        let calls_5j1 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5j1.contains(" restart ") && !calls_5j1.contains(" stop "),
            "Round 44 P2-1 (5j-1): outer rollback must NOT restart or issue blocking stop:\n{calls_5j1}"
        );

        // (5j-2) Unit stays active through pre_state/reload/enable/pre_action_state
        //        and transitions to `deactivating` during final post-`busctl`
        //        `refreshed_pre_restart`:
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_5j2 = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_5j2 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5j2),
            None,
        )
        .unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&mode_file, "deactivating_on_second_busctl_getall").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let out_5j2 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5j2),
            Some(&receipt_5j2),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "deactivating_busctl_fired"
        );
        assert_eq!(
            out_5j2,
            ServiceRestoreOutcome::RestoredDeactivating,
            "Round 44 P2-1 (5j-2): outer rollback observing deactivating at refreshed_pre_restart must return RestoredDeactivating"
        );
        assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), orig_unit);
        let calls_5j2 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5j2.contains(" restart ") && !calls_5j2.contains(" stop "),
            "Round 44 P2-1 (5j-2): outer rollback must NOT restart or issue blocking stop after late deactivating:\n{calls_5j2}"
        );

        // (5j-3) Round 44 P3-1: Shutdown-suppressed snapshot (`suppress_reactivation_for_shutdown`)
        //        restored while shutdown remains in progress MUST NOT issue blocking `stop`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5j3 = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_5j3 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5j3),
            None,
        )
        .unwrap();
        snap_5j3.suppress_reactivation_for_shutdown();
        assert!(snap_5j3.preserve_shutdown && !snap_5j3.was_active);
        std::fs::write(&active_file, "deactivating").unwrap();
        std::fs::write(&mode_file, "forbid_stop").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let out_5j3 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5j3),
            Some(&receipt_5j3),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5j3,
            ServiceRestoreOutcome::RestoredDeactivating,
            "Round 44 P3-1 (5j-3): shutdown-suppressed outer restore must preserve prolonged shutdown without blocking stop"
        );
        let calls_5j3 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5j3.contains(" restart ") && !calls_5j3.contains(" stop "),
            "Round 44 P3-1 (5j-3): shutdown-suppressed restore must NEVER call stop or restart:\n{calls_5j3}"
        );

        // (5k) Round 44 P2-3: `snapshot()` MUST preflight `busctl` capability
        //      (failed `Ping`, unsupported loaded-unit schema, AND missing `busctl`
        //      tooling) for BOTH fresh and existing installations BEFORE setup
        //      mutates any config or owner tokens!
        // (5k-1) Failed `busctl Ping` (existing unit + fresh absent unit):
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "busctl_fail_ping").unwrap();
        let err_ping_exist = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_ping_exist:#}").contains("CRYO_NO_SERVICE=1 cryohub start --foreground")
                && format!("{err_ping_exist:#}").contains("cryohub token owner"),
            "Round 44 P2-3/P3-2: existing-unit snapshot must fail on busctl Ping with updated fallback hint: {err_ping_exist:#}"
        );
        let _ = std::fs::remove_file(&unit_path);
        let err_ping_fresh = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_ping_fresh:#}").contains("CRYO_NO_SERVICE=1 cryohub start --foreground"),
            "Round 44 P2-3: fresh-install snapshot must fail on busctl Ping: {err_ping_fresh:#}"
        );

        // (5k-2) Unsupported loaded-unit `Properties.GetAll` schema (existing loaded unit):
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&mode_file, "busctl_bad_schema").unwrap();
        let err_schema = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_schema:#}").contains("CRYO_NO_SERVICE=1 cryohub start --foreground"),
            "Round 44 P2-3: existing-unit snapshot must reject unsupported busctl GetAll schema: {err_schema:#}"
        );

        // (5l-1) Round 45 P2-2: Post-activation shutdown transitioning
        //        `active -> deactivating -> inactive` during rollback MUST
        //        preserve shutdown (no blocking `stop`!), retain the dirty
        //        `AfterActivate` classification (`!is_clean_install_error`),
        //        propagate `ServiceShutdownInProgressError` + receipt, and when
        //        outer restoration runs afterward against the now-`inactive`
        //        unit, return `RestoredInactive` WITHOUT calling `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5l1 = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, "post_activate_deactivating_then_inactive").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5l1 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5l1),
            None,
        )
        .unwrap_err();
        assert!(
            super::is_shutdown_in_progress_error(&err_5l1),
            "Round 45 P2-2 (5l-1): post-activation deactivating must emit ServiceShutdownInProgressError: {err_5l1:#}"
        );
        assert!(
            !super::is_clean_install_error(&err_5l1),
            "Round 45 P2-2 (5l-1): AfterActivate failure must retain dirty (non-clean) classification: {err_5l1:#}"
        );
        let receipt_5l1 = super::partial_install_receipt(&err_5l1)
            .expect("Round 45 P2-2 (5l-1): dirty post-activation rollback must carry receipt")
            .clone();
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 45 P2-2 (5l-1): shutdown must have completed to inactive during rollback"
        );
        let calls_5l1_install = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5l1_install.contains(" stop "),
            "Round 45 P2-2 (5l-1): post-activation rollback must NOT issue blocking stop:\n{calls_5l1_install}"
        );
        // Simulate outer transactional rollback honoring `ServiceShutdownInProgressError`:
        snap_5l1.suppress_reactivation_for_shutdown();
        std::fs::write(&log_file, "").unwrap();
        let out_5l1 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5l1),
            Some(&receipt_5l1),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5l1,
            ServiceRestoreOutcome::RestoredInactive,
            "Round 45 P2-2 (5l-1): outer rollback after completed shutdown must return RestoredInactive"
        );
        let calls_5l1_restore = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5l1_restore.contains(" restart ") && !calls_5l1_restore.contains(" stop "),
            "Round 45 P2-2 (5l-1): outer rollback must NOT restart or call stop on completed shutdown:\n{calls_5l1_restore}"
        );

        // (5l-2) Round 45 P2-2: Legacy migration post-reload verification
        //        observing `deactivating` MUST propagate dirty
        //        `ServiceShutdownInProgressError` + receipt (with `removed_legacy_path`).
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_5l2 = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, "legacy_post_mig_deactivating").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5l2 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5l2),
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "legacy_mig_deact_fired"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5l2)
                && !super::is_clean_install_error(&err_5l2),
            "Round 45 P2-2 (5l-2): legacy migration deactivating must return dirty ServiceShutdownInProgressError: {err_5l2:#}"
        );
        assert!(
            super::partial_install_receipt(&err_5l2)
                .and_then(|r| r.removed_legacy_path.as_ref())
                .is_some(),
            "Round 45 P2-2 (5l-2): legacy migration failure must preserve removed_legacy_path in receipt"
        );
        let _ = std::fs::remove_file(&legacy_path);

        // (5l-2b) Round 47 P2-3: Standalone `install()` legacy migration starting
        //         from a `disabled` legacy unit that observes `deactivating` after
        //         enabling the replacement unit MUST run shutdown-aware containment
        //         (`systemctl --user disable` WITHOUT `--now` and WITHOUT `stop`),
        //         leaving the rejected unit `disabled` (never persistently enabled!).
        let _ = std::fs::remove_file(&unit_path);
        std::fs::write(&legacy_path, &legacy_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&mode_file, "legacy_post_mig_deactivating").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5l2_sa = install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "legacy_mig_deact_fired"
        );
        let msg_5l2_sa = format!("{err_5l2_sa:#}");
        assert!(
            super::is_shutdown_in_progress_error(&err_5l2_sa)
                && !super::is_clean_install_error(&err_5l2_sa)
                && !msg_5l2_sa.contains("containment issues")
                && msg_5l2_sa.contains("original legacy unit backup saved to"),
            "Round 47 P2-3 (5l-2b): standalone legacy migration must cleanly disable rejected unit without blocking stop and back up legacy unit: {msg_5l2_sa}"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "Round 47 P2-3 (5l-2b): standalone legacy migration containment MUST leave rejected unit disabled"
        );
        let calls_5l2_sa = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_5l2_sa.contains(" disable ")
                && !calls_5l2_sa.contains("disable --now")
                && !calls_5l2_sa.contains(" stop "),
            "Round 47 P2-3 (5l-2b): standalone legacy migration must run nonblocking `disable` without `--now` or `stop`:\n{calls_5l2_sa}"
        );
        for entry in std::fs::read_dir(&legacy_dir).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".cryo-backup."))
            {
                let _ = std::fs::remove_file(p);
            }
        }
        let _ = std::fs::remove_file(&legacy_path);

        // (5m) Round 45 P2-3 & Round 46 P3-2: Shutdown-preserving rollback
        //      (`enabled_verify_res`) where an originally enabled unit drifts to
        //      `disabled` during rollback verification MUST:
        //      - Transactional: refuse `ServiceInstallCleanError` so outer setup
        //        rollback restores original enablement.
        //      - Standalone: containment MUST NOT issue blocking `disable --now`
        //        or `stop` while shutdown remains in progress!
        for transactional_5m in [true, false] {
            std::fs::write(&unit_path, &orig_unit).unwrap();
            std::fs::write(&active_file, "active").unwrap();
            std::fs::write(&enabled_file, "enabled").unwrap();
            std::fs::write(&mode_file, "normal").unwrap();
            let snap_5m = if transactional_5m {
                Some(snapshot("hub", &service_dir).unwrap().unwrap())
            } else {
                None
            };
            std::fs::write(
                &mode_file,
                "deactivating_on_enable_then_drift_disabled_on_rollback_busctl",
            )
            .unwrap();
            std::fs::write(&log_file, "").unwrap();
            let err_5m = if transactional_5m {
                install_transactional(
                    "hub",
                    &service_dir,
                    &exe,
                    &["daemon", "--public"],
                    &service_dir.join("hub.log"),
                    true,
                    snap_5m.as_ref(),
                    None,
                )
                .unwrap_err()
            } else {
                install(
                    "hub",
                    &service_dir,
                    &exe,
                    &["daemon", "--public"],
                    &service_dir.join("hub.log"),
                    true,
                )
                .unwrap_err()
            };
            assert_eq!(
                std::fs::read_to_string(&mode_file).unwrap().trim(),
                "drift_disabled_fired"
            );
            assert!(
                super::is_shutdown_in_progress_error(&err_5m)
                    && !super::is_clean_install_error(&err_5m)
                    && format!("{err_5m:#}").contains("enablement drifted"),
                "Round 45 P2-3 / Round 46 P3-2 (5m tx={transactional_5m}): enablement drift during shutdown-preserving rollback must NOT report clean error: {err_5m:#}"
            );
            let calls_5m = std::fs::read_to_string(&log_file).unwrap();
            assert!(
                !calls_5m.contains("disable --now")
                    && !calls_5m.contains(" stop ")
                    && !calls_5m.contains(" restart "),
                "Round 46 P3-2 (5m tx={transactional_5m}): containment during shutdown must NEVER issue disable --now, stop, or restart:\n{calls_5m}"
            );
        }

        // (5n) Round 45 P3-4: Transient pre-stop recovery in outer restoration
        //      observing `deactivating` during `busctl` verification MUST skip
        //      blocking `stop` (verified with `forbid_stop`).
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_5n = snapshot("hub", &service_dir).unwrap().unwrap();
        assert!(!snap_5n.was_active);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&mode_file, "transient_pre_stop_show_fail_then_busctl_deact").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5n =
            restore_snapshot_with_receipt("hub", &service_dir, Some(&snap_5n), None, true, None)
                .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "forbid_stop",
            "Round 45 P3-4 (5n): transient pre-stop recovery must have hit busctl deactivating transition: {err_5n:#}"
        );
        let calls_5n = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5n.contains(" stop "),
            "Round 45 P3-4 (5n): transient pre-stop recovery must skip blocking stop when busctl observes deactivating:\n{calls_5n}"
        );

        // (5o) Round 45 P3-5: Outer restoration starting with `deactivating`
        //      whose shutdown finishes (`deactivating -> inactive`) during final
        //      `busctl` proof MUST return `RestoredInactive` (NOT `RestoredDeactivating`)!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5o = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_5o = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5o),
            None,
        )
        .unwrap();
        snap_5o.suppress_reactivation_for_shutdown();
        std::fs::write(&active_file, "deactivating").unwrap();
        std::fs::write(&mode_file, "inactive_on_busctl_forbid_stop").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let out_5o = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5o),
            Some(&receipt_5o),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5o,
            ServiceRestoreOutcome::RestoredInactive,
            "Round 45 P3-5 (5o): shutdown completing during final busctl verification must report RestoredInactive"
        );
        let calls_5o = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5o.contains(" stop ") && !calls_5o.contains(" restart "),
            "Round 45 P3-5 (5o): must not call stop or restart when shutdown finishes during proof:\n{calls_5o}"
        );

        // (5p-1) Round 45 P3-8: Unavailable systemd user manager (`systemctl --user show`
        //        exits non-zero) MUST include foreground + owner-token fallback guidance!
        std::fs::write(&mode_file, "show_fail_manager_unavailable").unwrap();
        let err_unavail = snapshot("hub", &service_dir).unwrap_err();
        let msg_unavail = format!("{err_unavail:#}");
        assert!(
            msg_unavail.contains("CRYO_NO_SERVICE=1 cryohub start --foreground")
                && msg_unavail.contains("cryohub token owner"),
            "Round 45 P3-8 (5p-1): unavailable systemd user manager must include foreground + owner-token guidance: {msg_unavail}"
        );

        // (5q) Round 46 P2-1: Transactional `BeforeEnable` failure where rollback
        //      restores the original unit, observes `ActiveState=deactivating` at
        //      `post_reload_st`, and then `busctl` fails transiently while shutdown
        //      finishes to `inactive` MUST STILL record `ServiceShutdownInProgressError`
        //      so outer restoration suppresses reactivation and returns
        //      `RestoredInactive` without calling `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5q = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&reload_fail_once, "1").unwrap();
        std::fs::write(&mode_file, "rollback_deact_then_busctl_fail").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5q = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5q),
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "busctl_fail_getall_fired",
            "Round 46 P2-1 (5q): rollback busctl verification must have failed transiently"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 46 P2-1 (5q): shutdown must have completed to inactive before outer restore"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5q)
                && !super::is_clean_install_error(&err_5q),
            "Round 46 P2-1 (5q): transient busctl error after observing deactivating MUST still preserve ServiceShutdownInProgressError: {err_5q:#}"
        );
        let receipt_5q = super::partial_install_receipt(&err_5q)
            .expect("Round 46 P2-1 (5q): dirty rollback must carry receipt")
            .clone();
        snap_5q.suppress_reactivation_for_shutdown();
        std::fs::write(&mode_file, "forbid_stop").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let out_5q = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5q),
            Some(&receipt_5q),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5q,
            ServiceRestoreOutcome::RestoredInactive,
            "Round 46 P2-1 (5q): outer restoration must leave completed shutdown inactive"
        );
        let calls_5q = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5q.contains(" restart ") && !calls_5q.contains(" stop "),
            "Round 46 P2-1 (5q): outer restoration must NEVER resurrect a stopped service:\n{calls_5q}"
        );

        // (5q-2) Round 47 P2-1: Rollback initially observes `active`, `busctl`
        //        succeeds, and the post-`busctl` refresh inside
        //        `verify_effective_systemd_command()` observes BOTH
        //        `ActiveState=deactivating` AND `NeedDaemonReload=yes` while
        //        shutdown completes to `inactive` -> MUST STILL return dirty
        //        `ServiceShutdownInProgressError` + receipt so outer restoration
        //        returns `RestoredInactive` without calling `restart`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5q2 = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&reload_fail_once, "1").unwrap();
        std::fs::write(&mode_file, "rollback_active_then_post_busctl_deact_ndr").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5q2 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5q2),
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "ndr_deact_fired_forbid_stop",
            "Round 47 P2-1 (5q-2): post-busctl refresh must have observed deactivating + NeedDaemonReload=yes"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 47 P2-1 (5q-2): shutdown must have completed to inactive before outer restore"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5q2)
                && !super::is_clean_install_error(&err_5q2)
                && format!("{err_5q2:#}").contains("NeedDaemonReload=yes"),
            "Round 47 P2-1 (5q-2): post-busctl NeedDaemonReload=yes + deactivating MUST preserve ServiceShutdownInProgressError: {err_5q2:#}"
        );
        let receipt_5q2 = super::partial_install_receipt(&err_5q2)
            .expect("Round 47 P2-1 (5q-2): dirty rollback must carry receipt")
            .clone();
        snap_5q2.suppress_reactivation_for_shutdown();
        std::fs::write(&log_file, "").unwrap();
        let out_5q2 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5q2),
            Some(&receipt_5q2),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5q2,
            ServiceRestoreOutcome::RestoredInactive,
            "Round 47 P2-1 (5q-2): outer restoration must leave completed shutdown inactive"
        );
        let calls_5q2 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5q2.contains(" restart ") && !calls_5q2.contains(" stop "),
            "Round 47 P2-1 (5q-2): outer restoration must NEVER resurrect a stopped service:\n{calls_5q2}"
        );

        // (5s) Round 47 P3-4: Outer restoration quarantine while shutdown
        //      (`ActiveState=deactivating`) is in progress MUST use nonblocking
        //      `disable` (NEVER `disable --now` or `stop`), retain backups, and
        //      defer unit file removal until inactivity is confirmed!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let snap_5s = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_5s = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5s),
            None,
        )
        .unwrap();
        std::fs::write(&active_file, "deactivating").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&mode_file, "quarantine_deact_busctl_bad_schema").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5s = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5s),
            Some(&receipt_5s),
            true,
            None,
        )
        .unwrap_err();
        let msg_5s = format!("{err_5s:#}");
        assert!(
            msg_5s.contains("deferred unit file removal") && msg_5s.contains(".cryo-backup."),
            "Round 47 P3-4 (5s): shutdown-aware quarantine must report deferred unit removal and retained backup: {msg_5s}"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "Round 47 P3-4 (5s): shutdown-aware quarantine must disable the unit"
        );
        assert!(
            unit_path.exists(),
            "Round 47 P3-4 (5s): shutdown-aware quarantine must defer unit file removal while deactivating"
        );
        let calls_5s = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_5s.contains(" disable ")
                && !calls_5s.contains("disable --now")
                && !calls_5s.contains(" stop "),
            "Round 47 P3-4 (5s): shutdown-aware quarantine must run `disable` without `--now` or `stop`:\n{calls_5s}"
        );
        let q_backups: Vec<_> = std::fs::read_dir(&unit_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains(".cryo-backup."))
            })
            .collect();
        assert_eq!(
            q_backups.len(),
            1,
            "Round 47 P3-4 (5s): quarantine must retain original snapshot backup: {q_backups:?}"
        );
        assert_eq!(std::fs::read_to_string(&q_backups[0]).unwrap(), orig_unit);
        let _ = std::fs::remove_file(&q_backups[0]);

        // (5t) Round 47 P2-2: `active_pid_checked()` MUST propagate
        //      `ServiceShutdownInProgressError` when `ActiveState=deactivating`
        //      while `active_pid()` / `is_active()` still treat it as inactive.
        std::fs::write(&active_file, "deactivating").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let pid_err = super::active_pid_checked("hub", &service_dir).unwrap_err();
        assert!(
            super::is_shutdown_in_progress_error(&pid_err),
            "Round 47 P2-2 (5t): active_pid_checked must return ServiceShutdownInProgressError on deactivating: {pid_err:#}"
        );
        assert_eq!(super::active_pid("hub", &service_dir), None);
        assert!(!super::is_active("hub", &service_dir));

        // (5q-3) Round 48 P2-1: Transient foreign FragmentPath rejection inside
        //        `verify_owned_systemd_before_mutation()` while `deactivating`,
        //        followed by completed shutdown (`inactive`), MUST still wrap
        //        the error in `ServiceShutdownInProgressError` so rollback and
        //        outer restoration never restart the stopped service!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5q3 = snapshot("hub", &service_dir).unwrap().unwrap();
        std::fs::write(&mode_file, "pre_activate_foreign_deact_then_inactive").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5q3 = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5q3),
            None,
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "foreign_deact_fired_forbid_stop",
            "Round 48 P2-1 (5q-3): pre-activation ownership check must have observed foreign FragmentPath + deactivating"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 48 P2-1 (5q-3): shutdown must have completed to inactive before outer restore"
        );
        assert!(
            super::is_shutdown_in_progress_error(&err_5q3)
                && format!("{err_5q3:#}").contains("/tmp/transient-foreign.service"),
            "Round 48 P2-1 (5q-3): foreign FragmentPath while deactivating MUST preserve ServiceShutdownInProgressError: {err_5q3:#}"
        );
        let receipt_5q3 = super::partial_install_receipt(&err_5q3)
            .expect("Round 48 P2-1 (5q-3): rollback error must carry updated receipt")
            .clone();
        snap_5q3.suppress_reactivation_for_shutdown();
        std::fs::write(&log_file, "").unwrap();
        let out_5q3 = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5q3),
            Some(&receipt_5q3),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5q3,
            ServiceRestoreOutcome::RestoredInactive,
            "Round 48 P2-1 (5q-3): outer restoration must leave completed shutdown inactive"
        );
        let calls_5q3 = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5q3.contains(" restart ") && !calls_5q3.contains(" stop "),
            "Round 48 P2-1 (5q-3): outer restoration must NEVER resurrect stopped service:\n{calls_5q3}"
        );

        // (5q-3b) Round 49 P2-1: Second transactional installation (with an
        //         existing `receipt_1`) where the INITIAL `pre_state` query
        //         observes BOTH transient foreign `FragmentPath` AND
        //         `ActiveState=deactivating` while shutdown finishes to
        //         `inactive` MUST return `ServiceInstallCleanError` wrapped in
        //         `ServiceShutdownInProgressError` so outer setup rollback
        //         suppresses reactivation and returns `RestoredInactive`!
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "active").unwrap();
        std::fs::write(&enabled_file, "enabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let mut snap_5q3b = snapshot("hub", &service_dir).unwrap().unwrap();
        let receipt_5q3b = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5q3b),
            None,
        )
        .unwrap();
        std::fs::write(&mode_file, "foreign_deact_once_then_owned_inactive").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5q3b = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            Some(&snap_5q3b),
            Some(&receipt_5q3b),
        )
        .unwrap_err();
        assert_eq!(
            std::fs::read_to_string(&mode_file).unwrap().trim(),
            "foreign_deact_fired_forbid_stop",
            "Round 49 P2-1 (5q-3b): initial pre_state must have hit foreign FragmentPath + deactivating"
        );
        assert_eq!(
            std::fs::read_to_string(&active_file).unwrap().trim(),
            "inactive",
            "Round 49 P2-1 (5q-3b): shutdown must have completed to inactive before outer restore"
        );
        assert!(
            super::is_clean_install_error(&err_5q3b)
                && super::is_shutdown_in_progress_error(&err_5q3b),
            "Round 49 P2-1 (5q-3b): second transactional install early provenance error while deactivating MUST preserve ServiceShutdownInProgressError: {err_5q3b:#}"
        );
        snap_5q3b.suppress_reactivation_for_shutdown();
        std::fs::write(&log_file, "").unwrap();
        let out_5q3b = restore_snapshot_with_receipt(
            "hub",
            &service_dir,
            Some(&snap_5q3b),
            Some(&receipt_5q3b),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            out_5q3b,
            ServiceRestoreOutcome::RestoredInactive,
            "Round 49 P2-1 (5q-3b): outer restoration retaining receipt_1 must leave completed shutdown inactive"
        );
        let calls_5q3b = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            !calls_5q3b.contains(" restart ") && !calls_5q3b.contains(" stop "),
            "Round 49 P2-1 (5q-3b): outer restoration must NEVER resurrect stopped service:\n{calls_5q3b}"
        );

        // (5u) Round 48 P3-4: First-install receipt-based rollback (`snap == None`)
        //      when the service is `deactivating` MUST use nonblocking `disable`
        //      (and `disable --runtime` for `enabled-runtime`), NEVER `disable --now`
        //      or `stop`, and defer unit file removal until inactivity is confirmed!
        for initial_en in ["enabled", "enabled-runtime"] {
            let _ = std::fs::remove_file(&unit_path);
            let _ = std::fs::remove_file(&legacy_path);
            std::fs::write(&active_file, "inactive").unwrap();
            std::fs::write(&enabled_file, "disabled").unwrap();
            std::fs::write(&mode_file, "normal").unwrap();
            assert!(snapshot("hub", &service_dir).unwrap().is_none());
            let receipt_5u = install_transactional(
                "hub",
                &service_dir,
                &exe,
                &["daemon", "--public"],
                &service_dir.join("hub.log"),
                true,
                None,
                None,
            )
            .unwrap();
            std::fs::write(&active_file, "deactivating").unwrap();
            std::fs::write(&enabled_file, initial_en).unwrap();
            std::fs::write(&mode_file, "first_install_deact_forbid_now").unwrap();
            std::fs::write(&log_file, "").unwrap();
            let err_5u = restore_snapshot_with_receipt(
                "hub",
                &service_dir,
                None,
                Some(&receipt_5u),
                true,
                None,
            )
            .unwrap_err();
            let msg_5u = format!("{err_5u:#}");
            assert!(
                msg_5u.contains("without blocking stop")
                    && msg_5u.contains("deferred unit file removal"),
                "Round 48 P3-4 (5u {initial_en}): expected deferred removal while deactivating: {msg_5u}"
            );
            assert_eq!(
                std::fs::read_to_string(&enabled_file).unwrap().trim(),
                "disabled",
                "Round 48 P3-4 (5u {initial_en}): unit must be disabled without blocking stop"
            );
            assert!(
                unit_path.exists(),
                "Round 48 P3-4 (5u {initial_en}): unit file removal must be deferred while deactivating"
            );
            let calls_5u = std::fs::read_to_string(&log_file).unwrap();
            assert!(
                calls_5u.contains(" disable ")
                    && !calls_5u.contains("disable --now")
                    && !calls_5u.contains("disable --runtime --now")
                    && !calls_5u.contains(" stop "),
                "Round 48 P3-4 (5u {initial_en}): must NEVER issue blocking --now or stop:\n{calls_5u}"
            );
            if initial_en == "enabled-runtime" {
                assert!(
                    calls_5u.contains("disable --runtime "),
                    "Round 48 P3-4 (5u {initial_en}): must issue nonblocking `disable --runtime`:\n{calls_5u}"
                );
            }
            let _ = std::fs::remove_file(&unit_path);
        }

        // (5w) Round 49 P3-4: Internal rollback after a failed FIRST install
        //      (`previous_unit == None`, `pre_install_legacy == None`) where
        //      post-activation verification observes `ActiveState=deactivating`
        //      and the service stays `deactivating` after nonblocking `disable`
        //      MUST defer removing the newly created unit file AND preserve the
        //      ownership receipt in `ServiceInstallPartialError`!
        let _ = std::fs::remove_file(&unit_path);
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&reload_fail_once, "0").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        assert!(snapshot("hub", &service_dir).unwrap().is_none());
        std::fs::write(&mode_file, "post_activate_deactivating_stay_forbid_now").unwrap();
        std::fs::write(&log_file, "").unwrap();
        let err_5w = install_transactional(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
            None,
            None,
        )
        .unwrap_err();
        let msg_5w = format!("{err_5w:#}");
        assert!(
            super::is_shutdown_in_progress_error(&err_5w)
                && !super::is_clean_install_error(&err_5w)
                && msg_5w.contains("deferred removal of newly created systemd unit"),
            "Round 49 P3-4 (5w): internal first-install rollback while deactivating must defer removal and return dirty ServiceShutdownInProgressError: {msg_5w}"
        );
        assert!(
            unit_path.exists(),
            "Round 49 P3-4 (5w): newly created unit file must remain on disk while still deactivating"
        );
        assert_eq!(
            std::fs::read_to_string(&enabled_file).unwrap().trim(),
            "disabled",
            "Round 49 P3-4 (5w): newly created unit must be disabled without blocking stop"
        );
        let receipt_5w = super::partial_install_receipt(&err_5w)
            .expect("Round 49 P3-4 (5w): deferred removal must preserve ownership receipt");
        assert_eq!(receipt_5w.unit_path.as_deref(), Some(unit_path.as_path()));
        let actual_5w_id = super::fs::regular_file_identity(&unit_path);
        let actual_5w_bytes = std::fs::read(&unit_path).unwrap();
        assert_eq!(
            receipt_5w.file_id, actual_5w_id,
            "Round 49 P3-4 (5w): preserved receipt file_id must match retained unit file identity"
        );
        assert_eq!(
            receipt_5w.file_bytes.as_deref(),
            Some(actual_5w_bytes.as_slice()),
            "Round 49 P3-4 (5w): preserved receipt file_bytes must match retained unit file bytes"
        );
        let calls_5w = std::fs::read_to_string(&log_file).unwrap();
        assert!(
            calls_5w.contains(" disable ")
                && !calls_5w.contains("disable --now")
                && !calls_5w.contains(" stop "),
            "Round 49 P3-4 (5w): internal first-install rollback must NEVER call disable --now or stop while deactivating:\n{calls_5w}"
        );
        let _ = std::fs::remove_file(&unit_path);

        std::fs::write(&mode_file, "normal").unwrap();
    }

    // (5k-3, 5p-2, 5r) Missing `busctl`, missing `systemctl`, AND non-UTF-8 `PATH`
    // must all fail `snapshot()` cleanly BEFORE any setup mutation!
    {
        let iso_bin = tmp.path().join("iso-bin");
        std::fs::create_dir_all(&iso_bin).unwrap();
        let iso_systemctl = format!(
            "#!/bin/sh\nif [ -f \"{unit}\" ]; then\n  echo \"LoadState=loaded\"\n  echo \"ActiveState=active\"\n  echo \"UnitFileState=enabled\"\n  echo \"FragmentPath={unit}\"\n  echo \"DropInPaths=\"\n  echo \"MainPID=9191\"\n  echo \"ControlGroup=/user.slice/hub.service\"\n  echo \"TasksCurrent=1\"\n  echo \"NeedDaemonReload=no\"\nelse\n  echo \"LoadState=not-found\"\n  echo \"ActiveState=inactive\"\n  echo \"UnitFileState=\"\n  echo \"FragmentPath=\"\n  echo \"DropInPaths=\"\n  echo \"MainPID=0\"\n  echo \"ControlGroup=\"\n  echo \"TasksCurrent=[not set]\"\n  echo \"NeedDaemonReload=no\"\nfi\nexit 0\n",
            unit = unit_path.display()
        );
        let iso_sc_path = iso_bin.join("systemctl");
        std::fs::write(&iso_sc_path, iso_systemctl).unwrap();
        std::fs::set_permissions(&iso_sc_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        drop(_env);
        let _iso_env = crate::test_support::EnvVarGuard::set_paths(&[
            ("PATH", iso_bin.as_path()),
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ]);
        std::fs::write(&unit_path, &orig_unit).unwrap();
        let err_missing_exist = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_missing_exist:#}").contains("busctl")
                && format!("{err_missing_exist:#}")
                    .contains("CRYO_NO_SERVICE=1 cryohub start --foreground"),
            "Round 44 P2-3: missing busctl on PATH must fail existing-unit snapshot(): {err_missing_exist:#}"
        );
        let _ = std::fs::remove_file(&unit_path);
        let err_missing_fresh = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_missing_fresh:#}").contains("busctl")
                && format!("{err_missing_fresh:#}")
                    .contains("CRYO_NO_SERVICE=1 cryohub start --foreground"),
            "Round 44 P2-3: missing busctl on PATH must fail fresh snapshot(): {err_missing_fresh:#}"
        );
        // (5p-2) Remove `systemctl` from isolated PATH too -> missing systemctl
        //        error must ALSO carry foreground + owner-token fallback guidance!
        std::fs::remove_file(&iso_sc_path).unwrap();
        let err_missing_sc = snapshot("hub", &service_dir).unwrap_err();
        let msg_missing_sc = format!("{err_missing_sc:#}");
        assert!(
            msg_missing_sc.contains("CRYO_NO_SERVICE=1 cryohub start --foreground")
                && msg_missing_sc.contains("cryohub token owner"),
            "Round 45 P3-8 (5p-2): missing systemctl on PATH must include foreground + owner-token guidance: {msg_missing_sc}"
        );

        // (5r) Round 46 P3-3 & Round 47 P3-5/P3-6: Non-UTF-8 `PATH`, non-UTF-8
        //      `XDG_CONFIG_HOME`, AND relative `XDG_STATE_HOME` / `XDG_DATA_HOME`
        //      must ALL fail closed during preflight (snapshot/config/registry)
        //      rather than silently falling back or propagating relative paths!
        drop(_iso_env);
        use std::os::unix::ffi::OsStrExt;
        let bad_path = Path::new(std::ffi::OsStr::from_bytes(b"/usr/bin:/tmp/bad\xffpath"));
        let _bad_env = crate::test_support::EnvVarGuard::set_paths(&[
            ("PATH", bad_path),
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ]);
        let err_non_utf8 = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_non_utf8:#}").contains("non-UTF-8"),
            "Round 46 P3-3 (5r): non-UTF-8 PATH must fail closed during snapshot preflight: {err_non_utf8:#}"
        );
        drop(_bad_env);

        let bad_xdg_cfg = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/bad\xffcfg"));
        let _bad_cfg_env = crate::test_support::EnvVarGuard::set_paths(&[
            ("PATH", bin_dir.as_path()),
            ("XDG_CONFIG_HOME", bad_xdg_cfg),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("HOME", home.as_path()),
        ]);
        let err_cfg_snap = snapshot("hub", &service_dir).unwrap_err();
        let err_cfg_load = crate::hub::config::load_config().unwrap_err();
        assert!(
            format!("{err_cfg_snap:#}").contains("XDG_CONFIG_HOME")
                && format!("{err_cfg_snap:#}").contains("non-UTF-8")
                && format!("{err_cfg_load:#}").contains("XDG_CONFIG_HOME"),
            "Round 47 P3-5 (5r): non-UTF-8 XDG_CONFIG_HOME must fail closed: snap={err_cfg_snap:#}, load={err_cfg_load:#}"
        );
        drop(_bad_cfg_env);

        let _rel_state_env = crate::test_support::EnvVarGuard::set_paths(&[
            ("PATH", bin_dir.as_path()),
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", Path::new("rel-state-home")),
            ("HOME", home.as_path()),
        ]);
        let err_rel_snap = snapshot("hub", &service_dir).unwrap_err();
        let err_rel_reg = crate::registry::list().unwrap_err();
        let err_rel_lock = crate::hub::config::acquire_hub_lock()
            .err()
            .expect("Round 47 P3-6: acquire_hub_lock must reject relative XDG_STATE_HOME");
        assert!(
            format!("{err_rel_snap:#}").contains("XDG_STATE_HOME")
                && format!("{err_rel_snap:#}").contains("absolute")
                && format!("{err_rel_reg:#}").contains("XDG_STATE_HOME")
                && format!("{err_rel_lock:#}").contains("XDG_STATE_HOME"),
            "Round 47 P3-6 (5r): relative XDG_STATE_HOME must fail closed: snap={err_rel_snap:#}, reg={err_rel_reg:#}, lock={err_rel_lock:#}"
        );
        drop(_rel_state_env);

        let _rel_data_env = crate::test_support::EnvVarGuard::set_paths(&[
            ("PATH", bin_dir.as_path()),
            ("XDG_CONFIG_HOME", config_home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("XDG_DATA_HOME", Path::new("rel-data-home")),
            ("HOME", home.as_path()),
        ]);
        let err_rel_data = snapshot("hub", &service_dir).unwrap_err();
        assert!(
            format!("{err_rel_data:#}").contains("XDG_DATA_HOME")
                && format!("{err_rel_data:#}").contains("absolute"),
            "Round 47 P3-6 (5r): relative XDG_DATA_HOME must fail closed: {err_rel_data:#}"
        );
        drop(_rel_data_env);

        // (5v) Round 48 P3-5: When `XDG_STATE_HOME` / `XDG_DATA_HOME` are unset
        //      in the installing caller, the generated systemd unit MUST
        //      explicitly pin `Environment="XDG_STATE_HOME="` and
        //      `Environment="XDG_DATA_HOME="` so conflicting or relative values
        //      inherited from `systemd --user` cannot redirect the chamber
        //      registry or reject daemon startup!
        let _unset_xdg_env = crate::test_support::EnvVarGuard::prepend_path_and_set(
            &bin_dir,
            &[
                ("XDG_CONFIG_HOME", config_home.as_path()),
                ("HOME", home.as_path()),
            ],
        );
        let prev_state_5v = std::env::var_os("XDG_STATE_HOME");
        let prev_data_5v = std::env::var_os("XDG_DATA_HOME");
        unsafe {
            std::env::remove_var("XDG_STATE_HOME");
            std::env::remove_var("XDG_DATA_HOME");
        }
        let _ = std::fs::remove_file(&unit_path);
        let _ = std::fs::remove_file(&legacy_path);
        std::fs::write(&active_file, "inactive").unwrap();
        std::fs::write(&enabled_file, "disabled").unwrap();
        std::fs::write(&mode_file, "normal").unwrap();
        let xdg_vars = super::collect_xdg_env().unwrap();
        assert!(
            xdg_vars
                .iter()
                .any(|(k, v)| *k == "XDG_STATE_HOME" && v.is_empty())
                && xdg_vars
                    .iter()
                    .any(|(k, v)| *k == "XDG_DATA_HOME" && v.is_empty()),
            "Round 48 P3-5 (5v): unset XDG_STATE_HOME/XDG_DATA_HOME must be pinned empty: {xdg_vars:?}"
        );
        install(
            "hub",
            &service_dir,
            &exe,
            &["daemon", "--public"],
            &service_dir.join("hub.log"),
            true,
        )
        .unwrap();
        let generated_unit = std::fs::read_to_string(&unit_path).unwrap();
        assert!(
            generated_unit.contains("Environment=\"XDG_STATE_HOME=\"")
                && generated_unit.contains("Environment=\"XDG_DATA_HOME=\""),
            "Round 48 P3-5 (5v): generated systemd unit must explicitly pin empty XDG_STATE_HOME and XDG_DATA_HOME:\n{generated_unit}"
        );
        // Simulate systemd merging a conflicting/relative manager environment
        // (`XDG_STATE_HOME=relative/bad`, `XDG_DATA_HOME=relative/bad`) with
        // the unit's pinned `Environment=` overrides (`""`) -> daemon must pass
        // `validate_xdg_env()`, resolve `hub_state_dir()` to default
        // `~/.local/state/cryo/hub`, and resolve `registry` to `$HOME/.cryo/chambers`!
        let mut merged_env = std::collections::BTreeMap::from([
            (
                "XDG_STATE_HOME".to_string(),
                "relative/manager/state".to_string(),
            ),
            (
                "XDG_DATA_HOME".to_string(),
                "relative/manager/data".to_string(),
            ),
        ]);
        for line in generated_unit.lines() {
            if let Some(rest) = line.strip_prefix("Environment=\"") {
                if let Some(inner) = rest.strip_suffix('"') {
                    if let Some((k, v)) = inner.split_once('=') {
                        merged_env.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
        unsafe {
            std::env::set_var("XDG_STATE_HOME", &merged_env["XDG_STATE_HOME"]);
            std::env::set_var("XDG_DATA_HOME", &merged_env["XDG_DATA_HOME"]);
        }
        crate::hub::paths::validate_xdg_env().unwrap();
        assert_eq!(
            crate::hub::paths::hub_state_dir(),
            home.join(".local/state/cryo/hub"),
            "Round 48 P3-5 (5v): merged empty XDG_STATE_HOME must preserve caller default hub_state_dir"
        );
        assert!(
            crate::registry::list().unwrap().is_empty(),
            "Round 48 P3-5 (5v): merged empty XDG_STATE_HOME must resolve registry cleanly"
        );
        assert!(
            home.join(".cryo/chambers").is_dir(),
            "Round 48 P3-5 (5v): merged empty XDG_STATE_HOME must use default $HOME/.cryo/chambers registry"
        );
        unsafe {
            match prev_state_5v {
                Some(v) => std::env::set_var("XDG_STATE_HOME", v),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
            match prev_data_5v {
                Some(v) => std::env::set_var("XDG_DATA_HOME", v),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
        }
    }
}

/// Round 60 P2-2: Even if a Linux unit's `XDG_CONFIG_HOME` matches the CLI's
/// current (retargeted) config root B, open-mode restoration MUST reject it
/// when the pinned restoration expectation (`expected_open_config.path.parent()`)
/// points to A!
#[cfg(target_os = "linux")]
#[test]
fn round60_p2_2_linux_open_restore_env_check_rejects_mismatch_against_pinned_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg-home");
    let dir_a = tmp.path().join("dir-a");
    let dir_b = tmp.path().join("dir-b");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    // Symlink `$XDG_CONFIG_HOME/cryo` now points to `dir_b` (after retarget from `dir_a`).
    std::os::unix::fs::symlink(&dir_b, cfg_home.join("cryo")).unwrap();
    let _env = crate::test_support::EnvVarGuard::set_path("XDG_CONFIG_HOME", &cfg_home);

    let unit_bytes = format!(
        "[Unit]\nDescription=Cryohub\n\n[Service]\nExecStart=/usr/bin/cryohub daemon\nEnvironment=\"XDG_CONFIG_HOME={}\"\n",
        cfg_home.display()
    );
    // Without `expected_dir`, `unit_config_env_matches_cli` matches `dir_b`.
    assert!(
        linux::extract_systemd_unit_exec_start_args_inner(
            unit_bytes.as_bytes(),
            linux::ConfigEnvMatchMode::RequirePinned { expected_dir: None },
        )
        .is_some(),
        "baseline: unit matches current CLI XDG_CONFIG_HOME -> dir_b"
    );
    // With pinned `expected_dir = Some(&dir_a)`, BOTH RequirePinned AND AllowLegacyUnpinned MUST reject!
    assert!(
        linux::extract_systemd_unit_exec_start_args_inner(
            unit_bytes.as_bytes(),
            linux::ConfigEnvMatchMode::RequirePinned {
                expected_dir: Some(&dir_a),
            },
        )
        .is_none(),
        "R60-P2-2: RequirePinned with expected_dir=A MUST reject unit whose XDG_CONFIG_HOME now resolves to B"
    );
    assert!(
        linux::extract_systemd_unit_exec_start_args_inner(
            unit_bytes.as_bytes(),
            linux::ConfigEnvMatchMode::AllowLegacyUnpinned {
                expected_dir: Some(&dir_a),
            },
        )
        .is_none(),
        "R60-P2-2: AllowLegacyUnpinned with expected_dir=A MUST reject unit whose XDG_CONFIG_HOME now resolves to B"
    );
    // Positive control: when expected_dir matches dir_b, it succeeds.
    assert!(
        linux::extract_systemd_unit_exec_start_args_inner(
            unit_bytes.as_bytes(),
            linux::ConfigEnvMatchMode::RequirePinned {
                expected_dir: Some(&dir_b),
            },
        )
        .is_some(),
        "R60-P2-2 positive control: matching expected_dir=B should succeed"
    );
}
