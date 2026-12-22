use my_drive_ipc::types::{AccountKind, StorageError, StorageLevel};
use proptest::prelude::*;

use super::*;
use crate::accounts::format::tests::{NOW, clock};

const ADDRESS: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f&state=secret";
const CLIENT: &str = "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f";
const REDIRECT: &str = "http://localhost";

/// The id of account, sign-in or sign-out number `n`.
fn id(n: u32) -> String {
    format!("{n:032x}")
}

fn summary(n: u32, state: AccountState) -> AccountSummary {
    AccountSummary {
        id: id(n),
        name: format!("Account {n}"),
        provider: "onedrive".to_owned(),
        kind: AccountKind::Personal,
        email: format!("user{n}@example.com"),
        state,
        setup_finished: false,
    }
}

/// A daemon as the machine sees it: answers the reads by itself from what it holds, and leaves
/// the other calls to the test.
struct Daemon {
    machine: Machine,
    accounts: Vec<AccountSummary>,
    reason: Option<StatusReason>,
    problem: AccountProblem,
    builtin: bool,
    storage: AccountStorage,
    /// The calls it was asked and did not answer by itself.
    asked: Vec<(u64, Call)>,
    /// Every other effect.
    effects: Vec<Effect>,
    /// Everything it was ever asked.
    calls: Vec<Call>,
}

impl Daemon {
    fn new(accounts: Vec<AccountSummary>) -> Self {
        Self {
            machine: Machine::new(None),
            accounts,
            reason: None,
            problem: AccountProblem::default(),
            builtin: true,
            storage: AccountStorage {
                used: Some(1 << 30),
                total: Some(5 << 30),
                level: StorageLevel::Normal,
                updated_at: Some(NOW - 60),
                checking: false,
                last_error: None,
            },
            asked: Vec::new(),
            effects: Vec::new(),
            calls: Vec::new(),
        }
    }

    /// Connected, with `count` accounts not syncing yet.
    fn with(count: u32) -> Self {
        let accounts = (1..=count)
            .map(|n| summary(n, AccountState::SetupNotFinished))
            .collect();
        let mut daemon = Self::new(accounts);
        daemon.connect();
        daemon
    }

    fn connect(&mut self) {
        self.input(Input::Connected(crate::VERSION.to_owned()));
    }

    fn input(&mut self, input: Input) {
        let effects = self.machine.handle(input);
        self.take(effects);
    }

    fn act(&mut self, action: Action) {
        self.input(Input::Act(action));
    }

    fn take(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            let Effect::Call(request, call) = effect else {
                self.effects.push(effect);
                continue;
            };
            self.calls.push(call.clone());
            match self.reply(&call) {
                Some(reply) => self.input(Input::Answered(request, reply)),
                None => self.asked.push((request, call)),
            }
        }
    }

    fn reply(&self, call: &Call) -> Option<Result<Reply, CallError>> {
        let known = |id: &String| self.accounts.iter().find(|account| account.id == *id);
        let gone = || {
            Err(CallError::Refused(DaemonError::UnknownAccount(
                String::new(),
            )))
        };
        Some(match call {
            Call::Accounts => Ok(Reply::Accounts(self.accounts.clone())),
            Call::RedirectUri => Ok(Reply::RedirectUri(REDIRECT.to_owned())),
            Call::Status(id) => known(id).map_or_else(gone, |account| {
                Ok(Reply::Status(AccountStatus {
                    state: account.state,
                    reason: self.reason,
                    email: account.email.clone(),
                }))
            }),
            Call::Problem(id) => {
                known(id).map_or_else(gone, |_| Ok(Reply::Problem(self.problem.clone())))
            }
            Call::Storage(id) => {
                known(id).map_or_else(gone, |_| Ok(Reply::Storage(self.storage.clone())))
            }
            Call::Details(id) => known(id).map_or_else(gone, |_| {
                Ok(Reply::Details(AccountDetails {
                    client_id: CLIENT.to_owned(),
                    builtin_client_id: self.builtin,
                }))
            }),
            Call::Report(_) => Ok(Reply::Done),
            _ => return None,
        })
    }

    /// The last call left to the test.
    fn last(&self) -> &Call {
        &self.asked.last().expect("a call was made").1
    }

    /// Answers the last call left to the test.
    fn answer(&mut self, result: Result<Reply, CallError>) {
        let (request, _) = self.asked.pop().expect("a call was made");
        self.input(Input::Answered(request, result));
    }

    fn refuse(&mut self, error: DaemonError) {
        self.answer(Err(CallError::Refused(error)));
    }

    fn step(&mut self, step: SignInStep) {
        self.input(Input::SignIn(id(100), step));
    }

    fn out(&mut self, step: SignOutStep) {
        self.input(Input::SignOut(id(200), step));
    }

    fn finished(&mut self, result: SignOutResult) {
        self.out(SignOutStep::Finished {
            result,
            reason: None,
            details: None,
        });
    }

    fn view(&self) -> View {
        self.machine.view(&clock())
    }

    fn screen(&self) -> Screen {
        self.view().screen
    }

    fn dialog(&self) -> DialogView {
        self.view().dialog
    }

    /// Opens the flow and starts a sign-in whose id is 100.
    fn begin(&mut self) {
        self.act(Action::AddAccount);
        self.act(Action::StartSignIn);
        self.answer(Ok(Reply::Started(id(100))));
    }

    /// Opens the browser for it.
    fn browse(&mut self) {
        self.begin();
        self.step(SignInStep::BrowserOpened {
            host: "login.microsoftonline.com".to_owned(),
        });
    }

    /// Opens the sign-out dialog of account `n` and starts sign-out 200.
    fn begin_sign_out(&mut self, n: u32) {
        self.act(Action::OpenSettings);
        self.input(Input::AskSignOut(id(n)));
        self.act(Action::SignOut);
        self.answer(Ok(Reply::Started(id(200))));
    }
}

fn failed(code: &str) -> SignInStep {
    SignInStep::Failed(SignInError {
        code: code.to_owned(),
        ..SignInError::default()
    })
}

// ---- Loading -------------------------------------------------------------------------------

#[test]
fn nothing_shows_before_the_daemon_said_what_there_is() {
    let machine = Machine::new(Some(id(1)));
    assert_eq!(machine.view(&clock()).screen, Screen::Loading);
    let mut machine = Machine::new(None);
    let effects = machine.handle(Input::Connected(crate::VERSION.to_owned()));
    assert_eq!(
        effects,
        [
            Effect::Call(0, Call::Accounts),
            Effect::Call(1, Call::RedirectUri)
        ]
    );
    assert_eq!(machine.view(&clock()).screen, Screen::Loading);
}

#[test]
fn no_accounts_is_the_first_run() {
    let daemon = Daemon::with(0);
    let view = daemon.view();
    assert_eq!(view.screen, Screen::Welcome);
    assert!(!view.sidebar);
}

#[test]
fn a_list_that_cannot_be_loaded_never_shows_welcome() {
    let mut machine = Machine::new(None);
    machine.handle(Input::Connected(crate::VERSION.to_owned()));
    machine.handle(Input::Answered(
        0,
        Err(CallError::Refused(DaemonError::Failed(
            "accounts.toml is a folder\u{202E}".to_owned(),
        ))),
    ));
    let view = machine.view(&clock());
    assert_eq!(view.screen, Screen::Unavailable);
    assert_eq!(
        view.unavailable.detail,
        "Details: \u{2068}accounts.toml is a folder\\u{202E}\u{2069}"
    );
    // Nothing else can be reached from there.
    for action in [Action::AddAccount, Action::OpenSettings] {
        assert_eq!(machine.handle(Input::Act(action)), []);
        assert_eq!(machine.view(&clock()).screen, Screen::Unavailable);
    }
    let copied = machine.handle(Input::Act(Action::CopyDetails));
    assert!(matches!(&copied[..], [Effect::Copy(text)]
        if text.starts_with("my-drive error: accounts_unavailable\naccounts.toml")));

    // Try again asks once, and says it is busy; a second failure ends that.
    let again = machine.handle(Input::Act(Action::LoadAccounts));
    assert!(matches!(&again[..], [Effect::Call(2, Call::Accounts)]));
    assert!(machine.view(&clock()).unavailable.retrying);
    assert_eq!(machine.handle(Input::Act(Action::LoadAccounts)), []);
    machine.handle(Input::Answered(
        2,
        Err(CallError::Refused(DaemonError::Failed(String::new()))),
    ));
    assert!(!machine.view(&clock()).unavailable.retrying);
    machine.handle(Input::Act(Action::LoadAccounts));
    machine.handle(Input::Answered(3, Ok(Reply::Accounts(Vec::new()))));
    assert_eq!(machine.view(&clock()).screen, Screen::Welcome);
}

#[test]
fn a_list_this_version_cannot_read_is_unavailable_too() {
    let mut machine = Machine::new(None);
    machine.handle(Input::Connected(crate::VERSION.to_owned()));
    machine.handle(Input::Answered(0, Err(CallError::Unsupported)));
    assert_eq!(machine.view(&clock()).screen, Screen::Unavailable);
}

#[test]
fn the_page_waits_for_the_header_of_its_account() {
    let mut machine = Machine::new(None);
    machine.handle(Input::Connected(crate::VERSION.to_owned()));
    let list = vec![summary(1, AccountState::SignedOut)];
    let effects = machine.handle(Input::Answered(0, Ok(Reply::Accounts(list))));
    let request = |wanted: &Call, effects: &[Effect]| {
        effects.iter().find_map(|effect| match effect {
            Effect::Call(request, call) if call == wanted => Some(*request),
            _ => None,
        })
    };
    let details = request(&Call::Details(id(1)), &effects).unwrap();
    let status = request(&Call::Status(id(1)), &effects).unwrap();
    assert_eq!(machine.view(&clock()).screen, Screen::Loading);
    machine.handle(Input::Answered(details, Err(CallError::Unsupported)));
    let effects = machine.handle(Input::Answered(
        status,
        Ok(Reply::Status(AccountStatus {
            state: AccountState::SignedOut,
            reason: Some(StatusReason::Ended),
            email: "user1@example.com".to_owned(),
        })),
    ));
    assert_eq!(
        machine.view(&clock()).screen,
        Screen::Loading,
        "Show details would appear a moment after the header"
    );
    let problem = request(&Call::Problem(id(1)), &effects).unwrap();
    machine.handle(Input::Answered(problem, Err(CallError::Unsupported)));
    let view = machine.view(&clock());
    assert_eq!(view.screen, Screen::Account);
    assert_eq!(view.account.title, "You're signed out");
    assert_eq!(view.account.details, "", "an older daemon has none");
}

#[test]
fn the_remembered_account_shows_and_a_missing_one_does_not() {
    let mut daemon = Daemon::with(3);
    assert_eq!(daemon.view().current, Some(0));
    assert_eq!(daemon.effects, [Effect::Remember(Some(id(1)))]);
    daemon.machine = Machine::new(Some(id(2)));
    daemon.effects.clear();
    daemon.connect();
    assert_eq!(daemon.view().current, Some(1));
    assert_eq!(daemon.effects, []);
    daemon.machine = Machine::new(Some(id(9)));
    daemon.connect();
    assert_eq!(daemon.view().current, Some(0));
}

#[test]
fn ids_and_doubles_that_no_daemon_sends_are_dropped() {
    let mut bad = summary(1, AccountState::SetupNotFinished);
    bad.id = "../../etc".to_owned();
    let mut daemon = Daemon::new(vec![
        bad,
        summary(2, AccountState::SetupNotFinished),
        summary(2, AccountState::SignedOut),
    ]);
    daemon.connect();
    let view = daemon.view();
    assert_eq!(view.rows.len(), 1);
    assert_eq!(view.rows[0].name, "Account 2");
}

// ---- Live updates --------------------------------------------------------------------------

#[test]
fn a_changed_account_is_read_again_and_an_answer_is_never_an_old_one() {
    let mut machine = Machine::new(None);
    machine.handle(Input::Connected(crate::VERSION.to_owned()));
    // Two changes while the first read runs make one more read, sent after it.
    assert_eq!(machine.handle(Input::AccountsChanged), []);
    assert_eq!(machine.handle(Input::AccountsChanged), []);
    let effects = machine.handle(Input::Answered(0, Ok(Reply::Accounts(Vec::new()))));
    let calls = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Call(_, Call::Accounts)))
        .count();
    assert_eq!(calls, 1);
}

#[test]
fn a_state_change_reaches_the_sidebar_and_the_header() {
    let mut daemon = Daemon::with(2);
    daemon.accounts[1].state = AccountState::SignedOut;
    daemon.reason = Some(StatusReason::Ended);
    daemon.input(Input::AccountChanged(id(2)));
    let view = daemon.view();
    assert_eq!(view.rows[1].state, "Needs attention");
    assert_eq!(
        view.account.title, "Not syncing yet",
        "another account shows"
    );
    daemon.problem.details = Some("my-drive error: ended".to_owned());
    daemon.input(Input::Show(id(2)));
    let view = daemon.view();
    assert_eq!(view.account.title, "You're signed out");
    assert_eq!(view.account.details, "my-drive error: ended");
    // Signed in again elsewhere: the old details leave with the old state.
    daemon.accounts[1].state = AccountState::SetupNotFinished;
    daemon.reason = None;
    daemon.input(Input::AccountChanged(id(2)));
    assert_eq!(daemon.view().account.title, "Not syncing yet");
    assert_eq!(daemon.view().account.details, "");
}

#[test]
fn an_account_removed_elsewhere_gives_its_place_to_the_next() {
    let mut daemon = Daemon::with(3);
    daemon.input(Input::Show(id(2)));
    daemon.accounts.remove(1);
    daemon.input(Input::AccountsChanged);
    assert_eq!(daemon.view().account.name, "Account 3");
    daemon.accounts.pop();
    daemon.input(Input::AccountsChanged);
    assert_eq!(daemon.view().account.name, "Account 1");
    daemon.accounts.clear();
    daemon.input(Input::AccountsChanged);
    assert_eq!(daemon.screen(), Screen::Welcome);
    assert_eq!(daemon.effects.last(), Some(&Effect::Remember(None)));
}

#[test]
fn settings_without_accounts_leaves_for_welcome() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    assert_eq!(daemon.screen(), Screen::Settings);
    daemon.accounts.clear();
    daemon.input(Input::AccountsChanged);
    assert_eq!(daemon.screen(), Screen::Welcome);
}

#[test]
fn an_account_the_daemon_no_longer_knows_brings_the_list_again() {
    let mut daemon = Daemon::with(2);
    daemon.accounts.remove(0);
    daemon.input(Input::AccountChanged(id(1)));
    let view = daemon.view();
    assert_eq!(view.rows.len(), 1);
    assert_eq!(view.account.name, "Account 2");
}

// ---- What is reported ----------------------------------------------------------------------

#[test]
fn the_daemon_is_told_what_shows_and_only_when_it_changes() {
    let mut daemon = Daemon::with(1);
    daemon.input(Input::Focused(true));
    daemon.input(Input::Focused(true));
    daemon.act(Action::OpenSettings);
    daemon.act(Action::Back);
    daemon.act(Action::AddAccount);
    let reports: Vec<_> = daemon
        .calls
        .iter()
        .filter_map(|call| match call {
            Call::Report(shown) => Some((shown.page, shown.account.is_some(), shown.focused)),
            _ => None,
        })
        .collect();
    assert_eq!(
        reports,
        [
            (ReportedPage::Account, true, false),
            (ReportedPage::Account, true, true),
            (ReportedPage::Settings, false, true),
            (ReportedPage::Account, true, true),
            (ReportedPage::AddAccount, false, true),
        ]
    );
    // A daemon that started again knows nothing: it is told.
    let before = daemon.calls.len();
    daemon.input(Input::Disconnected);
    daemon.connect();
    assert!(
        daemon.calls[before..]
            .iter()
            .any(|call| matches!(call, Call::Report(_)))
    );
}

// ---- Adding an account ---------------------------------------------------------------------

#[test]
fn an_account_is_added_from_the_first_run() {
    let mut daemon = Daemon::with(0);
    daemon.act(Action::AddAccount);
    let view = daemon.view();
    assert_eq!(view.screen, Screen::AddAccount);
    assert!(!view.sidebar, "nothing to list yet");
    assert_eq!(view.sign_in.stage, SignInStage::Ready);
    assert_eq!(view.sign_in.title, "Sign in to OneDrive");
    daemon.act(Action::StartSignIn);
    assert_eq!(daemon.last(), &Call::BeginSignIn(None));
    let view = daemon.view();
    assert_eq!(view.sign_in.stage, SignInStage::Starting);
    assert!(view.sign_in.primary.busy);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(SignInStep::CheckingStore);
    daemon.step(SignInStep::CreatingKeyring);
    assert_eq!(daemon.view().sign_in.title, "Set up your keyring");
    daemon.step(SignInStep::WaitingForKeyring);
    assert_eq!(daemon.view().sign_in.title, "Unlock your keyring");
    daemon.step(SignInStep::BrowserOpened {
        host: "login.example\u{202E}".to_owned(),
    });
    let view = daemon.view();
    assert_eq!(view.sign_in.title, "Continue in your browser");
    assert!(
        view.sign_in.body.contains("from login.microsoftonline.com"),
        "a host that is no host is not shown: {}",
        view.sign_in.body
    );
    daemon.accounts = vec![summary(1, AccountState::SetupNotFinished)];
    daemon.step(SignInStep::Succeeded { account: id(1) });
    let view = daemon.view();
    assert_eq!(view.screen, Screen::Account);
    assert_eq!(view.current, Some(0));
    assert_eq!(
        view.toast.text,
        "Signed in as \u{2068}user1@example.com\u{2069}"
    );
    assert!(daemon.effects.contains(&Effect::Alert), "nobody is looking");
}

#[test]
fn a_window_being_looked_at_asks_for_no_attention() {
    let mut daemon = Daemon::with(0);
    daemon.input(Input::Focused(true));
    daemon.browse();
    daemon.accounts = vec![summary(1, AccountState::SetupNotFinished)];
    daemon.step(SignInStep::Succeeded { account: id(1) });
    assert!(!daemon.effects.contains(&Effect::Alert));
}

#[test]
fn the_flow_goes_back_to_where_it_was_opened() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    daemon.act(Action::AddAccount);
    assert!(daemon.view().sidebar);
    daemon.act(Action::CancelSetup);
    assert_eq!(daemon.screen(), Screen::Settings);
    daemon.act(Action::Back);
    daemon.act(Action::AddAccount);
    daemon.act(Action::Back);
    assert_eq!(daemon.screen(), Screen::Account);
}

#[test]
fn esc_stops_the_attempt_first_and_the_flow_second() {
    let mut daemon = Daemon::with(1);
    daemon.browse();
    daemon.act(Action::Back);
    assert_eq!(daemon.last(), &Call::CancelSignIn(id(100)));
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Ready);
    // Once the daemon has ended it, nothing it says afterwards counts.
    daemon.step(failed(codes::ABORTED));
    daemon.step(SignInStep::Succeeded { account: id(1) });
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Ready);
    assert_eq!(daemon.view().toast.text, "");
    daemon.act(Action::Back);
    assert_eq!(daemon.screen(), Screen::Account);
}

#[test]
fn a_sign_in_cancelled_before_it_has_an_id_is_cancelled_when_it_gets_one() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    let (first, _) = daemon.asked.pop().unwrap();
    daemon.act(Action::CancelAttempt);
    daemon.act(Action::StartSignIn);
    daemon.input(Input::Answered(first, Ok(Reply::Started(id(99)))));
    assert_eq!(daemon.last(), &Call::CancelSignIn(id(99)));
    daemon.asked.pop();
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Starting);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(SignInStep::BrowserFailed);
    let view = daemon.view();
    assert!(view.sign_in.address_first);
}

#[test]
fn steps_that_come_before_the_id_wait_for_it() {
    let mut daemon = Daemon::with(0);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    daemon.input(Input::SignIn(id(5), failed(codes::OFFLINE)));
    daemon.step(SignInStep::CheckingStore);
    daemon.step(failed(codes::NO_KEYRING_OPEN));
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Starting);
    daemon.answer(Ok(Reply::Started(id(100))));
    assert_eq!(daemon.view().sign_in.title, "No keyring is open");
}

#[test]
fn trying_again_keeps_the_error_until_something_else_shows() {
    let mut daemon = Daemon::with(0);
    daemon.begin();
    daemon.step(failed(codes::KEYRING_STILL_LOCKED));
    let error = daemon.view().sign_in;
    assert_eq!(error.stage, SignInStage::Error);
    daemon.act(Action::StartSignIn);
    let busy = daemon.view().sign_in;
    assert!(busy.primary.busy);
    assert_eq!(busy.title, error.title);
    daemon.act(Action::CancelAttempt);
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Ready);
}

#[test]
fn every_refusal_to_start_has_its_row() {
    for (error, title) in [
        (
            DaemonError::TooManyAccounts("m".to_owned()),
            "my-drive can't add more accounts",
        ),
        (
            DaemonError::TooManySignIns("m".to_owned()),
            "Too many sign-ins at once",
        ),
        (
            DaemonError::Failed("m".to_owned()),
            "Sign-in couldn't start",
        ),
        (
            DaemonError::InvalidArgument("m".to_owned()),
            "Sign-in didn't work",
        ),
    ] {
        let mut daemon = Daemon::with(1);
        daemon.act(Action::AddAccount);
        daemon.act(Action::StartSignIn);
        daemon.refuse(error);
        let view = daemon.view().sign_in;
        assert_eq!(view.title, title);
        assert!(view.details.ends_with("\nm"), "{}", view.details);
    }
}

#[test]
fn a_program_the_daemon_does_not_trust_is_told_so() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    daemon.refuse(DaemonError::NotAllowed(String::new()));
    assert_eq!(daemon.dialog().kind, DialogKind::Refused);
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Ready);
    daemon.act(Action::CloseDialog);
    assert_eq!(daemon.dialog().kind, DialogKind::None);
}

#[test]
fn a_client_id_is_used_only_when_it_is_one() {
    let mut daemon = Daemon::with(0);
    daemon.act(Action::AddAccount);
    daemon.input(Input::TypeClientId("1a2b".to_owned()));
    daemon.act(Action::StartSignIn);
    assert_eq!(daemon.asked, []);
    daemon.input(Input::TypeClientId(format!(" {}", CLIENT.to_uppercase())));
    daemon.act(Action::StartSignIn);
    assert_eq!(daemon.last(), &Call::BeginSignIn(Some(CLIENT.to_owned())));
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(failed(codes::ADMIN_CONSENT_REQUIRED));
    let view = daemon.view().sign_in;
    assert!(view.advanced && view.advanced_open);
    daemon.act(Action::CopyRequest);
    assert!(matches!(daemon.effects.last(), Some(Effect::Copy(text))
        if text.contains(&format!("(client ID {CLIENT})"))));
}

#[test]
fn an_account_already_added_can_be_shown() {
    let mut daemon = Daemon::with(2);
    daemon.begin();
    daemon.step(SignInStep::Failed(SignInError {
        code: codes::ALREADY_ADDED.to_owned(),
        account_id: Some(id(2)),
        ..SignInError::default()
    }));
    daemon.act(Action::ShowAccount);
    let view = daemon.view();
    assert_eq!(view.screen, Screen::Account);
    assert_eq!(view.current, Some(1));
}

#[test]
fn the_address_is_copied_and_opened_only_while_it_is_waited_for() {
    let mut daemon = Daemon::with(0);
    daemon.begin();
    daemon.act(Action::CopySignInAddress);
    assert_eq!(daemon.asked, [], "there is no address yet");
    daemon.step(SignInStep::BrowserFailed);
    let address = SignInAddress::new(ADDRESS).unwrap();
    daemon.act(Action::CopySignInAddress);
    daemon.act(Action::CopySignInAddress);
    assert_eq!(daemon.asked.len(), 1, "asked once");
    daemon.answer(Ok(Reply::Address(address.clone())));
    assert_eq!(
        daemon.effects.last(),
        Some(&Effect::CopyAddress(address.clone()))
    );
    assert_eq!(daemon.view().toast.text, "Address copied");
    assert!(
        !format!("{:?}", daemon.effects).contains("secret"),
        "the address must not reach a log"
    );
    daemon.act(Action::OpenSignInAddress);
    daemon.answer(Ok(Reply::Address(address.clone())));
    assert_eq!(
        daemon.effects.last(),
        Some(&Effect::OpenAddress(id(100), address.clone()))
    );
    daemon.input(Input::AddressOpened(id(99), true));
    assert!(daemon.view().sign_in.address_first, "of another sign-in");
    daemon.input(Input::AddressOpened(id(100), true));
    assert!(!daemon.view().sign_in.address_first);
    // The answer to a sign-in that was cancelled meanwhile is not copied.
    daemon.act(Action::CopySignInAddress);
    let (request, _) = daemon.asked.pop().unwrap();
    daemon.act(Action::CancelAttempt);
    daemon.effects.clear();
    daemon.input(Input::Answered(request, Ok(Reply::Address(address))));
    assert_eq!(daemon.effects, []);
}

#[test]
fn an_account_removed_before_it_showed_ends_the_flow() {
    let mut daemon = Daemon::with(0);
    daemon.browse();
    daemon.step(SignInStep::Succeeded { account: id(7) });
    assert_eq!(daemon.screen(), Screen::Welcome);
}

const SIGNED_IN: &str = "Signed in as \u{2068}user2@example.com\u{2069}";

/// The daemon added account 2 at the end of sign-in `n`.
fn succeeds(daemon: &mut Daemon, n: u32) {
    if daemon.accounts.len() < 2 {
        daemon
            .accounts
            .push(summary(2, AccountState::SetupNotFinished));
    }
    daemon.input(Input::SignIn(
        id(n),
        SignInStep::Succeeded { account: id(2) },
    ));
}

/// Account 2 is on screen and named.
fn assert_named(daemon: &Daemon) {
    let view = daemon.view();
    assert_eq!(view.toast.text, SIGNED_IN);
    assert_eq!(view.current, Some(1));
    assert_eq!(view.screen, Screen::Account);
}

/// Only one call went unanswered: the daemon and its sign-in live on.
#[test]
fn a_sign_in_that_outlives_a_lost_call_is_cancelled_and_named_if_it_succeeds() {
    let mut daemon = Daemon::with(1);
    daemon.browse();
    daemon.input(Input::Disconnected);
    daemon.connect();
    assert_eq!(daemon.last(), &Call::CancelSignIn(id(100)));
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Ready);
    succeeds(&mut daemon, 100);
    assert_named(&daemon);

    // It succeeded while nobody was asked: said once the window can say it.
    let mut daemon = Daemon::with(1);
    daemon.browse();
    daemon.input(Input::Disconnected);
    succeeds(&mut daemon, 100);
    assert_eq!(daemon.view().toast.text, "", "no page to say it on");
    daemon.connect();
    assert_named(&daemon);
    assert_eq!(daemon.asked, [], "it has ended");
}

/// The call that starts it went unanswered, so its id was never heard.
#[test]
fn a_sign_in_whose_id_was_never_heard_is_cancelled_and_named_if_it_succeeds() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    daemon.input(Input::Disconnected);
    daemon.asked.clear();
    daemon.connect();
    daemon.step(SignInStep::CheckingStore);
    daemon.step(SignInStep::BrowserFailed);
    let cancelled: Vec<_> = daemon.asked.iter().map(|(_, call)| call.clone()).collect();
    assert_eq!(cancelled, [Call::CancelSignIn(id(100))], "once");
    succeeds(&mut daemon, 100);
    assert_named(&daemon);
}

/// Every sentence waits for its turn, whatever happens meanwhile.
#[test]
fn what_is_to_be_said_stays_until_it_was_shown() {
    let mut daemon = Daemon::with(1);
    let say = |daemon: &mut Daemon, text: &str| daemon.machine.toast(text.to_owned());
    let shown = |daemon: &mut Daemon| {
        let serial = daemon.view().toast.serial;
        daemon.input(Input::ToastShown(serial));
    };
    assert_eq!(daemon.view().toast, Toast::default());
    say(&mut daemon, "one");
    assert!(!daemon.view().toast.waiting);
    say(&mut daemon, "two");
    say(&mut daemon, "two");
    let first = daemon.view().toast;
    assert_eq!((first.text.as_str(), first.waiting), ("one", true));

    // The daemon leaves and comes back; the pages go with it, the sentences do not.
    daemon.input(Input::Disconnected);
    daemon.connect();
    assert_eq!(daemon.view().toast, first);

    // Said again while it is on screen, it starts afresh, and the end of its first time is not
    // the end of the second.
    say(&mut daemon, "one");
    let again = daemon.view().toast;
    assert_eq!(again.text, "one");
    assert_ne!(again.serial, first.serial);
    daemon.input(Input::ToastShown(first.serial));
    assert_eq!(daemon.view().toast, again);

    shown(&mut daemon);
    let second = daemon.view().toast;
    assert_eq!((second.text.as_str(), second.waiting), ("two", false));
    shown(&mut daemon);
    assert_eq!(daemon.view().toast, Toast::default(), "said once");
    daemon.machine.toast_serial = u32::MAX;
    say(&mut daemon, "three");
    assert_eq!(daemon.view().toast.serial, 1, "0 is none");
}

/// Two accounts added while nobody looked are both named.
#[test]
fn a_second_sign_in_does_not_hide_whom_the_first_one_was() {
    let mut daemon = Daemon::with(1);
    daemon.browse();
    succeeds(&mut daemon, 100);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    daemon.answer(Ok(Reply::Started(id(101))));
    daemon
        .accounts
        .push(summary(3, AccountState::SetupNotFinished));
    daemon.input(Input::SignIn(
        id(101),
        SignInStep::Succeeded { account: id(3) },
    ));
    let first = daemon.view().toast;
    assert_eq!(first.text, SIGNED_IN);
    daemon.input(Input::ToastShown(first.serial));
    assert!(daemon.view().toast.text.contains("user3@example.com"));
}

#[test]
fn leaving_while_the_new_account_is_on_its_way_still_names_it() {
    let leave: [fn(&mut Daemon); 3] = [
        |daemon| daemon.input(Input::Show(id(1))),
        |daemon| daemon.act(Action::OpenSettings),
        |daemon| daemon.act(Action::CancelSetup),
    ];
    for leave in leave {
        let mut daemon = Daemon::with(1);
        daemon.browse();
        daemon
            .accounts
            .push(summary(2, AccountState::SetupNotFinished));
        // The list is asked for and not answered yet.
        let effects = daemon.machine.handle(Input::SignIn(
            id(100),
            SignInStep::Succeeded { account: id(2) },
        ));
        leave(&mut daemon);
        assert_eq!(daemon.view().toast.text, "");
        daemon.take(effects);
        assert_named(&daemon);
    }
}

#[test]
fn a_sign_in_that_succeeds_as_it_is_cancelled_is_named() {
    let mut daemon = Daemon::with(1);
    daemon.browse();
    daemon.act(Action::CancelAttempt);
    assert_eq!(daemon.last(), &Call::CancelSignIn(id(100)));
    // Its end is on the way as the daemon answers that it knows none.
    daemon.refuse(DaemonError::UnknownSignIn(String::new()));
    succeeds(&mut daemon, 100);
    assert_named(&daemon);

    // Before the window heard its id, and in the dialog of an account.
    let mut daemon = Daemon::with(1);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    daemon
        .accounts
        .push(summary(2, AccountState::SetupNotFinished));
    daemon.step(SignInStep::Succeeded { account: id(2) });
    daemon.act(Action::CancelAttempt);
    assert_named(&daemon);

    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.act(Action::CloseDialog);
    succeeds(&mut daemon, 100);
    assert_named(&daemon);
}

#[test]
fn another_sign_in_under_way_keeps_its_page_when_the_one_before_succeeds() {
    let mut daemon = Daemon::with(1);
    daemon.browse();
    daemon.act(Action::CancelAttempt);
    daemon.asked.clear();
    daemon.act(Action::StartSignIn);
    daemon.answer(Ok(Reply::Started(id(101))));
    succeeds(&mut daemon, 100);
    let view = daemon.view();
    assert_eq!(view.toast.text, SIGNED_IN);
    assert_eq!(view.current, Some(1));
    assert_eq!(view.screen, Screen::AddAccount);
    assert_eq!(view.sign_in.stage, SignInStage::Starting);
}

#[test]
fn losing_the_daemon_while_the_new_account_is_on_its_way_still_names_it() {
    let mut daemon = Daemon::with(1);
    daemon.browse();
    daemon.machine.handle(Input::SignIn(
        id(100),
        SignInStep::Succeeded { account: id(2) },
    ));
    daemon.input(Input::Disconnected);
    daemon
        .accounts
        .push(summary(2, AccountState::SetupNotFinished));
    daemon.connect();
    assert_named(&daemon);
}

/// The request's text and its link are about the same app: the one the attempt used.
#[test]
fn the_administrator_s_request_names_the_client_id_the_sign_in_used() {
    const OTHER: &str = "9f8e7d6c-9f8e-9f8e-9f8e-9f8e7d6c5b4a";
    let copied = |daemon: &mut Daemon| {
        daemon.act(Action::CopyRequest);
        match daemon.effects.last() {
            Some(Effect::Copy(text)) => text.clone(),
            other => panic!("{other:?}"),
        }
    };
    let refused = |id: Option<&str>| {
        SignInStep::Failed(SignInError {
            code: codes::ADMIN_CONSENT_REQUIRED.to_owned(),
            admin_consent_address: id.map(|id| {
                format!("https://login.microsoftonline.com/{CLIENT}/adminconsent?client_id={id}")
            }),
            ..SignInError::default()
        })
    };
    for address in [Some(CLIENT), None] {
        let mut daemon = Daemon::with(0);
        daemon.act(Action::AddAccount);
        daemon.input(Input::TypeClientId(CLIENT.to_owned()));
        daemon.act(Action::StartSignIn);
        daemon.answer(Ok(Reply::Started(id(100))));
        daemon.step(refused(address));
        daemon.input(Input::TypeClientId(OTHER.to_owned()));
        let text = copied(&mut daemon);
        assert!(text.contains(&format!("(client ID {CLIENT})")), "{text}");
        assert!(!text.contains(OTHER), "{text}");
        assert_eq!(address.is_some(), text.contains("client_id="), "{text}");
    }
    // Whatever the window believes, the link decides.
    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(refused(Some(OTHER)));
    let text = copied(&mut daemon);
    assert!(text.contains(&format!("(client ID {OTHER})")), "{text}");
    assert!(text.contains(&format!("client_id={OTHER}")), "{text}");
    assert!(!text.contains(&format!("(client ID {CLIENT})")), "{text}");
}

/// A dialog that cannot be seen while the list is unavailable is still closed for good.
#[test]
fn closing_a_dialog_while_the_list_is_unavailable_stops_its_sign_in() {
    for action in [Action::CloseDialog, Action::Back] {
        let mut daemon = signed_out(StatusReason::Ended, true);
        daemon.act(Action::SignIn);
        daemon.answer(Ok(Reply::Started(id(100))));
        let effects = daemon.machine.handle(Input::AccountsChanged);
        let [Effect::Call(request, Call::Accounts)] = effects[..] else {
            panic!("{effects:?}");
        };
        daemon.input(Input::Answered(
            request,
            Err(CallError::Refused(DaemonError::Failed(String::new()))),
        ));
        assert_eq!(daemon.screen(), Screen::Unavailable);
        daemon.act(action);
        assert_eq!(daemon.last(), &Call::CancelSignIn(id(100)));
        assert_eq!(daemon.dialog().kind, DialogKind::None);
    }
}

// ---- Signing in again ----------------------------------------------------------------------

fn signed_out(reason: StatusReason, builtin: bool) -> Daemon {
    let mut daemon = Daemon::new(vec![
        summary(1, AccountState::SignedOut),
        summary(2, AccountState::SetupNotFinished),
    ]);
    daemon.reason = Some(reason);
    daemon.builtin = builtin;
    daemon.connect();
    daemon
}

#[test]
fn signing_in_again_runs_in_a_dialog() {
    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    assert_eq!(daemon.last(), &Call::SignInAgain(id(1)));
    let dialog = daemon.dialog();
    assert_eq!(dialog.kind, DialogKind::SignIn);
    assert_eq!(dialog.title, "Sign in to \u{2068}Account 1\u{2069}");
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Starting);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(SignInStep::BrowserFailed);
    daemon.accounts[0].state = AccountState::SetupNotFinished;
    daemon.step(SignInStep::Succeeded { account: id(1) });
    let view = daemon.view();
    assert_eq!(view.dialog.kind, DialogKind::None);
    assert_eq!(view.toast.text, "Signed in");
    assert_eq!(view.account.title, "Not syncing yet");
}

#[test]
fn a_refused_own_client_id_goes_back_to_the_built_in_one() {
    let mut daemon = signed_out(StatusReason::ClientRefused, false);
    assert_eq!(
        daemon.view().account.primary.action,
        Some(Action::SignInBuiltIn)
    );
    daemon.act(Action::SignInBuiltIn);
    assert_eq!(daemon.last(), &Call::SetClientId(id(1), None));
}

#[test]
fn a_busy_account_says_so_in_the_dialog() {
    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    daemon.refuse(DaemonError::Busy(String::new()));
    assert_eq!(
        daemon.view().sign_in.title,
        "\u{2068}Account 1\u{2069} is busy"
    );
    daemon.act(Action::CloseDialog);
    assert_eq!(daemon.dialog().kind, DialogKind::None);
}

#[test]
fn closing_the_dialog_stops_its_sign_in() {
    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(SignInStep::WaitingForKeyring);
    daemon.act(Action::CloseDialog);
    assert_eq!(daemon.last(), &Call::CancelSignIn(id(100)));
    assert_eq!(daemon.dialog().kind, DialogKind::None);
}

#[test]
fn a_sign_in_cancelled_elsewhere_closes_its_dialog() {
    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(failed(codes::ABORTED));
    assert_eq!(daemon.dialog().kind, DialogKind::None);
}

#[test]
fn a_dialog_closes_when_its_account_leaves() {
    let mut daemon = signed_out(StatusReason::Ended, true);
    daemon.act(Action::SignIn);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.accounts.remove(0);
    daemon.input(Input::AccountsChanged);
    let view = daemon.view();
    assert_eq!(view.dialog.kind, DialogKind::None);
    assert_eq!(view.account.name, "Account 2");
}

#[test]
fn the_client_id_dialog_saves_goes_back_and_offers_the_built_in_one() {
    let mut daemon = Daemon::with(1);
    daemon.builtin = false;
    daemon.input(Input::AccountChanged(id(1)));
    daemon.act(Action::OpenSettings);
    daemon.input(Input::ChangeClientId(id(1)));
    let dialog = daemon.dialog();
    assert_eq!(dialog.kind, DialogKind::ClientId);
    assert!(dialog.built_in);
    assert_eq!(dialog.redirect_uri, REDIRECT);
    daemon.input(Input::SaveClientId("no".to_owned()));
    assert_eq!(daemon.asked, []);
    daemon.input(Input::SaveClientId(CLIENT.to_owned()));
    assert_eq!(
        daemon.last(),
        &Call::SetClientId(id(1), Some(CLIENT.to_owned()))
    );
    assert!(daemon.dialog().primary.busy);
    daemon.answer(Ok(Reply::Started(id(100))));
    daemon.step(failed(codes::PROVIDER_ERROR));
    let dialog = daemon.dialog();
    assert_eq!(dialog.primary.text, "Try again");
    assert_eq!(dialog.back.action, Some(Action::EditClientId));
    daemon.act(Action::EditClientId);
    assert_eq!(daemon.dialog().primary.text, "Save and sign in");
    daemon.act(Action::UseBuiltInId);
    assert_eq!(daemon.last(), &Call::SetClientId(id(1), None));
}

// ---- Settings ------------------------------------------------------------------------------

#[test]
fn a_name_is_checked_before_it_is_sent() {
    let mut daemon = Daemon::with(1);
    daemon.input(Input::Rename(id(1), "  ".to_owned()));
    assert_eq!(daemon.view().rows[0].name_error, "Enter a name.");
    daemon.input(Input::Rename(id(1), " Account 1 ".to_owned()));
    assert_eq!(daemon.view().rows[0].name_error, "");
    assert_eq!(daemon.asked, [], "it is the same name");
    daemon.input(Input::Rename(id(1), " Home ".to_owned()));
    assert_eq!(daemon.last(), &Call::Rename(id(1), "Home".to_owned()));
    daemon.accounts[0].name = "Home".to_owned();
    daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
    assert_eq!(daemon.view().rows[0].name, "Home");
    daemon.input(Input::Rename(id(1), "Work".to_owned()));
    daemon.refuse(DaemonError::Failed(String::new()));
    assert_eq!(
        daemon.view().rows[0].name_error,
        "my-drive couldn't save the name. Try again."
    );
}

/// The renames the daemon was asked for, of account 1.
fn renames(daemon: &Daemon) -> Vec<&str> {
    daemon
        .calls
        .iter()
        .filter_map(|call| match call {
            Call::Rename(_, name) => Some(name.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_name_changed_back_at_once_is_changed_back() {
    let mut daemon = Daemon::with(1);
    daemon.input(Input::Rename(id(1), "Home".to_owned()));
    // One call at a time, and only the last of what was typed meanwhile.
    daemon.input(Input::Rename(id(1), "Attic".to_owned()));
    daemon.input(Input::Rename(id(1), "Account 1".to_owned()));
    assert_eq!(renames(&daemon), ["Home"]);
    daemon.accounts[0].name = "Home".to_owned();
    daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
    assert_eq!(renames(&daemon), ["Home", "Account 1"]);
    // The same name again meanwhile asks nothing.
    daemon.input(Input::Rename(id(1), "Account 1".to_owned()));
    daemon.accounts[0].name = "Account 1".to_owned();
    daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
    assert_eq!(renames(&daemon).len(), 2);
    assert_eq!(daemon.view().rows[0].name, "Account 1");
    // One that failed can be tried again; one changed elsewhere, changed back.
    daemon.input(Input::Rename(id(1), "Home".to_owned()));
    daemon.refuse(DaemonError::Failed(String::new()));
    daemon.input(Input::Rename(id(1), "Home".to_owned()));
    daemon.accounts[0].name = "Home".to_owned();
    daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
    daemon.accounts[0].name = "Elsewhere".to_owned();
    daemon.input(Input::AccountsChanged);
    daemon.input(Input::Rename(id(1), "Home".to_owned()));
    assert_eq!(
        renames(&daemon),
        ["Home", "Account 1", "Home", "Home", "Home"]
    );
}

#[test]
fn a_name_being_typed_is_saved_when_its_field_leaves_the_screen() {
    let leave: [fn(&mut Daemon); 5] = [
        |daemon| daemon.input(Input::Show(id(2))),
        |daemon| daemon.act(Action::AddAccount),
        |daemon| daemon.act(Action::Back),
        |daemon| daemon.input(Input::Tab(1)),
        |daemon| daemon.input(Input::Closing),
    ];
    for leave in leave {
        let mut daemon = Daemon::with(2);
        daemon.act(Action::OpenSettings);
        daemon.input(Input::TypeName(id(1), "Home".to_owned()));
        assert_eq!(renames(&daemon), [""; 0], "still being typed");
        assert!(!daemon.machine.saving());
        leave(&mut daemon);
        assert_eq!(renames(&daemon), ["Home"]);
        assert!(daemon.machine.saving());
        daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
        assert!(!daemon.machine.saving());
    }
    // Given up with Esc, or no name at all: nothing to save.
    for typed in ["Account 1", "  "] {
        let mut daemon = Daemon::with(1);
        daemon.act(Action::OpenSettings);
        daemon.input(Input::TypeName(id(1), "Home".to_owned()));
        daemon.input(Input::TypeName(id(1), typed.to_owned()));
        daemon.act(Action::Back);
        assert_eq!(renames(&daemon), [""; 0]);
        assert_eq!(daemon.view().rows[0].name_error, "");
    }
}

/// The daemon is lost before it has the name typed last: it gets it when it is back, once.
#[test]
fn a_name_the_daemon_was_not_there_for_is_sent_when_it_is_back() {
    let typed = |text: &str| Input::TypeName(id(1), text.to_owned());
    let entered = |text: &str| Input::Rename(id(1), text.to_owned());
    // Still in its field; waiting for the call before; both, the later one counts; entered
    // just after the daemon left.
    let cases: [(&[Input], &[Input], &str); 5] = [
        (&[typed("Home")], &[], "Home"),
        (&[entered("Attic"), entered("Home")], &[], "Home"),
        (
            &[entered("Attic"), entered("Cellar"), typed("Home")],
            &[],
            "Home",
        ),
        (
            &[entered("Attic"), entered("Home"), typed(" ")],
            &[],
            "Home",
        ),
        (&[], &[entered("Home")], "Home"),
    ];
    for (before, after, wanted) in cases {
        let mut daemon = Daemon::with(2);
        daemon.act(Action::OpenSettings);
        for input in before {
            daemon.input(input.clone());
        }
        daemon.input(Input::Disconnected);
        for input in after {
            daemon.input(input.clone());
        }
        daemon.asked.clear();
        daemon.calls.clear();
        daemon.connect();
        assert_eq!(renames(&daemon), [wanted], "{before:?} {after:?}");
        assert_eq!(daemon.view().rows[0].given_name, wanted);
        assert!(daemon.machine.saving());
        daemon.accounts[0].name = wanted.to_owned();
        daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
        daemon.input(Input::Disconnected);
        daemon.connect();
        assert_eq!(renames(&daemon), [wanted], "once");
    }

    // A daemon that does not answer the call is not asked for ever.
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    daemon.input(typed("Home"));
    for _ in 0..3 {
        daemon.input(Input::Disconnected);
        daemon.connect();
    }
    assert_eq!(renames(&daemon), ["Home"]);

    // Its account is gone, or the text is no name: nothing to send.
    let mut daemon = Daemon::with(2);
    daemon.act(Action::OpenSettings);
    daemon.input(typed("Home"));
    daemon.input(Input::TypeName(id(2), "  ".to_owned()));
    daemon.input(Input::Disconnected);
    daemon.accounts.remove(0);
    daemon.connect();
    assert_eq!(renames(&daemon), [""; 0]);
}

/// Esc gives back the name that was sent last, and a name typed is compared with that one.
#[test]
fn the_name_given_is_the_one_sent_last() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    let given = |daemon: &Daemon| daemon.view().rows[0].given_name.clone();
    assert_eq!(given(&daemon), "Account 1");
    daemon.input(Input::Rename(id(1), "Home".to_owned()));
    assert_eq!(given(&daemon), "Home");
    assert_eq!(daemon.view().rows[0].name, "Account 1");
    // The old name typed again and left in the field is a change.
    daemon.input(Input::TypeName(id(1), "Account 1".to_owned()));
    daemon.act(Action::Back);
    assert_eq!(given(&daemon), "Account 1");
    daemon.accounts[0].name = "Home".to_owned();
    daemon.answer(Ok(Reply::Renamed(RenameResult::Ok)));
    assert_eq!(renames(&daemon), ["Home", "Account 1"]);
    // One that was refused is not the name.
    daemon.refuse(DaemonError::Failed(String::new()));
    assert_eq!(given(&daemon), "Home");
}

#[test]
fn a_refused_name_never_takes_the_place_of_an_open_dialog() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    daemon.input(Input::Rename(id(1), "Home".to_owned()));
    let (request, _) = daemon.asked.pop().unwrap();
    daemon.input(Input::AskSignOut(id(1)));
    daemon.input(Input::Answered(
        request,
        Err(CallError::Refused(DaemonError::NotAllowed(String::new()))),
    ));
    let view = daemon.view();
    assert_eq!(view.dialog.kind, DialogKind::SignOut);
    assert_eq!(
        view.rows[0].name_error,
        "my-drive couldn't save the name. Try again."
    );
}

#[test]
fn signing_out_removes_the_card_and_moves_on_to_the_next() {
    let mut daemon = Daemon::with(3);
    daemon.begin_sign_out(2);
    assert!(daemon.dialog().primary.busy);
    daemon.act(Action::CloseDialog);
    assert_eq!(daemon.dialog().kind, DialogKind::SignOut, "its end decides");
    daemon.out(SignOutStep::WaitingForKeyring);
    assert_eq!(daemon.dialog().title, "Unlock your keyring");
    daemon.accounts.remove(1);
    // The list can come before the end.
    daemon.input(Input::AccountsChanged);
    assert_eq!(daemon.dialog().kind, DialogKind::SignOut);
    daemon.finished(SignOutResult::Ok);
    let view = daemon.view();
    assert_eq!(view.dialog.kind, DialogKind::None);
    assert_eq!(view.screen, Screen::Settings);
    assert_eq!(view.rows.len(), 2);
    assert_eq!(view.toast.text, "Signed out of \u{2068}Account 2\u{2069}");
    assert_eq!((view.focus_card.serial, view.focus_card.value), (1, 1));
}

#[test]
fn signing_out_of_the_last_account_shows_welcome() {
    let mut daemon = Daemon::with(1);
    daemon.begin_sign_out(1);
    daemon.accounts.clear();
    daemon.finished(SignOutResult::Ok);
    let view = daemon.view();
    assert_eq!(view.screen, Screen::Welcome);
    assert_eq!(view.focus_card.serial, 0);
}

#[test]
fn a_locked_keyring_leaves_two_ways_out() {
    let mut daemon = Daemon::with(1);
    daemon.begin_sign_out(1);
    daemon.finished(SignOutResult::KeyringStillLocked);
    let dialog = daemon.dialog();
    assert_eq!(dialog.title, "The sign-in couldn't be deleted");
    assert_eq!(dialog.destructive.action, Some(Action::RemoveAnyway));
    daemon.act(Action::SignOut);
    assert_eq!(daemon.last(), &Call::SignOut(id(1), false));
    daemon.answer(Ok(Reply::Started(id(200))));
    daemon.finished(SignOutResult::KeyringStillLocked);
    daemon.act(Action::RemoveAnyway);
    assert_eq!(daemon.last(), &Call::SignOut(id(1), true));
    daemon.answer(Ok(Reply::Started(id(200))));
    daemon.finished(SignOutResult::Failed);
    let dialog = daemon.dialog();
    assert_eq!(
        dialog.title,
        "Couldn't sign out of \u{2068}Account 1\u{2069}"
    );
    assert!(dialog.body.starts_with("Nothing was changed"));
    // Trying again keeps the choice.
    daemon.act(Action::SignOut);
    assert_eq!(daemon.last(), &Call::SignOut(id(1), true));
}

#[test]
fn only_what_the_user_confirmed_is_asked() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    daemon.input(Input::AskSignOut(id(1)));
    daemon.act(Action::RemoveAnyway);
    assert_eq!(daemon.asked, [], "not offered here");
    daemon.act(Action::CloseDialog);
    assert_eq!(daemon.dialog().kind, DialogKind::None);
    daemon.act(Action::SignOut);
    daemon.act(Action::RemoveAnyway);
    assert_eq!(daemon.asked, []);
}

#[test]
fn a_keyring_window_waited_for_can_be_given_up() {
    let mut daemon = Daemon::with(1);
    daemon.begin_sign_out(1);
    daemon.out(SignOutStep::WaitingForKeyring);
    daemon.act(Action::CloseDialog);
    daemon.act(Action::CloseDialog);
    assert_eq!(daemon.last(), &Call::CancelSignOut(id(200)));
    assert_eq!(daemon.asked.len(), 1, "asked once");
    assert!(daemon.dialog().cancel.busy);
    daemon.finished(SignOutResult::Cancelled);
    assert_eq!(daemon.dialog().kind, DialogKind::None);
    assert_eq!(daemon.view().rows.len(), 1);
}

#[test]
fn a_result_this_version_does_not_know_asks_the_list() {
    let mut daemon = Daemon::with(2);
    daemon.begin_sign_out(1);
    daemon.finished(SignOutResult::Unknown);
    assert!(!daemon.dialog().report);
    assert_eq!(
        daemon.dialog().title,
        "Couldn't sign out of \u{2068}Account 1\u{2069}"
    );
    daemon.act(Action::SignOut);
    daemon.answer(Ok(Reply::Started(id(200))));
    daemon.accounts.remove(0);
    daemon.finished(SignOutResult::Unknown);
    assert_eq!(daemon.dialog().kind, DialogKind::None);
    assert!(daemon.view().toast.text.starts_with("Signed out of"));
}

#[test]
fn an_account_being_signed_out_elsewhere_is_busy() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::OpenSettings);
    daemon.input(Input::AskSignOut(id(1)));
    daemon.act(Action::SignOut);
    daemon.refuse(DaemonError::Busy(String::new()));
    assert_eq!(daemon.dialog().title, "\u{2068}Account 1\u{2069} is busy");
    // When it is done, the dialog leaves with the account.
    daemon.accounts.clear();
    daemon.input(Input::AccountsChanged);
    assert_eq!(daemon.dialog().kind, DialogKind::None);
}

#[test]
fn the_background_service_s_version_shows_only_when_it_is_another() {
    let mut daemon = Daemon::with(1);
    assert_eq!(daemon.view().service, "");
    daemon.input(Input::Connected("9.8.7".to_owned()));
    assert!(daemon.view().service.contains("version 9.8.7."));
    daemon.input(Input::Connected("no\nversion".to_owned()));
    assert_eq!(daemon.view().service, "");
}

// ---- Checking ------------------------------------------------------------------------------

#[test]
fn a_check_runs_once_at_a_time_and_only_on_the_account_page() {
    let mut daemon = Daemon::with(1);
    daemon.storage.last_error = Some(StorageError::Offline);
    daemon.input(Input::AccountChanged(id(1)));
    assert!(daemon.machine.follows_time());
    daemon.act(Action::CheckNow);
    daemon.act(Action::CheckNow);
    assert_eq!(daemon.asked.len(), 1);
    assert!(daemon.view().storage.retry.busy);
    daemon.answer(Ok(Reply::Done));
    assert!(!daemon.view().storage.retry.busy);
    daemon.act(Action::OpenSettings);
    daemon.act(Action::CheckNow);
    assert_eq!(daemon.asked, []);
    daemon.input(Input::CheckAccount(id(1)));
    assert_eq!(daemon.last(), &Call::CheckNow(id(1)));
}

#[test]
fn unlock_asks_the_password_store_once() {
    let mut daemon = Daemon::new(vec![summary(1, AccountState::KeyringLocked)]);
    daemon.connect();
    daemon.act(Action::Unlock);
    daemon.act(Action::Unlock);
    assert_eq!(daemon.asked.len(), 1);
    assert!(daemon.view().account.primary.busy);
}

// ---- The daemon goes away ------------------------------------------------------------------

#[test]
fn the_daemon_going_away_ends_a_sign_in_and_keeps_the_page() {
    let mut daemon = Daemon::with(2);
    daemon.input(Input::Show(id(2)));
    daemon.act(Action::AddAccount);
    daemon.input(Input::TypeClientId(CLIENT.to_owned()));
    daemon.act(Action::StartSignIn);
    let (request, _) = daemon.asked.pop().unwrap();
    daemon.input(Input::Disconnected);
    assert_eq!(daemon.screen(), Screen::Loading);
    // An answer from before does not count, and has nothing to cancel at the new daemon.
    daemon.input(Input::Answered(request, Ok(Reply::Started(id(100)))));
    assert_eq!(daemon.asked, []);
    daemon.connect();
    let view = daemon.view();
    assert_eq!(view.screen, Screen::AddAccount);
    assert_eq!(view.sign_in.stage, SignInStage::Ready);
    assert_eq!(view.sign_in.client_id, CLIENT);
    daemon.act(Action::Back);
    assert_eq!(daemon.view().current, Some(1));
}

#[test]
fn the_daemon_going_away_closes_a_sign_out() {
    let mut daemon = Daemon::with(2);
    daemon.begin_sign_out(2);
    daemon.input(Input::Disconnected);
    daemon.connect();
    let view = daemon.view();
    assert_eq!(view.dialog.kind, DialogKind::None);
    assert_eq!(view.screen, Screen::Settings);
}

#[test]
fn a_call_that_got_no_answer_leaves_no_busy_button() {
    let mut daemon = Daemon::with(1);
    daemon.act(Action::AddAccount);
    daemon.act(Action::StartSignIn);
    daemon.answer(Err(CallError::Lost));
    assert_eq!(daemon.view().sign_in.stage, SignInStage::Ready);
}

// ---- Any order -----------------------------------------------------------------------------

fn any_error() -> impl Strategy<Value = SignInError> {
    prop_oneof![
        Just(codes::ABORTED),
        Just(codes::OFFLINE),
        Just(codes::KEYRING_STILL_LOCKED),
        Just(codes::ALREADY_ADDED),
        Just("new"),
    ]
    .prop_map(|code| SignInError {
        code: code.to_owned(),
        account_id: Some(id(1)),
        ..SignInError::default()
    })
}

fn any_sign_in_step() -> impl Strategy<Value = SignInStep> {
    prop_oneof![
        Just(SignInStep::CheckingStore),
        Just(SignInStep::WaitingForKeyring),
        Just(SignInStep::CreatingKeyring),
        Just(SignInStep::BrowserFailed),
        Just(SignInStep::BrowserOpened {
            host: "login.microsoftonline.com".to_owned()
        }),
        (1u32..4).prop_map(|n| SignInStep::Succeeded { account: id(n) }),
        any_error().prop_map(SignInStep::Failed),
        Just(SignInStep::Unknown("later".to_owned())),
    ]
}

fn any_sign_out_step() -> impl Strategy<Value = SignOutStep> {
    prop_oneof![
        Just(SignOutStep::WaitingForKeyring),
        Just(SignOutStep::Unknown("later".to_owned())),
        prop_oneof![
            Just(SignOutResult::Ok),
            Just(SignOutResult::Cancelled),
            Just(SignOutResult::KeyringStillLocked),
            Just(SignOutResult::Failed),
            Just(SignOutResult::Unknown),
        ]
        .prop_map(|result| SignOutStep::Finished {
            result,
            reason: None,
            details: None
        }),
    ]
}

/// What can happen to a window, in terms of a [`Daemon`].
#[derive(Debug, Clone)]
enum Event {
    Input(Box<Input>),
    /// The accounts the daemon holds become these.
    Accounts(Vec<u32>),
    /// The oldest call left open is answered.
    Answer(Result<Option<u32>, DaemonError>),
    Reconnect,
}

impl Event {
    fn input(input: Input) -> Self {
        Self::Input(Box::new(input))
    }
}

fn any_event() -> impl Strategy<Value = Event> {
    let account = (1u32..4).prop_map(id);
    prop_oneof![
        6 => proptest::sample::select(Action::ALL.to_vec())
            .prop_map(|action| Event::input(Input::Act(action))),
        4 => ((99u32..102).prop_map(id), any_sign_in_step())
            .prop_map(|(id, step)| Event::input(Input::SignIn(id, step))),
        3 => ((99u32..102).prop_map(id), any_sign_out_step())
            .prop_map(|(id, step)| Event::input(Input::SignOut(id, step))),
        1 => (1u32..5).prop_map(|n| Event::input(Input::Show(id(n)))),
        2 => account.clone().prop_map(|id| Event::input(Input::AskSignOut(id))),
        1 => account.clone().prop_map(|id| Event::input(Input::ChangeClientId(id))),
        1 => account.clone().prop_map(|id| Event::input(Input::AccountChanged(id))),
        1 => Just(Event::input(Input::SaveClientId(CLIENT.to_owned()))),
        1 => (account.clone(), "[ab ]{0,2}")
            .prop_map(|(id, name)| Event::input(Input::Rename(id, name))),
        1 => (account, "[ab ]{0,2}")
            .prop_map(|(id, name)| Event::input(Input::TypeName(id, name))),
        1 => Just(Event::input(Input::Closing)),
        1 => any::<bool>().prop_map(|on| Event::input(Input::Focused(on))),
        1 => (0u32..6).prop_map(|serial| Event::input(Input::ToastShown(serial))),
        2 => proptest::sample::subsequence(vec![1, 2, 3], 0..=3).prop_map(Event::Accounts),
        5 => prop_oneof![
            4 => (99u32..102).prop_map(|n| Ok(Some(n))),
            1 => Just(Ok(None)),
            1 => Just(Err(DaemonError::Busy(String::new()))),
            1 => Just(Err(DaemonError::NotAllowed(String::new()))),
            1 => Just(Err(DaemonError::UnknownAccount(String::new()))),
        ].prop_map(Event::Answer),
        1 => Just(Event::Reconnect),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// Whatever happens in whatever order, the window never says something untrue: welcome only
    /// without accounts, a sign-in error only for a sign-in, a dialog only for an account that
    /// is there or is being signed out, and the sidebar's selection is always a row.
    #[test]
    fn no_order_of_events_breaks_the_window(events in prop::collection::vec(any_event(), 0..60)) {
        let mut daemon = Daemon::with(2);
        for event in events {
            match event {
                Event::Input(input) => daemon.input(*input),
                Event::Accounts(numbers) => {
                    daemon.accounts = numbers
                        .into_iter()
                        .map(|n| summary(n, AccountState::SetupNotFinished))
                        .collect();
                    daemon.input(Input::AccountsChanged);
                }
                Event::Answer(result) => {
                    if !daemon.asked.is_empty() {
                        let (request, _) = daemon.asked.remove(0);
                        let result = match result {
                            Ok(Some(n)) => Ok(Reply::Started(id(n))),
                            Ok(None) => Ok(Reply::Done),
                            Err(error) => Err(CallError::Refused(error)),
                        };
                        daemon.input(Input::Answered(request, result));
                    }
                }
                Event::Reconnect => {
                    daemon.input(Input::Disconnected);
                    daemon.asked.clear();
                    daemon.connect();
                }
            }
            let view = daemon.view();
            prop_assert_eq!(view.screen == Screen::Welcome,
                view.rows.is_empty() && !matches!(view.screen, Screen::AddAccount));
            prop_assert_eq!(view.current.is_none(), view.rows.is_empty());
            prop_assert!(view.current.is_none_or(|row| row < view.rows.len()));
            prop_assert!(!view.sidebar || !view.rows.is_empty());
            prop_assert_eq!(view.toast.serial == 0, view.toast.text.is_empty());
            if view.screen == Screen::AddAccount {
                prop_assert!(!view.sign_in.title.is_empty());
                prop_assert!(!matches!(view.dialog.kind,
                    DialogKind::SignIn | DialogKind::ClientId | DialogKind::SignOut));
            }
            if view.dialog.kind != DialogKind::None {
                prop_assert!(!view.dialog.title.is_empty());
            }
            // Every state has a way on: a button that can be pressed, or work under way.
            if matches!(view.dialog.kind, DialogKind::SignIn | DialogKind::ClientId) {
                prop_assert!(!view.dialog.cancel.busy && !view.dialog.cancel.text.is_empty());
            }
        }
        // Nothing the daemon runs for this window is left behind: a new one starts clean.
        daemon.input(Input::Disconnected);
        daemon.asked.clear();
        daemon.connect();
        prop_assert!(!matches!(daemon.dialog().kind, DialogKind::SignIn | DialogKind::SignOut));
    }

    /// The steps of one sign-in, in any order and with the id arriving anywhere among them,
    /// show the same as the same steps after the id.
    #[test]
    fn the_moment_the_id_arrives_changes_nothing(
        steps in prop::collection::vec(any_sign_in_step(), 0..12),
        at in 0usize..12,
    ) {
        let run = |at: usize| {
            let mut daemon = Daemon::with(1);
            daemon.act(Action::AddAccount);
            daemon.act(Action::StartSignIn);
            for (index, step) in steps.iter().enumerate() {
                if index == at {
                    daemon.answer(Ok(Reply::Started(id(100))));
                }
                daemon.step(step.clone());
            }
            if at >= steps.len() {
                daemon.answer(Ok(Reply::Started(id(100))));
            }
            let view = daemon.view();
            (view.screen, view.sign_in, view.toast)
        };
        prop_assert_eq!(run(at), run(0));
    }
}
