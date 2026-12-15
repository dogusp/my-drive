//! What the window shows of an account, decided here so every client shows the same: the state
//! when several hold (DESIGN §5.2, "Which state shows") and the storage level (§5.5).

use my_drive_ipc::types::{AccountState, StatusReason, StorageError, StorageLevel};
use my_drive_onedrive::{Quota, QuotaState};

/// Why the password store cannot give an account's sign-in right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreBlock {
    /// The keyring, or an item that may be ours, is locked; or the store shows no keyring.
    Locked,
    /// The store has keyrings but none is the default.
    NoDefaultKeyring,
    /// The store is missing, not answering or cannot encrypt.
    Missing(StatusReason),
}

/// The facts the state is decided from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Facts {
    /// What the password store said when the sign-in was last needed.
    pub(crate) block: Option<StoreBlock>,
    /// Signed out, and why: kept in the account file, or found in this run (no sign-in in the
    /// store, [`StatusReason::Missing`]).
    pub(crate) signed_out: Option<StatusReason>,
}

/// The state shown, and its reason: the password store rows first, then a locked keyring, then
/// signed out, then everything else (DESIGN §5.2). "OneDrive replaced" needs a folder, so no M1
/// account has it.
pub(crate) fn state(facts: Facts) -> (AccountState, Option<StatusReason>) {
    match (facts.block, facts.signed_out) {
        (Some(StoreBlock::Missing(reason)), _) => (AccountState::SecretStoreMissing, Some(reason)),
        (Some(StoreBlock::NoDefaultKeyring), _) => (AccountState::NoDefaultKeyring, None),
        (Some(StoreBlock::Locked), _) => (AccountState::KeyringLocked, None),
        (None, Some(reason)) => (AccountState::SignedOut, Some(reason)),
        (None, None) => (AccountState::SetupNotFinished, None),
    }
}

/// Why the storage cannot be checked, from the account's state; `None` when it can.
pub(crate) fn storage_blocked(facts: Facts) -> Option<StorageError> {
    match state(facts).0 {
        AccountState::SecretStoreMissing => Some(StorageError::NoSecretStore),
        AccountState::NoDefaultKeyring => Some(StorageError::NoDefaultKeyring),
        AccountState::KeyringLocked => Some(StorageError::KeyringLocked),
        AccountState::SignedOut => Some(StorageError::NeedsSignIn),
        _ => None,
    }
}

/// The level of `quota` (DESIGN §5.5).
pub(crate) fn level(quota: &Quota) -> StorageLevel {
    let total = quota.total.filter(|&total| total > 0);
    let Some(total) = total else {
        return StorageLevel::NoLimit;
    };
    let used = quota.used.unwrap_or(0);
    let state = quota.state_kind();
    if used > total {
        StorageLevel::Over
    } else if used == total || state == Some(QuotaState::Exceeded) {
        StorageLevel::Full
    } else if u128::from(used) * 10 >= u128::from(total) * 9
        || matches!(state, Some(QuotaState::Nearing | QuotaState::Critical))
    {
        StorageLevel::NearlyFull
    } else {
        StorageLevel::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn quota(total: Option<u64>, used: Option<u64>, state: Option<&str>) -> Quota {
        let mut quota = Quota::default();
        quota.total = total;
        quota.used = used;
        quota.state = state.map(str::to_owned);
        quota
    }

    #[test]
    fn levels_follow_the_design() {
        assert_eq!(level(&quota(None, Some(5), None)), StorageLevel::NoLimit);
        assert_eq!(level(&quota(Some(0), Some(5), None)), StorageLevel::NoLimit);
        assert_eq!(
            level(&quota(Some(100), Some(89), None)),
            StorageLevel::Normal
        );
        assert_eq!(
            level(&quota(Some(100), Some(90), None)),
            StorageLevel::NearlyFull
        );
        assert_eq!(
            level(&quota(Some(100), Some(10), Some("nearing"))),
            StorageLevel::NearlyFull
        );
        assert_eq!(
            level(&quota(Some(100), Some(10), Some("Critical"))),
            StorageLevel::NearlyFull
        );
        assert_eq!(
            level(&quota(Some(100), Some(100), None)),
            StorageLevel::Full
        );
        assert_eq!(
            level(&quota(Some(100), Some(50), Some("exceeded"))),
            StorageLevel::Full
        );
        assert_eq!(
            level(&quota(Some(100), Some(101), Some("exceeded"))),
            StorageLevel::Over
        );
        assert_eq!(level(&quota(Some(100), None, None)), StorageLevel::Normal);
        assert_eq!(
            level(&quota(Some(u64::MAX), Some(u64::MAX - 1), None)),
            StorageLevel::NearlyFull
        );
    }

    #[test]
    fn the_password_store_comes_first_then_the_keyring_then_signed_out() {
        let missing = Some(StoreBlock::Missing(StatusReason::NotRunning));
        for signed_out in [
            None,
            Some(StatusReason::Ended),
            Some(StatusReason::AccountMismatch),
            Some(StatusReason::Missing),
            Some(StatusReason::ClientRefused),
        ] {
            assert_eq!(
                state(Facts {
                    block: missing,
                    signed_out
                }),
                (
                    AccountState::SecretStoreMissing,
                    Some(StatusReason::NotRunning)
                )
            );
            assert_eq!(
                state(Facts {
                    block: Some(StoreBlock::NoDefaultKeyring),
                    signed_out
                })
                .0,
                AccountState::NoDefaultKeyring
            );
            assert_eq!(
                state(Facts {
                    block: Some(StoreBlock::Locked),
                    signed_out
                })
                .0,
                AccountState::KeyringLocked
            );
        }
        assert_eq!(
            state(Facts {
                block: None,
                signed_out: Some(StatusReason::AccountMismatch)
            }),
            (AccountState::SignedOut, Some(StatusReason::AccountMismatch))
        );
        assert_eq!(
            state(Facts {
                block: None,
                signed_out: Some(StatusReason::Missing)
            }),
            (AccountState::SignedOut, Some(StatusReason::Missing))
        );
        assert_eq!(
            state(Facts::default()),
            (AccountState::SetupNotFinished, None)
        );
        assert_eq!(storage_blocked(Facts::default()), None);
        assert_eq!(
            storage_blocked(Facts {
                block: None,
                signed_out: Some(StatusReason::Ended)
            }),
            Some(StorageError::NeedsSignIn)
        );
    }

    proptest! {
        #[test]
        fn the_level_never_promises_space_that_is_not_there(
            total in any::<Option<u64>>(),
            used in any::<Option<u64>>(),
            state in proptest::option::of(proptest::sample::select(vec!["normal", "nearing", "critical", "exceeded", "other"])),
        ) {
            let quota = quota(total, used, state);
            let level = level(&quota);
            match (total.filter(|&t| t > 0), used.unwrap_or(0)) {
                (None, _) => prop_assert_eq!(level, StorageLevel::NoLimit),
                (Some(total), used) if used > total => prop_assert_eq!(level, StorageLevel::Over),
                (Some(total), used) if used == total => prop_assert_eq!(level, StorageLevel::Full),
                (Some(total), used) => {
                    prop_assert!(level != StorageLevel::Over && level != StorageLevel::NoLimit);
                    if u128::from(used) * 10 >= u128::from(total) * 9 {
                        prop_assert!(level != StorageLevel::Normal);
                    }
                }
            }
        }
    }
}
