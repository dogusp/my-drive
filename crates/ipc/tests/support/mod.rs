//! What the integration tests share: a fake systemd user manager on the session bus and the unit
//! folder it names, a fake system manager on a second bus that vouches for it, and the owner
//! check told to trust both.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    dead_code,
    unreachable_pub,
    reason = "test helpers: a panic is how a test fails, and not every test file uses every one"
)]

use std::path::{Path, PathBuf};

use my_drive_ipc::{OwnerCheck, SystemBus, UnitFiles};
use my_drive_test_bus::{Answer, FakeSystemd, FakeUnit, TestBus, UnitFolder};

/// The packaged unit's first line, enough for a file the check only judges by owner and mode.
pub const UNIT_TEXT: &str = "[Service]\nExecStart=/usr/bin/my-drived\n";

/// A fake systemd on a test bus that names the daemon's unit, loaded from a file in a folder
/// the check trusts, and a fake system manager on its own bus that vouches for it.
pub struct Systemd {
    /// The user manager, on the session bus.
    pub fake: FakeSystemd,
    /// The bus standing in for the system bus.
    pub system_bus: TestBus,
    /// The system manager on it, naming the user manager's process `user@<uid>.service`.
    pub system: FakeSystemd,
    pub folder: UnitFolder,
    pub fragment: PathBuf,
}

impl Systemd {
    /// Serves the fake on `bus`, answering for every process: `my-drived.service`, not
    /// transient, active, from `<folder>/my-drived.service`; and the system manager on a new
    /// bus.
    pub async fn serve(bus: &TestBus) -> Self {
        let folder = unit_folder();
        let fragment = folder.write("my-drived.service", UNIT_TEXT).unwrap();
        let fake = FakeSystemd::serve(bus, Answer::Unit(FakeUnit::daemon(path(&fragment))))
            .await
            .unwrap();
        let (system_bus, system) = system_manager().await;
        Self {
            fake,
            system_bus,
            system,
            folder,
            fragment,
        }
    }

    /// The daemon's unit as the fake names it now.
    pub fn unit(&self) -> FakeUnit {
        FakeUnit::daemon(path(&self.fragment))
    }

    /// The owner check trusting this folder (and the owners of the folders above it) as the
    /// window trusts the system's, and the fake system bus as the window trusts the real one.
    pub fn check(&self) -> OwnerCheck {
        check_trusting(&self.folder, &self.system_bus)
    }
}

/// A bus standing in for the system bus, with a fake system manager that vouches for the user
/// manager.
pub async fn system_manager() -> (TestBus, FakeSystemd) {
    let bus = TestBus::builder().start_or_fail();
    let manager = FakeSystemd::serve(&bus, Answer::Unit(FakeUnit::user_manager()))
        .await
        .unwrap();
    (bus, manager)
}

/// A unit folder in this test binary's own target folder.
pub fn unit_folder() -> UnitFolder {
    UnitFolder::new_in(Path::new(env!("CARGO_TARGET_TMPDIR"))).unwrap()
}

/// `system_bus` as the system bus, its `org.freedesktop.systemd1` trusted when this user owns
/// it (a test cannot own a name as root).
pub fn system(system_bus: &TestBus) -> SystemBus {
    SystemBus::at(system_bus.address(), [rustix::process::geteuid().as_raw()])
}

/// The owner check trusting `folder` as the window trusts the system's unit folders, and
/// `system_bus` as the system bus.
pub fn check_trusting(folder: &UnitFolder, system_bus: &TestBus) -> OwnerCheck {
    OwnerCheck::systemd_trusting(
        UnitFiles::trusting(
            [folder.path().to_path_buf()],
            folder.owners().iter().copied(),
        ),
        system(system_bus),
    )
}

/// `path` as the text systemd would send.
pub fn path(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}
