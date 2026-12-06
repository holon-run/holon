---
title: "3.27x Faster Local Coding Agents: Benchmarking Qwen4-35B-A3B and llama.cpp with Controlled Attribution"
summary: "Following up on our Apple M5 Pro 64GB local multi-turn coding agent benchmark, we tested Qwen4-35B-A3B with llama.cpp across the same 8 real-repository tasks: 22/24 (91.7%) across three cold starts on M5 Pro, cutting total runtime from ~50 minutes to ~15 minutes (3.27x) versus Qwen3.8-27B on the same engine. We separate serving-stack gains from model gains, cross-check the same suite on a 24 GB RTX 3090 (24/24, ~10 minutes), and cover two practical limits: 64 GB long-context memory and the 8,192 output-token budget."
order: 66
date: 2026-12-06
socialImage: "/assets/qwen4-local-agent-benchmark-cover.webp"
---

# 3.27x Faster Local Coding Agents: Benchmarking Qwen4-35B-A3B and llama.cpp with Controlled Attribution

<img src="/assets/qwen4-local-agent-benchmark-cover.webp" width="1280" height="720" alt="A cream-background illustration: a white robot tangled in orange cables on the left, while a matching robot walks a blue path on the right toward a llama.cpp server, a dual-fan GPU, and a stacked platform." decoding="async" fetchpriority="high">

In our [previous local multi-turn coding agent benchmark](/blog/local-model-agent-benchmark) on an Apple M5 Pro (64GB), the trade-off was blunt: `Qwen3.8-27B` (27B Dense GGUF) was reliable—passing 6–7 of 8 real repository tasks in ~6 turns per task—but took 5–10 minutes per task. Meanwhile, a 30B-class MoE (`qwen3-coder:30b`) streamed tokens much faster yet wandered into 23–37 turns and timed out on nearly half the suite.

This time, on the same Apple M5 Pro (64GB) and the same 8 isolated Holon coding tasks, we ran `Qwen4-35B-A3B` (`UD-Q4_K_XL`, 36.24 GB) directly through `llama.cpp` (Metal), separated how much speedup came from swapping the inference engine versus swapping the model, and cross-checked the same suite on a 24 GB RTX 3090 workstation.

Here are the main takeaways up front:

- **The same 8 tasks drop from ~50 minutes to ~15 minutes (3.27x faster)**: On M5 Pro, `Qwen4-35B-A3B` passed **22/24 (91.7%)** across three independent cold starts, averaging **922.9s (~15.4 minutes total, under 2 minutes per task)**. Against **`Qwen3.8-27B`** on the same engine and 65k context (3014.9s, ~50 minutes), that is **3.27x faster (-69.4%)**.
- **Attribution splits cleanly—15% from the engine, ~70% from the model**: Moving the exact same `Qwen3.8-27B` weights from Ollama to `llama.cpp` cut total time by 15.1%, mostly by eliminating a 300s Ollama timeout stall and speeding up initial prefill by ~20%. The ~70% leap comes from `Qwen4-35B-A3B`'s **3B-active MoE decode speed (53.7 tok/s, ~4.5x `Qwen3.8-27B`)** while keeping Dense-level turn discipline.
- **A 24 GB RTX 3090 runs the suite even faster, right against the VRAM ceiling**: Offloading 3 MoE layers to system RAM let the same suite pass **24/24** across three cold starts on CUDA at a **585.8s (~9.8 minutes)** mean—but peak VRAM hit **23.27 / 24 GiB (97%)**, leaving almost no room to expand context.
- **The only real snag was output budget, not model capability**: Both misses on M5 Pro happened on the most complex multi-file task; one hit the default `max_tokens=8192` ceiling shared by thinking and a large patch, truncating tool-call JSON arguments. Rerunning that task standalone passed **6/6**, and raising the output budget to `16384` avoids the wall directly.

---

## Benchmark Overview: Why Qwen4 Is Fast Without Bloating Turns

To avoid mistaking a lucky single pass for typical reliability, we restarted `llama-server` before every full 8-task run to clear the prefix cache, completing **3 independent cold starts** on Apple M5 Pro (`-c 65536`):

| Run | Pass Rate | 8-Task Wall Time | Mean / Task | Total Turns | Tool Calls | Output Tokens | In-Turn Cache Hit |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Run 1 | 8/8 | 858.9s (14.3 min) | 107.4s | 42 | 45 | 20,573 | 84.0% |
| Run 2 | 7/8 | 903.2s (15.1 min) | 112.9s | 38 | 39 | 13,011 | 82.1% |
| Run 3 | 7/8 | 1006.5s (16.8 min) | 125.8s | 41 | 39 | 28,677 | 83.1% |
| **Total / Mean** | **22/24 (91.7%)** | **922.9s (15.4 min)** | **115.4s** | **40.3** | **41.0** | **20,754** | **83.1%** |

Day to day, the biggest difference is that **speed-induced timeouts are gone**. In Run 1, all 8 tasks finished in **50.5s–144.7s**. The two tasks that regularly timed out under `Qwen3.8-27B` in Part 1—`invoice-pipeline-bug` (900s limit) and `task-inspection-subagent-status` (300s limit)—already passed unit tests underneath and only missed the clock; on `Qwen4-35B-A3B`, they finished comfortably in **144.7s** and **126.1s**.

Just as important, it avoided `qwen3-coder:30b`'s turn bloat. Across all 8 tasks, total turns stayed at **38–42** (~5 turns per task), matching `Qwen3.8-27B`'s convergence discipline without looping over small edits.

Still, Run 1's 8/8 deserves a reality check: across three cold starts, Runs 2 and 3 each dropped the same complex task once, putting actual pass rate at **22/24 (91.7%)**. Total runtime ranged from 14.3 to 16.8 minutes (SD 75.7s; slowest +17.2% over fastest), driven mainly by how much the model thought and generated on each path (13.0k–28.7k output tokens), while in-turn cache hits and local tool latency stayed steady.

---

## Where the 3.27x Comes From: Serving Engine vs. Model

Comparing `Qwen4 + llama.cpp` directly to Part 1's `Qwen3.8-27B + Ollama` changes the model, quantization, and serving engine at once.

To separate those factors on M5 Pro, we took the **exact same `Qwen3.8-27B Q4_K_M` weights**, first swapped only the serving engine from Ollama to the same `llama.cpp` build, and then aligned the context window from 131k down to 65k:

| Configuration | Model & Quant | Engine | Context | Pass Rate | 8-Task Wall Time | Mean / Task | Decode Speed |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| Part 1 baseline | `Qwen3.8-27B` `Q4_K_M` | Ollama built-in | 131k | 6/8 | 3779.7s (63.0 min) | 472.5s | ~12.3 tok/s |
| Same weights, new engine | `Qwen3.8-27B` `Q4_K_M` | `llama.cpp` | 131k | 7/8 | **3209.0s (-15.1%)** | 401.1s | ~12.0 tok/s |
| Context aligned | `Qwen3.8-27B` `Q4_K_M` | `llama.cpp` | 65k | 7/8 | **3014.9s (50.2 min)** | 376.9s | ~12 tok/s |
| **Qwen4 3-run mean** | `Qwen4-35B-A3B` `UD-Q4_K_XL` | `llama.cpp` | 65k | **22/24 (91.7%)** | **922.9s (3.27x)** | **115.4s** | **53.7 tok/s** |

### 1. Swapping only the serving engine (-15.1%): fewer stalls and faster prefill

Moving identical weights from Ollama to `llama.cpp` cut **570.7s (-15.1%)** and lifted pass rate from 6/8 to 7/8. Decode speed did not budge (~12 tok/s on both stacks); the main win was **eliminating a 300s Ollama wrapper timeout stall**:

- On `invoice-pipeline-bug`, Ollama hit a 300s request timeout, re-prefilled on recovery, and then hung for another 243s until the 900s limit killed the run. On `llama.cpp`, the same weights passed cleanly in **518.3s**.
- Excluding that task, the remaining 7 tasks sped up by **6.5% (-185.8s)**, matching ~**20%** faster initial prompt prefill (~224 tok/s → ~279–294 tok/s). Because 27B decode stayed flat, the 300s short-budget task still timed out.

Lowering `Qwen3.8-27B` from 131k to 65k context moved total time to **3014.9s** (4 tasks faster, 3 slower, 1 tied—ordinary single-run noise rather than a 131k penalty). Even against the stricter 3014.9s baseline, Qwen4's 922.9s mean is still **3.27x faster (-69.4%)**, ruling out context-window bias.

### 2. Swapping the model on the same engine (-69% to -73%): 3B-active throughput

Switching to `Qwen4-35B-A3B` on the same `llama.cpp` build dropped total wall time to 858.9–1006.5s (**-68.6% to -73.2%**). The agent did not suddenly need far fewer steps—total turns (40.3 vs. 45–46) and tool calls (41.0 vs. 47–52) were close. The gain came from raw throughput: **53.7 tok/s steady decode (~4.5x faster) and ~1,083 tok/s prefill** from 3B active parameters, paired with 27B Dense-class multi-turn convergence.

---

## Cross-Check on an RTX 3090 (24 GB): Faster and Cleaner, Right Against the VRAM Ceiling

Everything above ran on 64 GB Apple Silicon unified memory. Can a common 24 GB discrete-GPU workstation run a 36.24 GB model on the same suite?

We ran the exact same weights and 8 tasks for **3 cold starts** (with a `16384` output budget) on a desktop workstation with an AMD Threadripper PRO 3975WX, 125 GiB RAM, and an **RTX 3090 24 GB** (CUDA). The key flag was `--n-cpu-moe 3`, keeping 3 MoE layers in system RAM and placing everything else on the GPU—the smallest CPU split that fits 65k context in 24 GB VRAM (2 layers fails allocation).

| Metric | RTX 3090 24 GB (3 runs, 16k budget) | Apple M5 Pro 64 GB (3 runs, 8k budget) |
| --- | ---: | ---: |
| Tasks passed | **24/24 (100%)** | 22/24 (91.7%) |
| 8-task mean wall time | **585.8s (~9.8 min, SD 32.0s)** | 922.9s (~15.4 min, SD 75.7s) |
| Per-task range (mean) | 36.0s–111.2s (mean 73.2s) | 50.5s–144.7s* (mean 115.4s) |
| Mean turns / input tokens | 46.7 turns / 2.052M | 40.3 turns / 1.543M |
| Decode speed | **~89.5 tok/s** | 53.7 tok/s |
| Full prefill | **1.45–1.55k tok/s** (36k) | ~1.08k tok/s (41k) |
| Peak VRAM / memory | **23.27 / 24 GiB VRAM (97%)** | 13.6 GiB RSS (unified) |

> *Note: M5 Pro per-task range is from Run 1 (8/8); RTX 3090 range is the 3-run per-task mean.*

Three observations stand out:

1. **This CUDA stack is fast, but do not treat it as a pure hardware benchmark**: The 3090 machine passed 24/24 in under 10 minutes on average (-36.5% vs. M5 Pro), running faster on every task and keeping the two slowest tasks at 106–111s. Still, CUDA vs. Metal, `llama.cpp` commits, CPU, RAM, and default output budget all differed—this shows the CUDA stack works very well, not that "a 3090 is 36% faster than an M5 Pro."
2. **Per-token speed outweighed extra turns**: The 3090 actually took 15.9% more turns and 33% more input tokens, yet still finished much sooner thanks to **~89.5 tok/s decode** and **1.45–1.55k tok/s prefill**, with in-turn cache hits sitting near 84% on both machines.
3. **24 GB VRAM is pinned near its ceiling**: Peak VRAM reached **23.27 / 24 GiB (97%)**—only 0.73 GiB of headroom—at **87–88°C** and **324–328 W**. That makes 65k practical on 24 GB cards, but without the 131k headroom available on 64 GB unified memory, and sustained thermals deserve attention.

---

## Two Practical Boundaries: Long-Context Memory and Output Budget

Across both machines, the real operational limits were not model intelligence, but two concrete resource boundaries: **context memory** and **per-turn output token budget**.

### 1. Does a 36.24 GB model blow up memory? 65k is plenty, 127k still fits without OOM

`Qwen4-35B-A3B` (`UD-Q4_K_XL`) plus its engram weights totals 36.24 GB. Because `llama.cpp` lazily mmaps engram tensors by default, running all 8 repository tasks at `-c 65536` (every task stayed under ~50k context) kept M5 Pro resident memory (RSS) at just **10.8–13.6 GiB**.

We also tested near-full 131k context on M5 Pro to find the upper memory bound:

| Context (`-c`) | Prompt Length | Context Used | Prefill | Decode | Idle RSS | Peak RSS | Truncated |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | :--- |
| 65,536 | 8-task suite (≤ ~50k) | — | ~1,083 tok/s (41k) | 53.7 tok/s | 10.8 → 13.6 GiB | — | No |
| 131,072 | 107,951 tokens | 82.4% | 984.8 tok/s | 49.1 tok/s | 25 GiB | 26.18 GiB | No |
| 131,072 | **127,251 tokens** | **97.1%** | **971.0 tok/s** | N/A* | 26 GiB | **26.57 GiB** | No |

> *Note: The 127k repeated-text probe ended after 1 token; use the 108k run (49.1 tok/s) as the long-context decode reference.*

Even at 97.1% of 131k context, 64 GB unified memory avoided OOM and truncation, holding prefill at 971 tok/s and peak RSS at **26.57 GiB** (comfortable on 64 GB; tight on 32 GB). The ~15 GiB jump from 65k to 131k is mostly KV cache reservation rather than keeping all weights resident. For everyday coding agents, **`-c 65536`** is the sweet spot.

### 2. Why a default `max_tokens=8192` cap hits a wall

Across 24 runs on M5 Pro, both misses occurred on the most complex multi-file editing task: one aborted mid-turn on truncated tool-call JSON arguments, and the other stopped early after emitting only a short lead-in sentence. Rerunning that exact task **6 more times** under the same settings passed **6/6** (cumulative **7/9**), ruling out a model capability problem.

The catch is that **thinking tokens and multi-file patches share one output budget**. Even in clean reruns, single-round output peaked at **6,180 tokens (75.4% of an 8,192 cap)**, leaving only ~25% headroom. Whenever a turn thinks slightly longer, generation hits the cap mid-tool-call. We reproduced the exact behavior across different `llama.cpp` builds on both M5 Pro and RTX 3090: when truncation lands inside tool-call `arguments`, `llama-server` (`--jinja`) returns HTTP 200 with `finish_reason=length` and unclosed JSON, which fails parsing and aborts the run; raising the budget immediately restores valid arguments.

So for local thinking models, an `8192` default is simply too tight (an extra `8192` control run on the 3090 passed 8/8 at 591.2s only because its peak round stayed at 3,651 tokens and never crossed the line). Raising the output budget to **`16384`** expands headroom from ~25% to ~60% and sidesteps the truncation at the configuration level.

---

## Ready-to-Use Setup, Practical Takeaways, and Limitations

If you run local multi-turn coding agents on **64 GB Apple Silicon** or an **RTX 3090 (24 GB) + high-RAM workstation**, `Qwen4-35B-A3B` (`UD-Q4_K_XL`) + `llama-server` can replace Part 1's `Qwen3.8-27B` as the default workhorse—keeping ~5–6 turn convergence while pulling per-task waits from 5–10 minutes down to 1–2.5 minutes.

Verified launch and config commands from this benchmark:

```bash
# 1. Start llama-server (Apple Silicon 64 GB unified memory / Metal)
llama-server -m Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf \
  -ngl 999 -c 65536 -np 1 --jinja --no-webui --metrics

# 1b. Start llama-server (24 GB VRAM / CUDA; offload 3 MoE layers to CPU for KV room)
llama-server -m Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf \
  -ngl 999 --n-cpu-moe 3 -c 65536 -np 1 --jinja --no-webui --metrics

# 2. Raise Holon's local output budget to 16,384 (or set runtime.max_output_tokens globally)
holon config set model.unknown_fallback.runtime_max_output_tokens 16384
```

Three practical takeaways:

1. **Give local thinking models a `16384` output budget**: An 8,192 cap leaves too little margin for thinking plus multi-file patches and risks mid-argument truncation; one config change raises headroom to ~60%.
2. **Consider `llama-server` as your default local OpenAI-compatible backend**: Faster support for new architectures (`qwen4exp`), direct dynamic GGUF loading, ~20% faster initial prefill, transparent cache metrics, and no wrapper timeout stalls.
3. **Never judge local agents on a single run**: Run 1's 8/8 hid both 91.7% variance and the output-budget boundary; run at least 3 cold starts for full suites and 5+ repeats on hard tasks.

Four explicit limitations:

- **Not a pure model-only comparison**: Compared with Part 1's Ollama baseline, model family, quantization (`UD-Q4_K_XL` + engram vs. `Q4_K_M`), and engine all changed; even on the same engine, quantization and engram still differ.
- **RTX 3090 vs. M5 Pro is a cross-machine whole-stack check**: Hardware, CUDA vs. Metal, `llama.cpp` versions, and default output budgets all differed, so do not extrapolate a pure GPU speedup ratio.
- **Small sample size (`n=3` per stack)**: Three cold starts expose single-run bias, but variance bounds remain wide; passing 3/3 does not guarantee zero failures on hard tasks.
- **Timeline gap between baselines**: The mid-November Ollama baseline and early-December runs were separated by more than two weeks on a real workstation.

---

## Conclusion

[Part 1](/blog/local-model-agent-benchmark) showed that a 64 GB desktop running `Qwen3.8-27B` can reliably *complete* multi-turn coding agent tasks. This follow-up cuts 8-task wall time from ~50 minutes (3014.9s) to ~15 minutes (922.9s, **3.27x**) at **22/24 (91.7%)** across three cold starts—and down to **~10 minutes (585.8s)** with **24/24** on a 24 GB RTX 3090. Once local MoE decode crosses 50–90 tok/s, setting enough output budget (16,384), picking a sensible context tier (65k), and measuring multi-run variance do far more for real reliability than chasing single-run leaderboards.

---

<details>
<summary>Appendix: Test Environment and Budget-Truncation Reproduction</summary>

### 1. Hardware and Software Versions

- **Apple M5 Pro platform**: 64 GiB unified memory, macOS (Darwin arm64, Metal); `llama.cpp` `master` `1.1.1-dev` (commit `a274a39`, native `qwen4exp` support). Model load took ~18s (10.8 GiB RSS after load, 13.6 GiB after the 8-task run); standalone 41,397-token prompt prefill measured ~1,083 tok/s (38.2s) with 53.2–53.7 tok/s steady decode.
- **RTX 3090 platform**: AMD Threadripper PRO 3975WX (32C/64T), 125 GiB system RAM, RTX 3090 24 GB (CUDA 13.0); `llama.cpp` CUDA build `7258196`. Launched with `--n-cpu-moe 3` and `--lazy-mode auto`, loading in ~7.2s; the extra 8,192-budget control run also passed 8/8 (591.2s) with a 3,651-token single-round peak.
- **Model and harness**: `unsloth/Qwen4-35B-A3B-GGUF` `UD-Q4_K_XL` (two shards, 36.24 GB, default `--lazy-mode auto`); 8 isolated Holon v2 tasks on the same binary (`ba79e53a5`) over `http://127.0.0.1:8080/v1`. Note: summary metrics for `followup-after-multifile-fix` record only the final round (`model_rounds=1`) consistently across all runs.
- **Additional aggregate figures**: M5 Pro 3-run mean totaled 1.543M input tokens and 846.1s provider time (CV 8.2%); same-weights `llama.cpp` (131k) recorded 3139.1s provider time, 45 turns, and 52 tool calls; context-aligned `llama.cpp` (65k) recorded 2982.3s provider time and 46 turns.

### 2. `max_tokens` Gradient Truncation Reproduction

- **M5 Pro (`a274a39`, `-c 65536`, `--jinja`, `stream=false`)**: With `max_tokens=120/400` cutting off inside `arguments`, the server returned HTTP 200, `finish_reason=length`, and an unterminated JSON string. Raising `max_tokens` to `900/1600` on the same prompt restored `finish_reason=tool_calls` with complete 2,011-character arguments (truncating inside reasoning returned `tool_calls=0` and empty content). Because the outer JSON parsed intact, network or client truncation was ruled out.
- **RTX 3090 (`7258196`, CUDA)**: Testing a large file-write tool call the same way produced HTTP 200 + `finish_reason=length` + invalid `arguments` JSON at `max_tokens=120/400/900/1600`, and valid `tool_calls` at `4,096`—confirming the behavior is backend-independent.

</details>
