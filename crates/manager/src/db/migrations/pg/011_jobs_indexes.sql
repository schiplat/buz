-- The two unindexed dashboard read paths (mirrors SQLite migration v12):
-- the jobs list / recent rows / trend buckets sort and filter on
-- created_at, and windowed log reads order by (step_order, chunk_index)
-- while the only job index on job_logs was UNIQUE(job_id, chunk_index).
CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at);
CREATE INDEX IF NOT EXISTS idx_job_logs_step
         ON job_logs(job_id, step_order, chunk_index);
