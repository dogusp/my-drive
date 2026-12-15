//! The fuzz target's entry point (`fuzz/`) under `proptest`, so `cargo test` exercises it too:
//! the account file's parser never panics, and what it reads reads back as itself.

use my_drive_core::fuzzing::account_file;
use proptest::prelude::*;

/// A file as the daemon writes it, with one account.
const WRITTEN: &str = r#"{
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
      "client_id": "ad35f57e-d23f-4a68-a1fb-42d6b1c559c8"
    }
  ],
  "pending_key_deletions": ["fedcba9876543210fedcba9876543210"]
}"#;

#[test]
fn a_written_file_and_broken_ones_are_read_without_panicking() {
    assert_eq!(account_file(WRITTEN.as_bytes()), 1);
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
        let mut bytes = WRITTEN.as_bytes().to_vec();
        let _ = account_file(&bytes[..at]);
        bytes[at] = byte;
        let _ = account_file(&bytes);
    }
}
