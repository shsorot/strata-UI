#![allow(dead_code)]
use serde::{Deserialize, Deserializer};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GpuInfo {
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub used_mib: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub total_mib: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub util_pct: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub temp_c: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub power_w: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RamInfo {
    #[serde(default, deserialize_with = "null_as_default")]
    pub used_gib: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub total_gib: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MachineInfo {
    #[serde(default)]
    pub gpu: Option<GpuInfo>,
    #[serde(default)]
    pub ram: Option<RamInfo>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LastTimings {
    #[serde(default, deserialize_with = "null_as_default")]
    pub cache_n: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub prompt_n: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub prompt_ms: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub prompt_per_second: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub predicted_n: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub predicted_ms: f64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub predicted_per_second: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct VramControlStatus {
    #[serde(default, deserialize_with = "null_as_default")]
    pub elastic: bool,
    #[serde(default)]
    pub pending: Option<u64>,
    #[serde(default)]
    pub applied: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct V1Status {
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub loaded: bool,
    #[serde(default, deserialize_with = "null_as_default")]
    pub loading: bool,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub cache_max_tokens: Option<u64>,
    #[serde(default)]
    pub last_timings: Option<LastTimings>,
    #[serde(default)]
    pub machine: Option<MachineInfo>,
    #[serde(default)]
    pub vram: Option<VramControlStatus>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LiveMetrics {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub tok_s: Option<f64>,
    #[serde(default)]
    pub prefill_tok_s_mean: Option<f64>,
    #[serde(default)]
    pub queued: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistorySeries {
    #[serde(default)]
    pub tok_s: Vec<Option<f32>>,
    #[serde(default)]
    pub prefill_tok_s_mean: Vec<Option<f32>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TotalsMetrics {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub prompt: u64,
    #[serde(default)]
    pub written: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct EngineMetrics {
    #[serde(default)]
    pub expert_slots: Option<u64>,
    #[serde(default)]
    pub expert_total: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MetricsSnapshot {
    #[serde(default)]
    pub live: LiveMetrics,
    #[serde(default)]
    pub history: HistorySeries,
    #[serde(default)]
    pub engine: EngineMetrics,
    #[serde(default)]
    pub totals: Option<TotalsMetrics>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SlotInfo {
    #[serde(default)]
    pub id: usize,
    #[serde(default)]
    pub is_processing: bool,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub tok_s: Option<f64>,
    #[serde(default)]
    pub ctx_used: u64,
    #[serde(default)]
    pub n_ctx: u64,
    #[serde(default)]
    pub drafts_offered: u64,
    #[serde(default)]
    pub drafts_accepted: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExpertHeatResp {
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub layers: usize,
    #[serde(default)]
    pub experts: usize,
    #[serde(default)]
    pub ranked: usize,
    #[serde(default)]
    pub rank: Vec<i32>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct QuickPromptResult {
    pub running: bool,
    pub output: String,
    pub summary: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ChatMessage {
    pub role: String, // "user" | "assistant"
    pub content: String,
    pub thinking: String,
    pub meta: String,
}

#[derive(Debug, Clone, Default)]
pub struct ChatState {
    pub messages: Vec<ChatMessage>,
    pub streaming: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LiveModelInfo {
    pub id: String,
    pub max_ctx: Option<u64>,
    pub max_output: Option<u64>,
    pub vision: bool,
    pub loaded: bool,
}

#[derive(Debug, Clone)]
pub struct TelemetryState {
    pub online: bool,
    pub foreign_service: Option<String>,
    pub status: Option<V1Status>,
    pub metrics: Option<MetricsSnapshot>,
    pub slots: Vec<SlotInfo>,
    pub expert_heat: Option<ExpertHeatResp>,
    pub live_models: Vec<LiveModelInfo>,
    pub decode_hist_local: VecDeque<Option<f32>>,
    pub prefill_hist_local: VecDeque<Option<f32>>,
    pub action_message: Option<String>,
    pub action_busy: bool,
    pub quick_prompt: QuickPromptResult,
    pub chat: ChatState,
}

impl Default for TelemetryState {
    fn default() -> Self {
        Self {
            online: false,
            foreign_service: None,
            status: None,
            metrics: None,
            slots: Vec::new(),
            expert_heat: None,
            live_models: Vec::new(),
            decode_hist_local: VecDeque::with_capacity(64),
            prefill_hist_local: VecDeque::with_capacity(64),
            action_message: None,
            action_busy: false,
            quick_prompt: QuickPromptResult::default(),
            chat: ChatState::default(),
        }
    }
}

pub fn spawn_poller(
    base_url: Arc<Mutex<String>>,
    state: Arc<Mutex<TelemetryState>>,
    service_verified: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    thread::spawn(move || {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(2500))
            .build()
            .expect("http client");

        let mut tick: u64 = 0;
        loop {
            tick = tick.wrapping_add(1);
            let url = { base_url.lock().unwrap().trim_end_matches('/').to_string() };
            let status_res = client.get(format!("{url}/v1/status")).send();

            match status_res {
                Ok(resp) if resp.status().is_success() || resp.status().as_u16() == 503 => {
                    let is_starting_503 = resp.status().as_u16() == 503;
                    let raw_val = resp.json::<serde_json::Value>().ok();
                    let svc_name = raw_val
                        .as_ref()
                        .and_then(|v| v.get("service"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");
                    // Strict identity guard: never attach to Basalt or any non-Strata server sharing a port!
                    if !svc_name.eq_ignore_ascii_case("strata") {
                        service_verified.store(false, Ordering::SeqCst);
                        let mut st = state.lock().unwrap();
                        st.online = false;
                        st.foreign_service = if !svc_name.is_empty() {
                            Some(svc_name.to_string())
                        } else if !is_starting_503 {
                            Some("non-Strata server".into())
                        } else {
                            None
                        };
                        st.status = None;
                        st.metrics = None;
                        st.slots.clear();
                        thread::sleep(Duration::from_millis(1200));
                        continue;
                    }

                    service_verified.store(true, Ordering::SeqCst);
                    let parsed_status = raw_val
                        .and_then(|v| serde_json::from_value::<V1Status>(v).ok())
                        .or_else(|| {
                            Some(V1Status {
                                service: Some("strata".into()),
                                loading: is_starting_503,
                                ..Default::default()
                            })
                        });
                    if is_starting_503 {
                        let mut st = state.lock().unwrap();
                        st.online = true;
                        st.foreign_service = None;
                        st.status = parsed_status;
                        thread::sleep(Duration::from_millis(1000));
                        continue;
                    }
                    let metrics = client
                        .get(format!("{url}/metrics"))
                        .send()
                        .ok()
                        .and_then(|r| if r.status().is_success() { r.json::<MetricsSnapshot>().ok() } else { None });
                    let slots = client
                        .get(format!("{url}/slots"))
                        .send()
                        .ok()
                        .and_then(|r| if r.status().is_success() { r.json::<Vec<SlotInfo>>().ok() } else { None })
                        .unwrap_or_default();

                    let expert_heat = if tick == 1 || tick % 6 == 0 {
                        client
                            .get(format!("{url}/api/expert-heat"))
                            .send()
                            .ok()
                            .and_then(|r| if r.status().is_success() { r.json::<ExpertHeatResp>().ok() } else { None })
                    } else {
                        None
                    };

                    let live_models = if tick == 1 || tick % 6 == 0 {
                        client
                            .get(format!("{url}/v1/models"))
                            .send()
                            .ok()
                            .and_then(|r| if r.status().is_success() { r.json::<serde_json::Value>().ok() } else { None })
                            .map(|v| parse_live_models(&v))
                    } else {
                        None
                    };

                    let mut st = state.lock().unwrap();
                    st.online = true;
                    st.foreign_service = None;
                    if let Some(m) = &metrics {
                        if st.decode_hist_local.len() >= 60 {
                            st.decode_hist_local.pop_front();
                        }
                        st.decode_hist_local.push_back(m.live.tok_s.map(|v| v as f32));
                        if st.prefill_hist_local.len() >= 60 {
                            st.prefill_hist_local.pop_front();
                        }
                        st.prefill_hist_local.push_back(m.live.prefill_tok_s_mean.map(|v| v as f32));
                    }
                    st.status = parsed_status;
                    st.metrics = metrics;
                    st.slots = slots;
                    if expert_heat.is_some() {
                        st.expert_heat = expert_heat;
                    }
                    if let Some(lm) = live_models {
                        st.live_models = lm;
                    }
                }
                _ => {
                    let health_val = client
                        .get(format!("{url}/health"))
                        .send()
                        .ok()
                        .filter(|r| r.status().is_success())
                        .and_then(|r| r.json::<serde_json::Value>().ok());
                    let health_svc = health_val
                        .as_ref()
                        .and_then(|v| v.get("service"))
                        .and_then(|s| s.as_str());
                    let is_strata = health_svc.map(|s| s.eq_ignore_ascii_case("strata")).unwrap_or(false);
                    service_verified.store(is_strata, Ordering::SeqCst);
                    let mut st = state.lock().unwrap();
                    st.online = is_strata;
                    st.foreign_service = if !is_strata {
                        health_svc.map(|s| s.to_string())
                    } else {
                        None
                    };
                    if !is_strata {
                        st.status = None;
                        st.metrics = None;
                        st.slots.clear();
                        st.live_models.clear();
                    }
                }
            }
            thread::sleep(Duration::from_millis(1000));
        }
    });
}

fn parse_live_models(v: &serde_json::Value) -> Vec<LiveModelInfo> {
    let Some(arr) = v.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.trim().to_string();
            if id.is_empty() {
                return None;
            }
            let max_ctx = item
                .pointer("/meta/n_ctx")
                .or_else(|| item.pointer("/limit/context"))
                .or_else(|| item.get("max_model_len"))
                .and_then(|n| n.as_u64());
            let max_output = item
                .pointer("/limit/output")
                .or_else(|| item.pointer("/meta/llamaswap/max_output_tokens"))
                .and_then(|n| n.as_u64());
            let vision = item
                .pointer("/architecture/input_modalities")
                .and_then(|a| a.as_array())
                .map(|mods| mods.iter().any(|m| m.as_str() == Some("image")))
                .unwrap_or(false);
            let loaded = item
                .pointer("/status/value")
                .and_then(|s| s.as_str())
                .map(|s| s.eq_ignore_ascii_case("loaded"))
                .unwrap_or(false);
            Some(LiveModelInfo {
                id,
                max_ctx,
                max_output,
                vision,
                loaded,
            })
        })
        .collect()
}

pub fn post_control_async(
    base_url: String,
    endpoint: &'static str,
    body: serde_json::Value,
    state: Arc<Mutex<TelemetryState>>,
    label: String,
) {
    {
        let mut st = state.lock().unwrap();
        st.action_busy = true;
        st.action_message = Some(format!("{label}..."));
    }
    thread::spawn(move || {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(180))
            .build();
        let msg = match client {
            Ok(c) => {
                let url = format!("{}{}", base_url.trim_end_matches('/'), endpoint);
                match c.post(url).json(&body).send() {
                    Ok(resp) => {
                        let code = resp.status();
                        let txt = resp.text().unwrap_or_default();
                        if code.is_success() {
                            format!("{label}: OK")
                        } else {
                            format!("{label} failed (HTTP {code}): {}", &txt[..txt.len().min(180)])
                        }
                    }
                    Err(e) => format!("{label} error: {e}"),
                }
            }
            Err(e) => format!("HTTP client error: {e}"),
        };
        let mut st = state.lock().unwrap();
        st.action_busy = false;
        st.action_message = Some(msg);
    });
}

/// Fires a real `/v1/chat/completions` smoke test against Strata and reports live speed & output.
pub fn run_quick_prompt(
    base_url: String,
    model_name: String,
    prompt: String,
    max_tokens: u64,
    state: Arc<Mutex<TelemetryState>>,
) {
    {
        let mut st = state.lock().unwrap();
        if st.quick_prompt.running {
            return;
        }
        st.quick_prompt = QuickPromptResult {
            running: true,
            output: String::new(),
            summary: "Running prompt...".into(),
            error: None,
        };
    }

    thread::spawn(move || {
        let t0 = Instant::now();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(180))
            .build();

        let body = serde_json::json!({
            "model": if model_name.is_empty() { "default" } else { &model_name },
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": max_tokens,
            "temperature": 0.2
        });

        let outcome = client
            .map_err(|e| e.to_string())
            .and_then(|c| {
                c.post(format!("{}/v1/chat/completions", base_url.trim_end_matches('/')))
                    .json(&body)
                    .send()
                    .map_err(|e| e.to_string())
            })
            .and_then(|resp| {
                let code = resp.status();
                let txt = resp.text().map_err(|e| e.to_string())?;
                if !code.is_success() {
                    return Err(format!("HTTP {code}: {}", &txt[..txt.len().min(260)]));
                }
                serde_json::from_str::<serde_json::Value>(&txt).map_err(|e| format!("Invalid JSON: {e}"))
            });

        let wall_s = t0.elapsed().as_secs_f64();
        let mut st = state.lock().unwrap();
        st.quick_prompt.running = false;
        match outcome {
            Ok(v) => {
                let content = v["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let dec_tps = v["timings"]["predicted_per_second"].as_f64();
                let pre_tps = v["timings"]["prompt_per_second"].as_f64();
                let out_tok = v["timings"]["predicted_n"]
                    .as_u64()
                    .or_else(|| v["usage"]["completion_tokens"].as_u64())
                    .unwrap_or(0);
                let summary = match (dec_tps, pre_tps) {
                    (Some(d), Some(p)) => format!("{d:.1} tok/s decode · {p:.0} tok/s prefill · {out_tok} tok in {wall_s:.2}s"),
                    (Some(d), None) => format!("{d:.1} tok/s decode · {out_tok} tok in {wall_s:.2}s"),
                    _ => format!("{out_tok} tok in {wall_s:.2}s (~{:.1} tok/s)", out_tok as f64 / wall_s.max(0.01)),
                };
                st.quick_prompt.output = content;
                st.quick_prompt.summary = summary;
                st.quick_prompt.error = None;
            }
            Err(e) => {
                st.quick_prompt.summary = format!("Failed in {wall_s:.2}s");
                st.quick_prompt.error = Some(e);
            }
        }
    });
}

/// Streams a multi-turn OpenAI SSE chat completion from Strata directly into `TelemetryState.chat`.
pub fn send_chat_stream(
    base_url: String,
    model_name: String,
    system_prompt: String,
    user_text: String,
    temperature: f32,
    max_tokens: u64,
    state: Arc<Mutex<TelemetryState>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::io::{BufRead, BufReader};
    use std::sync::atomic::Ordering;

    let mut wire_msgs: Vec<serde_json::Value> = Vec::new();
    if !system_prompt.trim().is_empty() {
        wire_msgs.push(serde_json::json!({ "role": "system", "content": system_prompt.trim() }));
    }

    let assistant_idx = {
        let mut st = state.lock().unwrap();
        if st.chat.streaming {
            return;
        }
        st.chat.messages.push(ChatMessage {
            role: "user".into(),
            content: user_text,
            thinking: String::new(),
            meta: String::new(),
        });
        for m in &st.chat.messages {
            wire_msgs.push(serde_json::json!({ "role": m.role, "content": m.content }));
        }
        st.chat.messages.push(ChatMessage {
            role: "assistant".into(),
            content: String::new(),
            thinking: String::new(),
            meta: "streaming...".into(),
        });
        st.chat.streaming = true;
        st.chat.error = None;
        st.chat.messages.len() - 1
    };

    cancel.store(false, Ordering::SeqCst);

    thread::spawn(move || {
        let t0 = Instant::now();
        let client = reqwest::blocking::Client::builder()
            .timeout(None)
            .connect_timeout(Duration::from_secs(20))
            .build();

        let body = serde_json::json!({
            "model": if model_name.is_empty() { "default" } else { &model_name },
            "messages": wire_msgs,
            "stream": true,
            "temperature": temperature,
            "max_tokens": max_tokens
        });

        let res = client
            .map_err(|e| e.to_string())
            .and_then(|c| {
                c.post(format!("{}/v1/chat/completions", base_url.trim_end_matches('/')))
                    .json(&body)
                    .send()
                    .map_err(|e| e.to_string())
            });

        let mut chunks: u64 = 0;
        let mut err_msg: Option<String> = None;

        match res {
            Ok(resp) => {
                if !resp.status().is_success() {
                    let code = resp.status();
                    let txt = resp.text().unwrap_or_default();
                    err_msg = Some(format!("HTTP {code}: {}", &txt[..txt.len().min(280)]));
                } else {
                    let reader = BufReader::new(resp);
                    for line in reader.lines().map_while(Result::ok) {
                        if cancel.load(Ordering::SeqCst) {
                            break;
                        }
                        let trimmed = line.trim();
                        if !trimmed.starts_with("data:") {
                            continue;
                        }
                        let payload = trimmed[5..].trim();
                        if payload.is_empty() || payload == "[DONE]" {
                            break;
                        }
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
                            if let Some(e) = v.get("error") {
                                err_msg = Some(e.to_string());
                                break;
                            }
                            let delta = &v["choices"][0]["delta"];
                            let think = delta["reasoning_content"]
                                .as_str()
                                .or_else(|| delta["reasoning"].as_str());
                            let text = delta["content"].as_str();
                            if think.is_some() || text.is_some() {
                                chunks += 1;
                                let mut st = state.lock().unwrap();
                                if let Some(msg) = st.chat.messages.get_mut(assistant_idx) {
                                    if let Some(t) = think {
                                        msg.thinking.push_str(t);
                                    }
                                    if let Some(c) = text {
                                        msg.content.push_str(c);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => err_msg = Some(e),
        }

        let elapsed = t0.elapsed().as_secs_f64();
        let cancelled = cancel.load(Ordering::SeqCst);
        let mut st = state.lock().unwrap();
        st.chat.streaming = false;
        st.chat.error = err_msg.clone();
        if let Some(msg) = st.chat.messages.get_mut(assistant_idx) {
            if cancelled {
                msg.meta = format!("stopped · {elapsed:.1}s");
            } else if err_msg.is_some() {
                msg.meta = format!("error · {elapsed:.1}s");
            } else {
                let approx_tps = chunks as f64 / elapsed.max(0.05);
                msg.meta = format!("{elapsed:.1}s · ~{approx_tps:.1} tok/s");
            }
        }
    });
}
