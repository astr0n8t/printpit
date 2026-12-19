-- The folder under gcodes/ that sliced G-code is uploaded to, per printer ('' = the top level,
-- which is all some touchscreens show). Jobs store the folder chosen at submit.
ALTER TABLE printers ADD COLUMN upload_dir TEXT NOT NULL DEFAULT 'printpit';
