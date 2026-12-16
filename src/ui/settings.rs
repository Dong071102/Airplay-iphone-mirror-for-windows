use crate::config::{AppConfig, ResolutionPreset};
use crate::ui::layout::{DeviceProfile, DeviceShellLayout};
use egui::{
    Align2, Color32, Context, FontData, FontDefinitions, FontFamily, Frame, Id, Margin, Pos2,
    RichText, Rounding, Sense, Stroke, Vec2,
};
use std::sync::Arc;

/// Actions emitted by the UI back to the main window/server loop.
#[derive(Debug, Default)]
pub struct UiActions {
    pub config_changed: bool,
    pub discovery_changed: bool,
    pub audio_changed: bool,
    pub always_on_top_changed: bool,
    pub layout_changed: bool,
    pub toggle_fullscreen: bool,
    pub minimize_window: bool,
    pub close_app: bool,
    pub start_window_drag: bool,
    pub request_cursor_capture: bool,
    pub trigger_ios_home: bool,
    pub trigger_ios_spotlight: bool,
    pub trigger_ios_app_switcher: bool,
    pub trigger_ios_keyboard: bool,
    pub open_windows_bluetooth: bool,
    pub ble_hid_changed: bool,
    pub start_ble_pairing: bool,
    pub disconnect_airplay: bool,
    pub disconnect_ble: bool,
    pub reconnect_ble: bool,
    pub switch_new_device: bool,
    pub fullscreen_zoom_in: bool,
    pub fullscreen_zoom_out: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct HudToast {
    pub kind: ToastKind,
    pub title: String,
    pub subtitle: Option<String>,
    /// Optional 0.0..=1.0 meter bar (e.g. zoom level indicator)
    pub progress: Option<f32>,
    /// 0.0..=1.0 opacity multiplier for smooth fade-out
    pub alpha: f32,
}

impl HudToast {
    pub fn info(title: impl Into<String>, subtitle: Option<String>, progress: Option<f32>) -> Self {
        Self {
            kind: ToastKind::Info,
            title: title.into(),
            subtitle,
            progress,
            alpha: 1.0,
        }
    }

    pub fn warning(title: impl Into<String>, subtitle: Option<String>) -> Self {
        Self {
            kind: ToastKind::Warning,
            title: title.into(),
            subtitle,
            progress: None,
            alpha: 1.0,
        }
    }

    pub fn error(title: impl Into<String>, subtitle: Option<String>) -> Self {
        Self {
            kind: ToastKind::Error,
            title: title.into(),
            subtitle,
            progress: None,
            alpha: 1.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub connected: bool,
    pub video_width: u32,
    pub video_height: u32,
    pub fps: f32,
    pub ble_advertising: bool,
    pub ble_clients: usize,
    pub ble_mouse_clients: usize,
    pub ble_keyboard_clients: usize,
    pub ble_pairing_secs: u32,
    pub ble_has_muted: bool,
    pub ble_device_names: String,
    pub ble_diagnostic: String,
    pub audio_device_ready: bool,
    pub cursor_captured: bool,
    pub is_fullscreen: bool,
    pub fullscreen_video_overlaps_sidebar: bool,
    pub control_toast: Option<HudToast>,
}

pub struct SettingsUi {
    pub open: bool,
    fullscreen_sidebar_expanded: bool,
    draft_name: String,
    resolution_notice: bool,
}

impl SettingsUi {
    pub fn new(initial_name: &str) -> Self {
        Self {
            open: false,
            fullscreen_sidebar_expanded: false,
            draft_name: initial_name.to_string(),
            resolution_notice: false,
        }
    }

    pub fn is_fullscreen_sidebar_expanded(&self) -> bool {
        self.fullscreen_sidebar_expanded
    }

    pub fn collapse_fullscreen_sidebar(&mut self) {
        self.fullscreen_sidebar_expanded = false;
    }

    pub fn apply_theme_and_fonts(ctx: &Context) {
        let mut fonts = FontDefinitions::default();
        if let Ok(segoe_bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
            fonts
                .font_data
                .insert("segoeui".to_owned(), Arc::new(FontData::from_owned(segoe_bytes)));
            if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
                prop.insert(0, "segoeui".to_owned());
            }
            if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
                mono.push("segoeui".to_owned());
            }
        }
        // Fallback symbol font for crisp geometric action icons on the detached right bar
        if let Ok(sym_bytes) = std::fs::read(r"C:\Windows\Fonts\seguisym.ttf") {
            fonts
                .font_data
                .insert("seguisym".to_owned(), Arc::new(FontData::from_owned(sym_bytes)));
            if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
                prop.insert(1.min(prop.len()), "seguisym".to_owned());
            }
        }
        ctx.set_fonts(fonts);

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(17, 19, 25);
        visuals.window_fill = Color32::from_rgb(19, 22, 29);
        visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(44, 51, 66));
        visuals.window_rounding = Rounding::same(14.0);
        visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(28, 33, 44);
        visuals.widgets.inactive.rounding = Rounding::same(8.0);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(40, 47, 62);
        visuals.widgets.hovered.rounding = Rounding::same(8.0);
        visuals.widgets.active.bg_fill = Color32::from_rgb(37, 99, 235);
        visuals.widgets.active.rounding = Rounding::same(8.0);
        ctx.set_visuals(visuals);
    }

    /// When mirroring is active, if sidebar is hidden (`Ctrl+B`) and settings drawer is closed,
    /// returns `false` -> 0% egui overhead, pure floating iPhone/iPad bezel!
    pub fn needs_render(&self, cfg: &AppConfig, stats: &StreamStats) -> bool {
        if stats.is_fullscreen {
            return cfg.show_sidebar
                || self.open
                || stats.cursor_captured
                || stats.control_toast.is_some();
        }
        !stats.connected
            || cfg.show_sidebar
            || self.open
            || stats.cursor_captured
            || stats.control_toast.is_some()
    }

    pub fn build(
        &mut self,
        ctx: &Context,
        cfg: &mut AppConfig,
        stats: &StreamStats,
        shell: &DeviceShellLayout,
    ) -> UiActions {
        let mut actions = UiActions::default();

        // 1. Standby content inside the GPU-rendered Titanium OLED screen when waiting for connection
        if !stats.connected && !stats.is_fullscreen {
            self.resolution_notice = false;
            self.draw_standby_screen_content(ctx, cfg, stats, shell, &mut actions);
        }

        // 2. Refined macOS-style floating HUD pills (centered at top of screen/monitor)
        let hud_center_top = if stats.is_fullscreen {
            Pos2::new(ctx.screen_rect().center().x, 20.0)
        } else {
            Pos2::new(
                shell.screen_rect[0] + shell.screen_rect[2] * 0.5,
                shell.screen_rect[1] + 12.0,
            )
        };
        let hud_max_w = if stats.is_fullscreen {
            460.0
        } else {
            (shell.screen_rect[2] - 24.0).max(200.0)
        };

        if stats.cursor_captured {
            let target_dev = if stats.ble_device_names.is_empty() {
                "Bluetooth HID"
            } else {
                stats.ble_device_names.as_str()
            };
            let is_iphone = matches!(
                shell.profile,
                DeviceProfile::IphonePortrait | DeviceProfile::IphoneLandscape
            );
            let hint = if is_iphone {
                "Esc thoát · F2 phím ảo"
            } else {
                "Ctrl+G / Esc thoát · F2 phím ảo"
            };
            draw_hud_pill(
                ctx,
                Id::new("capture_badge"),
                hud_center_top,
                hud_max_w,
                Color32::from_rgb(52, 211, 153),
                &format!("Đang điều khiển · {target_dev}"),
                Some(hint),
                None,
                1.0,
            );
        } else if let Some(toast) = &stats.control_toast {
            let dot_color = match toast.kind {
                ToastKind::Info => Color32::from_rgb(226, 232, 240),
                ToastKind::Warning => Color32::from_rgb(245, 158, 11),
                ToastKind::Error => Color32::from_rgb(248, 113, 113),
            };
            draw_hud_pill(
                ctx,
                Id::new("control_toast_badge"),
                hud_center_top,
                hud_max_w,
                dot_color,
                &toast.title,
                toast.subtitle.as_deref(),
                toast.progress,
                toast.alpha,
            );
        }

        // 3. Detached Floating Right Action Bar (beside bezel in windowed mode; pinned top-right in Fullscreen!)
        if cfg.show_sidebar {
            self.draw_detached_sidebar(ctx, cfg, stats, shell, &mut actions);
        }

        // 4. Detached Settings Drawer (opens beside the right bar; or top-right beside the bar in Fullscreen)
        if self.open {
            if stats.is_fullscreen {
                let right_offset = if cfg.show_sidebar { -72.0 } else { -18.0 };
                egui::Window::new("Cài đặt AirPlay & Điều khiển")
                    .anchor(Align2::RIGHT_TOP, Vec2::new(right_offset, 14.0))
                    .collapsible(false)
                    .resizable(false)
                    .default_width(340.0)
                    .show(ctx, |ui| {
                        self.draw_settings_controls(ui, cfg, stats, &mut actions);
                    });
            } else {
                egui::Area::new(Id::new("detached_settings_drawer"))
                    .fixed_pos(Pos2::new(shell.drawer_x, shell.chassis_rect[1]))
                    .show(ctx, |ui| {
                        Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(18, 21, 28, 246))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 68)))
                            .rounding(Rounding::same(16.0))
                            .inner_margin(Margin::same(18.0))
                            .show(ui, |ui| {
                                ui.set_width(316.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Cài đặt & Điều khiển")
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::from_rgb(240, 244, 250)),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("✕").clicked() {
                                                self.open = false;
                                                actions.layout_changed = true;
                                            }
                                        },
                                    );
                                });
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(6.0);
                                self.draw_settings_controls(ui, cfg, stats, &mut actions);
                            });
                    });
            }
        }

        actions
    }

    fn draw_standby_screen_content(
        &mut self,
        ctx: &Context,
        cfg: &AppConfig,
        stats: &StreamStats,
        shell: &DeviceShellLayout,
        actions: &mut UiActions,
    ) {
        let [sx, sy, sw, sh] = shell.screen_rect;
        egui::Area::new(Id::new("standby_oled_overlay"))
            .fixed_pos(Pos2::new(sx, sy))
            .show(ctx, |ui| {
                ui.set_min_size(Vec2::new(sw, sh));
                ui.set_max_size(Vec2::new(sw, sh));

                ui.vertical_centered(|ui| {
                    // Subtle Dynamic Island pill at top of Standby iPhone screen (also acts as drag handle!)
                    ui.add_space(12.0);
                    let (island_rect, island_resp) =
                        ui.allocate_exact_size(Vec2::new(96.0, 24.0), Sense::click_and_drag());
                    ui.painter().rect_filled(
                        island_rect,
                        Rounding::same(12.0),
                        Color32::from_rgb(5, 6, 8),
                    );
                    if island_resp.drag_started() {
                        actions.start_window_drag = true;
                    }

                    ui.add_space(82.0);
                    ui.label(
                        RichText::new("iPhone & iPad\nMirroring")
                            .size(25.0)
                            .strong()
                            .color(Color32::from_rgb(244, 247, 252)),
                    );
                    ui.add_space(12.0);

                    Frame::none()
                        .fill(Color32::from_rgb(24, 29, 40))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(45, 55, 74)))
                        .rounding(Rounding::same(99.0))
                        .inner_margin(Margin::symmetric(14.0, 6.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(&cfg.device_name)
                                    .size(12.5)
                                    .strong()
                                    .color(Color32::from_rgb(147, 197, 253)),
                            );
                        });

                    ui.add_space(26.0);
                    Frame::none()
                        .inner_margin(Margin::symmetric(28.0, 0.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(
                                    "Mở Trung tâm điều khiển trên iPad hoặc iPhone → chọn Phản chiếu màn hình (Screen Mirroring).",
                                )
                                .size(13.0)
                                .color(Color32::from_rgb(156, 168, 188)),
                            );
                        });

                    ui.add_space(24.0);
                    let bt_label = if stats.ble_clients > 0 {
                        let dev = if stats.ble_device_names.is_empty() {
                            "iOS/iPadOS"
                        } else {
                            stats.ble_device_names.as_str()
                        };
                        (
                            format!("● Bluetooth HID: {dev}"),
                            Color32::from_rgb(74, 222, 128),
                        )
                    } else if stats.ble_advertising {
                        (
                            "○ Bluetooth HID sẵn sàng ghép đôi".to_string(),
                            Color32::from_rgb(125, 138, 160),
                        )
                    } else {
                        (
                            "○ Bluetooth chưa bật".to_string(),
                            Color32::from_rgb(248, 113, 113),
                        )
                    };
                    ui.label(RichText::new(bt_label.0).size(12.0).color(bt_label.1));

                    ui.add_space(18.0);
                    if ui
                        .button(if self.open {
                            "Đóng Cài đặt"
                        } else {
                            "⚙ Mở Cài đặt"
                        })
                        .clicked()
                    {
                        self.open = !self.open;
                        actions.layout_changed = true;
                    }

                    // Bottom Apple Home Indicator bar
                    let remaining = (sh - 395.0).max(24.0);
                    ui.add_space(remaining);
                    let (bar_rect, _) =
                        ui.allocate_exact_size(Vec2::new(118.0, 4.5), Sense::hover());
                    ui.painter().rect_filled(
                        bar_rect,
                        Rounding::same(3.0),
                        Color32::from_rgba_unmultiplied(230, 236, 245, 150),
                    );
                });
            });
    }

    fn draw_detached_sidebar(
        &mut self,
        ctx: &Context,
        cfg: &mut AppConfig,
        stats: &StreamStats,
        shell: &DeviceShellLayout,
        actions: &mut UiActions,
    ) {
        let should_auto_collapse = stats.is_fullscreen && stats.fullscreen_video_overlaps_sidebar;
        if !should_auto_collapse {
            self.fullscreen_sidebar_expanded = false;
        }

        let area = if stats.is_fullscreen {
            egui::Area::new(Id::new("detached_right_sidebar"))
                .pivot(Align2::RIGHT_TOP)
                .fixed_pos(Pos2::new(ctx.screen_rect().right() - 14.0, 14.0))
        } else {
            egui::Area::new(Id::new("detached_right_sidebar"))
                .fixed_pos(Pos2::new(shell.sidebar_x, shell.chassis_rect[1] + 8.0))
        };

        // Compact collapsed trigger button (`⠿`) when fullscreen video reaches the menu bar area
        if should_auto_collapse && !self.fullscreen_sidebar_expanded {
            area.show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(18, 21, 28, 200))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(52, 62, 82)))
                    .rounding(Rounding::same(12.0))
                    .inner_margin(Margin::symmetric(5.0, 5.0))
                    .show(ui, |ui| {
                        ui.set_width(36.0);
                        ui.vertical_centered(|ui| {
                            if sidebar_btn(ui, "⠿", false, Some(Color32::from_rgb(226, 232, 240)))
                                .on_hover_text("Mở thanh chức năng (Ctrl+B ẩn/hiện)")
                                .clicked()
                            {
                                self.fullscreen_sidebar_expanded = true;
                            }
                        });
                    });
            });
            return;
        }

        area.show(ctx, |ui| {
            Frame::none()
                .fill(Color32::from_rgba_unmultiplied(18, 21, 28, 240))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 68)))
                .rounding(Rounding::same(14.0))
                .inner_margin(Margin::symmetric(5.0, 8.0))
                .show(ui, |ui| {
                    ui.set_width(36.0);
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;

                        // Top `⠿` button: drag grip in windowed mode; collapse toggle when overlapping in Fullscreen!
                        if !stats.is_fullscreen {
                            let grip = ui
                                .add_sized([32.0, 20.0], egui::Button::new("⠿").frame(false))
                                .on_hover_text("Giữ kéo để di chuyển cửa sổ (hoặc kéo trực tiếp màn hình/viền máy)");
                            if grip.drag_started() {
                                actions.start_window_drag = true;
                            }
                        } else if should_auto_collapse
                            && sidebar_btn(ui, "⠿", true, None)
                                .on_hover_text("Thu gọn thanh chức năng")
                                .clicked()
                        {
                            self.fullscreen_sidebar_expanded = false;
                        }

                        // In Fullscreen, `✕` restores back to floating window instead of closing the app!
                        if stats.is_fullscreen {
                            if sidebar_btn(ui, "✕", false, Some(Color32::from_rgb(226, 232, 240)))
                                .on_hover_text("Thu nhỏ về cửa sổ nổi (F11)")
                                .clicked()
                            {
                                actions.toggle_fullscreen = true;
                            }
                        } else if sidebar_btn(ui, "✕", false, Some(Color32::from_rgb(248, 113, 113)))
                            .on_hover_text("Đóng ứng dụng")
                            .clicked()
                        {
                            actions.close_app = true;
                        }
                            if sidebar_btn(ui, "—", false, None)
                                .on_hover_text("Thu nhỏ xuống Taskbar")
                                .clicked()
                            {
                                actions.minimize_window = true;
                            }
                            if stats.connected || stats.ble_clients > 0 {
                                if sidebar_btn(
                                    ui,
                                    "⏏",
                                    false,
                                    Some(Color32::from_rgb(251, 191, 36)),
                                )
                                .on_hover_text(
                                    "Ngắt kết nối AirPlay & Bluetooth hiện tại để chuyển sang thiết bị mới (Ctrl+D)",
                                )
                                .clicked()
                                {
                                    actions.switch_new_device = true;
                                }
                            }

                            ui.separator();

                            // iPad / iPhone Hardware Keys (via BLE HID)
                            if sidebar_btn(ui, "⌂", false, None)
                                .on_hover_text("Màn hình chính (Home)")
                                .clicked()
                            {
                                actions.trigger_ios_home = true;
                            }
                            if sidebar_btn(ui, "❐", false, None)
                                .on_hover_text("Đa nhiệm (App Switcher)")
                                .clicked()
                            {
                                actions.trigger_ios_app_switcher = true;
                            }
                            if sidebar_btn(ui, "⌕", false, None)
                                .on_hover_text("Tìm kiếm Spotlight")
                                .clicked()
                            {
                                actions.trigger_ios_spotlight = true;
                            }
                            if sidebar_btn(ui, "⌨", false, None)
                                .on_hover_text("Hiện / Ẩn bàn phím ảo trên iPad/iPhone (F2)")
                                .clicked()
                            {
                                actions.trigger_ios_keyboard = true;
                            }
                            if sidebar_btn(ui, "🖱", stats.cursor_captured, None)
                                .on_hover_text("Bật / Tắt điều khiển Chuột & Phím (Chỉ khi nhấn Ctrl+G · Esc thoát)")
                                .clicked()
                            {
                                actions.request_cursor_capture = true;
                            }

                            ui.separator();

                            // Audio, Scale & Fullscreen
                            let sound_icon = if cfg.audio_enabled { "🔊" } else { "🔇" };
                            if sidebar_btn(ui, sound_icon, cfg.audio_enabled, None)
                                .on_hover_text("Bật / Tắt âm thanh (Ctrl+M)")
                                .clicked()
                            {
                                cfg.audio_enabled = !cfg.audio_enabled;
                                actions.audio_changed = true;
                                actions.config_changed = true;
                            }

                            let plus_tip = if stats.is_fullscreen {
                                "Phóng to hình ảnh (Ctrl + =)"
                            } else {
                                "Phóng to khung máy (Ctrl + =)"
                            };
                            if sidebar_btn(ui, "+", false, None)
                                .on_hover_text(plus_tip)
                                .clicked()
                            {
                                if stats.is_fullscreen {
                                    actions.fullscreen_zoom_in = true;
                                } else {
                                    cfg.window_scale = (cfg.window_scale + 0.10).clamp(0.60, 1.40);
                                    actions.layout_changed = true;
                                    actions.config_changed = true;
                                }
                            }
                            let minus_tip = if stats.is_fullscreen {
                                "Thu nhỏ hình ảnh (Ctrl + -)"
                            } else {
                                "Thu nhỏ khung máy (Ctrl + -)"
                            };
                            if sidebar_btn(ui, "−", false, None)
                                .on_hover_text(minus_tip)
                                .clicked()
                            {
                                if stats.is_fullscreen {
                                    actions.fullscreen_zoom_out = true;
                                } else {
                                    cfg.window_scale = (cfg.window_scale - 0.10).clamp(0.60, 1.40);
                                    actions.layout_changed = true;
                                    actions.config_changed = true;
                                }
                            }

                            let fs_tip = if stats.is_fullscreen {
                                "Thu nhỏ về cửa sổ nổi (F11)"
                            } else {
                                "Toàn màn hình (F11)"
                            };
                            if sidebar_btn(ui, "⛶", stats.is_fullscreen, None)
                                .on_hover_text(fs_tip)
                                .clicked()
                            {
                                actions.toggle_fullscreen = true;
                            }

                            if sidebar_btn(ui, "⚙", self.open, None)
                                .on_hover_text("Mở / Đóng bảng Cài đặt (Ctrl+,)\nẨn/hiện thanh bên: Ctrl+B")
                                .clicked()
                            {
                                self.open = !self.open;
                                actions.layout_changed = true;
                            }

                            if stats.connected && cfg.show_stats {
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(format!("{:.0}fps", stats.fps))
                                        .size(9.5)
                                        .color(Color32::from_rgb(134, 148, 170)),
                                );
                            }
                        });
                    });
            });
    }

    fn draw_settings_controls(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        stats: &StreamStats,
        actions: &mut UiActions,
    ) {
        ui.spacing_mut().item_spacing.y = 7.5;

        // --- Section A: Remote Control via BLE HID (0x1812) ---
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Điều khiển Bluetooth HID")
                    .size(12.8)
                    .strong()
                    .color(Color32::from_rgb(220, 228, 242)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.checkbox(&mut cfg.ble_hid_enabled, "Bật").changed() {
                    actions.ble_hid_changed = true;
                    actions.config_changed = true;
                }
            });
        });

        if !cfg.ble_hid_enabled {
            ui.label(
                RichText::new("○ Đang tắt dịch vụ Bluetooth HID (chế độ chỉ xem an toàn).")
                    .size(11.5)
                    .color(Color32::from_rgb(154, 165, 184)),
            );
        } else if stats.ble_clients > 0 {
            let dev = if stats.ble_device_names.is_empty() {
                "Thiết bị Apple"
            } else {
                stats.ble_device_names.as_str()
            };
            ui.label(
                RichText::new(format!(
                    "● Đang kết nối với: {dev}\nNhấn Ctrl+G để điều khiển · Esc thoát · F2 phím ảo."
                ))
                .size(11.5)
                .color(Color32::from_rgb(74, 222, 128)),
            );
            if stats.ble_mouse_clients == 0 && stats.ble_keyboard_clients > 0 {
                ui.label(
                    RichText::new(
                        "Đã kết nối phím — bật AssistiveTouch trên iPhone để hiện con trỏ chuột.",
                    )
                    .size(11.2)
                    .color(Color32::from_rgb(250, 204, 21)),
                );
            }
        } else if stats.ble_pairing_secs > 0 {
            ui.label(
                RichText::new(format!(
                    "● Đang mở ghép đôi BLE HID ({}s) — Trên iPhone/iPad mở Cài đặt → Bluetooth → chọn tên PC để ghép đôi.",
                    stats.ble_pairing_secs
                ))
                .size(11.5)
                .color(Color32::from_rgb(96, 165, 250)),
            );
        } else if stats.ble_advertising {
            ui.label(
                RichText::new(
                    "○ Bấm nút bên dưới để mở ghép đôi BLE HID 60s (sau khi ghép đôi 1 lần từ iPhone/iPad sẽ tự kết nối lại).",
                )
                .size(11.5)
                .color(Color32::from_rgb(154, 165, 184)),
            );
        } else {
            let msg = if stats.ble_diagnostic.is_empty() {
                "Bluetooth HID chưa khả dụng."
            } else {
                stats.ble_diagnostic.as_str()
            };
            ui.label(
                RichText::new(msg)
                    .size(11.5)
                    .color(Color32::from_rgb(248, 113, 113)),
            );
        }

        ui.horizontal_wrapped(|ui| {
            if stats.ble_clients > 0 {
                if ui
                    .button(RichText::new("Ngắt Bluetooth").color(Color32::from_rgb(248, 113, 113)))
                    .on_hover_text("Ngắt kết nối điều khiển Bluetooth với thiết bị hiện tại")
                    .clicked()
                {
                    actions.disconnect_ble = true;
                }
                if ui
                    .button("Đổi máy mới (60s)")
                    .on_hover_text("Ngắt thiết bị Bluetooth hiện tại và mở ghép đôi 60s cho iPhone/iPad khác")
                    .clicked()
                {
                    actions.switch_new_device = true;
                }
            } else {
                let pair_label = if stats.ble_pairing_secs > 0 {
                    format!("Đang mở ghép đôi ({}s)", stats.ble_pairing_secs)
                } else {
                    "Ghép đôi máy mới (60s)".to_string()
                };
                if ui
                    .add_enabled(cfg.ble_hid_enabled, egui::Button::new(pair_label))
                    .clicked()
                {
                    actions.start_ble_pairing = true;
                }
                if stats.ble_has_muted
                    && ui
                        .add_enabled(cfg.ble_hid_enabled, egui::Button::new("Kết nối lại máy cũ"))
                        .clicked()
                {
                    actions.reconnect_ble = true;
                }
            }
            if ui.button("BT Windows").clicked() {
                actions.open_windows_bluetooth = true;
            }
        });

        ui.horizontal(|ui| {
            ui.label("Tốc độ chuột");
            if ui
                .add(egui::Slider::new(&mut cfg.mouse_sensitivity, 0.3..=3.0).show_value(false))
                .changed()
            {
                actions.config_changed = true;
            }
            ui.label(format!("{:.1}×", cfg.mouse_sensitivity));
        });

        ui.horizontal(|ui| {
            ui.label("Tốc độ cuộn ");
            if ui
                .add(egui::Slider::new(&mut cfg.scroll_sensitivity, 0.3..=3.0).show_value(false))
                .changed()
            {
                actions.config_changed = true;
            }
            ui.label(format!("{:.1}×", cfg.scroll_sensitivity));
        });

        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut cfg.natural_scroll, "Cuộn tự nhiên")
                .changed()
            {
                actions.config_changed = true;
            }
            if ui
                .checkbox(&mut cfg.map_ctrl_to_cmd, "Ctrl → ⌘ Command")
                .changed()
            {
                actions.config_changed = true;
            }
        });

        ui.separator();

        // --- Section B: AirPlay Device & Video Quality ---
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Thiết bị & Hình ảnh (NVDEC)")
                    .size(12.8)
                    .strong()
                    .color(Color32::from_rgb(220, 228, 242)),
            );
            if stats.connected {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(
                            RichText::new("Ngắt AirPlay")
                                .size(11.5)
                                .color(Color32::from_rgb(248, 113, 113)),
                        )
                        .on_hover_text("Ngắt phản chiếu màn hình AirPlay hiện tại để kết nối thiết bị khác")
                        .clicked()
                    {
                        actions.disconnect_airplay = true;
                    }
                });
            }
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.draft_name)
                    .desired_width(235.0)
                    .hint_text("Windows AirPlay"),
            );
            if ui.button("Lưu").clicked() {
                let trimmed = self.draft_name.trim();
                if !trimmed.is_empty() && trimmed != cfg.device_name {
                    cfg.device_name = trimmed.to_string();
                    actions.discovery_changed = true;
                    actions.config_changed = true;
                }
            }
        });

        egui::ComboBox::from_id_salt("resolution_combo")
            .selected_text(cfg.resolution.label())
            .width(308.0)
            .show_ui(ui, |ui| {
                for preset in ResolutionPreset::ALL {
                    if ui
                        .selectable_value(&mut cfg.resolution, preset, preset.label())
                        .changed()
                    {
                        actions.config_changed = true;
                        actions.discovery_changed = true;
                        if stats.connected {
                            self.resolution_notice = true;
                        }
                    }
                }
            });
        if self.resolution_notice && stats.connected {
            ui.label(
                RichText::new("Ngắt & kết nối lại trên iPad/iPhone để đổi độ phân giải.")
                    .size(11.2)
                    .color(Color32::from_rgb(250, 204, 21)),
            );
        }

        ui.horizontal(|ui| {
            ui.label("Độ nét CAS");
            if ui
                .add(egui::Slider::new(&mut cfg.sharpness, 0.0..=1.0).show_value(false))
                .changed()
            {
                actions.config_changed = true;
            }
            ui.label(format!("{:.0}%", cfg.sharpness * 100.0));
        });
        if ui
            .checkbox(&mut cfg.full_color_range, "Dải màu Full Range (0–255)")
            .changed()
        {
            actions.config_changed = true;
        }

        ui.separator();

        // --- Section C: Audio & Shell Appearance ---
        ui.horizontal(|ui| {
            if ui.checkbox(&mut cfg.audio_enabled, "Âm thanh").changed() {
                actions.audio_changed = true;
                actions.config_changed = true;
            }
            ui.add_enabled_ui(cfg.audio_enabled, |ui| {
                if ui
                    .add(egui::Slider::new(&mut cfg.audio_volume, 0.0..=1.0).show_value(false))
                    .changed()
                {
                    actions.audio_changed = true;
                    actions.config_changed = true;
                }
                ui.label(format!("{:.0}%", cfg.audio_volume * 100.0));
            });
        });
        if cfg.audio_enabled && !stats.audio_device_ready {
            ui.label(
                RichText::new(
                    "Chưa tìm thấy loa / tai nghe trên Windows (cắm loa hoặc tai nghe sẽ tự phát).",
                )
                .size(11.0)
                .color(Color32::from_rgb(250, 204, 21)),
            );
        }

        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut cfg.show_sidebar, "Thanh bên (Ctrl+B)")
                .changed()
            {
                actions.layout_changed = true;
                actions.config_changed = true;
            }
            if ui.checkbox(&mut cfg.always_on_top, "Luôn nổi").changed() {
                actions.always_on_top_changed = true;
                actions.config_changed = true;
            }
        });
    }
}

fn sidebar_btn(
    ui: &mut egui::Ui,
    icon: &str,
    active: bool,
    fg_override: Option<Color32>,
) -> egui::Response {
    let fg = fg_override.unwrap_or_else(|| {
        if active {
            Color32::from_rgb(255, 255, 255)
        } else {
            Color32::from_rgb(206, 214, 228)
        }
    });
    let mut btn = egui::Button::new(RichText::new(icon).size(15.0).color(fg))
        .rounding(Rounding::same(9.0));
    if active {
        btn = btn.fill(Color32::from_rgb(37, 99, 235));
    }
    ui.add_sized([32.0, 28.0], btn)
}

#[allow(clippy::too_many_arguments)]
fn draw_hud_pill(
    ctx: &Context,
    id: Id,
    center_top: Pos2,
    max_width: f32,
    dot_color: Color32,
    title: &str,
    subtitle: Option<&str>,
    progress: Option<f32>,
    alpha: f32,
) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let scale_a = |c: Color32| -> Color32 {
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), ((c.a() as f32) * a).round() as u8)
    };

    let bg = scale_a(Color32::from_rgba_unmultiplied(14, 16, 22, 232));
    let border = scale_a(Color32::from_rgba_unmultiplied(255, 255, 255, 30));
    let title_col = scale_a(Color32::from_rgb(244, 247, 252));
    let sub_col = scale_a(Color32::from_rgb(156, 166, 184));
    let dot_col = scale_a(dot_color);
    let shadow_col = scale_a(Color32::from_rgba_unmultiplied(0, 0, 0, 120));
    let rounding = if subtitle.is_some() { 14.0 } else { 99.0 };

    egui::Area::new(id)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(center_top)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::none()
                .fill(bg)
                .stroke(Stroke::new(1.0_f32, border))
                .rounding(Rounding::same(rounding))
                .shadow(egui::epaint::Shadow {
                    offset: Vec2::new(0.0, 6.0),
                    blur: 18.0,
                    spread: 0.0,
                    color: shadow_col,
                })
                .inner_margin(Margin::symmetric(14.0, 8.0))
                .show(ui, |ui| {
                    ui.set_max_width((max_width - 28.0).max(160.0));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::new(7.0, 14.0), Sense::hover());
                            ui.painter()
                                .circle_filled(dot_rect.center(), 3.2, dot_col);

                            ui.label(RichText::new(title).size(12.2).strong().color(title_col));

                            if let Some(p) = progress {
                                let (bar_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(64.0, 14.0), Sense::hover());
                                let track = egui::Rect::from_center_size(
                                    bar_rect.center(),
                                    Vec2::new(64.0, 3.5),
                                );
                                ui.painter().rect_filled(
                                    track,
                                    Rounding::same(2.0),
                                    scale_a(Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
                                );
                                let fill_w = (track.width() * p.clamp(0.0, 1.0)).max(3.5);
                                let fill_rect = egui::Rect::from_min_size(
                                    track.min,
                                    Vec2::new(fill_w, track.height()),
                                );
                                ui.painter().rect_filled(
                                    fill_rect,
                                    Rounding::same(2.0),
                                    scale_a(Color32::from_rgb(241, 245, 249)),
                                );
                            }
                        });

                        if let Some(sub) = subtitle {
                            ui.horizontal(|ui| {
                                ui.add_space(15.0);
                                ui.label(RichText::new(sub).size(11.0).color(sub_col));
                            });
                        }
                    });
                });
        });
}
