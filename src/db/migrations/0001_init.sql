-- Cryochamber v2 core SQLite schema (migration 1).
-- Mutable operational state lives here (WAL mode, synchronous=FULL, foreign keys ON).
-- Human/agent files (AGENTS.md, attached project_dirs, attachments/, articles/, agent.log)
-- remain plain files on disk.

CREATE TABLE meta (
    key   TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE chambers (
    id                    TEXT NOT NULL PRIMARY KEY,
    slug                  TEXT NOT NULL UNIQUE,
    legacy_id             TEXT UNIQUE,
    name                  TEXT NOT NULL,
    dir_path              TEXT NOT NULL UNIQUE,
    project_dirs_json     TEXT NOT NULL DEFAULT '[]',
    watch_dirs_json       TEXT NOT NULL DEFAULT '[]',
    agent_cmd             TEXT NOT NULL DEFAULT 'pi',
    max_session_duration  INTEGER NOT NULL DEFAULT 3600 CHECK (max_session_duration >= 0),
    provider_json         TEXT,
    status                TEXT NOT NULL DEFAULT 'stopped'
                              CHECK (status IN ('running', 'stopped', 'archived')),
    generation            INTEGER NOT NULL DEFAULT 1 CHECK (generation >= 1),
    completed             INTEGER NOT NULL DEFAULT 0 CHECK (completed IN (0, 1)),
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);

CREATE TABLE sessions (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    chamber_id       TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    session_num      INTEGER NOT NULL CHECK (session_num >= 1 AND session_num <= 4294967295),
    trigger_kind     TEXT NOT NULL
                         CHECK (trigger_kind IN ('bootstrap', 'todo', 'inbox', 'watch_dir', 'manual')),
    status           TEXT NOT NULL
                         CHECK (status IN ('running', 'lingering', 'completed', 'crashed', 'cancelled')),
    pgid             INTEGER,
    exit_code        INTEGER,
    summary          TEXT,
    active_thread_id TEXT,
    started_at       TEXT NOT NULL,
    ended_at         TEXT,
    UNIQUE(chamber_id, session_num),
    UNIQUE(id, chamber_id)
);
CREATE INDEX idx_sessions_chamber_status ON sessions(chamber_id, status);
CREATE INDEX idx_sessions_active ON sessions(status)
    WHERE status IN ('running', 'lingering');
CREATE UNIQUE INDEX idx_sessions_one_active ON sessions(chamber_id)
    WHERE status IN ('running', 'lingering');

CREATE TABLE messages (
    id                 TEXT NOT NULL PRIMARY KEY,
    chamber_id         TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    direction          TEXT NOT NULL CHECK (direction IN ('in', 'out')),
    thread_id          TEXT,
    legacy_filename    TEXT,
    from_name          TEXT NOT NULL,
    subject            TEXT NOT NULL DEFAULT '',
    body               TEXT NOT NULL,
    kind               TEXT NOT NULL DEFAULT 'chat'
                           CHECK (kind IN ('chat', 'call_summary', 'call_request', 'fallback', 'notice')),
    is_question        INTEGER NOT NULL DEFAULT 0 CHECK (is_question IN (0, 1)),
    delivery_failed    INTEGER NOT NULL DEFAULT 0 CHECK (delivery_failed IN (0, 1)),
    metadata_json      TEXT NOT NULL DEFAULT '{}',
    attachments_json   TEXT NOT NULL DEFAULT '[]',
    consumed           INTEGER NOT NULL DEFAULT 0 CHECK (consumed IN (0, 1)),
    replied            INTEGER NOT NULL DEFAULT 0 CHECK (replied IN (0, 1)),
    claimed_session_id INTEGER,
    replied_by_msg_id  TEXT,
    read_at            TEXT,
    created_at         TEXT NOT NULL,
    UNIQUE(id, chamber_id),
    FOREIGN KEY (claimed_session_id, chamber_id) REFERENCES sessions(id, chamber_id),
    FOREIGN KEY (replied_by_msg_id, chamber_id) REFERENCES messages(id, chamber_id)
);
CREATE INDEX idx_messages_chamber_time ON messages(chamber_id, created_at);
CREATE INDEX idx_messages_unclaimed_in ON messages(chamber_id, created_at)
    WHERE direction = 'in' AND consumed = 0;
CREATE INDEX idx_messages_unreplied_claim ON messages(claimed_session_id, created_at)
    WHERE direction = 'in' AND claimed_session_id IS NOT NULL AND replied = 0;
CREATE INDEX idx_messages_session_out ON messages(claimed_session_id)
    WHERE direction = 'out' AND claimed_session_id IS NOT NULL;
CREATE INDEX idx_messages_unread_out ON messages(chamber_id, created_at)
    WHERE direction = 'out' AND delivery_failed = 0 AND read_at IS NULL;
CREATE INDEX idx_messages_thread ON messages(chamber_id, thread_id, created_at)
    WHERE thread_id IS NOT NULL;
CREATE INDEX idx_messages_legacy_file ON messages(chamber_id, legacy_filename)
    WHERE legacy_filename IS NOT NULL;

CREATE TABLE todos (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    chamber_id         TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    seq_id             INTEGER NOT NULL CHECK (seq_id >= 1 AND seq_id <= 4294967295),
    text               TEXT NOT NULL,
    due_at             TEXT,
    status             TEXT NOT NULL DEFAULT 'pending'
                           CHECK (status IN ('pending', 'claimed', 'done', 'removed')),
    claimed_session_id INTEGER,
    attempts           INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0 AND attempts <= 4294967295),
    op_id              TEXT,
    created_at         TEXT NOT NULL,
    completed_at       TEXT,
    UNIQUE(chamber_id, seq_id),
    UNIQUE(id, chamber_id),
    CHECK (status != 'claimed' OR claimed_session_id IS NOT NULL),
    FOREIGN KEY (claimed_session_id, chamber_id) REFERENCES sessions(id, chamber_id)
);
CREATE UNIQUE INDEX idx_todos_chamber_op_id ON todos(chamber_id, op_id)
    WHERE op_id IS NOT NULL;
CREATE INDEX idx_todos_chamber_due ON todos(chamber_id, due_at, seq_id)
    WHERE status = 'pending' AND due_at IS NOT NULL;
CREATE INDEX idx_todos_claimed_session ON todos(claimed_session_id)
    WHERE status = 'claimed';

CREATE TABLE feedback (
    id                TEXT NOT NULL,
    chamber_id        TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    author            TEXT NOT NULL,
    text              TEXT NOT NULL,
    source            TEXT NOT NULL CHECK (source IN ('voice', 'text')),
    status            TEXT NOT NULL DEFAULT 'open'
                          CHECK (status IN ('open', 'promoted', 'dismissed')),
    call_id           TEXT,
    op_id             TEXT,
    promoted_todo_seq INTEGER,
    promoted_todo_id  INTEGER,
    created_at        TEXT NOT NULL,
    resolved_at       TEXT,
    PRIMARY KEY (chamber_id, id),
    FOREIGN KEY (promoted_todo_id, chamber_id) REFERENCES todos(id, chamber_id)
);
CREATE UNIQUE INDEX idx_feedback_chamber_op_id ON feedback(chamber_id, op_id)
    WHERE op_id IS NOT NULL;
CREATE INDEX idx_feedback_chamber_open ON feedback(chamber_id, created_at)
    WHERE status = 'open';

CREATE TABLE call_requests (
    id                     TEXT NOT NULL,
    chamber_id             TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    session_id             INTEGER,
    subject                TEXT NOT NULL,
    brief                  TEXT NOT NULL,
    files_json             TEXT NOT NULL DEFAULT '[]',
    urgency                TEXT NOT NULL DEFAULT 'normal'
                               CHECK (urgency IN ('normal', 'urgent')),
    status                 TEXT NOT NULL
                               CHECK (status IN ('ringing', 'claimed', 'completed', 'declined', 'missed')),
    committed              INTEGER NOT NULL DEFAULT 0 CHECK (committed IN (0, 1)),
    reservation_id         TEXT,
    reservation_expires_at TEXT,
    prior_status           TEXT
                               CHECK (prior_status IS NULL OR prior_status IN ('ringing', 'claimed', 'completed', 'declined', 'missed')),
    prior_claimed_at       TEXT,
    prior_ended_at         TEXT,
    prior_dismissed        INTEGER CHECK (prior_dismissed IS NULL OR prior_dismissed IN (0, 1)),
    unanswered_reason      TEXT
                               CHECK (unanswered_reason IS NULL OR unanswered_reason IN ('missed', 'declined', 'hung_up_early')),
    unanswered_notified    INTEGER NOT NULL DEFAULT 0 CHECK (unanswered_notified IN (0, 1)),
    dismissed              INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)),
    created_at             TEXT NOT NULL,
    expires_at             TEXT NOT NULL,
    claimed_at             TEXT,
    ended_at               TEXT,
    PRIMARY KEY (chamber_id, id),
    FOREIGN KEY (session_id, chamber_id) REFERENCES sessions(id, chamber_id)
);
CREATE INDEX idx_call_requests_chamber_status ON call_requests(chamber_id, status, created_at);
CREATE UNIQUE INDEX idx_call_requests_one_active ON call_requests(chamber_id)
    WHERE status IN ('ringing', 'claimed');
CREATE INDEX idx_call_requests_ringing ON call_requests(expires_at)
    WHERE status = 'ringing';
CREATE INDEX idx_call_requests_reserved_exp ON call_requests(reservation_expires_at)
    WHERE status = 'claimed' AND committed = 0 AND reservation_expires_at IS NOT NULL;
CREATE INDEX idx_call_requests_active_committed ON call_requests(chamber_id)
    WHERE status = 'claimed' AND committed = 1;

CREATE TABLE tokens (
    id               TEXT NOT NULL PRIMARY KEY,
    token_hash       TEXT NOT NULL UNIQUE,
    token_plain      TEXT,
    role             TEXT NOT NULL CHECK (role IN ('owner', 'collaborator', 'visitor')),
    name             TEXT NOT NULL,
    imported_from_v1 INTEGER NOT NULL DEFAULT 0 CHECK (imported_from_v1 IN (0, 1)),
    created_at       TEXT NOT NULL,
    revoked_at       TEXT,
    CHECK (role = 'owner' OR token_plain IS NULL)
);
CREATE UNIQUE INDEX idx_tokens_active_invite_name ON tokens(name)
    WHERE role != 'owner' AND revoked_at IS NULL;
CREATE UNIQUE INDEX idx_tokens_active_owner ON tokens(role)
    WHERE role = 'owner' AND revoked_at IS NULL;

CREATE TABLE token_chambers (
    token_id    TEXT NOT NULL REFERENCES tokens(id) ON DELETE CASCADE,
    chamber_id  TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    PRIMARY KEY (token_id, chamber_id)
);
CREATE INDEX idx_token_chambers_chamber ON token_chambers(chamber_id);

CREATE TABLE push_subscriptions (
    endpoint         TEXT NOT NULL PRIMARY KEY,
    p256dh           TEXT NOT NULL,
    auth             TEXT NOT NULL,
    label            TEXT,
    revision         INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    owner_gen        TEXT,
    imported_from_v1 INTEGER NOT NULL DEFAULT 0 CHECK (imported_from_v1 IN (0, 1)),
    created_at       TEXT NOT NULL
);

CREATE TABLE v1_migration_journal (
    legacy_id           TEXT NOT NULL PRIMARY KEY,
    src_dir             TEXT NOT NULL UNIQUE,
    slug                TEXT NOT NULL UNIQUE,
    target_dir          TEXT NOT NULL UNIQUE,
    chamber_id          TEXT REFERENCES chambers(id) ON DELETE RESTRICT,
    is_managed_in_place INTEGER NOT NULL DEFAULT 0 CHECK (is_managed_in_place IN (0, 1)),
    src_dev             INTEGER,
    src_ino             INTEGER,
    agents_md_owned     INTEGER NOT NULL DEFAULT 0 CHECK (agents_md_owned IN (0, 1)),
    archived            INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    intended_running    INTEGER NOT NULL DEFAULT 0 CHECK (intended_running IN (0, 1)),
    source_fingerprint  TEXT,
    phase               TEXT NOT NULL CHECK (phase IN ('prepared', 'imported', 'completed')),
    updated_at          TEXT NOT NULL
);
