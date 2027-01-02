use crate::driver::{CountingFakeDriver, PermissionPolicy, TurnBudget};
use crate::host::{ProgramHost, SessionResponse, SessionResponsePayload, SessionStep, TurnOutcome};
use crate::limits::ScriptLimits;
use crate::subprocess::{sample_proc_memory, CancellationToken, WorkerExecutable};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::{Arc, RwLock};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatencyDistributionUs {
    pub samples: usize,
    pub min_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
}

impl LatencyDistributionUs {
    pub fn from_samples(mut values: Vec<u64>) -> Self {
        assert!(!values.is_empty(), "samples cannot be empty");
        values.sort_unstable();
        let n = values.len();
        let p50_idx = (n - 1) / 2;
        let p95_idx = ((n - 1) * 95) / 100;
        Self {
            samples: n,
            min_us: values[0],
            p50_us: values[p50_idx],
            p95_us: values[p95_idx],
            max_us: values[n - 1],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryFootprintSample {
    pub quickjs_heap_used_bytes: u64,
    pub proc_vm_rss_kib: Option<u64>,
    pub proc_vm_hwm_kib: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostCostReport {
    pub worker_program: String,
    pub cold_start_total_us: LatencyDistributionUs,
    pub cold_start_quickjs_init_us: LatencyDistributionUs,
    pub cold_start_os_spawn_and_pipe_us: LatencyDistributionUs,
    pub in_turn_resident_ipc_step_us: LatencyDistributionUs,
    pub minimal_worker_memory: MemoryFootprintSample,
    pub retained_1mib_worker_memory: MemoryFootprintSample,
}

/// Collects bounded, low-resource serial measurements of real Worker cold start,
/// in-turn resident IPC roundtrip latency, and QuickJS heap vs OS process RSS.
pub fn measure_bounded_worker_costs(
    executable: WorkerExecutable,
    cold_samples: usize,
    resident_yield_steps: u32,
) -> Result<HostCostReport, String> {
    let cold_n = cold_samples.clamp(3, 30);
    let yield_k = resident_yield_steps.clamp(4, 48);
    let mut limits = ScriptLimits::default();
    limits.max_yield_requests = yield_k.max(64);

    let host = ProgramHost::new(executable.clone(), limits);
    host.publish_candidate(
        r#"
        export function* main(self, input) {
          return { ok: true, echo: input.seq };
        }
        "#,
    )
    .map_err(|e| e.to_string())?;

    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Step"])));
    let mut cold_totals = Vec::with_capacity(cold_n);
    let mut cold_inits = Vec::with_capacity(cold_n);
    let mut cold_spawns = Vec::with_capacity(cold_n);

    // Warm filesystem dentry once, then sample cold child process spawns serially.
    {
        let mut drv = CountingFakeDriver::new();
        let _ = host.run_turn(
            json!({ "seq": 0 }),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut drv,
        )?;
    }

    for i in 0..cold_n {
        let mut drv = CountingFakeDriver::new();
        let out = host.run_turn(
            json!({ "seq": i }),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut drv,
        )?;
        let tel = out.telemetry();
        cold_totals.push(tel.host_total_us);
        cold_inits.push(tel.quickjs_init_us);
        cold_spawns.push(
            tel.host_total_us
                .saturating_sub(tel.quickjs_init_us.saturating_add(tel.cumulative_js_us)),
        );
    }

    // Measure in-turn resident multi-yield IPC roundtrips + live `/proc/<pid>/status` memory.
    host.publish_candidate(
        r#"
        export function* main(self, input) {
          let acc = 0;
          for (let i = 0; i < input.steps; i++) {
            const r = yield self.tool("Step", { i });
            acc += r.delta;
          }
          return acc;
        }
        "#,
    )
    .map_err(|e| e.to_string())?;

    let mut session = host.start_session(
        json!({ "steps": yield_k }),
        Arc::clone(&perms),
        TurnBudget {
            max_total_calls: yield_k + 4,
            ..TurnBudget::default()
        },
        CancellationToken::new(),
    )?;

    let minimal_proc = session
        .worker_pid()
        .map(sample_proc_memory)
        .unwrap_or_default();

    let mut step_rtts = Vec::with_capacity(yield_k as usize);
    for _ in 0..yield_k {
        let SessionStep::Pending(ticket) = session.current_step() else {
            return Err("expected Pending step during resident IPC benchmark".to_string());
        };
        let t0 = Instant::now();
        let _ = session
            .submit_response(SessionResponse {
                execution_id: ticket.execution_id,
                step_seq: ticket.step_seq,
                request_id: ticket.request_id,
                payload: SessionResponsePayload::Value(json!({ "delta": 1 })),
            })
            .map_err(|e| e.to_string())?;
        step_rtts.push(t0.elapsed().as_micros() as u64);
    }

    let minimal_heap = match session.current_step() {
        SessionStep::Finished(TurnOutcome::Completed { telemetry, .. }) => {
            telemetry.peak_quickjs_heap_bytes
        }
        other => {
            return Err(format!(
                "expected Completed after IPC benchmark, got {:?}",
                other
            ))
        }
    };

    // Sample Worker memory with an actual 1 MiB contiguous Uint8Array live on the Generator frame.
    host.publish_candidate(
        r#"
        export function* main(self, _input) {
          const retained = new Uint8Array(1048576);
          retained.fill(7);
          const ack = yield self.tool("Step", { retained_bytes: retained.byteLength });
          return retained[0] + retained[1048575] + ack.ok;
        }
        "#,
    )
    .map_err(|e| e.to_string())?;

    let mut mem_session = host.start_session(
        json!({}),
        Arc::clone(&perms),
        TurnBudget::default(),
        CancellationToken::new(),
    )?;
    let retained_proc = mem_session
        .worker_pid()
        .map(sample_proc_memory)
        .unwrap_or_default();
    let SessionStep::Pending(mem_ticket) = mem_session.current_step() else {
        return Err("expected Pending step in memory sample".to_string());
    };
    let final_step = mem_session
        .submit_response(SessionResponse {
            execution_id: mem_ticket.execution_id,
            step_seq: mem_ticket.step_seq,
            request_id: mem_ticket.request_id,
            payload: SessionResponsePayload::Value(json!({ "ok": 1 })),
        })
        .map_err(|e| e.to_string())?;
    let retained_heap = match final_step {
        SessionStep::Finished(TurnOutcome::Completed { telemetry, .. }) => {
            telemetry.peak_quickjs_heap_bytes
        }
        other => return Err(format!("unexpected memory sample outcome: {:?}", other)),
    };

    Ok(HostCostReport {
        worker_program: executable.program.to_string_lossy().into_owned(),
        cold_start_total_us: LatencyDistributionUs::from_samples(cold_totals),
        cold_start_quickjs_init_us: LatencyDistributionUs::from_samples(cold_inits),
        cold_start_os_spawn_and_pipe_us: LatencyDistributionUs::from_samples(cold_spawns),
        in_turn_resident_ipc_step_us: LatencyDistributionUs::from_samples(step_rtts),
        minimal_worker_memory: MemoryFootprintSample {
            quickjs_heap_used_bytes: minimal_heap,
            proc_vm_rss_kib: minimal_proc.vm_rss_kib,
            proc_vm_hwm_kib: minimal_proc.vm_hwm_kib,
        },
        retained_1mib_worker_memory: MemoryFootprintSample {
            quickjs_heap_used_bytes: retained_heap,
            proc_vm_rss_kib: retained_proc.vm_rss_kib,
            proc_vm_hwm_kib: retained_proc.vm_hwm_kib,
        },
    })
}
