#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod config_mgr;
mod hf;
mod icon_art;
mod process;
mod theme;

use api::{post_control_async, run_quick_prompt, send_chat_stream, spawn_poller, TelemetryState};
use config_mgr::{
    apply_profile_flags, create_backup, create_profile_from_bundle, list_backups, list_profiles,
    load_prefs, parse_profile_flags, restore_backup, save_prefs, BackupEntry, ProfileEntry,
    ProfileFlags, UiPrefs, OFFICIAL_STRATA_REPO,
};
use eframe::egui::{self, Color32, CornerRadius, FontId, RichText, Stroke, Vec2};
use hf::{BundleRole, HfManager};
use process::ProcessManager;
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::{atomic::Ordering, Arc, Mutex};
use std::time::{Duration, Instant};
use theme::{
    apply_strata_theme, draw_capsule_bar, draw_sparkline, draw_strata_heat_bands, draw_strata_mark,
    palette, pill_button, status_pill, Palette,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Monitor,
    Chat,
    Profiles,
    HfBundles,
    BuildGit,
    Logs,
    BackupsPrefs,
}

struct StrataUiApp {
    prefs: UiPrefs,
    base_url_shared: Arc<Mutex<String>>,
    port_shared: Arc<Mutex<u16>>,
    telemetry: Arc<Mutex<TelemetryState>>,
    proc_mgr: ProcessManager,
    hf: HfManager,

    page: Page,
    toast: Option<(String, Color32, Instant)>,

    // Profiles & Visual Flags
    profiles: Vec<ProfileEntry>,
    profile_raw: String,
    profile_flags: ProfileFlags,
    profile_dirty: bool,
    show_raw_json: bool,

    // Monitor extras: Live VRAM lending + Quick Prompt test
    vram_reserve_mib: u64,
    quick_prompt_text: String,
    quick_prompt_max_tokens: u64,

    // Native Streaming Chat page
    chat_input: String,
    chat_system: String,
    chat_temp: f32,
    chat_max_tokens: u64,
    chat_cancel: Arc<std::sync::atomic::AtomicBool>,

    // Logs
    log_warnings_only: bool,
    log_filter: String,
    log_follow: bool,

    // HF Bundles
    hf_query: String,
    hf_sort: String,
    hf_loaded: bool,
    bundle_profile_slug: String,

    // Backups
    backup_label: String,
    backup_include_companions: bool,
    restore_companions: bool,
    backups: Vec<BackupEntry>,
}

impl StrataUiApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let prefs = load_prefs();
        apply_strata_theme(&cc.egui_ctx, prefs.dark_mode);

        let root = PathBuf::from(&prefs.strata_root);
        let profiles = list_profiles(&root);
        let selected = if !prefs.selected_profile.is_empty()
            && profiles.iter().any(|p| p.filename == prefs.selected_profile)
        {
            prefs.selected_profile.clone()
        } else {
            profiles.first().map(|p| p.filename.clone()).unwrap_or_default()
        };

        let mut prefs = prefs;
        prefs.selected_profile = selected;
        // Keep server_url synced with the selected profile's port (e.g. 8081) so legacy prefs on 8080 never collide with Basalt
        if let Some(sel_prof) = profiles.iter().find(|p| p.filename == prefs.selected_profile) {
            let cur_port = parse_port(&prefs.server_url);
            if cur_port == 8080 && sel_prof.port != 8080 {
                prefs.server_url = format!("http://127.0.0.1:{}", sel_prof.port);
                save_prefs(&prefs);
            }
        }
        let port = parse_port(&prefs.server_url);
        let base_url_shared = Arc::new(Mutex::new(prefs.server_url.clone()));
        let port_shared = Arc::new(Mutex::new(port));
        let telemetry = Arc::new(Mutex::new(TelemetryState::default()));
        let service_verified = Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_poller(base_url_shared.clone(), telemetry.clone(), service_verified.clone());

        let proc_mgr = ProcessManager::default();
        proc_mgr.spawn_instance_scanner(port_shared.clone(), service_verified);
        proc_mgr.refresh_git_and_toolchain(root.clone(), false);

        let backups = list_backups(&root);

        let mut app = Self {
            prefs,
            base_url_shared,
            port_shared,
            telemetry,
            proc_mgr,
            hf: HfManager::default(),
            page: Page::Monitor,
            toast: None,
            profiles,
            profile_raw: String::new(),
            profile_flags: ProfileFlags::default(),
            profile_dirty: false,
            show_raw_json: false,
            vram_reserve_mib: 0,
            quick_prompt_text: "Write a 3-line Python function to compute Black-Scholes call delta.".into(),
            quick_prompt_max_tokens: 160,
            chat_input: String::new(),
            chat_system: String::new(),
            chat_temp: 0.7,
            chat_max_tokens: 2048,
            chat_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            log_warnings_only: false,
            log_filter: String::new(),
            log_follow: true,
            hf_query: "Strata".into(),
            hf_sort: "downloads".into(),
            hf_loaded: false,
            bundle_profile_slug: "custom-strata".into(),
            backup_label: String::new(),
            backup_include_companions: true,
            restore_companions: false,
            backups,
        };
        app.load_selected_profile();
        app
    }

    fn root_path(&self) -> PathBuf {
        PathBuf::from(self.prefs.strata_root.trim())
    }

    fn selected_profile_path(&self) -> Option<PathBuf> {
        self.profiles
            .iter()
            .find(|p| p.filename == self.prefs.selected_profile)
            .map(|p| p.path.clone())
    }

    fn server_port(&self) -> u16 {
        parse_port(&self.prefs.server_url)
    }

    fn notify(&mut self, msg: impl Into<String>, col: Color32) {
        self.toast = Some((msg.into(), col, Instant::now()));
    }

    fn refresh_profiles_and_backups(&mut self) {
        let root = self.root_path();
        self.profiles = list_profiles(&root);
        if !self.profiles.iter().any(|p| p.filename == self.prefs.selected_profile) {
            self.prefs.selected_profile = self
                .profiles
                .first()
                .map(|p| p.filename.clone())
                .unwrap_or_default();
        }
        self.backups = list_backups(&root);
    }

    fn load_selected_profile(&mut self) {
        if let Some(p) = self.selected_profile_path() {
            match fs::read_to_string(&p) {
                Ok(raw) => {
                    self.profile_flags = parse_profile_flags(&raw).unwrap_or_default();
                    self.profile_raw = raw;
                    self.profile_dirty = false;
                }
                Err(e) => {
                    self.profile_raw = format!("// Cannot read {}: {e}", p.display());
                    self.profile_dirty = false;
                }
            }
        } else {
            self.profile_raw.clear();
            self.profile_flags = ProfileFlags::default();
            self.profile_dirty = false;
        }
    }

    fn apply_new_strata_root(&mut self, new_root: PathBuf, pal: Palette) {
        self.prefs.strata_root = new_root.display().to_string();
        save_prefs(&self.prefs);
        self.refresh_profiles_and_backups();
        self.load_selected_profile();
        self.proc_mgr.refresh_git_and_toolchain(new_root.clone(), false);
        self.notify(format!("Strata folder set to {}", new_root.display()), pal.accent);
    }

    fn render_sidebar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        // Brand lockup
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            draw_strata_mark(ui, 30.0, pal);
            ui.vertical(|ui| {
                ui.label(RichText::new("Strata").size(20.0).strong().color(pal.ink));
                ui.label(RichText::new(concat!("Control v", env!("CARGO_PKG_VERSION"))).monospace().size(10.5).color(pal.ink_muted));
            });
        });
        ui.add_space(10.0);

        // Live status pill
        let managed = self.proc_mgr.managed_running.load(Ordering::SeqCst);
        let attached_pid = self.proc_mgr.attached_pid.load(Ordering::SeqCst);
        let (badge_txt, badge_col) = compute_badge(snap, managed, attached_pid, pal);
        status_pill(ui, &badge_txt, badge_col);
        ui.add_space(10.0);

        // Active profile picker
        let avail_w = ui.available_width().max(140.0);
        ui.label(RichText::new("ACTIVE PROFILE").monospace().size(10.5).strong().color(pal.ink_muted));
        let cur_label = self
            .profiles
            .iter()
            .find(|p| p.filename == self.prefs.selected_profile)
            .map(|p| p.model_name.clone())
            .unwrap_or_else(|| "No profile found".into());
        let combo_resp = egui::ComboBox::from_id_salt("sidebar_profile_picker")
            .selected_text(RichText::new(&cur_label).monospace().size(11.5).color(pal.ink))
            .width(avail_w)
            .truncate()
            .show_ui(ui, |ui| {
                let list = self.profiles.clone();
                for p in list {
                    let is_sel = p.filename == self.prefs.selected_profile;
                    if ui
                        .selectable_label(is_sel, RichText::new(format!("{} (:{})", p.model_name, p.port)).monospace().size(11.5))
                        .clicked()
                    {
                        self.prefs.selected_profile = p.filename.clone();
                        save_prefs(&self.prefs);
                        self.load_selected_profile();
                    }
                }
            });
        combo_resp.response.on_hover_text(&cur_label);

        ui.add_space(8.0);

        // Explicit Start / Stop / Unload controls
        let is_up = snap.online || managed || attached_pid != 0;
        if !is_up {
            if pill_button(ui, "  Start Strata  ", pal.accent, true, pal).clicked() {
                if let Some(p) = self.selected_profile_path() {
                    let port = self.profile_flags.port;
                    self.prefs.server_url = format!("http://127.0.0.1:{port}");
                    *self.base_url_shared.lock().unwrap() = self.prefs.server_url.clone();
                    *self.port_shared.lock().unwrap() = port;
                    save_prefs(&self.prefs);
                    match self.proc_mgr.start_strata(&self.root_path(), &p, port, self.prefs.open_visible_console) {
                        Ok(()) => self.notify("Strata starting...", pal.accent),
                        Err(e) => self.notify(e, pal.danger),
                    }
                } else {
                    self.notify("Select or create a Strata profile first.", pal.warn);
                }
            }
            if ui
                .checkbox(&mut self.prefs.open_visible_console, RichText::new("Visible console").size(11.5).color(pal.ink_soft))
                .on_hover_text("Launch Strata in a separate visible console window (unchecked = stream logs in Logs page)")
                .changed()
            {
                save_prefs(&self.prefs);
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                if pill_button(ui, "Stop Strata", pal.danger, false, pal).clicked() {
                    self.proc_mgr.stop_strata(self.server_port());
                    self.notify("Stopped Strata (VRAM freed).", pal.warn);
                }
                if snap.online && snap.status.as_ref().map(|s| s.loaded).unwrap_or(false) && !snap.action_busy {
                    if pill_button(ui, "Unload", pal.warn, false, pal).clicked() {
                        post_control_async(
                            self.prefs.server_url.clone(),
                            "/v1/unload",
                            json!({}),
                            self.telemetry.clone(),
                            "Unloading VRAM".into(),
                        );
                    }
                }
            });
            if !managed && attached_pid != 0 {
                ui.label(
                    RichText::new(format!("Attached PID {attached_pid}"))
                        .monospace()
                        .size(11.0)
                        .color(pal.warn),
                )
                .on_hover_text("Auto-attached to an existing/orphaned Strata instance. Click Stop to kill it, or close this window to detach.");
            }
        }

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(6.0);

        // Vertical navigation rail
        let log_n = self.proc_mgr.local_logs.lock().unwrap().len();
        let build_busy = self.proc_mgr.build_running.load(Ordering::SeqCst);
        let dl_busy = self.hf.download.lock().unwrap().active;
        let nav_items = [
            (Page::Monitor, "Monitor".to_string(), None),
            (Page::Chat, if snap.chat.streaming { "Chat (Live)".into() } else { "Chat".into() }, if snap.chat.streaming { Some(pal.accent) } else { None }),
            (Page::Profiles, if self.profile_dirty { "Profiles & Flags *".into() } else { "Profiles & Flags".into() }, None),
            (Page::HfBundles, if dl_busy { "HF Bundles (DL)".into() } else { "HF Bundles".into() }, if dl_busy { Some(pal.accent) } else { None }),
            (Page::BuildGit, if build_busy { "Build & Git (Run)".into() } else { "Build & Git".into() }, if build_busy { Some(pal.warn) } else { None }),
            (Page::Logs, format!("Logs ({log_n})"), None),
            (Page::BackupsPrefs, "Backups & Prefs".into(), None),
        ];

        for (p, label, badge) in nav_items {
            let sel = self.page == p;
            let bg = if sel { pal.accent_tint } else { Color32::TRANSPARENT };
            let fg = badge.unwrap_or(if sel { pal.accent_text } else { pal.ink_soft });
            let stroke = if sel { Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 100)) } else { Stroke::NONE };
            let btn = egui::Button::new(RichText::new(label).size(13.5).strong().color(fg))
                .fill(bg)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(8))
                .truncate()
                .min_size(Vec2::new(avail_w, 32.0));
            if ui.add(btn).clicked() {
                self.page = p;
                if p == Page::HfBundles && !self.hf_loaded {
                    self.hf_loaded = true;
                    self.hf.search(self.hf_query.clone(), &self.hf_sort);
                }
                if p == Page::BackupsPrefs || p == Page::Profiles {
                    self.refresh_profiles_and_backups();
                }
            }
        }

        // Bottom sidebar footer: Open Strata Web UI + Theme toggle + host URL
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.add_space(6.0);
            let host = self.prefs.server_url.trim_start_matches("http://").trim_start_matches("https://");
            ui.add(egui::Label::new(RichText::new(host).monospace().size(11.0).color(pal.ink_muted)).truncate());
            ui.add_space(4.0);
            let theme_lbl = if self.prefs.dark_mode { "Switch to Light Theme" } else { "Switch to Dark Theme" };
            if ui.button(RichText::new(theme_lbl).size(11.5).color(pal.ink_soft)).clicked() {
                self.prefs.dark_mode = !self.prefs.dark_mode;
                save_prefs(&self.prefs);
                apply_strata_theme(ctx, self.prefs.dark_mode);
            }
            if snap.online {
                if ui.link(RichText::new("Open Strata Web Chat ->").monospace().size(11.5).color(pal.accent_text)).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(self.prefs.server_url.clone()));
                }
            }
        });
    }

    fn render_monitor_page(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        let metrics = snap.metrics.as_ref();
        let status = snap.status.as_ref();

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Top 3 KPI cards
            ui.columns(3, |cols| {
                // Decode card
                cols[0].group(|ui| {
                    let live_dec = metrics.and_then(|m| m.live.tok_s).filter(|&v| v > 0.0);
                    let last_dec = status.and_then(|s| s.last_timings.as_ref()).map(|t| t.predicted_per_second).filter(|&v| v > 0.0);
                    let shown = live_dec.or(last_dec);
                    ui.label(RichText::new("DECODE").monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.horizontal(|ui| {
                        let s = shown.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into());
                        ui.label(RichText::new(s).monospace().size(36.0).strong().color(if live_dec.is_some() { pal.accent } else { pal.ink }));
                        ui.label(RichText::new("tok/s").monospace().size(12.0).color(pal.ink_muted));
                    });
                    let hist: Vec<Option<f32>> = if let Some(m) = metrics.filter(|m| !m.history.tok_s.is_empty()) {
                        pad_tail(&m.history.tok_s, 60)
                    } else {
                        let v: Vec<Option<f32>> = snap.decode_hist_local.iter().copied().collect();
                        pad_tail(&v, 60)
                    };
                    draw_sparkline(ui, &hist, 58.0, pal.accent, pal, shown.unwrap_or(40.0) as f32);
                });

                // Prefill card
                cols[1].group(|ui| {
                    let live_pre = metrics.and_then(|m| m.live.prefill_tok_s_mean).filter(|&v| v > 0.0);
                    let last_pre = status.and_then(|s| s.last_timings.as_ref()).map(|t| t.prompt_per_second).filter(|&v| v > 0.0);
                    let shown = live_pre.or(last_pre);
                    ui.label(RichText::new("PREFILL").monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.horizontal(|ui| {
                        let s = shown.map(|v| format!("{v:.0}")).unwrap_or_else(|| "-".into());
                        ui.label(RichText::new(s).monospace().size(36.0).strong().color(if live_pre.is_some() { pal.info } else { pal.ink }));
                        ui.label(RichText::new("tok/s").monospace().size(12.0).color(pal.ink_muted));
                    });
                    let hist: Vec<Option<f32>> = if let Some(m) = metrics.filter(|m| !m.history.prefill_tok_s_mean.is_empty()) {
                        pad_tail(&m.history.prefill_tok_s_mean, 60)
                    } else {
                        let v: Vec<Option<f32>> = snap.prefill_hist_local.iter().copied().collect();
                        pad_tail(&v, 60)
                    };
                    draw_sparkline(ui, &hist, 58.0, pal.info, pal, shown.unwrap_or(200.0) as f32);
                });

                // Hardware card
                cols[2].group(|ui| {
                    ui.label(RichText::new("HARDWARE").monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.add_space(2.0);
                    if let Some(mach) = status.and_then(|s| s.machine.as_ref()) {
                        if let Some(g) = &mach.gpu {
                            let frac = if g.total_mib > 0.0 { (g.used_mib / g.total_mib) as f32 } else { 0.0 };
                            ui.label(RichText::new(&g.name).strong().size(12.5).color(pal.ink));
                            ui.label(RichText::new(format!("VRAM {:.0} / {:.0} MiB · {:.0}°C · {:.0}W", g.used_mib, g.total_mib, g.temp_c, g.power_w)).monospace().size(11.0).color(pal.ink_soft));
                            draw_capsule_bar(ui, frac, if frac > 0.92 { pal.warn } else { pal.accent }, pal, 6.0);
                            ui.add_space(6.0);
                        }
                        if let Some(r) = &mach.ram {
                            let frac = if r.total_gib > 0.0 { (r.used_gib / r.total_gib) as f32 } else { 0.0 };
                            ui.label(RichText::new(format!("RAM  {:.1} / {:.1} GiB ({:.0}%)", r.used_gib, r.total_gib, frac * 100.0)).monospace().size(11.0).color(pal.ink_soft));
                            draw_capsule_bar(ui, frac, if frac > 0.88 { pal.warn } else { pal.info }, pal, 6.0);
                        }
                    } else {
                        ui.label(RichText::new("Offline — start Strata or attach to inspect live GPU/RAM.").size(12.0).color(pal.ink_muted));
                        ui.add_space(44.0);
                    }
                });
            });

            ui.add_space(8.0);

            // Layered Stratigraphy Expert Heat Bands + Live VRAM Lending (/v1/vram)
            ui.columns(2, |cols| {
                cols[0].group(|ui| {
                    let heat = snap.expert_heat.as_ref();
                    let vram_frac = metrics.and_then(|m| {
                        let s = m.engine.expert_slots?;
                        let t = m.engine.expert_total?;
                        if t > 0 { Some(s as f32 / t as f32) } else { None }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("STRATA EXPERT HEAT BANDS").monospace().size(11.0).strong().color(pal.ink_muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(h) = heat.filter(|h| h.ranked > 0) {
                                ui.label(RichText::new(format!("{} layers × {} experts ({} ranked)", h.layers, h.experts, h.ranked)).monospace().size(10.5).color(pal.accent_text));
                            } else if let Some(vf) = vram_frac {
                                ui.label(RichText::new(format!("{:.0}% experts in VRAM", vf * 100.0)).monospace().size(10.5).color(pal.accent_text));
                            } else {
                                ui.label(RichText::new("/api/expert-heat").monospace().size(10.5).color(pal.ink_muted));
                            }
                        });
                    });
                    ui.add_space(4.0);
                    if let Some(h) = heat.filter(|h| h.ranked > 0) {
                        draw_strata_heat_bands(ui, h.layers, h.experts, h.ranked, &h.rank, vram_frac, 118.0, pal);
                    } else {
                        draw_strata_heat_bands(ui, 0, 0, 0, &[], vram_frac, 118.0, pal);
                    }
                });

                // Live VRAM Reserve / Lending (/v1/vram)
                cols[1].group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("LIVE VRAM RESERVE / LENDING (/v1/vram)").monospace().size(11.0).strong().color(pal.ink_muted));
                        if let Some(vs) = status.and_then(|s| s.vram.as_ref()) {
                            if let Some(ap) = vs.applied {
                                ui.label(RichText::new(format!("applied: {ap} MiB")).monospace().size(10.5).color(pal.accent_text));
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new("Lend VRAM back to games/ComfyUI without unloading Strata, then reclaim.").size(11.5).color(pal.ink_soft));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add(egui::Slider::new(&mut self.vram_reserve_mib, 0..=14336).suffix(" MiB"));
                    });
                    ui.horizontal_wrapped(|ui| {
                        for (lbl, mib) in [("0 (Full GPU)", 0u64), ("2 GiB", 2048), ("6 GiB", 6144), ("12 GiB", 12288)] {
                            if ui.small_button(lbl).clicked() {
                                self.vram_reserve_mib = mib;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.add_enabled_ui(snap.online && !snap.action_busy, |ui| {
                        ui.horizontal(|ui| {
                            if pill_button(ui, "Apply VRAM Reserve", pal.accent, false, pal).clicked() {
                                post_control_async(
                                    self.prefs.server_url.clone(),
                                    "/v1/vram",
                                    json!({ "reserve_mib": self.vram_reserve_mib }),
                                    self.telemetry.clone(),
                                    format!("Set VRAM reserve {} MiB", self.vram_reserve_mib),
                                );
                            }
                            if ui.button("Reclaim All (Default)").clicked() {
                                self.vram_reserve_mib = 0;
                                post_control_async(
                                    self.prefs.server_url.clone(),
                                    "/v1/vram",
                                    json!({ "reserve_mib": null }),
                                    self.telemetry.clone(),
                                    "Reclaim VRAM".into(),
                                );
                            }
                        });
                    });
                });
            });

            ui.add_space(8.0);

            // Built-in Quick Prompt / tok-s Smoke Test
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("QUICK PROMPT / TOK/S SMOKE TEST").monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !snap.quick_prompt.summary.is_empty() {
                            let col = if snap.quick_prompt.error.is_some() { pal.danger } else { pal.accent_text };
                            ui.label(RichText::new(&snap.quick_prompt.summary).monospace().size(11.5).color(col));
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.quick_prompt_text).desired_width(480.0));
                    ui.label("Max tok:");
                    ui.add(egui::DragValue::new(&mut self.quick_prompt_max_tokens).range(16..=2048));
                    ui.add_enabled_ui(snap.online && !snap.quick_prompt.running, |ui| {
                        if pill_button(ui, "Run Test", pal.accent, true, pal).clicked() {
                            let model = status.and_then(|s| s.model.clone()).unwrap_or_else(|| self.profile_flags.model_name.clone());
                            run_quick_prompt(
                                self.prefs.server_url.clone(),
                                model,
                                self.quick_prompt_text.clone(),
                                self.quick_prompt_max_tokens,
                                self.telemetry.clone(),
                            );
                        }
                    });
                    if snap.quick_prompt.running {
                        ui.spinner();
                    }
                });
                if let Some(err) = &snap.quick_prompt.error {
                    ui.label(RichText::new(err).monospace().size(11.5).color(pal.danger));
                } else if !snap.quick_prompt.output.is_empty() {
                    egui::Frame::new()
                        .fill(pal.code_bg)
                        .inner_margin(egui::Margin::same(8))
                        .corner_radius(CornerRadius::same(6))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical().id_salt("quick_out_scroll").max_height(90.0).show(ui, |ui| {
                                ui.label(RichText::new(&snap.quick_prompt.output).monospace().size(11.5).color(Color32::from_rgb(0xE6, 0xE9, 0xEC)));
                            });
                        });
                }
            });

            ui.add_space(8.0);

            // Strata Processes (auto-attach + orphan management) & Slots side by side
            ui.columns(2, |cols| {
                let instances = self.proc_mgr.detected_instances.lock().unwrap().clone();
                let attached_pid = self.proc_mgr.attached_pid.load(Ordering::SeqCst);
                let orphans = instances.iter().filter(|i| i.is_orphan()).count();

                cols[0].group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("STRATA PROCESSES ({})", instances.len())).monospace().size(11.0).strong().color(if orphans > 0 { pal.warn } else { pal.ink_muted }));
                        if orphans > 0 {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if pill_button(ui, "Kill All Orphans", pal.danger, false, pal).clicked() {
                                    self.proc_mgr.kill_all_orphans();
                                }
                            });
                        }
                    });
                    ui.add_space(4.0);
                    if instances.is_empty() {
                        ui.label(RichText::new("No strata*.exe processes running.").color(pal.ink_muted));
                    } else {
                        for inst in &instances {
                            let (role, col) = if inst.is_managed {
                                (if inst.is_port_listener { "Managed" } else { "Managed (Engine)" }, pal.accent_text)
                            } else if inst.is_attached_tree {
                                (if inst.pid == attached_pid { "Attached" } else { "Attached (Engine)" }, pal.info)
                            } else {
                                ("Orphan", pal.danger)
                            };
                            let ram = if inst.mem_kib > 0 {
                                format!("{:.2} GiB", inst.mem_kib as f64 / (1024.0 * 1024.0))
                            } else {
                                "listener".into()
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("PID {:<6} {}", inst.pid, inst.name)).monospace().size(11.5).color(pal.ink));
                                ui.label(RichText::new(format!("{role} · {ram}")).monospace().size(11.0).color(col));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button(RichText::new("Kill").color(pal.danger)).clicked() {
                                        self.proc_mgr.kill_specific_pid(inst.pid);
                                    }
                                    if inst.is_orphan() {
                                        if ui.small_button("Attach").clicked() {
                                            self.proc_mgr.attach_to_pid(inst.pid);
                                        }
                                    }
                                });
                            });
                        }
                    }
                });

                cols[1].group(|ui| {
                    ui.label(RichText::new(format!("SLOTS ({})", snap.slots.len())).monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.add_space(4.0);
                    if snap.slots.is_empty() {
                        ui.label(RichText::new("No active slots.").color(pal.ink_muted));
                    } else {
                        for s in snap.slots.iter().take(6) {
                            let frac = if s.n_ctx > 0 { s.ctx_used as f32 / s.n_ctx as f32 } else { 0.0 };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("Slot {}", s.id + 1)).monospace().strong());
                                let st = if !s.is_processing { "idle" } else if s.state.as_deref() == Some("prefill") { "reading" } else { "decoding" };
                                ui.label(RichText::new(st).monospace().size(11.0).color(if s.is_processing { pal.accent } else { pal.ink_muted }));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format!("{}k / {}k", s.ctx_used / 1024, s.n_ctx / 1024)).monospace().size(11.0).color(pal.ink_muted));
                                });
                            });
                            draw_capsule_bar(ui, frac, if s.is_processing { pal.accent } else { pal.line }, pal, 4.0);
                            ui.add_space(3.0);
                        }
                    }
                });
            });
        });
    }

    fn render_chat_page(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("NATIVE STREAMING CHAT").monospace().size(12.0).strong().color(pal.ink_muted));
            ui.label(RichText::new("(zero WebView2 VRAM overhead)").monospace().size(11.0).color(pal.ink_muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if snap.online {
                    if pill_button(ui, "Open Strata Web UI", pal.info, false, pal).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(self.prefs.server_url.clone()));
                    }
                }
                if ui.button("Clear Chat").clicked() && !snap.chat.streaming {
                    let mut st = self.telemetry.lock().unwrap();
                    st.chat.messages.clear();
                    st.chat.error = None;
                }
                ui.add(egui::DragValue::new(&mut self.chat_max_tokens).speed(128).range(64..=32768).prefix("max:"));
                ui.add(egui::DragValue::new(&mut self.chat_temp).speed(0.05).range(0.0..=2.0).prefix("temp:"));
            });
        });

        ui.add_space(4.0);
        egui::CollapsingHeader::new(RichText::new("System Prompt (optional)").size(11.5).color(pal.ink_soft))
            .default_open(false)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.chat_system)
                        .hint_text("Optional system instructions...")
                        .desired_width(f32::INFINITY)
                        .desired_rows(2),
                );
            });

        ui.add_space(6.0);

        // Message history scroll area
        let avail_h = (ui.available_height() - 108.0).max(160.0);
        egui::Frame::new()
            .fill(pal.surface)
            .inner_margin(egui::Margin::same(12))
            .corner_radius(CornerRadius::same(10))
            .stroke(Stroke::new(1.0_f32, pal.line_soft))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("strata_chat_scroll")
                    .max_height(avail_h)
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if snap.chat.messages.is_empty() {
                            ui.label(
                                RichText::new(if snap.online {
                                    "Ready — type a message below to stream directly from local Strata."
                                } else {
                                    "Start Strata from the left sidebar to begin chatting."
                                })
                                .color(pal.ink_muted),
                            );
                        }
                        for (idx, msg) in snap.chat.messages.iter().enumerate() {
                            let is_user = msg.role == "user";
                            let bg = if is_user { pal.accent_tint } else { pal.surface_2 };
                            egui::Frame::new()
                                .fill(bg)
                                .inner_margin(egui::Margin::same(10))
                                .corner_radius(CornerRadius::same(8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(if is_user { "You" } else { "Strata" })
                                                .strong()
                                                .size(12.0)
                                                .color(if is_user { pal.accent_text } else { pal.info }),
                                        );
                                        if !msg.meta.is_empty() {
                                            ui.label(RichText::new(&msg.meta).monospace().size(10.5).color(pal.ink_muted));
                                        }
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if ui.small_button("Copy").clicked() {
                                                ui.ctx().copy_text(msg.content.clone());
                                            }
                                        });
                                    });
                                    if !msg.thinking.is_empty() {
                                        egui::CollapsingHeader::new(
                                            RichText::new(format!("Thinking ({} chars)", msg.thinking.len()))
                                                .monospace()
                                                .size(11.0)
                                                .color(pal.ink_muted),
                                        )
                                        .id_salt(format!("chat_think_{idx}"))
                                        .default_open(false)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(&msg.thinking).monospace().size(11.0).color(pal.ink_muted));
                                        });
                                    }
                                    if !msg.content.is_empty() {
                                        ui.label(RichText::new(&msg.content).size(13.5).color(pal.ink));
                                    }
                                });
                            ui.add_space(6.0);
                        }
                    });
            });

        if let Some(err) = &snap.chat.error {
            ui.label(RichText::new(err).monospace().size(11.5).color(pal.danger));
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let input_w = (ui.available_width() - 115.0).max(200.0);
            let resp = ui.add(
                egui::TextEdit::multiline(&mut self.chat_input)
                    .hint_text("Message Strata... (Ctrl+Enter to send)")
                    .desired_width(input_w)
                    .desired_rows(2),
            );
            let ctrl_enter = resp.has_focus()
                && ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter));

            if snap.chat.streaming {
                if pill_button(ui, "Stop", pal.danger, true, pal).clicked() {
                    self.chat_cancel.store(true, Ordering::SeqCst);
                }
            } else {
                let can_send = snap.online && !self.chat_input.trim().is_empty();
                ui.add_enabled_ui(can_send, |ui| {
                    if (pill_button(ui, "  Send  ", pal.accent, true, pal).clicked() || ctrl_enter) && can_send {
                        let text = std::mem::take(&mut self.chat_input);
                        let model = snap
                            .status
                            .as_ref()
                            .and_then(|s| s.model.clone())
                            .unwrap_or_else(|| self.profile_flags.model_name.clone());
                        send_chat_stream(
                            self.prefs.server_url.clone(),
                            model,
                            self.chat_system.clone(),
                            text,
                            self.chat_temp,
                            self.chat_max_tokens,
                            self.telemetry.clone(),
                            self.chat_cancel.clone(),
                        );
                    }
                });
            }
        });
    }

    fn render_profiles_page(&mut self, ui: &mut egui::Ui, pal: Palette) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("VISUAL PROFILE & FLAG EDITOR").monospace().size(12.0).strong().color(pal.ink_muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if pill_button(ui, "Save & Restart Strata", pal.accent, true, pal).clicked() {
                    if let Some(path) = self.selected_profile_path() {
                        let out = if self.show_raw_json {
                            serde_json::from_str::<serde_json::Value>(&self.profile_raw)
                                .map_err(|e| format!("Invalid JSON: {e}"))
                                .and_then(|v| serde_json::to_string_pretty(&v).map(|s| s + "\n").map_err(|e| e.to_string()))
                        } else {
                            apply_profile_flags(&self.profile_raw, &self.profile_flags)
                        };
                        match out {
                            Ok(pretty) => {
                                if let Err(e) = fs::write(&path, &pretty) {
                                    self.notify(format!("Save failed: {e}"), pal.danger);
                                } else {
                                    self.profile_raw = pretty;
                                    self.profile_dirty = false;
                                    self.proc_mgr.stop_strata(self.server_port());
                                    std::thread::sleep(Duration::from_millis(600));
                                    let port = self.profile_flags.port;
                                    match self.proc_mgr.start_strata(&self.root_path(), &path, port, self.prefs.open_visible_console) {
                                        Ok(()) => self.notify("Saved profile & restarted Strata.", pal.accent),
                                        Err(e) => self.notify(format!("Saved profile, start error: {e}"), pal.danger),
                                    }
                                }
                            }
                            Err(e) => self.notify(e, pal.danger),
                        }
                    }
                }
                if pill_button(ui, "Save Profile", pal.accent, false, pal).clicked() {
                    if let Some(path) = self.selected_profile_path() {
                        let out = if self.show_raw_json {
                            serde_json::from_str::<serde_json::Value>(&self.profile_raw)
                                .map_err(|e| format!("Invalid JSON: {e}"))
                                .and_then(|v| serde_json::to_string_pretty(&v).map(|s| s + "\n").map_err(|e| e.to_string()))
                        } else {
                            apply_profile_flags(&self.profile_raw, &self.profile_flags)
                        };
                        match out {
                            Ok(pretty) => {
                                if let Err(e) = fs::write(&path, &pretty) {
                                    self.notify(format!("Save failed: {e}"), pal.danger);
                                } else {
                                    self.profile_raw = pretty;
                                    self.profile_dirty = false;
                                    self.refresh_profiles_and_backups();
                                    self.notify("Saved Strata profile.", pal.accent);
                                }
                            }
                            Err(e) => self.notify(e, pal.danger),
                        }
                    }
                }
                ui.checkbox(&mut self.show_raw_json, "Raw JSON");
            });
        });
        ui.add_space(6.0);

        if self.selected_profile_path().is_none() {
            ui.label(RichText::new("No strata-*.json profiles found in <Strata>/terminal. Download a bundle in HF Bundles or pick your Strata folder.").color(pal.warn));
            return;
        }

        if self.show_raw_json {
            egui::ScrollArea::vertical().show(ui, |ui| {
                if ui
                    .add(
                        egui::TextEdit::multiline(&mut self.profile_raw)
                            .font(FontId::monospace(11.5))
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(28),
                    )
                    .changed()
                {
                    self.profile_dirty = true;
                }
            });
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut ch = false;
            ui.group(|ui| {
                ui.label(RichText::new("PERFORMANCE & RUNTIME FLAGS").monospace().size(11.0).strong().color(pal.ink_muted));
                ui.add_space(4.0);
                egui::Grid::new("strata_flags_grid").num_columns(4).spacing([14.0, 8.0]).show(ui, |ui| {
                    ui.label("Model Name:");
                    ch |= ui.add(egui::TextEdit::singleline(&mut self.profile_flags.model_name).desired_width(210.0)).changed();
                    ui.label("HTTP Port:");
                    ch |= ui.add(egui::DragValue::new(&mut self.profile_flags.port).range(1024..=65535)).changed();
                    ui.end_row();

                    ui.label("--max-ctx:");
                    ch |= ui.add(egui::DragValue::new(&mut self.profile_flags.max_ctx).speed(8192).range(8192..=1_048_576)).changed();
                    ui.label("Parallel slots:");
                    ch |= ui.add(egui::DragValue::new(&mut self.profile_flags.parallel).range(1..=16)).changed();
                    ui.end_row();

                    ui.label("--kv:");
                    egui::ComboBox::from_id_salt("st_kv").selected_text(&self.profile_flags.kv).show_ui(ui, |ui| {
                        for k in ["int8", "fp16", "q4_0", "k8v4"] {
                            ch |= ui.selectable_value(&mut self.profile_flags.kv, k.into(), k).changed();
                        }
                    });
                    ui.label("--chunk:");
                    ch |= ui.add(egui::DragValue::new(&mut self.profile_flags.chunk).speed(128).range(128..=8192)).changed();
                    ui.end_row();

                    ui.label("Effort:");
                    egui::ComboBox::from_id_salt("st_eff").selected_text(&self.profile_flags.effort).show_ui(ui, |ui| {
                        for e in ["xhigh", "high", "low", "none"] {
                            ch |= ui.selectable_value(&mut self.profile_flags.effort, e.into(), e).changed();
                        }
                    });
                    ui.label("Thinking:");
                    egui::ComboBox::from_id_salt("st_thk").selected_text(&self.profile_flags.thinking).show_ui(ui, |ui| {
                        for t in ["on", "off"] {
                            ch |= ui.selectable_value(&mut self.profile_flags.thinking, t.into(), t).changed();
                        }
                    });
                    ui.end_row();

                    ui.label("MTP Mode:");
                    egui::ComboBox::from_id_salt("st_mtp").selected_text(&self.profile_flags.qwen4_mtp_mode).show_ui(ui, |ui| {
                        for m in ["auto", "on", "off"] {
                            ch |= ui.selectable_value(&mut self.profile_flags.qwen4_mtp_mode, m.into(), m).changed();
                        }
                    });
                    ui.label("Blackwell PDL:");
                    ch |= ui.checkbox(&mut self.profile_flags.pdl_enabled, "STRATA_Q4_D_PDL=1").changed();
                    ui.end_row();

                    ui.label("Vision Device:");
                    egui::ComboBox::from_id_salt("st_vdev").selected_text(&self.profile_flags.vision_device).show_ui(ui, |ui| {
                        for d in ["auto", "gpu", "cpu"] {
                            ch |= ui.selectable_value(&mut self.profile_flags.vision_device, d.into(), d).changed();
                        }
                    });
                    ui.label("Vision Reserve MiB:");
                    ch |= ui.add(egui::DragValue::new(&mut self.profile_flags.vision_reserve_mib).range(0..=8192)).changed();
                    ui.end_row();
                });
            });

            ui.add_space(8.0);
            ui.group(|ui| {
                ui.label(RichText::new("MODEL BUNDLE FILE PATHS").monospace().size(11.0).strong().color(pal.ink_muted));
                ui.add_space(4.0);
                for (lbl, field) in [
                    ("Main .strata/.gguf:", &mut self.profile_flags.model_path),
                    ("PLE .gguf:         ", &mut self.profile_flags.ple_gguf_path),
                    ("MTP .strata:       ", &mut self.profile_flags.mtp_path),
                    ("Vision .strata:    ", &mut self.profile_flags.vision_path),
                    ("Tokenizer dir:     ", &mut self.profile_flags.tokenizer_path),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(lbl).monospace().size(11.5).color(pal.ink_soft));
                        ch |= ui.add(egui::TextEdit::singleline(field).desired_width(470.0)).changed();
                        if ui.small_button("Browse").clicked() {
                            let picked = if lbl.contains("dir") {
                                rfd::FileDialog::new().pick_folder()
                            } else {
                                rfd::FileDialog::new().add_filter("Strata/GGUF", &["strata", "gguf"]).pick_file()
                            };
                            if let Some(p) = picked {
                                *field = p.display().to_string();
                                ch = true;
                            }
                        }
                    });
                }
            });

            if ch {
                self.profile_dirty = true;
            }
        });
    }

    fn render_hf_bundles_page(&mut self, ui: &mut egui::Ui, pal: Palette) {
        let dl = self.hf.download.lock().unwrap().clone();
        if dl.active || !dl.completed_files.is_empty() || dl.error.is_some() {
            egui::Frame::new()
                .fill(pal.surface)
                .inner_margin(egui::Margin::same(10))
                .corner_radius(CornerRadius::same(8))
                .stroke(Stroke::new(1.0_f32, if dl.error.is_some() { pal.danger } else { pal.accent }))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("[{}/{}] {}  ·  {}", dl.current_idx, dl.total_files, dl.current_file, dl.phase)).monospace().strong().color(pal.ink));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if dl.active {
                                if pill_button(ui, "Cancel", pal.danger, false, pal).clicked() {
                                    self.hf.cancel_active_download();
                                }
                            } else if !dl.completed_files.is_empty() {
                                if pill_button(ui, "Create Strata Profile from Bundle", pal.accent, true, pal).clicked() {
                                    let main_p = dl.completed_files.iter().find(|(r, _)| *r == BundleRole::Main).map(|(_, p)| p.as_path());
                                    let ple_p = dl.completed_files.iter().find(|(r, _)| *r == BundleRole::Ple).map(|(_, p)| p.as_path());
                                    let mtp_p = dl.completed_files.iter().find(|(r, _)| *r == BundleRole::Mtp).map(|(_, p)| p.as_path());
                                    let vis_p = dl.completed_files.iter().find(|(r, _)| *r == BundleRole::Vision).map(|(_, p)| p.as_path());
                                    if let Some(mp) = main_p {
                                        match create_profile_from_bundle(&self.root_path(), &self.bundle_profile_slug, mp, ple_p, mtp_p, vis_p, self.server_port()) {
                                            Ok(created) => {
                                                let fname = created.file_name().unwrap_or_default().to_string_lossy().to_string();
                                                self.prefs.selected_profile = fname.clone();
                                                save_prefs(&self.prefs);
                                                self.refresh_profiles_and_backups();
                                                self.load_selected_profile();
                                                self.notify(format!("Created & selected {fname}!"), pal.accent);
                                            }
                                            Err(e) => self.notify(e, pal.danger),
                                        }
                                    } else {
                                        self.notify("Bundle has no Main .strata/.gguf file selected.", pal.warn);
                                    }
                                }
                            }
                        });
                    });
                    if dl.total_bytes > 0 {
                        let frac = (dl.downloaded_bytes as f64 / dl.total_bytes as f64).clamp(0.0, 1.0) as f32;
                        let done_g = dl.downloaded_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                        let tot_g = dl.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                        ui.label(RichText::new(format!("{done_g:.2} / {tot_g:.2} GiB ({:.1}%) · {:.1} MiB/s", frac * 100.0, dl.speed_mib_s)).monospace().size(11.0).color(pal.ink_soft));
                        draw_capsule_bar(ui, frac, pal.accent, pal, 5.0);
                    }
                    if let Some(err) = &dl.error {
                        ui.label(RichText::new(err).monospace().size(11.0).color(pal.danger));
                    }
                });
            ui.add_space(6.0);
        }

        // Search + Quick Presets
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Search HF:").strong().color(pal.ink_soft));
            let resp = ui.add(egui::TextEdit::singleline(&mut self.hf_query).desired_width(220.0));
            egui::ComboBox::from_id_salt("st_hf_sort").selected_text(&self.hf_sort).width(105.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.hf_sort, "downloads".into(), "downloads");
                ui.selectable_value(&mut self.hf_sort, "lastModified".into(), "lastModified");
                ui.selectable_value(&mut self.hf_sort, "likes".into(), "likes");
            });
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if pill_button(ui, "Search", pal.accent, true, pal).clicked() || enter {
                self.hf.search(self.hf_query.clone(), &self.hf_sort);
            }
            for (lbl, q) in [("strata-engine", "strata-engine"), ("Uncensored Strata", "Uncensored-Strata"), ("ISTA-DASLab", "ISTA-DASLab")] {
                if ui.small_button(lbl).clicked() {
                    self.hf_query = q.into();
                    self.hf.search(q.into(), &self.hf_sort);
                }
            }
            if self.hf.searching.load(Ordering::SeqCst) {
                ui.spinner();
            }
        });

        ui.add_space(6.0);

        ui.columns(2, |cols| {
            cols[0].group(|ui| {
                ui.label(RichText::new("REPOSITORIES").monospace().size(11.0).strong().color(pal.ink_muted));
                ui.add_space(4.0);
                let repos = self.hf.repos.lock().unwrap().clone();
                let selected = self.hf.selected_repo.lock().unwrap().clone();
                egui::ScrollArea::vertical().id_salt("st_hf_repos").show(ui, |ui| {
                    for r in &repos {
                        let sel = selected.as_deref() == Some(r.id.as_str());
                        if ui
                            .selectable_label(sel, RichText::new(format!("{}   ↓{} ♥{}", r.id, r.downloads, r.likes)).monospace().size(11.5).color(if sel { pal.accent } else { pal.ink }))
                            .clicked()
                        {
                            self.bundle_profile_slug = r.id.split('/').next_back().unwrap_or("custom").to_ascii_lowercase();
                            self.hf.inspect_repo(r.id.clone());
                        }
                    }
                });
            });

            cols[1].group(|ui| {
                let sel_name = self.hf.selected_repo.lock().unwrap().clone().unwrap_or_else(|| "Select a repository".into());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("MULTI-FILE BUNDLE · {sel_name}")).monospace().size(11.0).strong().color(pal.ink_muted));
                    if self.hf.inspecting.load(Ordering::SeqCst) {
                        ui.spinner();
                    }
                });
                ui.add_space(4.0);

                let mut total_sel_bytes: u64 = 0;
                let mut selected_files = Vec::new();
                {
                    let mut files = self.hf.repo_files.lock().unwrap();
                    egui::ScrollArea::vertical().id_salt("st_hf_files").max_height(260.0).show(ui, |ui| {
                        if files.is_empty() {
                            ui.label(RichText::new("Select a repository to view .strata & .gguf bundle files.").color(pal.ink_muted));
                        }
                        for f in files.iter_mut() {
                            let gib = f.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                            let role_col = match f.role {
                                BundleRole::Main => pal.accent,
                                BundleRole::Ple => pal.info,
                                BundleRole::Mtp => pal.warn,
                                BundleRole::Vision => pal.ink_soft,
                            };
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut f.selected, "");
                                ui.label(RichText::new(format!("[{}]", f.role.label())).monospace().size(10.5).strong().color(role_col));
                                ui.label(RichText::new(&f.filename).monospace().size(11.0).color(pal.ink));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format!("{gib:.2} GiB")).monospace().size(11.0).color(pal.ink_muted));
                                });
                            });
                            if f.selected {
                                total_sel_bytes += f.size_bytes;
                                selected_files.push(f.clone());
                            }
                        }
                    });
                }

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Profile slug:");
                    ui.add(egui::TextEdit::singleline(&mut self.bundle_profile_slug).desired_width(170.0));
                    let sel_g = total_sel_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                    ui.label(RichText::new(format!("{} file(s) · {sel_g:.2} GiB", selected_files.len())).monospace().size(11.0).color(pal.ink_muted));
                });
                ui.add_space(4.0);
                ui.add_enabled_ui(!dl.active && !selected_files.is_empty(), |ui| {
                    if pill_button(ui, "Download Selected Bundle (SHA-256 Verified)", pal.accent, true, pal).clicked() {
                        let dest = PathBuf::from(&self.prefs.models_dir).join(&self.bundle_profile_slug);
                        let tok = if self.prefs.hf_token.trim().is_empty() { None } else { Some(self.prefs.hf_token.clone()) };
                        self.hf.start_bundle_download(selected_files, dest, tok);
                    }
                });
            });
        });
    }

    fn render_build_git_page(&mut self, ui: &mut egui::Ui, pal: Palette) {
        let gi = self.proc_mgr.git_info.lock().unwrap().clone();
        let busy = self.proc_mgr.build_running.load(Ordering::SeqCst);
        let status_txt = self.proc_mgr.build_status.lock().unwrap().clone();

        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("STRATA REPOSITORY & ENGINE BUILDER").monospace().size(11.0).strong().color(pal.ink_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(format!("Status: {status_txt}")).monospace().size(11.5).color(if busy { pal.warn } else { pal.ink_soft }));
                });
            });
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("Strata Folder:").monospace().color(pal.ink_soft));
                let r = ui.add(egui::TextEdit::singleline(&mut self.prefs.strata_root).desired_width(300.0));
                if r.lost_focus() {
                    let p = self.root_path();
                    self.apply_new_strata_root(p, pal);
                }
                if ui.button("Browse Existing...").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.apply_new_strata_root(dir, pal);
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("Git Repo URL: ").monospace().color(pal.ink_soft));
                if ui.add(egui::TextEdit::singleline(&mut self.prefs.git_repo_url).hint_text(OFFICIAL_STRATA_REPO).desired_width(320.0)).changed() {
                    save_prefs(&self.prefs);
                }
                ui.label("Branch:");
                if ui.add(egui::TextEdit::singleline(&mut self.prefs.git_branch).desired_width(80.0)).changed() {
                    save_prefs(&self.prefs);
                }
                if ui.small_button("Official").on_hover_text(OFFICIAL_STRATA_REPO).clicked() {
                    self.prefs.git_repo_url = OFFICIAL_STRATA_REPO.into();
                    self.prefs.git_branch = "main".into();
                    save_prefs(&self.prefs);
                }
            });

            ui.add_space(4.0);
            if gi.is_repo {
                let behind = gi.behind.map(|n| if n == 0 { "up to date".into() } else { format!("{n} behind origin") }).unwrap_or_else(|| "fetch to check".into());
                ui.label(RichText::new(format!("Branch: {} @ {} ({behind}) · Origin: {}", gi.branch, gi.commit, gi.remote_url)).monospace().size(11.5).color(pal.ink));
                if !gi.subject.is_empty() {
                    ui.label(RichText::new(format!("HEAD: {}", gi.subject)).monospace().size(11.0).color(pal.ink_muted));
                }
            } else {
                ui.label(RichText::new("Folder is not a git repo — pick an existing Strata install or click Clone Repo.").color(pal.warn));
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (name, ok) in [
                    ("CUDA 13.x nvcc", gi.cuda13_path.is_some()),
                    ("VS 2022 Build Tools", gi.vs2022_vcvars.is_some()),
                    ("Ninja", gi.ninja_path.is_some()),
                    ("engine/CMakeLists.txt", gi.has_engine_cmake),
                ] {
                    ui.label(RichText::new(format!("[{}] {name}", if ok { "OK" } else { "MISSING" })).monospace().size(11.0).color(if ok { pal.accent_text } else { pal.danger }));
                    ui.add_space(8.0);
                }
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if !gi.is_repo {
                        if pill_button(ui, "Clone Repo", pal.accent, true, pal).clicked() {
                            self.proc_mgr.clone_only(self.root_path(), self.prefs.git_repo_url.clone(), self.prefs.git_branch.clone());
                        }
                    } else {
                        if ui.button("Check Updates (git fetch)").clicked() {
                            self.proc_mgr.refresh_git_and_toolchain(self.root_path(), true);
                        }
                        if ui.button("Git Pull").clicked() {
                            self.proc_mgr.git_pull(self.root_path());
                        }
                        let trimmed = self.prefs.git_repo_url.trim();
                        if !trimmed.is_empty() && !gi.remote_url.eq_ignore_ascii_case(trimmed) {
                            if pill_button(ui, "Switch Origin URL", pal.warn, false, pal).clicked() {
                                self.proc_mgr.set_remote_url(self.root_path(), self.prefs.git_repo_url.clone());
                            }
                        }
                        if pill_button(ui, "Run Strata Updater (--update)", pal.accent, false, pal).clicked() {
                            self.proc_mgr.run_strata_updater(self.root_path());
                        }
                        if pill_button(ui, "Pull & Build Engine from Source", pal.accent, true, pal).clicked() {
                            self.proc_mgr.build_engine_from_source(self.root_path(), true);
                        }
                    }
                });
                if busy && pill_button(ui, "Cancel", pal.danger, false, pal).clicked() {
                    self.proc_mgr.cancel_build();
                }
                if ui.button("Clear").clicked() {
                    self.proc_mgr.build_logs.lock().unwrap().clear();
                }
            });
        });

        ui.add_space(6.0);
        let lines: Vec<String> = self.proc_mgr.build_logs.lock().unwrap().iter().cloned().collect();
        egui::Frame::new()
            .fill(pal.code_bg)
            .inner_margin(egui::Margin::same(10))
            .corner_radius(CornerRadius::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    if lines.is_empty() {
                        ui.label(RichText::new("Git, updater, and CMake/CUDA build output will stream here.").monospace().size(11.5).color(pal.ink_muted));
                    }
                    for l in &lines {
                        let col = if l.contains("ERROR") || l.contains("FAILED") {
                            pal.danger
                        } else if l.contains("===") || l.contains("succeeded") {
                            pal.accent
                        } else {
                            Color32::from_rgb(0xC7, 0xCD, 0xD3)
                        };
                        ui.label(RichText::new(l).monospace().size(11.5).color(col));
                    }
                });
            });
    }

    fn render_logs_page(&mut self, ui: &mut egui::Ui, pal: Palette) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.log_warnings_only, "Warnings / Errors only");
            ui.checkbox(&mut self.log_follow, "Auto-scroll");
            ui.label("Filter:");
            ui.add(egui::TextEdit::singleline(&mut self.log_filter).desired_width(220.0));
            if ui.button("Clear").clicked() {
                self.proc_mgr.local_logs.lock().unwrap().clear();
            }
        });
        ui.add_space(6.0);
        let lines: Vec<String> = self.proc_mgr.local_logs.lock().unwrap().iter().cloned().collect();
        let needle = self.log_filter.to_ascii_lowercase();
        egui::Frame::new()
            .fill(pal.code_bg)
            .inner_margin(egui::Margin::same(10))
            .corner_radius(CornerRadius::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(self.log_follow).auto_shrink([false, false]).show(ui, |ui| {
                    for line in &lines {
                        let is_warn = line.contains("WARN") || line.contains("warn") || line.contains("ERROR") || line.contains("error") || line.contains("[err]");
                        if self.log_warnings_only && !is_warn {
                            continue;
                        }
                        if !needle.is_empty() && !line.to_ascii_lowercase().contains(&needle) {
                            continue;
                        }
                        let col = if line.contains("ERROR") || line.contains("error") {
                            pal.danger
                        } else if is_warn {
                            pal.warn
                        } else {
                            Color32::from_rgb(0xD5, 0xDC, 0xE2)
                        };
                        ui.label(RichText::new(line).monospace().size(11.5).color(col));
                    }
                });
            });
    }

    fn render_backups_prefs_page(&mut self, ui: &mut egui::Ui, pal: Palette) {
        ui.columns(2, |cols| {
            cols[0].group(|ui| {
                ui.label(RichText::new("PREFERENCES").monospace().size(11.0).strong().color(pal.ink_muted));
                ui.add_space(6.0);
                let mut ch = false;
                ui.horizontal(|ui| {
                    ui.label("Strata folder:");
                    let r = ui.add(egui::TextEdit::singleline(&mut self.prefs.strata_root).desired_width(220.0));
                    if r.lost_focus() {
                        let p = self.root_path();
                        self.apply_new_strata_root(p, pal);
                    }
                    if ui.button("Browse").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.apply_new_strata_root(d, pal);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Models dir:   ");
                    ch |= ui.add(egui::TextEdit::singleline(&mut self.prefs.models_dir).desired_width(220.0)).changed();
                    if ui.button("Browse").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.prefs.models_dir = d.display().to_string();
                            ch = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Server URL:   ");
                    if ui.add(egui::TextEdit::singleline(&mut self.prefs.server_url).desired_width(220.0)).changed() {
                        *self.base_url_shared.lock().unwrap() = self.prefs.server_url.clone();
                        *self.port_shared.lock().unwrap() = parse_port(&self.prefs.server_url);
                        ch = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("HF Token:     ");
                    ch |= ui.add(egui::TextEdit::singleline(&mut self.prefs.hf_token).password(true).hint_text("optional").desired_width(220.0)).changed();
                });
                ch |= ui.checkbox(&mut self.prefs.stop_on_exit, "Stop managed Strata when closing this window").changed();
                if ch {
                    save_prefs(&self.prefs);
                }
            });

            cols[1].group(|ui| {
                ui.label(RichText::new("BACKUP & RESTORE STRATA PROFILES").monospace().size(11.0).strong().color(pal.ink_muted));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Label:");
                    ui.add(egui::TextEdit::singleline(&mut self.backup_label).hint_text("e.g. compact-pdl-tuned").desired_width(170.0));
                    if pill_button(ui, "Save Backup", pal.accent, true, pal).clicked() {
                        match create_backup(&self.root_path(), &self.backup_label, self.backup_include_companions) {
                            Ok(p) => {
                                self.backup_label.clear();
                                self.refresh_profiles_and_backups();
                                self.notify(format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()), pal.accent);
                            }
                            Err(e) => self.notify(e, pal.danger),
                        }
                    }
                });
                ui.checkbox(&mut self.backup_include_companions, "Include Hermes + Zed + OpenCode configs in backup");
                ui.checkbox(&mut self.restore_companions, "Also restore companion configs on restore");
                ui.horizontal(|ui| {
                    if ui.button("Export Backup to File...").clicked() {
                        if let Some(dest) = rfd::FileDialog::new().set_file_name("strata-settings-backup.json").add_filter("JSON", &["json"]).save_file() {
                            match create_backup(&self.root_path(), "export-tmp", self.backup_include_companions).and_then(|tmp| {
                                let r = fs::copy(&tmp, &dest).map_err(|e| e.to_string());
                                let _ = fs::remove_file(&tmp);
                                r
                            }) {
                                Ok(_) => self.notify(format!("Exported to {}", dest.display()), pal.accent),
                                Err(e) => self.notify(e, pal.danger),
                            }
                        }
                    }
                    if ui.button("Load Custom Profile / Backup...").clicked() {
                        if let Some(src) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() {
                            match restore_backup(&self.root_path(), &src, self.restore_companions) {
                                Ok(msg) => {
                                    self.refresh_profiles_and_backups();
                                    self.load_selected_profile();
                                    self.notify(msg, pal.accent);
                                }
                                Err(e) => self.notify(e, pal.danger),
                            }
                        }
                    }
                });
                ui.separator();
                let snaps = self.backups.clone();
                egui::ScrollArea::vertical().id_salt("st_backups_scroll").max_height(210.0).show(ui, |ui| {
                    if snaps.is_empty() {
                        ui.label(RichText::new("No backups saved yet.").color(pal.ink_muted));
                    }
                    for b in snaps {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&b.name).monospace().size(11.0).color(pal.ink_soft));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Restore").clicked() {
                                    match restore_backup(&self.root_path(), &b.path, self.restore_companions) {
                                        Ok(msg) => {
                                            self.refresh_profiles_and_backups();
                                            self.load_selected_profile();
                                            self.notify(msg, pal.accent);
                                        }
                                        Err(e) => self.notify(e, pal.danger),
                                    }
                                }
                                ui.label(RichText::new(format!("{} KB", (b.size_bytes + 1023) / 1024)).monospace().size(10.5).color(pal.ink_muted));
                            });
                        });
                    }
                });
            });
        });
    }
}

impl eframe::App for StrataUiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(500));
        let pal = palette(self.prefs.dark_mode);
        let snap = self.telemetry.lock().unwrap().clone();

        egui::SidePanel::left("strata_sidebar")
            .resizable(true)
            .default_width(256.0)
            .width_range(190.0..=420.0)
            .frame(egui::Frame::new().fill(pal.sidebar).inner_margin(egui::Margin::symmetric(12, 10)).stroke(Stroke::new(1.0_f32, pal.line_soft)))
            .show(ctx, |ui| self.render_sidebar(ctx, ui, &snap, pal));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal.bg).inner_margin(egui::Margin::symmetric(18, 14)))
            .show(ctx, |ui| {
                // Foreign-service port warning banner (e.g. Basalt running on same port)
                if let Some(svc) = &snap.foreign_service {
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(pal.warn.r(), pal.warn.g(), pal.warn.b(), 28))
                        .stroke(Stroke::new(1.0_f32, pal.warn))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Port {} is currently serving '{svc}' (not Strata). Strata-UI will not attach to or stop it. Use port 8081 for Strata in Profiles & Flags / Backups & Prefs.",
                                    self.server_port()
                                ))
                                .monospace()
                                .size(11.5)
                                .color(pal.warn),
                            );
                        });
                    ui.add_space(6.0);
                }

                // Top toast / status strip
                if let Some((msg, col, at)) = &self.toast {
                    if at.elapsed() < Duration::from_secs(7) {
                        ui.horizontal(|ui| {
                            status_pill(ui, msg, *col);
                        });
                        ui.add_space(6.0);
                    }
                } else if let Some(msg) = &snap.action_message {
                    ui.horizontal(|ui| {
                        status_pill(ui, msg, if snap.action_busy { pal.warn } else { pal.accent });
                    });
                    ui.add_space(6.0);
                }

                match self.page {
                    Page::Monitor => self.render_monitor_page(ui, &snap, pal),
                    Page::Chat => self.render_chat_page(ui, &snap, pal),
                    Page::Profiles => self.render_profiles_page(ui, pal),
                    Page::HfBundles => self.render_hf_bundles_page(ui, pal),
                    Page::BuildGit => self.render_build_git_page(ui, pal),
                    Page::Logs => self.render_logs_page(ui, pal),
                    Page::BackupsPrefs => self.render_backups_prefs_page(ui, pal),
                }
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        save_prefs(&self.prefs);
        if self.prefs.stop_on_exit && self.proc_mgr.managed_running.load(Ordering::SeqCst) {
            self.proc_mgr.stop_strata(self.server_port());
        }
    }
}

fn parse_port(url: &str) -> u16 {
    url.rsplit(':')
        .next()
        .and_then(|s| s.split('/').next())
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8081)
}

fn pad_tail(raw: &[Option<f32>], len: usize) -> Vec<Option<f32>> {
    let mut out: Vec<Option<f32>> = raw.iter().rev().take(len).copied().collect();
    out.reverse();
    while out.len() < len {
        out.insert(0, None);
    }
    out
}

fn compute_badge(snap: &TelemetryState, managed: bool, attached_pid: u32, pal: Palette) -> (String, Color32) {
    if let Some(svc) = &snap.foreign_service {
        return (format!("Port busy ({svc})"), pal.warn);
    }
    if !snap.online {
        return if managed {
            ("Starting...".into(), pal.warn)
        } else if attached_pid != 0 {
            (format!("Orphan PID {attached_pid}"), pal.warn)
        } else {
            ("Offline".into(), pal.ink_muted)
        };
    }
    if let Some(st) = &snap.status {
        if st.loading {
            return ("Loading...".into(), pal.warn);
        }
        if !st.loaded {
            return ("Unloaded".into(), pal.ink_soft);
        }
    }
    if let Some(m) = &snap.metrics {
        if m.live.state == "generating" {
            return ("Generating".into(), pal.accent);
        }
        if m.live.state == "reading" {
            return ("Reading prompt".into(), pal.info);
        }
    }
    if !managed && attached_pid != 0 {
        (format!("Ready · Attached {attached_pid}"), pal.accent)
    } else {
        ("Ready".into(), pal.accent)
    }
}

fn main() -> eframe::Result<()> {
    let icon = egui::IconData {
        rgba: icon_art::render_rgba(64),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(concat!("Strata Control v", env!("CARGO_PKG_VERSION")))
            .with_icon(Arc::new(icon))
            .with_inner_size([1200.0, 770.0])
            .with_min_inner_size([960.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Strata Control",
        options,
        Box::new(|cc| Ok(Box::new(StrataUiApp::new(cc)))),
    )
}
