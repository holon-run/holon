//! Named accepted Timer-writer preparation; routing afterwards is pure.
use super::*;
use crate::runtime::{
    resident_scheduling::{
        SchedulingCaptureRequest, SchedulingFamily, SchedulingKey, SchedulingReadError,
    },
    timer_mutation_reads::TimerMutationRead,
};
impl RuntimeMutation {
    fn timer_read_request(&self, timer_id: &str) -> SchedulingCaptureRequest {
        SchedulingCaptureRequest {
            include_live: true,
            history_limit: 0,
            required_keys: std::collections::BTreeSet::from([SchedulingKey::new(
                SchedulingFamily::Timer,
                timer_id,
            )]),
        }
    }
    fn capture_timer_route_from_request(
        &self,
        request: &SchedulingCaptureRequest,
        timer_id: &str,
        previous: Option<&crate::types::TimerRecord>,
        include_work: bool,
    ) -> Result<Option<TimerMutationRead>> {
        let root = self.capture_published_root()?;
        let selected = root
            .scheduling
            .as_ref()
            .ok_or(SchedulingReadError::IncompleteLive)?
            .capture(request)?;
        let work = if include_work {
            Some(
                root.work
                    .as_ref()
                    .ok_or(super::super::resident_work::WorkReadError::IncompleteLive)?
                    .capture(&super::super::work_reads::live_work_request())?,
            )
        } else {
            None
        };
        TimerMutationRead::from_selected(&selected, work.as_ref(), timer_id, previous)
    }
    /// Original ACK/no-op continuation reads only the now-published view.
    pub(in crate::runtime) fn capture_timer_mutation_read(
        &self,
        timer_id: &str,
        previous: Option<&crate::types::TimerRecord>,
        include_work: bool,
    ) -> Result<Option<TimerMutationRead>> {
        let request = self.timer_read_request(timer_id);
        self.capture_timer_route_from_request(&request, timer_id, previous, include_work)
    }
    #[inline(never)]
    pub(in crate::runtime) fn prepare_timer_mutation_read<'a>(
        &'a mut self,
        timer_id: &'a str,
        previous: Option<&'a crate::types::TimerRecord>,
        include_work: bool,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<Option<TimerMutationRead>>> + Send + 'a>,
    > {
        Box::pin(self.prepare_timer_mutation_read_inner(timer_id, previous, include_work))
    }
    async fn prepare_timer_mutation_read_inner(
        &mut self,
        timer_id: &str,
        previous: Option<&crate::types::TimerRecord>,
        include_work: bool,
    ) -> Result<Option<TimerMutationRead>> {
        let request = self.timer_read_request(timer_id);
        // This is the accepted original mutation boundary, never an ordinary
        // lookup fallback; fixed/current qualification remains mandatory.
        match self.capture_scheduling_read(&request) {
            Ok(_) => {}
            Err(error) if error.downcast_ref::<SchedulingReadError>().is_some() => {
                self.prepare_owner_scheduling_only_request(&request).await?;
            }
            Err(error) => return Err(error),
        }
        if include_work {
            self.prepare_owner_work_request(&super::super::work_reads::live_work_request())
                .await?;
        }
        self.capture_timer_route_from_request(&request, timer_id, previous, include_work)
    }
}
