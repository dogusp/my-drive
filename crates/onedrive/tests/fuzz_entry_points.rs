//! The fuzz targets' entry points (`fuzz/`) under `proptest`, so `cargo test` exercises them too.

use my_drive_onedrive::fuzzing::{PORT, STATE, microsoft_json, redirect_request};
use proptest::prelude::*;

#[test]
fn the_redirect_parser_accepts_the_real_thing() {
    let head = format!("GET /?code=abc&state={STATE} HTTP/1.1\r\nHost: localhost:{PORT}");
    assert!(redirect_request(head.as_bytes()));
    assert!(!redirect_request(b"GET / HTTP/1.1\r\nHost: localhost:1"));
}

proptest! {
    #[test]
    fn the_redirect_parser_never_panics(head in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = redirect_request(&head);
    }

    #[test]
    fn the_json_parsers_never_panic(body in proptest::collection::vec(any::<u8>(), 0..2048)) {
        microsoft_json(&body);
    }

    #[test]
    fn the_json_parsers_never_panic_on_json(
        keys in proptest::collection::vec("[a-z_]{1,20}", 0..8),
        values in proptest::collection::vec(prop_oneof![
            Just("null".to_owned()),
            any::<i64>().prop_map(|n| n.to_string()),
            "[ -~]{0,40}".prop_map(|s| serde_json::to_string(&s).unwrap()),
        ], 0..8),
    ) {
        let fields: Vec<String> = keys
            .iter()
            .zip(values.iter())
            .map(|(key, value)| format!("\"{key}\":{value}"))
            .collect();
        microsoft_json(format!("{{{}}}", fields.join(",")).as_bytes());
    }
}
