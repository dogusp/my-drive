//! A private D-Bus session bus for my-drive's tests.
//!
//! [`TestBus`] runs its own `dbus-daemon` with a generated configuration in a temporary folder:
//! nothing reaches the user's real session bus, no installed service can be activated on it, and
//! the bus and its folder go away when the [`TestBus`] is dropped. Services registered with
//! [`Builder::activatable`] are started by the bus through D-Bus activation, as on a real
//! desktop.
//!
//! [`SilentListener`] is the opposite: a socket that accepts connections and never answers, for
//! testing what a program does when its bus hangs.
//!
//! [`keyring`] runs a real Secret Service (GNOME Keyring) on a [`TestBus`], with a throw-away
//! home folder and a fake password dialog, [`keyring::FakePrompter`].
//!
//! [`FakeSystemd`] plays the user's systemd manager on a [`TestBus`], for the check of who owns
//! the daemon's name, and [`UnitFolder`] holds the unit files it names.
//!
//! Tests are never skipped (CLAUDE.md, "No shortcuts"): when `dbus-daemon` is not installed,
//! [`Builder::start_or_fail`] fails the test with a message naming the package to install.

mod escape;
pub mod keyring;
mod silent;
mod systemd;

pub use silent::SilentListener;
pub use systemd::{Answer, FakeSystemd, FakeUnit, SYSTEMD_NAME, UnitFolder};

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use tempfile::TempDir;
use zbus::{
    Connection,
    fdo::DBusProxy,
    names::{BusName, OwnedUniqueName, WellKnownName},
};

use escape::{address_value, exec_argument, xml_text};

/// The program the bus runs as. Fedora and Debian both ship it in the `dbus-daemon` package.
const BUS_PROGRAM: &str = "dbus-daemon";

/// How long `dbus-daemon` may take to print its address before the start counts as failed.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// How often [`wait_for_owner`] and [`wait_until_unowned`] ask the bus.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Why a test bus could not be started or used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// `dbus-daemon` is not installed.
    #[error(
        "`dbus-daemon` was not found on PATH; install the `dbus-daemon` package \
         (Fedora, Debian and Ubuntu all call it that) to run the D-Bus tests"
    )]
    NoBusDaemon,

    /// The temporary folder, the configuration or a service file could not be written.
    #[error("cannot write the test bus's files")]
    Files(#[source] io::Error),

    /// A [`UnitFolder`] would sit below a folder others may write to, where the owner check
    /// refuses every file; the text names the folder and says what to do.
    #[error("{0}")]
    UntrustedUnitFolder(String),

    /// `dbus-daemon` could not be started.
    #[error("cannot start `dbus-daemon`")]
    Spawn(#[source] io::Error),

    /// `dbus-daemon` started but exited, or printed no address within its time.
    #[error("`dbus-daemon` did not start ({reason}); its output was: {output}")]
    NotStarted {
        /// What went wrong.
        reason: String,
        /// What `dbus-daemon` wrote to its standard error.
        output: String,
    },

    /// A path that must go into the bus configuration or a service file is not valid UTF-8.
    #[error("`{}` is not valid UTF-8", .0.display())]
    NonUtf8Path(PathBuf),

    /// A service given to [`Builder::activatable`] cannot be written into a service file.
    #[error("invalid activatable service: {0}")]
    InvalidService(String),

    /// A connection to the test bus, or a call on it, failed.
    #[error("D-Bus call on the test bus failed")]
    Bus(#[source] zbus::Error),

    /// [`wait_for_owner`] or [`wait_until_unowned`] ran out of time.
    #[error("the name `{name}` did not reach the expected state within {timeout:?}")]
    Timeout {
        /// The name waited for.
        name: String,
        /// How long was waited.
        timeout: Duration,
    },
}

/// A service the bus may start through D-Bus activation.
#[derive(Debug, Clone)]
struct Activatable {
    name: String,
    program: PathBuf,
    arguments: Vec<String>,
}

/// Prepares a [`TestBus`]: the services it can activate and the environment it gives them.
#[derive(Debug, Clone, Default)]
#[must_use]
pub struct Builder {
    services: Vec<Activatable>,
}

impl Builder {
    /// Lets the bus start `program` (an absolute path, run without arguments) when a message
    /// is sent to `name` while nobody owns it, through a generated service file.
    pub fn activatable(self, name: &str, program: impl Into<PathBuf>) -> Self {
        self.activatable_with(name, program, &[])
    }

    /// Like [`Builder::activatable`], with arguments for the program.
    ///
    /// A script a test has just written is best run as an argument of `/bin/sh` rather than
    /// executed itself: while another thread of the test process forks, the child holds the
    /// script's still-open write descriptor until it executes, and executing the script in that
    /// moment fails with `ETXTBSY` ("Text file busy").
    pub fn activatable_with(
        mut self,
        name: &str,
        program: impl Into<PathBuf>,
        arguments: &[&str],
    ) -> Self {
        self.services.push(Activatable {
            name: name.to_owned(),
            program: program.into(),
            arguments: arguments
                .iter()
                .map(|&argument| argument.to_owned())
                .collect(),
        });
        self
    }

    /// Starts the bus and waits until it accepts connections.
    ///
    /// # Errors
    ///
    /// [`Error::NoBusDaemon`] when `dbus-daemon` is not installed, [`Error::InvalidService`]
    /// for a service that cannot be described in a service file, [`Error::Files`],
    /// [`Error::Spawn`] and [`Error::NotStarted`] when the bus cannot be set up.
    pub fn start(self) -> Result<TestBus, Error> {
        self.start_with(OsStr::new(BUS_PROGRAM), &[], START_TIMEOUT)
    }

    /// [`Builder::start`] with another bus program, arguments before the bus's own, and time
    /// limit, for this crate's tests.
    fn start_with(
        self,
        program: &OsStr,
        leading_arguments: &[&OsStr],
        timeout: Duration,
    ) -> Result<TestBus, Error> {
        let dir = tempfile::Builder::new()
            .prefix("my-drive-test-bus-")
            .tempdir()
            .map_err(Error::Files)?;
        let services = dir.path().join("services");
        fs::create_dir(&services).map_err(Error::Files)?;
        let state_home = dir.path().join("state");
        fs::create_dir(&state_home).map_err(Error::Files)?;
        for service in &self.services {
            write_service_file(&services, service)?;
        }
        let config = dir.path().join("bus.conf");
        let socket = dir.path().join("bus");
        fs::write(&config, configuration(&socket, &services)?).map_err(Error::Files)?;
        let log = dir.path().join("bus.log");
        let log_file = fs::File::create(&log).map_err(Error::Files)?;

        let mut child = Command::new(program)
            .args(leading_arguments)
            .arg(concat_os("--config-file=", config.as_os_str()))
            .args(["--nofork", "--nopidfile", "--print-address"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // A file, not a pipe: services the bus starts inherit it, and a pipe nobody reads
            // would block them once full.
            .stderr(log_file)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("DBUS_STARTER_ADDRESS")
            .env_remove("DBUS_STARTER_BUS_TYPE")
            // Services the bus starts inherit this: a program falling back to
            // `$XDG_RUNTIME_DIR/bus` finds this bus there, never the real session bus.
            .env("XDG_RUNTIME_DIR", dir.path())
            // And this: what they keep between runs (the daemon's account file, the window's
            // size) goes to the bus's folder, never the user's own state folder.
            .env("XDG_STATE_HOME", &state_home)
            .spawn()
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => Error::NoBusDaemon,
                _ => Error::Spawn(error),
            })?;

        let Some(stdout) = child.stdout.take() else {
            stop(&mut child);
            return Err(Error::Spawn(io::Error::other("no standard output pipe")));
        };
        // The address is read on a thread of its own so that a bus that hangs before printing it
        // fails the start after `START_TIMEOUT` instead of blocking the test forever. Killing
        // the bus closes the pipe, which ends the thread.
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            let mut line = String::new();
            let read = stdout.read_line(&mut line);
            let _ = sender.send((read, line, stdout));
        });
        let failure = match receiver.recv_timeout(timeout) {
            Ok((Ok(_), line, stdout)) if !line.trim().is_empty() => {
                return Ok(TestBus {
                    child,
                    _stdout: stdout,
                    address: line.trim().to_owned(),
                    dir,
                });
            }
            Ok((Ok(_), _, _)) => "it exited without printing its address".to_owned(),
            Ok((Err(error), _, _)) => format!("its output could not be read: {error}"),
            Err(_) => format!("it printed no address within {timeout:?}"),
        };
        stop(&mut child);
        let output = fs::read_to_string(&log).unwrap_or_default();
        Err(Error::NotStarted {
            reason: failure,
            output,
        })
    }

    /// Starts the bus, for a test.
    ///
    /// # Panics
    ///
    /// When the bus cannot be started, `dbus-daemon` missing included, with the whole error
    /// (which names the package to install): a test that needs the bus fails then, it never
    /// passes without having run.
    #[track_caller]
    #[must_use]
    pub fn start_or_fail(self) -> TestBus {
        match self.start() {
            Ok(bus) => bus,
            Err(error) => panic!("cannot start the test bus: {}", report(&error)),
        }
    }
}

/// A running private session bus. Dropping it stops the bus and removes its folder.
#[derive(Debug)]
pub struct TestBus {
    child: Child,
    /// Kept open so `dbus-daemon` never writes into a closed pipe.
    _stdout: BufReader<ChildStdout>,
    address: String,
    dir: TempDir,
}

impl TestBus {
    /// A builder for a bus with activatable services.
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// The bus's address, as `DBUS_SESSION_BUS_ADDRESS` takes it.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The private folder given to programs as `XDG_RUNTIME_DIR`.
    #[must_use]
    pub fn runtime_dir(&self) -> &Path {
        self.dir.path()
    }

    /// The private folder given to programs as `XDG_STATE_HOME`: the programs this bus starts,
    /// and those of [`TestBus::command`], keep their state there, never in the user's.
    #[must_use]
    pub fn state_home(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    /// A command for `program` whose session bus is this bus: `DBUS_SESSION_BUS_ADDRESS` set to
    /// it, `XDG_RUNTIME_DIR` set to [`TestBus::runtime_dir`], `XDG_STATE_HOME` to
    /// [`TestBus::state_home`], and the starter variables of an outer bus removed.
    #[must_use]
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .env("XDG_STATE_HOME", self.state_home())
            .env_remove("DBUS_STARTER_ADDRESS")
            .env_remove("DBUS_STARTER_BUS_TYPE");
        command
    }

    /// Opens a new connection to this bus.
    ///
    /// # Errors
    ///
    /// [`Error::Bus`] when the connection cannot be made.
    pub async fn connect(&self) -> Result<Connection, Error> {
        zbus::connection::Builder::address(self.address.as_str())
            .build()
            .await
            .map_err(Error::Bus)
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

/// Waits until `name` has an owner on the bus of `connection` and returns the owner's unique
/// name.
///
/// # Errors
///
/// [`Error::Timeout`] when nobody owns the name within `timeout`, [`Error::Bus`] when the bus
/// cannot be asked.
pub async fn wait_for_owner(
    connection: &Connection,
    name: &str,
    timeout: Duration,
) -> Result<OwnedUniqueName, Error> {
    let bus = DBusProxy::new(connection).await.map_err(Error::Bus)?;
    let name = BusName::from(WellKnownName::try_from(name).map_err(Error::Bus)?);
    let poll = async {
        loop {
            match bus.get_name_owner(name.clone()).await {
                Ok(owner) => return Ok(owner),
                Err(zbus::fdo::Error::NameHasNoOwner(_)) => {
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                Err(error) => return Err(Error::Bus(error.into())),
            }
        }
    };
    tokio::time::timeout(timeout, poll)
        .await
        .map_err(|_| Error::Timeout {
            name: name.to_string(),
            timeout,
        })?
}

/// Waits until `name` has no owner on the bus of `connection`.
///
/// # Errors
///
/// [`Error::Timeout`] when the name is still owned after `timeout`, [`Error::Bus`] when the bus
/// cannot be asked.
pub async fn wait_until_unowned(
    connection: &Connection,
    name: &str,
    timeout: Duration,
) -> Result<(), Error> {
    let bus = DBusProxy::new(connection).await.map_err(Error::Bus)?;
    let name = BusName::from(WellKnownName::try_from(name).map_err(Error::Bus)?);
    let poll = async {
        loop {
            if !bus
                .name_has_owner(name.clone())
                .await
                .map_err(|error| Error::Bus(error.into()))?
            {
                return Ok(());
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    };
    tokio::time::timeout(timeout, poll)
        .await
        .map_err(|_| Error::Timeout {
            name: name.to_string(),
            timeout,
        })?
}

/// An error with all its causes, for a test failure message.
#[must_use]
pub fn report(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// Stops the bus and reaps it. Errors are ignored: the process may have exited already.
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn concat_os(prefix: &str, value: &OsStr) -> OsString {
    let mut joined = OsString::from(prefix);
    joined.push(value);
    joined
}

/// The bus configuration: a session bus on a socket in our folder, only our service folder,
/// everything allowed between its clients.
fn configuration(socket: &Path, services: &Path) -> Result<String, Error> {
    let socket = utf8(socket)?;
    let services = utf8(services)?;
    Ok(format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>{listen}</listen>
  <auth>EXTERNAL</auth>
  <servicedir>{services}</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
        listen = xml_text(&format!("unix:path={}", address_value(socket))),
        services = xml_text(services),
    ))
}

fn write_service_file(folder: &Path, service: &Activatable) -> Result<(), Error> {
    WellKnownName::try_from(service.name.as_str())
        .map_err(|error| Error::InvalidService(format!("`{}`: {error}", service.name)))?;
    if !service.program.is_absolute() {
        return Err(Error::InvalidService(format!(
            "`{}` is not an absolute path",
            service.program.display()
        )));
    }
    let program = utf8(&service.program)?;
    if program.contains(['\n', '\r'])
        || service
            .arguments
            .iter()
            .any(|argument| argument.contains(['\n', '\r']))
    {
        return Err(Error::InvalidService(
            "the program's path or an argument contains a line break".to_owned(),
        ));
    }
    let mut exec = exec_argument(program);
    for argument in &service.arguments {
        exec.push(' ');
        exec.push_str(&exec_argument(argument));
    }
    let contents = format!("[D-BUS Service]\nName={}\nExec={exec}\n", service.name);
    fs::write(folder.join(format!("{}.service", service.name)), contents).map_err(Error::Files)
}

fn utf8(path: &Path) -> Result<&str, Error> {
    path.to_str()
        .ok_or_else(|| Error::NonUtf8Path(path.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn the_configuration_escapes_paths() {
        let config = configuration(Path::new("/tmp/a b&c/bus"), Path::new("/tmp/a b&c/s")).unwrap();
        assert!(config.contains("<listen>unix:path=/tmp/a%20b%26c/bus</listen>"));
        assert!(config.contains("<servicedir>/tmp/a b&amp;c/s</servicedir>"));
        assert!(!config.contains("standard_session_servicedirs"));
    }

    #[test]
    fn a_service_file_names_the_service_and_quotes_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let service = Activatable {
            name: "org.example.Test".to_owned(),
            program: PathBuf::from("/opt/it's here/prog"),
            arguments: vec!["--flag".to_owned(), "two words".to_owned()],
        };
        write_service_file(dir.path(), &service).unwrap();
        let written = fs::read_to_string(dir.path().join("org.example.Test.service")).unwrap();
        assert_eq!(
            written,
            "[D-BUS Service]\nName=org.example.Test\nExec='/opt/it'\\''s here/prog' '--flag' 'two words'\n"
        );
    }

    #[test]
    fn invalid_services_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bad_name = Activatable {
            name: "not a name".to_owned(),
            program: PathBuf::from("/bin/true"),
            arguments: Vec::new(),
        };
        assert!(matches!(
            write_service_file(dir.path(), &bad_name),
            Err(Error::InvalidService(_))
        ));
        let relative = Activatable {
            name: "org.example.Test".to_owned(),
            program: PathBuf::from("bin/true"),
            arguments: Vec::new(),
        };
        assert!(matches!(
            write_service_file(dir.path(), &relative),
            Err(Error::InvalidService(_))
        ));
        let line_break = Activatable {
            name: "org.example.Test".to_owned(),
            program: PathBuf::from("/bin/tr\nue"),
            arguments: Vec::new(),
        };
        assert!(matches!(
            write_service_file(dir.path(), &line_break),
            Err(Error::InvalidService(_))
        ));
        let not_utf8 = Activatable {
            name: "org.example.Test".to_owned(),
            program: PathBuf::from(OsString::from_vec(b"/bin/\xff".to_vec())),
            arguments: Vec::new(),
        };
        assert!(matches!(
            write_service_file(dir.path(), &not_utf8),
            Err(Error::NonUtf8Path(path)) if path == not_utf8.program
        ));
    }

    /// Writes a shell script, run as an argument of `/bin/sh` (see
    /// [`Builder::activatable_with`] for why it is not executed itself), and returns its path.
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("{body}\n")).unwrap();
        path
    }

    #[test]
    fn a_bus_that_prints_no_address_in_time_fails_the_start_and_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let hanging = script(dir.path(), "hang", "echo started >&2\nexec sleep 60");
        let started = std::time::Instant::now();
        let result = Builder::default().start_with(
            OsStr::new("/bin/sh"),
            &[hanging.as_os_str()],
            // Long enough for `/bin/sh` to start and print, on a loaded machine too.
            Duration::from_secs(2),
        );
        let Err(Error::NotStarted { reason, output }) = result else {
            panic!("expected NotStarted, got {result:?}");
        };
        assert!(reason.contains("no address within"), "{reason}");
        assert!(output.contains("started"), "{output}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_bus_that_exits_without_an_address_fails_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let failing = script(dir.path(), "fail", "echo broken config >&2\nexit 1");
        let result = Builder::default().start_with(
            OsStr::new("/bin/sh"),
            &[failing.as_os_str()],
            Duration::from_secs(10),
        );
        let Err(Error::NotStarted { reason, output }) = result else {
            panic!("expected NotStarted, got {result:?}");
        };
        assert!(
            reason.contains("exited without printing its address"),
            "{reason}"
        );
        assert!(output.contains("broken config"), "{output}");
    }

    #[test]
    fn a_missing_bus_program_is_reported_with_the_package_to_install() {
        let result = Builder::default().start_with(
            OsStr::new("my-drive-no-such-program"),
            &[],
            Duration::from_secs(1),
        );
        let Err(error) = result else {
            panic!("expected an error");
        };
        assert!(matches!(error, Error::NoBusDaemon));
        assert!(
            error
                .to_string()
                .contains("install the `dbus-daemon` package")
        );
    }

    #[test]
    fn report_joins_the_causes() {
        let error = Error::Files(io::Error::other("disk full"));
        assert_eq!(
            report(&error),
            "cannot write the test bus's files: disk full"
        );
    }

    #[tokio::test]
    async fn a_started_bus_accepts_connections_and_tracks_names() {
        let bus = TestBus::builder().start_or_fail();
        assert!(bus.address().starts_with("unix:"));
        let first = bus.connect().await.unwrap();
        let second = bus.connect().await.unwrap();
        first.request_name("org.example.TestBus").await.unwrap();

        let owner = wait_for_owner(&second, "org.example.TestBus", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(Some(&owner), first.unique_name());

        drop(first);
        wait_until_unowned(&second, "org.example.TestBus", Duration::from_secs(5))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn programs_of_the_bus_keep_their_state_in_its_folder() {
        // An activated service writes its state folder and exits without claiming its name.
        // The activating call is not awaited (the bus answers it only after its activation
        // timeout): only the started program matters.
        let bus = TestBus::builder()
            .activatable_with(
                "org.example.StateHome",
                "/bin/sh",
                &[
                    "-c",
                    "printf %s \"$XDG_STATE_HOME\" > \"$XDG_RUNTIME_DIR/written\" && mv \"$XDG_RUNTIME_DIR/written\" \"$XDG_RUNTIME_DIR/activated\"",
                ],
            )
            .start_or_fail();
        assert!(bus.state_home().is_dir());
        assert!(bus.state_home().starts_with(bus.runtime_dir()));
        let connection = bus.connect().await.unwrap();
        let activation = tokio::spawn(async move {
            let _ = zbus::fdo::DBusProxy::new(&connection)
                .await
                .unwrap()
                .start_service_by_name(WellKnownName::try_from("org.example.StateHome").unwrap(), 0)
                .await;
        });
        let written = bus.runtime_dir().join("activated");
        for _ in 0..250 {
            if written.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        activation.abort();
        assert_eq!(
            fs::read_to_string(&written).unwrap(),
            bus.state_home().to_str().unwrap()
        );

        let output = bus
            .command("/bin/sh")
            .args(["-c", "printf %s \"$XDG_STATE_HOME\""])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            bus.state_home().to_str().unwrap()
        );
    }

    #[tokio::test]
    async fn waiting_for_an_absent_owner_times_out() {
        let bus = TestBus::builder().start_or_fail();
        let connection = bus.connect().await.unwrap();
        let result = wait_for_owner(
            &connection,
            "org.example.Nobody",
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(result, Err(Error::Timeout { .. })));
    }
}
