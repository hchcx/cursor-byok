import type {
  JsonValue,
  NetworkEventStream,
  NetworkResponse,
  PluginContext,
} from "cursor-byok:plugin";
import type { LlmRequest, ModelEvent } from "cursor-byok:provider";
import type { ResourceSnapshot } from "cursor-byok:resource";
import { antigravityModels } from "./models.ts";
import { antigravityProvider, isQuotaError } from "./provider.ts";
import { RESOURCE_TYPE } from "./resources.ts";

function assert(condition: unknown, message = "assertion failed"): asserts condition {
  if (!condition) throw new Error(message);
}

function assertEquals(actual: unknown, expected: unknown): void {
  const left = JSON.stringify(actual);
  const right = JSON.stringify(expected);
  if (left !== right) throw new Error(`expected ${right}, received ${left}`);
}

type RequestInit = { body?: string; headers?: Record<string, string> };
type FetchHandler = (url: string, init?: RequestInit) => NetworkResponse;
type StreamHandler = (url: string, init?: RequestInit) => NetworkEventStream;

function context(handlers: { fetch?: FetchHandler; stream?: StreamHandler }): PluginContext {
  return {
    network: {
      fetch: (url, init) => {
        if (!handlers.fetch) throw new Error("fetch was not expected");
        return Promise.resolve(handlers.fetch(url, init));
      },
      stream: (url, init) => {
        if (!handlers.stream) throw new Error("stream was not expected");
        return Promise.resolve(handlers.stream(url, init));
      },
    },
    signal: new AbortController().signal,
  };
}

function snapshot(privateData: JsonValue): ResourceSnapshot {
  return {
    id: "resource-1",
    type: RESOURCE_TYPE,
    key: "antigravity:user-1",
    privateData,
    state: { status: "ready" },
  };
}

async function* sse(lines: string[]): AsyncGenerator<string> {
  for (const line of lines) yield line;
}

function request(): LlmRequest {
  return {
    instructions: "You are an AI coding assistant.",
    messages: [{ role: "user", content: [{ type: "text", text: "Hello" }] }],
    tools: [],
    reasoning: { enabled: true, effort: "medium" },
    latency: "standard",
    maxOutputTokens: 65536,
    cacheKey: "conv-1",
  };
}

Deno.test("model sync uses the Google account catalog, including Gemini 4 variants", async () => {
  const models = await antigravityModels.list(
    { resource: snapshot({ accessToken: "mock-token", projectId: "test-project" }) },
    context({
      fetch: (url, init) => {
        assert(url.endsWith(":fetchAvailableModels"));
        assertEquals(JSON.parse(init?.body ?? "{}"), { project: "test-project" });
        return {
          status: 200,
          headers: {},
          body: JSON.stringify({
            models: {
              "gemini-4-neon-xhigh": {
                displayName: "Gemini 4 Neon (Extra)",
                supportsThinking: true,
              },
              "gemini-4-hydrogen": { displayName: "Gemini 4 Hydrogen" },
            },
          }),
        };
      },
    }),
  );
  assertEquals(models.map((model) => model.id), ["gemini-4-neon-xhigh", "gemini-4-hydrogen"]);
});

Deno.test("model sync refreshes an expired Google access token", async () => {
  const models = await antigravityModels.list(
    {
      resource: snapshot({
        accessToken: "expired-access-token",
        refreshToken: "mock-refresh-token",
        expiresAtMs: Date.now() - 1000,
      }),
    },
    context({
      fetch: (url, init) => {
        if (url === "https://oauth2.googleapis.com/token") {
          return { status: 200, headers: {}, body: '{"access_token":"new-access-token"}' };
        }
        if (init?.headers?.authorization !== "Bearer new-access-token") {
          return { status: 401, headers: {}, body: "" };
        }
        return {
          status: 200,
          headers: {},
          body: url.endsWith(":loadCodeAssist")
            ? '{"cloudaicompanionProject":"current-project"}'
            : '{"models":{"gemini-4-carbon":{"displayName":"Gemini 4 Carbon"}}}',
        };
      },
    }),
  );
  assertEquals(models.map((model) => model.id), ["gemini-4-carbon"]);
});

Deno.test("model sync reports an empty or failed upstream catalog", async () => {
  try {
    await antigravityModels.list(
      { resource: snapshot({ accessToken: "mock-token" }) },
      context({
        fetch: (url) =>
          url.startsWith("https://daily-cloudcode-pa.googleapis.com/")
            ? { status: 200, headers: {}, body: '{"models":{}}' }
            : { status: 503, headers: {}, body: "" },
      }),
    );
  } catch (error) {
    assert(
      error instanceof Error && error.message.includes("Unable to sync Google Antigravity models"),
    );
    return;
  }
  throw new Error("expected model sync to fail");
});

Deno.test("provider parses usage metadata including cachedContentTokenCount as cacheReadTokens", async () => {
  let requestBody = "";
  let requestHeaders: Record<string, string> = {};
  const events: ModelEvent[] = [];

  const result = await antigravityProvider.invoke(
    {
      model: {
        id: "gemini-3.7-flash-medium",
        displayName: "Gemini 3.7 Flash Medium",
        privateData: {},
      },
      resource: snapshot({
        accessToken: "mock-access-token",
        refreshToken: "mock-refresh-token",
        expiresAt: Date.now() + 3600_000,
        projectId: "test-project-123",
      }),
      request: request(),
    },
    { emit: (event) => events.push(event) },
    context({
      stream: (url, init) => {
        assert(url.includes("/v1internal:streamGenerateContent?alt=sse"));
        requestBody = init?.body ?? "";
        requestHeaders = init?.headers ?? {};
        return {
          status: 200,
          headers: {},
          lines: sse([
            'data: {"response":{"candidates":[{"content":{"parts":[{"thought":true,"text":"Thinking..."}]}}]}}',
            'data: {"response":{"candidates":[{"content":{"parts":[{"text":"Hello world"}]}}]}}',
            'data: {"response":{"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":120,"candidatesTokenCount":15,"totalTokenCount":135,"cachedContentTokenCount":80}}}',
          ]),
        };
      },
    }),
  );

  assertEquals(result, { status: "completed" });
  assertEquals(requestHeaders["authorization"], "Bearer mock-access-token");
  assertEquals(requestHeaders.accept, "text/event-stream");
  assert(!("session-id" in requestHeaders), "Codex-only session-id header was sent");
  assert(!("thread-id" in requestHeaders), "Codex-only thread-id header was sent");
  assert(!("x-client-request-id" in requestHeaders), "request-id header was reused as cache key");
  const body = JSON.parse(requestBody) as Record<string, unknown>;
  assertEquals(body.project, "test-project-123");
  assertEquals(body.model, "gemini-3.7-flash-medium");
  assert(!("sessionId" in body), "unsupported sessionId field was sent");
  assert(!("conversationId" in body), "unsupported conversationId field was sent");

  assertEquals(events, [
    { type: "thinking-start" },
    { type: "thinking-delta", text: "Thinking..." },
    { type: "thinking-end" },
    { type: "text-start" },
    { type: "text-delta", text: "Hello world" },
    { type: "text-end" },
    {
      type: "usage",
      usage: {
        inputTokens: 120,
        outputTokens: 15,
        totalTokens: 135,
        cacheReadTokens: 80,
        cacheWriteTokens: null,
        reasoningTokens: null,
      },
    },
    { type: "done", reason: "stop" },
  ]);
});

Deno.test("isQuotaError identifies rate limits and quota exhaustion", () => {
  assert(isQuotaError("RESOURCE_EXHAUSTED: quota exceeded"));
  assert(isQuotaError("Rate limit exceeded for model"));
  assert(isQuotaError("HTTP 429 Too Many Requests"));
  assert(!isQuotaError("Invalid authorization header"));
});
