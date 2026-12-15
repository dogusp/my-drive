//! The owner check end to end on a private bus, with a fake systemd user manager and a fake system
//! manager on a second bus that vouches for it: what passes, every way it fails closed, the
//! pinning of calls to the checked unique name, and the re-check when the name changes owner.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

mod support;

use std::{io, os::unix::fs::PermissionsExt as _, time::Duration};

use my_drive_ipc::{
    BUS_NAME, DaemonClient, DaemonInterface, Error, FileDistrust, OwnerCheck, OwnerError,
    SystemBus, UnitFiles, Verification, serve,
};
use my_drive_test_bus::{
    Answer, FakeSystemd, FakeUnit, TestBus, wait_for_owner, wait_until_unowned,
};
use support::{Systemd, path};
use zbus::Connection;

const TIMEOUT: Duration = Duration::from_secs(10);

/// A unit file, its drop-ins, and the reason the first bad one must be refused for.
type Case = (String, Vec<String>, fn(&FileDistrust) -> bool);

/// This process's id, which the fake systemd sees through the pidfd of every daemon served here.
fn our_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap()
}

/// A bus with a fake systemd and a daemon served in this process.
async fn daemon_on_bus() -> (TestBus, Systemd, Connection, Connection) {
    let bus = TestBus::builder().start_or_fail();
    let systemd = Systemd::serve(&bus).await;
    let daemon = bus.connect().await.unwrap();
    let registration = serve(&daemon, DaemonInterface::for_tests("1.0.0"))
        .await
        .unwrap();
    // The registration holds nothing but the connection; dropping it keeps the name.
    drop(registration);
    let client = bus.connect().await.unwrap();
    wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    (bus, systemd, daemon, client)
}

async fn refused(systemd: &Systemd, client: &Connection) -> OwnerError {
    match systemd.check().check(client, None).await {
        Ok(owner) => panic!("the check passed: {owner:?}"),
        Err(error) => error,
    }
}

#[tokio::test]
async fn our_daemon_in_its_unit_passes_and_is_called_by_its_unique_name() {
    let (_bus, systemd, daemon, client) = daemon_on_bus().await;
    let owner = systemd.check().check(&client, None).await.unwrap();
    assert_eq!(owner.verification(), Verification::SystemdUnit);
    assert_eq!(owner.unique_name(), daemon.unique_name().unwrap());
    // systemd was asked about the daemon's own process, through its pidfd.
    assert_eq!(systemd.fake.asked(), [our_pid()]);
    let reader = DaemonClient::new(&client, owner).await.unwrap();
    assert_eq!(reader.version().await.unwrap(), "1.0.0");
}

#[tokio::test]
async fn drop_ins_in_the_trusted_folder_pass() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let drop_in = systemd
        .folder
        .write("my-drived.service.d/10-local.conf", "[Service]\n")
        .unwrap();
    systemd.fake.set(Answer::Unit(FakeUnit {
        drop_in_paths: vec![path(&drop_in)],
        ..systemd.unit()
    }));
    systemd.check().check(&client, None).await.unwrap();
}

/// A checked owner is not checked again while it owns the name; a new owner is.
#[tokio::test]
async fn a_known_owner_is_not_asked_about_again_and_a_new_one_is() {
    let (bus, systemd, daemon, client) = daemon_on_bus().await;
    let check = systemd.check();
    let owner = check.check(&client, None).await.unwrap();
    let again = check.check(&client, Some(&owner)).await.unwrap();
    assert_eq!(again, owner);
    assert_eq!(systemd.fake.asked().len(), 1);

    drop(daemon);
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
    let result = check.check(&client, Some(&owner)).await;
    assert!(matches!(result, Err(OwnerError::NotRunning)), "{result:?}");

    let second = bus.connect().await.unwrap();
    let _registration = serve(&second, DaemonInterface::for_tests("2.0.0"))
        .await
        .unwrap();
    let new = check.check(&client, Some(&owner)).await.unwrap();
    assert_ne!(new, owner);
    assert_eq!(new.unique_name(), second.unique_name().unwrap());
    assert_eq!(systemd.fake.asked().len(), 2);
}

/// Calls go to the checked unique name: a program that takes the well-known name after the
/// owner left gets none of them.
#[tokio::test]
async fn calls_stay_with_the_checked_owner_when_another_takes_the_name() {
    let (bus, systemd, daemon, client) = daemon_on_bus().await;
    let owner = systemd.check().check(&client, None).await.unwrap();
    let reader = DaemonClient::new(&client, owner).await.unwrap();
    assert_eq!(reader.version().await.unwrap(), "1.0.0");

    drop(daemon);
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
    let squatter = bus.connect().await.unwrap();
    let _registration = serve(&squatter, DaemonInterface::for_tests("squatter"))
        .await
        .unwrap();
    wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();

    let result = reader.version().await;
    assert!(matches!(result, Err(Error::NotRunning)), "{result:?}");
}

#[tokio::test]
async fn nobody_owning_the_name_is_not_running() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = Systemd::serve(&bus).await;
    let client = bus.connect().await.unwrap();
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::NotRunning
    ));
    assert_eq!(systemd.fake.asked(), []);
}

#[tokio::test]
async fn a_transient_unit_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::Unit(FakeUnit {
        transient: true,
        ..systemd.unit()
    }));
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::Transient
    ));
}

#[tokio::test]
async fn another_unit_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::Unit(FakeUnit {
        id: "app-org.kde.konsole-4242.scope".to_owned(),
        ..systemd.unit()
    }));
    let error = refused(&systemd, &client).await;
    assert!(
        matches!(&error, OwnerError::WrongUnit { unit } if unit == "app-org.kde.konsole-4242.scope"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_process_in_no_unit_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::NoUnit);
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::NoUnit
    ));
}

#[tokio::test]
async fn a_unit_gone_while_it_is_checked_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::UnitGone);
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::UnitGone
    ));
}

#[tokio::test]
async fn a_unit_without_a_file_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::Unit(FakeUnit::daemon("")));
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::NoUnitFile
    ));
}

#[tokio::test]
async fn a_systemd_older_than_253_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::TooOld);
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::SystemdTooOld
    ));
}

#[tokio::test]
async fn a_systemd_that_does_not_answer_is_refused_in_time() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::Silent);
    let check = systemd.check().with_timeout(Duration::from_millis(300));
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(TIMEOUT, check.check(&client, None))
        .await
        .unwrap();
    assert!(matches!(result, Err(OwnerError::TimedOut)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// The bound is on the whole check, not on each question: a system manager that never answers
/// stops it the same way.
#[tokio::test]
async fn a_system_manager_that_does_not_answer_is_refused_in_time() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.system.set(Answer::Silent);
    let check = systemd.check().with_timeout(Duration::from_millis(300));
    let result = tokio::time::timeout(TIMEOUT, check.check(&client, None))
        .await
        .unwrap();
    assert!(matches!(result, Err(OwnerError::TimedOut)), "{result:?}");
}

/// The owner's process exits while it is checked: systemd says `NoSuchProcess`, which means
/// the daemon is not running, not that it is someone else.
#[tokio::test]
async fn an_owner_whose_process_is_gone_is_not_running() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    systemd.fake.set(Answer::ProcessGone);
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::NotRunning
    ));
}

#[tokio::test]
async fn a_unit_that_is_not_active_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    for state in ["deactivating", "failed", "reloading"] {
        systemd.fake.set(Answer::Unit(FakeUnit {
            active_state: state.to_owned(),
            ..systemd.unit()
        }));
        let error = refused(&systemd, &client).await;
        assert!(
            matches!(&error, OwnerError::NotActive { state: named } if named == state),
            "{state}: {error:?}"
        );
    }
}

/// A unit still `activating` (a `Type=dbus` unit, a moment before systemd sees the name taken)
/// is asked again until it is active, within the check's bound.
#[tokio::test]
async fn an_activating_unit_is_waited_for_within_the_bound() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let activating = FakeUnit {
        active_state: "activating".to_owned(),
        ..systemd.unit()
    };
    systemd.fake.set(Answer::Unit(activating.clone()));
    let check = systemd.check();
    let waiting = tokio::spawn({
        let client = client.clone();
        async move { check.check(&client, None).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());
    systemd.fake.set(Answer::Unit(systemd.unit()));
    let owner = waiting.await.unwrap().unwrap();
    assert_eq!(owner.verification(), Verification::SystemdUnit);

    // Never active: the bound ends it.
    systemd.fake.set(Answer::Unit(activating));
    let result = systemd
        .check()
        .with_timeout(Duration::from_millis(300))
        .check(&client, None)
        .await;
    assert!(matches!(result, Err(OwnerError::TimedOut)), "{result:?}");
}

/// A process of ours in the unit's cgroup that is not its main process (one that moved itself
/// in through `cgroup.procs`) is refused.
#[tokio::test]
async fn an_owner_that_is_not_the_units_main_process_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    for main_pid in [1, u32::try_from(our_pid()).unwrap() + 1, 0] {
        systemd.fake.set(Answer::Unit(FakeUnit {
            main_pid: Some(main_pid),
            ..systemd.unit()
        }));
        let error = refused(&systemd, &client).await;
        assert!(
            matches!(error, OwnerError::NotMainProcess),
            "{main_pid}: {error:?}"
        );
    }
}

/// Anyone of our user can own `org.freedesktop.systemd1` on the session bus. Without the system
/// manager's word for it, even a fake that names our unit perfectly is not believed.
#[tokio::test]
async fn a_user_manager_the_system_does_not_vouch_for_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let ours = rustix::process::geteuid().as_raw();
    let cases: [(Answer, &str); 5] = [
        // The session's systemd1 runs in another unit of the system's, as a program of ours
        // does (its login session's scope).
        (
            Answer::Unit(FakeUnit {
                id: "session-2.scope".to_owned(),
                ..FakeUnit::user_manager()
            }),
            "another unit",
        ),
        // Another user's manager.
        (
            Answer::Unit(FakeUnit {
                id: format!("user@{}.service", ours + 1),
                ..FakeUnit::user_manager()
            }),
            "another user's manager",
        ),
        // In `user@<uid>.service`, but not its main process.
        (
            Answer::Unit(FakeUnit {
                main_pid: Some(1),
                ..FakeUnit::user_manager()
            }),
            "not the main process",
        ),
        (Answer::NoUnit, "in no unit"),
        (Answer::UnitGone, "unit gone"),
    ];
    for (answer, what) in cases {
        systemd.system.set(answer);
        let error = refused(&systemd, &client).await;
        assert!(
            matches!(error, OwnerError::ManagerNotVouched),
            "{what}: {error:?}"
        );
    }
    // A system systemd older than 253 says so.
    systemd.system.set(Answer::TooOld);
    assert!(matches!(
        refused(&systemd, &client).await,
        OwnerError::SystemdTooOld
    ));
    // The session fake was never asked about the daemon: nothing goes to an unvouched manager.
    assert_eq!(systemd.fake.asked(), []);
}

/// On the system bus only root can own `org.freedesktop.systemd1`: an owner of another user is
/// not believed, whatever it answers.
#[tokio::test]
async fn a_system_manager_not_owned_by_root_is_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let ours = rustix::process::geteuid().as_raw();
    let check = OwnerCheck::systemd_trusting(
        UnitFiles::trusting(
            [systemd.folder.path().to_path_buf()],
            systemd.folder.owners().iter().copied(),
        ),
        SystemBus::at(systemd.system_bus.address(), [ours.wrapping_add(1)]),
    );
    let result = check.check(&client, None).await;
    assert!(
        matches!(result, Err(OwnerError::ManagerNotVouched)),
        "{result:?}"
    );
    assert_eq!(systemd.system.asked(), []);
}

#[tokio::test]
async fn without_a_system_manager_or_a_system_bus_nothing_is_believed() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    // A system bus where nobody owns `org.freedesktop.systemd1`.
    let empty = TestBus::builder().start_or_fail();
    let result = support::check_trusting(&systemd.folder, &empty)
        .check(&client, None)
        .await;
    assert!(
        matches!(result, Err(OwnerError::ManagerNotVouched)),
        "{result:?}"
    );
    // No system bus at all.
    let gone = std::env::temp_dir().join("my-drive-no-system-bus-here");
    let check = OwnerCheck::systemd_trusting(
        UnitFiles::trusting(
            [systemd.folder.path().to_path_buf()],
            systemd.folder.owners().iter().copied(),
        ),
        SystemBus::at(format!("unix:path={}", gone.display()), [0]),
    );
    let result = check.check(&client, None).await;
    assert!(
        matches!(result, Err(OwnerError::SystemBus(_))),
        "{result:?}"
    );
}

/// The user manager is vouched for once per bus connection and manager: a new owner of the
/// daemon's name does not ask the system again, a new user manager does.
#[tokio::test]
async fn the_user_manager_is_vouched_for_once_per_manager() {
    let (bus, systemd, daemon, client) = daemon_on_bus().await;
    let check = systemd.check();
    let first = check.check(&client, None).await.unwrap();
    assert_eq!(systemd.system.asked(), [our_pid()]);

    drop(daemon);
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
    let second = bus.connect().await.unwrap();
    let second_registration = serve(&second, DaemonInterface::for_tests("2.0.0"))
        .await
        .unwrap();
    let new = check.check(&client, Some(&first)).await.unwrap();
    assert_ne!(new, first);
    assert_eq!(systemd.system.asked().len(), 1);
    assert_eq!(systemd.fake.asked().len(), 2);

    // The user manager restarts: its new connection is vouched for again.
    let Systemd {
        fake,
        system_bus: _system_bus,
        system,
        folder: _folder,
        fragment,
    } = systemd;
    drop(fake);
    wait_until_unowned(&client, "org.freedesktop.systemd1", TIMEOUT)
        .await
        .unwrap();
    let _restarted = FakeSystemd::serve(&bus, Answer::Unit(FakeUnit::daemon(path(&fragment))))
        .await
        .unwrap();
    let third = bus.connect().await.unwrap();
    drop((second_registration, second));
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
    let _registration = serve(&third, DaemonInterface::for_tests("3.0.0"))
        .await
        .unwrap();
    check.check(&client, Some(&new)).await.unwrap();
    assert_eq!(system.asked().len(), 2);
}

/// A checked owner belongs to its bus: on another bus it is neither reused by the check nor
/// accepted by a client.
#[tokio::test]
async fn a_checked_owner_is_valid_on_its_own_bus_only() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let owner = systemd.check().check(&client, None).await.unwrap();
    let (_other_bus, other_systemd, _other_daemon, other_client) = daemon_on_bus().await;
    assert!(owner.is_on(&client));
    assert!(!owner.is_on(&other_client));
    let result = DaemonClient::new(&other_client, owner.clone()).await;
    assert!(
        matches!(result, Err(Error::NotOurs(OwnerError::OtherBus))),
        "{result:?}"
    );
    // Given as known on the other bus, it is ignored and the owner there is checked.
    let there = other_systemd
        .check()
        .check(&other_client, Some(&owner))
        .await
        .unwrap();
    assert!(there.is_on(&other_client));
    assert_eq!(other_systemd.fake.asked().len(), 1);
}

#[tokio::test]
async fn a_session_without_systemd_is_refused() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::for_tests("1.0.0"))
        .await
        .unwrap();
    let client = bus.connect().await.unwrap();
    let folder = support::unit_folder();
    let (system_bus, _system) = support::system_manager().await;
    let result = support::check_trusting(&folder, &system_bus)
        .check(&client, None)
        .await;
    assert!(matches!(result, Err(OwnerError::NoSystemd)), "{result:?}");
}

/// A unit file or drop-in the check cannot trust: outside the folders, writable by others,
/// missing, or a link out of the folder.
#[tokio::test]
async fn unit_files_the_system_did_not_install_are_refused() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let elsewhere = support::unit_folder();
    let outside = elsewhere
        .write("my-drived.service", support::UNIT_TEXT)
        .unwrap();
    let writable = systemd
        .folder
        .write("writable/my-drived.service", support::UNIT_TEXT)
        .unwrap();
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o666)).unwrap();
    let link = systemd.folder.path().join("linked.service");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let missing = systemd.folder.path().join("missing.service");

    let cases: [Case; 5] = [
        (path(&outside), vec![], |reason| {
            *reason == FileDistrust::OutsideFolders
        }),
        (path(&writable), vec![], |reason| {
            matches!(reason, FileDistrust::WritableByOthers { mode: 0o666, .. })
        }),
        (path(&missing), vec![], |reason| {
            matches!(
                reason,
                FileDistrust::Unreadable {
                    kind: io::ErrorKind::NotFound,
                    ..
                }
            )
        }),
        // A drop-in outside the folders, with a good unit file.
        (path(&systemd.fragment), vec![path(&outside)], |reason| {
            *reason == FileDistrust::OutsideFolders
        }),
        (
            path(&systemd.fragment),
            vec!["my-drived.service.d/x.conf".to_owned()],
            |reason| *reason == FileDistrust::NotNormal,
        ),
    ];
    for (fragment, drop_ins, expected) in cases {
        systemd.fake.set(Answer::Unit(FakeUnit {
            fragment_path: fragment.clone(),
            drop_in_paths: drop_ins.clone(),
            ..systemd.unit()
        }));
        match refused(&systemd, &client).await {
            OwnerError::UntrustedFile { path, reason } => {
                assert!(expected(&reason), "{fragment} {drop_ins:?}: {reason:?}");
                let failed = drop_ins.first().unwrap_or(&fragment);
                assert_eq!(path.to_str(), Some(failed.as_str()));
            }
            other => panic!("{fragment} {drop_ins:?}: {other:?}"),
        }
    }
    // The link itself lies in the trusted folder and passes, as a root-owned link into a
    // root-owned folder would (the other folder has the same owners here).
    systemd
        .fake
        .set(Answer::Unit(FakeUnit::daemon(path(&link))));
    systemd.check().check(&client, None).await.unwrap();
}

/// The system's own file rules ([`UnitFiles::system`]), against a unit folder the user owns:
/// refused. (The test's system bus stands in for the real one, which a test does not ask.)
#[tokio::test]
async fn the_system_rules_refuse_a_unit_the_user_owns() {
    let (_bus, systemd, _daemon, client) = daemon_on_bus().await;
    let result =
        OwnerCheck::systemd_trusting(UnitFiles::system(), support::system(&systemd.system_bus))
            .check(&client, None)
            .await;
    assert!(
        matches!(
            result,
            Err(OwnerError::UntrustedFile {
                reason: FileDistrust::OutsideFolders,
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(systemd.fake.asked(), [our_pid()]);
}

#[cfg(all(debug_assertions, feature = "dev-unchecked-daemon"))]
#[tokio::test]
async fn a_development_build_can_accept_an_owner_unchecked() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::for_tests("dev"))
        .await
        .unwrap();
    let client = bus.connect().await.unwrap();
    let owner = OwnerCheck::unchecked_for_development()
        .check(&client, None)
        .await
        .unwrap();
    assert_eq!(owner.verification(), Verification::UncheckedForDevelopment);
    assert_eq!(owner.unique_name(), daemon.unique_name().unwrap());
    let reader = DaemonClient::new(&client, owner).await.unwrap();
    assert_eq!(reader.version().await.unwrap(), "dev");
}
