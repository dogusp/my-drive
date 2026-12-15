//! A real Secret Service for tests: GNOME Keyring's `gnome-keyring-daemon` on a [`TestBus`],
//! with a throw-away home folder, plus [`FakePrompter`], which stands in for the desktop's
//! password dialog.
//!
//! # Isolation
//!
//! The daemon runs with an empty environment except for what is set here: `HOME` and the
//! `XDG_*` folders point into a temporary folder, `DBUS_SESSION_BUS_ADDRESS` is the test bus and
//! `XDG_RUNTIME_DIR` its private folder, and its control socket lives in the temporary folder
//! too. So it neither sees nor writes the user's keyrings, and it registers
//! `org.freedesktop.secrets` only on the test bus.
//!
//! # Prompts
//!
//! GNOME Keyring asks for passwords through gcr's "system prompter", a D-Bus service at
//! `org.gnome.keyring.SystemPrompter` that GNOME Shell (or `gcr-prompter`) provides on a desktop.
//! [`FakePrompter`] owns that name on the test bus and speaks gcr's private prompter protocol
//! (`org.gnome.keyring.internal.Prompter`), answering each prompt as the test says: with a
//! password, by dismissing it, or not at all.
//!
//! The password travels in gcr's "secret exchange" (`sx-aes-1`): Diffie-Hellman over the 1536-bit
//! MODP group of RFC 3526, HKDF-SHA256 to an AES-128 key, AES-128-CBC with PKCS #7 padding. gcr
//! releases differ in one detail, whether the shared value is left-padded with zeros before HKDF
//! (gcr 3 and early gcr 4 do not, newer ones do), which changes the key for about one exchange in
//! 256. The fake prompter makes that difference moot instead of guessing the version: it sends no
//! public key when it opens the prompt, so gcr sends its own first (gcr accepts an opening
//! exchange without a key; it logs a warning and asks again with its key), and then it picks a
//! key pair whose shared value with gcr's key has no leading zero byte, where both forms agree.
//!
//! Tests are never skipped: without `gnome-keyring-daemon` [`TestKeyring::start_or_fail`] fails
//! with the package to install.

use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

use aes::Aes128;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use cbc::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use crypto_bigint::{
    Odd, U1536,
    modular::{FixedMontyForm, FixedMontyParams},
};
use hkdf::Hkdf;
use sha2::Sha256;
use tempfile::TempDir;
use zbus::{
    Connection, OwnedObjectPath, OwnedVariant, Variant, interface, message::Header,
    names::UniqueName,
};

use crate::{Error, TestBus, wait_for_owner, wait_until_unowned};

/// The program run as the Secret Service.
pub const KEYRING_PROGRAM: &str = "gnome-keyring-daemon";

/// The password of the test keyring, which [`FakePrompter`] gives when told to unlock it.
pub const KEYRING_PASSWORD: &str = "my-drive test keyring password";

/// The Secret Service's bus name.
pub const SECRETS_NAME: &str = "org.freedesktop.secrets";

/// The bus name of gcr's system prompter, which GNOME Keyring asks for passwords.
pub const PROMPTER_NAME: &str = "org.gnome.keyring.SystemPrompter";

const PROMPTER_PATH: &str = "/org/gnome/keyring/Prompter";
const CALLBACK_INTERFACE: &str = "org.gnome.keyring.internal.Prompter.Callback";
const SECRETS_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
const COLLECTION_INTERFACE: &str = "org.freedesktop.Secret.Collection";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// How long GNOME Keyring may take to own its name, or to let it go.
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// How the keyring is when a test gets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyringState {
    /// A login keyring exists, is the default collection and is unlocked (as after a desktop
    /// login that unlocked it through PAM).
    Unlocked,
    /// A login keyring exists, is the default collection and is locked (as when the user's
    /// keyring was not unlocked at login): GNOME Keyring was started once to create it, stopped,
    /// and started again without its password.
    Locked,
    /// No keyring at all: the service runs but has no default collection.
    Empty,
}

/// Why the test keyring could not be started or used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KeyringError {
    /// `gnome-keyring-daemon` is not installed.
    #[error(
        "`gnome-keyring-daemon` was not found on PATH; install the `gnome-keyring` package \
         (Fedora, Debian and Ubuntu all call it that) to run the Secret Service tests"
    )]
    NotInstalled,
    /// Its folders could not be made.
    #[error("cannot prepare the test keyring's folders")]
    Files(#[source] io::Error),
    /// It could not be started.
    #[error("cannot start `gnome-keyring-daemon`")]
    Spawn(#[source] io::Error),
    /// It started but did not take its name; the text is what it wrote to standard error.
    #[error("`gnome-keyring-daemon` did not start ({reason}); its output was: {output}")]
    NotStarted {
        /// What went wrong.
        reason: String,
        /// Its standard error.
        output: String,
    },
    /// A call to it failed.
    #[error("a call to the test keyring failed")]
    Bus(#[source] zbus::Error),
}

/// A running `gnome-keyring-daemon` on a [`TestBus`]. Dropping it stops the daemon and removes
/// its folder.
#[derive(Debug)]
pub struct TestKeyring {
    child: Option<Child>,
    home: TempDir,
    connection: Connection,
}

impl TestKeyring {
    /// Starts GNOME Keyring on `bus` in `state` and waits until it owns
    /// `org.freedesktop.secrets`.
    ///
    /// # Errors
    ///
    /// [`KeyringError::NotInstalled`] without `gnome-keyring-daemon`, the other variants when it
    /// cannot be set up or started.
    pub async fn start(bus: &TestBus, state: KeyringState) -> Result<Self, KeyringError> {
        let home = tempfile::Builder::new()
            .prefix("my-drive-test-keyring-")
            .tempdir()
            .map_err(KeyringError::Files)?;
        for folder in [".local/share", ".config", ".cache", "control"] {
            fs::create_dir_all(home.path().join(folder)).map_err(KeyringError::Files)?;
        }
        fs::set_permissions(
            home.path().join("control"),
            fs::Permissions::from_mode(0o700),
        )
        .map_err(KeyringError::Files)?;
        let connection = bus
            .connect()
            .await
            .map_err(|error| KeyringError::Bus(bus_error(error)))?;
        let mut keyring = Self {
            child: None,
            home,
            connection,
        };
        match state {
            KeyringState::Unlocked => keyring.launch(bus, true).await?,
            KeyringState::Locked => {
                keyring.launch(bus, true).await?;
                keyring.stop().await?;
                keyring.launch(bus, false).await?;
            }
            KeyringState::Empty => keyring.launch(bus, false).await?,
        }
        Ok(keyring)
    }

    /// Starts the keyring, for a test.
    ///
    /// # Panics
    ///
    /// When it cannot be started, `gnome-keyring-daemon` missing included, with the whole error
    /// (which names the package to install): the test fails, it never passes without having run.
    pub async fn start_or_fail(bus: &TestBus, state: KeyringState) -> Self {
        match Self::start(bus, state).await {
            Ok(keyring) => keyring,
            Err(error) => panic!("cannot start the test keyring: {}", crate::report(&error)),
        }
    }

    async fn launch(&mut self, bus: &TestBus, unlock: bool) -> Result<(), KeyringError> {
        let home = self.home.path();
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .map_err(KeyringError::Files)?;
        let mut command = Command::new(KEYRING_PROGRAM);
        command
            .arg("--foreground")
            .arg("--components=secrets")
            .arg(format!(
                "--control-directory={}",
                home.join("control").display()
            ))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_RUNTIME_DIR", bus.runtime_dir())
            .env("DBUS_SESSION_BUS_ADDRESS", bus.address())
            .env("LANG", "C.UTF-8")
            .stdout(Stdio::null())
            .stderr(log)
            .current_dir(home);
        if unlock {
            command.arg("--unlock").stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command.spawn().map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => KeyringError::NotInstalled,
            _ => KeyringError::Spawn(error),
        })?;
        if unlock {
            // `--unlock` reads the password from standard input up to its end.
            let written = child.stdin.take().map(|mut stdin| {
                stdin
                    .write_all(KEYRING_PASSWORD.as_bytes())
                    .and_then(|()| stdin.flush())
            });
            if let Some(Err(error)) = written {
                let _ = child.kill();
                let _ = child.wait();
                return Err(KeyringError::Spawn(error));
            }
        }
        self.child = Some(child);
        if let Err(error) = wait_for_owner(&self.connection, SECRETS_NAME, START_TIMEOUT).await {
            let reason = crate::report(&error);
            self.kill();
            return Err(KeyringError::NotStarted {
                reason,
                output: self.log(),
            });
        }
        Ok(())
    }

    /// Stops the daemon and starts it again on the same files, locked (`unlocked` false) or
    /// unlocked with [`KEYRING_PASSWORD`]: as a logout and login, or a crash and a restart
    /// without the password.
    ///
    /// # Errors
    ///
    /// The errors of [`TestKeyring::start`].
    pub async fn restart(&mut self, bus: &TestBus, unlocked: bool) -> Result<(), KeyringError> {
        self.stop().await?;
        self.launch(bus, unlocked).await
    }

    /// Stops the daemon and waits until its name is free.
    async fn stop(&mut self) -> Result<(), KeyringError> {
        self.kill();
        wait_until_unowned(&self.connection, SECRETS_NAME, START_TIMEOUT)
            .await
            .map_err(|error| KeyringError::NotStarted {
                reason: crate::report(&error),
                output: self.log(),
            })
    }

    /// Kills the daemon at once (`SIGKILL`), as a crash would: for tests of a service that
    /// disappears in the middle of a call.
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The temporary home folder the daemon runs in.
    #[must_use]
    pub fn home(&self) -> &Path {
        self.home.path()
    }

    /// The folder the daemon keeps its keyring files in.
    #[must_use]
    pub fn keyring_folder(&self) -> PathBuf {
        self.home.path().join(".local/share/keyrings")
    }

    fn log_path(&self) -> PathBuf {
        self.home.path().join("gnome-keyring.log")
    }

    /// What the daemon wrote to standard error so far.
    #[must_use]
    pub fn log(&self) -> String {
        fs::read_to_string(self.log_path()).unwrap_or_default()
    }

    /// The default collection's object path, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the call fails.
    pub async fn default_collection(&self) -> Result<Option<OwnedObjectPath>, KeyringError> {
        let reply = self
            .call(SECRETS_PATH, SERVICE_INTERFACE, "ReadAlias", &("default",))
            .await?;
        let path: OwnedObjectPath = reply.body().deserialize().map_err(KeyringError::Bus)?;
        Ok((path.as_str() != "/").then_some(path))
    }

    /// Whether the default collection is locked.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when there is no default collection or a call fails.
    pub async fn is_locked(&self) -> Result<bool, KeyringError> {
        let collection = self.default_collection().await?.ok_or_else(|| {
            KeyringError::Bus(zbus::Error::Failure("no default collection".to_owned()))
        })?;
        let reply = self
            .call(
                collection.as_str(),
                PROPERTIES_INTERFACE,
                "Get",
                &(COLLECTION_INTERFACE, "Locked"),
            )
            .await?;
        let value: OwnedVariant = reply.body().deserialize().map_err(KeyringError::Bus)?;
        bool::try_from(value).map_err(KeyringError::Bus)
    }

    /// Locks the default collection (locking never needs a prompt).
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when there is no default collection or a call fails.
    pub async fn lock(&self) -> Result<(), KeyringError> {
        let collection = self.default_collection().await?.ok_or_else(|| {
            KeyringError::Bus(zbus::Error::Failure("no default collection".to_owned()))
        })?;
        self.call(
            SECRETS_PATH,
            SERVICE_INTERFACE,
            "Lock",
            &(vec![collection],),
        )
        .await?;
        Ok(())
    }

    /// Stores an item directly, through a plain (unencrypted) session, as another program
    /// would: for tests that plant items the code under test must ignore or read.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when there is no unlocked default collection or a call fails.
    pub async fn create_item(
        &self,
        label: &str,
        attributes: &HashMap<&str, &str>,
        secret: &[u8],
    ) -> Result<OwnedObjectPath, KeyringError> {
        let reply = self
            .call(
                SECRETS_PATH,
                SERVICE_INTERFACE,
                "OpenSession",
                &("plain", Variant::from("")),
            )
            .await?;
        let (_, session): (OwnedVariant, OwnedObjectPath) =
            reply.body().deserialize().map_err(KeyringError::Bus)?;
        let collection = self.default_collection().await?.ok_or_else(|| {
            KeyringError::Bus(zbus::Error::Failure("no default collection".to_owned()))
        })?;
        let attributes: HashMap<String, String> = attributes
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let properties = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Variant::from(label)),
            (
                "org.freedesktop.Secret.Item.Attributes",
                Variant::from(attributes),
            ),
        ]);
        let secret = (session, Vec::<u8>::new(), secret.to_vec(), "text/plain");
        let reply = self
            .call(
                collection.as_str(),
                COLLECTION_INTERFACE,
                "CreateItem",
                &(properties, secret, false),
            )
            .await?;
        let (item, _prompt): (OwnedObjectPath, OwnedObjectPath) =
            reply.body().deserialize().map_err(KeyringError::Bus)?;
        Ok(item)
    }

    /// The items whose attributes include all of `attributes`: (unlocked, locked).
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the call fails.
    pub async fn search(
        &self,
        attributes: &HashMap<&str, &str>,
    ) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), KeyringError> {
        let reply = self
            .call(
                SECRETS_PATH,
                SERVICE_INTERFACE,
                "SearchItems",
                &(attributes,),
            )
            .await?;
        reply.body().deserialize().map_err(KeyringError::Bus)
    }

    /// The label of an item.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the call fails.
    pub async fn label(&self, item: &OwnedObjectPath) -> Result<String, KeyringError> {
        let reply = self
            .call(
                item.as_str(),
                PROPERTIES_INTERFACE,
                "Get",
                &("org.freedesktop.Secret.Item", "Label"),
            )
            .await?;
        let value: OwnedVariant = reply.body().deserialize().map_err(KeyringError::Bus)?;
        String::try_from(value).map_err(KeyringError::Bus)
    }

    /// The attributes of an item.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the call fails.
    pub async fn attributes(
        &self,
        item: &OwnedObjectPath,
    ) -> Result<HashMap<String, String>, KeyringError> {
        let reply = self
            .call(
                item.as_str(),
                PROPERTIES_INTERFACE,
                "Get",
                &("org.freedesktop.Secret.Item", "Attributes"),
            )
            .await?;
        let value: OwnedVariant = reply.body().deserialize().map_err(KeyringError::Bus)?;
        HashMap::try_from(value).map_err(KeyringError::Bus)
    }

    /// The secret of an item, read through a plain session.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when a call fails (the item is locked, for one).
    pub async fn secret(&self, item: &OwnedObjectPath) -> Result<Vec<u8>, KeyringError> {
        let reply = self
            .call(
                SECRETS_PATH,
                SERVICE_INTERFACE,
                "OpenSession",
                &("plain", Variant::from("")),
            )
            .await?;
        let (_, session): (OwnedVariant, OwnedObjectPath) =
            reply.body().deserialize().map_err(KeyringError::Bus)?;
        let reply = self
            .call(
                item.as_str(),
                "org.freedesktop.Secret.Item",
                "GetSecret",
                &(session,),
            )
            .await?;
        let (_, _, value, _): (OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
            reply.body().deserialize().map_err(KeyringError::Bus)?;
        Ok(value)
    }

    async fn call<B>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Result<zbus::Message, KeyringError>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.connection
            .call_method(Some(SECRETS_NAME), path, Some(interface), method, body)
            .await
            .map_err(KeyringError::Bus)
    }
}

/// Watches every `org.freedesktop.Secret.Prompt.Completed` signal on a test bus, also those the
/// service sends to one client only (the test bus allows eavesdropping): the way a test sees that
/// a prompt was dismissed at the service.
#[derive(Debug)]
pub struct PromptWatch {
    stream: zbus::MessageStream,
    _connection: Connection,
}

impl PromptWatch {
    /// Starts watching on `bus`.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the connection or the match rule fails.
    pub async fn start(bus: &TestBus) -> Result<Self, KeyringError> {
        let connection = bus
            .connect()
            .await
            .map_err(|error| KeyringError::Bus(bus_error(error)))?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.Secret.Prompt")
            .member("Completed")
            .eavesdrop(true)
            .build()
            .map_err(KeyringError::Bus)?;
        let stream = zbus::MessageStream::for_match_rule(rule, &connection, None)
            .await
            .map_err(KeyringError::Bus)?;
        Ok(Self {
            stream,
            _connection: connection,
        })
    }

    /// The `dismissed` argument of the next `Completed` signal, or `None` when none comes
    /// within `timeout`.
    pub async fn next(&mut self, timeout: Duration) -> Option<bool> {
        use futures_util::StreamExt;
        let message = tokio::time::timeout(timeout, self.stream.next())
            .await
            .ok()??
            .ok()?;
        message
            .body()
            .deserialize::<(bool, OwnedVariant)>()
            .ok()
            .map(|(dismissed, _)| dismissed)
    }
}

impl Drop for TestKeyring {
    fn drop(&mut self) {
        self.kill();
    }
}

fn bus_error(error: Error) -> zbus::Error {
    match error {
        Error::Bus(error) => error,
        other => zbus::Error::Failure(crate::report(&other)),
    }
}

/// How [`FakePrompter`] answers one prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptAnswer {
    /// Types this password (for a password prompt) or confirms (for a confirmation).
    Password(String),
    /// Closes the prompt, as the user pressing Cancel.
    Dismiss,
    /// Leaves the dialog open, as a user who walked away; [`FakePrompter::answer_open`] answers
    /// it later.
    Hang,
}

impl PromptAnswer {
    /// The password of the test keyring.
    #[must_use]
    pub fn keyring_password() -> Self {
        Self::Password(KEYRING_PASSWORD.to_owned())
    }
}

/// What [`FakePrompter`] saw.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PrompterLog {
    /// Prompts opened (`BeginPrompting`).
    pub opened: usize,
    /// Questions asked (`PerformPrompt`), with their type (`password` or `confirm`).
    pub asked: Vec<String>,
    /// Prompts closed by their caller (`StopPrompting`).
    pub stopped: usize,
    /// The headline of each question (its `message` property, such as "Unlock Keyring"), in
    /// the order asked; empty when it had none.
    pub messages: Vec<String>,
}

#[derive(Debug)]
struct PrompterState {
    answers: VecDeque<PromptAnswer>,
    otherwise: PromptAnswer,
    log: PrompterLog,
    exchanges: HashMap<(String, String), Exchange>,
    /// Dialogs left open by [`PromptAnswer::Hang`]: caller, callback and question type.
    open: VecDeque<(String, OwnedObjectPath, String)>,
}

/// A stand-in for the desktop's password dialog: owns `org.gnome.keyring.SystemPrompter` on a
/// test bus and answers GNOME Keyring's prompts from a list (see the module documentation).
#[derive(Debug)]
pub struct FakePrompter {
    connection: Connection,
    state: Arc<Mutex<PrompterState>>,
}

impl FakePrompter {
    /// Serves the prompter on `bus`. Prompts are answered with `answers` in order, then with
    /// `otherwise`.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the connection, the object or the name fails.
    pub async fn serve(
        bus: &TestBus,
        answers: impl IntoIterator<Item = PromptAnswer>,
        otherwise: PromptAnswer,
    ) -> Result<Self, KeyringError> {
        let connection = bus
            .connect()
            .await
            .map_err(|error| KeyringError::Bus(bus_error(error)))?;
        let state = Arc::new(Mutex::new(PrompterState {
            answers: answers.into_iter().collect(),
            otherwise,
            log: PrompterLog::default(),
            exchanges: HashMap::new(),
            open: VecDeque::new(),
        }));
        connection
            .object_server()
            .at(
                PROMPTER_PATH,
                Prompter {
                    state: Arc::clone(&state),
                },
            )
            .await
            .map_err(KeyringError::Bus)?;
        connection
            .request_name(PROMPTER_NAME)
            .await
            .map_err(KeyringError::Bus)?;
        Ok(Self { connection, state })
    }

    /// What it saw so far.
    #[must_use]
    pub fn log(&self) -> PrompterLog {
        self.state
            .lock()
            .map(|state| state.log.clone())
            .unwrap_or_default()
    }

    /// The connection it serves on.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Answers the oldest dialog left open by [`PromptAnswer::Hang`], as a user coming back to
    /// it. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// [`KeyringError::Bus`] when the state is unusable or the answer cannot be built.
    pub fn answer_open(&self, answer: &PromptAnswer) -> Result<bool, KeyringError> {
        let failure = |text: &str| KeyringError::Bus(zbus::Error::Failure(text.to_owned()));
        let (caller, callback, reply, exchange) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| failure("prompter state poisoned"))?;
            let Some((caller, callback, kind)) = state.open.pop_front() else {
                return Ok(false);
            };
            let exchange = state
                .exchanges
                .get(&(caller.clone(), callback.as_str().to_owned()))
                .ok_or_else(|| failure("the open dialog has no exchange"))?;
            let (reply, text) = match (answer, kind.as_str()) {
                (PromptAnswer::Password(password), "password") => {
                    ("yes", exchange.send(Some(password)))
                }
                (PromptAnswer::Password(_), _) => ("yes", exchange.send(None)),
                (PromptAnswer::Dismiss, _) => ("no", exchange.send(None)),
                (PromptAnswer::Hang, _) => return Err(failure("an open dialog cannot hang again")),
            };
            (caller, callback, reply, text)
        };
        let strength = match answer {
            PromptAnswer::Password(password) if !password.is_empty() => 1,
            _ => 0,
        };
        ready_later(
            self.connection.clone(),
            caller,
            callback,
            reply.to_owned(),
            exchange,
            strength,
        );
        Ok(true)
    }
}

/// The served object.
struct Prompter {
    state: Arc<Mutex<PrompterState>>,
}

/// gcr's exchange header: the protocol name as a key-file group.
const EXCHANGE_GROUP: &str = "[sx-aes-1]";

#[interface(name = "org.gnome.keyring.internal.Prompter")]
impl Prompter {
    /// A caller opens a prompt; it is told it is ready, with an exchange that holds no key yet.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "zbus hands the message header over by value"
    )]
    fn begin_prompting(
        &self,
        callback: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        let caller = caller(&header)?;
        if let Ok(mut state) = self.state.lock() {
            state.log.opened += 1;
        }
        ready_later(
            connection.clone(),
            caller,
            callback,
            String::new(),
            format!("{EXCHANGE_GROUP}\n"),
            0,
        );
        Ok(())
    }

    /// The caller asks a question; it is answered from the list.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "zbus hands the message header over by value"
    )]
    fn perform_prompt(
        &self,
        callback: OwnedObjectPath,
        kind: String,
        properties: HashMap<String, OwnedVariant>,
        exchange: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        let caller = caller(&header)?;
        let (answer, reply_exchange, strength) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("prompter state poisoned".to_owned()))?;
            state.log.asked.push(kind.clone());
            state.log.messages.push(prompt_text(&properties, "message"));
            let key = (caller.clone(), callback.as_str().to_owned());
            if !state.exchanges.contains_key(&key) {
                let peer = exchange_field(exchange, "public").ok_or_else(|| {
                    zbus::fdo::Error::InvalidArgs("the exchange holds no public key".to_owned())
                })?;
                let exchange = Exchange::agree(&peer)
                    .map_err(|reason| zbus::fdo::Error::InvalidArgs(reason.to_owned()))?;
                state.exchanges.insert(key.clone(), exchange);
            }
            let answer = match state.answers.pop_front() {
                Some(answer) => answer,
                None => state.otherwise.clone(),
            };
            let exchange = state
                .exchanges
                .get(&key)
                .ok_or_else(|| zbus::fdo::Error::Failed("no exchange".to_owned()))?;
            let reply = match (&answer, kind.as_str()) {
                (PromptAnswer::Password(password), "password") => exchange.send(Some(password)),
                _ => exchange.send(None),
            };
            // gcr's prompter reports how strong the typed password is; GNOME Keyring asks
            // "Store passwords unencrypted?" before creating a keyring when it is 0.
            let strength = match &answer {
                PromptAnswer::Password(password) if !password.is_empty() => 1,
                _ => 0,
            };
            (answer, reply, strength)
        };
        let reply = match answer {
            PromptAnswer::Password(_) => "yes",
            PromptAnswer::Dismiss => "no",
            PromptAnswer::Hang => {
                if let Ok(mut state) = self.state.lock() {
                    state.open.push_back((caller, callback, kind));
                }
                return Ok(());
            }
        };
        ready_later(
            connection.clone(),
            caller,
            callback,
            reply.to_owned(),
            reply_exchange,
            strength,
        );
        Ok(())
    }

    /// The caller closes its prompt; it is told the prompt is done.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "zbus hands the message header over by value"
    )]
    fn stop_prompting(
        &self,
        callback: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        let caller = caller(&header)?;
        if let Ok(mut state) = self.state.lock() {
            state.log.stopped += 1;
            state
                .exchanges
                .remove(&(caller.clone(), callback.as_str().to_owned()));
            state.open.retain(|(open_caller, open_callback, _)| {
                (open_caller, open_callback) != (&caller, &callback)
            });
        }
        let connection = connection.clone();
        tokio::spawn(async move {
            tokio::time::sleep(REPLY_FIRST).await;
            let _ = connection
                .call_method(
                    Some(caller.as_str()),
                    callback.as_str(),
                    Some(CALLBACK_INTERFACE),
                    "PromptDone",
                    &(),
                )
                .await;
        });
        Ok(())
    }
}

/// How long a callback waits so the method's own reply reaches the caller first, the order gcr's
/// prompter keeps.
const REPLY_FIRST: Duration = Duration::from_millis(20);

fn caller(header: &Header<'_>) -> zbus::fdo::Result<String> {
    header
        .sender()
        .map(UniqueName::to_string)
        .ok_or_else(|| zbus::fdo::Error::Failed("a call without a sender".to_owned()))
}

/// Calls `PromptReady(reply, {"password-strength": strength}, exchange)` on the caller's
/// callback object, after the current method has replied.
fn ready_later(
    connection: Connection,
    caller: String,
    callback: OwnedObjectPath,
    reply: String,
    exchange: String,
    strength: i32,
) {
    tokio::spawn(async move {
        tokio::time::sleep(REPLY_FIRST).await;
        // gcr wraps every property value in a variant of its own (`{sv}` of a `v`).
        let properties = HashMap::from([(
            "password-strength",
            Variant::Variant(Box::new(Variant::from(strength))),
        )]);
        let _ = connection
            .call_method(
                Some(caller.as_str()),
                callback.as_str(),
                Some(CALLBACK_INTERFACE),
                "PromptReady",
                &(reply, properties, exchange),
            )
            .await;
    });
}

/// A text property of a prompt; gcr wraps each value in a variant of its own.
fn prompt_text(properties: &HashMap<String, OwnedVariant>, name: &str) -> String {
    let Some(value) = properties.get(name) else {
        return String::new();
    };
    let mut value: &Variant<'_> = value;
    while let Variant::Variant(inner) = value {
        value = inner;
    }
    match value {
        Variant::Str(text) => text.as_str().to_owned(),
        _ => String::new(),
    }
}

/// The value of `name` in an exchange (a key file with one group), base64-decoded.
fn exchange_field(exchange: &str, name: &str) -> Option<Vec<u8>> {
    exchange
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == name)
        .and_then(|(_, value)| BASE64.decode(value.trim()).ok())
}

/// The 1536-bit MODP group of RFC 3526 §2 (generator 2), gcr's `ietf-ike-grp-modp-1536`.
const PRIME_1536: Odd<U1536> = Odd::<U1536>::from_be_hex(concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74",
    "020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437",
    "4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05",
    "98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB",
    "9ED529077096966D670C354E4ABC9804F1746C08CA237327FFFFFFFFFFFFFFFF",
));
const PARAMS_1536: FixedMontyParams<{ U1536::LIMBS }> = FixedMontyParams::new_vartime(PRIME_1536);
const BYTES_1536: usize = 192;

/// The prompter's half of one secret exchange.
#[derive(Debug)]
struct Exchange {
    public: Vec<u8>,
    key: [u8; 16],
}

impl Exchange {
    /// Picks a key pair whose shared value with `peer` has no leading zero byte, and derives the
    /// transport key from it.
    fn agree(peer: &[u8]) -> Result<Self, &'static str> {
        if peer.is_empty() || peer.len() > BYTES_1536 {
            return Err("the peer's public key has a wrong length");
        }
        let mut padded = [0_u8; BYTES_1536];
        padded[BYTES_1536 - peer.len()..].copy_from_slice(peer);
        let peer = FixedMontyForm::new(&U1536::from_be_slice(&padded), &PARAMS_1536);
        let generator = FixedMontyForm::new(&U1536::from_u8(2), &PARAMS_1536);
        for _ in 0..64 {
            let mut bytes = [0_u8; BYTES_1536];
            getrandom::fill(&mut bytes).map_err(|_| "the random number generator failed")?;
            bytes[0] &= 0x7f;
            let private = U1536::from_be_slice(&bytes);
            let shared = peer.pow(&private).retrieve().to_be_bytes();
            if shared.as_ref()[0] == 0 {
                continue;
            }
            let public = generator.pow(&private).retrieve().to_be_bytes();
            let mut key = [0_u8; 16];
            Hkdf::<Sha256>::new(None, shared.as_ref())
                .expand(&[], &mut key)
                .map_err(|_| "HKDF failed")?;
            return Ok(Self {
                public: public.as_ref().to_vec(),
                key,
            });
        }
        Err("no key pair without a leading zero in 64 tries")
    }

    /// The exchange text: our public key, and the password encrypted when there is one.
    fn send(&self, secret: Option<&str>) -> String {
        let mut text = format!("{EXCHANGE_GROUP}\npublic={}\n", BASE64.encode(&self.public));
        if let Some(secret) = secret {
            let mut iv = [0_u8; 16];
            if getrandom::fill(&mut iv).is_err() {
                return text;
            }
            let ciphertext = cbc::Encryptor::<Aes128>::new((&self.key).into(), (&iv).into())
                .encrypt_padded_vec::<Pkcs7>(secret.as_bytes());
            let _ = write!(
                text,
                "secret={}\niv={}\n",
                BASE64.encode(ciphertext),
                BASE64.encode(iv)
            );
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_fields_are_read_from_the_key_file() {
        let text = format!("{EXCHANGE_GROUP}\npublic=AQID\nsecret = BAU=\n");
        assert_eq!(exchange_field(&text, "public"), Some(vec![1, 2, 3]));
        assert_eq!(exchange_field(&text, "secret"), Some(vec![4, 5]));
        assert_eq!(exchange_field(&text, "iv"), None);
    }

    #[test]
    fn an_exchange_agrees_on_a_key_without_a_leading_zero_and_sends_its_key() {
        let generator = FixedMontyForm::new(&U1536::from_u8(2), &PARAMS_1536);
        let peer = generator.pow(&U1536::from_u64(0x1234_5678_9abc)).retrieve();
        let exchange = Exchange::agree(peer.to_be_bytes().as_ref()).unwrap();
        assert_eq!(exchange.public.len(), BYTES_1536);
        let sent = exchange.send(Some("pw"));
        assert!(sent.starts_with("[sx-aes-1]\npublic="));
        assert_eq!(exchange_field(&sent, "iv").map(|iv| iv.len()), Some(16));
        assert_eq!(exchange_field(&sent, "secret").map(|s| s.len()), Some(16));
        assert!(Exchange::agree(&[]).is_err());
        assert!(Exchange::agree(&[1; BYTES_1536 + 1]).is_err());
    }
}
