//! The cycle: from what both sides are to nothing left to do. Everything here runs on the root's
//! one thread.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use futures_util::{StreamExt as _, stream};
use my_drive_local::{Error as DiskError, Identity, RelPath, RootId, SyncRoot};
use my_drive_onedrive::QuickXorHasher;
use my_drive_state::{
    Answer, DeltaItem, DriveKey, Fate, ItemId, Question as Asked, Relisting, RootKey,
};
use my_drive_sync::{
    Existence, Mode, NameRules, Options, Plan, Question, Reason, RemoteRef, Resync, Side,
    StopReason as Why,
};
use tokio::{runtime::Handle, sync::watch};

use crate::{
    Settings,
    convert::{self, Rules},
    database::Database,
    drive::{Drive, DriveError, QUESTIONS_AT_A_TIME},
    engine::{Message, Shared},
    issues::{Group, Issues, Retry, key},
    journal::{Entry, Journal, JournalError},
    scan::{self, Found, Hashes, Here, OpenFiles},
    there::{self, NotNow, There},
    view::{Activity, Done, FolderProblem, Phase, State, StopReason, View, Waiting},
};

/// How often one cycle plans again after its questions were answered.
const ROUNDS: usize = 16;
/// How many things done are remembered to be shown.
const ACTIVITY: usize = 500;
/// The view is sent at most this often while files are on their way.
pub(crate) const SHOW_EVERY: Duration = Duration::from_millis(250);

/// Why a cycle ends before its plan does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Halt {
    /// The engine is to stop.
    Stop,
    /// The change feed has to go on first.
    Feed,
    Drive(DriveError),
    DiskFull,
    Folder(FolderProblem),
    Database(String),
}

impl From<JournalError> for Halt {
    fn from(error: JournalError) -> Self {
        Self::Database(error.to_string())
    }
}

impl From<my_drive_state::Error> for Halt {
    fn from(error: my_drive_state::Error) -> Self {
        Self::Database(error.to_string())
    }
}

impl From<NotNow> for Halt {
    fn from(error: NotNow) -> Self {
        match error {
            NotNow::Feed => Self::Feed,
            NotNow::Database(what) => Self::Database(what),
        }
    }
}

/// When the next cycle begins, if nothing asks for one before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    /// At once: something was done, so there may be more.
    Now,
    /// Something was in the way that is likely to pass.
    Soon,
    /// Nothing is left to do.
    Rest,
}

/// How long the change feed has to tell what became of a file, in seconds.
const TOLD_WITHIN: i64 = 5 * 60;

/// A listed version the drive no longer had when it was asked for.
#[derive(Debug)]
pub(crate) struct Stale {
    /// What was asked for.
    pub(crate) version: String,
    /// The tree it was listed in.
    revision: u64,
    until: i64,
}

/// One root's engine, without its thread.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each says one thing about the next cycle"
)]
pub(crate) struct Worker<D> {
    pub(crate) database: Arc<Database>,
    pub(crate) drive: Arc<D>,
    pub(crate) runtime: Handle,
    /// The drive and the root in the database.
    pub(crate) key: (DriveKey, RootKey),
    pub(crate) root: RootKey,
    pub(crate) settings: Settings,
    pub(crate) journal: Journal,
    pub(crate) shared: Arc<Shared>,
    pub(crate) sender: mpsc::Sender<Message>,
    pub(crate) receiver: mpsc::Receiver<Message>,
    /// Set once, by [`Engine::stop`](crate::Engine::stop).
    pub(crate) stopping: watch::Receiver<bool>,
    pub(crate) view: View,
    pub(crate) shown: Instant,
    pub(crate) issues: Issues,
    issues_of: Option<RootId>,
    pub(crate) hashes: Hashes,
    unreadable: HashSet<Identity>,
    /// What the drive said of base items its tree has never had.
    asked: HashMap<String, Existence>,
    /// Files whose listed version the drive no longer has, by id.
    pub(crate) stale: HashMap<String, Stale>,
    pub(crate) revision: u64,
    pub(crate) open: OpenFiles,
    /// Temporary files that hold a part of a download, or all of it, by the remote file.
    pub(crate) partials: HashMap<String, Entry>,
    pub(crate) began: bool,
    pub(crate) cycle: u64,
    /// Something came while a plan ran that the next cycle has to look at.
    pub(crate) again: bool,
    /// A file counts as open only because it is recent.
    pub(crate) look_again: bool,
    /// The watcher whose messages count, and whether it ended.
    pub(crate) watching: u64,
    pub(crate) watch_ended: bool,
    /// Downloads run on this thread, one after the other: for tests that count steps.
    pub(crate) one_by_one: bool,
}

impl<D> std::fmt::Debug for Worker<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// What a worker is made of.
pub(crate) struct Parts<D> {
    pub(crate) database: Arc<Database>,
    pub(crate) drive: Arc<D>,
    pub(crate) runtime: Handle,
    pub(crate) key: (DriveKey, RootKey),
    pub(crate) settings: Settings,
    pub(crate) journal: Journal,
    pub(crate) shared: Arc<Shared>,
    pub(crate) sender: mpsc::Sender<Message>,
    pub(crate) receiver: mpsc::Receiver<Message>,
    pub(crate) stopping: watch::Receiver<bool>,
}

impl<D: Drive> Worker<D> {
    pub(crate) fn new(parts: Parts<D>) -> Self {
        let recent = Some(parts.settings.open_quiet);
        Self {
            database: parts.database,
            drive: parts.drive,
            runtime: parts.runtime,
            key: parts.key,
            root: parts.key.1,
            settings: parts.settings,
            journal: parts.journal,
            shared: parts.shared,
            sender: parts.sender,
            receiver: parts.receiver,
            stopping: parts.stopping,
            view: View::new(),
            shown: Instant::now(),
            issues: Issues::default(),
            issues_of: None,
            hashes: Hashes::new(),
            unreadable: HashSet::new(),
            asked: HashMap::new(),
            stale: HashMap::new(),
            revision: 0,
            open: OpenFiles {
                paths: HashSet::new(),
                recent,
            },
            partials: HashMap::new(),
            began: false,
            cycle: 0,
            again: false,
            look_again: false,
            watching: 0,
            watch_ended: false,
            one_by_one: false,
        }
    }

    pub(crate) fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    pub(crate) fn now(&self) -> i64 {
        (self.settings.clock)()
    }

    /// Shows what is in [`view`](Self::view).
    pub(crate) fn show(&mut self) {
        self.shown = Instant::now();
        self.shared.show(&self.view);
    }

    pub(crate) fn show_state(&mut self, state: State) {
        if self.view.state != state {
            self.view.state = state;
            self.show();
        }
    }

    pub(crate) fn did(&mut self, what: Done, path: PathBuf) {
        let mut activity = self.view.activity.to_vec();
        if activity.len() >= ACTIVITY {
            activity.remove(0);
        }
        activity.push(Activity {
            what,
            path,
            at: self.now(),
            cycle: self.cycle,
        });
        self.view.activity = Arc::new(activity);
    }

    fn bound(&self) -> Result<my_drive_state::SyncRoot, Halt> {
        let roots = self.database.store().sync_roots(self.key.0)?;
        roots
            .into_iter()
            .find(|root| root.key == self.root)
            .ok_or_else(|| Halt::Database("the sync folder is not in the database".to_owned()))
    }

    /// Whether the change feed still has to tell what became of `id`.
    pub(crate) fn is_stale(&self, id: &str) -> bool {
        let now = self.now();
        self.stale.get(id).is_some_and(|stale| {
            stale.revision == self.revision && (now..=now + TOLD_WITHIN).contains(&stale.until)
        })
    }

    /// The drive no longer has `version` of `id`. Whether it said so before: then the feed had its
    /// time and did not tell.
    pub(crate) fn became_stale(&mut self, id: &str, version: &str) -> bool {
        self.view.feed_wanted += 1;
        let stale = Stale {
            version: version.to_owned(),
            revision: self.revision,
            until: self.now() + TOLD_WITHIN,
        };
        self.stale
            .insert(id.to_owned(), stale)
            .is_some_and(|before| before.version == version)
    }

    /// When the first of them may be asked for again without news.
    pub(crate) fn stale_until(&self) -> Option<i64> {
        let ids = self.stale.keys().filter(|id| self.is_stale(id));
        ids.map(|id| self.stale[id].until).min()
    }

    /// Looks at both sides once and does what follows.
    pub(crate) fn cycle(&mut self) -> Result<Next, Halt> {
        self.cycle += 1;
        self.again = false;
        self.look_again = false;
        self.unreadable.clear();
        self.partials.clear();
        self.view.confirming = 0;
        let bound = self.bound()?;
        let answered = {
            let mut desk = self.shared.desk();
            self.view.stop.clone_from(&desk.stop);
            std::mem::take(&mut desk.answered)
        };
        if answered {
            // The user knows of what was deleted so far: the limits count anew.
            let cleared = self.database.store().clear_deletions(self.root);
            if let Err(error) = cleared {
                self.shared.desk().answered = true;
                return Err(error.into());
            }
        }
        let settled = {
            let store = self.database.store();
            let status = store.tree(bound.drive).status()?;
            if status.revision != self.revision {
                self.revision = status.revision;
            }
            status.settled()
        };
        let record = convert::root_record(&bound);
        let mut root = SyncRoot::open(&bound.local_path, record)
            .map_err(|problem| Halt::Folder(problem.into()))?;
        if !settled {
            return Err(Halt::Feed);
        }
        // The marker may be one ahead: the program stopped between the two.
        if root.record().round != record.round {
            self.database
                .store()
                .record_round(self.root, root.record().round)?;
        }
        self.began = false;
        let id = root.record().id;
        if self.issues_of != Some(id) {
            self.issues = Issues::load(&self.journal, id)?;
            self.issues_of = Some(id);
        }
        self.issues.begin();
        let result = self.run(&bound, &mut root);
        // What was done is in the base, also when the cycle was cut short; but with a database that
        // cannot be written nobody knows.
        let result = match result {
            Err(Halt::Database(what)) => Err(Halt::Database(what)),
            result => self.close(&mut root, result),
        };
        let whole = result.is_ok() && self.view.stop.is_none();
        self.issues.end(whole, &mut self.journal, id)?;
        self.view.issues = Arc::new(self.issues.list());
        result.map(|(next, _)| next)
    }

    /// Counts the round to its end, when it was begun and may end.
    fn close(
        &mut self,
        root: &mut SyncRoot,
        result: Result<(Next, bool), Halt>,
    ) -> Result<(Next, bool), Halt> {
        // After a cycle that did not finish, only one that looked at everything ends the round.
        let may_end = !root.is_unfinished() || matches!(result, Ok((_, true)));
        if self.began && may_end {
            match root.end_cycle() {
                Ok(record) => self
                    .database
                    .store()
                    .record_round(self.root, record.round)?,
                Err(error) => {
                    let halt = folder_or(root, error);
                    return result.and(Err(halt));
                }
            }
        }
        result
    }

    /// Before the first change of a cycle: the round, in the marker and then in the database.
    pub(crate) fn begin(&mut self, root: &mut SyncRoot) -> Result<(), Halt> {
        if self.began {
            return Ok(());
        }
        crate::step("begin a round").map_err(Halt::Database)?;
        let record = root.begin_cycle().map_err(|error| folder_or(root, error))?;
        crate::step("record a round").map_err(Halt::Database)?;
        self.database
            .store()
            .record_round(self.root, record.round)?;
        self.began = true;
        Ok(())
    }

    /// The cycle in the open root. Also says whether everything the base has was looked for.
    fn run(
        &mut self,
        bound: &my_drive_state::SyncRoot,
        root: &mut SyncRoot,
    ) -> Result<(Next, bool), Halt> {
        self.recover(root)?;
        // An answer that a folder is gone makes questions of what was in it.
        loop {
            let open = self.open_questions(bound)?;
            if open.is_empty() {
                break;
            }
            self.show_state(State::GettingReady(Phase::Comparing));
            if !self.ask(bound, open)? {
                break;
            }
        }
        if self.view.state != State::UpToDate {
            self.show_state(State::GettingReady(Phase::Scanning));
        }
        let mut found = self.scan(root)?;
        if self.recover_found(root, &found)? {
            found = self.scan(root)?;
        }
        let mut looked = false;
        if root.is_unfinished() && found.is_whole() {
            self.forget_missing(bound, root, &found)?;
            // Also when there is nothing else to do: until the round ends nothing can be deleted
            // here by the user.
            self.begin(root)?;
            looked = true;
        }
        let (there, here, plan, unanswered) = self.settle(bound, root, &found)?;
        self.look_again |= here.look_again;
        self.report(&there, &here, &plan);
        if self.stopped_for_safety(&there, &plan) {
            return Ok((Next::Rest, looked));
        }
        let mut next = if unanswered { Next::Soon } else { Next::Rest };
        if plan.fresh_base || plan.old_root.is_some() {
            self.begin(root)?;
            let mut store = self.database.store();
            if plan.fresh_base {
                let record = root.record();
                let mark = convert::kept_mark(&record);
                let identity = convert::kept_identity(record.identity);
                store.rebind_root(self.root, &there.root, identity, &mark)?;
            } else {
                store.replace_root_id(self.root, &there.root)?;
            }
            next = Next::Now;
        }
        if plan.steps.is_empty() {
            self.view.trash = None;
        } else {
            self.begin(root)?;
            self.show_state(State::Syncing);
            let did = self.execute(root, &here, &there, &plan)?;
            next = match (did.done, did.failed) {
                (true, _) => Next::Now,
                (false, true) => Next::Soon,
                (false, false) => next,
            };
        }
        self.discard_unwanted(root, &there, &plan)?;
        if plan.is_empty() {
            self.shared.desk().decisions.clear();
            if there.resync.is_some() {
                self.database.store().clear_resync(bound.drive)?;
                next = Next::Now;
            }
        }
        Ok((next, looked))
    }

    fn scan(&self, root: &SyncRoot) -> Result<Found, Halt> {
        root.still_there()
            .map_err(|problem| Halt::Folder(problem.into()))?;
        let found = scan::scan(root, &|| self.is_stopping()).map_err(|error| match error {
            DiskError::Stopped => Halt::Stop,
            error => folder_or(root, error),
        })?;
        root.still_there()
            .map_err(|problem| Halt::Folder(problem.into()))?;
        Ok(found)
    }

    /// After a cycle that did not finish, what the base has and the disk does not may only be
    /// missing in this copy of the disk. The base forgets it, so it comes again.
    fn forget_missing(
        &mut self,
        bound: &my_drive_state::SyncRoot,
        root: &mut SyncRoot,
        found: &Found,
    ) -> Result<(), Halt> {
        let there = self.read(bound, root)?;
        let present = found.identities();
        let missing: Vec<ItemId> = there
            .base
            .items()
            .iter()
            .filter(|item| !present.contains(&item.local.identity))
            .filter(|item| {
                // A file saved by renaming is another one at the same place.
                let path = convert::rel_path(&there::base_path(&there.base, &item.id));
                path.is_some_and(|path| matches!(root.look(&path), Ok(None)))
            })
            .filter_map(|item| ItemId::new(item.id.as_str()).ok())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        tracing::info!(
            count = missing.len(),
            "the last cycle did not finish; what is missing since comes again"
        );
        self.begin(root)?;
        let update = my_drive_state::BaseUpdate {
            deleted: self.own_deletion(&missing)?,
            remove: missing,
            ..my_drive_state::BaseUpdate::default()
        };
        self.record_base(&update)
    }

    /// Changes the base. What would make its folders a loop, since the folder above was moved as
    /// well and is not recorded yet, is forgotten instead: the next plan finds both sides agreeing.
    pub(crate) fn record_base(&self, update: &my_drive_state::BaseUpdate) -> Result<(), Halt> {
        let mut store = self.database.store();
        let error = match store.update_base(self.root, update) {
            Ok(()) => return Ok(()),
            Err(error @ my_drive_state::Error::InvalidBase(_)) => error,
            Err(error) => return Err(error.into()),
        };
        tracing::warn!(%error, "an item cannot be recorded, and is forgotten");
        let ids = [&update.forget, &update.replaces, &update.id];
        for id in ids.into_iter().flatten() {
            let forget = my_drive_state::BaseUpdate {
                forget: Some(id.clone()),
                ..my_drive_state::BaseUpdate::default()
            };
            store.update_base(self.root, &forget)?;
        }
        let gone = my_drive_state::BaseUpdate {
            remove: update.remove.clone(),
            deleted: update.deleted,
            ..my_drive_state::BaseUpdate::default()
        };
        store.update_base(self.root, &gone)?;
        Ok(())
    }

    /// How to count `ids`, which are gone, when my-drive had begun to delete them here itself.
    pub(crate) fn own_deletion(
        &self,
        ids: &[ItemId],
    ) -> Result<Option<my_drive_state::Deleted>, Halt> {
        let store = self.database.store();
        for id in ids {
            let item = store.base_item(self.root, id)?;
            if item.is_some_and(|item| item.removing == Some(my_drive_state::Side::Local)) {
                return Ok(Some(my_drive_state::Deleted {
                    side: my_drive_state::Side::Local,
                    at: self.now(),
                }));
            }
        }
        Ok(None)
    }

    fn read(&self, bound: &my_drive_state::SyncRoot, root: &SyncRoot) -> Result<There, Halt> {
        let store = self.database.store();
        Ok(there::read(
            &store,
            bound,
            &self.rules(root),
            &self.asked,
            self.now(),
        )?)
    }

    fn rules<'a>(&self, root: &'a SyncRoot) -> Rules<'a> {
        Rules {
            root,
            is_library: self.settings.is_library,
        }
    }

    /// Plans, answers what the plan asks, and plans again until nothing more can be answered.
    fn settle(
        &mut self,
        bound: &my_drive_state::SyncRoot,
        root: &SyncRoot,
        found: &Found,
    ) -> Result<(There, Here, Plan, bool), Halt> {
        let input = |error: my_drive_sync::InputError| Halt::Database(error.to_string());
        let mut there = self.read(bound, root)?;
        for round in 1.. {
            let now = self.now();
            let here = found
                .tree(&self.hashes, &self.unreadable, &self.open, now)
                .map_err(input)?;
            let plan = my_drive_sync::plan(
                &there.base,
                &there.tree,
                &here.tree,
                &self.options(root, &there),
                &self.rules(root) as &dyn NameRules,
            );
            if plan.questions.is_empty() {
                return Ok((there, here, plan, false));
            }
            if round > ROUNDS {
                return Ok((there, here, plan, true));
            }
            self.show_state(State::GettingReady(Phase::Comparing));
            let mut answered = self.hash_all(root, &here, &plan)?;
            let mut ids = Vec::new();
            for question in &plan.questions {
                if let Question::Exists(id) = question
                    && let Ok(id) = ItemId::new(id.as_str())
                {
                    ids.push(id);
                }
            }
            if !ids.is_empty() {
                self.view.confirming = ids.len();
                self.show();
                answered |= self.ask(bound, ids)?;
                self.view.confirming = 0;
                there = self.read(bound, root)?;
            }
            if !answered {
                return Ok((there, here, plan, true));
            }
        }
        Err(Halt::Database("no plan was made".to_owned()))
    }

    fn options(&self, root: &SyncRoot, there: &There) -> Options {
        Options {
            mode: Mode::DownloadOnly,
            limits: self.settings.limits,
            device: self.settings.device.clone(),
            date: crate::local_date(self.now()),
            resync: there.resync.map(|kind| match kind {
                my_drive_state::ResyncKind::ApplyDifferences => Resync::ApplyDifferences,
                // And what a later version adds: the more careful one.
                _ => Resync::UploadDifferences,
            }),
            decisions: self.shared.desk().decisions.clone(),
            path_limit: my_drive_local::PATH_MAX.saturating_sub(root.path().as_os_str().len() + 1),
        }
    }

    /// Reads the files the plan asks about; whether anything new is known of one.
    fn hash_all(&mut self, root: &SyncRoot, here: &Here, plan: &Plan) -> Result<bool, Halt> {
        let mut answered = false;
        for question in &plan.questions {
            let Question::Hash(entry) = question else {
                continue;
            };
            let state = here
                .places
                .get(entry)
                .and_then(|place| place.item.as_ref()?.as_file().copied());
            let (Some(state), Some(path)) = (state, convert::rel_path(&here.path(*entry))) else {
                continue;
            };
            answered |= self.hash(root, &path, &state)?.is_some();
            answered |= self.unreadable.contains(&state.identity);
        }
        Ok(answered)
    }

    /// The hash of the file `path`, when it is still `state`.
    pub(crate) fn hash(
        &mut self,
        root: &SyncRoot,
        path: &RelPath,
        state: &my_drive_local::FileState,
    ) -> Result<Option<String>, Halt> {
        if let Some((then, hash)) = self.hashes.get(&state.identity)
            && state.is_untouched(then)
        {
            return Ok(Some(hash.clone()));
        }
        let mut hasher = Stoppable {
            hasher: QuickXorHasher::new(),
            stopping: &self.stopping,
        };
        match root.hash_file(path, Some(state), &mut hasher) {
            Ok(synced) => {
                let hash = hasher.hasher.finish().to_string();
                self.hashes
                    .insert(state.identity, (*synced.state(), hash.clone()));
                Ok(Some(hash))
            }
            Err(_) if self.is_stopping() => Err(Halt::Stop),
            Err(DiskError::Denied { .. } | DiskError::Io { .. }) => {
                self.unreadable.insert(state.identity);
                Ok(None)
            }
            // It changed: the next scan sees it.
            Err(_) => Ok(None),
        }
    }

    /// What the drive has to be asked before anything that is gone can be acted on.
    fn open_questions(&self, bound: &my_drive_state::SyncRoot) -> Result<Vec<ItemId>, Halt> {
        let store = self.database.store();
        let mut ids: Vec<ItemId> = Vec::new();
        loop {
            let page = store
                .tree(bound.drive)
                .settled(|tree| tree.questions(ids.last(), 1000))
                .map_err(NotNow::from)?;
            let is_last = page.len() < 1000;
            ids.extend(page.iter().map(|question| question.id().clone()));
            if is_last {
                return Ok(ids);
            }
        }
    }

    /// Asks the drive for each of `ids` and records what it says; whether anything new is known.
    fn ask(&mut self, bound: &my_drive_state::SyncRoot, ids: Vec<ItemId>) -> Result<bool, Halt> {
        let database = Arc::clone(&self.database);
        let mut stopping = self.stopping.clone();
        let turn = self.runtime.block_on(async {
            tokio::select! {
                turn = database.feed_turn() => Some(turn),
                _ = stopping.wait_for(|stop| *stop) => None,
            }
        });
        let Some(_turn) = turn else {
            return Err(Halt::Stop);
        };
        // Made while no page can come between, so that the answers count.
        let mut questions: Vec<(ItemId, Option<Asked>)> = Vec::new();
        {
            let store = self.database.store();
            store
                .tree(bound.drive)
                .settled(|tree| {
                    for id in ids {
                        match tree.fate(&id)? {
                            Fate::Ask(question) => questions.push((id, Some(question))),
                            Fate::Unknown => questions.push((id, None)),
                            _ => {}
                        }
                    }
                    Ok(())
                })
                .map_err(NotNow::from)?;
        }
        let drive = Arc::clone(&self.drive);
        let mut stopping = self.stopping.clone();
        let (answers, trouble) = self.runtime.block_on(async {
            let mut answers = Vec::new();
            let mut trouble = None;
            let mut asking = stream::iter(questions)
                .map(|(id, question)| {
                    let drive = &drive;
                    async move {
                        let answer = drive.ask(&id).await;
                        (id, question, answer)
                    }
                })
                .buffer_unordered(QUESTIONS_AT_A_TIME);
            loop {
                let next = tokio::select! {
                    next = asking.next() => next,
                    _ = stopping.wait_for(|stop| *stop) => {
                        trouble = Some(Halt::Stop);
                        None
                    }
                };
                match next {
                    None => break,
                    Some((id, question, Ok(answer))) => answers.push((id, question, answer)),
                    // This one alone; the others may be answered.
                    Some((_, _, Err(DriveError::Failed(what)))) => {
                        tracing::warn!(what, "the drive did not say whether an item exists");
                    }
                    Some((_, _, Err(error))) => {
                        trouble = Some(Halt::Drive(error));
                        break;
                    }
                }
            }
            (answers, trouble)
        });
        let mut answered = false;
        let mut kept = Vec::new();
        for (id, question, answer) in answers {
            if let Some(question) = question {
                kept.push((question, answer));
            } else {
                answered = true;
                let existence = if is_gone(&answer) {
                    Existence::NotFound
                } else {
                    // It is there, and was never listed: the drive's tree has to say where.
                    self.view.feed_wanted += 1;
                    Existence::Waiting
                };
                self.asked.insert(id.as_str().to_owned(), existence);
            }
        }
        if !kept.is_empty() {
            let done = self
                .database
                .store()
                .record_answers(bound.drive, &kept)
                .map_err(NotNow::from)?;
            answered |= done.deleted + done.present > 0;
            if done.relisting != Relisting::default() {
                self.view.feed_wanted += 1;
            }
        }
        trouble.map_or(Ok(answered), Err)
    }

    /// What the plan cannot sync, and what the user should know of the rest.
    fn report(&mut self, there: &There, here: &Here, plan: &Plan) {
        let now = self.now();
        for odd in &there.odd {
            self.issues.meet(
                key(Some(&odd.id), &odd.path),
                odd.group,
                &odd.path,
                odd.detail.clone(),
                None,
                Retry::Seen,
                now,
            );
        }
        for report in &plan.reports {
            let Some(group) = Group::of(report.reason) else {
                continue;
            };
            let path = match (report.local, report.remote) {
                (Some(local), _) => here.path(local),
                (None, Some(remote)) => remote_path(there, remote),
                (None, None) => continue,
            };
            let id = report
                .remote
                .map(|remote| there.tree.get(remote).id.clone());
            let detail = match report.reason {
                Reason::SameName => Some("Another item in this folder has the same name."),
                Reason::PathTooLong => Some("The path to it would be too long."),
                Reason::HoldsUnsynced => Some("The folder holds files that don't sync."),
                _ => None,
            };
            self.issues.meet(
                key(id.as_ref().map(my_drive_sync::RemoteId::as_str), &path),
                group,
                &path,
                detail.map(str::to_owned),
                None,
                Retry::Seen,
                now,
            );
        }
    }

    /// Shows the plan's stops, or that there are none; whether nothing may be done.
    fn stopped_for_safety(&mut self, there: &There, plan: &Plan) -> bool {
        let stop = plan
            .stops
            .iter()
            .find(|stop| stop.side == Side::Local && stop.reason != Why::FolderMissing);
        let shown = self.shared.desk().stop_for(stop, |files| {
            files
                .iter()
                .filter_map(|id| {
                    Some(crate::view::StopFile {
                        id: ItemId::new(id.as_str()).ok()?,
                        path: there::base_path(&there.base, id),
                    })
                })
                .collect()
        });
        self.view.stop = shown;
        if !plan.stops.is_empty() {
            self.show_state(State::SafetyStop);
        }
        !plan.stops.is_empty()
    }
}

/// Whether the drive says that the item is gone.
pub(crate) fn is_gone(answer: &Answer) -> bool {
    matches!(
        answer,
        Answer::NotFound | Answer::Item(DeltaItem::Deleted(_))
    )
}

/// Where the drive has `item`, relative to the root's folder.
pub(crate) fn remote_path(there: &There, item: RemoteRef) -> PathBuf {
    let item = there.tree.get(item);
    let mut names = vec![item.name.as_str()];
    let mut at = item.parent.as_ref();
    // Were the folders a loop, the path would be longer than any.
    while let Some((above, name)) = at.and_then(|at| there.folders.get(at))
        && names.len() < my_drive_local::PATH_MAX
    {
        names.push(name);
        at = above.as_ref();
    }
    names.iter().rev().collect()
}

impl From<Why> for StopReason {
    fn from(reason: Why) -> Self {
        match reason {
            Why::LooksEmpty | Why::FolderMissing => Self::LooksEmpty,
            Why::TooMany => Self::TooMany,
        }
    }
}

/// How a halt is shown; `pause` is how long it lasts by itself.
pub(crate) fn halted(halt: &Halt, pause: Duration) -> State {
    let waiting = |reason| State::Waiting {
        reason,
        retry_in: pause,
    };
    match halt {
        Halt::Stop => State::Stopped,
        Halt::Feed => State::GettingReady(Phase::Listing),
        Halt::Drive(DriveError::Offline) => waiting(Waiting::Offline),
        Halt::Drive(DriveError::Throttled(_)) => waiting(Waiting::Throttled),
        Halt::Drive(DriveError::SignInAgain) => State::SignInAgain,
        Halt::Drive(DriveError::Failed(what)) => waiting(Waiting::Failed(what.clone())),
        Halt::DiskFull => State::DiskFull,
        Halt::Folder(problem) => State::Folder(problem.clone()),
        Halt::Database(what) => State::Database(what.clone()),
    }
}

/// A hasher that ends the reading when the engine is to stop.
struct Stoppable<'a> {
    hasher: QuickXorHasher,
    stopping: &'a watch::Receiver<bool>,
}

impl std::io::Write for Stoppable<'_> {
    fn write(&mut self, piece: &[u8]) -> std::io::Result<usize> {
        if *self.stopping.borrow() {
            return Err(std::io::Error::other("stopped"));
        }
        self.hasher.update(piece);
        Ok(piece.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Why the folder cannot be written to.
fn folder_or(root: &SyncRoot, error: DiskError) -> Halt {
    match error {
        DiskError::NoSpace => Halt::DiskFull,
        DiskError::ReadOnly => Halt::Folder(FolderProblem::ReadOnly),
        error => Halt::Folder(match root.still_there() {
            Err(problem) => problem.into(),
            Ok(()) => FolderProblem::Unreadable(error.to_string()),
        }),
    }
}
