use winit::keyboard::{KeyCode, ModifiersState};

// Standard USB/BLE HID Keyboard Modifier bits
pub const MOD_LCTRL: u8 = 0x01;
pub const MOD_LSHIFT: u8 = 0x02;
pub const MOD_LALT: u8 = 0x04;
pub const MOD_LGUI: u8 = 0x08; // Apple Command (⌘) key on iPadOS / iOS!

/// Converts `winit` modifiers into BLE HID modifier byte.
/// Maps Windows `Alt` or `Super` to Apple `Command (⌘)` when desired, and `Ctrl` to `Ctrl` (or `Command` for shortcuts).
pub fn modifiers_to_hid(mods: ModifiersState) -> u8 {
    let mut out = 0u8;
    if mods.control_key() {
        out |= MOD_LCTRL;
    }
    if mods.shift_key() {
        out |= MOD_LSHIFT;
    }
    if mods.alt_key() {
        out |= MOD_LALT;
    }
    if mods.super_key() {
        out |= MOD_LGUI;
    }
    out
}

/// Maps physical `winit::keyboard::KeyCode` to standard USB/BLE HID Keyboard Usage ID (Page 0x07).
pub fn keycode_to_hid_usage(code: KeyCode) -> Option<u8> {
    let usage = match code {
        KeyCode::KeyA => 0x04,
        KeyCode::KeyB => 0x05,
        KeyCode::KeyC => 0x06,
        KeyCode::KeyD => 0x07,
        KeyCode::KeyE => 0x08,
        KeyCode::KeyF => 0x09,
        KeyCode::KeyG => 0x0A,
        KeyCode::KeyH => 0x0B,
        KeyCode::KeyI => 0x0C,
        KeyCode::KeyJ => 0x0D,
        KeyCode::KeyK => 0x0E,
        KeyCode::KeyL => 0x0F,
        KeyCode::KeyM => 0x10,
        KeyCode::KeyN => 0x11,
        KeyCode::KeyO => 0x12,
        KeyCode::KeyP => 0x13,
        KeyCode::KeyQ => 0x14,
        KeyCode::KeyR => 0x15,
        KeyCode::KeyS => 0x16,
        KeyCode::KeyT => 0x17,
        KeyCode::KeyU => 0x18,
        KeyCode::KeyV => 0x19,
        KeyCode::KeyW => 0x1A,
        KeyCode::KeyX => 0x1B,
        KeyCode::KeyY => 0x1C,
        KeyCode::KeyZ => 0x1D,

        KeyCode::Digit1 => 0x1E,
        KeyCode::Digit2 => 0x1F,
        KeyCode::Digit3 => 0x20,
        KeyCode::Digit4 => 0x21,
        KeyCode::Digit5 => 0x22,
        KeyCode::Digit6 => 0x23,
        KeyCode::Digit7 => 0x24,
        KeyCode::Digit8 => 0x25,
        KeyCode::Digit9 => 0x26,
        KeyCode::Digit0 => 0x27,

        KeyCode::Enter | KeyCode::NumpadEnter => 0x28,
        KeyCode::Escape => 0x29,
        KeyCode::Backspace => 0x2A,
        KeyCode::Tab => 0x2B,
        KeyCode::Space => 0x2C,
        KeyCode::Minus => 0x2D,
        KeyCode::Equal => 0x2E,
        KeyCode::BracketLeft => 0x2F,
        KeyCode::BracketRight => 0x30,
        KeyCode::Backslash => 0x31,
        KeyCode::Semicolon => 0x33,
        KeyCode::Quote => 0x34,
        KeyCode::Backquote => 0x35,
        KeyCode::Comma => 0x36,
        KeyCode::Period => 0x37,
        KeyCode::Slash => 0x38,
        KeyCode::CapsLock => 0x39,

        KeyCode::ArrowRight => 0x4F,
        KeyCode::ArrowLeft => 0x50,
        KeyCode::ArrowDown => 0x51,
        KeyCode::ArrowUp => 0x52,
        KeyCode::Delete => 0x4C,
        KeyCode::Home => 0x4A,
        KeyCode::End => 0x4D,
        KeyCode::PageUp => 0x4B,
        KeyCode::PageDown => 0x4E,
        _ => return None,
    };
    Some(usage)
}
