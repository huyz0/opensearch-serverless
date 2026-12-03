//! The guard a background task holds, and how scheduled runs register.

use std::sync::Arc;

use oss_rest::RestError;

use super::Tasks;

/// Records a task as failed when its thread ends without a result, even by
/// a panic, so its slot is never lost.
pub(in crate::by_query) struct Slot {
    tasks: Arc<Tasks>,
    id: u64,
    now: fn() -> u64,
    done: bool,
}

impl Slot {
    pub(in crate::by_query) fn new(tasks: Arc<Tasks>, id: u64, now: fn() -> u64) -> Self {
        Self {
            tasks,
            id,
            now,
            done: false,
        }
    }

    pub(in crate::by_query) fn finish(mut self, result: Result<String, RestError>) {
        self.done = true;
        self.tasks.finish(self.id, result, (self.now)());
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.done {
            self.tasks.finish(
                self.id,
                Err(RestError::simple(500, "the task ended without a result")),
                (self.now)(),
            );
        }
    }
}

/// Scheduled runs register here, so `/_tasks` lists and cancels them.
impl crate::job_loop::RunTasks for Arc<Tasks> {
    fn begin(&self, kind: &str, description: &str) -> Option<crate::job_loop::RunTask> {
        self.begin_action(&format!("cluster:scheduled/{kind}"), description, None)
    }

    fn begin_action(
        &self,
        action: &str,
        description: &str,
        owner: Option<&str>,
    ) -> Option<crate::job_loop::RunTask> {
        let (id, cancel) = self
            .start_scheduled(action, description, owner, crate::by_query::now_millis())
            .ok()?;
        let tasks = Arc::clone(self);
        Some(crate::job_loop::RunTask::new(cancel, move || {
            tasks.finish_scheduled(id);
        }))
    }
}
