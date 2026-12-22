//! A daemon with made-up accounts: the real D-Bus interface (`my_drive_ipc`'s server) over a
//! backend that does what a line of text tells it, so every state the account screens can meet
//! can be put on screen. Nothing it answers is about a real account.
//!
//! Used by `tests/accounts.rs` on a private bus, and by the program `examples/fake_daemon.rs`
//! in the desktop tests' containers, where `drive.py` sends the lines ([`FakeAccounts::command`]).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use my_drive_ipc::{
    About, Backend, BoxFuture, CallerPolicy, DaemonError, DaemonInterface, Event, Registration,
    types::{
        AccountDetails, AccountKind, AccountProblem, AccountState, AccountStatus, AccountStorage,
        AccountSummary, Page, RenameResult, SecretStoreAvailability, SecretStoreState, SignInError,
        SignInStep, SignOutResult, SignOutStep, StatusReason, StorageError, StorageLevel,
        WhenStoreUnreachable,
    },
};
use tokio::sync::mpsc;
use zbus::{Connection, names::OwnedUniqueName};

/// The built-in client id the fake names; not the real one.
pub const BUILT_IN: &str = "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f";

/// What the `state` in each sign-in address is: a test looks for it where it must not be.
pub const SECRET_STATE: &str = "fakestatesecret";

const GIB: u64 = 1 << 30;

#[derive(Debug, Clone)]
struct Account {
    summary: AccountSummary,
    reason: Option<StatusReason>,
    storage: AccountStorage,
    details: AccountDetails,
    problem: AccountProblem,
}

/// What a new sign-in does.
#[derive(Debug, Clone)]
enum SignInPlan {
    /// Sends these steps and stays there.
    Steps(Vec<SignInStep>),
    /// The call itself is refused.
    Refuse(DaemonError),
}

/// What a new sign-out does.
#[derive(Debug, Clone)]
enum SignOutPlan {
    Finish(SignOutResult, Option<StatusReason>, Option<String>),
    Keyring,
    Refuse(DaemonError),
}

#[derive(Debug)]
struct SignIn {
    id: String,
    to: OwnedUniqueName,
    /// The account signed in again; `None` for a new one.
    account: Option<String>,
}

#[derive(Debug)]
struct State {
    accounts: Vec<Account>,
    /// `ListAccounts` fails with this.
    list_error: Option<String>,
    next_id: u32,
    sign_in_plan: SignInPlan,
    sign_out_plan: SignOutPlan,
    sign_ins: Vec<SignIn>,
    sign_outs: HashMap<String, (OwnedUniqueName, String)>,
    /// Every call, as "Member(arguments)".
    calls: Vec<String>,
    /// Members that never answer.
    hung: Vec<String>,
}

/// The backend; see the module's documentation.
#[derive(Debug)]
pub struct FakeAccounts {
    state: Mutex<State>,
    events: mpsc::UnboundedSender<Event>,
}

/// The served fake. Dropping it closes its connection: the daemon is gone.
#[derive(Debug)]
pub struct Served {
    pub backend: Arc<FakeAccounts>,
    connection: Connection,
    sender: tokio::task::JoinHandle<()>,
    _registration: Registration,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.sender.abort();
    }
}

impl Served {
    /// The connection the fake is served on.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }
}

/// Serves a fake with no accounts on `connection`, for callers whose program is one of `own`.
///
/// # Errors
///
/// When the object cannot be served or the name is taken.
pub async fn serve(
    connection: Connection,
    version: &str,
    own: impl IntoIterator<Item = PathBuf>,
) -> Result<Served, my_drive_ipc::Error> {
    let (events, mut sent) = mpsc::unbounded_channel();
    let backend = Arc::new(FakeAccounts {
        state: Mutex::new(State {
            accounts: Vec::new(),
            list_error: None,
            next_id: 1,
            sign_in_plan: SignInPlan::Steps(vec![SignInStep::CheckingStore, opened()]),
            sign_out_plan: SignOutPlan::Finish(SignOutResult::Ok, None, None),
            sign_ins: Vec::new(),
            sign_outs: HashMap::new(),
            calls: Vec::new(),
            hung: Vec::new(),
        }),
        events,
    });
    let to = connection.clone();
    let sender = tokio::spawn(async move {
        while let Some(event) = sent.recv().await {
            // Fails when the connection closed, as the test ends.
            let _ = my_drive_ipc::emit(&to, event).await;
        }
    });
    let interface = DaemonInterface::new(
        About {
            version: version.to_owned(),
            redirect_uri: "http://localhost".to_owned(),
        },
        Arc::clone(&backend) as Arc<dyn Backend>,
        CallerPolicy::trusting(own),
    );
    let registration = my_drive_ipc::serve(&connection, interface).await?;
    Ok(Served {
        backend,
        connection,
        sender,
        _registration: registration,
    })
}

fn opened() -> SignInStep {
    SignInStep::BrowserOpened {
        host: "login.microsoftonline.com".to_owned(),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0))
}

/// The value a serde name names, as on the bus.
fn named<T: wire_names::Named>(name: &str) -> Result<T, String> {
    T::from_name(name).ok_or_else(|| format!("no such value: {name}"))
}

/// The names of the interface's choices, as the bus writes them.
mod wire_names {
    use super::{AccountState, SignOutResult, StatusReason, StorageLevel};

    pub(super) trait Named: Sized {
        fn from_name(name: &str) -> Option<Self>;
    }

    macro_rules! named {
        ($type:ident { $($name:literal => $variant:ident),* $(,)? }) => {
            impl Named for $type {
                fn from_name(name: &str) -> Option<Self> {
                    match name { $($name => Some(Self::$variant),)* _ => None }
                }
            }
        };
    }

    named!(AccountState {
        "setup_not_finished" => SetupNotFinished,
        "signed_out" => SignedOut,
        "keyring_locked" => KeyringLocked,
        "secret_store_missing" => SecretStoreMissing,
        "no_default_keyring" => NoDefaultKeyring,
        "drive_replaced" => DriveReplaced,
        "unknown" => Unknown,
    });
    named!(StatusReason {
        "ended" => Ended,
        "account_mismatch" => AccountMismatch,
        "missing" => Missing,
        "admin_consent_required" => AdminConsentRequired,
        "blocked_by_policy" => BlockedByPolicy,
        "permissions_not_granted" => PermissionsNotGranted,
        "client_refused" => ClientRefused,
        "not_running" => NotRunning,
        "not_answering" => NotAnswering,
        "no_encryption" => NoEncryption,
        "unknown" => Unknown,
    });
    named!(StorageLevel {
        "normal" => Normal,
        "nearly_full" => NearlyFull,
        "full" => Full,
        "over" => Over,
        "no_limit" => NoLimit,
    });
    named!(SignOutResult {
        "ok" => Ok,
        "keyring_still_locked" => KeyringStillLocked,
        "no_secret_store" => NoSecretStore,
        "no_default_keyring" => NoDefaultKeyring,
        "cancelled" => Cancelled,
        "failed" => Failed,
        "unknown" => Unknown,
    });
}

fn storage(what: &str, before: &AccountStorage) -> Result<AccountStorage, String> {
    let checked = |used, total, level| AccountStorage {
        used: Some(used),
        total,
        level,
        updated_at: Some(now()),
        checking: false,
        last_error: None,
    };
    let failed = |error| AccountStorage {
        updated_at: before.updated_at.map(|_| now() - 7200),
        checking: false,
        last_error: Some(error),
        ..before.clone()
    };
    Ok(match what {
        "normal" => checked(312 * GIB, Some(1024 * GIB), StorageLevel::Normal),
        "nearly_full" => checked(48 * GIB / 10, Some(5 * GIB), StorageLevel::NearlyFull),
        "full" => checked(5 * GIB, Some(5 * GIB), StorageLevel::Full),
        "over" => checked(7 * GIB, Some(5 * GIB), StorageLevel::Over),
        "no_limit" => checked(9 * GIB, None, StorageLevel::NoLimit),
        "never" => AccountStorage {
            used: None,
            total: None,
            level: StorageLevel::Unknown,
            updated_at: None,
            checking: false,
            last_error: None,
        },
        "checking" => AccountStorage {
            checking: true,
            ..before.clone()
        },
        "offline" => failed(StorageError::Offline),
        "provider" => failed(StorageError::Provider),
        "throttled" => failed(StorageError::Throttled),
        "needs_sign_in" => failed(StorageError::NeedsSignIn),
        other => return Err(format!("no such storage: {other}")),
    })
}

/// The error a code names, with every field the code carries.
fn sign_in_error(code: &str, reason: Option<&str>) -> Result<SignInError, String> {
    let mut error = SignInError {
        code: code.to_owned(),
        details: format!(
            "my-drive error: {code}\nHTTP status: 400\nMicrosoft said: made up for a test"
        ),
        reason: reason.map(named).transpose()?,
        ..SignInError::default()
    };
    match code {
        "admin_consent_required" => {
            error.organisation = Some("Example University".to_owned());
            error.admin_consent_address = Some(format!(
                "https://login.microsoftonline.com/{BUILT_IN}/adminconsent?client_id={BUILT_IN}"
            ));
        }
        "throttled" => error.retry_at = Some(now() + 3600),
        "permissions_not_granted" => error.missing = Some(vec!["Files.ReadWrite.All".to_owned()]),
        "different_account" => error.other_email = Some("someone.else@example.com".to_owned()),
        "no_drive" => error.email = Some("sam@example.edu".to_owned()),
        _ => {}
    }
    Ok(error)
}

fn refusal(kind: &str) -> Option<DaemonError> {
    let message = "made up for a test".to_owned();
    Some(match kind {
        "busy" => DaemonError::Busy(message),
        "too_many_accounts" => DaemonError::TooManyAccounts(message),
        "too_many_sign_ins" => DaemonError::TooManySignIns(message),
        "refused_failed" => DaemonError::Failed(message),
        "not_allowed" => DaemonError::NotAllowed(message),
        _ => return None,
    })
}

impl State {
    fn id(&mut self) -> String {
        let id = format!("{:032x}", self.next_id);
        self.next_id += 1;
        id
    }

    fn add(&mut self, name: &str) -> String {
        let id = self.id();
        let personal = name == "Personal";
        self.accounts.push(Account {
            summary: AccountSummary {
                id: id.clone(),
                name: name.replace('_', " "),
                provider: "onedrive".to_owned(),
                kind: if personal {
                    AccountKind::Personal
                } else {
                    AccountKind::Work
                },
                email: if personal {
                    "alex@example.com".to_owned()
                } else {
                    "sam@example.edu".to_owned()
                },
                state: AccountState::SetupNotFinished,
                setup_finished: false,
            },
            reason: None,
            storage: AccountStorage {
                used: Some(312 * GIB),
                total: Some(1024 * GIB),
                level: StorageLevel::Normal,
                updated_at: Some(now()),
                checking: false,
                last_error: None,
            },
            details: AccountDetails {
                client_id: BUILT_IN.to_owned(),
                builtin_client_id: true,
            },
            problem: AccountProblem::default(),
        });
        id
    }
}

impl FakeAccounts {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, event: Event) {
        // The receiver ends with the fake.
        let _ = self.events.send(event);
    }

    /// The calls so far, without `ReportView`, oldest first.
    pub fn calls(&self) -> Vec<String> {
        self.state()
            .calls
            .iter()
            .filter(|call| !call.starts_with("ReportView("))
            .cloned()
            .collect()
    }

    /// The last view a window reported.
    pub fn view(&self) -> Option<String> {
        self.state()
            .calls
            .iter()
            .rfind(|call| call.starts_with("ReportView("))
            .cloned()
    }

    /// Does what `line` says, and tells the window as the daemon would:
    ///
    /// - `accounts [NAME…]`: these accounts and no other (`_` in a name is a space);
    /// - `state N STATE [REASON]`: account N, from 1, takes the state;
    /// - `storage N WHAT`: `normal`, `nearly_full`, `full`, `over`, `no_limit`, `never`,
    ///   `checking`, `offline`, `provider`, `throttled` or `needs_sign_in`;
    /// - `own-client N`: account N signs in with a client id of its own;
    /// - `list-fails` / `list-works`: whether `ListAccounts` answers;
    /// - `sign-in PLAN`: what the next sign-ins do, and the one under way does now: `waiting`,
    ///   `no_browser`, `keyring`, `creating`, `store` (it stays at checking), `ok`, a refusal
    ///   (`busy`, `too_many_accounts`, `too_many_sign_ins`, `refused_failed`, `not_allowed`), or
    ///   a code of DESIGN §7.3 with its reason;
    /// - `sign-out PLAN`: the same for sign-outs: `keyring`, `busy`, `not_allowed`, or a result
    ///   with its reason;
    /// - `hang MEMBER`: the member does not answer from now on;
    /// - `answer MEMBER`: it answers again, first the calls that waited.
    ///
    /// # Errors
    ///
    /// What is wrong with the line.
    pub fn command(&self, line: &str) -> Result<(), String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let mut state = self.state();
        match words.as_slice() {
            ["accounts", names @ ..] => {
                state.accounts.clear();
                for name in names {
                    state.add(name);
                }
                drop(state);
                self.send(Event::AccountsChanged);
            }
            ["state", row, what, reason @ ..] => {
                let id = take_state(&mut state, row, what, reason.first().copied())?;
                drop(state);
                self.send(Event::AccountChanged(id));
            }
            ["storage", row, what] => {
                let account = account_at(&mut state, row)?;
                account.storage = storage(what, &account.storage)?;
                let id = account.summary.id.clone();
                drop(state);
                self.send(Event::AccountChanged(id));
            }
            ["own-client", row] => {
                let account = account_at(&mut state, row)?;
                account.details = AccountDetails {
                    client_id: "9f8e7d6c-9f8e-9f8e-9f8e-9f8e7d6c5b4a".to_owned(),
                    builtin_client_id: false,
                };
                let id = account.summary.id.clone();
                drop(state);
                self.send(Event::AccountChanged(id));
            }
            ["list-fails"] => {
                state.list_error =
                    Some("the account list accounts.toml cannot be read: made up".to_owned());
                drop(state);
                self.send(Event::AccountsChanged);
            }
            ["list-works"] => state.list_error = None,
            ["sign-in", plan, reason @ ..] => {
                if let Some(refusal) = refusal(plan) {
                    state.sign_in_plan = SignInPlan::Refuse(refusal);
                    return Ok(());
                }
                let steps = sign_in_steps(plan, reason.first().copied())?;
                let running = state.sign_ins.last().map(|sign_in| sign_in.id.clone());
                state.sign_in_plan = SignInPlan::Steps(
                    std::iter::once(SignInStep::CheckingStore)
                        .chain(steps.clone())
                        .collect(),
                );
                drop(state);
                if let Some(id) = running {
                    self.advance(&id, steps);
                }
            }
            ["sign-out", plan, reason @ ..] => {
                state.sign_out_plan = if let Some(refusal) = refusal(plan) {
                    SignOutPlan::Refuse(refusal)
                } else if *plan == "keyring" {
                    SignOutPlan::Keyring
                } else {
                    let result: SignOutResult = named(plan)?;
                    SignOutPlan::Finish(
                        result,
                        reason.first().map(|reason| named(reason)).transpose()?,
                        (result == SignOutResult::Failed).then(|| {
                            "my-drive error: local_failure\nWhat failed: writing accounts.toml"
                                .to_owned()
                        }),
                    )
                };
                let running: Vec<String> = state.sign_outs.keys().cloned().collect();
                drop(state);
                for id in running {
                    self.sign_out_goes(&id);
                }
            }
            ["hang", member] => state.hung.push((*member).to_owned()),
            ["answer", member] => state.hung.retain(|hung| hung != member),
            _ => return Err(format!("no such command: {line}")),
        }
        Ok(())
    }

    /// Sends `steps` for the sign-in `id` and does what the last one means.
    fn advance(&self, id: &str, steps: Vec<SignInStep>) {
        for step in steps {
            let mut state = self.state();
            let Some(place) = state.sign_ins.iter().position(|sign_in| sign_in.id == id) else {
                return;
            };
            let to = state.sign_ins[place].to.clone();
            let ends = matches!(step, SignInStep::Succeeded { .. } | SignInStep::Failed(_));
            let mut changed = None;
            let step = match step {
                SignInStep::Succeeded { .. } => {
                    let account = if let Some(account) = state.sign_ins[place].account.clone() {
                        if let Some(known) = state
                            .accounts
                            .iter_mut()
                            .find(|known| known.summary.id == account)
                        {
                            known.summary.state = AccountState::SetupNotFinished;
                            known.reason = None;
                            known.problem = AccountProblem::default();
                        }
                        changed = Some(Event::AccountChanged(account.clone()));
                        account
                    } else {
                        let name = ["Personal", "Example University"]
                            .get(state.accounts.len())
                            .copied()
                            .unwrap_or("Work");
                        changed = Some(Event::AccountsChanged);
                        state.add(name)
                    };
                    SignInStep::Succeeded { account }
                }
                SignInStep::Failed(mut error) if error.code == "already_added" => {
                    error.account_id = state
                        .accounts
                        .first()
                        .map(|account| account.summary.id.clone());
                    SignInStep::Failed(error)
                }
                step => step,
            };
            if ends {
                state.sign_ins.remove(place);
            }
            drop(state);
            if let Some(event) = changed {
                self.send(event);
            }
            self.send(Event::SignInProgress {
                to,
                id: id.to_owned(),
                step,
            });
        }
    }

    fn start_sign_in(
        &self,
        to: OwnedUniqueName,
        account: Option<String>,
    ) -> Result<String, DaemonError> {
        let mut state = self.state();
        let steps = match state.sign_in_plan.clone() {
            SignInPlan::Steps(steps) => steps,
            SignInPlan::Refuse(error) => return Err(error),
        };
        let id = state.id();
        state.sign_ins.push(SignIn {
            id: id.clone(),
            to,
            account,
        });
        drop(state);
        // Before the call has answered, as the real daemon may: the window must keep them.
        self.advance(&id, steps);
        Ok(id)
    }

    fn sign_out_goes(&self, id: &str) {
        let mut state = self.state();
        let Some((to, account)) = state.sign_outs.get(id).cloned() else {
            return;
        };
        let step = match state.sign_out_plan.clone() {
            SignOutPlan::Keyring | SignOutPlan::Refuse(_) => SignOutStep::WaitingForKeyring,
            SignOutPlan::Finish(result, reason, details) => {
                state.sign_outs.remove(id);
                SignOutStep::Finished {
                    result,
                    reason,
                    details,
                }
            }
        };
        let gone = matches!(
            step,
            SignOutStep::Finished {
                result: SignOutResult::Ok,
                ..
            }
        );
        if gone {
            state.accounts.retain(|known| known.summary.id != account);
        }
        drop(state);
        if gone {
            self.send(Event::AccountsChanged);
        }
        self.send(Event::SignOutProgress {
            to,
            id: id.to_owned(),
            step,
        });
    }

    fn hangs(&self, member: &str) -> bool {
        self.state().hung.iter().any(|hung| hung == member)
    }

    /// Records the call; false when the member was told to hang.
    fn called(&self, member: &str, arguments: &str) -> bool {
        let mut state = self.state();
        state.calls.push(format!("{member}({arguments})"));
        !state.hung.iter().any(|hung| hung == member)
    }

    /// Answers `member` with what `answer` gives, unless it was told to hang.
    fn answered<'a, T: Send + 'a>(
        &'a self,
        member: &'static str,
        arguments: &str,
        answer: impl FnOnce(&Self) -> T + Send + 'a,
    ) -> BoxFuture<'a, T> {
        let answers = self.called(member, arguments);
        Box::pin(async move {
            if !answers {
                while self.hangs(member) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            answer(self)
        })
    }

    fn account<T>(&self, id: &str, pick: impl FnOnce(&mut Account) -> T) -> Result<T, DaemonError> {
        self.state()
            .accounts
            .iter_mut()
            .find(|account| account.summary.id == id)
            .map(pick)
            .ok_or_else(|| DaemonError::UnknownAccount("no account has this id".to_owned()))
    }
}

/// Gives the account at `row` a state, with the problem the daemon would tell of it; its id.
fn take_state(
    state: &mut State,
    row: &str,
    what: &str,
    reason: Option<&str>,
) -> Result<String, String> {
    let new: AccountState = named(what)?;
    let why: Option<StatusReason> = reason.map(named).transpose()?;
    let account = account_at(state, row)?;
    account.summary.state = new;
    account.reason = why;
    let failed = matches!(
        new,
        AccountState::SignedOut | AccountState::SecretStoreMissing | AccountState::NoDefaultKeyring
    );
    account.problem = AccountProblem {
        details: failed.then(|| {
            format!(
                "my-drive error: {}\nMicrosoft said: made up for a test",
                reason.unwrap_or(what)
            )
        }),
        organisation: Some("Example University".to_owned()),
        admin_consent_address: (why == Some(StatusReason::AdminConsentRequired)).then(|| {
            format!(
                "https://login.microsoftonline.com/{BUILT_IN}/adminconsent?client_id={BUILT_IN}"
            )
        }),
    };
    Ok(account.summary.id.clone())
}

fn account_at<'a>(state: &'a mut State, row: &str) -> Result<&'a mut Account, String> {
    row.parse::<usize>()
        .ok()
        .and_then(|row| row.checked_sub(1))
        .and_then(|row| state.accounts.get_mut(row))
        .ok_or_else(|| format!("no such account: {row}"))
}

fn sign_in_steps(plan: &str, reason: Option<&str>) -> Result<Vec<SignInStep>, String> {
    Ok(match plan {
        "store" => Vec::new(),
        "waiting" => vec![opened()],
        "no_browser" => vec![SignInStep::BrowserFailed],
        "keyring" => vec![SignInStep::WaitingForKeyring],
        "creating" => vec![SignInStep::CreatingKeyring],
        "ok" => vec![
            opened(),
            SignInStep::Succeeded {
                account: String::new(),
            },
        ],
        code => vec![SignInStep::Failed(sign_in_error(code, reason)?)],
    })
}

impl Backend for FakeAccounts {
    fn list_accounts(&self) -> BoxFuture<'_, Result<Vec<AccountSummary>, DaemonError>> {
        self.answered("ListAccounts", "", |fake| {
            let state = fake.state();
            if let Some(error) = &state.list_error {
                return Err(DaemonError::Failed(error.clone()));
            }
            Ok(state
                .accounts
                .iter()
                .map(|account| account.summary.clone())
                .collect())
        })
    }

    fn caller_left(&self, caller: &OwnedUniqueName) {
        self.state()
            .sign_ins
            .retain(|sign_in| sign_in.to != *caller);
    }

    fn account_status(&self, account: String) -> BoxFuture<'_, Result<AccountStatus, DaemonError>> {
        self.answered("AccountStatus", &account.clone(), move |fake| {
            fake.account(&account, |known| AccountStatus {
                state: known.summary.state,
                reason: known.reason,
                email: known.summary.email.clone(),
            })
        })
    }

    fn account_storage(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountStorage, DaemonError>> {
        self.answered("AccountStorage", &account.clone(), move |fake| {
            fake.account(&account, |known| known.storage.clone())
        })
    }

    fn account_details(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountDetails, DaemonError>> {
        self.answered("AccountDetails", &account.clone(), move |fake| {
            fake.account(&account, |known| known.details.clone())
        })
    }

    fn account_problem(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountProblem, DaemonError>> {
        self.answered("AccountProblem", &account.clone(), move |fake| {
            fake.account(&account, |known| known.problem.clone())
        })
    }

    fn check_now(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.answered("CheckNow", &account.clone(), move |fake| {
            fake.account(&account, |_| ())
        })
    }

    fn check_secret_store(&self) -> BoxFuture<'_, SecretStoreState> {
        self.answered("CheckSecretStore", "", |_| SecretStoreState {
            state: SecretStoreAvailability::Available,
            reason: None,
        })
    }

    fn unlock_keyring(&self) -> BoxFuture<'_, ()> {
        self.answered("UnlockKeyring", "", |_| ())
    }

    fn begin_sign_in(
        &self,
        caller: OwnedUniqueName,
        provider: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        let arguments = format!("{provider}, {}", client_id.unwrap_or_default());
        self.answered("BeginSignIn", &arguments, move |fake| {
            fake.start_sign_in(caller, None)
        })
    }

    fn cancel_sign_in(
        &self,
        _caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.answered("CancelSignIn", &id.clone(), move |fake| {
            let steps = vec![SignInStep::Failed(SignInError {
                code: "aborted".to_owned(),
                details: "my-drive error: aborted".to_owned(),
                ..SignInError::default()
            })];
            fake.advance(&id, steps);
            Ok(())
        })
    }

    fn sign_in_address(
        &self,
        _caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.answered("SignInAddress", &id, |_| {
            Ok(format!(
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id={BUILT_IN}&state={SECRET_STATE}"
            ))
        })
    }

    fn reauthenticate_account(
        &self,
        caller: OwnedUniqueName,
        account: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.answered("ReauthenticateAccount", &account.clone(), move |fake| {
            fake.start_sign_in(caller, Some(account))
        })
    }

    fn set_client_id(
        &self,
        caller: OwnedUniqueName,
        account: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        let arguments = format!("{account}, {}", client_id.unwrap_or_default());
        self.answered("SetClientId", &arguments, move |fake| {
            fake.start_sign_in(caller, Some(account))
        })
    }

    fn rename_account(
        &self,
        account: String,
        name: String,
    ) -> BoxFuture<'_, Result<RenameResult, DaemonError>> {
        self.answered(
            "RenameAccount",
            &format!("{account}, {name}"),
            move |fake| {
                fake.account(&account, |known| known.summary.name = name)?;
                fake.send(Event::AccountsChanged);
                Ok(RenameResult::Ok)
            },
        )
    }

    fn sign_out(
        &self,
        caller: OwnedUniqueName,
        account: String,
        when_store_unreachable: WhenStoreUnreachable,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        let defer = when_store_unreachable == WhenStoreUnreachable::Defer;
        let arguments = format!("{account}, {}", if defer { "defer" } else { "refuse" });
        self.answered("SignOut", &arguments, move |fake| {
            let mut state = fake.state();
            if let SignOutPlan::Refuse(error) = &state.sign_out_plan {
                return Err(error.clone());
            }
            if defer {
                state.sign_out_plan = SignOutPlan::Finish(SignOutResult::Ok, None, None);
            }
            let id = state.id();
            state.sign_outs.insert(id.clone(), (caller, account));
            drop(state);
            fake.sign_out_goes(&id);
            Ok(id)
        })
    }

    fn cancel_sign_out(
        &self,
        _caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.answered("CancelSignOut", &id.clone(), move |fake| {
            let sign_out = fake.state().sign_outs.remove(&id);
            if let Some((to, _)) = sign_out {
                fake.send(Event::SignOutProgress {
                    to,
                    id,
                    step: SignOutStep::Finished {
                        result: SignOutResult::Cancelled,
                        reason: None,
                        details: None,
                    },
                });
            }
            Ok(())
        })
    }

    fn report_view(
        &self,
        _caller: OwnedUniqueName,
        account: Option<String>,
        page: Page,
        focused: bool,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        let arguments = format!("{}, {page:?}, {focused}", account.unwrap_or_default());
        self.answered("ReportView", &arguments, |_| Ok(()))
    }
}
