-- A slice job can be a draft: uploaded, but waiting to be laid out on the plate (PLAN §15.14).
-- SQLite can't change a CHECK, so the table is rebuilt. Dropping the old one clears the references
-- to it (ON DELETE SET NULL), so those are put back afterwards.
CREATE TABLE slice_jobs_new (
    id                 INTEGER PRIMARY KEY,
    user_id            INTEGER REFERENCES users (id) ON DELETE SET NULL,
    printer_id         INTEGER REFERENCES printers (id) ON DELETE SET NULL,
    model_name         TEXT    NOT NULL,
    model_size         INTEGER NOT NULL,
    status             TEXT    NOT NULL
        CHECK (status IN ('draft', 'queued', 'slicing', 'uploading', 'done', 'failed', 'cancelled')),
    machine_profile_id INTEGER REFERENCES slicer_profiles (id) ON DELETE SET NULL,
    process_id         INTEGER REFERENCES slicer_profiles (id) ON DELETE SET NULL,
    filament_id        INTEGER REFERENCES slicer_profiles (id) ON DELETE SET NULL,
    options_json       TEXT    NOT NULL DEFAULT '{}',
    start_print        INTEGER NOT NULL DEFAULT 0,
    output_name        TEXT,
    est_seconds        INTEGER,
    filament_mm        REAL,
    filament_g         REAL,
    layers             INTEGER,
    gcode_size         INTEGER,
    error              TEXT,
    log_tail           TEXT,
    created_at         INTEGER NOT NULL,
    started_at         INTEGER,
    -- For a draft, when it was made: the retention period counts from here.
    finished_at        INTEGER
);
INSERT INTO slice_jobs_new
SELECT id, user_id, printer_id, model_name, model_size, status, machine_profile_id, process_id,
       filament_id, options_json, start_print, output_name, est_seconds, filament_mm, filament_g,
       layers, gcode_size, error, log_tail, created_at, started_at, finished_at
FROM slice_jobs;

CREATE TABLE calibration_jobs_kept AS
SELECT run_id, test, job_id FROM calibration_run_steps WHERE job_id IS NOT NULL;

DROP TABLE slice_jobs;
ALTER TABLE slice_jobs_new RENAME TO slice_jobs;

UPDATE calibration_run_steps
SET job_id = (SELECT k.job_id FROM calibration_jobs_kept k
              WHERE k.run_id = calibration_run_steps.run_id AND k.test = calibration_run_steps.test)
WHERE EXISTS (SELECT 1 FROM calibration_jobs_kept k
              WHERE k.run_id = calibration_run_steps.run_id AND k.test = calibration_run_steps.test);
DROP TABLE calibration_jobs_kept;

CREATE INDEX slice_jobs_status ON slice_jobs (status, id);
CREATE INDEX slice_jobs_printer ON slice_jobs (printer_id, id);
CREATE INDEX slice_jobs_user ON slice_jobs (user_id, id);
