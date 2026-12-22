-- Private per-visitor voice call history (migration 2).
-- Scoped strictly to (chamber_id, token_id) so Discuss visitors can review
-- their own past call summaries and transcripts without exposing them to
-- other visitors, Owners/Collaborators, or the background coding agent.

CREATE TABLE visitor_calls (
    id            TEXT NOT NULL PRIMARY KEY,
    chamber_id    TEXT NOT NULL REFERENCES chambers(id) ON DELETE CASCADE,
    token_id      TEXT NOT NULL REFERENCES tokens(id) ON DELETE CASCADE,
    caller_name   TEXT NOT NULL,
    started_at    TEXT NOT NULL,
    duration_secs INTEGER NOT NULL DEFAULT 0 CHECK (duration_secs >= 0),
    summary_body  TEXT NOT NULL,
    transcript    TEXT NOT NULL,
    created_at    TEXT NOT NULL
);
CREATE INDEX idx_visitor_calls_scope
    ON visitor_calls(chamber_id, token_id, created_at DESC, id DESC);
