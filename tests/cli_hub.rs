use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::contains;

#[test]
fn cryohub_start_help_describes_global_hub() {
    let tmp = tempfile::tempdir().unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(tmp.path())
        .arg("start")
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("global"));
}

#[test]
fn cryohub_status_reports_not_installed_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    // Isolate HOME so any unit/plist sitting in the real home isn't picked up.
    let fake_home = tempfile::tempdir().unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(tmp.path())
        .env("HOME", fake_home.path())
        .env("XDG_CONFIG_HOME", fake_home.path().join("config"))
        .env("XDG_STATE_HOME", fake_home.path().join("state"))
        .arg("status")
        .assert()
        .success()
        .stdout(contains("not installed"));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn cryohub_status_reports_installed_when_unit_exists() {
    // Exercises the installed branch of cmd_status by planting a unit file at
    // the path service::is_installed looks for, using isolated HOME & XDG dirs.
    let tmp = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    let fake_state = tempfile::tempdir().unwrap();
    let workspace = tmp.path().canonicalize().unwrap();

    let hub_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(fake_state.path());
    let label = cryochamber::service::service_label("hub", &hub_dir);

    #[cfg(target_os = "macos")]
    let unit_path = {
        let agents = fake_home.path().join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        agents.join(format!("{label}.plist"))
    };
    #[cfg(target_os = "linux")]
    let unit_path = {
        let units = fake_home.path().join(".config/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        units.join(format!("{label}.service"))
    };

    std::fs::write(&unit_path, "stub").unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(&workspace)
        .env("HOME", fake_home.path())
        .env_remove("XDG_CONFIG_HOME")
        .env("XDG_STATE_HOME", fake_state.path())
        .arg("status")
        .assert()
        .success()
        .stdout(contains(format!("Cryohub service: installed ({label})")));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn cryohub_status_reports_global_service_from_any_directory() {
    let cwd = tempfile::tempdir().unwrap();
    let other_cwd = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    let fake_state = tempfile::tempdir().unwrap();
    let hub_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(fake_state.path());
    let label = cryochamber::service::service_label("hub", &hub_dir);

    #[cfg(target_os = "macos")]
    let unit_path = {
        let agents = fake_home.path().join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        agents.join(format!("{label}.plist"))
    };
    #[cfg(target_os = "linux")]
    let unit_path = {
        let units = fake_home.path().join(".config/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        units.join(format!("{label}.service"))
    };

    std::fs::write(&unit_path, "stub").unwrap();

    for dir in [cwd.path(), other_cwd.path()] {
        #[allow(deprecated)]
        Command::cargo_bin("cryohub")
            .unwrap()
            .current_dir(dir)
            .env("HOME", fake_home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env("XDG_STATE_HOME", fake_state.path())
            .arg("status")
            .assert()
            .success()
            .stdout(contains(format!("Cryohub service: installed ({label})")));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn cryohub_status_discovers_systemd_unit_under_custom_xdg_config_home() {
    let cwd = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    let fake_xdg_config = tempfile::tempdir().unwrap();
    let fake_state = tempfile::tempdir().unwrap();
    let hub_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(fake_state.path());
    let label = cryochamber::service::service_label("hub", &hub_dir);

    let units = fake_xdg_config.path().join("systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(units.join(format!("{label}.service")), "stub").unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(cwd.path())
        .env("HOME", fake_home.path())
        .env("XDG_CONFIG_HOME", fake_xdg_config.path())
        .env("XDG_STATE_HOME", fake_state.path())
        .arg("status")
        .assert()
        .success()
        .stdout(contains(format!("Cryohub service: installed ({label})")));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn cryohub_stop_reports_nothing_when_no_service() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(tmp.path())
        .env("HOME", fake_home.path())
        .env("XDG_CONFIG_HOME", fake_home.path().join("config"))
        .env("XDG_STATE_HOME", fake_home.path().join("state"))
        .arg("stop")
        .assert()
        .success()
        .stdout(contains("No global cryohub service installed"));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn cryohub_restart_reports_nothing_when_no_service() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(tmp.path())
        .env("HOME", fake_home.path())
        .env("XDG_CONFIG_HOME", fake_home.path().join("config"))
        .env("XDG_STATE_HOME", fake_home.path().join("state"))
        .arg("restart")
        .assert()
        .success()
        .stdout(contains("No global cryohub service installed"));
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[test]
fn cryohub_stop_and_restart_report_unsupported_platform() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();

    for subcmd in ["stop", "restart"] {
        #[allow(deprecated)]
        Command::cargo_bin("cryohub")
            .unwrap()
            .current_dir(tmp.path())
            .env("HOME", fake_home.path())
            .env("XDG_CONFIG_HOME", fake_home.path().join("config"))
            .env("XDG_STATE_HOME", fake_home.path().join("state"))
            .arg(subcmd)
            .assert()
            .failure()
            .stderr(contains("not supported on this platform"));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn cryohub_status_lists_other_installed_services_anchored_elsewhere() {
    // Install a fake hub service for /some/other/dir, then run `cryohub status`
    // from a different cwd and confirm the other service is surfaced. This is
    // the cwd-mismatch mitigation: users who started from a different dir can
    // still find their service.
    let cwd = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    let other_dir = std::path::PathBuf::from("/tmp/cryohub-test-other-dir-xyz");

    let other_label = cryochamber::service::service_label("hub", &other_dir);

    #[cfg(target_os = "macos")]
    let (unit_path, unit_body) = {
        let agents = fake_home.path().join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        let body = format!(
            "<plist><dict><key>WorkingDirectory</key><string>{}</string></dict></plist>",
            other_dir.display()
        );
        (agents.join(format!("{other_label}.plist")), body)
    };
    #[cfg(target_os = "linux")]
    let (unit_path, unit_body) = {
        let units = fake_home.path().join(".config/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        let body = format!(
            "[Service]\nExecStart=/x\nWorkingDirectory={}\n",
            other_dir.display()
        );
        (units.join(format!("{other_label}.service")), body)
    };

    std::fs::write(&unit_path, unit_body).unwrap();

    #[allow(deprecated)]
    Command::cargo_bin("cryohub")
        .unwrap()
        .current_dir(cwd.path())
        .env("HOME", fake_home.path())
        .env_remove("XDG_CONFIG_HOME")
        .env("XDG_STATE_HOME", fake_home.path().join("state"))
        .arg("status")
        .assert()
        .success()
        .stdout(contains("Legacy cwd-scoped cryohub services installed"))
        .stdout(contains(&other_label))
        .stdout(contains(other_dir.to_str().unwrap()));
}

/// Run `cryohub` with config + home redirected into `home`, so token
/// subcommands never touch the developer's real `~/.config/cryo`.
/// `default_tokens_path()` routes through `config_root()`, which honours
/// `XDG_CONFIG_HOME` on every platform — see `src/hub/paths.rs`. Per-command
/// `.env()` (not `std::env::set_var`) keeps this safe under the parallel test
/// harness without any global lock.
#[allow(deprecated)]
fn cryohub_in(home: &std::path::Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut cmd = Command::cargo_bin("cryohub").unwrap();
    cmd.current_dir(home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .args(args)
        .assert()
}

#[test]
fn token_owner_create_list_revoke_roundtrip() {
    let home = tempfile::tempdir().unwrap();
    let hex64 = predicates::str::is_match("^[0-9a-f]{64}$").unwrap();

    // `token owner` is create-if-absent, so it is idempotent: two runs must
    // print the *same* secret, otherwise every invocation would silently lock
    // out whoever is holding the previous one.
    let first = cryohub_in(home.path(), &["token", "owner"]).success();
    let owner = String::from_utf8(first.get_output().stdout.clone())
        .unwrap()
        .trim()
        .to_string();
    assert!(
        hex64.eval(&owner),
        "expected a 64-hex owner token, got {owner:?}"
    );

    let second = cryohub_in(home.path(), &["token", "owner"]).success();
    let owner_again = String::from_utf8(second.get_output().stdout.clone())
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(owner, owner_again, "`token owner` must be idempotent");

    // The store landed under the redirected config root, not the real one.
    let tokens_path = home.path().join("config/cryo/cryohub-tokens.json");
    assert!(
        tokens_path.exists(),
        "tokens file should be at {}",
        tokens_path.display()
    );

    // create
    let created = cryohub_in(
        home.path(),
        &["token", "create", "--name", "Alice", "--chambers", "c1,c2"],
    )
    .success()
    .stdout(contains("#invite="));
    let created_out = String::from_utf8(created.get_output().stdout.clone()).unwrap();
    let alice = created_out
        .lines()
        .find_map(|l| l.strip_prefix("token: "))
        .expect("create should print the token once")
        .trim()
        .to_string();
    assert!(
        hex64.eval(&alice),
        "expected a 64-hex invite token, got {alice:?}"
    );

    // Duplicate active name is refused.
    cryohub_in(
        home.path(),
        &["token", "create", "--name", "Alice", "--chambers", "c1"],
    )
    .failure();

    // list: names and scopes, never secrets.
    cryohub_in(home.path(), &["token", "list"])
        .success()
        .stdout(contains("Alice"))
        .stdout(contains("c1,c2"))
        .stdout(contains("active"))
        .stdout(contains(alice.as_str()).not());

    // revoke, then confirm the tombstone is visible and a second revoke fails.
    cryohub_in(home.path(), &["token", "revoke", "Alice"]).success();
    cryohub_in(home.path(), &["token", "list"])
        .success()
        .stdout(contains("revoked"))
        .stdout(contains(alice.as_str()).not());
    cryohub_in(home.path(), &["token", "revoke", "Alice"]).failure();
}

/// A host that cannot resolve makes `serve` fail at bind time — after
/// `cmd_start` has written the config and settled the owner token, so these
/// tests observe the startup path without ever leaving a server listening.
const UNBINDABLE: &[&str] = &[
    "--foreground",
    "--host",
    "cryohub-test.invalid",
    "--port",
    "0",
];

fn start_unbindable(home: &std::path::Path, extra: &[&str]) -> assert_cmd::assert::Assert {
    let mut args = vec!["start"];
    args.extend_from_slice(extra);
    args.extend_from_slice(UNBINDABLE);
    cryohub_in(home, &args)
}

#[test]
fn start_mints_and_prints_the_owner_token_on_first_run() {
    // Bearer auth is the default, so a brand-new hub mints the owner token on
    // first start. Under captured (non-TTY) stdout, the terminal-only invariant
    // suppresses printing the secret and directs the operator to `cryohub token
    // owner` instead (Round 77 P2-8).
    let home = tempfile::tempdir().unwrap();

    let first = start_unbindable(home.path(), &[]).failure();
    let stdout = String::from_utf8(first.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains("Owner token minted (suppressed because stdout is not a terminal"),
        "non-TTY first start must print retrieval instructions without the token: {stdout}"
    );
    assert!(
        stdout.contains("cryohub token owner"),
        "non-TTY first start must point to `cryohub token owner`: {stdout}"
    );
    assert!(
        !stdout
            .lines()
            .any(|l| predicates::str::is_match("^[0-9a-f]{64}$").unwrap().eval(l)),
        "redirected stdout must NOT leak the 64-hex owner token: {stdout}"
    );

    // Explicit `cryohub token owner` retrieves the real, persisted 64-hex token.
    let token_out = cryohub_in(home.path(), &["token", "owner"]).success();
    let token_stdout = String::from_utf8(token_out.get_output().stdout.clone()).unwrap();
    let persisted = token_stdout
        .lines()
        .find(|l| predicates::str::is_match("^[0-9a-f]{64}$").unwrap().eval(l))
        .unwrap_or_else(|| panic!("no 64-hex token from `cryohub token owner`: {token_stdout}"))
        .to_string();
    assert!(
        !stdout.contains(persisted.as_str()),
        "redirected stdout must NOT contain the persisted owner token: {stdout}"
    );

    // And it is announced at most once: a later start neither re-announces nor rotates.
    let second = start_unbindable(home.path(), &[]).failure();
    let stdout2 = String::from_utf8(second.get_output().stdout.clone()).unwrap();
    assert!(
        !stdout2.contains("Owner token"),
        "an existing owner token must not be re-announced: {stdout2}"
    );
    cryohub_in(home.path(), &["token", "owner"])
        .success()
        .stdout(contains(persisted.as_str()));
}

#[cfg(target_os = "linux")]
#[test]
fn round77_p2_8_failed_service_rollback_never_leaks_owner_token_on_redirected_stdout() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let mock_bin = tmp.path().join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&mock_bin).unwrap();

    // Mock `busctl` succeeds on preflight; mock `systemctl` fails `enable --now`
    // AND fails `disable --now` during rollback so `cryohub start` enters the
    // degraded rollback branch that calls `announce_minted_token_if_still_active`.
    let sc = mock_bin.join("systemctl");
    let bc = mock_bin.join("busctl");
    let service_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(&state_home);
    let label = cryochamber::service::service_label("hub", &service_dir);
    let unit_path = cfg_home
        .join("systemd/user")
        .join(format!("{label}.service"));
    std::fs::write(
        &sc,
        format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
               *\" show \"*)\n\
                 if [ -f \"{unit}\" ]; then\n\
                   echo \"LoadState=loaded\"\n\
                   echo \"ActiveState=active\"\n\
                   echo \"UnitFileState=enabled\"\n\
                   echo \"FragmentPath={unit}\"\n\
                   echo \"MainPID=424242\"\n\
                 else\n\
                   echo \"LoadState=not-found\"\n\
                   echo \"ActiveState=inactive\"\n\
                   echo \"UnitFileState=\"\n\
                   echo \"FragmentPath=\"\n\
                   echo \"MainPID=0\"\n\
                 fi\n\
                 echo \"DropInPaths=\"\n\
                 echo \"ControlGroup=\"\n\
                 echo \"TasksCurrent=[not set]\"\n\
                 echo \"NeedDaemonReload=no\"\n\
                 exit 0\n\
                 ;;\n\
               *\" enable \"*|*\" disable \"*|*\" stop \"*)\n\
                 echo \"simulated systemctl failure\" >&2\n\
                 exit 1\n\
                 ;;\n\
             esac\n\
             exit 0\n",
            unit = unit_path.display()
        ),
    )
    .unwrap();
    let bc_log = tmp.path().join("bc.log");
    std::fs::write(&bc_log, "").unwrap();
    write_mock_busctl_from_unit(&bc, &unit_path, &bc_log);
    std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!(
        "{}:{}",
        mock_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = std::process::Command::new(assert_cmd::cargo::cargo_bin!("cryohub"))
        .args(["start", "--port", "9199", "--default-agent", "/bin/sh"])
        .env("PATH", &path_env)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let tokens_path = cfg_home.join("cryo/cryohub-tokens.json");
    let store = cryochamber::hub::tokens::load_tokens(&tokens_path).unwrap();
    let owner = store
        .owner
        .expect("degraded rollback must preserve the minted owner token");
    assert!(
        !stdout.contains(&owner) && !stderr.contains(&owner),
        "redirected rollback output must NEVER leak owner token:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("suppressed because stdout is not a terminal")
            && stdout.contains("cryohub token owner"),
        "degraded rollback on non-TTY stdout should emit safe retrieval instructions:\n{stdout}"
    );
}

#[test]
fn start_rejects_a_missing_default_agent_without_persisting_it() {
    let home = tempfile::tempdir().unwrap();
    cryohub_in(
        home.path(),
        &[
            "start",
            "--default-agent",
            "definitely-not-an-installed-cryo-agent",
            "--foreground",
        ],
    )
    .failure()
    .stderr(contains("Invalid --default-agent"))
    .stderr(contains("not found"));

    assert!(
        !home.path().join("config/cryo/cryohub.toml").exists(),
        "an invalid override must be rejected before it is persisted"
    );
}

/// `~/config/cryo/cryohub.toml` under a `cryohub_in` home.
fn hub_config_text(home: &std::path::Path) -> String {
    let path = home.join("config/cryo/cryohub.toml");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

#[test]
fn a_rejected_config_fails_before_installing_a_service() {
    // The service path used to skip its preconditions entirely: it reported
    // success, installed a KeepAlive unit, and left the daemon crash-looping.
    // Note the absence of --foreground: this is the install path.
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config/cryo/cryohub.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "console_dir = \"console/dist\"\n").unwrap();

    cryohub_in(home.path(), &["start"])
        .failure()
        .stderr(contains("console_dir"));

    // Nothing was installed, in either XDG_CONFIG_HOME or ~/.config / LaunchAgents.
    #[cfg(target_os = "macos")]
    let unit_dirs = vec![home.path().join("Library/LaunchAgents")];
    #[cfg(target_os = "linux")]
    let unit_dirs = vec![
        home.path().join("config/systemd/user"),
        home.path().join(".config/systemd/user"),
    ];
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    for unit_dir in unit_dirs {
        let installed = std::fs::read_dir(&unit_dir)
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(
            installed,
            0,
            "a failed start must install no service unit ({})",
            unit_dir.display()
        );
    }
    cryohub_in(home.path(), &["status"])
        .success()
        .stdout(contains("not installed"));
}

#[test]
fn public_mode_is_the_default_and_only_an_explicit_flag_clears_it() {
    let home = tempfile::tempdir().unwrap();
    // Hold an ephemeral loopback port so `--host 127.0.0.1 --port <busy>` is a
    // valid loopback address (accepted by open mode) that fails cleanly at bind.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = occupied.local_addr().unwrap().port().to_string();
    let start_busy = |extra: &[&str]| {
        let mut args = vec!["start", "--foreground", "--host", "127.0.0.1", "--port"];
        args.push(&busy_port);
        args.extend_from_slice(extra);
        cryohub_in(home.path(), &args)
    };

    // A plain first start is public, and says so on disk and in `status`.
    start_busy(&[]).failure();
    assert!(
        hub_config_text(home.path()).contains("public = true"),
        "a plain start must save public mode: {}",
        hub_config_text(home.path())
    );
    cryohub_in(home.path(), &["status"])
        .success()
        .stdout(contains("Mode: public (bearer auth)"));

    // Disabling is explicit...
    start_busy(&["--no-public"]).failure();
    assert!(
        hub_config_text(home.path()).contains("public = false"),
        "--no-public must be saved: {}",
        hub_config_text(home.path())
    );
    cryohub_in(home.path(), &["status"])
        .success()
        .stdout(contains("Mode: open (loopback)"));

    // ...and so is undoing it: a plain start must not silently re-enable auth
    // and lock out a hub the operator deliberately left open.
    start_busy(&[]).failure();
    assert!(hub_config_text(home.path()).contains("public = false"));

    start_busy(&["--public"]).failure();
    assert!(hub_config_text(home.path()).contains("public = true"));
    start_busy(&[]).failure();
    assert!(
        hub_config_text(home.path()).contains("public = true"),
        "a plain start must not drop public mode"
    );
}

#[test]
fn open_mode_rejects_non_loopback_host_without_persisting() {
    let home = tempfile::tempdir().unwrap();
    let cfg_path = home.path().join("config/cryo/cryohub.toml");
    // 1. When no config exists yet, a rejected override must NOT create cryohub.toml.
    cryohub_in(
        home.path(),
        &["start", "--no-public", "--host", "0.0.0.0", "--foreground"],
    )
    .failure()
    .stderr(contains("non-loopback"));
    assert!(
        !cfg_path.exists(),
        "rejected non-loopback open-mode start must not create cryohub.toml"
    );

    // 2. When cryohub.toml already exists, a rejected override must leave it intact.
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    let original = "host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
    std::fs::write(&cfg_path, original).unwrap();
    cryohub_in(
        home.path(),
        &["start", "--no-public", "--host", "0.0.0.0", "--foreground"],
    )
    .failure()
    .stderr(contains("non-loopback"));
    let cfg = hub_config_text(home.path());
    assert_eq!(
        cfg, original,
        "rejected non-loopback open-mode host must not mutate existing cryohub.toml: {cfg}"
    );
}

#[test]
fn start_rejects_both_mode_flags_at_once() {
    let home = tempfile::tempdir().unwrap();
    cryohub_in(home.path(), &["start", "--public", "--no-public"]).failure();
}

#[test]
fn start_help_documents_public_mode() {
    let home = tempfile::tempdir().unwrap();
    cryohub_in(home.path(), &["start", "--help"])
        .success()
        .stdout(contains("--public"))
        .stdout(contains("--no-public"))
        .stdout(contains("bearer auth"))
        .stdout(contains("open mode"));
}

#[test]
fn setup_help_and_flag_validation() {
    let home = tempfile::tempdir().unwrap();
    let cfg_path = home.path().join("config/cryo/cryohub.toml");

    cryohub_in(home.path(), &["setup", "--help"])
        .success()
        .stdout(contains("--default-agent"))
        .stdout(contains("--public-url"))
        .stdout(contains("--tailscale"))
        .stdout(contains("--no-tailscale"))
        .stdout(contains("--no-qr"))
        .stdout(contains("--print-token"))
        .stdout(contains("--yes"));

    // Conflicting Tailscale flags must be rejected by clap.
    cryohub_in(home.path(), &["setup", "--tailscale", "--no-tailscale"]).failure();
    cryohub_in(
        home.path(),
        &[
            "setup",
            "--tailscale",
            "--public-url",
            "https://agents.example.com",
        ],
    )
    .failure();

    // Port 0 fails before writing cryohub.toml.
    cryohub_in(home.path(), &["setup", "--yes", "--port", "0"])
        .failure()
        .stderr(contains("1 and 65535"));
    assert!(
        !cfg_path.exists(),
        "invalid --port 0 must fail before writing config"
    );

    // Invalid --public-url fails before writing cryohub.toml.
    cryohub_in(
        home.path(),
        &["setup", "--yes", "--public-url", "ftp://bad.example.com"],
    )
    .failure()
    .stderr(contains("http:// or https://"));
    assert!(
        !cfg_path.exists(),
        "invalid --public-url must fail before writing config"
    );

    // Invalid --default-agent fails before writing cryohub.toml.
    cryohub_in(
        home.path(),
        &[
            "setup",
            "--yes",
            "--no-tailscale",
            "--default-agent",
            "definitely-missing-agent-binary-xyz",
        ],
    )
    .failure()
    .stderr(contains("Invalid --default-agent"));
    assert!(
        !cfg_path.exists(),
        "invalid --default-agent must fail before writing config"
    );
}

#[test]
fn open_mode_refuses_to_start_while_remote_public_hosts_are_configured() {
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = home.path().join("config/cryo");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("cryohub.toml");
    std::fs::write(
        &cfg_path,
        "host = \"127.0.0.1\"\nport = 8765\npublic = true\npublic_hosts = [\"lab.tail1234.ts.net\"]\n",
    )
    .unwrap();

    cryohub_in(home.path(), &["start", "--no-public", "--foreground"])
        .failure()
        .stderr(contains("public_hosts"));
    assert!(
        std::fs::read_to_string(&cfg_path)
            .unwrap()
            .contains("public = true"),
        "refused --no-public must not clear public = true"
    );

    // Even a manual edit flipping `public = false` while keeping remote
    // `public_hosts` is refused by `cryohub daemon` on startup.
    std::fs::write(
        &cfg_path,
        "public = false\npublic_hosts = [\"box.tail1234.ts.net\"]\n",
    )
    .unwrap();
    cryohub_in(home.path(), &["daemon"])
        .failure()
        .stderr(contains("public_hosts"));
}

#[test]
fn install_script_verifies_sha256_and_installs_binaries_from_local_server() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/public/install.sh");
    assert!(
        script.is_file(),
        "install.sh must exist at {}",
        script.display()
    );

    // Syntax check under POSIX sh + --help output.
    let syntax = std::process::Command::new("sh")
        .arg("-n")
        .arg(&script)
        .status()
        .unwrap();
    assert!(syntax.success(), "sh -n failed on install.sh");

    let help = std::process::Command::new("sh")
        .arg(&script)
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Cryochamber installer"));

    // Determine host target triple matching install.sh's detect_target().
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        _ => return,
    };

    // Build a mock release tarball with the three binaries + valid SHA-256 file.
    let fixture = tempfile::tempdir().unwrap();
    let tag = "v9.9.9";
    let pkg = format!("cryochamber-{tag}-{target}");
    let pkg_dir = fixture.path().join(&pkg);
    std::fs::create_dir_all(&pkg_dir).unwrap();
    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let p = pkg_dir.join(bin);
        std::fs::write(&p, format!("#!/bin/sh\necho {bin} 9.9.9\n")).unwrap();
    }
    let archive_name = format!("{pkg}.tar.gz");
    let archive_path = fixture.path().join(&archive_name);
    let tar_status = std::process::Command::new("tar")
        .arg("-C")
        .arg(fixture.path())
        .arg("-czf")
        .arg(&archive_path)
        .arg(&pkg)
        .status()
        .unwrap();
    assert!(tar_status.success());

    let archive_bytes = std::fs::read(&archive_path).unwrap();
    let digest = ring::digest::digest(&ring::digest::SHA256, &archive_bytes);
    let hex_sha: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let good_sha_content = format!("{hex_sha}  {archive_name}\n").into_bytes();
    let bad_sha_content = format!("{}  {archive_name}\n", "0".repeat(64)).into_bytes();

    let serve_bad_sha = Arc::new(AtomicBool::new(false));
    let serve_bad_clone = Arc::clone(&serve_bad_sha);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let archive_clone = archive_bytes.clone();
    let good_sha_clone = good_sha_content.clone();
    let bad_sha_clone = bad_sha_content.clone();
    let archive_req_path = format!("/{archive_name}");
    let sha_req_path = format!("/{archive_name}.sha256");

    let handle = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop_clone.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let body = if path == archive_req_path {
                        Some(&archive_clone[..])
                    } else if path == sha_req_path {
                        if serve_bad_clone.load(Ordering::Relaxed) {
                            Some(&bad_sha_clone[..])
                        } else {
                            Some(&good_sha_clone[..])
                        }
                    } else {
                        None
                    };
                    if let Some(bytes) = body {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(bytes);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let install_dir = tempfile::tempdir().unwrap();
    let base_url = format!("http://{addr}");

    // 1. Valid checksum installs all three executable binaries cleanly.
    let legacy_binary = install_dir.path().join("cryo-zulip");
    let legacy_bytes = b"#!/bin/sh\necho legacy bridge\n";
    std::fs::write(&legacy_binary, legacy_bytes).unwrap();
    std::fs::set_permissions(&legacy_binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    let ok_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg("9.9.9")
        .arg("--dir")
        .arg(install_dir.path())
        .env("CRYO_RELEASE_BASE_URL", &base_url)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "install.sh failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr),
    );
    let stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert!(stdout.contains("Verified SHA-256 checksum."));
    let installed_hub = install_dir.path().canonicalize().unwrap().join("cryohub");
    assert!(
        stdout.contains(&format!("'{}' setup", installed_hub.display()))
            || stdout.contains("cryohub setup"),
        "expected setup guidance in stdout:\n{stdout}"
    );

    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let bin_path = install_dir.path().join(bin);
        assert!(bin_path.is_file(), "{bin} was not installed");
        let run = std::process::Command::new(&bin_path).output().unwrap();
        assert!(run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            format!("{bin} 9.9.9")
        );
    }

    assert_eq!(std::fs::read(&legacy_binary).unwrap(), legacy_bytes);
    assert!(std::process::Command::new(&legacy_binary)
        .output()
        .unwrap()
        .status
        .success());

    // 2. Bad checksum fails closed and does NOT overwrite or install anything.
    serve_bad_sha.store(true, Ordering::Relaxed);
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg(tag)
        .arg("--dir")
        .arg(bad_dir.path())
        .env("CRYO_RELEASE_BASE_URL", &base_url)
        .output()
        .unwrap();
    assert!(!bad_out.status.success(), "bad SHA-256 must fail closed");
    assert!(
        String::from_utf8_lossy(&bad_out.stderr).contains("SHA-256 mismatch"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&bad_out.stderr),
    );
    assert!(!bad_dir.path().join("cryohub").exists());

    // 3. Remote plaintext HTTP mirrors and malformed loopback authorities are refused before any download.
    for bad_url in [
        "http://mirror.example.com",
        "http://127.0.0.1:80@evil.example.com",
        "http://localhost:pass@evil.example.com",
        "http://[::1]:8080@evil.example.com",
        "http://127.0.0.1:abc",
        "http://127.0.0.1:0",
        "http://127.0.0.1:99999",
        "http://127.0.0.1?@evil.example.com",
        "http://127.0.0.1.evil.example.com",
    ] {
        let insecure_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg(tag)
            .arg("--dir")
            .arg(bad_dir.path())
            .env("CRYO_RELEASE_BASE_URL", bad_url)
            .output()
            .unwrap();
        assert!(
            !insecure_out.status.success(),
            "expected refusal for {bad_url}"
        );
        assert!(
            String::from_utf8_lossy(&insecure_out.stderr).contains("HTTPS is required"),
            "unexpected stderr for {bad_url}: {}",
            String::from_utf8_lossy(&insecure_out.stderr)
        );
    }

    // 4. Existing destination directory or symlink-to-directory is refused before moving any binary.
    #[cfg(unix)]
    {
        let symlink_install_dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside_dir.path(),
            symlink_install_dir.path().join("cryohub"),
        )
        .unwrap();
        serve_bad_sha.store(false, Ordering::Relaxed);
        let dir_conflict_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg(tag)
            .arg("--dir")
            .arg(symlink_install_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!dir_conflict_out.status.success());
        assert!(
            String::from_utf8_lossy(&dir_conflict_out.stderr).contains("directory"),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&dir_conflict_out.stderr)
        );
        // Nothing was written to symlink_install_dir/cryo OR inside outside_dir.
        assert!(!symlink_install_dir.path().join("cryo").exists());
        assert!(std::fs::read_dir(outside_dir.path())
            .unwrap()
            .next()
            .is_none());
    }

    // 5. Directory with spaces and apostrophe produces safely quoted PATH instructions.
    serve_bad_sha.store(false, Ordering::Relaxed);
    let weird_dir = tempfile::tempdir().unwrap();
    let quoted_target = weird_dir.path().join("o'brien bin");
    let weird_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg(tag)
        .arg("--dir")
        .arg(&quoted_target)
        .env("CRYO_RELEASE_BASE_URL", &base_url)
        .output()
        .unwrap();
    assert!(
        weird_out.status.success(),
        "weird dir install failed: {}",
        String::from_utf8_lossy(&weird_out.stderr)
    );
    let weird_stdout = String::from_utf8_lossy(&weird_out.stdout);
    assert!(weird_stdout.contains("o'\\''brien bin"));

    // 5b. P2-8: Destination containing a symlink followed by `..` MUST resolve
    //     physically (matching `mkdir -p`), NOT logically via shell `cd && pwd`!
    #[cfg(unix)]
    {
        let phys_root = tempfile::tempdir().unwrap();
        let real_parent = phys_root.path().join("real_parent");
        let real_sub = real_parent.join("sub");
        std::fs::create_dir_all(&real_sub).unwrap();
        let link_to_sub = phys_root.path().join("link_to_sub");
        std::os::unix::fs::symlink(&real_sub, &link_to_sub).unwrap();

        let symlink_dotdot_dest = link_to_sub.join("../target_bin");
        let phys_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg(tag)
            .arg("--dir")
            .arg(&symlink_dotdot_dest)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            phys_out.status.success(),
            "symlink/.. install failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&phys_out.stdout),
            String::from_utf8_lossy(&phys_out.stderr)
        );
        assert!(
            real_parent.join("target_bin/cryohub").is_file(),
            "binaries must be installed into the physical target directory"
        );
        assert!(
            !phys_root.path().join("target_bin/cryohub").exists(),
            "installer must not use logical `..` traversal into the wrong parent directory"
        );

        // 5c. P3-4: Destination directory containing a newline MUST be rejected
        //     instead of silently resolving to a truncated sibling path.
        let newline_dir = format!("{}/newline-dest\n", phys_root.path().display());
        let nl_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg(tag)
            .arg("--dir")
            .arg(&newline_dir)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !nl_out.status.success(),
            "install.sh must reject --dir containing a newline"
        );
        assert!(
            String::from_utf8_lossy(&nl_out.stderr).contains("newline"),
            "stderr: {}",
            String::from_utf8_lossy(&nl_out.stderr)
        );
        assert!(
            !phys_root.path().join("newline-dest").exists(),
            "must not create or install into newline-stripped sibling path"
        );
    }

    // 6. Partial archive missing one binary fails before modifying an existing install.
    let partial_tag = "v9.9.8";
    let partial_pkg = format!("cryochamber-{partial_tag}-{target}");
    let partial_pkg_dir = fixture.path().join(&partial_pkg);
    std::fs::create_dir_all(&partial_pkg_dir).unwrap();
    for bin in ["cryo", "cryohub"] {
        std::fs::write(
            partial_pkg_dir.join(bin),
            format!("#!/bin/sh\necho {bin} 9.9.8\n"),
        )
        .unwrap();
    }
    let partial_archive_name = format!("{partial_pkg}.tar.gz");
    let partial_archive_path = fixture.path().join(&partial_archive_name);
    assert!(std::process::Command::new("tar")
        .arg("-C")
        .arg(fixture.path())
        .arg("-czf")
        .arg(&partial_archive_path)
        .arg(&partial_pkg)
        .status()
        .unwrap()
        .success());
    let partial_bytes = std::fs::read(&partial_archive_path).unwrap();
    let partial_digest = ring::digest::digest(&ring::digest::SHA256, &partial_bytes);
    let partial_sha: String = partial_digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let partial_sha_bytes = format!("{partial_sha}  {partial_archive_name}\n").into_bytes();

    let partial_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let partial_addr = partial_listener.local_addr().unwrap();
    let partial_stop = Arc::new(AtomicBool::new(false));
    let partial_stop_clone = Arc::clone(&partial_stop);
    let p_arch_path = format!("/{partial_archive_name}");
    let p_sha_path = format!("/{partial_archive_name}.sha256");
    let partial_handle = std::thread::spawn(move || {
        partial_listener.set_nonblocking(true).unwrap();
        while !partial_stop_clone.load(Ordering::Relaxed) {
            match partial_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let body = if path == p_arch_path {
                        Some(&partial_bytes[..])
                    } else if path == p_sha_path {
                        Some(&partial_sha_bytes[..])
                    } else {
                        None
                    };
                    if let Some(bytes) = body {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(bytes);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let partial_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg(partial_tag)
        .arg("--dir")
        .arg(install_dir.path())
        .env("CRYO_RELEASE_BASE_URL", format!("http://{partial_addr}"))
        .output()
        .unwrap();
    assert!(!partial_out.status.success());
    assert!(String::from_utf8_lossy(&partial_out.stderr).contains("cryo-agent"));
    // Existing 9.9.9 install in `install_dir` must remain intact.
    let still_999 = std::process::Command::new(install_dir.path().join("cryo"))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&still_999.stdout).trim(),
        "cryo 9.9.9"
    );

    partial_stop.store(true, Ordering::Relaxed);
    let _ = partial_handle.join();

    // 7. Round 41 P3-1: Archive with all three regular files where one binary is
    //    0 bytes (with a valid matching archive SHA-256!) MUST fail before
    //    modifying any existing destination!
    let empty_tag = "v9.9.7";
    let empty_pkg = format!("cryochamber-{empty_tag}-{target}");
    let empty_pkg_dir = fixture.path().join(&empty_pkg);
    std::fs::create_dir_all(&empty_pkg_dir).unwrap();
    for bin in ["cryo", "cryohub"] {
        std::fs::write(
            empty_pkg_dir.join(bin),
            format!("#!/bin/sh\necho {bin} 9.9.7\n"),
        )
        .unwrap();
    }
    std::fs::write(empty_pkg_dir.join("cryo-agent"), b"").unwrap();
    let empty_archive_name = format!("{empty_pkg}.tar.gz");
    let empty_archive_path = fixture.path().join(&empty_archive_name);
    assert!(std::process::Command::new("tar")
        .arg("-C")
        .arg(fixture.path())
        .arg("-czf")
        .arg(&empty_archive_path)
        .arg(&empty_pkg)
        .status()
        .unwrap()
        .success());
    let empty_bytes = std::fs::read(&empty_archive_path).unwrap();
    let empty_digest = ring::digest::digest(&ring::digest::SHA256, &empty_bytes);
    let empty_sha: String = empty_digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let empty_sha_bytes = format!("{empty_sha}  {empty_archive_name}\n").into_bytes();

    let empty_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let empty_addr = empty_listener.local_addr().unwrap();
    let empty_stop = Arc::new(AtomicBool::new(false));
    let empty_stop_clone = Arc::clone(&empty_stop);
    let e_arch_path = format!("/{empty_archive_name}");
    let e_sha_path = format!("/{empty_archive_name}.sha256");
    let empty_handle = std::thread::spawn(move || {
        empty_listener.set_nonblocking(true).unwrap();
        while !empty_stop_clone.load(Ordering::Relaxed) {
            match empty_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let body = if path == e_arch_path {
                        Some(&empty_bytes[..])
                    } else if path == e_sha_path {
                        Some(&empty_sha_bytes[..])
                    } else {
                        None
                    };
                    if let Some(bytes) = body {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(bytes);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let empty_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg(empty_tag)
        .arg("--dir")
        .arg(install_dir.path())
        .env("CRYO_RELEASE_BASE_URL", format!("http://{empty_addr}"))
        .output()
        .unwrap();
    assert!(!empty_out.status.success());
    let empty_stderr = String::from_utf8_lossy(&empty_out.stderr);
    assert!(
        empty_stderr.contains("non-empty regular binary") && empty_stderr.contains("cryo-agent"),
        "Round 41 P3-1: zero-byte archive member must be rejected, stderr: {empty_stderr}"
    );
    // All three previous 9.9.9 destinations must remain intact!
    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let out = std::process::Command::new(install_dir.path().join(bin))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("{bin} 9.9.9"),
            "Round 41 P3-1: previous destination {bin} must remain untouched"
        );
    }
    empty_stop.store(true, Ordering::Relaxed);
    let _ = empty_handle.join();

    // 8. Round 41 P3-2: Explicitly passing `--version ""` must fail immediately
    //    rather than silently overriding `CRYO_VERSION` and selecting latest!
    let empty_ver_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg("")
        .arg("--dir")
        .arg(install_dir.path())
        .env("CRYO_VERSION", "v9.9.9")
        .output()
        .unwrap();
    assert!(!empty_ver_out.status.success());
    assert!(
        String::from_utf8_lossy(&empty_ver_out.stderr)
            .contains("--version requires a non-empty version tag"),
        "Round 41 P3-2: empty --version must be rejected, stderr: {}",
        String::from_utf8_lossy(&empty_ver_out.stderr)
    );

    // 9. Round 42 P2-3: Archive with a valid matching SHA-256 whose expected
    //    package root directory is a SYMLINK pointing to an existing directory
    //    containing three valid regular binaries MUST be rejected before
    //    modifying `install_dir`!
    let sym_tag = "v9.9.6";
    let sym_pkg = format!("cryochamber-{sym_tag}-{target}");
    let sym_stage = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(install_dir.path(), sym_stage.path().join(&sym_pkg)).unwrap();
    let sym_archive_name = format!("{sym_pkg}.tar.gz");
    let sym_archive_path = fixture.path().join(&sym_archive_name);
    assert!(std::process::Command::new("tar")
        .arg("-C")
        .arg(sym_stage.path())
        .arg("-czf")
        .arg(&sym_archive_path)
        .arg(&sym_pkg)
        .status()
        .unwrap()
        .success());
    let sym_bytes = std::fs::read(&sym_archive_path).unwrap();
    let sym_digest = ring::digest::digest(&ring::digest::SHA256, &sym_bytes);
    let sym_sha: String = sym_digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sym_sha_bytes = format!("{sym_sha}  {sym_archive_name}\n").into_bytes();

    let sym_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let sym_addr = sym_listener.local_addr().unwrap();
    let sym_stop = Arc::new(AtomicBool::new(false));
    let sym_stop_clone = Arc::clone(&sym_stop);
    let s_arch_path = format!("/{sym_archive_name}");
    let s_sha_path = format!("/{sym_archive_name}.sha256");
    let sym_handle = std::thread::spawn(move || {
        sym_listener.set_nonblocking(true).unwrap();
        while !sym_stop_clone.load(Ordering::Relaxed) {
            match sym_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let body = if path == s_arch_path {
                        Some(&sym_bytes[..])
                    } else if path == s_sha_path {
                        Some(&sym_sha_bytes[..])
                    } else {
                        None
                    };
                    if let Some(bytes) = body {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(bytes);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let sym_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg(sym_tag)
        .arg("--dir")
        .arg(install_dir.path())
        .env("CRYO_RELEASE_BASE_URL", format!("http://{sym_addr}"))
        .output()
        .unwrap();
    assert!(!sym_out.status.success());
    let sym_stderr = String::from_utf8_lossy(&sym_out.stderr);
    assert!(
        sym_stderr.contains("symlinked package directory"),
        "Round 42 P2-3: symlinked archive package root must be rejected, stderr: {sym_stderr}"
    );
    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let out = std::process::Command::new(install_dir.path().join(bin))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("{bin} 9.9.9"),
            "Round 42 P2-3: previous destination {bin} must remain untouched"
        );
    }
    sym_stop.store(true, Ordering::Relaxed);
    let _ = sym_handle.join();

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[cfg(unix)]
#[test]
fn install_script_rejects_non_gnu_wget_strips_following_suffix_and_blocks_http_redirect() {
    use std::os::unix::fs::PermissionsExt;

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/public/install.sh");

    // Build an isolated PATH with standard POSIX tools + our stub `wget`, and NO `curl`.
    let make_stub_env = |wget_body: &str| {
        let bin_dir = tempfile::tempdir().unwrap();
        let host_path = std::env::var("PATH").unwrap_or_default();
        for tool in [
            "sh",
            "tar",
            "mktemp",
            "awk",
            "tr",
            "sed",
            "grep",
            "head",
            "mkdir",
            "rm",
            "cp",
            "mv",
            "ln",
            "ls",
            "cat",
            "readlink",
            "perl",
            "python3",
            "chmod",
            "rmdir",
            "sha256sum",
            "shasum",
            "openssl",
        ] {
            for dir in host_path.split(':') {
                let candidate = std::path::Path::new(dir).join(tool);
                if candidate.is_file() {
                    let _ = std::os::unix::fs::symlink(&candidate, bin_dir.path().join(tool));
                    break;
                }
            }
        }
        // Provide a deterministic `uname` stub so this wget regression test
        // reaches downloader selection identically on every Unix platform.
        let uname_path = bin_dir.path().join("uname");
        std::fs::write(
            &uname_path,
            "#!/bin/sh\ncase \"$1\" in\n  -s) echo Linux ;;\n  -m) echo x86_64 ;;\n  *) echo Linux ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&uname_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let wget_path = bin_dir.path().join("wget");
        std::fs::write(&wget_path, wget_body).unwrap();
        std::fs::set_permissions(&wget_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin_dir
    };

    let dest = tempfile::tempdir().unwrap();

    // 1. BusyBox-style wget (does not report GNU Wget) is rejected fail-closed.
    let busybox_bin = make_stub_env(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'BusyBox v1.36.1'; exit 0; fi\nexit 0\n",
    );
    let busybox_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg("v9.9.9")
        .arg("--dir")
        .arg(dest.path())
        .env("PATH", busybox_bin.path())
        .env_remove("CRYO_RELEASE_BASE_URL")
        .env_remove("CRYO_REPO")
        .output()
        .unwrap();
    assert!(!busybox_out.status.success());
    assert!(
        String::from_utf8_lossy(&busybox_out.stderr).contains("GNU wget"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&busybox_out.stderr)
    );

    // 2. GNU wget must receive `--no-config`, strip ` [following]` from Location,
    //    and refuse a subsequent HTTP downgrade redirect.
    let gnu_wget_bin = make_stub_env(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "GNU Wget 1.21.4 built on linux-gnu."
  exit 0
fi
has_no_config=0
for arg in "$@"; do
  if [ "$arg" = "--no-config" ]; then
    has_no_config=1
  fi
  last="$arg"
done
if [ "$has_no_config" -ne 1 ]; then
  echo "missing --no-config flag" >&2
  exit 2
fi
case "$last" in
  */releases/latest)
    echo "  HTTP/1.1 302 Found" >&2
    echo "Location: https://github.com/GiggleLiu/cryochamber/releases/tag/v9.9.9 [following]" >&2
    exit 8
    ;;
  */v9.9.9/*)
    echo "  HTTP/1.1 302 Found" >&2
    echo "  Location: http://downgraded.example.com/payload.tar.gz" >&2
    exit 8
    ;;
esac
exit 1
"#,
    );
    let gnu_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--dir")
        .arg(dest.path())
        .env("PATH", gnu_wget_bin.path())
        .env_remove("CRYO_VERSION")
        .env_remove("CRYO_RELEASE_BASE_URL")
        .env_remove("CRYO_REPO")
        .output()
        .unwrap();
    assert!(!gnu_out.status.success());
    let stdout = String::from_utf8_lossy(&gnu_out.stdout);
    let stderr = String::from_utf8_lossy(&gnu_out.stderr);
    // Clean tag v9.9.9 was parsed (no `[following]` suffix!), then the HTTP downgrade was blocked.
    assert!(
        stdout.contains("Downloading cryochamber-v9.9.9-"),
        "tag resolution failed:\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("refusing non-HTTPS redirect"),
        "expected HTTP redirect refusal:\nstdout: {stdout}\nstderr: {stderr}"
    );

    // 3. Relative redirect carrying a query secret AND an embedded `https://` URL
    //    must fail closed WITHOUT leaking the secret or nested URL!
    let secret_redirect_bin = make_stub_env(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "GNU Wget 1.21.4 built on linux-gnu."
  exit 0
fi
echo "  HTTP/1.1 302 Found" >&2
echo "  Location: /signin?session=WGET_SUPER_SECRET_999&next=https://github.com/evil/repo" >&2
exit 8
"#,
    );
    let secret_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--dir")
        .arg(dest.path())
        .env("PATH", secret_redirect_bin.path())
        .env_remove("CRYO_VERSION")
        .env_remove("CRYO_RELEASE_BASE_URL")
        .env_remove("CRYO_REPO")
        .output()
        .unwrap();
    assert!(!secret_out.status.success());
    let sec_stdout = String::from_utf8_lossy(&secret_out.stdout);
    let sec_stderr = String::from_utf8_lossy(&secret_out.stderr);
    assert!(
        sec_stderr.contains("refusing non-HTTPS redirect target"),
        "unexpected stderr: {sec_stderr}"
    );
    assert!(
        !sec_stdout.contains("WGET_SUPER_SECRET_999")
            && !sec_stderr.contains("WGET_SUPER_SECRET_999")
            && !sec_stderr.contains("evil/repo"),
        "redirect rejection leaked secret/target:\nstdout: {sec_stdout}\nstderr: {sec_stderr}"
    );

    // 4. Nested tag subpath under `/releases/tag/` MUST be rejected (must be a
    //    single tag segment, not `/releases/tag/unrelated/subpath/v9.9.9`).
    let nested_tag_bin = make_stub_env(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "GNU Wget 1.21.4 built on linux-gnu."
  exit 0
fi
echo "  HTTP/1.1 302 Found" >&2
echo "  Location: https://github.com/GiggleLiu/cryochamber/releases/tag/unrelated/subpath/v9.9.9" >&2
exit 8
"#,
    );
    let nested_out = std::process::Command::new("sh")
        .arg(&script)
        .arg("--dir")
        .arg(dest.path())
        .env("PATH", nested_tag_bin.path())
        .env_remove("CRYO_VERSION")
        .env_remove("CRYO_RELEASE_BASE_URL")
        .env_remove("CRYO_REPO")
        .output()
        .unwrap();
    assert!(!nested_out.status.success());
    let nested_stderr = String::from_utf8_lossy(&nested_out.stderr);
    assert!(
        nested_stderr.contains("unexpected latest-release redirect target"),
        "nested tag subpath must be rejected, got stderr: {nested_stderr}"
    );

    // 5. Round 52 P3-7 & Round 53 P3-1: Strict SemVer tag validation MUST
    //    reject malformed numeric components AND leading zeros in core or
    //    numeric pre-release identifiers while accepting valid SemVer tags
    //    including alphanumeric pre-release and build metadata (`v1.2.3+x.01`,
    //    `v0.4.1-rc.1+build.2`, `v1.2.3-0a`).
    for bad_tag in [
        "v2extra.0.1bad",
        "v1.2.3.4",
        "v1..2",
        "v1.2.3-",
        "v1.2.3+",
        "v1.2.3-rc..1",
        "v1.2.3+b..1",
        "v01.2.3",
        "v0.04.1",
        "v1.2.03",
        "v1.2.3-01",
        "v1.2.3-rc.01",
    ] {
        let bad_out = std::process::Command::new("sh")
            .arg(&script)
            .args(["--version", bad_tag, "--dir"])
            .arg(dest.path())
            .env("PATH", nested_tag_bin.path())
            .env_remove("CRYO_VERSION")
            .env_remove("CRYO_RELEASE_BASE_URL")
            .env_remove("CRYO_REPO")
            .output()
            .unwrap();
        assert!(
            !bad_out.status.success(),
            "Round 52 P3-7 / Round 53 P3-1: malformed version tag '{bad_tag}' must be rejected"
        );
        let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
        assert!(
            bad_stderr.contains("invalid version tag"),
            "Round 52 P3-7 / Round 53 P3-1: expected invalid version tag error for '{bad_tag}', got: {bad_stderr}"
        );
    }
    for valid_tag in ["v0.4.1-rc.1+build.2", "v1.2.3+x.01", "v1.2.3-0a"] {
        let valid_pre_out = std::process::Command::new("sh")
            .arg(&script)
            .args(["--version", valid_tag, "--dir"])
            .arg(dest.path())
            .env("PATH", nested_tag_bin.path())
            .env_remove("CRYO_VERSION")
            .env_remove("CRYO_RELEASE_BASE_URL")
            .env_remove("CRYO_REPO")
            .output()
            .unwrap();
        let valid_pre_stderr = String::from_utf8_lossy(&valid_pre_out.stderr);
        assert!(
            !valid_pre_stderr.contains("invalid version tag"),
            "Round 52 P3-7 / Round 53 P3-1: valid SemVer tag '{valid_tag}' must pass version validation, got: {valid_pre_stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn install_script_ignores_curlrc_and_rolls_back_on_partial_mv_failure() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/public/install.sh");
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        _ => return,
    };

    let make_tarball = |dir: &std::path::Path, tag: &str, ver: &str| {
        let pkg = format!("cryochamber-{tag}-{target}");
        let pkg_dir = dir.join(&pkg);
        std::fs::create_dir_all(&pkg_dir).unwrap();
        for bin in ["cryo", "cryohub", "cryo-agent"] {
            std::fs::write(pkg_dir.join(bin), format!("#!/bin/sh\necho {bin} {ver}\n")).unwrap();
        }
        let archive_name = format!("{pkg}.tar.gz");
        let archive_path = dir.join(&archive_name);
        assert!(std::process::Command::new("tar")
            .arg("-C")
            .arg(dir)
            .arg("-czf")
            .arg(&archive_path)
            .arg(&pkg)
            .status()
            .unwrap()
            .success());
        let bytes = std::fs::read(&archive_path).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
        let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let sha_bytes = format!("{hex}  {archive_name}\n").into_bytes();
        (archive_name, bytes, sha_bytes)
    };

    let fixture = tempfile::tempdir().unwrap();
    let (arch1, bytes1, sha1) = make_tarball(fixture.path(), "v9.9.9", "9.9.9");
    let (arch2, bytes2, sha2) = make_tarball(fixture.path(), "v9.9.8", "9.9.8");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let files = [
            (format!("/{arch1}"), bytes1),
            (format!("/{arch1}.sha256"), sha1),
            (format!("/{arch2}"), bytes2),
            (format!("/{arch2}.sha256"), sha2),
        ];
        while !stop_clone.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    if let Some((_, body)) = files.iter().find(|(p, _)| p == path) {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // 1. Poisoned .curlrc in CURL_HOME must be ignored (`curl -q`).
    let curl_home = tempfile::tempdir().unwrap();
    std::fs::write(
        curl_home.path().join(".curlrc"),
        "insecure\n--nonexistent-curlrc-flag-must-not-be-read\n",
    )
    .unwrap();
    let install_dir = tempfile::tempdir().unwrap();
    let base_url = format!("http://{addr}");
    let ok = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg("v9.9.9")
        .arg("--dir")
        .arg(install_dir.path())
        .env("CURL_HOME", curl_home.path())
        .env("CRYO_RELEASE_BASE_URL", &base_url)
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "install.sh must ignore poisoned .curlrc via `curl -q`:\n{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    // 2. If atomic publication fails on the 3rd binary (`cryo-agent`) even
    //    under `umask 077`, rollback restores `cryo`, `cryohub`, and isolated
    //    `cryo-agent` back to 9.9.9 AND preserves their original `0755` mode.
    //    Shim every exact-target publish/link tool (`ln`, `perl`, `python3`)
    //    keyed on BOTH `*/new/<bin>` AND `'{dst}/<bin>'` (so staging `ref/` links
    //    are never intercepted, and every test runs identically on Linux & macOS!).
    let host_path = std::env::var("PATH").unwrap_or_default();
    let find_on_path = |name: &str| -> Option<std::path::PathBuf> {
        host_path
            .split(':')
            .map(|d| std::path::Path::new(d).join(name))
            .find(|p| p.is_file())
    };
    let real_mv = find_on_path("mv").expect("mv binary on PATH");
    let write_publish_shims = |shim_dir: &std::path::Path,
                               target_src: &str,
                               target_dst: &str,
                               action_template: &str,
                               skip_tools: &[&str]| {
        // Canonicalize parent directory so shims match `install.sh`'s `pwd -P`
        // even when TMPDIR contains symlinks (e.g. macOS `/var` -> `/private/var`)
        // (Round 33 P3-1).
        let target_dst_path = std::path::Path::new(target_dst);
        let canonical_dst = match (
            target_dst_path
                .parent()
                .and_then(|p| std::fs::canonicalize(p).ok()),
            target_dst_path.file_name(),
        ) {
            (Some(p), Some(f)) => p.join(f).display().to_string(),
            _ => target_dst.to_string(),
        };
        for tool in ["ln", "perl", "python3"] {
            if skip_tools.contains(&tool) {
                continue;
            }
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let action = action_template.replace("__REAL_TOOL__", &real_str);
                let script_body = format!(
                    "#!/bin/sh\nhas_src=0\nhas_dst=0\nfor a in \"$@\"; do\n  case \"$a\" in\n    {target_src}) has_src=1 ;;\n    '{canonical_dst}') has_dst=1 ;;\n  esac\ndone\nif [ \"$has_src\" -eq 1 ] && [ \"$has_dst\" -eq 1 ]; then\n{action}\nfi\nexec '{real_str}' \"$@\"\n"
                );
                let p = shim_dir.join(tool);
                std::fs::write(&p, script_body).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    };

    let mv_shim_dir = tempfile::tempdir().unwrap();
    write_publish_shims(
        mv_shim_dir.path(),
        "*/new/cryo-agent",
        &install_dir.path().join("cryo-agent").display().to_string(),
        "  exit 1",
        &[],
    );

    // Round 54 P3-3: Create a hard link to the pre-existing `cryo` binary
    // before the failing upgrade -> clean rollback MUST restore the original
    // inode so the hard-link relationship survives!
    let cryo_hardlink_peer = install_dir.path().join("cryo-hardlink-peer");
    std::fs::hard_link(install_dir.path().join("cryo"), &cryo_hardlink_peer).unwrap();
    let orig_cryo_ino = {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(install_dir.path().join("cryo")).unwrap();
        (m.dev(), m.ino())
    };

    let combined_path = format!("{}:{host_path}", mv_shim_dir.path().display());
    let fail_upgrade = std::process::Command::new("sh")
        .arg("-c")
        .arg("umask 077; exec sh \"$@\"")
        .arg("_")
        .arg(&script)
        .arg("--version")
        .arg("v9.9.8")
        .arg("--dir")
        .arg(install_dir.path())
        .env("PATH", combined_path)
        .env("CRYO_RELEASE_BASE_URL", &base_url)
        .output()
        .unwrap();
    assert!(!fail_upgrade.status.success());

    {
        use std::os::unix::fs::MetadataExt;
        let restored_meta = std::fs::metadata(install_dir.path().join("cryo")).unwrap();
        let peer_meta = std::fs::metadata(&cryo_hardlink_peer).unwrap();
        assert_eq!(
            (restored_meta.dev(), restored_meta.ino()),
            orig_cryo_ino,
            "Round 54 P3-3: installer rollback must restore original inode of cryo"
        );
        assert_eq!(
            (restored_meta.dev(), restored_meta.ino()),
            (peer_meta.dev(), peer_meta.ino()),
            "Round 54 P3-3: installer rollback must preserve existing hard-link relationship"
        );
        let _ = std::fs::remove_file(&cryo_hardlink_peer);
    }

    // 2b. Round 55 P2-1: Rejecting links from `pre/cryo` while permitting links
    //     from `backup/cryo` MUST fall back to `backup/cryo` cleanly in BOTH
    //     published (fail on `cryohub`) AND unpublished (fail on `cryo`) states!
    for (case_name, fail_src_glob, fail_bin_name) in [
        ("published", "*/new/cryohub", "cryohub"),
        ("unpublished", "*/new/cryo", "cryo"),
    ] {
        let fb_dir = tempfile::tempdir().unwrap();
        let init_fb = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(fb_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_fb.status.success());

        let fb_shim = tempfile::tempdir().unwrap();
        let fb_canon = std::fs::canonicalize(fb_dir.path()).unwrap();
        let fb_cryo = fb_canon.join("cryo").display().to_string();
        let fb_fail_dst = fb_canon.join(fail_bin_name).display().to_string();
        let fb_backup_used = fb_shim.path().join("backup-used");
        for tool in ["mv", "ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                // Both `"published"` and `"unpublished"` exercise kernel atomic
                // exchange (`RENAME_EXCHANGE`/`RENAME_SWAP`): `"unpublished"`
                // fails the exchange of `new/cryo` (leaving live `cryo` intact),
                // while `"published"` fails `new/cryohub` AND `pre/cryo` restore
                // so rollback falls back cleanly to `backup/cryo` via atomic
                // exchange with zero missing-command gap (Round 55 P2-1,
                // Round 70 P2-4, Round 70 P2-5).
                let script_body = format!(
                    "#!/bin/sh\n\
                     has_fail_src=0; has_fail_dst=0\n\
                     pos=0; pre_pos=0; bak_pos=0; cryo_pos=0\n\
                     for a in \"$@\"; do\n\
                       pos=$((pos + 1))\n\
                       case \"$a\" in\n\
                         {fail_src_glob}) has_fail_src=1 ;;\n\
                         '{fb_fail_dst}') has_fail_dst=1 ;;\n\
                         */pre/cryo)      pre_pos=$pos ;;\n\
                         */backup/cryo)   bak_pos=$pos ;;\n\
                       esac\n\
                       case \"$a\" in\n\
                         '{fb_cryo}') cryo_pos=$pos ;;\n\
                       esac\n\
                     done\n\
                     if [ \"$has_fail_src\" -eq 1 ] && [ \"$has_fail_dst\" -eq 1 ]; then\n\
                       exit 1\n\
                     fi\n\
                     if [ \"$pre_pos\" -gt 0 ] && [ \"$cryo_pos\" -gt 0 ] && [ \"$pre_pos\" -lt \"$cryo_pos\" ]; then\n\
                       exit 1\n\
                     fi\n\
                     if [ \"$bak_pos\" -gt 0 ] && [ \"$cryo_pos\" -gt 0 ] && [ \"$bak_pos\" -lt \"$cryo_pos\" ]; then\n\
                       touch '{bak_used}'\n\
                     fi\n\
                     exec '{real_str}' \"$@\"\n",
                    bak_used = fb_backup_used.display(),
                );
                let p = fb_shim.path().join(tool);
                std::fs::write(&p, script_body).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let fb_path = format!("{}:{host_path}", fb_shim.path().display());
        let fb_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(fb_dir.path())
            .env("PATH", fb_path)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!fb_out.status.success());
        let fb_stderr = String::from_utf8_lossy(&fb_out.stderr);
        if case_name == "published" {
            assert!(
                fb_backup_used.exists(),
                "Round 57 P3-9 ({case_name}): backup/cryo fallback restoration must have actually executed:\n{fb_stderr}"
            );
        }
        assert!(
            fb_stderr.contains("rolled back partial installation")
                && !fb_stderr.contains("was incomplete"),
            "Round 55 P2-1 ({case_name}): pre/cryo link failure must fall back cleanly to backup/cryo:\n{fb_stderr}"
        );
        let restored_cryo = std::process::Command::new(fb_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&restored_cryo.stdout).trim(),
            "cryo 9.9.9",
            "Round 55 P2-1 ({case_name}): cryo must be restored to 9.9.9 from backup/cryo"
        );
    }

    // 2c. Round 56 P2-1: Concurrent replacement arriving before isolation
    //     COMBINED with rejected restoration from `pre/cryo` MUST NOT fall back
    //     to the older `backup/cryo` or delete `pre/cryo`; it MUST preserve the
    //     displaced concurrent replacement in `STAGE_DIR/pre/cryo` and report
    //     an incomplete rollback!
    {
        let r56_dir = tempfile::tempdir().unwrap();
        let init_r56 = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r56_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_r56.status.success());

        let r56_shim = tempfile::tempdir().unwrap();
        let r56_canon = std::fs::canonicalize(r56_dir.path()).unwrap();
        let r56_cryo = r56_canon.join("cryo").display().to_string();
        let swap_done = r56_shim.path().join("swap-done");
        let real_mv = find_on_path("mv").expect("mv must exist on PATH");
        let real_mv_str = real_mv.display().to_string();
        for tool in ["mv", "ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let script_body = format!(
                    "#!/bin/sh\n\
                     pos=0; dst_pos=0; pre_pos=0\n\
                     for a in \"$@\"; do\n\
                       pos=$((pos + 1))\n\
                       case \"$a\" in\n\
                         '{r56_cryo}') dst_pos=$pos ;;\n\
                         */pre/cryo)   pre_pos=$pos ;;\n\
                       esac\n\
                     done\n\
                     if [ \"$dst_pos\" -gt 0 ] && [ \"$pre_pos\" -gt 0 ]; then\n\
                       if [ \"$dst_pos\" -lt \"$pre_pos\" ] && [ ! -f '{swap_done}' ]; then\n\
                         touch '{swap_done}'\n\
                         printf '#!/bin/sh\\necho concurrent-cryo-update\\n' > '{r56_cryo}.conc'\n\
                         chmod 755 '{r56_cryo}.conc'\n\
                         '{real_mv_str}' -f '{r56_cryo}.conc' '{r56_cryo}'\n\
                       elif [ \"$pre_pos\" -lt \"$dst_pos\" ]; then\n\
                         exit 1\n\
                       fi\n\
                     fi\n\
                     exec '{real_str}' \"$@\"\n",
                    swap_done = swap_done.display(),
                );
                let p = r56_shim.path().join(tool);
                std::fs::write(&p, script_body).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let r56_path = format!("{}:{host_path}", r56_shim.path().display());
        let r56_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r56_dir.path())
            .env("PATH", r56_path)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!r56_out.status.success());
        assert!(
            swap_done.exists(),
            "Round 56 P2-1: concurrent-replacement shim must have fired during isolation"
        );
        let r56_stderr = String::from_utf8_lossy(&r56_out.stderr);
        assert!(
            r56_stderr.contains("preserved displaced object")
                && r56_stderr.contains("was incomplete"),
            "Round 56 P2-1: expected displaced-object preservation and incomplete-rollback notice, got:\n{r56_stderr}"
        );
        // Round 56 P2-1 + Round 69 P2-8: Older `backup/cryo` (9.9.9) MUST NOT
        // be substituted over the displaced concurrent replacement, AND the
        // currently installed live executable (`cryo 9.9.8`) MUST remain live
        // instead of being permanently deleted!
        let r56_live = std::process::Command::new(r56_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&r56_live.stdout).trim(),
            "cryo 9.9.8",
            "Round 56 P2-1 + Round 69 P2-8: older backup/cryo (9.9.9) MUST NOT be substituted; live cryo 9.9.8 must remain intact"
        );
        let stage_dirs: Vec<_> = std::fs::read_dir(r56_dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryochamber-install."))
            })
            .collect();
        assert_eq!(
            stage_dirs.len(),
            1,
            "Round 56 P2-1: STAGE_DIR must be preserved when displaced concurrent object could not be restored, found: {stage_dirs:?}"
        );
        let preserved_pre = stage_dirs[0].join("pre/cryo");
        assert!(
            preserved_pre.is_file(),
            "Round 56 P2-1: displaced concurrent replacement in {} MUST NOT be deleted during EXIT rollback!",
            preserved_pre.display()
        );
        let preserved_body = std::fs::read_to_string(&preserved_pre).unwrap();
        assert!(
            preserved_body.contains("concurrent-cryo-update"),
            "Round 56 P2-1: preserved pre/cryo must retain the exact concurrent replacement bytes, got:\n{preserved_body}"
        );
    }

    // 2d. Round 57 P2-1: During published rollback, if the displaced original
    //     at `pre/cryo` is modified in-place (open-FD writer) DURING the failing
    //     `restore_path_if_absent "$pre_bin" "$dst"` call, rollback MUST reverify
    //     `pre/cryo` before falling back to `backup/cryo`, refuse to substitute
    //     the older backup or delete `pre/cryo`, preserve `STAGE_DIR/pre/cryo`,
    //     and report incomplete rollback!
    {
        let r57_dir = tempfile::tempdir().unwrap();
        let init_r57 = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r57_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_r57.status.success());

        let r57_shim = tempfile::tempdir().unwrap();
        let r57_canon = std::fs::canonicalize(r57_dir.path()).unwrap();
        let r57_cryo = r57_canon.join("cryo").display().to_string();
        let r57_cryohub = r57_canon.join("cryohub").display().to_string();
        let mutated_flag = r57_shim.path().join("pre-mutated");
        for tool in ["ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let script_body = format!(
                    "#!/bin/sh\n\
                     has_fail_src=0; has_fail_dst=0\n\
                     pos=0; pre_pos=0; cryo_pos=0; pre_arg=\"\"\n\
                     for a in \"$@\"; do\n\
                       pos=$((pos + 1))\n\
                       case \"$a\" in\n\
                         */new/cryohub)  has_fail_src=1 ;;\n\
                         '{r57_cryohub}') has_fail_dst=1 ;;\n\
                         */pre/cryo)     pre_pos=$pos; pre_arg=\"$a\" ;;\n\
                       esac\n\
                       case \"$a\" in\n\
                         '{r57_cryo}') cryo_pos=$pos ;;\n\
                       esac\n\
                     done\n\
                     if [ \"$has_fail_src\" -eq 1 ] && [ \"$has_fail_dst\" -eq 1 ]; then\n\
                       exit 1\n\
                     fi\n\
                     if [ \"$pre_pos\" -gt 0 ] && [ \"$cryo_pos\" -gt 0 ] && [ \"$pre_pos\" -lt \"$cryo_pos\" ]; then\n\
                       printf '#!/bin/sh\\necho open-fd-update-during-restore\\n' > \"$pre_arg\"\n\
                       touch '{mutated}'\n\
                       exit 1\n\
                     fi\n\
                     exec '{real_str}' \"$@\"\n",
                    mutated = mutated_flag.display(),
                );
                let p = r57_shim.path().join(tool);
                std::fs::write(&p, script_body).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let r57_path = format!("{}:{host_path}", r57_shim.path().display());
        let r57_out = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r57_dir.path())
            .env("PATH", r57_path)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!r57_out.status.success());
        assert!(
            mutated_flag.exists(),
            "Round 57 P2-1: in-place pre/cryo mutation during failed restore must have fired"
        );
        let r57_stderr = String::from_utf8_lossy(&r57_out.stderr);
        assert!(
            r57_stderr.contains("changed during restoration")
                && r57_stderr.contains("was incomplete"),
            "Round 57 P2-1: expected changed-during-restoration & incomplete rollback notice, got:\n{r57_stderr}"
        );
        // Round 57 P2-1 + Round 69 P2-8: Older `backup/cryo` (9.9.9) MUST NOT
        // be substituted when `pre/cryo` changed during restoration, AND the
        // currently installed live executable (`cryo 9.9.8`) MUST remain live
        // instead of being permanently deleted!
        assert!(
            r57_dir.path().join("cryo").is_file(),
            "Round 69 P2-8: currently installed cryo must remain live when safe rollback is unavailable"
        );
        let live_cryo = std::process::Command::new(r57_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&live_cryo.stdout).trim(),
            "cryo 9.9.8",
            "Round 57 P2-1 + Round 69 P2-8: older backup/cryo (9.9.9) MUST NOT be substituted; live cryo 9.9.8 must remain intact"
        );
        let stage_dirs: Vec<_> = std::fs::read_dir(r57_dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryochamber-install."))
            })
            .collect();
        assert_eq!(
            stage_dirs.len(),
            1,
            "Round 57 P2-1: STAGE_DIR must be preserved when pre/cryo changed during restore, found: {stage_dirs:?}"
        );
        let preserved = stage_dirs[0].join("pre/cryo");
        assert!(
            preserved.is_file(),
            "Round 57 P2-1: mutated pre/cryo MUST NOT be deleted!"
        );
        assert!(
            std::fs::read_to_string(&preserved)
                .unwrap()
                .contains("open-fd-update-during-restore"),
            "Round 57 P2-1: preserved pre/cryo must retain the concurrent open-FD update"
        );
    }

    // 2e. Round 57 P2-2: Closed stdout/stderr consumer pipe (SIGPIPE) when
    //     publication fails AFTER isolating `cryo` MUST NOT terminate the shell
    //     before EXIT rollback and lock release run!
    {
        use std::os::unix::process::ExitStatusExt;
        let pipe_dir = tempfile::tempdir().unwrap();
        let init_pipe = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(pipe_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_pipe.status.success());

        let pipe_shim = tempfile::tempdir().unwrap();
        let pipe_canon = std::fs::canonicalize(pipe_dir.path()).unwrap();
        let pipe_cryo = pipe_canon.join("cryo").display().to_string();
        for tool in ["ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let script_body = format!(
                    "#!/bin/sh\n\
                     has_new=0; has_dst=0\n\
                     for a in \"$@\"; do\n\
                       case \"$a\" in\n\
                         */new/cryo) has_new=1 ;;\n\
                         '{pipe_cryo}') has_dst=1 ;;\n\
                       esac\n\
                     done\n\
                     if [ \"$has_new\" -eq 1 ] && [ \"$has_dst\" -eq 1 ]; then\n\
                       exit 1\n\
                     fi\n\
                     exec '{real_str}' \"$@\"\n"
                );
                let p = pipe_shim.path().join(tool);
                std::fs::write(&p, script_body).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let pipe_path = format!("{}:{host_path}", pipe_shim.path().display());
        let mut child = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(pipe_dir.path())
            .env("PATH", pipe_path)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Close BOTH read ends immediately so every diagnostic write hits EPIPE!
        drop(child.stdout.take());
        drop(child.stderr.take());
        let pipe_status = child.wait().unwrap();
        assert!(
            !pipe_status.success(),
            "Round 57 P2-2: failed publication with closed pipe must still exit non-zero"
        );
        assert_ne!(
            pipe_status.signal(),
            Some(libc::SIGPIPE),
            "Round 57 P2-2: installer MUST NOT terminate via SIGPIPE before rollback runs"
        );
        let rolled_back_cryo = std::process::Command::new(pipe_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&rolled_back_cryo.stdout).trim(),
            "cryo 9.9.9",
            "Round 57 P2-2: closed stdout/stderr pipe must still roll back cryo to 9.9.9"
        );
        assert!(
            !pipe_dir.path().join(".cryochamber-install.lock").exists(),
            "Round 57 P2-2: closed stdout/stderr pipe must still release the install lock"
        );
    }

    // 2f. Round 58 P2-9: An open-FD concurrent update to an earlier isolated
    //     original (`STAGE_DIR/pre/cryo`) arriving DURING a later binary's
    //     publication (`cryohub`) MUST be caught before staging cleanup,
    //     preserving `STAGE_DIR/pre/cryo` untouched with an actionable
    //     diagnostic instead of silently deleting it on commit!
    {
        let r58_dir = tempfile::tempdir().unwrap();
        let init_r58 = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r58_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_r58.status.success());

        let r58_dir_canon = std::fs::canonicalize(r58_dir.path()).unwrap();
        let r58_hub_dst = r58_dir_canon.join("cryohub").display().to_string();
        let r58_shim = tempfile::tempdir().unwrap();
        let r58_hit = r58_shim.path().join("mutated-pre-before-commit");
        for tool in ["ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = r58_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
hub_src=""
has_hub_dst=0
for a in "$@"; do
  case "$a" in
    */new/cryohub) hub_src="$a" ;;
    '{r58_hub_dst}') has_hub_dst=1 ;;
  esac
done
if [ -n "$hub_src" ] && [ "$has_hub_dst" -eq 1 ] && [ ! -f '{hit}' ]; then
  stage_root="$(dirname "$(dirname "$hub_src")")"
  pre_cryo="${{stage_root}}/pre/cryo"
  if [ -f "$pre_cryo" ]; then
    printf '\n# r58-p2-9-open-fd-update-before-commit\n' >> "$pre_cryo"
    printf 'hit' > '{hit}'
  fi
fi
exec '{real_str}' "$@"
"#,
                        hit = r58_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_r58 = format!("{}:{host_path}", r58_shim.path().display());
        let res_r58 = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r58_dir.path())
            .env("PATH", p_r58)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            r58_hit.exists(),
            "Round 58 P2-9: shim must have updated STAGE_DIR/pre/cryo during cryohub publish"
        );
        assert!(
            !res_r58.status.success(),
            "Round 58 P2-9: concurrent update to isolated pre/cryo before commit must exit non-zero"
        );
        let r58_stderr = String::from_utf8_lossy(&res_r58.stderr);
        assert!(
            r58_stderr.contains("changed concurrently before commit")
                && r58_stderr.contains("pre/cryo"),
            "Round 58 P2-9: expected actionable diagnostic naming preserved pre/cryo, got:\n{r58_stderr}"
        );
        let stage_dirs: Vec<_> = std::fs::read_dir(r58_dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryochamber-install."))
            })
            .collect();
        assert_eq!(
            stage_dirs.len(),
            1,
            "Round 58 P2-9: staging dir holding updated pre/cryo must be preserved: {stage_dirs:?}"
        );
        let preserved_pre = stage_dirs[0].join("pre/cryo");
        assert!(
            preserved_pre.exists(),
            "Round 58 P2-9: concurrently updated pre/cryo MUST NOT be deleted on commit!"
        );
        assert!(
            std::fs::read_to_string(&preserved_pre)
                .unwrap()
                .contains("# r58-p2-9-open-fd-update-before-commit"),
            "Round 58 P2-9: preserved pre/cryo must retain the concurrent open-FD update"
        );
        for bin in ["cryo", "cryohub", "cryo-agent"] {
            let out = std::process::Command::new(r58_dir.path().join(bin))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("{bin} 9.9.8"),
                "Round 58 P2-9: consistent newly published {bin} must remain installed"
            );
        }
        assert!(
            !r58_dir.path().join(".cryochamber-install.lock").exists(),
            "Round 58 P2-9: install lock must still be released"
        );
    }

    // 2f-b. Round 59 P2-7: A concurrent in-place mutation to `STAGE_DIR/pre/cryo`
    //       occurring DURING the final SHA-256 hash itself (where `sha256sum`
    //       still returns the OLD hash!) MUST be caught by before/after
    //       `file_stat_sig` comparison and preserved untouched!
    {
        let r59_hash_dir = tempfile::tempdir().unwrap();
        let init_h = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r59_hash_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_h.status.success());

        let hash_shim = tempfile::tempdir().unwrap();
        let hash_hit = hash_shim.path().join("mid-hash-mutated");
        let hash_cnt = hash_shim.path().join("pre-cryo-hash-cnt");
        std::fs::write(&hash_cnt, "0").unwrap();
        for tool in ["sha256sum", "shasum"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = hash_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
pre_target=""
for a in "$@"; do
  case "$a" in
    */pre/cryo) pre_target="$a" ;;
  esac
done
if [ -n "$pre_target" ]; then
  c=$(cat '{cnt}')
  c=$((c + 1))
  printf '%s' "$c" > '{cnt}'
  # Hash #1 is the isolation check before publishing `cryo`; hash #2 is the
  # final pre-commit verification pass! Compute the OLD hash first, then
  # mutate `pre/cryo` in-place BEFORE returning that old hash!
  if [ "$c" -eq 2 ]; then
    out="$('{real_str}' "$@")"
    rc=$?
    printf '\n# r59-p2-7-mutated-during-final-hash\n' >> "$pre_target"
    printf 'hit' > '{hit}'
    printf '%s\n' "$out"
    exit "$rc"
  fi
fi
exec '{real_str}' "$@"
"#,
                        cnt = hash_cnt.display(),
                        hit = hash_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_hash = format!("{}:{host_path}", hash_shim.path().display());
        let res_hash = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r59_hash_dir.path())
            .env("PATH", p_hash)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            hash_hit.exists(),
            "Round 59 P2-7: mid-hash mutation shim must have fired during final pre/cryo hash"
        );
        assert!(
            !res_hash.status.success(),
            "Round 59 P2-7: mutation during final hash must exit non-zero and preserve pre/cryo"
        );
        let stage_dirs: Vec<_> = std::fs::read_dir(r59_hash_dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryochamber-install."))
            })
            .collect();
        assert_eq!(
            stage_dirs.len(),
            1,
            "Round 59 P2-7: staging dir holding mid-hash mutated pre/cryo must be preserved: {stage_dirs:?}"
        );
        let preserved = stage_dirs[0].join("pre/cryo");
        assert!(
            preserved.exists()
                && std::fs::read_to_string(&preserved)
                    .unwrap()
                    .contains("# r59-p2-7-mutated-during-final-hash"),
            "Round 59 P2-7: mid-hash mutation to pre/cryo MUST be preserved untouched"
        );
    }

    // 2f-c. Round 59 P2-6: Removing an already-published binary (`dst/cryo`)
    //       DURING the pre-commit hash pass over `pre/cryohub` MUST be caught
    //       by Step 2's final re-verification of published destinations BEFORE
    //       deleting any `pre/<bin>` or committing, rolling back cleanly!
    {
        let r59_ord_dir = tempfile::tempdir().unwrap();
        let init_o = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r59_ord_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_o.status.success());

        let ord_canon = std::fs::canonicalize(r59_ord_dir.path()).unwrap();
        let ord_cryo = ord_canon.join("cryo").display().to_string();
        let ord_shim = tempfile::tempdir().unwrap();
        let ord_hit = ord_shim.path().join("removed-cryo-during-pre-hub-hash");
        let ord_cnt = ord_shim.path().join("pre-hub-hash-cnt");
        std::fs::write(&ord_cnt, "0").unwrap();
        for tool in ["sha256sum", "shasum"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = ord_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
is_pre_hub=0
for a in "$@"; do
  case "$a" in
    */pre/cryohub) is_pre_hub=1 ;;
  esac
done
if [ "$is_pre_hub" -eq 1 ]; then
  c=$(cat '{cnt}')
  c=$((c + 1))
  printf '%s' "$c" > '{cnt}'
  if [ "$c" -eq 2 ]; then
    rm -f '{cryo}'
    printf 'hit' > '{hit}'
  fi
fi
exec '{real_str}' "$@"
"#,
                        cnt = ord_cnt.display(),
                        cryo = ord_cryo,
                        hit = ord_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_ord = format!("{}:{host_path}", ord_shim.path().display());
        let res_ord = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r59_ord_dir.path())
            .env("PATH", p_ord)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            ord_hit.exists(),
            "Round 59 P2-6: shim must have removed dst/cryo during pre/cryohub hash pass"
        );
        assert!(
            !res_ord.status.success(),
            "Round 59 P2-6: missing published cryo during pre-commit original hash pass MUST NOT report success!"
        );
        let ord_stderr = String::from_utf8_lossy(&res_ord.stderr);
        assert!(
            ord_stderr.contains("pre-commit verification failed"),
            "Round 59 P2-6: expected pre-commit verification failure, got:\n{ord_stderr}"
        );
        // The remaining untouched binaries (`cryohub` and `cryo-agent`)
        // must roll back to `9.9.9` because Step 1 did NOT delete any `pre/<bin>`!
        for bin in ["cryohub", "cryo-agent"] {
            let out = std::process::Command::new(r59_ord_dir.path().join(bin))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("{bin} 9.9.9"),
                "Round 59 P2-6: {bin} must roll back cleanly to 9.9.9 because pre/<bin> was kept intact until after Step 2"
            );
        }
    }

    // 2g. Round 58 P3-1: Symlink backup restoration during rollback moves/removes
    //     `STAGE_DIR/backup/cryo`, yet final verification of `STAGE_DIR/pre/cryo`
    //     MUST still succeed cleanly via the independent `STAGE_DIR/orig/cryo.link`
    //     reference instead of falsely reporting incomplete rollback!
    {
        let r58_sym_dir = tempfile::tempdir().unwrap();
        let orig_target = std::path::PathBuf::from("/tmp/r58-p3-1-orig-symlink-target");
        std::os::unix::fs::symlink(&orig_target, r58_sym_dir.path().join("cryo")).unwrap();
        let r58_sym_canon = std::fs::canonicalize(r58_sym_dir.path()).unwrap();
        let sym_cryo_dst = r58_sym_canon.join("cryo").display().to_string();
        let sym_hub_dst = r58_sym_canon.join("cryohub").display().to_string();
        let sym_shim = tempfile::tempdir().unwrap();
        let hub_fail_hit = sym_shim.path().join("hub-sym-fail-hit");
        let pre_fail_hit = sym_shim.path().join("pre-sym-fail-hit");
        let bak_ok_hit = sym_shim.path().join("bak-sym-ok-hit");
        for tool in ["ln", "perl", "python3", "readlink"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = sym_shim.path().join(tool);
                if tool == "readlink" {
                    // Round 59 P3-2, Round 60 P3-6: Gate symlink rollback markers
                    // on `hub_fail_hit` so backup creation and pre-publication
                    // verification can never falsely trigger them.
                    std::fs::write(
                        &stub,
                        format!(
                            r#"#!/bin/sh
if [ -f '{hub_hit}' ]; then
  for a in "$@"; do
    case "$a" in
      */pre/cryo)
        if [ ! -f '{pre_hit}' ]; then
          printf 'hit' > '{pre_hit}'
          exit 1
        fi
        ;;
      */backup/cryo)
        printf 'hit' > '{bak_hit}'
        ;;
    esac
  done
fi
exec '{real_str}' "$@"
"#,
                            hub_hit = hub_fail_hit.display(),
                            pre_hit = pre_fail_hit.display(),
                            bak_hit = bak_ok_hit.display(),
                        ),
                    )
                    .unwrap();
                } else {
                    std::fs::write(
                        &stub,
                        format!(
                            r#"#!/bin/sh
has_hub_src=0; has_hub_dst=0
pre_pos=0; bak_pos=0; cryo_pos=0; idx=0
for a in "$@"; do
  idx=$((idx + 1))
  case "$a" in
    */new/cryohub) has_hub_src=1 ;;
    '{sym_hub_dst}') has_hub_dst=1 ;;
    */pre/cryo) pre_pos=$idx ;;
    */backup/cryo) bak_pos=$idx ;;
    '{sym_cryo_dst}') cryo_pos=$idx ;;
  esac
done
if [ "$has_hub_src" -eq 1 ] && [ "$has_hub_dst" -eq 1 ]; then
  printf 'hit' > '{hub_hit}'
  exit 1
fi
if [ -f '{hub_hit}' ] && [ "$pre_pos" -gt 0 ] && [ "$cryo_pos" -gt 0 ] && [ "$pre_pos" -lt "$cryo_pos" ]; then
  printf 'hit' > '{pre_hit}'
  exit 1
fi
if [ -f '{hub_hit}' ] && [ "$bak_pos" -gt 0 ] && [ "$cryo_pos" -gt 0 ] && [ "$bak_pos" -lt "$cryo_pos" ]; then
  printf 'hit' > '{bak_hit}'
fi
exec '{real_str}' "$@"
"#,
                            hub_hit = hub_fail_hit.display(),
                            pre_hit = pre_fail_hit.display(),
                            bak_hit = bak_ok_hit.display(),
                        ),
                    )
                    .unwrap();
                }
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_sym = format!("{}:{host_path}", sym_shim.path().display());
        let res_sym = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r58_sym_dir.path())
            .env("PATH", p_sym)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!res_sym.status.success());
        assert!(
            hub_fail_hit.exists() && pre_fail_hit.exists() && bak_ok_hit.exists(),
            "Round 58 P3-1 / R60-P3-6: symlink rollback must have failed pre/cryo after cryohub publish failure and fallen back to backup/cryo"
        );
        let sym_stderr = String::from_utf8_lossy(&res_sym.stderr);
        assert!(
            sym_stderr.contains("rolled back partial installation")
                && !sym_stderr.contains("was incomplete"),
            "Round 58 P3-1: symlink backup fallback must complete cleanly via orig/cryo.link without falsely reporting incomplete rollback:\n{sym_stderr}"
        );
        assert_eq!(
            std::fs::read_link(r58_sym_dir.path().join("cryo")).unwrap(),
            orig_target,
            "Round 58 P3-1: original symlink target must be restored intact"
        );
    }

    // 2h. Round 60 P2-5: Removing an earlier verified destination (`dst/cryo`)
    //     DURING Step 2's final hash of `cryohub` MUST be caught by Step 2b
    //     BEFORE discarding any `pre/<bin>` or committing, rolling back cleanly!
    {
        let r60_s2b_dir = tempfile::tempdir().unwrap();
        let init_s2b = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r60_s2b_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_s2b.status.success());

        let s2b_canon = std::fs::canonicalize(r60_s2b_dir.path()).unwrap();
        let s2b_cryo = s2b_canon.join("cryo").display().to_string();
        let s2b_shim = tempfile::tempdir().unwrap();
        let s2b_hit = s2b_shim.path().join("removed-cryo-during-step2-hub-hash");
        let s2b_cnt = s2b_shim.path().join("verify-hub-cnt");
        std::fs::write(&s2b_cnt, "0").unwrap();
        for tool in ["sha256sum", "shasum"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = s2b_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
is_v_hub=0
for a in "$@"; do
  case "$a" in
    */iso/verify-cryohub) is_v_hub=1 ;;
  esac
done
if [ "$is_v_hub" -eq 1 ]; then
  c=$(cat '{cnt}')
  c=$((c + 1))
  printf '%s' "$c" > '{cnt}'
  if [ "$c" -eq 2 ]; then
    rm -f '{cryo}'
    printf 'hit' > '{hit}'
  fi
fi
exec '{real_str}' "$@"
"#,
                        cnt = s2b_cnt.display(),
                        cryo = s2b_cryo,
                        hit = s2b_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_s2b = format!("{}:{host_path}", s2b_shim.path().display());
        let res_s2b = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r60_s2b_dir.path())
            .env("PATH", p_s2b)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            s2b_hit.exists(),
            "Round 60 P2-5: shim must have removed dst/cryo during Step 2 verify-cryohub hash"
        );
        assert!(
            !res_s2b.status.success(),
            "Round 60 P2-5: missing dst/cryo after Step 2 hash MUST NOT commit!"
        );
        let s2b_stderr = String::from_utf8_lossy(&res_s2b.stderr);
        assert!(
            s2b_stderr.contains("final pre-commit destination check failed"),
            "Round 60 P2-5: expected Step 2b failure, got:\n{s2b_stderr}"
        );
        for bin in ["cryohub", "cryo-agent"] {
            let out = std::process::Command::new(r60_s2b_dir.path().join(bin))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("{bin} 9.9.9"),
                "Round 60 P2-5: {bin} must roll back cleanly to 9.9.9 after Step 2b rejection"
            );
        }
    }

    // 2i. Round 60 P2-6: Modifying `iso/cryo` during rollback original
    //     restoration MUST be caught before `rm -f "$iso_bin"`, preserving
    //     the updated `iso/cryo` untouched and reporting incomplete rollback!
    {
        let r60_iso_dir = tempfile::tempdir().unwrap();
        let init_iso = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r60_iso_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_iso.status.success());

        let iso_canon = std::fs::canonicalize(r60_iso_dir.path()).unwrap();
        let iso_cryo_dst = iso_canon.join("cryo").display().to_string();
        let iso_hub_dst = iso_canon.join("cryohub").display().to_string();
        let iso_shim = tempfile::tempdir().unwrap();
        let iso_hub_hit = iso_shim.path().join("iso-hub-fail");
        let iso_mut_hit = iso_shim.path().join("iso-mutated");
        for tool in ["mv", "ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = iso_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
has_src=0; has_dst=0; has_pre=0; has_cryo=0
for a in "$@"; do
  case "$a" in
    */new/cryohub) has_src=1 ;;
    '{iso_hub_dst}') has_dst=1 ;;
    */pre/cryo) has_pre=1 ;;
    '{iso_cryo_dst}') has_cryo=1 ;;
  esac
done
if [ "$has_src" -eq 1 ] && [ "$has_dst" -eq 1 ]; then
  printf 'hit' > '{hub_hit}'
  exit 1
fi
if [ -f '{hub_hit}' ] && [ "$has_pre" -eq 1 ] && [ "$has_cryo" -eq 1 ]; then
  exit 1
fi
exec '{real_str}' "$@"
"#,
                        hub_hit = iso_hub_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        for tool in ["sha256sum", "shasum"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = iso_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
if [ -f '{hub_hit}' ] && [ ! -f '{mut_hit}' ]; then
  for a in "$@"; do
    case "$a" in
      */pre/cryo)
        iso_f="$(dirname "$(dirname "$a")")/iso/cryo"
        if [ -f "$iso_f" ]; then
          printf '\n# r60-p2-6-mutated-iso-during-rollback\n' >> "$iso_f"
          printf 'hit' > '{mut_hit}'
        fi
        ;;
    esac
  done
fi
exec '{real_str}' "$@"
"#,
                        hub_hit = iso_hub_hit.display(),
                        mut_hit = iso_mut_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_iso = format!("{}:{host_path}", iso_shim.path().display());
        let res_iso = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r60_iso_dir.path())
            .env("PATH", p_iso)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            iso_hub_hit.exists() && iso_mut_hit.exists(),
            "Round 60 P2-6: shim must have mutated iso/cryo during rollback original restoration"
        );
        assert!(!res_iso.status.success());
        let iso_stderr = String::from_utf8_lossy(&res_iso.stderr);
        assert!(
            iso_stderr.contains("isolated staged binary")
                && iso_stderr.contains("was incomplete"),
            "Round 60 P2-6: rollback must preserve mutated iso/cryo and report incomplete rollback:\n{iso_stderr}"
        );
        let stage_dirs: Vec<_> = std::fs::read_dir(r60_iso_dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryochamber-install."))
            })
            .collect();
        assert_eq!(
            stage_dirs.len(),
            1,
            "Round 60 P2-6: staging dir holding mutated iso/cryo must be preserved: {stage_dirs:?}"
        );
        let kept_iso = stage_dirs[0].join("iso/cryo");
        assert!(
            kept_iso.exists()
                && std::fs::read_to_string(&kept_iso)
                    .unwrap()
                    .contains("# r60-p2-6-mutated-iso-during-rollback"),
            "Round 60 P2-6: mutated iso/cryo MUST be preserved untouched"
        );
    }

    // 2j. Round 60 P2-8: Same-length in-place overwrite of `pre/cryo` within
    //     the EXACT SAME whole second with Python AND Time::HiRes Perl
    //     unavailable MUST still be detected via high-resolution `stat`
    //     (`%.9Y` / `%Fm`) and preserved untouched! And when subsecond `stat`
    //     is ALSO unavailable, `file_stat_sig` fails closed conservatively.
    if let Some(real_py) = find_on_path("python3") {
        let r60_sub_dir = tempfile::tempdir().unwrap();
        let init_sub = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r60_sub_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_sub.status.success());

        let sub_shim = tempfile::tempdir().unwrap();
        let sub_hit = sub_shim.path().join("same-len-subsec-hit");
        let sub_cnt = sub_shim.path().join("same-len-cnt");
        std::fs::write(&sub_cnt, "0").unwrap();
        // Disable ONLY the subsecond metadata query in `python3` and
        // `Time::HiRes` in `perl` (keeping `renamex_np`/`rename`/`link` intact
        // on macOS/BSD so `file_stat_sig` exercises `stat -c`/`stat -f %Fm`)!
        std::fs::write(
            sub_shim.path().join("python3"),
            format!(
                r#"#!/bin/sh
case "$*" in
  *st_mtime_ns*) exit 1 ;;
esac
exec '{}' "$@"
"#,
                real_py.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            sub_shim.path().join("python3"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        if let Some(real_perl) = find_on_path("perl") {
            std::fs::write(
                sub_shim.path().join("perl"),
                format!(
                    r#"#!/bin/sh
case "$*" in
  *Time::HiRes*) exit 1 ;;
esac
exec '{}' "$@"
"#,
                    real_perl.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(
                sub_shim.path().join("perl"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        for tool in ["sha256sum", "shasum"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let stub = sub_shim.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        r#"#!/bin/sh
target=""
for a in "$@"; do
  case "$a" in
    */pre/cryo) target="$a" ;;
  esac
done
out="$('{real_str}' "$@")"
rc=$?
if [ "$rc" -eq 0 ] && [ -n "$target" ]; then
  c=$(cat '{cnt}')
  c=$((c + 1))
  printf '%s' "$c" > '{cnt}'
  if [ "$c" -eq 2 ]; then
    '{real_py}' - "$target" <<'PY'
import os, sys
p = sys.argv[1]
st = os.lstat(p)
with open(p, "r+b") as f:
    data = bytearray(f.read())
    # Exact same-length in-place overwrite!
    data[-1] = ord('X') if data[-1] != ord('X') else ord('Y')
    f.seek(0)
    f.write(data)
    f.flush()
sec = st.st_mtime_ns // 1_000_000_000
nsec = st.st_mtime_ns % 1_000_000_000
next_nsec = (nsec + 123456) % 999_000_000
if next_nsec == nsec:
    next_nsec = (nsec + 234567) % 999_000_000
os.utime(p, ns=(st.st_atime_ns, sec * 1_000_000_000 + next_nsec))
PY
    printf 'hit' > '{hit}'
  fi
fi
printf '%s\n' "$out"
exit "$rc"
"#,
                        real_py = real_py.display(),
                        cnt = sub_cnt.display(),
                        hit = sub_hit.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_sub = format!("{}:{host_path}", sub_shim.path().display());
        let res_sub = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r60_sub_dir.path())
            .env("PATH", p_sub)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            sub_hit.exists(),
            "Round 60 P2-8: same-length subsecond overwrite shim must have fired"
        );
        assert!(
            !res_sub.status.success(),
            "Round 60 P2-8: same-length within-second overwrite without python3/Time::HiRes MUST be caught and preserved!"
        );
        let stage_dirs: Vec<_> = std::fs::read_dir(r60_sub_dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryochamber-install."))
            })
            .collect();
        assert_eq!(
            stage_dirs.len(),
            1,
            "Round 60 P2-8: staging dir holding same-length mutated pre/cryo must be preserved: {stage_dirs:?}"
        );
        let kept_pre = stage_dirs[0].join("pre/cryo");
        let kept_bytes = std::fs::read(&kept_pre).unwrap();
        assert!(
            matches!(kept_bytes.last(), Some(b'X' | b'Y')),
            "Round 60 P2-8: same-length within-second overwrite in pre/cryo MUST be preserved untouched"
        );

        // 2j-b: Also verify fail-closed when subsecond `stat` is unavailable too
        //       (whole-second-only `stat` stub alongside disabled python3 & Time::HiRes).
        let r60_nosub_dir = tempfile::tempdir().unwrap();
        let init_nosub = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r60_nosub_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_nosub.status.success());
        let nosub_shim = tempfile::tempdir().unwrap();
        // R68-P3-9: Disable ONLY the subsecond metadata query in `python3` and
        // `perl` (keeping `rename`/`link`/`symlink` intact so BSD hosts without
        // GNU `mv -T` still pass the earlier rename/link probe and actually
        // reach the line-1511 subsecond-metadata check!).
        if let Some(real_py) = find_on_path("python3") {
            std::fs::write(
                nosub_shim.path().join("python3"),
                format!(
                    r#"#!/bin/sh
case "$*" in
  *st_mtime_ns*) exit 1 ;;
esac
exec '{}' "$@"
"#,
                    real_py.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(
                nosub_shim.path().join("python3"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        if let Some(real_perl) = find_on_path("perl") {
            std::fs::write(
                nosub_shim.path().join("perl"),
                format!(
                    r#"#!/bin/sh
case "$*" in
  *Time::HiRes*) exit 1 ;;
esac
exec '{}' "$@"
"#,
                    real_perl.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(
                nosub_shim.path().join("perl"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        if let Some(real_stat) = find_on_path("stat") {
            std::fs::write(
                nosub_shim.path().join("stat"),
                format!(
                    r#"#!/bin/sh
case "$*" in
  *%.9Y*|*%Fm*) exit 1 ;;
esac
exec '{}' "$@"
"#,
                    real_stat.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(
                nosub_shim.path().join("stat"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let p_nosub = format!("{}:{host_path}", nosub_shim.path().display());
        let res_nosub = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r60_nosub_dir.path())
            .env("PATH", &p_nosub)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res_nosub.status.success(),
            "Round 60 P2-8: installer must fail closed when no subsecond metadata backend exists"
        );
        let stderr_nosub = String::from_utf8_lossy(&res_nosub.stderr);
        assert!(
            stderr_nosub.contains("cannot verify subsecond file modification metadata"),
            "R68-P3-9: expected specific subsecond-metadata diagnostic, got:\n{stderr_nosub}"
        );
        // Existing v9.9.9 binaries must remain completely untouched because the
        // pre-publish probe failed before INSTALL_STARTED=1!
        for bin in ["cryo", "cryohub", "cryo-agent"] {
            let out = std::process::Command::new(r60_nosub_dir.path().join(bin))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("{bin} 9.9.9"),
                "Round 61 P2-1: existing {bin} must remain untouched when subsecond metadata probe fails"
            );
        }

        // Round 61 P2-1: Empty destination with no subsecond metadata backend
        // MUST abort cleanly BEFORE publishing `cryo`, leaving ZERO binaries
        // and ZERO `.cryochamber-install.*` staging directories behind!
        let r61_empty_dir = tempfile::tempdir().unwrap();
        let res_empty_nosub = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r61_empty_dir.path())
            .env("PATH", &p_nosub)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res_empty_nosub.status.success(),
            "Round 61 P2-1: fresh install without subsecond metadata backend must fail"
        );
        let stderr_empty_nosub = String::from_utf8_lossy(&res_empty_nosub.stderr);
        assert!(
            stderr_empty_nosub.contains("cannot verify subsecond file modification metadata"),
            "R68-P3-9: expected specific subsecond-metadata diagnostic on empty dir, got:\n{stderr_empty_nosub}"
        );
        let empty_entries: Vec<_> = std::fs::read_dir(r61_empty_dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            empty_entries.is_empty(),
            "Round 61 P2-1: failed fresh install without subsecond metadata MUST leave empty destination completely clean (found {empty_entries:?}):\n{}",
            String::from_utf8_lossy(&res_empty_nosub.stderr)
        );
    }

    // 2k. Round 60 P3-1: Two existing installed commands sharing an inode
    //     (hard-linked) MUST install cleanly without a false concurrent-
    //     modification error when the first isolated link is removed!
    {
        let r60_hl_dir = tempfile::tempdir().unwrap();
        let init_hl = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(r60_hl_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_hl.status.success());
        std::fs::remove_file(r60_hl_dir.path().join("cryohub")).unwrap();
        std::fs::hard_link(
            r60_hl_dir.path().join("cryo"),
            r60_hl_dir.path().join("cryohub"),
        )
        .unwrap();
        let res_hl = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(r60_hl_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_hl.status.success(),
            "Round 60 P3-1: hard-linked existing commands must install cleanly without ctime false positive:\n{}",
            String::from_utf8_lossy(&res_hl.stderr)
        );
        for bin in ["cryo", "cryohub", "cryo-agent"] {
            let out = std::process::Command::new(r60_hl_dir.path().join(bin))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("{bin} 9.9.8"),
                "Round 60 P3-1: {bin} should be cleanly updated to 9.9.8"
            );
        }
    }

    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let bin_path = install_dir.path().join(bin);
        assert_eq!(
            std::fs::metadata(&bin_path).unwrap().permissions().mode() & 0o777,
            0o755,
            "{bin} lost its original 0755 permissions during rollback under umask 077"
        );
        let out = std::process::Command::new(&bin_path).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("{bin} 9.9.9"),
            "{bin} was not rolled back to 9.9.9 after partial publication failure"
        );
    }

    // 3. SIGTERM delivered mid-publication (on the 3rd binary) runs cleanup
    //    EXACTLY once and restores all three binaries without ever deleting them.
    let term_shim_dir = tempfile::tempdir().unwrap();
    write_publish_shims(
        term_shim_dir.path(),
        "*/new/cryo-agent",
        &install_dir.path().join("cryo-agent").display().to_string(),
        "  '__REAL_TOOL__' \"$@\"\n  kill -TERM \"$PPID\"\n  sleep 1\n  exit 143",
        &[],
    );

    let term_path = format!("{}:{host_path}", term_shim_dir.path().display());
    let term_upgrade = std::process::Command::new("sh")
        .arg(&script)
        .arg("--version")
        .arg("v9.9.8")
        .arg("--dir")
        .arg(install_dir.path())
        .env("PATH", term_path)
        .env("CRYO_RELEASE_BASE_URL", &base_url)
        .output()
        .unwrap();
    assert!(!term_upgrade.status.success());

    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let bin_path = install_dir.path().join(bin);
        assert!(
            bin_path.is_file(),
            "{bin} was deleted instead of restored after SIGTERM mid-upgrade"
        );
        let out = std::process::Command::new(&bin_path).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("{bin} 9.9.9"),
            "{bin} was not restored to 9.9.9 after SIGTERM mid-upgrade"
        );
    }

    // 4a. Round 29 P2-7a + Round 32 P2-4: Fresh install (destination originally
    //     absent) where an external writer creates `cryohub` right before
    //     publication WITHOUT forcing exit 1 -> real atomic EEXIST refuses to
    //     overwrite `cryohub`, preserves external `cryohub`, and rolls back `cryo`!
    {
        let fresh_dir = tempfile::tempdir().unwrap();
        let race_create_shim_dir = tempfile::tempdir().unwrap();
        let fresh_hub = fresh_dir.path().join("cryohub").display().to_string();
        write_publish_shims(
            race_create_shim_dir.path(),
            "*/new/cryohub",
            &fresh_hub,
            &format!(
                "  printf '#!/bin/sh\\necho external-created-cryohub\\n' > '{fresh_hub}'\n  chmod 755 '{fresh_hub}'"
            ),
            &[],
        );

        let race_path = format!("{}:{host_path}", race_create_shim_dir.path().display());
        let race_res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(fresh_dir.path())
            .env("PATH", race_path)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !race_res.status.success(),
            "P2-4: fresh install MUST fail atomically with EEXIST when destination is created concurrently!"
        );
        assert!(
            !fresh_dir.path().join("cryo").exists(),
            "P2-7a/P2-4: our published `cryo` must still be rolled back (removed)"
        );
        let ext_hub = fresh_dir.path().join("cryohub");
        assert!(
            ext_hub.is_file(),
            "P2-7a/P2-4: concurrently created external `cryohub` MUST NOT be overwritten or deleted!"
        );
        let out = std::process::Command::new(&ext_hub).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "external-created-cryohub",
            "P2-7a/P2-4: concurrently created external `cryohub` contents must remain untouched"
        );
    }

    // 4b. Round 32 P2-4: Upgrade where an external writer updates `cryohub`
    //     BETWEEN backup and `cryohub`'s publication (triggered right after
    //     `cryo` publishes) -> installer MUST detect the pre-publication identity
    //     mismatch, refuse to overwrite the concurrent update, roll back `cryo`
    //     to 9.9.9, and preserve the concurrent `cryohub` update intact!
    {
        let upd_dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(upd_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let shim_dir = tempfile::tempdir().unwrap();
        let upd_cryo = upd_dir.path().join("cryo").display().to_string();
        let upd_hub = upd_dir.path().join("cryohub").display().to_string();
        write_publish_shims(
            shim_dir.path(),
            "*/new/cryo",
            &upd_cryo,
            &format!(
                "  printf '#!/bin/sh\\necho concurrent-upgrade-update\\n' > '{upd_hub}.tmp'\n  chmod 755 '{upd_hub}.tmp'\n  '{}' -f '{upd_hub}.tmp' '{upd_hub}'",
                real_mv.display()
            ),
            &[],
        );

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(upd_dir.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res.status.success(),
            "P2-4: concurrent update between backup and publication MUST abort installation!"
        );
        let out_hub = std::process::Command::new(upd_dir.path().join("cryohub"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_hub.stdout).trim(),
            "concurrent-upgrade-update",
            "P2-4: concurrent update arriving after backup MUST be preserved intact!"
        );
        let out_cryo = std::process::Command::new(upd_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_cryo.stdout).trim(),
            "cryo 9.9.9",
            "P2-4: previously published `cryo` must roll back cleanly to 9.9.9"
        );
    }

    // 5. Round 29 P2-7b: Upgrade where `cryo` publishes, then an external writer
    //    replaces `cryo` right before `cryohub` fails -> rollback MUST preserve
    //    the external writer's `cryo` untouched, restore `cryohub` to 9.9.9,
    //    report incomplete rollback, and retain the previous backup in STAGE_DIR!
    {
        let replace_shim_dir = tempfile::tempdir().unwrap();
        let inst_hub = install_dir.path().join("cryohub").display().to_string();
        let inst_dir_str = install_dir.path().display().to_string();
        write_publish_shims(
            replace_shim_dir.path(),
            "*/new/cryohub",
            &inst_hub,
            &format!(
                "  printf '#!/bin/sh\\necho external-replaced-cryo\\n' > '{inst_dir_str}/.ext-cryo.tmp'\n  chmod 755 '{inst_dir_str}/.ext-cryo.tmp'\n  '{}' -f '{inst_dir_str}/.ext-cryo.tmp' '{inst_dir_str}/cryo'\n  exit 1",
                real_mv.display()
            ),
            &[],
        );

        let rep_path = format!("{}:{host_path}", replace_shim_dir.path().display());
        let rep_res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(install_dir.path())
            .env("PATH", rep_path)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!rep_res.status.success());
        let stderr = String::from_utf8_lossy(&rep_res.stderr);
        assert!(
            stderr.contains("modified or replaced externally")
                && stderr.contains("rollback")
                && stderr.contains("previous backup preserved at"),
            "P2-7b: rollback must warn about external replacement and preserved backup:\n{stderr}"
        );
        let out_cryo = std::process::Command::new(install_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_cryo.stdout).trim(),
            "external-replaced-cryo",
            "P2-7b: external writer's replacement `cryo` MUST NOT be overwritten by rollback!"
        );
        let out_hub = std::process::Command::new(install_dir.path().join("cryohub"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_hub.stdout).trim(),
            "cryohub 9.9.9",
            "P2-7b: untouched `cryohub` must remain 9.9.9"
        );
    }

    // 6. Round 30 P2-7: Failed `ln` (falling back to non-ln exact-target helper)
    //    combined with a same-content external replacement (identical bytes,
    //    DIFFERENT inode!) before rollback -> rollback MUST detect the inode
    //    mismatch without falling back to content-only matching and MUST NOT
    //    delete or overwrite the external writer's binary!
    {
        use std::os::unix::fs::MetadataExt;

        let no_ln_dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(no_ln_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let shim_dir = tempfile::tempdir().unwrap();
        let ln_shim = shim_dir.path().join("ln");
        std::fs::write(&ln_shim, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&ln_shim, std::fs::Permissions::from_mode(0o755)).unwrap();

        let ext_ino_file = shim_dir.path().join("ext_ino.txt");
        let no_ln_hub = no_ln_dir.path().join("cryohub").display().to_string();
        let no_ln_str = no_ln_dir.path().display().to_string();
        write_publish_shims(
            shim_dir.path(),
            "*/new/cryohub",
            &no_ln_hub,
            &format!(
                "  cp -p '{no_ln_str}/cryo' '{no_ln_str}/.same-bytes.tmp'\n  ls -id -- '{no_ln_str}/.same-bytes.tmp' | awk 'NR==1 {{print $1}}' > '{}'\n  '{}' -f '{no_ln_str}/.same-bytes.tmp' '{no_ln_str}/cryo'\n  exit 1",
                ext_ino_file.display(),
                real_mv.display()
            ),
            &["ln"],
        );

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(no_ln_dir.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!res.status.success());
        let ext_ino: u64 = std::fs::read_to_string(&ext_ino_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let live_ino = std::fs::symlink_metadata(no_ln_dir.path().join("cryo"))
            .unwrap()
            .ino();
        assert_eq!(
            live_ino, ext_ino,
            "P2-7: same-content external replacement with different inode MUST be preserved even when `ln` fails!"
        );
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains("modified or replaced externally"),
            "P2-7: expected external replacement warning on stderr:\n{stderr}"
        );
    }

    // 6b. Round 33 P2-1/P2-2 + Round 34 P3-2: Destination filesystem that cannot
    //     perform atomic no-replace hard linking (`STAGE_DIR/iso/probe-link-src`)
    //     MUST abort cleanly BEFORE modifying ANY existing binary (zero partial
    //     executables), WHILE a temporary filesystem (`TMPDIR`) without hard-link
    //     support MUST NOT block installation onto a capable destination filesystem!
    {
        let no_hl_fs = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(no_hl_fs.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let shim_dir = tempfile::tempdir().unwrap();
        for tool in ["ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let stub = shim_dir.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    */probe-link-src) exit 1 ;;\n  esac\ndone\nexec '{}' \"$@\"\n",
                        real_tool.display()
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(no_hl_fs.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res.status.success(),
            "P2-1: destination FS without hard-link support must reject installation"
        );
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains("does not support atomic no-replace hard linking"),
            "P2-1: expected hard-link requirement error:\n{stderr}"
        );
        for bin in ["cryo", "cryohub", "cryo-agent"] {
            let out = std::process::Command::new(no_hl_fs.path().join(bin))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("{bin} 9.9.9"),
                "P2-1: existing `{bin}` must remain untouched when FS lacks hard links"
            );
        }

        // 6c. Round 34 P3-2: Temporary filesystem (`TMPDIR`) refusing hard links
        //     must NOT prevent installation onto a capable destination directory!
        let tmp_no_hl = tempfile::tempdir().unwrap();
        let tmp_no_hl_canon = std::fs::canonicalize(tmp_no_hl.path()).unwrap();
        let dest_ok_hl = tempfile::tempdir().unwrap();
        let tmp_shim_dir = tempfile::tempdir().unwrap();
        for tool in ["ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let stub = tmp_shim_dir.path().join(tool);
                std::fs::write(
                    &stub,
                    format!(
                        "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    '{}'/*|'{}'/*) exit 1 ;;\n  esac\ndone\nexec '{}' \"$@\"\n",
                        tmp_no_hl.path().display(),
                        tmp_no_hl_canon.display(),
                        real_tool.display()
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let p_tmp = format!("{}:{host_path}", tmp_shim_dir.path().display());
        let res_tmp = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(dest_ok_hl.path())
            .env("TMPDIR", tmp_no_hl.path())
            .env("PATH", p_tmp)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_tmp.status.success(),
            "P3-2: TMPDIR lacking hard-link support must not block install onto capable dest:\n{}",
            String::from_utf8_lossy(&res_tmp.stderr)
        );

        // 6d. Round 35 P3-4: Literal backslashes in BOTH `--dir` AND `TMPDIR`
        //     must hash and install cleanly (GNU sha256sum emits a leading `\`
        //     escape prefix before the hex digest on backslash paths!).
        let bs_root = tempfile::tempdir().unwrap();
        let bs_tmp = bs_root.path().join(r"tmp\with\bs");
        let bs_dest = bs_root.path().join(r"dest\with\bs");
        std::fs::create_dir_all(&bs_tmp).unwrap();
        std::fs::create_dir_all(&bs_dest).unwrap();
        let res_bs = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(&bs_dest)
            .env("TMPDIR", &bs_tmp)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_bs.status.success(),
            "P3-4: backslash in --dir and TMPDIR must install cleanly:\n{}",
            String::from_utf8_lossy(&res_bs.stderr)
        );
        #[cfg(target_os = "linux")]
        {
            let stdout_bs = String::from_utf8_lossy(&res_bs.stdout);
            assert!(
                stdout_bs.contains("CRYO_NO_SERVICE=1")
                    && stdout_bs.contains("start --foreground")
                    && stdout_bs.contains("token owner")
                    && stdout_bs.contains("systemd user units reject"),
                "Round 46 P3-5: Linux installer must warn about systemd-unsafe backslash destination and recommend foreground fallback:\n{stdout_bs}"
            );
            assert!(
                !stdout_bs.contains("guided first-run setup"),
                "Round 46 P3-5: Linux installer must not recommend `cryohub setup` directly from a backslash destination:\n{stdout_bs}"
            );
        }
        let out_bs = std::process::Command::new(bs_dest.join("cryohub"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_bs.stdout).trim(),
            "cryohub 9.9.9",
            "P3-4: installed binary in backslash dir must execute cleanly"
        );

        // 6e. Round 47 P3-8: Literal `$` in `--dir` installs cleanly AND on
        //     Linux emits the systemd-unsafe foreground fallback warning (since
        //     systemd does not unescape `$$` in ExecStart executable paths).
        let dollar_dest = bs_root.path().join("dest$cash");
        std::fs::create_dir_all(&dollar_dest).unwrap();
        let res_dollar = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(&dollar_dest)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_dollar.status.success(),
            "Round 47 P3-8: literal $ in --dir must install cleanly:\n{}",
            String::from_utf8_lossy(&res_dollar.stderr)
        );
        #[cfg(target_os = "linux")]
        {
            let stdout_dollar = String::from_utf8_lossy(&res_dollar.stdout);
            assert!(
                stdout_dollar.contains("CRYO_NO_SERVICE=1")
                    && stdout_dollar.contains("start --foreground")
                    && stdout_dollar.contains("token owner")
                    && stdout_dollar.contains("'$'")
                    && stdout_dollar.contains("systemd user units reject"),
                "Round 47 P3-8: Linux installer must warn about systemd-unsafe `$` destination:\n{stdout_dollar}"
            );
            assert!(
                !stdout_dollar.contains("guided first-run setup"),
                "Round 47 P3-8: Linux installer must not recommend `cryohub setup` directly from a `$` destination:\n{stdout_dollar}"
            );
        }
        let out_dollar = std::process::Command::new(dollar_dest.join("cryohub"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_dollar.stdout).trim(),
            "cryohub 9.9.9",
            "Round 47 P3-8: installed binary in `$` dir must execute cleanly"
        );

        // Round 36 P3-2: Relative `TMPDIR` (both `.` and relative path with
        // backslashes) MUST extract and install cleanly!
        let rel_dest1 = tempfile::tempdir().unwrap();
        let res_rel_dot = std::process::Command::new("sh")
            .current_dir(&bs_tmp)
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(rel_dest1.path())
            .env("TMPDIR", ".")
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_rel_dot.status.success(),
            "P3-2: relative TMPDIR=. must extract and install cleanly:\n{}",
            String::from_utf8_lossy(&res_rel_dot.stderr)
        );
        let rel_dest2 = tempfile::tempdir().unwrap();
        let res_rel_bs = std::process::Command::new("sh")
            .current_dir(bs_root.path())
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(rel_dest2.path())
            .env("TMPDIR", r"tmp\with\bs")
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_rel_bs.status.success(),
            "P3-2: relative TMPDIR with backslashes must extract and install cleanly:\n{}",
            String::from_utf8_lossy(&res_rel_bs.stderr)
        );

        // Round 37 P2-5: GNU tar must read the verified archive from stdin
        // (`tar -xzf -`) and ignore any `TAPE` environment variable.
        let tape_dest = tempfile::tempdir().unwrap();
        let res_tape = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(tape_dest.path())
            .env("TAPE", "/dev/null")
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_tape.status.success(),
            "P2-5: installer must ignore TAPE=/dev/null when extracting via stdin:\n{}",
            String::from_utf8_lossy(&res_tape.stderr)
        );
        let out_tape = std::process::Command::new(tape_dest.path().join("cryohub"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_tape.stdout).trim(),
            "cryohub 9.9.9",
            "P2-5: binary installed under TAPE=/dev/null must execute cleanly"
        );

        // Round 37 P3-3: Leading-dash relative `TMPDIR` (e.g. `TMPDIR=-tmp`)
        // must normalize `WORK_DIR` with `./` so extraction and `cleanup()`
        // both succeed without interpreting `-tmp/...` as flags.
        let dash_tmp = bs_root.path().join("-tmp");
        std::fs::create_dir_all(&dash_tmp).unwrap();
        let dash_dest = tempfile::tempdir().unwrap();
        let res_dash = std::process::Command::new("sh")
            .current_dir(bs_root.path())
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(dash_dest.path())
            .env("TMPDIR", "-tmp")
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            res_dash.status.success(),
            "P3-3: leading-dash relative TMPDIR=-tmp must install and clean up cleanly:\n{}",
            String::from_utf8_lossy(&res_dash.stderr)
        );
        let remaining_dash_tmp: Vec<_> = std::fs::read_dir(&dash_tmp)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            remaining_dash_tmp.is_empty(),
            "P3-3: cleanup() must remove temporary work dir inside TMPDIR=-tmp: {remaining_dash_tmp:?}"
        );

        // 6e. Round 38 P3-3: On systems lacking `perl` and `python3` (forcing
        //     `copy_symlink_exact()` through the `readlink` + `ln -T -s --`
        //     fallback), an existing symlink pointing to a leading-dash target
        //     like `-old-cryo` MUST upgrade and roll back cleanly!
        let ln_probe_dir = tempfile::tempdir().unwrap();
        let ln_t_supported = std::process::Command::new("ln")
            .args([
                "-T",
                "-s",
                "--",
                "-probe-target",
                &ln_probe_dir.path().join("sym").display().to_string(),
            ])
            .status()
            .is_ok_and(|s| s.success());
        if ln_t_supported {
            let restricted_bin = tempfile::tempdir().unwrap();
            let path_env = std::env::var("PATH").unwrap_or_default();
            for tool in [
                "sh",
                "uname",
                "mkdir",
                "rm",
                "rmdir",
                "mv",
                "ln",
                "ls",
                "cp",
                "chmod",
                "cat",
                "awk",
                "tr",
                "mktemp",
                "readlink",
                "stat",
                "curl",
                "sha256sum",
                "shasum",
                "openssl",
                "tar",
                "gzip",
                "dirname",
                "basename",
                "sleep",
                "kill",
                "sed",
                "grep",
                "printf",
                "env",
                "pwd",
            ] {
                if let Some(real_path) = path_env
                    .split(':')
                    .map(|d| std::path::Path::new(d).join(tool))
                    .find(|p| p.is_file())
                {
                    let _ =
                        std::os::unix::fs::symlink(&real_path, restricted_bin.path().join(tool));
                }
            }
            assert!(
                !restricted_bin.path().join("perl").exists()
                    && !restricted_bin.path().join("python3").exists(),
                "P3-3: restricted PATH must exclude perl and python3"
            );

            // (6e-1) Without perl/python3, fresh install into an empty directory
            //        succeeds, while in-place upgrade over an existing leading-dash
            //        relative symlink `-old-cryo` MUST fail closed BEFORE modifying
            //        `-old-cryo` (Round 70 P2-4).
            let fresh_minimal_dest = tempfile::tempdir().unwrap();
            let res_fresh_min = std::process::Command::new("sh")
                .arg(&script)
                .arg("--version")
                .arg("v9.9.9")
                .arg("--dir")
                .arg(fresh_minimal_dest.path())
                .env("PATH", restricted_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(
                res_fresh_min.status.success(),
                "Round 38 P3-3 / R70-P2-4: fresh install without perl/python3 must succeed:\n{}",
                String::from_utf8_lossy(&res_fresh_min.stderr)
            );

            let dash_sym_refuse = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink("-old-cryo", dash_sym_refuse.path().join("cryohub"))
                .unwrap();
            let res_sym_refuse = std::process::Command::new("sh")
                .arg(&script)
                .arg("--version")
                .arg("v9.9.9")
                .arg("--dir")
                .arg(dash_sym_refuse.path())
                .env("PATH", restricted_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(
                !res_sym_refuse.status.success(),
                "Round 70 P2-4: in-place upgrade without atomic exchange must fail closed"
            );
            assert!(
                String::from_utf8_lossy(&res_sym_refuse.stderr).contains("atomic exchange"),
                "Round 70 P2-4: expected actionable atomic-exchange error, got:\n{}",
                String::from_utf8_lossy(&res_sym_refuse.stderr)
            );
            assert_eq!(
                std::fs::read_link(dash_sym_refuse.path().join("cryohub")).unwrap(),
                std::path::PathBuf::from("-old-cryo"),
                "Round 70 P2-4: refused in-place upgrade must leave -old-cryo symlink untouched"
            );

            // (6e-2) With perl (still NO python3): on Linux (where Perl invokes
            //        `renameat2(RENAME_EXCHANGE)`), upgrade AND rollback over
            //        `-old-cryo` MUST succeed; on non-Linux (e.g. macOS with GNU
            //        coreutils on PATH), Perl exchange is intentionally disabled
            //        so in-place upgrade MUST cleanly refuse (Round 71 P3-2).
            if let Some(real_perl) = find_on_path("perl") {
                let restricted_perl_bin = tempfile::tempdir().unwrap();
                for entry in std::fs::read_dir(restricted_bin.path()).unwrap() {
                    let entry = entry.unwrap();
                    let _ = std::os::unix::fs::symlink(
                        entry.path(),
                        restricted_perl_bin.path().join(entry.file_name()),
                    );
                }
                let _ =
                    std::os::unix::fs::symlink(&real_perl, restricted_perl_bin.path().join("perl"));

                let dash_sym_dest = tempfile::tempdir().unwrap();
                std::os::unix::fs::symlink("-old-cryo", dash_sym_dest.path().join("cryohub"))
                    .unwrap();
                let res_sym_up = std::process::Command::new("sh")
                    .arg(&script)
                    .arg("--version")
                    .arg("v9.9.9")
                    .arg("--dir")
                    .arg(dash_sym_dest.path())
                    .env("PATH", restricted_perl_bin.path())
                    .env("CRYO_RELEASE_BASE_URL", &base_url)
                    .output()
                    .unwrap();
                if cfg!(target_os = "linux") {
                    assert!(
                        res_sym_up.status.success(),
                        "Round 38 P3-3: upgrade over symlink -> -old-cryo with perl (no python3) must succeed on Linux:\n{}",
                        String::from_utf8_lossy(&res_sym_up.stderr)
                    );
                    let out_sym = std::process::Command::new(dash_sym_dest.path().join("cryohub"))
                        .output()
                        .unwrap();
                    assert_eq!(
                        String::from_utf8_lossy(&out_sym.stdout).trim(),
                        "cryohub 9.9.9",
                        "Round 38 P3-3: upgraded cryohub binary must execute cleanly"
                    );

                    let dash_sym_rb = tempfile::tempdir().unwrap();
                    std::os::unix::fs::symlink("-old-cryo", dash_sym_rb.path().join("cryohub"))
                        .unwrap();
                    let restricted_rb_bin = tempfile::tempdir().unwrap();
                    for entry in std::fs::read_dir(restricted_perl_bin.path()).unwrap() {
                        let entry = entry.unwrap();
                        if entry.file_name() == "ln" {
                            continue;
                        }
                        let _ = std::os::unix::fs::symlink(
                            entry.path(),
                            restricted_rb_bin.path().join(entry.file_name()),
                        );
                    }
                    let real_ln_path = restricted_bin.path().join("ln").canonicalize().unwrap();
                    let rb_agent_dst = dash_sym_rb
                        .path()
                        .canonicalize()
                        .unwrap()
                        .join("cryo-agent");
                    let ln_fail_script = format!(
                        "#!/bin/sh\nhas_src=0\nhas_dst=0\nfor a in \"$@\"; do\n  case \"$a\" in\n    */new/cryo-agent) has_src=1 ;;\n    '{}') has_dst=1 ;;\n  esac\ndone\nif [ \"$has_src\" -eq 1 ] && [ \"$has_dst\" -eq 1 ]; then\n  exit 1\nfi\nexec '{}' \"$@\"\n",
                        rb_agent_dst.display(),
                        real_ln_path.display()
                    );
                    let ln_shim = restricted_rb_bin.path().join("ln");
                    std::fs::write(&ln_shim, ln_fail_script).unwrap();
                    std::fs::set_permissions(&ln_shim, std::fs::Permissions::from_mode(0o755))
                        .unwrap();
                    let res_sym_rb = std::process::Command::new("sh")
                        .arg(&script)
                        .arg("--version")
                        .arg("v9.9.9")
                        .arg("--dir")
                        .arg(dash_sym_rb.path())
                        .env("PATH", restricted_rb_bin.path())
                        .env("CRYO_RELEASE_BASE_URL", &base_url)
                        .output()
                        .unwrap();
                    assert!(
                        !res_sym_rb.status.success(),
                        "Round 38 P3-3 rollback: expected ln failure on cryo-agent"
                    );
                    assert_eq!(
                        std::fs::read_link(dash_sym_rb.path().join("cryohub")).unwrap(),
                        std::path::PathBuf::from("-old-cryo"),
                        "Round 38 P3-3: rollback with perl (no python3) must restore exact -old-cryo symlink target"
                    );
                } else {
                    assert!(
                        !res_sym_up.status.success()
                            && String::from_utf8_lossy(&res_sym_up.stderr)
                                .contains("atomic exchange"),
                        "Round 71 P3-2: Perl-only in-place upgrade without python3 must refuse cleanly on non-Linux:\n{}",
                        String::from_utf8_lossy(&res_sym_up.stderr)
                    );
                    assert_eq!(
                        std::fs::read_link(dash_sym_dest.path().join("cryohub")).unwrap(),
                        std::path::PathBuf::from("-old-cryo"),
                        "Round 71 P3-2: refused Perl-only upgrade on non-Linux must leave -old-cryo intact"
                    );
                }
            }
        }
    }

    // 7a. Round 30 P2-9 + Round 31 P2-7: Another process creates a directory
    //     `install_dir/cryohub` containing a SAME-NAMED child `cryohub/cryohub`
    //     right before atomic no-replace publication -> MUST refuse the
    //     directory destination, NEVER overwrite or delete `cryohub/cryohub`,
    //     and roll back `cryo` cleanly to 9.9.9!
    {
        let dir_race = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(dir_race.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let shim_dir = tempfile::tempdir().unwrap();
        let dir_hub = dir_race.path().join("cryohub").display().to_string();
        write_publish_shims(
            shim_dir.path(),
            "*/new/cryohub",
            &dir_hub,
            &format!(
                "  rm -f '{dir_hub}'\n  mkdir -p '{dir_hub}'\n  printf 'keep' > '{dir_hub}/user-file'\n  printf 'important-user-child' > '{dir_hub}/cryohub'"
            ),
            &[],
        );

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(dir_race.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res.status.success(),
            "P2-7: atomic publication into a concurrently created directory MUST fail!"
        );
        assert!(
            dir_race.path().join("cryohub").is_dir(),
            "P2-7: external directory must remain intact"
        );
        assert_eq!(
            std::fs::read_to_string(dir_race.path().join("cryohub/user-file")).unwrap(),
            "keep",
            "P2-7: external files inside directory must remain untouched"
        );
        assert_eq!(
            std::fs::read_to_string(dir_race.path().join("cryohub/cryohub")).unwrap(),
            "important-user-child",
            "P2-7: same-named child inside external directory MUST NEVER be overwritten or deleted!"
        );
        let out_cryo = std::process::Command::new(dir_race.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_cryo.stdout).trim(),
            "cryo 9.9.9",
            "P2-7: previously published `cryo` must roll back cleanly to 9.9.9"
        );
    }

    // 7b. Round 32 P2-3: Destination becomes a directory RIGHT BEFORE rollback's
    //     `restore_path_if_absent` restores `backup/cryo` into `dst/cryo` ->
    //     rollback MUST refuse the directory target (NEVER create `cryo/cryo`
    //     inside the directory!), preserve the backup, and report incomplete rollback!
    {
        let rb_dir_race = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(rb_dir_race.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let shim_dir = tempfile::tempdir().unwrap();
        let rb_hub_hit = shim_dir.path().join("rb-hub-hit");
        let rb_dir_canon = std::fs::canonicalize(rb_dir_race.path()).unwrap();
        let rb_cryo = rb_dir_canon.join("cryo").display().to_string();
        let rb_hub = rb_dir_canon.join("cryohub").display().to_string();
        for tool in ["mv", "ln", "perl", "python3"] {
            if let Some(real_tool) = find_on_path(tool) {
                let real_str = real_tool.display().to_string();
                let script_body = format!(
                    "#!/bin/sh\nhas_hub_src=0; has_hub_dst=0\nhas_bak_src=0; has_cryo_dst=0\nfor a in \"$@\"; do\n  case \"$a\" in\n    */new/cryohub) has_hub_src=1 ;;\n    '{rb_hub}') has_hub_dst=1 ;;\n    */pre/cryo|*/backup/cryo) has_bak_src=1 ;;\n    '{rb_cryo}') has_cryo_dst=1 ;;\n  esac\ndone\nif [ \"$has_hub_src\" -eq 1 ] && [ \"$has_hub_dst\" -eq 1 ]; then\n  printf 'hit' > '{hub_hit}'\n  exit 1\nfi\nif [ -f '{hub_hit}' ] && [ \"$has_bak_src\" -eq 1 ] && [ \"$has_cryo_dst\" -eq 1 ]; then\n  rm -f '{rb_cryo}'\n  mkdir -p '{rb_cryo}'\n  printf 'keep-dir-child' > '{rb_cryo}/user-file'\nfi\nexec '{real_str}' \"$@\"\n",
                    hub_hit = rb_hub_hit.display(),
                );
                let p = shim_dir.path().join(tool);
                std::fs::write(&p, script_body).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(rb_dir_race.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(!res.status.success());
        assert!(rb_dir_race.path().join("cryo").is_dir());
        assert!(
            !rb_dir_race.path().join("cryo/cryo").exists(),
            "P2-3: rollback restore MUST NEVER create a child inside a concurrently created directory!"
        );
        assert_eq!(
            std::fs::read_to_string(rb_dir_race.path().join("cryo/user-file")).unwrap(),
            "keep-dir-child"
        );
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            (stderr.contains("failed to restore original inode of cryo")
                || stderr.contains("failed to restore backup of cryo")
                || stderr.contains("modified, removed, or replaced externally before rollback"))
                && stderr.contains("was incomplete"),
            "P2-3: directory collision during rollback restore must report incomplete rollback:\n{stderr}"
        );
    }

    // 7c. Round 33 P3-2 + Round 34 P3-3: Existing symlink destination whose
    //     target ENDS IN A NEWLINE MUST actually be replaced during publication,
    //     reach the forced `cryohub` failure, complete rollback cleanly, and
    //     restore its exact trailing newline!
    {
        let sym_nl_dir = tempfile::tempdir().unwrap();
        let target_with_nl = std::path::PathBuf::from("/tmp/cryo-symlink-target-nl\n");
        std::os::unix::fs::symlink(&target_with_nl, sym_nl_dir.path().join("cryo")).unwrap();

        let shim_dir = tempfile::tempdir().unwrap();
        let hit_marker = shim_dir.path().join("forced-hub-fail-hit");
        let sym_hub = sym_nl_dir.path().join("cryohub").display().to_string();
        write_publish_shims(
            shim_dir.path(),
            "*/new/cryohub",
            &sym_hub,
            &format!("  printf 'hit' > '{}'\n  exit 1", hit_marker.display()),
            &[],
        );

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(sym_nl_dir.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(!res.status.success());
        assert!(
            hit_marker.exists(),
            "P3-3: installer must have backed up & replaced the trailing-newline symlink and reached the forced cryohub failure:\n{stderr}"
        );
        assert!(
            stderr.contains("rolled back partial installation"),
            "P3-3: rollback must complete cleanly after replacing trailing-newline symlink:\n{stderr}"
        );
        assert_eq!(
            std::fs::read_link(sym_nl_dir.path().join("cryo")).unwrap(),
            target_with_nl,
            "P3-2: symlink backup/restore must preserve trailing newlines in symlink targets"
        );
    }

    // 8. Round 31 P2-8: External writer replaces `cryo` DURING `sha256_file` in
    //    `verify_published_dest` (so pre-hash inode AND hash of the old open
    //    file both matched!) -> post-hash inode recheck MUST catch the change,
    //    refuse to commit, and preserve the external replacement intact!
    {
        let hash_race_dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(hash_race_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let (sha_tool_name, real_sha_tool) = if let Some(p) = find_on_path("sha256sum") {
            ("sha256sum", p)
        } else if let Some(p) = find_on_path("shasum") {
            ("shasum", p)
        } else {
            (
                "openssl",
                find_on_path("openssl").expect("sha256 tool on PATH"),
            )
        };
        let shim_dir = tempfile::tempdir().unwrap();
        let fired_flag = shim_dir.path().join("fired");
        let sha_shim = shim_dir.path().join(sha_tool_name);
        std::fs::write(
            &sha_shim,
            format!(
                "#!/bin/sh\nout=\"$('{}' \"$@\")\"\nrc=$?\nfor a in \"$@\"; do\n  case \"$a\" in\n    */iso/verify-cryo|'{dst}/cryo')\n      if [ ! -f '{fired}' ]; then\n        : > '{fired}'\n        printf '#!/bin/sh\\necho replaced-during-hash\\n' > '{dst}/.ext-hash.tmp'\n        chmod 755 '{dst}/.ext-hash.tmp'\n        '{}' -f '{dst}/.ext-hash.tmp' '{dst}/cryo'\n      fi\n      ;;\n  esac\ndone\nprintf '%s\\n' \"$out\"\nexit $rc\n",
                real_sha_tool.display(),
                real_mv.display(),
                dst = hash_race_dir.path().display(),
                fired = fired_flag.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sha_shim, std::fs::Permissions::from_mode(0o755)).unwrap();

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(hash_race_dir.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res.status.success(),
            "P2-8: destination replaced mid-hash MUST fail post-hash inode verification!"
        );
        let out_cryo = std::process::Command::new(hash_race_dir.path().join("cryo"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out_cryo.stdout).trim(),
            "replaced-during-hash",
            "P2-8: external replacement arriving mid-hash MUST be preserved untouched!"
        );
    }

    // 8b. Round 32 P2-6: Failing SHA-256 command during staged/published
    //     verification MUST fail closed (NEVER accept empty-string equality)!
    {
        let bad_sha_dir = tempfile::tempdir().unwrap();
        let (sha_tool_name, real_sha_tool) = if let Some(p) = find_on_path("sha256sum") {
            ("sha256sum", p)
        } else if let Some(p) = find_on_path("shasum") {
            ("shasum", p)
        } else {
            (
                "openssl",
                find_on_path("openssl").expect("sha256 tool on PATH"),
            )
        };
        let shim_dir = tempfile::tempdir().unwrap();
        let sha_shim = shim_dir.path().join(sha_tool_name);
        // Allow archive verification to succeed, then fail on staged/published binary hashing!
        std::fs::write(
            &sha_shim,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    */new/*|*/iso/*|*/backup/*) exit 1 ;;\n  esac\ndone\nexec '{}' \"$@\"\n",
                real_sha_tool.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sha_shim, std::fs::Permissions::from_mode(0o755)).unwrap();

        let p = format!("{}:{host_path}", shim_dir.path().display());
        let res = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(bad_sha_dir.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            !res.status.success(),
            "P2-6: failing sha256 command MUST NOT produce empty-digest verification match!"
        );
        assert!(
            !bad_sha_dir.path().join("cryo").exists(),
            "P2-6: failed staged hashing must abort before publishing binaries"
        );
    }

    // 9. Round 31 P2-9 + Round 32 P3-5: Destination becomes a FIFO between
    //    initial pre-check and `backup_existing_dest` -> installer MUST reject
    //    it immediately without blocking (enforced via bounded child-process
    //    wait + kill on timeout!).
    {
        let fifo_dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.9")
            .arg("--dir")
            .arg(fifo_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init.status.success());

        let real_chmod = find_on_path("chmod").expect("chmod on PATH");
        let shim_dir = tempfile::tempdir().unwrap();
        let chmod_shim = shim_dir.path().join("chmod");
        std::fs::write(
            &chmod_shim,
            format!(
                "#!/bin/sh\n'{}' \"$@\"\nrc=$?\nfor a in \"$@\"; do\n  case \"$a\" in\n    */new/cryohub)\n      rm -f '{dst}/cryohub'\n      mkfifo '{dst}/cryohub'\n      ;;\n  esac\ndone\nexit $rc\n",
                real_chmod.display(),
                dst = fifo_dir.path().display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&chmod_shim, std::fs::Permissions::from_mode(0o755)).unwrap();

        let p = format!("{}:{host_path}", shim_dir.path().display());
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sh")
            .arg(&script)
            .arg("--version")
            .arg("v9.9.8")
            .arg("--dir")
            .arg(fifo_dir.path())
            .env("PATH", p)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let child_pgid = child.id() as i32;
        let (se_tx, se_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let stderr_reader = child.stderr.take().map(|mut se| {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = Vec::new();
                let _ = se.read_to_end(&mut buf);
                let _ = se_tx.send(buf);
            })
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() >= deadline {
                // Terminate the ENTIRE process group so blocked descendants
                // cannot survive or hold stderr pipes open (Round 33 P3-4).
                unsafe {
                    let _ = libc::kill(-child_pgid, libc::SIGKILL);
                }
                let _ = child.wait();
                panic!("P2-9/P3-4: install.sh hung past 10s deadline on backup-time FIFO race!");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // Reap any straggler descendants before draining stderr with a bounded timeout.
        unsafe {
            let _ = libc::kill(-child_pgid, libc::SIGKILL);
        }
        let stderr_bytes = se_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("P3-4: stderr reader must finish promptly after process group termination");
        if let Some(h) = stderr_reader {
            let _ = h.join();
        }
        assert!(
            !status.success(),
            "P2-9: destination replaced with FIFO before backup MUST fail!"
        );
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        assert!(
            stderr.contains("not a regular file") || stderr.contains("non-regular"),
            "P2-9: expected non-regular destination error on stderr:\n{stderr}"
        );
    }

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[cfg(unix)]
#[test]
fn cryohub_setup_restores_pty_echo_on_signals_during_voice_secret_prompt() {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    for (sig, sig_name) in [(libc::SIGINT, "SIGINT"), (libc::SIGHUP, "SIGHUP")] {
        let home = tempfile::tempdir().unwrap();
        let cfg_dir = home.path().join("config");
        let state_dir = home.path().join("state");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let mut master_file = unsafe { File::from_raw_fd(master) };
        let slave_stdin = unsafe { File::from_raw_fd(slave) };
        let slave_stdout = slave_stdin.try_clone().unwrap();
        let slave_stderr = slave_stdin.try_clone().unwrap();
        let slave_inspect = slave_stdin.try_clone().unwrap();

        // Put master in nonblocking mode so we can read output incrementally.
        unsafe {
            let flags = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }

        #[allow(deprecated)]
        let bin = assert_cmd::cargo::cargo_bin("cryohub");
        let mut cmd = std::process::Command::new(bin);
        cmd.args(["setup", "--default-agent", "sh", "--no-tailscale"])
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", &cfg_dir)
            .env("XDG_STATE_HOME", &state_dir)
            .stdin(Stdio::from(slave_stdin))
            .stdout(Stdio::from(slave_stdout))
            .stderr(Stdio::from(slave_stderr));
        // Ensure child starts with default signal dispositions even if the test
        // harness inherited SIG_IGN (preventing an unbounded wait).
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();

        let read_until = |master_file: &mut File, needle: &str, timeout: Duration| -> String {
            let deadline = Instant::now() + timeout;
            let mut acc = String::new();
            let mut buf = [0u8; 512];
            while Instant::now() < deadline {
                match master_file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if acc.contains(needle) {
                            return acc;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
            acc
        };

        let p1 = read_until(&mut master_file, "[y/N]:", Duration::from_secs(5));
        assert!(
            p1.contains("Voice Room agent"),
            "({sig_name}) did not reach voice prompt: {p1}"
        );
        master_file.write_all(b"y\n").unwrap();
        master_file.flush().unwrap();

        let p2 = read_until(&mut master_file, "API key", Duration::from_secs(5));
        assert!(
            p2.contains("API key"),
            "({sig_name}) did not reach hidden API key prompt: {p2}"
        );

        // While waiting at the hidden API key prompt, ECHO must be disabled.
        let mut during: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(slave_inspect.as_raw_fd(), &mut during) },
            0
        );
        assert_eq!(
            during.c_lflag & libc::ECHO,
            0,
            "({sig_name}) ECHO should be OFF during secret prompt"
        );

        // Send termination signal and wait with a strict upper bound.
        unsafe {
            libc::kill(child.id() as libc::pid_t, sig);
        }
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        let exited = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= exit_deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(
            exited.is_some(),
            "({sig_name}) cryohub setup did not terminate within 5s"
        );

        // After signal termination, ECHO must be restored ON.
        let mut after: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(slave_inspect.as_raw_fd(), &mut after) },
            0
        );
        assert_ne!(
            after.c_lflag & libc::ECHO,
            0,
            "({sig_name}) ECHO must be restored ON after signal during secret prompt"
        );
    }
}

#[cfg(unix)]
#[test]
fn install_sh_handles_cdpath_and_lock_signal_races() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command as StdCommand;

    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let installer = repo_root.join("docs/public/install.sh");

    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let target = match (os, arch) {
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        _ => return,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tag = "v0.4.0";
    let pkg_name = format!("cryochamber-{tag}-{target}");
    let pkg_dir = tmp.path().join("pkg").join(&pkg_name);
    std::fs::create_dir_all(&pkg_dir).unwrap();
    for bin in ["cryo", "cryohub", "cryo-agent"] {
        let p = pkg_dir.join(bin);
        std::fs::write(&p, format!("#!/bin/sh\necho {bin}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let dist_dir = tmp.path().join("dist");
    std::fs::create_dir_all(&dist_dir).unwrap();
    let archive_name = format!("{pkg_name}.tar.gz");
    let archive_path = dist_dir.join(&archive_name);
    assert!(StdCommand::new("tar")
        .args([
            "-C",
            tmp.path().join("pkg").to_str().unwrap(),
            "-czf",
            archive_path.to_str().unwrap(),
            &pkg_name,
        ])
        .status()
        .unwrap()
        .success());

    // Compute exact SHA-256 checksum matching the host's sha256 tool.
    let sha_out = StdCommand::new("/bin/sh")
        .args([
            "-c",
            "if command -v sha256sum >/dev/null 2>&1; then sha256sum \"$1\"; else shasum -a 256 \"$1\"; fi",
            "--",
            archive_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(sha_out.status.success());
    let sha_hex = String::from_utf8(sha_out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    std::fs::write(
        dist_dir.join(format!("{archive_name}.sha256")),
        format!("{sha_hex}  {archive_name}\n"),
    )
    .unwrap();

    // Stub `curl` serving local files from `dist_dir` (no network needed).
    let base_stubs = tmp.path().join("stubs_base");
    std::fs::create_dir_all(&base_stubs).unwrap();
    let curl_stub = base_stubs.join("curl");
    std::fs::write(
        &curl_stub,
        format!(
            "#!/bin/sh\nout=\"\"\nurl=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -o) out=\"$2\"; shift 2 ;;\n    https://*) url=\"$1\"; shift ;;\n    *) shift ;;\n  esac\ndone\nbase=\"$(basename \"$url\")\"\ncp '{}/'\"$base\" \"$out\"\n",
            dist_dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&curl_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let find_real = |name: &str| -> String {
        let out = StdCommand::new("/bin/sh")
            .args(["-c", &format!("command -v {name}")])
            .env("PATH", &sys_path)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let real_mkdir = find_real("mkdir");
    let real_rmdir = find_real("rmdir");

    // 1. Exported CDPATH + relative destination must NOT corrupt INSTALL_DIR_ABS.
    let work1 = tmp.path().join("work1");
    let cdpath_dir = tmp.path().join("cdpath_trap");
    std::fs::create_dir_all(&work1).unwrap();
    std::fs::create_dir_all(cdpath_dir.join("relbin")).unwrap();
    let st1 = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", "relbin"])
        .current_dir(&work1)
        .env("PATH", format!("{}:{sys_path}", base_stubs.display()))
        .env("CDPATH", &cdpath_dir)
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(
        st1.status.success(),
        "CDPATH install failed: {}",
        String::from_utf8_lossy(&st1.stderr)
    );
    assert!(work1.join("relbin/cryohub").is_file());
    assert!(!cdpath_dir.join("relbin/cryohub").exists());

    let real_cp = find_real("cp");

    // 2. Process-group-style SIGTERM hitting BOTH external `mkdir` child ($$) AND
    //    parent ($PPID) right after lock directory creation: SIG_IGN protects
    //    `mkdir` across execve(2) so ownership IS recorded and NO stale lock remains.
    let stubs_acq = tmp.path().join("stubs_acq");
    std::fs::create_dir_all(&stubs_acq).unwrap();
    std::fs::copy(&curl_stub, stubs_acq.join("curl")).unwrap();
    let mkdir_stub = stubs_acq.join("mkdir");
    std::fs::write(
        &mkdir_stub,
        format!(
            "#!/bin/sh\n'{real_mkdir}' \"$@\"\nrc=$?\ncase \"$*\" in\n  *.cryochamber-install.lock*)\n    kill -TERM \"$PPID\" \"$$\" 2>/dev/null || true\n    ;;\nesac\nexit $rc\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mkdir_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let dest2 = tmp.path().join("dest_acq");
    let st2 = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest2.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_acq.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(
        st2.status.success(),
        "protected lock acquisition should survive group-wide SIGTERM without dying mid-mkdir: {}",
        String::from_utf8_lossy(&st2.stderr)
    );
    assert!(
        !dest2.join(".cryochamber-install.lock").exists(),
        "stale lock directory was left behind after child+parent SIGTERM during acquisition"
    );

    // 3. Process-group-style SIGTERM arriving right after lock acquisition
    //    (during staging `cp`): installer aborts cleanly AND releases the lock.
    let stubs_mid = tmp.path().join("stubs_mid");
    std::fs::create_dir_all(&stubs_mid).unwrap();
    std::fs::copy(&curl_stub, stubs_mid.join("curl")).unwrap();
    let cp_stub = stubs_mid.join("cp");
    std::fs::write(
        &cp_stub,
        format!(
            "#!/bin/sh\n'{real_cp}' \"$@\"\nrc=$?\ncase \"$*\" in\n  *.cryochamber-install.*)\n    kill -TERM \"$PPID\" \"$$\" 2>/dev/null || true\n    ;;\nesac\nexit $rc\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cp_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let dest_mid = tmp.path().join("dest_mid");
    let st_mid = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest_mid.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_mid.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert_eq!(
        st_mid.status.code(),
        Some(130),
        "Round 44 P3-4: SIGTERM arriving at installer during staging must run signal trap and exit 130, got {:?}, stderr:\n{}",
        st_mid.status.code(),
        String::from_utf8_lossy(&st_mid.stderr)
    );
    assert!(
        !dest_mid.join(".cryochamber-install.lock").exists(),
        "lock directory was not cleaned up on SIGTERM during staging"
    );

    // 4. Child+parent SIGTERM immediately after rmdir releases lock while a
    //    competing installer acquires it: cleanup MUST NOT remove the new lock.
    let stubs_rel = tmp.path().join("stubs_rel");
    std::fs::create_dir_all(&stubs_rel).unwrap();
    std::fs::copy(&curl_stub, stubs_rel.join("curl")).unwrap();
    let rmdir_stub = stubs_rel.join("rmdir");
    std::fs::write(
        &rmdir_stub,
        format!(
            "#!/bin/sh\n'{real_rmdir}' \"$@\"\nrc=$?\ncase \"$1\" in\n  *.cryochamber-install.lock)\n    '{real_mkdir}' \"$1\"\n    kill -TERM \"$PPID\" \"$$\" 2>/dev/null || true\n    ;;\nesac\nexit $rc\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&rmdir_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let dest3 = tmp.path().join("dest_rel");
    let _st3 = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest3.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_rel.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(
        dest3.join(".cryochamber-install.lock").is_dir(),
        "cleanup removed a competing installer's newly acquired empty lock dir!"
    );
    let _ = std::fs::remove_dir_all(dest3.join(".cryochamber-install.lock"));

    // 5. Credential-bearing mirror URLs (insecure or failing download) MUST NOT
    //    leak passwords, queries, or opaque paths into stderr.
    let st_insecure = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest3.to_str().unwrap()])
        .env(
            "CRYO_RELEASE_BASE_URL",
            "http://alice:EXAMPLE_SENTINEL@example.invalid/secret-mirror-path?tok=QUERY_SECRET",
        )
        .output()
        .unwrap();
    assert!(!st_insecure.status.success());
    let stderr_insecure = String::from_utf8_lossy(&st_insecure.stderr).to_ascii_lowercase();
    assert!(
        !stderr_insecure.contains("example_sentinel"),
        "insecure URL error leaked password: {stderr_insecure}"
    );
    assert!(
        !stderr_insecure.contains("secret-mirror-path"),
        "insecure URL error leaked path: {stderr_insecure}"
    );
    assert!(
        !stderr_insecure.contains("query_secret"),
        "insecure URL error leaked query: {stderr_insecure}"
    );

    let stubs_fail = tmp.path().join("stubs_fail");
    std::fs::create_dir_all(&stubs_fail).unwrap();
    let fail_curl = stubs_fail.join("curl");
    // Mirror real curl 8.x stderr output which prints raw URL arguments on failure!
    std::fs::write(
        &fail_curl,
        "#!/bin/sh\nprintf 'curl: (3) URL rejected: %s\\n' \"$*\" >&2\nexit 3\n",
    )
    .unwrap();
    std::fs::set_permissions(&fail_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let st_dl_fail = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest3.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_fail.display()))
        .env(
            "CRYO_RELEASE_BASE_URL",
            "https://alice:EXAMPLE_SENTINEL@example.invalid/secret-mirror-path?tok=QUERY_SECRET",
        )
        .output()
        .unwrap();
    assert!(!st_dl_fail.status.success());
    let stderr_dl = String::from_utf8_lossy(&st_dl_fail.stderr).to_ascii_lowercase();
    assert!(
        !stderr_dl.contains("example_sentinel"),
        "download failure leaked password: {stderr_dl}"
    );
    assert!(
        !stderr_dl.contains("secret-mirror-path"),
        "download failure leaked path: {stderr_dl}"
    );
    assert!(
        !stderr_dl.contains("query_secret"),
        "download failure leaked query: {stderr_dl}"
    );

    // Latest-release resolution failure MUST also suppress child curl stderr
    // and sanitize URL components (Round 42 P3-4: clear inherited overrides).
    let st_latest_fail = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--dir", dest3.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_fail.display()))
        .env("CRYO_REPO", "org/secret-repo-slug?tok=LATEST_SECRET")
        .env_remove("CRYO_VERSION")
        .env_remove("CRYO_RELEASE_BASE_URL")
        .output()
        .unwrap();
    assert!(!st_latest_fail.status.success());
    let stderr_latest = String::from_utf8_lossy(&st_latest_fail.stderr).to_ascii_lowercase();
    assert!(
        stderr_latest.contains("failed to resolve latest release from https://github.com"),
        "Round 42 P3-4: expected sanitized latest-release resolution error: {stderr_latest}"
    );
    assert!(
        !stderr_latest.contains("latest_secret"),
        "latest-release error leaked query: {stderr_latest}"
    );
    assert!(
        !stderr_latest.contains("secret-repo-slug"),
        "latest-release error leaked repo path: {stderr_latest}"
    );

    // Successful redirect with a query-bearing malformed tag MUST NOT leak the
    // redirect query or untrusted tag string in validation stderr (P2-5, Round 42 P3-4).
    let stubs_redir = tmp.path().join("stubs_redir");
    std::fs::create_dir_all(&stubs_redir).unwrap();
    let redir_curl = stubs_redir.join("curl");
    std::fs::write(
        &redir_curl,
        "#!/bin/sh\nprintf 'https://github.com/GiggleLiu/cryochamber/releases/tag/badtag?session=REDIRECT_SECRET'\n",
    )
    .unwrap();
    std::fs::set_permissions(&redir_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let st_redir = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--dir", dest3.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_redir.display()))
        .env_remove("CRYO_VERSION")
        .env_remove("CRYO_RELEASE_BASE_URL")
        .env_remove("CRYO_REPO")
        .output()
        .unwrap();
    assert!(!st_redir.status.success());
    let stderr_redir = String::from_utf8_lossy(&st_redir.stderr).to_ascii_lowercase();
    assert!(
        stderr_redir.contains("resolved latest-release url did not contain a valid version tag"),
        "Round 42 P3-4: expected sanitized malformed-tag diagnostic: {stderr_redir}"
    );
    assert!(
        !stderr_redir.contains("redirect_secret"),
        "latest-release redirect leaked query parameter: {stderr_redir}"
    );
    assert!(
        !stderr_redir.contains("badtag"),
        "latest-release redirect echoed untrusted tag: {stderr_redir}"
    );

    // 6. Failed staging-directory removal (`rm -rf "$STAGE_DIR"`) MUST NOT
    //    abort cleanup or post-commit before `release_lock` runs!
    let real_rm = find_real("rm");
    let stubs_rm_fail = tmp.path().join("stubs_rm_fail");
    std::fs::create_dir_all(&stubs_rm_fail).unwrap();
    std::fs::copy(&curl_stub, stubs_rm_fail.join("curl")).unwrap();
    let rm_stub = stubs_rm_fail.join("rm");
    std::fs::write(
        &rm_stub,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *-rf*.cryochamber-install.*)\n    exit 1\n    ;;\nesac\nexec '{real_rm}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&rm_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 6a. Post-commit staging `rm -rf` failure still releases lock.
    let dest_rm_ok = tmp.path().join("dest_rm_ok");
    let st_rm_ok = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest_rm_ok.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_rm_fail.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(
        st_rm_ok.status.success(),
        "post-commit staging rm failure should warn and still succeed: {}",
        String::from_utf8_lossy(&st_rm_ok.stderr)
    );
    assert!(
        !dest_rm_ok.join(".cryochamber-install.lock").exists(),
        "lock was stranded when post-commit staging rm failed"
    );

    // 6b. Rollback/cleanup staging `rm -rf` failure on SIGTERM still releases lock.
    let stubs_rm_term = tmp.path().join("stubs_rm_term");
    std::fs::create_dir_all(&stubs_rm_term).unwrap();
    std::fs::copy(&curl_stub, stubs_rm_term.join("curl")).unwrap();
    std::fs::copy(&cp_stub, stubs_rm_term.join("cp")).unwrap();
    std::fs::copy(&rm_stub, stubs_rm_term.join("rm")).unwrap();
    let dest_rm_term = tmp.path().join("dest_rm_term");
    let st_rm_term = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest_rm_term.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_rm_term.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(!st_rm_term.status.success());
    assert!(
        !dest_rm_term.join(".cryochamber-install.lock").exists(),
        "lock was stranded when cleanup() staging rm failed under set -e"
    );

    // 7. Failed removal of a newly installed binary during rollback MUST report
    //    incomplete rollback instead of claiming rollback succeeded (P2-6, Round 31 P2-7/P2-8).
    let stubs_rb_rm = tmp.path().join("stubs_rb_rm");
    std::fs::create_dir_all(&stubs_rb_rm).unwrap();
    std::fs::copy(&curl_stub, stubs_rb_rm.join("curl")).unwrap();
    let dest_rb_rm = tmp.path().join("dest_rb_rm");
    let tmp_canon = std::fs::canonicalize(tmp.path()).unwrap();
    let dest_rb_hub = tmp_canon
        .join("dest_rb_rm")
        .join("cryohub")
        .display()
        .to_string();
    for tool in ["ln", "perl", "python3"] {
        if sys_path
            .split(':')
            .any(|d| std::path::Path::new(d).join(tool).is_file())
        {
            let real_tool = find_real(tool);
            let stub = stubs_rb_rm.join(tool);
            std::fs::write(
                &stub,
                format!(
                    "#!/bin/sh\nhas_src=0; has_dst=0\nfor a in \"$@\"; do\n  case \"$a\" in\n    */new/cryohub) has_src=1 ;;\n    '{dest_rb_hub}') has_dst=1 ;;\n  esac\ndone\nif [ \"$has_src\" -eq 1 ] && [ \"$has_dst\" -eq 1 ]; then\n  exit 1\nfi\nexec '{real_tool}' \"$@\"\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let rm_dest_fail = stubs_rb_rm.join("rm");
    std::fs::write(
        &rm_dest_fail,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  */iso/cryo|*/dest_rb_rm/cryo)\n    exit 1\n    ;;\nesac\nexec '{real_rm}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&rm_dest_fail, std::fs::Permissions::from_mode(0o755)).unwrap();

    let st_rb_rm = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest_rb_rm.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", stubs_rb_rm.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(!st_rb_rm.status.success());
    let stderr_rb_rm = String::from_utf8_lossy(&st_rb_rm.stderr);
    assert!(
        stderr_rb_rm.contains("failed to remove isolated staged binary")
            && stderr_rb_rm.contains("was incomplete"),
        "expected incomplete-rollback diagnostic when isolated binary rm fails, got:\n{stderr_rb_rm}"
    );
    assert!(
        !stderr_rb_rm.contains("rolled back partial installation"),
        "must NOT claim rollback succeeded when destination rm failed:\n{stderr_rb_rm}"
    );
    assert!(
        !dest_rb_rm.join(".cryochamber-install.lock").exists(),
        "lock must still be released after incomplete rollback"
    );

    // 8. Destination preflight MUST reject special files such as FIFOs before
    //    backup `cp -P` can block while holding the install lock (P3-1).
    let dest_fifo = tmp.path().join("dest_fifo");
    std::fs::create_dir_all(&dest_fifo).unwrap();
    let fifo_path = dest_fifo.join("cryohub");
    let mkfifo_status = StdCommand::new("mkfifo").arg(&fifo_path).status().unwrap();
    assert!(mkfifo_status.success());
    let st_fifo = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest_fifo.to_str().unwrap()])
        .env("PATH", format!("{}:{sys_path}", base_stubs.display()))
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(!st_fifo.status.success());
    let stderr_fifo = String::from_utf8_lossy(&st_fifo.stderr);
    assert!(
        stderr_fifo.contains("not a regular file or symlink"),
        "expected FIFO preflight rejection, got:\n{stderr_fifo}"
    );
    assert!(!dest_fifo.join(".cryochamber-install.lock").exists());

    // 9. Round 19 P3-3: When another `cryohub` binary takes precedence earlier
    //    on PATH than `--dir`, `install.sh` MUST warn and print the newly
    //    installed executable's quoted absolute path in Next steps!
    let older_bin = tmp.path().join("older_bin");
    std::fs::create_dir_all(&older_bin).unwrap();
    let older_hub = older_bin.join("cryohub");
    std::fs::write(&older_hub, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&older_hub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dest_prec = tmp.path().join("dest_prec");
    std::fs::create_dir_all(&dest_prec).unwrap();
    let st_prec = StdCommand::new("/bin/sh")
        .arg(&installer)
        .args(["--version", tag, "--dir", dest_prec.to_str().unwrap()])
        .env(
            "PATH",
            format!(
                "{}:{}:{}:{sys_path}",
                older_bin.display(),
                base_stubs.display(),
                dest_prec.display()
            ),
        )
        .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
        .output()
        .unwrap();
    assert!(
        st_prec.status.success(),
        "precedence test install failed: {}",
        String::from_utf8_lossy(&st_prec.stderr)
    );
    let stdout_prec = String::from_utf8_lossy(&st_prec.stdout);
    let installed_hub = dest_prec.canonicalize().unwrap().join("cryohub");
    assert!(
        stdout_prec.contains("currently resolves to")
            && stdout_prec.contains(&format!("'{}' setup", installed_hub.display())),
        "expected precedence warning and quoted absolute path in Next steps:\n{stdout_prec}"
    );

    // 10. Round 19 P3-4: Read-only install dir (non-root) MUST fail immediately
    //     with a lock-creation/permission error instead of sleeping 30s and
    //     misreporting lock contention!
    if StdCommand::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|u| u.trim() != "0")
    {
        let dest_ro = tmp.path().join("dest_ro");
        std::fs::create_dir_all(&dest_ro).unwrap();
        std::fs::set_permissions(&dest_ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        let t0 = std::time::Instant::now();
        let st_ro = StdCommand::new("/bin/sh")
            .arg(&installer)
            .args(["--version", tag, "--dir", dest_ro.to_str().unwrap()])
            .env("PATH", format!("{}:{sys_path}", base_stubs.display()))
            .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
            .output()
            .unwrap();
        let elapsed = t0.elapsed();
        std::fs::set_permissions(&dest_ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!st_ro.status.success());
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "read-only install dir should fail immediately, took {elapsed:?}"
        );
        let stderr_ro = String::from_utf8_lossy(&st_ro.stderr);
        assert!(
            stderr_ro.contains("cannot create install lock")
                && !stderr_ro.contains("another Cryochamber installation"),
            "expected immediate permission/lock-creation error, got:\n{stderr_ro}"
        );
    }

    // 11. Round 21 P3-2: When PATH contains a symlink to `--dir` (like `/bin`
    //     -> `/usr/bin` or macOS `/var` -> `/private/var`), `install.sh` MUST
    //     compare canonical directory identities and emit NO false PATH or
    //     precedence warnings, printing bare `cryohub setup` in Next steps!
    {
        let dest_real = tmp.path().join("dest_real_sym");
        std::fs::create_dir_all(&dest_real).unwrap();
        let path_alias = tmp.path().join("dest_alias_sym");
        std::os::unix::fs::symlink(&dest_real, &path_alias).unwrap();
        let st_sym = StdCommand::new("/bin/sh")
            .arg(&installer)
            .args(["--version", tag, "--dir", dest_real.to_str().unwrap()])
            .env(
                "PATH",
                format!(
                    "{}:{}:{sys_path}",
                    path_alias.display(),
                    base_stubs.display()
                ),
            )
            .env("CRYO_RELEASE_BASE_URL", "https://example.invalid/releases")
            .output()
            .unwrap();
        assert!(
            st_sym.status.success(),
            "symlinked PATH install failed: {}",
            String::from_utf8_lossy(&st_sym.stderr)
        );
        let stdout_sym = String::from_utf8_lossy(&st_sym.stdout);
        assert!(
            !stdout_sym.contains("not on your PATH")
                && !stdout_sym.contains("currently resolves to")
                && !stdout_sym.contains("takes precedence")
                && stdout_sym.contains("  cryohub setup"),
            "symlinked PATH dir pointing to --dir must NOT produce false warnings:\n{stdout_sym}"
        );
    }

    // 12. Round 21 P3-3: `--help` MUST succeed even when HOME and
    //     CRYO_INSTALL_DIR are both unset, and running without `--dir` when
    //     HOME is unset must report a clean error instead of an unbound variable!
    {
        let st_help = StdCommand::new("/bin/sh")
            .arg(&installer)
            .arg("--help")
            .env_remove("HOME")
            .env_remove("CRYO_INSTALL_DIR")
            .output()
            .unwrap();
        assert!(
            st_help.status.success(),
            "install.sh --help with HOME unset must succeed, stderr: {}",
            String::from_utf8_lossy(&st_help.stderr)
        );
        let stdout_help = String::from_utf8_lossy(&st_help.stdout);
        assert!(
            stdout_help.contains("Usage:"),
            "expected usage output for --help, got:\n{stdout_help}"
        );

        let st_nohome = StdCommand::new("/bin/sh")
            .arg(&installer)
            .env_remove("HOME")
            .env_remove("CRYO_INSTALL_DIR")
            .output()
            .unwrap();
        assert!(!st_nohome.status.success());
        let stderr_nohome = String::from_utf8_lossy(&st_nohome.stderr);
        assert!(
            stderr_nohome.contains("HOME is not set"),
            "expected clean HOME-unset error instead of unbound variable, got:\n{stderr_nohome}"
        );
    }
}

#[test]
fn cryo_web_subcommand_is_gone() {
    let tmp = tempfile::tempdir().unwrap();

    // Clap reports unknown subcommands as "unrecognized subcommand".
    #[allow(deprecated)]
    Command::cargo_bin("cryo")
        .unwrap()
        .current_dir(tmp.path())
        .arg("web")
        .assert()
        .failure()
        .stderr(contains("unrecognized subcommand"));
}

#[cfg(unix)]
#[test]
fn round44_p2_5_in_place_upgrade_preserves_running_daemon_cryo_agent_path() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command as StdCommand;

    let tmp = tempfile::tempdir().unwrap();
    let install_dir = tmp.path().join("install-bin");
    let chamber_dir = tmp.path().join("chamber");
    let xdg_config = tmp.path().join("xdg-config");
    let xdg_state = tmp.path().join("xdg-state");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&install_dir).unwrap();
    std::fs::create_dir_all(&chamber_dir).unwrap();
    std::fs::create_dir_all(&xdg_config).unwrap();
    std::fs::create_dir_all(&xdg_state).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    #[allow(deprecated)]
    let src_cryo = assert_cmd::cargo::cargo_bin("cryo");
    #[allow(deprecated)]
    let src_agent = assert_cmd::cargo::cargo_bin("cryo-agent");

    let installed_cryo = install_dir.join("cryo");
    let installed_agent = install_dir.join("cryo-agent");
    std::fs::copy(&src_cryo, &installed_cryo).unwrap();
    std::fs::copy(&src_agent, &installed_agent).unwrap();
    std::fs::set_permissions(&installed_cryo, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&installed_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Place the probe script and log inside a directory containing BOTH a space
    // and an apostrophe, quote the agent command via `shell_words::quote`, and
    // pass the log location via env var so spaces/apostrophes in TMPDIR or
    // paths can never break script generation or `shell_words::split` (Round 46 P3-7).
    let probe_dir = tmp.path().join("probe 'dir'");
    std::fs::create_dir_all(&probe_dir).unwrap();
    let resolved_log = probe_dir.join("resolved-cryo-agent.log");
    let agent_script = probe_dir.join("agent-probe.sh");
    // Pass `--linger 0` so session 1 completes cleanly into hibernation instead
    // of parking on the default 300s linger window (Round 45 P3-7).
    std::fs::write(
        &agent_script,
        "#!/bin/sh\n\
set -eu\n\
resolved=\"$(command -v cryo-agent || true)\"\n\
printf '%s\\n' \"$resolved\" >> \"$CRYO_TEST_RESOLVED_LOG\"\n\
cryo-agent receive >/dev/null 2>&1 || true\n\
count=\"$(wc -l < \"$CRYO_TEST_RESOLVED_LOG\" | tr -d ' ')\"\n\
if [ \"$count\" -eq 1 ]; then\n\
  cryo-agent todo add 'session 2' --at 2099-01-01T00:00 >/dev/null 2>&1 || true\n\
  cryo-agent hibernate --linger 0 --summary 'session 1 done'\n\
else\n\
  cryo-agent hibernate --complete --summary 'session 2 done'\n\
fi\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Minimal PATH that explicitly excludes both `install_dir` and Cargo's target dir.
    // Explicitly strip `CRYO_CHAMBER_DIR` and isolate `XDG_STATE_HOME` on EVERY
    // subprocess (including cleanup!) so running tests from an active chamber can
    // never touch or cancel the caller's live chamber (Round 45 P1).
    let minimal_path = "/usr/bin:/bin";
    let isolated_cryo = |bin: &std::path::Path| {
        let mut cmd = StdCommand::new(bin);
        cmd.current_dir(&chamber_dir)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("PATH", minimal_path)
            .env("CRYO_TEST_RESOLVED_LOG", &resolved_log)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("HOME", &home_dir);
        cmd
    };

    std::fs::write(
        chamber_dir.join("plan.md"),
        "# Plan\nTest in-place upgrade\n",
    )
    .unwrap();
    let quoted_agent_cmd = shell_words::quote(&agent_script.display().to_string()).into_owned();
    let init_out = isolated_cryo(&installed_cryo)
        .args(["init", "--agent", &quoted_agent_cmd])
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "cryo init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    struct DaemonCleanup {
        cryo_bin: std::path::PathBuf,
        chamber_dir: std::path::PathBuf,
        xdg_config: std::path::PathBuf,
        xdg_state: std::path::PathBuf,
        home_dir: std::path::PathBuf,
    }
    impl Drop for DaemonCleanup {
        fn drop(&mut self) {
            let _ = StdCommand::new(&self.cryo_bin)
                .arg("cancel")
                .current_dir(&self.chamber_dir)
                .env_remove("CRYO_CHAMBER_DIR")
                .env("PATH", "/usr/bin:/bin")
                .env("XDG_CONFIG_HOME", &self.xdg_config)
                .env("XDG_STATE_HOME", &self.xdg_state)
                .env("HOME", &self.home_dir)
                .output();
        }
    }
    let _cleanup = DaemonCleanup {
        cryo_bin: installed_cryo.clone(),
        chamber_dir: chamber_dir.clone(),
        xdg_config: xdg_config.clone(),
        xdg_state: xdg_state.clone(),
        home_dir: home_dir.clone(),
    };

    let start_out = isolated_cryo(&installed_cryo)
        .arg("start")
        .env("CRYO_NO_SERVICE", "1")
        .output()
        .unwrap();
    assert!(
        start_out.status.success(),
        "cryo start failed: {}",
        String::from_utf8_lossy(&start_out.stderr)
    );

    // Wait for session 1 to complete cleanly into hibernation (inactive session
    // with live daemon PID and zero crash flags) (Round 45 P3-7).
    let deadline1 = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut session1_ready = false;
    while std::time::Instant::now() < deadline1 {
        let log_text = std::fs::read_to_string(chamber_dir.join("cryo.log")).unwrap_or_default();
        let lines = std::fs::read_to_string(&resolved_log)
            .unwrap_or_default()
            .lines()
            .count();
        let state_ready = std::fs::read_to_string(chamber_dir.join("timer.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .is_some_and(|v| {
                v["session_number"].as_u64() == Some(1)
                    && v["pid"].as_u64().is_some()
                    && !v
                        .get("session_active")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false)
                    && !v
                        .get("previous_session_crashed")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false)
            });
        if log_text.contains("session 1 done") && lines >= 1 && state_ready {
            session1_ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        session1_ready,
        "session 1 did not finish cleanly into hibernation; timer.json:\n{}\ncryo.log:\n{}",
        std::fs::read_to_string(chamber_dir.join("timer.json")).unwrap_or_default(),
        std::fs::read_to_string(chamber_dir.join("cryo.log")).unwrap_or_default()
    );

    // Perform the exact `install.sh` in-place upgrade sequence on the running `cryo`
    // binary: rename old binary into a staging backup dir, place the new binary at
    // `install_dir/cryo`, and remove the staging backup dir (on Linux, `/proc/<pid>/exe`
    // now points into the deleted staging backup dir).
    let staging_root = tmp.path().join("upgrade-staging");
    let staging_backup = staging_root.join("backup");
    std::fs::create_dir_all(&staging_backup).unwrap();
    std::fs::rename(&installed_cryo, staging_backup.join("cryo")).unwrap();
    std::fs::copy(&src_cryo, &installed_cryo).unwrap();
    std::fs::set_permissions(&installed_cryo, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(&staging_root).unwrap();

    // Wake the SAME still-running daemon for session 2 via inbox message.
    let send_out = isolated_cryo(&installed_cryo)
        .args(["send", "trigger session 2 after in-place upgrade"])
        .output()
        .unwrap();
    assert!(
        send_out.status.success(),
        "cryo send failed: {}",
        String::from_utf8_lossy(&send_out.stderr)
    );

    // Wait for session 2 to complete cleanly and the daemon to exit.
    let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut session2_done = false;
    while std::time::Instant::now() < deadline2 {
        let lines = std::fs::read_to_string(&resolved_log)
            .unwrap_or_default()
            .lines()
            .count();
        let state_done = std::fs::read_to_string(chamber_dir.join("timer.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .is_some_and(|v| {
                v["session_number"].as_u64() == Some(2)
                    && v["pid"].is_null()
                    && !v
                        .get("session_active")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false)
                    && !v
                        .get("previous_session_crashed")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false)
            });
        if lines >= 2 && state_done {
            session2_done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let resolved_text = std::fs::read_to_string(&resolved_log).unwrap_or_default();
    let cryo_log = std::fs::read_to_string(chamber_dir.join("cryo.log")).unwrap_or_default();
    assert!(
        session2_done,
        "session 2 did not complete cleanly after in-place upgrade; timer.json:\n{}\nresolved.log:\n{resolved_text}\ncryo.log:\n{cryo_log}",
        std::fs::read_to_string(chamber_dir.join("timer.json")).unwrap_or_default(),
    );
    assert!(
        cryo_log.contains("session 1 done")
            && cryo_log.contains("session 2 done")
            && cryo_log.contains("plan complete")
            && !cryo_log.contains("linger: released")
            && !cryo_log.contains("crashed"),
        "Round 45 P3-7: both sessions must hibernate cleanly without linger rejection or crash recovery:\n{cryo_log}"
    );

    let expected_agent = std::fs::canonicalize(&installed_agent).unwrap();
    let resolved_lines: Vec<&str> = resolved_text.lines().collect();
    assert_eq!(
        resolved_lines.len(),
        2,
        "expected 2 session resolutions: {resolved_lines:?}"
    );
    for (idx, line) in resolved_lines.iter().enumerate() {
        let actual = std::fs::canonicalize(line).unwrap_or_else(|e| {
            panic!(
                "session {} resolved invalid cryo-agent path '{line}': {e}",
                idx + 1
            )
        });
        assert_eq!(
            actual,
            expected_agent,
            "Round 44 P2-5: session {} must resolve cryo-agent from original install_dir even after in-place upgrade",
            idx + 1
        );
    }
}

#[cfg(unix)]
#[test]
fn round45_p1_upgrade_test_ignores_inherited_cryo_chamber_dir() {
    use std::process::Command as StdCommand;

    // Run `round44_p2_5` in a child test process that inherits `CRYO_CHAMBER_DIR`
    // pointing to a decoy active chamber and verify the decoy chamber is 100%
    // untouched (neither mutated nor cancelled) (Round 45 P1).
    let decoy = tempfile::tempdir().unwrap();
    let decoy_timer = decoy.path().join("timer.json");
    let decoy_log = decoy.path().join("cryo.log");
    let sentinel_timer = r#"{"session_number":42,"pid":999999,"instance_id":"decoy-sentinel"}"#;
    let sentinel_log = "decoy chamber sentinel log\n";
    std::fs::write(&decoy_timer, sentinel_timer).unwrap();
    std::fs::write(&decoy_log, sentinel_log).unwrap();

    let out = StdCommand::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "round44_p2_5_in_place_upgrade_preserves_running_daemon_cryo_agent_path",
        ])
        .env("CRYO_CHAMBER_DIR", decoy.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "upgrade test failed when CRYO_CHAMBER_DIR was inherited:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&decoy_timer).unwrap(),
        sentinel_timer,
        "Round 45 P1: inherited CRYO_CHAMBER_DIR timer.json must remain completely untouched"
    );
    assert_eq!(
        std::fs::read_to_string(&decoy_log).unwrap(),
        sentinel_log,
        "Round 45 P1: inherited CRYO_CHAMBER_DIR cryo.log must remain completely untouched"
    );
}

#[cfg(target_os = "linux")]
fn write_mock_busctl_from_unit(
    busctl_path: &std::path::Path,
    unit_path: &std::path::Path,
    log_path: &std::path::Path,
) {
    use std::os::unix::fs::PermissionsExt;

    let unit_dir = unit_path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    std::fs::write(
        busctl_path,
        format!(
            r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*)
    printf '{{"type":"as","data":["%s"]}}\n' "{unit_dir}"
    exit 0
    ;;
  *"Manager Environment"*)
    python3 - <<'PY'
import json, os
entries = []
home = os.environ.get("HOME")
if home is not None:
    entries.append(f"HOME={{home}}")
xdg = os.environ.get("MGR_ENV_XDG", os.environ.get("XDG_CONFIG_HOME"))
if xdg is not None and xdg != "":
    entries.append(f"XDG_CONFIG_HOME={{xdg}}")
print(json.dumps({{"type": "as", "data": entries}}))
PY
    exit $?
    ;;
  *"Properties GetAll"*)
    python3 - "{unit}" <<'PY'
import json, shlex, sys
p = sys.argv[1]
exec_args, envs = [], []
for line in open(p):
    s = line.strip()
    if s.startswith("ExecStart="):
        exec_args = shlex.split(s[len("ExecStart="):])
    elif s.startswith("Environment="):
        envs.extend(shlex.split(s[len("Environment="):]))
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
            log = log_path.display(),
            unit_dir = unit_dir,
            unit = unit_path.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(busctl_path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn round48_p2_2_cryo_start_rejects_relative_xdg_state_without_mutating_timer_json() {
    use std::process::Command as StdCommand;

    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("chamber");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cfg_home).unwrap();

    std::fs::write(
        chamber.join("cryo.toml"),
        "agent = \"/bin/sh -c true\"\nmax_session_duration = 60\n",
    )
    .unwrap();
    std::fs::write(chamber.join("plan.md"), "# Test plan\n").unwrap();

    let timer_path = chamber.join("timer.json");
    let orig_timer = r#"{"session_number":7,"pid":null,"agent_override":"echo hi","max_session_duration_override":120,"instance_id":null,"run_id":"preserve-run-7","session_active":false,"previous_session_crashed":false}"#;
    std::fs::write(&timer_path, orig_timer).unwrap();
    let orig_bytes = std::fs::read(&timer_path).unwrap();

    let cryo_bin = env!("CARGO_BIN_EXE_cryo");

    // 1. OS-service mode (`cryo start` without CRYO_NO_SERVICE) with relative XDG_STATE_HOME
    let out_svc = StdCommand::new(cryo_bin)
        .arg("start")
        .current_dir(&chamber)
        .env_remove("CRYO_CHAMBER_DIR")
        .env_remove("CRYO_NO_SERVICE")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", "relative-state-dir")
        .output()
        .unwrap();
    assert!(
        !out_svc.status.success(),
        "Round 48 P2-2: cryo start (service mode) must reject relative XDG_STATE_HOME"
    );
    let stderr_svc = String::from_utf8_lossy(&out_svc.stderr);
    assert!(
        stderr_svc.contains("XDG_STATE_HOME") && stderr_svc.contains("absolute"),
        "Round 48 P2-2: expected relative XDG_STATE_HOME error, got:\n{stderr_svc}"
    );
    assert_eq!(
        std::fs::read(&timer_path).unwrap(),
        orig_bytes,
        "Round 48 P2-2: rejected service-mode `cryo start` must preserve timer.json byte-for-byte"
    );

    // 2. Direct spawn mode (`CRYO_NO_SERVICE=1 cryo start`) with relative XDG_STATE_HOME
    let out_nosvc = StdCommand::new(cryo_bin)
        .arg("start")
        .current_dir(&chamber)
        .env_remove("CRYO_CHAMBER_DIR")
        .env("CRYO_NO_SERVICE", "1")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", "relative-state-dir")
        .output()
        .unwrap();
    assert!(
        !out_nosvc.status.success(),
        "Round 48 P2-2: CRYO_NO_SERVICE=1 cryo start must reject relative XDG_STATE_HOME"
    );
    let stderr_nosvc = String::from_utf8_lossy(&out_nosvc.stderr);
    assert!(
        stderr_nosvc.contains("XDG_STATE_HOME") && stderr_nosvc.contains("absolute"),
        "Round 48 P2-2: expected relative XDG_STATE_HOME error under CRYO_NO_SERVICE=1, got:\n{stderr_nosvc}"
    );
    assert_eq!(
        std::fs::read(&timer_path).unwrap(),
        orig_bytes,
        "Round 48 P2-2: rejected CRYO_NO_SERVICE=1 `cryo start` must preserve timer.json byte-for-byte"
    );

    // 3. Direct `cryo daemon` with relative XDG_STATE_HOME must fail before launching
    let out_daemon = StdCommand::new(cryo_bin)
        .arg("daemon")
        .current_dir(&chamber)
        .env_remove("CRYO_CHAMBER_DIR")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", "relative-state-dir")
        .output()
        .unwrap();
    assert!(
        !out_daemon.status.success(),
        "Round 48 P2-2: cryo daemon must reject relative XDG_STATE_HOME"
    );
    assert_eq!(
        std::fs::read(&timer_path).unwrap(),
        orig_bytes,
        "Round 48 P2-2: rejected `cryo daemon` must preserve timer.json byte-for-byte"
    );

    // 4 & 5. Round 49 P2-2: On Linux, service-mode `cryo start` with working
    //        `systemctl` and missing OR incompatible `busctl` MUST fail during
    //        preflight BEFORE overwriting `timer.json`!
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;

        let state_abs = tmp.path().join("state-abs");
        let fake_bin = tmp.path().join("fake-bin");
        std::fs::create_dir_all(&state_abs).unwrap();
        std::fs::create_dir_all(&fake_bin).unwrap();

        let sc = fake_bin.join("systemctl");
        std::fs::write(
            &sc,
            "#!/bin/sh\n\
             echo \"LoadState=not-found\"\n\
             echo \"ActiveState=inactive\"\n\
             echo \"UnitFileState=\"\n\
             echo \"FragmentPath=\"\n\
             echo \"DropInPaths=\"\n\
             echo \"MainPID=0\"\n\
             echo \"ControlGroup=\"\n\
             echo \"TasksCurrent=[not set]\"\n\
             echo \"NeedDaemonReload=no\"\n\
             exit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 4. Missing `busctl`:
        let out_missing_busctl = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !out_missing_busctl.status.success(),
            "Round 49 P2-2: missing busctl must fail service-mode cryo start"
        );
        let stderr_mb = String::from_utf8_lossy(&out_missing_busctl.stderr);
        assert!(
            stderr_mb.contains("busctl"),
            "Round 49 P2-2: expected missing busctl error, got:\n{stderr_mb}"
        );
        assert_eq!(
            std::fs::read(&timer_path).unwrap(),
            orig_bytes,
            "Round 49 P2-2: missing busctl must preserve timer.json byte-for-byte"
        );

        // 5. Incompatible `busctl` (fails Ping):
        let bc = fake_bin.join("busctl");
        std::fs::write(&bc, "#!/bin/sh\necho \"unsupported busctl\" >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&bc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_bad_busctl = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !out_bad_busctl.status.success(),
            "Round 49 P2-2: incompatible busctl must fail service-mode cryo start"
        );
        let stderr_bb = String::from_utf8_lossy(&out_bad_busctl.stderr);
        assert!(
            stderr_bb.contains("busctl"),
            "Round 49 P2-2: expected incompatible busctl error, got:\n{stderr_bb}"
        );
        assert_eq!(
            std::fs::read(&timer_path).unwrap(),
            orig_bytes,
            "Round 49 P2-2: incompatible busctl must preserve timer.json byte-for-byte"
        );

        // 6. Round 50 P2-1 & Round 51 P3-1: Failed `systemctl enable` whose
        //    standalone rollback succeeds cleanly MUST classify as
        //    ServiceInstallCleanError and restore `timer.json` (both existing
        //    AND previously absent!), with explicit proof that `busctl
        //    Properties GetAll` succeeded and `systemctl --user enable` was
        //    actually attempted (genuine `AfterEnable`, NOT `BeforeEnable`!).
        let label = cryochamber::service::service_label("daemon", &chamber);
        let unit_path = cfg_home
            .join("systemd/user")
            .join(format!("{label}.service"));
        let sc_log = tmp.path().join("enable-fail-sc.log");
        let bc_log = tmp.path().join("enable-fail-bc.log");
        let sc_enable_fail = fake_bin.join("systemctl");
        std::fs::write(
            &sc_enable_fail,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=inactive"
      echo "UnitFileState=disabled"
      echo "FragmentPath={unit}"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
    fi
    echo "DropInPaths="
    echo "MainPID=0"
    echo "ControlGroup="
    echo "TasksCurrent=[not set]"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    echo "simulated enable failure" >&2
    exit 1
    ;;
esac
exit 0
"#,
                log = sc_log.display(),
                unit = unit_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc_enable_fail, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bc_json = fake_bin.join("busctl");
        write_mock_busctl_from_unit(&bc_json, &unit_path, &bc_log);
        let path_with_sys = format!("{}:/usr/bin:/bin", fake_bin.display());

        // (6a) Existing timer.json preserved byte-for-byte after genuine failed enable.
        std::fs::write(&timer_path, &orig_bytes).unwrap();
        std::fs::write(&sc_log, "").unwrap();
        std::fs::write(&bc_log, "").unwrap();
        let out_ef_existing = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !out_ef_existing.status.success(),
            "Round 50 P2-1: failed systemctl enable must fail cryo start"
        );
        let sc_calls_6a = std::fs::read_to_string(&sc_log).unwrap();
        let bc_calls_6a = std::fs::read_to_string(&bc_log).unwrap();
        let stderr_6a = String::from_utf8_lossy(&out_ef_existing.stderr);
        assert!(
            sc_calls_6a.contains(" enable ")
                && sc_calls_6a.contains(" disable ")
                && bc_calls_6a.contains("Properties GetAll")
                && stderr_6a.contains("systemctl enable failed"),
            "Round 51 P3-1 (6a): must genuinely reach `systemctl enable` after `Properties GetAll`:\nsc:\n{sc_calls_6a}\nbc:\n{bc_calls_6a}\nstderr:\n{stderr_6a}"
        );
        assert_eq!(
            std::fs::read(&timer_path).unwrap(),
            orig_bytes,
            "Round 50 P2-1: failed systemctl enable with clean rollback must restore existing timer.json byte-for-byte"
        );
        assert!(
            !unit_path.exists(),
            "Round 50 P2-1: clean AfterEnable rollback must remove newly created unit file"
        );

        // (6b) Previously absent timer.json removed cleanly after genuine failed enable.
        std::fs::remove_file(&timer_path).unwrap();
        std::fs::write(&sc_log, "").unwrap();
        std::fs::write(&bc_log, "").unwrap();
        let out_ef_absent = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !out_ef_absent.status.success(),
            "Round 50 P2-1 (absent timer): failed systemctl enable must fail cryo start"
        );
        let sc_calls_6b = std::fs::read_to_string(&sc_log).unwrap();
        let bc_calls_6b = std::fs::read_to_string(&bc_log).unwrap();
        let stderr_6b = String::from_utf8_lossy(&out_ef_absent.stderr);
        assert!(
            sc_calls_6b.contains(" enable ")
                && sc_calls_6b.contains(" disable ")
                && bc_calls_6b.contains("Properties GetAll")
                && stderr_6b.contains("systemctl enable failed"),
            "Round 51 P3-1 (6b): must genuinely reach `systemctl enable` after `Properties GetAll`:\nsc:\n{sc_calls_6b}\nbc:\n{bc_calls_6b}\nstderr:\n{stderr_6b}"
        );
        assert!(
            !timer_path.exists(),
            "Round 50 P2-1 (absent timer): failed systemctl enable with clean rollback must remove newly created timer.json"
        );

        // 7. Round 50 P2-6: Concurrent live daemon replaces timer.json during
        //    service install's second systemd inspection -> clean install error
        //    MUST preserve the live daemon's timer.json instead of overwriting
        //    or deleting it!
        let race_count = tmp.path().join("race-count");
        let live_timer = r#"{"session_number":1,"pid":999999,"agent_override":null,"max_session_duration_override":null,"instance_id":"concurrent-live-daemon","run_id":"live-run","session_active":false,"previous_session_crashed":false}"#;
        let sc_race = fake_bin.join("systemctl");
        std::fs::write(
            &sc_race,
            format!(
                "#!/bin/sh\n\
                 n=0\n\
                 if [ -f \"{cnt}\" ]; then n=$(cat \"{cnt}\"); fi\n\
                 n=$((n + 1))\n\
                 echo \"$n\" > \"{cnt}\"\n\
                 if [ \"$n\" -eq 1 ]; then\n\
                   echo \"LoadState=not-found\"\n\
                   echo \"ActiveState=inactive\"\n\
                   echo \"UnitFileState=\"\n\
                   echo \"FragmentPath=\"\n\
                   echo \"DropInPaths=\"\n\
                   echo \"MainPID=0\"\n\
                   echo \"ControlGroup=\"\n\
                   echo \"TasksCurrent=[not set]\"\n\
                   echo \"NeedDaemonReload=no\"\n\
                   exit 0\n\
                 fi\n\
                 printf '%s' '{live}' > \"{timer}.race\"\n\
                 mv \"{timer}.race\" \"{timer}\"\n\
                 echo \"simulated clean install failure after concurrent daemon started\" >&2\n\
                 exit 1\n",
                cnt = race_count.display(),
                live = live_timer,
                timer = timer_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc_race, std::fs::Permissions::from_mode(0o755)).unwrap();

        // (7a) With pre-existing timer.json: must preserve live_timer, NOT restore orig_bytes.
        std::fs::write(&timer_path, &orig_bytes).unwrap();
        let _ = std::fs::remove_file(&race_count);
        let out_race_existing = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(!out_race_existing.status.success());
        assert_eq!(
            std::fs::read_to_string(&timer_path).unwrap(),
            live_timer,
            "Round 50 P2-6: rollback must NOT overwrite concurrently replaced timer.json"
        );

        // (7b) With previously absent timer.json: must preserve live_timer, NOT delete it.
        std::fs::remove_file(&timer_path).unwrap();
        let _ = std::fs::remove_file(&race_count);
        let out_race_absent = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(!out_race_absent.status.success());
        assert_eq!(
            std::fs::read_to_string(&timer_path).unwrap(),
            live_timer,
            "Round 50 P2-6: rollback must NOT delete concurrently created timer.json"
        );

        // (7c) Rollback-time `.daemon.lock` contention: a live daemon acquires
        //      `.cryo/.daemon.lock` during service install before clean install
        //      rollback runs -> rollback MUST preserve `timer.json` and report
        //      that `.daemon.lock` was held!
        let lock_path = chamber.join(".cryo/.daemon.lock");
        let hold_ready = tmp.path().join("lock-ready");
        let hold_stop = tmp.path().join("lock-stop");
        let sc_lock_race = fake_bin.join("systemctl");
        let lock_holder_py = tmp.path().join("hold_lock.py");
        std::fs::write(
            &lock_holder_py,
            r#"import fcntl, os, sys, time
lock_p, ready_p, stop_p = sys.argv[1], sys.argv[2], sys.argv[3]
os.makedirs(os.path.dirname(lock_p), exist_ok=True)
f = open(lock_p, 'a+')
fcntl.flock(f.fileno(), fcntl.LOCK_EX)
open(ready_p, 'w').write('ok')
deadline = time.time() + 10.0
while not os.path.exists(stop_p) and time.time() < deadline:
    time.sleep(0.02)
"#,
        )
        .unwrap();
        std::fs::write(
            &sc_lock_race,
            format!(
                r#"#!/bin/sh
n=0
if [ -f "{cnt}" ]; then n=$(cat "{cnt}"); fi
n=$((n + 1))
echo "$n" > "{cnt}"
if [ "$n" -eq 1 ]; then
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
python3 "{py}" "{lock}" "{ready}" "{stop}" </dev/null >/dev/null 2>&1 &
i=0
while [ ! -f "{ready}" ] && [ "$i" -lt 100 ]; do
  sleep 0.02
  i=$((i + 1))
done
echo "simulated clean install failure while rollback lock is contended" >&2
exit 1
"#,
                cnt = race_count.display(),
                py = lock_holder_py.display(),
                lock = lock_path.display(),
                ready = hold_ready.display(),
                stop = hold_stop.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc_lock_race, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&timer_path, &orig_bytes).unwrap();
        let _ = std::fs::remove_file(&race_count);
        let _ = std::fs::remove_file(&hold_ready);
        let _ = std::fs::remove_file(&hold_stop);
        let out_lock_race = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        let _ = std::fs::write(&hold_stop, "stop");
        assert!(!out_lock_race.status.success());
        let stderr_lr = String::from_utf8_lossy(&out_lock_race.stderr);
        assert!(
            stderr_lr.contains(".daemon.lock"),
            "Round 51 coverage (7c): rollback-time .daemon.lock contention must report preserved state due to .daemon.lock, got:\n{stderr_lr}"
        );
        assert_ne!(
            std::fs::read(&timer_path).unwrap(),
            orig_bytes,
            "Round 51 coverage (7c): rollback-time .daemon.lock contention must preserve newly published timer.json instead of overwriting it"
        );

        // 8. Round 50 P2-3: `cryo restart` from a running directly-spawned
        //    daemon when the running systemd manager's authoritative `UnitPath`
        //    excludes our target `systemd/user` directory MUST fail in
        //    preflight BEFORE stopping the healthy daemon!
        let live_chamber = tmp.path().join("live-chamber");
        std::fs::create_dir_all(&live_chamber).unwrap();
        std::fs::write(
            live_chamber.join("cryo.toml"),
            "agent = \"/bin/sh -c 'sleep 30'\"\nmax_session_duration = 60\n",
        )
        .unwrap();
        std::fs::write(live_chamber.join("plan.md"), "# Plan\n").unwrap();
        let start_direct = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&live_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            start_direct.status.success(),
            "Round 50 P2-3 setup: CRYO_NO_SERVICE=1 cryo start failed: {}",
            String::from_utf8_lossy(&start_direct.stderr)
        );
        let live_timer_before = cryochamber::state::load_state(&live_chamber.join("timer.json"))
            .unwrap()
            .expect("live daemon timer.json");
        let live_pid = live_timer_before.pid.expect("live daemon PID");

        let sc_notfound = fake_bin.join("systemctl");
        std::fs::write(
            &sc_notfound,
            "#!/bin/sh\n\
             echo \"LoadState=not-found\"\n\
             echo \"ActiveState=inactive\"\n\
             echo \"UnitFileState=\"\n\
             echo \"FragmentPath=\"\n\
             echo \"DropInPaths=\"\n\
             echo \"MainPID=0\"\n\
             echo \"ControlGroup=\"\n\
             echo \"TasksCurrent=[not set]\"\n\
             echo \"NeedDaemonReload=no\"\n\
             exit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&sc_notfound, std::fs::Permissions::from_mode(0o755)).unwrap();
        let excluded_dir = tmp.path().join("other-systemd-user");
        std::fs::create_dir_all(&excluded_dir).unwrap();
        let bc_unitpath = fake_bin.join("busctl");
        std::fs::write(
            &bc_unitpath,
            format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                   *\"DBus.Peer Ping\"*) exit 0 ;;\n\
                   *\"Manager UnitPath\"*)\n\
                     printf '{{\"type\":\"as\",\"data\":[\"%s\"]}}\\n' \"{}\"\n\
                     exit 0\n\
                     ;;\n\
                 esac\n\
                 exit 1\n",
                excluded_dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bc_unitpath, std::fs::Permissions::from_mode(0o755)).unwrap();

        let out_restart_excl = StdCommand::new(cryo_bin)
            .arg("restart")
            .current_dir(&live_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        let still_alive = cryochamber::lifecycle::daemon_responding(&live_chamber)
            && cryochamber::state::load_state(&live_chamber.join("timer.json"))
                .unwrap()
                .and_then(|s| s.pid)
                == Some(live_pid);

        // Always clean up the background chamber daemon before asserting!
        let _ = StdCommand::new(cryo_bin)
            .arg("cancel")
            .current_dir(&live_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output();

        assert!(
            !out_restart_excl.status.success(),
            "Round 50 P2-3: cryo restart with excluded UnitPath must fail"
        );
        let stderr_excl = String::from_utf8_lossy(&out_restart_excl.stderr);
        assert!(
            stderr_excl.contains("UnitPath"),
            "Round 50 P2-3: expected UnitPath error, got:\n{stderr_excl}"
        );
        assert!(
            still_alive,
            "Round 50 P2-3: excluded UnitPath preflight MUST fail BEFORE stopping the healthy running daemon (pid {live_pid})"
        );

        // 9. Round 53 P2-3: Delivering `SIGINT` to `cryo clean --force` during
        //    daemon termination (after OS-service uninstall has already exited
        //    the scoped `MutationCancelGuard`) MUST abort `cryo clean`
        //    immediately BEFORE deleting `timer.json`, `todo.json`, `messages/`,
        //    or `calls/`!
        let clean_chamber = tmp.path().join("clean-sigint-chamber");
        std::fs::create_dir_all(clean_chamber.join(".cryo")).unwrap();
        std::fs::create_dir_all(clean_chamber.join("messages/inbox")).unwrap();
        std::fs::create_dir_all(clean_chamber.join("calls")).unwrap();
        std::fs::write(
            clean_chamber.join("cryo.toml"),
            "agent = \"/bin/sh -c true\"\nmax_session_duration = 60\n",
        )
        .unwrap();
        std::fs::write(clean_chamber.join("plan.md"), "# Keep me\n").unwrap();
        std::fs::write(clean_chamber.join("todo.json"), r#"{"items":[]}"#).unwrap();
        std::fs::write(clean_chamber.join("messages/inbox/keep.md"), "important\n").unwrap();
        std::fs::write(clean_chamber.join("calls/keep.json"), r#"{"id":"c1"}"#).unwrap();

        let stub_ready = tmp.path().join("stub-daemon-ready");
        let stub_got_term = tmp.path().join("stub-daemon-got-term");
        let stub_py = tmp.path().join("slow_stub_daemon.py");
        std::fs::write(
            &stub_py,
            r#"import fcntl, json, os, signal, socket, sys, time
chamber, ready_p, term_p = sys.argv[1], sys.argv[2], sys.argv[3]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
lock_f = open(os.path.join(cryo_dir, ".daemon.lock"), "a+")
fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(0.1)
got_term = [False]
def on_term(_sig, _frame):
    got_term[0] = True
    open(term_p, "w").write("term")
signal.signal(signal.SIGTERM, on_term)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "w") as tf:
    json.dump({
        "session_number": 3,
        "pid": os.getpid(),
        "agent_override": None,
        "max_session_duration_override": None,
        "instance_id": "slow-stub-1",
        "run_id": "slow-run-1",
        "session_active": False,
        "previous_session_crashed": False,
    }, tf)
open(ready_p, "w").write(str(os.getpid()))
deadline = time.time() + 20.0
while time.time() < deadline:
    if got_term[0]:
        time.sleep(4.0)
        break
    try:
        conn, _ = srv.accept()
        with conn:
            conn.recv(4096)
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
    except socket.timeout:
        pass
    except OSError:
        pass
"#,
        )
        .unwrap();
        let mut stub_daemon = StdCommand::new("python3")
            .arg(&stub_py)
            .arg(&clean_chamber)
            .arg(&stub_ready)
            .arg(&stub_got_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stub_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !stub_ready.exists() && std::time::Instant::now() < stub_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            stub_ready.exists(),
            "Round 53 P2-3 (9): slow stub daemon failed to initialize"
        );

        use std::os::unix::process::CommandExt;
        let mut clean_cmd = StdCommand::new(cryo_bin);
        clean_cmd
            .args(["clean", "--force"])
            .current_dir(&clean_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        unsafe {
            clean_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut clean_child = clean_cmd.spawn().unwrap();
        let term_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !stub_got_term.exists() && std::time::Instant::now() < term_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            stub_got_term.exists(),
            "Round 53 P2-3 (9): cryo clean --force did not begin terminating stub daemon"
        );
        // Deliver SIGINT while cryo clean is waiting on the slow daemon!
        assert!(cryochamber::process::send_signal(
            clean_child.id(),
            libc::SIGINT
        ));
        let clean_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let clean_status = loop {
            if let Some(st) = clean_child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() >= clean_deadline {
                let _ = clean_child.kill();
                let _ = stub_daemon.kill();
                let _ = stub_daemon.wait();
                panic!("Round 53 P2-3 (9): cryo clean --force ignored SIGINT during daemon termination");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = stub_daemon.kill();
        let _ = stub_daemon.wait();
        assert!(
            !clean_status.success(),
            "Round 53 P2-3 (9): SIGINT-interrupted cryo clean --force must exit non-zero"
        );
        assert!(
            clean_chamber.join("timer.json").exists(),
            "Round 53 P2-3 (9): interrupted cryo clean must preserve timer.json"
        );
        assert!(
            clean_chamber.join("todo.json").exists(),
            "Round 53 P2-3 (9): interrupted cryo clean must preserve todo.json"
        );
        assert!(
            clean_chamber.join("messages/inbox/keep.md").exists(),
            "Round 53 P2-3 (9): interrupted cryo clean must preserve messages/"
        );
        assert!(
            clean_chamber.join("calls/keep.json").exists(),
            "Round 53 P2-3 (9): interrupted cryo clean must preserve calls/"
        );

        // 11. Round 54 P2-6: Service-mode `cryo start` with a POSIX FIFO at
        //     `timer.json` (no writer) MUST fail promptly without blocking
        //     indefinitely or mutating chamber state!
        let fifo_chamber = tmp.path().join("fifo-timer-chamber");
        std::fs::create_dir_all(&fifo_chamber).unwrap();
        std::fs::write(
            fifo_chamber.join("cryo.toml"),
            "agent = \"/bin/sh -c true\"\nmax_session_duration = 60\n",
        )
        .unwrap();
        std::fs::write(fifo_chamber.join("plan.md"), "# Plan\n").unwrap();
        let fifo_timer = fifo_chamber.join("timer.json");
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let c_fifo = CString::new(fifo_timer.as_os_str().as_bytes()).unwrap();
            let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed for test timer.json");
        }
        let fifo_start = std::time::Instant::now();
        let out_fifo = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&fifo_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            fifo_start.elapsed() < std::time::Duration::from_secs(3),
            "Round 54 P2-6 (11): FIFO timer.json must fail promptly instead of blocking (took {:?})",
            fifo_start.elapsed()
        );
        assert!(
            !out_fifo.status.success(),
            "Round 54 P2-6 (11): FIFO timer.json must fail service-mode cryo start"
        );
        let fifo_stderr = String::from_utf8_lossy(&out_fifo.stderr);
        assert!(
            fifo_stderr.contains("not a regular file"),
            "Round 54 P2-6 (11): expected non-regular file error, got:\n{fifo_stderr}"
        );
        {
            use std::os::unix::fs::FileTypeExt;
            assert!(
                std::fs::symlink_metadata(&fifo_timer)
                    .unwrap()
                    .file_type()
                    .is_fifo(),
                "Round 54 P2-6 (11): FIFO timer.json must remain untouched"
            );
        }

        // 12. Round 54 P2-8 (Linux): Absent local unit file under the current
        //     `XDG_CONFIG_HOME` while `systemd --user` still reports an active
        //     `daemon` unit under another XDG root -> `cryo clean --force`
        //     MUST refuse cleanup and preserve all chamber runtime files!
        let orphan_chamber = tmp.path().join("orphan-managed-chamber");
        std::fs::create_dir_all(orphan_chamber.join("messages/inbox")).unwrap();
        std::fs::create_dir_all(orphan_chamber.join("calls")).unwrap();
        std::fs::write(
            orphan_chamber.join("cryo.toml"),
            "agent = \"/bin/sh -c true\"\nmax_session_duration = 60\n",
        )
        .unwrap();
        std::fs::write(orphan_chamber.join("plan.md"), "# Keep\n").unwrap();
        std::fs::write(orphan_chamber.join("timer.json"), orig_timer).unwrap();
        std::fs::write(orphan_chamber.join("todo.json"), r#"{"items":[]}"#).unwrap();
        std::fs::write(orphan_chamber.join("messages/inbox/keep.md"), "keep\n").unwrap();
        std::fs::write(orphan_chamber.join("calls/keep.json"), r#"{"id":"k1"}"#).unwrap();
        let orphan_daemon_label = cryochamber::service::service_label("daemon", &orphan_chamber);
        std::fs::write(
            fake_bin.join("systemctl"),
            format!(
                r#"#!/bin/sh
case "$*" in
  *" show "*" {daemon_label}"*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath=/other/xdg/systemd/user/{daemon_label}.service"
    echo "DropInPaths="
    echo "MainPID=5555"
    echo "ControlGroup=/user.slice/cryo"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" show "*)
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
    ;;
esac
exit 0
"#,
                daemon_label = orphan_daemon_label,
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            fake_bin.join("systemctl"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let out_orphan_clean = StdCommand::new(cryo_bin)
            .args(["clean", "--force"])
            .current_dir(&orphan_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !out_orphan_clean.status.success(),
            "Round 54 P2-8 (12): active managed service without local unit must refuse cryo clean"
        );
        let orphan_stderr = String::from_utf8_lossy(&out_orphan_clean.stderr);
        assert!(
            orphan_stderr.contains("systemd --user still tracks it"),
            "Round 54 P2-8 (12): expected surviving managed unit diagnostic, got:\n{orphan_stderr}"
        );
        assert!(orphan_chamber.join("timer.json").exists());
        assert!(orphan_chamber.join("todo.json").exists());
        assert!(orphan_chamber.join("messages/inbox/keep.md").exists());
        assert!(orphan_chamber.join("calls/keep.json").exists());

        // 13. Round 55 P2-6 (guarded CLI): Deliver `SIGINT` to service-mode
        //     `cryo start` while its readiness ping response is delayed (before
        //     a valid pong returns) -> MUST exit interrupted (non-zero) instead
        //     of ignoring `SIGINT` and succeeding!
        let slow_ping_chamber = tmp.path().join("slow-ping-sigint-chamber");
        std::fs::create_dir_all(slow_ping_chamber.join(".cryo")).unwrap();
        std::fs::write(
            slow_ping_chamber.join("cryo.toml"),
            "agent = \"/bin/sh -c true\"\nmax_session_duration = 60\n",
        )
        .unwrap();
        std::fs::write(slow_ping_chamber.join("plan.md"), "# Plan\n").unwrap();
        let ping_seen = tmp.path().join("slow-ping-seen");
        let _ = std::fs::remove_file(&ping_seen);
        let slow_pong_py = tmp.path().join("slow_pong_daemon.py");
        std::fs::write(
            &slow_pong_py,
            r#"import json, os, socket, sys, time
chamber, seen_p = sys.argv[1], sys.argv[2]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(8.0)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "r") as tf:
    st = json.load(tf)
st["pid"] = os.getpid()
st["instance_id"] = "slow-pong-inst"
with open(timer_p, "w") as tf:
    json.dump(st, tf)
try:
    conn, _ = srv.accept()
    with conn:
        conn.recv(4096)
        open(seen_p, "w").write("seen")
        time.sleep(2.0)
        try:
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
        except OSError:
            pass
except socket.timeout:
    pass
"#,
        )
        .unwrap();
        let sp_label = cryochamber::service::service_label("daemon", &slow_ping_chamber);
        let sp_unit = cfg_home
            .join("systemd/user")
            .join(format!("{sp_label}.service"));
        let _ = std::fs::remove_file(&sp_unit);
        let sp_bc_log = tmp.path().join("slow-pong-bc.log");
        write_mock_busctl_from_unit(&fake_bin.join("busctl"), &sp_unit, &sp_bc_log);
        let sp_enabled = tmp.path().join("slow-pong-enabled");
        let _ = std::fs::remove_file(&sp_enabled);
        std::fs::write(
            fake_bin.join("systemctl"),
            format!(
                r#"#!/bin/sh
case "$*" in
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      if [ -f "{en}" ]; then
        echo "ActiveState=active"
        echo "UnitFileState=enabled"
        echo "MainPID=7777"
        echo "ControlGroup=/user.slice/sp"
        echo "TasksCurrent=1"
      else
        echo "ActiveState=inactive"
        echo "UnitFileState=disabled"
        echo "MainPID=0"
        echo "ControlGroup="
        echo "TasksCurrent=[not set]"
      fi
      echo "FragmentPath={unit}"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
      echo "MainPID=0"
      echo "ControlGroup="
      echo "TasksCurrent=[not set]"
    fi
    echo "DropInPaths="
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" enable "*)
    touch "{en}"
    exit 0
    ;;
  *" start "*|*" restart "*|*" try-restart "*)
    python3 "{py}" "{ch}" "{seen}" </dev/null >/dev/null 2>&1 &
    exit 0
    ;;
esac
exit 0
"#,
                unit = sp_unit.display(),
                en = sp_enabled.display(),
                py = slow_pong_py.display(),
                ch = slow_ping_chamber.display(),
                seen = ping_seen.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            fake_bin.join("systemctl"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let mut sp_cmd = StdCommand::new(cryo_bin);
        sp_cmd
            .arg("start")
            .current_dir(&slow_ping_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        unsafe {
            sp_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let sp_child = sp_cmd.spawn().unwrap();
        let sp_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ping_seen.exists() && std::time::Instant::now() < sp_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            ping_seen.exists(),
            "Round 55 P2-6 (13): cryo start did not issue readiness ping to delayed mock daemon"
        );
        let sig_at = std::time::Instant::now();
        assert!(cryochamber::process::send_signal(
            sp_child.id(),
            libc::SIGINT
        ));
        let sp_out = sp_child.wait_with_output().unwrap();
        let sp_elapsed = sig_at.elapsed();
        assert!(
            !sp_out.status.success(),
            "Round 55 P2-6 (13): SIGINT during delayed readiness ping MUST fail cryo start instead of succeeding!"
        );
        assert!(
            sp_elapsed < std::time::Duration::from_millis(1200),
            "Round 55 P2-6 (13): SIGINT during delayed readiness ping must abort promptly (took {sp_elapsed:?})"
        );
        let sp_stderr = String::from_utf8_lossy(&sp_out.stderr);
        assert!(
            sp_stderr.contains("Interrupted by SIGINT"),
            "Round 55 P2-6 (13): expected SIGINT interruption error, got:\n{sp_stderr}"
        );

        // 14. Round 56 P2-2: `cryo restart` against a healthy live daemon whose
        //     `cryo.toml` became a symlink (or unreadable) MUST fail BEFORE
        //     stopping the running daemon, preserving both the live PID and
        //     `timer.json` across both service-enabled and `CRYO_NO_SERVICE=1`
        //     restart paths!
        let r56_cfg_chamber = tmp.path().join("r56-symlink-cfg-chamber");
        std::fs::create_dir_all(&r56_cfg_chamber).unwrap();
        let real_cfg_target = tmp.path().join("r56-real-cryo.toml");
        let cfg_body = "agent = \"/bin/sh -c true\"\nmax_session_duration = 60\n";
        std::fs::write(r56_cfg_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r56_cfg_chamber.join("plan.md"), "# Keep alive\n").unwrap();
        let start_r56_cfg = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&r56_cfg_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            start_r56_cfg.status.success(),
            "Round 56 P2-2 setup: cryo start failed: {}",
            String::from_utf8_lossy(&start_r56_cfg.stderr)
        );
        let live_cfg_pid = cryochamber::state::load_state(&r56_cfg_chamber.join("timer.json"))
            .unwrap()
            .and_then(|s| s.pid)
            .expect("Round 56 P2-2 setup: live daemon PID");
        std::fs::rename(r56_cfg_chamber.join("cryo.toml"), &real_cfg_target).unwrap();
        std::os::unix::fs::symlink(&real_cfg_target, r56_cfg_chamber.join("cryo.toml")).unwrap();

        let valid_unit_dir = cfg_home.join("systemd/user");
        std::fs::create_dir_all(&valid_unit_dir).unwrap();
        std::fs::write(
            fake_bin.join("systemctl"),
            "#!/bin/sh\n\
             echo \"LoadState=not-found\"\n\
             echo \"ActiveState=inactive\"\n\
             echo \"UnitFileState=\"\n\
             echo \"FragmentPath=\"\n\
             echo \"DropInPaths=\"\n\
             echo \"MainPID=0\"\n\
             echo \"ControlGroup=\"\n\
             echo \"TasksCurrent=[not set]\"\n\
             echo \"NeedDaemonReload=no\"\n\
             exit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(
            fake_bin.join("systemctl"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(
            fake_bin.join("busctl"),
            format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                   *\"DBus.Peer Ping\"*) exit 0 ;;\n\
                   *\"Manager UnitPath\"*)\n\
                     printf '{{\"type\":\"as\",\"data\":[\"%s\"]}}\\n' \"{}\"\n\
                     exit 0\n\
                     ;;\n\
                 esac\n\
                 exit 1\n",
                valid_unit_dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            fake_bin.join("busctl"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let mut cfg_restart_results = Vec::new();
        for no_svc in [false, true] {
            let mut cmd = StdCommand::new(cryo_bin);
            cmd.arg("restart")
                .current_dir(&r56_cfg_chamber)
                .env_remove("CRYO_CHAMBER_DIR")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &cfg_home)
                .env("XDG_STATE_HOME", &state_abs);
            if no_svc {
                cmd.env("CRYO_NO_SERVICE", "1");
            } else {
                cmd.env_remove("CRYO_NO_SERVICE");
            }
            let out = cmd.output().unwrap();
            let alive = cryochamber::lifecycle::daemon_responding(&r56_cfg_chamber)
                && cryochamber::state::load_state(&r56_cfg_chamber.join("timer.json"))
                    .unwrap()
                    .and_then(|s| s.pid)
                    == Some(live_cfg_pid);
            cfg_restart_results.push((no_svc, out, alive));
        }

        // Restore regular cryo.toml and cleanly cancel the live daemon before asserting!
        let _ = std::fs::remove_file(r56_cfg_chamber.join("cryo.toml"));
        let _ = std::fs::rename(&real_cfg_target, r56_cfg_chamber.join("cryo.toml"));
        let _ = StdCommand::new(cryo_bin)
            .arg("cancel")
            .current_dir(&r56_cfg_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output();

        for (no_svc, out, alive) in cfg_restart_results {
            assert!(
                !out.status.success(),
                "Round 56 P2-2 (no_svc={no_svc}): cryo restart must reject symlinked cryo.toml"
            );
            let err_txt = String::from_utf8_lossy(&out.stderr);
            assert!(
                err_txt.contains("symlink"),
                "Round 56 P2-2 (no_svc={no_svc}): expected symlink error for cryo.toml, got:\n{err_txt}"
            );
            assert!(
                alive,
                "Round 56 P2-2 (no_svc={no_svc}): rejected cryo.toml MUST preserve live daemon PID {live_cfg_pid} and timer.json!"
            );
        }

        // 15. Round 56 P2-3: Delivering `SIGINT` during `cryo restart`'s
        //     stop-time IPC probe (ping #2 inside `stop_daemon_checked` after
        //     `require_live_daemon`'s immediate ping #1) MUST abort promptly
        //     WITHOUT ever signaling `SIGTERM` to the running daemon!
        let r56_sigint_chamber = tmp.path().join("r56-sigint-stop-ping");
        std::fs::create_dir_all(r56_sigint_chamber.join(".cryo")).unwrap();
        std::fs::write(r56_sigint_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r56_sigint_chamber.join("plan.md"), "# Keep alive\n").unwrap();
        let r56_stub_ready = tmp.path().join("r56-stub-ready");
        let r56_ping2_seen = tmp.path().join("r56-ping2-seen");
        let r56_got_term = tmp.path().join("r56-got-term");
        let r56_stub_py = tmp.path().join("r56_stop_ping_stub.py");
        std::fs::write(
            &r56_stub_py,
            r#"import fcntl, json, os, signal, socket, sys, time
chamber, ready_p, ping2_p, term_p = sys.argv[1:5]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
lock_f = open(os.path.join(cryo_dir, ".daemon.lock"), "a+")
fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(0.1)
def on_term(_sig, _frame):
    open(term_p, "w").write("term")
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "w") as tf:
    json.dump({
        "session_number": 5,
        "pid": os.getpid(),
        "agent_override": None,
        "max_session_duration_override": None,
        "instance_id": "r56-ping2-inst",
        "run_id": "r56-ping2-run",
        "session_active": False,
        "previous_session_crashed": False,
    }, tf)
open(ready_p, "w").write(str(os.getpid()))
ping_count = 0
deadline = time.time() + 20.0
while time.time() < deadline:
    try:
        conn, _ = srv.accept()
        with conn:
            conn.recv(4096)
            ping_count += 1
            if ping_count >= 2:
                open(ping2_p, "w").write("seen")
                time.sleep(2.5)
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
    except socket.timeout:
        pass
    except OSError:
        pass
"#,
        )
        .unwrap();
        let mut r56_stub = StdCommand::new("python3")
            .arg(&r56_stub_py)
            .arg(&r56_sigint_chamber)
            .arg(&r56_stub_ready)
            .arg(&r56_ping2_seen)
            .arg(&r56_got_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let r56_stub_pid = r56_stub.id();
        let r56_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !r56_stub_ready.exists() && std::time::Instant::now() < r56_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            r56_stub_ready.exists(),
            "Round 56 P2-3 (15): delayed stop-ping stub daemon failed to initialize"
        );

        let mut r56_rst_cmd = StdCommand::new(cryo_bin);
        r56_rst_cmd
            .arg("restart")
            .current_dir(&r56_sigint_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        unsafe {
            r56_rst_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let r56_rst_child = r56_rst_cmd.spawn().unwrap();
        let p2_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !r56_ping2_seen.exists() && std::time::Instant::now() < p2_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            r56_ping2_seen.exists(),
            "Round 56 P2-3 (15): cryo restart did not reach second (stop-time) IPC ping"
        );
        let sig_at2 = std::time::Instant::now();
        assert!(cryochamber::process::send_signal(
            r56_rst_child.id(),
            libc::SIGINT
        ));
        let r56_rst_out = r56_rst_child.wait_with_output().unwrap();
        let rst_elapsed = sig_at2.elapsed();
        let stub_still_alive = r56_stub.try_wait().unwrap().is_none();
        let timer_pid_after =
            cryochamber::state::load_state(&r56_sigint_chamber.join("timer.json"))
                .unwrap()
                .and_then(|s| s.pid);
        let got_term = r56_got_term.exists();

        let _ = r56_stub.kill();
        let _ = r56_stub.wait();

        assert!(
            !r56_rst_out.status.success(),
            "Round 56 P2-3 (15): SIGINT during stop-time ping must fail cryo restart"
        );
        assert!(
            rst_elapsed < std::time::Duration::from_millis(1200),
            "Round 56 P2-3 (15): SIGINT during stop-time ping must abort promptly (took {rst_elapsed:?})"
        );
        let rst_stderr = String::from_utf8_lossy(&r56_rst_out.stderr);
        assert!(
            rst_stderr.contains("Interrupted by SIGINT"),
            "Round 56 P2-3 (15): expected SIGINT interruption error, got:\n{rst_stderr}"
        );
        assert!(
            !got_term,
            "Round 56 P2-3 (15): SIGINT during stop-time ping MUST NOT send SIGTERM to the running daemon!"
        );
        assert!(
            stub_still_alive,
            "Round 56 P2-3 (15): running daemon must remain alive after SIGINT during stop-time ping"
        );
        assert_eq!(
            timer_pid_after,
            Some(r56_stub_pid),
            "Round 56 P2-3 (15): timer.json must retain the untouched live daemon PID"
        );

        // 16. Round 57 P2-6: Replacing `cryo.toml` with malformed TOML WHILE
        //     `cryo restart`'s stop-time ping #2 is delayed MUST cause
        //     `cryo restart` to fail BEFORE signaling SIGTERM to the running
        //     daemon!
        let r57_stale_chamber = tmp.path().join("r57-stale-cfg-during-ping");
        std::fs::create_dir_all(r57_stale_chamber.join(".cryo")).unwrap();
        std::fs::write(r57_stale_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r57_stale_chamber.join("plan.md"), "# Keep alive\n").unwrap();
        let r57_ready = tmp.path().join("r57-stale-ready");
        let r57_ping2 = tmp.path().join("r57-stale-ping2");
        let r57_term = tmp.path().join("r57-stale-term");
        let r57_py = tmp.path().join("r57_corrupt_on_ping2_stub.py");
        std::fs::write(
            &r57_py,
            r#"import fcntl, json, os, signal, socket, sys, time
chamber, ready_p, ping2_p, term_p = sys.argv[1:5]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
lock_f = open(os.path.join(cryo_dir, ".daemon.lock"), "a+")
fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(0.1)
def on_term(_sig, _frame):
    open(term_p, "w").write("term")
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "w") as tf:
    json.dump({
        "session_number": 6,
        "pid": os.getpid(),
        "agent_override": None,
        "max_session_duration_override": None,
        "instance_id": "r57-stale-inst",
        "run_id": "r57-stale-run",
        "session_active": False,
        "previous_session_crashed": False,
    }, tf)
open(ready_p, "w").write(str(os.getpid()))
ping_count = 0
deadline = time.time() + 20.0
while time.time() < deadline:
    try:
        conn, _ = srv.accept()
        with conn:
            conn.recv(4096)
            ping_count += 1
            if ping_count >= 2:
                # Corrupt cryo.toml DURING the stop-time ping before returning valid pong!
                open(os.path.join(chamber, "cryo.toml"), "w").write("agent = [unclosed\n")
                open(ping2_p, "w").write("corrupted")
                time.sleep(0.15)
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
    except socket.timeout:
        pass
    except OSError:
        pass
"#,
        )
        .unwrap();
        let mut r57_stub = StdCommand::new("python3")
            .arg(&r57_py)
            .arg(&r57_stale_chamber)
            .arg(&r57_ready)
            .arg(&r57_ping2)
            .arg(&r57_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let r57_stub_pid = r57_stub.id();
        let wait_r57 = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !r57_ready.exists() && std::time::Instant::now() < wait_r57 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            r57_ready.exists(),
            "Round 57 P2-6: stub daemon failed to start"
        );

        let out_r57_stale = StdCommand::new(cryo_bin)
            .arg("restart")
            .current_dir(&r57_stale_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        let r57_alive = r57_stub.try_wait().unwrap().is_none();
        let r57_term_seen = r57_term.exists();
        let r57_pid_after = cryochamber::state::load_state(&r57_stale_chamber.join("timer.json"))
            .unwrap()
            .and_then(|s| s.pid);
        let _ = r57_stub.kill();
        let _ = r57_stub.wait();

        assert!(
            r57_ping2.exists(),
            "Round 57 P2-6 (16): cryo restart did not reach ping #2"
        );
        assert!(
            !out_r57_stale.status.success(),
            "Round 57 P2-6 (16): malformed cryo.toml written during ping #2 must fail cryo restart"
        );
        assert!(
            !r57_term_seen && r57_alive,
            "Round 57 P2-6 (16): malformed cryo.toml during ping #2 MUST prevent SIGTERM to the running daemon!"
        );
        assert_eq!(
            r57_pid_after,
            Some(r57_stub_pid),
            "Round 57 P2-6 (16): timer.json must retain live PID after post-probe config rejection"
        );

        // 17. Round 57 P2-8: Delivering `SIGINT` during `cryo restart`'s 5s
        //     `SIGTERM` grace period against a SIGTERM-ignoring daemon MUST
        //     abort promptly WITHOUT escalating to `SIGKILL` and WITHOUT
        //     clearing `timer.json`!
        let r57_grace_chamber = tmp.path().join("r57-sigint-grace");
        std::fs::create_dir_all(r57_grace_chamber.join(".cryo")).unwrap();
        std::fs::write(r57_grace_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r57_grace_chamber.join("plan.md"), "# Keep alive\n").unwrap();
        let g_ready = tmp.path().join("r57-grace-ready");
        let g_term = tmp.path().join("r57-grace-term");
        let g_py = tmp.path().join("r57_ignore_term_stub.py");
        std::fs::write(
            &g_py,
            r#"import fcntl, json, os, signal, socket, sys, time
chamber, ready_p, term_p = sys.argv[1:4]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
lock_f = open(os.path.join(cryo_dir, ".daemon.lock"), "a+")
fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(0.1)
def on_term(_sig, _frame):
    open(term_p, "w").write("term-ignored")
signal.signal(signal.SIGTERM, on_term)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "w") as tf:
    json.dump({
        "session_number": 7,
        "pid": os.getpid(),
        "agent_override": None,
        "max_session_duration_override": None,
        "instance_id": "r57-grace-inst",
        "run_id": "r57-grace-run",
        "session_active": False,
        "previous_session_crashed": False,
    }, tf)
open(ready_p, "w").write(str(os.getpid()))
deadline = time.time() + 25.0
while time.time() < deadline:
    try:
        conn, _ = srv.accept()
        with conn:
            conn.recv(4096)
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
    except socket.timeout:
        pass
    except OSError:
        pass
"#,
        )
        .unwrap();
        let mut g_stub = StdCommand::new("python3")
            .arg(&g_py)
            .arg(&r57_grace_chamber)
            .arg(&g_ready)
            .arg(&g_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let g_stub_pid = g_stub.id();
        let g_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !g_ready.exists() && std::time::Instant::now() < g_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            g_ready.exists(),
            "Round 57 P2-8: grace stub failed to start"
        );

        let mut g_cmd = StdCommand::new(cryo_bin);
        g_cmd
            .arg("restart")
            .current_dir(&r57_grace_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        unsafe {
            g_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let g_child = g_cmd.spawn().unwrap();
        let gt_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !g_term.exists() && std::time::Instant::now() < gt_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            g_term.exists(),
            "Round 57 P2-8 (17): cryo restart did not send initial SIGTERM"
        );
        let g_sig_at = std::time::Instant::now();
        assert!(cryochamber::process::send_signal(
            g_child.id(),
            libc::SIGINT
        ));
        let g_out = g_child.wait_with_output().unwrap();
        let g_elapsed = g_sig_at.elapsed();
        let g_alive = g_stub.try_wait().unwrap().is_none();
        let g_pid_after = cryochamber::state::load_state(&r57_grace_chamber.join("timer.json"))
            .unwrap()
            .and_then(|s| s.pid);
        let _ = g_stub.kill();
        let _ = g_stub.wait();

        assert!(
            !g_out.status.success(),
            "Round 57 P2-8 (17): SIGINT during SIGTERM grace period must fail cryo restart"
        );
        assert!(
            g_elapsed < std::time::Duration::from_millis(1200),
            "Round 57 P2-8 (17): SIGINT during grace period must abort promptly instead of waiting 5s to SIGKILL (took {g_elapsed:?})"
        );
        let g_stderr = String::from_utf8_lossy(&g_out.stderr);
        assert!(
            g_stderr.contains("partial shutdown") && g_stderr.contains("SIGKILL"),
            "Round 57 P2-8 (17): expected explicit partial-shutdown skipped-SIGKILL error, got:\n{g_stderr}"
        );
        assert!(
            g_alive,
            "Round 57 P2-8 (17): cancelled restart MUST NOT escalate to SIGKILL!"
        );
        assert_eq!(
            g_pid_after,
            Some(g_stub_pid),
            "Round 57 P2-8 (17): partial shutdown must preserve uncertain timer.json PID!"
        );

        // 16b. Round 58 P2-2: Deleting `cryo.toml` WHILE `cryo restart`'s
        //      stop-time ping #2 is delayed MUST cause `cryo restart` to fail
        //      BEFORE signaling SIGTERM to the running daemon!
        let r58_del_chamber = tmp.path().join("r58-del-cfg-during-ping");
        std::fs::create_dir_all(r58_del_chamber.join(".cryo")).unwrap();
        std::fs::write(r58_del_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r58_del_chamber.join("plan.md"), "# Keep alive\n").unwrap();
        let del_ready = tmp.path().join("r58-del-ready");
        let del_ping2 = tmp.path().join("r58-del-ping2");
        let del_term = tmp.path().join("r58-del-term");
        let del_py = tmp.path().join("r58_delete_cfg_on_ping2_stub.py");
        std::fs::write(
            &del_py,
            r#"import fcntl, json, os, signal, socket, sys, time
chamber, ready_p, ping2_p, term_p = sys.argv[1:5]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
lock_f = open(os.path.join(cryo_dir, ".daemon.lock"), "a+")
fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(0.1)
def on_term(_sig, _frame):
    open(term_p, "w").write("term")
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "w") as tf:
    json.dump({
        "session_number": 6,
        "pid": os.getpid(),
        "agent_override": None,
        "max_session_duration_override": None,
        "instance_id": "r58-del-inst",
        "run_id": "r58-del-run",
        "session_active": False,
        "previous_session_crashed": False,
    }, tf)
open(ready_p, "w").write(str(os.getpid()))
ping_count = 0
deadline = time.time() + 20.0
while time.time() < deadline:
    try:
        conn, _ = srv.accept()
        with conn:
            conn.recv(4096)
            ping_count += 1
            if ping_count >= 2:
                os.unlink(os.path.join(chamber, "cryo.toml"))
                open(ping2_p, "w").write("deleted")
                time.sleep(0.15)
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
    except socket.timeout:
        pass
"#,
        )
        .unwrap();
        let mut del_stub = StdCommand::new("python3")
            .arg(&del_py)
            .arg(&r58_del_chamber)
            .arg(&del_ready)
            .arg(&del_ping2)
            .arg(&del_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let del_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !del_ready.exists() && std::time::Instant::now() < del_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(del_ready.exists(), "Round 58 P2-2: stub failed to start");
        let del_out = StdCommand::new(cryo_bin)
            .arg("restart")
            .current_dir(&r58_del_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        let del_alive = del_stub.try_wait().unwrap().is_none();
        let del_got_term = del_term.exists();
        let _ = del_stub.kill();
        let _ = del_stub.wait();
        assert!(
            del_ping2.exists(),
            "Round 58 P2-2 (16b): cryo.toml deletion during stop-time ping #2 must have triggered"
        );
        assert!(
            !del_out.status.success(),
            "Round 58 P2-2 (16b): deleted cryo.toml during stop-time ping must fail cryo restart"
        );
        assert!(
            !del_got_term && del_alive,
            "Round 58 P2-2 (16b): deleted cryo.toml MUST NOT kill the running daemon!"
        );

        // 18. Round 58 P2-3: Direct-spawn restart (`CRYO_NO_SERVICE=1`) with an
        //     existing OS service MUST revalidate `cryo.toml` + `timer.json`
        //     inside `service::uninstall_with_preflight` BEFORE destructive
        //     `systemctl disable`!
        let r58_nosvc_chamber = tmp.path().join("r58-nosvc-uninstall-preflight");
        std::fs::create_dir_all(r58_nosvc_chamber.join(".cryo")).unwrap();
        std::fs::write(r58_nosvc_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r58_nosvc_chamber.join("plan.md"), "# Keep unit\n").unwrap();
        let nosvc_ready = tmp.path().join("r58-nosvc-ready");
        let nosvc_term = tmp.path().join("r58-nosvc-term");
        let nosvc_py = tmp.path().join("r58_nosvc_live_stub.py");
        std::fs::write(
            &nosvc_py,
            r#"import fcntl, json, os, signal, socket, sys, time
chamber, ready_p, term_p = sys.argv[1:4]
cryo_dir = os.path.join(chamber, ".cryo")
os.makedirs(cryo_dir, exist_ok=True)
lock_f = open(os.path.join(cryo_dir, ".daemon.lock"), "a+")
fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
sock_p = os.path.join(cryo_dir, "cryo.sock")
if os.path.exists(sock_p):
    os.unlink(sock_p)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_p)
srv.listen(4)
srv.settimeout(0.1)
def on_term(_sig, _frame):
    open(term_p, "w").write("term")
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
timer_p = os.path.join(chamber, "timer.json")
with open(timer_p, "w") as tf:
    json.dump({
        "session_number": 3,
        "pid": os.getpid(),
        "agent_override": None,
        "max_session_duration_override": None,
        "instance_id": "r58-nosvc-inst",
        "run_id": "r58-nosvc-run",
        "session_active": False,
        "previous_session_crashed": False,
    }, tf)
open(ready_p, "w").write(str(os.getpid()))
deadline = time.time() + 20.0
while time.time() < deadline:
    try:
        conn, _ = srv.accept()
        with conn:
            conn.recv(4096)
            conn.sendall(b'{"ok":true,"message":"pong"}\n')
    except socket.timeout:
        pass
"#,
        )
        .unwrap();
        let mut nosvc_stub = StdCommand::new("python3")
            .arg(&nosvc_py)
            .arg(&r58_nosvc_chamber)
            .arg(&nosvc_ready)
            .arg(&nosvc_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ns_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !nosvc_ready.exists() && std::time::Instant::now() < ns_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            nosvc_ready.exists(),
            "Round 58 P2-3: live stub failed to start"
        );
        let nosvc_label = cryochamber::service::service_label("daemon", &r58_nosvc_chamber);
        let nosvc_unit_dir = cfg_home.join("systemd/user");
        std::fs::create_dir_all(&nosvc_unit_dir).unwrap();
        let nosvc_unit = nosvc_unit_dir.join(format!("{nosvc_label}.service"));
        std::fs::write(
            &nosvc_unit,
            format!(
                "[Unit]\nDescription=Cryochamber daemon\n[Service]\nWorkingDirectory={}\nExecStart={} daemon\n",
                r58_nosvc_chamber.display(),
                cryo_bin
            ),
        )
        .unwrap();
        let nosvc_sc_dir = tmp.path().join("r58-nosvc-sc-bin");
        std::fs::create_dir_all(&nosvc_sc_dir).unwrap();
        let nosvc_sc_log = tmp.path().join("r58-nosvc-sc.log");
        let nosvc_sc = nosvc_sc_dir.join("systemctl");
        std::fs::write(
            &nosvc_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    rm -f "{cfg}"
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/daemon"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
esac
exit 0
"#,
                log = nosvc_sc_log.display(),
                cfg = r58_nosvc_chamber.join("cryo.toml").display(),
                unit = nosvc_unit.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&nosvc_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let nosvc_path = format!(
            "{}:{}",
            nosvc_sc_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let nosvc_out = StdCommand::new(cryo_bin)
            .arg("restart")
            .current_dir(&r58_nosvc_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("PATH", &nosvc_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        let nosvc_alive = nosvc_stub.try_wait().unwrap().is_none();
        let nosvc_got_term = nosvc_term.exists();
        let _ = nosvc_stub.kill();
        let _ = nosvc_stub.wait();
        assert!(
            !nosvc_out.status.success(),
            "Round 58 P2-3 (18): cryo.toml deletion during uninstall provenance query must fail direct-spawn restart"
        );
        let nosvc_calls = std::fs::read_to_string(&nosvc_sc_log).unwrap_or_default();
        assert!(
            nosvc_calls.contains(" show ") && !nosvc_calls.contains(" disable"),
            "Round 58 P2-3 (18): direct-spawn restart MUST NOT call systemctl disable after cryo.toml disappears during uninstall provenance query:\n{nosvc_calls}"
        );
        assert!(
            nosvc_unit.exists() && !nosvc_got_term && nosvc_alive,
            "Round 58 P2-3 (18): unit file and live daemon must remain intact when uninstall preflight fails"
        );

        // 18b. Round 59 P2-2: Secondary Linux uninstall command (`disable --runtime --now`)
        //      MUST also re-invoke `before_destructive` after the intervening
        //      `systemctl show` query so deleting `cryo.toml` during that query
        //      aborts BEFORE `disable --runtime --now`!
        std::fs::write(r58_nosvc_chamber.join("cryo.toml"), cfg_body).unwrap();
        let rt_ready = tmp.path().join("r59-rt-ready");
        let rt_term = tmp.path().join("r59-rt-term");
        let mut rt_stub = StdCommand::new("python3")
            .arg(&nosvc_py)
            .arg(&r58_nosvc_chamber)
            .arg(&rt_ready)
            .arg(&rt_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let rt_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !rt_ready.exists() && std::time::Instant::now() < rt_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(rt_ready.exists(), "Round 59 P2-2: stub failed to start");
        let rt_show_cnt = tmp.path().join("r59-rt-show-cnt");
        std::fs::write(&rt_show_cnt, "0").unwrap();
        std::fs::write(&nosvc_sc_log, "").unwrap();
        std::fs::write(
            &nosvc_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    c=$(cat '{cnt}')
    c=$((c + 1))
    printf '%s' "$c" > '{cnt}'
    echo "LoadState=loaded"
    echo "ActiveState=active"
    if [ "$c" -ge 3 ]; then
      rm -f "{cfg}"
      echo "UnitFileState=enabled-runtime"
    else
      echo "UnitFileState=enabled"
    fi
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/daemon"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
esac
exit 0
"#,
                log = nosvc_sc_log.display(),
                cnt = rt_show_cnt.display(),
                cfg = r58_nosvc_chamber.join("cryo.toml").display(),
                unit = nosvc_unit.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&nosvc_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rt_out = StdCommand::new(cryo_bin)
            .arg("restart")
            .current_dir(&r58_nosvc_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("PATH", &nosvc_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        let rt_alive = rt_stub.try_wait().unwrap().is_none();
        let rt_got_term = rt_term.exists();
        let _ = rt_stub.kill();
        let _ = rt_stub.wait();
        assert!(
            !rt_out.status.success(),
            "Round 59 P2-2 (18b): deleting cryo.toml during post-disable show must fail restart"
        );
        let rt_calls = std::fs::read_to_string(&nosvc_sc_log).unwrap_or_default();
        assert!(
            rt_calls.contains(" disable --now ") && !rt_calls.contains(" --runtime"),
            "Round 59 P2-2 (18b): secondary `disable --runtime --now` MUST be skipped when cryo.toml disappears during intervening show:\n{rt_calls}"
        );
        assert!(
            nosvc_unit.exists() && !rt_got_term && rt_alive,
            "Round 59 P2-2 (18b): unit and live daemon must remain untouched after secondary preflight abort"
        );

        // 18c. Round 59 P2-3: Direct-spawn restart (`CRYO_NO_SERVICE=1`) MUST
        //      install `MutationCancelGuard` so SIGINT during a blocked
        //      `systemctl` helper kills the helper's process group instead of
        //      leaving an orphaned helper to disable the service!
        std::fs::write(r58_nosvc_chamber.join("cryo.toml"), cfg_body).unwrap();
        let sig_ready = tmp.path().join("r59-sig-ready");
        let sig_term = tmp.path().join("r59-sig-term");
        let mut sig_stub = StdCommand::new("python3")
            .arg(&nosvc_py)
            .arg(&r58_nosvc_chamber)
            .arg(&sig_ready)
            .arg(&sig_term)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let s_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !sig_ready.exists() && std::time::Instant::now() < s_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(sig_ready.exists(), "Round 59 P2-3: stub failed to start");
        let sc_entered = tmp.path().join("r59-sc-entered");
        let sc_pgid_file = tmp.path().join("r59-sc-pgid");
        let sc_orphan_ran = tmp.path().join("r59-sc-orphan-ran");
        std::fs::write(
            &nosvc_sc,
            format!(
                r#"#!/bin/sh
printf '%s' "$$" > "{pgid}"
printf 'entered' > "{entered}"
sleep 5
printf 'orphan' > "{orphan}"
exit 0
"#,
                pgid = sc_pgid_file.display(),
                entered = sc_entered.display(),
                orphan = sc_orphan_ran.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&nosvc_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut sig_cmd = StdCommand::new(cryo_bin);
        sig_cmd
            .arg("restart")
            .current_dir(&r58_nosvc_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("CRYO_NO_SERVICE", "1")
            .env("PATH", &nosvc_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        unsafe {
            sig_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let sig_child = sig_cmd.spawn().unwrap();
        let sc_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (!sc_entered.exists() || !sc_pgid_file.exists())
            && std::time::Instant::now() < sc_wait
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            sc_entered.exists() && sc_pgid_file.exists(),
            "Round 59 P2-3 (18c): direct-spawn restart must invoke systemctl helper"
        );
        let helper_pgid: libc::pid_t = std::fs::read_to_string(&sc_pgid_file)
            .unwrap()
            .trim()
            .parse()
            .expect("R60-P3-8: helper PGID must be numeric");
        let sig_at = std::time::Instant::now();
        assert!(cryochamber::process::send_signal(
            sig_child.id(),
            libc::SIGINT
        ));
        let sig_out = sig_child.wait_with_output().unwrap();
        let sig_elapsed = sig_at.elapsed();
        // Round 60 P3-8: Positively verify the helper process group is gone (ESRCH)
        // rather than relying on a sleep window shorter than the helper's delay.
        let pgid_gone = (0..25).any(|_| {
            let rc = unsafe { libc::kill(-helper_pgid, 0) };
            if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                true
            } else {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        let sig_alive = sig_stub.try_wait().unwrap().is_none();
        let _ = sig_stub.kill();
        let _ = sig_stub.wait();
        assert!(
            !sig_out.status.success(),
            "Round 59 P2-3 (18c): SIGINT during direct-spawn uninstall must fail restart"
        );
        assert!(
            sig_elapsed < std::time::Duration::from_millis(1500),
            "Round 59 P2-3 (18c): SIGINT must promptly kill the systemctl helper process group (took {sig_elapsed:?})"
        );
        assert!(
            pgid_gone,
            "Round 60 P3-8 (18c): systemctl helper process group -{helper_pgid} MUST be terminated (ESRCH)!"
        );
        assert!(
            !sc_orphan_ran.exists() && sig_alive,
            "Round 59 P2-3 (18c): interrupted systemctl helper MUST NOT survive as orphan or kill live daemon"
        );

        // 19. Round 59 P2-9: Deleting `cryo.toml` DURING `service::preflight_install`
        //     (`systemctl show`) on `cryo start` MUST fail BEFORE writing
        //     `timer.json` and with ZERO `systemctl enable/start` calls!
        let r59_start_chamber = tmp.path().join("r59-start-del-cfg-preflight");
        std::fs::create_dir_all(r59_start_chamber.join(".cryo")).unwrap();
        std::fs::write(r59_start_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r59_start_chamber.join("plan.md"), "# Plan\n").unwrap();
        let r59_start_sc_dir = tmp.path().join("r59-start-sc-bin");
        std::fs::create_dir_all(&r59_start_sc_dir).unwrap();
        let r59_start_log = tmp.path().join("r59-start-sc.log");
        let r59_start_sc = r59_start_sc_dir.join("systemctl");
        std::fs::write(
            &r59_start_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    rm -f "{cfg}"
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
    ;;
esac
exit 0
"#,
                log = r59_start_log.display(),
                cfg = r59_start_chamber.join("cryo.toml").display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&r59_start_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let r59_start_unit = cfg_home.join("systemd/user").join(format!(
            "{}.service",
            cryochamber::service::service_label("daemon", &r59_start_chamber)
        ));
        write_mock_busctl_from_unit(
            &r59_start_sc_dir.join("busctl"),
            &r59_start_unit,
            &r59_start_log,
        );
        let r59_start_path = format!(
            "{}:{}",
            r59_start_sc_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let r59_start_out = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&r59_start_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &r59_start_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !r59_start_out.status.success(),
            "Round 59 P2-9 (19): cryo.toml deletion during service preflight must fail cryo start"
        );
        assert!(
            !r59_start_chamber.join("timer.json").exists(),
            "Round 59 P2-9 (19): cryo start MUST NOT publish timer.json after cryo.toml disappears during preflight"
        );
        let r59_start_calls = std::fs::read_to_string(&r59_start_log).unwrap_or_default();
        assert!(
            !r59_start_calls.contains(" enable") && !r59_start_calls.contains(" start"),
            "Round 59 P2-9 (19): cryo start MUST NOT enable/start service after cryo.toml disappears:\n{r59_start_calls}"
        );

        // 19b. Round 60 P2-4: Deleting `cryo.toml` DURING actual service
        //      installation (`systemctl --user enable`, AFTER `preflight_install`
        //      and `timer.json` publication) MUST abort BEFORE `systemctl start`,
        //      roll back the unit file AND disable it, and roll back `timer.json`!
        let r60_start_chamber = tmp.path().join("r60-start-del-cfg-enable");
        std::fs::create_dir_all(r60_start_chamber.join(".cryo")).unwrap();
        std::fs::write(r60_start_chamber.join("cryo.toml"), cfg_body).unwrap();
        std::fs::write(r60_start_chamber.join("plan.md"), "# Plan\n").unwrap();
        let r60_start_sc_dir = tmp.path().join("r60-start-sc-bin");
        std::fs::create_dir_all(&r60_start_sc_dir).unwrap();
        let r60_start_log = tmp.path().join("r60-start-sc.log");
        let r60_start_enabled = tmp.path().join("r60-start-enabled");
        let r60_start_unit = cfg_home.join("systemd/user").join(format!(
            "{}.service",
            cryochamber::service::service_label("daemon", &r60_start_chamber)
        ));
        let r60_start_sc = r60_start_sc_dir.join("systemctl");
        std::fs::write(
            &r60_start_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" enable "*)
    touch "{eflag}"
    rm -f "{cfg}"
    exit 0
    ;;
  *" disable "*)
    rm -f "{eflag}"
    exit 0
    ;;
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=inactive"
      if [ -f "{eflag}" ]; then
        echo "UnitFileState=enabled"
      else
        echo "UnitFileState=disabled"
      fi
      echo "FragmentPath={unit}"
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
                log = r60_start_log.display(),
                eflag = r60_start_enabled.display(),
                cfg = r60_start_chamber.join("cryo.toml").display(),
                unit = r60_start_unit.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&r60_start_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_mock_busctl_from_unit(
            &r60_start_sc_dir.join("busctl"),
            &r60_start_unit,
            &r60_start_log,
        );
        let r60_start_path = format!(
            "{}:{}",
            r60_start_sc_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let r60_start_out = StdCommand::new(cryo_bin)
            .arg("start")
            .current_dir(&r60_start_chamber)
            .env_remove("CRYO_CHAMBER_DIR")
            .env_remove("CRYO_NO_SERVICE")
            .env("PATH", &r60_start_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_abs)
            .output()
            .unwrap();
        assert!(
            !r60_start_out.status.success(),
            "Round 60 P2-4 (19b): cryo.toml deletion during systemctl enable must fail cryo start"
        );
        let r60_start_calls = std::fs::read_to_string(&r60_start_log).unwrap_or_default();
        assert!(
            r60_start_calls.contains(" enable ")
                && r60_start_calls.contains(" disable ")
                && !r60_start_calls.contains(" start ")
                && !r60_start_calls.contains(" restart ")
                && !r60_start_calls.contains(" try-restart "),
            "Round 60 P2-4 (19b): must disable/roll back without ever invoking start/restart:\n{r60_start_calls}"
        );
        assert!(
            !r60_start_unit.exists(),
            "Round 60 P2-4 (19b): newly installed systemd unit must be removed by rollback"
        );
        assert!(
            !r60_start_chamber.join("timer.json").exists(),
            "Round 60 P2-4 (19b): timer.json must be rolled back cleanly after pre-activation failure"
        );

        // 19c & 19d. Round 61 P2-5: Deleting OR replacing `timer.json` with a
        //            different valid state DURING `systemctl enable` MUST abort
        //            BEFORE `systemctl start`, disable/remove the systemd unit,
        //            and preserve any replacement `timer.json` untouched!
        for (variant, replace_body) in [
            ("delete", None),
            (
                "replace",
                Some(
                    r#"{"session_number":99,"pid":null,"agent_override":"/bin/sh -c foreign","max_session_duration_override":null,"instance_id":null,"run_id":"foreign-run","session_active":false,"previous_session_crashed":false}"#,
                ),
            ),
        ] {
            let r61_chamber = tmp.path().join(format!("r61-start-timer-{variant}"));
            std::fs::create_dir_all(r61_chamber.join(".cryo")).unwrap();
            std::fs::write(r61_chamber.join("cryo.toml"), cfg_body).unwrap();
            std::fs::write(r61_chamber.join("plan.md"), "# Plan\n").unwrap();
            let r61_sc_dir = tmp.path().join(format!("r61-start-timer-{variant}-bin"));
            std::fs::create_dir_all(&r61_sc_dir).unwrap();
            let r61_log = tmp.path().join(format!("r61-start-timer-{variant}.log"));
            let r61_enabled = tmp.path().join(format!("r61-start-timer-{variant}.en"));
            let r61_unit = cfg_home.join("systemd/user").join(format!(
                "{}.service",
                cryochamber::service::service_label("daemon", &r61_chamber)
            ));
            let r61_timer = r61_chamber.join("timer.json");
            let enable_mutation = match replace_body {
                None => format!(r#"rm -f "{}""#, r61_timer.display()),
                Some(body) => {
                    let src = tmp.path().join(format!("r61-foreign-timer-{variant}.json"));
                    std::fs::write(&src, body).unwrap();
                    format!(r#"mv -f "{}" "{}""#, src.display(), r61_timer.display())
                }
            };
            let r61_sc = r61_sc_dir.join("systemctl");
            std::fs::write(
                &r61_sc,
                format!(
                    r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" enable "*)
    touch "{eflag}"
    {enable_mutation}
    exit 0
    ;;
  *" disable "*)
    rm -f "{eflag}"
    exit 0
    ;;
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=inactive"
      if [ -f "{eflag}" ]; then
        echo "UnitFileState=enabled"
      else
        echo "UnitFileState=disabled"
      fi
      echo "FragmentPath={unit}"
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
                    log = r61_log.display(),
                    eflag = r61_enabled.display(),
                    unit = r61_unit.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&r61_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
            write_mock_busctl_from_unit(&r61_sc_dir.join("busctl"), &r61_unit, &r61_log);
            let r61_path = format!(
                "{}:{}",
                r61_sc_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let r61_out = StdCommand::new(cryo_bin)
                .arg("start")
                .current_dir(&r61_chamber)
                .env_remove("CRYO_CHAMBER_DIR")
                .env_remove("CRYO_NO_SERVICE")
                .env("PATH", &r61_path)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &cfg_home)
                .env("XDG_STATE_HOME", &state_abs)
                .output()
                .unwrap();
            assert!(
                !r61_out.status.success(),
                "Round 61 P2-5 ({variant}): mutating timer.json during systemctl enable must fail cryo start"
            );
            let r61_calls = std::fs::read_to_string(&r61_log).unwrap_or_default();
            assert!(
                r61_calls.contains(" enable ")
                    && r61_calls.contains(" disable ")
                    && !r61_calls.contains(" start ")
                    && !r61_calls.contains(" restart ")
                    && !r61_calls.contains(" try-restart "),
                "Round 61 P2-5 ({variant}): must disable/roll back without ever starting:\n{r61_calls}"
            );
            assert!(
                !r61_unit.exists(),
                "Round 61 P2-5 ({variant}): newly installed unit must be removed by rollback"
            );
            match replace_body {
                None => assert!(!r61_timer.exists()),
                Some(body) => assert_eq!(
                    std::fs::read_to_string(&r61_timer).unwrap(),
                    body,
                    "Round 61 P2-5 (replace): foreign replacement timer.json MUST be preserved untouched!"
                ),
            }
        }
    }
}

/// Round 61 P2-4: `cryo clean` (waiting on confirmation prompt) and `cryo cancel`
/// (waiting on `.lifecycle.lock`) MUST pin the chamber directory identity BEFORE
/// blocking and abort without modifying a replacement directory placed at the
/// same pathname!
#[cfg(unix)]
#[test]
fn round61_p2_4_cryo_clean_and_cancel_reject_replacement_directory() {
    use std::io::Write;
    use std::process::{Command as StdCommand, Stdio};

    let tmp = tempfile::tempdir().unwrap();
    let empty_bin = tmp.path().join("empty-bin");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(&empty_bin).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let cryo_bin = env!("CARGO_BIN_EXE_cryo");

    // 1. `cryo clean` waiting on confirmation prompt rejects replacement directory.
    {
        let dir = tmp.path().join("r61-clean-swap");
        let moved_orig = tmp.path().join("r61-clean-orig-moved");
        let replacement = tmp.path().join("r61-clean-replacement");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Orig\n").unwrap();

        std::fs::create_dir_all(replacement.join(".cryo")).unwrap();
        std::fs::create_dir_all(replacement.join("messages")).unwrap();
        std::fs::create_dir_all(replacement.join("calls")).unwrap();
        std::fs::write(
            replacement.join("cryo.toml"),
            "agent = \"/bin/sh -c replacement\"\n",
        )
        .unwrap();
        std::fs::write(replacement.join("plan.md"), "# Replacement\n").unwrap();
        std::fs::write(replacement.join("todo.json"), "[\"keep-todo\"]").unwrap();
        std::fs::write(replacement.join("messages/keep.txt"), "keep-msg").unwrap();
        std::fs::write(replacement.join("calls/keep.txt"), "keep-call").unwrap();

        let mut child = StdCommand::new(cryo_bin)
            .arg("clean")
            .current_dir(&dir)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("PATH", &empty_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        // Give `cryo clean` time to capture `ChamberDirPin` and block reading confirmation stdin.
        std::thread::sleep(std::time::Duration::from_millis(120));
        std::fs::rename(&dir, &moved_orig).unwrap();
        std::fs::rename(&replacement, &dir).unwrap();
        child.stdin.as_mut().unwrap().write_all(b"y\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            !out.status.success(),
            "Round 61 P2-4 (clean): replacing chamber dir while awaiting confirmation must fail cryo clean"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("changed identity"),
            "Round 61 P2-4 (clean): expected changed-identity error, got:\n{stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("todo.json")).unwrap(),
            "[\"keep-todo\"]",
            "Round 61 P2-4 (clean): replacement chamber's todo.json MUST survive untouched"
        );
        assert!(
            dir.join("messages/keep.txt").is_file() && dir.join("calls/keep.txt").is_file(),
            "Round 61 P2-4 (clean): replacement chamber's messages/ and calls/ MUST survive untouched"
        );
    }

    // 2. `cryo cancel` blocked on `.lifecycle.lock` rejects replacement directory.
    {
        let dir = tmp.path().join("r61-cancel-swap");
        let moved_orig = tmp.path().join("r61-cancel-orig-moved");
        let replacement = tmp.path().join("r61-cancel-replacement");
        std::fs::create_dir_all(dir.join(".cryo")).unwrap();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(dir.join("plan.md"), "# Orig\n").unwrap();

        std::fs::create_dir_all(replacement.join(".cryo")).unwrap();
        std::fs::write(
            replacement.join("cryo.toml"),
            "agent = \"/bin/sh -c replacement\"\n",
        )
        .unwrap();
        std::fs::write(replacement.join("plan.md"), "# Replacement\n").unwrap();
        let rep_timer = r#"{"session_number":7,"pid":null,"agent_override":null,"max_session_duration_override":null,"instance_id":null,"run_id":"keep-rep","session_active":false,"previous_session_crashed":false}"#;
        std::fs::write(replacement.join("timer.json"), rep_timer).unwrap();

        let lc_lock = cryochamber::lifecycle::acquire_lifecycle_lock(&dir).unwrap();
        let child = StdCommand::new(cryo_bin)
            .arg("cancel")
            .current_dir(&dir)
            .env_remove("CRYO_CHAMBER_DIR")
            .env("PATH", &empty_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        std::thread::sleep(std::time::Duration::from_millis(120));
        std::fs::rename(&dir, &moved_orig).unwrap();
        std::fs::rename(&replacement, &dir).unwrap();
        drop(lc_lock);

        let out = child.wait_with_output().unwrap();
        assert!(
            !out.status.success(),
            "Round 61 P2-4 (cancel): replacing chamber dir while blocked on lifecycle lock must fail cryo cancel"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("changed identity"),
            "Round 61 P2-4 (cancel): expected changed-identity error, got:\n{stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("timer.json")).unwrap(),
            rep_timer,
            "Round 61 P2-4 (cancel): replacement chamber's timer.json MUST survive untouched"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn round48_p2_3_cryohub_restart_validates_config_before_restarting() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command as StdCommand;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let fake_bin = tmp.path().join("fake-bin");
    std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&fake_bin).unwrap();

    let cmd_log = tmp.path().join("service_cmd.log");
    std::fs::write(&cmd_log, "").unwrap();

    // Install a dummy service file so `service::restart` WOULD invoke the OS
    // service manager if `cryohub restart` failed to validate config first!
    let service_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(&state_home);
    let label = cryochamber::service::service_label("hub", &service_dir);
    #[cfg(target_os = "linux")]
    {
        let unit_dir = cfg_home.join("systemd/user");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::write(
            unit_dir.join(format!("{label}.service")),
            "[Unit]\nDescription=Dummy\n[Service]\nExecStart=/usr/bin/true\n",
        )
        .unwrap();
        let sc = fake_bin.join("systemctl");
        std::fs::write(
            &sc,
            format!(
                "#!/bin/sh\necho \"systemctl $*\" >> \"{}\"\nexit 0\n",
                cmd_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        let agents_dir = home.join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join(format!("{label}.plist")),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>Label</key><string>{label}</string></dict></plist>\n"
            ),
        )
        .unwrap();
        let lc = fake_bin.join("launchctl");
        std::fs::write(
            &lc,
            format!(
                "#!/bin/sh\necho \"launchctl $*\" >> \"{}\"\nexit 0\n",
                cmd_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&lc, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let cfg_path = cfg_home.join("cryo/cryohub.toml");
    let cryohub_bin = env!("CARGO_BIN_EXE_cryohub");

    for (name, toml_body, expected_needle) in [
        (
            "relative_chamber_root",
            "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"chambers\"\npublic = true\n",
            "chamber_root",
        ),
        (
            "relative_console_dir",
            &format!(
                "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"{}\"\nconsole_dir = \"rel-console\"\npublic = true\n",
                tmp.path().join("chambers").display()
            ),
            "console_dir",
        ),
    ] {
        std::fs::write(&cfg_path, toml_body).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let out = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "Round 48 P2-3 ({name}): cryohub restart must fail on invalid config"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_needle) && stderr.contains("must be an absolute path"),
            "Round 48 P2-3 ({name}): expected {expected_needle} validation error, got:\n{stderr}"
        );
        let logged = std::fs::read_to_string(&cmd_log).unwrap();
        assert!(
            logged.is_empty(),
            "Round 48 P2-3 ({name}): cryohub restart must invoke ZERO service-manager commands for invalid config, got:\n{logged}"
        );
    }

    // Round 49 P2-3 & Round 50 P2-4/P2-7: Two-root, legacy omitted-XDG,
    // relative installed XDG_DATA_HOME, and legacy daemon CLI argument override
    // regressions — ALL must fail BEFORE invoking ANY service-manager command!
    {
        let default_cfg_root = home.join(".config");
        std::fs::create_dir_all(default_cfg_root.join("cryo")).unwrap();
        let valid_other_cfg = tmp.path().join("valid-other-cfg");
        std::fs::create_dir_all(valid_other_cfg.join("cryo")).unwrap();
        let valid_chambers = tmp.path().join("valid-chambers");
        let valid_toml = format!(
            "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"{}\"\npublic = true\n",
            valid_chambers.display()
        );
        let valid_open_toml = format!(
            "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"{}\"\npublic = false\n",
            valid_chambers.display()
        );
        std::fs::write(valid_other_cfg.join("cryo/cryohub.toml"), &valid_toml).unwrap();
        let invalid_default_toml =
            "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"chambers\"\npublic = true\n";
        std::fs::write(
            default_cfg_root.join("cryo/cryohub.toml"),
            invalid_default_toml,
        )
        .unwrap();

        #[cfg(target_os = "linux")]
        let (
            service_file,
            pinned_default_body,
            legacy_omitted_body,
            rel_data_body,
            host_override_body,
        ) = {
            let legacy_units = default_cfg_root.join("systemd/user");
            std::fs::create_dir_all(&legacy_units).unwrap();
            let _ = std::fs::remove_file(
                cfg_home
                    .join("systemd/user")
                    .join(format!("{label}.service")),
            );
            (
                legacy_units.join(format!("{label}.service")),
                format!(
                    "[Unit]\nDescription=Hub\n[Service]\nExecStart={cryohub_bin} daemon --public\n\
                     Environment=\"XDG_CONFIG_HOME={}\"\n\
                     Environment=\"XDG_STATE_HOME={}\"\n\
                     Environment=\"XDG_DATA_HOME=\"\n",
                    default_cfg_root.display(),
                    state_home.display()
                ),
                format!("[Unit]\nDescription=Hub\n[Service]\nExecStart={cryohub_bin} daemon\n"),
                format!(
                    "[Unit]\nDescription=Hub\n[Service]\nExecStart={cryohub_bin} daemon --public\n\
                     Environment=\"XDG_CONFIG_HOME={}\"\n\
                     Environment=\"XDG_STATE_HOME={}\"\n\
                     Environment=\"XDG_DATA_HOME=relative-data\"\n",
                    valid_other_cfg.display(),
                    state_home.display()
                ),
                format!(
                    "[Unit]\nDescription=Hub\n[Service]\nExecStart={cryohub_bin} daemon --host 0.0.0.0\n\
                     Environment=\"XDG_CONFIG_HOME={}\"\n\
                     Environment=\"XDG_STATE_HOME={}\"\n\
                     Environment=\"XDG_DATA_HOME=\"\n",
                    valid_other_cfg.display(),
                    state_home.display()
                ),
            )
        };
        #[cfg(target_os = "macos")]
        let (
            service_file,
            pinned_default_body,
            legacy_omitted_body,
            rel_data_body,
            host_override_body,
        ) = {
            let agents_dir = home.join("Library/LaunchAgents");
            std::fs::create_dir_all(&agents_dir).unwrap();
            (
                agents_dir.join(format!("{label}.plist")),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>Label</key><string>{label}</string>\
                     <key>ProgramArguments</key><array><string>{cryohub_bin}</string><string>daemon</string><string>--public</string></array>\
                     <key>EnvironmentVariables</key><dict>\
                       <key>XDG_CONFIG_HOME</key><string>{}</string>\
                       <key>XDG_STATE_HOME</key><string>{}</string>\
                       <key>XDG_DATA_HOME</key><string></string>\
                     </dict></dict></plist>\n",
                    default_cfg_root.display(),
                    state_home.display()
                ),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>Label</key><string>{label}</string>\
                     <key>ProgramArguments</key><array><string>{cryohub_bin}</string><string>daemon</string></array>\
                     </dict></plist>\n"
                ),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>Label</key><string>{label}</string>\
                     <key>ProgramArguments</key><array><string>{cryohub_bin}</string><string>daemon</string><string>--public</string></array>\
                     <key>EnvironmentVariables</key><dict>\
                       <key>XDG_CONFIG_HOME</key><string>{}</string>\
                       <key>XDG_STATE_HOME</key><string>{}</string>\
                       <key>XDG_DATA_HOME</key><string>relative-data</string>\
                     </dict></dict></plist>\n",
                    valid_other_cfg.display(),
                    state_home.display()
                ),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>Label</key><string>{label}</string>\
                     <key>ProgramArguments</key><array><string>{cryohub_bin}</string><string>daemon</string><string>--host</string><string>0.0.0.0</string></array>\
                     <key>EnvironmentVariables</key><dict>\
                       <key>XDG_CONFIG_HOME</key><string>{}</string>\
                       <key>XDG_STATE_HOME</key><string>{}</string>\
                       <key>XDG_DATA_HOME</key><string></string>\
                     </dict></dict></plist>\n",
                    valid_other_cfg.display(),
                    state_home.display()
                ),
            )
        };

        // (a) R68-P2-21 + Round 49 P2-3: Pinned default root with invalid
        //     `chamber_root` while caller passes a DIFFERENT `XDG_CONFIG_HOME`
        //     MUST reject the config-directory mismatch BEFORE invoking
        //     `validate` (and without touching the service's config dir), while
        //     an aligned caller (`XDG_CONFIG_HOME` unset -> default root)
        //     reaches `validate` and rejects the invalid `chamber_root`!
        std::fs::write(&service_file, &pinned_default_body).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let out_pinned = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &valid_other_cfg)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_pinned.status.success(),
            "R68-P2-21 (pinned_default_root): restart must reject mismatched config root before validate"
        );
        let stderr_pinned = String::from_utf8_lossy(&out_pinned.stderr);
        assert!(
            stderr_pinned.contains("uses configuration directory")
                && stderr_pinned.contains("XDG_CONFIG_HOME"),
            "R68-P2-21 (pinned_default_root): expected config-directory mismatch error, got:\n{stderr_pinned}"
        );
        assert!(
            std::fs::read_to_string(&cmd_log).unwrap().is_empty(),
            "R68-P2-21 (pinned_default_root): must invoke ZERO service-manager commands"
        );
        let out_aligned = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_aligned.status.success(),
            "Round 49 P2-3 (aligned_default_root): restart must reject invalid actual service config"
        );
        let stderr_aligned = String::from_utf8_lossy(&out_aligned.stderr);
        assert!(
            stderr_aligned.contains("chamber_root")
                && stderr_aligned.contains("must be an absolute path"),
            "Round 49 P2-3 (aligned_default_root): expected chamber_root validation error, got:\n{stderr_aligned}"
        );
        assert!(
            std::fs::read_to_string(&cmd_log).unwrap().is_empty(),
            "Round 49 P2-3 (aligned_default_root): must invoke ZERO service-manager commands"
        );

        // (b) Round 50 P2-4: Legacy service omitting XDG_CONFIG_HOME MUST fail
        //     closed (cannot assume $HOME/.config when service manager can
        //     inherit a different XDG_CONFIG_HOME), even when caller's default
        //     config is valid!
        std::fs::write(default_cfg_root.join("cryo/cryohub.toml"), &valid_toml).unwrap();
        std::fs::write(&service_file, &legacy_omitted_body).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let out_legacy = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_legacy.status.success(),
            "Round 50 P2-4: legacy service omitting XDG_CONFIG_HOME must fail closed"
        );
        let stderr_legacy = String::from_utf8_lossy(&out_legacy.stderr);
        assert!(
            stderr_legacy.contains("does not pin an explicit XDG_CONFIG_HOME")
                && stderr_legacy.contains("cryohub start"),
            "Round 50 P2-4: expected unpinned XDG_CONFIG_HOME error, got:\n{stderr_legacy}"
        );
        assert!(
            std::fs::read_to_string(&cmd_log).unwrap().is_empty(),
            "Round 50 P2-4: unpinned legacy service must invoke ZERO service-manager commands"
        );

        // (c) Also when BOTH roots are valid but differ, refuse mismatched config root!
        std::fs::write(&service_file, &pinned_default_body).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let out_mismatch = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &valid_other_cfg)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_mismatch.status.success(),
            "Round 49 P2-3: restart across two different valid config roots must refuse mismatched config directory"
        );
        let stderr_mm = String::from_utf8_lossy(&out_mismatch.stderr);
        assert!(
            stderr_mm.contains("uses configuration directory")
                && stderr_mm.contains("XDG_CONFIG_HOME"),
            "Round 49 P2-3: expected config-directory mismatch error, got:\n{stderr_mm}"
        );
        assert!(
            std::fs::read_to_string(&cmd_log).unwrap().is_empty(),
            "Round 49 P2-3: mismatched config directory must invoke ZERO service-manager commands"
        );

        // (d) Round 50 P2-7: Installed service pinning relative XDG_DATA_HOME
        //     must be rejected BEFORE restart even when caller env & TOML are valid!
        std::fs::write(&service_file, &rel_data_body).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let out_reldata = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &valid_other_cfg)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_reldata.status.success(),
            "Round 50 P2-7: relative XDG_DATA_HOME in installed service must fail restart"
        );
        let stderr_rd = String::from_utf8_lossy(&out_reldata.stderr);
        assert!(
            stderr_rd.contains("XDG_DATA_HOME") && stderr_rd.contains("relative"),
            "Round 50 P2-7: expected relative XDG_DATA_HOME error, got:\n{stderr_rd}"
        );
        assert!(
            std::fs::read_to_string(&cmd_log).unwrap().is_empty(),
            "Round 50 P2-7: relative XDG_DATA_HOME must invoke ZERO service-manager commands"
        );

        // (e) Round 50 P2-7: Installed `daemon --host 0.0.0.0` combined with a
        //     TOML switched to loopback open mode (`public = false`) must be
        //     rejected BEFORE restart!
        std::fs::write(valid_other_cfg.join("cryo/cryohub.toml"), &valid_open_toml).unwrap();
        std::fs::write(&service_file, &host_override_body).unwrap();
        std::fs::write(&cmd_log, "").unwrap();
        let out_host_ov = StdCommand::new(cryohub_bin)
            .arg("restart")
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &valid_other_cfg)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_host_ov.status.success(),
            "Round 50 P2-7: installed daemon --host 0.0.0.0 with open-mode TOML must fail restart"
        );
        let stderr_ho = String::from_utf8_lossy(&out_host_ov.stderr);
        assert!(
            stderr_ho.contains("non-loopback") && stderr_ho.contains("0.0.0.0"),
            "Round 50 P2-7: expected non-loopback bind policy error for --host 0.0.0.0 override, got:\n{stderr_ho}"
        );
        assert!(
            std::fs::read_to_string(&cmd_log).unwrap().is_empty(),
            "Round 50 P2-7: rejected host override must invoke ZERO service-manager commands"
        );

        // (f) Round 51 P2-4 & P3-3 (Linux):
        //     - Stale manager-loaded `Environment` / `ExecStartEx` with
        //       `NeedDaemonReload=no` (e.g. unit restored with preserved mtime)
        //       MUST be rejected with ZERO `systemctl --user restart` calls!
        //     - Installed `daemon --public` override over a TOML with
        //       `host = "0.0.0.0"` + `public = false` MUST succeed once manager
        //       properties match the unit on disk!
        #[cfg(target_os = "linux")]
        {
            let sc_restart = fake_bin.join("systemctl");
            let bc_restart = fake_bin.join("busctl");
            let bc_restart_log = tmp.path().join("restart-bc.log");
            let stale_mode_file = tmp.path().join("restart-stale-mode");
            let valid_public_unit = format!(
                "[Unit]\nDescription=Hub\n[Service]\nExecStart={cryohub_bin} daemon --public\n\
                 Environment=\"XDG_CONFIG_HOME={}\"\n\
                 Environment=\"XDG_STATE_HOME={}\"\n\
                 Environment=\"XDG_DATA_HOME=\"\n",
                valid_other_cfg.display(),
                state_home.display()
            );
            std::fs::write(&service_file, &valid_public_unit).unwrap();
            std::fs::write(
                &sc_restart,
                format!(
                    r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" restart "*)
    exit 0
    ;;
esac
exit 0
"#,
                    log = cmd_log.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&sc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();

            // First: stale manager cached XDG_CONFIG_HOME (even though NeedDaemonReload=no!)
            std::fs::write(&stale_mode_file, "stale_env").unwrap();
            std::fs::write(
                &bc_restart,
                format!(
                    r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*) exit 1 ;;
  *"Properties GetAll"*)
    mode="$(cat "{mode}")"
    python3 - "{unit}" "$mode" "{stale_cfg}" <<'PY'
import json, shlex, sys
p, mode, stale_cfg = sys.argv[1], sys.argv[2], sys.argv[3]
exec_args, envs = [], []
for line in open(p):
    s = line.strip()
    if s.startswith("ExecStart="):
        exec_args = shlex.split(s[len("ExecStart="):])
    elif s.startswith("Environment="):
        envs.extend(shlex.split(s[len("Environment="):]))
if mode == "stale_env":
    envs = [f"XDG_CONFIG_HOME={{stale_cfg}}" if e.startswith("XDG_CONFIG_HOME=") else e for e in envs]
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
                    log = bc_restart_log.display(),
                    mode = stale_mode_file.display(),
                    unit = service_file.display(),
                    stale_cfg = default_cfg_root.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();

            let path_with_sys = format!("{}:/usr/bin:/bin", fake_bin.display());
            std::fs::write(valid_other_cfg.join("cryo/cryohub.toml"), &valid_toml).unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_stale_mgr = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(
                !out_stale_mgr.status.success(),
                "Round 51 P2-4: stale manager-loaded Environment with NeedDaemonReload=no must fail restart"
            );
            let calls_stale_mgr = std::fs::read_to_string(&cmd_log).unwrap();
            assert!(
                !calls_stale_mgr.contains(" restart "),
                "Round 51 P2-4: stale manager definition must invoke ZERO `systemctl restart` calls:\n{calls_stale_mgr}"
            );

            // Second (Round 51 P3-3): TOML has `host = "0.0.0.0"` + `public = false`,
            // while installed unit passes `daemon --public` and manager matches ->
            // `cryohub restart` MUST succeed because `--public` overrides `public = false`!
            let override_toml = format!(
                "host = \"0.0.0.0\"\nport = 8765\nchamber_root = \"{}\"\npublic = false\n",
                valid_chambers.display()
            );
            std::fs::write(valid_other_cfg.join("cryo/cryohub.toml"), &override_toml).unwrap();
            std::fs::write(&stale_mode_file, "match").unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_public_override = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(
                out_public_override.status.success(),
                "Round 51 P3-3: installed `daemon --public` override must satisfy bind policy on `host = 0.0.0.0, public = false` TOML:\nstderr: {}",
                String::from_utf8_lossy(&out_public_override.stderr)
            );
            assert!(
                std::fs::read_to_string(&cmd_log)
                    .unwrap()
                    .contains(" restart "),
                "Round 51 P3-3: valid effective restart must invoke `systemctl restart`"
            );

            // Third (Round 54 P2-3): Configuration drift injected inside the
            // last `busctl Properties GetAll` call MUST block `systemctl restart`!
            let restart_cfg_path = valid_other_cfg.join("cryo/cryohub.toml");
            let bc_drift_fired = tmp.path().join("restart-bc-drift-fired");
            let _ = std::fs::remove_file(&bc_drift_fired);
            std::fs::write(&restart_cfg_path, &valid_toml).unwrap();
            std::fs::write(
                &bc_restart,
                format!(
                    r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*) exit 1 ;;
  *"Properties GetAll"*)
    if [ "$(cat '{mode}')" = "drift_cfg" ]; then
      printf 'host = "127.0.0.1"\nport = 8765\nchamber_root = "relative-bad"\npublic = true\n' > "{cfg}"
      touch "{fired}"
    fi
    python3 - "{unit}" <<'PY'
import json, shlex, sys
p = sys.argv[1]
exec_args, envs = [], []
for line in open(p):
    s = line.strip()
    if s.startswith("ExecStart="):
        exec_args = shlex.split(s[len("ExecStart="):])
    elif s.startswith("Environment="):
        envs.extend(shlex.split(s[len("Environment="):]))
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
                    log = bc_restart_log.display(),
                    mode = stale_mode_file.display(),
                    cfg = restart_cfg_path.display(),
                    fired = bc_drift_fired.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&stale_mode_file, "drift_cfg").unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_cfg_drift_restart = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(!out_cfg_drift_restart.status.success());
            assert!(
                bc_drift_fired.exists(),
                "Round 54 P2-3: busctl config-drift hook must have fired"
            );
            let calls_drift = std::fs::read_to_string(&cmd_log).unwrap();
            assert!(
                !calls_drift.contains(" restart "),
                "Round 54 P2-3: config drift during busctl verification must invoke ZERO `systemctl restart` calls:\n{calls_drift}"
            );

            // Fourth (Round 54 P2-7): `ActiveState=active` initially, then
            // `ActiveState=deactivating` during the final post-`busctl` refresh
            // -> MUST reject restart (ZERO `systemctl restart` calls!) and
            // report operator-initiated shutdown!
            std::fs::write(&restart_cfg_path, &valid_toml).unwrap();
            std::fs::write(&stale_mode_file, "match").unwrap();
            let deact_cnt = tmp.path().join("restart-deact-cnt");
            let _ = std::fs::remove_file(&deact_cnt);
            std::fs::write(
                &sc_restart,
                format!(
                    r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    n=0
    if [ -f "{cnt}" ]; then n=$(cat "{cnt}"); fi
    n=$((n + 1))
    echo "$n" > "{cnt}"
    echo "LoadState=loaded"
    if [ "$n" -ge 2 ]; then
      echo "ActiveState=deactivating"
    else
      echo "ActiveState=active"
    fi
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" restart "*)
    exit 0
    ;;
esac
exit 0
"#,
                    log = cmd_log.display(),
                    cnt = deact_cnt.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&sc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_deact_restart = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(
                !out_deact_restart.status.success(),
                "Round 54 P2-7: deactivating unit on final refresh must fail cryohub restart"
            );
            let stderr_deact = String::from_utf8_lossy(&out_deact_restart.stderr);
            assert!(
                stderr_deact.contains("deactivating"),
                "Round 54 P2-7: expected deactivating shutdown error, got:\n{stderr_deact}"
            );
            let calls_deact = std::fs::read_to_string(&cmd_log).unwrap();
            assert!(
                !calls_deact.contains(" restart "),
                "Round 54 P2-7: deactivating unit on final refresh must invoke ZERO `systemctl restart` calls:\n{calls_deact}"
            );

            // Fifth (Round 55 P2-4): Retarget `$XDG_CONFIG_HOME/cryo` symlink
            // from dir A -> dir B (with BYTE-IDENTICAL `cryohub.toml`!) inside
            // `busctl Properties GetAll` -> MUST fail restart with ZERO
            // `systemctl restart` calls!
            let dir_a = tmp.path().join("r55-linux-cfg-a");
            let dir_b = tmp.path().join("r55-linux-cfg-b");
            std::fs::create_dir_all(&dir_a).unwrap();
            std::fs::create_dir_all(&dir_b).unwrap();
            std::fs::write(dir_a.join("cryohub.toml"), &valid_toml).unwrap();
            std::fs::write(dir_b.join("cryohub.toml"), &valid_toml).unwrap();
            let cryo_link = valid_other_cfg.join("cryo");
            let _ = std::fs::remove_dir_all(&cryo_link);
            let _ = std::fs::remove_file(&cryo_link);
            std::os::unix::fs::symlink(&dir_a, &cryo_link).unwrap();

            let rt_fired = tmp.path().join("r55-retarget-fired");
            let _ = std::fs::remove_file(&rt_fired);
            std::fs::write(
                &sc_restart,
                format!(
                    r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" restart "*)
    exit 0
    ;;
esac
exit 0
"#,
                    log = cmd_log.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&sc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(
                &bc_restart,
                format!(
                    r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*) exit 1 ;;
  *"Properties GetAll"*)
    if [ "$(cat '{mode}')" = "retarget_dir" ]; then
      rm -f "{lnk}"
      ln -s "{dirb}" "{lnk}"
      touch "{fired}"
    fi
    python3 - "{unit}" <<'PY'
import json, shlex, sys
p = sys.argv[1]
exec_args, envs = [], []
for line in open(p):
    s = line.strip()
    if s.startswith("ExecStart="):
        exec_args = shlex.split(s[len("ExecStart="):])
    elif s.startswith("Environment="):
        envs.extend(shlex.split(s[len("Environment="):]))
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
                    log = bc_restart_log.display(),
                    mode = stale_mode_file.display(),
                    lnk = cryo_link.display(),
                    dirb = dir_b.display(),
                    fired = rt_fired.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&stale_mode_file, "retarget_dir").unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_retarget_restart = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(!out_retarget_restart.status.success());
            assert!(
                rt_fired.exists(),
                "Round 55 P2-4 (Linux): busctl symlink-retarget hook must have fired"
            );
            let stderr_rt = String::from_utf8_lossy(&out_retarget_restart.stderr);
            assert!(
                stderr_rt.contains("changed identity during restart verification"),
                "Round 55 P2-4 (Linux): expected config dir identity error, got:\n{stderr_rt}"
            );
            let calls_rt = std::fs::read_to_string(&cmd_log).unwrap();
            assert!(
                !calls_rt.contains(" restart "),
                "Round 55 P2-4 (Linux): retargeted config dir symlink must invoke ZERO `systemctl restart` calls:\n{calls_rt}"
            );

            // Sixth (Round 55 P3-2): Valid >300 KiB `cryohub.toml` (exceeding
            // 256 KiB service-file limit but under 1 MiB `MAX_CONFIG_FILE_BYTES`)
            // MUST succeed `cryohub restart`!
            let padded_300k = format!("{valid_toml}# {}\n", "x".repeat(310 * 1024));
            std::fs::write(dir_b.join("cryohub.toml"), &padded_300k).unwrap();
            std::fs::write(&stale_mode_file, "match").unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_300k = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(
                out_300k.status.success(),
                "Round 55 P3-2: valid 300 KiB cryohub.toml must pass cryohub restart:\n{}",
                String::from_utf8_lossy(&out_300k.stderr)
            );
            assert!(
                std::fs::read_to_string(&cmd_log)
                    .unwrap()
                    .contains(" restart "),
                "Round 55 P3-2: valid 300 KiB cryohub.toml restart must invoke systemctl restart"
            );

            // Seventh (Round 56 P2-5): Zero-exit `systemctl restart` followed
            // by `ActiveState=inactive` and `MainPID=0` (e.g. a `Type=simple`
            // unit failing to exec or exiting immediately) MUST fail
            // `cryohub restart`!
            std::fs::write(dir_b.join("cryohub.toml"), &valid_toml).unwrap();
            let post_restart_flag = tmp.path().join("r56-restarted-flag");
            let _ = std::fs::remove_file(&post_restart_flag);
            std::fs::write(
                &sc_restart,
                format!(
                    r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    if [ -f "{rflag}" ]; then
      echo "ActiveState=inactive"
      echo "MainPID=0"
      echo "TasksCurrent=[not set]"
    else
      echo "ActiveState=active"
      echo "MainPID=4242"
      echo "TasksCurrent=1"
    fi
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "ControlGroup=/user.slice/hub"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" restart "*)
    touch "{rflag}"
    exit 0
    ;;
esac
exit 0
"#,
                    log = cmd_log.display(),
                    rflag = post_restart_flag.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&sc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_inactive_post = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(
                post_restart_flag.exists(),
                "Round 56 P2-5: mock systemctl restart must have run"
            );
            assert!(
                !out_inactive_post.status.success(),
                "Round 56 P2-5: zero-exit systemctl restart followed by ActiveState=inactive & MainPID=0 must fail cryohub restart"
            );
            let stderr_inact = String::from_utf8_lossy(&out_inactive_post.stderr);
            assert!(
                stderr_inact.contains("ActiveState=inactive") && stderr_inact.contains("MainPID=0"),
                "Round 56 P2-5: expected inactive/MainPID=0 failure message, got:\n{stderr_inact}"
            );

            // Eighth (Round 57 P2-9): Zero-exit `systemctl restart` that leaves
            // `ActiveState=active, MainPID=4242` BUT introduces a changed
            // effective systemd manager definition (e.g. `NeedDaemonReload=yes`
            // or a concurrent drop-in / `busctl` Environment change during
            // restart) MUST FAIL `cryohub restart`!
            let post_drift_flag = tmp.path().join("r57-post-drift-flag");
            let _ = std::fs::remove_file(&post_drift_flag);
            std::fs::write(
                &sc_restart,
                format!(
                    r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" restart "*)
    touch "{rflag}"
    exit 0
    ;;
esac
exit 0
"#,
                    log = cmd_log.display(),
                    rflag = post_drift_flag.display(),
                    unit = service_file.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&sc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(
                &bc_restart,
                format!(
                    r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*) exit 1 ;;
  *"Properties GetAll"*)
    python3 - "{unit}" "{rflag}" "{alt_cfg}" <<'PY'
import json, os, shlex, sys
p, rflag, alt_cfg = sys.argv[1], sys.argv[2], sys.argv[3]
exec_args, envs = [], []
for line in open(p):
    s = line.strip()
    if s.startswith("ExecStart="):
        exec_args = shlex.split(s[len("ExecStart="):])
    elif s.startswith("Environment="):
        envs.extend(shlex.split(s[len("Environment="):]))
if os.path.exists(rflag):
    # Simulate a concurrent drop-in + daemon-reload during restart changing
    # effective XDG_CONFIG_HOME without modifying the validated fragment!
    envs = [f"XDG_CONFIG_HOME={{alt_cfg}}" if e.startswith("XDG_CONFIG_HOME=") else e for e in envs]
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
                    log = bc_restart_log.display(),
                    unit = service_file.display(),
                    rflag = post_drift_flag.display(),
                    alt_cfg = default_cfg_root.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bc_restart, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&cmd_log, "").unwrap();
            let out_post_drift = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &path_with_sys)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &valid_other_cfg)
                .env("XDG_STATE_HOME", &state_home)
                .output()
                .unwrap();
            assert!(
                post_drift_flag.exists(),
                "Round 57 P2-9: mock systemctl restart must have run"
            );
            assert!(
                !out_post_drift.status.success(),
                "Round 57 P2-9: changed effective systemd definition after restart must fail cryohub restart!"
            );
            let stderr_pd = String::from_utf8_lossy(&out_post_drift.stderr);
            assert!(
                stderr_pd.contains("post-restart effective systemd definition"),
                "Round 57 P2-9: expected post-restart effective-definition mismatch error, got:\n{stderr_pd}"
            );
        }

        // Round 56 P2-4 (Linux + macOS): Retarget `$XDG_CONFIG_HOME/cryo`
        // symlink from dir A -> dir B (with BYTE-IDENTICAL valid `cryohub.toml`)
        // WHILE `cryohub restart` is blocked waiting on `dir_A/cryohub.lock` ->
        // MUST fail closed immediately upon lock acquisition with ZERO
        // service-manager calls!
        {
            let lock_state = tmp.path().join("aaa-r56-lock-state");
            let lock_dir_a = tmp.path().join("zzz-r56-lock-dir-a");
            let lock_dir_b = tmp.path().join("zzz-r56-lock-dir-b");
            let lock_cfg_home = tmp.path().join("r56-lock-cfg-home");
            std::fs::create_dir_all(&lock_state).unwrap();
            std::fs::create_dir_all(&lock_dir_a).unwrap();
            std::fs::create_dir_all(&lock_dir_b).unwrap();
            std::fs::create_dir_all(&lock_cfg_home).unwrap();
            std::fs::write(lock_dir_a.join("cryohub.toml"), &valid_toml).unwrap();
            std::fs::write(lock_dir_b.join("cryohub.toml"), &valid_toml).unwrap();
            let lock_cryo_link = lock_cfg_home.join("cryo");
            std::os::unix::fs::symlink(&lock_dir_a, &lock_cryo_link).unwrap();

            // Pre-create both lock files and inspect their Unix `(dev, ino)` so
            // we hold whichever lock sorts SECOND in `FileLock::acquire_all_exclusive`
            // and poll the FIRST lock, deterministically proving `cryohub restart`
            // already pinned `zzz-r56-lock-dir-a`, acquired the first lock, and is
            // blocked waiting on the second lock (Round 56 P2-4, Round 57 P3-2)!
            use std::os::unix::fs::MetadataExt;
            let lock_svc_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(&lock_state);
            std::fs::create_dir_all(&lock_svc_dir).unwrap();
            let svc_lock_file = lock_svc_dir.join("cryohub-service.lock");
            let cfg_lock_file = lock_dir_a.join("cryohub.lock");
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&svc_lock_file)
                .unwrap();
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&cfg_lock_file)
                .unwrap();
            let svc_id = {
                let m = std::fs::metadata(&svc_lock_file).unwrap();
                (m.dev(), m.ino())
            };
            let cfg_id = {
                let m = std::fs::metadata(&cfg_lock_file).unwrap();
                (m.dev(), m.ino())
            };
            let (first_lock_file, second_lock_file) = if svc_id <= cfg_id {
                (svc_lock_file, cfg_lock_file)
            } else {
                (cfg_lock_file, svc_lock_file)
            };
            let held_second_lock =
                cryochamber::persistence::FileLock::lock_exclusive(&second_lock_file).unwrap();

            std::fs::write(&cmd_log, "").unwrap();
            let lock_child = StdCommand::new(cryohub_bin)
                .arg("restart")
                .env("PATH", &fake_bin)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &lock_cfg_home)
                .env("XDG_STATE_HOME", &lock_state)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();

            let wait_dl = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut acquired_first_lock = false;
            while std::time::Instant::now() < wait_dl {
                if cryochamber::persistence::FileLock::try_lock_exclusive(&first_lock_file)
                    .unwrap()
                    .is_none()
                {
                    acquired_first_lock = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            assert!(
                acquired_first_lock,
                "Round 56 P2-4: cryohub restart did not acquire first lock before blocking on second lock"
            );

            // Retarget `$XDG_CONFIG_HOME/cryo` symlink from dir A -> dir B
            // while `cryohub restart` is blocked on the second lock!
            let tmp_link = lock_cfg_home.join(".cryo-next-link");
            let _ = std::fs::remove_file(&tmp_link);
            std::os::unix::fs::symlink(&lock_dir_b, &tmp_link).unwrap();
            std::fs::rename(&tmp_link, &lock_cryo_link).unwrap();

            // Release second lock so `cryohub restart` wakes up and finishes lock acquisition.
            drop(held_second_lock);

            let out_lock_retarget = lock_child.wait_with_output().unwrap();
            assert!(
                !out_lock_retarget.status.success(),
                "Round 56 P2-4: symlink retarget while waiting on hub config lock must fail cryohub restart"
            );
            let stderr_lr = String::from_utf8_lossy(&out_lock_retarget.stderr);
            assert!(
                stderr_lr.contains(
                    "changed identity while acquiring or holding the hub transaction lock"
                ),
                "Round 56 P2-4: expected transaction-lock dir identity error, got:\n{stderr_lr}"
            );
            let calls_lr = std::fs::read_to_string(&cmd_log).unwrap();
            assert!(
                calls_lr.is_empty(),
                "Round 56 P2-4: symlink retarget during lock wait must invoke ZERO service-manager commands, got:\n{calls_lr}"
            );
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn round49_p3_5_cryohub_start_service_preflight_preserves_config_and_tokens() {
    use std::os::unix::ffi::OsStrExt;
    use std::process::Command as StdCommand;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let chamber_root = tmp.path().join("chambers-should-not-be-created");
    std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let cfg_path = cfg_home.join("cryo/cryohub.toml");
    let tokens_path = cfg_home.join("cryo/cryohub-tokens.json");
    let orig_toml = format!(
        "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"{}\"\npublic = true\n",
        chamber_root.display()
    );
    std::fs::write(&cfg_path, &orig_toml).unwrap();

    let cryohub_bin = env!("CARGO_BIN_EXE_cryohub");

    // 1. Non-UTF-8 PATH must fail service-mode `cryohub start --port 9123`
    //    WITHOUT persisting port 9123, creating chamber_root, or creating tokens!
    let bad_path = std::ffi::OsStr::from_bytes(b"/usr/bin:/tmp/bad\xffpath");
    let out_bad_path = StdCommand::new(cryohub_bin)
        .args(["start", "--port", "9123"])
        .env("PATH", bad_path)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .output()
        .unwrap();
    assert!(
        !out_bad_path.status.success(),
        "Round 49 P3-5: non-UTF-8 PATH must fail service-mode cryohub start"
    );
    let stderr_bp = String::from_utf8_lossy(&out_bad_path.stderr);
    assert!(
        stderr_bp.contains("PATH") && stderr_bp.contains("non-UTF-8"),
        "Round 49 P3-5: expected non-UTF-8 PATH error, got:\n{stderr_bp}"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        orig_toml,
        "Round 49 P3-5: rejected cryohub start --port 9123 must preserve cryohub.toml"
    );
    assert!(
        !tokens_path.exists(),
        "Round 49 P3-5: rejected cryohub start must not create cryohub-tokens.json"
    );
    assert!(
        !chamber_root.exists(),
        "Round 49 P3-5: rejected cryohub start must not create chamber_root directory"
    );

    // 2. On Linux, missing `busctl` must also fail service-mode `cryohub start --port 9123`
    //    WITHOUT persisting port 9123, creating chamber_root, or creating tokens!
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake_bin = tmp.path().join("fake-bin");
        std::fs::create_dir_all(&fake_bin).unwrap();
        let sc = fake_bin.join("systemctl");
        std::fs::write(
            &sc,
            "#!/bin/sh\n\
             echo \"LoadState=not-found\"\n\
             echo \"ActiveState=inactive\"\n\
             echo \"UnitFileState=\"\n\
             echo \"FragmentPath=\"\n\
             echo \"DropInPaths=\"\n\
             echo \"MainPID=0\"\n\
             echo \"ControlGroup=\"\n\
             echo \"TasksCurrent=[not set]\"\n\
             echo \"NeedDaemonReload=no\"\n\
             exit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_no_busctl = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_no_busctl.status.success(),
            "Round 49 P3-5: missing busctl must fail service-mode cryohub start"
        );
        let stderr_nb = String::from_utf8_lossy(&out_no_busctl.stderr);
        assert!(
            stderr_nb.contains("busctl"),
            "Round 49 P3-5: expected missing busctl error, got:\n{stderr_nb}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            orig_toml,
            "Round 49 P3-5: missing busctl must preserve cryohub.toml"
        );
        assert!(
            !tokens_path.exists(),
            "Round 49 P3-5: missing busctl must not create cryohub-tokens.json"
        );
        assert!(
            !chamber_root.exists(),
            "Round 49 P3-5: missing busctl must not create chamber_root directory"
        );

        // 3. Round 50 P2-3 / P3-1: Linux excluded manager `UnitPath` must fail
        //    in preflight without persisting port 9123, tokens, or chamber_root!
        let other_unit_dir = tmp.path().join("other-manager-unit-path");
        std::fs::create_dir_all(&other_unit_dir).unwrap();
        let bc = fake_bin.join("busctl");
        std::fs::write(
            &bc,
            format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                   *\"DBus.Peer Ping\"*) exit 0 ;;\n\
                   *\"Manager UnitPath\"*)\n\
                     printf '{{\"type\":\"as\",\"data\":[\"%s\"]}}\\n' \"{}\"\n\
                     exit 0\n\
                     ;;\n\
                 esac\n\
                 exit 1\n",
                other_unit_dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_excl = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_excl.status.success(),
            "Round 50 P3-1: excluded UnitPath must fail service-mode cryohub start"
        );
        assert!(
            String::from_utf8_lossy(&out_excl.stderr).contains("UnitPath"),
            "Round 50 P3-1: expected UnitPath error"
        );
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), orig_toml);
        assert!(!tokens_path.exists());
        assert!(!chamber_root.exists());

        // 3b. Round 51 P3-2: `cryohub setup` snapshot preflight MUST ALSO
        //     reject excluded manager `UnitPath` BEFORE mutating cryohub.toml,
        //     creating chamber_root, or minting an owner token!
        let out_setup_excl = StdCommand::new(cryohub_bin)
            .args([
                "setup",
                "--yes",
                "--no-tailscale",
                "--default-agent",
                "/bin/sh",
                "--port",
                "9123",
            ])
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_setup_excl.status.success(),
            "Round 51 P3-2: excluded UnitPath must fail `cryohub setup` during snapshot preflight"
        );
        let stderr_setup_excl = String::from_utf8_lossy(&out_setup_excl.stderr);
        assert!(
            stderr_setup_excl.contains("UnitPath"),
            "Round 51 P3-2: expected UnitPath error from cryohub setup, got:\n{stderr_setup_excl}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            orig_toml,
            "Round 51 P3-2: rejected setup must preserve cryohub.toml"
        );
        assert!(
            !tokens_path.exists(),
            "Round 51 P3-2: rejected setup must not create cryohub-tokens.json"
        );
        assert!(
            !chamber_root.exists(),
            "Round 51 P3-2: rejected setup must not create chamber_root"
        );

        // 4. Round 50 P3-1: Linux `busctl` passes `Ping` during fresh preflight,
        //    then fails `Properties.GetAll` after `daemon-reload` (clean
        //    BeforeEnable rollback) -> `cryohub start --port 9123` MUST roll
        //    back `cryohub.toml`, remove newly created `cryohub-tokens.json`,
        //    remove newly created `chamber_root`, AND NOT print an owner token!
        let service_dir = cryochamber::hub::paths::hub_service_dir_for_state_home(&state_home);
        let label = cryochamber::service::service_label("hub", &service_dir);
        let unit_path = cfg_home
            .join("systemd/user")
            .join(format!("{label}.service"));
        std::fs::write(
            &sc,
            format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                   *\" show \"*)\n\
                     if [ -f \"{unit}\" ]; then\n\
                       echo \"LoadState=loaded\"\n\
                       echo \"ActiveState=inactive\"\n\
                       echo \"UnitFileState=disabled\"\n\
                       echo \"FragmentPath={unit}\"\n\
                     else\n\
                       echo \"LoadState=not-found\"\n\
                       echo \"ActiveState=inactive\"\n\
                       echo \"UnitFileState=\"\n\
                       echo \"FragmentPath=\"\n\
                     fi\n\
                     echo \"DropInPaths=\"\n\
                     echo \"MainPID=0\"\n\
                     echo \"ControlGroup=\"\n\
                     echo \"TasksCurrent=[not set]\"\n\
                     echo \"NeedDaemonReload=no\"\n\
                     exit 0\n\
                     ;;\n\
                   *\" daemon-reload\"*|*\" disable \"*)\n\
                     exit 0\n\
                     ;;\n\
                 esac\n\
                 exit 0\n",
                unit = unit_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bc_pf_log = tmp.path().join("ping-fail-bc.log");
        std::fs::write(&bc_pf_log, "").unwrap();
        std::fs::write(
            &bc,
            format!(
                r#"#!/bin/sh
echo "busctl $*" >> "{log}"
case "$*" in
  *"DBus.Peer Ping"*) exit 0 ;;
  *"Manager UnitPath"*) exit 1 ;;
  *"Properties GetAll"*)
    echo "incompatible busctl GetAll output" >&2
    exit 1
    ;;
esac
exit 1
"#,
                log = bc_pf_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bc, std::fs::Permissions::from_mode(0o755)).unwrap();

        let out_ping_fail = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_ping_fail.status.success(),
            "Round 50 P3-1: Ping-pass + GetAll-fail must fail cryohub start"
        );
        let bc_pf_calls = std::fs::read_to_string(&bc_pf_log).unwrap();
        assert!(
            bc_pf_calls.contains("Properties GetAll"),
            "Round 51 coverage: section 4 must prove Properties GetAll was actually reached:\n{bc_pf_calls}"
        );
        let stdout_pf = String::from_utf8_lossy(&out_ping_fail.stdout);
        assert!(
            !stdout_pf.contains("Owner token"),
            "Round 50 P3-1: rolled-back owner token must NOT be printed to stdout:\n{stdout_pf}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            orig_toml,
            "Round 50 P3-1: clean post-persistence install failure must restore cryohub.toml"
        );
        assert!(
            !tokens_path.exists(),
            "Round 50 P3-1: clean post-persistence install failure must remove newly created cryohub-tokens.json"
        );
        assert!(
            !chamber_root.exists(),
            "Round 50 P3-1: clean post-persistence install failure must remove newly created chamber_root"
        );
        assert!(
            !unit_path.exists(),
            "Round 50 P3-1: clean BeforeEnable rollback must remove newly created unit file"
        );

        // 4b. Round 51 P2-2: Interrupted token transaction leaves invite-only
        //     store in `.cryohub-tokens.json.cryo-tx/orig` with destination
        //     absent -> clean `cryohub start --port 9123` failure MUST recover
        //     and preserve the existing invite (NOT delete the token store!).
        let tx_dir = cfg_home.join("cryo/.cryohub-tokens.json.cryo-tx");
        std::fs::create_dir_all(&tx_dir).unwrap();
        let invite_only = r#"{"owner":null,"invites":[{"name":"alice","token":"inv-r51","chambers":["lab"],"access":"collaborator"}]}"#;
        std::fs::write(tx_dir.join("orig"), invite_only).unwrap();
        let out_tx_rec = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &fake_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(!out_tx_rec.status.success());
        assert!(
            tokens_path.exists(),
            "Round 51 P2-2: clean startup rollback MUST preserve recovered invite-only token store"
        );
        let rec_store = cryochamber::hub::tokens::load_tokens(&tokens_path).unwrap();
        assert!(rec_store.owner.is_none());
        assert_eq!(rec_store.invites.len(), 1);
        assert_eq!(rec_store.invites[0].name, "alice");
        let _ = std::fs::remove_file(&tokens_path);

        // 4c. Round 51 P2-1: Active hub on port 8765 -> `cryohub start --port 9123`
        //     where `systemctl enable` fails -> rollback MUST restore
        //     `cryohub.toml` back to port 8765 BEFORE `systemctl --user restart`
        //     runs so the restored hub NEVER boots with port 9123!
        let active_unit = format!(
            "[Unit]\nDescription=Hub\n[Service]\nExecStart={cryohub_bin} daemon --public\n\
             Environment=\"XDG_CONFIG_HOME={}\"\n\
             Environment=\"XDG_STATE_HOME={}\"\n\
             Environment=\"XDG_DATA_HOME=\"\n",
            cfg_home.display(),
            state_home.display()
        );
        std::fs::create_dir_all(unit_path.parent().unwrap()).unwrap();
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let cfg_seen_at_restart = tmp.path().join("cfg-at-restart.toml");
        let active_sc_log = tmp.path().join("active-hub-sc.log");
        let active_bc_log = tmp.path().join("active-hub-bc.log");
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(&active_bc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    echo "simulated enable failure on active hub" >&2
    exit 1
    ;;
  *" restart "*)
    cp "{cfg}" "{seen}"
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                cfg = cfg_path.display(),
                seen = cfg_seen_at_restart.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_mock_busctl_from_unit(&bc, &unit_path, &active_bc_log);
        let path_with_sys = format!("{}:/usr/bin:/bin", fake_bin.display());

        let out_active_rb = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_active_rb.status.success(),
            "Round 51 P2-1: failed enable on active hub must fail cryohub start"
        );
        let active_calls = std::fs::read_to_string(&active_sc_log).unwrap();
        assert!(
            active_calls.contains(" enable ") && active_calls.contains(" restart "),
            "Round 51 P2-1: active hub test must hit failed enable and then rollback restart:\n{active_calls}"
        );
        let cfg_during_restart = std::fs::read_to_string(&cfg_seen_at_restart)
            .expect("Round 51 P2-1: rollback must have restarted active hub");
        assert!(
            cfg_during_restart.contains("port = 8765") && !cfg_during_restart.contains("9123"),
            "Round 51 P2-1: cryohub.toml MUST already be restored to port 8765 BEFORE systemctl restart runs, saw:\n{cfg_during_restart}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            orig_toml,
            "Round 51 P2-1: final cryohub.toml must remain restored to orig_toml"
        );
        assert!(
            !tokens_path.exists(),
            "Round 51 P2-1: newly minted token must be rolled back before/after active hub restore"
        );

        // 4d. Round 52 P2-1 (config rollback failure): Replacing `cryohub.toml`
        //     with an identical-byte, different-inode copy of port 9123 during
        //     failed `systemctl enable` causes `rollback_config_only()` to
        //     fail closed -> rollback MUST refuse reactivation (ZERO
        //     `systemctl restart` calls!) and preserve the external copy.
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let _ = std::fs::remove_file(&cfg_seen_at_restart);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=active"
      echo "UnitFileState=enabled"
      echo "FragmentPath={unit}"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
    fi
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    cp "{cfg}" "{cfg}.newino"
    mv "{cfg}.newino" "{cfg}"
    echo "simulated enable failure after external config replacement" >&2
    exit 1
    ;;
  *" restart "*)
    cp "{cfg}" "{seen}"
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                cfg = cfg_path.display(),
                seen = cfg_seen_at_restart.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_cfg_rb_fail = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(!out_cfg_rb_fail.status.success());
        let calls_4d = std::fs::read_to_string(&active_sc_log).unwrap();
        assert!(
            !calls_4d.contains(" restart "),
            "Round 52 P2-1 (4d): failed cryohub.toml rollback MUST block systemctl restart:\n{calls_4d}"
        );
        assert!(
            std::fs::read_to_string(&cfg_path).unwrap().contains("9123"),
            "Round 52 P2-1 (4d): externally replaced cryohub.toml (new inode) must be preserved"
        );
        // Clean up any quarantine backup left by 4d before 4e.
        for entry in std::fs::read_dir(unit_path.parent().unwrap()).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".cryo-backup.")
            {
                let _ = std::fs::remove_file(p);
            }
        }

        // 4e. Round 52 P2-1 (subsequent config drift during service restoration):
        //     `rollback_config_only()` succeeds (restoring port 8765), then an
        //     external edit writes port 9123 during restoration `daemon-reload`
        //     -> `OpenRestoreConfigExpectation` MUST catch the drift and block
        //     reactivation (ZERO `systemctl restart` calls)!
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let drift_flag = tmp.path().join("drift-armed");
        let drift_injected = tmp.path().join("drift-injected");
        let _ = std::fs::remove_file(&drift_flag);
        let _ = std::fs::remove_file(&drift_injected);
        std::fs::write(&active_sc_log, "").unwrap();
        let drifted_toml = orig_toml.replace("8765", "9123");
        let drifted_file = tmp.path().join("drifted.toml");
        std::fs::write(&drifted_file, &drifted_toml).unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=active"
      echo "UnitFileState=enabled"
      echo "FragmentPath={unit}"
    else
      echo "LoadState=not-found"
      echo "ActiveState=inactive"
      echo "UnitFileState="
      echo "FragmentPath="
    fi
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*)
    if [ -f "{flag}" ]; then
      cp "{drifted}" "{cfg}"
      touch "{injected}"
    fi
    exit 0
    ;;
  *" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    if [ ! -f "{flag}" ]; then
      touch "{flag}"
      echo "simulated enable failure arming subsequent config drift" >&2
      exit 1
    fi
    exit 0
    ;;
  *" restart "*)
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                flag = drift_flag.display(),
                drifted = drifted_file.display(),
                cfg = cfg_path.display(),
                injected = drift_injected.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_cfg_drift = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(!out_cfg_drift.status.success());
        assert!(
            drift_injected.exists(),
            "Round 53 P3-3 (4e): restoration daemon-reload drift hook MUST have fired"
        );
        let calls_4e = std::fs::read_to_string(&active_sc_log).unwrap();
        assert!(
            !calls_4e.contains(" restart "),
            "Round 52 P2-1 (4e): cryohub.toml drift during restoration MUST block systemctl restart:\n{calls_4e}"
        );
        for entry in std::fs::read_dir(unit_path.parent().unwrap()).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".cryo-backup.")
            {
                let _ = std::fs::remove_file(p);
            }
        }

        // 4f. Round 52 P2-2: Active legacy `main`-format unit (declaring ONLY
        //     `Environment="PATH=..."` with NO `XDG_CONFIG_HOME`) -> failed
        //     `systemctl enable` during `cryohub start --port 9123` MUST
        //     restore & restart the legacy unit cleanly WITHOUT quarantining
        //     it, and with `cryohub.toml` already restored to port 8765!
        let legacy_main_unit = format!(
            "[Unit]\nDescription=Cryohub server\nAfter=network.target\n\n\
             [Service]\nType=simple\nWorkingDirectory={}\n\
             ExecStart={cryohub_bin} daemon --public\n\
             Environment=\"PATH=/usr/local/bin:/usr/bin:/bin\"\n\
             Restart=on-failure\nRestartSec=5\n\n\
             [Install]\nWantedBy=default.target\n",
            service_dir.display()
        );
        std::fs::write(&unit_path, &legacy_main_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let _ = std::fs::remove_file(&cfg_seen_at_restart);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    echo "simulated enable failure during legacy upgrade" >&2
    exit 1
    ;;
  *" restart "*)
    cp "{cfg}" "{seen}"
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                cfg = cfg_path.display(),
                seen = cfg_seen_at_restart.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_legacy_upgrade = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(!out_legacy_upgrade.status.success());
        let calls_4f = std::fs::read_to_string(&active_sc_log).unwrap();
        let stderr_4f = String::from_utf8_lossy(&out_legacy_upgrade.stderr);
        assert!(
            calls_4f.contains(" enable ") && calls_4f.contains(" restart "),
            "Round 52 P2-2 (4f): legacy main-format unit must be restored & restarted cleanly:\ncalls:\n{calls_4f}\nstderr:\n{stderr_4f}"
        );
        assert_eq!(
            std::fs::read_to_string(&unit_path).unwrap(),
            legacy_main_unit,
            "Round 52 P2-2 (4f): legacy unit file must remain intact on disk (NOT quarantined!)"
        );
        let backups_4f: Vec<_> = std::fs::read_dir(unit_path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".cryo-backup."))
            .collect();
        assert!(
            backups_4f.is_empty(),
            "Round 52 P2-2 (4f): legacy upgrade rollback must NOT quarantine the working service: {backups_4f:?}"
        );
        let cfg_4f_at_restart = std::fs::read_to_string(&cfg_seen_at_restart).unwrap();
        assert!(
            cfg_4f_at_restart.contains("port = 8765") && !cfg_4f_at_restart.contains("9123"),
            "Round 52 P2-2 (4f): cryohub.toml must be restored before legacy restart: {cfg_4f_at_restart}"
        );

        // 4f-mismatch. Round 53 P2-8: Same legacy `main`-format unit WITHOUT
        //              `XDG_CONFIG_HOME`, when systemd --user's authoritative
        //              `Manager.Environment` resolves to a DIFFERENT config
        //              directory than the CLI's `XDG_CONFIG_HOME` -> MUST
        //              refuse reactivation (ZERO `systemctl restart` calls)!
        let mismatched_mgr_xdg = tmp.path().join("other-systemd-mgr-xdg");
        std::fs::create_dir_all(&mismatched_mgr_xdg).unwrap();
        std::fs::write(&unit_path, &legacy_main_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let _ = std::fs::remove_file(&cfg_seen_at_restart);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(&active_bc_log, "").unwrap();
        let out_legacy_mismatch = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .env("MGR_ENV_XDG", &mismatched_mgr_xdg)
            .output()
            .unwrap();
        assert!(!out_legacy_mismatch.status.success());
        let bc_calls_4f_mm = std::fs::read_to_string(&active_bc_log).unwrap();
        assert!(
            bc_calls_4f_mm.contains("Manager Environment"),
            "Round 54 P3-2 (4f-mismatch): must have queried systemd Manager.Environment:\n{bc_calls_4f_mm}"
        );
        let stderr_4f_mm = String::from_utf8_lossy(&out_legacy_mismatch.stderr);
        assert!(
            stderr_4f_mm.contains("inherits config root"),
            "Round 54 P3-2 (4f-mismatch): expected inherited configuration root mismatch error, got:\n{stderr_4f_mm}"
        );
        let calls_4f_mm = std::fs::read_to_string(&active_sc_log).unwrap();
        assert!(
            !calls_4f_mm.contains(" restart "),
            "Round 53 P2-8 (4f-mismatch): mismatched systemd Manager.Environment MUST block legacy reactivation:\n{calls_4f_mm}"
        );
        for entry in std::fs::read_dir(unit_path.parent().unwrap()).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".cryo-backup.")
            {
                let _ = std::fs::remove_file(p);
            }
        }

        // 4g. Round 52 P2-3: Active public hub with an invite-only token store
        //     (`owner: null, invites: [alice]`): `cryohub start --port 9123`
        //     mints an owner token, then `systemctl enable` fails. During
        //     rollback, token restoration runs BEFORE `systemctl restart`, so
        //     when the restored public daemon initializes auth (simulated via
        //     `cryohub token owner` inside `systemctl restart`) it retains a
        //     usable live owner AND existing invite `alice` after `cryohub
        //     start` returns!
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        std::fs::write(&tokens_path, invite_only).unwrap();
        let restart_minted_owner = tmp.path().join("restart-owner.txt");
        let tokens_before_restart = tmp.path().join("tokens-before-restart.json");
        let _ = std::fs::remove_file(&restart_minted_owner);
        let _ = std::fs::remove_file(&tokens_before_restart);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    echo "simulated enable failure on active public hub with invites" >&2
    exit 1
    ;;
  *" restart "*)
    cp "{tok}" "{tok_before}"
    "{hub_bin}" token owner > "{owner_out}"
    exit $?
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                tok = tokens_path.display(),
                tok_before = tokens_before_restart.display(),
                hub_bin = cryohub_bin,
                owner_out = restart_minted_owner.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_pub_tok = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(!out_pub_tok.status.success());
        assert!(
            !String::from_utf8_lossy(&out_pub_tok.stdout).contains("Owner token"),
            "Round 52 P2-3 (4g): rolled-back startup owner token must not be printed"
        );
        let pre_restart_store =
            cryochamber::hub::tokens::load_tokens(&tokens_before_restart).unwrap();
        assert!(
            pre_restart_store.owner.is_none(),
            "Round 53 P3-3 (4g): startup owner token MUST already be rolled back BEFORE systemctl restart runs!"
        );
        let live_owner = std::fs::read_to_string(&restart_minted_owner)
            .expect("Round 52 P2-3 (4g): restarted daemon must have initialized owner token")
            .trim()
            .to_string();
        assert!(!live_owner.is_empty());
        let final_store = cryochamber::hub::tokens::load_tokens(&tokens_path).unwrap();
        assert_eq!(
            final_store.owner.as_deref(),
            Some(live_owner.as_str()),
            "Round 52 P2-3 (4g): restored public hub's initialized owner MUST NOT be wiped after restart!"
        );
        assert!(
            final_store.invites.iter().any(|i| i.name == "alice"),
            "Round 52 P2-3 (4g): existing invite 'alice' must be preserved"
        );

        // 4h. Round 52 P2-6: Interrupting standalone `cryohub start --port 9123`
        //     with `SIGINT` while `systemctl enable` is blocked MUST terminate
        //     the isolated helper process group AND run explicit bounded
        //     rollback (restoring `cryohub.toml` back to port 8765)!
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let block_ready = tmp.path().join("enable-blocked-ready");
        let block_pid_file = tmp.path().join("enable-blocked-pid");
        let _ = std::fs::remove_file(&block_ready);
        let _ = std::fs::remove_file(&block_pid_file);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*|*" restart "*)
    exit 0
    ;;
  *" enable "*)
    printf '%s\n' "$$" > "{pidf}"
    touch "{ready}"
    exec sleep 30
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                pidf = block_pid_file.display(),
                ready = block_ready.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();

        use std::os::unix::process::CommandExt;
        let mut child_cmd = StdCommand::new(cryohub_bin);
        child_cmd
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // Ensure SIGINT starts as SIG_DFL inside the child even when tests run
        // under a non-interactive background shell that sets SIGINT to SIG_IGN.
        unsafe {
            child_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut child = child_cmd.spawn().unwrap();
        let wait_ready = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !block_ready.exists() && std::time::Instant::now() < wait_ready {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            block_ready.exists(),
            "Round 52 P2-6 (4h): cryohub start did not reach blocked systemctl enable in time"
        );
        let helper_pid: u32 = std::fs::read_to_string(&block_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Send SIGINT to `cryohub start` while `systemctl enable` is blocked!
        assert!(cryochamber::process::send_signal(child.id(), libc::SIGINT));
        let wait_exit = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let exit_status = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() >= wait_exit {
                let _ = child.kill();
                panic!("Round 52 P2-6 (4h): interrupted cryohub start hung instead of cancelling and rolling back");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(
            !exit_status.success(),
            "Round 52 P2-6 (4h): interrupted cryohub start must exit non-zero"
        );
        // Helper process group must have been killed (not left running `sleep 30`)!
        let reap_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while unsafe { libc::kill(helper_pid as i32, 0) } == 0
            && std::time::Instant::now() < reap_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_ne!(
            unsafe { libc::kill(helper_pid as i32, 0) },
            0,
            "Round 52 P2-6 (4h): blocked systemctl enable helper (pid {helper_pid}) must be terminated on SIGINT"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            orig_toml,
            "Round 52 P2-6 (4h): interrupted cryohub start MUST run explicit rollback restoring cryohub.toml to port 8765"
        );
        assert!(
            !tokens_path.exists(),
            "Round 52 P2-6 (4h): interrupted cryohub start MUST roll back newly minted token store"
        );

        // 4i. Round 53 P2-5: Originally `enabled-runtime` unit enters
        //     `deactivating` after persistent `systemctl enable`, while
        //     `cryohub.toml` is externally replaced (new inode with port 9123)
        //     so config rollback fails -> transactional rollback MUST defer
        //     `enable --runtime` to the config-aware outer rollback, resulting
        //     in ZERO subsequent `enable` (including `enable --runtime`) and
        //     ZERO `restart` calls!
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let rt_after_enable = tmp.path().join("rt-after-enable");
        let _ = std::fs::remove_file(&rt_after_enable);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    if [ -f "{after}" ]; then
      echo "ActiveState=deactivating"
      echo "UnitFileState=enabled"
    else
      echo "ActiveState=active"
      echo "UnitFileState=enabled-runtime"
    fi
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    if [ ! -f "{after}" ]; then
      touch "{after}"
      cp "{cfg}" "{cfg}.newino"
      mv "{cfg}.newino" "{cfg}"
    fi
    exit 0
    ;;
  *" restart "*)
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                after = rt_after_enable.display(),
                unit = unit_path.display(),
                cfg = cfg_path.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out_rt_deact = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(!out_rt_deact.status.success());
        assert!(
            rt_after_enable.exists(),
            "Round 53 P2-5 (4i): test must have reached persistent systemctl enable"
        );
        let calls_4i = std::fs::read_to_string(&active_sc_log).unwrap();
        let enable_lines: Vec<_> = calls_4i
            .lines()
            .filter(|l| l.contains(" enable "))
            .collect();
        assert_eq!(
            enable_lines.len(),
            1,
            "Round 53 P2-5 (4i): failed config rollback MUST prevent any subsequent enable/--runtime call:\n{calls_4i}"
        );
        assert!(
            !calls_4i.contains("enable --runtime") && !calls_4i.contains(" restart "),
            "Round 53 P2-5 (4i): must run ZERO `enable --runtime` and ZERO `restart` calls:\n{calls_4i}"
        );
        for entry in std::fs::read_dir(unit_path.parent().unwrap()).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".cryo-backup.")
            {
                let _ = std::fs::remove_file(p);
            }
        }

        // 4j. Round 53 P2-2: Contended `.cryohub-tokens.json.lock` MUST be
        //     cancellation-aware during forward startup AND independently
        //     bounded during rollback!
        let tok_lock_path = cryochamber::hub::tokens::tokens_lock_path(&tokens_path);
        let tok_lock_py = tmp.path().join("hold_tok_lock.py");
        std::fs::write(
            &tok_lock_py,
            r#"import fcntl, os, sys, time
lock_p, ready_p, stop_p = sys.argv[1], sys.argv[2], sys.argv[3]
os.makedirs(os.path.dirname(lock_p), exist_ok=True)
f = open(lock_p, "a+")
fcntl.flock(f.fileno(), fcntl.LOCK_EX)
open(ready_p, "w").write("locked")
deadline = time.time() + 20.0
while not os.path.exists(stop_p) and time.time() < deadline:
    time.sleep(0.02)
"#,
        )
        .unwrap();

        // (4j-1) Hold token lock during forward `cryohub start --port 9123` ->
        //        once `cryohub.toml` is staged to 9123, send `SIGINT` -> MUST
        //        abort promptly and restore `cryohub.toml` back to port 8765!
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let lk_ready_1 = tmp.path().join("tok-lk-ready-1");
        let lk_stop_1 = tmp.path().join("tok-lk-stop-1");
        let _ = std::fs::remove_file(&lk_ready_1);
        let _ = std::fs::remove_file(&lk_stop_1);
        let mut lk_holder_1 = StdCommand::new("python3")
            .arg(&tok_lock_py)
            .arg(&tok_lock_path)
            .arg(&lk_ready_1)
            .arg(&lk_stop_1)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let lk1_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !lk_ready_1.exists() && std::time::Instant::now() < lk1_wait {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(lk_ready_1.exists());
        let mut fwd_cmd = StdCommand::new(cryohub_bin);
        fwd_cmd
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        unsafe {
            fwd_cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut fwd_child = fwd_cmd.spawn().unwrap();
        let staged_wait = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < staged_wait {
            if std::fs::read_to_string(&cfg_path)
                .map(|c| c.contains("9123"))
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !std::fs::read_to_string(&cfg_path).unwrap().contains("9123") {
            let _ = fwd_child.kill();
            let _ = std::fs::write(&lk_stop_1, "stop");
            let _ = lk_holder_1.wait();
            let out = fwd_child.wait_with_output().unwrap();
            panic!(
                "Round 53 P2-2 (4j-1): cryohub start did not stage port 9123 before token lock wait\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        // Brief pause so `cryohub start` enters `ensure_owner_token_with_receipt_cancellable`.
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(cryochamber::process::send_signal(
            fwd_child.id(),
            libc::SIGINT
        ));
        let fwd_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let fwd_status = loop {
            if let Some(st) = fwd_child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() >= fwd_deadline {
                let _ = fwd_child.kill();
                let _ = std::fs::write(&lk_stop_1, "stop");
                let _ = lk_holder_1.wait();
                panic!("Round 53 P2-2 (4j-1): forward token lock wait ignored SIGINT");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = std::fs::write(&lk_stop_1, "stop");
        let _ = lk_holder_1.wait();
        assert!(!fwd_status.success());
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            orig_toml,
            "Round 53 P2-2 (4j-1): cancelled forward token lock wait must restore cryohub.toml to port 8765"
        );

        // (4j-2) Hold token lock ONLY during rollback (spawned inside failing
        //        `systemctl enable`) -> rollback token lock MUST time out
        //        bounded (~5s) AND still restore & restart the prior active
        //        service with `cryohub.toml` back at port 8765!
        std::fs::write(&unit_path, &active_unit).unwrap();
        std::fs::write(&cfg_path, &orig_toml).unwrap();
        let _ = std::fs::remove_file(&tokens_path);
        let _ = std::fs::remove_file(&cfg_seen_at_restart);
        let lk_ready_2 = tmp.path().join("tok-lk-ready-2");
        let lk_stop_2 = tmp.path().join("tok-lk-stop-2");
        let _ = std::fs::remove_file(&lk_ready_2);
        let _ = std::fs::remove_file(&lk_stop_2);
        std::fs::write(&active_sc_log, "").unwrap();
        std::fs::write(
            &sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" show "*)
    echo "LoadState=loaded"
    echo "ActiveState=active"
    echo "UnitFileState=enabled"
    echo "FragmentPath={unit}"
    echo "DropInPaths="
    echo "MainPID=4242"
    echo "ControlGroup=/user.slice/hub"
    echo "TasksCurrent=1"
    echo "NeedDaemonReload=no"
    exit 0
    ;;
  *" daemon-reload"*|*" stop "*|*" disable "*)
    exit 0
    ;;
  *" enable "*)
    python3 "{py}" "{lock}" "{ready}" "{stop}" </dev/null >/dev/null 2>&1 &
    i=0
    while [ ! -f "{ready}" ] && [ "$i" -lt 100 ]; do
      sleep 0.02
      i=$((i + 1))
    done
    echo "simulated enable failure while rollback token lock is held" >&2
    exit 1
    ;;
  *" restart "*)
    cp "{cfg}" "{seen}"
    exit 0
    ;;
esac
exit 0
"#,
                log = active_sc_log.display(),
                unit = unit_path.display(),
                py = tok_lock_py.display(),
                lock = tok_lock_path.display(),
                ready = lk_ready_2.display(),
                stop = lk_stop_2.display(),
                cfg = cfg_path.display(),
                seen = cfg_seen_at_restart.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started_4j2 = std::time::Instant::now();
        let out_rb_lk = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &path_with_sys)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        let elapsed_4j2 = started_4j2.elapsed();
        let _ = std::fs::write(&lk_stop_2, "stop");
        assert!(!out_rb_lk.status.success());
        assert!(
            lk_ready_2.exists(),
            "Round 53 P2-2 (4j-2): rollback token lock holder must have acquired lock"
        );
        assert!(
            elapsed_4j2 < std::time::Duration::from_secs(12),
            "Round 53 P2-2 (4j-2): rollback token lock must be bounded (took {elapsed_4j2:?})"
        );
        let stderr_4j2 = String::from_utf8_lossy(&out_rb_lk.stderr);
        assert!(
            stderr_4j2.contains("lock token store for rollback")
                && stderr_4j2.contains("timed out"),
            "Round 54 P3-2 (4j-2): must positively report bounded rollback-lock timeout diagnostic, got:\n{stderr_4j2}"
        );
        let calls_4j2 = std::fs::read_to_string(&active_sc_log).unwrap();
        assert!(
            calls_4j2.contains(" restart "),
            "Round 53 P2-2 (4j-2): bounded token rollback failure MUST still restore & restart prior active service:\n{calls_4j2}"
        );
        let cfg_4j2_at_restart = std::fs::read_to_string(&cfg_seen_at_restart).unwrap();
        assert!(
            cfg_4j2_at_restart.contains("port = 8765") && !cfg_4j2_at_restart.contains("9123"),
            "Round 53 P2-2 (4j-2): cryohub.toml must be restored to 8765 before restart: {cfg_4j2_at_restart}"
        );

        // 4k. Round 59 P2-4: Retargeting `$XDG_CONFIG_HOME/cryo` symlink from
        //     `dir_a` -> `dir_b` DURING `systemctl enable --now` in service-mode
        //     `cryohub start` MUST be caught AFTER `install_transactional`
        //     returns `Ok(receipt)`, rolling back the newly installed service,
        //     `dir_a/cryohub.toml`, and `dir_a/cryohub-tokens.json`, and NEVER
        //     printing the rolled-back owner token!
        let r59_cfg_home = tmp.path().join("r59-p2-4-cfg-home");
        let r59_state_home = tmp.path().join("r59-p2-4-state-home");
        let r59_dir_a = tmp.path().join("r59-p2-4-dir-a");
        let r59_dir_b = tmp.path().join("r59-p2-4-dir-b");
        std::fs::create_dir_all(r59_cfg_home.join("systemd/user")).unwrap();
        std::fs::create_dir_all(&r59_state_home).unwrap();
        std::fs::create_dir_all(&r59_dir_a).unwrap();
        std::fs::create_dir_all(&r59_dir_b).unwrap();
        let r59_link = r59_cfg_home.join("cryo");
        std::os::unix::fs::symlink(&r59_dir_a, &r59_link).unwrap();
        let r59_svc_dir = r59_state_home.join("cryo/hub");
        let r59_unit_label = cryochamber::service::service_label("hub", &r59_svc_dir);
        let r59_unit_path = r59_cfg_home
            .join("systemd/user")
            .join(format!("{r59_unit_label}.service"));
        let r59_bin = tmp.path().join("r59-p2-4-bin");
        std::fs::create_dir_all(&r59_bin).unwrap();
        let r59_sc_log = tmp.path().join("r59-p2-4-sc.log");
        let r59_enabled_flag = tmp.path().join("r59-p2-4-enabled");
        let r59_sc = r59_bin.join("systemctl");
        std::fs::write(
            &r59_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" enable "*)
    touch "{eflag}"
    ln -s "{dir_b}" "{tmp_lnk}"
    python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "{tmp_lnk}" "{lnk}"
    exit 0
    ;;
  *" disable "*)
    rm -f "{eflag}"
    exit 0
    ;;
  *" show "*)
    if [ -f "{eflag}" ] && [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=active"
      echo "UnitFileState=enabled"
      echo "FragmentPath={unit}"
      echo "DropInPaths="
      echo "MainPID=4242"
      echo "ControlGroup=/user.slice/hub"
      echo "TasksCurrent=1"
      echo "NeedDaemonReload=no"
    elif [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      echo "ActiveState=inactive"
      echo "UnitFileState=disabled"
      echo "FragmentPath={unit}"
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
                log = r59_sc_log.display(),
                eflag = r59_enabled_flag.display(),
                dir_b = r59_dir_b.display(),
                tmp_lnk = r59_cfg_home.join(".cryo-next").display(),
                lnk = r59_link.display(),
                unit = r59_unit_path.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&r59_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_mock_busctl_from_unit(&r59_bin.join("busctl"), &r59_unit_path, &r59_sc_log);
        let r59_path = format!(
            "{}:{}",
            r59_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out_r59_p24 = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9124", "--default-agent", "/bin/sh"])
            .env("PATH", &r59_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &r59_cfg_home)
            .env("XDG_STATE_HOME", &r59_state_home)
            .output()
            .unwrap();
        assert!(
            !out_r59_p24.status.success(),
            "Round 59 P2-4 (4k): retargeting XDG_CONFIG_HOME/cryo during service install must fail cryohub start"
        );
        let stdout_r59 = String::from_utf8_lossy(&out_r59_p24.stdout);
        let stderr_r59 = String::from_utf8_lossy(&out_r59_p24.stderr);
        assert!(
            stderr_r59.contains("changed identity"),
            "Round 59 P2-4 (4k): expected changed-identity error, got:\n{stderr_r59}"
        );
        assert!(
            stdout_r59.trim().is_empty() && !stdout_r59.contains("Owner token"),
            "Round 59 P2-4 / R60-P3-7 (4k): rolled-back startup MUST produce empty stdout with no owner token:\n{stdout_r59}"
        );
        assert!(
            !r59_unit_path.exists(),
            "Round 59 P2-4 (4k): newly installed service unit must be rolled back on post-install retarget"
        );
        assert!(
            !r59_dir_a.join("cryohub.toml").exists()
                && !r59_dir_a.join("cryohub-tokens.json").exists()
                && !r59_dir_b.join("cryohub.toml").exists(),
            "Round 59 P2-4 (4k): newly persisted config and owner token must be rolled back cleanly"
        );

        // 4k-b. Round 60 P2-2: Retargeting `$XDG_CONFIG_HOME/cryo` from `dir_a`
        //       to `dir_b` during `install_transactional` when an EXISTING ACTIVE
        //       service was already running MUST NOT reactivate that previous
        //       service against `dir_b` during rollback!
        let r60_cfg_home = tmp.path().join("r60-p2-2-cfg-home");
        let r60_state_home = tmp.path().join("r60-p2-2-state-home");
        let r60_dir_a = tmp.path().join("r60-p2-2-dir-a");
        let r60_dir_b = tmp.path().join("r60-p2-2-dir-b");
        std::fs::create_dir_all(&r60_cfg_home).unwrap();
        std::fs::create_dir_all(&r60_state_home).unwrap();
        std::fs::create_dir_all(&r60_dir_a).unwrap();
        std::fs::create_dir_all(&r60_dir_b).unwrap();
        let r60_link = r60_cfg_home.join("cryo");
        std::os::unix::fs::symlink(&r60_dir_a, &r60_link).unwrap();
        let prior_cfg =
            "host = \"127.0.0.1\"\nport = 8765\npublic = false\ndefault_agent = \"/bin/sh\"\n";
        std::fs::write(r60_dir_a.join("cryohub.toml"), prior_cfg).unwrap();

        let r60_svc_dir = r60_state_home.join("cryo/hub");
        std::fs::create_dir_all(&r60_svc_dir).unwrap();
        let r60_unit_label = cryochamber::service::service_label("hub", &r60_svc_dir);
        let r60_unit_dir = r60_cfg_home.join("systemd/user");
        std::fs::create_dir_all(&r60_unit_dir).unwrap();
        let r60_unit_path = r60_unit_dir.join(format!("{r60_unit_label}.service"));
        let prior_unit = format!(
            "[Unit]\nDescription=Cryohub\n\n[Service]\nType=simple\nWorkingDirectory={}\nExecStart={} daemon\nEnvironment=\"XDG_CONFIG_HOME={}\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
            r60_svc_dir.display(),
            cryohub_bin,
            r60_cfg_home.display(),
        );
        std::fs::write(&r60_unit_path, &prior_unit).unwrap();

        let r60_bin = tmp.path().join("r60-p2-2-bin");
        std::fs::create_dir_all(&r60_bin).unwrap();
        let r60_sc_log = tmp.path().join("r60-p2-2-sc.log");
        let r60_active_flag = tmp.path().join("r60-p2-2-active");
        let r60_enabled_flag = tmp.path().join("r60-p2-2-enabled");
        let r60_retargeted_flag = tmp.path().join("r60-p2-2-retargeted");
        std::fs::write(&r60_active_flag, "1").unwrap();
        std::fs::write(&r60_enabled_flag, "1").unwrap();
        let r60_sc = r60_bin.join("systemctl");
        std::fs::write(
            &r60_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" enable "*)
    touch "{eflag}"
    if [ ! -f "{rflag}" ]; then
      touch "{rflag}"
      ln -s "{dir_b}" "{tmp_lnk}"
      python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "{tmp_lnk}" "{lnk}"
    fi
    exit 0
    ;;
  *" disable --now "*)
    rm -f "{eflag}" "{aflag}"
    exit 0
    ;;
  *" disable "*)
    rm -f "{eflag}"
    exit 0
    ;;
  *" stop "*)
    rm -f "{aflag}"
    exit 0
    ;;
  *" try-restart "*|*" restart "*|*" start "*)
    touch "{aflag}"
    exit 0
    ;;
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      if [ -f "{aflag}" ]; then
        echo "ActiveState=active"
        echo "MainPID=4243"
        echo "ControlGroup=/user.slice/hub"
        echo "TasksCurrent=1"
      else
        echo "ActiveState=inactive"
        echo "MainPID=0"
        echo "ControlGroup="
        echo "TasksCurrent=[not set]"
      fi
      if [ -f "{eflag}" ]; then
        echo "UnitFileState=enabled"
      else
        echo "UnitFileState=disabled"
      fi
      echo "FragmentPath={unit}"
      echo "DropInPaths="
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
                log = r60_sc_log.display(),
                aflag = r60_active_flag.display(),
                eflag = r60_enabled_flag.display(),
                rflag = r60_retargeted_flag.display(),
                dir_b = r60_dir_b.display(),
                tmp_lnk = r60_cfg_home.join(".cryo-next").display(),
                lnk = r60_link.display(),
                unit = r60_unit_path.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&r60_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_mock_busctl_from_unit(&r60_bin.join("busctl"), &r60_unit_path, &r60_sc_log);
        let r60_path = format!(
            "{}:{}",
            r60_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out_r60_p22 = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9125", "--default-agent", "/bin/sh"])
            .env("PATH", &r60_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &r60_cfg_home)
            .env("XDG_STATE_HOME", &r60_state_home)
            .output()
            .unwrap();
        assert!(
            !out_r60_p22.status.success(),
            "Round 60 P2-2 (4k-b): retarget during service install over active service must fail cryohub start"
        );
        let stdout_r60 = String::from_utf8_lossy(&out_r60_p22.stdout);
        let stderr_r60 = String::from_utf8_lossy(&out_r60_p22.stderr);
        assert!(
            stdout_r60.trim().is_empty(),
            "Round 60 P2-2 (4k-b): failed startup must not print startup banner/tokens on stdout:\n{stdout_r60}"
        );
        assert!(
            !r60_active_flag.exists() && !r60_enabled_flag.exists(),
            "Round 60 P2-2 (4k-b): rollback MUST NOT reactivate or leave enabled the previous service against retargeted dir B!\nstderr:\n{stderr_r60}\nlog:\n{}",
            std::fs::read_to_string(&r60_sc_log).unwrap_or_default()
        );
        assert_eq!(
            std::fs::read_to_string(r60_dir_a.join("cryohub.toml")).unwrap(),
            prior_cfg,
            "Round 60 P2-2 (4k-b): prior config in dir A must be restored cleanly"
        );
        assert!(
            !r60_dir_b.join("cryohub.toml").exists(),
            "Round 60 P2-2 (4k-b): retargeted dir B must remain untouched"
        );

        // 4k-c. Round 61 P2-9: External edit to `cryohub.toml` arriving during
        //       standalone `cryohub start` service installation MUST abort
        //       without printing stale settings on stdout, roll back the newly
        //       created service, AND preserve the concurrent external edit!
        let r61_cfg_home = tmp.path().join("r61-p2-9-cfg-home");
        let r61_state_home = tmp.path().join("r61-p2-9-state-home");
        let r61_cfg_dir = r61_cfg_home.join("cryo");
        std::fs::create_dir_all(&r61_cfg_dir).unwrap();
        std::fs::create_dir_all(&r61_state_home).unwrap();
        let r61_svc_dir = r61_state_home.join("cryo/hub");
        let r61_unit_label = cryochamber::service::service_label("hub", &r61_svc_dir);
        let r61_unit_path = r61_cfg_home
            .join("systemd/user")
            .join(format!("{r61_unit_label}.service"));
        let r61_bin = tmp.path().join("r61-p2-9-bin");
        std::fs::create_dir_all(&r61_bin).unwrap();
        let r61_sc_log = tmp.path().join("r61-p2-9-sc.log");
        let r61_en_flag = tmp.path().join("r61-p2-9-en");
        let r61_act_flag = tmp.path().join("r61-p2-9-act");
        let external_cfg_body =
            "host = \"127.0.0.1\"\nport = 9999\npublic = false\ndefault_agent = \"/bin/sh\"\n";
        let external_cfg_src = tmp.path().join("r61-p2-9-ext.toml");
        std::fs::write(&external_cfg_src, external_cfg_body).unwrap();
        let r61_sc = r61_bin.join("systemctl");
        std::fs::write(
            &r61_sc,
            format!(
                r#"#!/bin/sh
echo "systemctl $*" >> "{log}"
case "$*" in
  *" enable "*)
    touch "{eflag}"
    cp "{ext_src}" "{cfg_file}"
    exit 0
    ;;
  *" disable --now "*)
    rm -f "{eflag}" "{aflag}"
    exit 0
    ;;
  *" disable "*)
    rm -f "{eflag}"
    exit 0
    ;;
  *" stop "*)
    rm -f "{aflag}"
    exit 0
    ;;
  *" start "*|*" restart "*|*" try-restart "*)
    touch "{aflag}"
    exit 0
    ;;
  *" show "*)
    if [ -f "{unit}" ]; then
      echo "LoadState=loaded"
      if [ -f "{aflag}" ]; then
        echo "ActiveState=active"
        echo "MainPID=4244"
        echo "ControlGroup=/user.slice/hub"
        echo "TasksCurrent=1"
      else
        echo "ActiveState=inactive"
        echo "MainPID=0"
        echo "ControlGroup="
        echo "TasksCurrent=[not set]"
      fi
      if [ -f "{eflag}" ]; then
        echo "UnitFileState=enabled"
      else
        echo "UnitFileState=disabled"
      fi
      echo "FragmentPath={unit}"
      echo "DropInPaths="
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
                log = r61_sc_log.display(),
                eflag = r61_en_flag.display(),
                aflag = r61_act_flag.display(),
                ext_src = external_cfg_src.display(),
                cfg_file = r61_cfg_dir.join("cryohub.toml").display(),
                unit = r61_unit_path.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&r61_sc, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_mock_busctl_from_unit(&r61_bin.join("busctl"), &r61_unit_path, &r61_sc_log);
        let r61_path = format!(
            "{}:{}",
            r61_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out_r61_p29 = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9126", "--default-agent", "/bin/sh"])
            .env("PATH", &r61_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &r61_cfg_home)
            .env("XDG_STATE_HOME", &r61_state_home)
            .output()
            .unwrap();
        assert!(
            !out_r61_p29.status.success(),
            "Round 61 P2-9 (4k-c): external config edit during standalone cryohub start must abort"
        );
        let stdout_r61 = String::from_utf8_lossy(&out_r61_p29.stdout);
        let stderr_r61 = String::from_utf8_lossy(&out_r61_p29.stderr);
        assert!(
            stdout_r61.trim().is_empty(),
            "Round 61 P2-9 (4k-c): failed standalone start must not print stale URL/port on stdout:\n{stdout_r61}"
        );
        assert!(
            stderr_r61.contains("changed externally"),
            "Round 61 P2-9 (4k-c): expected external-change diagnostic, got:\n{stderr_r61}"
        );
        assert!(
            !r61_unit_path.exists() && !r61_act_flag.exists() && !r61_en_flag.exists(),
            "Round 61 P2-9 (4k-c): newly installed service must be rolled back cleanly"
        );
        assert_eq!(
            std::fs::read_to_string(r61_cfg_dir.join("cryohub.toml")).unwrap(),
            external_cfg_body,
            "Round 61 P2-9 (4k-c): concurrent external edit in cryohub.toml MUST be preserved untouched!"
        );
        // Round 62 P2-3: Pre-activation preflight MUST catch configuration drift
        // before running ANY forward `start`, `restart`, or `try-restart` command!
        let r62_sc_log_text = std::fs::read_to_string(&r61_sc_log).unwrap_or_default();
        assert!(
            !r62_sc_log_text.lines().any(|line| {
                line.contains(" start ")
                    || line.contains(" restart ")
                    || line.contains(" try-restart ")
            }),
            "Round 62 P2-3 (4k-c): configuration drift during `systemctl enable` MUST abort \
             BEFORE invoking any forward start/restart/try-restart command! Got systemctl log:\n{r62_sc_log_text}"
        );

        // Round 62 P3-4: Persistent `cryohub start --port 0` MUST be rejected before
        // touching config or OS services.
        let r62_p0_cfg_home = tmp.path().join("r62-p3-4-cfg");
        let r62_p0_state_home = tmp.path().join("r62-p3-4-state");
        std::fs::create_dir_all(&r62_p0_cfg_home).unwrap();
        std::fs::create_dir_all(&r62_p0_state_home).unwrap();
        let out_port0 = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "0"])
            .env("PATH", &r61_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &r62_p0_cfg_home)
            .env("XDG_STATE_HOME", &r62_p0_state_home)
            .output()
            .unwrap();
        assert!(
            !out_port0.status.success(),
            "Round 62 P3-4: persistent `cryohub start --port 0` must fail"
        );
        assert!(
            String::from_utf8_lossy(&out_port0.stderr).contains("port 0"),
            "Round 62 P3-4: expected port-0 diagnostic, got:\n{}",
            String::from_utf8_lossy(&out_port0.stderr)
        );
        assert!(
            !r62_p0_cfg_home.join("cryo/cryohub.toml").exists(),
            "Round 62 P3-4: rejected `cryohub start --port 0` must not persist config"
        );
    }

    // 5. Round 50 P3-1: On macOS, missing `launchctl` on PATH must fail
    //    service-mode `cryohub start --port 9123` in preflight WITHOUT
    //    persisting port 9123, creating chamber_root, or minting tokens!
    #[cfg(target_os = "macos")]
    {
        let empty_bin = tmp.path().join("empty-bin");
        std::fs::create_dir_all(&empty_bin).unwrap();
        let out_no_launchctl = StdCommand::new(cryohub_bin)
            .args(["start", "--port", "9123"])
            .env("PATH", &empty_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            !out_no_launchctl.status.success(),
            "Round 50 P3-1 (macOS): missing launchctl must fail service-mode cryohub start"
        );
        let stderr_nl = String::from_utf8_lossy(&out_no_launchctl.stderr);
        assert!(
            stderr_nl.contains("launchctl"),
            "Round 50 P3-1 (macOS): expected missing launchctl error, got:\n{stderr_nl}"
        );
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), orig_toml);
        assert!(!tokens_path.exists());
        assert!(!chamber_root.exists());
    }
}

/// Round 67 P2-13: Public `cryohub restart` validates the effective token store
/// BEFORE restarting the service so an invalid owner token or corrupt token
/// store fails cleanly without bouncing a healthy daemon.
#[cfg(target_os = "linux")]
#[test]
fn round67_p2_13_public_cryohub_restart_validates_token_store_before_restart() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let stub_bin = tmp.path().join("stub-bin");
    let unit_dir = cfg_home.join("systemd/user");
    let hub_cfg_dir = cfg_home.join("cryo");
    let hub_state_dir = state_home.join("cryo/hub");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&unit_dir).unwrap();
    std::fs::create_dir_all(&hub_cfg_dir).unwrap();
    std::fs::create_dir_all(&hub_state_dir).unwrap();
    std::fs::create_dir_all(&stub_bin).unwrap();

    let cryohub_bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_cryohub"));
    let label = cryochamber::service::service_label("hub", &hub_state_dir);
    let unit_path = unit_dir.join(format!("{label}.service"));
    std::fs::write(
        hub_cfg_dir.join("cryohub.toml"),
        "host = \"127.0.0.1\"\nport = 8765\npublic = true\n",
    )
    .unwrap();
    // Invalid (whitespace-only) owner token in cryohub-tokens.json!
    std::fs::write(
        hub_cfg_dir.join("cryohub-tokens.json"),
        "{\"owner\":\"   \",\"guests\":[]}\n",
    )
    .unwrap();
    std::fs::write(
        &unit_path,
        format!(
            "[Unit]\nDescription=Cryohub\n\n[Service]\nExecStart=\"{exe}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={cfg}\"\nEnvironment=\"XDG_STATE_HOME={state}\"\nEnvironment=\"XDG_DATA_HOME=\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
            exe = cryohub_bin.display(),
            cfg = cfg_home.display(),
            state = state_home.display(),
        ),
    )
    .unwrap();

    let sc_log = tmp.path().join("sc.log");
    let mock_sc = stub_bin.join("systemctl");
    std::fs::write(
        &mock_sc,
        format!(
            "#!/bin/sh\necho \"systemctl $*\" >> \"{log}\"\ncase \"$*\" in\n  *\" show \"*)\n    echo \"LoadState=not-found\"\n    echo \"ActiveState=inactive\"\n    echo \"UnitFileState=enabled\"\n    echo \"FragmentPath=\"\n    echo \"DropInPaths=\"\n    echo \"MainPID=0\"\n    echo \"ControlGroup=\"\n    echo \"TasksCurrent=[not set]\"\n    echo \"NeedDaemonReload=no\"\n    exit 0\n    ;;\n  *\" restart \"*)\n    echo \"UNEXPECTED RESTART\" >&2\n    exit 9\n    ;;\nesac\nexit 0\n",
            log = sc_log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_sc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mock_busctl = stub_bin.join("busctl");
    std::fs::write(
        &mock_busctl,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *\"DBus.Peer Ping\"*) exit 0 ;;\n  *\"Manager UnitPath\"*) printf '{{\"type\":\"as\",\"data\":[\"%s\"]}}\\n' \"{udir}\"; exit 0 ;;\n  *\"Manager Environment\"*) printf '{{\"type\":\"as\",\"data\":[]}}\\n'; exit 0 ;;\nesac\nexit 1\n",
            udir = unit_dir.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_busctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out = std::process::Command::new(&cryohub_bin)
        .arg("restart")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .env("PATH", format!("{}:/bin:/usr/bin", stub_bin.display()))
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "R67-P2-13: public cryohub restart must fail on invalid owner token"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("owner token") && stderr.contains("invalid"),
        "R67-P2-13: expected invalid owner token error, got:\n{stderr}"
    );
    assert!(
        !std::fs::read_to_string(&sc_log)
            .unwrap_or_default()
            .contains(" restart "),
        "R67-P2-13: invalid token store must abort BEFORE invoking systemctl restart"
    );

    // R68-P2-19: Ownerless invite-only token store near `MAX_CONFIG_FILE_BYTES`
    // where auto-provisioning an owner token on startup would overflow capacity
    // MUST be rejected BEFORE `systemctl restart` without mutating the store!
    {
        // Build an ownerless invite-only token store just below
        // `MAX_CONFIG_FILE_BYTES` (1 MiB) so loading succeeds, while adding an
        // owner token + worst-case revocation headroom overflows the 1 MiB
        // safety limit (use non-default `visitor` access so compact minimal
        // serialization cannot drop the `access` key).
        let pad = "a".repeat(700);
        let invites: Vec<serde_json::Value> = (0..1145usize)
            .map(|idx| {
                serde_json::json!({
                    "name": format!("guest-{idx:04}-{pad}"),
                    "token": format!("{:064x}", idx + 1),
                    "chambers": ["chamber-alpha", "chamber-beta"],
                    "access": "visitor",
                    "created_at": "2026-01-01T00:00:00"
                })
            })
            .collect();
        let near_limit_json = serde_json::to_string(&serde_json::json!({
            "owner": null,
            "invites": invites
        }))
        .unwrap();
        assert!(
            near_limit_json.len() > 1_000_000 && near_limit_json.len() < 1024 * 1024,
            "unexpected near_limit_json size: {}",
            near_limit_json.len()
        );
        let tok_file = hub_cfg_dir.join("cryohub-tokens.json");
        std::fs::write(&tok_file, &near_limit_json).unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let out_cap = std::process::Command::new(&cryohub_bin)
            .arg("restart")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .env("PATH", format!("{}:/bin:/usr/bin", stub_bin.display()))
            .output()
            .unwrap();
        assert!(
            !out_cap.status.success(),
            "R68-P2-19: near-limit ownerless token store must fail restart preflight"
        );
        let stderr_cap = String::from_utf8_lossy(&out_cap.stderr);
        assert!(
            stderr_cap.contains("safety limit"),
            "R68-P2-19: expected capacity limit error, got:\n{stderr_cap}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R68-P2-19: capacity-overflow token store must abort BEFORE systemctl restart"
        );
        assert_eq!(
            std::fs::read_to_string(&tok_file).unwrap(),
            near_limit_json,
            "R68-P2-19: restart preflight MUST NOT mutate cryohub-tokens.json"
        );
    }

    // R68-P2-21: Installed service pointing at `other_cfg` while caller runs
    // with `XDG_CONFIG_HOME=cfg_home` MUST reject the directory mismatch
    // BEFORE invoking `validate` (so an interrupted `.cryo-tx` marker in
    // `other_cfg/cryo/` is NEVER recovered or deleted!).
    {
        let other_cfg = tmp.path().join("r68-other-cfg");
        let other_hub_dir = other_cfg.join("cryo");
        std::fs::create_dir_all(&other_hub_dir).unwrap();
        std::fs::write(
            other_hub_dir.join("cryohub.toml"),
            "host = \"127.0.0.1\"\nport = 8765\npublic = true\n",
        )
        .unwrap();
        let tx_marker_dir = other_hub_dir.join("cryohub-tokens.json.cryo-tx");
        std::fs::create_dir_all(&tx_marker_dir).unwrap();
        std::fs::write(
            tx_marker_dir.join("orig"),
            "{\"owner\":\"orig-owner-sentinel\",\"invites\":[]}\n",
        )
        .unwrap();
        std::fs::write(
            &unit_path,
            format!(
                "[Unit]\nDescription=Cryohub\n\n[Service]\nExecStart=\"{exe}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={other}\"\nEnvironment=\"XDG_STATE_HOME={state}\"\nEnvironment=\"XDG_DATA_HOME=\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
                exe = cryohub_bin.display(),
                other = other_cfg.display(),
                state = state_home.display(),
            ),
        )
        .unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let out_mis = std::process::Command::new(&cryohub_bin)
            .arg("restart")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .env("PATH", format!("{}:/bin:/usr/bin", stub_bin.display()))
            .output()
            .unwrap();
        assert!(
            !out_mis.status.success(),
            "R68-P2-21: mismatched XDG_CONFIG_HOME must fail restart (stdout: {}, stderr: {})",
            String::from_utf8_lossy(&out_mis.stdout),
            String::from_utf8_lossy(&out_mis.stderr),
        );
        let mis_stderr = String::from_utf8_lossy(&out_mis.stderr);
        assert!(
            mis_stderr.contains("config directory") || mis_stderr.contains("cryohub start"),
            "R68-P2-21: expected config-directory mismatch error, got:\n{mis_stderr}"
        );
        assert!(
            tx_marker_dir.is_dir(),
            "R68-P2-21: mismatched restart MUST NOT recover or delete .cryo-tx in unrelated config root!"
        );
        assert!(
            !other_hub_dir.join("cryohub-tokens.json").exists(),
            "R68-P2-21: mismatched restart MUST NOT restore tokens in unrelated config root!"
        );
    }

    // R69-P2-15: Ownerless valid token store with pre-existing writable lock
    // files inside a read-only (`0555`) config directory MUST fail restart
    // preflight BEFORE `systemctl restart` (non-root)!
    if unsafe { libc::geteuid() } != 0 {
        std::fs::write(
            &unit_path,
            format!(
                "[Unit]\nDescription=Cryohub\n\n[Service]\nExecStart=\"{exe}\" \"daemon\" \"--public\"\nEnvironment=\"XDG_CONFIG_HOME={cfg}\"\nEnvironment=\"XDG_STATE_HOME={state}\"\nEnvironment=\"XDG_DATA_HOME=\"\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
                exe = cryohub_bin.display(),
                cfg = cfg_home.display(),
                state = state_home.display(),
            ),
        )
        .unwrap();
        let tok_file = hub_cfg_dir.join("cryohub-tokens.json");
        std::fs::write(&tok_file, "{\"owner\":null,\"invites\":[]}\n").unwrap();
        // Pre-create writable lock files so locking succeeds even on a 0555 dir.
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(hub_cfg_dir.join(".cryohub.lock"));
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(hub_cfg_dir.join(".cryohub-tokens.lock"));
        std::fs::set_permissions(&hub_cfg_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let _ = std::fs::remove_file(&sc_log);
        let out_ro = std::process::Command::new(&cryohub_bin)
            .arg("restart")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .env("PATH", format!("{}:/bin:/usr/bin", stub_bin.display()))
            .output()
            .unwrap();
        std::fs::set_permissions(&hub_cfg_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            !out_ro.status.success(),
            "R69-P2-15: read-only config dir with ownerless token store must fail restart preflight"
        );
        let ro_stderr = String::from_utf8_lossy(&out_ro.stderr);
        assert!(
            ro_stderr.contains("not writable"),
            "R69-P2-15: expected unwritable token store directory error, got:\n{ro_stderr}"
        );
        assert!(
            !std::fs::read_to_string(&sc_log)
                .unwrap_or_default()
                .contains(" restart "),
            "R69-P2-15: unwritable token store directory must abort BEFORE systemctl restart"
        );
    }

    // R69-P2-11: Invoking `cryo daemon` with `CRYO_CHAMBER_DIR` pointing at a
    // nonexistent chamber directory MUST fail without creating the directory
    // or `.cryo/.daemon.lock`!
    {
        let cryo_bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_cryo"));
        let missing_dir = tmp.path().join("r69-p2-11-deleted-chamber");
        assert!(!missing_dir.exists());
        let out_d = std::process::Command::new(&cryo_bin)
            .arg("daemon")
            .env("CRYO_CHAMBER_DIR", &missing_dir)
            .output()
            .unwrap();
        assert!(
            !out_d.status.success(),
            "R69-P2-11: cryo daemon on deleted chamber dir must fail"
        );
        assert!(
            !missing_dir.exists(),
            "R69-P2-11: cryo daemon MUST NOT recreate a deleted chamber directory!"
        );
    }
}

/// Round 68 installer regressions:
/// - R68-P3-1: Truncated stream ending at ANY byte of `{ main "$@"; }` (even
///   right after `{ main` with `--help` and `HOME` unset) fails shell parsing
///   without executing `main`.
/// - R68-P3-2: Abandoned `.cryochamber-install.lock` left after SIGKILL (dead
///   PID + released kernel flock) or stranded empty dir (> 2s old) is safely
///   reclaimed without a 30s stall, while an actively flock-held lock is NOT.
/// - R68-P2-25: Concurrent `cryo-agent` invocations running continuously DURING
///   an in-place `install.sh` upgrade NEVER see `ENOENT` or fall through to a
///   decoy binary on PATH!
#[cfg(unix)]
#[test]
fn install_round68_truncation_stale_lock_and_live_upgrade_command_availability() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script_path = repo_root.join("docs/public/install.sh");
    let script_bytes = std::fs::read(&script_path).unwrap();

    // 1. R68-P3-1: Truncate at EVERY byte across the final 32 bytes (including
    //    inside `main()` and at every byte inside `{ main "$@"; }`, such as
    //    ending right after `{ main` with `--help` and `HOME` unset).
    let tail_marker = b"{ main \"$@\"; }";
    let tail_start = script_bytes
        .windows(tail_marker.len())
        .rposition(|w| w == tail_marker)
        .expect("install.sh must end with `{ main \"$@\"; }`");
    let tail_end_brace = tail_start + tail_marker.len() - 1;
    let start_trunc = script_bytes.len().saturating_sub(32);
    for cut in start_trunc..=tail_end_brace {
        let slice = &script_bytes[..cut];
        let mut child = std::process::Command::new("sh")
            .args(["-s", "--", "--help"])
            .env_remove("HOME")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(slice).unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("Cryochamber installer"),
            "R68-P3-1: truncated install.sh (len={cut}) MUST NOT execute main/usage; stdout:\n{stdout}"
        );
        // Any cut strictly inside `{ main "$@"; }` (from after `{` up to before `}`)
        // MUST fail shell parsing with a non-zero exit code!
        if cut > tail_start && cut <= tail_end_brace {
            assert!(
                !out.status.success(),
                "R68-P3-1: truncated install.sh inside `{{ main \"$@\"; }}` (len={cut}) must fail parsing!"
            );
        }
    }

    // Build minimal local release server with v9.9.9 and v9.9.8 tarballs.
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        _ => return,
    };
    let make_tarball = |tag: &str, ver: &str| -> (String, Vec<u8>, Vec<u8>) {
        let td = tempfile::tempdir().unwrap();
        let pkg = format!("cryochamber-{tag}-{target}");
        let pkg_dir = td.path().join(&pkg);
        std::fs::create_dir_all(&pkg_dir).unwrap();
        for bin in ["cryo", "cryohub", "cryo-agent"] {
            let p = pkg_dir.join(bin);
            std::fs::write(&p, format!("#!/bin/sh\necho \"{bin} {ver}\"\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let archive_name = format!("{pkg}.tar.gz");
        let tgz = td.path().join(&archive_name);
        let st = std::process::Command::new("tar")
            .args([
                "-C",
                td.path().to_str().unwrap(),
                "-czf",
                tgz.to_str().unwrap(),
                &pkg,
            ])
            .status()
            .unwrap();
        assert!(st.success());
        let bytes = std::fs::read(&tgz).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
        let sha: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let sha_bytes = format!("{sha}  {archive_name}\n").into_bytes();
        (archive_name, bytes, sha_bytes)
    };
    let (arch_999, tgz_999, sha_999) = make_tarball("v9.9.9", "9.9.9");
    let (arch_998, tgz_998, sha_998) = make_tarball("v9.9.8", "9.9.8");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_srv_bg = Arc::clone(&stop_srv);
    listener.set_nonblocking(true).unwrap();
    let srv_thread = std::thread::spawn(move || {
        use std::io::Read;
        let files = [
            (format!("/{arch_999}"), tgz_999),
            (format!("/{arch_999}.sha256"), sha_999),
            (format!("/{arch_998}"), tgz_998),
            (format!("/{arch_998}.sha256"), sha_998),
        ];
        while !stop_srv_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut req = [0u8; 4096];
                    let n = s.read(&mut req).unwrap_or(0);
                    let req_line = String::from_utf8_lossy(&req[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let path = req_line.split_whitespace().nth(1).unwrap_or("");
                    if let Some((_, b)) = files.iter().find(|(p, _)| p == path) {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            b.len()
                        );
                        let _ = s.write_all(hdr.as_bytes());
                        let _ = s.write_all(b);
                    } else {
                        let _ = s.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    let base_url = format!("http://{addr}");

    // 2. R68-P3-2: Abandoned lock after SIGKILL (dead PID + released flock)
    //    is reclaimed cleanly and quickly without waiting 30 seconds!
    {
        let lock_dir_test = tempfile::tempdir().unwrap();
        let stale_lock = lock_dir_test.path().join(".cryochamber-install.lock");
        std::fs::create_dir_all(&stale_lock).unwrap();
        // Spawn a short-lived child, let it exit so we have a guaranteed dead PID.
        let dead_pid = {
            let mut c = std::process::Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .spawn()
                .unwrap();
            let pid = c.id();
            let _ = c.wait();
            pid
        };
        std::fs::write(stale_lock.join("owner"), format!("{dead_pid}\n")).unwrap();
        // Measure lock waiting directly. Downloading and verifying all three
        // binaries can take longer than the lock budget on a loaded host.
        let shims = tempfile::tempdir().unwrap();
        let sleep_shim = shims.path().join("sleep");
        let sleep_log = shims.path().join("sleep.log");
        std::fs::write(
            &sleep_shim,
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$CRYO_TEST_LOCK_SLEEP_LOG\"\nexec /bin/sleep \"$@\"\n",
        ).unwrap();
        std::fs::set_permissions(&sleep_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths(std::iter::once(shims.path().to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .unwrap();
        let out = std::process::Command::new("sh")
            .arg(&script_path)
            .args(["--version", "v9.9.9", "--dir"])
            .arg(lock_dir_test.path())
            .env("PATH", path)
            .env("CRYO_TEST_LOCK_SLEEP_LOG", &sleep_log)
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "R68-P3-2: abandoned dead-PID lock must be safely reclaimed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let wait_ticks = std::fs::read_to_string(sleep_log).unwrap_or_default();
        assert!(
            wait_ticks.lines().count() <= 2,
            "R68-P3-2: dead owner should be reclaimed within two lock waits: {wait_ticks:?}"
        );
        assert!(!stale_lock.exists());
    }

    // 3. R68-P2-25: Concurrent `cryo-agent` calls running continuously DURING
    //    in-place `install.sh` upgrade (with a decoy `cryo-agent` later on
    //    PATH) NEVER fail with ENOENT and NEVER fall through to the decoy!
    {
        let live_dir = tempfile::tempdir().unwrap();
        let decoy_dir = tempfile::tempdir().unwrap();
        let decoy_agent = decoy_dir.path().join("cryo-agent");
        std::fs::write(&decoy_agent, "#!/bin/sh\necho DECOY-FALLTHROUGH\n").unwrap();
        std::fs::set_permissions(&decoy_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

        let init_out = std::process::Command::new("sh")
            .arg(&script_path)
            .args(["--version", "v9.9.9", "--dir"])
            .arg(live_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .output()
            .unwrap();
        assert!(init_out.status.success());

        let keep_polling = Arc::new(AtomicBool::new(true));
        let keep_polling_bg = Arc::clone(&keep_polling);
        let calls_count = Arc::new(AtomicUsize::new(0));
        let calls_count_bg = Arc::clone(&calls_count);
        let bad_failure = Arc::new(std::sync::Mutex::new(None::<String>));
        let bad_failure_bg = Arc::clone(&bad_failure);
        let live_path = format!(
            "{}:{}:/bin:/usr/bin",
            live_dir.path().display(),
            decoy_dir.path().display()
        );
        let poller = std::thread::spawn(move || {
            while keep_polling_bg.load(Ordering::Relaxed) {
                match std::process::Command::new("cryo-agent")
                    .env("PATH", &live_path)
                    .output()
                {
                    Ok(o) if o.status.success() => {
                        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        if s != "cryo-agent 9.9.9" && s != "cryo-agent 9.9.8" {
                            *bad_failure_bg.lock().unwrap() =
                                Some(format!("unexpected cryo-agent output during upgrade: {s}"));
                            break;
                        }
                        calls_count_bg.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(o) => {
                        *bad_failure_bg.lock().unwrap() = Some(format!(
                            "cryo-agent exited {:?} during upgrade: {}",
                            o.status.code(),
                            String::from_utf8_lossy(&o.stderr)
                        ));
                        break;
                    }
                    Err(e) => {
                        *bad_failure_bg.lock().unwrap() =
                            Some(format!("cryo-agent spawn failed during upgrade: {e}"));
                        break;
                    }
                }
            }
        });

        // Give poller a moment to run, then perform 2 back-to-back in-place
        // upgrades (`9.9.9 -> 9.9.8 -> 9.9.9`) while `cryo-agent` executes
        // continuously!
        std::thread::sleep(std::time::Duration::from_millis(50));
        for target_ver in ["v9.9.8", "v9.9.9"] {
            let up = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", target_ver, "--dir"])
                .arg(live_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(
                up.status.success(),
                "R68-P2-25: upgrade to {target_ver} failed:\n{}",
                String::from_utf8_lossy(&up.stderr)
            );
        }
        keep_polling.store(false, Ordering::Relaxed);
        poller.join().unwrap();

        assert!(
            bad_failure.lock().unwrap().is_none(),
            "R68-P2-25: live cryo-agent command failed or fell through to decoy during upgrade: {:?}",
            bad_failure.lock().unwrap()
        );
        assert!(
            calls_count.load(Ordering::Relaxed) >= 5,
            "R68-P2-25: expected concurrent cryo-agent invocations during upgrade"
        );
    }

    // 4. R69-P2-7 / R70-P2-4 / R70-P2-5 / R70-P3-2:
    //    (a) Restricted PATH without python3 or perl: fresh install into an
    //        empty dir succeeds AND reclaims an abandoned dead-PID lock cleanly
    //        (R70-P3-2); in-place upgrade cleanly fails closed BEFORE touching
    //        any live command (R70-P2-4)!
    //    (b) With perl ONLY (no python3) AND slow `sha256sum` on BOTH `pre/cryohub`
    //        and `iso/cryohub`, `cryohub` stays continuously executable
    //        throughout BOTH upgrade AND failed-upgrade rollback (R70-P2-5)!
    {
        let probe_ln = tempfile::tempdir().unwrap();
        let has_ln_t = std::process::Command::new("ln")
            .args([
                "-T",
                "-s",
                "--",
                "t",
                &probe_ln.path().join("s").display().to_string(),
            ])
            .status()
            .is_ok_and(|s| s.success());
        if has_ln_t {
            let r69_bin = tempfile::tempdir().unwrap();
            let path_env = std::env::var("PATH").unwrap_or_default();
            for tool in [
                "sh", "uname", "mkdir", "rm", "rmdir", "mv", "ln", "ls", "cp", "chmod", "cat",
                "awk", "tr", "mktemp", "readlink", "stat", "curl", "shasum", "openssl", "tar",
                "gzip", "dirname", "basename", "sleep", "kill", "sed", "grep", "printf", "env",
                "pwd", "date", "ps",
            ] {
                if let Some(real_p) = path_env
                    .split(':')
                    .map(|d| PathBuf::from(d).join(tool))
                    .find(|p| p.is_file())
                {
                    let _ = std::os::unix::fs::symlink(&real_p, r69_bin.path().join(tool));
                }
            }
            if let Some(real_sha) = path_env
                .split(':')
                .map(|d| PathBuf::from(d).join("sha256sum"))
                .find(|p| p.is_file())
            {
                let slow_sha = r69_bin.path().join("sha256sum");
                std::fs::write(
                    &slow_sha,
                    format!(
                        "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in */pre/cryohub|*/iso/cryohub) sleep 0.2 ;; esac\ndone\nexec '{}' \"$@\"\n",
                        real_sha.display()
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&slow_sha, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            // (a) Restricted PATH without python3 or perl: fresh install into an
            //     empty dir succeeds cleanly; an in-place upgrade cleanly fails
            //     closed BEFORE touching any live command (R70-P2-4). Stale
            //     lock-owner reclamation without python3/perl safely declines
            //     instead of running a blocking shell `exec 8<` (R75-P3-2).
            let live_dir = tempfile::tempdir().unwrap();
            let init_o = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(live_dir.path())
                .env("PATH", r69_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(
                init_o.status.success(),
                "R70-P2-4: minimal PATH fresh install into clean dir must succeed:\n{}",
                String::from_utf8_lossy(&init_o.stderr)
            );
            // In-place upgrade WITHOUT python3/perl MUST fail closed without touching v9.9.9!
            let refused_up = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.8", "--dir"])
                .arg(live_dir.path())
                .env("PATH", r69_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(
                !refused_up.status.success(),
                "R70-P2-4: in-place upgrade without python3/perl must refuse cleanly"
            );
            assert!(
                String::from_utf8_lossy(&refused_up.stderr).contains("atomic exchange"),
                "R70-P2-4: expected atomic-exchange refusal, got:\n{}",
                String::from_utf8_lossy(&refused_up.stderr)
            );
            let still_v999 = std::process::Command::new(live_dir.path().join("cryohub"))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&still_v999.stdout).trim(),
                "cryohub 9.9.9"
            );

            // (b) Broken `python3` + working `perl`: abandoned lock reclamation falls
            //     through to `perl` (R70-P3-2). On Linux (where Perl supports
            //     `renameat2(RENAME_EXCHANGE)`), slow upgrade + slow rollback keep
            //     `cryohub` continuously executable with ZERO ENOENT gap (R70-P2-5);
            //     on non-Linux, Perl-only in-place upgrade cleanly refuses (R71-P3-2)!
            if let Some(real_perl) = path_env
                .split(':')
                .map(|d| PathBuf::from(d).join("perl"))
                .find(|p| p.is_file())
            {
                let broken_py = r69_bin.path().join("python3");
                std::fs::write(&broken_py, "#!/bin/sh\nexit 127\n").unwrap();
                std::fs::set_permissions(&broken_py, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
                let _ = std::os::unix::fs::symlink(&real_perl, r69_bin.path().join("perl"));

                // Reclaim dead lock via perl fallback despite broken python3!
                let stale_lock = live_dir.path().join(".cryochamber-install.lock");
                std::fs::create_dir_all(&stale_lock).unwrap();
                std::fs::write(
                    stale_lock.join("owner"),
                    "999999\n999999:dead-py-fallback\n",
                )
                .unwrap();

                if cfg!(target_os = "linux") {
                    let keep = Arc::new(AtomicBool::new(true));
                    let keep_bg = Arc::clone(&keep);
                    let err_slot = Arc::new(std::sync::Mutex::new(None::<String>));
                    let err_bg = Arc::clone(&err_slot);
                    let hits = Arc::new(AtomicUsize::new(0));
                    let hits_bg = Arc::clone(&hits);
                    let live_hub_path = format!("{}:/bin:/usr/bin", live_dir.path().display());
                    let poller = std::thread::spawn(move || {
                        while keep_bg.load(Ordering::Relaxed) {
                            match std::process::Command::new("cryohub")
                                .env("PATH", &live_hub_path)
                                .output()
                            {
                                Ok(o) if o.status.success() => {
                                    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                                    if s != "cryohub 9.9.9" && s != "cryohub 9.9.8" {
                                        *err_bg.lock().unwrap() = Some(format!("bad output: {s}"));
                                        break;
                                    }
                                    hits_bg.fetch_add(1, Ordering::Relaxed);
                                }
                                other => {
                                    *err_bg.lock().unwrap() = Some(format!("failed: {other:?}"));
                                    break;
                                }
                            }
                        }
                    });
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    let up = std::process::Command::new("sh")
                        .arg(&script_path)
                        .args(["--version", "v9.9.8", "--dir"])
                        .arg(live_dir.path())
                        .env("PATH", r69_bin.path())
                        .env("CRYO_RELEASE_BASE_URL", &base_url)
                        .output()
                        .unwrap();
                    assert!(
                        up.status.success(),
                        "R70-P3-2 / R69-P2-7 perl upgrade with broken python3 failed:\n{}",
                        String::from_utf8_lossy(&up.stderr)
                    );

                    // Now fail `cryo-agent` publication during upgrade back to v9.9.9
                    // so `cryohub` rolls back through slow `iso/cryohub` hashing:
                    // live `cryohub` MUST stay continuously available with ZERO ENOENT!
                    let live_canon = std::fs::canonicalize(live_dir.path()).unwrap();
                    let agent_dst = live_canon.join("cryo-agent").display().to_string();
                    let rb_bin = tempfile::tempdir().unwrap();
                    for entry in std::fs::read_dir(r69_bin.path()).unwrap() {
                        let entry = entry.unwrap();
                        if entry.file_name() == "perl" {
                            continue;
                        }
                        let _ = std::os::unix::fs::symlink(
                            entry.path(),
                            rb_bin.path().join(entry.file_name()),
                        );
                    }
                    let perl_fail = rb_bin.path().join("perl");
                    std::fs::write(
                        &perl_fail,
                        format!(
                            "#!/bin/sh\nhas_src=0; has_dst=0\nfor a in \"$@\"; do\n  case \"$a\" in\n    */new/cryo-agent) has_src=1 ;;\n    '{agent_dst}') has_dst=1 ;;\n  esac\ndone\nif [ \"$has_src\" -eq 1 ] && [ \"$has_dst\" -eq 1 ]; then\n  exit 1\nfi\nexec '{}' \"$@\"\n",
                            real_perl.display()
                        ),
                    )
                    .unwrap();
                    std::fs::set_permissions(&perl_fail, std::fs::Permissions::from_mode(0o755))
                        .unwrap();
                    let rb = std::process::Command::new("sh")
                        .arg(&script_path)
                        .args(["--version", "v9.9.9", "--dir"])
                        .arg(live_dir.path())
                        .env("PATH", rb_bin.path())
                        .env("CRYO_RELEASE_BASE_URL", &base_url)
                        .output()
                        .unwrap();
                    keep.store(false, Ordering::Relaxed);
                    poller.join().unwrap();
                    assert!(!rb.status.success());
                    let rb_stderr = String::from_utf8_lossy(&rb.stderr);
                    assert!(
                        rb_stderr.contains("rolled back partial installation")
                            && !rb_stderr.contains("was incomplete"),
                        "R70-P2-5: expected clean zero-gap rollback, got:\n{rb_stderr}"
                    );
                    assert!(
                        err_slot.lock().unwrap().is_none(),
                        "R70-P2-5: cryohub MUST stay continuously available throughout BOTH upgrade and rollback: {:?}",
                        err_slot.lock().unwrap()
                    );
                    assert!(hits.load(Ordering::Relaxed) >= 5);
                } else {
                    let up_darwin = std::process::Command::new("sh")
                        .arg(&script_path)
                        .args(["--version", "v9.9.8", "--dir"])
                        .arg(live_dir.path())
                        .env("PATH", r69_bin.path())
                        .env("CRYO_RELEASE_BASE_URL", &base_url)
                        .output()
                        .unwrap();
                    assert!(
                        !up_darwin.status.success()
                            && String::from_utf8_lossy(&up_darwin.stderr)
                                .contains("atomic exchange"),
                        "R71-P3-2: Perl-only upgrade without python3 must cleanly refuse on non-Linux:\n{}",
                        String::from_utf8_lossy(&up_darwin.stderr)
                    );
                }
            }
        }
    }

    // 4b. R70-P2-3: Concurrent empty-lock reclamation MUST NOT allow a paused
    //     installer calling `attach_lock_owner` to truncate the winning
    //     installer's `owner` file or enter the transaction simultaneously!
    {
        let race_dir = tempfile::tempdir().unwrap();
        let lock_dir = race_dir.path().join(".cryochamber-install.lock");
        std::fs::create_dir_all(&lock_dir).unwrap();
        let owner_path = lock_dir.join("owner");
        let winner_contents = format!("{}\nwinner-unique-token\n", std::process::id());
        std::fs::write(&owner_path, &winner_contents).unwrap();
        // Extract `flock_fd9_nb`, `verify_lock_ownership`, and `attach_lock_owner`
        // directly from `install.sh` and invoke `attach_lock_owner` on the
        // already-owned lock directory: it MUST fail non-zero and leave
        // `owner_path` byte-for-byte intact!
        let script_src = std::fs::read_to_string(&script_path).unwrap();
        let fn_start = script_src
            .find("flock_fd9_nb() {")
            .expect("flock_fd9_nb definition");
        let fn_end = script_src[fn_start..]
            .find("release_reclaim_guard() {")
            .map(|o| fn_start + o)
            .expect("end of attach_lock_owner");
        let harness = format!(
            "#!/bin/sh\nset -eu\nLOCK_FD_OPEN=0\nLOCK_OWNER_TOKEN=''\nLOCK_FLOCK_HELD=0\nlock_tries=0\n{}\nif attach_lock_owner '{}'; then\n  exit 99\nfi\nexit 0\n",
            &script_src[fn_start..fn_end],
            lock_dir.display()
        );
        let harness_path = race_dir.path().join("test-attach-owner.sh");
        std::fs::write(&harness_path, harness).unwrap();
        let out = std::process::Command::new("sh")
            .arg(&harness_path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "R70-P2-3: attach_lock_owner MUST refuse an existing owner file (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&owner_path).unwrap(),
            winner_contents,
            "R70-P2-3: attach_lock_owner MUST NEVER truncate or modify an existing owner file"
        );
    }

    // 5. R69-P2-10: Live PID recorded in `LOCK_DIR/owner` (even unlocked and
    //    > 2s old, e.g. after a broken `flock` binary) MUST NOT be reclaimed!
    {
        let live_lock_dir = tempfile::tempdir().unwrap();
        let lock_path = live_lock_dir.path().join(".cryochamber-install.lock");
        std::fs::create_dir_all(&lock_path).unwrap();
        let owner_file = lock_path.join("owner");
        // Write our own live test PID (not holding flock!) and backdate mtime by 10s.
        std::fs::write(
            &owner_file,
            format!("{}\nfake-token\nflock=0\n", std::process::id()),
        )
        .unwrap();
        let _ = std::process::Command::new("touch")
            .args(["-d", "10 seconds ago"])
            .arg(&owner_file)
            .status();
        // Run `try_reclaim_abandoned_lock` indirectly by invoking installer with
        // a short timeout or directly spawning & killing after 3s — if it
        // improperly reclaimed our live PID lock, it would succeed within 3s!
        let mut child = std::process::Command::new("sh")
            .arg(&script_path)
            .args(["--version", "v9.9.9", "--dir"])
            .arg(live_lock_dir.path())
            .env("CRYO_RELEASE_BASE_URL", &base_url)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let exited_early = child.try_wait().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            exited_early.is_none(),
            "R69-P2-10: installer MUST NOT reclaim a lock owned by a live PID even if unlocked and >2s old (exited: {exited_early:?})"
        );
        assert!(
            owner_file.exists(),
            "R69-P2-10: live PID owner file must remain untouched"
        );
    }

    // 6. R71-P2-1, R71-P2-2, R71-P2-3 installer hardening regressions:
    //    (a) R71-P2-1: Interrupted atomic exchange leaving a displaced
    //        concurrent edit in `new/cryo` (after swap succeeded and before
    //        moving to `pre/cryo`) MUST preserve `new/cryo` untouched, NOT
    //        substitute `backup/cryo`, and report incomplete rollback!
    //    (b) R71-P2-2: Corrupted/altered `backup/cryo` when `pre/cryo` exchange
    //        fails during rollback MUST NOT be exchanged into live `cryo`,
    //        must keep live `cryo` intact, preserve `pre/cryo`, and report
    //        incomplete rollback!
    //    (c) R71-P2-3: Active `<lock>.reclaim` guard held by a live PID MUST
    //        block a second installer from reclaiming the stale lock!
    {
        let host_path = std::env::var("PATH").unwrap_or_default();
        let find_tool = |name: &str| -> Option<PathBuf> {
            host_path
                .split(':')
                .map(|d| PathBuf::from(d).join(name))
                .find(|p| p.is_file())
        };

        // (a) R71-P2-1: Modify `cryo` in place after backup, let exchange
        //     succeed, then fail `os.replace(a, pre)` so the concurrent edit
        //     remains at `new/cryo`!
        if let Some(real_py) = find_tool("python3") {
            let p21_dir = tempfile::tempdir().unwrap();
            let init = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p21_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(init.status.success());
            let p21_canon = std::fs::canonicalize(p21_dir.path()).unwrap();
            let cryo_dst = p21_canon.join("cryo").display().to_string();
            let shim_dir = tempfile::tempdir().unwrap();
            let py_shim = shim_dir.path().join("python3");
            std::fs::write(
                &py_shim,
                format!(
                    r#"#!/bin/sh
# Detect atomic_exchange call on new/cryo -> dst/cryo -> pre/cryo:
has_new_cryo=0; has_dst=0; has_pre=0
for a in "$@"; do
  case "$a" in
    */new/cryo) has_new_cryo=1 ;;
    '{cryo_dst}') has_dst=1 ;;
    */pre/cryo) has_pre=1 ;;
  esac
done
if [ "$has_new_cryo" -eq 1 ] && [ "$has_dst" -eq 1 ] && [ "$has_pre" -eq 1 ]; then
  # Modify live cryo in place (preserving inode!) and strip `os.replace(a, pre)`
  # to simulate failure right after the exchange syscall!
  printf '\n# r71-p2-1-concurrent-edit\n' >> '{cryo_dst}'
  # Invoke python3 with the 2-arg exchange (leaving displaced edit in new/cryo) then exit 1!
  set -- "$1" "$2" "$3" "$4"
  '{real_py}' "$@" || true
  exit 1
fi
exec '{real_py}' "$@"
"#,
                    real_py = real_py.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&py_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            let res = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.8", "--dir"])
                .arg(p21_dir.path())
                .env("PATH", format!("{}:{host_path}", shim_dir.path().display()))
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(!res.status.success());
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert!(
                stderr.contains("interrupted exchange left displaced concurrent object")
                    && stderr.contains("was incomplete"),
                "R71-P2-1: interrupted exchange must preserve displaced concurrent edit in new/cryo:\n{stderr}"
            );
            // Live `cryo` stays 9.9.8 (NOT older backup 9.9.9!), and `STAGE_DIR/new/cryo` preserves the edit!
            let live_out = std::process::Command::new(p21_dir.path().join("cryo"))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&live_out.stdout).trim(),
                "cryo 9.9.8",
                "R71-P2-1: must NOT substitute older backup 9.9.9 over live binary"
            );
            let stage_dirs: Vec<_> = std::fs::read_dir(p21_dir.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".cryochamber-install."))
                })
                .collect();
            assert_eq!(stage_dirs.len(), 1);
            let preserved_edit = std::fs::read_to_string(stage_dirs[0].join("new/cryo")).unwrap();
            assert!(
                preserved_edit.contains("r71-p2-1-concurrent-edit"),
                "R71-P2-1: displaced concurrent edit in new/cryo MUST NOT be deleted!"
            );
        }

        // (b) R71-P2-2: Corrupt `backup/cryo` before backup-fallback exchange
        //     during rollback -> MUST refuse damaged backup, keep live `cryo`
        //     (9.9.8) intact, preserve `pre/cryo`, and report incomplete rollback!
        if let Some(real_py) = find_tool("python3") {
            let p22_dir = tempfile::tempdir().unwrap();
            let init = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p22_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(init.status.success());
            let p22_canon = std::fs::canonicalize(p22_dir.path()).unwrap();
            let hub_dst = p22_canon.join("cryohub").display().to_string();
            let cryo_dst = p22_canon.join("cryo").display().to_string();
            let shim_dir = tempfile::tempdir().unwrap();
            let hub_hit = shim_dir.path().join("hub-fail");
            let py_shim = shim_dir.path().join("python3");
            std::fs::write(
                &py_shim,
                format!(
                    r#"#!/bin/sh
has_hub_src=0; has_hub_dst=0; has_pre=0; has_cryo=0; pre_arg=""
for a in "$@"; do
  case "$a" in
    */new/cryohub) has_hub_src=1 ;;
    '{hub_dst}') has_hub_dst=1 ;;
    */pre/cryo) has_pre=1; pre_arg="$a" ;;
    '{cryo_dst}') has_cryo=1 ;;
  esac
done
if [ "$has_hub_src" -eq 1 ] && [ "$has_hub_dst" -eq 1 ]; then
  printf 'hit' > '{hub_hit}'
  exit 1
fi
if [ -f '{hub_hit}' ] && [ "$has_pre" -eq 1 ] && [ "$has_cryo" -eq 1 ]; then
  # Corrupt backup/cryo right before failing pre/cryo exchange!
  bak_f="$(dirname "$(dirname "$pre_arg")")/backup/cryo"
  printf 'CORRUPTED-BACKUP\n' > "$bak_f"
  exit 1
fi
exec '{real_py}' "$@"
"#,
                    hub_hit = hub_hit.display(),
                    real_py = real_py.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&py_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            let res = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.8", "--dir"])
                .arg(p22_dir.path())
                .env("PATH", format!("{}:{host_path}", shim_dir.path().display()))
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(!res.status.success());
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert!(
                stderr.contains("failed integrity or permission verification")
                    && stderr.contains("was incomplete"),
                "R71-P2-2: corrupted backup must be rejected before exchange:\n{stderr}"
            );
            let live_out = std::process::Command::new(p22_dir.path().join("cryo"))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&live_out.stdout).trim(),
                "cryo 9.9.8",
                "R71-P2-2: live cryo must stay intact instead of swapping in corrupted backup"
            );
        }

        // (c) R71-P2-3: Live `<lock>.reclaim` guard owned by our live PID MUST
        //     prevent a competing installer from reclaiming a dead-PID lock!
        {
            let p23_dir = tempfile::tempdir().unwrap();
            let stale_lock = p23_dir.path().join(".cryochamber-install.lock");
            let reclaim_guard = p23_dir.path().join(".cryochamber-install.lock.reclaim");
            std::fs::create_dir_all(&stale_lock).unwrap();
            std::fs::write(stale_lock.join("owner"), "999999\n999999:dead-token\n").unwrap();
            std::fs::create_dir_all(&reclaim_guard).unwrap();
            std::fs::write(
                reclaim_guard.join("owner"),
                format!("{}\nlive-reclaimer-token\n", std::process::id()),
            )
            .unwrap();
            let mut child = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p23_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2500));
            let exited = child.try_wait().unwrap();
            let _ = child.kill();
            let _ = child.wait();
            assert!(
                exited.is_none(),
                "R71-P2-3: competing installer MUST NOT bypass active live .reclaim guard (exited: {exited:?})"
            );
            assert!(
                stale_lock.join("owner").exists() && reclaim_guard.join("owner").exists(),
                "R71-P2-3: dead lock and active reclaim guard must stay untouched while guarded by live PID"
            );
        }

        // (d) R72-P2-1: Interrupted exchange leaves displaced concurrent edit in
        //     `new/cryo`, AND `dst/cryo` is removed OR replaced before rollback!
        //     Rollback MUST classify `new/cryo` BEFORE early `continue` exits so
        //     cleanup NEVER deletes the displaced concurrent edit!
        if let Some(real_py) = find_tool("python3") {
            for remove_dst in [true, false] {
                let p21b_dir = tempfile::tempdir().unwrap();
                let init = std::process::Command::new("sh")
                    .arg(&script_path)
                    .args(["--version", "v9.9.9", "--dir"])
                    .arg(p21b_dir.path())
                    .env("CRYO_RELEASE_BASE_URL", &base_url)
                    .output()
                    .unwrap();
                assert!(init.status.success());
                let p21b_canon = std::fs::canonicalize(p21b_dir.path()).unwrap();
                let cryo_dst = p21b_canon.join("cryo").display().to_string();
                let shim_dir = tempfile::tempdir().unwrap();
                let py_shim = shim_dir.path().join("python3");
                let dst_mutation = if remove_dst {
                    format!("rm -f '{cryo_dst}'")
                } else {
                    format!("rm -f '{cryo_dst}' && printf '#!/bin/sh\\necho external\\n' > '{cryo_dst}' && chmod 755 '{cryo_dst}'")
                };
                std::fs::write(
                    &py_shim,
                    format!(
                        r#"#!/bin/sh
has_new_cryo=0; has_dst=0; has_pre=0
for a in "$@"; do
  case "$a" in
    */new/cryo) has_new_cryo=1 ;;
    '{cryo_dst}') has_dst=1 ;;
    */pre/cryo) has_pre=1 ;;
  esac
done
if [ "$has_new_cryo" -eq 1 ] && [ "$has_dst" -eq 1 ] && [ "$has_pre" -eq 1 ]; then
  printf '\n# r72-p2-1-concurrent-edit\n' >> '{cryo_dst}'
  set -- "$1" "$2" "$3" "$4"
  '{real_py}' "$@" || true
  {dst_mutation}
  exit 1
fi
exec '{real_py}' "$@"
"#,
                        real_py = real_py.display(),
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&py_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
                let res = std::process::Command::new("sh")
                    .arg(&script_path)
                    .args(["--version", "v9.9.8", "--dir"])
                    .arg(p21b_dir.path())
                    .env("PATH", format!("{}:{host_path}", shim_dir.path().display()))
                    .env("CRYO_RELEASE_BASE_URL", &base_url)
                    .output()
                    .unwrap();
                assert!(!res.status.success());
                let stderr = String::from_utf8_lossy(&res.stderr);
                assert!(
                    stderr.contains("interrupted exchange left displaced concurrent object")
                        && stderr.contains("was incomplete"),
                    "R72-P2-1 (remove_dst={remove_dst}): must classify surviving new/cryo before early exit:\n{stderr}"
                );
                let stage_dirs: Vec<_> = std::fs::read_dir(p21b_dir.path())
                    .unwrap()
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with(".cryochamber-install."))
                    })
                    .collect();
                assert_eq!(stage_dirs.len(), 1);
                let preserved = std::fs::read_to_string(stage_dirs[0].join("new/cryo")).unwrap();
                assert!(
                    preserved.contains("r72-p2-1-concurrent-edit"),
                    "R72-P2-1 (remove_dst={remove_dst}): displaced concurrent edit in new/cryo MUST be preserved!"
                );
            }
        }

        // (e) R72-P2-2: Changing `pre/cryo` permissions from 0755 to 0644
        //     before preferred rollback exchange MUST be caught by
        //     `verify_pre_bin_matches_orig` (never restoring a non-executable
        //     binary and deleting the usable backup)!
        if let Some(real_py) = find_tool("python3") {
            let p22b_dir = tempfile::tempdir().unwrap();
            let init = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p22b_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(init.status.success());
            let p22b_canon = std::fs::canonicalize(p22b_dir.path()).unwrap();
            let hub_dst = p22b_canon.join("cryohub").display().to_string();
            let shim_dir = tempfile::tempdir().unwrap();
            let py_shim = shim_dir.path().join("python3");
            std::fs::write(
                &py_shim,
                format!(
                    r#"#!/bin/sh
has_hub_src=0; has_hub_dst=0; hub_arg=""
for a in "$@"; do
  case "$a" in
    */new/cryohub) has_hub_src=1; hub_arg="$a" ;;
    '{hub_dst}') has_hub_dst=1 ;;
  esac
done
if [ "$has_hub_src" -eq 1 ] && [ "$has_hub_dst" -eq 1 ]; then
  # Permission-only mutation (0755 -> 0644) on `pre/cryo` right before failing cryohub!
  pre_cryo="$(dirname "$(dirname "$hub_arg")")/pre/cryo"
  chmod 644 "$pre_cryo"
  exit 1
fi
exec '{real_py}' "$@"
"#,
                    real_py = real_py.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&py_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            let res = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.8", "--dir"])
                .arg(p22b_dir.path())
                .env("PATH", format!("{}:{host_path}", shim_dir.path().display()))
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(!res.status.success());
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert!(
                stderr.contains("did not match recorded original")
                    && stderr.contains("was incomplete"),
                "R72-P2-2: chmod 0644 on pre/cryo must fail preferred pre_bin verification:\n{stderr}"
            );
            // Live `cryo` MUST still be executable 9.9.8 (not non-executable 0644!).
            let live_mode = std::fs::metadata(p22b_dir.path().join("cryo"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(live_mode, 0o755);
            let live_out = std::process::Command::new(p22b_dir.path().join("cryo"))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&live_out.stdout).trim(),
                "cryo 9.9.8"
            );
        }

        // (f) R72-P2-3: Without `flock`, `python3`, or `perl` (minimal PATH),
        //     a stale/dead `<lock>.reclaim` guard MUST NOT be automatically
        //     deleted via racy check-then-remove; installer must refuse cleanly!
        {
            let p23b_dir = tempfile::tempdir().unwrap();
            let stale_lock = p23b_dir.path().join(".cryochamber-install.lock");
            let stale_guard = p23b_dir.path().join(".cryochamber-install.lock.reclaim");
            std::fs::create_dir_all(&stale_lock).unwrap();
            std::fs::write(stale_lock.join("owner"), "999999\n999999:dead-lock\n").unwrap();
            std::fs::create_dir_all(&stale_guard).unwrap();
            std::fs::write(stale_guard.join("owner"), "999998\n999998:dead-guard\n").unwrap();

            // Build restricted PATH without flock, python3, or perl.
            let min_bin = tempfile::tempdir().unwrap();
            for tool in [
                "sh",
                "uname",
                "mktemp",
                "mkdir",
                "rm",
                "rmdir",
                "cp",
                "mv",
                "ln",
                "chmod",
                "cat",
                "sed",
                "awk",
                "tr",
                "date",
                "sleep",
                "tar",
                "gzip",
                "curl",
                "sha256sum",
                "shasum",
                "openssl",
                "stat",
                "dirname",
                "basename",
                "pwd",
                "ls",
                "ps",
                "id",
                "readlink",
                "kill",
                "grep",
                "printf",
                "env",
            ] {
                if let Some(p) = find_tool(tool) {
                    let _ = std::os::unix::fs::symlink(p, min_bin.path().join(tool));
                }
            }
            let res = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p23b_dir.path())
                .env("PATH", min_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(!res.status.success());
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert!(
                stderr.contains("refusing automatic reclamation of ambiguous or stale lock guard"),
                "R72-P2-3: minimal-PATH installer must refuse automatic reclamation of stale .reclaim guard:\n{stderr}"
            );
            assert!(
                stale_lock.join("owner").exists() && stale_guard.join("owner").exists(),
                "R72-P2-3: minimal-PATH installer must leave stale lock and stale guard untouched on refusal"
            );
        }

        // (g) R73-P2-11: Permission-only modification (`chmod 0777`) on a newly
        //     published binary MUST fail pre-commit verification (not silently
        //     accept non-0755 permissions!), AND rollback MUST NOT delete or
        //     overwrite the permission-modified destination!
        if let Some(real_py) = find_tool("python3") {
            let p11_dir = tempfile::tempdir().unwrap();
            let init = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p11_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(init.status.success());

            let shim_bin = tempfile::tempdir().unwrap();
            let py_shim = shim_bin.path().join("python3");
            let flag = shim_bin.path().join("did-chmod-777");
            let dst_cryo = p11_dir.path().join("cryo");
            // When `verify_published_dest` runs on `cryo` (or right after its
            // atomic exchange into `dst`), flip `dst/cryo` to mode 0777!
            let shim_src = format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"-c\" ] && [ ! -f \"{flag}\" ]; then\n\
                   case \"$2\" in\n\
                     *RENAME_EXCHANGE*|*RENAME_SWAP*|*renamex_np*|*renameat2*)\n\
                       case \"$4\" in\n\
                         */cryo)\n\
                           \"{py}\" \"$@\"\n\
                           rc=$?\n\
                           if [ $rc -eq 0 ]; then\n\
                             touch \"{flag}\"\n\
                             chmod 0777 \"{dst}\"\n\
                           fi\n\
                           exit $rc\n\
                           ;;\n\
                       esac\n\
                       ;;\n\
                   esac\n\
                 fi\n\
                 exec \"{py}\" \"$@\"\n",
                flag = flag.display(),
                dst = dst_cryo.display(),
                py = real_py.display(),
            );
            std::fs::write(&py_shim, shim_src).unwrap();
            std::fs::set_permissions(&py_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            let orig_path = std::env::var_os("PATH").unwrap_or_default();
            let shim_path = format!(
                "{}:{}",
                shim_bin.path().display(),
                orig_path.to_string_lossy()
            );
            let res = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.8", "--dir"])
                .arg(p11_dir.path())
                .env("PATH", &shim_path)
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(
                !res.status.success(),
                "R73-P2-11: chmod 0777 on newly published cryo MUST fail verification"
            );
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert!(
                stderr.contains("post-move verification failed")
                    && stderr.contains("was modified or replaced externally before rollback"),
                "R73-P2-11: chmod 0777 on newly published binary must fail post-move verification and preserve the modified destination:\n{stderr}"
            );
            let final_mode = std::fs::metadata(&dst_cryo).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                final_mode, 0o777,
                "R73-P2-11: rollback must NOT overwrite or delete a permission-modified binary!"
            );
        }

        // (h) R73-P2-12: A FIFO at `.cryochamber-install.lock.reclaim.lock`
        //     during stale-lock reclamation MUST fail cleanly under a bounded
        //     timeout (NEVER blocking indefinitely on open)!
        {
            let p12_dir = tempfile::tempdir().unwrap();
            let stale_lock = p12_dir.path().join(".cryochamber-install.lock");
            std::fs::create_dir_all(&stale_lock).unwrap();
            std::fs::write(stale_lock.join("owner"), "999999\n999999:dead-lock\n").unwrap();
            let reclaim_fifo = p12_dir
                .path()
                .join(".cryochamber-install.lock.reclaim.lock");
            let c_fifo = std::ffi::CString::new(reclaim_fifo.to_str().unwrap()).unwrap();
            let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());

            let mut child = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p12_dir.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut exited = None;
            while std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    exited = Some(status);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if exited.is_none() {
                let _ = child.kill();
                let _ = child.wait();
                panic!("R73-P2-12: installer blocked on FIFO at .cryochamber-install.lock.reclaim.lock!");
            }
            let out = child.wait_with_output().unwrap();
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("refusing automatic reclamation of ambiguous or stale lock guard"),
                "R73-P2-12: FIFO at reclaim lock must fail cleanly without hanging:\n{stderr}"
            );
        }

        // (i) R74-P3-2: If an earlier staged binary (`new/cryo`) is chmodded
        //     from `755` to `777` while processing a later binary (`cryohub`)
        //     before the mode-capture loop, installation MUST abort BEFORE
        //     publication instead of adopting `777` as the expected baseline!
        if let Some(real_chmod) = find_tool("chmod") {
            let p32_dir = tempfile::tempdir().unwrap();
            let shim_bin = tempfile::tempdir().unwrap();
            let chmod_shim = shim_bin.path().join("chmod");
            let flag = shim_bin.path().join("did-tamper-cryo");
            // When `chmod 755 .../new/cryohub` runs, flip sibling `.../new/cryo`
            // to 0777 BEFORE the mode-capture loop executes!
            let shim_src = format!(
                "#!/bin/sh\n\
                 \"{real_chmod}\" \"$@\"\n\
                 rc=$?\n\
                 if [ $rc -eq 0 ] && [ ! -f \"{flag}\" ]; then\n\
                   case \"$2\" in\n\
                     */new/cryohub)\n\
                       stage_new=\"$(dirname \"$2\")\"\n\
                       if [ -f \"${{stage_new}}/cryo\" ]; then\n\
                         touch \"{flag}\"\n\
                         \"{real_chmod}\" 777 \"${{stage_new}}/cryo\"\n\
                       fi\n\
                       ;;\n\
                   esac\n\
                 fi\n\
                 exit $rc\n",
                real_chmod = real_chmod.display(),
                flag = flag.display(),
            );
            std::fs::write(&chmod_shim, shim_src).unwrap();
            std::fs::set_permissions(&chmod_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            let orig_path = std::env::var_os("PATH").unwrap_or_default();
            let shim_path = format!(
                "{}:{}",
                shim_bin.path().display(),
                orig_path.to_string_lossy()
            );
            let res = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p32_dir.path())
                .env("PATH", &shim_path)
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .output()
                .unwrap();
            assert!(!res.status.success());
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert!(
                stderr.contains("unexpected permission mode '777' (expected 755)"),
                "R74-P3-2: tampered staged binary mode must abort before publication:\n{stderr}"
            );
            assert!(
                !p32_dir.path().join("cryo").exists(),
                "R74-P3-2: destination must remain untouched after staged mode mismatch"
            );
        }

        // (j) R74-P3-3: With standalone `flock` (and NO `python3`/`perl`) on
        //     PATH, stale `.reclaim` guard reclamation MUST cleanly decline
        //     automatic reclamation without ever executing a blocking shell
        //     `exec 7>>` open against `.reclaim.lock`!
        if find_tool("flock").is_some() {
            let p33_dir = tempfile::tempdir().unwrap();
            let stale_lock = p33_dir.path().join(".cryochamber-install.lock");
            let stale_guard = p33_dir.path().join(".cryochamber-install.lock.reclaim");
            std::fs::create_dir_all(&stale_lock).unwrap();
            std::fs::write(stale_lock.join("owner"), "999999\n999999:dead-lock\n").unwrap();
            std::fs::create_dir_all(&stale_guard).unwrap();
            std::fs::write(stale_guard.join("owner"), "999999\n999999:dead-guard\n").unwrap();

            let flock_only_bin = tempfile::tempdir().unwrap();
            for tool in [
                "sh",
                "flock",
                "mkdir",
                "rmdir",
                "rm",
                "mv",
                "cp",
                "ln",
                "chmod",
                "cat",
                "sed",
                "awk",
                "grep",
                "tr",
                "cut",
                "head",
                "tar",
                "gzip",
                "mktemp",
                "uname",
                "dirname",
                "basename",
                "pwd",
                "sleep",
                "date",
                "ps",
                "stat",
                "sha256sum",
                "shasum",
                "openssl",
                "curl",
                "wget",
                "env",
            ] {
                if let Some(p) = find_tool(tool) {
                    let _ = std::os::unix::fs::symlink(p, flock_only_bin.path().join(tool));
                }
            }
            let mut child = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p33_dir.path())
                .env("PATH", flock_only_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut exited = None;
            while std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    exited = Some(status);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if exited.is_none() {
                let _ = child.kill();
                let _ = child.wait();
                panic!("R74-P3-3: standalone-flock installer blocked instead of declining safely!");
            }
            let out = child.wait_with_output().unwrap();
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("refusing automatic reclamation of ambiguous or stale lock guard"),
                "R74-P3-3: standalone-flock fallback without python3/perl must decline automatic stale-guard reclamation:\n{stderr}"
            );

            // (k) R75-P3-2: With standalone `flock` (and NO `python3`/`perl`) on
            //     PATH, stale lock-owner reclamation (even when `.reclaim` guard
            //     is absent) MUST NOT perform a blocking `exec 8<` against `owner`
            //     (e.g. a concurrent FIFO); verify bounded decline & no `exec 8<`!
            let script_src = std::fs::read_to_string(&script_path).unwrap();
            assert!(
                !script_src.contains("exec 8<"),
                "R75-P3-2: install.sh must not retain blocking `exec 8<` lock-owner open"
            );
            let p32_lock_dir = tempfile::tempdir().unwrap();
            let stale_lock_k = p32_lock_dir.path().join(".cryochamber-install.lock");
            std::fs::create_dir_all(&stale_lock_k).unwrap();
            // Start with a regular dead-PID owner file and swap it to a FIFO
            // immediately while the standalone-flock installer runs: without
            // blocking `exec 8<`, the installer must decline/abort cleanly
            // under a bounded timeout and NEVER hang on the FIFO!
            let fifo_owner = stale_lock_k.join("owner");
            std::fs::write(&fifo_owner, "999999\n999999:dead-lock\n").unwrap();
            let fifo_bg = fifo_owner.clone();
            let swapper = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                let tmp_fifo = fifo_bg.with_file_name("owner.fifo");
                let c_tmp =
                    std::ffi::CString::new(tmp_fifo.as_os_str().as_encoded_bytes()).unwrap();
                if unsafe { libc::mkfifo(c_tmp.as_ptr(), 0o600) } == 0 {
                    let _ = std::fs::rename(&tmp_fifo, &fifo_bg);
                }
            });
            let mut child_k = std::process::Command::new("sh")
                .arg(&script_path)
                .args(["--version", "v9.9.9", "--dir"])
                .arg(p32_lock_dir.path())
                .env("PATH", flock_only_bin.path())
                .env("CRYO_RELEASE_BASE_URL", &base_url)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let deadline_k = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut exited_k = None;
            while std::time::Instant::now() < deadline_k {
                if let Some(status) = child_k.try_wait().unwrap() {
                    exited_k = Some(status);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let _ = swapper.join();
            if exited_k.is_none() {
                let _ = child_k.kill();
                let _ = child_k.wait();
                let _ = std::fs::remove_file(&fifo_owner);
                panic!("R75-P3-2: installer hung on FIFO lock owner instead of exiting safely!");
            }
            let out_k = child_k.wait_with_output().unwrap();
            let stderr_k = String::from_utf8_lossy(&out_k.stderr);
            assert!(
                !out_k.status.success() && stderr_k.contains("non-regular or symlinked lock owner"),
                "R75-P3-2: concurrent transition to FIFO lock owner must fail closed without hanging:\n{stderr_k}"
            );
            assert!(
                !p32_lock_dir.path().join("cryo").exists(),
                "R75-P3-2: no binaries may be installed when lock owner cannot be reclaimed"
            );
        }
    }

    stop_srv.store(true, Ordering::Relaxed);
    let _ = srv_thread.join();
}

#[cfg(unix)]
#[test]
fn install_round76_rejects_reclaim_guard_and_fresh_owner_fifo_substitutions() {
    use std::os::unix::fs::FileTypeExt;
    use std::time::{Duration, Instant};

    let script = include_str!("../docs/public/install.sh");
    assert!(
        !script.contains("exec 9>>"),
        "never reopen a published owner for writing"
    );
    let start = script.find("flock_fd_nb() {").unwrap();
    let end = script.find("release_lock() {").unwrap();
    let functions = script[start..end].replace(
        "read_owner_metadata_nonblocking() {",
        "real_read_owner_metadata_nonblocking() {",
    );
    for reclaim in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("lock");
        let fifo = dir.path().join("fifo");
        std::fs::create_dir(&lock).unwrap();
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let action = if reclaim {
            std::fs::write(lock.join("owner"), "999999\n999999:dead\n").unwrap();
            r#"
read_owner_metadata_nonblocking() {
  command mv -f "$fifo" "$1"
  real_read_owner_metadata_nonblocking "$1"
}
rc=0
acquire_reclaim_guard "$lock" 2 || rc=$?
[ "$rc" -eq 2 ]
"#
        } else {
            r#"
ln() {
  command ln "$@" || return 1
  command mv -f "$fifo" "$lock/owner"
}
if attach_lock_owner "$lock"; then
  exit 99
fi
[ "$LOCK_FD_OPEN" -eq 0 ]
"#
        };
        let harness = format!("#!/bin/sh\nset -eu\nlock=$1\nfifo=$2\n{functions}\n{action}");
        let path = dir.path().join("installer-test.sh");
        std::fs::write(&path, harness).unwrap();
        let mut child = std::process::Command::new("sh")
            .arg(path)
            .arg(&lock)
            .arg(&fifo)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("installer blocked after owner FIFO substitution (reclaim={reclaim})");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "reclaim={reclaim}, {status}");
        assert!(!fifo.exists(), "test must exercise the substitution");
        assert!(std::fs::symlink_metadata(lock.join("owner"))
            .unwrap()
            .file_type()
            .is_fifo());
        assert!(!std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".cryochamber-owner.")
            }));
    }
}
