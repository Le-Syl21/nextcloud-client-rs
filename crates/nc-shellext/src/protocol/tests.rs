// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn requests_round_trip() {
    let r = custom_states_request(r"C:\Users\u\Nextcloud\A\a.txt");
    assert_eq!(
        parse_request(&r),
        Some(ShellRequest::CustomStates {
            path: "C:/Users/u/Nextcloud/A/a.txt".into()
        })
    );
    let r = thumbnail_request(r"C:\N\photo.jpg", 256, 256);
    assert_eq!(
        parse_request(&r),
        Some(ShellRequest::Thumbnail {
            path: "C:/N/photo.jpg".into(),
            width: 256,
            height: 256
        })
    );
    let v: Value = serde_json::from_slice(&r).unwrap();
    assert_eq!(v["version"], "2.0");
}

#[test]
fn invalid_requests_get_an_empty_reply() {
    // another version, no path, no size (testRequestThumbnails #3: an
    // empty size)
    assert_eq!(
        parse_request(br#"{"version":"1.0","customStateProviderRequest":{"filePath":"x"}}"#),
        None
    );
    assert_eq!(
        parse_request(br#"{"version":"2.0","customStateProviderRequest":{}}"#),
        None
    );
    assert_eq!(
        parse_request(
            br#"{"version":"2.0","thumbnailProviderRequest":{"filePath":"x","fileSize":{}}}"#
        ),
        None
    );
    assert_eq!(parse_request(br#"{"version":"2.0","other":{}}"#), None);
    assert_eq!(parse_request(b"not json"), None);
    assert!(parse_custom_states(&empty_reply()).is_empty());
    assert!(parse_thumbnail(&empty_reply()).is_empty());
}

#[test]
fn replies_round_trip() {
    assert_eq!(
        parse_custom_states(&custom_states_reply(true, true)),
        [STATE_LOCKED, STATE_SHARED]
    );
    assert_eq!(
        parse_custom_states(&custom_states_reply(false, true)),
        [STATE_SHARED]
    );
    assert!(parse_custom_states(&custom_states_reply(false, false)).is_empty());
    assert_eq!(parse_thumbnail(&thumbnail_reply(b"\x89PNG")), b"\x89PNG");
    // a reply of another version is ignored
    assert!(
        parse_custom_states(br#"{"version":"1.0","customStateData":{"states":[0]}}"#).is_empty()
    );
}

#[test]
fn item_path_filter_and_names() {
    assert!(is_item_path_valid(r"C:\N\a.txt"));
    assert!(!is_item_path_valid(r"C:\N\.sync_abc.db"));
    assert!(!is_item_path_valid(r"C:\N\.owncloudsync.log"));
    assert!(!is_item_path_valid(""));
    assert_eq!(
        server_name("nc-client", "bob"),
        "nc-client-bob:VfsShellExtensionsServer"
    );
    assert_eq!(
        pipe_path("nc-client", "bob"),
        r"\\.\pipe\nc-client-bob:VfsShellExtensionsServer"
    );
    assert!(is_complete(&custom_states_request("x")));
    assert!(!is_complete(&custom_states_request("x")[..10]));
}

#[test]
fn exchange_writes_then_reads_to_the_end() {
    struct Duplex(Vec<u8>, std::io::Cursor<Vec<u8>>);
    impl std::io::Read for Duplex {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.1.read(b)
        }
    }
    impl std::io::Write for Duplex {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut d = Duplex(
        Vec::new(),
        std::io::Cursor::new(custom_states_reply(true, false)),
    );
    let reply = exchange(&mut d, &custom_states_request("p")).unwrap();
    assert_eq!(d.0, custom_states_request("p"));
    assert_eq!(parse_custom_states(&reply), [STATE_LOCKED]);
}
