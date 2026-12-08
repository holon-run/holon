//! The HTTP active list returns canonical records, separate from display summaries.
use super::*;

pub struct ActiveTaskRecordsRead {
    pub records: Vec<TaskRecord>,
    _selected: CapturedTasks,
}

impl RuntimeHandle {
    pub async fn active_task_records_read(&self, limit: usize) -> Result<ActiveTaskRecordsRead> {
        let tasks = self.capture_task_read(&active_task_request()).await?.tasks;
        // Original SQL active predicate and millis/created/ID ordering, before limit.
        let mut selected = active_task_records(&tasks)?;
        selected.truncate(limit);
        let records = selected.into_iter().cloned().collect();
        Ok(ActiveTaskRecordsRead {
            records,
            _selected: tasks,
        })
    }
}
