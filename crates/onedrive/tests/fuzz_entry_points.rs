//! The fuzz targets' entry points (`fuzz/`) under `proptest`, so `cargo test` exercises them too.

use my_drive_onedrive::fuzzing::{
    PORT, STATE, download_answers, microsoft_json, redirect_request, upload_answers,
};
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

proptest! {
    #[test]
    fn the_download_parsers_keep_their_rules(body in proptest::collection::vec(any::<u8>(), 0..512)) {
        download_answers(&body);
    }

    #[test]
    fn the_download_parsers_keep_their_rules_on_near_answers(
        text in prop_oneof![
            "(bytes|Bytes) [0-9*]{1,20}-?[0-9]{0,20}/[0-9*]{0,20}",
            "https?://[a-z0-9.@:\\[\\]-]{0,30}/[!-~]{0,10}",
            "(W/)?\"[!-~]{0,20}\"?",
        ],
    ) {
        download_answers(text.as_bytes());
    }
}

proptest! {
    #[test]
    fn the_upload_parsers_keep_their_rules(body in proptest::collection::vec(any::<u8>(), 0..512)) {
        upload_answers(&body);
    }

    #[test]
    fn the_upload_parsers_keep_their_rules_on_near_answers(
        text in prop_oneof![
            r#"\{"nextExpectedRanges":\["[0-9]{0,25}-[0-9]{0,5}"\]\}"#,
            r#"\{"uploadUrl":"https://[a-z@.:]{0,9}(1drv|sharepoint)\.com[!#-\[\]-~]{0,9}"\}"#,
            "https://[a-z@.:\\\\]{0,9}(1drv|onedrive)\\.com[!-~]{0,9}",
        ],
    ) {
        upload_answers(text.as_bytes());
    }
}

mod drive_items {
    use my_drive_onedrive::fuzzing::drive_items;
    use proptest::prelude::*;

    #[test]
    fn the_fixtures_hold_what_the_parser_guarantees() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let text = std::fs::read_to_string(&path)
                    .unwrap()
                    .replace("__GRAPH__", "https://graph.microsoft.com/v1.0/");
                drive_items(text.as_bytes());
            }
        }
    }

    /// The fuzz target's seeds are the delta and children fixtures with their links on Graph.
    #[test]
    fn the_fuzz_seeds_are_the_fixtures() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut seeds = Vec::new();
        for entry in std::fs::read_dir(root.join("fuzz/seeds/drive_items")).unwrap() {
            seeds.push(entry.unwrap().file_name().into_string().unwrap());
        }
        seeds.sort();
        let mut fixtures = Vec::new();
        for entry in std::fs::read_dir(root.join("tests/fixtures")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            if (name.starts_with("delta-") || name.starts_with("children-"))
                && path
                    .extension()
                    .is_some_and(|extension| extension == "json")
            {
                fixtures.push(name);
            }
        }
        fixtures.sort();
        assert_eq!(seeds, fixtures);
        for name in &fixtures {
            let fixture = std::fs::read_to_string(root.join("tests/fixtures").join(name))
                .unwrap()
                .replace("__GRAPH__", "https://graph.microsoft.com/v1.0/");
            let seed =
                std::fs::read_to_string(root.join("fuzz/seeds/drive_items").join(name)).unwrap();
            assert_eq!(
                seed, fixture,
                "{name}: regenerate the seed from the fixture"
            );
        }
    }

    /// One item of a shape near Graph's: each field present, missing, `null` or of another
    /// type.
    fn item() -> impl Strategy<Value = String> {
        let value = prop_oneof![
            Just("null".to_owned()),
            Just("{}".to_owned()),
            Just("[]".to_owned()),
            any::<i64>().prop_map(|n| n.to_string()),
            "[ -~]{0,12}".prop_map(|s| serde_json::Value::String(s).to_string()),
            Just(r#""A1B2C3D4E5F6A7B!101""#.to_owned()),
            Just(r#""0a1b2c3d4e5f6a7b""#.to_owned()),
            Just(r#"{"id":"A1B2C3D4E5F6A7B!101","driveId":"A1B2C3D4E5F6A7B"}"#.to_owned()),
            Just(r#"{"hashes":{"quickXorHash":"AAAAAAAAAAAAAAAAAAAAAAAAAAA="}}"#.to_owned()),
        ];
        let field = prop_oneof![
            Just("id"),
            Just("name"),
            Just("size"),
            Just("eTag"),
            Just("cTag"),
            Just("root"),
            Just("deleted"),
            Just("folder"),
            Just("file"),
            Just("package"),
            Just("remoteItem"),
            Just("parentReference"),
            Just("fileSystemInfo"),
            Just("lastModifiedDateTime"),
        ];
        proptest::collection::vec((field, value), 0..10).prop_map(|fields| {
            let fields: Vec<String> = fields
                .iter()
                .map(|(key, value)| format!("\"{key}\":{value}"))
                .collect();
            format!("{{{}}}", fields.join(","))
        })
    }

    proptest! {
        #[test]
        fn the_drive_item_parsers_never_panic(body in proptest::collection::vec(any::<u8>(), 0..2048)) {
            drive_items(&body);
        }

        #[test]
        fn the_drive_item_parsers_never_panic_on_pages(
            items in proptest::collection::vec(item(), 0..6),
            link in prop_oneof![
                Just(""),
                Just(r#","@odata.nextLink":"https://graph.microsoft.com/v1.0/x?token=1""#),
                Just(r#","@odata.deltaLink":"https://graph.microsoft.com/v1.0/x?token=2""#),
                Just(r#","@odata.deltaLink":"https://evil.example/v1.0/x""#),
            ],
        ) {
            drive_items(format!(r#"{{"value":[{}]{link}}}"#, items.join(",")).as_bytes());
        }
    }
}
