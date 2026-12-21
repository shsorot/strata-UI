#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod config_mgr;
mod editors;
mod fit;
mod hf;
mod icon_art;
mod jsonc;
mod markdown;
mod prereqs;
mod process;
mod theme;
mod unsloth;
mod vscode_ext;

use api::{post_control_async, run_quick_prompt, send_chat_stream, spawn_poller, TelemetryState};
use config_mgr::{
    apply_profile_flags, create_backup, create_profile_from_bundle, export_backup_to, list_backups,
    list_profiles, load_prefs, parse_profile_flags, restore_backup, save_prefs, BackupEntry,
    ProfileEntry, ProfileFlags, UiPrefs, OFFICIAL_STRATA_REPO,
};
use editors::{
    collect_profile_models, configure_editor, detect_all_editors, install_codium_extension,
    merge_live_models, normalize_server_root, openai_base_url, preview_editor_snippet,
    remove_editor_strata, DetectedEditor, EditorId, StrataModelInfo,
};
use eframe::egui::{self, Color32, CornerRadius, FontId, RichText, Stroke, Vec2};
use fit::{
    assess_bundle_fit, assess_file_fit, detect_system_memory, estimate_repo_fit_heuristic,
    extract_readme_memory_hints, FitTier, SystemMemoryProfile,
};
use hf::{
    file_disk_status, hf_repo_url, BundleRole, FileDiskStatus, HfManager, HfModelCard,
    TrackedStatus,
};
use markdown::render_markdown;
use prereqs::{PlatformOverride, PrereqCategory, PrereqManager};
use process::{BuildTarget, ProcessManager};
use serde_json::json;
use std::collections::HashSet;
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
    ModelsProfiles,
    Editors,
    HfBundles,
    BuildSettings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MonitorSubTab {
    Overview,
    Logs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SystemSubTab {
    BuildGit,
    Prerequisites,
    PrefsBackups,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HfRightView {
    Files,
    ModelCard,
}

struct StrataUiApp {
    prefs: UiPrefs,
    base_url_shared: Arc<Mutex<String>>,
    port_shared: Arc<Mutex<u16>>,
    telemetry: Arc<Mutex<TelemetryState>>,
    proc_mgr: ProcessManager,
    prereqs: PrereqManager,
    hf: HfManager,

    page: Page,
    monitor_tab: MonitorSubTab,
    system_tab: SystemSubTab,
    toast: Option<(String, Color32, Instant)>,

    // Profiles & Cached Model Catalog
    profiles: Vec<ProfileEntry>,
    cached_profile_models: Vec<StrataModelInfo>,
    profile_raw: String,
    profile_flags: ProfileFlags,
    profile_dirty: bool,
    show_raw_json: bool,

    // Monitor: Live VRAM lending + compact tok/s benchmark
    vram_reserve_mib: u64,
    bench_prompt: String,
    bench_max_tokens: u64,

    // Native Streaming Chat
    chat_input: String,
    chat_system: String,
    chat_temp: f32,
    chat_max_tokens: u64,
    chat_cancel: Arc<std::sync::atomic::AtomicBool>,

    // Server Logs (sub-tab of Monitor)
    log_warnings_only: bool,
    log_filter: String,
    log_follow: bool,

    // HF Bundles
    hf_query: String,
    hf_sort: String,
    hf_loaded: bool,
    bundle_profile_slug: String,
    hf_right_view: HfRightView,
    hf_card_popout_open: bool,
    hf_card_show_raw: bool,
    hf_card_copied_code: Option<(usize, Instant)>,
    hf_only_fits: bool,
    sys_mem: Arc<Mutex<SystemMemoryProfile>>,

    // Build & Settings
    pull_before_build: bool,
    prereq_platform_override: PlatformOverride,
    prereq_visible_console: bool,
    prereq_banner_dismissed: bool,
    backup_label: String,
    backups: Vec<BackupEntry>,

    // Editor Integrations
    detected_editors: Vec<DetectedEditor>,
    excluded_sync_models: HashSet<String>,
    preview_editor: Option<EditorId>,
    show_undetected_editors: bool,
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
        // Keep server_url synced with selected profile's port so legacy 8080 prefs never collide with Basalt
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

        let prereqs = PrereqManager::default();
        prereqs.scan_async(root.clone(), PlatformOverride::Auto);

        let hf = HfManager::default();
        hf.refresh_tracked(&PathBuf::from(&prefs.models_dir));

        let sys_mem = Arc::new(Mutex::new(SystemMemoryProfile::default()));
        {
            let mem_arc = sys_mem.clone();
            std::thread::spawn(move || {
                let detected = detect_system_memory();
                *mem_arc.lock().unwrap() = detected;
            });
        }

        let cached_profile_models = collect_profile_models(&root, &prefs.selected_profile);
        let backups = list_backups(&root);

        let mut app = Self {
            prefs,
            base_url_shared,
            port_shared,
            telemetry,
            proc_mgr,
            prereqs,
            hf,
            page: Page::Monitor,
            monitor_tab: MonitorSubTab::Overview,
            system_tab: SystemSubTab::BuildGit,
            toast: None,
            profiles,
            cached_profile_models,
            profile_raw: String::new(),
            profile_flags: ProfileFlags::default(),
            profile_dirty: false,
            show_raw_json: false,
            vram_reserve_mib: 0,
            bench_prompt: "Write a 3-line Python function to compute Black-Scholes call delta.".into(),
            bench_max_tokens: 160,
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
            hf_right_view: HfRightView::Files,
            hf_card_popout_open: false,
            hf_card_show_raw: false,
            hf_card_copied_code: None,
            hf_only_fits: false,
            sys_mem,
            pull_before_build: true,
            prereq_platform_override: PlatformOverride::Auto,
            prereq_visible_console: true,
            prereq_banner_dismissed: false,
            backup_label: String::new(),
            backups,
            detected_editors: Vec::new(),
            excluded_sync_models: HashSet::new(),
            preview_editor: None,
            show_undetected_editors: false,
        };
        app.load_selected_profile();
        app.rescan_editors();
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

    fn sync_server_url_to_port(&mut self, port: u16) {
        if self.server_port() != port {
            self.prefs.server_url = format!("http://127.0.0.1:{port}");
            *self.base_url_shared.lock().unwrap() = self.prefs.server_url.clone();
            *self.port_shared.lock().unwrap() = port;
            save_prefs(&self.prefs);
        }
    }

    fn notify(&mut self, msg: impl Into<String>, col: Color32) {
        self.toast = Some((msg.into(), col, Instant::now()));
    }

    fn rescan_editors(&mut self) {
        self.detected_editors = detect_all_editors(&self.profile_flags.model_name, &self.prefs.server_url);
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
        self.cached_profile_models = collect_profile_models(&root, &self.prefs.selected_profile);
        self.backups = list_backups(&root);
    }

    fn models_with_live_overlay(&self, snap: &TelemetryState) -> Vec<StrataModelInfo> {
        let loaded_model = snap
            .status
            .as_ref()
            .filter(|s| s.loaded)
            .and_then(|s| s.model.as_deref());
        merge_live_models(
            &self.cached_profile_models,
            &self.prefs.selected_profile,
            &snap.live_models,
            loaded_model,
        )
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

    fn select_profile(&mut self, filename: String, server_online: bool) {
        if filename == self.prefs.selected_profile {
            return;
        }
        self.prefs.selected_profile = filename;
        save_prefs(&self.prefs);
        self.load_selected_profile();
        if !server_online && self.profile_flags.port >= 1024 {
            self.sync_server_url_to_port(self.profile_flags.port);
        }
        self.cached_profile_models = collect_profile_models(&self.root_path(), &self.prefs.selected_profile);
        self.rescan_editors();
    }

    fn apply_new_strata_root(&mut self, new_root: PathBuf, pal: Palette) {
        self.prefs.strata_root = new_root.display().to_string();
        save_prefs(&self.prefs);
        self.refresh_profiles_and_backups();
        self.load_selected_profile();
        self.rescan_editors();
        self.proc_mgr.refresh_git_and_toolchain(new_root.clone(), false);
        self.prereqs.scan_async(new_root.clone(), self.prereq_platform_override);
        self.notify(format!("Strata folder set to {}", new_root.display()), pal.accent);
    }

    /// Serializes either visual flags or raw JSON to disk, keeps poller port & cached models synced.
    fn save_current_profile(&mut self) -> Result<(PathBuf, u16), String> {
        let Some(path) = self.selected_profile_path() else {
            return Err("No profile selected.".into());
        };
        let (pretty, updated_flags) = if self.show_raw_json {
            let v = serde_json::from_str::<serde_json::Value>(&self.profile_raw)
                .map_err(|e| format!("Invalid JSON: {e}"))?;
            let p = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())? + "\n";
            let f = parse_profile_flags(&p)?;
            (p, f)
        } else {
            let p = apply_profile_flags(&self.profile_raw, &self.profile_flags)?;
            (p, self.profile_flags.clone())
        };
        fs::write(&path, &pretty).map_err(|e| format!("Save failed: {e}"))?;
        let port = updated_flags.port;
        self.profile_raw = pretty;
        self.profile_flags = updated_flags;
        self.profile_dirty = false;
        self.sync_server_url_to_port(port);
        self.refresh_profiles_and_backups();
        self.rescan_editors();
        Ok((path, port))
    }

    fn render_sidebar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);

        // Brand lockup
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            draw_strata_mark(ui, 30.0, pal);
            ui.vertical(|ui| {
                ui.label(RichText::new("Strata").size(20.0).strong().color(pal.ink));
                ui.label(
                    RichText::new(concat!("Control v", env!("CARGO_PKG_VERSION")))
                        .monospace()
                        .size(10.5)
                        .color(pal.ink_muted),
                );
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
        let mut picked_profile: Option<String> = None;
        let combo_resp = egui::ComboBox::from_id_salt("sidebar_profile_picker")
            .selected_text(RichText::new(&cur_label).monospace().size(11.5).color(pal.ink))
            .width(avail_w)
            .truncate()
            .show_ui(ui, |ui| {
                for p in &self.profiles {
                    let is_sel = p.filename == self.prefs.selected_profile;
                    if ui
                        .selectable_label(
                            is_sel,
                            RichText::new(format!("{} (:{})", p.model_name, p.port)).monospace().size(11.5),
                        )
                        .clicked()
                    {
                        picked_profile = Some(p.filename.clone());
                    }
                }
            });
        combo_resp.response.on_hover_text(&cur_label);
        if let Some(fname) = picked_profile {
            self.select_profile(fname, snap.online || managed);
        }

        ui.add_space(8.0);

        // Explicit Start / Stop / Unload controls
        let is_up = snap.online || managed || attached_pid != 0;
        if !is_up {
            if pill_button(ui, "  Start Strata  ", pal.accent, true, pal).clicked() {
                if let Some(p) = self.selected_profile_path() {
                    let port = self.profile_flags.port;
                    self.sync_server_url_to_port(port);
                    match self.proc_mgr.start_strata(&self.root_path(), &p, port, self.prefs.open_visible_console) {
                        Ok(()) => self.notify("Strata starting...", pal.accent),
                        Err(e) => self.notify(e, pal.danger),
                    }
                } else {
                    self.notify("Select or create a Strata profile first.", pal.warn);
                }
            }
            if ui
                .checkbox(
                    &mut self.prefs.open_visible_console,
                    RichText::new("Visible console").size(11.5).color(pal.ink_soft),
                )
                .on_hover_text("Launch Strata in a separate visible console window (unchecked = stream logs in Monitor -> Server Logs)")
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

        // Streamlined 6-tab navigation rail
        let build_busy = self.proc_mgr.build_running.load(Ordering::SeqCst)
            || self.prereqs.installing.load(Ordering::SeqCst);
        let dl_busy = self.hf.download.lock().unwrap().active;
        let incomplete_dl_n = self.hf.incomplete_count();
        let detected_n = self.detected_editors.iter().filter(|e| e.installed).count();
        let req_missing_n = {
            let rep = self.prereqs.report.lock().unwrap();
            if rep.scanned { rep.missing_required().len() } else { 0 }
        };
        let build_tab_lbl = if build_busy {
            "Build & Settings (Run)".to_string()
        } else if req_missing_n > 0 {
            format!("Build & Settings (!{req_missing_n})")
        } else {
            "Build & Settings".to_string()
        };
        let (hf_tab_lbl, hf_tab_badge) = if dl_busy {
            ("HF Bundles (DL)".to_string(), Some(pal.accent))
        } else if incomplete_dl_n > 0 {
            (format!("HF Bundles (!{incomplete_dl_n})"), Some(pal.warn))
        } else {
            ("HF Bundles".to_string(), None)
        };
        let nav_items = [
            (Page::Monitor, "Monitor".to_string(), None),
            (
                Page::Chat,
                if snap.chat.streaming { "Chat (Live)".into() } else { "Chat".into() },
                if snap.chat.streaming { Some(pal.accent) } else { None },
            ),
            (
                Page::ModelsProfiles,
                if self.profile_dirty { "Models & Profiles *".into() } else { "Models & Profiles".into() },
                None,
            ),
            (Page::Editors, format!("Editors ({detected_n})"), None),
            (Page::HfBundles, hf_tab_lbl, hf_tab_badge),
            (
                Page::BuildSettings,
                build_tab_lbl,
                if build_busy || req_missing_n > 0 { Some(pal.warn) } else { None },
            ),
        ];

        for (p, label, badge) in nav_items {
            let sel = self.page == p;
            let bg = if sel { pal.accent_tint } else { Color32::TRANSPARENT };
            let fg = badge.unwrap_or(if sel { pal.accent_text } else { pal.ink_soft });
            let stroke = if sel {
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 100))
            } else {
                Stroke::NONE
            };
            let btn = egui::Button::new(RichText::new(label).size(13.5).strong().color(fg))
                .fill(bg)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(8))
                .truncate()
                .min_size(Vec2::new(avail_w, 33.0));
            if ui.add(btn).clicked() {
                self.page = p;
                if p == Page::HfBundles {
                    self.hf.refresh_tracked(&PathBuf::from(&self.prefs.models_dir));
                    if !self.hf_loaded {
                        self.hf_loaded = true;
                        self.hf.search(self.hf_query.clone(), &self.hf_sort);
                    }
                }
                if matches!(p, Page::ModelsProfiles | Page::Editors | Page::BuildSettings) {
                    self.refresh_profiles_and_backups();
                }
                if p == Page::Editors {
                    self.rescan_editors();
                }
            }
        }

        // Bottom sidebar footer: canonical Web Chat link + Theme toggle + host URL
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
                if ui
                    .link(RichText::new("Open Strata Web Chat ->").monospace().size(11.5).color(pal.accent_text))
                    .clicked()
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(self.prefs.server_url.clone()));
                }
            }
        });
    }

    fn render_monitor_page(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        let log_n = self.proc_mgr.local_logs.lock().unwrap().len();
        ui.horizontal(|ui| {
            if subtab_button(ui, "Overview", self.monitor_tab == MonitorSubTab::Overview, pal).clicked() {
                self.monitor_tab = MonitorSubTab::Overview;
            }
            if subtab_button(
                ui,
                &format!("Server Logs ({log_n})"),
                self.monitor_tab == MonitorSubTab::Logs,
                pal,
            )
            .clicked()
            {
                self.monitor_tab = MonitorSubTab::Logs;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(tot) = snap.metrics.as_ref().and_then(|m| m.totals.as_ref()) {
                    ui.label(
                        RichText::new(format!(
                            "Session: {} req · {} prompt tok · {} output tok",
                            tot.requests, tot.prompt, tot.written
                        ))
                        .monospace()
                        .size(11.0)
                        .color(pal.ink_muted),
                    );
                }
            });
        });
        ui.add_space(6.0);

        match self.monitor_tab {
            MonitorSubTab::Overview => self.render_monitor_overview(ui, snap, pal),
            MonitorSubTab::Logs => self.render_server_logs(ui, pal),
        }
    }

    fn render_monitor_overview(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        let metrics = snap.metrics.as_ref();
        let status = snap.status.as_ref();

        egui::ScrollArea::vertical().id_salt("monitor_overview_scroll").show(ui, |ui| {
            // Top 3 KPI cards
            ui.columns(3, |cols| {
                // Decode card
                cols[0].group(|ui| {
                    let live_dec = metrics.and_then(|m| m.live.tok_s).filter(|&v| v > 0.0);
                    let last_dec = status
                        .and_then(|s| s.last_timings.as_ref())
                        .map(|t| t.predicted_per_second)
                        .filter(|&v| v > 0.0);
                    let shown = live_dec.or(last_dec);
                    ui.label(RichText::new("DECODE").monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.horizontal(|ui| {
                        let s = shown.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into());
                        ui.label(
                            RichText::new(s)
                                .monospace()
                                .size(36.0)
                                .strong()
                                .color(if live_dec.is_some() { pal.accent } else { pal.ink }),
                        );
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
                    let last_pre = status
                        .and_then(|s| s.last_timings.as_ref())
                        .map(|t| t.prompt_per_second)
                        .filter(|&v| v > 0.0);
                    let shown = live_pre.or(last_pre);
                    ui.label(RichText::new("PREFILL").monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.horizontal(|ui| {
                        let s = shown.map(|v| format!("{v:.0}")).unwrap_or_else(|| "-".into());
                        ui.label(
                            RichText::new(s)
                                .monospace()
                                .size(36.0)
                                .strong()
                                .color(if live_pre.is_some() { pal.info } else { pal.ink }),
                        );
                        ui.label(RichText::new("tok/s").monospace().size(12.0).color(pal.ink_muted));
                    });
                    let hist: Vec<Option<f32>> =
                        if let Some(m) = metrics.filter(|m| !m.history.prefill_tok_s_mean.is_empty()) {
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
                            ui.label(
                                RichText::new(format!(
                                    "VRAM {:.0} / {:.0} MiB · {:.0}°C · {:.0}W",
                                    g.used_mib, g.total_mib, g.temp_c, g.power_w
                                ))
                                .monospace()
                                .size(11.0)
                                .color(pal.ink_soft),
                            );
                            draw_capsule_bar(ui, frac, if frac > 0.92 { pal.warn } else { pal.accent }, pal, 6.0);
                            ui.add_space(6.0);
                        }
                        if let Some(r) = &mach.ram {
                            let frac = if r.total_gib > 0.0 { (r.used_gib / r.total_gib) as f32 } else { 0.0 };
                            ui.label(
                                RichText::new(format!(
                                    "RAM  {:.1} / {:.1} GiB ({:.0}%)",
                                    r.used_gib,
                                    r.total_gib,
                                    frac * 100.0
                                ))
                                .monospace()
                                .size(11.0)
                                .color(pal.ink_soft),
                            );
                            draw_capsule_bar(ui, frac, if frac > 0.88 { pal.warn } else { pal.info }, pal, 6.0);
                        }
                    } else {
                        ui.label(
                            RichText::new("Offline — start Strata or attach to inspect live GPU/RAM.")
                                .size(12.0)
                                .color(pal.ink_muted),
                        );
                        ui.add_space(44.0);
                    }
                });
            });

            ui.add_space(8.0);

            // Expert Heat Bands + Live VRAM Reserve / Lending (/v1/vram)
            ui.columns(2, |cols| {
                cols[0].group(|ui| {
                    let heat = snap.expert_heat.as_ref();
                    let vram_frac = metrics.and_then(|m| {
                        let s = m.engine.expert_slots?;
                        let t = m.engine.expert_total?;
                        if t > 0 { Some(s as f32 / t as f32) } else { None }
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("STRATA EXPERT HEAT BANDS")
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(pal.ink_muted),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(h) = heat.filter(|h| h.ranked > 0) {
                                ui.label(
                                    RichText::new(format!(
                                        "{} layers × {} experts ({} ranked)",
                                        h.layers, h.experts, h.ranked
                                    ))
                                    .monospace()
                                    .size(10.5)
                                    .color(pal.accent_text),
                                );
                            } else if let Some(vf) = vram_frac {
                                ui.label(
                                    RichText::new(format!("{:.0}% experts in VRAM", vf * 100.0))
                                        .monospace()
                                        .size(10.5)
                                        .color(pal.accent_text),
                                );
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

                cols[1].group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("LIVE VRAM RESERVE / LENDING (/v1/vram)")
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(pal.ink_muted),
                        );
                        if let Some(vs) = status.and_then(|s| s.vram.as_ref()) {
                            if let Some(ap) = vs.applied {
                                ui.label(
                                    RichText::new(format!("applied: {ap} MiB"))
                                        .monospace()
                                        .size(10.5)
                                        .color(pal.accent_text),
                                );
                            }
                            if let Some(pend) = vs.pending {
                                ui.label(
                                    RichText::new(format!("pending: {pend} MiB"))
                                        .monospace()
                                        .size(10.5)
                                        .color(pal.warn),
                                );
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Lend VRAM back to games/ComfyUI without unloading Strata, then reclaim.")
                            .size(11.5)
                            .color(pal.ink_soft),
                    );
                    if let Some(err) = status
                        .and_then(|s| s.vram.as_ref())
                        .and_then(|v| v.error.as_deref())
                        .filter(|e| !e.is_empty())
                    {
                        ui.label(RichText::new(format!("VRAM error: {err}")).monospace().size(11.0).color(pal.danger));
                    }
                    ui.add_space(4.0);
                    ui.add(egui::Slider::new(&mut self.vram_reserve_mib, 0..=14336).suffix(" MiB"));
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
                            if ui.button("Reclaim All").clicked() {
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

            // Compact 1-click tok/s Benchmark strip (avoids duplicating the Chat tab)
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("TOK/S BENCHMARK")
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(pal.ink_muted),
                    );
                    ui.add_enabled_ui(snap.online && !snap.quick_prompt.running, |ui| {
                        if pill_button(ui, "Run Smoke Test", pal.accent, true, pal).clicked() {
                            let model = status
                                .and_then(|s| s.model.clone())
                                .unwrap_or_else(|| self.profile_flags.model_name.clone());
                            run_quick_prompt(
                                self.prefs.server_url.clone(),
                                model,
                                self.bench_prompt.clone(),
                                self.bench_max_tokens,
                                self.telemetry.clone(),
                            );
                        }
                    });
                    if snap.quick_prompt.running {
                        ui.spinner();
                    }
                    if !snap.quick_prompt.summary.is_empty() {
                        let col = if snap.quick_prompt.error.is_some() {
                            pal.danger
                        } else {
                            pal.accent_text
                        };
                        ui.label(RichText::new(&snap.quick_prompt.summary).monospace().size(11.5).color(col));
                    }
                });
                if let Some(err) = &snap.quick_prompt.error {
                    ui.label(RichText::new(err).monospace().size(11.0).color(pal.danger));
                }
                egui::CollapsingHeader::new(
                    RichText::new("Customize benchmark prompt / inspect last output")
                        .size(11.0)
                        .color(pal.ink_muted),
                )
                .id_salt("monitor_bench_drawer")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.bench_prompt).desired_width(480.0));
                        ui.label("Max tok:");
                        ui.add(egui::DragValue::new(&mut self.bench_max_tokens).range(16..=2048));
                    });
                    if !snap.quick_prompt.output.is_empty() {
                        ui.add_space(4.0);
                        egui::Frame::new()
                            .fill(pal.code_bg)
                            .inner_margin(egui::Margin::same(8))
                            .corner_radius(CornerRadius::same(6))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("quick_out_scroll")
                                    .max_height(80.0)
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(&snap.quick_prompt.output)
                                                .monospace()
                                                .size(11.0)
                                                .color(Color32::from_rgb(0xE6, 0xE9, 0xEC)),
                                        );
                                    });
                            });
                    }
                });
            });

            ui.add_space(8.0);

            // Strata Processes & Slots side by side
            ui.columns(2, |cols| {
                let instances = self.proc_mgr.detected_instances.lock().unwrap().clone();
                let attached_pid = self.proc_mgr.attached_pid.load(Ordering::SeqCst);
                let orphans = instances.iter().filter(|i| i.is_orphan()).count();

                cols[0].group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("STRATA PROCESSES ({})", instances.len()))
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(if orphans > 0 { pal.warn } else { pal.ink_muted }),
                        );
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
                                ui.label(
                                    RichText::new(format!("PID {:<6} {}", inst.pid, inst.name))
                                        .monospace()
                                        .size(11.5)
                                        .color(pal.ink),
                                );
                                ui.label(RichText::new(format!("{role} · {ram}")).monospace().size(11.0).color(col));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button(RichText::new("Kill").color(pal.danger)).clicked() {
                                        self.proc_mgr.kill_specific_pid(inst.pid);
                                    }
                                    if inst.is_orphan() && ui.small_button("Attach").clicked() {
                                        self.proc_mgr.attach_to_pid(inst.pid);
                                    }
                                });
                            });
                        }
                    }
                });

                cols[1].group(|ui| {
                    ui.label(
                        RichText::new(format!("SLOTS ({})", snap.slots.len()))
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(pal.ink_muted),
                    );
                    ui.add_space(4.0);
                    if snap.slots.is_empty() {
                        ui.label(RichText::new("No active slots.").color(pal.ink_muted));
                    } else {
                        for s in snap.slots.iter().take(6) {
                            let frac = if s.n_ctx > 0 { s.ctx_used as f32 / s.n_ctx as f32 } else { 0.0 };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("Slot {}", s.id + 1)).monospace().strong());
                                let st = if !s.is_processing {
                                    "idle"
                                } else if s.state.as_deref() == Some("prefill") {
                                    "reading"
                                } else {
                                    "decoding"
                                };
                                ui.label(
                                    RichText::new(st)
                                        .monospace()
                                        .size(11.0)
                                        .color(if s.is_processing { pal.accent } else { pal.ink_muted }),
                                );
                                if let Some(tps) = s.tok_s.filter(|&v| v > 0.0) {
                                    ui.label(RichText::new(format!("{tps:.1} t/s")).monospace().size(10.5).color(pal.accent_text));
                                }
                                if s.drafts_offered > 0 {
                                    let pct = (s.drafts_accepted as f64 / s.drafts_offered as f64) * 100.0;
                                    ui.label(
                                        RichText::new(format!("MTP {pct:.0}%"))
                                            .monospace()
                                            .size(10.5)
                                            .color(pal.info),
                                    )
                                    .on_hover_text(format!("Drafts accepted: {} / {}", s.drafts_accepted, s.drafts_offered));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("{}k / {}k", s.ctx_used / 1024, s.n_ctx / 1024))
                                            .monospace()
                                            .size(11.0)
                                            .color(pal.ink_muted),
                                    );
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

    fn render_server_logs(&mut self, ui: &mut egui::Ui, pal: Palette) {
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
                egui::ScrollArea::vertical()
                    .id_salt("server_logs_scroll")
                    .stick_to_bottom(self.log_follow)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if lines.is_empty() {
                            ui.label(
                                RichText::new(
                                    "No integrated server logs yet (if 'Visible console' is enabled, output streams in the separate console window).",
                                )
                                .monospace()
                                .size(11.5)
                                .color(pal.ink_muted),
                            );
                        }
                        for line in &lines {
                            let is_warn = line.contains("WARN")
                                || line.contains("warn")
                                || line.contains("ERROR")
                                || line.contains("error")
                                || line.contains("[err]");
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

    fn render_chat_page(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("NATIVE STREAMING CHAT").monospace().size(12.0).strong().color(pal.ink_muted));
            ui.label(RichText::new("(zero WebView2 VRAM overhead)").monospace().size(11.0).color(pal.ink_muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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

    fn render_models_profiles_page(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        let all_models = self.models_with_live_overlay(snap);
        let managed = self.proc_mgr.managed_running.load(Ordering::SeqCst);

        // Top action bar for saving the selected profile
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("MODELS & PROFILE FLAGS")
                    .monospace()
                    .size(12.0)
                    .strong()
                    .color(pal.ink_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if pill_button(ui, "Save & Restart Strata", pal.accent, true, pal).clicked() {
                    match self.save_current_profile() {
                        Ok((path, port)) => {
                            self.proc_mgr.stop_strata(port);
                            std::thread::sleep(Duration::from_millis(600));
                            match self.proc_mgr.start_strata(&self.root_path(), &path, port, self.prefs.open_visible_console) {
                                Ok(()) => self.notify("Saved profile & restarted Strata.", pal.accent),
                                Err(e) => self.notify(format!("Saved profile, start error: {e}"), pal.danger),
                            }
                        }
                        Err(e) => self.notify(e, pal.danger),
                    }
                }
                if pill_button(ui, "Save Profile", pal.accent, false, pal).clicked() {
                    match self.save_current_profile() {
                        Ok(_) => self.notify("Saved Strata profile.", pal.accent),
                        Err(e) => self.notify(e, pal.danger),
                    }
                }
                let prev_raw = self.show_raw_json;
                if ui.checkbox(&mut self.show_raw_json, "Raw JSON").changed() {
                    if self.show_raw_json && !prev_raw {
                        // Visual -> Raw sync
                        if let Ok(pretty) = apply_profile_flags(&self.profile_raw, &self.profile_flags) {
                            self.profile_raw = pretty;
                        }
                    } else if !self.show_raw_json && prev_raw {
                        // Raw -> Visual sync
                        match parse_profile_flags(&self.profile_raw) {
                            Ok(parsed) => self.profile_flags = parsed,
                            Err(e) => {
                                self.show_raw_json = true;
                                self.notify(format!("Fix JSON before switching back: {e}"), pal.danger);
                            }
                        }
                    }
                }
                if ui.small_button("Refresh").clicked() {
                    self.refresh_profiles_and_backups();
                    self.load_selected_profile();
                }
            });
        });
        ui.add_space(6.0);

        egui::ScrollArea::vertical().id_salt("models_profiles_scroll").show(ui, |ui| {
            // 1. Configured Models Catalog (cached, zero per-frame disk I/O)
            ui.group(|ui| {
                ui.label(
                    RichText::new(format!("CONFIGURED STRATA MODELS ({})", all_models.len()))
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(pal.ink_muted),
                );
                ui.add_space(4.0);
                if all_models.is_empty() {
                    ui.label(
                        RichText::new("No strata-*.json profiles found in <Strata>/terminal. Download a bundle in HF Bundles or set your Strata folder in Build & Settings.")
                            .color(pal.warn),
                    );
                } else {
                    let mut switch_to: Option<String> = None;
                    for m in &all_models {
                        egui::Frame::new()
                            .fill(if m.is_active_profile { pal.accent_tint } else { pal.surface_2 })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if m.is_live_loaded { pal.accent } else { pal.line_soft },
                            ))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(&m.id).monospace().size(12.0).strong().color(pal.ink));
                                    if m.is_live_loaded {
                                        status_pill(ui, "LIVE · LOADED", pal.accent);
                                    } else if m.is_active_profile {
                                        status_pill(ui, "EDITING", pal.info);
                                    }
                                    ui.label(
                                        RichText::new(format!("{} · kv:{} · :{}", m.ctx_label(), m.kv, m.port))
                                            .monospace()
                                            .size(11.0)
                                            .color(pal.ink_soft),
                                    );
                                    if m.vision {
                                        ui.label(RichText::new("[VISION]").monospace().size(10.5).color(pal.info));
                                    }
                                    if m.mtp {
                                        ui.label(RichText::new("[MTP]").monospace().size(10.5).color(pal.warn));
                                    }
                                    if m.thinking {
                                        ui.label(
                                            RichText::new(format!("[THINK:{}]", m.effort))
                                                .monospace()
                                                .size(10.5)
                                                .color(pal.accent_text),
                                        );
                                    }
                                    ui.label(
                                        RichText::new(if m.uses_local_build { "[LOCAL]" } else { "[PREBUILT]" })
                                            .monospace()
                                            .size(10.5)
                                            .color(if m.uses_local_build { pal.accent_text } else { pal.ink_muted }),
                                    );

                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("Copy ID").clicked() {
                                            ui.ctx().copy_text(m.id.clone());
                                            self.notify(format!("Copied '{}'", m.id), pal.accent);
                                        }
                                        if !m.is_active_profile && m.profile_filename.ends_with(".json") {
                                            if ui.small_button("Select / Edit").clicked() {
                                                switch_to = Some(m.profile_filename.clone());
                                            }
                                        }
                                    });
                                });
                            });
                        ui.add_space(4.0);
                    }
                    if let Some(fname) = switch_to {
                        self.select_profile(fname, snap.online || managed);
                    }
                }
            });

            if self.selected_profile_path().is_none() {
                return;
            }
            ui.add_space(8.0);

            if self.show_raw_json {
                if ui
                    .add(
                        egui::TextEdit::multiline(&mut self.profile_raw)
                            .font(FontId::monospace(11.5))
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(26),
                    )
                    .changed()
                {
                    self.profile_dirty = true;
                }
                return;
            }

            // 2. Visual Flag Editor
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
            // Single canonical Engine Binary selector
            let root = self.root_path();
            let expected_local = self.profile_flags.expected_local_exe(&root);
            let local_exists = expected_local.is_file();
            let using_comp = self.profile_flags.uses_component_exe();
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("ENGINE BINARY (PREBUILT VS LOCAL SOURCE BUILD)")
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(pal.ink_muted),
                    );
                    let (mode_txt, mode_col) = if using_comp {
                        ("Prebuilt Component", pal.info)
                    } else if PathBuf::from(&self.profile_flags.exe).is_file() {
                        ("Local Source Build [Built]", pal.accent_text)
                    } else {
                        ("Local Source Build [Compile in Build & Settings]", pal.warn)
                    };
                    ui.label(RichText::new(mode_txt).monospace().size(11.0).color(mode_col));
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if pill_button(ui, "Use Prebuilt Component", pal.info, using_comp, pal).clicked() {
                        self.profile_flags.set_engine_source(&root, false);
                        ch = true;
                    }
                    let local_lbl = if local_exists {
                        "Use Local Source Build (Built)"
                    } else {
                        "Use Local Source Build (Not Built)"
                    };
                    if pill_button(ui, local_lbl, pal.accent, !using_comp, pal).clicked() {
                        self.profile_flags.set_engine_source(&root, true);
                        ch = true;
                    }
                    if !self.profile_flags.lib_dirs.is_empty() {
                        ui.label(
                            RichText::new(format!("+ {} CUDA DLL dir(s)", self.profile_flags.lib_dirs.len()))
                                .monospace()
                                .size(10.5)
                                .color(pal.accent_text),
                        )
                        .on_hover_text(self.profile_flags.lib_dirs.join("\n"));
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Engine exe:        ").monospace().size(11.5).color(pal.ink_soft));
                    ch |= ui.add(egui::TextEdit::singleline(&mut self.profile_flags.exe).desired_width(470.0)).changed();
                    if ui.small_button("Browse").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("Engine Executable", &["exe"]).pick_file() {
                            self.profile_flags.exe = p.display().to_string();
                            if self.profile_flags.lib_dirs.is_empty() {
                                if let Some(cuda) = process::detect_cuda13_root() {
                                    self.profile_flags.lib_dirs = process::cuda_runtime_lib_dirs(&cuda);
                                }
                            }
                            ch = true;
                        }
                    }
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

            ui.add_space(8.0);
            // Collapsible Control Vectors (auto-collapsed on q4_lite where unsupported)
            let q4lite_profile = self.profile_flags.is_q4lite_strata();
            let cvec_hdr = if !self.profile_flags.cvec_path.trim().is_empty() {
                "CONTROL VECTORS (ACTIVE)"
            } else if q4lite_profile {
                "CONTROL VECTORS (strata.exe GGUF only — not supported on strata-q4-lite)"
            } else {
                "CONTROL VECTORS (RESIDUAL STREAM STEERING)"
            };
            ui.group(|ui| {
                egui::CollapsingHeader::new(
                    RichText::new(cvec_hdr)
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(if q4lite_profile { pal.ink_muted } else { pal.accent_text }),
                )
                .id_salt(format!("cvec_hdr_{}", self.prefs.selected_profile))
                .default_open(!q4lite_profile || !self.profile_flags.cvec_path.trim().is_empty())
                .show(ui, |ui| {
                    if q4lite_profile {
                        ui.label(
                            RichText::new("Note: strata-q4-lite (.strata) does not implement --control-vector* yet.")
                                .monospace()
                                .size(10.5)
                                .color(pal.warn),
                        );
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Vector .gguf:      ").monospace().size(11.5).color(pal.ink_soft));
                        ch |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.profile_flags.cvec_path)
                                    .hint_text("path\\to\\control_vector.gguf  (or FILE:SCALE,FILE2:SCALE2)")
                                    .desired_width(430.0),
                            )
                            .changed();
                        if ui.small_button("Browse").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .add_filter("Control Vector GGUF", &["gguf"])
                                .pick_file()
                            {
                                self.profile_flags.cvec_path = p.display().to_string();
                                ch = true;
                            }
                        }
                        if !self.profile_flags.cvec_path.is_empty() && ui.small_button("Clear").clicked() {
                            self.profile_flags.cvec_path.clear();
                            ch = true;
                        }
                    });
                    ui.add_space(4.0);
                    egui::Grid::new("strata_cvec_grid").num_columns(4).spacing([14.0, 6.0]).show(ui, |ui| {
                        ui.label("Scale (--control-vector-scaled):");
                        ch |= ui
                            .add(
                                egui::DragValue::new(&mut self.profile_flags.cvec_scale)
                                    .speed(0.05)
                                    .range(-5.0..=5.0)
                                    .max_decimals(3),
                            )
                            .changed();
                        ui.label("Mode (--cvec-mode):");
                        egui::ComboBox::from_id_salt("st_cvec_mode")
                            .selected_text(&self.profile_flags.cvec_mode)
                            .show_ui(ui, |ui| {
                                for m in ["add", "project"] {
                                    ch |= ui
                                        .selectable_value(&mut self.profile_flags.cvec_mode, m.into(), m)
                                        .changed();
                                }
                            });
                        ui.end_row();

                        ui.label("Direction (--cvec-dir):");
                        ch |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.profile_flags.cvec_dir)
                                    .hint_text("per-layer or single:L")
                                    .desired_width(150.0),
                            )
                            .changed();
                        ui.label("Layer Range:");
                        ui.horizontal(|ui| {
                            ch |= ui.checkbox(&mut self.profile_flags.cvec_use_layer_range, "Custom").changed();
                            ui.add_enabled_ui(self.profile_flags.cvec_use_layer_range, |ui| {
                                ch |= ui
                                    .add(egui::DragValue::new(&mut self.profile_flags.cvec_layer_start).prefix("from:").range(1..=128))
                                    .changed();
                                ch |= ui
                                    .add(egui::DragValue::new(&mut self.profile_flags.cvec_layer_end).prefix("to:").range(1..=128))
                                    .changed();
                            });
                        });
                        ui.end_row();
                    });
                });
            });

            if ch {
                self.profile_dirty = true;
            }
        });
    }

    fn render_editors_page(&mut self, ui: &mut egui::Ui, snap: &TelemetryState, pal: Palette) {
        let all_models = self.models_with_live_overlay(snap);
        let sync_models: Vec<StrataModelInfo> = all_models
            .iter()
            .filter(|m| !self.excluded_sync_models.contains(&m.id))
            .cloned()
            .collect();
        let oai_url = openai_base_url(&self.prefs.server_url);
        let anth_url = normalize_server_root(&self.prefs.server_url);

        egui::ScrollArea::vertical().id_salt("editors_page_scroll").show(ui, |ui| {
            // Compact Endpoints + Model Sync Selection bar
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("LOCAL ENDPOINTS & MODELS TO SYNC")
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(pal.ink_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Refresh").clicked() {
                            self.refresh_profiles_and_backups();
                            self.rescan_editors();
                            self.notify(
                                format!(
                                    "Refreshed {} model(s) & {} detected editor(s).",
                                    self.cached_profile_models.len(),
                                    self.detected_editors.iter().filter(|e| e.installed).count()
                                ),
                                pal.info,
                            );
                        }
                        if ui.small_button("Copy Anthropic URL").clicked() {
                            ui.ctx().copy_text(anth_url.clone());
                            self.notify(format!("Copied {anth_url}"), pal.accent);
                        }
                        if ui.small_button("Copy OpenAI /v1 URL").clicked() {
                            ui.ctx().copy_text(oai_url.clone());
                            self.notify(format!("Copied {oai_url}"), pal.accent);
                        }
                    });
                });
                ui.label(
                    RichText::new(format!("OpenAI: {oai_url}  ·  Anthropic: {anth_url}  ·  API Key: strata-local"))
                        .monospace()
                        .size(11.0)
                        .color(pal.ink_soft),
                );
                ui.add_space(4.0);
                if all_models.is_empty() {
                    ui.label(RichText::new("No Strata models configured yet.").color(pal.warn));
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for m in &all_models {
                            let mut included = !self.excluded_sync_models.contains(&m.id);
                            let lbl = format!("{} ({})", m.id, m.ctx_label());
                            if ui.checkbox(&mut included, RichText::new(lbl).monospace().size(11.5)).changed() {
                                if included {
                                    self.excluded_sync_models.remove(&m.id);
                                } else {
                                    self.excluded_sync_models.insert(m.id.clone());
                                }
                            }
                            ui.add_space(6.0);
                        }
                    });
                }
            });

            ui.add_space(8.0);

            // Detected Editors & Isolated Strata Configurator
            ui.group(|ui| {
                let installed_count = self.detected_editors.iter().filter(|e| e.installed).count();
                let synced_count = self
                    .detected_editors
                    .iter()
                    .filter(|e| e.installed && e.is_in_sync(&sync_models, &self.prefs.server_url))
                    .count();

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "EDITORS & AI TOOLS ({installed_count} detected · {synced_count} synced)"
                        ))
                        .monospace()
                        .size(11.5)
                        .strong()
                        .color(pal.ink_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!sync_models.is_empty() && installed_count > 0, |ui| {
                            if pill_button(ui, "Configure All Detected", pal.accent, true, pal)
                                .on_hover_text("Safely add/sync Strata's isolated provider block in every detected editor")
                                .clicked()
                            {
                                let targets: Vec<EditorId> = self
                                    .detected_editors
                                    .iter()
                                    .filter(|e| e.installed)
                                    .map(|e| e.id)
                                    .collect();
                                let root = self.root_path();
                                let mut ok_n = 0usize;
                                let mut errs = Vec::new();
                                for id in targets {
                                    match configure_editor(id, &sync_models, &self.prefs.server_url, Some(&root)) {
                                        Ok(_) => ok_n += 1,
                                        Err(e) => errs.push(format!("{}: {e}", id.title())),
                                    }
                                }
                                self.rescan_editors();
                                if errs.is_empty() {
                                    self.notify(
                                        format!("Configured Strata in {ok_n} detected editor(s) (other providers untouched)."),
                                        pal.accent,
                                    );
                                } else {
                                    self.notify(format!("Synced {ok_n}; errors: {}", errs.join(" | ")), pal.warn);
                                }
                            }
                        });
                        ui.checkbox(&mut self.show_undetected_editors, "Show undetected");
                    });
                });

                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0_f32, pal.line_soft))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "Strict isolation guarantee: Strata-UI only writes its own `strata` / `strata-local` provider block (and saves a `.strata-bak-*` backup before modifying any file). Basalt, GitHub Copilot, Claude, Gemini, OpenRouter, MCP servers, comments, and default models are never modified.",
                            )
                            .size(11.5)
                            .color(pal.ink_soft),
                        );
                    });

                ui.add_space(8.0);

                let mut rows = self.detected_editors.clone();
                rows.sort_by_key(|e| (!e.installed, !e.configured));

                for ed in rows {
                    if !ed.installed && !self.show_undetected_editors {
                        continue;
                    }
                    let in_sync = ed.is_in_sync(&sync_models, &self.prefs.server_url);
                    let border_col = if in_sync {
                        Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 120)
                    } else if ed.installed && ed.configured {
                        Color32::from_rgba_unmultiplied(pal.warn.r(), pal.warn.g(), pal.warn.b(), 120)
                    } else {
                        pal.line_soft
                    };

                    egui::Frame::new()
                        .fill(pal.surface)
                        .stroke(Stroke::new(1.0_f32, border_col))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(ed.id.title()).size(13.5).strong().color(pal.ink));
                                if ed.installed {
                                    status_pill(ui, "DETECTED", pal.info);
                                } else {
                                    status_pill(ui, "NOT DETECTED", pal.ink_muted);
                                }
                                if in_sync {
                                    status_pill(
                                        ui,
                                        &format!(
                                            "SYNCED ({} models)",
                                            ed.configured_models.len().max(if ed.id == EditorId::Codex { 1 } else { 0 })
                                        ),
                                        pal.accent,
                                    );
                                } else if ed.configured {
                                    status_pill(
                                        ui,
                                        &format!("OUT OF SYNC ({} models)", ed.configured_models.len()),
                                        pal.warn,
                                    );
                                } else {
                                    status_pill(ui, "NOT CONFIGURED", pal.ink_muted);
                                }

                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.add_enabled_ui(!sync_models.is_empty(), |ui| {
                                        let btn_lbl = if in_sync {
                                            "Re-Sync"
                                        } else if ed.configured {
                                            "Update Strata"
                                        } else {
                                            "Configure Strata"
                                        };
                                        if pill_button(ui, btn_lbl, pal.accent, !in_sync && ed.installed, pal).clicked() {
                                            let root = self.root_path();
                                            match configure_editor(ed.id, &sync_models, &self.prefs.server_url, Some(&root)) {
                                                Ok(msg) => {
                                                    self.rescan_editors();
                                                    self.notify(msg, pal.accent);
                                                }
                                                Err(e) => self.notify(e, pal.danger),
                                            }
                                        }
                                    });
                                    if ed.configured
                                        && ui
                                            .small_button(RichText::new("Remove Strata").color(pal.danger))
                                            .on_hover_text("Remove ONLY Strata's own section/extension/row (leaves all other providers intact)")
                                            .clicked()
                                    {
                                        let root = self.root_path();
                                        match remove_editor_strata(ed.id, &self.prefs.server_url, Some(&root)) {
                                            Ok(msg) => {
                                                self.rescan_editors();
                                                self.notify(msg, pal.warn);
                                            }
                                            Err(e) => self.notify(e, pal.danger),
                                        }
                                    }
                                    if let Some(ref web) = ed.web_url {
                                        if ui
                                            .small_button(RichText::new("Open Studio UI ↗").color(pal.info))
                                            .on_hover_text(format!("Open {web} in your browser"))
                                            .clicked()
                                        {
                                            ui.ctx().open_url(egui::OpenUrl::new_tab(web.clone()));
                                        }
                                    }
                                    if ed.id == EditorId::VsCodium {
                                        if let Some(ref cli) = ed.codium_cli {
                                            if !ed.codium_has_continue
                                                && ui
                                                    .small_button("Install Continue")
                                                    .on_hover_text("Install Continue.continue from Open VSX via codium CLI")
                                                    .clicked()
                                            {
                                                match install_codium_extension(cli, "Continue.continue") {
                                                    Ok(msg) => {
                                                        self.rescan_editors();
                                                        self.notify(msg, pal.accent);
                                                    }
                                                    Err(e) => self.notify(e, pal.danger),
                                                }
                                            }
                                            if !ed.codium_has_opencode
                                                && ui
                                                    .small_button("Install OpenCode Chat")
                                                    .on_hover_text("Install OpenCode Chat from Open VSX via codium CLI")
                                                    .clicked()
                                            {
                                                match install_codium_extension(cli, "kwickramasekara.opencode-chat-unofficial") {
                                                    Ok(msg) => {
                                                        self.rescan_editors();
                                                        self.notify(msg, pal.accent);
                                                    }
                                                    Err(e) => self.notify(e, pal.danger),
                                                }
                                            }
                                        }
                                    }
                                    let preview_open = self.preview_editor == Some(ed.id);
                                    if ui.small_button(if preview_open { "Hide Preview" } else { "Preview" }).clicked() {
                                        self.preview_editor = if preview_open { None } else { Some(ed.id) };
                                    }
                                    if let Some(cmd) = &ed.launch_cmd {
                                        if ui.small_button("Copy Cmd").on_hover_text(cmd).clicked() {
                                            ui.ctx().copy_text(cmd.clone());
                                            self.notify("Copied run command to clipboard.", pal.info);
                                        }
                                    }
                                });
                            });

                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(format!("{}  ·  {}", ed.detection_reason, ed.config_path.display()))
                                    .monospace()
                                    .size(10.5)
                                    .color(pal.ink_muted),
                            );
                            ui.label(RichText::new(ed.id.isolation_note()).size(11.0).color(pal.ink_soft));

                            if let Some(ref warn_txt) = ed.warning {
                                ui.label(
                                    RichText::new(format!("Warning: {warn_txt}"))
                                        .monospace()
                                        .size(10.5)
                                        .color(pal.warn),
                                );
                            }

                            if ed.configured {
                                let url_str = ed.configured_url.as_deref().unwrap_or("-");
                                let models_str = if ed.configured_models.is_empty() {
                                    if ed.id == EditorId::Codex {
                                        "(select via -m <model>)".to_string()
                                    } else {
                                        "(none)".to_string()
                                    }
                                } else {
                                    ed.configured_models.join(", ")
                                };
                                let ext_note = if ed.id == EditorId::VsCode {
                                    if ed.vscode_ext_installed {
                                        " · ext: local.strata-copilot-provider [OK]"
                                    } else {
                                        " · ext: local.strata-copilot-provider [MISSING]"
                                    }
                                } else {
                                    ""
                                };
                                ui.label(
                                    RichText::new(format!("URL: {url_str}{ext_note}  ·  Models: {models_str}"))
                                        .monospace()
                                        .size(10.5)
                                        .color(if in_sync { pal.accent_text } else { pal.warn }),
                                );
                                if let Some(cmd) = &ed.launch_cmd {
                                    ui.label(RichText::new(format!("Run: {cmd}")).monospace().size(10.5).color(pal.info));
                                }
                                if let Some(note) = &ed.setup_note {
                                    ui.label(RichText::new(format!("Note: {note}")).size(11.0).color(pal.info));
                                }
                            } else if ed.installed && ed.id == EditorId::VsCodium && !ed.codium_has_opencode && !ed.codium_has_continue {
                                if let Some(note) = &ed.setup_note {
                                    ui.label(RichText::new(format!("Note: {note}")).size(11.0).color(pal.info));
                                }
                            }

                            if self.preview_editor == Some(ed.id) {
                                ui.add_space(4.0);
                                let snippet = preview_editor_snippet(ed.id, &sync_models, &self.prefs.server_url);
                                egui::Frame::new()
                                    .fill(pal.code_bg)
                                    .inner_margin(egui::Margin::same(8))
                                    .corner_radius(CornerRadius::same(6))
                                    .show(ui, |ui| {
                                        egui::ScrollArea::vertical()
                                            .id_salt(format!("ed_prev_{:?}", ed.id))
                                            .max_height(180.0)
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(snippet)
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(Color32::from_rgb(0xD5, 0xDC, 0xE2)),
                                                );
                                            });
                                    });
                            }
                        });
                    ui.add_space(6.0);
                }
            });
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
                        ui.label(
                            RichText::new(format!(
                                "[{}/{}] {}  ·  {}",
                                dl.current_idx, dl.total_files, dl.current_file, dl.phase
                            ))
                            .monospace()
                            .strong()
                            .color(pal.ink),
                        );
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
                                        match create_profile_from_bundle(
                                            &self.root_path(),
                                            &self.bundle_profile_slug,
                                            mp,
                                            ple_p,
                                            mtp_p,
                                            vis_p,
                                            self.server_port(),
                                        ) {
                                            Ok(created) => {
                                                let fname = created.file_name().unwrap_or_default().to_string_lossy().to_string();
                                                self.prefs.selected_profile = fname.clone();
                                                save_prefs(&self.prefs);
                                                self.refresh_profiles_and_backups();
                                                self.load_selected_profile();
                                                self.rescan_editors();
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
                        ui.label(
                            RichText::new(format!(
                                "{done_g:.2} / {tot_g:.2} GiB ({:.1}%) · {:.1} MiB/s",
                                frac * 100.0,
                                dl.speed_mib_s
                            ))
                            .monospace()
                            .size(11.0)
                            .color(pal.ink_soft),
                        );
                        draw_capsule_bar(ui, frac, pal.accent, pal, 5.0);
                    }
                    if let Some(err) = &dl.error {
                        ui.label(RichText::new(err).monospace().size(11.0).color(pal.danger));
                    }
                });
            ui.add_space(6.0);
        }

        // Surface HF API / network errors (previously silent)
        if let Some(err) = self.hf.search_error.lock().unwrap().clone() {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 24))
                .stroke(Stroke::new(1.0_f32, pal.danger))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.label(RichText::new(format!("Hugging Face error: {err}")).monospace().size(11.5).color(pal.danger));
                });
            ui.add_space(6.0);
        }

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Search HF:").strong().color(pal.ink_soft));
            let resp = ui.add(egui::TextEdit::singleline(&mut self.hf_query).desired_width(205.0));
            egui::ComboBox::from_id_salt("st_hf_sort")
                .selected_text(&self.hf_sort)
                .width(105.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.hf_sort, "downloads".into(), "downloads");
                    ui.selectable_value(&mut self.hf_sort, "lastModified".into(), "lastModified");
                    ui.selectable_value(&mut self.hf_sort, "likes".into(), "likes");
                });
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if pill_button(ui, "Search", pal.accent, true, pal).clicked() || enter {
                self.hf.search(self.hf_query.clone(), &self.hf_sort);
            }
            for (lbl, q) in [
                ("strata-engine", "strata-engine"),
                ("Uncensored Strata", "Uncensored-Strata"),
                ("ISTA-DASLab", "ISTA-DASLab"),
            ] {
                if ui.small_button(lbl).clicked() {
                    self.hf_query = q.into();
                    self.hf.search(q.into(), &self.hf_sort);
                }
            }
            if self.hf.searching.load(Ordering::SeqCst) {
                ui.spinner();
            }
        });

        // Hardware Memory Fit Bar + Only-Fits Filter
        let mem_prof = self.sys_mem.lock().unwrap().clone();
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            status_pill(ui, &format!("Machine: {}", mem_prof.summary_label()), pal.info);
            ui.checkbox(
                &mut self.hf_only_fits,
                RichText::new("Only show models that fit").size(11.5).color(pal.ink_soft),
            )
            .on_hover_text("Hide repositories estimated as TOO LARGE for your VRAM + RAM (or shared iGPU RAM)");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("Scan Disk")
                    .on_hover_text("Rescan models folder for incomplete .part or finished downloads")
                    .clicked()
                {
                    self.hf.refresh_tracked(&PathBuf::from(&self.prefs.models_dir));
                }
            });
        });

        // Persistent Incomplete Downloads Tracker Panel (persisted across launches in hf-downloads.json + .part scan)
        let incomplete_items: Vec<hf::TrackedDownload> = self
            .hf
            .tracked
            .lock()
            .unwrap()
            .iter()
            .filter(|t| matches!(t.status, TrackedStatus::Incomplete | TrackedStatus::Failed))
            .cloned()
            .collect();
        if !incomplete_items.is_empty() {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(pal.warn.r(), pal.warn.g(), pal.warn.b(), 20))
                .stroke(Stroke::new(1.0_f32, pal.warn))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "INCOMPLETE DOWNLOADS ({}) — RESUMABLE",
                                incomplete_items.len()
                            ))
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(pal.warn),
                        );
                    });
                    ui.add_space(4.0);
                    let models_dir = PathBuf::from(&self.prefs.models_dir);
                    let tok_opt = if self.prefs.hf_token.trim().is_empty() {
                        None
                    } else {
                        Some(self.prefs.hf_token.clone())
                    };
                    for item in &incomplete_items {
                        let done_g = item.downloaded_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                        let prog_txt = if item.expected_bytes > 0 {
                            let tot_g = item.expected_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                            let pct = item.progress_frac().unwrap_or(0.0) * 100.0;
                            format!("{done_g:.2} / {tot_g:.2} GiB ({pct:.0}%)")
                        } else {
                            format!("{done_g:.2} GiB (.part)")
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!("[{}]", item.role.label()))
                                    .monospace()
                                    .size(10.5)
                                    .strong()
                                    .color(pal.warn),
                            );
                            let display_name = if item.repo_id.is_empty() {
                                item.filename.clone()
                            } else {
                                format!("{} / {}", item.repo_id, item.leaf_name())
                            };
                            ui.label(RichText::new(&display_name).monospace().size(11.0).color(pal.ink));
                            ui.label(RichText::new(&prog_txt).monospace().size(10.5).color(pal.ink_soft));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .small_button(RichText::new("Discard").color(pal.danger))
                                    .on_hover_text("Delete partial .part file and remove from tracker")
                                    .clicked()
                                {
                                    self.hf.discard_tracked_download(item, &models_dir);
                                    self.notify(format!("Discarded incomplete {}", item.leaf_name()), pal.warn);
                                }
                                if !item.repo_id.is_empty() && ui.small_button("Inspect").clicked() {
                                    self.bundle_profile_slug = item
                                        .repo_id
                                        .split('/')
                                        .next_back()
                                        .unwrap_or("custom")
                                        .to_ascii_lowercase();
                                    self.hf.inspect_repo(item.repo_id.clone(), tok_opt.clone());
                                }
                                if item.can_resume() {
                                    ui.add_enabled_ui(!dl.active, |ui| {
                                        if pill_button(ui, "Resume", pal.accent, true, pal).clicked() {
                                            self.hf.resume_tracked_download(
                                                item,
                                                models_dir.clone(),
                                                tok_opt.clone(),
                                            );
                                        }
                                    });
                                }
                            });
                        });
                        if let Some(frac) = item.progress_frac() {
                            draw_capsule_bar(ui, frac, pal.warn, pal, 4.0);
                        }
                        ui.add_space(3.0);
                    }
                });
        }

        ui.add_space(6.0);

        let avail_w = ui.available_width().max(480.0);
        let avail_h = ui.available_height().max(260.0);
        if avail_w < 780.0 {
            let half_h = ((avail_h - 8.0) * 0.5).max(160.0);
            self.render_hf_repos_card(ui, avail_w, half_h, &mem_prof, pal);
            ui.add_space(8.0);
            self.render_hf_right_card(ui, avail_w, half_h, dl.active, &mem_prof, pal);
        } else {
            let gap = 10.0;
            let left_w = ((avail_w - gap) * 0.43).max(240.0);
            let right_w = (avail_w - gap - left_w).max(320.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                self.render_hf_repos_card(ui, left_w, avail_h, &mem_prof, pal);
                self.render_hf_right_card(ui, right_w, avail_h, dl.active, &mem_prof, pal);
            });
        }

        // Optional resizable floating Model Card reader window
        self.render_hf_card_popout_window(ui.ctx(), pal);
    }

    fn render_hf_repos_card(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        mem_prof: &SystemMemoryProfile,
        pal: Palette,
    ) {
        let repos = self.hf.repos.lock().unwrap().clone();
        let selected = self.hf.selected_repo.lock().unwrap().clone();
        let tracked_snapshot = self.hf.tracked.lock().unwrap().clone();
        let cache_snapshot = self.hf.repo_cache.lock().unwrap().clone();

        ui.allocate_ui_with_layout(
            Vec2::new(width, height),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                egui::Frame::group(ui.style())
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0_f32, pal.line_soft))
                    .show(ui, |ui| {
                        let inner_w = (width - 16.0).max(160.0);
                        let inner_h = (height - 16.0).max(100.0);
                        ui.set_min_size(Vec2::new(inner_w, inner_h));
                        ui.set_max_size(Vec2::new(inner_w, inner_h));

                        ui.label(
                            RichText::new(format!("REPOSITORIES ({})", repos.len()))
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(pal.ink_muted),
                        );
                        ui.add_space(4.0);

                        let list_h = (ui.available_height() - 2.0).max(60.0);
                        egui::ScrollArea::vertical()
                            .id_salt("st_hf_repos")
                            .auto_shrink([false, false])
                            .max_height(list_h)
                            .show(ui, |ui| {
                                if repos.is_empty() {
                                    ui.label(
                                        RichText::new("Click 'Search' to browse .strata & .gguf repositories.")
                                            .color(pal.ink_muted),
                                    );
                                }
                                for r in &repos {
                                    // Compute fit: exact cached LFS sizes if inspected, else fast heuristic
                                    let fit = if let Some((cached_files, _)) = cache_snapshot.get(&r.id) {
                                        let gpu_b: u64 = cached_files
                                            .iter()
                                            .filter(|f| f.selected && f.role != BundleRole::Ple)
                                            .map(|f| f.size_bytes)
                                            .sum();
                                        let ple_b: u64 = cached_files
                                            .iter()
                                            .filter(|f| f.selected && f.role == BundleRole::Ple)
                                            .map(|f| f.size_bytes)
                                            .sum();
                                        if gpu_b + ple_b > 0 {
                                            assess_bundle_fit(gpu_b, ple_b, mem_prof)
                                        } else {
                                            let st_params = r.safetensors.as_ref().and_then(|s| s.total);
                                            estimate_repo_fit_heuristic(&r.id, &r.tags, st_params, mem_prof)
                                        }
                                    } else {
                                        let st_params = r.safetensors.as_ref().and_then(|s| s.total);
                                        estimate_repo_fit_heuristic(&r.id, &r.tags, st_params, mem_prof)
                                    };

                                    if self.hf_only_fits && fit.tier == FitTier::TooLarge {
                                        continue;
                                    }

                                    let has_incomplete = tracked_snapshot.iter().any(|t| {
                                        t.repo_id.eq_ignore_ascii_case(&r.id)
                                            && matches!(t.status, TrackedStatus::Incomplete | TrackedStatus::Failed)
                                    });
                                    let has_complete = !has_incomplete
                                        && tracked_snapshot.iter().any(|t| {
                                            t.repo_id.eq_ignore_ascii_case(&r.id)
                                                && t.status == TrackedStatus::Complete
                                        });

                                    let sel = selected.as_deref() == Some(r.id.as_str());
                                    let row_fill = if sel { pal.accent_tint } else { Color32::TRANSPARENT };
                                    let fit_col = fit_tier_color(fit.tier, pal);
                                    let frame_resp = egui::Frame::new()
                                        .fill(row_fill)
                                        .corner_radius(CornerRadius::same(5))
                                        .inner_margin(egui::Margin::symmetric(6, 3))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.set_width(ui.available_width());
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    ui.label(
                                                        RichText::new(format!("↓{} ♥{}", r.downloads, r.likes))
                                                            .monospace()
                                                            .size(10.5)
                                                            .color(pal.ink_muted),
                                                    );
                                                    ui.add_space(4.0);
                                                    if fit.tier != FitTier::Unknown {
                                                        ui.label(
                                                            RichText::new(format!("[{}]", fit.tier.short_label()))
                                                                .monospace()
                                                                .size(10.0)
                                                                .strong()
                                                                .color(fit_col),
                                                        );
                                                        ui.add_space(4.0);
                                                    }
                                                    if has_incomplete {
                                                        ui.label(
                                                            RichText::new("[INCOMPLETE]")
                                                                .monospace()
                                                                .size(10.0)
                                                                .strong()
                                                                .color(pal.warn),
                                                        );
                                                        ui.add_space(4.0);
                                                    } else if has_complete {
                                                        ui.label(
                                                            RichText::new("[LOCAL]")
                                                                .monospace()
                                                                .size(10.0)
                                                                .strong()
                                                                .color(pal.accent_text),
                                                        );
                                                        ui.add_space(4.0);
                                                    }
                                                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&r.id)
                                                                    .monospace()
                                                                    .size(11.5)
                                                                    .color(if sel { pal.accent_text } else { pal.ink }),
                                                            )
                                                            .truncate()
                                                            .selectable(false),
                                                        );
                                                    });
                                                });
                                            });
                                        })
                                        .response
                                        .interact(egui::Sense::click());
                                    if frame_resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    let updated = r.last_modified.split('T').next().unwrap_or("");
                                    let mut hover_tip = format!("{}", r.id);
                                    if !updated.is_empty() {
                                        hover_tip.push_str(&format!("\nUpdated: {updated} · ↓{} · ♥{}", r.downloads, r.likes));
                                    }
                                    hover_tip.push_str(&format!("\nFit ({}): {}", fit.source, fit.reason));
                                    if has_incomplete {
                                        hover_tip.push_str("\nStatus: Incomplete download found on disk — click to inspect or resume.");
                                    }
                                    if frame_resp.on_hover_text(hover_tip).clicked() {
                                        self.bundle_profile_slug = r
                                            .id
                                            .split('/')
                                            .next_back()
                                            .unwrap_or("custom")
                                            .to_ascii_lowercase();
                                        let tok = if self.prefs.hf_token.trim().is_empty() {
                                            None
                                        } else {
                                            Some(self.prefs.hf_token.clone())
                                        };
                                        self.hf.inspect_repo(r.id.clone(), tok);
                                    }
                                }
                            });
                    });
            },
        );
    }

    fn render_hf_right_card(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        dl_busy: bool,
        mem_prof: &SystemMemoryProfile,
        pal: Palette,
    ) {
        let sel_repo = self.hf.selected_repo.lock().unwrap().clone();
        let sel_name = sel_repo.as_deref().unwrap_or("Select a repository");
        let file_count = self.hf.repo_files.lock().unwrap().len();
        let card = self.hf.repo_card.lock().unwrap().clone();

        ui.allocate_ui_with_layout(
            Vec2::new(width, height),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                egui::Frame::group(ui.style())
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0_f32, pal.line_soft))
                    .show(ui, |ui| {
                        let inner_w = (width - 16.0).max(160.0);
                        let inner_h = (height - 16.0).max(140.0);
                        ui.set_min_size(Vec2::new(inner_w, inner_h));
                        ui.set_max_size(Vec2::new(inner_w, inner_h));

                        // Header: Files | Model Card toggle + Expand pop-out + Open on HF link
                        let compact = inner_w < 520.0;
                        let inspecting = self.hf.inspecting.load(Ordering::SeqCst);
                        let readme_loading = card.as_ref().map(|c| c.readme_loading).unwrap_or(false);
                        let row_h = ui.spacing().interact_size.y.max(22.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), row_h),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if let Some(ref repo_id) = sel_repo {
                                    let repo_url = hf_repo_url(repo_id);
                                    let hf_lbl = if compact { "HF ↗" } else { "Open on HF ↗" };
                                    if ui
                                        .link(RichText::new(hf_lbl).monospace().size(11.0).color(pal.info))
                                        .on_hover_text(format!("Open {repo_url} in your browser"))
                                        .clicked()
                                    {
                                        ui.ctx().open_url(egui::OpenUrl::new_tab(repo_url));
                                    }

                                    ui.add_space(6.0);
                                    let expand_lbl = if compact { "Pop" } else { "Expand" };
                                    let expand_col = if self.hf_card_popout_open {
                                        pal.accent_text
                                    } else {
                                        pal.ink_soft
                                    };
                                    if ui
                                        .small_button(RichText::new(expand_lbl).monospace().size(10.5).color(expand_col))
                                        .on_hover_text("Open Model Card in a separate resizable reader window")
                                        .clicked()
                                    {
                                        self.hf_card_popout_open = !self.hf_card_popout_open;
                                    }

                                    ui.add_space(4.0);
                                    let card_active = self.hf_right_view == HfRightView::ModelCard;
                                    let card_lbl = if compact { "Card" } else { "Model Card" };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(card_lbl)
                                                    .monospace()
                                                    .size(10.5)
                                                    .color(if card_active { pal.accent_text } else { pal.ink_soft }),
                                            )
                                            .fill(if card_active { pal.accent_tint } else { Color32::TRANSPARENT })
                                            .stroke(Stroke::new(
                                                1.0_f32,
                                                if card_active { pal.accent } else { pal.line },
                                            )),
                                        )
                                        .on_hover_text("View repository README / Model Card inline")
                                        .clicked()
                                    {
                                        self.hf_right_view = HfRightView::ModelCard;
                                    }

                                    let files_active = self.hf_right_view == HfRightView::Files;
                                    let files_lbl = format!("Files ({file_count})");
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(files_lbl)
                                                    .monospace()
                                                    .size(10.5)
                                                    .color(if files_active { pal.accent_text } else { pal.ink_soft }),
                                            )
                                            .fill(if files_active { pal.accent_tint } else { Color32::TRANSPARENT })
                                            .stroke(Stroke::new(
                                                1.0_f32,
                                                if files_active { pal.accent } else { pal.line },
                                            )),
                                        )
                                        .on_hover_text("View downloadable .strata / .gguf bundle files")
                                        .clicked()
                                    {
                                        self.hf_right_view = HfRightView::Files;
                                    }
                                    ui.add_space(6.0);
                                }

                                let rem_w = ui.available_width().max(0.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(rem_w, row_h),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        let prefix = match self.hf_right_view {
                                            HfRightView::Files => "BUNDLE FILES",
                                            HfRightView::ModelCard => "MODEL CARD",
                                        };
                                        let title = if sel_repo.is_some() {
                                            format!("{prefix} · {sel_name}")
                                        } else {
                                            format!("{prefix} · Select a repository")
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&title)
                                                    .monospace()
                                                    .size(11.0)
                                                    .strong()
                                                    .color(pal.ink_muted),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(sel_name);
                                        if inspecting
                                            || (self.hf_right_view == HfRightView::ModelCard && readme_loading)
                                        {
                                            ui.spinner();
                                        }
                                    },
                                );
                            },
                        );
                        ui.add_space(4.0);

                        if self.hf_right_view == HfRightView::ModelCard {
                            let card_h = (ui.available_height() - 2.0).max(80.0);
                            self.render_hf_model_card_pane(
                                ui,
                                sel_repo.as_deref(),
                                card.as_ref(),
                                card_h,
                                "inline_card",
                                pal,
                            );
                        } else {
                            let footer_h = 78.0;
                            let files_h = (ui.available_height() - footer_h).max(80.0);
                            let dest_dir = PathBuf::from(&self.prefs.models_dir).join(&self.bundle_profile_slug);
                            let mut total_sel_bytes: u64 = 0;
                            let mut sel_gpu_bytes: u64 = 0;
                            let mut sel_ple_bytes: u64 = 0;
                            let mut sel_has_incomplete = false;
                            let mut selected_files = Vec::new();
                            {
                                let mut files = self.hf.repo_files.lock().unwrap();
                                egui::ScrollArea::vertical()
                                    .id_salt("st_hf_files")
                                    .auto_shrink([false, false])
                                    .max_height(files_h)
                                    .show(ui, |ui| {
                                        if files.is_empty() {
                                            let msg = if sel_repo.is_some() {
                                                "No .strata or .gguf files found in this repository."
                                            } else {
                                                "Select a repository on the left to view .strata & .gguf bundle files."
                                            };
                                            ui.label(RichText::new(msg).color(pal.ink_muted));
                                        }
                                        for f in files.iter_mut() {
                                            let gib = f.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                                            let role_col = match f.role {
                                                BundleRole::Main => pal.accent,
                                                BundleRole::Ple => pal.info,
                                                BundleRole::Mtp => pal.warn,
                                                BundleRole::Vision => pal.ink_soft,
                                            };
                                            let disk_st = file_disk_status(&dest_dir, &f.filename, f.size_bytes);
                                            let file_fit = assess_file_fit(f.size_bytes, f.role == BundleRole::Ple, mem_prof);
                                            ui.horizontal(|ui| {
                                                ui.set_width(ui.available_width());
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    ui.label(
                                                        RichText::new(format!("{gib:.2} GiB"))
                                                            .monospace()
                                                            .size(11.0)
                                                            .color(pal.ink_muted),
                                                    );
                                                    ui.add_space(4.0);
                                                    if file_fit.tier != FitTier::Unknown {
                                                        ui.label(
                                                            RichText::new(format!("[{}]", file_fit.tier.short_label()))
                                                                .monospace()
                                                                .size(10.0)
                                                                .strong()
                                                                .color(fit_tier_color(file_fit.tier, pal)),
                                                        )
                                                        .on_hover_text(&file_fit.reason);
                                                        ui.add_space(4.0);
                                                    }
                                                    match disk_st {
                                                        FileDiskStatus::Complete { .. } => {
                                                            ui.label(
                                                                RichText::new("[COMPLETE]")
                                                                    .monospace()
                                                                    .size(10.0)
                                                                    .strong()
                                                                    .color(pal.accent_text),
                                                            );
                                                            ui.add_space(4.0);
                                                        }
                                                        FileDiskStatus::Incomplete { downloaded, expected } => {
                                                            let pct = if expected > 0 {
                                                                ((downloaded as f64 / expected as f64) * 100.0).clamp(0.0, 100.0)
                                                            } else {
                                                                0.0
                                                            };
                                                            ui.label(
                                                                RichText::new(format!("[INCOMPLETE {pct:.0}%]"))
                                                                    .monospace()
                                                                    .size(10.0)
                                                                    .strong()
                                                                    .color(pal.warn),
                                                            )
                                                            .on_hover_text("Partial file detected on disk — click Resume / Download to finish");
                                                            ui.add_space(4.0);
                                                        }
                                                        FileDiskStatus::NotDownloaded => {}
                                                    }
                                                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                                        ui.checkbox(&mut f.selected, "");
                                                        ui.label(
                                                            RichText::new(format!("[{}]", f.role.label()))
                                                                .monospace()
                                                                .size(10.5)
                                                                .strong()
                                                                .color(role_col),
                                                        );
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&f.filename)
                                                                    .monospace()
                                                                    .size(11.0)
                                                                    .color(pal.ink),
                                                            )
                                                            .truncate(),
                                                        )
                                                        .on_hover_text(&f.filename);
                                                    });
                                                });
                                            });
                                            if f.selected {
                                                total_sel_bytes += f.size_bytes;
                                                if f.role == BundleRole::Ple {
                                                    sel_ple_bytes += f.size_bytes;
                                                } else {
                                                    sel_gpu_bytes += f.size_bytes;
                                                }
                                                if matches!(disk_st, FileDiskStatus::Incomplete { .. }) {
                                                    sel_has_incomplete = true;
                                                }
                                                selected_files.push(f.clone());
                                            }
                                        }
                                    });
                            }

                            let bundle_fit = assess_bundle_fit(sel_gpu_bytes, sel_ple_bytes, mem_prof);
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Profile slug:");
                                ui.add(egui::TextEdit::singleline(&mut self.bundle_profile_slug).desired_width(155.0));
                                let sel_g = total_sel_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                                ui.label(
                                    RichText::new(format!("{} file(s) · {sel_g:.2} GiB", selected_files.len()))
                                        .monospace()
                                        .size(11.0)
                                        .color(pal.ink_muted),
                                );
                                if bundle_fit.tier != FitTier::Unknown {
                                    ui.label(
                                        RichText::new(format!("[{}]", bundle_fit.tier.short_label()))
                                            .monospace()
                                            .size(10.5)
                                            .strong()
                                            .color(fit_tier_color(bundle_fit.tier, pal)),
                                    )
                                    .on_hover_text(&bundle_fit.reason);
                                }
                            });
                            ui.add_space(4.0);
                            let dl_btn_lbl = if sel_has_incomplete {
                                "Resume / Download Selected Bundle (SHA-256 Verified)"
                            } else {
                                "Download Selected Bundle (SHA-256 Verified)"
                            };
                            ui.add_enabled_ui(!dl_busy && !selected_files.is_empty(), |ui| {
                                if pill_button(ui, dl_btn_lbl, pal.accent, true, pal).clicked() {
                                    let models_root = PathBuf::from(&self.prefs.models_dir);
                                    let dest = models_root.join(&self.bundle_profile_slug);
                                    let tok = if self.prefs.hf_token.trim().is_empty() {
                                        None
                                    } else {
                                        Some(self.prefs.hf_token.clone())
                                    };
                                    self.hf.start_bundle_download(selected_files, dest, models_root, tok);
                                }
                            });
                        }
                    });
            },
        );
    }

    fn render_hf_model_card_meta_strip(&mut self, ui: &mut egui::Ui, card: &HfModelCard, pal: Palette) {
        let meta = &card.meta;
        let has_any = meta.base_model.is_some()
            || meta.license.is_some()
            || meta.quantized_by.is_some()
            || meta.last_modified.is_some()
            || meta.gated;

        egui::Frame::new()
            .fill(pal.surface_2)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .corner_radius(CornerRadius::same(6))
            .stroke(Stroke::new(1.0_f32, pal.line_soft))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.set_width(ui.available_width());
                    if meta.gated {
                        ui.label(
                            RichText::new("GATED")
                                .monospace()
                                .size(10.0)
                                .strong()
                                .color(pal.warn),
                        )
                        .on_hover_text("Requires accepting terms on Hugging Face and setting an HF Token in Build & Settings -> Preferences");
                    }
                    if let Some(ref base) = meta.base_model {
                        ui.label(RichText::new("Base:").monospace().size(10.5).color(pal.ink_muted));
                        if base.contains('/') {
                            let base_url = hf_repo_url(base);
                            if ui
                                .link(RichText::new(base).monospace().size(10.5).color(pal.info))
                                .on_hover_text(format!("Open base model {base_url}"))
                                .clicked()
                            {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(base_url));
                            }
                        } else {
                            ui.label(RichText::new(base).monospace().size(10.5).color(pal.ink_soft));
                        }
                    }
                    if let Some(ref lic) = meta.license {
                        ui.label(RichText::new(format!("· {lic}")).monospace().size(10.5).color(pal.ink_soft));
                    }
                    if let Some(ref qby) = meta.quantized_by {
                        ui.label(RichText::new(format!("· by {qby}")).monospace().size(10.5).color(pal.ink_muted));
                    }
                    if let Some(ref upd) = meta.last_modified {
                        ui.label(RichText::new(format!("· {upd}")).monospace().size(10.5).color(pal.ink_muted));
                    }
                    if !has_any {
                        ui.label(
                            RichText::new(format!("↓{} · ♥{}", meta.downloads, meta.likes))
                                .monospace()
                                .size(10.5)
                                .color(pal.ink_muted),
                        );
                    }
                    if let Some(hint_txt) = card
                        .readme_markdown
                        .as_deref()
                        .and_then(extract_readme_memory_hints)
                        .and_then(|h| h.summary())
                    {
                        ui.label(RichText::new(format!("· {hint_txt}")).monospace().size(10.5).color(pal.info));
                    }
                    ui.label(RichText::new("|").monospace().size(10.0).color(pal.line));
                    ui.checkbox(
                        &mut self.hf_card_show_raw,
                        RichText::new("Raw").monospace().size(10.0).color(pal.ink_muted),
                    )
                    .on_hover_text("Toggle between formatted Markdown and raw README.md source");
                });
            });
    }

    fn render_hf_model_card_pane(
        &mut self,
        ui: &mut egui::Ui,
        sel_repo: Option<&str>,
        card: Option<&HfModelCard>,
        max_h: f32,
        id_prefix: &str,
        pal: Palette,
    ) {
        let Some(repo_id) = sel_repo else {
            ui.allocate_ui(Vec2::new(ui.available_width(), max_h), |ui| {
                ui.label(
                    RichText::new("Select a repository on the left to read its Hugging Face model card.")
                        .color(pal.ink_muted),
                );
            });
            return;
        };

        let mut scroll_h = max_h;
        if let Some(c) = card {
            let before_y = ui.cursor().top();
            self.render_hf_model_card_meta_strip(ui, c, pal);
            ui.add_space(4.0);
            let used = (ui.cursor().top() - before_y).max(0.0);
            scroll_h = (max_h - used).max(48.0);
        }

        egui::ScrollArea::vertical()
            .id_salt(format!("{id_prefix}_scroll"))
            .auto_shrink([false, false])
            .max_height(scroll_h)
            .show(ui, |ui| {
                self.render_hf_model_card_content(ui, repo_id, card, id_prefix, pal);
            });
    }

    fn render_hf_model_card_content(
        &mut self,
        ui: &mut egui::Ui,
        repo_id: &str,
        card: Option<&HfModelCard>,
        id_prefix: &str,
        pal: Palette,
    ) {
        let Some(c) = card else {
            ui.label(RichText::new("Loading model card...").color(pal.ink_muted));
            return;
        };

        if c.readme_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Fetching README.md from Hugging Face...").color(pal.ink_muted));
            });
            return;
        }

        if let Some(ref err) = c.readme_error {
            ui.label(
                RichText::new(format!("Could not load model card: {err}"))
                    .monospace()
                    .size(11.0)
                    .color(pal.danger),
            );
            let repo_url = hf_repo_url(repo_id);
            if ui
                .link(
                    RichText::new(format!("View directly on Hugging Face: {repo_url} ↗"))
                        .monospace()
                        .size(11.0)
                        .color(pal.info),
                )
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(repo_url));
            }
            return;
        }

        match c.readme_markdown.as_deref() {
            Some(md) if !md.trim().is_empty() => {
                if self.hf_card_show_raw {
                    let mut raw_slice: &str = md;
                    ui.add(
                        egui::TextEdit::multiline(&mut raw_slice)
                            .font(FontId::monospace(11.0))
                            .desired_width(ui.available_width()),
                    );
                } else {
                    render_markdown(ui, md, repo_id, id_prefix, &mut self.hf_card_copied_code, pal);
                }
            }
            _ => {
                ui.label(
                    RichText::new("This repository does not publish a README.md model card.")
                        .color(pal.ink_muted),
                );
                let repo_url = hf_repo_url(repo_id);
                if ui
                    .link(
                        RichText::new("Open repository on Hugging Face ↗")
                            .monospace()
                            .size(11.0)
                            .color(pal.info),
                    )
                    .clicked()
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(repo_url));
                }
            }
        }
    }

    fn render_hf_card_popout_window(&mut self, ctx: &egui::Context, pal: Palette) {
        if !self.hf_card_popout_open {
            return;
        }
        let sel_repo = self.hf.selected_repo.lock().unwrap().clone();
        let Some(repo_id) = sel_repo else {
            self.hf_card_popout_open = false;
            return;
        };
        let card = self.hf.repo_card.lock().unwrap().clone();
        let repo_url = hf_repo_url(&repo_id);

        let mut open = self.hf_card_popout_open;
        egui::Window::new(format!("Model Card · {repo_id}"))
            .id(egui::Id::new("hf_model_card_popout_win"))
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_size([760.0, 560.0])
            .min_size([420.0, 300.0])
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0_f32, pal.line)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&repo_id).monospace().size(12.0).strong().color(pal.ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .link(RichText::new("Open on Hugging Face ↗").monospace().size(11.5).color(pal.accent_text))
                            .on_hover_text(&repo_url)
                            .clicked()
                        {
                            ctx.open_url(egui::OpenUrl::new_tab(repo_url.clone()));
                        }
                        if ui
                            .small_button(RichText::new("Copy URL").monospace().size(10.5).color(pal.ink_soft))
                            .clicked()
                        {
                            ctx.copy_text(repo_url.clone());
                            self.notify("Copied Hugging Face repository URL.", pal.accent);
                        }
                    });
                });
                ui.add_space(4.0);

                if let Some(ref c) = card {
                    self.render_hf_model_card_meta_strip(ui, c, pal);
                    ui.add_space(6.0);
                }

                let avail_h = ui.available_height().max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("hf_popout_card_scroll")
                    .auto_shrink([false, false])
                    .max_height(avail_h)
                    .show(ui, |ui| {
                        self.render_hf_model_card_content(ui, &repo_id, card.as_ref(), "popout_card", pal);
                    });
            });
        self.hf_card_popout_open = open;
    }

    fn render_build_settings_page(&mut self, ui: &mut egui::Ui, pal: Palette) {
        let req_missing = {
            let rep = self.prereqs.report.lock().unwrap();
            if rep.scanned { rep.missing_required().len() } else { 0 }
        };
        let prereq_lbl = if req_missing > 0 {
            format!("Prerequisites ({req_missing} missing)")
        } else {
            "Prerequisites".to_string()
        };

        ui.horizontal(|ui| {
            if subtab_button(ui, "Build & Git", self.system_tab == SystemSubTab::BuildGit, pal).clicked() {
                self.system_tab = SystemSubTab::BuildGit;
            }
            if subtab_button(ui, &prereq_lbl, self.system_tab == SystemSubTab::Prerequisites, pal).clicked() {
                self.system_tab = SystemSubTab::Prerequisites;
            }
            if subtab_button(ui, "Preferences & Backups", self.system_tab == SystemSubTab::PrefsBackups, pal).clicked() {
                self.system_tab = SystemSubTab::PrefsBackups;
                self.refresh_profiles_and_backups();
            }
        });
        ui.add_space(6.0);

        match self.system_tab {
            SystemSubTab::BuildGit => self.render_build_git_section(ui, pal),
            SystemSubTab::Prerequisites => self.render_prerequisites_section(ui, pal),
            SystemSubTab::PrefsBackups => self.render_prefs_backups_section(ui, pal),
        }
    }

    fn render_prerequisites_section(&mut self, ui: &mut egui::Ui, pal: Palette) {
        let rep = self.prereqs.report.lock().unwrap().clone();
        let scanning = self.prereqs.scanning.load(Ordering::SeqCst);
        let installing = self.prereqs.installing.load(Ordering::SeqCst);
        let status_txt = self.prereqs.install_status.lock().unwrap().clone();

        egui::ScrollArea::vertical().id_salt("prereqs_scroll").show(ui, |ui| {
            // Top summary & package manager bar
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("PREREQUISITES FOR SOURCE BUILDING & MODEL CONVERSION")
                            .monospace()
                            .size(11.5)
                            .strong()
                            .color(pal.ink_muted),
                    );
                    let pm_badge = if let Some(v) = &rep.pkg_manager_version {
                        format!("{} · {} ({})", rep.os_label, rep.pkg_manager_label, v)
                    } else if rep.scanned {
                        format!("{} · {}", rep.os_label, rep.pkg_manager_label)
                    } else {
                        "Scanning...".into()
                    };
                    status_pill(
                        ui,
                        &pm_badge,
                        if rep.pkg_manager_available { pal.accent } else { pal.warn },
                    );
                    if rep.scanned {
                        let hw_badge = if rep.detected_gpus.is_empty() {
                            format!("Platform: {}", rep.active_platform.label())
                        } else {
                            format!("Platform: {} · {}", rep.active_platform.label(), rep.detected_gpus[0])
                        };
                        status_pill(ui, &hw_badge, pal.info);
                    }
                    if scanning || installing {
                        ui.spinner();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let missing_req_tasks: Vec<(String, prereqs::InstallPlan)> = rep
                            .items
                            .iter()
                            .filter(|i| i.required && !i.installed)
                            .filter_map(|i| i.install_plan.clone().map(|p| (i.name.clone(), p)))
                            .collect();
                        if !missing_req_tasks.is_empty() {
                            ui.add_enabled_ui(!installing && !scanning, |ui| {
                                if pill_button(
                                    ui,
                                    &format!("Install Missing Required ({})", missing_req_tasks.len()),
                                    pal.accent,
                                    true,
                                    pal,
                                )
                                .clicked()
                                {
                                    self.prereqs.install_plans(
                                        self.root_path(),
                                        missing_req_tasks,
                                        self.prereq_visible_console,
                                        self.prereq_platform_override,
                                    );
                                }
                            });
                        }
                        ui.add_enabled_ui(!scanning && !installing, |ui| {
                            if pill_button(ui, "Rescan", pal.info, false, pal).clicked() {
                                self.prereqs.scan_async(self.root_path(), self.prereq_platform_override);
                            }
                        });
                    });
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Target platform:").size(11.5).color(pal.ink_soft));
                    let mut plat_changed = false;
                    let selected_lbl = if self.prereq_platform_override == PlatformOverride::Auto && rep.scanned {
                        format!("Auto ({})", rep.detected_platform.label())
                    } else {
                        self.prereq_platform_override.label().to_string()
                    };
                    egui::ComboBox::from_id_salt("st_prereq_platform")
                        .selected_text(RichText::new(selected_lbl).monospace().size(11.0))
                        .width(195.0)
                        .show_ui(ui, |ui| {
                            for opt in [
                                PlatformOverride::Auto,
                                PlatformOverride::Nvidia,
                                PlatformOverride::Amd,
                                PlatformOverride::Intel,
                                PlatformOverride::Cpu,
                            ] {
                                plat_changed |= ui
                                    .selectable_value(&mut self.prereq_platform_override, opt, opt.label())
                                    .changed();
                            }
                        });
                    if plat_changed {
                        self.prereqs.scan_async(self.root_path(), self.prereq_platform_override);
                    }
                    ui.add_space(8.0);
                    ui.checkbox(
                        &mut self.prereq_visible_console,
                        RichText::new("Run installers in visible console window (recommended for winget / UAC / brew / sudo)")
                            .size(11.5)
                            .color(pal.ink_soft),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("Status: {status_txt}"))
                                .monospace()
                                .size(11.0)
                                .color(if installing { pal.warn } else { pal.ink_muted }),
                        );
                    });
                });
                ui.label(
                    RichText::new(
                        "Platform-matched on launch: installs only packages relevant to your GPU/CPU (never CUDA on AMD/Intel/CPU; uses lightweight LLVM-MinGW instead of Visual Studio on CPU/AMD/Intel, and minimal headless CLI MSVC components for NVIDIA nvcc).",
                    )
                    .size(11.0)
                    .color(pal.ink_muted),
                );
            });

            if !rep.scanned {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Detecting GPU/CPU platform, compilers, SDKs, Python, and conversion packages...").color(pal.ink_soft));
                });
                return;
            }

            ui.add_space(8.0);
            for cat in [
                PrereqCategory::SourceBuild,
                PrereqCategory::Runtime,
                PrereqCategory::ModelConversion,
            ] {
                ui.group(|ui| {
                    ui.label(RichText::new(cat.title()).monospace().size(11.0).strong().color(pal.ink_muted));
                    ui.add_space(4.0);

                    for item in rep.items.iter().filter(|i| i.category == cat) {
                        let border_col = if item.installed {
                            pal.line_soft
                        } else if item.required {
                            Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 120)
                        } else {
                            Color32::from_rgba_unmultiplied(pal.warn.r(), pal.warn.g(), pal.warn.b(), 90)
                        };
                        egui::Frame::new()
                            .fill(pal.surface)
                            .stroke(Stroke::new(1.0_f32, border_col))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(&item.name).size(13.0).strong().color(pal.ink));
                                    if item.installed {
                                        status_pill(ui, "OK", pal.accent);
                                    } else if item.required {
                                        status_pill(ui, "MISSING (REQUIRED)", pal.danger);
                                    } else {
                                        status_pill(ui, "OPTIONAL", pal.warn);
                                    }
                                    ui.label(RichText::new(&item.purpose).size(11.5).color(pal.ink_soft));

                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if let Some(plan) = &item.install_plan {
                                            if !item.installed {
                                                ui.add_enabled_ui(!installing && !scanning, |ui| {
                                                    if pill_button(ui, "Install", pal.accent, item.required, pal).clicked() {
                                                        self.prereqs.install_item(
                                                            self.root_path(),
                                                            item.clone(),
                                                            self.prereq_visible_console,
                                                            self.prereq_platform_override,
                                                        );
                                                    }
                                                });
                                            }
                                            if ui
                                                .small_button("Copy Cmd")
                                                .on_hover_text(&plan.display_cmd)
                                                .clicked()
                                            {
                                                ui.ctx().copy_text(plan.display_cmd.clone());
                                                self.notify(format!("Copied install command for {}", item.name), pal.info);
                                            }
                                        }
                                    });
                                });
                                ui.label(
                                    RichText::new(&item.detail)
                                        .monospace()
                                        .size(10.5)
                                        .color(if item.installed { pal.accent_text } else { pal.ink_muted }),
                                );
                                if !item.installed {
                                    if let Some(plan) = &item.install_plan {
                                        ui.label(
                                            RichText::new(format!("Cmd: {}", plan.display_cmd))
                                                .monospace()
                                                .size(10.5)
                                                .color(pal.ink_muted),
                                        );
                                    }
                                }
                            });
                        ui.add_space(4.0);
                    }
                });
                ui.add_space(8.0);
            }

            let log_lines: Vec<String> = self.prereqs.install_logs.lock().unwrap().iter().cloned().collect();
            if !log_lines.is_empty() {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("INSTALLER LOG").monospace().size(11.0).strong().color(pal.ink_muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Clear").clicked() {
                                self.prereqs.install_logs.lock().unwrap().clear();
                            }
                        });
                    });
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(pal.code_bg)
                        .inner_margin(egui::Margin::same(8))
                        .corner_radius(CornerRadius::same(6))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("prereq_logs_scroll")
                                .max_height(150.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    for l in &log_lines {
                                        let col = if l.contains("ERROR") {
                                            pal.danger
                                        } else if l.contains("===") {
                                            pal.accent
                                        } else {
                                            Color32::from_rgb(0xC7, 0xCD, 0xD3)
                                        };
                                        ui.label(RichText::new(l).monospace().size(11.0).color(col));
                                    }
                                });
                        });
                });
            }
        });
    }

    fn render_build_git_section(&mut self, ui: &mut egui::Ui, pal: Palette) {
        let gi = self.proc_mgr.git_info.lock().unwrap().clone();
        let busy = self.proc_mgr.build_running.load(Ordering::SeqCst);
        let status_txt = self.proc_mgr.build_status.lock().unwrap().clone();

        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("STRATA REPOSITORY & CUDA ENGINE BUILDER")
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(pal.ink_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("Status: {status_txt}"))
                            .monospace()
                            .size(11.5)
                            .color(if busy { pal.warn } else { pal.ink_soft }),
                    );
                });
            });
            ui.add_space(4.0);

            // Read-only Strata folder with jump link to canonical Preferences editor
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("Folder: {}", self.prefs.strata_root)).monospace().size(11.5).color(pal.ink_soft));
                if ui.small_button("Change in Prefs").clicked() {
                    self.system_tab = SystemSubTab::PrefsBackups;
                }
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("Git Repo URL:").monospace().color(pal.ink_soft));
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.prefs.git_repo_url)
                            .hint_text(OFFICIAL_STRATA_REPO)
                            .desired_width(320.0),
                    )
                    .changed()
                {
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
                let behind = gi
                    .behind
                    .map(|n| if n == 0 { "up to date".into() } else { format!("{n} behind origin") })
                    .unwrap_or_else(|| "fetch to check".into());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("Branch: {} @ {} ({behind}) · {}", gi.branch, gi.commit, gi.remote_url))
                            .monospace()
                            .size(11.5)
                            .color(pal.ink),
                    );
                    ui.add_enabled_ui(!busy, |ui| {
                        if ui.small_button("Check Updates").on_hover_text("git fetch origin").clicked() {
                            self.proc_mgr.refresh_git_and_toolchain(self.root_path(), true);
                        }
                    });
                });
                if !gi.subject.is_empty() {
                    ui.label(RichText::new(format!("HEAD: {}", gi.subject)).monospace().size(11.0).color(pal.ink_muted));
                }
            } else {
                ui.label(
                    RichText::new("Folder is not a git repo — pick an existing Strata folder in Prefs or click Clone Repo.")
                        .color(pal.warn),
                );
            }

            ui.add_space(4.0);
            let arch_lbl = if gi.cuda_archs.is_empty() {
                "GPU sm_auto".to_string()
            } else {
                format!(
                    "GPU {}",
                    gi.cuda_archs.iter().map(|a| format!("sm_{a}")).collect::<Vec<_>>().join(",")
                )
            };
            ui.horizontal_wrapped(|ui| {
                for (name, ok) in [
                    (arch_lbl.as_str(), !gi.cuda_archs.is_empty()),
                    ("CUDA 13.x nvcc", gi.cuda13_path.is_some()),
                    ("VS 2022 Build Tools", gi.vs2022_vcvars.is_some()),
                    ("Ninja", gi.ninja_path.is_some()),
                    ("strata-q4-lite.exe", gi.built_q4lite_exe.is_some()),
                    ("strata.exe", gi.built_strata_exe.is_some()),
                ] {
                    ui.label(
                        RichText::new(format!("[{}] {name}", if ok { "OK" } else { "--" }))
                            .monospace()
                            .size(11.0)
                            .color(if ok { pal.accent_text } else { pal.ink_muted }),
                    );
                    ui.add_space(6.0);
                }
                if gi.cuda13_path.is_none() || gi.vs2022_vcvars.is_none() || gi.ninja_path.is_none() {
                    if ui
                        .small_button(RichText::new("Install Missing Prerequisites ->").color(pal.warn))
                        .clicked()
                    {
                        self.system_tab = SystemSubTab::Prerequisites;
                    }
                }
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Target:").monospace().size(11.5).color(pal.ink_soft));
                let mut tgt_changed = false;
                egui::ComboBox::from_id_salt("st_build_target")
                    .selected_text(self.prefs.build_target.label())
                    .width(225.0)
                    .show_ui(ui, |ui| {
                        for t in [BuildTarget::Q4Lite, BuildTarget::MainStrata, BuildTarget::Both] {
                            tgt_changed |= ui.selectable_value(&mut self.prefs.build_target, t, t.label()).changed();
                        }
                    });
                if tgt_changed {
                    save_prefs(&self.prefs);
                }

                ui.add_enabled_ui(!busy, |ui| {
                    if !gi.is_repo {
                        if pill_button(ui, "Clone Repo", pal.accent, true, pal).clicked() {
                            self.proc_mgr
                                .clone_only(self.root_path(), self.prefs.git_repo_url.clone(), self.prefs.git_branch.clone());
                        }
                    } else {
                        if ui.button("Git Pull").clicked() {
                            self.proc_mgr.git_pull(self.root_path());
                        }
                        let trimmed = self.prefs.git_repo_url.trim();
                        if !trimmed.is_empty() && !gi.remote_url.eq_ignore_ascii_case(trimmed) {
                            if pill_button(ui, "Switch Origin", pal.warn, false, pal).clicked() {
                                self.proc_mgr.set_remote_url(self.root_path(), self.prefs.git_repo_url.clone());
                            }
                        }
                        if pill_button(ui, "Updater (--update)", pal.info, false, pal)
                            .on_hover_text("Run START-HERE.bat --update (updates repo + prebuilt component engine)")
                            .clicked()
                        {
                            self.proc_mgr.run_strata_updater(self.root_path());
                        }
                        ui.checkbox(&mut self.pull_before_build, "Pull first");
                        if pill_button(ui, "Build Engine", pal.accent, true, pal)
                            .on_hover_text("Compile selected CUDA target from source (switches between Local Build / Prebuilt in Models & Profiles)")
                            .clicked()
                        {
                            self.proc_mgr
                                .build_engine_from_source(self.root_path(), self.prefs.build_target, self.pull_before_build);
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
                egui::ScrollArea::vertical()
                    .id_salt("build_logs_scroll")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if lines.is_empty() {
                            ui.label(
                                RichText::new("Git, updater, and CMake/CUDA build output will stream here.")
                                    .monospace()
                                    .size(11.5)
                                    .color(pal.ink_muted),
                            );
                        }
                        for l in &lines {
                            let is_err = l.contains("ERROR")
                                || l.contains("FAILED")
                                || l.contains("error C")
                                || l.contains("fatal error")
                                || l.contains("nvcc fatal")
                                || l.contains("CMake Error")
                                || l.contains("LNK11")
                                || l.contains("LNK20");
                            let col = if is_err {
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

    fn render_prefs_backups_section(&mut self, ui: &mut egui::Ui, pal: Palette) {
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
                    let mut models_ch = ui
                        .add(egui::TextEdit::singleline(&mut self.prefs.models_dir).desired_width(220.0))
                        .changed();
                    if ui.button("Browse").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.prefs.models_dir = d.display().to_string();
                            models_ch = true;
                        }
                    }
                    if models_ch {
                        ch = true;
                        self.hf.refresh_tracked(&PathBuf::from(&self.prefs.models_dir));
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
                    ch |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.prefs.hf_token)
                                .password(true)
                                .hint_text("optional")
                                .desired_width(220.0),
                        )
                        .changed();
                });
                ch |= ui
                    .checkbox(&mut self.prefs.stop_on_exit, "Stop managed Strata when closing this window")
                    .changed();
                if ch {
                    save_prefs(&self.prefs);
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Stored locally at: {}", config_mgr::prefs_path().display()))
                        .monospace()
                        .size(10.5)
                        .color(pal.ink_muted),
                );
            });

            cols[1].group(|ui| {
                ui.label(
                    RichText::new("STRATA PROFILE BACKUP & RESTORE")
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(pal.ink_muted),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Backs up only terminal/strata-*.json profiles (editor configs stay isolated in Editors).")
                        .size(11.0)
                        .color(pal.ink_muted),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Label:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.backup_label)
                            .hint_text("e.g. compact-pdl-tuned")
                            .desired_width(170.0),
                    );
                    if pill_button(ui, "Save Backup", pal.accent, true, pal).clicked() {
                        match create_backup(&self.root_path(), &self.backup_label) {
                            Ok(p) => {
                                self.backup_label.clear();
                                self.refresh_profiles_and_backups();
                                self.notify(
                                    format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()),
                                    pal.accent,
                                );
                            }
                            Err(e) => self.notify(e, pal.danger),
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Export to File...").clicked() {
                        if let Some(dest) = rfd::FileDialog::new()
                            .set_file_name("strata-profiles-backup.json")
                            .add_filter("JSON", &["json"])
                            .save_file()
                        {
                            match export_backup_to(&self.root_path(), &dest, &self.backup_label) {
                                Ok(()) => self.notify(format!("Exported to {}", dest.display()), pal.accent),
                                Err(e) => self.notify(e, pal.danger),
                            }
                        }
                    }
                    if ui.button("Import Profile / Backup...").clicked() {
                        if let Some(src) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() {
                            match restore_backup(&self.root_path(), &src) {
                                Ok(msg) => {
                                    self.refresh_profiles_and_backups();
                                    self.load_selected_profile();
                                    self.rescan_editors();
                                    self.notify(msg, pal.accent);
                                }
                                Err(e) => self.notify(e, pal.danger),
                            }
                        }
                    }
                });
                ui.separator();
                let snaps = self.backups.clone();
                egui::ScrollArea::vertical().id_salt("st_backups_scroll").max_height(240.0).show(ui, |ui| {
                    if snaps.is_empty() {
                        ui.label(RichText::new("No backups saved yet.").color(pal.ink_muted));
                    }
                    for b in snaps {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&b.name).monospace().size(11.0).color(pal.ink_soft));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Restore").clicked() {
                                    match restore_backup(&self.root_path(), &b.path) {
                                        Ok(msg) => {
                                            self.refresh_profiles_and_backups();
                                            self.load_selected_profile();
                                            self.rescan_editors();
                                            self.notify(msg, pal.accent);
                                        }
                                        Err(e) => self.notify(e, pal.danger),
                                    }
                                }
                                ui.label(
                                    RichText::new(format!("{} KB", (b.size_bytes + 1023) / 1024))
                                        .monospace()
                                        .size(10.5)
                                        .color(pal.ink_muted),
                                );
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

        // Clear expired toast so snap.action_message (Unload / VRAM reserve) is never permanently hidden
        if let Some((_, _, at)) = &self.toast {
            if at.elapsed() >= Duration::from_secs(7) {
                self.toast = None;
            }
        }

        egui::SidePanel::left("strata_sidebar")
            .resizable(true)
            .default_width(252.0)
            .width_range(190.0..=420.0)
            .frame(
                egui::Frame::new()
                    .fill(pal.sidebar)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .stroke(Stroke::new(1.0_f32, pal.line_soft)),
            )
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
                                    "Port {} is currently serving '{svc}' (not Strata). Strata-UI will not attach to or stop it. Use port 8081 for Strata in Models & Profiles / Build & Settings.",
                                    self.server_port()
                                ))
                                .monospace()
                                .size(11.5)
                                .color(pal.warn),
                            );
                        });
                    ui.add_space(6.0);
                }

                // Launch-time missing required prerequisites banner (shown only if something required is absent)
                if !self.prereq_banner_dismissed {
                    let missing_names: Vec<String> = {
                        let rep = self.prereqs.report.lock().unwrap();
                        if rep.scanned {
                            rep.missing_required().into_iter().map(|i| i.name.clone()).collect()
                        } else {
                            Vec::new()
                        }
                    };
                    if !missing_names.is_empty() {
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(pal.warn.r(), pal.warn.g(), pal.warn.b(), 24))
                            .stroke(Stroke::new(1.0_f32, pal.warn))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(12, 7))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "Missing {} prerequisite(s) for source builds / runtime: {}",
                                            missing_names.len(),
                                            missing_names.join(", ")
                                        ))
                                        .monospace()
                                        .size(11.5)
                                        .color(pal.warn),
                                    );
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("Dismiss").clicked() {
                                            self.prereq_banner_dismissed = true;
                                        }
                                        if pill_button(ui, "Open Prerequisites", pal.accent, false, pal).clicked() {
                                            self.page = Page::BuildSettings;
                                            self.system_tab = SystemSubTab::Prerequisites;
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }

                // Top toast / async action strip
                if let Some((msg, col, _)) = &self.toast {
                    ui.horizontal(|ui| {
                        status_pill(ui, msg, *col);
                    });
                    ui.add_space(6.0);
                } else if let Some(msg) = &snap.action_message {
                    ui.horizontal(|ui| {
                        status_pill(ui, msg, if snap.action_busy { pal.warn } else { pal.accent });
                    });
                    ui.add_space(6.0);
                }

                match self.page {
                    Page::Monitor => self.render_monitor_page(ui, &snap, pal),
                    Page::Chat => self.render_chat_page(ui, &snap, pal),
                    Page::ModelsProfiles => self.render_models_profiles_page(ui, &snap, pal),
                    Page::Editors => self.render_editors_page(ui, &snap, pal),
                    Page::HfBundles => self.render_hf_bundles_page(ui, pal),
                    Page::BuildSettings => self.render_build_settings_page(ui, pal),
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

fn fit_tier_color(tier: FitTier, pal: Palette) -> Color32 {
    match tier {
        FitTier::FitsVram => pal.accent_text,
        FitTier::HybridRam => pal.info,
        FitTier::Tight => pal.warn,
        FitTier::TooLarge => pal.danger,
        FitTier::Unknown => pal.ink_muted,
    }
}

fn subtab_button(ui: &mut egui::Ui, label: &str, active: bool, pal: Palette) -> egui::Response {
    let bg = if active { pal.accent_tint } else { pal.surface };
    let fg = if active { pal.accent_text } else { pal.ink_soft };
    let stroke = if active {
        Stroke::new(1.0_f32, pal.accent)
    } else {
        Stroke::new(1.0_f32, pal.line_soft)
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).strong().color(fg))
            .fill(bg)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(8)),
    )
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
