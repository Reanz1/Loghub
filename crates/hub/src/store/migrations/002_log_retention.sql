-- Schema version 2. Index for the age-based log retention task, which
-- deletes `log_lines` by `ts_ms`. `metric_samples` stays for phase 2 but is
-- no longer written.
CREATE INDEX idx_log_lines_ts ON log_lines (ts_ms);
