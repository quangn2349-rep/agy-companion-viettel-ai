import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  DEFAULT_VIETTEL_AI_BASE_URL,
  parseViettelAiModelsResult,
  parseViettelAiStatus,
  parseViettelAiTestPayload,
} from "../src/viettel_ai.ts";

describe("viettel_ai decoders", () => {
  it("parses valid status payload and rejects malformed ones", () => {
    const ok = parseViettelAiStatus({
      data: {
        base_url: DEFAULT_VIETTEL_AI_BASE_URL,
        api_key_configured: true,
        api_key_hint: "sk-...1234",
        enabled_models: ["VAI-1.3", "google/gemma-4-31b"],
        ls_catalog_refreshed: true,
      },
    });
    assert.deepEqual(ok, {
      base_url: DEFAULT_VIETTEL_AI_BASE_URL,
      api_key_configured: true,
      api_key_hint: "sk-...1234",
      enabled_models: ["VAI-1.3", "google/gemma-4-31b"],
      ls_catalog_refreshed: true,
    });
    assert.equal(parseViettelAiStatus({}), null);
    assert.equal(parseViettelAiStatus(null), null);
  });

  it("parses live models list and filters invalid entries", () => {
    const res = parseViettelAiModelsResult({
      models: [
        { id: "VAI-1.3", owned_by: "viettel", context_length: 131072 },
        { id: "   " },
        { bad: true },
        { id: "google/gemma-4-31b" },
      ],
      error: null,
    });
    assert.deepEqual(res, {
      models: [
        { id: "VAI-1.3", owned_by: "viettel", context_length: 131072, max_output_tokens: null },
        { id: "google/gemma-4-31b", owned_by: null, context_length: null, max_output_tokens: null },
      ],
      error: null,
    });
  });

  it("parses test payload", () => {
    const res = parseViettelAiTestPayload({
      ok: true,
      message: "Connected · 2 models available",
      model_count: 2,
      models: [{ id: "VAI-1.3" }],
    });
    assert.equal(res?.ok, true);
    assert.equal(res?.model_count, 2);
    assert.equal(res?.models.length, 1);
    assert.equal(parseViettelAiTestPayload({ ok: "yes" }), null);
  });
});
