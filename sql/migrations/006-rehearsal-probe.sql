-- THROWAWAY, never merged: a migration for #15's rehearsal tests of rollback
-- and restore (T6 to T9, T11, T12).
CREATE TABLE meta.rehearsal_probe (
    noted_at TIMESTAMPTZ NOT NULL
);
