//! An account's change feed: reads the drive's changes from Microsoft Graph and applies them to
//! the account's state database, page by page, for as long as the account exists. It runs beside
//! the account's task (`account`) and is started and stopped with it.
//!
//! # When it runs
//!
//! It opens the state database at once, so what is known can be shown while offline or signed
//! out, and asks Microsoft nothing before the account's task hands it a session whose identity
//! check passed. Then it reads the changes every [`crate::Timing::changes`], and at once when the
//! user asks (`CheckNow`). A stop, a sign-out and the daemon's own end interrupt it anywhere: a
//! page is applied whole or not at all, and the next run goes on from the last one.
//!
//! # Questions
//!
//! What the drive merely left out proves no deletion (ARCHITECTURE §6, "Silence is not a
//! deletion"). So once the changes are read to their end, the drive is asked for each such item by
//! its id, a few at a time, and what it says is recorded in one call; then the changes are read
//! again, and the questions the answers brought are asked, until there are none. It is all one
//! loop: no page is applied while questions are under way, which would make the answers too old.
//! An item the drive gives no answer about rests by itself, longer each time; being offline,
//! throttled or signed out ends the round, with the answers there are recorded.
//!
//! # What fails
//!
//! - Offline, throttled, Microsoft's own errors: nothing is wrong with the link, so it is asked
//!   again after a wait that doubles, never before the time Microsoft gave, whoever asks.
//! - A refused link, a request to list everything again, a page that cannot be used, a sequence
//!   without an end: the state database says where to go on ([`my_drive_state::Store::recover`]).
//!   When that failed too often, or every sequence asks for the whole drive again
//!   ([`Relisting::Later`]), the feed rests for [`crate::Timing::rest`]: each try may list the
//!   whole drive, which costs the user's traffic and Microsoft's patience. `CheckNow` ends the
//!   rest, at most once per [`crate::Timing::rest_gap`].
//! - An answer that ends the sign-in: the account's own task is woken, whose check decides what it
//!   means and tells the user.
//! - The database: tried again after a wait that doubles.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{StreamExt as _, stream};
use my_drive_ipc::types::TreeProblem;
use my_drive_log::chain;
use my_drive_onedrive::{
    DeltaAnswer, DeltaFrom, DriveId as GraphDriveId, Error as ProviderError, Graph, GraphLink,
    Session,
};
use my_drive_state::{
    Answer, Answered, Cursor, DriveId, Error as StateError, Failure, ItemId, Question, Recovery,
    Relisting,
};
use tracing::{debug, info, warn};

use crate::{
    cancel::either,
    remote,
    shared::{Runtime, Shared},
    tree::{AccountTree, Step, TreeError, View, unix_at},
    waiting::backoff,
};

/// How often in a row a page may turn out to be of an old cursor before the feed waits: only
/// another writer of the drive makes one, and there is none.
const MAX_STALE: u32 = 3;

/// How many items are asked about before their answers are recorded: at a few requests each, a
/// few minutes in which the drive's changes wait.
const QUESTIONS: usize = 2000;

/// How many requests about items are under way at once.
const AT_A_TIME: usize = 4;

/// How often one round asks before it leaves the rest to the next.
const MAX_ASKED: u32 = 50;

/// How many items in a row may get no answer before it is the drive's trouble, not theirs.
const MAX_UNANSWERED: usize = 8;

/// Numbers the feeds, so one ends only the "reading" it began.
static FEEDS: AtomicU64 = AtomicU64::new(1);

/// How a round that did not reach the end of the changes ended.
enum Ended {
    /// The account's task took the session back.
    NoSession,
    /// The account is gone.
    Gone,
    /// Microsoft's answer, or none; `whole` when it was to the request for the whole drive.
    Provider { error: ProviderError, whole: bool },
    /// The state database.
    Database(TreeError),
    /// The feed rests, for this reason.
    Rest(TreeProblem),
}

/// What the feed waits for.
enum Next {
    /// A session.
    Session,
    /// This long.
    Wait(Duration),
    /// Nothing: the feed ends.
    Stop,
}

struct Feed {
    shared: Arc<Shared>,
    id: String,
    runtime: Runtime,
    session: tokio::sync::watch::Receiver<Option<Session>>,
    tree: Arc<AccountTree>,
    number: u64,
    /// Rounds in a row that failed.
    failures: u32,
    /// `CheckNow` came, and may end a rest.
    asked: bool,
    /// The items the drive gave no answer about: how often in a row, and when to ask again.
    unanswered: HashMap<ItemId, (u32, Instant)>,
}

/// What the drive said about the items it was asked for.
#[derive(Default)]
struct Answers {
    given: Vec<(Question, Answer)>,
    /// No answer about these alone.
    none: Vec<ItemId>,
    /// Why the others were not asked.
    ended: Option<Ended>,
}

/// Runs account `id`'s feed until `runtime` or the daemon is stopped.
pub(crate) async fn run(shared: Arc<Shared>, id: String, runtime: Runtime, tree: Arc<AccountTree>) {
    let number = FEEDS.fetch_add(1, Ordering::Relaxed);
    let stop = runtime.stop.clone();
    let mut feed = Feed {
        shared: Arc::clone(&shared),
        id: id.clone(),
        session: runtime.session.subscribe(),
        runtime,
        tree: Arc::clone(&tree),
        number,
        failures: 0,
        asked: false,
        unanswered: HashMap::new(),
    };
    tokio::select! {
        () = feed.rounds() => {}
        () = either(&stop, &shared.stop) => {}
    }
    tree.set(&shared, &id, |view| {
        view.reading.take_if(|reading| *reading == number);
    });
}

impl Feed {
    async fn rounds(&mut self) {
        loop {
            match self.round().await {
                Next::Session => self.wait(None).await,
                Next::Wait(delay) => self.wait(Some(delay)).await,
                Next::Stop => return,
            }
        }
    }

    /// Waits for `delay` (`None`: no limit), a session, or `CheckNow` once it may be followed.
    /// Whether anything may be asked of Microsoft then is [`Self::held_back`]'s to say.
    async fn wait(&mut self, delay: Option<Duration>) {
        let until = delay.map(|delay| Instant::now() + delay);
        loop {
            let sleep = async {
                match until {
                    Some(until) => tokio::time::sleep_until(until.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = sleep => return,
                () = self.runtime.feed_wake.notified() => {
                    let not_before = self.tree.view().not_before;
                    if not_before.is_none_or(|at| Instant::now() >= at) {
                        self.asked = true;
                        return;
                    }
                    debug!(account = %self.id, "the changes are not read yet: Microsoft asked to wait, or the feed just gave up");
                }
                // `runtime` holds the sender: there is no error.
                _ = self.session.changed() => {
                    // Taken back: whatever is waited for, there is nothing to do without one.
                    if self.session.borrow_and_update().is_some() {
                        return;
                    }
                }
            }
        }
    }

    /// How long nothing may be asked yet: the time Microsoft gave, or what is left of a rest,
    /// which only `CheckNow` ends. The wait may have begun before this feed did (a sign-in again,
    /// a sign-out that failed).
    fn held_back(&self) -> Option<Duration> {
        let view = self.tree.view();
        let rest = view.rest_until.filter(|_| !self.asked);
        view.not_before
            .max(rest)
            .and_then(|at| at.checked_duration_since(Instant::now()))
            .filter(|left| !left.is_zero())
    }

    /// One look at the drive's changes.
    async fn round(&mut self) -> Next {
        if let Err(error) = self.tree.open(&self.shared, &self.id).await {
            return self.failed(Ended::Database(error));
        }
        self.tree.forget_replaced(&self.shared, &self.id).await;
        let Some(session) = self.session.borrow_and_update().clone() else {
            // Else a trouble the database had once would hide why there is no session.
            self.tree.set(&self.shared, &self.id, View::database_works);
            return Next::Session;
        };
        if let Some(left) = self.held_back() {
            self.tree.set(&self.shared, &self.id, |view| {
                // What it waits for, should the database have been the trouble since.
                if view.problem != view.held_for {
                    view.problem = view.held_for;
                    view.retry_at = Some(unix_at(left));
                }
            });
            return Next::Wait(left);
        }
        self.asked = false;
        let number = self.number;
        self.tree.set(&self.shared, &self.id, |view| {
            view.reading = Some(number);
            view.let_go();
        });
        let result = self.read(&session).await;
        match result {
            Ok(()) => {
                self.failures = 0;
                self.tree.set(&self.shared, &self.id, |view| {
                    view.reading = None;
                    view.checked_at = Some(crate::unix_now());
                    view.problem = None;
                    view.retry_at = None;
                });
                Next::Wait(self.shared.env.timing.changes)
            }
            Err(ended) => self.failed(ended),
        }
    }

    /// What a failed round shows and waits for.
    fn failed(&mut self, ended: Ended) -> Next {
        let timing = self.shared.env.timing;
        let delay = backoff(&self.shared, self.failures);
        self.failures = self.failures.saturating_add(1);
        let mut not_before = None;
        let mut rest = false;
        // The database's trouble ends no wait for Microsoft.
        let keep = matches!(ended, Ended::Database(_));
        let (problem, delay) = match ended {
            Ended::NoSession => {
                self.failures = 0;
                self.tree
                    .set(&self.shared, &self.id, |view| view.reading = None);
                return Next::Session;
            }
            Ended::Gone | Ended::Database(TreeError::Gone | TreeError::Stopping) => {
                return Next::Stop;
            }
            Ended::Database(error) => {
                warn!(account = %self.id, error = %chain(&error), "an account's state database cannot be used; trying again");
                (Some(error.problem()), delay)
            }
            Ended::Rest(problem) => {
                warn!(account = %self.id, ?problem, "the drive's changes cannot be followed; resting before the next try");
                rest = true;
                not_before = Some(timing.rest_gap);
                (Some(problem), timing.rest)
            }
            Ended::Provider { error, whole } => {
                debug!(account = %self.id, error = %chain(&error), "the drive's changes could not be read");
                match error {
                    ProviderError::Offline { .. } => (Some(TreeProblem::Offline), delay),
                    ProviderError::Throttled { retry_after } => {
                        let delay = retry_after.unwrap_or(timing.throttled).max(delay);
                        not_before = Some(delay);
                        (Some(TreeProblem::Throttled), delay)
                    }
                    ProviderError::Provider { details }
                        if whole && details.http_status == Some(404) =>
                    {
                        info!(account = %self.id, "Microsoft says the drive is not there; the account is checked");
                        self.runtime.wake.notify_one();
                        (Some(TreeProblem::DriveNotFound), delay)
                    }
                    ProviderError::Provider { .. } | ProviderError::InvalidResponse { .. } => {
                        (Some(TreeProblem::Provider), delay)
                    }
                    // About the sign-in: the account's task finds out what, and shows it.
                    _ => {
                        self.runtime.wake.notify_one();
                        (Some(TreeProblem::Provider), delay)
                    }
                }
            }
        };
        let now = Instant::now();
        self.tree.set(&self.shared, &self.id, |view| {
            view.reading = None;
            view.problem = problem;
            view.retry_at = Some(unix_at(delay));
            if !keep {
                view.not_before = not_before.map(|gap| now + gap);
                view.rest_until = rest.then(|| now + delay);
                view.held_for = problem.filter(|_| not_before.is_some());
            }
        });
        Next::Wait(delay)
    }

    /// The account's drive now: the account's check may have found another one.
    fn drive(&self) -> Result<(GraphDriveId, DriveId), Ended> {
        let id = self
            .shared
            .with(|state| {
                state
                    .live(&self.id)
                    .map(|live| live.record.identity.drive_id().to_owned())
            })
            .ok_or(Ended::Gone)?;
        match (GraphDriveId::new(&id), DriveId::new(&id)) {
            (Ok(graph), Ok(state)) => Ok((graph, state)),
            // An identity is checked when it is read, so its drive's id is one.
            _ => Err(Ended::Database(TreeError::Local(
                "the account's drive has no valid id".to_owned(),
            ))),
        }
    }

    /// Reads the changes until there are no more.
    async fn read(&mut self, session: &Session) -> Result<(), Ended> {
        let graph = Graph::new(session.clone());
        let mut stale = 0;
        let mut asked = 0;
        loop {
            let (graph_drive, drive) = self.drive()?;
            let (cursor, status) = self
                .tree
                .cursor(drive.clone())
                .await
                .map_err(Ended::Database)?;
            self.tree
                .set(&self.shared, &self.id, |view| view.status = Some(status));
            let page = tokio::select! {
                page = fetch(&graph, &graph_drive, &cursor) => page?,
                () = taken_back(&mut self.session) => return Err(Ended::NoSession),
            };
            let (step, status) = match self.tree.apply(drive.clone(), cursor, page).await {
                Ok(done) => done,
                Err(TreeError::State(StateError::StaleCursor)) if stale < MAX_STALE => {
                    stale += 1;
                    continue;
                }
                Err(error) => return Err(Ended::Database(error)),
            };
            stale = 0;
            self.tree
                .set(&self.shared, &self.id, |view| view.status = Some(status));
            if self.drive()?.1 != drive {
                // The account's check found another drive meanwhile: on with that one, whose status
                // the next step shows.
                continue;
            }
            match step {
                Step::Recovered(Recovery::Retry(_)) => {}
                Step::Recovered(Recovery::GiveUp(_)) => {
                    return Err(Ended::Rest(TreeProblem::ChangesUnreadable));
                }
                Step::Applied(applied) => {
                    debug!(
                        account = %self.id,
                        present = applied.present,
                        deleted = applied.deleted,
                        unusable = applied.unusable,
                        completed = applied.completed,
                        "applied a page of the drive's changes"
                    );
                    match applied.relisting {
                        Relisting::Later => return Err(Ended::Rest(TreeProblem::ListedTooOften)),
                        Relisting::No if applied.completed => {
                            if asked == MAX_ASKED {
                                debug!(account = %self.id, "more questions about the drive's items are left for the next round");
                                return Ok(());
                            }
                            asked += 1;
                            match self.ask(&graph, &graph_drive, &drive).await? {
                                None => return Ok(()),
                                Some(Relisting::Later) => {
                                    return Err(Ended::Rest(TreeProblem::ListedTooOften));
                                }
                                // On with the changes made meanwhile, or with the whole drive.
                                Some(Relisting::No | Relisting::Now) => {}
                            }
                        }
                        Relisting::No | Relisting::Now => {}
                    }
                }
            }
        }
    }
}

impl Feed {
    /// Asks the drive about the items it left out and records what it says; `None` when there was
    /// nothing to ask.
    async fn ask(
        &mut self,
        graph: &Graph,
        graph_drive: &GraphDriveId,
        drive: &DriveId,
    ) -> Result<Option<Relisting>, Ended> {
        let now = Instant::now();
        let rest = self.shared.env.timing.rest;
        // Kept a while after it is due, so an item without an answer again waits longer.
        self.unanswered.retain(|_, (_, due)| *due + rest > now);
        let resting: HashSet<ItemId> = self
            .unanswered
            .iter()
            .filter(|(_, (_, due))| *due > now)
            .map(|(id, _)| id.clone())
            .collect();
        let questions = self
            .tree
            .questions(drive.clone(), resting, QUESTIONS)
            .await
            .map_err(Ended::Database)?;
        if questions.is_empty() {
            return Ok(None);
        }
        let count = questions.len();
        let mut answers = answers(graph, graph_drive, questions, &mut self.session).await;
        let mut result = Ok(Some(Relisting::No));
        if !answers.given.is_empty() {
            for (question, _) in &answers.given {
                self.unanswered.remove(question.id());
            }
            match self.tree.answered(drive.clone(), answers.given).await {
                Ok((answered, status)) => {
                    self.tree
                        .set(&self.shared, &self.id, |view| view.status = Some(status));
                    self.tell(count, &answered);
                    answers.none.extend(answered.refused);
                    result = Ok(Some(answered.relisting));
                }
                // The tree went on meanwhile: asked again when it is settled.
                Err(TreeError::State(StateError::NotSettled)) => {}
                Err(error) => return Err(Ended::Database(error)),
            }
        }
        for id in answers.none {
            let failures = self
                .unanswered
                .get(&id)
                .map_or(0, |(failures, _)| *failures);
            let due = Instant::now() + backoff(&self.shared, failures);
            self.unanswered
                .insert(id, (failures.saturating_add(1), due));
        }
        answers.ended.map_or(result, Err)
    }

    fn tell(&self, count: usize, answered: &Answered) {
        debug!(
            account = %self.id,
            asked = count,
            gone = answered.deleted,
            present = answered.present,
            outdated = answered.outdated,
            refused = answered.refused.len(),
            questions = answered.questions,
            "asked the drive about items it left out"
        );
    }
}

/// Asks the drive about each of `questions`, a few at a time.
async fn answers(
    graph: &Graph,
    drive: &GraphDriveId,
    questions: Vec<Question>,
    session: &mut tokio::sync::watch::Receiver<Option<Session>>,
) -> Answers {
    let mut answers = Answers::default();
    let mut in_a_row = 0;
    let mut asking = stream::iter(questions)
        .map(|question| async move {
            let said = match remote::asked(question.id()) {
                Some(id) => graph.item(drive, &id).await,
                None => Err(ProviderError::InvalidResponse {
                    reason: "an item's id is none that can be asked for",
                }),
            };
            (question, said)
        })
        .buffer_unordered(AT_A_TIME);
    loop {
        let next = tokio::select! {
            next = asking.next() => next,
            () = taken_back(session) => {
                answers.ended = Some(Ended::NoSession);
                return answers;
            }
        };
        let Some((question, said)) = next else {
            return answers;
        };
        let said = said.and_then(|said| {
            remote::answer(said).map_err(|_| ProviderError::InvalidResponse {
                reason: "an item of the drive cannot be used",
            })
        });
        match said {
            Ok(answer) => {
                in_a_row = 0;
                answers.given.push((question, answer));
            }
            Err(
                error @ (ProviderError::Provider { .. } | ProviderError::InvalidResponse { .. }),
            ) => {
                debug!(error = %chain(&error), "the drive did not say whether an item is there");
                answers.none.push(question.id().clone());
                in_a_row += 1;
                if in_a_row == MAX_UNANSWERED {
                    answers.ended = Some(Ended::Provider {
                        error,
                        whole: false,
                    });
                    return answers;
                }
            }
            Err(error) => {
                answers.ended = Some(Ended::Provider {
                    error,
                    whole: false,
                });
                return answers;
            }
        }
    }
}

/// Ends when the account's task takes the session back.
async fn taken_back(session: &mut tokio::sync::watch::Receiver<Option<Session>>) {
    if session.wait_for(Option::is_none).await.is_err() {
        // The sender lives as long as the feed's runtime.
        std::future::pending::<()>().await;
    }
}

/// Asks for the page at `cursor`: the page, or why the feed cannot go on from there.
async fn fetch(
    graph: &Graph,
    drive: &GraphDriveId,
    cursor: &Cursor,
) -> Result<Result<my_drive_state::DeltaPage, Failure>, Ended> {
    let link = match cursor.link().map(|link| GraphLink::new(link.as_str())) {
        None => None,
        Some(Ok(link)) => Some(link),
        // Damaged, or stored under other rules: as good as refused.
        Some(Err(_)) => return Ok(Err(Failure::LinkRefused)),
    };
    let from = link.as_ref().map_or(DeltaFrom::Start, DeltaFrom::Link);
    Ok(match graph.delta_page(drive, from).await {
        Ok(DeltaAnswer::Page(page)) => remote::page(page).map_err(|error| {
            warn!(error = %chain(&error), "a page of a drive's changes was refused");
            Failure::PageRefused
        }),
        Ok(DeltaAnswer::Resync(kind)) => Err(Failure::Resync(remote::resync(kind))),
        Ok(DeltaAnswer::LinkRefused(_)) => Err(Failure::LinkRefused),
        Err(ProviderError::InvalidResponse { reason }) => {
            warn!(%reason, "a page of a drive's changes was refused");
            Err(Failure::PageRefused)
        }
        Err(error) => {
            return Err(Ended::Provider {
                error,
                whole: link.is_none(),
            });
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a panic is how a test fails")]
mod tests {
    use super::*;

    struct NoBrowser;

    impl crate::OpenBrowser for NoBrowser {
        fn open<'a>(&'a self, _: &'a str) -> my_drive_ipc::BoxFuture<'a, bool> {
            Box::pin(std::future::ready(false))
        }
    }

    /// The database was to be opened again by someone else's call, which failed: the feed shows
    /// the trouble, tries again and does not stop; nor does it forget what Microsoft asked for.
    #[tokio::test]
    async fn a_database_left_closed_is_shown_and_opened_again() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let folder = tempfile::tempdir().unwrap();
        let env = crate::Environment {
            store: my_drive_secrets::SecretStore::new(bus.connect().await.unwrap()),
            browser: Arc::new(NoBrowser),
            microsoft: Arc::new(crate::MicrosoftOnline),
            state_folder: folder.path().to_owned(),
            timing: crate::Timing::default(),
        };
        let record = crate::file::tests::record(1);
        let id = record.id.clone();
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared::new(
            env,
            crate::file::AccountFile::new(folder.path().to_owned()),
            crate::file::Stored {
                accounts: vec![record],
                ..crate::file::Stored::default()
            },
            None,
            events,
        ));
        let tree = shared.with(|state| Arc::clone(&state.live(&id).unwrap().tree));
        let runtime = Runtime::new();
        let mut feed = Feed {
            shared: Arc::clone(&shared),
            id: id.clone(),
            session: runtime.session.subscribe(),
            runtime,
            tree: Arc::clone(&tree),
            number: 1,
            failures: 0,
            asked: false,
            unanswered: HashMap::new(),
        };
        assert!(matches!(feed.round().await, Next::Session));
        let (_, drive) = feed.drive().unwrap_or_else(|_| panic!("no drive"));
        tree.cursor(drive.clone()).await.unwrap();
        let throttled = Ended::Provider {
            error: ProviderError::Throttled {
                retry_after: Some(Duration::from_secs(3600)),
            },
            whole: true,
        };
        assert!(matches!(feed.failed(throttled), Next::Wait(_)));

        tree.leave_closed().await;
        let error = tree.cursor(drive.clone()).await.unwrap_err();
        assert!(matches!(error, TreeError::NotOpen));
        assert!(matches!(feed.failed(Ended::Database(error)), Next::Wait(_)));
        assert_eq!(tree.view().problem, Some(TreeProblem::Database));
        assert!(feed.held_back().unwrap() > Duration::from_secs(3000));
        assert!(matches!(feed.round().await, Next::Session));
        tree.cursor(drive).await.unwrap();
        // Open again: the wait is what is shown again.
        assert_eq!(tree.view().problem, Some(TreeProblem::Throttled));
        assert!(tree.view().retry_at.unwrap() > crate::unix_now() + 3000);

        // Without a session and with nothing to wait for, no trouble of the database is left to
        // hide that the account is signed out; also when the database had stayed open.
        tree.view().let_go();
        let full = TreeError::Local("the disk is full".to_owned());
        feed.failed(Ended::Database(full));
        assert_eq!(tree.view().problem, Some(TreeProblem::Database));
        assert!(matches!(feed.round().await, Next::Session));
        assert_eq!(tree.view().problem, None);
        assert_eq!(tree.view().retry_at, None);
        shared.stop.cancel();
        tree.close(crate::tree::Closed::Stopping).await;
    }
}
