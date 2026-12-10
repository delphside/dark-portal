-- THROWAWAY, never merged: fails on purpose, for #15's T9.
CREATE TABLE meta.rehearsal_probe_bad (noted_at TIMESTAMPTZ NOT NULL);
SELECT * FROM meta.no_such_table;
