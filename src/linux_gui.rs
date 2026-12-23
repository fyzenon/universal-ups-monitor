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

use crate::config::{AppTheme, Config};
use crate::model::{Field, Summary};
use crate::theme::{Rgb, ThemeColors};
use crate::ui::{Command, Snapshot, TrayState};
use crate::update::{UpdateEvent, UpdateHandle};

#[derive(Clone, Copy)]
enum StatusIcon {
    Green,
    Yellow,
    Red,
}

impl StatusIcon {
    fn rgba(self) -> &'static [u8] {
        match self {
            Self::Green => crate::icons::GREEN,
            Self::Yellow => crate::icons::YELLOW,
            Self::Red => crate::icons::RED,
        }
    }

    fn from_tray_state(state: TrayState) -> Self {
        match state {
            TrayState::NotConnected => Self::Red,
            TrayState::AutoOff => Self::Yellow,
            TrayState::Good => Self::Green,
        }
    }

    fn from_summary(summary: Summary, read_state: &str) -> Self {
        if read_state != "OK" {
            return if read_state.starts_with("STALE") {
                Self::Yellow
            } else {
                Self::Red
            };
        }
        match summary {
            Summary::Online => Self::Green,
            Summary::OnBattery => Self::Yellow,
            Summary::Unknown | Summary::Inconsistent => Self::Red,
        }
    }

    fn icon_data(self) -> egui::IconData {
        egui::IconData {
            rgba: self.rgba().to_vec(),
            width: crate::icons::SIZE as u32,
            height: crate::icons::SIZE as u32,
        }
    }
}

struct StatusTextures {
    green: egui::TextureHandle,
    yellow: egui::TextureHandle,
    red: egui::TextureHandle,
}

impl StatusTextures {
    fn new(ctx: &egui::Context) -> Self {
        let load = |name: &str, rgba: &[u8]| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [crate::icons::SIZE, crate::icons::SIZE],
                rgba,
            );
            ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
        };
        Self {
            green: load("status-green", crate::icons::GREEN),
            yellow: load("status-yellow", crate::icons::YELLOW),
            red: load("status-red", crate::icons::RED),
        }
    }

    fn get(&self, icon: StatusIcon) -> &egui::TextureHandle {
        match icon {
            StatusIcon::Green => &self.green,
            StatusIcon::Yellow => &self.yellow,
            StatusIcon::Red => &self.red,
        }
    }
}

/// Run the Linux GUI. Blocks until the user exits the monitor.
pub fn run(
    config: Config,
    config_path: PathBuf,
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    shutting_down: Arc<AtomicBool>,
    launched_by_startup: bool,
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
    // Hide only from the autostart entry, and never without a tray icon to
    // reopen the window with.
    let initial_hidden = crate::startup::should_start_hidden(
        launched_by_startup,
        config.start_with_os,
        config.start_minimized,
    ) && tray_available;
    crate::startup::set_started_hidden(initial_hidden);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Universal UPS Monitor")
            .with_app_id("ups-monitor")
            .with_icon(StatusIcon::Red.icon_data())
            .with_inner_size([640.0, 720.0])
            .with_min_inner_size([540.0, 560.0])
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
    status_icons: StatusTextures,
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
        configure_styles(&cc.egui_ctx, config.theme);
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
            status_icons: StatusTextures::new(&cc.egui_ctx),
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

    fn drain_snapshots(&mut self, ctx: &egui::Context) {
        while let Ok(mut snapshot) = self.rx.try_recv() {
            let notice = snapshot.notice.take();
            self.set_tray_state(ctx, snapshot.tray);
            if snapshot.shutdown_pending {
                self.shutdown_requested = false;
            }
            let failed = self.shutdown_requested
                && !snapshot.shutdown_pending
                && !self.shutting_down.load(Ordering::SeqCst);
            self.snapshot = Some(snapshot);

            if let Some(notice) = notice {
                self.shutdown_requested = false;
                let is_error = notice.starts_with("Could not");
                let title = if notice.starts_with("Could not shut down")
                    || notice.starts_with("Could not cancel shutdown")
                {
                    "Shutdown error"
                } else if is_error {
                    "Monitor error"
                } else {
                    "Universal UPS Monitor"
                };
                self.dialog = Some(if is_error {
                    Dialog::error(title, notice)
                } else {
                    Dialog::info(title, notice)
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

    fn set_tray_state(&mut self, ctx: &egui::Context, state: TrayState) {
        if self.last_tray == Some(state) {
            return;
        }
        self.last_tray = Some(state);
        if let Some(tray) = self.tray.as_ref() {
            let _ = tray.update(|tray| tray.state = state);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(Arc::new(
            StatusIcon::from_tray_state(state).icon_data(),
        ))));
    }

    fn drain_tray_actions(&mut self, ctx: &egui::Context) {
        while let Ok(action) = self.tray_actions.try_recv() {
            match action {
                TrayAction::Open => self.show_window(ctx),
                TrayAction::CheckUpdates => {
                    self.show_window(ctx);
                    self.show_settings = true;
                    self.menu_open = false;
                    self.request_update_check();
                }
                TrayAction::Exit => self.exit(ctx),
            }
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        crate::startup::mark_window_shown();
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
        let p = palette_for(ui);
        self.header_ui(ui, &p);
        if self.show_settings {
            self.app_settings_ui(ui, &p);
        } else {
            self.monitor_ui(ui, &p);
            self.shutdown_ui(ui, &p);
        }
        self.footer_ui(ui, &p);
    }

    fn header_ui(&mut self, ui: &mut egui::Ui, p: &ThemeColors) {
        let version = format!("Version {}", crate::update::CURRENT_VERSION);

        let mut toggle_menu = false;
        let mut toggle_view = false;
        let mut menu_anchor = None;
        let mut menu_button_rect = None;
        ui.horizontal(|ui| {
            let response = hamburger_button(ui, p, self.menu_open);
            menu_anchor = Some(response.rect.left_bottom() + egui::vec2(0.0, 6.0));
            menu_button_rect = Some(response.rect);
            if response.clicked() {
                toggle_menu = true;
            }
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.add(egui::Label::new(
                    egui::RichText::new("Universal UPS Monitor")
                        .size(28.0)
                        .strong()
                        .color(rgb(p.text)),
                ));
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(version)
                            .size(13.0)
                            .color(rgb(p.muted)),
                    )
                    .wrap(),
                );
            });
        });
        if toggle_menu {
            self.menu_open = !self.menu_open;
        }
        if self.menu_open {
            if let Some(pos) = menu_anchor {
                let ctx = ui.ctx().clone();
                let label = if self.show_settings {
                    "Back to Monitor"
                } else {
                    "App Settings"
                };
                let mut menu_rect = None;
                egui::Area::new(egui::Id::unique("ups-monitor-menu"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos)
                    .show(&ctx, |ui| {
                        let frame = egui::Frame::new()
                            .fill(rgb(p.surface))
                            .stroke(egui::Stroke::new(1.0, rgb(p.border)))
                            .corner_radius(8)
                            .inner_margin(egui::Margin::same(6))
                            .show(ui, |ui| {
                                let button = egui::Button::new(
                                    egui::RichText::new(label)
                                        .size(14.0)
                                        .color(rgb(p.text)),
                                )
                                .fill(rgb(p.surface))
                                .stroke(egui::Stroke::NONE)
                                .min_size(egui::vec2(176.0, 30.0));
                                if ui.add(button).clicked() {
                                    toggle_view = true;
                                }
                            });
                        menu_rect = Some(frame.response.rect);
                    });
                let escape = ctx.input(|input| input.key_pressed(egui::Key::Escape));
                let clicked_outside = ctx.input(|input| {
                    input.pointer.any_click()
                        && input.pointer.interact_pos().is_some_and(|pos| {
                            !menu_button_rect.is_some_and(|button| button.contains(pos))
                                && !menu_rect.is_some_and(|menu| menu.contains(pos))
                        })
                });
                if escape || clicked_outside {
                    self.menu_open = false;
                }
            }
        }
        if toggle_view {
            self.show_settings = !self.show_settings;
            self.menu_open = false;
        }
        ui.add_space(10.0);
    }

    fn monitor_ui(&mut self, ui: &mut egui::Ui, p: &ThemeColors) {
        self.status_card(ui, p);
        ui.add_space(10.0);
        self.metrics_ui(ui, p);
        ui.add_space(10.0);
        self.details_ui(ui, p);
        ui.add_space(10.0);
    }

    fn status_card(&self, ui: &mut egui::Ui, p: &ThemeColors) {
        let (icon, headline, subline, accent, warning_state) = match self.snapshot.as_ref() {
            None => (
                StatusIcon::Red,
                "Waiting for UPS".to_string(),
                "Waiting for the first reading...".to_string(),
                rgb(p.text),
                false,
            ),
            Some(snapshot) => {
                let summary = snapshot.reading.summary();
                let icon = StatusIcon::from_summary(summary, &snapshot.read_state);
                let (color, warning_state) = if snapshot.read_state != "OK" {
                    if snapshot.read_state.starts_with("STALE") {
                        (rgb(p.warning), true)
                    } else {
                        (rgb(p.danger), true)
                    }
                } else {
                    match summary {
                        Summary::Online => (rgb(p.success), false),
                        Summary::OnBattery => (rgb(p.warning), false),
                        Summary::Unknown | Summary::Inconsistent => (rgb(p.danger), false),
                    }
                };
                let subline = if snapshot.read_state != "OK" {
                    snapshot.read_state.clone()
                } else {
                    match summary {
                        Summary::Online => "AC power connected".to_string(),
                        Summary::OnBattery => "Running on battery power".to_string(),
                        Summary::Unknown => "UPS status unavailable".to_string(),
                        Summary::Inconsistent => "AC and battery status disagree".to_string(),
                    }
                };
                (icon, summary.to_string(), subline, color, warning_state)
            }
        };
        let texture = self.status_icons.get(icon);
        card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Image::new((texture.id(), egui::vec2(48.0, 48.0))));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(
                        egui::RichText::new(headline)
                            .size(24.0)
                            .strong()
                            .color(accent),
                    ));
                    let subline_color = if warning_state {
                        accent
                    } else {
                        rgb(p.muted)
                    };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(subline)
                                .size(13.0)
                                .color(subline_color),
                        )
                        .wrap(),
                    );
                });
            });
        });
    }

    fn metrics_ui(&self, ui: &mut egui::Ui, p: &ThemeColors) {
        let snapshot = self.snapshot.as_ref();
        let gap = 10.0;
        let width = ((ui.available_width() - 2.0 * gap) / 3.0).max(120.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            metric_card(
                ui,
                p,
                width,
                "Battery charge",
                snapshot.map(|s| &s.reading.charge_percent),
                |value| format!("{value}%"),
            );
            metric_card(
                ui,
                p,
                width,
                "Runtime remaining",
                snapshot.map(|s| &s.reading.runtime_seconds),
                |value| format!("{:.1} min", value as f64 / 60.0),
            );
            metric_card(
                ui,
                p,
                width,
                "Load",
                snapshot.map(|s| &s.reading.load_percent),
                |value| format!("{value}%"),
            );
        });
    }

    fn details_ui(&self, ui: &mut egui::Ui, p: &ThemeColors) {
        card(ui, p, |ui| {
            section_title(ui, p, "Power details");
            match self.snapshot.as_ref() {
                None => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new("No reading yet. Waiting for the first UPS reading.")
                                .size(13.0)
                                .color(rgb(p.muted)),
                        )
                        .wrap(),
                    );
                }
                Some(snapshot) => {
                    let reading = &snapshot.reading;
                    egui::Grid::new("power_details")
                        .num_columns(4)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            reading_cell(ui, p, "AC present", &reading.ac_present, |value| {
                                if value { "Yes".to_string() } else { "No".to_string() }
                            });
                            reading_cell(ui, p, "On battery", &reading.on_battery, |value| {
                                if value { "Yes".to_string() } else { "No".to_string() }
                            });
                            ui.end_row();

                            reading_cell(ui, p, "Input voltage", &reading.input_voltage, |value| {
                                format!("{value} V")
                            });
                            reading_cell(ui, p, "Output voltage", &reading.output_voltage, |value| {
                                format!("{value} V")
                            });
                            ui.end_row();

                            detail_label(ui, p, "Last updated");
                            ui.add(egui::Label::new(
                                egui::RichText::new(crate::logging::system_time_string(
                                    reading.read_at,
                                    false,
                                ))
                                    .size(14.0)
                                    .strong()
                                    .color(rgb(p.text)),
                            ));
                            detail_label(ui, p, "Auto-shutdown");
                            let (auto_text, auto_color) = if snapshot.auto_shutdown {
                                ("Armed", rgb(p.text))
                            } else {
                                ("Off", rgb(p.muted))
                            };
                            ui.add(egui::Label::new(
                                egui::RichText::new(auto_text)
                                    .size(14.0)
                                    .strong()
                                    .color(auto_color),
                            ));
                            ui.end_row();
                        });
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!(
                                "Connected UPS: {}",
                                reading.device.label()
                            ))
                            .size(12.0)
                            .color(rgb(p.muted)),
                        )
                        .wrap(),
                    );
                }
            }
        });
    }

    fn shutdown_ui(&mut self, ui: &mut egui::Ui, p: &ThemeColors) {
        card(ui, p, |ui| {
            section_title(ui, p, "Automatic shutdown");
            let auto = toggle_row(
                ui,
                p,
                &mut self.form.auto,
                "Enable automatic shutdown",
            );
            if auto.changed()
                && self.form.auto
                && crate::config::parse_battery_threshold(&self.form.threshold).is_err()
            {
                self.form.threshold = "20".to_string();
            }

            ui.add_space(2.0);
            let auto_enabled = self.form.auto;
            ui.add_enabled_ui(auto_enabled, |ui| {
                let field_bg = rgb(p.field_bg);
                let text = text_color(ui, p);
                egui::Grid::new("shutdown_settings")
                    .num_columns(2)
                    .spacing([14.0, 8.0])
                    .show(ui, |ui| {
                        detail_label(ui, p, "Shut down when charge is at or below");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.form.threshold)
                                    .desired_width(64.0)
                                    .background_color(field_bg),
                            );
                            ui.label(egui::RichText::new("%").size(13.0).color(text));
                        });
                        ui.end_row();

                        detail_label(ui, p, "Delay after threshold (seconds)");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.form.delay)
                                .desired_width(64.0)
                                .background_color(field_bg),
                        );
                        ui.end_row();

                        detail_label(ui, p, "Warning before shutdown (seconds)");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.form.warning)
                                .desired_width(64.0)
                                .background_color(field_bg),
                        );
                        ui.end_row();

                        detail_label(ui, p, "Action at this level");
                        ui.vertical(|ui| {
                            let mode_width = ((ui.available_width() - 8.0) / 2.0).max(120.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let log_only = segmented_option(
                                    ui,
                                    p,
                                    !self.form.real_shutdown,
                                    "Log only (no shutdown)",
                                    mode_width,
                                );
                                if ui.is_enabled() && log_only.clicked() {
                                    self.form.real_shutdown = false;
                                }
                                let real = segmented_option(
                                    ui,
                                    p,
                                    self.form.real_shutdown,
                                    "Real shutdown",
                                    mode_width,
                                );
                                if ui.is_enabled() && real.clicked() {
                                    self.form.real_shutdown = true;
                                }
                            });
                            if self.form.real_shutdown {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(
                                            "This will shut down Linux at the threshold.",
                                        )
                                        .size(12.0)
                                        .color(if ui.is_enabled() {
                                            rgb(p.warning)
                                        } else {
                                            rgb(p.disabled_text)
                                        }),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                        ui.end_row();
                    });
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);
            let startup_toggle =
                toggle_row(ui, p, &mut self.form.start_with_os, "Start with Linux");
            if startup_toggle.changed() && !self.form.start_with_os {
                self.form.start_minimized = false;
            }
            let start_with_os = self.form.start_with_os;
            ui.add_enabled_ui(start_with_os, |ui| {
                toggle_row(
                    ui,
                    p,
                    &mut self.form.start_minimized,
                    "Start minimized to tray",
                );
            });
            if self.pending_shutdown() {
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "A shutdown is pending. Cancel it to keep the system running.",
                        )
                        .size(12.0)
                        .color(rgb(p.danger)),
                    )
                    .wrap(),
                );
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if primary_button(ui, p, "Save settings").clicked() {
                    self.request_save();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.pending_shutdown() {
                        if secondary_button(ui, p, "Cancel shutdown").clicked() {
                            self.shutting_down.store(false, Ordering::SeqCst);
                            self.shutdown_requested = false;
                            let _ = self.tx.send(Command::CancelShutdown);
                        }
                    } else if danger_button(ui, p, "Shut down now").clicked() {
                        self.confirm_shutdown();
                    }
                });
            });
        });
    }

    fn app_settings_ui(&mut self, ui: &mut egui::Ui, p: &ThemeColors) {
        ui.add(egui::Label::new(
            egui::RichText::new("App Settings")
                .size(22.0)
                .strong()
                .color(rgb(p.text)),
        ));
        ui.add_space(8.0);

        card(ui, p, |ui| {
            section_title(ui, p, "Appearance");
            ui.add(
                egui::Label::new(
                    egui::RichText::new("Theme").size(13.0).color(rgb(p.muted)),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            let width = ((ui.available_width() - 16.0) / 3.0).max(100.0);
            let current = self.config.theme;
            let ctx = ui.ctx().clone();
            let mut picked = None;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (theme, label) in [
                    (AppTheme::Light, "Light"),
                    (AppTheme::Dark, "Dark"),
                    (AppTheme::System, "System"),
                ] {
                    if segmented_option(ui, p, current == theme, label, width).clicked() {
                        picked = Some(theme);
                    }
                }
            });
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new("System follows the desktop appearance preference.")
                        .size(12.0)
                        .color(rgb(p.muted)),
                )
                .wrap(),
            );
            if let Some(theme) = picked {
                if theme != current {
                    self.set_theme_preference(&ctx, theme);
                }
            }
        });
        ui.add_space(10.0);
        self.updates_ui(ui, p);
        ui.add_space(10.0);
        self.debug_ui(ui, p);
        ui.add_space(10.0);
        if secondary_button(ui, p, "Back to Monitor").clicked() {
            self.show_settings = false;
            self.menu_open = false;
        }
    }

    fn updates_ui(&mut self, ui: &mut egui::Ui, p: &ThemeColors) {
        card(ui, p, |ui| {
            section_title(ui, p, "Updates");
            if toggle_row(
                ui,
                p,
                &mut self.form.auto_check_updates,
                "Automatically Check For Updates",
            )
            .changed()
            {
                self.persist_auto_check();
            }
            ui.add_space(6.0);
            let busy = self.update_busy;
            ui.add_enabled_ui(!busy, |ui| {
                if secondary_button(ui, p, "Check For Updates").clicked() {
                    self.request_update_check();
                }
            });
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(self.update_status.as_str())
                        .size(12.0)
                        .color(rgb(p.muted)),
                )
                .wrap(),
            );
        });
    }

    fn debug_ui(&mut self, ui: &mut egui::Ui, p: &ThemeColors) {
        card(ui, p, |ui| {
            section_title(ui, p, "Debug");
            if toggle_row(ui, p, &mut self.form.debug_logging, "Debug Logging").changed() {
                self.persist_debug_logging();
            }
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "When off, no log or status files are written while the app runs.",
                    )
                    .size(12.0)
                    .color(rgb(p.muted)),
                )
                .wrap(),
            );
        });
    }

    fn set_theme_preference(&mut self, ctx: &egui::Context, theme: AppTheme) {
        if theme == self.config.theme {
            return;
        }
        let mut updated = self.config.clone();
        updated.theme = theme;
        if let Err(e) = Config::save(&self.config_path, &updated) {
            self.dialog = Some(Dialog::error(
                "Appearance not saved",
                format!("Cannot write {}: {e}", self.config_path.display()),
            ));
            return;
        }
        self.config = updated.clone();
        let _ = self.tx.send(Command::SaveConfig(updated));
        ctx.set_theme(theme_preference(theme));
        ctx.request_repaint();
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
        self.config = updated.clone();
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
        if !self.config.auto_check_updates
            || self.update_busy
            || self.pending_shutdown()
            || self.dialog.is_some()
        {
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

    fn footer_ui(&self, ui: &mut egui::Ui, p: &ThemeColors) {
        ui.add_space(6.0);
        let text = if self.tray_available {
            "Close hides this window. The tray icon stays."
        } else {
            "Tray icon unavailable. Closing the window exits."
        };
        ui.add(
            egui::Label::new(
                egui::RichText::new(text).size(12.0).color(rgb(p.muted)),
            )
            .wrap(),
        );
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
        config.start_minimized = self.form.start_with_os && self.form.start_minimized;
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

        let was_real = self.config.shutdown_threshold_percent.is_some()
            && self.config.enable_shutdown
            && !self.config.dry_run;
        let real = config.shutdown_threshold_percent.is_some()
            && config.enable_shutdown
            && !config.dry_run;
        let startup = config.start_with_os && !self.config.start_with_os;

        if real && !was_real {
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
                "Universal UPS Monitor will start when you sign in.\n\nContinue?",
                "Continue",
                DialogAction::Save(config),
            ));
        } else {
            self.perform_save(config);
        }
    }

    fn perform_save(&mut self, config: Config) {
        let startup_changed = config.start_with_os != self.config.start_with_os;
        let startup_error = if startup_changed {
            crate::startup::set_enabled(config.start_with_os, &self.config_path).err()
        } else {
            None
        };
        let mut saved = config;
        if startup_error.is_some() {
            saved.start_with_os = self.config.start_with_os;
            saved.start_minimized = self.config.start_minimized;
        }
        if let Err(e) = Config::save(&self.config_path, &saved) {
            if startup_changed && startup_error.is_none() {
                let _ = crate::startup::set_enabled(self.config.start_with_os, &self.config_path);
            }
            self.dialog = Some(Dialog::error(
                "Settings not saved",
                format!("Cannot write {}: {e}", self.config_path.display()),
            ));
            return;
        }

        let previous_auto_check = self.config.auto_check_updates;
        self.config = saved.clone();
        if saved.auto_check_updates && !previous_auto_check {
            self.last_update_check = None;
        }
        self.form = Form::from_config(&saved);
        let _ = self.tx.send(Command::SaveConfig(saved));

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

        egui::Window::new("Universal UPS Monitor")
            .id(egui::Id::unique("ups-monitor-dialog"))
            .collapsible(false)
            .resizable([false, false])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let p = palette_for(ui);
                let title_color = match dialog.kind {
                    DialogKind::Info | DialogKind::Confirm => rgb(p.accent),
                    DialogKind::Error | DialogKind::Danger => rgb(p.danger),
                };
                let (button_fill, button_text) = match dialog.kind {
                    DialogKind::Info | DialogKind::Confirm => (rgb(p.accent), rgb(p.on_accent)),
                    DialogKind::Error | DialogKind::Danger => (rgb(p.danger_bg), rgb(p.on_danger)),
                };
                ui.set_max_width(460.0);
                ui.add(egui::Label::new(
                    egui::RichText::new(dialog.title.clone())
                        .size(18.0)
                        .strong()
                        .color(title_color),
                ));
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(dialog.text.as_str())
                            .size(14.0)
                            .color(rgb(p.text)),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let primary = egui::Button::new(
                        egui::RichText::new(dialog.primary.clone())
                            .size(14.0)
                            .color(button_text),
                    )
                    .fill(button_fill)
                    .stroke(egui::Stroke::new(1.0, button_fill))
                    .corner_radius(8)
                    .min_size(egui::vec2(0.0, 34.0));
                    if ui.add(primary).clicked() {
                        action = Some(dialog.action.clone());
                        close = true;
                    }
                    if dialog.kind.is_confirm() && secondary_button(ui, &p, "Cancel").clicked() {
                        close = true;
                    }
                });
            });

        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            close = true;
            action = None;
        }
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
        self.drain_snapshots(ctx);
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

        let p = ThemeColors::for_dark(ctx.theme() == egui::Theme::Dark);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(rgb(p.bg))
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!dialog_open, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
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
            start_minimized: config.start_with_os && config.start_minimized,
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

}

#[derive(Clone, Copy)]
enum TrayAction {
    Open,
    CheckUpdates,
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
        format!("Universal UPS Monitor - {}", self.state.label())
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![tray_icon(self.state)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Universal UPS Monitor".to_string(),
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
                label: "Check For Updates".to_string(),
                activate: Box::new(|tray| {
                    let _ = tray.actions.send(TrayAction::CheckUpdates);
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

fn hamburger_button(ui: &mut egui::Ui, p: &ThemeColors, open: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(34.0, 30.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if response.is_pointer_button_down_on() || open {
            rgb(p.secondary_pressed)
        } else if response.hovered() {
            rgb(p.secondary_hover)
        } else {
            rgb(p.secondary)
        };
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(7), bg);
        let center = rect.center();
        let stroke = egui::Stroke::new(2.0, rgb(p.text));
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
    let rgba = crate::icons::for_tray_state(state);
    let size = crate::icons::SIZE as i32;
    let mut data = Vec::with_capacity(rgba.len());
    for pixel in rgba.chunks_exact(4) {
        data.extend_from_slice(&[pixel[3], pixel[0], pixel[1], pixel[2]]);
    }
    Icon {
        width: size,
        height: size,
        data,
    }
}

fn rgb(color: Rgb) -> egui::Color32 {
    egui::Color32::from_rgb(color.0, color.1, color.2)
}

fn palette_for(ui: &egui::Ui) -> ThemeColors {
    ThemeColors::for_dark(ui.visuals().dark_mode)
}

fn text_color(ui: &egui::Ui, p: &ThemeColors) -> egui::Color32 {
    if ui.is_enabled() {
        rgb(p.text)
    } else {
        rgb(p.disabled_text)
    }
}

fn theme_preference(theme: AppTheme) -> egui::ThemePreference {
    match theme {
        AppTheme::Light => egui::ThemePreference::Light,
        AppTheme::Dark => egui::ThemePreference::Dark,
        AppTheme::System => egui::ThemePreference::System,
    }
}

fn configure_styles(ctx: &egui::Context, preference: AppTheme) {
    for dark in [false, true] {
        let p = ThemeColors::for_dark(dark);
        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = rgb(p.bg);
        visuals.window_fill = rgb(p.surface);
        visuals.faint_bg_color = rgb(p.surface_alt);
        visuals.extreme_bg_color = rgb(p.field_bg);
        visuals.text_edit_bg_color = Some(rgb(p.field_bg));
        visuals.selection.bg_fill = rgb(p.accent);
        visuals.selection.stroke = egui::Stroke::new(1.0, rgb(p.on_accent));
        visuals.hyperlink_color = rgb(p.accent);
        visuals.warn_fg_color = rgb(p.warning);
        visuals.error_fg_color = rgb(p.danger);
        visuals.window_stroke = egui::Stroke::new(1.0, rgb(p.border));
        visuals.window_corner_radius = egui::CornerRadius::same(10);
        visuals.menu_corner_radius = egui::CornerRadius::same(8);
        visuals.override_text_color = Some(rgb(p.text));
        let corner = egui::CornerRadius::same(6);
        visuals.widgets.noninteractive.bg_fill = rgb(p.surface);
        visuals.widgets.noninteractive.weak_bg_fill = rgb(p.surface);
        visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, rgb(p.border));
        visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, rgb(p.text));
        visuals.widgets.noninteractive.corner_radius = corner;
        visuals.widgets.inactive.bg_fill = rgb(p.secondary);
        visuals.widgets.inactive.weak_bg_fill = rgb(p.secondary);
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, rgb(p.border));
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, rgb(p.secondary_text));
        visuals.widgets.inactive.corner_radius = corner;
        visuals.widgets.hovered.bg_fill = rgb(p.secondary_hover);
        visuals.widgets.hovered.weak_bg_fill = rgb(p.secondary_hover);
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, rgb(p.border));
        visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, rgb(p.text));
        visuals.widgets.hovered.corner_radius = corner;
        visuals.widgets.active.bg_fill = rgb(p.secondary_pressed);
        visuals.widgets.active.weak_bg_fill = rgb(p.secondary_pressed);
        visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, rgb(p.accent));
        visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, rgb(p.text));
        visuals.widgets.active.corner_radius = corner;
        visuals.widgets.open.bg_fill = rgb(p.secondary);
        visuals.widgets.open.weak_bg_fill = rgb(p.secondary);
        visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, rgb(p.border));
        visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, rgb(p.text));
        visuals.widgets.open.corner_radius = corner;
        let theme = if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        ctx.set_visuals_of(theme, visuals);
        let mut style = (*ctx.style_of(theme)).clone();
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.button_padding = egui::vec2(14.0, 7.0);
        style.spacing.window_margin = egui::Margin::same(16);
        ctx.set_style_of(theme, style);
    }
    ctx.set_theme(theme_preference(preference));
}

fn card<R>(
    ui: &mut egui::Ui,
    p: &ThemeColors,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    egui::Frame::new()
        .fill(rgb(p.surface))
        .stroke(egui::Stroke::new(1.0, rgb(p.border)))
        .corner_radius(10)
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
        .inner
}

fn section_title(ui: &mut egui::Ui, p: &ThemeColors, title: &str) {
    ui.add(egui::Label::new(
        egui::RichText::new(title)
            .size(16.0)
            .strong()
            .color(rgb(p.text)),
    ));
    ui.add_space(8.0);
}

fn detail_label(ui: &mut egui::Ui, p: &ThemeColors, label: &str) {
    ui.add(egui::Label::new(
        egui::RichText::new(label)
            .size(13.0)
            .color(if ui.is_enabled() {
                rgb(p.muted)
            } else {
                rgb(p.disabled_text)
            }),
    ));
}

fn metric_card<T: Copy>(
    ui: &mut egui::Ui,
    p: &ThemeColors,
    width: f32,
    title: &str,
    field: Option<&Field<T>>,
    format: impl Fn(T) -> String,
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 86.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            egui::Frame::new()
                .fill(rgb(p.surface))
                .stroke(egui::Stroke::new(1.0, rgb(p.border)))
                .corner_radius(10)
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(58.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(title).size(12.0).color(rgb(p.muted)),
                        )
                        .wrap(),
                    );
                    ui.add_space(2.0);
                    match field {
                        Some(Field::Available { value, source }) => {
                            let response = ui.add(egui::Label::new(
                                egui::RichText::new(format(*value))
                                    .size(24.0)
                                    .strong()
                                    .color(rgb(p.text)),
                            ));
                            response.on_hover_text(source.as_str());
                        }
                        Some(Field::Unavailable { reason }) => {
                            let response = ui.add(
                                egui::Label::new(
                                    egui::RichText::new("Unavailable")
                                        .size(15.0)
                                        .color(rgb(p.muted)),
                                )
                                .wrap(),
                            );
                            if !reason.is_empty() {
                                response.on_hover_text(reason);
                            }
                        }
                        None => {
                            ui.add(egui::Label::new(
                                egui::RichText::new("—")
                                    .size(24.0)
                                    .strong()
                                    .color(rgb(p.muted)),
                            ));
                        }
                    }
                });
        },
    );
}

fn toggle_row(
    ui: &mut egui::Ui,
    p: &ThemeColors,
    checked: &mut bool,
    label: &str,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let label_color = if enabled {
            rgb(p.text)
        } else {
            rgb(p.disabled_text)
        };
        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            egui::FontId::proportional(14.0),
            label_color,
        );
        ui.painter().galley(
            egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            label_color,
        );
        let switch_rect = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 40.0, rect.center().y - 10.0),
            egui::vec2(40.0, 20.0),
        );
        let track = if !enabled {
            rgb(p.disabled_bg)
        } else if *checked {
            rgb(p.accent)
        } else {
            rgb(p.secondary_pressed)
        };
        ui.painter().rect_filled(switch_rect, 10, track);
        let knob_x = if *checked {
            switch_rect.right() - 10.0
        } else {
            switch_rect.left() + 10.0
        };
        let knob = if !enabled {
            rgb(p.disabled_text)
        } else if *checked {
            rgb(p.on_accent)
        } else {
            rgb(if p.dark { p.text } else { p.surface })
        };
        ui.painter()
            .circle_filled(egui::pos2(knob_x, switch_rect.center().y), 7.0, knob);
    }
    if enabled && response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    response
}

fn segmented_option(
    ui: &mut egui::Ui,
    p: &ThemeColors,
    selected: bool,
    label: &str,
    width: f32,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 32.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let (fill, stroke, text) = if !enabled {
            (rgb(p.disabled_bg), rgb(p.border), rgb(p.disabled_text))
        } else if selected {
            (rgb(p.accent), rgb(p.accent), rgb(p.on_accent))
        } else if response.hovered() {
            (rgb(p.secondary_hover), rgb(p.border), rgb(p.text))
        } else {
            (rgb(p.surface_alt), rgb(p.border), rgb(p.text))
        };
        ui.painter().rect(
            rect,
            8,
            fill,
            egui::Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            egui::FontId::proportional(14.0),
            text,
        );
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, text);
    }
    response
}

fn palette_button(
    ui: &mut egui::Ui,
    p: &ThemeColors,
    label: &str,
    fill: Rgb,
    text: Rgb,
    border: Rgb,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let fill_color = if enabled {
        rgb(fill)
    } else {
        rgb(p.disabled_bg)
    };
    let text_color = if enabled {
        rgb(text)
    } else {
        rgb(p.disabled_text)
    };
    let border_color = if enabled {
        rgb(border)
    } else {
        rgb(p.border)
    };
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(14.0)
            .color(text_color),
    )
    .fill(fill_color)
    .stroke(egui::Stroke::new(1.0, border_color))
    .corner_radius(8)
    .min_size(egui::vec2(0.0, 34.0));
    ui.add_enabled(enabled, button)
}

fn primary_button(ui: &mut egui::Ui, p: &ThemeColors, label: &str) -> egui::Response {
    palette_button(ui, p, label, p.accent, p.on_accent, p.accent)
}

fn secondary_button(ui: &mut egui::Ui, p: &ThemeColors, label: &str) -> egui::Response {
    palette_button(ui, p, label, p.secondary, p.secondary_text, p.border)
}

fn danger_button(ui: &mut egui::Ui, p: &ThemeColors, label: &str) -> egui::Response {
    palette_button(ui, p, label, p.danger_bg, p.on_danger, p.danger_bg)
}

fn reading_cell<T: Copy>(
    ui: &mut egui::Ui,
    p: &ThemeColors,
    label: &str,
    field: &Field<T>,
    format: impl Fn(T) -> String,
) {
    detail_label(ui, p, label);
    match field {
        Field::Available { value, source } => {
            ui.add(egui::Label::new(
                egui::RichText::new(format(*value))
                    .size(14.0)
                    .strong()
                    .color(rgb(p.text)),
            ))
            .on_hover_text(source.as_str());
        }
        Field::Unavailable { reason } => {
            ui.add(egui::Label::new(
                egui::RichText::new("Unavailable").size(14.0).color(rgb(p.muted)),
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
    fn start_minimized_requires_start_with_os() {
        let mut config = Config {
            start_with_os: false,
            start_minimized: true,
            ..Default::default()
        };
        assert!(!Form::from_config(&config).start_minimized);
        config.start_with_os = true;
        assert!(Form::from_config(&config).start_minimized);
    }

    #[test]
    fn tray_icon_has_argb_pixels() {
        let icon = tray_icon(TrayState::Good);
        assert_eq!(icon.width, crate::icons::SIZE as i32);
        assert_eq!(icon.height, crate::icons::SIZE as i32);
        assert_eq!(icon.data.len(), crate::icons::SIZE * crate::icons::SIZE * 4);
        assert!(icon.data.chunks_exact(4).any(|pixel| pixel[0] == 255));
    }

    #[test]
    fn tray_icons_match_their_states() {
        let red = tray_icon(TrayState::NotConnected);
        let yellow = tray_icon(TrayState::AutoOff);
        let green = tray_icon(TrayState::Good);
        assert_ne!(red.data, yellow.data);
        assert_ne!(yellow.data, green.data);
    }

    #[test]
    fn status_icons_use_three_states() {
        let green = StatusIcon::from_summary(Summary::Online, "OK").rgba();
        let yellow = StatusIcon::from_summary(Summary::OnBattery, "OK").rgba();
        let red = StatusIcon::from_summary(Summary::Inconsistent, "OK").rgba();
        assert_eq!(green, crate::icons::GREEN);
        assert_eq!(yellow, crate::icons::YELLOW);
        assert_eq!(red, crate::icons::RED);
        assert_eq!(StatusIcon::from_tray_state(TrayState::Good).rgba(), crate::icons::GREEN);
        assert_eq!(StatusIcon::from_tray_state(TrayState::AutoOff).rgba(), crate::icons::YELLOW);
        assert_eq!(StatusIcon::from_tray_state(TrayState::NotConnected).rgba(), crate::icons::RED);
    }
}
