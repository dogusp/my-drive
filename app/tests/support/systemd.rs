//! The user's systemd manager for the window's integration tests: the fake from
//! `my-drive-test-bus`, naming `my-drived.service` for every process, loaded from a unit file in
//! a folder the owner check is told to trust as it trusts the system's; and the same fake on a
//! second bus standing in for the system bus, vouching for the first as the system's manager
//! does (ARCHITECTURE §4).

use std::path::{Path, PathBuf};

use my_drive_ipc::{OwnerCheck, SystemBus, UnitFiles};
use my_drive_test_bus::{Answer, FakeSystemd, FakeUnit, TestBus, UnitFolder};

/// A fake systemd, the unit folder it names, and the fake system manager vouching for it.
#[derive(Debug)]
pub struct Systemd {
    pub fake: FakeSystemd,
    pub system: SystemManager,
    pub folder: UnitFolder,
    pub fragment: PathBuf,
}

/// A bus standing in for the system bus, with a fake system manager on it that names the user
/// manager's process `user@<uid>.service`.
#[derive(Debug)]
pub struct SystemManager {
    pub bus: TestBus,
    pub fake: FakeSystemd,
}

impl SystemManager {
    /// Starts the bus and serves the fake on it.
    ///
    /// # Panics
    ///
    /// When either cannot be set up: a test fails then.
    pub async fn start() -> Self {
        let bus = TestBus::builder().start_or_fail();
        let fake = FakeSystemd::serve(&bus, Answer::Unit(FakeUnit::user_manager()))
            .await
            .expect("cannot serve the fake system manager");
        Self { bus, fake }
    }

    /// The bus as the check's system bus, its `org.freedesktop.systemd1` trusted when this user
    /// owns it (a test cannot own a name as root).
    pub fn system_bus(&self) -> SystemBus {
        SystemBus::at(self.bus.address(), [rustix::process::geteuid().as_raw()])
    }
}

impl Systemd {
    /// Serves the fake on `bus`; its unit file is in a folder under `target_tmp` (the test's
    /// `CARGO_TARGET_TMPDIR`, whose parents are not writable by everyone, unlike `/tmp`); and
    /// the system manager on a bus of its own.
    ///
    /// # Panics
    ///
    /// When the folder or the fakes cannot be set up: a test fails then.
    pub async fn serve(bus: &TestBus, target_tmp: &Path) -> Self {
        let folder = UnitFolder::new_in(target_tmp).expect("cannot make the unit folder");
        let fragment = folder
            .write(
                "my-drived.service",
                "[Service]\nExecStart=/usr/bin/my-drived\n",
            )
            .expect("cannot write the unit file");
        let unit = FakeUnit::daemon(fragment.to_string_lossy());
        let fake = FakeSystemd::serve(bus, Answer::Unit(unit))
            .await
            .expect("cannot serve the fake systemd");
        Self {
            fake,
            system: SystemManager::start().await,
            folder,
            fragment,
        }
    }

    /// The daemon's unit as the fake names it by default.
    pub fn unit(&self) -> FakeUnit {
        FakeUnit::daemon(self.fragment.to_string_lossy())
    }

    /// The owner check trusting the fake's unit folder and the fake system bus.
    pub fn check(&self) -> OwnerCheck {
        check_trusting(
            self.folder.path(),
            self.folder.owners(),
            self.system.system_bus(),
        )
    }
}

/// The owner check trusting `folder`, everything on the way to it owned by one of `owners`, with
/// `system` as the system bus.
pub fn check_trusting(folder: &Path, owners: &[u32], system: SystemBus) -> OwnerCheck {
    OwnerCheck::systemd_trusting(
        UnitFiles::trusting([folder.to_path_buf()], owners.iter().copied()),
        system,
    )
}
