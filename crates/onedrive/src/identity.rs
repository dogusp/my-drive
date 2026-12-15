//! Who an account is, in one canonical form, and how much space its drive has.
//!
//! ARCHITECTURE §5, "Signing in again is for the same account": after any re-authentication the
//! daemon compares the new identity with the one stored at the first sign-in, and refuses a
//! different account, because a folder bound to one drive must never be compared with another
//! drive, whose items would all look deleted (sync-safety invariant 9).

use serde::{Deserialize, Serialize};

use crate::error::{Error, cap_text};
use crate::guid::TenantId;

/// A personal Microsoft account or one of a work or school organisation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// A personal Microsoft account (outlook.com, hotmail.com, live.com and others): OneDrive
    /// personal.
    Personal,
    /// A Microsoft Entra account of an organisation: OneDrive for work or school.
    WorkOrSchool,
}

/// Graph's `driveType` of the account's own drive (`/me/drive`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DriveType {
    /// `personal`: OneDrive personal.
    Personal,
    /// `business`: OneDrive for work or school.
    Business,
}

/// The value given to [`AccountIdentity::new`] is not a valid identity; the reason is a fixed
/// sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a valid account identity: {reason}")]
pub struct InvalidIdentity {
    /// What was wrong.
    pub reason: &'static str,
}

/// The fields of an [`AccountIdentity`] as they are stored and as Graph gives them, before they
/// are checked and put into canonical form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityParts {
    /// Personal or work or school.
    pub kind: AccountKind,
    /// Graph's `/me` `id`.
    pub user_id: String,
    /// The organisation's tenant id; `None` for personal accounts.
    pub tenant_id: Option<TenantId>,
    /// Graph's `/me/drive` `id`.
    pub drive_id: String,
    /// Graph's `/me/drive` `driveType`.
    pub drive_type: DriveType,
    /// The e-mail address (Graph's `mail`, or `userPrincipalName` without one), for showing.
    pub email: String,
    /// The user's display name, for showing.
    pub display_name: Option<String>,
    /// The organisation's display name (Graph's `organization`), for showing; `None` for
    /// personal accounts and when Microsoft did not give it.
    pub organisation: Option<String>,
}

/// One account, in canonical form: what is compared to decide "the same account", and what is
/// only shown.
///
/// Compared ([`same_account`](Self::same_account)): the kind, the Graph user id, the tenant id
/// (work and school), the drive id and the drive type. Shown only, never compared: the e-mail
/// address, the display name and the organisation's name, which can all change.
///
/// Canonical form: personal user ids and personal drive ids are lowercase and padded with
/// leading zeros to 16 digits, because Graph returns the same personal id in either case and
/// sometimes without its leading zero; work and school user ids (GUIDs) are lowercase; work and
/// school drive ids (`b!…`) are case-sensitive and kept exactly.
///
/// Serialised (serde) as [`IdentityParts`]; deserialising checks and canonicalises again, so a
/// stored identity that was edited by hand cannot bypass the rules.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "IdentityParts", into = "IdentityParts")]
pub struct AccountIdentity {
    parts: IdentityParts,
}

/// The most bytes of a shown field (e-mail address, display name, organisation).
const SHOWN_CAP: usize = 320;

impl AccountIdentity {
    /// Checks `parts` and puts them into canonical form.
    ///
    /// # Errors
    ///
    /// [`InvalidIdentity`] when an id is empty, too long or has characters ids never have; when
    /// the tenant id is missing for a work or school account or present for a personal one; when
    /// the kind and the drive type disagree; or when the e-mail address is empty.
    pub fn new(parts: IdentityParts) -> Result<Self, InvalidIdentity> {
        let invalid = |reason| InvalidIdentity { reason };
        let IdentityParts {
            kind,
            user_id,
            tenant_id,
            drive_id,
            drive_type,
            email,
            display_name,
            organisation,
        } = parts;

        if user_id.is_empty()
            || user_id.len() > 64
            || !user_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(invalid("the user id is not an id"));
        }
        let user_id = canonical_user_id(&user_id, kind);

        match (kind, tenant_id) {
            (AccountKind::Personal, None) | (AccountKind::WorkOrSchool, Some(_)) => {}
            (AccountKind::Personal, Some(_)) => {
                return Err(invalid(
                    "a personal account has no organisation's tenant id",
                ));
            }
            (AccountKind::WorkOrSchool, None) => {
                return Err(invalid("a work or school account needs its tenant id"));
            }
        }
        if tenant_id.is_some_and(|tenant| tenant.is_personal_accounts()) {
            return Err(invalid(
                "the personal accounts tenant is not an organisation",
            ));
        }
        match (kind, drive_type) {
            (AccountKind::Personal, DriveType::Personal)
            | (AccountKind::WorkOrSchool, DriveType::Business) => {}
            _ => return Err(invalid("the drive type does not match the account kind")),
        }

        if drive_id.is_empty()
            || drive_id.len() > 256
            || !drive_id.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(invalid("the drive id is not an id"));
        }
        let drive_id = canonical_drive_id(drive_id, drive_type);

        if email.trim().is_empty() {
            return Err(invalid("the e-mail address is empty"));
        }
        let shown = |text: String| cap_shown(text);
        let organisation = match kind {
            AccountKind::Personal => None,
            AccountKind::WorkOrSchool => organisation.filter(|name| !name.trim().is_empty()),
        };
        Ok(Self {
            parts: IdentityParts {
                kind,
                user_id,
                tenant_id,
                drive_id,
                drive_type,
                email: shown(email),
                display_name: display_name
                    .filter(|name| !name.trim().is_empty())
                    .map(shown),
                organisation: organisation.map(shown),
            },
        })
    }

    /// Whether `other` is the same account with the same drive: every compared field equal.
    #[must_use]
    pub fn same_account(&self, other: &Self) -> bool {
        let (a, b) = (&self.parts, &other.parts);
        a.kind == b.kind
            && a.user_id == b.user_id
            && a.tenant_id == b.tenant_id
            && a.drive_id == b.drive_id
            && a.drive_type == b.drive_type
    }

    /// Whether `other` is the same user (kind, user id and tenant), whatever its drive.
    #[must_use]
    pub fn same_user(&self, other: &Self) -> bool {
        let (a, b) = (&self.parts, &other.parts);
        a.kind == b.kind && a.user_id == b.user_id && a.tenant_id == b.tenant_id
    }

    /// `Ok` when `signed_in` (a new sign-in meant to renew this account, or the identity read
    /// again when the daemon starts) is this account with this drive.
    ///
    /// # Errors
    ///
    /// [`Error::DifferentAccount`] naming the account that signed in, when it is another user;
    /// [`Error::DriveReplaced`] when it is the same user whose drive is now another one (an
    /// organisation that deleted and recreated the user's OneDrive). Either way the caller
    /// drops that sign-in's tokens (they zeroise on drop), keeps the old sign-in and syncs
    /// nothing: a folder bound to one drive is never compared with another.
    pub fn ensure_same_account(&self, signed_in: &Self) -> Result<(), Error> {
        if self.same_account(signed_in) {
            Ok(())
        } else if self.same_user(signed_in) {
            Err(Error::DriveReplaced {
                email: signed_in.email().to_owned(),
            })
        } else {
            Err(Error::DifferentAccount {
                signed_in_as: signed_in.email().to_owned(),
            })
        }
    }

    /// Personal or work or school.
    #[must_use]
    pub fn kind(&self) -> AccountKind {
        self.parts.kind
    }

    /// The Graph user id, lowercase.
    #[must_use]
    pub fn user_id(&self) -> &str {
        &self.parts.user_id
    }

    /// The organisation's tenant id (work and school accounts only).
    #[must_use]
    pub fn tenant_id(&self) -> Option<&TenantId> {
        self.parts.tenant_id.as_ref()
    }

    /// The drive id, canonical.
    #[must_use]
    pub fn drive_id(&self) -> &str {
        &self.parts.drive_id
    }

    /// The drive type.
    #[must_use]
    pub fn drive_type(&self) -> DriveType {
        self.parts.drive_type
    }

    /// The e-mail address (or user principal name), for showing.
    #[must_use]
    pub fn email(&self) -> &str {
        &self.parts.email
    }

    /// The display name, for showing.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.parts.display_name.as_deref()
    }

    /// The organisation's display name, for showing (work and school accounts, when Microsoft
    /// gave it).
    #[must_use]
    pub fn organisation(&self) -> Option<&str> {
        self.parts.organisation.as_deref()
    }
}

impl TryFrom<IdentityParts> for AccountIdentity {
    type Error = InvalidIdentity;

    fn try_from(parts: IdentityParts) -> Result<Self, Self::Error> {
        Self::new(parts)
    }
}

impl From<AccountIdentity> for IdentityParts {
    fn from(identity: AccountIdentity) -> Self {
        identity.parts
    }
}

fn cap_shown(mut text: String) -> String {
    if text.len() > SHOWN_CAP {
        let mut end = SHOWN_CAP;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Personal account ids (Graph's `/me` `id`, the account's CID) are 16 hexadecimal digits with
/// the same habits as personal drive ids: lowercase, padded to 16. Other ids (work and school
/// object ids are GUIDs) are only lowercased.
fn canonical_user_id(user_id: &str, kind: AccountKind) -> String {
    if kind == AccountKind::Personal
        && user_id.len() <= 16
        && user_id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        format!("{:0>16}", user_id.to_ascii_lowercase())
    } else {
        user_id.to_ascii_lowercase()
    }
}

/// Personal drive ids are 16 hexadecimal digits that Graph writes in either case and sometimes
/// without a leading zero: lowercase, padded to 16. Anything else is kept exactly.
fn canonical_drive_id(drive_id: String, drive_type: DriveType) -> String {
    if drive_type == DriveType::Personal
        && drive_id.len() <= 16
        && drive_id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        format!("{:0>16}", drive_id.to_ascii_lowercase())
    } else {
        drive_id
    }
}

/// How full the drive is: Graph's `quota` of `/me/drive`, raw, as Microsoft gives it (DESIGN
/// §5.5 decides the levels and formats the figures; this crate does neither).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Quota {
    /// The drive's size in bytes; `None` when Microsoft reports no total (DESIGN §5.5 treats
    /// `Some(0)` the same way, "No limit reported").
    pub total: Option<u64>,
    /// Bytes used, including the recycle bin.
    pub used: Option<u64>,
    /// Bytes left.
    pub remaining: Option<u64>,
    /// Bytes in the recycle bin.
    pub deleted: Option<u64>,
    /// Microsoft's `state` as it wrote it (`normal`, `nearing`, `critical`, `exceeded`), when
    /// it gave one; [`Quota::state_kind`] reads it.
    pub state: Option<String>,
}

/// Microsoft's documented quota states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuotaState {
    /// `normal`.
    Normal,
    /// `nearing`: less than 10 % left.
    Nearing,
    /// `critical`: less than 1 % left.
    Critical,
    /// `exceeded`: the drive is full or over its limit.
    Exceeded,
}

impl Quota {
    /// [`Quota::state`] as one of Microsoft's documented values; `None` when there is none or
    /// it is another word.
    #[must_use]
    pub fn state_kind(&self) -> Option<QuotaState> {
        match self.state.as_deref()?.to_ascii_lowercase().as_str() {
            "normal" => Some(QuotaState::Normal),
            "nearing" => Some(QuotaState::Nearing),
            "critical" => Some(QuotaState::Critical),
            "exceeded" => Some(QuotaState::Exceeded),
            _ => None,
        }
    }
}

/// Graph's `quota` object as sent.
#[derive(Deserialize)]
pub(crate) struct RawQuota {
    #[serde(default)]
    total: Option<serde_json::Value>,
    #[serde(default)]
    used: Option<serde_json::Value>,
    #[serde(default)]
    remaining: Option<serde_json::Value>,
    #[serde(default)]
    deleted: Option<serde_json::Value>,
    #[serde(default)]
    state: Option<String>,
}

impl From<RawQuota> for Quota {
    fn from(raw: RawQuota) -> Self {
        // Graph's Int64 is a JSON number; a negative, fractional or missing one is "not
        // reported" rather than a reason to fail.
        let bytes = |value: Option<serde_json::Value>| value.and_then(|value| value.as_u64());
        Self {
            total: bytes(raw.total),
            used: bytes(raw.used),
            remaining: bytes(raw.remaining),
            deleted: bytes(raw.deleted),
            state: raw
                .state
                .filter(|state| !state.is_empty() && state.len() <= 32)
                .map(cap_text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const TENANT: &str = "11111111-2222-3333-4444-555555555555";

    pub(crate) fn personal() -> IdentityParts {
        IdentityParts {
            kind: AccountKind::Personal,
            user_id: "0a1b2c3d4e5f6a7b".to_owned(),
            tenant_id: None,
            drive_id: "0A1B2C3D4E5F6A7B".to_owned(),
            drive_type: DriveType::Personal,
            email: "person@example.com".to_owned(),
            display_name: Some("Test Person".to_owned()),
            organisation: None,
        }
    }

    pub(crate) fn work() -> IdentityParts {
        IdentityParts {
            kind: AccountKind::WorkOrSchool,
            user_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned(),
            tenant_id: Some(TenantId::parse(TENANT).unwrap()),
            drive_id: "b!AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdEfGh".to_owned(),
            drive_type: DriveType::Business,
            email: "user@contoso.example".to_owned(),
            display_name: Some("Test User".to_owned()),
            organisation: Some("Contoso Test".to_owned()),
        }
    }

    fn identity(parts: IdentityParts) -> AccountIdentity {
        AccountIdentity::new(parts).unwrap()
    }

    #[test]
    fn personal_ids_are_canonical() {
        let a = identity(personal());
        assert_eq!(a.drive_id(), "0a1b2c3d4e5f6a7b");
        let mut short = personal();
        short.drive_id = "A1B2C3D4E5F6A7B".to_owned();
        short.user_id = "0A1B2C3D4E5F6A7B".to_owned();
        let b = identity(short);
        assert_eq!(b.drive_id(), "0a1b2c3d4e5f6a7b");
        assert!(a.same_account(&b));
        assert!(a.ensure_same_account(&b).is_ok());
    }

    #[test]
    fn personal_user_ids_are_padded_like_drive_ids() {
        let a = identity(personal());
        assert_eq!(a.user_id(), "0a1b2c3d4e5f6a7b");
        let mut short = personal();
        short.user_id = "A1B2C3D4E5F6A7B".to_owned();
        let b = identity(short);
        assert_eq!(b.user_id(), "0a1b2c3d4e5f6a7b");
        assert!(a.same_account(&b));
        // Work and school object ids are GUIDs: lowercased, never padded.
        let mut guid = work();
        guid.user_id = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE".to_owned();
        assert_eq!(
            identity(guid).user_id(),
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );
        let mut short_work = work();
        short_work.user_id = "abc".to_owned();
        assert_eq!(identity(short_work).user_id(), "abc");
    }

    #[test]
    fn the_same_user_with_another_drive_is_a_replaced_drive() {
        let stored = identity(work());
        let mut replaced = work();
        replaced.drive_id = "b!ZyXwVuTsRqPoNmLkJiHgFeDcBa9876543210-_ZyXwVuTs".to_owned();
        let replaced = identity(replaced);
        assert!(stored.same_user(&replaced));
        assert!(!stored.same_account(&replaced));
        let Err(Error::DriveReplaced { email }) = stored.ensure_same_account(&replaced) else {
            panic!("a replaced drive was not reported as one");
        };
        assert_eq!(email, "user@contoso.example");

        let mut personal_replaced = personal();
        personal_replaced.drive_id = "1111111111111111".to_owned();
        assert!(matches!(
            identity(personal()).ensure_same_account(&identity(personal_replaced)),
            Err(Error::DriveReplaced { .. })
        ));
    }

    #[test]
    fn business_drive_ids_keep_their_case() {
        let a = identity(work());
        let mut lowered = work();
        lowered.drive_id = lowered.drive_id.to_ascii_lowercase();
        let b = identity(lowered);
        assert!(!a.same_account(&b));
        assert_eq!(a.organisation(), Some("Contoso Test"));
    }

    #[test]
    fn shown_fields_are_not_compared() {
        let a = identity(work());
        let mut renamed = work();
        renamed.email = "renamed@contoso.example".to_owned();
        renamed.display_name = None;
        renamed.organisation = Some("Contoso, renamed".to_owned());
        assert!(a.same_account(&identity(renamed)));
    }

    #[test]
    fn a_different_account_is_refused_naming_it() {
        let stored = identity(work());
        let mut other = work();
        other.user_id = "ffffffff-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned();
        other.email = "someone.else@contoso.example".to_owned();
        let Err(Error::DifferentAccount { signed_in_as }) =
            stored.ensure_same_account(&identity(other))
        else {
            panic!("accepted another account");
        };
        assert_eq!(signed_in_as, "someone.else@contoso.example");
        assert!(!stored.same_account(&identity(personal())));
    }

    #[test]
    fn invalid_parts_are_refused() {
        let cases: Vec<(IdentityParts, &str)> = vec![
            (
                IdentityParts {
                    user_id: String::new(),
                    ..personal()
                },
                "empty user id",
            ),
            (
                IdentityParts {
                    user_id: "a b".to_owned(),
                    ..personal()
                },
                "space in user id",
            ),
            (
                IdentityParts {
                    tenant_id: work().tenant_id,
                    ..personal()
                },
                "tenant on personal",
            ),
            (
                IdentityParts {
                    tenant_id: None,
                    ..work()
                },
                "no tenant on work",
            ),
            (
                IdentityParts {
                    tenant_id: Some(crate::PERSONAL_ACCOUNTS_TENANT),
                    ..work()
                },
                "personal tenant on work",
            ),
            (
                IdentityParts {
                    drive_type: DriveType::Business,
                    ..personal()
                },
                "kind and drive type",
            ),
            (
                IdentityParts {
                    drive_id: "b! x".to_owned(),
                    ..work()
                },
                "space in drive id",
            ),
            (
                IdentityParts {
                    email: " ".to_owned(),
                    ..work()
                },
                "empty e-mail",
            ),
        ];
        for (parts, what) in cases {
            assert!(AccountIdentity::new(parts).is_err(), "{what}");
        }
    }

    #[test]
    fn stored_identities_round_trip_and_are_checked_again() {
        let a = identity(personal());
        let json = serde_json::to_string(&a).unwrap();
        assert!(json.contains("\"kind\":\"personal\""));
        assert!(json.contains("\"drive_type\":\"personal\""));
        let b: AccountIdentity = serde_json::from_str(&json).unwrap();
        assert!(a.same_account(&b));
        assert_eq!(b.email(), a.email());
        let tampered = json.replace("\"tenant_id\":null", &format!("\"tenant_id\":\"{TENANT}\""));
        assert!(serde_json::from_str::<AccountIdentity>(&tampered).is_err());
    }

    #[test]
    fn quota_keeps_microsofts_raw_values() {
        let raw: RawQuota = serde_json::from_str(
            r#"{"deleted":256,"remaining":1024,"state":"nearing","total":4096,"used":3072}"#,
        )
        .unwrap();
        let quota = Quota::from(raw);
        assert_eq!(quota.total, Some(4096));
        assert_eq!(quota.used, Some(3072));
        assert_eq!(quota.remaining, Some(1024));
        assert_eq!(quota.deleted, Some(256));
        assert_eq!(quota.state.as_deref(), Some("nearing"));
        assert_eq!(quota.state_kind(), Some(QuotaState::Nearing));

        let none: RawQuota = serde_json::from_str(r#"{"used":5,"total":-1}"#).unwrap();
        let quota = Quota::from(none);
        assert_eq!(quota.total, None);
        assert_eq!(quota.used, Some(5));
        assert_eq!(quota.state, None);
        assert_eq!(quota.state_kind(), None);

        let zero = Quota::from(serde_json::from_str::<RawQuota>(r#"{"total":0}"#).unwrap());
        assert_eq!(zero.total, Some(0));
        let other = Quota {
            state: Some("unheardOf".to_owned()),
            ..Quota::default()
        };
        assert_eq!(other.state_kind(), None);
    }

    fn drive_id_case() -> impl Strategy<Value = (String, bool)> {
        ("[0-9a-f]{1,16}", any::<bool>())
    }

    proptest! {
        #[test]
        fn comparison_is_reflexive_and_symmetric(
            (drive, upper) in drive_id_case(),
            user in "[0-9a-f]{16}",
            email in "[a-z]{1,10}@example\\.com",
        ) {
            let mut parts = personal();
            parts.drive_id = if upper { drive.to_ascii_uppercase() } else { drive.clone() };
            parts.user_id = user.clone();
            parts.email = email;
            let a = identity(parts.clone());
            prop_assert!(a.same_account(&a));
            let mut padded = parts.clone();
            padded.drive_id = format!("{drive:0>16}");
            padded.user_id = user.to_ascii_uppercase();
            padded.email = "other@example.com".to_owned();
            let b = identity(padded);
            prop_assert!(a.same_account(&b));
            prop_assert!(b.same_account(&a));
        }

        #[test]
        fn personal_user_ids_compare_whatever_their_case_and_padding(
            user in "[0-9a-f]{1,16}",
            upper in any::<bool>(),
            pad in any::<bool>(),
        ) {
            let mut parts = personal();
            parts.user_id = user.clone();
            let a = identity(parts.clone());
            prop_assert_eq!(a.user_id().len(), 16);
            let mut written = if upper { user.to_ascii_uppercase() } else { user.clone() };
            if pad {
                written = format!("{written:0>16}");
            }
            parts.user_id = written;
            let b = identity(parts);
            prop_assert!(a.same_account(&b));
            prop_assert_eq!(a.user_id(), b.user_id());
            prop_assert_eq!(a.user_id(), format!("{:0>16}", user.to_ascii_lowercase()));
        }

        #[test]
        fn any_change_of_a_compared_field_is_another_account(
            user in "[0-9a-f-]{1,36}",
            drive in "b![A-Za-z0-9_-]{4,40}",
            tenant in 1u128..,
            change in 0usize..3,
        ) {
            let mut parts = work();
            parts.user_id = user;
            parts.drive_id = drive;
            parts.tenant_id = TenantId::parse(&format_guid(tenant)).ok();
            prop_assume!(parts.tenant_id.is_some_and(|t| !t.is_personal_accounts()));
            let a = identity(parts.clone());
            let mut changed = parts;
            match change {
                0 => changed.user_id.push('0'),
                1 => changed.drive_id.push('Z'),
                _ => changed.tenant_id = TenantId::parse(&format_guid(tenant ^ 1)).ok(),
            }
            prop_assume!(changed.tenant_id.is_some_and(|t| !t.is_personal_accounts()));
            prop_assume!(changed.user_id.len() <= 64);
            let b = identity(changed);
            prop_assert!(!a.same_account(&b));
            prop_assert!(!b.same_account(&a));
        }

        #[test]
        fn new_never_panics(
            user in ".{0,80}",
            drive in ".{0,80}",
            email in ".{0,40}",
            business in any::<bool>(),
        ) {
            let mut parts = if business { work() } else { personal() };
            parts.user_id = user;
            parts.drive_id = drive;
            parts.email = email;
            let _ = AccountIdentity::new(parts);
        }
    }

    fn format_guid(value: u128) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            value >> 96,
            (value >> 80) & 0xffff,
            (value >> 64) & 0xffff,
            (value >> 48) & 0xffff,
            value & 0xffff_ffff_ffff
        )
    }
}
