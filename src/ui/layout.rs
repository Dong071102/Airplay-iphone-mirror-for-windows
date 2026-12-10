/// Automatic Apple hardware silhouette detected from the live AirPlay stream aspect ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProfile {
    IdleStandby,
    IphonePortrait,
    IphoneLandscape,
    IpadPortrait,
    IpadLandscape,
}

impl DeviceProfile {
    pub fn from_video_size(width: u32, height: u32) -> Self {
        if width == 0 || height == 0 {
            return Self::IdleStandby;
        }
        let aspect = (width as f32) / (height as f32);
        if aspect < 0.65 {
            Self::IphonePortrait
        } else if aspect > 1.85 {
            Self::IphoneLandscape
        } else if aspect < 0.92 {
            Self::IpadPortrait
        } else {
            Self::IpadLandscape
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::IdleStandby => "Standby",
            Self::IphonePortrait => "iPhone",
            Self::IphoneLandscape => "iPhone (Ngang)",
            Self::IpadPortrait => "iPad (Dọc)",
            Self::IpadLandscape => "iPad",
        }
    }
}

/// Complete logical-point geometry for the floating Apple device frame + detached right bar + drawer.
#[derive(Debug, Clone, Copy)]
pub struct DeviceShellLayout {
    pub profile: DeviceProfile,
    /// Outer margin reserved for soft GPU ambient drop shadow (logical pts)
    pub shadow_pad: f32,
    /// Anodized titanium/aluminum outer rim thickness (logical pts)
    pub rim_thickness: f32,
    /// Obsidian glass bezel thickness around screen (logical pts)
    pub bezel_thickness: f32,
    /// Inner OLED/Liquid Retina screen corner radius (logical pts)
    pub screen_radius: f32,
    /// Top-left & size of the outer hardware chassis `[x, y, w, h]` (logical pts)
    pub chassis_rect: [f32; 4],
    /// Top-left & size of the active video screen `[x, y, w, h]` (logical pts)
    pub screen_rect: [f32; 4],
    /// X coordinate where the detached right action bar starts (logical pts)
    pub sidebar_x: f32,
    /// X coordinate where the optional settings drawer starts (logical pts)
    pub drawer_x: f32,
    /// Total transparent window logical size `(width, height)`
    pub window_logical_size: (f32, f32),
}

impl DeviceShellLayout {
    pub fn compute(
        video_w: u32,
        video_h: u32,
        scale: f32,
        show_sidebar: bool,
        settings_open: bool,
    ) -> Self {
        let profile = DeviceProfile::from_video_size(video_w, video_h);
        let s = scale.clamp(0.60, 1.40);
        let aspect = if video_w > 0 && video_h > 0 {
            (video_w as f32) / (video_h as f32)
        } else {
            0.68
        };

        let (screen_w, screen_h, screen_radius, bezel_thickness) = match profile {
            DeviceProfile::IdleStandby => (356.0, 510.0, 38.0, 10.0),
            DeviceProfile::IphonePortrait => {
                let h = 735.0 * s;
                (h * aspect, h, 44.0 * s, 10.5 * s)
            }
            DeviceProfile::IphoneLandscape => {
                let w = 780.0 * s;
                (w, w / aspect, 42.0 * s, 10.5 * s)
            }
            DeviceProfile::IpadPortrait => {
                let h = 770.0 * s;
                (h * aspect, h, 22.0 * s, 13.0 * s)
            }
            DeviceProfile::IpadLandscape => {
                let w = 940.0 * s;
                (w, w / aspect, 22.0 * s, 13.0 * s)
            }
        };

        let rim_thickness = (2.0 * s).max(1.5);
        let shadow_pad = 12.0;
        let total_border = bezel_thickness + rim_thickness;

        let chassis_w = (screen_w + 2.0 * total_border).round();
        let chassis_h = (screen_h + 2.0 * total_border).round();
        let chassis_x = shadow_pad;
        let chassis_y = shadow_pad;

        let screen_x = chassis_x + total_border;
        let screen_y = chassis_y + total_border;

        let sidebar_gap = 10.0;
        let sidebar_w = 46.0;
        let drawer_gap = 10.0;
        let drawer_w = 352.0;

        let sidebar_x = chassis_x + chassis_w + sidebar_gap;
        let drawer_x = if show_sidebar {
            sidebar_x + sidebar_w + drawer_gap
        } else {
            sidebar_x
        };

        let mut total_w = chassis_x + chassis_w + shadow_pad;
        if show_sidebar {
            total_w = sidebar_x + sidebar_w + shadow_pad;
        }
        if settings_open {
            total_w = drawer_x + drawer_w + shadow_pad;
        }

        let mut total_h = chassis_y + chassis_h + shadow_pad;
        if show_sidebar {
            total_h = total_h.max(465.0);
        }
        if settings_open {
            total_h = total_h.max(545.0);
        }

        Self {
            profile,
            shadow_pad,
            rim_thickness,
            bezel_thickness,
            screen_radius,
            chassis_rect: [chassis_x, chassis_y, chassis_w, chassis_h],
            screen_rect: [screen_x, screen_y, screen_w.round(), screen_h.round()],
            sidebar_x,
            drawer_x,
            window_logical_size: (total_w.ceil(), total_h.ceil()),
        }
    }

    /// Center of the opaque OLED/Liquid Retina screen in logical points `(cx, cy)`.
    pub fn screen_center_logical(&self) -> (f32, f32) {
        let [sx, sy, sw, sh] = self.screen_rect;
        (sx + sw * 0.5, sy + sh * 0.5)
    }

    /// Returns true if `(px, py)` in logical points lies anywhere on the hardware chassis (including bezel).
    pub fn is_inside_chassis(&self, px: f32, py: f32) -> bool {
        let [cx, cy, cw, ch] = self.chassis_rect;
        px >= cx && px <= cx + cw && py >= cy && py <= cy + ch
    }

    /// Returns true if `(px, py)` in logical points lies on the Titanium/Obsidian hardware bezel
    /// (with a 6pt inner edge margin so double-clicking the thin border is effortless).
    pub fn is_on_bezel(&self, px: f32, py: f32) -> bool {
        if !self.is_inside_chassis(px, py) {
            return false;
        }
        let [sx, sy, sw, sh] = self.screen_rect;
        let pad = 6.0_f32.min(sw * 0.1).min(sh * 0.1);
        !(px >= sx + pad && px <= sx + sw - pad && py >= sy + pad && py <= sy + sh - pad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_iphone_and_ipad_profiles_accurately() {
        assert_eq!(DeviceProfile::from_video_size(0, 0), DeviceProfile::IdleStandby);
        assert_eq!(
            DeviceProfile::from_video_size(886, 1920),
            DeviceProfile::IphonePortrait
        );
        assert_eq!(
            DeviceProfile::from_video_size(1920, 886),
            DeviceProfile::IphoneLandscape
        );
        assert_eq!(
            DeviceProfile::from_video_size(1668, 2420),
            DeviceProfile::IpadPortrait
        );
        assert_eq!(
            DeviceProfile::from_video_size(2420, 1668),
            DeviceProfile::IpadLandscape
        );
    }
}
