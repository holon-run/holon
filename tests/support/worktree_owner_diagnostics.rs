use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Layer;

const MAX_EVENTS: usize = 32;

#[derive(Clone, Default)]
struct OwnerEvents(Arc<Mutex<VecDeque<String>>>);

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for OwnerEvents {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        #[derive(Default)]
        struct Fields(String);
        impl Visit for Fields {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(self.0, "{}={value:?} ", field.name());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut events = self.0.lock().unwrap();
        if events.len() == MAX_EVENTS {
            events.pop_front();
        }
        events.push_back(fields.0);
    }
}

pub struct FailureTrace {
    scenario: &'static str,
    stage: &'static str,
    task_ids: Vec<(usize, String)>,
    events: OwnerEvents,
    passed: bool,
}

impl FailureTrace {
    pub fn install(scenario: &'static str) -> Self {
        let events = OwnerEvents::default();
        // Each WT test is a separate integration binary. A process-local
        // subscriber also sees events from the test Host's spawned workers.
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(
            events.clone().with_filter(filter_fn(|metadata| {
                metadata.target() == "holon::mutation_owner"
            })),
        ))
        .expect("install worktree owner diagnostic subscriber");
        Self {
            scenario,
            stage: "setup",
            task_ids: Vec::new(),
            events,
            passed: false,
        }
    }

    pub fn stage(&mut self, stage: &'static str) {
        self.stage = stage;
    }

    pub fn task(&mut self, ordinal: usize, task_id: &str) {
        self.task_ids.push((ordinal, task_id.to_owned()));
    }

    pub fn pass(mut self) {
        self.passed = true;
    }
}

impl Drop for FailureTrace {
    fn drop(&mut self) {
        if self.passed {
            return;
        }
        eprintln!(
            "{} stage={} scheduled_task_ids={:?} (ordinal, task ID)",
            self.scenario, self.stage, self.task_ids
        );
        if let Ok(events) = self.events.0.lock() {
            eprintln!("recent owner diagnostic events ({}):", events.len());
            for event in events.iter() {
                eprintln!("  {event}");
            }
        }
    }
}
