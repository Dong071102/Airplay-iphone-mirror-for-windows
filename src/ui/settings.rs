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
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub connected: bool,
    pub video_width: u32,
    pub video_height: u32,
    pub fps: f32,
    pub ble_advertising: bool,
    pub ble_clients: usize,
    pub ble_device_names: String,
    pub cursor_captured: bool,
    pub is_fullscreen: bool,
    pub control_toast: Option<String>,
}

pub struct SettingsUi {
    pub open: bool,
    draft_name: String,
    resolution_notice: bool,
}

impl SettingsUi {
    pub fn new(initial_name: &str) -> Self {
        Self {
            open: false,
            draft_name: initial_name.to_string(),
            resolution_notice: false,
        }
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
            return self.open || stats.cursor_captured || stats.control_toast.is_some();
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

        // 2. Subtle control-mode pill when cursor is locked (constrained strictly inside device screen!)
        if stats.cursor_captured {
            let anchor_pos = if stats.is_fullscreen {
                Pos2::new(16.0, 16.0)
            } else {
                Pos2::new(shell.screen_rect[0] + 10.0, shell.screen_rect[1] + 10.0)
            };
            let max_badge_w = if stats.is_fullscreen {
                540.0
            } else {
                (shell.screen_rect[2] - 20.0).max(180.0)
            };
            let target_dev = if stats.ble_device_names.is_empty() {
                "Bluetooth HID"
            } else {
                stats.ble_device_names.as_str()
            };
            let is_iphone = matches!(
                shell.profile,
                DeviceProfile::IphonePortrait | DeviceProfile::IphoneLandscape
            );
            let badge_label = if is_iphone {
                format!("● Đang điều khiển [{target_dev}] · Esc thoát · F2 phím ảo")
            } else {
                format!("● Đang điều khiển [{target_dev}] · Ctrl+G / Esc thoát · F2 phím ảo")
            };
            egui::Area::new(Id::new("capture_badge"))
                .fixed_pos(anchor_pos)
                .show(ctx, |ui| {
                    Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 224))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(59, 130, 246)))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(Margin::symmetric(10.0, 5.0))
                        .show(ui, |ui| {
                            ui.set_max_width(max_badge_w - 22.0);
                            ui.label(
                                RichText::new(badge_label)
                                    .size(11.0)
                                    .color(Color32::from_rgb(147, 197, 253)),
                            );
                        });
                });
        } else if let Some(toast_msg) = &stats.control_toast {
            let anchor_pos = if stats.is_fullscreen {
                Pos2::new(16.0, 16.0)
            } else {
                Pos2::new(shell.screen_rect[0] + 10.0, shell.screen_rect[1] + 12.0)
            };
            let max_toast_w = if stats.is_fullscreen {
                520.0
            } else {
                (shell.screen_rect[2] - 20.0).max(240.0)
            };
            egui::Area::new(Id::new("control_toast_badge"))
                .fixed_pos(anchor_pos)
                .show(ctx, |ui| {
                    Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(28, 22, 14, 238))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(245, 158, 11)))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(Margin::symmetric(12.0, 7.0))
                        .show(ui, |ui| {
                            ui.set_max_width(max_toast_w);
                            ui.label(
                                RichText::new(toast_msg)
                                    .size(11.5)
                                    .color(Color32::from_rgb(253, 224, 71)),
                            );
                        });
                });
        }

        // 3. Detached Floating Right Action Bar (outside the device bezel over transparent desktop!)
        if cfg.show_sidebar && !stats.is_fullscreen {
            self.draw_detached_sidebar(ctx, cfg, stats, shell, &mut actions);
        }

        // 4. Detached Settings Drawer (opens beside the right bar; or top-right in Fullscreen)
        if self.open {
            if stats.is_fullscreen {
                egui::Window::new("Cài đặt AirPlay & Điều khiển")
                    .anchor(Align2::RIGHT_TOP, Vec2::new(-18.0, 18.0))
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
        egui::Area::new(Id::new("detached_right_sidebar"))
            .fixed_pos(Pos2::new(shell.sidebar_x, shell.chassis_rect[1] + 8.0))
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(18, 21, 28, 240))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 68)))
                    .rounding(Rounding::same(14.0))
                    .inner_margin(Margin::symmetric(5.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(36.0);
                        ui.vertical_centered(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;

                            // Drag grip handle at top of bar
                            let grip = ui
                                .add_sized([32.0, 20.0], egui::Button::new("⠿").frame(false))
                                .on_hover_text("Giữ kéo để di chuyển cửa sổ (hoặc kéo trực tiếp màn hình/viền máy)");
                            if grip.drag_started() {
                                actions.start_window_drag = true;
                            }

                            if sidebar_btn(ui, "✕", false, Some(Color32::from_rgb(248, 113, 113)))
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

                            if sidebar_btn(ui, "+", false, None)
                                .on_hover_text("Phóng to khung máy (Ctrl + =)")
                                .clicked()
                            {
                                cfg.window_scale = (cfg.window_scale + 0.10).clamp(0.60, 1.40);
                                actions.layout_changed = true;
                                actions.config_changed = true;
                            }
                            if sidebar_btn(ui, "−", false, None)
                                .on_hover_text("Thu nhỏ khung máy (Ctrl + -)")
                                .clicked()
                            {
                                cfg.window_scale = (cfg.window_scale - 0.10).clamp(0.60, 1.40);
                                actions.layout_changed = true;
                                actions.config_changed = true;
                            }

                            if sidebar_btn(ui, "⛶", false, None)
                                .on_hover_text("Toàn màn hình (F11)")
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
        ui.label(
            RichText::new("Điều khiển Bluetooth HID")
                .size(12.8)
                .strong()
                .color(Color32::from_rgb(220, 228, 242)),
        );
        if stats.ble_clients > 0 {
            let dev = if stats.ble_device_names.is_empty() {
                "Thiết bị Apple"
            } else {
                stats.ble_device_names.as_str()
            };
            ui.label(
                RichText::new(format!(
                    "● Đang kết nối Bluetooth HID với: {dev}\nNhấn Ctrl+G (hoặc nút 🖱) để điều khiển · Esc thoát · F2 hiện/ẩn phím ảo."
                ))
                .size(11.5)
                .color(Color32::from_rgb(74, 222, 128)),
            );
        } else if stats.ble_advertising {
            ui.label(
                RichText::new(
                    "○ Dùng kết nối Bluetooth gốc của Windows (không tạo thêm Bluetooth phụ): vào Cài đặt Bluetooth Windows → Thêm thiết bị → chọn iPad/iPhone.",
                )
                .size(11.5)
                .color(Color32::from_rgb(154, 165, 184)),
            );
        } else {
            ui.label(
                RichText::new("Bluetooth HID chưa khả dụng.")
                    .size(11.5)
                    .color(Color32::from_rgb(248, 113, 113)),
            );
        }

        if ui.button("⚙ Mở Cài đặt Bluetooth gốc Windows").clicked() {
            actions.open_windows_bluetooth = true;
        }

        ui.horizontal(|ui| {
            ui.label("Tốc độ chuột");
            if ui
                .add(egui::Slider::new(&mut cfg.mouse_sensitivity, 0.3..=3.0).show_value(false))
                .changed()
            {
                actions.config_changed = true;
            }
            ui.label(format!("{:.1}×", cfg.mouse_sensitivity));
            if ui
                .checkbox(&mut cfg.natural_scroll, "Cuộn tự nhiên")
                .changed()
            {
                actions.config_changed = true;
            }
        });

        ui.separator();

        // --- Section B: AirPlay Device & Video Quality ---
        ui.label(
            RichText::new("Thiết bị & Hình ảnh (NVDEC)")
                .size(12.8)
                .strong()
                .color(Color32::from_rgb(220, 228, 242)),
        );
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
