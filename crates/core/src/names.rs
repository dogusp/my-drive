//! The name a new account gets (DESIGN §2, §15.8): "Personal" for a personal account, the
//! organisation's name for a work or school one ("Work" without it), with " 2", " 3"… when
//! another account has that name already.

use std::collections::{HashMap, HashSet};

use my_drive_ipc::types::{NAME_MAX, is_forbidden_in_name};
use my_drive_onedrive::{AccountIdentity, AccountKind};

/// Room for the number after a name: " 1000" and more, as there are at most 1,000 accounts.
const SUFFIX_ROOM: usize = 6;

/// The names in use, and the next number to try for each base name, so naming many accounts
/// of one organisation does not count from 2 for each of them.
#[derive(Debug, Default)]
pub(crate) struct Names {
    used: HashSet<String>,
    next: HashMap<String, u32>,
}

impl<S: Into<String>> FromIterator<S> for Names {
    fn from_iter<I: IntoIterator<Item = S>>(used: I) -> Self {
        Self {
            used: used.into_iter().map(Into::into).collect(),
            next: HashMap::new(),
        }
    }
}

impl Names {
    /// The default name of an account with `identity` that no other account has, which is in
    /// use from now on. It always passes [`my_drive_ipc::types::check_name`].
    pub(crate) fn take_default(&mut self, identity: &AccountIdentity) -> String {
        let base = match identity.kind() {
            AccountKind::Personal => "Personal".to_owned(),
            AccountKind::WorkOrSchool => identity
                .organisation()
                .map(clean)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "Work".to_owned()),
        };
        let whole = truncate(&base, NAME_MAX);
        if self.used.insert(whole.clone()) {
            return whole;
        }
        // Counted per name as it is cut to make room for the number: long names that begin the
        // same share their numbers.
        let next = self
            .next
            .entry(truncate(&base, NAME_MAX - SUFFIX_ROOM))
            .or_insert(2);
        loop {
            let suffix = format!(" {next}");
            let name = format!(
                "{}{suffix}",
                truncate(&base, NAME_MAX - suffix.chars().count()).trim_end()
            );
            // There are never 4 billion accounts.
            *next = next.saturating_add(1);
            if self.used.insert(name.clone()) {
                return name;
            }
        }
    }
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

    /// The default name of `identity` when `used` are taken.
    fn default_name(identity: &AccountIdentity, used: &[&str]) -> String {
        used.iter()
            .copied()
            .collect::<Names>()
            .take_default(identity)
    }

    #[test]
    fn names_follow_the_design() {
        assert_eq!(default_name(&personal(), &[]), "Personal");
        assert_eq!(default_name(&personal(), &["Personal"]), "Personal 2");
        assert_eq!(
            default_name(&personal(), &["Personal", "Personal 2"]),
            "Personal 3"
        );
        assert_eq!(default_name(&work(Some("Contoso Ltd")), &[]), "Contoso Ltd");
        assert_eq!(default_name(&work(None), &[]), "Work");
        assert_eq!(default_name(&work(Some(" \u{202e} ")), &[]), "Work");
        assert_eq!(default_name(&work(Some("A\u{202e}B\n\tC")), &[]), "AB C");
        // A name longer than 64 characters is cut before it is compared, so a second account
        // of the same organisation still gets " 2" (found by the property test below).
        let long = "Organisation ".repeat(8);
        let first = default_name(&work(Some(&long)), &[]);
        assert_eq!(first.chars().count(), 64);
        let second = default_name(&work(Some(&long)), &[&first]);
        assert!(second.ends_with(" 2"), "{second}");
        assert!(second.chars().count() <= 64);
    }

    /// Naming is linear: counting from 2 for each account would take 50 million tries
    /// here, most of a minute.
    #[test]
    fn naming_many_accounts_of_one_organisation_is_linear() {
        let identity = work(Some("Contoso Ltd"));
        let started = std::time::Instant::now();
        let mut names = Names::default();
        let mut last = String::new();
        for _ in 0..10_000 {
            last = names.take_default(&identity);
        }
        assert_eq!(last, "Contoso Ltd 10000");
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    proptest! {
        #[test]
        fn a_default_name_is_always_a_valid_name(organisation in ".{0,200}", others in 0_usize..12) {
            let identity = work(Some(&organisation));
            let mut names = Names::default();
            let mut used = Vec::new();
            for _ in 0..=others {
                used.push(names.take_default(&identity));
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
