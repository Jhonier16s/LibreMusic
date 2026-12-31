ALTER TABLE downloads ADD COLUMN temporary INTEGER NOT NULL DEFAULT 0 CHECK (temporary IN (0,1));
CREATE UNIQUE INDEX one_listen_session ON downloads(temporary)
    WHERE temporary = 1 AND state <> 'failed';
