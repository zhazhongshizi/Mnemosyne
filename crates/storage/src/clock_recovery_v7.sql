ALTER TABLE security_clock ADD COLUMN write_generation INTEGER NOT NULL DEFAULT 0
    CHECK(write_generation BETWEEN 0 AND 9007199254740991);

CREATE TABLE clock_recovery_events (
    write_generation INTEGER PRIMARY KEY CHECK(write_generation BETWEEN 1 AND 9007199254740991),
    recovery_id TEXT NOT NULL UNIQUE,
    admin_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL DEFAULT 'admin' CHECK(actor_kind = 'admin'),
    previous_floor_ms INTEGER NOT NULL CHECK(previous_floor_ms > 0),
    accepted_wall_ms INTEGER NOT NULL CHECK(accepted_wall_ms > previous_floor_ms),
    revoked_agents INTEGER NOT NULL CHECK(revoked_agents >= 0),
    quarantined_receipts INTEGER NOT NULL CHECK(quarantined_receipts >= 0),
    extended_blocks INTEGER NOT NULL CHECK(extended_blocks >= 0),
    FOREIGN KEY (admin_id, actor_kind) REFERENCES identity_principals(principal_id, kind)
) STRICT;
