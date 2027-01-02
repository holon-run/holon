use crate::protocol::{RecoverableErrorKind, RecoverableErrorPayload, ScriptRequest};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

/// Whether a tool invocation is read-only or may mutate state (preventing blind fallback/retry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideEffectClass {
    ReadOnly,
    Mutating,
}

/// Live permission policy consulted by the parent host on EVERY `yield` request before dispatch.
///
/// Kept behind `Arc<RwLock<PermissionPolicy>>` so tests and callers can revoke permissions
/// mid-turn and verify immediate non-catchable termination.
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

    pub fn authorize(&self, request: &ScriptRequest) -> Result<(), String> {
        match request {
            ScriptRequest::Think { .. } => {
                if self.allow_think {
                    Ok(())
                } else {
                    Err("think capability is not permitted or has been revoked".to_string())
                }
            }
            ScriptRequest::Tool { name, .. } => {
                if self.allowed_tools.contains(name) {
                    Ok(())
                } else {
                    Err(format!(
                        "tool '{}' is not permitted or has been revoked",
                        name
                    ))
                }
            }
        }
    }
}

/// Shared per-turn call & cost budget enforced across both `think` and `tool` requests.
///
/// Never resets across `yield` or JS `try/catch`.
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
    ) -> Result<(), String> {
        let next_total = usage.total_calls.saturating_add(1);
        if next_total > self.max_total_calls {
            return Err(format!(
                "shared turn call budget exhausted ({}/{})",
                usage.total_calls, self.max_total_calls
            ));
        }

        match req {
            ScriptRequest::Think { .. } => {
                let next_think = usage.think_calls.saturating_add(1);
                if let Some(max_t) = self.max_think_calls {
                    if next_think > max_t {
                        return Err(format!(
                            "think call budget exhausted ({}/{})",
                            usage.think_calls, max_t
                        ));
                    }
                }
                let next_cost = usage.cost_units.saturating_add(self.think_cost_units);
                if let Some(max_c) = self.max_cost_units {
                    if next_cost > max_c {
                        return Err(format!(
                            "shared turn cost budget exhausted ({} + {} > {})",
                            usage.cost_units, self.think_cost_units, max_c
                        ));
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
                        return Err(format!(
                            "tool call budget exhausted ({}/{})",
                            usage.tool_calls, max_tl
                        ));
                    }
                }
                let next_cost = usage.cost_units.saturating_add(self.tool_cost_units);
                if let Some(max_c) = self.max_cost_units {
                    if next_cost > max_c {
                        return Err(format!(
                            "shared turn cost budget exhausted ({} + {} > {})",
                            usage.cost_units, self.tool_cost_units, max_c
                        ));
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

/// Outcome returned by a `TurnDriver` for a single validated & authorized request.
#[derive(Debug, Clone)]
pub enum DriverDispatchOutcome {
    /// Normal value returned via `gen.next(value)`.
    Resolve(Value),
    /// Recoverable tool/model error injected via `gen.throw(error)` (catchable in JS).
    RecoverableError(RecoverableErrorPayload),
    /// Non-catchable failure where an external write may or may not have taken effect.
    /// The host immediately terminates execution without retry or fallback.
    UncertainWriteOutcome { detail: String },
}

pub trait TurnDriver {
    fn dispatch(
        &mut self,
        execution_id: &str,
        step_seq: u32,
        request: &ScriptRequest,
    ) -> DriverDispatchOutcome;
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

/// Counting simulated `think` and `tool` driver for deterministic verification & fault injection.
pub struct CountingFakeDriver {
    think_calls: usize,
    tool_calls: usize,
    calls_by_tool: BTreeMap<String, usize>,
    call_log: Vec<RecordedDriverCall>,
    think_queue: VecDeque<FakeStepRule>,
    tool_queues: BTreeMap<String, VecDeque<FakeStepRule>>,
    custom_handler: Option<ScriptedHandler>,
}

pub struct FakeStepRule {
    pub delay: Duration,
    pub side_hook: Option<Box<dyn FnOnce() + Send>>,
    pub outcome: DriverDispatchOutcome,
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
    fn dispatch(
        &mut self,
        execution_id: &str,
        step_seq: u32,
        request: &ScriptRequest,
    ) -> DriverDispatchOutcome {
        match request {
            ScriptRequest::Think { .. } => {
                self.think_calls += 1;
                self.call_log.push(RecordedDriverCall {
                    execution_id: execution_id.to_string(),
                    step_seq,
                    kind: RecordedCallKind::Think,
                });
                if let Some(rule) = self.think_queue.pop_front() {
                    if !rule.delay.is_zero() {
                        thread::sleep(rule.delay);
                    }
                    if let Some(hook) = rule.side_hook {
                        hook();
                    }
                    return rule.outcome;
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
                        if !rule.delay.is_zero() {
                            thread::sleep(rule.delay);
                        }
                        if let Some(hook) = rule.side_hook {
                            hook();
                        }
                        return rule.outcome;
                    }
                }
            }
        }

        if let Some(ref mut handler) = self.custom_handler {
            return handler(execution_id, step_seq, request);
        }

        DriverDispatchOutcome::RecoverableError(RecoverableErrorPayload {
            kind: match request {
                ScriptRequest::Think { .. } => RecoverableErrorKind::RecoverableModelError,
                ScriptRequest::Tool { .. } => RecoverableErrorKind::ToolBusinessError,
            },
            code: "UNCONFIGURED_FAKE_STEP".to_string(),
            message: "no scripted fake response remaining for request".to_string(),
            retryable: false,
        })
    }
}

pub type SharedPermissions = Arc<RwLock<PermissionPolicy>>;
