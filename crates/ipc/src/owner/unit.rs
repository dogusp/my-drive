//! The rules on the unit systemd names for the owner's process: its id, `Transient`, that it is
//! active with the owner as its main process, and which files it was loaded from. No I/O: the
//! values come from [`super::OwnerCheck::check`].

use std::collections::HashMap;

use zbus::OwnedVariant;

use super::{OwnerError, UNIT};

/// At most this many drop-ins: a real unit has a handful; more is an answer of the wrong shape.
const MAX_DROP_INS: usize = 256;

/// The unit properties the check reads, each `None` when missing or of the wrong type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Properties {
    pub(super) id: Option<String>,
    pub(super) transient: Option<bool>,
    pub(super) fragment_path: Option<String>,
    pub(super) drop_in_paths: Option<Vec<String>>,
    pub(super) active_state: Option<String>,
    /// `org.freedesktop.systemd1.Service.MainPID`, read on its own; `None` also for `0`.
    pub(super) main_pid: Option<u32>,
}

impl Properties {
    /// Picks the properties out of a `GetAll` answer.
    pub(super) fn from_map(mut map: HashMap<String, OwnedVariant>) -> Self {
        let mut take = |name: &str| map.remove(name);
        Self {
            id: take("Id").and_then(|value| String::try_from(value).ok()),
            transient: take("Transient").and_then(|value| bool::try_from(value).ok()),
            fragment_path: take("FragmentPath").and_then(|value| String::try_from(value).ok()),
            drop_in_paths: take("DropInPaths")
                .and_then(|value| Vec::<String>::try_from(value).ok()),
            active_state: take("ActiveState").and_then(|value| String::try_from(value).ok()),
            main_pid: None,
        }
    }
}

/// Judges the unit `unit_id` (as `GetUnitByPIDFD` named it) with its `properties`, for the
/// owner's process `owner_pid`, and returns the files it was loaded from, which must be checked
/// next: its unit file first, then its drop-ins.
///
/// # Errors
///
/// - [`OwnerError::WrongUnit`] when either name is not [`UNIT`];
/// - [`OwnerError::Transient`] when the unit was made at run time;
/// - [`OwnerError::NotActive`] when its `ActiveState` is not `active`;
/// - [`OwnerError::NotMainProcess`] when the owner is not its main process (or it has none);
/// - [`OwnerError::NoUnitFile`] when it has no unit file;
/// - [`OwnerError::Systemd`] with [`zbus::Error::InvalidReply`] when a property is missing or of
///   the wrong type, or there are more than 256 drop-ins.
pub(super) fn judge(
    unit_id: &str,
    properties: &Properties,
    owner_pid: u32,
) -> Result<Vec<String>, OwnerError> {
    let malformed = || OwnerError::Systemd(zbus::Error::InvalidReply);
    if unit_id != UNIT {
        return Err(OwnerError::WrongUnit {
            unit: unit_id.to_owned(),
        });
    }
    let id = properties.id.as_deref().ok_or_else(malformed)?;
    if id != UNIT {
        return Err(OwnerError::WrongUnit {
            unit: id.to_owned(),
        });
    }
    match properties.transient {
        Some(false) => {}
        Some(true) => return Err(OwnerError::Transient),
        None => return Err(malformed()),
    }
    let state = properties.active_state.as_deref().ok_or_else(malformed)?;
    if state != "active" {
        return Err(OwnerError::NotActive {
            state: state.to_owned(),
        });
    }
    if properties.main_pid != Some(owner_pid) {
        return Err(OwnerError::NotMainProcess);
    }
    let fragment = properties.fragment_path.as_ref().ok_or_else(malformed)?;
    if fragment.is_empty() {
        return Err(OwnerError::NoUnitFile);
    }
    let drop_ins = properties.drop_in_paths.as_ref().ok_or_else(malformed)?;
    if drop_ins.len() > MAX_DROP_INS {
        return Err(malformed());
    }
    Ok(std::iter::once(fragment).chain(drop_ins).cloned().collect())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn packaged() -> Properties {
        Properties {
            id: Some(UNIT.to_owned()),
            transient: Some(false),
            fragment_path: Some("/usr/lib/systemd/user/my-drived.service".to_owned()),
            drop_in_paths: Some(vec![
                "/usr/lib/systemd/user/service.d/10-timeout-abort.conf".to_owned(),
            ]),
            active_state: Some("active".to_owned()),
            main_pid: Some(OWNER),
        }
    }

    /// The owner's process in the tests.
    const OWNER: u32 = 4242;

    #[test]
    fn a_unit_that_is_not_active_is_refused() {
        for state in [
            "activating",
            "deactivating",
            "reloading",
            "failed",
            "inactive",
            "",
        ] {
            let properties = Properties {
                active_state: Some(state.to_owned()),
                ..packaged()
            };
            assert!(
                matches!(judge(UNIT, &properties, OWNER), Err(OwnerError::NotActive { state: named }) if named == state),
                "{state}"
            );
        }
    }

    /// A process of ours that moved itself into the unit's cgroup (`cgroup.procs`) is in the
    /// unit but is not its main process.
    #[test]
    fn an_owner_that_is_not_the_main_process_is_refused() {
        for main_pid in [Some(OWNER + 1), None] {
            let properties = Properties {
                main_pid,
                ..packaged()
            };
            assert!(
                matches!(
                    judge(UNIT, &properties, OWNER),
                    Err(OwnerError::NotMainProcess)
                ),
                "{main_pid:?}"
            );
        }
    }

    #[test]
    fn the_packaged_unit_names_its_file_and_drop_ins() {
        assert_eq!(
            judge(UNIT, &packaged(), OWNER).unwrap(),
            [
                "/usr/lib/systemd/user/my-drived.service",
                "/usr/lib/systemd/user/service.d/10-timeout-abort.conf"
            ]
        );
    }

    #[test]
    fn another_unit_is_refused() {
        for unit in ["app-org.kde.konsole-1234.scope", "my-drived@x.service", ""] {
            assert!(
                matches!(judge(unit, &packaged(), OWNER), Err(OwnerError::WrongUnit { unit: named }) if named == unit),
                "{unit}"
            );
        }
        // systemd named ours, but the unit's own id says otherwise.
        let other = Properties {
            id: Some("evil.service".to_owned()),
            ..packaged()
        };
        assert!(matches!(
            judge(UNIT, &other, OWNER),
            Err(OwnerError::WrongUnit { unit }) if unit == "evil.service"
        ));
    }

    #[test]
    fn a_transient_unit_is_refused() {
        let transient = Properties {
            transient: Some(true),
            // `systemd-run` writes the unit to the runtime folder.
            fragment_path: Some("/run/user/1000/systemd/transient/my-drived.service".to_owned()),
            ..packaged()
        };
        assert!(matches!(
            judge(UNIT, &transient, OWNER),
            Err(OwnerError::Transient)
        ));
    }

    #[test]
    fn a_unit_without_a_file_is_refused() {
        let fileless = Properties {
            fragment_path: Some(String::new()),
            ..packaged()
        };
        assert!(matches!(
            judge(UNIT, &fileless, OWNER),
            Err(OwnerError::NoUnitFile)
        ));
    }

    #[test]
    fn a_missing_or_mistyped_property_is_refused() {
        for properties in [
            Properties {
                id: None,
                ..packaged()
            },
            Properties {
                transient: None,
                ..packaged()
            },
            Properties {
                fragment_path: None,
                ..packaged()
            },
            Properties {
                drop_in_paths: None,
                ..packaged()
            },
            Properties {
                active_state: None,
                ..packaged()
            },
            Properties {
                drop_in_paths: Some(vec!["/etc/systemd/user/x.conf".to_owned(); 257]),
                ..packaged()
            },
        ] {
            assert!(
                matches!(
                    judge(UNIT, &properties, OWNER),
                    Err(OwnerError::Systemd(zbus::Error::InvalidReply))
                ),
                "{properties:?}"
            );
        }
    }

    fn variant<'a>(value: impl Into<zbus::Variant<'a>>) -> OwnedVariant {
        OwnedVariant::try_from(value.into()).unwrap()
    }

    #[test]
    fn properties_are_read_from_a_get_all_answer_by_type() {
        let mut map = HashMap::new();
        map.insert("Id".to_owned(), variant(UNIT));
        map.insert("Transient".to_owned(), variant(false));
        map.insert(
            "FragmentPath".to_owned(),
            variant("/usr/lib/systemd/user/my-drived.service"),
        );
        map.insert(
            "DropInPaths".to_owned(),
            variant(vec!["/etc/a.conf".to_owned()]),
        );
        map.insert("ActiveState".to_owned(), variant("active"));
        map.insert("Description".to_owned(), variant("x"));
        assert_eq!(
            Properties::from_map(map),
            Properties {
                id: Some(UNIT.to_owned()),
                transient: Some(false),
                fragment_path: Some("/usr/lib/systemd/user/my-drived.service".to_owned()),
                drop_in_paths: Some(vec!["/etc/a.conf".to_owned()]),
                active_state: Some("active".to_owned()),
                main_pid: None,
            }
        );
        // Of the wrong type: as missing.
        let mut map = HashMap::new();
        map.insert("Id".to_owned(), variant(7_u32));
        map.insert("Transient".to_owned(), variant("no"));
        assert_eq!(Properties::from_map(map), Properties::default());
    }

    proptest! {
        /// Whatever systemd answers, only our own, non-transient, active unit with the owner as
        /// its main process and a file passes, and then its files are exactly the fragment and
        /// the drop-ins.
        #[test]
        fn only_our_unit_with_a_file_passes(
            unit_id in prop_oneof![Just(UNIT.to_owned()), ".{0,20}"],
            id in proptest::option::of(prop_oneof![Just(UNIT.to_owned()), ".{0,20}"]),
            transient in proptest::option::of(any::<bool>()),
            fragment_path in proptest::option::of(".{0,30}"),
            drop_in_paths in proptest::option::of(proptest::collection::vec(".{0,20}", 0..4)),
            active_state in proptest::option::of(prop_oneof![Just("active".to_owned()), "[a-z]{0,12}"]),
            main_pid in proptest::option::of(prop_oneof![Just(OWNER), any::<u32>()]),
        ) {
            let properties = Properties {
                id, transient, fragment_path, drop_in_paths, active_state, main_pid,
            };
            if let Ok(files) = judge(&unit_id, &properties, OWNER) {
                prop_assert_eq!(&unit_id, UNIT);
                prop_assert_eq!(properties.id.as_deref(), Some(UNIT));
                prop_assert_eq!(properties.transient, Some(false));
                prop_assert_eq!(properties.active_state.as_deref(), Some("active"));
                prop_assert_eq!(properties.main_pid, Some(OWNER));
                let fragment = properties.fragment_path.clone().unwrap();
                prop_assert!(!fragment.is_empty());
                let mut expected = vec![fragment];
                expected.extend(properties.drop_in_paths.clone().unwrap());
                prop_assert_eq!(files, expected);
            }
        }
    }
}
