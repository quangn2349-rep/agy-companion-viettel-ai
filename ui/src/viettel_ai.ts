import { formatCaughtError } from "./decoder_primitives.ts";
import { el, type TooltipController } from "./dom.ts";
import {
  createApiKeySection,
  createModelChipStrip,
  type ModelChipItem,
} from "./provider_card.ts";
import { FEEDBACK_AUTO_DISMISS_MS, createAutoDismissTimer } from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";

export const VIETTEL_AI_KEY_PORTAL_URL =
  "https://viettelai.vn/model-as-a-service/ui/?page=api-keys";
export const VIETTEL_AI_KEY_PORTAL_DISPLAY = "viettelai.vn/model-as-a-service";
export const DEFAULT_VIETTEL_AI_BASE_URL =
  "https://viettelai.vn/model-as-a-service/v1";

export type ViettelAiModelInfo = {
  id: string;
  owned_by?: string | null;
  context_length?: number | null;
  max_output_tokens?: number | null;
};

export type ViettelAiStatus = {
  base_url: string;
  api_key_configured: boolean;
  api_key_hint: string | null;
  enabled_models: string[];
  ls_catalog_refreshed?: boolean;
};

export type ViettelAiModelsResult = {
  models: ViettelAiModelInfo[];
  error?: string | null;
};

export type ViettelAiTestPayload = {
  ok: boolean;
  message: string;
  model_count: number;
  models: ViettelAiModelInfo[];
};

type CallTool = <K extends AllowedSidecarTool, T>(
  name: K,
  args: SidecarToolArgsMap[K],
  parser: (raw: unknown) => T | null,
) => Promise<SidecarApiOutcome<T>>;

function isObj(raw: unknown): raw is Record<string, unknown> {
  return typeof raw === "object" && raw !== null && !Array.isArray(raw);
}

function payloadOf(raw: unknown): unknown {
  return isObj(raw) && "data" in raw ? raw.data : raw;
}

function parseModelList(raw: unknown): ViettelAiModelInfo[] {
  if (!Array.isArray(raw)) return [];
  const out: ViettelAiModelInfo[] = [];
  for (const item of raw) {
    if (!isObj(item) || typeof item.id !== "string" || !item.id.trim()) continue;
    out.push({
      id: item.id.trim(),
      owned_by: typeof item.owned_by === "string" ? item.owned_by : null,
      context_length:
        typeof item.context_length === "number" && Number.isFinite(item.context_length)
          ? item.context_length
          : null,
      max_output_tokens:
        typeof item.max_output_tokens === "number" && Number.isFinite(item.max_output_tokens)
          ? item.max_output_tokens
          : null,
    });
  }
  return out;
}

export function parseViettelAiStatus(raw: unknown): ViettelAiStatus | null {
  const v = payloadOf(raw);
  if (!isObj(v) || typeof v.api_key_configured !== "boolean") return null;
  if (typeof v.base_url !== "string" || !Array.isArray(v.enabled_models)) return null;
  return {
    base_url: v.base_url,
    api_key_configured: v.api_key_configured,
    api_key_hint: typeof v.api_key_hint === "string" ? v.api_key_hint : null,
    enabled_models: v.enabled_models.filter((m): m is string => typeof m === "string"),
    ls_catalog_refreshed: v.ls_catalog_refreshed === true,
  };
}

export function parseViettelAiModelsResult(raw: unknown): ViettelAiModelsResult | null {
  const v = payloadOf(raw);
  if (!isObj(v)) return null;
  return {
    models: parseModelList(v.models),
    error: typeof v.error === "string" ? v.error : null,
  };
}

export function parseViettelAiTestPayload(raw: unknown): ViettelAiTestPayload | null {
  const v = payloadOf(raw);
  if (!isObj(v) || typeof v.ok !== "boolean" || typeof v.message !== "string") return null;
  return {
    ok: v.ok,
    message: v.message,
    model_count: typeof v.model_count === "number" ? v.model_count : 0,
    models: parseModelList(v.models),
  };
}

export interface ViettelAiCardDeps {
  callTool: CallTool;
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  tooltip: TooltipController;
  canCall?: () => boolean;
  onCatalogMutated?: (lsCacheWarmed: boolean) => void;
  isExternalWriteBusy?: () => boolean;
  onBusyChange?: (busy: boolean) => void;
}

export interface ViettelAiCardController {
  root: HTMLElement;
  refresh: () => Promise<void>;
  update: (externalWriteBusy: boolean) => void;
  destroy: () => void;
}

export function createViettelAiCard(deps: ViettelAiCardDeps): ViettelAiCardController {
  const { callTool, onOpenExternalUrl, tooltip } = deps;
  let status: ViettelAiStatus = {
    base_url: DEFAULT_VIETTEL_AI_BASE_URL,
    api_key_configured: false,
    api_key_hint: null,
    enabled_models: [],
  };
  let discoveredModels: ViettelAiModelInfo[] = [];
  let catalogError: string | null = null;
  let loadingModels = false;
  let keyDraft = "";
  let keyEditOpen = false;
  let clearConfirmOpen = false;
  let searchQuery = "";
  let saving = false;
  let testing = false;
  let clearing = false;
  let togglingModels = false;
  let destroyed = false;
  let keyFeedback: { tone: "ok" | "err" | "info"; text: string } | null = null;
  let modelFeedback: { tone: "ok" | "err" | "info"; text: string } | null = null;
  let externalWriteBusy = false;

  const keyTimer = createAutoDismissTimer();
  const modelTimer = createAutoDismissTimer();

  const canInvoke = (): boolean => (deps.canCall ? deps.canCall() : true);
  const isBusy = (): boolean =>
    saving || testing || clearing || togglingModels || externalWriteBusy;

  const setKeyFeedback = (
    fb: { tone: "ok" | "err" | "info"; text: string } | null,
    autoMs?: number,
  ): void => {
    keyFeedback = fb;
    keyTimer.cancel();
    if (fb && autoMs) {
      keyTimer.schedule(autoMs, () => {
        keyFeedback = null;
        render();
      });
    }
  };

  const setModelFeedback = (
    fb: { tone: "ok" | "err" | "info"; text: string } | null,
    autoMs?: number,
  ): void => {
    modelFeedback = fb;
    modelTimer.cancel();
    if (fb && autoMs) {
      modelTimer.schedule(autoMs, () => {
        modelFeedback = null;
        render();
      });
    }
  };

  const setLocalBusy = (next: boolean): void => {
    deps.onBusyChange?.(next);
  };

  const keySection = createApiKeySection({
    provider: "viettel-ai",
    title: "Viettel AI",
    inputId: "viettel-ai-api-key",
    inputLabel: "Viettel AI API key",
    unconfiguredPlaceholder: "Paste Viettel AI API key (sk-...)",
    replacePlaceholder: "Paste new key to replace",
    confirmClearPrompt: "Remove stored Viettel AI API key?",
    configuredFallbackText: "Configured",
    keyPortalUrl: VIETTEL_AI_KEY_PORTAL_URL,
    keyPortalDisplay: VIETTEL_AI_KEY_PORTAL_DISPLAY,
    getKeyVisibility: "when-editing",
    feedbackTarget: "split-inline-and-line",
    onOpenExternalUrl,
    onDraftChange: (draft) => {
      keyDraft = draft;
    },
    onSaveKey: () => {
      void handleSaveKey();
    },
    onTestConnection: () => {
      void handleTestKey();
    },
    onOpenKeyEdit: () => {
      keyEditOpen = true;
      clearConfirmOpen = false;
      render();
      keySection.focusKeyInput();
    },
    onCancelKeyEdit: () => {
      keyEditOpen = false;
      keyDraft = "";
      keySection.clearKeyInputDom();
      render();
    },
    onToggleClearConfirm: () => {
      clearConfirmOpen = !clearConfirmOpen;
      keyEditOpen = false;
      render();
    },
    onCancelClear: () => {
      clearConfirmOpen = false;
      render();
    },
    onClearKey: () => {
      void handleClearKey();
    },
  });

  // Search & refresh row for live Viettel AI model catalog
  const controlsWrap = el("div", "field-row");
  controlsWrap.style.marginTop = "8px";
  controlsWrap.style.gap = "6px";
  controlsWrap.style.display = "flex";
  controlsWrap.style.alignItems = "center";

  const searchInput = document.createElement("input");
  searchInput.type = "search";
  searchInput.className = "key-input";
  searchInput.placeholder = "Filter Viettel AI models...";
  searchInput.setAttribute("aria-label", "Filter Viettel AI models");
  searchInput.style.flex = "1";
  searchInput.addEventListener("input", () => {
    searchQuery = searchInput.value;
    render();
  });

  const reloadModelsBtn = el("button", "btn btn-sm", "Refresh");
  reloadModelsBtn.type = "button";
  reloadModelsBtn.addEventListener("click", () => {
    void loadModels(true);
  });

  controlsWrap.append(searchInput, reloadModelsBtn);

  const catalogNote = el("p", "hint-text", "");
  catalogNote.hidden = true;

  const chipStrip = createModelChipStrip({
    ariaLabel: "Enabled Viettel AI models",
    tooltip,
    initialCountText: "0 enabled",
    feedbackPlacement: "count",
    onToggleModel: (modelId) => {
      void handleToggleModel(modelId);
    },
    onRestoreDefaultModels: () => {
      void loadModels(true);
    },
  });

  keySection.root.append(controlsWrap, catalogNote, chipStrip.root);

  const buildModelChips = (): ModelChipItem[] => {
    const enabledSet = new Set(status.enabled_models);
    const byId = new Map<string, ViettelAiModelInfo>();
    for (const m of discoveredModels) byId.set(m.id, m);
    for (const id of status.enabled_models) {
      if (!byId.has(id)) byId.set(id, { id });
    }
    const needle = searchQuery.trim().toLowerCase();
    const list = [...byId.values()].filter((m) => {
      if (!needle) return true;
      return (
        m.id.toLowerCase().includes(needle) ||
        (m.owned_by ?? "").toLowerCase().includes(needle)
      );
    });
    list.sort((a, b) => {
      const aOn = enabledSet.has(a.id) ? 0 : 1;
      const bOn = enabledSet.has(b.id) ? 0 : 1;
      if (aOn !== bOn) return aOn - bOn;
      return a.id.localeCompare(b.id);
    });
    return list.slice(0, 64).map((m) => ({
      id: m.id,
      label: m.id,
      tooltip: {
        kind: "info",
        content: {
          title: m.id,
          badge: "Viettel AI",
          publisher: m.owned_by ?? null,
          desc: "Served via Viettel AI Model Hub (OpenAI-compatible).",
          meta: m.context_length ? `${Math.round(m.context_length / 1000)}K context` : "",
        },
      },
    }));
  };

  const render = (): void => {
    if (destroyed) return;
    const canCall = canInvoke();
    const busy = isBusy();
    keySection.update({
      configured: status.api_key_configured,
      apiKeyHint: status.api_key_hint,
      keyEditOpen,
      clearConfirmOpen,
      canCall,
      writeBusy: busy,
      saving,
      testing,
      clearing,
      draft: keyDraft,
      feedback: keyFeedback,
    });

    controlsWrap.hidden = !status.api_key_configured;
    reloadModelsBtn.disabled = !canCall || busy || loadingModels;
    reloadModelsBtn.textContent = loadingModels ? "Loading..." : "Refresh";

    if (status.api_key_configured && catalogError) {
      catalogNote.hidden = false;
      catalogNote.textContent = catalogError;
    } else if (status.api_key_configured && loadingModels && discoveredModels.length === 0) {
      catalogNote.hidden = false;
      catalogNote.textContent = "Loading models from Viettel AI...";
    } else {
      catalogNote.hidden = true;
      catalogNote.textContent = "";
    }

    chipStrip.update({
      visible: status.api_key_configured,
      items: buildModelChips(),
      enabledIds: new Set(status.enabled_models),
      canCall,
      writeBusy: busy,
      feedback: modelFeedback,
    });
  };

  const refresh = async (): Promise<void> => {
    if (!canInvoke() || destroyed) return;
    const res = await callTool("get_viettel_ai", {}, parseViettelAiStatus);
    if (destroyed || !res.ok || !res.data) return;
    status = res.data;
    render();
    if (status.api_key_configured && discoveredModels.length === 0) {
      await loadModels(false);
    }
  };

  const loadModels = async (forceRefresh: boolean): Promise<void> => {
    if (!canInvoke() || destroyed || !status.api_key_configured) return;
    loadingModels = true;
    catalogError = null;
    render();
    try {
      const res = await callTool(
        "get_viettel_ai_models",
        { refresh: forceRefresh },
        parseViettelAiModelsResult,
      );
      if (destroyed) return;
      if (!res.ok || !res.data) {
        catalogError = res.ok ? "Failed to parse Viettel AI models" : res.error;
      } else if (res.data.error) {
        catalogError = res.data.error;
      } else {
        discoveredModels = res.data.models;
        catalogError = null;
      }
    } catch (err) {
      if (!destroyed) catalogError = formatCaughtError(err);
    } finally {
      loadingModels = false;
      render();
    }
  };

  const handleSaveKey = async (): Promise<void> => {
    const trimmed = keyDraft.trim();
    if (!trimmed || !canInvoke() || isBusy()) return;
    saving = true;
    setLocalBusy(true);
    setKeyFeedback(null);
    render();
    try {
      const res = await callTool(
        "save_viettel_ai",
        { api_key: { set: trimmed } },
        parseViettelAiStatus,
      );
      if (destroyed) return;
      if (!res.ok || !res.data) {
        setKeyFeedback({ tone: "err", text: res.ok ? "Save failed" : res.error });
      } else {
        status = res.data;
        keyDraft = "";
        keyEditOpen = false;
        keySection.clearKeyInputDom();
        setKeyFeedback({ tone: "ok", text: "Key saved" }, FEEDBACK_AUTO_DISMISS_MS);
        deps.onCatalogMutated?.(Boolean(res.data.ls_catalog_refreshed));
        void loadModels(true);
      }
    } catch (err) {
      if (!destroyed) setKeyFeedback({ tone: "err", text: formatCaughtError(err) });
    } finally {
      saving = false;
      setLocalBusy(false);
      render();
    }
  };

  const handleTestKey = async (): Promise<void> => {
    if (!canInvoke() || isBusy()) return;
    testing = true;
    setLocalBusy(true);
    setKeyFeedback(null);
    render();
    try {
      const res = await callTool("test_viettel_ai", {}, parseViettelAiTestPayload);
      if (destroyed) return;
      if (!res.ok || !res.data) {
        setKeyFeedback({ tone: "err", text: res.ok ? "Test failed" : res.error });
      } else if (res.data.ok) {
        discoveredModels = res.data.models;
        catalogError = null;
        setKeyFeedback({ tone: "ok", text: res.data.message }, FEEDBACK_AUTO_DISMISS_MS);
      } else {
        setKeyFeedback({ tone: "err", text: res.data.message });
      }
    } catch (err) {
      if (!destroyed) setKeyFeedback({ tone: "err", text: formatCaughtError(err) });
    } finally {
      testing = false;
      setLocalBusy(false);
      render();
    }
  };

  const handleClearKey = async (): Promise<void> => {
    if (!canInvoke() || isBusy()) return;
    clearing = true;
    setLocalBusy(true);
    setKeyFeedback(null);
    render();
    try {
      const res = await callTool(
        "save_viettel_ai",
        { api_key: "clear" },
        parseViettelAiStatus,
      );
      if (destroyed) return;
      if (!res.ok || !res.data) {
        setKeyFeedback({ tone: "err", text: res.ok ? "Clear failed" : res.error });
      } else {
        status = res.data;
        discoveredModels = [];
        catalogError = null;
        clearConfirmOpen = false;
        keyDraft = "";
        keySection.clearKeyInputDom();
        setKeyFeedback({ tone: "info", text: "Key removed" }, FEEDBACK_AUTO_DISMISS_MS);
        deps.onCatalogMutated?.(Boolean(res.data.ls_catalog_refreshed));
      }
    } catch (err) {
      if (!destroyed) setKeyFeedback({ tone: "err", text: formatCaughtError(err) });
    } finally {
      clearing = false;
      setLocalBusy(false);
      render();
    }
  };

  const handleToggleModel = async (modelId: string): Promise<void> => {
    if (!canInvoke() || isBusy()) return;
    const current = new Set(status.enabled_models);
    if (current.has(modelId)) current.delete(modelId);
    else current.add(modelId);
    const next = [...current];
    togglingModels = true;
    setLocalBusy(true);
    render();
    try {
      const res = await callTool(
        "save_viettel_ai",
        { enabled_models: next },
        parseViettelAiStatus,
      );
      if (destroyed) return;
      if (!res.ok || !res.data) {
        setModelFeedback({ tone: "err", text: res.ok ? "Update failed" : res.error });
      } else {
        status = res.data;
        setModelFeedback({ tone: "ok", text: "Saved" }, FEEDBACK_AUTO_DISMISS_MS);
        deps.onCatalogMutated?.(Boolean(res.data.ls_catalog_refreshed));
      }
    } catch (err) {
      if (!destroyed) setModelFeedback({ tone: "err", text: formatCaughtError(err) });
    } finally {
      togglingModels = false;
      setLocalBusy(false);
      render();
    }
  };

  render();

  return {
    root: keySection.root,
    refresh,
    update: (extBusy: boolean) => {
      externalWriteBusy = extBusy;
      render();
    },
    destroy: () => {
      destroyed = true;
      keyTimer.cancel();
      modelTimer.cancel();
      chipStrip.destroy();
    },
  };
}
