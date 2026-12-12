use crate::editors::StrataModelInfo;
use chrono::Local;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const EXT_ID: &str = "local.strata-copilot-provider";
pub const EXT_VERSION: &str = "0.1.0";
pub const EXT_FOLDER: &str = "local.strata-copilot-provider-0.1.0";

const PACKAGE_JSON: &str = r#"{
  "name": "strata-copilot-provider",
  "displayName": "Strata for Copilot Chat",
  "description": "Use local Strata models directly in GitHub Copilot Chat's model picker with streaming, tool calling, vision, thinking, and live VRAM controls.",
  "version": "0.1.0",
  "publisher": "local",
  "license": "MIT",
  "engines": {
    "vscode": "^1.104.0"
  },
  "categories": [
    "AI",
    "Chat"
  ],
  "keywords": [
    "strata",
    "copilot",
    "chat",
    "language model",
    "local llm"
  ],
  "activationEvents": [
    "onStartupFinished"
  ],
  "main": "./extension.js",
  "contributes": {
    "languageModelChatProviders": [
      {
        "vendor": "strata",
        "displayName": "Strata"
      }
    ],
    "commands": [
      {
        "command": "strata-copilot.openMenu",
        "title": "Strata: Manage Models & VRAM"
      },
      {
        "command": "strata-copilot.refreshModels",
        "title": "Strata: Refresh Available Models"
      },
      {
        "command": "strata-copilot.unloadModel",
        "title": "Strata: Unload Model (Free VRAM)"
      },
      {
        "command": "strata-copilot.openWebUI",
        "title": "Strata: Open Web UI"
      }
    ],
    "configuration": {
      "title": "Strata for Copilot Chat",
      "properties": {
        "strata-copilot.serverUrl": {
          "type": "string",
          "default": "http://127.0.0.1:8081",
          "description": "Base URL of the local Strata server."
        },
        "strata-copilot.apiKey": {
          "type": "string",
          "default": "",
          "scope": "machine",
          "description": "Optional API key if Strata is launched with an API key."
        },
        "strata-copilot.maxOutputTokens": {
          "type": "number",
          "default": 32768,
          "minimum": 256,
          "description": "Maximum output tokens advertised per model in Copilot Chat."
        },
        "strata-copilot.requestTimeoutMs": {
          "type": "number",
          "default": 600000,
          "minimum": 10000,
          "description": "HTTP request timeout in milliseconds."
        },
        "strata-copilot.enableToolCalling": {
          "type": "boolean",
          "default": true,
          "description": "Advertise tool calling / Agent Mode support for Strata models."
        },
        "strata-copilot.showThinking": {
          "type": "boolean",
          "default": true,
          "description": "Stream reasoning_content into Copilot Chat's collapsible thinking block."
        },
        "strata-copilot.pollIntervalSec": {
          "type": "number",
          "default": 15,
          "minimum": 0,
          "description": "Status bar and model-list refresh interval in seconds (0 disables background polling)."
        }
      }
    }
  }
}
"#;

const EXTENSION_JS: &str = r#""use strict";

const crypto = require("crypto");
const fs = require("fs");
const path = require("path");

/** @type {typeof import('vscode') | null} */
let vscode = null;
try {
  vscode = require("vscode");
} catch {
  // Allows standalone Node.js syntax/unit checks outside VS Code.
}

function getConfig() {
  const cfg = vscode ? vscode.workspace.getConfiguration("strata-copilot") : null;
  const rawUrl = (cfg ? cfg.get("serverUrl", "http://127.0.0.1:8081") : "http://127.0.0.1:8081") || "http://127.0.0.1:8081";
  return {
    serverUrl: rawUrl.replace(/\/+$/, "").replace(/\/v1$/i, ""),
    apiKey: (cfg ? cfg.get("apiKey", "") : "") || "",
    maxOutputTokens: Math.max(256, Number(cfg ? cfg.get("maxOutputTokens", 32768) : 32768) || 32768),
    requestTimeoutMs: Math.max(10000, Number(cfg ? cfg.get("requestTimeoutMs", 600000) : 600000) || 600000),
    enableToolCalling: Boolean(cfg ? cfg.get("enableToolCalling", true) : true),
    showThinking: Boolean(cfg ? cfg.get("showThinking", true) : true),
    pollIntervalSec: Math.max(0, Number(cfg ? cfg.get("pollIntervalSec", 15) : 15) || 0),
  };
}

function authHeaders(apiKey, extra = {}) {
  const headers = { ...extra };
  if (apiKey) {
    headers["Authorization"] = `Bearer ${apiKey}`;
  }
  return headers;
}

function loadConfiguredCatalog() {
  try {
    const filePath = path.join(__dirname, "configured-models.json");
    if (!fs.existsSync(filePath)) return [];
    const parsed = JSON.parse(fs.readFileSync(filePath, "utf8"));
    return Array.isArray(parsed.models) ? parsed.models : [];
  } catch {
    return [];
  }
}

function isTextPart(part) {
  if (!part || typeof part !== "object") return false;
  if (vscode && vscode.LanguageModelTextPart && part instanceof vscode.LanguageModelTextPart) return true;
  return typeof part.value === "string" && !("callId" in part) && !("mimeType" in part);
}

function isToolCallPart(part) {
  if (!part || typeof part !== "object") return false;
  if (vscode && vscode.LanguageModelToolCallPart && part instanceof vscode.LanguageModelToolCallPart) return true;
  return typeof part.callId === "string" && typeof part.name === "string" && Object.prototype.hasOwnProperty.call(part, "input");
}

function isToolResultPart(part) {
  if (!part || typeof part !== "object") return false;
  if (vscode && vscode.LanguageModelToolResultPart && part instanceof vscode.LanguageModelToolResultPart) return true;
  return typeof part.callId === "string" && Array.isArray(part.content);
}

function isDataPart(part) {
  if (!part || typeof part !== "object") return false;
  if (vscode && vscode.LanguageModelDataPart && part instanceof vscode.LanguageModelDataPart) return true;
  return typeof part.mimeType === "string" && part.data instanceof Uint8Array;
}

function isThinkingPart(part) {
  if (!part || typeof part !== "object") return false;
  if (vscode && vscode.LanguageModelThinkingPart && part instanceof vscode.LanguageModelThinkingPart) return true;
  return false;
}

function extractToolResultText(contentParts) {
  const chunks = [];
  for (const item of contentParts || []) {
    if (typeof item === "string") {
      chunks.push(item);
    } else if (isTextPart(item)) {
      chunks.push(item.value);
    } else if (isDataPart(item)) {
      if (item.mimeType.startsWith("text/") || item.mimeType.includes("json")) {
        chunks.push(Buffer.from(item.data).toString("utf8"));
      } else {
        chunks.push(`[binary data: ${item.mimeType}, ${item.data.byteLength} bytes]`);
      }
    } else if (item && typeof item === "object" && typeof item.value === "string") {
      chunks.push(item.value);
    }
  }
  return chunks.join("\n");
}

function roleToString(role) {
  if (vscode && vscode.LanguageModelChatMessageRole) {
    if (role === vscode.LanguageModelChatMessageRole.User) return "user";
    if (role === vscode.LanguageModelChatMessageRole.Assistant) return "assistant";
  }
  if (role === 1 || role === "user") return "user";
  if (role === 2 || role === "assistant") return "assistant";
  if (role === 3 || role === "system") return "system";
  return "user";
}

function convertMessages(messages) {
  const out = [];
  for (const msg of messages || []) {
    const role = roleToString(msg.role);
    const parts = Array.isArray(msg.content) ? msg.content : [msg.content];

    if (role === "assistant") {
      const textBuf = [];
      const toolCalls = [];
      for (const part of parts) {
        if (typeof part === "string") {
          textBuf.push(part);
        } else if (isThinkingPart(part)) {
          continue;
        } else if (isToolCallPart(part)) {
          let argsStr = "{}";
          try {
            argsStr = typeof part.input === "string" ? part.input : JSON.stringify(part.input ?? {});
          } catch {
            argsStr = "{}";
          }
          toolCalls.push({
            id: part.callId || `call_${crypto.randomBytes(6).toString("hex")}`,
            type: "function",
            function: { name: part.name, arguments: argsStr },
          });
        } else if (isTextPart(part)) {
          textBuf.push(part.value);
        }
      }
      const entry = { role: "assistant", content: textBuf.join("") };
      if (toolCalls.length > 0) {
        entry.tool_calls = toolCalls;
        if (!entry.content) entry.content = null;
      }
      if (entry.content !== "" || toolCalls.length > 0) out.push(entry);
      continue;
    }

    if (role === "system") {
      const text = parts.map((p) => (typeof p === "string" ? p : isTextPart(p) ? p.value : "")).join("");
      if (text) out.push({ role: "system", content: text });
      continue;
    }

    const toolResults = [];
    const contentBlocks = [];
    let hasImage = false;
    for (const part of parts) {
      if (typeof part === "string") {
        if (part) contentBlocks.push({ type: "text", text: part });
      } else if (isToolResultPart(part)) {
        toolResults.push({
          role: "tool",
          tool_call_id: part.callId,
          content: extractToolResultText(part.content),
        });
      } else if (isDataPart(part)) {
        if (part.mimeType.startsWith("image/")) {
          hasImage = true;
          const b64 = Buffer.from(part.data).toString("base64");
          contentBlocks.push({ type: "image_url", image_url: { url: `data:${part.mimeType};base64,${b64}` } });
        } else if (part.mimeType.startsWith("text/") || part.mimeType.includes("json")) {
          contentBlocks.push({ type: "text", text: Buffer.from(part.data).toString("utf8") });
        }
      } else if (isTextPart(part)) {
        if (part.value) contentBlocks.push({ type: "text", text: part.value });
      }
    }

    for (const tr of toolResults) out.push(tr);
    if (contentBlocks.length > 0) {
      if (hasImage) out.push({ role: "user", content: contentBlocks });
      else out.push({ role: "user", content: contentBlocks.map((b) => b.text).join("") });
    }
  }
  return out;
}

function convertTools(tools) {
  if (!Array.isArray(tools) || tools.length === 0) return undefined;
  return tools.map((t) => {
    const schema = t.inputSchema && typeof t.inputSchema === "object" ? { ...t.inputSchema } : {};
    if (!schema.type) schema.type = "object";
    if (schema.type === "object" && !schema.properties) schema.properties = {};
    return {
      type: "function",
      function: { name: t.name, description: t.description || "", parameters: schema },
    };
  });
}

function safeParseToolArgs(rawArgs) {
  if (!rawArgs || typeof rawArgs !== "string") return {};
  const trimmed = rawArgs.trim();
  if (!trimmed) return {};
  try {
    const parsed = JSON.parse(trimmed);
    return parsed && typeof parsed === "object" ? parsed : { value: parsed };
  } catch {
    return { _raw: trimmed };
  }
}

async function parseSseStream(bodyStream, handlers) {
  const reader = bodyStream.getReader();
  const decoder = new TextDecoder("utf-8");
  let buffer = "";
  const pendingCalls = new Map();

  const flushCalls = () => {
    if (pendingCalls.size === 0) return;
    const ordered = [...pendingCalls.entries()].sort((a, b) => a[0] - b[0]);
    for (const [, tc] of ordered) {
      if (!tc.name) continue;
      const callId = tc.id || `call_${crypto.randomBytes(6).toString("hex")}`;
      handlers.onToolCall(callId, tc.name, safeParseToolArgs(tc.arguments));
    }
    pendingCalls.clear();
  };

  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });

      let nl;
      while ((nl = buffer.indexOf("\n")) !== -1) {
        const line = buffer.slice(0, nl).replace(/\r$/, "");
        buffer = buffer.slice(nl + 1);
        if (!line || line.startsWith(":") || !line.startsWith("data:")) continue;
        const payload = line.slice(5).trim();
        if (!payload) continue;
        if (payload === "[DONE]") {
          flushCalls();
          return;
        }
        let chunk;
        try {
          chunk = JSON.parse(payload);
        } catch {
          continue;
        }
        if (chunk.error) {
          throw new Error(`Strata error: ${chunk.error.message || JSON.stringify(chunk.error)}`);
        }
        const choice = chunk.choices && chunk.choices[0];
        if (!choice) continue;
        const delta = choice.delta || {};
        const reasoning = delta.reasoning_content ?? delta.reasoning;
        if (typeof reasoning === "string" && reasoning.length > 0 && handlers.onThinking) {
          handlers.onThinking(reasoning);
        }
        if (typeof delta.content === "string" && delta.content.length > 0) {
          handlers.onText(delta.content);
        }
        if (Array.isArray(delta.tool_calls)) {
          for (const tc of delta.tool_calls) {
            const idx = typeof tc.index === "number" ? tc.index : 0;
            let acc = pendingCalls.get(idx);
            if (!acc) {
              acc = { id: "", name: "", arguments: "" };
              pendingCalls.set(idx, acc);
            }
            if (tc.id) acc.id = tc.id;
            if (tc.function) {
              if (tc.function.name) acc.name += tc.function.name;
              if (typeof tc.function.arguments === "string") acc.arguments += tc.function.arguments;
            }
          }
        }
        if (choice.finish_reason === "tool_calls") flushCalls();
      }
    }
    flushCalls();
  } finally {
    try {
      reader.releaseLock();
    } catch {
      // ignore
    }
  }
}

class StrataLanguageModelProvider {
  constructor(outputChannel, onStatusUpdated) {
    this.output = outputChannel;
    this.onStatusUpdated = onStatusUpdated;
    this._onDidChange = new vscode.EventEmitter();
    this.onDidChangeLanguageModelChatInformation = this._onDidChange.event;
    this.liveModels = [];
    this.lastStatus = null;
    this.lastSignature = "";
  }

  log(msg) {
    if (this.output) {
      this.output.appendLine(`[${new Date().toISOString()}] ${msg}`);
    }
  }

  async fetchStatus(timeoutMs = 4500) {
    const cfg = getConfig();
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(), timeoutMs);
    try {
      const res = await fetch(`${cfg.serverUrl}/v1/status`, {
        headers: authHeaders(cfg.apiKey),
        signal: ac.signal,
      });
      if (!res.ok && res.status !== 503) {
        this.lastStatus = null;
        this.liveModels = [];
        return null;
      }
      const status = await res.json().catch(() => null);
      // Strict identity guard: never collide with Basalt or another server on the same port.
      if (!status || String(status.service || "").toLowerCase() !== "strata") {
        this.lastStatus = null;
        this.liveModels = [];
        return null;
      }
      this.lastStatus = status;

      const mres = await fetch(`${cfg.serverUrl}/v1/models`, {
        headers: authHeaders(cfg.apiKey),
        signal: ac.signal,
      }).catch(() => null);
      if (mres && mres.ok) {
        const mjson = await mres.json().catch(() => ({}));
        this.liveModels = Array.isArray(mjson.data) ? mjson.data : [];
      } else {
        this.liveModels = [];
      }
      return this.lastStatus;
    } catch {
      this.lastStatus = null;
      this.liveModels = [];
      return null;
    } finally {
      clearTimeout(timer);
    }
  }

  mergedModels() {
    const catalog = loadConfiguredCatalog();
    const byId = new Map();

    for (const c of catalog) {
      if (!c || !c.id) continue;
      byId.set(c.id, {
        id: c.id,
        name: c.display_name || c.id,
        n_ctx: Number(c.max_ctx) || 262144,
        max_output: Number(c.max_output) || 32768,
        vision: Boolean(c.vision),
        loaded: false,
        live: false,
      });
    }

    for (const m of this.liveModels) {
      if (!m || !m.id) continue;
      const prev = byId.get(m.id);
      const nCtx = Number(m.meta?.n_ctx || m.limit?.context || m.max_model_len || prev?.n_ctx || 262144);
      const maxOut = Number(m.limit?.output || prev?.max_output || 32768);
      const modalities = Array.isArray(m.architecture?.input_modalities) ? m.architecture.input_modalities : [];
      const hasVision = modalities.includes("image") || Boolean(prev?.vision);
      const isLoaded = m.status?.value === "loaded" || (Boolean(this.lastStatus?.loaded) && this.lastStatus?.model === m.id);
      byId.set(m.id, {
        id: m.id,
        name: prev?.name || m.id,
        n_ctx: nCtx,
        max_output: maxOut,
        vision: hasVision,
        loaded: isLoaded,
        live: true,
      });
    }

    return [...byId.values()];
  }

  async refresh(silent = true) {
    const status = await this.fetchStatus();
    if (this.onStatusUpdated) this.onStatusUpdated(status);
    const merged = this.mergedModels();
    const sig = JSON.stringify(merged.map((m) => [m.id, m.loaded, m.live, m.n_ctx]));
    if (sig !== this.lastSignature) {
      this.lastSignature = sig;
      this.log(`Strata models (${merged.length}): ${merged.map((m) => m.id).join(", ")}`);
      this._onDidChange.fire();
    } else if (!silent) {
      this._onDidChange.fire();
    }
    return status;
  }

  async provideLanguageModelChatInformation(options, _token) {
    const cfg = getConfig();
    if (!options?.silent) {
      await this.fetchStatus(4000);
      if (this.onStatusUpdated) this.onStatusUpdated(this.lastStatus);
    }

    return this.mergedModels().map((m) => {
      const nCtx = m.n_ctx > 0 ? m.n_ctx : 262144;
      const maxOut = Math.min(cfg.maxOutputTokens, Math.max(256, Math.min(m.max_output || cfg.maxOutputTokens, Math.floor(nCtx / 2))));
      const maxIn = Math.max(1024, nCtx - maxOut);
      const ctxLabel = `${Math.round(nCtx / 1024)}K ctx`;
      const stateTag = m.loaded ? "Loaded" : m.live ? "Ready" : "Configured";

      return {
        id: m.id,
        name: m.name,
        family: "strata",
        version: "1.0.0",
        detail: `Strata · ${stateTag} · ${ctxLabel}`,
        tooltip: `${m.id} via local Strata (${cfg.serverUrl}) — ${ctxLabel}${m.vision ? ", Vision" : ""}${cfg.enableToolCalling ? ", Tools" : ""}`,
        maxInputTokens: maxIn,
        maxOutputTokens: maxOut,
        isUserSelectable: true,
        capabilities: {
          toolCalling: cfg.enableToolCalling,
          imageInput: Boolean(m.vision),
        },
      };
    });
  }

  async provideLanguageModelChatResponse(model, messages, options, progress, token) {
    const cfg = getConfig();
    const openAiMessages = convertMessages(messages);
    const tools = cfg.enableToolCalling ? convertTools(options?.tools) : undefined;
    const payload = { model: model.id, messages: openAiMessages, stream: true };

    if (tools && tools.length > 0) {
      payload.tools = tools;
      if (vscode.LanguageModelChatToolMode && options?.toolMode === vscode.LanguageModelChatToolMode.Required) {
        payload.tool_choice = "required";
      } else {
        payload.tool_choice = "auto";
      }
    }
    if (options?.modelOptions && typeof options.modelOptions === "object") {
      if (typeof options.modelOptions.temperature === "number") payload.temperature = options.modelOptions.temperature;
      if (typeof options.modelOptions.max_tokens === "number") payload.max_tokens = options.modelOptions.max_tokens;
      if (typeof options.modelOptions.top_p === "number") payload.top_p = options.modelOptions.top_p;
    }

    const ac = new AbortController();
    const timeout = setTimeout(() => ac.abort(new Error("Strata request timed out")), cfg.requestTimeoutMs);
    const cancelSub = token ? token.onCancellationRequested(() => ac.abort(new Error("Cancelled"))) : null;

    try {
      const res = await fetch(`${cfg.serverUrl}/v1/chat/completions`, {
        method: "POST",
        headers: authHeaders(cfg.apiKey, { "Content-Type": "application/json" }),
        body: JSON.stringify(payload),
        signal: ac.signal,
      });
      if (!res.ok) {
        const errText = await res.text().catch(() => "");
        throw new Error(`Strata HTTP ${res.status}: ${errText.slice(0, 400)}`);
      }
      if (!res.body) throw new Error("Strata returned an empty response stream.");

      const canReportThinking = cfg.showThinking && typeof vscode.LanguageModelThinkingPart === "function";
      const thinkingId = `think_${crypto.randomBytes(4).toString("hex")}`;

      await parseSseStream(res.body, {
        onThinking: canReportThinking
          ? (chunk) => {
              try {
                progress.report(new vscode.LanguageModelThinkingPart(chunk, thinkingId));
              } catch {
                // ignore runtime signature mismatch
              }
            }
          : null,
        onText: (text) => progress.report(new vscode.LanguageModelTextPart(text)),
        onToolCall: (callId, name, inputObj) => {
          this.log(`Tool call <- ${name} (${callId})`);
          progress.report(new vscode.LanguageModelToolCallPart(callId, name, inputObj));
        },
      });
      void this.refresh(true);
    } catch (err) {
      if (token && token.isCancellationRequested) return;
      this.log(`ERROR (${model.id}): ${err && err.message ? err.message : String(err)}`);
      throw err;
    } finally {
      clearTimeout(timeout);
      if (cancelSub) cancelSub.dispose();
    }
  }

  async provideTokenCount(_model, text, _token) {
    if (typeof text === "string") return Math.ceil(text.length / 4);
    if (text && typeof text === "object") {
      const parts = Array.isArray(text.content) ? text.content : [text.content];
      let chars = 0;
      let extra = 0;
      for (const p of parts) {
        if (typeof p === "string") chars += p.length;
        else if (isTextPart(p)) chars += p.value.length;
        else if (isToolCallPart(p)) chars += p.name.length + JSON.stringify(p.input ?? {}).length;
        else if (isToolResultPart(p)) chars += extractToolResultText(p.content).length;
        else if (isDataPart(p) && p.mimeType.startsWith("image/")) extra += 1000;
      }
      return Math.ceil(chars / 4) + extra;
    }
    return 0;
  }

  dispose() {
    this._onDidChange.dispose();
  }
}

function updateStatusBar(item, status) {
  const cfg = getConfig();
  if (!status) {
    item.text = "$(layers) Strata: Offline";
    item.tooltip = `Strata server not reachable at ${cfg.serverUrl}. Click to manage.`;
    return;
  }
  if (status.loading) {
    item.text = `$(sync~spin) Strata: Loading ${status.model || "..."}`;
  } else if (status.loaded && status.model) {
    item.text = `$(layers) Strata: ${status.model}`;
  } else {
    item.text = "$(circle-outline) Strata: Unloaded";
  }

  const lines = [`**Strata Local Server** (${cfg.serverUrl})`];
  lines.push(`- Active model: \`${status.loaded ? status.model : "unloaded"}\``);
  if (status.machine && status.machine.gpu) {
    const g = status.machine.gpu;
    lines.push(`- GPU: ${g.name} — ${Math.round(g.used_mib)} / ${Math.round(g.total_mib)} MiB VRAM · ${g.temp_c}°C`);
  }
  if (status.last_timings && typeof status.last_timings.predicted_per_second === "number") {
    lines.push(`- Last speed: ${status.last_timings.predicted_per_second.toFixed(1)} tok/s decode · ${status.last_timings.prompt_per_second.toFixed(0)} tok/s prefill`);
  }
  const md = new vscode.MarkdownString(lines.join("\n"));
  md.isTrusted = true;
  item.tooltip = md;
}

async function postControl(endpoint, body = {}) {
  const cfg = getConfig();
  const res = await fetch(`${cfg.serverUrl}${endpoint}`, {
    method: "POST",
    headers: authHeaders(cfg.apiKey, { "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`HTTP ${res.status}: ${text.slice(0, 300)}`);
  try {
    return JSON.parse(text);
  } catch {
    return { raw: text };
  }
}

function activate(context) {
  const output = vscode.window.createOutputChannel("Strata for Copilot Chat");
  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 94);
  statusBar.command = "strata-copilot.openMenu";
  statusBar.text = "$(sync~spin) Strata...";
  statusBar.show();

  const provider = new StrataLanguageModelProvider(output, (status) => updateStatusBar(statusBar, status));
  const reg = vscode.lm.registerLanguageModelChatProvider("strata", provider);
  output.appendLine("Registered LanguageModelChatProvider for vendor 'strata'.");

  const doUnload = async () => {
    try {
      await postControl("/v1/unload", {});
      await provider.refresh(false);
      vscode.window.showInformationMessage("Strata unloaded (VRAM freed).");
    } catch (err) {
      vscode.window.showErrorMessage(`Strata unload failed: ${err.message}`);
    }
  };

  const doOpenMenu = async () => {
    await provider.refresh(true);
    const items = [
      { label: "$(refresh) Refresh Strata Models in Copilot Chat Picker", action: "refresh" },
      { label: "$(trash) Unload Active Model (Free VRAM)", action: "unload" },
      { label: "$(globe) Open Strata Web UI", action: "web" },
    ];
    const picked = await vscode.window.showQuickPick(items, { placeHolder: "Strata Local Control" });
    if (!picked) return;
    if (picked.action === "refresh") await provider.refresh(false);
    else if (picked.action === "unload") await doUnload();
    else if (picked.action === "web") {
      vscode.env.openExternal(vscode.Uri.parse(getConfig().serverUrl));
    }
  };

  context.subscriptions.push(
    output,
    statusBar,
    provider,
    reg,
    vscode.commands.registerCommand("strata-copilot.openMenu", doOpenMenu),
    vscode.commands.registerCommand("strata-copilot.refreshModels", () => provider.refresh(false)),
    vscode.commands.registerCommand("strata-copilot.unloadModel", doUnload),
    vscode.commands.registerCommand("strata-copilot.openWebUI", () => {
      vscode.env.openExternal(vscode.Uri.parse(getConfig().serverUrl));
    })
  );

  void provider.refresh(true);
  const pollSec = getConfig().pollIntervalSec;
  if (pollSec > 0) {
    const timer = setInterval(() => void provider.refresh(true), pollSec * 1000);
    context.subscriptions.push({ dispose: () => clearInterval(timer) });
  }
}

function deactivate() {}

module.exports = { activate, deactivate, convertMessages, convertTools, parseSseStream };
"#;

pub fn vscode_extensions_dir() -> Option<PathBuf> {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok()?;
    Some(PathBuf::from(home).join(".vscode").join("extensions"))
}

pub fn extension_install_dir() -> Option<PathBuf> {
    Some(vscode_extensions_dir()?.join(EXT_FOLDER))
}

pub fn is_extension_installed() -> bool {
    extension_install_dir()
        .map(|d| d.join("package.json").is_file() && d.join("extension.js").is_file())
        .unwrap_or(false)
}

pub fn installed_catalog_models() -> Vec<String> {
    let Some(dir) = extension_install_dir() else {
        return Vec::new();
    };
    let Ok(txt) = fs::read_to_string(dir.join("configured-models.json")) else {
        return Vec::new();
    };
    serde_json::from_str::<Value>(&txt)
        .ok()
        .and_then(|v| {
            v.get("models")?
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m.get("id").and_then(|s| s.as_str()).map(String::from))
                        .collect()
                })
        })
        .unwrap_or_default()
}

pub fn install_or_update_extension(
    models: &[StrataModelInfo],
    server_url: &str,
) -> Result<PathBuf, String> {
    let ext_root = vscode_extensions_dir()
        .ok_or_else(|| "Cannot determine USERPROFILE/.vscode/extensions path".to_string())?;
    install_or_update_extension_in(&ext_root, models, server_url)
}

pub fn install_or_update_extension_in(
    ext_root: &Path,
    models: &[StrataModelInfo],
    server_url: &str,
) -> Result<PathBuf, String> {
    let ext_dir = ext_root.join(EXT_FOLDER);
    fs::create_dir_all(&ext_dir)
        .map_err(|e| format!("Cannot create VS Code extension dir {}: {e}", ext_dir.display()))?;

    fs::write(ext_dir.join("package.json"), PACKAGE_JSON)
        .map_err(|e| format!("Cannot write package.json: {e}"))?;
    fs::write(ext_dir.join("extension.js"), EXTENSION_JS)
        .map_err(|e| format!("Cannot write extension.js: {e}"))?;

    let catalog = json!({
        "server_url": server_url.trim_end_matches('/'),
        "updated_at": Local::now().to_rfc3339(),
        "models": models.iter().map(|m| json!({
            "id": m.id,
            "display_name": m.display_name,
            "max_ctx": m.max_ctx,
            "max_output": m.max_output,
            "vision": m.vision,
            "thinking": m.thinking,
            "effort": m.effort,
        })).collect::<Vec<_>>()
    });
    let catalog_str = serde_json::to_string_pretty(&catalog).map_err(|e| e.to_string())? + "\n";
    fs::write(ext_dir.join("configured-models.json"), catalog_str)
        .map_err(|e| format!("Cannot write configured-models.json: {e}"))?;

    upsert_extensions_registry(ext_root, &ext_dir)?;
    Ok(ext_dir)
}

pub fn remove_extension() -> Result<bool, String> {
    let Some(ext_root) = vscode_extensions_dir() else {
        return Ok(false);
    };
    remove_extension_in(&ext_root)
}

pub fn remove_extension_in(ext_root: &Path) -> Result<bool, String> {
    let ext_dir = ext_root.join(EXT_FOLDER);
    let mut changed = false;
    if ext_dir.exists() {
        fs::remove_dir_all(&ext_dir)
            .map_err(|e| format!("Cannot remove {}: {e}", ext_dir.display()))?;
        changed = true;
    }
    if remove_from_extensions_registry(ext_root)? {
        changed = true;
    }
    Ok(changed)
}

fn vscode_uri_path(p: &Path) -> String {
    let s = p.display().to_string().replace('\\', "/");
    if s.len() >= 2 && s.as_bytes()[1] == b':' {
        let drive = (s.as_bytes()[0] as char).to_ascii_lowercase();
        format!("/{drive}:{}", &s[2..])
    } else if s.starts_with('/') {
        s
    } else {
        format!("/{s}")
    }
}

fn upsert_extensions_registry(ext_root: &Path, ext_dir: &Path) -> Result<(), String> {
    let reg_path = ext_root.join("extensions.json");
    let mut arr: Vec<Value> = if reg_path.is_file() {
        let raw = fs::read_to_string(&reg_path)
            .map_err(|e| format!("Cannot read {}: {e}", reg_path.display()))?;
        serde_json::from_str::<Vec<Value>>(&raw)
            .map_err(|e| format!("Invalid extensions.json: {e}"))?
    } else {
        Vec::new()
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let entry = json!({
        "identifier": { "id": EXT_ID },
        "version": EXT_VERSION,
        "location": {
            "$mid": 1,
            "path": vscode_uri_path(ext_dir),
            "scheme": "file"
        },
        "relativeLocation": EXT_FOLDER,
        "metadata": {
            "isApplicationScoped": false,
            "isMachineScoped": false,
            "isBuiltin": false,
            "installedTimestamp": now_ms,
            "pinned": true,
            "source": "vsix"
        }
    });

    if let Some(slot) = arr.iter_mut().find(|v| {
        v.get("identifier")
            .and_then(|id| id.get("id"))
            .and_then(|s| s.as_str())
            == Some(EXT_ID)
    }) {
        *slot = entry;
    } else {
        arr.push(entry);
    }

    if reg_path.is_file() {
        let ts = Local::now().format("%Y%m%d-%H%M%S");
        let bak = reg_path.with_file_name(format!("extensions.json.strata-bak-{ts}"));
        let _ = fs::copy(&reg_path, bak);
    }
    let out = serde_json::to_string_pretty(&arr).map_err(|e| e.to_string())? + "\n";
    fs::write(&reg_path, out).map_err(|e| format!("Cannot write {}: {e}", reg_path.display()))
}

fn remove_from_extensions_registry(ext_root: &Path) -> Result<bool, String> {
    let reg_path = ext_root.join("extensions.json");
    if !reg_path.is_file() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&reg_path)
        .map_err(|e| format!("Cannot read {}: {e}", reg_path.display()))?;
    let mut arr: Vec<Value> = serde_json::from_str::<Vec<Value>>(&raw)
        .map_err(|e| format!("Invalid extensions.json: {e}"))?;
    let before = arr.len();
    arr.retain(|v| {
        v.get("identifier")
            .and_then(|id| id.get("id"))
            .and_then(|s| s.as_str())
            != Some(EXT_ID)
    });
    if arr.len() == before {
        return Ok(false);
    }
    let ts = Local::now().format("%Y%m%d-%H%M%S");
    let bak = reg_path.with_file_name(format!("extensions.json.strata-bak-{ts}"));
    let _ = fs::copy(&reg_path, bak);
    let out = serde_json::to_string_pretty(&arr).map_err(|e| e.to_string())? + "\n";
    fs::write(&reg_path, out).map_err(|e| format!("Cannot write {}: {e}", reg_path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vscode_extension_install_preserves_basalt_and_removes_cleanly() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("strata_ui_vscode_ext_{nanos}"));
        fs::create_dir_all(&tmp).unwrap();

        let existing = json!([
            {
                "identifier": { "id": "local.basalt-copilot-provider" },
                "version": "0.1.0",
                "relativeLocation": "local.basalt-copilot-provider-0.1.0"
            }
        ]);
        fs::write(tmp.join("extensions.json"), serde_json::to_string_pretty(&existing).unwrap()).unwrap();

        let models = vec![StrataModelInfo {
            id: "qwen4-35b-a3b-compact".into(),
            display_name: "Strata: Qwen4 35B-A3B Compact".into(),
            max_ctx: 262_144,
            max_output: 32_768,
            vision: true,
            thinking: true,
            effort: "high".into(),
            ..Default::default()
        }];
        let installed = install_or_update_extension_in(&tmp, &models, "http://127.0.0.1:8081").unwrap();
        assert!(installed.join("package.json").is_file());
        assert!(installed.join("extension.js").is_file());
        assert!(installed.join("configured-models.json").is_file());

        let reg: Vec<Value> = serde_json::from_str(&fs::read_to_string(tmp.join("extensions.json")).unwrap()).unwrap();
        assert_eq!(reg.len(), 2);
        assert!(reg.iter().any(|e| e["identifier"]["id"] == "local.basalt-copilot-provider"));
        assert!(reg.iter().any(|e| e["identifier"]["id"] == EXT_ID));

        assert!(remove_extension_in(&tmp).unwrap());
        assert!(!installed.exists());
        let reg2: Vec<Value> = serde_json::from_str(&fs::read_to_string(tmp.join("extensions.json")).unwrap()).unwrap();
        assert_eq!(reg2.len(), 1);
        assert_eq!(reg2[0]["identifier"]["id"], "local.basalt-copilot-provider");

        let _ = fs::remove_dir_all(&tmp);
    }
}
