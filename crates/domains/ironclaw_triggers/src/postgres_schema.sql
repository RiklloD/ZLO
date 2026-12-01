CREATE TABLE IF NOT EXISTS trigger_records (
    trigger_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    creator_user_id TEXT NOT NULL,
    agent_id TEXT,
    project_id TEXT,
    name TEXT NOT NULL,
    source TEXT NOT NULL,
    schedule_expression TEXT NOT NULL,
    schedule_timezone TEXT NOT NULL DEFAULT 'UTC',
    schedule_kind TEXT NOT NULL DEFAULT 'cron',
    prompt TEXT NOT NULL,
    state TEXT NOT NULL,
    next_run_at TEXT NOT NULL,
    last_run_at TEXT,
    last_fired_slot TEXT,
    last_status TEXT,
    active_fire_slot TEXT,
    active_run_ref TEXT,
    created_at TEXT NOT NULL,
    schedule_at TEXT,
    delivery_target TEXT,
    execution_spec_json TEXT,
    computer_use_reads_json TEXT,
    PRIMARY KEY (tenant_id, trigger_id)
);

ALTER TABLE trigger_records ADD COLUMN IF NOT EXISTS schedule_timezone TEXT NOT NULL DEFAULT 'UTC';
ALTER TABLE trigger_records ADD COLUMN IF NOT EXISTS schedule_kind TEXT NOT NULL DEFAULT 'cron';
ALTER TABLE trigger_records ADD COLUMN IF NOT EXISTS schedule_at TEXT;
ALTER TABLE trigger_records ADD COLUMN IF NOT EXISTS delivery_target TEXT;
ALTER TABLE trigger_records ADD COLUMN IF NOT EXISTS execution_spec_json TEXT;
ALTER TABLE trigger_records ADD COLUMN IF NOT EXISTS computer_use_reads_json TEXT;
-- Completion is derived from the schedule (Once / exhausted cron); the legacy
-- completion_policy column is no longer written and is dropped so inserts that
-- omit it do not violate its NOT NULL constraint on pre-rework tables.
-- completion_policy was only ever an interim (branch-only) column — it never
-- shipped, so this is dev-database cleanup, not a production migration.
ALTER TABLE trigger_records DROP COLUMN IF EXISTS completion_policy;

CREATE INDEX IF NOT EXISTS trigger_records_state_next_run_at_idx
    ON trigger_records (state, next_run_at, tenant_id, trigger_id);

CREATE INDEX IF NOT EXISTS trigger_records_tenant_created_at_idx
    ON trigger_records (tenant_id, created_at, trigger_id);

CREATE INDEX IF NOT EXISTS trigger_records_scoped_list_idx
    ON trigger_records (tenant_id, creator_user_id, agent_id, project_id, created_at, trigger_id);

CREATE INDEX IF NOT EXISTS trigger_records_active_fire_slot_idx
    ON trigger_records (active_fire_slot, tenant_id, trigger_id)
    WHERE active_fire_slot IS NOT NULL;

CREATE TABLE IF NOT EXISTS trigger_run_history (
    tenant_id TEXT NOT NULL,
    trigger_id TEXT NOT NULL,
    fire_slot TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'schedule',
    run_id TEXT,
    thread_id TEXT NOT NULL,
    status TEXT NOT NULL,
    submitted_at TEXT NOT NULL,
    completed_at TEXT,
    PRIMARY KEY (tenant_id, trigger_id, fire_slot, source)
);

ALTER TABLE trigger_run_history ADD COLUMN IF NOT EXISTS source TEXT NOT NULL DEFAULT 'schedule';

DO $migration$
DECLARE
    legacy_primary_key_name TEXT;
BEGIN
    SELECT constraint_row.conname
      INTO legacy_primary_key_name
      FROM pg_constraint constraint_row
     WHERE constraint_row.conrelid = 'trigger_run_history'::regclass
       AND constraint_row.contype = 'p'
       AND pg_get_constraintdef(constraint_row.oid) NOT LIKE '%source%';
    IF legacy_primary_key_name IS NOT NULL THEN
        EXECUTE format(
            'ALTER TABLE trigger_run_history DROP CONSTRAINT %I',
            legacy_primary_key_name
        );
        ALTER TABLE trigger_run_history
            ADD PRIMARY KEY (tenant_id, trigger_id, fire_slot, source);
    END IF;
END
$migration$;

CREATE INDEX IF NOT EXISTS trigger_run_history_trigger_fire_slot_idx
    ON trigger_run_history (tenant_id, trigger_id, fire_slot DESC);

-- Index supporting find_trigger_run_by_thread_id.
-- thread_id is nullable; WHERE tenant_id = $1 AND thread_id = $2
-- naturally skips NULL rows so no partial-index condition is needed.
CREATE INDEX IF NOT EXISTS trigger_run_history_tenant_thread_id_idx
    ON trigger_run_history (tenant_id, thread_id);

ALTER TABLE trigger_run_history ALTER COLUMN thread_id DROP NOT NULL;
