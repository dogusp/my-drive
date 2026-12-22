//! Runs a plan: each step when those it waits for are done, its checks made right before it acts,
//! what the base must know before written before, and the rest after (`crates/sync`, `Step`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

use my_drive_local::{
    Error as DiskError, Expected, FileState, Item, Name, NameProblem, ReadyFile, Recovered,
    RelPath, ScanEvent, SyncRoot, TempName,
};
use my_drive_onedrive::{MAX_CONCURRENT_DOWNLOADS, QuickXorHash};
use my_drive_state::{
    Answer, BaseFacts, BaseKind, BaseUpdate, Deleted, Interim, ItemId, ItemState, RemoteItem, Side,
};
use my_drive_sync::{
    Action, LocalHash, LocalPath, LocalRef, Plan, RemoteFolder, RemoteRef, Step, Why,
};
use tokio::sync::watch;

use crate::{
    convert,
    drive::{Drive, DriveError, FetchError, Fetched, Wanted},
    engine::Message,
    fetch::{self, Failed, Fetch, Trouble},
    issues::{Group, Retry, key},
    journal::{Coming, Entry, Purpose, version_key},
    recover::Stands,
    scan::Here,
    there::There,
    view::{Done, Transfer, TrashTrouble},
    worker::{Halt, SHOW_EVERY, Worker, is_gone, remote_path},
};

/// What `step` changes in the base, with `facts`; `None` when it counts on something a plan
/// that only downloads does not have.
///
/// `now` is the id the item has from here on. The step has the one the base knows it by, and says
/// with `replaces` when the drive has the item under another. `at` is the time.
fn update_for(
    step: &Step,
    now: Option<&my_drive_sync::RemoteId>,
    facts: Option<BaseFacts>,
    at: i64,
) -> Option<BaseUpdate> {
    let id = |id: &my_drive_sync::RemoteId| ItemId::new(id.as_str()).ok();
    let some = |of: &Option<my_drive_sync::RemoteId>| match of {
        Some(of) => id(of).map(Some),
        None => Some(None),
    };
    Some(BaseUpdate {
        id: some(&now.or(step.id.as_ref()).cloned())?,
        forget: some(&step.base.forget)?,
        replaces: some(&step.base.replaces)?,
        place: match &step.base.place {
            Some((RemoteFolder::Id(folder), name)) => Some((id(folder)?, name.clone())),
            Some((RemoteFolder::MadeBy(_), _)) => return None,
            None => None,
        },
        facts: facts.filter(|_| step.base.facts),
        remove: step
            .base
            .remove
            .iter()
            .map(id)
            .collect::<Option<Vec<_>>>()?,
        deleted: step.base.deleted.map(|side| Deleted {
            side: match side {
                my_drive_sync::Side::Local => Side::Local,
                my_drive_sync::Side::Remote => Side::Remote,
            },
            at,
        }),
    })
}

/// What came of a plan's steps.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Did {
    /// One of them was done.
    pub(crate) done: bool,
    /// One found something else than was planned for; those that only wait for their time do not
    /// count.
    pub(crate) failed: bool,
}

/// How a step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Done,
    /// It did nothing: what it was planned for is not so any more.
    Not,
    /// It did nothing, and is not to be tried before its time.
    Waits,
    /// It goes on elsewhere, and a message will tell.
    Running,
}

/// What a request, or a download, brought.
#[derive(Debug)]
pub(crate) enum Brought {
    File(Result<(ReadyFile, Fetched), Failed>),
    Answer(Result<Answer, DriveError>),
}

/// Tells the engine what came of a request when it is dropped, so also of one that panicked or that
/// the runtime threw away: the engine waits for every one of them.
struct Report {
    sender: mpsc::Sender<Message>,
    index: usize,
    what: Option<Brought>,
    otherwise: fn() -> Brought,
}

impl Report {
    fn new(sender: &mpsc::Sender<Message>, index: usize, otherwise: fn() -> Brought) -> Self {
        Self {
            sender: sender.clone(),
            index,
            what: None,
            otherwise,
        }
    }

    fn done(mut self, what: Brought) {
        self.what = Some(what);
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        let what = self.what.take().unwrap_or_else(self.otherwise);
        // Nobody listens any more only when the engine is gone.
        let _ = self
            .sender
            .send(Message::Brought(self.index, Box::new(what)));
    }
}

fn cut_off() -> DriveError {
    DriveError::Failed("the request was cut off in this program".to_owned())
}

/// A download under way.
struct Job {
    entry: Entry,
    item: RemoteItem,
    path: PathBuf,
    progress: Arc<AtomicU64>,
}

/// Where a local item is once a step moved it.
struct Moved {
    path: RelPath,
    /// `None` when it is not what was expected any more.
    item: Option<Item>,
}

/// A plan being run.
struct Run<'a> {
    plan: &'a Plan,
    here: &'a Here,
    there: &'a There,
    moved: HashMap<LocalRef, Moved>,
    jobs: HashMap<usize, Job>,
    /// Calls every job off.
    off: watch::Sender<bool>,
    /// The trash takes nothing.
    no_trash: bool,
    waiting_for_trash: usize,
}

impl Run<'_> {
    /// Where `entry` is now, after the steps so far.
    fn path_now(&self, entry: LocalRef) -> Option<RelPath> {
        if entry == LocalRef::ROOT {
            return Some(RelPath::root());
        }
        if let Some(moved) = self.moved.get(&entry) {
            return Some(moved.path.clone());
        }
        let place = self.here.places.get(&entry)?;
        Some(self.path_now(place.folder)?.join(&place.name))
    }

    fn item_now(&self, entry: LocalRef) -> Option<Item> {
        match self.moved.get(&entry) {
            Some(moved) => moved.item,
            None => self.here.places.get(&entry)?.item,
        }
    }

    fn file_now(&self, entry: LocalRef) -> Option<FileState> {
        self.item_now(entry)?.as_file().copied()
    }
}

fn place_of(path: &LocalPath) -> Option<(RelPath, Name)> {
    Some((
        convert::rel_path(&path.folder)?,
        Name::from_disk(&*path.name).ok()?,
    ))
}

/// What the steps after each step are, and for how many others each waits.
struct Order {
    after: Vec<Vec<usize>>,
    waits_for: Vec<usize>,
}

impl Order {
    fn of(plan: &Plan) -> Self {
        let mut after = vec![Vec::new(); plan.steps.len()];
        let mut waits_for = vec![0; plan.steps.len()];
        for (index, step) in plan.steps.iter().enumerate() {
            let earlier: BTreeSet<usize> = step.after.iter().map(|id| id.0 as usize).collect();
            for earlier in earlier {
                if let Some(after) = after.get_mut(earlier) {
                    after.push(index);
                    waits_for[index] += 1;
                }
            }
        }
        Self { after, waits_for }
    }

    /// Takes in how steps ended: those that waited for nothing else are ready.
    fn note(&mut self, ended: Vec<(usize, End)>, ready: &mut BTreeSet<usize>, did: &mut Did) {
        for (index, end) in ended {
            match end {
                End::Done => {
                    did.done = true;
                    for after in std::mem::take(&mut self.after[index]) {
                        self.waits_for[after] -= 1;
                        if self.waits_for[after] == 0 {
                            ready.insert(after);
                        }
                    }
                }
                End::Not => did.failed = true,
                End::Waits | End::Running => {}
            }
        }
    }
}

fn is_fetched(action: &Action) -> bool {
    matches!(
        action,
        Action::Download { .. } | Action::Replace { .. } | Action::KeepBoth { .. }
    )
}

/// Whether the step begins with a request to the drive.
fn goes_out(step: &Step) -> bool {
    is_fetched(&step.action)
        || matches!(
            &step.action,
            Action::TrashLocal {
                why: Why::Deleted,
                ..
            }
        )
}

fn needs_trash(action: &Action) -> bool {
    matches!(action, Action::Replace { .. } | Action::TrashLocal { .. })
}

impl<D: Drive> Worker<D> {
    /// Runs the steps of `plan`. The round was begun.
    pub(crate) fn execute(
        &mut self,
        root: &SyncRoot,
        here: &Here,
        there: &There,
        plan: &Plan,
    ) -> Result<Did, Halt> {
        let (off, _) = watch::channel(false);
        let mut run = Run {
            plan,
            here,
            there,
            moved: HashMap::new(),
            jobs: HashMap::new(),
            off,
            no_trash: false,
            waiting_for_trash: 0,
        };
        let mut trash_error = None;
        if plan.steps.iter().any(|step| needs_trash(&step.action))
            && let Err(error) = root.trash_usable(&self.settings.trash)
        {
            tracing::warn!(%error, "the trash cannot be used");
            run.no_trash = true;
            trash_error = Some(error.to_string());
        }
        let mut order = Order::of(plan);
        let mut ready: BTreeSet<usize> = (0..plan.steps.len())
            .filter(|index| order.waits_for[*index] == 0)
            .collect();
        let mut did = Did::default();
        let mut halt: Option<Halt> = None;
        let mut asked: HashSet<usize> = HashSet::new();
        let mut brought: Vec<(usize, Brought)> = Vec::new();
        self.queue(&run, &ready);
        loop {
            // First what came, then what can be done here, then new requests.
            let mut ended = Vec::new();
            for (index, what) in std::mem::take(&mut brought) {
                asked.remove(&index);
                match self.take(root, &mut run, index, what, halt.as_ref()) {
                    Ok(end) => ended.push((index, end)),
                    Err(stop) => {
                        halt.get_or_insert(stop);
                    }
                }
            }
            if halt.is_none() {
                let busy = run.jobs.len() + asked.len();
                let next = ready.iter().copied().find(|index| {
                    busy < MAX_CONCURRENT_DOWNLOADS || !goes_out(&plan.steps[*index])
                });
                if let Some(index) = next {
                    ready.remove(&index);
                    match self.start(root, &mut run, index, &mut brought) {
                        Ok(End::Running) => {
                            if !run.jobs.contains_key(&index) {
                                asked.insert(index);
                            }
                        }
                        Ok(end) => ended.push((index, end)),
                        Err(stop) => {
                            halt.get_or_insert(stop);
                        }
                    }
                }
                // `None` and nothing under way: the plan is through.
                if next.is_none() && ended.is_empty() && brought.is_empty() && busy == 0 {
                    break;
                }
            }
            order.note(ended, &mut ready, &mut did);
            if halt.is_some() {
                run.off.send_replace(true);
                if run.jobs.is_empty() && asked.is_empty() && brought.is_empty() {
                    break;
                }
            }
            let is_waiting = halt.is_some()
                || !ready.iter().any(|index| !goes_out(&plan.steps[*index]))
                    && (ready.is_empty()
                        || run.jobs.len() + asked.len() >= MAX_CONCURRENT_DOWNLOADS);
            if brought.is_empty() {
                self.listen(is_waiting, &mut brought, &mut halt);
            }
            if self.shown.elapsed() >= SHOW_EVERY {
                self.queue(&run, &ready);
                self.show();
            }
        }
        self.view.transfers.clear();
        self.view.queued = 0;
        self.view.bytes_left = 0;
        self.view.trash = trash_error.map(|reason| TrashTrouble {
            reason,
            waiting: run.waiting_for_trash,
        });
        halt.map_or(Ok(did), Err)
    }

    /// Takes the messages that are there; when `wait`, waits for one, for a moment.
    fn listen(&mut self, wait: bool, brought: &mut Vec<(usize, Brought)>, halt: &mut Option<Halt>) {
        let first = if wait {
            self.receiver.recv_timeout(SHOW_EVERY).ok()
        } else {
            self.receiver.try_recv().ok()
        };
        let mut next = first;
        while let Some(message) = next {
            match message {
                Message::Brought(index, what) => brought.push((index, *what)),
                Message::Stop => {
                    *halt = Some(Halt::Stop);
                }
                other => self.note(other),
            }
            next = self.receiver.try_recv().ok();
        }
        if self.is_stopping() {
            *halt = Some(Halt::Stop);
        }
    }

    /// Counts what is on its way and what is still to come.
    fn queue(&mut self, run: &Run<'_>, ready: &BTreeSet<usize>) {
        let mut left = 0_u64;
        let mut transfers = Vec::with_capacity(run.jobs.len());
        for index in run.jobs.keys().copied().collect::<BTreeSet<_>>() {
            let job = &run.jobs[&index];
            let received = job.progress.load(Ordering::Relaxed);
            left = left.saturating_add(job.item.size.unwrap_or(0).saturating_sub(received));
            transfers.push(Transfer {
                path: job.path.clone(),
                received,
                total: job.item.size,
            });
        }
        let mut queued = 0;
        for index in ready {
            if let Action::Download { remote, .. }
            | Action::Replace { remote, .. }
            | Action::KeepBoth { remote, .. } = &run.plan.steps[*index].action
            {
                queued += 1;
                left = left.saturating_add(run.there.tree.get(*remote).size.unwrap_or(0));
            }
        }
        self.view.transfers = transfers;
        self.view.queued = queued;
        self.view.bytes_left = left;
    }

    /// The remote item of a step, when the drive's tree still has it as the plan saw it.
    fn as_seen(&mut self, run: &Run<'_>, remote: RemoteRef) -> Result<Option<RemoteItem>, Halt> {
        let seen = run.there.tree.get(remote);
        if self.is_stale(seen.id.as_str()) {
            return Ok(None);
        }
        let Ok(id) = ItemId::new(seen.id.as_str()) else {
            return Ok(None);
        };
        let now = self.database.store().tree(self.key.0).item(&id)?;
        Ok(now.filter(|now| {
            now.state == ItemState::Present
                && convert::remote_item(now, seen.existence, seen.excluded) == *seen
        }))
    }

    /// Begins a step, and ends it unless a request comes first.
    fn start(
        &mut self,
        root: &SyncRoot,
        run: &mut Run<'_>,
        index: usize,
        brought: &mut Vec<(usize, Brought)>,
    ) -> Result<End, Halt> {
        let plan = run.plan;
        let step = &plan.steps[index];
        if run.no_trash && needs_trash(&step.action) {
            run.waiting_for_trash += 1;
            return Ok(End::Waits);
        }
        match &step.action {
            Action::Record { local, remote } => self.record(run, step, *local, *remote),
            Action::Forget => {
                let Some(update) = update_for(step, None, None, self.now()) else {
                    return Ok(End::Not);
                };
                self.record_base(&update)?;
                Ok(End::Done)
            }
            Action::CreateLocalFolder { remote, to } => {
                self.create_folder(root, run, step, *remote, to)
            }
            Action::MoveLocal { .. } => self.move_local(root, run, step),
            Action::Download { remote, to } => {
                self.fetch(root, run, index, *remote, to, Purpose::New, brought)
            }
            Action::Replace {
                remote,
                local,
                at,
                copy,
            } => {
                let Some(file) = run.file_now(*local) else {
                    return Ok(End::Not);
                };
                let purpose = Purpose::Replace {
                    expected: (&file).into(),
                    copy: copy.clone(),
                };
                self.fetch(root, run, index, *remote, at, purpose, brought)
            }
            Action::KeepBoth {
                remote,
                local,
                at,
                copy,
            } => {
                let Some(file) = run.file_now(*local) else {
                    return Ok(End::Not);
                };
                let purpose = Purpose::KeepBoth {
                    expected: (&file).into(),
                    copy: copy.clone(),
                };
                self.fetch(root, run, index, *remote, at, purpose, brought)
            }
            Action::TrashLocal { local, at, why, .. } => {
                let path = at.path();
                let id = step.id.as_ref().map(my_drive_sync::RemoteId::as_str);
                let now = self.now();
                if self.issues.defers(&key(id, &path), "", now) {
                    return Ok(End::Waits);
                }
                if run.item_now(*local).is_none() {
                    return Ok(End::Not);
                }
                match why {
                    Why::Deleted => Ok(self.ask_if_gone(step, index, brought)),
                    Why::Excluded => self.trash(root, run, step),
                }
            }
            // What changes the drive: a plan that only downloads has none of these.
            Action::CreateRemoteFolder { .. }
            | Action::MoveRemote { .. }
            | Action::Upload { .. }
            | Action::Update { .. }
            | Action::DeleteRemote { .. } => {
                tracing::error!("a step for the drive in a plan that only downloads");
                Ok(End::Not)
            }
        }
    }

    fn write(&mut self, update: &BaseUpdate) -> Result<End, Halt> {
        crate::step("record a step").map_err(Halt::Database)?;
        self.record_base(update)?;
        Ok(End::Done)
    }

    fn record(
        &mut self,
        run: &Run<'_>,
        step: &Step,
        local: LocalRef,
        remote: RemoteRef,
    ) -> Result<End, Halt> {
        // Exactly what was compared, whatever is there by now: the next scan compares again.
        let here = run.here.tree.get(local);
        let there = run.there.tree.get(remote);
        let is_file = here.kind == my_drive_sync::LocalKind::File;
        let modified_ms = ItemId::new(there.id.as_str())
            .ok()
            .and_then(|id| self.database.store().tree(self.key.0).item(&id).transpose())
            .transpose()?
            .and_then(|item| item.modified_ms);
        let facts = BaseFacts {
            kind: if is_file {
                BaseKind::File
            } else {
                BaseKind::Folder
            },
            size: there.size,
            hash: there.hash.as_ref().map(|hash| hash.as_str().to_owned()),
            etag: there.etag.as_deref().map(str::to_owned),
            ctag: there.ctag.as_deref().map(str::to_owned),
            modified_ms,
            local: convert::kept_facts(&here.facts),
            local_hash: match &here.hash {
                LocalHash::Known(hash) if is_file => Some(hash.as_str().to_owned()),
                _ => None,
            },
        };
        match update_for(step, Some(&there.id), Some(facts), self.now()) {
            Some(update) => self.write(&update),
            None => Ok(End::Not),
        }
    }

    /// The name of something the drive has, for making it here; reported when it cannot be.
    fn name_here(&mut self, root: &SyncRoot, id: &str, to: &LocalPath) -> Option<(RelPath, Name)> {
        let (folder, _) = place_of(to)?;
        let problem = match root.new_name(&folder, to.name.to_str()?) {
            Ok(name) => return Some((folder, name)),
            Err(NameProblem::PathTooLong) => "The path to it would be too long.",
            Err(_) => "This name cannot be used on this computer.",
        };
        let (path, now) = (to.path(), self.now());
        self.issues.meet(
            key(Some(id), &path),
            Group::RenameThere,
            &path,
            Some(problem.to_owned()),
            None,
            Retry::Seen,
            now,
        );
        None
    }

    /// A local failure: what stops the cycle is returned, what concerns one file is noted.
    fn failed(
        &mut self,
        root: &SyncRoot,
        error: &DiskError,
        id: &str,
        path: &std::path::Path,
        version: &str,
        denied: Group,
    ) -> Result<End, Halt> {
        let (group, detail) = match error {
            DiskError::NoSpace => return Err(Halt::DiskFull),
            DiskError::ReadOnly => {
                return Err(Halt::Folder(crate::view::FolderProblem::ReadOnly));
            }
            DiskError::Stopped => return Err(Halt::Stop),
            // Somebody was here since the scan: the next one sees it.
            DiskError::Changed(_)
            | DiskError::Occupied
            | DiskError::NotFound
            | DiskError::NotAFolder
            | DiskError::NotAFile
            | DiskError::NotRead
            | DiskError::IntoItself => return Ok(End::Not),
            DiskError::InUse => (Group::InUse, None),
            DiskError::Trash(_) => (Group::StillHere, Some(error.to_string())),
            DiskError::Io { .. } => {
                // The disk may be gone altogether.
                root.still_there()
                    .map_err(|problem| Halt::Folder(problem.into()))?;
                (denied, Some(error.to_string()))
            }
            _ => (denied, Some(error.to_string())),
        };
        let now = self.now();
        self.issues.meet(
            key(Some(id), path),
            group,
            path,
            detail,
            Some(version.to_owned()),
            Retry::Soon,
            now,
        );
        Ok(End::Waits)
    }

    fn create_folder(
        &mut self,
        root: &SyncRoot,
        run: &Run<'_>,
        step: &Step,
        remote: RemoteRef,
        to: &LocalPath,
    ) -> Result<End, Halt> {
        let Some(item) = self.as_seen(run, remote)? else {
            return Ok(End::Not);
        };
        let (id, now) = (item.id.as_str().to_owned(), self.now());
        if self.issues.defers(&key(Some(&id), &to.path()), "", now) {
            return Ok(End::Waits);
        }
        let Some((folder, name)) = self.name_here(root, &id, to) else {
            return Ok(End::Waits);
        };
        let made = match root.create_folder(&folder, &name) {
            Ok(made) => made,
            Err(error) => {
                return self.failed(root, &error, &id, &to.path(), "", Group::Unreadable);
            }
        };
        let facts = BaseFacts {
            kind: BaseKind::Folder,
            size: None,
            hash: None,
            etag: item.etag,
            ctag: item.ctag,
            modified_ms: item.modified_ms,
            local: convert::kept_folder(made.identity),
            local_hash: None,
        };
        let Some(update) = update_for(
            step,
            Some(&run.there.tree.get(remote).id),
            Some(facts),
            self.now(),
        ) else {
            return Ok(End::Not);
        };
        self.did(Done::FolderMade, to.path());
        self.write(&update)
    }

    fn move_local(&mut self, root: &SyncRoot, run: &mut Run<'_>, step: &Step) -> Result<End, Halt> {
        let Action::MoveLocal {
            local,
            remote,
            from,
            to,
            interim,
        } = &step.action
        else {
            return Ok(End::Not);
        };
        if let Some(remote) = remote
            && self.as_seen(run, *remote)?.is_none()
        {
            return Ok(End::Not);
        }
        let id = step
            .id
            .as_ref()
            .map_or("", my_drive_sync::RemoteId::as_str)
            .to_owned();
        let now = self.now();
        if self.issues.defers(&key(Some(&id), &from.path()), "", now) {
            return Ok(End::Waits);
        }
        let (Some(item), Some((old_folder, old_name)), Some((folder, name))) =
            (run.item_now(*local), place_of(from), place_of(to))
        else {
            return Ok(End::Not);
        };
        let now_id = remote.map(|remote| run.there.tree.get(remote).id.clone());
        let Some(update) = update_for(step, now_id.as_ref(), None, self.now()) else {
            return Ok(End::Not);
        };
        let old = old_folder.join(&old_name);
        let new = folder.join(&name);
        let expected = match item {
            Item::File(state) => Expected::File(state),
            item => Expected::Folder(item.identity()),
        };
        if *interim
            && let Some(id) = step
                .id
                .as_ref()
                .and_then(|id| ItemId::new(id.as_str()).ok())
            && let Some(text) = name.as_text()
        {
            crate::step("mark a name for a moment").map_err(Halt::Database)?;
            let interim = Interim {
                side: Side::Local,
                name: text.to_owned(),
                identity: Some(convert::kept_identity(item.identity())),
            };
            self.database
                .store()
                .mark_interim(self.root, &id, &interim)?;
        }
        if let Some(forget) = &update.forget {
            self.forget(forget)?;
        }
        let moved = match root.rename(&old, &expected, &folder, &name) {
            Ok(moved) => moved.as_expected.then_some(moved.item),
            Err(error @ DiskError::Io { .. }) => {
                // It may be at either place.
                match root.look(&new) {
                    Ok(Some(found)) if found.identity() == item.identity() => None,
                    _ => {
                        return self.failed(root, &error, &id, &from.path(), "", Group::StillHere);
                    }
                }
            }
            Err(error) => {
                return self.failed(root, &error, &id, &from.path(), "", Group::StillHere);
            }
        };
        run.moved.insert(
            *local,
            Moved {
                path: new,
                item: moved,
            },
        );
        if !interim {
            self.did(Done::Moved(from.path()), to.path());
        }
        self.write(&update)
    }

    /// Writes down, before the step acts, which file here is the item now; whether that could be.
    fn adopt(&mut self, step: &Step) -> Result<bool, Halt> {
        let Some(adopt) = &step.base.adopt else {
            return Ok(true);
        };
        let id = step.id.as_ref();
        let Some(id) = id.and_then(|id| ItemId::new(id.as_str()).ok()) else {
            return Ok(false);
        };
        let Some(known) = self.database.store().base_item(self.root, &id)? else {
            return Ok(false);
        };
        crate::step("adopt a file").map_err(Halt::Database)?;
        self.record_base(&BaseUpdate {
            id: Some(id),
            facts: Some(BaseFacts {
                kind: known.kind,
                size: known.size,
                hash: known.hash,
                etag: known.etag,
                ctag: known.ctag,
                modified_ms: known.modified_ms,
                local: convert::kept_facts(&adopt.local),
                local_hash: adopt
                    .local_hash
                    .as_ref()
                    .map(|hash| hash.as_str().to_owned()),
            }),
            ..BaseUpdate::default()
        })?;
        Ok(true)
    }

    fn forget(&mut self, id: &ItemId) -> Result<(), Halt> {
        crate::step("forget an item").map_err(Halt::Database)?;
        let update = BaseUpdate {
            forget: Some(id.clone()),
            ..BaseUpdate::default()
        };
        self.database.store().update_base(self.root, &update)?;
        Ok(())
    }

    /// Begins, or goes on with, the download of a step.
    #[allow(clippy::too_many_arguments, reason = "a step's parts")]
    fn fetch(
        &mut self,
        root: &SyncRoot,
        run: &mut Run<'_>,
        index: usize,
        remote: RemoteRef,
        to: &LocalPath,
        purpose: Purpose,
        brought: &mut Vec<(usize, Brought)>,
    ) -> Result<End, Halt> {
        if self.is_stale(run.there.tree.get(remote).id.as_str()) {
            return Ok(End::Waits);
        }
        let Some(item) = self.as_seen(run, remote)? else {
            return Ok(End::Not);
        };
        let id = item.id.as_str().to_owned();
        let version = version_key(&item);
        let (path, now) = (to.path(), self.now());
        if self.issues.defers(&key(Some(&id), &path), &version, now) {
            return Ok(End::Waits);
        }
        let Some((folder, name)) = self.name_here(root, &id, to) else {
            return Ok(End::Waits);
        };
        let marker = root.record().id;
        let mut resumed = None;
        if let Some(partial) = self.partials.remove(&id) {
            if partial.version == version && partial.is_in(&folder) {
                resumed = Some(partial);
            } else {
                self.discard(root, &partial)?;
            }
        }
        let mut opened = None;
        if let Some(mut entry) = resumed {
            if let Some(files) = open_again(root, &entry) {
                entry.is_now_for(&name, purpose.clone());
                entry.take(files.0.record());
                self.journal.write(marker, &entry)?;
                opened = Some((entry, files.0, files.1));
            } else {
                self.discard(root, &entry)?;
            }
        }
        let (entry, temp, written) = if let Some(opened) = opened {
            opened
        } else {
            let temp_name = match TempName::new() {
                Ok(name) => name,
                Err(error) => {
                    return self.failed(root, &error, &id, &path, &version, Group::Unreadable);
                }
            };
            let mut entry = Entry::new(&temp_name, &folder, &name, purpose, &item);
            self.journal.write(marker, &entry)?;
            let temp = match root.create_temp(&folder, temp_name, item.size) {
                Ok(temp) => temp,
                Err(error) => {
                    self.discard(root, &entry)?;
                    return self.failed(root, &error, &id, &path, &version, Group::Unreadable);
                }
            };
            entry.take(temp.record());
            self.journal.write(marker, &entry)?;
            (entry, temp, None)
        };
        let base = self.database.store().base_item(self.root, &item.id)?;
        let held = base
            .filter(|base| base.hash != item.hash || item.hash.is_none() && base.ctag != item.ctag)
            .and_then(|base| QuickXorHash::parse(base.local_hash.as_deref()?).ok());
        let progress = Arc::new(AtomicU64::new(0));
        let fetch = Fetch {
            temp,
            written,
            wanted: Wanted {
                item: item.id.clone(),
                version: convert::version(&item),
                held,
            },
            modified: convert::modified(&item),
            progress: Arc::clone(&progress),
        };
        run.jobs.insert(
            index,
            Job {
                entry,
                item,
                path,
                progress,
            },
        );
        let (drive, runtime) = (Arc::clone(&self.drive), self.runtime.clone());
        let off = run.off.subscribe();
        if self.one_by_one {
            let result = fetch::run(&*drive, &runtime, fetch, off);
            brought.push((index, Brought::File(result)));
        } else {
            let report = Report::new(&self.sender, index, || {
                Brought::File(Err(Failed {
                    trouble: Trouble::Drive(FetchError::Drive(cut_off())),
                    keep: true,
                }))
            });
            self.runtime.spawn_blocking(move || {
                report.done(Brought::File(fetch::run(&*drive, &runtime, fetch, off)));
            });
        }
        Ok(End::Running)
    }

    fn ask_if_gone(
        &mut self,
        step: &Step,
        index: usize,
        brought: &mut Vec<(usize, Brought)>,
    ) -> End {
        let Some(id) = step
            .id
            .as_ref()
            .and_then(|id| ItemId::new(id.as_str()).ok())
        else {
            return End::Not;
        };
        let drive = Arc::clone(&self.drive);
        if self.one_by_one {
            let answer = self.runtime.block_on(drive.ask(&id));
            brought.push((index, Brought::Answer(answer)));
        } else {
            let report = Report::new(&self.sender, index, || Brought::Answer(Err(cut_off())));
            let mut stopping = self.stopping.clone();
            self.runtime.spawn(async move {
                let answer = tokio::select! {
                    answer = drive.ask(&id) => answer,
                    _ = stopping.wait_for(|stop| *stop) => Err(DriveError::Offline),
                };
                report.done(Brought::Answer(answer));
            });
        }
        End::Running
    }

    /// Ends the step whose download or answer came.
    fn take(
        &mut self,
        root: &SyncRoot,
        run: &mut Run<'_>,
        index: usize,
        what: Brought,
        halt: Option<&Halt>,
    ) -> Result<End, Halt> {
        let plan = run.plan;
        let step = &plan.steps[index];
        match what {
            Brought::Answer(answer) => {
                if halt.is_some() {
                    return Ok(End::Not);
                }
                match answer {
                    Ok(answer) if is_gone(&answer) => self.trash(root, run, step),
                    Ok(_) => {
                        // It is there again.
                        self.view.feed_wanted += 1;
                        Ok(End::Not)
                    }
                    Err(DriveError::Failed(what)) => {
                        tracing::warn!(what, "the drive did not confirm a deletion");
                        Ok(End::Not)
                    }
                    Err(error) => Err(Halt::Drive(error)),
                }
            }
            Brought::File(result) => {
                let Some(job) = run.jobs.remove(&index) else {
                    return Ok(End::Not);
                };
                // With a database that failed nothing more is done; the file waits in the journal.
                if matches!(halt, Some(Halt::Stop | Halt::Database(_))) {
                    return Ok(End::Not);
                }
                match result {
                    Ok((ready, fetched)) => self.put(root, run, step, job, &ready, fetched),
                    Err(failed) => self.not_fetched(root, &job, failed),
                }
            }
        }
    }

    fn not_fetched(&mut self, root: &SyncRoot, job: &Job, failed: Failed) -> Result<End, Halt> {
        if !failed.keep {
            self.discard(root, &job.entry)?;
        }
        let id = job.item.id.as_str();
        let (group, detail, retry) = match failed.trouble {
            Trouble::Disk(error) => {
                let version = &job.entry.version;
                return self.failed(root, &error, id, &job.path, version, Group::Unreadable);
            }
            Trouble::Drive(FetchError::Cancelled) => return Ok(End::Not),
            Trouble::Drive(FetchError::Changed) => {
                if !self.became_stale(id, &job.entry.version) {
                    return Ok(End::Waits);
                }
                let detail = "OneDrive lists this version, but does not have it any more.";
                (Group::TryLater, Some(detail.to_owned()), Retry::Soon)
            }
            Trouble::Drive(FetchError::Drive(DriveError::Failed(what))) => {
                (Group::TryLater, Some(what), Retry::Soon)
            }
            Trouble::Drive(FetchError::Drive(error)) => return Err(Halt::Drive(error)),
            Trouble::Drive(FetchError::Interrupted) => (Group::TryLater, None, Retry::Soon),
            Trouble::Drive(FetchError::Differs { try_later: true }) => {
                (Group::TryLater, None, Retry::Later)
            }
            Trouble::Drive(FetchError::Refused) => (
                Group::NotAsListed,
                Some("OneDrive refuses to send this file.".to_owned()),
                Retry::WhenChanged,
            ),
            // The rest is what is sent and is not the file.
            Trouble::Drive(_) => (Group::NotAsListed, None, Retry::WhenChanged),
        };
        let now = self.now();
        self.issues.meet(
            key(Some(id), &job.path),
            group,
            &job.path,
            detail,
            Some(job.entry.version.clone()),
            retry,
            now,
        );
        Ok(End::Waits)
    }

    /// Gives a finished download its name.
    fn put(
        &mut self,
        root: &SyncRoot,
        run: &Run<'_>,
        step: &Step,
        job: Job,
        ready: &ReadyFile,
        fetched: Fetched,
    ) -> Result<End, Halt> {
        let Job {
            mut entry,
            item,
            path,
            ..
        } = job;
        let Some(update) = update_for(
            step,
            Some(&my_drive_sync::RemoteId::new(item.id.as_str())),
            None,
            self.now(),
        ) else {
            return Ok(End::Not);
        };
        entry.take(ready.record());
        entry.coming = Some(coming(&item, &update, &fetched));
        self.journal.write(root.record().id, &entry)?;
        let Some(target) = entry.target() else {
            return Ok(End::Not);
        };
        let expected = match &step.action {
            Action::Replace { local, .. } | Action::KeepBoth { local, .. } => {
                let Some(state) = run.file_now(*local) else {
                    return Ok(End::Not);
                };
                Some(state)
            }
            _ => None,
        };
        if let (Action::KeepBoth { at, .. }, Some(expected)) = (&step.action, &expected)
            && expected.size == fetched.size
            && let Some(end) = self.same_twice(root, step, &item, at, expected, &fetched)?
        {
            if end == End::Done {
                self.discard(root, &entry)?;
            }
            return Ok(end);
        }
        if !self.adopt(step)? {
            return Ok(End::Not);
        }
        if let Some(forget) = &update.forget {
            self.forget(forget)?;
        }
        crate::step("give a download its name").map_err(Halt::Database)?;
        let done = match &expected {
            None => root.place(ready, &target).map(|placed| {
                if placed.touched {
                    Recovered::PlacedThenEdited(Some(placed.synced))
                } else {
                    Recovered::Placed(placed.synced)
                }
            }),
            Some(expected) => {
                root.replace(ready, &target, expected)
                    .map(|replaced| Recovered::Exchanged {
                        new: Some(replaced.new),
                        previous: replaced.previous,
                    })
            }
        };
        let version = entry.version.clone();
        let id = item.id.as_str();
        // From here a step cut short and one that was not come to their end by the same way.
        match done {
            Ok(stand) => match self.finish(root, &entry, stand)? {
                Stands::Done => {
                    self.stale.remove(id);
                    Ok(End::Done)
                }
                Stands::NotPlaced | Stands::Lost => Ok(End::Not),
            },
            // It may have got the name or not: the disk says.
            Err(error @ DiskError::Io { .. }) => {
                let stand = match root.recover(ready.record(), &target, expected.as_ref()) {
                    Ok(stand) => stand,
                    Err(error) => {
                        return self.failed(root, &error, id, &path, &version, Group::Unreadable);
                    }
                };
                match self.finish(root, &entry, stand)? {
                    Stands::Done => Ok(End::Done),
                    Stands::NotPlaced => {
                        // The disk may have failed to take the content.
                        self.discard(root, &entry)?;
                        self.failed(root, &error, id, &path, &version, Group::Unreadable)
                    }
                    Stands::Lost => Ok(End::Not),
                }
            }
            // Nothing got the name. The file is good still, for the next plan.
            Err(error) => {
                self.partials.insert(entry.item.clone(), entry);
                self.failed(root, &error, id, &path, &version, Group::StillHere)
            }
        }
    }

    /// Records a file that was changed on both sides and is the same on both; `None` when it is not
    /// the same.
    fn same_twice(
        &mut self,
        root: &SyncRoot,
        step: &Step,
        item: &RemoteItem,
        at: &LocalPath,
        expected: &FileState,
        fetched: &Fetched,
    ) -> Result<Option<End>, Halt> {
        let Some(at) = convert::rel_path(&at.path()) else {
            return Ok(Some(End::Not));
        };
        let Some(hash) = self.hash(root, &at, expected)? else {
            return Ok(Some(End::Not));
        };
        if hash != fetched.hash.to_string() {
            return Ok(None);
        }
        // What was read, which may be newer than what the scan saw.
        let Some((read, _)) = self.hashes.get(&expected.identity) else {
            return Ok(Some(End::Not));
        };
        let facts = BaseFacts {
            kind: BaseKind::File,
            size: item.size,
            hash: item.hash.clone(),
            etag: item.etag.clone(),
            ctag: item.ctag.clone(),
            modified_ms: item.modified_ms,
            local: convert::kept_file(read),
            local_hash: Some(hash),
        };
        match update_for(
            step,
            Some(&my_drive_sync::RemoteId::new(item.id.as_str())),
            Some(facts),
            self.now(),
        ) {
            Some(update) => self.write(&update).map(Some),
            None => Ok(Some(End::Not)),
        }
    }

    /// Moves what a step names to the trash: all of it as the plan saw it, or nothing.
    fn trash(&mut self, root: &SyncRoot, run: &Run<'_>, step: &Step) -> Result<End, Halt> {
        let Action::TrashLocal {
            local,
            at,
            contents,
            copies,
            ..
        } = &step.action
        else {
            return Ok(End::Not);
        };
        for (local, remote) in copies {
            let (Some(state), Some(path)) = (run.file_now(*local), run.path_now(*local)) else {
                return Ok(End::Not);
            };
            let there = run.there.tree.get(*remote).hash.clone();
            let here = self.hash(root, &path, &state)?;
            let is_copy = here.is_some()
                && here.as_deref() == there.as_ref().map(my_drive_sync::Hash::as_str);
            if !is_copy || self.as_seen(run, *remote)?.is_none() {
                return Ok(End::Not);
            }
        }
        let (Some(item), Some(path)) = (run.item_now(*local), convert::rel_path(&at.path())) else {
            return Ok(End::Not);
        };
        let Some(inside) = inside(root, run, &path, contents) else {
            return Ok(End::Not);
        };
        let Some(mut update) = update_for(step, None, None, self.now()) else {
            return Ok(End::Not);
        };
        crate::step("mark what is about to be deleted").map_err(Halt::Database)?;
        self.database
            .store()
            .mark_removing(self.root, &update.remove, Some(Side::Local))?;
        if let Some(forget) = update.forget.take() {
            self.forget(&forget)?;
        }
        let trash = self.settings.trash.clone();
        let result = match &item {
            Item::File(state) => root.trash_file(&trash, &path, state),
            item => root.trash_folder(&trash, &path, &item.identity(), &mut |event| {
                accepts(&inside, &event)
            }),
        };
        let error = match result {
            Ok(_) => None,
            // It is there, or in the trash.
            Err(error @ DiskError::Io { .. }) => match root.look(&path) {
                Ok(None) => None,
                _ => Some(error),
            },
            Err(error) => Some(error),
        };
        if let Some(error) = error {
            crate::step("take a mark back").map_err(Halt::Database)?;
            self.database
                .store()
                .mark_removing(self.root, &update.remove, None)?;
            let id = step.id.as_ref().map_or("", my_drive_sync::RemoteId::as_str);
            return self.failed(root, &error, id, &at.path(), "", Group::StillHere);
        }
        self.did(Done::Trashed, at.path());
        self.write(&update)
    }

    /// Removes what is left of downloads no step of `plan` wants.
    pub(crate) fn discard_unwanted(
        &mut self,
        root: &SyncRoot,
        there: &There,
        plan: &Plan,
    ) -> Result<(), Halt> {
        if self.partials.is_empty() {
            return Ok(());
        }
        let wanted: BTreeMap<&str, PathBuf> = plan
            .steps
            .iter()
            .filter_map(|step| match &step.action {
                Action::Download { remote, .. }
                | Action::Replace { remote, .. }
                | Action::KeepBoth { remote, .. } => Some((
                    there.tree.get(*remote).id.as_str(),
                    remote_path(there, *remote),
                )),
                _ => None,
            })
            .collect();
        for (id, entry) in std::mem::take(&mut self.partials) {
            if !wanted.contains_key(id.as_str()) {
                self.discard(root, &entry)?;
            }
        }
        Ok(())
    }
}

/// What the base is to know of a download once it has its name.
fn coming(item: &RemoteItem, update: &BaseUpdate, fetched: &Fetched) -> Coming {
    let text = |id: &Option<ItemId>| id.as_ref().map(|id| id.as_str().to_owned());
    Coming {
        id: item.id.as_str().to_owned(),
        forget: text(&update.forget),
        replaces: text(&update.replaces),
        place: update
            .place
            .as_ref()
            .map(|(folder, name)| (folder.as_str().to_owned(), name.clone())),
        size: item.size,
        hash: item.hash.clone(),
        etag: item.etag.clone(),
        ctag: item.ctag.clone(),
        modified_ms: item.modified_ms,
        local_hash: fetched.hash.to_string(),
    }
}

type Files = (my_drive_local::TempFile, Option<my_drive_local::LocalFile>);

/// The temporary file of `entry`, for writing and, when it holds something, for reading.
fn open_again(root: &SyncRoot, entry: &Entry) -> Option<Files> {
    let record = entry.record()?;
    let temp = root.resume_temp(&record).ok()?;
    if temp.size().ok()? == 0 {
        return Some((temp, None));
    }
    let path = record.folder.join(record.name.as_name());
    let file = root.open_file(&path, None).ok()?;
    (file.state().identity == record.identity).then_some((temp, Some(file)))
}

/// What a folder is to hold, by the path in it; `None` when something of it is not there.
fn inside(
    root: &SyncRoot,
    run: &Run<'_>,
    folder: &RelPath,
    contents: &[LocalRef],
) -> Option<HashMap<PathBuf, Item>> {
    let mut inside = HashMap::with_capacity(contents.len());
    for entry in contents {
        let (path, item) = (run.path_now(*entry)?, run.item_now(*entry)?);
        if root.look(&path).ok()??.identity() != item.identity() {
            return None;
        }
        let relative = path.as_path().strip_prefix(folder.as_path()).ok()?;
        inside.insert(relative.to_owned(), item);
    }
    Some(inside)
}

/// Whether what is in a folder may go with it: only what the plan saw, unchanged.
fn accepts(inside: &HashMap<PathBuf, Item>, event: &ScanEvent<'_>) -> bool {
    match event {
        ScanEvent::Folder { path, state } => inside
            .get(path.as_path())
            .is_some_and(|item| item.identity() == state.identity),
        ScanEvent::File {
            folder,
            name,
            state,
        } => inside
            .get(folder.join(name).as_path())
            .and_then(Item::as_file)
            .is_some_and(|then| state.is_untouched(then)),
        ScanEvent::FolderEnd { .. } => true,
        _ => false,
    }
}
