//! The name a new account gets (DESIGN §2, §15.8): "Personal" for a personal account, the
//! organisation's name for a work or school one ("Work" without it), with " 2", " 3"… when
//! another account has that name already.

use my_drive_ipc::types::{NAME_MAX, is_forbidden_in_name};
use my_drive_onedrive::{AccountIdentity, AccountKind};

/// The default name of an account with `identity`; `taken` says whether a name is used by
/// another account. The result always passes [`my_drive_ipc::types::check_name`].
pub(crate) fn default_name(identity: &AccountIdentity, taken: impl Fn(&str) -> bool) -> String {
    let base = match identity.kind() {
        AccountKind::Personal => "Personal".to_owned(),
        AccountKind::WorkOrSchool => identity
            .organisation()
            .map(clean)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Work".to_owned()),
    };
    let whole = truncate(&base, NAME_MAX);
    if !taken(&whole) {
        return whole;
    }
    for n in 2_u32.. {
        let suffix = format!(" {n}");
        let name = format!(
            "{}{suffix}",
            truncate(&base, NAME_MAX - suffix.chars().count()).trim_end()
        );
        if !taken(&name) {
            return name;
        }
    }
    // The loop above returns before `n` runs out: there are never 4 billion accounts.
    base
}

/// The organisation's name without the characters a name may not hold, white space collapsed,
/// trimmed.
fn clean(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| !is_forbidden_in_name(c))
        .collect();
    kept.split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// At most `limit` characters of `text`.
fn truncate(text: &str, limit: usize) -> String {
    text.chars()
        .take(limit)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_drive_ipc::types::check_name;
    use my_drive_onedrive::{DriveType, IdentityParts, TenantId};
    use proptest::prelude::*;

    fn work(organisation: Option<&str>) -> AccountIdentity {
        AccountIdentity::new(IdentityParts {
            kind: AccountKind::WorkOrSchool,
            user_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned(),
            tenant_id: Some(TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap()),
            drive_id: "b!x".to_owned(),
            drive_type: DriveType::Business,
            email: "a@example.com".to_owned(),
            display_name: None,
            organisation: organisation.map(str::to_owned),
        })
        .unwrap()
    }

    fn personal() -> AccountIdentity {
        AccountIdentity::new(IdentityParts {
            kind: AccountKind::Personal,
            user_id: "0a1b2c3d4e5f6a7b".to_owned(),
            tenant_id: None,
            drive_id: "0a1b2c3d4e5f6a7b".to_owned(),
            drive_type: DriveType::Personal,
            email: "p@example.com".to_owned(),
            display_name: None,
            organisation: None,
        })
        .unwrap()
    }

    #[test]
    fn names_follow_the_design() {
        assert_eq!(default_name(&personal(), |_| false), "Personal");
        assert_eq!(
            default_name(&personal(), |name| name == "Personal"),
            "Personal 2"
        );
        assert_eq!(
            default_name(&personal(), |name| ["Personal", "Personal 2"]
                .contains(&name)),
            "Personal 3"
        );
        assert_eq!(
            default_name(&work(Some("Contoso Ltd")), |_| false),
            "Contoso Ltd"
        );
        assert_eq!(default_name(&work(None), |_| false), "Work");
        assert_eq!(default_name(&work(Some(" \u{202e} ")), |_| false), "Work");
        assert_eq!(
            default_name(&work(Some("A\u{202e}B\n\tC")), |_| false),
            "AB C"
        );
        // A name longer than 64 characters is cut before it is compared, so a second account
        // of the same organisation still gets " 2" (found by the property test below).
        let long = "Organisation ".repeat(8);
        let first = default_name(&work(Some(&long)), |_| false);
        assert_eq!(first.chars().count(), 64);
        let second = default_name(&work(Some(&long)), |name| name == first);
        assert!(second.ends_with(" 2"), "{second}");
        assert!(second.chars().count() <= 64);
    }

    proptest! {
        #[test]
        fn a_default_name_is_always_a_valid_name(organisation in ".{0,200}", taken in 0_usize..4) {
            let identity = work(Some(&organisation));
            let first = default_name(&identity, |_| false);
            let mut used = vec![first.clone()];
            for _ in 0..taken {
                let next = default_name(&identity, |name| used.iter().any(|u| u == name));
                used.push(next);
            }
            for name in &used {
                let checked = check_name(name);
                prop_assert_eq!(checked.as_deref(), Ok(name.as_str()));
            }
            let mut unique = used.clone();
            unique.sort();
            unique.dedup();
            prop_assert_eq!(unique.len(), used.len());
        }
    }
}
