-- The image last seen for a container source, and the one the owner was last
-- told about (or deliberately not told). Where the two ids differ an update
-- notification is pending, which so survives a hub restart.
ALTER TABLE sources ADD COLUMN image_ref TEXT;
ALTER TABLE sources ADD COLUMN image_id TEXT;
ALTER TABLE sources ADD COLUMN image_version TEXT;
ALTER TABLE sources ADD COLUMN image_changed_ms INTEGER;
ALTER TABLE sources ADD COLUMN notified_image_ref TEXT;
ALTER TABLE sources ADD COLUMN notified_image_id TEXT;
ALTER TABLE sources ADD COLUMN notified_image_version TEXT;
CREATE INDEX sources_pending ON sources(host_id) WHERE image_id <> notified_image_id;
