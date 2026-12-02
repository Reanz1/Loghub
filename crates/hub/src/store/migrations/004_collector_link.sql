ALTER TABLE collectors ADD COLUMN dial_addr TEXT;
ALTER TABLE collectors ADD COLUMN peer_fingerprint TEXT;
CREATE UNIQUE INDEX collectors_dial_addr ON collectors(dial_addr) WHERE dial_addr IS NOT NULL;
