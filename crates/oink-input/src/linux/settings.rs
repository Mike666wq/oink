//! Read the GNOME user settings on the ordinary preference observer, never in
//! a native event callback. Missing schemas keep each field's own default.
use crate::FeelProfile;

fn settings(schema: &str) -> String {
    std::process::Command::new("/usr/bin/gsettings")
        .args(["list-recursively", schema])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .unwrap_or_default()
}

fn value<'a>(settings: &'a str, key: &str) -> Option<&'a str> {
    settings.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        fields.next()?;
        if fields.next()? != key {
            return None;
        }
        fields.next_back()
    })
}

pub(super) fn feel_profile() -> FeelProfile {
    let keyboard = settings("org.gnome.desktop.peripherals.keyboard");
    let mouse = settings("org.gnome.desktop.peripherals.mouse");
    let touchpad = settings("org.gnome.desktop.peripherals.touchpad");
    let number = |key| {
        value(&keyboard, key)
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|n| *n > 0)
    };
    FeelProfile {
        key_repeat_delay_ms: number("delay").unwrap_or(500),
        key_repeat_interval_ms: number("repeat-interval").unwrap_or(33),
        wheel_lines_per_notch: Some(3.0),
        natural_scroll_mouse: value(&mouse, "natural-scroll") == Some("true"),
        natural_scroll_touchpad: value(&touchpad, "natural-scroll") == Some("true"),
    }
}

#[test]
fn settings_accept_typed_values() {
    let text = "schema repeat-interval uint32 30\nschema natural-scroll true\n";
    assert_eq!(value(text, "repeat-interval"), Some("30"));
    assert_eq!(value(text, "natural-scroll"), Some("true"));
    assert_eq!(value(text, "repeat"), None);
}
