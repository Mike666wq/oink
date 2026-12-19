//! Private portal only. Never fall back to a desktop selection.
#![cfg(target_os = "linux")]

use oink_clipboard::{ClipData, Sensitivity, platform_backend};
use oink_linux::{bus::Bus, portal::Portal};
use std::time::{Duration, Instant};

#[test]
#[ignore = "run via crates/oink-input/tests/portal/mock.py"]
fn private_clipboard_formats() {
    let expected = std::env::var("OINK_TEST_BUS_OWNER").expect("private fixture required");
    Bus::connect()
        .unwrap()
        .call(move |conn| {
            let daemon = conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", Duration::from_secs(1));
            for name in [
                "org.oink.PrivateFixture",
                "org.freedesktop.portal.Desktop",
                "org.gnome.ScreenSaver",
            ] {
                let (owner,): (String,) = daemon
                    .method_call("org.freedesktop.DBus", "GetNameOwner", (name,))
                    .unwrap();
                assert_eq!(owner, expected);
            }
        })
        .unwrap();
    let portal = Portal::global();
    let start = Instant::now();
    while !portal.clipboard_ready() || portal.selection_mimes().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", portal.status());
        std::thread::sleep(Duration::from_millis(5));
    }
    let clipboard = platform_backend().unwrap();
    let snapshot = clipboard.read().unwrap();
    assert_eq!(snapshot.items.len(), 5);
    assert_eq!(snapshot.items[0], ClipData::Text("中文 fixture".into()));
    assert_eq!(snapshot.items[1], ClipData::Html("<b>abc</b>".into()));
    assert_eq!(snapshot.items[2], ClipData::Rtf(br"{\rtf1 test}".to_vec()));
    assert!(matches!(&snapshot.items[3], ClipData::Png(png) if png.starts_with(b"\x89PNG\r\n\x1a\n")));
    let ClipData::Files(files) = &snapshot.items[4] else {
        panic!()
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "文件 a.txt");
    assert_eq!(files[0].size, 3);
    clipboard.write(&snapshot.items, Sensitivity::Normal).unwrap();
    while portal.is_ready() {
        assert!(start.elapsed() < Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(clipboard.read().is_err());
    assert!(clipboard.write(&snapshot.items, Sensitivity::Normal).is_err());
}
