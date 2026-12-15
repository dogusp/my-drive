//! A fake systemd manager on a [`crate::TestBus`]: `org.freedesktop.systemd1` answering
//! `GetUnitByPIDFD` and the properties of the unit it names, as the owner check of the daemon's
//! name asks them (ARCHITECTURE §4). What it answers is set by the test and can change while it
//! runs.
//!
//! The same fake plays both managers the check asks: the user's, on the session bus, naming the
//! daemon's unit ([`FakeUnit::daemon`]); and the system's, on a second bus standing in for the
//! system bus, vouching for the first ([`FakeUnit::user_manager`]).

use std::{
    os::fd::{AsFd as _, AsRawFd as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use zbus::{Connection, OwnedFd, OwnedObjectPath, interface};

use crate::{Error, TestBus};

/// The name the user manager owns on the session bus.
pub const SYSTEMD_NAME: &str = "org.freedesktop.systemd1";

/// Where the fake serves the unit it names.
const UNIT_PATH: &str = "/org/freedesktop/systemd1/unit/fake_2eservice";

/// A path the fake names for [`Answer::UnitGone`], with nothing served there.
const GONE_PATH: &str = "/org/freedesktop/systemd1/unit/gone_2eservice";

/// A unit as the fake describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeUnit {
    /// Its id, which `GetUnitByPIDFD` also returns.
    pub id: String,
    /// Its `Transient` property.
    pub transient: bool,
    /// Its `FragmentPath` property.
    pub fragment_path: String,
    /// Its `DropInPaths` property.
    pub drop_in_paths: Vec<String>,
    /// Its `ActiveState` property.
    pub active_state: String,
    /// Its `MainPID` (`org.freedesktop.systemd1.Service`); `None` for the process of the last
    /// pidfd the fake was asked about, as for a unit whose main process asked.
    pub main_pid: Option<u32>,
}

impl FakeUnit {
    /// `my-drived.service` loaded from `fragment_path`, not transient, without drop-ins.
    #[must_use]
    pub fn daemon(fragment_path: impl Into<String>) -> Self {
        Self {
            id: "my-drived.service".to_owned(),
            transient: false,
            fragment_path: fragment_path.into(),
            drop_in_paths: Vec::new(),
            active_state: "active".to_owned(),
            main_pid: None,
        }
    }

    /// `user@<uid>.service` of the calling user, as the system manager names the unit of a
    /// user's manager, active, with the process asked about as its main process.
    #[must_use]
    pub fn user_manager() -> Self {
        Self {
            id: format!("user@{}.service", rustix::process::geteuid().as_raw()),
            transient: false,
            fragment_path: "/usr/lib/systemd/system/user@.service".to_owned(),
            drop_in_paths: Vec::new(),
            active_state: "active".to_owned(),
            main_pid: None,
        }
    }
}

/// What `GetUnitByPIDFD` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The unit, whatever process the pidfd pins.
    Unit(FakeUnit),
    /// `org.freedesktop.systemd1.NoUnitForPID`, as for a process in no unit.
    NoUnit,
    /// `org.freedesktop.systemd1.NoSuchProcess`, as for a process that exited.
    ProcessGone,
    /// `org.freedesktop.DBus.Error.UnknownMethod`, as systemd before 253.
    TooOld,
    /// A unit whose object is gone by the time its properties are read
    /// (`org.freedesktop.DBus.Error.UnknownObject`).
    UnitGone,
    /// Nothing, ever: the call waits until the caller gives up.
    Silent,
}

#[derive(Debug)]
struct State {
    answer: Answer,
    /// The process ids of the pidfds received, in order.
    asked: Vec<i32>,
}

/// The fake manager, serving until dropped.
#[derive(Debug)]
pub struct FakeSystemd {
    connection: Connection,
    state: Arc<Mutex<State>>,
}

impl FakeSystemd {
    /// Serves the fake on `bus` and takes [`SYSTEMD_NAME`].
    ///
    /// # Errors
    ///
    /// [`Error::Bus`] when it cannot connect, serve its objects or take the name.
    pub async fn serve(bus: &TestBus, answer: Answer) -> Result<Self, Error> {
        let connection = bus.connect().await?;
        let state = Arc::new(Mutex::new(State {
            answer,
            asked: Vec::new(),
        }));
        let objects = connection.object_server();
        objects
            .at(
                "/org/freedesktop/systemd1",
                Manager {
                    state: Arc::clone(&state),
                },
            )
            .await
            .map_err(Error::Bus)?;
        objects
            .at(
                UNIT_PATH,
                Unit {
                    state: Arc::clone(&state),
                },
            )
            .await
            .map_err(Error::Bus)?;
        objects
            .at(
                UNIT_PATH,
                Service {
                    state: Arc::clone(&state),
                },
            )
            .await
            .map_err(Error::Bus)?;
        connection
            .request_name(SYSTEMD_NAME)
            .await
            .map_err(Error::Bus)?;
        Ok(Self { connection, state })
    }

    /// Answers `answer` from now on.
    pub fn set(&self, answer: Answer) {
        self.lock().answer = answer;
    }

    /// The process ids of the pidfds `GetUnitByPIDFD` received, in order.
    #[must_use]
    pub fn asked(&self) -> Vec<i32> {
        self.lock().asked.clone()
    }

    /// The fake's connection to the bus.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// systemd's errors, as the fake answers them.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.systemd1")]
enum SystemdError {
    #[zbus(error)]
    ZBus(zbus::Error),
    #[allow(clippy::upper_case_acronyms, reason = "systemd's own error name")]
    NoUnitForPID(String),
    NoSuchProcess(String),
}

struct Manager {
    state: Arc<Mutex<State>>,
}

#[interface(name = "org.freedesktop.systemd1.Manager", spawn = true)]
impl Manager {
    /// `GetUnitByPIDFD(h pidfd) → (o unit, s unit_id, ay invocation_id)`.
    #[zbus(name = "GetUnitByPIDFD")]
    async fn get_unit_by_pidfd(
        &self,
        pidfd: OwnedFd,
    ) -> Result<(OwnedObjectPath, String, Vec<u8>), SystemdError> {
        let pid = pidfd_pid(pidfd.as_fd().as_raw_fd());
        let answer = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.asked.push(pid.unwrap_or(-1));
            state.answer.clone()
        };
        let Some(pid) = pid else {
            return Err(SystemdError::ZBus(zbus::Error::FDO(Box::new(
                zbus::fdo::Error::InvalidArgs("not a pidfd".to_owned()),
            ))));
        };
        let path = |path: &str| OwnedObjectPath::try_from(path).map_err(SystemdError::ZBus);
        match answer {
            Answer::Unit(unit) => Ok((path(UNIT_PATH)?, unit.id, vec![0; 16])),
            Answer::UnitGone => Ok((path(GONE_PATH)?, "my-drived.service".to_owned(), Vec::new())),
            Answer::NoUnit => Err(SystemdError::NoUnitForPID(format!(
                "PID {pid} does not belong to any loaded unit."
            ))),
            Answer::ProcessGone => Err(SystemdError::NoSuchProcess(
                "The process has already exited.".to_owned(),
            )),
            Answer::TooOld => Err(SystemdError::ZBus(zbus::Error::FDO(Box::new(
                zbus::fdo::Error::UnknownMethod("Unknown method GetUnitByPIDFD".to_owned()),
            )))),
            Answer::Silent => std::future::pending().await,
        }
    }
}

struct Unit {
    state: Arc<Mutex<State>>,
}

/// The unit the fake describes now: the one of [`Answer::Unit`], or a daemon's without a file.
fn current_unit(state: &Mutex<State>) -> FakeUnit {
    match &state.lock().unwrap_or_else(PoisonError::into_inner).answer {
        Answer::Unit(unit) => unit.clone(),
        _ => FakeUnit::daemon(""),
    }
}

impl Unit {
    fn unit(&self) -> FakeUnit {
        current_unit(&self.state)
    }
}

/// `org.freedesktop.systemd1.Service` on the same object: only `MainPID` is read.
struct Service {
    state: Arc<Mutex<State>>,
}

#[interface(name = "org.freedesktop.systemd1.Service")]
impl Service {
    #[zbus(property, name = "MainPID")]
    fn main_pid(&self) -> u32 {
        let unit = current_unit(&self.state);
        let last = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .asked
            .last()
            .copied();
        unit.main_pid
            .or_else(|| last.and_then(|pid| u32::try_from(pid).ok()))
            .unwrap_or(0)
    }
}

#[interface(name = "org.freedesktop.systemd1.Unit")]
impl Unit {
    #[zbus(property)]
    fn id(&self) -> String {
        self.unit().id
    }

    #[zbus(property)]
    fn transient(&self) -> bool {
        self.unit().transient
    }

    #[zbus(property)]
    fn fragment_path(&self) -> String {
        self.unit().fragment_path
    }

    #[zbus(property)]
    fn drop_in_paths(&self) -> Vec<String> {
        self.unit().drop_in_paths
    }

    #[zbus(property)]
    fn active_state(&self) -> String {
        self.unit().active_state
    }

    /// One property of many the real unit has, which the check does not read.
    #[zbus(property)]
    fn description(&self) -> String {
        format!("a fake unit of {}", self.unit().id)
    }
}

/// The process id a pidfd pins, from its `/proc/self/fdinfo`; `None` for any other descriptor
/// or a process that is gone.
fn pidfd_pid(fd: i32) -> Option<i32> {
    let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|value| value.trim().parse::<i32>().ok())
        .filter(|&pid| pid > 0)
}

/// A folder for unit files in a test, and the owners to trust for it: the folder and every one
/// above it belong to root or to these users, so an owner check told to trust them judges the
/// rest of its rules (the file's own owner and mode, links, drop-ins) as it would under `/usr`.
#[derive(Debug)]
pub struct UnitFolder {
    dir: tempfile::TempDir,
    owners: Vec<u32>,
}

impl UnitFolder {
    /// A new, empty folder (mode 0755) inside `parent`, which should be the test's own target
    /// folder (`CARGO_TARGET_TMPDIR`): `/tmp` is writable by everyone.
    ///
    /// # Errors
    ///
    /// [`Error::Files`] when it cannot be made or its parents cannot be read;
    /// [`Error::UntrustedUnitFolder`] when a folder above it may be written by its group or
    /// everyone without being sticky: the owner check
    /// would refuse every file in it, so the test could not mean what it says. That happens
    /// when the target folder was made under `umask 002`; the message names the folder.
    pub fn new_in(parent: &Path) -> Result<Self, Error> {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let dir = tempfile::Builder::new()
            .prefix("units-")
            .tempdir_in(parent)
            .map_err(Error::Files)?;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))
            .map_err(Error::Files)?;
        let mut owners = Vec::new();
        for folder in dir.path().ancestors() {
            let metadata = std::fs::metadata(folder).map_err(Error::Files)?;
            let mode = metadata.mode() & 0o7777;
            if mode & 0o022 != 0 && mode & 0o1000 == 0 {
                return Err(Error::UntrustedUnitFolder(format!(
                    "{} may be written by its group or by everyone (mode {mode:o}), so the owner \
                     check refuses every unit file below it: run `chmod go-w` on it (it was \
                     probably made under umask 002), or give the tests a target folder that is \
                     not",
                    folder.display()
                )));
            }
            if !owners.contains(&metadata.uid()) {
                owners.push(metadata.uid());
            }
        }
        Ok(Self { dir, owners })
    }

    /// The folder.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The users that own it and the folders above it.
    #[must_use]
    pub fn owners(&self) -> &[u32] {
        &self.owners
    }

    /// Writes `name` in the folder, mode 0644, and returns its path.
    ///
    /// # Errors
    ///
    /// [`Error::Files`] when it cannot be written.
    pub fn write(&self, name: &str, text: &str) -> Result<PathBuf, Error> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(Error::Files)?;
        }
        std::fs::write(&path, text).map_err(Error::Files)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .map_err(Error::Files)?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pidfd_names_its_process_and_other_descriptors_nothing() {
        let file = std::fs::File::open("/proc/self/stat").unwrap();
        assert_eq!(pidfd_pid(file.as_raw_fd()), None);
        assert_eq!(pidfd_pid(-1), None);
    }

    /// Under a folder others may write to (as one made under `umask 002`), the folder is
    /// refused with a message that names it.
    #[test]
    fn a_unit_folder_below_a_folder_others_may_write_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = tempfile::Builder::new()
            .prefix("umask-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .unwrap();
        std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        let error = UnitFolder::new_in(base.path()).unwrap_err().to_string();
        assert!(
            error.contains(&base.path().display().to_string()),
            "{error}"
        );
        assert!(error.contains("775"), "{error}");
        assert!(error.contains("umask 002"), "{error}");
    }

    #[test]
    fn a_unit_folder_knows_who_owns_its_parents() {
        // `/tmp` is sticky, so it passes; the folder made in it is 0755.
        let folder = UnitFolder::new_in(&std::env::temp_dir()).unwrap();
        let path = folder.write("a/b.service", "[Service]\n").unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "[Service]\n");
        assert_ne!(folder.owners(), []);
    }
}
