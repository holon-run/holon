import { describe, expect, it, vi } from "vitest";

import {
  buildWorkspaceFileUrl,
  createRuntimeClient,
  normalizeOptionalRfc3339Timestamp,
  parseRfc3339Timestamp,
  resolveRuntimeApiBase,
  httpRetryAfterMs,
  isAuthRejectionError,
  isAuthRequiredError,
  isTimeoutAbortError,
  projectModelOptions,
  projectRosterAgents,
  REQUIRED_OBSERVER_SYNC_CAPABILITIES,
} from "./client";
import type { components } from "./generated/openapi";

function agentStateFixture(agentId: string): components["schemas"]["AgentStateSnapshotDto"] {
  return {
    agent: {
      identity: {
        agent_id: agentId,
        status: "active",
        can_rename: true,
        is_default_agent: false,
        incarnation: 1,
      },
      agent: {
        id: agentId,
        status: "awake_idle",
        current_run_id: null,
        pending: 0,
        attached_workspaces: [],
        turn_index: 0,
      },
      scheduling_posture: {
        posture: "idle",
        reason: "idle",
      },
      active_task_count: 0,
      lifecycle: {
        accepts_external_messages: true,
      },
      model: {
        source: "runtime_default",
        runtime_default_model: "openai-codex@default/gpt-5.6",
        effective_model: "openai-codex@default/gpt-5.6",
        fallback_active: false,
      },
      closure: {
        outcome: "completed",
        runtime_posture: "awake",
      },
    },
    session: {
      current_run_id: null,
      pending_count: 0,
      last_turn: null,
    },
    tasks: [],
    waits: [],
    timers: [],
    work_items: [],
    active_timer_count: 0,
    active_work_item_count: 0,
    external_triggers: [],
    workspace: {
      workspaces: [],
    },
  };
}

describe("projectModelOptions", () => {
  it("projects fast only from the exact route parameter contract", () => {
    const options = projectModelOptions({ model_availability: [
      { model: "openai/gpt-6-astra", endpoint: "default", available: true,
        resolved_capabilities: { endpoint: { accepted_parameters: [{ name: "service_tier", allowed_values: ["default", "fast"] }] } } },
      { model: "openai/gpt-6-astra", endpoint: "proxy", available: true },
      { model: "compatible/gpt-6-astra", available: true },
    ] });
    expect(options.find((option) => option.routeRef === "openai@default/gpt-6-astra")?.serviceTierOptions).toEqual(["default", "fast"]);
    expect(options.filter((option) => option.routeRef !== "openai@default/gpt-6-astra").every((option) => option.serviceTierOptions?.length === 0)).toBe(true);
  });
  it("projects Decision capability and protocol from runtime availability", () => {
    const options = projectModelOptions({
      model_availability: [
        {
          model: "typesafe/jev-latest",
          provider: "typesafe",
          provider_family: "typesafe",
          endpoint: "default",
          resolved_capabilities: { decision_capable: true },
          policy: { decision_protocol: "jev" },
          available: true,
        },
      ],
    });

    expect(options).toEqual([
      expect.objectContaining({
        model: "typesafe/jev-latest",
        decisionCapable: true,
        decisionProtocol: "jev",
      }),
    ]);
  });
  it("projects media operation selectability from model availability", () => {
    const options = projectModelOptions({
      model_availability: [
        {
          model: "anthropic/claude-fable-5",
          provider: "anthropic",
          provider_family: "anthropic",
          endpoint: "default",
          available: true,
          policy: { capabilities: { image_input: true } },
          media: {
            view_image: { call_selectable: true },
            generate_image: { call_selectable: false },
          },
        },
        {
          model: "kilocode/aion-2.0",
          provider: "kilocode",
          provider_family: "kilocode",
          endpoint: "default",
          available: false,
          policy: { capabilities: { image_input: true } },
        },
      ],
    });

    expect(options.find((option) => option.model === "anthropic/claude-fable-5")).toEqual(
      expect.objectContaining({ viewImageSelectable: true, generateImageSelectable: false }),
    );
    expect(options.find((option) => option.model === "kilocode/aion-2.0")?.viewImageSelectable).toBeUndefined();
  });
  it("detects reasoning effort support from runtime available model capabilities", () => {
    const options = projectModelOptions({
      available_models: [
        {
          model: "openai-codex/gpt-5.5",
          provider: "openai-codex",
          capabilities: {
            supports_reasoning: true,
          },
        },
      ],
    });

    expect(options).toEqual([
      expect.objectContaining({
        model: "openai-codex/gpt-5.5",
        routeRef: "openai-codex@default/gpt-5.5",
        provider: "openai-codex",
        supportsReasoningEffort: true,
        reasoningEffortOptions: ["low", "medium", "high"],
      }),
    ]);
  });

  it("preserves route identity and independent image capabilities from availability", () => {
    const options = projectModelOptions({
      model_availability: [
        {
          model: "volcengine/doubao-seedream-5.0-lite",
          provider: "volcengine",
          provider_family: "volcengine",
          endpoint: "plan",
          route_provider: "volcengine-agent",
          available: true,
          policy: {
            capabilities: {
              image_input: false,
              image_generation: true,
            },
          },
        },
      ],
    });

    expect(options).toEqual([
      expect.objectContaining({
        routeRef: "volcengine@plan/doubao-seedream-5.0-lite",
        provider: "volcengine",
        providerFamily: "volcengine",
        endpoint: "plan",
        routeProvider: "volcengine-agent",
        supportsImageInput: false,
        supportsImageGeneration: true,
      }),
    ]);
  });

  it("uses the resolved reasoning effort options for a plan route", () => {
    const options = projectModelOptions({
      model_availability: [
        {
          model: "volcengine/glm-5.2",
          provider: "volcengine",
          provider_family: "volcengine",
          endpoint: "plan",
          route_provider: "volcengine-agent",
          available: true,
          policy: {
            reasoning_effort_options: ["low", "medium", "high"],
            capabilities: {
              supports_reasoning: true,
            },
          },
        },
      ],
    });

    expect(options[0]).toEqual(
      expect.objectContaining({
        supportsReasoningEffort: true,
        reasoningEffortOptions: ["low", "medium", "high"],
      }),
    );
  });

  it("projects resolved vision capability for an available Volcengine plan route", () => {
    const options = projectModelOptions({
      model_availability: [
        {
          model: "volcengine/doubao-seed-2-0-pro-260215",
          provider: "volcengine",
          provider_family: "volcengine",
          endpoint: "plan",
          route_provider: "volcengine-agent",
          available: true,
          policy: {
            capabilities: {
              image_input: true,
              supports_reasoning: true,
            },
          },
        },
      ],
    });

    expect(options[0]).toEqual(
      expect.objectContaining({
        routeRef: "volcengine@plan/doubao-seed-2-0-pro-260215",
        routeProvider: "volcengine-agent",
        available: true,
        supportsImageInput: true,
      }),
    );
  });

  it("preserves route identity and image capabilities from available models", () => {
    const options = projectModelOptions({
      available_models: [
        {
          model: "volcengine/doubao-seed-2.0-pro",
          provider: "volcengine",
          provider_family: "volcengine",
          endpoint: "plan",
          route_provider: "volcengine-agent",
          capabilities: {
            image_input: true,
            image_generation: false,
          },
        },
      ],
    });

    expect(options[0]).toEqual(
      expect.objectContaining({
        routeRef: "volcengine@plan/doubao-seed-2.0-pro",
        providerFamily: "volcengine",
        endpoint: "plan",
        routeProvider: "volcengine-agent",
        supportsImageInput: true,
        supportsImageGeneration: false,
      }),
    );
  });

  it("keeps cached catalog models selectable when a runtime check fails retryably", () => {
    const options = projectModelOptions({
      available_models: [{
        model: "openai/gpt-5.4",
        provider: "openai",
        display_name: "GPT-5.4",
      }],
      model_availability: [{
        model: "openai/gpt-5.4",
        provider: "openai",
        available: false,
        unavailable_reason: "connection failed",
        failure_kind: "connection",
        failure_disposition: "retryable",
      }],
    });

    expect(options[0]).toEqual(expect.objectContaining({
      available: true,
      availabilityWarning: "connection failed",
      unavailableReason: undefined,
    }));
  });

  it("keeps deterministic configuration failures unavailable", () => {
    const options = projectModelOptions({
      available_models: ["openai/gpt-5.4"],
      model_availability: [{
        model: "openai/gpt-5.4",
        provider: "openai",
        available: false,
        unavailable_reason: "credential_missing",
        failure_kind: "auth_error",
        failure_disposition: "fail_fast",
      }],
    });

    expect(options[0]).toEqual(expect.objectContaining({
      available: false,
      unavailableReason: "credential_missing",
      availabilityWarning: undefined,
    }));
  });

  it("does not drop catalog models that lack an availability entry", () => {
    const options = projectModelOptions({
      available_models: ["openai/gpt-5.4", "anthropic/claude-sonnet-4-6"],
      model_availability: [{
        model: "openai/gpt-5.4",
        provider: "openai",
        available: true,
      }],
    });

    expect(options.map((option) => option.model)).toEqual([
      "anthropic/claude-sonnet-4-6",
      "openai/gpt-5.4",
    ]);
    expect(options.every((option) => option.available)).toBe(true);
  });
});

describe("createRuntimeClient", () => {
  it.each(["provisioning", "degraded", "bootstrapped"])("preserves a %s create receipt without converting it to an exception", async (stage) => {
    const response = {
      identity: { agent_id: "new-agent", incarnation: 2, status: "active" },
      receipt: { agent_id: "new-agent", receipt_id: "receipt-2", stage, bootstrap: { status: "degraded" } },
    };
    const fetchImpl = vi.fn(async () => new Response(JSON.stringify(response), {
      status: stage === "provisioning" ? 202 : 200,
    }));
    const client = createRuntimeClient({ baseUrl: "/api", fetchImpl });
    expect(await client.createAgentFromTemplate("new-agent", "template")).toEqual(response);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
  it("sends the one-time response language hint only when provided", async () => {
    const bodies: unknown[] = [];
    const fetchImpl = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)));
      return Response.json({
        identity: { agent_id: "new-agent", incarnation: 1, status: "active" },
        receipt: { agent_id: "new-agent", receipt_id: "receipt-1", stage: "bootstrapped" },
      });
    });
    const client = createRuntimeClient({ baseUrl: "/api", fetchImpl: fetchImpl as typeof fetch });

    await client.createAgentFromTemplate("new-agent", "template", undefined, "zh-CN");
    await client.createAgentFromTemplate("new-agent", "template");
    await client.createAgentFromTemplate("new-agent", "template", "Named", "en");

    expect(bodies[0]).toEqual({ template: "template", initial_response_language: "zh-CN" });
    expect(bodies[1]).toEqual({ template: "template" });
    expect(bodies[2]).toEqual({ template: "template", name: "Named", initial_response_language: "en" });
  });
  it("omits the template field for a blank agent", async () => {
    const bodies: unknown[] = [];
    const fetchImpl = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)));
      return Response.json({
        identity: { agent_id: "new-agent", incarnation: 1, status: "active" },
        receipt: { agent_id: "new-agent", receipt_id: "receipt-1", stage: "bootstrapped" },
      });
    });
    const client = createRuntimeClient({ baseUrl: "/api", fetchImpl: fetchImpl as typeof fetch });

    await client.createAgentFromTemplate("new-agent", undefined, "Blank", "zh-CN");

    expect(bodies[0]).toEqual({ name: "Blank", initial_response_language: "zh-CN" });
  });
  it("maps the current session user response", async () => {
    const seen: string[] = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        seen.push(String(input));
        return Response.json({
          ok: true,
          user_id: "oidc-user-one",
          display_name: "Alice",
          auth_method: "oidc",
        });
      }) as typeof fetch,
    });

    await expect(client.getCurrentUser()).resolves.toEqual({
      userId: "oidc-user-one",
      displayName: "Alice",
      authMethod: "oidc",
    });
    expect(seen).toEqual(["http://example.test:7878/api/auth/session/me"]);
  });

  it("returns a null current user when the session is unauthenticated", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        new Response(JSON.stringify({ code: "auth_required", error: "auth required" }), {
          status: 401,
          headers: { "Content-Type": "application/json" },
        })) as typeof fetch,
    });

    await expect(client.getCurrentUser()).resolves.toBeNull();
  });

  it.each([401, 403, 503])("preserves HTTP %s for strict subject confirmation instead of treating it as a logout", async (status) => {
    const client = createRuntimeClient({
      mode: "remote", baseUrl: "http://example.test:7878",
      fetchImpl: (async () => Response.json({ error: "unavailable" }, { status })) as typeof fetch,
    });
    await expect(client.getCurrentUser({ strict: true })).rejects.toMatchObject({ status });
  });

  it.each([
    {
      status: 503,
      envelope: {
        ok: false,
        error: "runtime database operation reader pool checkout is temporarily unavailable",
        code: "runtime_db_busy",
        domain: "storage",
        retryable: true,
        hint: "retry the operation",
        context: { operation: "reader pool checkout" },
      },
      authRejected: false,
    },
    {
      status: 401,
      envelope: { ok: false, error: "session expired", code: "auth_required" },
      authRejected: true,
    },
  ])("classifies the original HTTP $status session envelope without converting storage failure to auth rejection (#3711)", async ({
    status, envelope, authRejected,
  }) => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () => Response.json(envelope, { status })) as typeof fetch,
    });
    const error = await client.getCurrentUser({ strict: true }).then(
      () => undefined,
      (error: unknown) => error,
    );

    expect(error).toMatchObject({ name: "RuntimeHttpError", status, code: envelope.code });
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toContain(envelope.error);
    expect(isAuthRequiredError(error)).toBe(authRejected);
    expect(isAuthRejectionError(error)).toBe(authRejected);
  });

  it("omits the display name for the local control identity", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        Response.json({
          ok: true,
          user_id: "control",
          display_name: null,
          auth_method: "local_control",
        })) as typeof fetch,
    });

    await expect(client.getCurrentUser()).resolves.toEqual({
      userId: "control",
      authMethod: "local_control",
    });
  });

  it("projects asynchronous runtime config reload status", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        Response.json({
          ok: true,
          config_file_path: "/tmp/config.json",
          runtime_surface: {},
          setup: { status: "blocked", default_model: "openai/model", provider: "openai", actions: ["configure_model_credential"] },
          reload: {
            requested_generation: 4,
            completed_generation: 3,
            state: "applying",
          },
        })) as typeof fetch,
    });

    await expect(client.getRuntimeConfig()).resolves.toMatchObject({
      configFilePath: "/tmp/config.json",
      setup: { status: "blocked", defaultModel: "openai/model", provider: "openai", actions: ["configure_model_credential"] },
      reload: {
        requestedGeneration: 4,
        completedGeneration: 3,
        state: "applying",
      },
    });
  });

  it("projects the Decision provider surface from runtime config", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        Response.json({
          ok: true,
          config_file_path: "/tmp/config.json",
          runtime_surface: {
            decision: {
              enabled: true,
              model: "jev:default/jev-decision-1",
              local_onnx: {
                enabled: false,
                preset: "jev-selector-q4f16",
                model_dir: "/tmp/models",
                variant: "q4f16",
                num_threads: 2,
                checksum: "sha256:example",
              },
            },
          },
        })) as typeof fetch,
    });

    await expect(client.getRuntimeConfig()).resolves.toMatchObject({
      surface: {
        decision: {
          enabled: true,
          model: "jev:default/jev-decision-1",
          localOnnx: {
            enabled: false,
            preset: "jev-selector-q4f16",
            modelDir: "/tmp/models",
            variant: "q4f16",
            numThreads: 2,
            checksum: "sha256:example",
          },
        },
      },
    });
  });

  it("defaults an absent Decision provider surface to disabled", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        Response.json({ ok: true, config_file_path: "/tmp/config.json", runtime_surface: {} })) as typeof fetch,
    });

    const config = await client.getRuntimeConfig();

    expect(config.surface?.decision).toEqual({
      enabled: false,
      model: undefined,
      localOnnx: {
        enabled: false,
        preset: undefined,
        modelDir: undefined,
        variant: undefined,
        numThreads: undefined,
        checksum: undefined,
      },
      tools: {
        enabled: false,
        maxCallsPerTurn: 4,
        timeoutMs: 1500,
        minConfidencePercent: 0,
      },
    });
  });

  it("uses the explicit refresh endpoint when refreshing the model catalog", async () => {
    const seen: Array<{ url: string; method: string; body: unknown }> = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL, init?: RequestInit) => {
        seen.push({
          url: String(input),
          method: init?.method ?? "GET",
          body: init?.body ? JSON.parse(String(init.body)) : undefined,
        });
        return Response.json({
          available_models: [{
            model: "ollama/qwen3:latest",
            provider: "ollama",
            route_provider: "ollama",
          }],
          model_availability: [],
        });
      }) as typeof fetch,
    });

    await expect(client.refreshModels()).resolves.toEqual(expect.objectContaining({
      source: "http",
      options: [expect.objectContaining({
        model: "ollama/qwen3:latest",
        routeProvider: "ollama",
      })],
    }));
    expect(seen).toEqual([{
      url: "http://example.test:7878/api/models/refresh",
      method: "POST",
      body: {},
    }]);
  });

  it("uses the agent-scoped endpoint when loading an agent skill detail", async () => {
    const seen: string[] = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        seen.push(String(input));
        return Response.json({
          skill: {
            skill_id: "workspace:root:trace-report-analysis",
            name: "trace-report-analysis",
            description: "Analyze traces",
            scope: "workspace",
          },
          content: "# Trace report analysis",
        });
      }) as typeof fetch,
    });

    await expect(
      client.getSkillDetail("workspace:root:trace-report-analysis", "holon-dev2"),
    ).resolves.toEqual(expect.objectContaining({
      content: "# Trace report analysis",
    }));
    expect(seen).toEqual([
      "http://example.test:7878/api/agents/holon-dev2/skills/workspace%3Aroot%3Atrace-report-analysis",
    ]);
  });

  it("keeps the configured next-run route separate from the reported active model", async () => {
    const state = agentStateFixture("agent-one");
    state.agent.model = { ...state.agent.model, source: "agent_override", active_model: "openai@default/current", effective_model: "dashscope@coding/next" };
    state.session.current_run_id = "running";
    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl: (async () => Response.json(state)) as typeof fetch });
    await expect(client.getAgentState("agent-one")).resolves.toMatchObject({
      model: "openai@default/current", modelSelection: "dashscope@coding/next",
      runtimeDefaultModel: "openai-codex@default/gpt-5.6", modelSource: "agent_override", currentRunId: "running",
    });
  });

  it("preserves canonical focus when the embedded WorkItem record is absent", async () => {
    const state = agentStateFixture("agent-one");
    state.agent.agent.current_work_item_id = "work-without-embedded-record";
    state.work_items = [];
    const client = createRuntimeClient({
      mode: "remote", baseUrl: "http://example.test:7878",
      fetchImpl: (async () => Response.json(state)) as typeof fetch,
    });
    await expect(client.getAgentState("agent-one")).resolves.toMatchObject({
      currentWorkItemId: "work-without-embedded-record", currentWork: undefined, workItems: [],
    });
    state.agent.agent.current_work_item_id = null;
    await expect(client.getAgentState("agent-one")).resolves.toMatchObject({
      currentWorkItemId: null, currentWork: undefined,
    });
  });

  it("projects active snapshot totals without interpreting bounded arrays as counts", async () => {
    const state = { ...agentStateFixture("agent-one"), active_work_item_count: 90, active_timer_count: 80, timers: [] };
    state.agent.active_task_count = 70;
    const client = createRuntimeClient({
      mode: "remote", baseUrl: "http://example.test:7878",
      fetchImpl: (async () => Response.json(state)) as typeof fetch,
    });
    await expect(client.getAgentState("agent-one")).resolves.toMatchObject({
      activeTaskCount: 70, activeWorkItemCount: 90, activeTimerCount: 80, timers: [],
    });
  });

  it("loads agent state without fetching the full roster", async () => {
    const seen: string[] = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input);
        seen.push(url);
        if (url.endsWith("/agents/agent-one/state")) {
          return Response.json(agentStateFixture("agent-one"));
        }
        return new Response("not found", { status: 404 });
      }) as typeof fetch,
    });

    await expect(client.getAgentState("agent-one")).resolves.toEqual(
      expect.objectContaining({
        id: "agent-one",
        profile: "public",
      }),
    );
    expect(seen).toEqual(["http://example.test:7878/api/agents/agent-one/state"]);
  });

  it("recovers a cooldown wait from state queries and clears it after settlement", async () => {
    const state = agentStateFixture("agent-one");
    state.agent.agent.provider_cooldown_wait = {
      turn_id: "turn-current",
      turn_index: 7,
      started_at: "2026-10-27T10:00:00Z",
      not_before: "2026-10-27T11:00:00Z",
      cause: { failure_kind: "rate_limited", http_status: 429 },
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () => Response.json(state)) as typeof fetch,
    });
    expect((await client.getAgentState("agent-one")).providerCooldownWait).toEqual(state.agent.agent.provider_cooldown_wait);
    delete state.agent.agent.provider_cooldown_wait;
    expect((await client.getAgentState("agent-one")).providerCooldownWait).toBeUndefined();
  });

  it("bypasses HTTP caches when validating agent identity and state", async () => {
    const seen: Array<{ url: string; cache: RequestCache | undefined }> = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        seen.push({ url, cache: init?.cache });
        return Response.json(url.endsWith("/state")
          ? agentStateFixture("agent-one")
          : { identity: { agent_id: "agent-one", incarnation: 2, status: "active" } });
      }) as typeof fetch,
    });
    await client.getAgentIdentity("agent-one");
    await client.getAgentState("agent-one");
    expect(seen).toEqual([
      { url: "http://example.test:7878/api/control/agents/agent-one/detail", cache: "no-store" },
      { url: "http://example.test:7878/api/agents/agent-one/state", cache: "no-store" },
    ]);
  });

  it("surfaces projection saturation instead of replacing agent state with a disconnected fixture", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        Response.json(
          {
            ok: false,
            error: "projection capacity is busy; retry later",
            code: "projection_busy",
            retryable: true,
          },
          { status: 429, headers: { "retry-after": "1" } },
        )) as typeof fetch,
    });

    const error = await client.getAgentState("agent-one").then(
      () => undefined,
      (error: unknown) => error,
    );
    expect(error).toMatchObject({
      name: "RuntimeHttpError",
      status: 429,
      code: "projection_busy",
      retryAfterSeconds: 1,
    });
    expect(httpRetryAfterMs(error)).toBe(1_000);
  });

  it("rejects agent state when no runtime connection is configured", async () => {
    const client = createRuntimeClient({ mode: "remote", baseUrl: "" });
    await expect(client.getAgentState("agent-one")).rejects.toThrow(
      "Agent state requires a runtime connection.",
    );
  });

  it("loads agent detail without fetching the full roster", async () => {
    const seen: string[] = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input);
        seen.push(url);
        if (url.endsWith("/agents/agent-one/state")) {
          return Response.json(agentStateFixture("agent-one"));
        }
        if (url.includes("/agents/agent-one/events?")) {
          return Response.json({ events: [], has_older: false });
        }
        if (url.endsWith("/agents/agent-one/work-items?limit=50")) {
          return Response.json([]);
        }
        return new Response("not found", { status: 404 });
      }) as typeof fetch,
    });

    await expect(client.getAgentDetail("agent-one")).resolves.toEqual(
      expect.objectContaining({
        agent: expect.objectContaining({ id: "agent-one" }),
        source: "http",
      }),
    );
    expect(seen).not.toContain("http://example.test:7878/api/agents/list");
  });

  it("preserves the configured remote connection mode even when the runtime auth mode is local", async () => {
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/handshake")) {
        return Response.json({
          auth: { mode: "local" },
          capabilities: REQUIRED_OBSERVER_SYNC_CAPABILITIES,
        });
      }
      if (url.endsWith("/agents/list")) {
        return Response.json([]);
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      token: "secret-token",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const bootstrap = await client.getBootstrap();

    expect(bootstrap.connection).toEqual(
      expect.objectContaining({
        mode: "remote",
        source: "http",
        baseUrl: "http://example.test:7878/api",
        hasToken: true,
      }),
    );
  });

  it("uses the same-origin /api base for local runtime connections in production builds", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      seen.push(url);
      if (url.endsWith("/handshake")) {
        return Response.json({
          auth: { mode: "local" },
          capabilities: REQUIRED_OBSERVER_SYNC_CAPABILITIES,
        });
      }
      if (url.endsWith("/agents/list")) {
        return Response.json([]);
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "local",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const bootstrap = await client.getBootstrap();

    expect(bootstrap.connection).toEqual(
      expect.objectContaining({
        mode: "local",
        source: "http",
        baseUrl: "/api",
      }),
    );
    expect(seen).toEqual(["/api/handshake", "/api/agents/list"]);
  });

  it("reports structured auth failures before fetching runtime data", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      seen.push(url);
      if (url.endsWith("/handshake")) {
        return Response.json({ ok: false, error: "missing bearer token", code: "auth_required" }, { status: 403 });
      }
      return Response.json([]);
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const bootstrap = await client.getBootstrap();

    expect(bootstrap.connection).toEqual(
      expect.objectContaining({
        mode: "remote",
        source: "fixture",
        baseUrl: "http://example.test:7878/api",
        authRequired: true,
        error: "GET /handshake failed with 403: missing bearer token",
      }),
    );
    expect(seen).toEqual(["http://example.test:7878/api/handshake"]);
  });

  it("disconnects when briefs.atomic-created-event.v1 is absent and connects once handshake restores it", async () => {
    let handshakeCapabilities: readonly string[] = REQUIRED_OBSERVER_SYNC_CAPABILITIES.filter(
      (capability) => capability !== "briefs.atomic-created-event.v1",
    );
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/handshake")) {
        return Response.json({
          auth: { mode: "local", required: false },
          capabilities: handshakeCapabilities,
        });
      }
      if (url.endsWith("/agents/list")) {
        return Response.json([]);
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "local",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const disconnected = await client.getBootstrap();
    expect(disconnected.connection).toEqual(
      expect.objectContaining({
        mode: "local",
        source: "fixture",
        error: expect.stringContaining("briefs.atomic-created-event.v1"),
      }),
    );

    handshakeCapabilities = REQUIRED_OBSERVER_SYNC_CAPABILITIES;
    const recovered = await client.getBootstrap();
    expect(recovered.connection).toEqual(
      expect.objectContaining({
        mode: "local",
        source: "http",
        baseUrl: "/api",
      }),
    );
    expect(recovered.connection.error).toBeUndefined();
    expect(recovered.capabilities).toContain("briefs.atomic-created-event.v1");
  });

  it("fetches workspace file blobs with bearer token headers", async () => {
    const seen: Array<{ url: string; authorization: string | null; accept: string | null }> = [];
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      const headers = new Headers(init?.headers);
      seen.push({
        url: String(input),
        authorization: headers.get("Authorization"),
        accept: headers.get("Accept"),
      });
      return new Response(new Blob(["png"], { type: "image/png" }), {
        headers: { "Content-Type": "image/png" },
      });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      token: "secret-token",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const blob = await client.fetchWorkspaceFileBlob(
      { workspaceId: "ws/one", path: "outputs/chart 1.png", executionRootId: "root:ws" },
      { download: true },
    );

    expect(blob.type).toBe("image/png");
    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/workspaces/ws%2Fone/files/outputs/chart%201.png?download=true&execution_root_id=root%3Aws",
        authorization: "Bearer secret-token",
        accept: "*/*",
      },
    ]);
  });

  it("builds direct-access URLs for workspace files", () => {
    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878" });

    expect(client.workspaceFileUrl({ workspaceId: "ws/one", path: "outputs/chart 1.png", executionRootId: "root:ws" })).toBe(
      "http://example.test:7878/api/workspaces/ws%2Fone/files/outputs/chart%201.png?execution_root_id=root%3Aws",
    );
    expect(
      client.workspaceFileUrl({ workspaceId: "ws/one", path: "docs/readme.md" }, { download: true }),
    ).toBe("http://example.test:7878/api/workspaces/ws%2Fone/files/docs/readme.md?download=true");

    // Without a configured base URL the builder returns a relative path that
    // callers resolve against the app origin.
    expect(buildWorkspaceFileUrl(undefined, { workspaceId: "ws/one", path: "a/b.txt" })).toBe(
      "/workspaces/ws%2Fone/files/a/b.txt",
    );
  });

  it("stats workspace file paths through the meta endpoint", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      seen.push(String(input));
      return Response.json({
        type: "file",
        path: "docs/readme.md",
        workspace_id: "ws/one",
        execution_root_id: "root:ws",
        absolute_path: "/tmp/root/docs/readme.md",
        kind: "file",
        root_kind: "git_worktree_root",
        size: 128,
        mime_type: "text/markdown",
        truncated: false,
        modified: 1757000000,
        line_count: 12,
      });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.fetchWorkspacePath({ workspaceId: "ws/one", path: "docs/readme.md", executionRootId: "root:ws" })).resolves.toEqual({
      type: "file",
      path: "docs/readme.md",
      workspaceId: "ws/one",
      executionRootId: "root:ws",
      absolutePath: "/tmp/root/docs/readme.md",
      kind: "file",
      rootKind: "git_worktree_root",
      size: 128,
      mimeType: "text/markdown",
      truncated: false,
      modified: 1757000000,
      lineCount: 12,
    });
    expect(seen).toEqual([
      "http://example.test:7878/api/workspaces/ws%2Fone/files/docs/readme.md?meta=true&execution_root_id=root%3Aws",
    ]);
  });

  it("stats workspace directories through their listing", async () => {
    const fetchImpl = async () =>
      Response.json({
        type: "directory",
        path: "docs",
        workspace_id: "ws/one",
        execution_root_id: "canonical_root:ws/one",
        absolute_path: "/tmp/root/docs",
        kind: "directory",
        root_kind: "canonical_root",
        entries: [
          { name: "readme.md", type: "file", size: 10, modified: 1757000000, mime_type: "text/markdown" },
          { name: "nested", type: "directory", size: 0 },
        ],
      });

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.fetchWorkspacePath({ workspaceId: "ws/one", path: "docs" })).resolves.toEqual({
      type: "directory",
      path: "docs",
      workspaceId: "ws/one",
      executionRootId: "canonical_root:ws/one",
      absolutePath: "/tmp/root/docs",
      kind: "directory",
      rootKind: "canonical_root",
      entries: [
        { name: "readme.md", type: "file", size: 10, modified: 1757000000, mimeType: "text/markdown" },
        { name: "nested", type: "directory", size: 0 },
      ],
    });
  });

  it("reads workspace file text content with metadata mapping", async () => {
    const fetchImpl = async () =>
      Response.json({
        type: "file",
        path: "docs/readme.md",
        workspace_id: "ws/one",
        execution_root_id: "canonical_root:ws/one",
        absolute_path: "/tmp/root/docs/readme.md",
        kind: "file",
        root_kind: "canonical_root",
        size: 8,
        mime_type: "text/markdown",
        truncated: true,
        total_size: 2000,
        content: "# Hello\n",
        modified: 1757000000,
        line_count: 120,
      });

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.readWorkspaceFile({ workspaceId: "ws/one", path: "docs/readme.md" })).resolves.toEqual({
      type: "file",
      path: "docs/readme.md",
      workspaceId: "ws/one",
      executionRootId: "canonical_root:ws/one",
      absolutePath: "/tmp/root/docs/readme.md",
      kind: "file",
      rootKind: "canonical_root",
      size: 8,
      mimeType: "text/markdown",
      truncated: true,
      modified: 1757000000,
      lineCount: 120,
      totalSize: 2000,
      content: "# Hello\n",
    });
  });

  it("resolves absolute file references into object locations", async () => {
    const fetchImpl = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      expect(JSON.parse(String(init?.body))).toEqual({
        references: [
          { type: "absolute_path", absolute_path: "/tmp/readme.md" },
          {
            type: "relative_path",
            relative_path: "../image.png",
            base_file: {
              workspace_id: "ws/one",
              execution_root_id: "root/one",
              path: "docs/readme.md",
              absolute_path: "/tmp/readme.md",
              kind: "file",
              root_kind: "git_worktree_root",
            },
          },
        ],
      });
      return Response.json({
        results: [
          {
            status: "resolved",
            location: {
              workspace_id: "ws/one",
              execution_root_id: "root/one",
              path: "docs/readme.md",
              absolute_path: "/tmp/readme.md",
              kind: "file",
              root_kind: "git_worktree_root",
            },
          },
          {
            status: "unresolved",
            reason: "not_found",
            message: "path does not exist",
          },
        ],
      });
    });
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.resolveFileReferences([
      { type: "absolute_path", absolutePath: "/tmp/readme.md" },
      {
        type: "relative_path",
        relativePath: "../image.png",
        baseFile: {
          workspaceId: "ws/one",
          executionRootId: "root/one",
          path: "docs/readme.md",
          absolutePath: "/tmp/readme.md",
          kind: "file",
          rootKind: "git_worktree_root",
        },
      },
    ])).resolves.toEqual({
      results: [
        {
          status: "resolved",
          location: {
            workspaceId: "ws/one",
            executionRootId: "root/one",
            path: "docs/readme.md",
            absolutePath: "/tmp/readme.md",
            kind: "file",
            rootKind: "git_worktree_root",
          },
        },
        {
          status: "unresolved",
          reason: "not_found",
          message: "path does not exist",
        },
      ],
    });
    expect(fetchImpl).toHaveBeenCalledWith(
      "http://example.test:7878/api/file-references/resolve",
      expect.objectContaining({ method: "POST", credentials: "include" }),
    );
  });

  it("reads tool execution artifacts through the scoped artifact endpoint", async () => {
    const seen: Array<{ url: string; authorization: string | null }> = [];
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      const headers = new Headers(init?.headers);
      seen.push({
        url: String(input),
        authorization: headers.get("Authorization"),
      });
      return Response.json({
        artifact_index: 2,
        size: 18,
        content: "complete output\n",
      });
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      token: "secret-token",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.readToolExecutionArtifact("agent/one", "tool id", 2)).resolves.toEqual({
      artifactIndex: 2,
      size: 18,
      content: "complete output\n",
    });
    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/agents/agent%2Fone/tool-executions/tool%20id/artifacts/2",
        authorization: "Bearer secret-token",
      },
    ]);
  });

  it("honors a custom workspace file blob timeout", async () => {
    vi.useFakeTimers();
    try {
      const request: { signal?: AbortSignal } = {};
      const fetchImpl = async (_input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        request.signal = init?.signal instanceof AbortSignal ? init.signal : undefined;
        return await new Promise<Response>((_resolve, reject) => {
          request.signal?.addEventListener("abort", () => {
            reject(new DOMException("The operation was aborted.", "AbortError"));
          });
        });
      };
      const client = createRuntimeClient({
        mode: "remote",
        baseUrl: "http://example.test:7878",
        token: "secret-token",
        fetchImpl: fetchImpl as typeof fetch,
      });

      const blobRequest = client.fetchWorkspaceFileBlob({ workspaceId: "workspace", path: "large.bin" }, {
        download: true,
        timeoutMs: 60_000,
      });
      const rejection = expect(blobRequest).rejects.toThrow("aborted");

      await vi.advanceTimersByTimeAsync(59_999);
      expect(request.signal?.aborted).toBe(false);
      await vi.advanceTimersByTimeAsync(1);
      expect(request.signal?.aborted).toBe(true);
      await rejection;
    } finally {
      vi.useRealTimers();
    }
  });

  it("passes the verified incarnation to the authenticated operator prompt", async () => {
    const fetchImpl = vi.fn().mockResolvedValue(Response.json({ message_id: "message-child" }));
    const client = createRuntimeClient({ mode: "local", token: "operator-token", fetchImpl });
    await client.sendOperatorPrompt("private/child", "operator input", [], 7);
    const [url, init] = fetchImpl.mock.calls[0];
    expect(url).toBe("/api/control/agents/private%2Fchild/prompt");
    expect(init.headers.Authorization).toBe("Bearer operator-token");
    expect(JSON.parse(init.body)).toMatchObject({ text: "operator input", expected_incarnation: 7 });
  });

  it("projects bounded terminal task targets without fetching individual task output", async () => {
    const target = { kind: "child_agent", agent_id: "child", incarnation: 3 };
    const fetchImpl = vi.fn().mockResolvedValue(Response.json([{
      id: "task-1", kind: "agent_task", status: "completed", summary: "done",
      created_at: "2026-10-15T00:00:00Z", updated_at: "2026-10-15T00:01:00Z", target,
    }]));
    const client = createRuntimeClient({ mode: "local", fetchImpl });
    const tasks = await client.getAgentRecentTasks("parent/one");
    expect(tasks[0].target).toEqual(target);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    expect(fetchImpl.mock.calls[0][0]).toBe("/api/agents/parent%2Fone/tasks?status=terminal&limit=20");
  });

  it("preserves stopped agent input admission independently of roster membership", async () => {
    const state = agentStateFixture("private-child");
    state.agent.lifecycle = { accepts_external_messages: false, operator_hint: "start before sending" };
    const fetchImpl = vi.fn().mockResolvedValue(Response.json(state));
    const agent = await createRuntimeClient({ mode: "local", fetchImpl }).getAgentState("private-child");
    expect(agent.acceptsInput).toBe(false);
    expect(agent.inputDisabledReason).toBe("start before sending");
  });

  it("sends generic file attachments in operator prompts", async () => {
    let requestBody: unknown;
    const fetchImpl = async (_input: RequestInfo | URL, init?: RequestInit) => {
      requestBody = init?.body ? JSON.parse(String(init.body)) : undefined;
      return Response.json({ message_id: "message-123" });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      token: "secret-token",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const response = await client.sendOperatorPrompt("agent-one", "see attached", [
      {
        kind: "file",
        name: "report.pdf",
        mediaType: "application/pdf",
        dataBase64: "JVBERi0xLjc=",
      },
    ]);

    expect(response).toEqual({ messageId: "message-123" });
    expect(requestBody).toEqual({
      text: "see attached",
      attachments: [
        {
          kind: "file",
          name: "report.pdf",
          media_type: "application/pdf",
          data_base64: "JVBERi0xLjc=",
        },
      ],
    });
  });

  it("reports a missing message_id for an empty operator prompt response", async () => {
    const fetchImpl = async () => new Response(null, { status: 204 });
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      token: "secret-token",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.sendOperatorPrompt("agent-one", "hello")).rejects.toThrow(
      "Operator prompt response did not include message_id.",
    );
  });

  it("aborts the current run with the run id and turn-scoped mode", async () => {
    const seen: Array<{ url: string; method: string; body: unknown; authorization?: string }> = [];
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      seen.push({
        url: `${url.origin}${url.pathname}`,
        method: String(init?.method ?? "GET"),
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
        authorization: init?.headers ? String((init.headers as Record<string, string>).Authorization) : undefined,
      });
      return Response.json({ ok: true, aborted: true });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      token: "secret-token",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await client.abortCurrentRun("agent one", "run-42");

    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/control/agents/agent%20one/current-run/abort",
        method: "POST",
        body: {
          run_id: "run-42",
          mode: "idle_after_abort",
          authority_class: "operator_instruction",
        },
        authorization: "Bearer secret-token",
      },
    ]);
  });

  it("fetches full tool execution detail for inspector hydration", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      seen.push(url);
      if (url.endsWith("/agents/agent%2Fone/tool-executions/tool%2F42")) {
        return Response.json({ id: "tool/42", tool_name: "ExecCommand", result: { stdout: "full output" } });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.getToolExecution("agent/one", "tool/42")).resolves.toEqual(
      expect.objectContaining({
        id: "tool/42",
        result: expect.objectContaining({ stdout: "full output" }),
      }),
    );
    expect(seen).toEqual(["http://example.test:7878/api/agents/agent%2Fone/tool-executions/tool%2F42"]);
  });

  it("fetches task output without blocking for inspector hydration", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      seen.push(url);
      if (url.endsWith("/agents/agent%2Fone/tasks/task%2F42/output?block=false")) {
        return Response.json({
          retrieval_status: "success",
          task: { task_id: "task/42", status: "completed", output_preview: "full task output" },
        });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.getTaskOutput("agent/one", "task/42")).resolves.toEqual(
      expect.objectContaining({
        retrieval_status: "success",
        task: expect.objectContaining({
          status: "completed",
          output_preview: "full task output",
        }),
      }),
    );
    expect(seen).toEqual(["http://example.test:7878/api/agents/agent%2Fone/tasks/task%2F42/output?block=false"]);
  });

  it("installs skills through the generic job API", async () => {
    const seen: Array<{ url: string; body?: unknown }> = [];
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      seen.push({ url, body: init?.body ? JSON.parse(String(init.body)) : undefined });
      if (url.endsWith("/jobs") && init?.method === "POST") {
        return Response.json({ job: { id: "job_123", kind: "skill.install", status: "queued" } }, { status: 202 });
      }
      if (url.endsWith("/jobs/job_123")) {
        return Response.json({ job: { id: "job_123", kind: "skill.install", status: "completed" } });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.addSkillToCatalog({ kind: "remote", package: "owner/repo" })).resolves.toBe("job_123");
    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/jobs",
        body: {
          kind: "skill.install",
          params: { kind: { kind: "remote", package: "owner/repo" } },
        },
      },
    ]);
  });

  it("posts runtime search filters for cross-agent all-workspace search", async () => {
    const seen: Array<{ url: string; body: unknown }> = [];
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      seen.push({ url, body: init?.body ? JSON.parse(String(init.body)) : undefined });
      if (url.endsWith("/search")) {
        return Response.json({
          query: "needle",
          limit: 10,
          index_status: {
            freshness: "stale",
            cursor: 8,
            high_watermark: 10,
            lag: 2,
            indexing_needed: true,
            results_may_be_incomplete: true,
            consumption_was_limited: false,
            skipped_error_count: 1,
          },
          results: [],
        });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(
      client.search("needle", {
        agentIds: ["holon-pm", "worker"],
        includeAllWorkspaces: true,
        limit: 10,
      }),
    ).resolves.toEqual({
      query: "needle",
      limit: 10,
      indexStatus: {
        freshness: "stale",
        cursor: 8,
        highWatermark: 10,
        lag: 2,
        lastIndexedAt: undefined,
        indexingNeeded: true,
        resultsMayBeIncomplete: true,
        consumptionWasLimited: false,
        skippedErrorCount: 1,
      },
      results: [],
    });
    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/search",
        body: {
          query: "needle",
          agent_ids: ["holon-pm", "worker"],
          include_all_workspaces: true,
          limit: 10,
          types: ["message", "brief"],
        },
      },
    ]);
  });

  it("projects runtime search snippets as result previews", async () => {
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/search")) {
        return Response.json({
          query: "needle",
          limit: 1,
          results: [
            {
              kind: "message",
              source_ref: "message:msg-1",
              agent_id: "holon-pm",
              title: "Operator prompt",
              snippet: "needle appears in the message body",
              updated_at: "2026-06-21T00:00:00Z",
              metadata: {
                message_id: "msg-1",
                turn_id: "turn-1",
                message_seq: 42,
              },
            },
          ],
        });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.search("needle", { limit: 1 })).resolves.toEqual({
      query: "needle",
      limit: 1,
      indexStatus: {
        freshness: "fresh",
        cursor: 0,
        highWatermark: 0,
        lag: 0,
        lastIndexedAt: undefined,
        indexingNeeded: false,
        resultsMayBeIncomplete: false,
        consumptionWasLimited: false,
        skippedErrorCount: 0,
      },
      results: [
        expect.objectContaining({
          kind: "message",
          preview: "needle appears in the message body",
          createdAt: "2026-06-21T00:00:00Z",
          locator: expect.objectContaining({
            evidenceId: "message:msg-1",
            sourceRef: "message:msg-1",
            messageId: "msg-1",
            turnId: "turn-1",
            eventSeq: undefined,
          }),
        }),
      ],
    });
  });

  it("passes explicit runtime search types through before server-side limiting", async () => {
    const bodies: unknown[] = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (_input: RequestInfo | URL, init?: RequestInit) => {
        bodies.push(JSON.parse(String(init?.body)));
        return Response.json({
          query: "needle",
          limit: 1,
          results: [{ kind: "task", source_ref: "task:task-1", snippet: "needle" }],
        });
      }) as typeof fetch,
    });
    const all = await client.search("needle", { types: [], limit: 1 });
    expect(all.results).toHaveLength(1);
    expect(all.results[0].kind).toBe("task");
    await client.search("needle", { types: ["brief"], limit: 1 });
    expect(bodies).toEqual([
      { query: "needle", types: [], limit: 1 },
      { query: "needle", types: ["brief"], limit: 1 },
    ]);
  });

  it("preserves explicit source references and canonical event sequences without evidence fallback", async () => {
    const sourceRef = "tool_execution:exec-1:output:batch:2";
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () => Response.json({
        results: [
          { source_ref: sourceRef, locator: { source_ref: "brief:other", event_seq: 9 }, metadata: { message_seq: 99 } },
          { locator: { source_ref: "brief:brief-1" } },
          { locator: { evidence_id: "arbitrary-evidence-id" }, metadata: { message_seq: 99 } },
        ],
      })) as typeof fetch,
    });
    const response = await client.search("needle");
    expect(response.results[0].locator).toMatchObject({ sourceRef, eventSeq: 9 });
    expect(response.results[1].locator.sourceRef).toBe("brief:brief-1");
    expect(response.results[2].locator).toMatchObject({
      sourceRef: undefined, eventSeq: undefined, evidenceId: "arbitrary-evidence-id",
    });
  });

  it("fetches full memory source content by source_ref", async () => {
    const seen: Array<{ url: string; body: unknown }> = [];
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      seen.push({ url, body: init?.body ? JSON.parse(String(init.body)) : undefined });
      if (url.endsWith("/memory/get")) {
        return Response.json({
          kind: "message",
          source_ref: "message:msg-1",
          title: "Operator prompt",
          content: "message_ref: message:msg-1\nbody:\nfull body",
          truncated: false,
          updated_at: "2026-06-21T00:00:00Z",
        });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.getMemorySource("message:msg-1", 1000)).resolves.toEqual({
      kind: "message",
      sourceRef: "message:msg-1",
      title: "Operator prompt",
      content: "message_ref: message:msg-1\nbody:\nfull body",
      truncated: false,
      updatedAt: "2026-06-21T00:00:00Z",
    });
    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/memory/get",
        body: { source_ref: "message:msg-1", max_chars: 1000 },
      },
    ]);
  });

  it("fetches agent work items from the scoped work-items endpoint", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      seen.push(url);
      if (url.endsWith("/agents/agent%2Fone/work-items?limit=25")) {
        return Response.json([
          { id: "work-current", objective: "Current", state: "open", plan_status: "ready" },
          { id: "work-done", objective: "Done", state: "completed" },
        ]);
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.getAgentWorkItems("agent/one", { limit: 25 })).resolves.toEqual([
      expect.objectContaining({ id: "work-current", objective: "Current", state: "open", planStatus: "ready" }),
      expect.objectContaining({ id: "work-done", objective: "Done", state: "completed" }),
    ]);
    expect(seen).toEqual(["http://example.test:7878/api/agents/agent%2Fone/work-items?limit=25"]);
  });

  it.each([
    { id: "agent/one", incarnation: "3" },
    { id: "agent/one", incarnation: "4" },
    { id: "other", incarnation: "3" },
    { id: undefined, incarnation: undefined },
  ])("accepts a server-verified WorkItem list regardless of informational identity headers: $id / $incarnation", async ({ id, incarnation }) => {
    const fetchImpl = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      expect(new Headers(init?.headers).get("x-holon-expected-incarnation")).toBe("3");
      expect(init?.cache).toBe("no-store");
      const headers = new Headers();
      if (id !== undefined) headers.set("x-holon-agent-id", id);
      if (incarnation !== undefined) headers.set("x-holon-agent-incarnation", incarnation);
      return Response.json([{ id: "w-replacement", objective: "Should stay isolated", state: "open" }], { headers });
    });
    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });
    const result = client.getAgentWorkItems("agent/one", { incarnation: 3 });
    await expect(result).resolves.toEqual([expect.objectContaining({ id: "w-replacement" })]);
  });

  it("passes a real WorkItem list identity 409 through unchanged", async () => {
    const fetchImpl = async () => Response.json(
      { code: "conversation_identity_changed", error: "The conversation agent identity is no longer available." },
      { status: 409 },
    );
    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });
    await expect(client.getAgentWorkItems("agent/one", { incarnation: 3 })).rejects.toMatchObject({
      status: 409,
      code: "conversation_identity_changed",
    });
  });

  it("fetches agent work item details from the scoped detail endpoint", async () => {
    const seen: string[] = [];
    const fetchImpl = async (input: RequestInfo | URL) => {
      const url = String(input);
      seen.push(url);
      if (url.endsWith("/agents/agent%2Fone/work-items/work%2Fdetail")) {
        return Response.json({
          id: "work/detail",
          objective: "Inspect details",
          state: "open",
          plan_status: "ready",
          revision: 7,
          plan_artifact: {
            path: "/agent/work-items/work-detail/plan.md",
            hash: "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            preview: "1. Ship it",
          },
          todo_list: [{ text: "verify", state: "pending" }],
          result_summary: "not done yet",
        });
      }
      return new Response("not found", { status: 404 });
    };

    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(client.getAgentWorkItem("agent/one", "work/detail")).resolves.toEqual(
      expect.objectContaining({
        id: "work/detail",
        objective: "Inspect details",
        state: "open",
        planStatus: "ready",
        revision: 7,
        planArtifact: expect.objectContaining({
          path: "/agent/work-items/work-detail/plan.md",
          hash: "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
          preview: "1. Ship it",
        }),
        todoList: [{ text: "verify", state: "pending" }],
        resultSummary: "not done yet",
      }),
    );
    expect(seen).toEqual(["http://example.test:7878/api/agents/agent%2Fone/work-items/work%2Fdetail"]);
  });

  it("requests a bounded terminal work window with the identity fence", async () => {
    const fetchImpl = vi.fn().mockImplementation(async () => Response.json([]));
    const client = createRuntimeClient({ mode: "local", fetchImpl });
    await expect(client.getAgentWorkItems("agent/one", { status: "terminal", limit: 50, incarnation: 3 })).resolves.toEqual([]);
    expect(fetchImpl.mock.calls[0][0]).toBe("/api/agents/agent%2Fone/work-items?limit=50&status=terminal");
    expect(new Headers(fetchImpl.mock.calls[0][1].headers).get("x-holon-expected-incarnation")).toBe("3");
    expect(fetchImpl.mock.calls[0][1].cache).toBe("no-store");
  });

  type DetailFenceOptions = { incarnation?: number; signal?: AbortSignal };
  type RuntimeClientForTests = ReturnType<typeof createRuntimeClient>;

  it("requests active timers by default and terminal history explicitly", async () => {
    const fetchImpl = vi.fn().mockImplementation(async () => Response.json([]));
    const client = createRuntimeClient({ mode: "local", fetchImpl });
    await expect(client.getAgentTimers("agent/one")).resolves.toEqual([]);
    await expect(client.getAgentTimers("agent/one", { status: "terminal" })).resolves.toEqual([]);
    await expect(client.getAgentRecentTasks("agent/one")).resolves.toEqual([]);
    expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([
      "/api/agents/agent%2Fone/timers?status=active&limit=50",
      "/api/agents/agent%2Fone/timers?status=terminal&limit=50",
      "/api/agents/agent%2Fone/tasks?status=terminal&limit=20",
    ]);
    for (const [, init] of fetchImpl.mock.calls) {
      expect(new Headers(init.headers).get("x-holon-expected-incarnation")).toBeNull();
      expect(init.cache).toBeUndefined();
    }
  });

  it.each(["pause", "resume", "cancel"] as const)("posts timer %s to the encoded control route", async (action) => {
    const timer = { id: "timer/one", status: { pause: "paused", resume: "active", cancel: "cancelled" }[action] };
    const fetchImpl = vi.fn().mockImplementation(async () => Response.json(timer));
    const client = createRuntimeClient({ mode: "local", fetchImpl });
    await expect(client.controlAgentTimer("agent/one", "timer/one", action)).resolves.toEqual(timer);
    expect(fetchImpl).toHaveBeenCalledExactlyOnceWith(
      `/api/control/agents/agent%2Fone/timers/timer%2Fone/${action}`,
      expect.objectContaining({ method: "POST", body: "{}" }),
    );
  });

  const identityFencedDetailReads = [
    {
      label: "timers",
      path: "/agents/agent%2Fone/timers?status=active&limit=7",
      body: [],
      call: (client: RuntimeClientForTests, options: DetailFenceOptions) =>
        client.getAgentTimers("agent/one", { limit: 7, ...options }),
    },
    {
      label: "recent tasks",
      path: "/agents/agent%2Fone/tasks?status=terminal&limit=20",
      body: [],
      call: (client: RuntimeClientForTests, options: DetailFenceOptions) =>
        client.getAgentRecentTasks("agent/one", options),
    },
    {
      label: "work item detail",
      path: "/agents/agent%2Fone/work-items/work%2Fdetail",
      body: { id: "work/detail", objective: "Inspect details", state: "open" },
      call: (client: RuntimeClientForTests, options: DetailFenceOptions) =>
        client.getAgentWorkItem("agent/one", "work/detail", options),
    },
    {
      label: "task status",
      path: "/agents/agent%2Fone/tasks/task%2F42",
      body: { task_id: "task/42", status: "completed" },
      call: (client: RuntimeClientForTests, options: DetailFenceOptions) =>
        client.getTaskStatus("agent/one", "task/42", options),
    },
    {
      label: "task output",
      path: "/agents/agent%2Fone/tasks/task%2F42/output?block=false",
      body: { task: { task_id: "task/42", status: "completed", output_preview: "full output" } },
      call: (client: RuntimeClientForTests, options: DetailFenceOptions) =>
        client.getTaskOutput("agent/one", "task/42", options),
    },
    {
      label: "tool execution",
      path: "/agents/agent%2Fone/tool-executions/tool%2F9",
      body: { tool_execution_id: "tool/9", agent_id: "agent/one", status: "succeeded" },
      call: (client: RuntimeClientForTests, options: DetailFenceOptions) =>
        client.getToolExecution("agent/one", "tool/9", options),
    },
  ] as const;

  it.each(identityFencedDetailReads)("sends the incarnation fence on $label reads", async ({ path, body, call }) => {
    const seen: string[] = [];
    let capturedInit: RequestInit | undefined;
    const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
      seen.push(String(input));
      capturedInit = init;
      const headers = new Headers();
      headers.set("x-holon-agent-id", "agent/one");
      headers.set("x-holon-agent-incarnation", "3");
      return Response.json(body, { headers });
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(call(client, { incarnation: 3 })).resolves.toBeDefined();
    expect(seen).toEqual([`http://example.test:7878/api${path}`]);
    expect(new Headers(capturedInit?.headers).get("x-holon-expected-incarnation")).toBe("3");
    expect(capturedInit?.cache).toBe("no-store");
  });

  it.each(identityFencedDetailReads)("accepts a mislabelled $label response; server admission is authoritative", async ({ body, call }) => {
    const fetchImpl = async () => {
      const headers = new Headers();
      headers.set("x-holon-agent-id", "agent/one");
      headers.set("x-holon-agent-incarnation", "4");
      return Response.json(body, { headers });
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(call(client, { incarnation: 3 })).resolves.toBeDefined();
  });

  it.each(identityFencedDetailReads)("passes a real identity 409 through $label reads unchanged", async ({ call }) => {
    const fetchImpl = async () => Response.json(
      { code: "conversation_identity_changed", error: "The conversation agent identity is no longer available." },
      { status: 409 },
    );
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(call(client, { incarnation: 3 })).rejects.toMatchObject({
      status: 409,
      code: "conversation_identity_changed",
    });
  });

  it.each(identityFencedDetailReads)("passes an abort signal through to $label reads", async ({ call }) => {
    const controller = new AbortController();
    let captured: AbortSignal | undefined;
    const fetchImpl = (_input: RequestInfo | URL, init?: RequestInit) => {
      captured = init?.signal ?? undefined;
      return new Promise<Response>((_resolve, reject) => {
        captured?.addEventListener("abort", () => reject(new DOMException("Aborted", "AbortError")));
      });
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    const pending = call(client, { signal: controller.signal });
    controller.abort();
    expect(captured?.aborted).toBe(true);
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  });

  it.each(identityFencedDetailReads)("keeps legacy $label requests unchanged without an incarnation", async ({ body, call }) => {
    let capturedInit: RequestInit | undefined;
    const fetchImpl = async (_input: RequestInfo | URL, init?: RequestInit) => {
      capturedInit = init;
      return Response.json(body);
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: fetchImpl as typeof fetch,
    });

    await expect(call(client, {})).resolves.toBeDefined();
    expect(new Headers(capturedInit?.headers).get("x-holon-expected-incarnation")).toBeNull();
    expect(capturedInit?.cache).toBeUndefined();
  });

  it("loads agent detail through state and conversation without a hidden work list request", async () => {
    const seen: string[] = [];
    const conversation = {
      event_log_epoch: "epoch-a", event_head_seq: 23, oldest_retained_seq: 1,
      turns: [], active_turns: [], pending_inputs: [], has_more: false,
    };
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input);
        seen.push(url);
        if (url.endsWith("/state")) return Response.json(agentStateFixture("agent-one"));
        if (url.endsWith("/conversation?limit=50")) return Response.json(conversation);
        throw new Error(`Unexpected request: ${url}`);
      }) as typeof fetch,
    });
    const detail = await client.getAgentDetail("agent-one");
    expect(detail.source).toBe("http");
    expect(detail.conversation).toEqual(conversation);
    expect(detail).not.toHaveProperty("events");
    expect(detail).not.toHaveProperty("briefRecordsById");
    expect(detail).not.toHaveProperty("transcriptEntriesById");
    expect(seen.sort()).toEqual([
      "http://example.test:7878/api/agents/agent-one/conversation?limit=50",
      "http://example.test:7878/api/agents/agent-one/state",
    ]);
  });

  it("keeps state detail available when conversation cannot be fetched", async () => {
    const client = createRuntimeClient({
      mode: "remote", baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/state")) return Response.json(agentStateFixture("agent-one"));
        if (url.endsWith("/work-items?limit=50")) return Response.json([]);
        return new Response("unavailable", { status: 503 });
      }) as typeof fetch,
    });
    const detail = await client.getAgentDetail("agent-one");
    expect(detail.source).toBe("http");
    expect(detail.error).toBeUndefined();
    expect(detail.conversation).toBeUndefined();
  });
});

describe("createRuntimeClient agent naming", () => {
  it("sends PATCH /control/agents/{id}/name with the requested name", async () => {
    const seen: Array<{ url: string; method: string; body: unknown }> = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL, init?: RequestInit) => {
        seen.push({
          url: String(input),
          method: init?.method ?? "GET",
          body: JSON.parse(String(init?.body ?? "null")),
        });
        return Response.json({
          agent_id: "agent-one",
          name: "Alpha One",
          display_name: "Alpha One (agent-one)",
        });
      }) as typeof fetch,
    });

    await expect(client.renameAgent("agent-one", "Alpha One")).resolves.toEqual(
      expect.objectContaining({ name: "Alpha One" }),
    );
    expect(seen).toEqual([
      {
        url: "http://example.test:7878/api/control/agents/agent-one/name",
        method: "PATCH",
        body: { name: "Alpha One" },
      },
    ]);
  });

  it("exposes the server error code when a rename conflicts", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async () =>
        new Response(JSON.stringify({ code: "agent_name_conflict", error: "name in use" }), {
          status: 409,
          headers: { "Content-Type": "application/json" },
        })) as typeof fetch,
    });

    const error = await client.renameAgent("agent-one", "taken").catch((reason: unknown) => reason);
    expect((error as { code?: string }).code).toBe("agent_name_conflict");
    expect((error as { status?: number }).status).toBe(409);
  });

  it("projects the identity name and default marker from roster entries", async () => {
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://example.test:7878",
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/handshake")) {
          return Response.json({
            auth: { mode: "local" },
            capabilities: REQUIRED_OBSERVER_SYNC_CAPABILITIES,
          });
        }
        if (url.endsWith("/agents/list")) {
          return Response.json([
            {
              identity: {
                agent_id: "alpha",
                name: "Alpha One",
                incarnation: 2,
                can_rename: true,
              },
              status: "awake_idle",
            },
            {
              identity: {
                agent_id: "main",
                name: null,
                can_rename: false,
              },
              status: "awake_idle",
            },
          ]);
        }
        return new Response("not found", { status: 404 });
      }) as typeof fetch,
    });

    const bootstrap = await client.getBootstrap();
    expect(bootstrap.agents[0]).toEqual(
      expect.objectContaining({
        id: "alpha",
        name: "Alpha One",
        canRename: true,
        incarnation: 2,
      }),
    );
    expect(bootstrap.agents[1]).toEqual(
      expect.objectContaining({ id: "main", canRename: false, incarnation: undefined }),
    );
    expect(bootstrap.agents[1].name).toBeUndefined();
  });

  it("projects S2 roster membership fields and queries paginated folded subagents", async () => {
    const requestedUrls: string[] = [];
    const client = createRuntimeClient({
      mode: "remote",
      baseUrl: "http://holon.test",
      fetchImpl: (async (input) => {
        const url = String(input);
        requestedUrls.push(url);
        if (url.endsWith("/api/agents/snapshot")) {
          return Response.json({
            contract_version: 1,
            runtime_id: "rt-1",
            event_log_epoch: "epoch-1",
            visibility_scope_id: "scope-1",
            agents: [
              {
                agent: {
                  identity: { agent_id: "root-a", name: "Coordinator", incarnation: 1, can_rename: true },
                  status: "awake_idle",
                  lifecycle_attachment: "independent",
                  direct_supervisor_agent_id: null,
                  root_supervisor_agent_id: null,
                  operator_attention: null,
                  folded_subagent_count: 3,
                },
                event_window: { event_head_seq: 10, oldest_retained_seq: 1 },
                latest_brief: null,
              },
              {
                agent: {
                  identity: { agent_id: "sub-1", name: "pr/5182:ui", incarnation: 1, can_rename: true },
                  status: "asleep",
                  lifecycle_attachment: "supervision_attached",
                  direct_supervisor_agent_id: "root-a",
                  root_supervisor_agent_id: "root-a",
                  operator_attention: {
                    kind: "waiting_for_operator",
                    reason: "Approve layout",
                    since: "2026-12-13T09:00:00Z",
                  },
                  folded_subagent_count: 0,
                },
                event_window: { event_head_seq: 4, oldest_retained_seq: 1 },
                latest_brief: { brief_id: "b-1", created_at: "2026-12-13T09:00:00Z", created_event_seq: 4, preview: "Ready" },
              },
            ],
          });
        }
        if (url.includes("/api/agents/root-a/subagents")) {
          return Response.json({
            limit: 10,
            next_cursor: "cursor-next",
            subagents: [
              {
                identity: { agent_id: "sub-old", name: "fix/5180", incarnation: 2, can_rename: true },
                direct_supervisor_agent_id: "sub-1",
                status: "asleep",
                scheduling_posture: { posture: "idle", reason: "idle" },
                updated_at: "2026-12-13T08:00:00Z",
                latest_brief: { brief_id: "b-old", created_at: "2026-12-13T08:00:00Z", created_event_seq: 2, preview: "Done" },
              },
            ],
          });
        }
        return new Response("not found", { status: 404 });
      }) as typeof fetch,
    });

    const { snapshot } = await client.getAgentRosterSnapshot();
    const projected = projectRosterAgents(snapshot);
    expect(projected[0]).toMatchObject({
      id: "root-a",
      lifecycleAttachment: "independent",
      foldedSubagentCount: 3,
      operatorAttention: null,
    });
    expect(projected[1]).toMatchObject({
      id: "sub-1",
      name: "pr/5182:ui",
      lastBrief: "Ready",
      latestBriefAt: "2026-12-13T09:00:00Z",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-a",
      rootSupervisorAgentId: "root-a",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Approve layout",
        since: "2026-12-13T09:00:00Z",
      },
    });

    const page = await client.listAgentSubagents("root-a", { filter: "folded", limit: 10, cursor: "c-1" });
    expect(requestedUrls.at(-1)).toBe("http://holon.test/api/agents/root-a/subagents?filter=folded&limit=10&cursor=c-1");
    expect(page).toEqual({
      limit: 10,
      nextCursor: "cursor-next",
      subagents: [
        {
          agentId: "sub-old",
          name: "fix/5180",
          canRename: true,
          incarnation: 2,
          directSupervisorAgentId: "sub-1",
          status: "asleep",
          posture: "idle",
          postureReason: "idle",
          updatedAt: "2026-12-13T08:00:00Z",
          latestBriefPreview: "Done",
        },
      ],
    });
  });
});

describe("per-endpoint timeout classes", () => {
  it("lets slow-but-legitimate reads outlive the previous flat 8s timeout", async () => {
    vi.useFakeTimers();
    try {
      const cases: Array<{
        name: string;
        abortedAtMs: number;
        start: (client: ReturnType<typeof createRuntimeClient>) => Promise<unknown>;
      }> = [
        { name: "agent state", abortedAtMs: 20_000, start: (client) => client.getAgentState("agent-one") },
        { name: "roster snapshot", abortedAtMs: 20_000, start: (client) => client.getAgentRosterSnapshot() },
        { name: "search", abortedAtMs: 15_000, start: (client) => client.search("hello") },
        { name: "credential PUT", abortedAtMs: 30_000, start: (client) => client.setCredential("openai:default", "api_key", "secret") },
        { name: "credential DELETE", abortedAtMs: 30_000, start: (client) => client.deleteCredential("openai:default") },
        { name: "model refresh", abortedAtMs: 120_000, start: (client) => client.refreshModels() },
      ];
      for (const testCase of cases) {
        const captured: { signal?: AbortSignal } = {};
        const fetchImpl = (async (_input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
          captured.signal = init?.signal instanceof AbortSignal ? init.signal : undefined;
          return await new Promise<Response>((_resolve, reject) => {
            captured.signal?.addEventListener("abort", () => {
              reject(new DOMException("The operation was aborted.", "AbortError"));
            });
          });
        }) as typeof fetch;
        const client = createRuntimeClient({
          mode: "remote",
          baseUrl: "http://example.test:7878",
          fetchImpl,
        });

        const settled = testCase.start(client).then(
          () => "settled",
          () => "settled",
        );
        // The previous flat policy aborted every request at 8s even though
        // daemon-load observation showed legitimate 4-8s responses.
        await vi.advanceTimersByTimeAsync(8_000);
        expect(captured.signal?.aborted, `${testCase.name} should survive the old flat 8s timeout`).toBe(false);
        await vi.advanceTimersByTimeAsync(testCase.abortedAtMs - 8_000 - 1);
        expect(captured.signal?.aborted, `${testCase.name} should wait until its class timeout`).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        expect(captured.signal?.aborted, `${testCase.name} should abort at its class timeout`).toBe(true);
        await settled;
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it("classifies timeout aborts for bounded-backoff retry decisions", () => {
    expect(isTimeoutAbortError(new DOMException("The operation was aborted.", "AbortError"))).toBe(true);
    expect(isTimeoutAbortError(new Error("request timed out"))).toBe(true);
    expect(isTimeoutAbortError(new Error("fetch failed"))).toBe(false);
    expect(isTimeoutAbortError("aborted")).toBe(false);
    expect(isTimeoutAbortError(undefined)).toBe(false);
  });
});


describe("same-origin GUI API base", () => {
  it("keeps the runtime and auxiliary clients on /api despite a legacy build override", async () => {
    vi.stubEnv("VITE_HOLON_API_BASE", "https://retired.example/api");
    try {
      expect(resolveRuntimeApiBase({ mode: "local", baseUrl: "https://retired.example/api" })).toBe("/api");
      const fetchImpl = vi.fn().mockResolvedValue(new Response("{}", { status: 503 }));
      await createRuntimeClient({ mode: "local", fetchImpl }).getBootstrap();
      expect(fetchImpl.mock.calls[0][0]).toBe("/api/handshake");
    } finally {
      vi.unstubAllEnvs();
    }
  });
});

describe("connector and credential control client methods", () => {
  it("maps enriched credential metadata and sends structured credential options", async () => {
    const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/control/runtime/credentials") && (!init?.method || init.method === "GET")) {
        return new Response(
          JSON.stringify({
            ok: true,
            profiles: [
              {
                profile: "feishu-prod",
                kind: "api_key",
                configured: true,
                has_material: false,
                has_username: false,
                has_password: false,
                has_oauth: false,
                field_keys: ["app_id", "app_secret"],
                header_keys: ["x-tenant"],
              },
            ],
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (url.endsWith("/control/runtime/credentials/feishu-prod") && init?.method === "PUT") {
        expect(JSON.parse(String(init.body))).toEqual({
          kind: "api_key",
          material: "",
          fields: { app_id: "id-1", app_secret: "sec-1" },
          headers: { "x-tenant": "t-1" },
        });
        return new Response(
          JSON.stringify({
            ok: true,
            reload_generation: 4,
            profile: {
              profile: "feishu-prod",
              kind: "api_key",
              configured: true,
              has_material: false,
              has_username: false,
              has_password: false,
              has_oauth: false,
              field_keys: ["app_id", "app_secret"],
              header_keys: ["x-tenant"],
            },
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      return new Response("not found", { status: 404 });
    }) as unknown as typeof fetch;

    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });
    const listed = await client.listCredentials();
    expect(listed.profiles).toEqual([
      {
        profile: "feishu-prod",
        kind: "api_key",
        configured: true,
        hasMaterial: false,
        hasUsername: false,
        hasPassword: false,
        hasOauth: false,
        fieldKeys: ["app_id", "app_secret"],
        headerKeys: ["x-tenant"],
      },
    ]);

    const updated = await client.setCredential("feishu-prod", "api_key", "", {
      fields: { app_id: "id-1", app_secret: "sec-1" },
      headers: { "x-tenant": "t-1" },
    });
    expect(updated.reloadGeneration).toBe(4);
    expect(updated.profile?.fieldKeys).toEqual(["app_id", "app_secret"]);
  });

  it("handles connector CRUD, detail catalog, sync, agent bindings, tools, and inbox subscriptions", async () => {
    const summaryDto = {
      connector_id: "github",
      enabled: true,
      description: "GitHub MCP",
      transport: "stdio",
      credential_profile: "gh-token",
      env_keys: ["GITHUB_TOKEN"],
      min_poll_interval_ms: null,
      connect_timeout_ms: null,
      request_timeout_ms: null,
      close_timeout_ms: null,
      idle_ttl_secs: 120,
      has_cached_catalog: true,
      cached_tool_count: 2,
      cached_event_count: 1,
      binding_count: 1,
    };

    const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/control/connectors") && method === "GET") {
        return new Response(JSON.stringify({ instances: [summaryDto] }), { status: 200 });
      }
      if (url.endsWith("/control/connectors/github") && method === "GET") {
        return new Response(
          JSON.stringify({
            instance: summaryDto,
            definition: {
              transport: "stdio",
              program: "agentinbox-github-mcp",
              args: ["--stdio"],
              enabled: true,
              env: { GITHUB_TOKEN: "{{secret}}" },
              credential_profile: "gh-token",
              idle_ttl_secs: 120,
            },
            bindings: [
              {
                agent_id: "agent-a",
                tools: ["list_issues"],
                events: [
                  {
                    event_name: "pr_review",
                    allowed_argument_keys: ["repo"],
                    allowed_arguments: { repo: "holon-run/holon" },
                    allowed_delivery: ["poll"],
                  },
                ],
              },
            ],
            catalog: {
              synced: true,
              synced_at: "2026-12-13T10:00:00Z",
              server_name: "agentinbox-github-mcp",
              server_version: "1.0.0",
              events_enumerated: true,
              tools: [{ name: "list_issues", description: "List issues" }],
              events: [{ name: "pr_review", description: "PR reviews" }],
            },
          }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/connectors/github") && method === "PUT") {
        return new Response(JSON.stringify(summaryDto), { status: 200 });
      }
      if (url.endsWith("/control/connectors/github/enabled") && method === "PUT") {
        return new Response(JSON.stringify({ ...summaryDto, enabled: false }), { status: 200 });
      }
      if (url.endsWith("/control/connectors/github") && method === "DELETE") {
        return new Response(JSON.stringify({ connector_id: "github", removed: true, removed_bindings: 1 }), { status: 200 });
      }
      if (url.endsWith("/control/connectors") && method === "POST") {
        const body = init?.body ? JSON.parse(String(init.body)) : {};
        if (body.connector_id === "broken") {
          return new Response(
            JSON.stringify({
              instances: [
                {
                  connector_id: "broken",
                  synced: false,
                  error: {
                    code: "connector_command_unavailable",
                    message: "MCP stdio runtime command '/missing' for connector 'broken' was not found",
                  },
                },
              ],
            }),
            { status: 200 },
          );
        }
        return new Response(
          JSON.stringify({ instances: [{ connector_id: "github", synced: true }] }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/connectors") && method === "GET") {
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            items: [
              {
                connector_id: "github",
                transport: "stdio",
                has_credential_profile: true,
                granted_tools: ["list_issues"],
                granted_events: ["pr_review"],
                source: "legacy_migrated",
                access_scope: "direct_and_inherited",
              },
            ],
          }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/connectors/github/binding") && method === "PUT") {
        return new Response(JSON.stringify({ agent_id: "agent-a", connector_id: "github", bound: true }), { status: 200 });
      }
      if (url.endsWith("/control/agents/agent-a/connectors/github/binding") && method === "DELETE") {
        expect(JSON.parse(String(init?.body))).toEqual({ tools: [], events: [] });
        return new Response(JSON.stringify({ agent_id: "agent-a", connector_id: "github", unbound: true }), { status: 200 });
      }
      if (url.endsWith("/control/agents/agent-a/connectors/github/sync") && method === "POST") {
        return new Response(
          JSON.stringify({ instances: [{ connector_id: "github", synced: true }] }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/connectors/github/tools") && method === "GET") {
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            connector_id: "github",
            tools: [{ name: "list_issues", title: "List Issues", description: "List issues" }],
          }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/inbox/subscriptions") && method === "GET") {
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            items: [
              {
                binding_id: "mcp:abc",
                owner_agent_id: "agent-a",
                connector_id: "github",
                event_name: "pr_review",
                arguments: {},
                delivery_mode: "poll",
                status: "active",
                generation: 2,
                notify_policy: "coalesced",
                quiet_window_ms: 1000,
                max_hold_ms: 5000,
                retire_on_terminal: false,
                gap_detected: false,
                last_error: null,
                remote_checkpoint: "cp-1",
                created_at: "2026-12-13T09:00:00Z",
                updated_at: "2026-12-13T10:00:00Z",
                expires_at: null,
              },
              {
                binding_id: "mcp:retired",
                owner_agent_id: "agent-a",
                connector_id: "github",
                event_name: "github.pr.activity",
                arguments: {},
                delivery_mode: "poll",
                status: "paused",
                stop_reason: "retired_on_terminal",
                generation: 1,
                notify_policy: "coalesced",
                quiet_window_ms: 1000,
                max_hold_ms: 5000,
                retire_on_terminal: true,
                gap_detected: false,
                last_error: null,
                remote_checkpoint: "cp-2",
                created_at: "2026-12-13T09:00:00Z",
                updated_at: "2026-12-13T10:05:00Z",
                expires_at: null,
              },
            ],
          }),
          { status: 200 },
        );
      }
      return new Response("not found", { status: 404 });
    }) as unknown as typeof fetch;

    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });

    const connectors = await client.listConnectors();
    expect(connectors).toHaveLength(1);
    expect(connectors[0]).toMatchObject({
      connectorId: "github",
      hasCachedCatalog: true,
      cachedToolCount: 2,
      cachedEventCount: 1,
      bindingCount: 1,
    });

    const detail = await client.getConnector("github");
    expect(detail.definition.transport).toBe("stdio");
    if (detail.definition.transport === "stdio") {
      expect(detail.definition.program).toBe("agentinbox-github-mcp");
      expect(detail.definition.env).toEqual({ GITHUB_TOKEN: "{{secret}}" });
    }
    expect(detail.catalog?.tools).toEqual([{ name: "list_issues", description: "List issues" }]);
    expect(detail.bindings[0].events[0].allowedArguments).toEqual({ repo: "holon-run/holon" });

    expect((await client.putConnector("github", detail.definition)).connectorId).toBe("github");
    expect((await client.setConnectorEnabled("github", false)).enabled).toBe(false);
    expect((await client.syncConnectors("github"))[0]).toEqual({ connectorId: "github", synced: true });
    expect((await client.syncConnectors("broken"))[0]).toEqual({
      connectorId: "broken",
      synced: false,
      error: {
        code: "connector_command_unavailable",
        message: "MCP stdio runtime command '/missing' for connector 'broken' was not found",
      },
    });
    expect(await client.deleteConnector("github")).toEqual({ connectorId: "github", removed: true, removedBindings: 1 });

    const agentConnectors = await client.listAgentConnectors("agent-a");
    expect(agentConnectors[0].grantedTools).toEqual(["list_issues"]);
    expect(agentConnectors[0].source).toBe("legacy_migrated");
    expect(agentConnectors[0].accessScope).toBe("direct_and_inherited");
    expect((await client.upsertAgentConnectorBinding("agent-a", "github", { tools: ["*"], events: [] })).bound).toBe(true);
    expect((await client.removeAgentConnectorBinding("agent-a", "github")).unbound).toBe(true);
    expect((await client.syncAgentConnector("agent-a", "github"))[0].synced).toBe(true);
    expect((await client.listAgentConnectorTools("agent-a", "github"))[0].name).toBe("list_issues");
    const subs = await client.listAgentInboxSubscriptions("agent-a");
    expect(subs[0]).toMatchObject({
      bindingId: "mcp:abc",
      connectorId: "github",
      eventName: "pr_review",
      status: "active",
      stopReason: null,
    });
    expect(subs[1]).toMatchObject({
      bindingId: "mcp:retired",
      connectorId: "github",
      eventName: "github.pr.activity",
      status: "paused",
      stopReason: "retired_on_terminal",
      lastError: null,
    });
  });

  it("handles per-agent inbox webhook list, ensure, rotate, and revoke", async () => {
    const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/control/agents/agent-a/inbox/webhooks") && method === "GET") {
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            callback_base_url_is_loopback: true,
            items: [
              {
                binding_id: "wh:1",
                webhook_name: "ci-hook",
                status: "active",
                generation: 2,
                notify_policy: "coalesced",
                quiet_window_ms: 2000,
                max_hold_ms: 10000,
                token_fingerprint: "iwh_deadbeef1234",
                callback_base_url_is_loopback: true,
                gap_detected: false,
                last_error: null,
                created_at: "2026-12-14T11:14:53.123456Z",
                updated_at: "2026-12-14T12:00:00Z",
              },
              {
                binding_id: "wh:legacy",
                webhook_name: "legacy-hook",
                status: "active",
                generation: 1,
                notify_policy: "quiet",
                quiet_window_ms: 0,
                max_hold_ms: 0,
                token_fingerprint: "iwh_legacy_fp001",
                callback_base_url_is_loopback: true,
                gap_detected: false,
                last_error: null,
              },
              {
                binding_id: "wh:bad-ts",
                webhook_name: "bad-ts-hook",
                status: "degraded",
                generation: 1,
                notify_policy: "coalesced",
                quiet_window_ms: 0,
                max_hold_ms: 0,
                token_fingerprint: "iwh_badts_fp0001",
                callback_base_url_is_loopback: true,
                gap_detected: false,
                last_error: "delivery failed",
                created_at: "not-a-timestamp",
                updated_at: "2026-02-30T10:00:00Z",
              },
            ],
          }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/inbox/webhooks/ensure") && method === "POST") {
        expect(JSON.parse(String(init?.body))).toEqual({
          name: "ci-hook",
          policy: "coalesced",
          quiet_window_ms: 1500,
          max_hold_ms: 8000,
        });
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            binding_id: "wh:1",
            webhook_name: "ci-hook",
            webhook_url: "https://runtime.example/api/inbox/webhooks/iwh_secret_created",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_secret_creat",
            rotated: false,
          }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/inbox/webhooks/rotate") && method === "POST") {
        expect(JSON.parse(String(init?.body))).toEqual({ name: "ci-hook" });
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            binding_id: "wh:1",
            webhook_name: "ci-hook",
            webhook_url: "https://runtime.example/api/inbox/webhooks/iwh_secret_rotated",
            status: "active",
            generation: 2,
            token_fingerprint: "iwh_secret_rotat",
            rotated: true,
          }),
          { status: 200 },
        );
      }
      if (url.endsWith("/control/agents/agent-a/inbox/webhooks/revoke") && method === "POST") {
        expect(JSON.parse(String(init?.body))).toEqual({ name: "ci-hook" });
        return new Response(
          JSON.stringify({
            ok: true,
            agent_id: "agent-a",
            binding_id: "wh:1",
            webhook_name: "ci-hook",
            status: "revoked",
            generation: 3,
          }),
          { status: 200 },
        );
      }
      return new Response("not found", { status: 404 });
    }) as unknown as typeof fetch;

    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });

    const listed = await client.listAgentInboxWebhooks("agent-a");
    expect(listed.callbackBaseUrlIsLoopback).toBe(true);
    expect(listed.items).toHaveLength(3);
    expect(listed.items[0]).toMatchObject({
      bindingId: "wh:1",
      webhookName: "ci-hook",
      notifyPolicy: "coalesced",
      quietWindowMs: 2000,
      maxHoldMs: 10000,
      tokenFingerprint: "iwh_deadbeef1234",
      createdAt: "2026-12-14T11:14:53.123456Z",
      updatedAt: "2026-12-14T12:00:00Z",
    });
    // Older daemon without timestamp fields maps cleanly to null without inferring.
    expect(listed.items[1]).toMatchObject({
      bindingId: "wh:legacy",
      createdAt: null,
      updatedAt: null,
    });
    // Invalid or impossible RFC 3339 timestamps map to null.
    expect(listed.items[2]).toMatchObject({
      bindingId: "wh:bad-ts",
      createdAt: null,
      updatedAt: null,
    });

    const ensured = await client.ensureAgentInboxWebhook("agent-a", {
      name: "ci-hook",
      policy: "coalesced",
      quietWindowMs: 1500,
      maxHoldMs: 8000,
    });
    expect(ensured.webhookUrl).toBe("https://runtime.example/api/inbox/webhooks/iwh_secret_created");
    expect(ensured.generation).toBe(1);
    expect(ensured.rotated).toBe(false);

    const rotated = await client.rotateAgentInboxWebhook("agent-a", "ci-hook");
    expect(rotated.rotated).toBe(true);
    expect(rotated.webhookUrl).toBe("https://runtime.example/api/inbox/webhooks/iwh_secret_rotated");

    const revoked = await client.revokeAgentInboxWebhook("agent-a", "ci-hook");
    expect(revoked.status).toBe("revoked");
    expect(revoked.generation).toBe(3);
  });

  it("propagates HTTP errors from inbox webhook list, ensure, rotate, and revoke", async () => {
    const jsonHeaders = { "content-type": "application/json" };
    const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/inbox/webhooks")) {
        return new Response(JSON.stringify({ ok: false, error: "list unavailable" }), {
          status: 503,
          headers: jsonHeaders,
        });
      }
      if (url.endsWith("/inbox/webhooks/ensure")) {
        return new Response(JSON.stringify({ ok: false, error: "forbidden" }), {
          status: 403,
          headers: jsonHeaders,
        });
      }
      if (url.endsWith("/inbox/webhooks/rotate")) {
        return new Response(JSON.stringify({ ok: false, error: "binding not found" }), {
          status: 404,
          headers: jsonHeaders,
        });
      }
      if (url.endsWith("/inbox/webhooks/revoke")) {
        return new Response(JSON.stringify({ ok: false, error: "already revoked" }), {
          status: 409,
          headers: jsonHeaders,
        });
      }
      return new Response("not found", { status: 404 });
    }) as unknown as typeof fetch;

    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });

    await expect(client.listAgentInboxWebhooks("agent-a")).rejects.toThrow(/503|list unavailable/i);
    await expect(client.ensureAgentInboxWebhook("agent-a", { name: "ci" })).rejects.toThrow(/forbidden/i);
    await expect(client.rotateAgentInboxWebhook("agent-a", "ci")).rejects.toThrow(/binding not found/i);
    await expect(client.revokeAgentInboxWebhook("agent-a", "ci")).rejects.toThrow(/already revoked/i);
  });

  it("validates RFC 3339 timestamps across UTC, offsets, fractional seconds, casing, whitespace, and invalid inputs", () => {
    expect(parseRfc3339Timestamp("2026-12-14T11:14:53Z")?.toISOString()).toBe("2026-12-14T11:14:53.000Z");
    expect(parseRfc3339Timestamp("2026-12-14t11:14:53.5z")?.toISOString()).toBe("2026-12-14T11:14:53.500Z");
    expect(parseRfc3339Timestamp("2026-12-14T11:14:53.123456789Z")?.toISOString()).toBe("2026-12-14T11:14:53.123Z");
    expect(parseRfc3339Timestamp("2026-12-14T19:14:53+08:00")?.toISOString()).toBe("2026-12-14T11:14:53.000Z");
    expect(parseRfc3339Timestamp("2026-12-14T05:44:53-05:30")?.toISOString()).toBe("2026-12-14T11:14:53.000Z");
    expect(normalizeOptionalRfc3339Timestamp("  2026-12-14T19:14:53+08:00  ")).toBe("2026-12-14T19:14:53+08:00");

    for (const bad of [
      undefined,
      null,
      12345,
      "",
      "   ",
      "not-a-timestamp",
      "2026-12-14",
      "2026-12-14T11:14:53",
      "2026-02-30T11:14:53Z",
      "2026-12-14T24:00:00Z",
      "2026-12-14T11:14:53+24:00",
    ]) {
      expect(parseRfc3339Timestamp(bad)).toBeNull();
      expect(normalizeOptionalRfc3339Timestamp(bad)).toBeNull();
    }
  });

  it("projects non-exclusive workspace intent and marks legacy exclusive_write payloads explicitly", async () => {
    const modernState = agentStateFixture("agent-modern");
    modernState.workspace.workspaces = [
      {
        workspace_id: "ws_1",
        workspace_anchor: "/repo",
        execution_root_id: "er_1",
        execution_root: "/repo",
        projection_kind: "canonical_root",
        is_active: true,
        intent: "write",
        exclusive: false,
        effective_access: "read_write",
        cwd: "/repo",
      },
    ];
    const legacyState = agentStateFixture("agent-legacy");
    legacyState.workspace.workspaces = [
      {
        workspace_id: "ws_1",
        workspace_anchor: "/repo",
        execution_root_id: "er_1",
        execution_root: "/repo",
        projection_kind: "canonical_root",
        is_active: true,
        access_mode: "exclusive_write",
        cwd: "/repo",
      },
    ];

    const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      const body = url.includes("agent-modern") ? modernState : legacyState;
      return new Response(JSON.stringify(body), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }) as unknown as typeof fetch;

    const client = createRuntimeClient({ mode: "remote", baseUrl: "http://example.test:7878", fetchImpl });

    const modern = await client.getAgentState("agent-modern");
    expect(modern.workspaceSummary?.intent).toBe("write");
    expect(modern.workspaceSummary?.exclusive).toBe(false);
    expect(modern.workspaceSummary?.effectiveAccess).toBe("read_write");
    expect(modern.workspaceSummary?.accessMode).toBe("write (non-exclusive)");

    const legacy = await client.getAgentState("agent-legacy");
    expect(legacy.workspaceSummary?.intent).toBeUndefined();
    expect(legacy.workspaceSummary?.exclusive).toBeUndefined();
    expect(legacy.workspaceSummary?.accessMode).toBe("legacy:exclusive_write");
  });
});
