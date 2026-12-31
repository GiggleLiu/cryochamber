//! Deterministic in-process integration tests for the Cryochamber v2
//! `Supervisor`, `hub.sock` IPC server/client, and session-scoped `cryo-agent`.
//!
//! Every test runs in an isolated temporary `CRYO_HOME` using SQLite + real
//! `cryo-agent` + real `cryo-mock` / shell worker scripts, synchronized via the
//! in-process `EventBus` rather than sleep-polling loops.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, TimeDelta};
use tokio::sync::broadcast;

use cryochamber::call_request::CallRequestStatus;
use cryochamber::config::ProviderConfig;
use cryochamber::db::chambers::ChamberStatus;
use cryochamber::db::messages::{MessageDirection, MessageKind, NewMessage};
use cryochamber::db::sessions::{SessionStatus, TriggerKind};
use cryochamber::db::todos::TodoStatus;
use cryochamber::db::Db;
use cryochamber::hub::ipc::{
    send_agent_request, send_operator_command, HubIpcServer, OperatorCommand,
};
use cryochamber::hub::voice::config::OutboundCallConfig;
use cryochamber::socket::Request;
use cryochamber::supervisor::proc_id::{
    capture_process_identity, save_session_process_identity, WorkerProcessIdentity,
};
use cryochamber::supervisor::{
    CreateChamberInput, HubEvent, OutboundCallPolicy, Supervisor, SupervisorConfig,
    V2_ATTACHMENTS_DIR,
};

struct TestHub {
    _tmp: tempfile::TempDir,
    cryo_home: PathBuf,
    db: Arc<Db>,
    supervisor: Arc<Supervisor>,
    ipc: Option<HubIpcServer>,
    sock_path: PathBuf,
}

impl TestHub {
    fn start(config: SupervisorConfig) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cryo_home = tmp.path().join("cryo-home");
        fs::create_dir_all(&cryo_home).expect("mkdir cryo_home");
        let db_path = cryo_home.join("cryohub.db");
        let sock_path = cryo_home.join("hub.sock");

        let db = Arc::new(Db::open(&db_path).expect("open sqlite db"));
        let mut cfg = config;
        if cfg.extra_bin_dir.is_none() {
            cfg.extra_bin_dir = Some(
                Path::new(env!("CARGO_BIN_EXE_cryo-agent"))
                    .parent()
                    .expect("cryo-agent bin dir")
                    .to_path_buf(),
            );
        }
        let supervisor = Arc::new(
            Supervisor::new(Arc::clone(&db), cryo_home.clone(), sock_path.clone(), cfg)
                .expect("create supervisor"),
        );
        let ipc = HubIpcServer::start(sock_path.clone(), Arc::clone(&supervisor))
            .expect("start hub.sock");

        Self {
            _tmp: tmp,
            cryo_home,
            db,
            supervisor,
            ipc: Some(ipc),
            sock_path,
        }
    }

    fn fast() -> Self {
        Self::start(SupervisorConfig {
            max_agent_retries: 2,
            retry_base_delay: Duration::from_millis(50),
            retry_max_delay: Duration::from_millis(200),
            quick_exit_threshold: Duration::from_secs(2),
            outbound_calls: OutboundCallPolicy::Static(None),
            worker_agents: Arc::new(cryochamber::hub::agents::WorkerAgentHub::disabled()),
            extra_bin_dir: None,
        })
    }

    fn with_outbound_calls(outbound_cfg: OutboundCallConfig) -> Self {
        Self::start(SupervisorConfig {
            max_agent_retries: 1,
            retry_base_delay: Duration::from_millis(50),
            retry_max_delay: Duration::from_millis(200),
            quick_exit_threshold: Duration::from_secs(2),
            outbound_calls: OutboundCallPolicy::Static(Some(outbound_cfg)),
            worker_agents: Arc::new(cryochamber::hub::agents::WorkerAgentHub::disabled()),
            extra_bin_dir: None,
        })
    }

    async fn shutdown(mut self) {
        if let Some(ipc) = self.ipc.take() {
            ipc.shutdown().await;
        }
        self.supervisor.shutdown_all().await;
    }
}

fn mock_agent_cmd() -> String {
    env!("CARGO_BIN_EXE_cryo-mock").to_string()
}

fn copy_scenario(chamber_dir: &Path, scenario_name: &str) {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let src = Path::new(manifest)
        .join("tests/scenarios")
        .join(scenario_name);
    fs::copy(&src, chamber_dir.join("scenario.toml"))
        .unwrap_or_else(|e| panic!("copy scenario {}: {e}", src.display()));
}

fn write_scenario(chamber_dir: &Path, toml_content: &str) {
    fs::write(chamber_dir.join("scenario.toml"), toml_content).expect("write scenario.toml");
}

/// Build an executable shell script inside `chamber_dir` and return its command string.
fn write_shell_agent(chamber_dir: &Path, script_body: &str) -> String {
    let script_path = chamber_dir.join("test-agent.sh");
    let full = format!("#!/bin/sh\nset -u\n{script_body}\n");
    fs::write(&script_path, full).expect("write test-agent.sh");
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    script_path.to_string_lossy().to_string()
}

fn pid_exists(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

async fn wait_for_event<F>(
    rx: &mut broadcast::Receiver<HubEvent>,
    timeout: Duration,
    mut pred: F,
) -> HubEvent
where
    F: FnMut(&HubEvent) -> bool,
{
    tokio::time::timeout(timeout, async {
        loop {
            match rx.recv().await {
                Ok(ev) if pred(&ev) => return ev,
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("EventBus closed before matching event arrived")
                }
            }
        }
    })
    .await
    .expect("timed out waiting for expected HubEvent")
}

#[tokio::test]
async fn supervisor_invariant1_silent_hibernate_emits_real_fallback_id_and_send_avoids_duplicate() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    // 1. Silent clean hibernate (--complete with no `send`): MUST emit Invariant #1 fallback
    //    AND broadcast the exact persisted SQLite `msg-<uuid>` ID.
    let silent = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "silent-chamber".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .expect("create silent chamber");
    assert!(
        silent.dir_path.join(V2_ATTACHMENTS_DIR).is_dir(),
        "v2 chamber creation must scaffold canonical attachments/ dir"
    );
    write_scenario(
        &silent.dir_path,
        r#"
[[actions]]
kind = "hibernate"
complete = true
summary = "Quiet finish"
"#,
    );
    hub.supervisor
        .start_chamber(&silent.id)
        .await
        .expect("start silent");

    let mut broadcasted_msg_id: Option<String> = None;
    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        if let HubEvent::MessageAdded {
            chamber_id,
            message_id,
            direction: MessageDirection::Out,
        } = ev
        {
            if chamber_id == &silent.id {
                broadcasted_msg_id = Some(message_id.clone());
            }
        }
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &silent.id
        )
    })
    .await;

    let msgs = hub.db.list_messages(&silent.id, None).unwrap();
    assert_eq!(msgs.len(), 1, "expected 1 Invariant #1 fallback message");
    assert_eq!(msgs[0].direction, MessageDirection::Out);
    assert_eq!(msgs[0].from_name, "cryochamber");
    assert_eq!(msgs[0].kind, MessageKind::Fallback);
    assert_eq!(
        broadcasted_msg_id.as_deref(),
        Some(msgs[0].id.as_str()),
        "broadcast MessageAdded ID must match the persisted fallback message ID"
    );

    // 2. Normal `send` + `hibernate --complete`: MUST NOT emit a duplicate fallback.
    let loud = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "loud-chamber".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .expect("create loud chamber");
    copy_scenario(&loud.dir_path, "ipc-all.toml");
    hub.supervisor
        .start_chamber(&loud.id)
        .await
        .expect("start loud");

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &loud.id
        )
    })
    .await;

    let loud_msgs = hub.db.list_messages(&loud.id, None).unwrap();
    assert_eq!(
        loud_msgs.len(),
        1,
        "agent send must not get duplicate fallback"
    );
    assert_eq!(loud_msgs[0].from_name, "agent");
    assert_eq!(loud_msgs[0].body, "Status update for operator");

    let ch = hub.db.get_chamber(&loud.id).unwrap().unwrap();
    assert!(ch.completed);
    assert_eq!(ch.status, ChamberStatus::Stopped);

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_invariant2_unanswered_refuses_clean_hibernate_and_crash_settles_thread() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "inv2-thread".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    // Seed a threaded inbound message with a hub attachment link to verify v2 `attachments/` rewrite.
    let mut parent = NewMessage::outbound(&ch.id, "agent", "Original topic");
    parent.id = Some("root-msg-1".into());
    hub.db.insert_message(&parent).unwrap();
    let mut inbound = NewMessage::inbound(
        &ch.id,
        "alice",
        format!(
            "Follow-up question with /api/chambers/{}/files/plot.png",
            ch.slug
        ),
    );
    inbound.thread_id = Some("root-msg-1".into());
    let in_rec = hub.db.insert_message(&inbound).unwrap();

    let script = write_shell_agent(
        &ch.dir_path,
        r#"
cryo-agent receive > received.txt
if cryo-agent hibernate --complete 2> refuse.txt; then
  echo "UNEXPECTED_ACCEPT" > result.txt
else
  echo "REFUSED" > result.txt
fi
exit 1
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Crashed,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    assert_eq!(
        fs::read_to_string(ch.dir_path.join("result.txt"))
            .unwrap()
            .trim(),
        "REFUSED",
        "clean hibernate with unanswered claimed mail must be refused"
    );
    let received = fs::read_to_string(ch.dir_path.join("received.txt")).unwrap();
    assert!(
        received.contains("Thread: root-msg-1"),
        "received: {received}"
    );
    assert!(received.contains("Original topic"), "received: {received}");
    assert!(
        received.contains("attachments/plot.png"),
        "hub attachment links must rewrite to canonical v2 attachments/ dir: {received}"
    );

    let msgs = hub.db.list_messages(&ch.id, None).unwrap();
    let fallback = msgs
        .iter()
        .find(|m| m.direction == MessageDirection::Out && m.from_name == "cryochamber")
        .expect("Invariant #2 crash fallback reply must be posted");
    assert_eq!(fallback.thread_id.as_deref(), Some("root-msg-1"));
    assert_eq!(fallback.kind, MessageKind::Fallback);

    let updated_in = msgs.iter().find(|m| m.id == in_rec.id).unwrap();
    assert!(
        updated_in.consumed,
        "claimed inbound must stay consumed (Invariant #4)"
    );
    assert!(
        updated_in.replied,
        "claimed inbound must be settled as replied"
    );
    assert_eq!(
        updated_in.replied_by_msg_id.as_deref(),
        Some(fallback.id.as_str())
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_invariant2_unreceived_inbox_stays_pending_on_failure_report() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "unreceived-fail".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&ch.dir_path, "send-without-reply.toml");
    hub.db
        .insert_message(&NewMessage::inbound(&ch.id, "human", "please answer later"))
        .unwrap();

    hub.supervisor.start_chamber(&ch.id).await.unwrap();
    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Crashed,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    assert!(
        hub.db.has_pending_inbox(&ch.id).unwrap(),
        "unreceived inbox must remain pending for a future session"
    );
    let outbox: Vec<_> = hub
        .db
        .list_messages(&ch.id, None)
        .unwrap()
        .into_iter()
        .filter(|m| m.direction == MessageDirection::Out)
        .collect();
    assert_eq!(
        outbox.len(),
        1,
        "status send without receive must not spawn extra fallback"
    );
    assert_eq!(outbox[0].from_name, "agent");

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_invariant3_and_4_todo_claim_rejects_remove_reschedules_and_completes() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "todo-backoff".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    let past = (Local::now().naive_local() - TimeDelta::minutes(1))
        .format("%Y-%m-%dT%H:%M")
        .to_string();
    let orig = hub
        .db
        .add_todo(
            &ch.id,
            "Check spectrometer",
            &past,
            Local::now().naive_local(),
            None,
        )
        .unwrap();

    // Session 1 verifies `todo remove` refuses the claimed TODO, then fails with `--exit 1`.
    // Session 2 (after we bring the retry TODO due) completes cleanly, marking the retry done.
    let script = write_shell_agent(
        &ch.dir_path,
        r#"
COUNT=0
[ -f .cnt ] && COUNT=$(cat .cnt)
COUNT=$((COUNT + 1))
echo "$COUNT" > .cnt
if [ "$COUNT" -eq 1 ]; then
  if cryo-agent todo remove 1 2> remove.err; then
    echo "UNEXPECTED_REMOVE" > remove.result
  else
    echo "REFUSED" > remove.result
  fi
  cryo-agent hibernate --exit 1 --summary "Spectrometer offline"
else
  cryo-agent send "Spectrometer check succeeded on retry"
  cryo-agent hibernate --complete --summary "Done"
fi
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                session_num: 1,
                status: SessionStatus::Crashed,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    assert_eq!(
        fs::read_to_string(ch.dir_path.join("remove.result"))
            .unwrap()
            .trim(),
        "REFUSED",
        "removing a claimed TODO must be refused (Invariant #3)"
    );

    let todos = hub.db.list_todos(&ch.id).unwrap();
    assert_eq!(
        todos.len(),
        2,
        "original marked done + fresh retry item inserted"
    );
    assert_eq!(todos[0].seq_id, orig.seq_id);
    assert_eq!(
        todos[0].status,
        TodoStatus::Done,
        "Invariant #4: original never returns to pending"
    );
    assert_eq!(todos[1].status, TodoStatus::Pending);
    assert_eq!(todos[1].text, "Check spectrometer (attempt 1)");
    assert_eq!(todos[1].attempts, 1);

    // Move the retry TODO due right now and wake chamber -> session #2 claims & completes it cleanly.
    hub.db
        .write_tx(|tx| {
            tx.execute(
                "UPDATE todos SET due_at = '2000-01-01T00:00:00' WHERE chamber_id = ?1 AND seq_id = ?2",
                rusqlite::params![ch.id, i64::from(todos[1].seq_id)],
            )?;
            Ok(())
        })
        .unwrap();
    hub.supervisor.wake_chamber(&ch.id).await;

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let final_todos = hub.db.list_todos(&ch.id).unwrap();
    assert_eq!(final_todos[1].status, TodoStatus::Done);
    assert!(hub.db.get_chamber(&ch.id).unwrap().unwrap().completed);

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_demand_driven_skips_session_when_no_work_is_due() {
    let hub = TestHub::fast();
    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "idle-demand".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    let s1 = hub
        .db
        .start_session(&ch.id, TriggerKind::Bootstrap, None)
        .unwrap();
    hub.db
        .finish_session_clean(s1.id, Some(0), Some("Done"), Some("Init notice"))
        .unwrap();
    hub.db
        .add_todo(
            &ch.id,
            "Far future task",
            "2099-12-31T23:59",
            Local::now().naive_local(),
            None,
        )
        .unwrap();

    hub.supervisor.start_chamber(&ch.id).await.unwrap();
    hub.supervisor.wake_chamber(&ch.id).await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let latest = hub.db.latest_session(&ch.id).unwrap().unwrap();
    assert_eq!(
        latest.session_num, 1,
        "demand-driven supervisor must not spawn spurious sessions when no TODO is due and inbox is empty"
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_multi_session_and_hibernate_refusals() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    // 1. multi-session.toml: runs 3 sessions back-to-back and completes.
    let ms = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "multi-sess".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&ms.dir_path, "multi-session.toml");
    hub.supervisor.start_chamber(&ms.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(15), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ms.id
        )
    })
    .await;

    let latest = hub.db.latest_session(&ms.id).unwrap().unwrap();
    assert_eq!(latest.session_num, 3, "should complete on session #3");
    assert_eq!(latest.status, SessionStatus::Completed);

    // 2. double-hibernate.toml: first hibernate refused (no pending TODO), second (--complete) succeeds.
    let dh = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "double-hib".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&dh.dir_path, "double-hibernate.toml");
    hub.supervisor.start_chamber(&dh.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &dh.id
        )
    })
    .await;
    assert!(hub.db.get_chamber(&dh.id).unwrap().unwrap().completed);

    // 3. hibernate-then-crash.toml: accepted hibernate wins despite subsequent `exit 1`.
    let htc = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "hib-then-crash".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&htc.dir_path, "hibernate-then-crash.toml");
    hub.supervisor.start_chamber(&htc.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Completed,
                ..
            } if chamber_id == &htc.id
        )
    })
    .await;

    // 4. hibernate-failed-then-succeed.toml: session 1 reports --exit 1 with "now" TODO,
    //    session 2 wakes immediately and completes.
    let hfs = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "hib-fail-succeed".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&hfs.dir_path, "hibernate-failed-then-succeed.toml");
    hub.supervisor.start_chamber(&hfs.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(15), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &hfs.id
        )
    })
    .await;
    let hfs_latest = hub.db.latest_session(&hfs.id).unwrap().unwrap();
    assert_eq!(hfs_latest.session_num, 2);
    assert_eq!(hfs_latest.status, SessionStatus::Completed);

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_linger_second_round_in_one_session_and_expiry() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    // 1. Two conversation rounds inside ONE live session via instant Notify wake.
    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "linger-rounds".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(60),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&ch.dir_path, "linger.toml");
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Lingering,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    hub.supervisor
        .send_inbound_message(&ch.id, "human", "second round", None)
        .await
        .unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Completed,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let latest = hub.db.latest_session(&ch.id).unwrap().unwrap();
    assert_eq!(
        latest.session_num, 1,
        "both rounds must run inside one single session"
    );
    assert_eq!(
        latest.summary.as_deref(),
        Some("reply-window round-trip done")
    );
    let msgs = hub.db.list_messages(&ch.id, None).unwrap();
    assert!(msgs.iter().any(|m| m.body == "what is my mission?"));
    assert!(msgs
        .iter()
        .any(|m| m.body == "second round" && m.consumed && m.replied));
    assert!(msgs.iter().any(|m| m.body == "ack: second round"));

    // 2. Quiet linger expiry ends cleanly when window elapses AND pauses budget (even with short timeout!).
    let exp = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "linger-expiry".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            // Session timeout (2s) <= linger (2s): pause semantics must prevent immediate timeout on unpark!
            max_session_duration: Some(2),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&exp.dir_path, "linger-expiry.toml");
    hub.supervisor.start_chamber(&exp.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Completed,
                ..
            } if chamber_id == &exp.id
        )
    })
    .await;
    assert_eq!(
        hub.db.latest_session(&exp.id).unwrap().unwrap().session_num,
        1
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_linger_client_disconnect_reclaims_before_exit_and_keeps_hibernate() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "linger-kill-client".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    // Synchronized protocol:
    // 1. Worker starts `cryo-agent hibernate --linger 60` in background and writes its PID.
    // 2. Test waits for `SessionStatus::Lingering`, then writes `proceed-kill` trigger file.
    // 3. Worker kills the parked client, waits for `proceed-exit` trigger file.
    // 4. Test verifies `SessionStatus::Running` is emitted on disconnect reclamation BEFORE
    //    worker exits, then writes `proceed-exit` -> session completes with accepted hibernate!
    let script = write_shell_agent(
        &ch.dir_path,
        r#"
cryo-agent send "Update before parked hibernate"
cryo-agent todo add "future check" --at "2099-12-31T23:59"
cryo-agent hibernate --linger 60 --summary "Parked then client killed" &
HIB_PID=$!
while [ ! -f proceed-kill ]; do sleep 0.02; done
kill -9 "$HIB_PID" 2>/dev/null || true
wait "$HIB_PID" 2>/dev/null || true
while [ ! -f proceed-exit ]; do sleep 0.02; done
exit 0
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Lingering,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    fs::write(ch.dir_path.join("proceed-kill"), "go").unwrap();

    // Prove disconnect reclamation synced DB back to `Running` BEFORE worker exits.
    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Running,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;
    assert_eq!(
        hub.db.latest_session(&ch.id).unwrap().unwrap().status,
        SessionStatus::Running
    );

    fs::write(ch.dir_path.join("proceed-exit"), "go").unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Completed,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let latest = hub.db.latest_session(&ch.id).unwrap().unwrap();
    assert_eq!(latest.status, SessionStatus::Completed);
    assert_eq!(latest.summary.as_deref(), Some("Parked then client killed"));

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_dialog_round_trip_invalid_filter_and_omission_count() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "dialog-rt".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    hub.db
        .insert_message(&NewMessage::inbound(&ch.id, "human", "first new msg"))
        .unwrap();
    hub.db
        .insert_message(&NewMessage::inbound(&ch.id, "human", "second new msg"))
        .unwrap();

    // Verify invalid `--since` does NOT consume inbox, `--last 1` reports omitted earlier new message (P3-4),
    // and `--all` renders both new messages.
    let script = write_shell_agent(
        &ch.dir_path,
        r#"
if cryo-agent dialog --since "not-a-date" 2> bad_since.err; then
  exit 9
fi
cryo-agent dialog --last 1 > dialog-last1.out
cryo-agent dialog --all > dialog-all.out
cryo-agent send "ack: both messages"
cryo-agent hibernate --complete --summary "dialog verified"
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let last1 = fs::read_to_string(ch.dir_path.join("dialog-last1.out")).unwrap();
    assert!(last1.contains("new since last session"), "last1: {last1}");
    assert!(
        last1.contains("1 earlier new message omitted by --last"),
        "partial truncation of newly claimed batch must report omission count: {last1}"
    );
    assert!(last1.contains("second new msg"), "last1: {last1}");

    let all_out = fs::read_to_string(ch.dir_path.join("dialog-all.out")).unwrap();
    assert!(all_out.contains("first new msg"), "all: {all_out}");
    assert!(all_out.contains("second new msg"), "all: {all_out}");
    assert!(!hub.db.has_pending_inbox(&ch.id).unwrap());

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_crash_retry_orphan_termination_and_timeout_reschedule() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    // 1. crash-then-succeed.toml: attempt 1 exits 1, retry succeeds cleanly inside session #1.
    let cts = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "crash-succeed".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&cts.dir_path, "crash-then-succeed.toml");
    hub.supervisor.start_chamber(&cts.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &cts.id
        )
    })
    .await;
    assert!(hub.db.get_chamber(&cts.id).unwrap().unwrap().completed);
    let cts_sessions = hub.db.list_recent_sessions(&cts.id, 10).unwrap();
    assert_eq!(
        cts_sessions.len(),
        1,
        "in-session transient retry should keep one logical session"
    );

    // 2. crash.toml: exhausts retries (max_agent_retries = 2) and emits ONE fallback notice.
    let cr = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "crash-exhaust".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    copy_scenario(&cr.dir_path, "crash.toml");
    hub.supervisor.start_chamber(&cr.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Crashed,
                ..
            } if chamber_id == &cr.id
        )
    })
    .await;
    let cr_msgs = hub.db.list_messages(&cr.id, None).unwrap();
    assert_eq!(
        cr_msgs.len(),
        1,
        "exhausted retries should emit one fallback message"
    );
    assert_eq!(cr_msgs[0].kind, MessageKind::Fallback);

    // 3. Controlled orphan descendant MUST actually be terminated after session completes.
    let orph = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "orphan-child".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    let orph_script = write_shell_agent(
        &orph.dir_path,
        r#"
sleep 30 &
echo $! > orphan.pid
cryo-agent send "spawned orphan"
cryo-agent hibernate --complete
"#,
    );
    hub.db
        .update_chamber_config(&orph.id, &orph_script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&orph.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &orph.id
        )
    })
    .await;
    let orphan_pid: u32 = fs::read_to_string(orph.dir_path.join("orphan.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !pid_exists(orphan_pid),
        "orphan descendant PID {orphan_pid} must be terminated when session exits"
    );

    // 4. Timeout kills process group AND reschedules claimed TODO with `(attempt 1)`.
    let to = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "timeout-kill".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(2),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    let past = (Local::now().naive_local() - TimeDelta::minutes(1))
        .format("%Y-%m-%dT%H:%M")
        .to_string();
    hub.db
        .add_todo(
            &to.id,
            "Long computation",
            &past,
            Local::now().naive_local(),
            None,
        )
        .unwrap();
    let to_script = write_shell_agent(
        &to.dir_path,
        r#"
sleep 60 &
echo $! > sleeper.pid
wait
"#,
    );
    hub.db
        .update_chamber_config(&to.id, &to_script, 2, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&to.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                status: SessionStatus::Crashed,
                ..
            } if chamber_id == &to.id
        )
    })
    .await;
    let to_latest = hub.db.latest_session(&to.id).unwrap().unwrap();
    assert!(
        to_latest
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("timed out")),
        "expected timeout summary, got {:?}",
        to_latest.summary
    );
    let sleeper_pid: u32 = fs::read_to_string(to.dir_path.join("sleeper.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !pid_exists(sleeper_pid),
        "timed-out child PID {sleeper_pid} must be terminated"
    );
    let to_todos = hub.db.list_todos(&to.id).unwrap();
    assert_eq!(to_todos.len(), 2);
    assert_eq!(to_todos[0].status, TodoStatus::Done);
    assert_eq!(to_todos[1].text, "Long computation (attempt 1)");

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_provider_env_reserved_keys_v2_prompt_and_preflight() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    // Missing executable MUST be rejected before creating any chamber directory (P2-15).
    let bad_create = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "bad-runner".into(),
            name: None,
            agent_cmd: Some("nonexistent-runner-binary-xyz-999".into()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await;
    assert!(
        bad_create.is_err(),
        "missing runner executable must fail preflight"
    );
    assert!(
        !hub.cryo_home.join("chambers").join("bad-runner").exists(),
        "failed preflight must leave no partial directory"
    );

    let mut env_map = HashMap::new();
    env_map.insert("MOCK_VAR".into(), "spectroscopy-ok".into());
    env_map.insert("CRYO_SESSION_TOKEN".into(), "hijacked-token".into());
    env_map.insert("CRYO_HUB_SOCK".into(), "/tmp/evil.sock".into());
    env_map.insert("PATH".into(), "/nonexistent".into());

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "env-and-agents".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: Some(ProviderConfig {
                name: "test-provider".into(),
                model: None,
                env: env_map,
            }),
            instructions: Some("# Standing Goal\nMeasure Sr88 clock shift.".into()),
            start: false,
        })
        .await
        .unwrap();

    let script = write_shell_agent(
        &ch.dir_path,
        r#"
printf '%s' "$1" > captured-prompt.txt
printf '%s' "$MOCK_VAR" > captured-env.txt
cryo-agent send "verified env and instructions"
cryo-agent hibernate --complete
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], ch.provider.as_ref())
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let prompt = fs::read_to_string(ch.dir_path.join("captured-prompt.txt")).unwrap();
    assert!(
        prompt.contains("## Standing Instructions (AGENTS.md)"),
        "AGENTS.md section missing from prompt"
    );
    assert!(prompt.contains("Measure Sr88 clock shift."));
    assert!(
        !prompt.contains("Then read `plan.md`"),
        "v2 prompt must not contradict itself by requiring v1 plan.md/NOTES.md"
    );
    assert_eq!(
        fs::read_to_string(ch.dir_path.join("captured-env.txt")).unwrap(),
        "spectroscopy-ok"
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_session_token_isolation_and_revocation() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let sock = hub.sock_path.clone();
    let bad = tokio::task::spawn_blocking(move || {
        send_agent_request(&sock, "not-a-valid-token", &Request::Ping)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!bad.ok);
    assert!(bad.message.contains("Invalid or expired session token"));

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "token-life".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    let script = write_shell_agent(
        &ch.dir_path,
        r#"
printf '%s' "$CRYO_SESSION_TOKEN" > leaked-token.txt
cryo-agent send "token captured"
cryo-agent hibernate --complete
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let old_token = fs::read_to_string(ch.dir_path.join("leaked-token.txt")).unwrap();
    assert_eq!(
        old_token.len(),
        64,
        "token should be 256-bit hex (64 chars)"
    );
    assert_eq!(hub.supervisor.session_tokens().active_count(), 0);

    let sock = hub.sock_path.clone();
    let stale_tok = old_token.clone();
    let stale = tokio::task::spawn_blocking(move || {
        send_agent_request(
            &sock,
            &stale_tok,
            &Request::Send {
                text: "late unauthorized send".into(),
                question: false,
            },
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        !stale.ok,
        "revoked token must be rejected after session end"
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_call_request_atomicity_guardrails_and_expiry_wake() {
    let hub = TestHub::with_outbound_calls(OutboundCallConfig {
        enabled: true,
        ring_timeout_secs: 15,
        min_interval_secs: 300,
        quiet_hours: None,
        urgent_bypasses_quiet_hours: false,
        webhook_url: None,
        webhook_bearer: None,
    });
    let mut events = hub.supervisor.events().subscribe();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "call-chamber".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    // Session 1 places a call + verifies cooldown refuses duplicate + hibernates.
    // Session 2 wakes automatically when the call expires -> receives unanswered notice + completes!
    let script = write_shell_agent(
        &ch.dir_path,
        r#"
COUNT=0
[ -f .cnt ] && COUNT=$(cat .cnt)
COUNT=$((COUNT + 1))
echo "$COUNT" > .cnt
if [ "$COUNT" -eq 1 ]; then
  cryo-agent call --subject "Approve deploy" --brief "Staging passed all checks." --file "Cargo.toml" > call1.out
  if cryo-agent call --subject "Duplicate" --brief "Should fail" 2> call2.err; then
    exit 9
  fi
  cryo-agent todo add "later" --at "2099-12-31T23:59"
  cryo-agent hibernate --linger 0 --summary "Placed outbound call"
else
  cryo-agent receive > missed-notice.txt
  cryo-agent send "Following up in text after missed call"
  cryo-agent hibernate --complete --summary "Handled missed call"
fi
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::SessionChanged {
                chamber_id,
                session_num: 1,
                status: SessionStatus::Completed,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let calls = hub.db.list_call_requests(&ch.id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, CallRequestStatus::Ringing);
    assert_eq!(calls[0].subject, "Approve deploy");
    assert_eq!(calls[0].files, vec!["Cargo.toml"]);

    // Fast-forward the call's `expires_at` to 1s from now and wake chamber so
    // the chamber-scoped call sweep transitions it to `Missed`, inserts the
    // unanswered-call inbox notice, AND wakes session #2!
    let soon = (Local::now().naive_local() + TimeDelta::seconds(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    hub.db
        .write_tx(|tx| {
            tx.execute(
                "UPDATE call_requests SET expires_at = ?1 WHERE id = ?2",
                rusqlite::params![soon, calls[0].id],
            )?;
            Ok(())
        })
        .unwrap();
    hub.supervisor.wake_chamber(&ch.id).await;

    let mut saw_missed = false;
    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        if matches!(
            ev,
            HubEvent::CallRequestChanged {
                chamber_id,
                status: CallRequestStatus::Missed,
                ..
            } if chamber_id == &ch.id
        ) {
            saw_missed = true;
        }
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    assert!(saw_missed, "expected CallRequestChanged(Missed) event");
    let notice = fs::read_to_string(ch.dir_path.join("missed-notice.txt")).unwrap();
    assert!(
        notice.contains("Approve deploy") && notice.contains("ring timeout expired"),
        "session #2 must receive the unanswered-call notice: {notice}"
    );
    let updated_call = hub
        .db
        .get_call_request(&ch.id, &calls[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(updated_call.status, CallRequestStatus::Missed);
    assert!(updated_call.unanswered_notified);

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_startup_crash_recovery_verifies_process_identity_and_resumes() {
    let hub = TestHub::fast();
    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "recover-me".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    write_scenario(
        &ch.dir_path,
        r#"
[[actions]]
kind = "receive"

[[actions]]
kind = "send"
message = "Recovered and acknowledged missed call"

[[actions]]
kind = "hibernate"
complete = true
summary = "Recovery handled"
"#,
    );

    // Second chamber has a mismatched/stale process identity (simulating a
    // recycled PID after reboot) pointing at a controlled sleeper that MUST NOT be killed!
    let ch_recycled = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "recover-no-kill".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    // Spawn two controlled sleepers in their own process groups:
    // 1. `owned_child`: real matching identity -> MUST be terminated on recovery!
    // 2. `unrelated_child`: saved with wrong boot_id -> MUST survive recovery!
    use std::os::unix::process::CommandExt;
    let mut owned_child = std::process::Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .expect("spawn owned sleeper");
    let owned_pid = owned_child.id();
    let owned_id = capture_process_identity(owned_pid).expect("capture process identity");

    let mut unrelated_child = std::process::Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .expect("spawn unrelated sleeper");
    let unrelated_pid = unrelated_child.id();
    let stale_id = WorkerProcessIdentity {
        pgid: unrelated_pid,
        boot_id: "different-boot-id-from-previous-host-boot".into(),
        start_time: "0".into(),
    };

    hub.db
        .set_chamber_status(&ch.id, ChamberStatus::Running)
        .unwrap();
    let now = Local::now().naive_local();
    let orphan_session = hub
        .db
        .start_session(&ch.id, TriggerKind::Inbox, None)
        .unwrap();
    save_session_process_identity(&hub.db, orphan_session.id, &owned_id).unwrap();

    let stale_session = hub
        .db
        .start_session(&ch_recycled.id, TriggerKind::Bootstrap, None)
        .unwrap();
    save_session_process_identity(&hub.db, stale_session.id, &stale_id).unwrap();

    let past = (now - TimeDelta::minutes(1))
        .format("%Y-%m-%dT%H:%M")
        .to_string();
    let orig_todo = hub
        .db
        .add_todo(&ch.id, "Orphaned task", &past, now, None)
        .unwrap();
    let claimed = hub
        .db
        .claim_due_todos(&ch.id, now, orphan_session.id)
        .unwrap();
    assert_eq!(claimed.len(), 1);

    let in_msg = hub
        .db
        .insert_message(&NewMessage::inbound(&ch.id, "owner", "Are you alive?"))
        .unwrap();
    hub.db
        .claim_next_conversation(&ch.id, orphan_session.id)
        .unwrap();

    let call = hub
        .db
        .create_call_request(
            &ch.id,
            Some(orphan_session.id),
            "Orphan call",
            "Brief",
            &[],
            cryochamber::call_request::CallUrgency::Normal,
            90,
            0,
            now,
        )
        .unwrap();
    hub.db
        .reserve_call_request(&ch.id, &call.id, "res-1", 60, false, now)
        .unwrap();
    hub.db
        .commit_call_reservation(&ch.id, &call.id, "res-1", now)
        .unwrap();

    let mut events = hub.supervisor.events().subscribe();
    let report = hub.supervisor.recover_and_start_all().await.unwrap();
    assert_eq!(report.recovered_sessions, 2);
    assert_eq!(
        report.terminated_processes, 1,
        "only the identity-verified worker should be signaled"
    );
    assert_eq!(report.recovered_calls, 1);
    assert_eq!(report.resumed_chambers, 1);

    // Reap `owned_child` (already terminated by recovery) and confirm `unrelated_child` is STILL alive!
    let _ = owned_child.wait();
    assert!(
        !pid_exists(owned_pid),
        "verified orphaned worker must be killed"
    );
    assert!(
        unrelated_child.try_wait().unwrap().is_none(),
        "unrelated process with mismatched boot_id must NEVER be killed"
    );
    let _ = unrelated_child.kill();
    let _ = unrelated_child.wait();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let todos = hub.db.list_todos(&ch.id).unwrap();
    assert_eq!(todos[0].seq_id, orig_todo.seq_id);
    assert_eq!(todos[0].status, TodoStatus::Done);
    assert_eq!(todos[1].text, "Orphaned task (attempt 1)");

    let msgs = hub.db.list_messages(&ch.id, None).unwrap();
    let recovered_in = msgs.iter().find(|m| m.id == in_msg.id).unwrap();
    assert!(
        recovered_in.replied,
        "orphaned inbox claim must be settled on recovery"
    );

    let recovered_call = hub.db.get_call_request(&ch.id, &call.id).unwrap().unwrap();
    assert_eq!(recovered_call.status, CallRequestStatus::Missed);
    assert!(recovered_call.unanswered_notified);

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_external_watch_dirs_wakes_immediately_after_start_handshake() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();
    let dropbox = tempfile::tempdir().unwrap();

    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "ext-watch".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![dropbox.path().to_path_buf()],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    let s1 = hub
        .db
        .start_session(&ch.id, TriggerKind::Bootstrap, None)
        .unwrap();
    hub.db
        .finish_session_clean(s1.id, Some(0), Some("Init"), Some("Ready"))
        .unwrap();

    let script = write_shell_agent(
        &ch.dir_path,
        r#"
printf '%s' "$1" > wake-prompt.txt
cryo-agent send "saw external file"
cryo-agent hibernate --complete
"#,
    );
    hub.db
        .update_chamber_config(
            &ch.id,
            &script,
            30,
            &[],
            &[dropbox.path().to_path_buf()],
            None,
        )
        .unwrap();

    // Deterministic watcher-readiness handshake in `start_chamber()`: zero sleep needed!
    hub.supervisor.start_chamber(&ch.id).await.unwrap();
    fs::write(dropbox.path().join("result.csv"), "a,b\n1,2\n").unwrap();

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let prompt = fs::read_to_string(ch.dir_path.join("wake-prompt.txt")).unwrap();
    assert!(
        prompt.contains("result.csv"),
        "external watch_dir file hint should be in wake prompt: {prompt}"
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn supervisor_operator_ipc_lifecycle_scoped_read_ack_and_eof_log_tail() {
    let hub = TestHub::fast();
    let mut events = hub.supervisor.events().subscribe();

    let mode = fs::symlink_metadata(&hub.sock_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "hub.sock must have mode 0600");

    let sock = hub.sock_path.clone();
    let ping = tokio::task::spawn_blocking({
        let sock = sock.clone();
        move || send_operator_command(&sock, &OperatorCommand::Ping)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(ping.ok);
    assert_eq!(ping.message, "pong");

    let created = tokio::task::spawn_blocking({
        let sock = sock.clone();
        move || {
            send_operator_command(
                &sock,
                &OperatorCommand::ChamberCreate {
                    slug: "ipc-op".into(),
                    name: Some("IPC Operator Test".into()),
                    agent_cmd: Some(mock_agent_cmd()),
                    max_session_duration: Some(30),
                    project_dirs: vec![],
                    watch_dirs: vec![],
                    git_url: None,
                    instructions: Some("# Goals\nOperator IPC test.".into()),
                    start: false,
                },
            )
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert!(created.ok, "create failed: {}", created.message);

    let ch = hub.db.resolve_chamber("ipc-op").unwrap().unwrap();
    write_scenario(
        &ch.dir_path,
        r#"
[[actions]]
kind = "receive"

[[actions]]
kind = "send"
message = "Older unread outbound"

[[actions]]
kind = "send"
message = "Newest unread outbound"

[[actions]]
kind = "hibernate"
complete = true
summary = "Done"
"#,
    );

    let sent = tokio::task::spawn_blocking({
        let sock = sock.clone();
        move || {
            send_operator_command(
                &sock,
                &OperatorCommand::ChamberSend {
                    reference: "ipc-op".into(),
                    from: "operator".into(),
                    body: "Hello from operator IPC".into(),
                    thread_id: None,
                },
            )
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert!(sent.ok);

    let started = tokio::task::spawn_blocking({
        let sock = sock.clone();
        move || {
            send_operator_command(
                &sock,
                &OperatorCommand::ChamberStart {
                    reference: "ipc-op".into(),
                },
            )
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert!(started.ok);

    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    // Write > 4 MiB into agent.log to verify EOF-seeking tail reads the NEWEST lines (P3-1).
    let mut big_log = vec![b'x'; 4 * 1024 * 1024 + 128];
    big_log.extend_from_slice(b"\nTAIL_MARKER_AT_EOF\n");
    fs::write(ch.dir_path.join("agent.log"), &big_log).unwrap();

    // Scoped read acknowledgment (P2-12): fetching limit=1 with mark_read=true MUST mark
    // ONLY the newest outbound message read, leaving "Older unread outbound" unread!
    let sock_all = sock.clone();
    tokio::task::spawn_blocking(move || {
        let rx1 = send_operator_command(
            &sock_all,
            &OperatorCommand::ChamberReceive {
                reference: "ipc-op".into(),
                limit: Some(1),
                mark_read: true,
            },
        )
        .unwrap();
        assert!(rx1.ok);
        let returned = rx1.data.unwrap();
        let arr = returned.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["body"], "Newest unread outbound");
        assert!(arr[0]["read_at"].is_string());

        let log = send_operator_command(
            &sock_all,
            &OperatorCommand::ChamberLog {
                reference: "ipc-op".into(),
                tail_lines: Some(5),
            },
        )
        .unwrap();
        assert!(log.ok);
        assert!(
            log.message.contains("TAIL_MARKER_AT_EOF"),
            "EOF log tail must return newest lines even when agent.log > 4 MiB"
        );

        let md = send_operator_command(
            &sock_all,
            &OperatorCommand::ChamberExport {
                reference: "ipc-op".into(),
                format: "md".into(),
            },
        )
        .unwrap();
        assert!(md.ok);
        assert!(md.message.contains("Newest unread outbound"));

        let js = send_operator_command(
            &sock_all,
            &OperatorCommand::ChamberExport {
                reference: "ipc-op".into(),
                format: "json".into(),
            },
        )
        .unwrap();
        assert!(js.ok);
        let parsed: serde_json::Value = serde_json::from_str(&js.message).unwrap();
        assert_eq!(parsed["messages"].as_array().unwrap().len(), 3);
    })
    .await
    .unwrap();

    let all_msgs = hub.db.list_messages(&ch.id, None).unwrap();
    let older = all_msgs
        .iter()
        .find(|m| m.body == "Older unread outbound")
        .unwrap();
    let newest = all_msgs
        .iter()
        .find(|m| m.body == "Newest unread outbound")
        .unwrap();
    assert!(
        older.read_at.is_none(),
        "unreturned older outbound message must remain unread"
    );
    assert!(
        newest.read_at.is_some(),
        "returned outbound message must be marked read"
    );

    // Reset + Delete via operator IPC.
    let sock_end = sock.clone();
    tokio::task::spawn_blocking(move || {
        let rst = send_operator_command(
            &sock_end,
            &OperatorCommand::ChamberReset {
                reference: "ipc-op".into(),
            },
        )
        .unwrap();
        assert!(rst.ok);
        assert!(rst.message.contains("generation 2"));

        let del = send_operator_command(
            &sock_end,
            &OperatorCommand::ChamberDelete {
                reference: "ipc-op".into(),
            },
        )
        .unwrap();
        assert!(del.ok);
    })
    .await
    .unwrap();

    assert!(hub.db.resolve_chamber("ipc-op").unwrap().is_none());
    assert!(
        !ch.dir_path.exists(),
        "managed chamber dir should be deleted"
    );

    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn supervisor_multithreaded_concurrent_create_lock_and_complete_race() {
    let hub = TestHub::fast();

    // 1. Second Supervisor against the SAME CRYO_HOME must fail exclusive lock (P2-3).
    let second = Supervisor::new(
        Arc::clone(&hub.db),
        hub.cryo_home.clone(),
        hub.sock_path.clone(),
        SupervisorConfig::default(),
    );
    assert!(
        second.is_err(),
        "second Supervisor on the same CRYO_HOME must be rejected"
    );

    // 2. Concurrent `create_chamber` for identical slug: exactly 1 succeeds and its
    //    workspace directory + AGENTS.md MUST survive intact (P1-5).
    let barrier = Arc::new(tokio::sync::Barrier::new(4));
    let mut joins = Vec::new();
    for i in 0..4 {
        let sup = Arc::clone(&hub.supervisor);
        let b = Arc::clone(&barrier);
        joins.push(tokio::spawn(async move {
            b.wait().await;
            sup.create_chamber(CreateChamberInput {
                slug: "race-slug".into(),
                name: Some(format!("Racer {i}")),
                agent_cmd: Some(mock_agent_cmd()),
                max_session_duration: Some(30),
                project_dirs: vec![],
                watch_dirs: vec![],
                provider: None,
                instructions: Some(format!("# Racer {i}")),
                start: false,
            })
            .await
        }));
    }
    let mut ok_count = 0usize;
    for j in joins {
        if j.await.unwrap().is_ok() {
            ok_count += 1;
        }
    }
    assert_eq!(ok_count, 1, "exactly one concurrent create must succeed");
    let winner = hub.db.resolve_chamber("race-slug").unwrap().unwrap();
    assert!(
        winner.dir_path.join("AGENTS.md").is_file(),
        "losing racers must never delete the winning chamber directory"
    );

    // 3. `hibernate --complete` racing with newly arriving inbox mail while worker exits (P1-3):
    //    worker calls `hibernate --complete` (passes quietness gate), pauses 0.3s while test
    //    sends a new message, then exits -> chamber MUST stay Running and run session #2 to answer!
    let mut events = hub.supervisor.events().subscribe();
    let ch = hub
        .supervisor
        .create_chamber(CreateChamberInput {
            slug: "complete-race".into(),
            name: None,
            agent_cmd: Some(mock_agent_cmd()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();

    let script = write_shell_agent(
        &ch.dir_path,
        r#"
COUNT=0
[ -f .cnt ] && COUNT=$(cat .cnt)
COUNT=$((COUNT + 1))
echo "$COUNT" > .cnt
if [ "$COUNT" -eq 1 ]; then
  cryo-agent send "Finishing session 1"
  cryo-agent hibernate --complete --summary "Done 1"
  touch hib-accepted
  while [ ! -f mail-sent ]; do sleep 0.02; done
  exit 0
else
  cryo-agent receive > late-mail.txt
  cryo-agent send "Answered late mail in session 2"
  cryo-agent hibernate --complete --summary "Really done"
fi
"#,
    );
    hub.db
        .update_chamber_config(&ch.id, &script, 30, &[], &[], None)
        .unwrap();
    hub.supervisor.start_chamber(&ch.id).await.unwrap();

    // Wait until session #1's `hibernate --complete` has already been accepted.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ch.dir_path.join("hib-accepted").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("session 1 should accept hibernate --complete");

    // Send a new inbound message BEFORE session #1 exits!
    hub.supervisor
        .send_inbound_message(&ch.id, "human", "Wait — one more thing!", None)
        .await
        .unwrap();
    fs::write(ch.dir_path.join("mail-sent"), "go").unwrap();

    // Chamber must NOT strand the late message: session #2 must run and answer it!
    wait_for_event(&mut events, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            HubEvent::ChamberStatusChanged {
                chamber_id,
                status: ChamberStatus::Stopped,
                ..
            } if chamber_id == &ch.id
        )
    })
    .await;

    let late_mail = fs::read_to_string(ch.dir_path.join("late-mail.txt")).unwrap();
    assert!(
        late_mail.contains("Wait — one more thing!"),
        "late message arriving during hibernate --complete exit must be answered in session #2"
    );
    assert_eq!(
        hub.db.latest_session(&ch.id).unwrap().unwrap().session_num,
        2
    );

    hub.shutdown().await;
}
