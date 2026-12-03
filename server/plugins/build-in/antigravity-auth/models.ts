import type { ModelDefinition, ModelSupport } from "cursor-byok:model";
import type { PluginContext } from "cursor-byok:plugin";
import type { ResourceSnapshot } from "cursor-byok:resource";
import { type AccountData, accountData, isTokenExpired, refreshAccount } from "./resources.ts";

export const ANTIGRAVITY_PROD_ENDPOINT = "https://cloudcode-pa.googleapis.com";
export const ANTIGRAVITY_DAILY_ENDPOINT = "https://daily-cloudcode-pa.googleapis.com";
export const ANTIGRAVITY_SANDBOX_ENDPOINT = "https://daily-cloudcode-pa.sandbox.googleapis.com";

export const ANTIGRAVITY_ENDPOINTS = [
  ANTIGRAVITY_DAILY_ENDPOINT,
  ANTIGRAVITY_PROD_ENDPOINT,
  ANTIGRAVITY_SANDBOX_ENDPOINT,
];

const FETCH_AVAILABLE_MODELS_PATH = "/v1internal:fetchAvailableModels";
export const ANTIGRAVITY_USER_AGENT =
  "antigravity/hub/2.12.2 (aidev_client; os_type=darwin; arch=arm64; cl=975423596)";

export const ANTIGRAVITY_CLIENT_HEADERS: Record<string, string> = {};

const ANTIGRAVITY_DENYLIST = new Set(["chat_20706", "chat_23310"]);

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null;
}

export function parseAntigravityModels(payload: unknown): ModelDefinition[] {
  const rawModels = object(object(payload)?.models);
  if (!rawModels) return [];

  const models: ModelDefinition[] = [];
  const seen = new Set<string>();

  for (const [modelId, raw] of Object.entries(rawModels)) {
    const id = modelId.trim();
    const model = object(raw);
    if (!id || !model || ANTIGRAVITY_DENYLIST.has(id) || seen.has(id)) continue;
    seen.add(id);

    const displayName = typeof model.displayName === "string" ? model.displayName.trim() : "";
    const maxOutputTokens = typeof model.maxOutputTokens === "number" && model.maxOutputTokens > 0
      ? model.maxOutputTokens
      : 65_536;

    models.push({
      id,
      displayName: displayName || id,
      capabilities: {
        images: model.supportsImages === true || id.includes("gemini") || id.includes("claude"),
      },
      maxOutputTokens,
      privateData: {
        reasoningEfforts: model.supportsThinking === true ? ["low", "medium", "high"] : [],
      },
    });
  }

  return models;
}

async function refreshedAccount(resource: ResourceSnapshot, context: PluginContext) {
  const patch = await refreshAccount(resource, context);
  if (patch.state?.status === "invalid") throw new Error(patch.state.message);
  if (!patch.privateData) throw new Error("Unable to refresh Google authorization for model sync");
  return accountData({ ...resource, privateData: patch.privateData });
}

function fetchModels(endpoint: string, account: AccountData, context: PluginContext) {
  return context.network.fetch(`${endpoint}${FETCH_AVAILABLE_MODELS_PATH}`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${account.accessToken}`,
      "content-type": "application/json",
      accept: "application/json",
      "user-agent": ANTIGRAVITY_USER_AGENT,
      ...ANTIGRAVITY_CLIENT_HEADERS,
    },
    body: JSON.stringify({ project: account.projectId }),
  });
}

export const antigravityModels: ModelSupport = {
  list: async ({ resource }, context): Promise<ModelDefinition[]> => {
    if (!resource) throw new Error("Add a Google account before syncing Antigravity models");
    const account = accountData(resource);
    let refreshed = isTokenExpired(account);
    let credentials = refreshed ? await refreshedAccount(resource, context) : account;
    let failure = "no models returned";

    for (const endpoint of ANTIGRAVITY_ENDPOINTS) {
      let response = await fetchModels(endpoint, credentials, context).catch(() => null);
      if (response?.status === 401 && !refreshed && account.refreshToken) {
        credentials = await refreshedAccount(resource, context);
        refreshed = true;
        response = await fetchModels(endpoint, credentials, context).catch(() => null);
      }
      context.signal.throwIfAborted();

      if (!response) {
        failure = "network request failed";
      } else if (response.status < 200 || response.status >= 300) {
        failure = `HTTP ${response.status}`;
      } else {
        try {
          const models = parseAntigravityModels(JSON.parse(response.body));
          if (models.length > 0) return models;
          failure = "no models returned";
        } catch {
          failure = "invalid model catalog response";
        }
      }
    }

    throw new Error(`Unable to sync Google Antigravity models: ${failure}`);
  },
};
