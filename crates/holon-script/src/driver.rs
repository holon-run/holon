use crate::protocol::{RecoverableErrorKind, RecoverableErrorPayload, ScriptRequest};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// Whether a tool invocation is read-only or may mutate state (preventing blind fallback/retry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideEffectClass {
    ReadOnly,
    Mutating,
}

/// Controlled target category for permission diagnostics (never echoes untrusted tool names).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionTarget {
    Think,
    Tool,
}

/// Controlled category for budget exhaustion diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetLimitKind {
    TotalCalls,
    ThinkCalls,
    ToolCalls,
    CostUnits,
}

/// Live permission policy consulted by the parent host at dispatch AND before reinjection/settlement.
#[derive(Debug, Clone)]
pub struct PermissionPolicy {
    pub allow_think: bool,
    pub allowed_tools: BTreeSet<String>,
    pub tool_side_effects: BTreeMap<String, SideEffectClass>,
}

impl Default for PermissionPolicy {
    fn default() -> Self {
        Self {
            allow_think: true,
            allowed_tools: BTreeSet::new(),
            tool_side_effects: BTreeMap::new(),
        }
    }
}

impl PermissionPolicy {
    pub fn allow_all_tools<I, S>(tools: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allow_think: true,
            allowed_tools: tools.into_iter().map(Into::into).collect(),
            tool_side_effects: BTreeMap::new(),
        }
    }

    pub fn with_mutating_tool(mut self, name: impl Into<String>) -> Self {
        let n = name.into();
        self.allowed_tools.insert(n.clone());
        self.tool_side_effects.insert(n, SideEffectClass::Mutating);
        self
    }

    pub fn side_effect_of(&self, request: &ScriptRequest) -> SideEffectClass {
        match request {
            ScriptRequest::Think { .. } => SideEffectClass::ReadOnly,
            ScriptRequest::Tool { name, .. } => self
                .tool_side_effects
                .get(name)
                .copied()
                .unwrap_or(SideEffectClass::ReadOnly),
        }
    }

    /// Atomically evaluates permission AND determines side-effect classification on the same snapshot.
    pub fn authorize_and_classify(
        &self,
        request: &ScriptRequest,
    ) -> Result<SideEffectClass, PermissionTarget> {
        self.authorize(request)?;
        Ok(self.side_effect_of(request))
    }

    pub fn authorize(&self, request: &ScriptRequest) -> Result<(), PermissionTarget> {
        match request {
            ScriptRequest::Think { .. } => {
                if self.allow_think {
                    Ok(())
                } else {
                    Err(PermissionTarget::Think)
                }
            }
            ScriptRequest::Tool { name, .. } => {
                if self.allowed_tools.contains(name) {
                    Ok(())
                } else {
                    Err(PermissionTarget::Tool)
                }
            }
        }
    }
}

/// Shared per-turn call & cost budget enforced across both `think` and `tool` requests.
#[derive(Debug, Clone)]
pub struct TurnBudget {
    pub max_total_calls: u32,
    pub max_think_calls: Option<u32>,
    pub max_tool_calls: Option<u32>,
    pub max_cost_units: Option<u32>,
    pub think_cost_units: u32,
    pub tool_cost_units: u32,
}

impl Default for TurnBudget {
    fn default() -> Self {
        Self {
            max_total_calls: 64,
            max_think_calls: None,
            max_tool_calls: None,
            max_cost_units: None,
            think_cost_units: 1,
            tool_cost_units: 1,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BudgetConsumption {
    pub total_calls: u32,
    pub think_calls: u32,
    pub tool_calls: u32,
    pub cost_units: u32,
}

impl TurnBudget {
    pub fn try_consume(
        &self,
        usage: &mut BudgetConsumption,
        req: &ScriptRequest,
    ) -> Result<(), BudgetLimitKind> {
        let next_total = usage.total_calls.saturating_add(1);
        if next_total > self.max_total_calls {
            return Err(BudgetLimitKind::TotalCalls);
        }

        match req {
            ScriptRequest::Think { .. } => {
                let next_think = usage.think_calls.saturating_add(1);
                if let Some(max_t) = self.max_think_calls {
                    if next_think > max_t {
                        return Err(BudgetLimitKind::ThinkCalls);
                    }
                }
                let next_cost = usage.cost_units.saturating_add(self.think_cost_units);
                if let Some(max_c) = self.max_cost_units {
                    if next_cost > max_c {
                        return Err(BudgetLimitKind::CostUnits);
                    }
                }
                usage.total_calls = next_total;
                usage.think_calls = next_think;
                usage.cost_units = next_cost;
            }
            ScriptRequest::Tool { .. } => {
                let next_tool = usage.tool_calls.saturating_add(1);
                if let Some(max_tl) = self.max_tool_calls {
                    if next_tool > max_tl {
                        return Err(BudgetLimitKind::ToolCalls);
                    }
                }
                let next_cost = usage.cost_units.saturating_add(self.tool_cost_units);
                if let Some(max_c) = self.max_cost_units {
                    if next_cost > max_c {
                        return Err(BudgetLimitKind::CostUnits);
                    }
                }
                usage.total_calls = next_total;
                usage.tool_calls = next_tool;
                usage.cost_units = next_cost;
            }
        }
        Ok(())
    }
}

/// Outcome produced by a `TurnDriver` for a single validated & authorized request.
#[derive(Debug, Clone)]
pub enum DriverDispatchOutcome {
    /// Normal value returned via `gen.next(value)`.
    Resolve(Value),
    /// Recoverable tool/model error injected via `gen.throw(error)` (catchable in JS).
    RecoverableError(RecoverableErrorPayload),
    /// Non-catchable failure where an external write may or may not have taken effect.
    /// The host immediately terminates execution without retry and forbids fallback.
    UncertainWriteOutcome { detail: String },
}

/// Non-blocking handle for an in-flight driver call whose wait deadline, cancellation,
/// and live permission revocation are controlled directly by the parent host without leaked threads.
pub trait PendingDriverCall: Send {
    fn poll(&mut self, elapsed: Duration) -> Option<DriverDispatchOutcome>;

    fn abort(&mut self) {}
}

pub enum DriverSubmission {
    Ready(DriverDispatchOutcome),
    Pending(Box<dyn PendingDriverCall>),
}

pub trait TurnDriver {
    /// Non-blocking submission entrypoint allowing the host to enforce exact wait timeouts,
    /// mid-wait cancellation, and mid-wait permission revocation.
    fn submit(
        &mut self,
        execution_id: &str,
        step_seq: u32,
        request: &ScriptRequest,
    ) -> DriverSubmission {
        DriverSubmission::Ready(self.dispatch(execution_id, step_seq, request))
    }

    /// Immediate synchronous convenience entrypoint for drivers that return `Ready` directly.
    fn dispatch(
        &mut self,
        _execution_id: &str,
        _step_seq: u32,
        request: &ScriptRequest,
    ) -> DriverDispatchOutcome {
        DriverDispatchOutcome::RecoverableError(RecoverableErrorPayload {
            kind: match request {
                ScriptRequest::Think { .. } => RecoverableErrorKind::RecoverableModelError,
                ScriptRequest::Tool { .. } => RecoverableErrorKind::ToolBusinessError,
            },
            code: "UNIMPLEMENTED_DRIVER".to_string(),
            message: "driver neither implemented submit nor dispatch".to_string(),
            retryable: false,
        })
    }
}

/// Sanitized call trace entry recorded by `CountingFakeDriver` (omits raw prompt/secret payloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDriverCall {
    pub execution_id: String,
    pub step_seq: u32,
    pub kind: RecordedCallKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedCallKind {
    Think,
    Tool { name: String },
}

pub type ScriptedHandler =
    Box<dyn FnMut(&str, u32, &ScriptRequest) -> DriverDispatchOutcome + Send>;

pub struct FakeStepRule {
    pub delay: Duration,
    pub side_hook: Option<Box<dyn FnOnce() + Send>>,
    pub outcome: DriverDispatchOutcome,
}

struct DelayedFakeStep {
    ready_after: Duration,
    side_hook: Option<Box<dyn FnOnce() + Send>>,
    outcome: Option<DriverDispatchOutcome>,
}

impl PendingDriverCall for DelayedFakeStep {
    fn poll(&mut self, elapsed: Duration) -> Option<DriverDispatchOutcome> {
        if elapsed < self.ready_after {
            return None;
        }
        let out = self.outcome.take()?;
        if let Some(hook) = self.side_hook.take() {
            hook();
        }
        Some(out)
    }

    fn abort(&mut self) {
        self.outcome = None;
        self.side_hook = None;
    }
}

impl FakeStepRule {
    fn into_submission(self) -> DriverSubmission {
        if self.delay.is_zero() {
            if let Some(hook) = self.side_hook {
                hook();
            }
            DriverSubmission::Ready(self.outcome)
        } else {
            DriverSubmission::Pending(Box::new(DelayedFakeStep {
                ready_after: self.delay,
                side_hook: self.side_hook,
                outcome: Some(self.outcome),
            }))
        }
    }
}

/// Counting simulated `think` and `tool` driver for deterministic verification & fault injection.
///
/// Delayed rules return `DriverSubmission::Pending` without sleeping or spawning threads,
/// allowing the host to enforce exact wait timeouts and immediate cancellation.
pub struct CountingFakeDriver {
    think_calls: usize,
    tool_calls: usize,
    calls_by_tool: BTreeMap<String, usize>,
    call_log: Vec<RecordedDriverCall>,
    think_queue: VecDeque<FakeStepRule>,
    tool_queues: BTreeMap<String, VecDeque<FakeStepRule>>,
    custom_handler: Option<ScriptedHandler>,
}

impl Default for CountingFakeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl CountingFakeDriver {
    pub fn new() -> Self {
        Self {
            think_calls: 0,
            tool_calls: 0,
            calls_by_tool: BTreeMap::new(),
            call_log: Vec::new(),
            think_queue: VecDeque::new(),
            tool_queues: BTreeMap::new(),
            custom_handler: None,
        }
    }

    pub fn with_handler<F>(mut self, f: F) -> Self
    where
        F: FnMut(&str, u32, &ScriptRequest) -> DriverDispatchOutcome + Send + 'static,
    {
        self.custom_handler = Some(Box::new(f));
        self
    }

    pub fn push_think_value(&mut self, val: Value) {
        self.think_queue.push_back(FakeStepRule {
            delay: Duration::ZERO,
            side_hook: None,
            outcome: DriverDispatchOutcome::Resolve(val),
        });
    }

    pub fn push_think_rule(&mut self, rule: FakeStepRule) {
        self.think_queue.push_back(rule);
    }

    pub fn push_tool_value(&mut self, tool_name: impl Into<String>, val: Value) {
        self.push_tool_rule(
            tool_name,
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(val),
            },
        );
    }

    pub fn push_tool_recoverable_error(
        &mut self,
        tool_name: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.push_tool_rule(
            tool_name,
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: None,
                outcome: DriverDispatchOutcome::RecoverableError(RecoverableErrorPayload {
                    kind: RecoverableErrorKind::ToolBusinessError,
                    code: code.into(),
                    message: message.into(),
                    retryable: true,
                }),
            },
        );
    }

    pub fn push_think_recoverable_error(
        &mut self,
        code: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.think_queue.push_back(FakeStepRule {
            delay: Duration::ZERO,
            side_hook: None,
            outcome: DriverDispatchOutcome::RecoverableError(RecoverableErrorPayload {
                kind: RecoverableErrorKind::RecoverableModelError,
                code: code.into(),
                message: message.into(),
                retryable: true,
            }),
        });
    }

    pub fn push_tool_rule(&mut self, tool_name: impl Into<String>, rule: FakeStepRule) {
        self.tool_queues
            .entry(tool_name.into())
            .or_default()
            .push_back(rule);
    }

    pub fn think_calls(&self) -> usize {
        self.think_calls
    }

    pub fn tool_calls(&self) -> usize {
        self.tool_calls
    }

    pub fn total_calls(&self) -> usize {
        self.think_calls + self.tool_calls
    }

    pub fn tool_call_count(&self, name: &str) -> usize {
        self.calls_by_tool.get(name).copied().unwrap_or(0)
    }

    pub fn call_log(&self) -> &[RecordedDriverCall] {
        &self.call_log
    }
}

impl TurnDriver for CountingFakeDriver {
    fn submit(
        &mut self,
        execution_id: &str,
        step_seq: u32,
        request: &ScriptRequest,
    ) -> DriverSubmission {
        match request {
            ScriptRequest::Think { .. } => {
                self.think_calls += 1;
                self.call_log.push(RecordedDriverCall {
                    execution_id: execution_id.to_string(),
                    step_seq,
                    kind: RecordedCallKind::Think,
                });
                if let Some(rule) = self.think_queue.pop_front() {
                    return rule.into_submission();
                }
            }
            ScriptRequest::Tool { name, .. } => {
                self.tool_calls += 1;
                *self.calls_by_tool.entry(name.clone()).or_insert(0) += 1;
                self.call_log.push(RecordedDriverCall {
                    execution_id: execution_id.to_string(),
                    step_seq,
                    kind: RecordedCallKind::Tool { name: name.clone() },
                });
                if let Some(q) = self.tool_queues.get_mut(name) {
                    if let Some(rule) = q.pop_front() {
                        return rule.into_submission();
                    }
                }
            }
        }

        if let Some(ref mut handler) = self.custom_handler {
            return DriverSubmission::Ready(handler(execution_id, step_seq, request));
        }

        DriverSubmission::Ready(DriverDispatchOutcome::RecoverableError(
            RecoverableErrorPayload {
                kind: match request {
                    ScriptRequest::Think { .. } => RecoverableErrorKind::RecoverableModelError,
                    ScriptRequest::Tool { .. } => RecoverableErrorKind::ToolBusinessError,
                },
                code: "UNCONFIGURED_FAKE_STEP".to_string(),
                message: "no scripted fake response remaining for request".to_string(),
                retryable: false,
            },
        ))
    }
}

pub type SharedPermissions = Arc<RwLock<PermissionPolicy>>;
