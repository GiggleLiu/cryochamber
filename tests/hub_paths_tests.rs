use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVarGuard<'a> {
    _lock: MutexGuard<'a, ()>,
    previous: Vec<(&'static str, Option<String>)>,
}

impl<'a> EnvVarGuard<'a> {
    fn set(key: &'static str, value: &std::path::Path) -> Self {
        Self::set_many(&[(key, value)])
    }

    fn set_many(pairs: &[(&'static str, &std::path::Path)]) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut previous = Vec::with_capacity(pairs.len());
        for &(key, value) in pairs {
            previous.push((key, std::env::var(key).ok()));
            std::env::set_var(key, value);
        }
        Self {
            _lock: lock,
            previous,
        }
    }
}

impl Drop for EnvVarGuard<'_> {
    fn drop(&mut self) {
        for (key, prev) in self.previous.iter().rev() {
            match prev {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[test]
fn hub_log_path_lives_under_global_xdg_state_home() {
    let state = tempfile::tempdir().unwrap();
    let _guard = EnvVarGuard::set("XDG_STATE_HOME", state.path());

    let path = cryochamber::hub::paths::hub_log_path();

    assert!(path.starts_with(state.path()));
    assert!(path.ends_with("cryohub.log"));
    assert!(path.to_string_lossy().contains("/cryo/hub/"));
}

#[test]
fn hub_config_path_lives_under_xdg_config_home() {
    let config = tempfile::tempdir().unwrap();
    let _guard = EnvVarGuard::set("XDG_CONFIG_HOME", config.path());

    let path = cryochamber::hub::paths::hub_config_path();

    assert!(path.starts_with(config.path()));
    assert!(path.ends_with("cryo/cryohub.toml"));
}

#[test]
fn global_chambers_dir_defaults_to_home_dot_cryo_chambers() {
    let state = tempfile::tempdir().unwrap();
    let _guard = EnvVarGuard::set("HOME", state.path());

    let path = cryochamber::hub::paths::global_chambers_dir();

    assert_eq!(path, state.path().join(".cryo/chambers"));
}

#[test]
fn hub_config_defaults_chamber_root_to_home_dot_cryo_chambers() {
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("HOME", home.path());

    let cfg = cryochamber::hub::config::load_config().unwrap();

    assert_eq!(cfg.chamber_root, home.path().join(".cryo/chambers"));
    assert_eq!(cfg.default_agent, "pi");
}

#[test]
fn hub_config_reads_custom_chamber_root() {
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let custom_root = tempfile::tempdir().unwrap();
    let path = config_home.path().join("cryo/cryohub.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!(
            "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"{}\"\n",
            custom_root.path().display()
        ),
    )
    .unwrap();

    let cfg = cryochamber::hub::config::load_config().unwrap();

    assert_eq!(cfg.chamber_root, custom_root.path());
}

#[test]
fn hub_config_save_round_trips_config_file() {
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let custom_root = tempfile::tempdir().unwrap();
    let cfg = cryochamber::hub::config::HubConfig {
        host: "0.0.0.0".to_string(),
        port: 9876,
        chamber_root: custom_root.path().to_path_buf(),
        default_agent: "pi --thinking high".to_string(),
        owner_name: "ops-desk".to_string(),
        public_hosts: vec!["agents.example.com".to_string()],
        public: true,
        console_dir: Some(custom_root.path().join("console/dist")),
    };

    cryochamber::hub::config::save_config(&cfg).unwrap();

    let path = cryochamber::hub::paths::hub_config_path();
    assert!(path.exists());
    assert_eq!(cryochamber::hub::config::load_config().unwrap(), cfg);
}

/// A config file written before `console_dir` existed must keep loading, and
/// must keep meaning "serve the bundled shell" rather than failing to parse.
#[test]
fn hub_config_without_console_dir_loads_as_none() {
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let path = config_home.path().join("cryo/cryohub.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "host = \"127.0.0.1\"\nport = 8765\n").unwrap();

    let cfg = cryochamber::hub::config::load_config().unwrap();

    assert_eq!(cfg.console_dir, None);
}

#[test]
fn hub_config_load_or_create_writes_default_config_when_missing() {
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());

    let cfg = cryochamber::hub::config::load_or_create_config().unwrap();

    let path = cryochamber::hub::paths::hub_config_path();
    assert!(path.exists());
    assert_eq!(cryochamber::hub::config::load_config().unwrap(), cfg);
}

#[test]
fn hub_effective_config_persists_host_and_port_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let _env = EnvVarGuard::set_many(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    let cfg = cryochamber::hub::config::effective_config(
        Some("0.0.0.0".to_string()),
        Some(9900),
        None,
        None,
    )
    .unwrap();

    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 9900);
    assert_eq!(cryochamber::hub::config::load_config().unwrap(), cfg);
}

#[test]
fn hub_effective_config_persists_default_agent_override() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let _env = EnvVarGuard::set_many(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    let cfg = cryochamber::hub::config::effective_config(
        None,
        None,
        None,
        Some("pi --thinking high".to_string()),
    )
    .unwrap();

    assert_eq!(cfg.default_agent, "pi --thinking high");
    assert_eq!(cryochamber::hub::config::load_config().unwrap(), cfg);
}

#[test]
fn hub_effective_config_keeps_public_mode_until_it_is_explicitly_turned_off() {
    // Public mode is a security posture, not a command-line detail: it is on by
    // default, and only an explicit `--no-public` may clear it — and that
    // choice, too, must survive a plain restart in both directions. Otherwise a
    // `cryohub start` typed from muscle memory silently un-authenticates a hub
    // a reverse proxy is publishing.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let _env = EnvVarGuard::set_many(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);
    use cryochamber::hub::config::effective_config;

    assert!(
        effective_config(None, None, None, None).unwrap().public,
        "a fresh config defaults to public (bearer auth)"
    );
    assert!(
        cryochamber::hub::config::load_config().unwrap().public,
        "public mode must be on disk, not just in this process"
    );

    assert!(
        !effective_config(None, None, Some(false), None)
            .unwrap()
            .public
    );
    assert!(
        !effective_config(None, None, None, None).unwrap().public,
        "a plain start must not re-enable auth behind the operator's back"
    );
    assert!(!cryochamber::hub::config::load_config().unwrap().public);

    assert!(
        effective_config(None, None, Some(true), None)
            .unwrap()
            .public
    );
    assert!(
        effective_config(None, None, None, None).unwrap().public,
        "a plain start must not drop public mode"
    );
    assert!(cryochamber::hub::config::load_config().unwrap().public);
}

#[test]
fn hub_effective_config_locked_rejects_invalid_override_without_creating_file() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let _env = EnvVarGuard::set_many(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);
    let cfg_path = cfg_home.join("cryo/cryohub.toml");
    assert!(!cfg_path.exists());

    let lock = cryochamber::hub::config::acquire_hub_lock().unwrap();
    let err = cryochamber::hub::config::effective_config_locked(
        &lock,
        Some("0.0.0.0".to_string()),
        None,
        Some(false),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("non-loopback"),
        "effective_config_locked must reject non-loopback open mode directly: {err:#}"
    );
    assert!(
        !cfg_path.exists(),
        "effective_config_locked must NOT create cryohub.toml when validation fails"
    );
}

#[test]
fn round51_p2_2_and_p2_3_start_rollback_guard_preserves_recovered_invites_concurrent_tokens_and_external_edits(
) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let _env = EnvVarGuard::set_many(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    // 1. Round 51 P2-2: Interrupted token transaction leaves an invite-only
    //    store in `.cryohub-tokens.json.cryo-tx/orig` with destination absent.
    //    `ensure_owner_token_with_receipt` recovers the invites and adds an
    //    owner; `HubStartRollbackGuard::rollback()` MUST restore the recovered
    //    invite-only store rather than deleting it!
    let tokens_path = cryochamber::hub::paths::hub_tokens_path();
    let tx_dir = tokens_path.with_file_name(".cryohub-tokens.json.cryo-tx");
    std::fs::create_dir_all(&tx_dir).unwrap();
    let invite_only_json = r#"{
  "owner": null,
  "invites": [
    {
      "name": "alice",
      "token": "inv-keep-me",
      "chambers": ["lab"],
      "access": "collaborator"
    }
  ]
}"#;
    std::fs::write(tx_dir.join("orig"), invite_only_json).unwrap();
    assert!(!tokens_path.exists());

    let mut guard = cryochamber::hub::config::HubStartRollbackGuard::new();
    let (minted, tok_receipt) = cryochamber::hub::ensure_owner_token_with_receipt()
        .unwrap()
        .expect("must recover invites and mint owner token");
    assert!(!minted.is_empty());
    guard.set_token_receipt(tok_receipt);

    guard.rollback().unwrap();
    assert!(
        tokens_path.exists(),
        "Round 51 P2-2: rollback must NOT delete recovered invite-only token store"
    );
    let restored_tokens = cryochamber::hub::tokens::load_tokens(&tokens_path).unwrap();
    assert!(
        restored_tokens.owner.is_none(),
        "Round 51 P2-2: rollback must remove newly minted owner token"
    );
    assert_eq!(
        restored_tokens.invites.len(),
        1,
        "Round 51 P2-2: rollback must preserve recovered invitation"
    );
    assert_eq!(restored_tokens.invites[0].name, "alice");

    // 2. Round 51 P2-2: Concurrent token mutation AFTER minting (e.g. a new
    //    invite added concurrently) MUST NOT be overwritten by rollback!
    let mut guard2 = cryochamber::hub::config::HubStartRollbackGuard::new();
    let (_, tok_receipt2) = cryochamber::hub::ensure_owner_token_with_receipt()
        .unwrap()
        .expect("mint owner token");
    guard2.set_token_receipt(tok_receipt2);

    // Concurrent mutation adds invite "bob" through AuthCtx.
    let auth_ctx = cryochamber::hub::auth::AuthCtx::load(&tokens_path).unwrap();
    auth_ctx
        .mutate(|store| {
            store.create_invite_with_access(
                "bob",
                vec!["lab".into()],
                cryochamber::hub::tokens::InviteAccess::Visitor,
            )
        })
        .unwrap();

    let rb_err = guard2.rollback().unwrap_err();
    assert!(
        format!("{rb_err:#}").contains("cryohub-tokens.json rollback failed"),
        "Round 51 P2-2: concurrent token mutation must fail closed on rollback: {rb_err:#}"
    );
    let preserved = cryochamber::hub::tokens::load_tokens(&tokens_path).unwrap();
    assert!(
        preserved.invites.iter().any(|i| i.name == "bob"),
        "Round 51 P2-2: concurrent invite 'bob' must be preserved untouched"
    );

    // 3. Round 51 P2-3: `effective_config_locked_with_receipt` returns `None`
    //    when no write occurred (external config already matches overrides),
    //    and `create_chamber_root` never removes pre-existing/externally
    //    created directories!
    let cfg_path = cryochamber::hub::paths::hub_config_path();
    let external_chambers = tmp.path().join("external-chambers");
    std::fs::create_dir_all(&external_chambers).unwrap();
    let ext_toml = format!(
        "host = \"127.0.0.1\"\nport = 9123\nchamber_root = \"{}\"\npublic = true\n",
        external_chambers.display()
    );
    std::fs::write(&cfg_path, &ext_toml).unwrap();
    let lock = cryochamber::hub::config::acquire_hub_lock().unwrap();
    let (_, cfg_receipt) = cryochamber::hub::config::effective_config_locked_with_receipt(
        &lock,
        None,
        Some(9123),
        None,
        None,
    )
    .unwrap();
    assert!(
        cfg_receipt.is_none(),
        "Round 51 P2-3: no-op effective_config_locked_with_receipt must return None"
    );

    // Newly created nested directory IS removed on rollback, while pre-existing
    // parent (`external_chambers`) is preserved!
    let nested_new = external_chambers.join("new-sub/leaf");
    let mut guard3 = cryochamber::hub::config::HubStartRollbackGuard::new();
    guard3.set_config_receipt(cfg_receipt);
    guard3.create_chamber_root(&nested_new).unwrap();
    assert!(nested_new.is_dir());
    guard3.rollback().unwrap();
    assert!(
        !nested_new.exists() && !external_chambers.join("new-sub").exists(),
        "Round 51 P2-3: directories created by guard must be removed on rollback"
    );
    assert!(
        external_chambers.is_dir(),
        "Round 51 P2-3: pre-existing directory must NOT be removed on rollback"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        ext_toml,
        "Round 51 P2-3: untouched external config must remain intact"
    );

    // 4. Round 52 P3-1: Replacing a startup-created directory with a new
    //    directory at a different inode before rollback MUST preserve the
    //    replacement directory (never removing an externally replaced dir)!
    #[cfg(unix)]
    {
        let replaced_root = tmp.path().join("replaced-chamber-root");
        let moved_aside = tmp.path().join("moved-aside-root");
        let mut guard4 = cryochamber::hub::config::HubStartRollbackGuard::new();
        guard4.create_chamber_root(&replaced_root).unwrap();
        assert!(replaced_root.is_dir());
        std::fs::rename(&replaced_root, &moved_aside).unwrap();
        std::fs::create_dir(&replaced_root).unwrap();
        guard4.rollback().unwrap();
        assert!(
            replaced_root.is_dir(),
            "Round 52 P3-1: externally replaced chamber_root (distinct inode) must NOT be removed by rollback"
        );
        let _ = std::fs::remove_dir(&moved_aside);

        // 5. Round 53 P3-5: A newly created empty chamber_root beneath a
        //    symlinked parent directory MUST be cleanly removed on rollback
        //    (using the retained resolved parent descriptor), while keeping
        //    both the symlink and its target intact!
        let real_base = tmp.path().join("real-parent-base");
        std::fs::create_dir_all(&real_base).unwrap();
        let sym_base = tmp.path().join("symlinked-parent-base");
        std::os::unix::fs::symlink(&real_base, &sym_base).unwrap();
        let sym_child = sym_base.join("new-under-symlink");
        let mut guard5 = cryochamber::hub::config::HubStartRollbackGuard::new();
        guard5.create_chamber_root(&sym_child).unwrap();
        assert!(sym_child.is_dir());
        guard5.rollback().unwrap();
        assert!(
            !sym_child.exists() && !real_base.join("new-under-symlink").exists(),
            "Round 53 P3-5: empty dir created under symlinked parent must be removed on rollback"
        );
        assert!(
            sym_base.is_dir() && real_base.is_dir(),
            "Round 53 P3-5: symlinked parent and target must remain intact"
        );
    }
}

/// Configs written before public mode was the default carry no `public` key;
/// they must come back as public, while a file that explicitly says
/// `public = false` keeps the open mode its operator chose.
#[test]
fn hub_config_without_a_public_key_loads_as_public() {
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let path = config_home.path().join("cryo/cryohub.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "host = \"127.0.0.1\"\nport = 8765\n").unwrap();

    assert!(cryochamber::hub::config::load_config().unwrap().public);

    std::fs::write(&path, "host = \"127.0.0.1\"\nport = 8765\npublic = false\n").unwrap();
    assert!(
        !cryochamber::hub::config::load_config().unwrap().public,
        "an explicit `public = false` must stay open"
    );
}

/// A relative `console_dir` resolves from whatever working directory
/// launchd/systemd gave the service — refuse it while the operator is still
/// at a terminal rather than 503ing after the next reboot.
#[test]
fn a_relative_console_dir_is_refused_with_the_key_named() {
    let cfg = cryochamber::hub::config::HubConfig {
        console_dir: Some(std::path::PathBuf::from("console/dist")),
        ..cryochamber::hub::config::HubConfig::default()
    };
    let err = cfg.validate_console_dir().unwrap_err().to_string();
    assert!(err.contains("console_dir"), "{err}");
    assert!(err.contains("absolute"), "{err}");
    let ok = cryochamber::hub::config::HubConfig {
        console_dir: Some(std::path::PathBuf::from("/srv/console")),
        ..cryochamber::hub::config::HubConfig::default()
    };
    ok.validate_console_dir().unwrap();
    cryochamber::hub::config::HubConfig::default()
        .validate_console_dir()
        .unwrap();
}

#[test]
fn hub_config_with_an_unknown_key_fails_to_load_naming_the_key_and_the_file() {
    // A typo like `console-dir` used to be silently ignored — and then erased
    // by the next save. Refusing to load is the only way the operator finds out,
    // and the message has to name the file as well as the key: `cryohub.toml`
    // is not where most operators would think to look first.
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let path = config_home.path().join("cryo/cryohub.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "host = \"127.0.0.1\"\nconsole-dir = \"/x\"\n").unwrap();

    let err = cryochamber::hub::config::load_config().unwrap_err();

    let report = format!("{err:#}");
    assert!(
        report.contains("console-dir"),
        "error must name the unknown key: {report}"
    );
    assert!(
        report.contains(&path.display().to_string()),
        "error must name the file it was reading: {report}"
    );
}

#[test]
fn hub_config_save_is_atomic_and_leaves_no_temp_file() {
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let cfg = cryochamber::hub::config::HubConfig {
        port: 9001,
        ..cryochamber::hub::config::HubConfig::default()
    };

    cryochamber::hub::config::save_config(&cfg).unwrap();

    let path = cryochamber::hub::paths::hub_config_path();
    assert!(path.exists());
    let tmp = path.with_extension("toml.tmp");
    assert!(
        !tmp.exists(),
        "temp file must be renamed away: {}",
        tmp.display()
    );
    assert_eq!(cryochamber::hub::config::load_config().unwrap(), cfg);
}

#[test]
fn hub_overlay_config_applies_flags_without_touching_disk() {
    // The service unit re-invokes `cryohub daemon --public` on every boot. That
    // path must not rewrite cryohub.toml: a re-save from an older binary once
    // dropped a key it did not know, and a boot is not a configuration act.
    let config_home = tempfile::tempdir().unwrap();
    let _config = EnvVarGuard::set("XDG_CONFIG_HOME", config_home.path());
    let base = cryochamber::hub::config::HubConfig::default();

    let cfg = cryochamber::hub::config::overlay_config(
        base.clone(),
        Some("0.0.0.0".to_string()),
        Some(9900),
        Some(true),
        None,
    );

    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 9900);
    assert!(cfg.public);
    assert!(
        !cryochamber::hub::paths::hub_config_path().exists(),
        "overlay must never write the config file"
    );
    // Absent flags leave the base untouched.
    assert_eq!(
        cryochamber::hub::config::overlay_config(base.clone(), None, None, None, None),
        base
    );
}
