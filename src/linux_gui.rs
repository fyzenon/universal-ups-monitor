//! Linux GUI and StatusNotifierItem tray icon.
//!
//! eframe 0.38 calls `logic` on every frame, including while the window is
//! hidden. The tray actions and monitor snapshots are polled there, so the
//! tray icon stays live when only the window is closed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, ToolTip, Tray};

use crate::config::Config;
use crate::model::{format_runtime, Field, Summary};
use crate::ui::{Command, Snapshot, TrayState};
use crate::update::{UpdateEvent, UpdateHandle};

const MUTED: egui::Color32 = egui::Color32::from_rgb(107, 114, 128);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(37, 99, 235);
const GREEN: egui::Color32 = egui::Color32::from_rgb(34, 197, 94);
const RED: egui::Color32 = egui::Color32::from_rgb(220, 38, 38);
const AMBER: egui::Color32 = egui::Color32::from_rgb(217, 119, 6);
const ORANGE: egui::Color32 = egui::Color32::from_rgb(234, 88, 12);
const GRAY: egui::Color32 = egui::Color32::from_rgb(156, 163, 175);
const WHITE: egui::Color32 = egui::Color32::WHITE;

/// Run the Linux GUI. Blocks until the user exits the monitor.
pub fn run(
    config: Config,
    config_path: PathBuf,
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    shutting_down: Arc<AtomicBool>,
) -> Result<(), String> {
    let (tray_tx, tray_rx) = std::sync::mpsc::channel();
    let tray = LinuxTray {
        actions: tray_tx,
        state: TrayState::NotConnected,
    };
    let tray_handle = match tray.spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("ups-monitor: tray icon unavailable: {e}");
            None
        }
    };
    let tray_available = tray_handle.is_some();
    // Do not hide the window when there is no tray icon to reopen it with.
    let initial_hidden = config.start_minimized && tray_available;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("UPS Monitor")
            .with_app_id("ups-monitor")
            .with_inner_size([600.0, 680.0])
            .with_min_inner_size([520.0, 560.0])
            .with_visible(!initial_hidden),
        renderer: eframe::Renderer::Glow,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "ups-monitor",
        options,
        Box::new(move |cc| {
            let app = LinuxApp::new(
                cc,
                config,
                config_path,
                tx,
                rx,
                shutting_down,
                tray_handle,
                tray_rx,
                tray_available,
            );
            Ok(Box::new(app) as Box<dyn eframe::App>)
        }),
    )
    .map_err(|e| format!("cannot open the GUI window: {e}"))
}

struct LinuxApp {
    config: Config,
    config_path: PathBuf,
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    shutting_down: Arc<AtomicBool>,
    snapshot: Option<Snapshot>,
    tray: Option<Handle<LinuxTray>>,
    tray_actions: Receiver<TrayAction>,
    tray_available: bool,
    last_tray: Option<TrayState>,
    dialog: Option<Dialog>,
    form: Form,
    shutdown_requested: bool,
    allow_close: bool,
    updates: UpdateHandle,
    update_busy: bool,
    update_status: String,
    last_update_check: Option<Instant>,
    show_settings: bool,
    menu_open: bool,
}

impl LinuxApp {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cc: &eframe::CreationContext<'_>,
        config: Config,
        config_path: PathBuf,
        tx: Sender<Command>,
        rx: Receiver<Snapshot>,
        shutting_down: Arc<AtomicBool>,
        tray: Option<Handle<LinuxTray>>,
        tray_actions: Receiver<TrayAction>,
        tray_available: bool,
    ) -> Self {
        let mut visuals = egui::Visuals::light();
        visuals.selection.bg_fill = ACCENT;
        visuals.hyperlink_color = ACCENT;
        cc.egui_ctx.set_visuals(visuals);

        let mut style = (*cc.egui_ctx.style_of(egui::Theme::Light)).clone();
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        cc.egui_ctx.set_style_of(egui::Theme::Light, style);
        // A hidden window still needs a first logic pass to start polling.
        cc.egui_ctx.request_repaint();
        let wake_ctx = cc.egui_ctx.clone();
        crate::ui::set_snapshot_wake(Box::new(move || wake_ctx.request_repaint()));

        let form = Form::from_config(&config);
        Self {
            config,
            config_path,
            tx,
            rx,
            shutting_down,
            snapshot: None,
            tray,
            tray_actions,
            tray_available,
            last_tray: None,
            dialog: None,
            form,
            shutdown_requested: false,
            allow_close: false,
            updates: UpdateHandle::spawn(),
            update_busy: false,
            update_status: format!("Current version: {}", crate::update::CURRENT_VERSION),
            last_update_check: None,
            show_settings: false,
            menu_open: false,
        }
    }

    fn check_tray(&mut self, ctx: &egui::Context) {
        if self.allow_close || !self.tray_available {
            return;
        }
        let closed = self
            .tray
            .as_ref()
            .map(|tray| tray.is_closed())
            .unwrap_or(true);
        if closed {
            self.tray = None;
            self.tray_available = false;
            // Never leave the user with a hidden window and no tray icon.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    fn drain_snapshots(&mut self) {
        while let Ok(mut snapshot) = self.rx.try_recv() {
            let notice = snapshot.notice.take();
            self.set_tray_state(snapshot.tray);
            if snapshot.shutdown_pending {
                self.shutdown_requested = false;
            }
            let failed = self.shutdown_requested
                && !snapshot.shutdown_pending
                && !self.shutting_down.load(Ordering::SeqCst);
            self.snapshot = Some(snapshot);

            if let Some(notice) = notice {
                self.shutdown_requested = false;
                self.dialog = Some(if notice.starts_with("Could not") {
                    Dialog::error("Shutdown", notice)
                } else {
                    Dialog::info("UPS Monitor", notice)
                });
            } else if failed {
                self.shutdown_requested = false;
                self.dialog = Some(Dialog::error(
                    "Shutdown failed",
                    "The shutdown request failed.",
                ));
            }
        }
    }

    fn set_tray_state(&mut self, state: TrayState) {
        if self.last_tray == Some(state) {
            return;
        }
        self.last_tray = Some(state);
        if let Some(tray) = self.tray.as_ref() {
            let _ = tray.update(|tray| tray.state = state);
        }
    }

    fn drain_tray_actions(&mut self, ctx: &egui::Context) {
        while let Ok(action) = self.tray_actions.try_recv() {
            match action {
                TrayAction::Open => self.show_window(ctx),
                TrayAction::Exit => self.exit(ctx),
            }
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn exit(&mut self, ctx: &egui::Context) {
        let _ = self.tx.send(Command::Exit);
        if let Some(tray) = self.tray.take() {
            let _ = tray.shutdown();
        }
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }
        if self.allow_close {
            return;
        }
        if self.tray_available {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        } else {
            // No way to reopen the window: close the app instead.
            let _ = self.tx.send(Command::Exit);
            self.allow_close = true;
        }
    }

    fn pending_shutdown(&self) -> bool {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.shutdown_pending)
            .unwrap_or(false)
            || self.shutting_down.load(Ordering::SeqCst)
    }

    fn main_ui(&mut self, ui: &mut egui::Ui) {
        self.header_ui(ui);
        if self.show_settings {
            self.app_settings_ui(ui);
        } else {
            self.readings_ui(ui);
            self.settings_ui(ui);
        }
        self.footer_ui(ui);
    }

    fn header_ui(&mut self, ui: &mut egui::Ui) {
        let product = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.reading.device.product.clone())
            .unwrap_or_else(|| "Waiting for UPS".to_string());

        ui.add_space(2.0);
        let mut toggle_menu = false;
        let mut toggle_view = false;
        ui.horizontal(|ui| {
            if hamburger_button(ui, self.menu_open).clicked() {
                toggle_menu = true;
            }
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.heading(egui::RichText::new("UPS Monitor").size(28.0).strong());
                ui.add(
                    egui::Label::new(egui::RichText::new(product).size(13.0).color(MUTED)).wrap(),
                );
            });
        });
        if toggle_menu {
            self.menu_open = !self.menu_open;
        }
        if self.menu_open {
            let label = if self.show_settings {
                "Back to Monitor"
            } else {
                "App Settings"
            };
            if ui.button(label).clicked() {
                toggle_view = true;
            }
        }
        if toggle_view {
            self.show_settings = !self.show_settings;
            self.menu_open = false;
        }
        ui.add_space(8.0);

        if let Some(snapshot) = &self.snapshot {
            let summary = snapshot.reading.summary();
            let color = status_color(summary, &snapshot.read_state);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("●").size(18.0).color(color));
                ui.label(egui::RichText::new(summary.to_string()).size(20.0).strong());
            });
            if snapshot.read_state != "OK" {
                let text_color = if snapshot.read_state.starts_with("STALE") {
                    AMBER
                } else {
                    RED
                };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(snapshot.read_state.as_str())
                            .size(12.0)
                            .color(text_color),
                    )
                    .wrap(),
                );
            }
        } else {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("●").size(18.0).color(GRAY));
                ui.label(
                    egui::RichText::new("Waiting for the first reading...")
                        .size(14.0)
                        .color(MUTED),
                );
            });
        }

        ui.add_space(8.0);
        ui.separator();
    }

    fn readings_ui(&self, ui: &mut egui::Ui) {
        let Some(snapshot) = self.snapshot.as_ref() else {
            ui.label(egui::RichText::new("No reading yet.").color(MUTED));
            ui.add_space(8.0);
            ui.separator();
            return;
        };
        let reading = &snapshot.reading;

        ui.add_space(4.0);
        egui::Grid::new("readings")
            .num_columns(4)
            .spacing([14.0, 7.0])
            .show(ui, |ui| {
                reading_cell(ui, "AC present", &reading.ac_present, |value| {
                    if value {
                        "Yes".to_string()
                    } else {
                        "No".to_string()
                    }
                });
                reading_cell(ui, "On battery", &reading.on_battery, |value| {
                    if value {
                        "Yes".to_string()
                    } else {
                        "No".to_string()
                    }
                });
                ui.end_row();

                reading_cell(ui, "Charge", &reading.charge_percent, |value| {
                    format!("{value}%")
                });
                reading_cell(ui, "Runtime", &reading.runtime_seconds, format_runtime);
                ui.end_row();

                reading_cell(ui, "Input", &reading.input_voltage, |value| {
                    format!("{value} V")
                });
                reading_cell(ui, "Output", &reading.output_voltage, |value| {
                    format!("{value} V")
                });
                ui.end_row();

                reading_cell(ui, "Load", &reading.load_percent, |value| {
                    format!("{value}%")
                });
                ui.label(egui::RichText::new("Updated").size(13.0).color(MUTED));
                ui.label(
                    egui::RichText::new(crate::logging::now_string(false))
                        .size(14.0)
                        .strong(),
                );
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!("Device: {}", reading.device.label()))
                .size(12.0)
                .color(MUTED),
        );
        ui.add_space(8.0);
        ui.separator();
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.heading(egui::RichText::new("Automatic shutdown").size(17.0));

        let auto = ui.checkbox(&mut self.form.auto, "Enable automatic shutdown");
        if auto.changed()
            && self.form.auto
            && crate::config::parse_battery_threshold(&self.form.threshold).is_err()
        {
            self.form.threshold = "20".to_string();
        }

        ui.add_enabled_ui(self.form.auto, |ui| {
            egui::Grid::new("settings")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Shut down when at or below");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.form.threshold)
                                .desired_width(70.0),
                        );
                        ui.label("%");
                    });
                    ui.end_row();

                    ui.label("Delay after level is reached (seconds)");
                    ui.add(egui::TextEdit::singleline(&mut self.form.delay).desired_width(70.0));
                    ui.end_row();

                    ui.label("Warning (seconds)");
                    ui.add(egui::TextEdit::singleline(&mut self.form.warning).desired_width(70.0));
                    ui.end_row();

                    ui.label("Action at this level");
                    egui::ComboBox::from_id_salt("shutdown_mode")
                        .selected_text(if self.form.real_shutdown {
                            "Real shutdown"
                        } else {
                            "Log only (no shutdown)"
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.form.real_shutdown,
                                false,
                                "Log only (no shutdown)",
                            );
                            ui.selectable_value(
                                &mut self.form.real_shutdown,
                                true,
                                "Real shutdown",
                            );
                        });
                    ui.end_row();
                });
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.form.start_with_os, "Start with Linux");
            ui.checkbox(&mut self.form.start_minimized, "Start minimized to tray");
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(egui::RichText::new("Save settings").color(WHITE))
                        .fill(ACCENT),
                )
                .clicked()
            {
                self.request_save();
            }

            if self.pending_shutdown() {
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("Cancel shutdown").color(WHITE))
                            .fill(egui::Color32::from_rgb(107, 114, 128)),
                    )
                    .clicked()
                {
                    self.shutting_down.store(false, Ordering::SeqCst);
                    self.shutdown_requested = false;
                    let _ = self.tx.send(Command::CancelShutdown);
                }
            } else if ui
                .add(egui::Button::new(egui::RichText::new("Shut down now").color(WHITE)).fill(RED))
                .clicked()
            {
                self.confirm_shutdown();
            }
        });
        ui.add_space(8.0);
    }

    fn app_settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.heading(egui::RichText::new("App Settings").size(22.0));
        self.updates_ui(ui);
        self.debug_ui(ui);
        ui.add_space(4.0);
        if ui.button("Back to Monitor").clicked() {
            self.show_settings = false;
            self.menu_open = false;
        }
        ui.add_space(8.0);
    }

    fn updates_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.separator();
        ui.add_space(2.0);
        ui.heading(egui::RichText::new("Updates").size(17.0));
        let auto_response = ui.checkbox(
            &mut self.form.auto_check_updates,
            "Automatically Check For Updates",
        );
        if auto_response.changed() {
            self.persist_auto_check();
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.update_busy, egui::Button::new("Check For Updates"))
                .clicked()
            {
                self.request_update_check();
            }
        });
        ui.add(
            egui::Label::new(
                egui::RichText::new(self.update_status.as_str())
                    .size(12.0)
                    .color(MUTED),
            )
            .wrap(),
        );
        ui.add_space(8.0);
    }

    fn debug_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.separator();
        ui.add_space(2.0);
        ui.heading(egui::RichText::new("Debug").size(17.0));
        let response = ui.checkbox(&mut self.form.debug_logging, "Debug Logging");
        if response.changed() {
            self.persist_debug_logging();
        }
        ui.add(
            egui::Label::new(
                egui::RichText::new("When off, no log or status files are written while the app runs.")
                    .size(12.0)
                    .color(MUTED),
            )
            .wrap(),
        );
        ui.add_space(8.0);
    }

    fn persist_debug_logging(&mut self) {
        let enabled = self.form.debug_logging;
        if enabled == self.config.debug_logging {
            return;
        }
        let mut updated = self.config.clone();
        updated.debug_logging = enabled;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            self.form.debug_logging = self.config.debug_logging;
            self.dialog = Some(Dialog::error(
                "Debug logging not saved",
                format!("Cannot write {}: {e}", self.config_path.display()),
            ));
            return;
        }
        self.config = updated.clone();
        let _ = self.tx.send(Command::SaveConfig(updated));
    }

    fn persist_auto_check(&mut self) {
        let enabled = self.form.auto_check_updates;
        if enabled == self.config.auto_check_updates {
            return;
        }
        let mut updated = self.config.clone();
        updated.auto_check_updates = enabled;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            self.form.auto_check_updates = self.config.auto_check_updates;
            self.dialog = Some(Dialog::error(
                "Update setting not saved",
                format!("Cannot write {}: {e}", self.config_path.display()),
            ));
            return;
        }
        self.config.auto_check_updates = enabled;
        if enabled {
            self.last_update_check = None;
        }
        let _ = self.tx.send(Command::SaveConfig(updated));
    }

    fn start_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        self.update_status = "Checking for updates...".to_string();
        self.last_update_check = Some(Instant::now());
        self.updates.check();
    }

    fn request_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        if self.pending_shutdown() {
            self.dialog = Some(Dialog::info(
                "Updates",
                "A shutdown is pending. Check for updates after you cancel it.",
            ));
            return;
        }
        self.start_update_check();
    }

    fn maybe_auto_update_check(&mut self) {
        if !self.config.auto_check_updates || self.update_busy || self.pending_shutdown() {
            return;
        }
        if let Some(last) = self.last_update_check {
            if last.elapsed() < crate::update::CHECK_INTERVAL {
                return;
            }
        }
        self.start_update_check();
    }

    fn drain_update_events(&mut self, ctx: &egui::Context) {
        let mut restart = false;
        while let Some(event) = self.updates.try_recv() {
            match event {
                UpdateEvent::UpToDate => {
                    self.update_busy = false;
                    self.update_status = "You are up to date.".to_string();
                }
                UpdateEvent::UpdateAvailable(info) => {
                    self.update_status = format!(
                        "Version {} is available. Downloading update...",
                        info.version
                    );
                }
                UpdateEvent::Restarting(info) => {
                    self.update_status = format!(
                        "Update {} is ready. Restarting...",
                        info.version
                    );
                    restart = true;
                }
                UpdateEvent::Error(message) => {
                    self.update_busy = false;
                    self.update_status = format!("Update failed: {message}");
                }
            }
        }
        if restart {
            self.dialog = None;
            self.exit(ctx);
        }
    }

    fn footer_ui(&self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
        let text = if self.tray_available {
            "Close hides this window. The tray icon stays."
        } else {
            "Tray icon unavailable. Closing the window exits."
        };
        ui.label(egui::RichText::new(text).size(12.0).color(MUTED));
    }

    fn read_form(&self) -> Result<Config, String> {
        let mut config = self.config.clone();
        if self.form.auto {
            config.shutdown_threshold_percent = Some(crate::config::parse_battery_threshold(
                &self.form.threshold,
            )?);
        } else {
            config.shutdown_threshold_percent = None;
        }
        config.shutdown_delay_seconds = parse_seconds(&self.form.delay, "Delay", 86_400)?;
        config.shutdown_warning_seconds =
            parse_seconds(&self.form.warning, "Warning period", 3_600)?;
        config.dry_run = !self.form.real_shutdown;
        config.enable_shutdown = self.form.real_shutdown;
        config.start_with_os = self.form.start_with_os;
        config.start_minimized = self.form.start_minimized;
        config.auto_check_updates = self.form.auto_check_updates;
        config.debug_logging = self.form.debug_logging;
        config.validate()?;
        Ok(config)
    }

    fn request_save(&mut self) {
        let config = match self.read_form() {
            Ok(config) => config,
            Err(e) => {
                self.dialog = Some(Dialog::error("Settings not saved", e));
                return;
            }
        };

        if config == self.config {
            self.form = Form::from_config(&config);
            self.dialog = Some(Dialog::info("Settings saved", "Your settings were saved."));
            return;
        }

        let real = config.shutdown_threshold_percent.is_some()
            && config.enable_shutdown
            && !config.dry_run;
        let startup = config.start_with_os && !self.config.start_with_os;

        if real {
            let level = config.shutdown_threshold_percent.unwrap_or(0);
            self.dialog = Some(Dialog::confirm(
                DialogKind::Danger,
                "Enable real shutdown?",
                format!(
                    "Linux will shut down automatically when the battery charge is at or below {level}%.\n\nContinue?"
                ),
                "Continue",
                DialogAction::Save(config),
            ));
        } else if startup {
            self.dialog = Some(Dialog::confirm(
                DialogKind::Confirm,
                "Start with Linux?",
                "UPS Monitor will start when you sign in.\n\nContinue?",
                "Continue",
                DialogAction::Save(config),
            ));
        } else {
            self.perform_save(config);
        }
    }

    fn perform_save(&mut self, config: Config) {
        if let Err(e) = Config::save(&self.config_path, &config) {
            self.dialog = Some(Dialog::error(
                "Settings not saved",
                format!("Cannot write {}: {e}", self.config_path.display()),
            ));
            return;
        }

        let startup_error = if config.start_with_os != self.config.start_with_os {
            crate::startup::set_enabled(config.start_with_os, &self.config_path).err()
        } else {
            None
        };
        let previous_auto_check = self.config.auto_check_updates;
        self.config = config.clone();
        if config.auto_check_updates && !previous_auto_check {
            self.last_update_check = None;
        }
        self.form = Form::from_config(&config);
        let _ = self.tx.send(Command::SaveConfig(config));

        if let Some(e) = startup_error {
            self.dialog = Some(Dialog::error("Startup setting not changed", e));
        } else {
            self.dialog = Some(Dialog::info("Settings saved", "Your settings were saved."));
        }
    }

    fn confirm_shutdown(&mut self) {
        let warning = self.config.shutdown_warning_seconds;
        let delay = if warning == 0 {
            "Linux will shut down immediately.".to_string()
        } else {
            let minutes = warning.div_ceil(60);
            format!(
                "Linux will schedule shutdown in about {minutes} minute(s).\n\
                 The shutdown command uses whole minutes."
            )
        };
        self.dialog = Some(Dialog::confirm(
            DialogKind::Danger,
            "Shut down now?",
            format!("{delay}\n\nContinue?"),
            "Shut down",
            DialogAction::ShutdownNow,
        ));
    }

    fn run_action(&mut self, action: DialogAction) {
        match action {
            DialogAction::None => {}
            DialogAction::ShutdownNow => {
                self.shutting_down.store(true, Ordering::SeqCst);
                self.shutdown_requested = true;
                let _ = self.tx.send(Command::ShutdownNow);
            }
            DialogAction::Save(config) => self.perform_save(config),
        }
    }

    fn dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let mut close = false;
        let mut action = None;

        egui::Window::new("UPS Monitor")
            .id(egui::Id::unique("ups-monitor-dialog"))
            .collapsible(false)
            .resizable([false, false])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.heading(
                    egui::RichText::new(dialog.title.clone())
                        .size(18.0)
                        .color(dialog.kind.color()),
                );
                ui.add_space(6.0);
                ui.label(egui::RichText::new(dialog.text.as_str()).size(14.0));
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let primary =
                        egui::Button::new(egui::RichText::new(dialog.primary.clone()).color(WHITE))
                            .fill(dialog.kind.color());
                    if ui.add(primary).clicked() {
                        action = Some(dialog.action.clone());
                        close = true;
                    }
                    if dialog.kind.is_confirm() && ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });

        if !close {
            self.dialog = Some(dialog);
        }
        if let Some(action) = action {
            self.run_action(action);
        }
    }
}

impl eframe::App for LinuxApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.check_tray(ctx);
        self.drain_snapshots();
        self.drain_tray_actions(ctx);
        self.drain_update_events(ctx);
        self.maybe_auto_update_check();
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // A close request only exists while the window is visible. Handling it
        // here, not in logic(), avoids hiding a window that a tray click just
        // opened: hidden frames repeat the last visible input state.
        self.handle_close(&ctx);
        let dialog_open = self.dialog.is_some();

        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_enabled_ui(!dialog_open, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.main_ui(ui);
                });
            });
        });

        self.dialog_ui(&ctx);
    }
}

#[derive(Clone)]
struct Form {
    auto: bool,
    threshold: String,
    delay: String,
    warning: String,
    real_shutdown: bool,
    start_with_os: bool,
    start_minimized: bool,
    auto_check_updates: bool,
    debug_logging: bool,
}

impl Form {
    fn from_config(config: &Config) -> Self {
        Self {
            auto: config.shutdown_threshold_percent.is_some(),
            threshold: config
                .shutdown_threshold_percent
                .map(|value| value.to_string())
                .unwrap_or_else(|| "off".to_string()),
            delay: config.shutdown_delay_seconds.to_string(),
            warning: config.shutdown_warning_seconds.to_string(),
            real_shutdown: config.enable_shutdown && !config.dry_run,
            start_with_os: config.start_with_os,
            start_minimized: config.start_minimized,
            auto_check_updates: config.auto_check_updates,
            debug_logging: config.debug_logging,
        }
    }
}

#[derive(Clone)]
struct Dialog {
    kind: DialogKind,
    title: String,
    text: String,
    primary: String,
    action: DialogAction,
}

impl Dialog {
    fn info(title: &str, text: impl Into<String>) -> Self {
        Self {
            kind: DialogKind::Info,
            title: title.to_string(),
            text: text.into(),
            primary: "OK".to_string(),
            action: DialogAction::None,
        }
    }

    fn error(title: &str, text: impl Into<String>) -> Self {
        Self {
            kind: DialogKind::Error,
            title: title.to_string(),
            text: text.into(),
            primary: "OK".to_string(),
            action: DialogAction::None,
        }
    }

    fn confirm(
        kind: DialogKind,
        title: &str,
        text: impl Into<String>,
        primary: &str,
        action: DialogAction,
    ) -> Self {
        Self {
            kind,
            title: title.to_string(),
            text: text.into(),
            primary: primary.to_string(),
            action,
        }
    }
}

#[derive(Clone)]
enum DialogAction {
    None,
    ShutdownNow,
    Save(Config),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Info,
    Error,
    Confirm,
    Danger,
}

impl DialogKind {
    fn is_confirm(self) -> bool {
        matches!(self, Self::Confirm | Self::Danger)
    }

    fn color(self) -> egui::Color32 {
        match self {
            Self::Info | Self::Confirm => ACCENT,
            Self::Error | Self::Danger => RED,
        }
    }
}

#[derive(Clone, Copy)]
enum TrayAction {
    Open,
    Exit,
}

struct LinuxTray {
    actions: Sender<TrayAction>,
    state: TrayState,
}

impl Tray for LinuxTray {
    fn id(&self) -> String {
        "ups-monitor".to_string()
    }

    fn title(&self) -> String {
        format!("UPS Monitor - {}", self.state.label())
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![tray_icon(self.state)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "UPS Monitor".to_string(),
            description: self.state.label().to_string(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem::<LinuxTray> {
                label: "Open GUI".to_string(),
                activate: Box::new(|tray| {
                    let _ = tray.actions.send(TrayAction::Open);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem::<LinuxTray> {
                label: "Exit Monitor".to_string(),
                activate: Box::new(|tray| {
                    let _ = tray.actions.send(TrayAction::Exit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.actions.send(TrayAction::Open);
    }
}

fn hamburger_button(ui: &mut egui::Ui, open: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(34.0, 30.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if response.is_pointer_button_down_on() || open {
            egui::Color32::from_rgb(219, 213, 209)
        } else if response.hovered() {
            egui::Color32::from_rgb(235, 231, 229)
        } else {
            egui::Color32::from_rgb(245, 242, 240)
        };
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(8), bg);
        let center = rect.center();
        let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(39, 24, 17));
        for offset in [-5.0_f32, 0.0, 5.0] {
            ui.painter().line_segment(
                [
                    egui::pos2(rect.left() + 9.0, center.y + offset),
                    egui::pos2(rect.right() - 9.0, center.y + offset),
                ],
                stroke,
            );
        }
    }
    response.on_hover_text("Menu")
}

fn tray_icon(state: TrayState) -> Icon {
    let size = 22i32;
    let color: [u8; 3] = match state {
        TrayState::NotConnected => [224, 40, 40],
        TrayState::AutoOff => [232, 216, 0],
        TrayState::Good => [32, 176, 32],
    };
    let mut data = vec![0u8; (size * size * 4) as usize];
    let center = (size as f32 - 1.0) / 2.0;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = (dx * dx + dy * dy).sqrt();
            let index = ((y * size + x) * 4) as usize;
            if distance <= 8.0 {
                data[index] = 255;
                data[index + 1] = color[0];
                data[index + 2] = color[1];
                data[index + 3] = color[2];
            } else if distance <= 9.5 {
                data[index] = 230;
                data[index + 1] = 255;
                data[index + 2] = 255;
                data[index + 3] = 255;
            }
        }
    }
    Icon {
        width: size,
        height: size,
        data,
    }
}

fn status_color(summary: Summary, read_state: &str) -> egui::Color32 {
    if read_state != "OK" {
        return if read_state.starts_with("STALE") {
            AMBER
        } else {
            RED
        };
    }
    match summary {
        Summary::Online => GREEN,
        Summary::OnBattery => ORANGE,
        Summary::Unknown => GRAY,
        Summary::Inconsistent => RED,
    }
}

fn reading_cell<T: Copy>(
    ui: &mut egui::Ui,
    label: &str,
    field: &Field<T>,
    format: impl Fn(T) -> String,
) {
    ui.label(egui::RichText::new(label).size(13.0).color(MUTED));
    match field {
        Field::Available { value, source } => {
            ui.label(egui::RichText::new(format(*value)).size(14.0).strong())
                .on_hover_text(source.as_str());
        }
        Field::Unavailable { reason } => {
            ui.add(egui::Label::new(
                egui::RichText::new("unavailable").size(14.0).color(MUTED),
            ))
            .on_hover_text(reason);
        }
    }
}

fn parse_seconds(text: &str, label: &str, max: u64) -> Result<u64, String> {
    let value: u64 = text
        .trim()
        .parse()
        .map_err(|_| format!("{label} must be a whole number of seconds."))?;
    if value > max {
        return Err(format!("{label} must be 0..{max} seconds."));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_parse() {
        assert_eq!(parse_seconds("30", "Warning", 3600), Ok(30));
        assert!(parse_seconds("3601", "Warning", 3600).is_err());
        assert!(parse_seconds("abc", "Warning", 3600).is_err());
    }

    #[test]
    fn tray_icon_has_argb_pixels() {
        let icon = tray_icon(TrayState::Good);
        assert_eq!(icon.width, 22);
        assert_eq!(icon.height, 22);
        assert_eq!(icon.data.len(), 22 * 22 * 4);
    }
}
