//! The fuzz target's entry point (`fuzz/`) under `proptest`, so `cargo test` exercises it too:
//! the account file's parser never panics, and what it reads reads back as itself.

use my_drive_core::fuzzing::account_file;
use proptest::prelude::*;

/// A file as the daemon writes it, with one account.
const WRITTEN: &str = r#"{
  "version": 3,
  "accounts": [
    {
      "id": "0123456789abcdef0123456789abcdef",
      "provider": "onedrive",
      "name": "Personal",
      "identity": {
        "kind": "personal",
        "user_id": "0a1b2c3d4e5f6a7b",
        "drive_id": "0a1b2c3d4e5f6a7b",
        "drive_type": "personal",
        "email": "person@example.com"
      },
      "client_id": "ad35f57e-d23f-4a68-a1fb-42d6b1c559c8",
      "other_client_ids": ["12345678-90ab-cdef-1234-567890abcdef"],
      "prompts": [
        { "bus": "0123456789abcdef0123456789abcdef", "service": ":1.42", "open": 2 }
      ],
      "signed_out": { "reason": "ended", "details": "my-drive error: sign_in_again\n" },
      "database_id": "00112233445566778899aabbccddeeff",
      "tree_notice": { "what": "replaced", "at": 1797000000 }
    }
  ],
  "pending_key_deletions": [
    { "account": "fedcba9876543210fedcba9876543210", "prompts": [
      { "bus": "0123456789abcdef0123456789abcdef", "service": ":1.7", "open": 1 }
    ] }
  ],
  "pending_database_deletions": ["fedcba9876543210fedcba9876543210"]
}"#;

/// The same account in the file format 1 wrote.
const WRITTEN_BY_FORMAT_1: &str = r#"{
  "version": 1,
  "accounts": [
    {
      "id": "0123456789abcdef0123456789abcdef",
      "provider": "onedrive",
      "name": "Personal",
      "identity": {
        "kind": "personal",
        "user_id": "0a1b2c3d4e5f6a7b",
        "drive_id": "0a1b2c3d4e5f6a7b",
        "drive_type": "personal",
        "email": "person@example.com"
      },
      "client_id": "ad35f57e-d23f-4a68-a1fb-42d6b1c559c8",
      "previous_client_id": "12345678-90ab-cdef-1234-567890abcdef",
      "signed_out": "ended"
    }
  ],
  "pending_key_deletions": ["fedcba9876543210fedcba9876543210"]
}"#;

#[test]
fn a_written_file_and_broken_ones_are_read_without_panicking() {
    assert_eq!(account_file(WRITTEN.as_bytes()), 1);
    assert_eq!(account_file(WRITTEN_BY_FORMAT_1.as_bytes()), 1);
    assert_eq!(account_file(b""), 0);
    assert_eq!(account_file(b"{"), 0);
    assert_eq!(account_file(br#"{"version": 99}"#), 0);
    assert_eq!(
        account_file(br#"{"version": 1, "accounts": [{}], "pending_key_deletions": [1]}"#),
        0
    );
    assert_eq!(
        account_file(
            br#"{"version": 1, "accounts": [{"id": "x"}, {"id": "0123456789abcdef0123456789abcdef"}]}"#,
        ),
        0
    );
}

proptest! {
    #[test]
    fn any_bytes_are_read_without_panicking(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = account_file(&bytes);
    }

    #[test]
    fn a_written_file_cut_or_changed_anywhere_reads_back(at in 0..WRITTEN.len(), byte in any::<u8>()) {
        for written in [WRITTEN, WRITTEN_BY_FORMAT_1] {
            let mut bytes = written.as_bytes().to_vec();
            let at = at % bytes.len();
            let _ = account_file(&bytes[..at]);
            bytes[at] = byte;
            let _ = account_file(&bytes);
        }
    }
}
