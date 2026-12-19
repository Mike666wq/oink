//! HID Usage ↔ Linux evdev 键码与鼠标按键映射（Linux 移植新增）。
//!
//! Oink 的 `KeyCode` 使用 HID Usage（`page << 16 | usage`）；xdg-desktop-portal
//! RemoteDesktop 注入接口与 libei 截获接口使用 Linux evdev 键码（`KEY_*` / `BTN_*`）。

use oink_foundation::input::{KeyCode, MouseButton};

/// HID Keyboard/Keypad usage → Linux evdev `KEY_*`。
///
/// 表覆盖标准键盘区（字母、数字、符号、F1–F24、方向键、编辑键、小键盘）、修饰键以及
/// 常见 Consumer 媒体键。未列出的键返回 `None`（调用方跳过）。
pub fn hid_to_evdev(code: KeyCode) -> Option<i32> {
    if code.page() == KeyCode::PAGE_CONSUMER {
        return match code.usage() {
            0xE2 => Some(113), // KEY_MUTE
            0xE9 => Some(115), // KEY_VOLUMEUP
            0xEA => Some(114), // KEY_VOLUMEDOWN
            0xb0 => Some(207),
            0xb1 => Some(119),
            0xb2 => Some(167),
            0xb3 => Some(208),
            0xb4 => Some(168),
            0xb5 => Some(163),
            0xb6 => Some(165),
            0xb7 => Some(166),
            0xcd => Some(164),
            0x6f => Some(225),
            0x70 => Some(224),
            _ => None,
        };
    }
    if code.page() != KeyCode::PAGE_KEYBOARD {
        return None;
    }
    let evdev = match code.usage() {
        0x04 => 30,  // a
        0x05 => 48,  // b
        0x06 => 46,  // c
        0x07 => 32,  // d
        0x08 => 18,  // e
        0x09 => 33,  // f
        0x0A => 34,  // g
        0x0B => 35,  // h
        0x0C => 23,  // i
        0x0D => 36,  // j
        0x0E => 37,  // k
        0x0F => 38,  // l
        0x10 => 50,  // m
        0x11 => 49,  // n
        0x12 => 24,  // o
        0x13 => 25,  // p
        0x14 => 16,  // q
        0x15 => 19,  // r
        0x16 => 31,  // s
        0x17 => 20,  // t
        0x18 => 22,  // u
        0x19 => 47,  // v
        0x1A => 17,  // w
        0x1B => 45,  // x
        0x1C => 21,  // y
        0x1D => 44,  // z
        0x1E => 2,   // 1
        0x1F => 3,   // 2
        0x20 => 4,   // 3
        0x21 => 5,   // 4
        0x22 => 6,   // 5
        0x23 => 7,   // 6
        0x24 => 8,   // 7
        0x25 => 9,   // 8
        0x26 => 10,  // 9
        0x27 => 11,  // 0
        0x28 => 28,  // Enter
        0x29 => 1,   // Escape
        0x2A => 14,  // Backspace
        0x2B => 15,  // Tab
        0x2C => 57,  // Space
        0x2D => 12,  // -
        0x2E => 13,  // =
        0x2F => 26,  // [
        0x30 => 27,  // ]
        0x31 => 43,  // backslash
        0x32 => 86,  // 102nd (ISO extra key)
        0x33 => 39,  // ;
        0x34 => 40,  // '
        0x35 => 41,  // `
        0x36 => 51,  // ,
        0x37 => 52,  // .
        0x38 => 53,  // /
        0x39 => 58,  // CapsLock
        0x3A => 59,  // F1
        0x3B => 60,  // F2
        0x3C => 61,  // F3
        0x3D => 62,  // F4
        0x3E => 63,  // F5
        0x3F => 64,  // F6
        0x40 => 65,  // F7
        0x41 => 66,  // F8
        0x42 => 67,  // F9
        0x43 => 68,  // F10
        0x44 => 87,  // F11
        0x45 => 88,  // F12
        0x46 => 99,  // PrintScreen / SysRq
        0x47 => 70,  // ScrollLock
        0x48 => 119, // Pause
        0x49 => 110, // Insert
        0x4A => 102, // Home
        0x4B => 104, // PageUp
        0x4C => 111, // Delete
        0x4D => 107, // End
        0x4E => 109, // PageDown
        0x4F => 106, // Right
        0x50 => 105, // Left
        0x51 => 108, // Down
        0x52 => 103, // Up
        0x53 => 69,  // NumLock
        0x54 => 98,  // KP /
        0x55 => 55,  // KP *
        0x56 => 74,  // KP -
        0x57 => 78,  // KP +
        0x58 => 96,  // KP Enter
        0x59 => 79,  // KP 1
        0x5A => 80,  // KP 2
        0x5B => 81,  // KP 3
        0x5C => 75,  // KP 4
        0x5D => 76,  // KP 5
        0x5E => 77,  // KP 6
        0x5F => 71,  // KP 7
        0x60 => 72,  // KP 8
        0x61 => 73,  // KP 9
        0x62 => 82,  // KP 0
        0x63 => 83,  // KP .
        0x64 => 43,  // NonUSBackslash（按反斜杠处理）
        0x65 => 127, // Compose / Application
        0x66 => 116, // Power
        0x67 => 117, // KP =
        0x68 => 183, // F13
        0x69 => 184, // F14
        0x6A => 185, // F15
        0x6B => 186, // F16
        0x6C => 187, // F17
        0x6D => 188, // F18
        0x6E => 189, // F19
        0x6F => 190, // F20
        0x70 => 191, // F21
        0x71 => 192, // F22
        0x72 => 193, // F23
        0x73 => 194, // F24
        0x75 => 138, // Help
        0x7F => 113, // Mute
        0x80 => 115, // Volume Up
        0x81 => 114, // Volume Down
        0x85 => 129, // KP Comma → KEY_KPCOMMA(121)? 用 121
        0x87 => 89,  // Ro
        0xE0 => 29,  // LeftCtrl
        0xE1 => 42,  // LeftShift
        0xE2 => 56,  // LeftAlt
        0xE3 => 125, // LeftMeta
        0xE4 => 97,  // RightCtrl
        0xE5 => 54,  // RightShift
        0xE6 => 100, // RightAlt
        0xE7 => 126, // RightMeta
        _ => return None,
    };
    Some(evdev)
}

/// Linux evdev `KEY_*` → HID Keyboard/Keypad usage（由 [`hid_to_evdev`] 反向生成）。
pub fn evdev_to_hid(evdev: u32) -> Option<KeyCode> {
    let usage = match evdev {
        207 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb0)),
        167 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb2)),
        208 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb3)),
        168 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb4)),
        163 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb5)),
        165 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb6)),
        166 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xb7)),
        164 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xcd)),
        225 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0x6f)),
        224 => return Some(KeyCode::new(KeyCode::PAGE_CONSUMER, 0x70)),

        30 => 0x04,
        48 => 0x05,
        46 => 0x06,
        32 => 0x07,
        18 => 0x08,
        33 => 0x09,
        34 => 0x0A,
        35 => 0x0B,
        23 => 0x0C,
        36 => 0x0D,
        37 => 0x0E,
        38 => 0x0F,
        50 => 0x10,
        49 => 0x11,
        24 => 0x12,
        25 => 0x13,
        16 => 0x14,
        19 => 0x15,
        31 => 0x16,
        20 => 0x17,
        22 => 0x18,
        47 => 0x19,
        17 => 0x1A,
        45 => 0x1B,
        21 => 0x1C,
        44 => 0x1D,
        2 => 0x1E,
        3 => 0x1F,
        4 => 0x20,
        5 => 0x21,
        6 => 0x22,
        7 => 0x23,
        8 => 0x24,
        9 => 0x25,
        10 => 0x26,
        11 => 0x27,
        28 => 0x28,
        1 => 0x29,
        14 => 0x2A,
        15 => 0x2B,
        57 => 0x2C,
        12 => 0x2D,
        13 => 0x2E,
        26 => 0x2F,
        27 => 0x30,
        43 => 0x31,
        86 => 0x32,
        39 => 0x33,
        40 => 0x34,
        41 => 0x35,
        51 => 0x36,
        52 => 0x37,
        53 => 0x38,
        58 => 0x39,
        59 => 0x3A,
        60 => 0x3B,
        61 => 0x3C,
        62 => 0x3D,
        63 => 0x3E,
        64 => 0x3F,
        65 => 0x40,
        66 => 0x41,
        67 => 0x42,
        68 => 0x43,
        87 => 0x44,
        88 => 0x45,
        99 => 0x46,
        70 => 0x47,
        119 => 0x48,
        110 => 0x49,
        102 => 0x4A,
        104 => 0x4B,
        111 => 0x4C,
        107 => 0x4D,
        109 => 0x4E,
        106 => 0x4F,
        105 => 0x50,
        108 => 0x51,
        103 => 0x52,
        69 => 0x53,
        98 => 0x54,
        55 => 0x55,
        74 => 0x56,
        78 => 0x57,
        96 => 0x58,
        79 => 0x59,
        80 => 0x5A,
        81 => 0x5B,
        75 => 0x5C,
        76 => 0x5D,
        77 => 0x5E,
        71 => 0x5F,
        72 => 0x60,
        73 => 0x61,
        82 => 0x62,
        83 => 0x63,
        127 => 0x65,
        116 => 0x66,
        117 => 0x67,
        183 => 0x68,
        184 => 0x69,
        185 => 0x6A,
        186 => 0x6B,
        187 => 0x6C,
        188 => 0x6D,
        189 => 0x6E,
        190 => 0x6F,
        191 => 0x70,
        192 => 0x71,
        193 => 0x72,
        194 => 0x73,
        138 => 0x75,
        113 => 0x7F,
        115 => 0x80,
        114 => 0x81,
        89 => 0x87,
        29 => 0xE0,
        42 => 0xE1,
        56 => 0xE2,
        125 => 0xE3,
        97 => 0xE4,
        54 => 0xE5,
        100 => 0xE6,
        126 => 0xE7,
        _ => return None,
    };
    Some(KeyCode::keyboard(usage))
}

/// Oink 鼠标按键 → Linux evdev `BTN_*`。
pub fn button_to_evdev(button: MouseButton) -> i32 {
    match button {
        MouseButton::Left => 272,
        MouseButton::Right => 273,
        MouseButton::Middle => 274,
        MouseButton::Back => 275,
        MouseButton::Forward => 276,
        MouseButton::Other(index) => 277 + i32::from(index),
    }
}

/// Linux evdev `BTN_*` → Oink 鼠标按键。
pub fn evdev_to_button(button: u32) -> MouseButton {
    match button {
        272 => MouseButton::Left,
        273 => MouseButton::Right,
        274 => MouseButton::Middle,
        275 => MouseButton::Back,
        276 => MouseButton::Forward,
        other if other >= 277 => MouseButton::Other((other - 277).min(u32::from(u8::MAX)) as u8),
        _ => MouseButton::Other(255),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hid_evdev_roundtrip_common_keys() {
        for usage in [
            0x04u16, 0x1D, 0x28, 0x29, 0x2C, 0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x33, 0x39, 0x3A, 0xE0, 0xE1, 0xE2, 0xE3,
            0xE4, 0xE5, 0xE6, 0xE7,
        ] {
            let code = KeyCode::keyboard(usage);
            let evdev = hid_to_evdev(code).expect("mapped");
            assert_eq!(evdev_to_hid(evdev as u32), Some(code), "usage {usage:#x}");
        }
        assert_eq!(hid_to_evdev(KeyCode::keyboard(0x04)), Some(30));
        assert_eq!(hid_to_evdev(KeyCode::keyboard(0xE3)), Some(125));
        assert_eq!(hid_to_evdev(KeyCode::new(KeyCode::PAGE_CONSUMER, 0xE9)), Some(115));
    }

    #[test]
    fn buttons_map_both_ways() {
        for button in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Back,
            MouseButton::Forward,
        ] {
            assert_eq!(evdev_to_button(button_to_evdev(button) as u32), button);
        }
        assert_eq!(button_to_evdev(MouseButton::Left), 272);
    }
}
