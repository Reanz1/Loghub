-- The image last seen for a container source; a changed id is an update.
ALTER TABLE sources ADD COLUMN image_ref TEXT;
ALTER TABLE sources ADD COLUMN image_id TEXT;
ALTER TABLE sources ADD COLUMN image_version TEXT;
