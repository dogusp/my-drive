//! What is waiting to be reported, and until when: bounded in memory and in time.
//!
//! Places are kept by folder and name, not by path, so a folder moved meanwhile is reported
//! where it is.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    time::{Duration, Instant},
};

use crate::watcher::Timing;

/// More changed names than this in one folder: look at the whole folder.
const MOST_NAMES: usize = 1_000;
/// More changed places than this in all: look at everything.
const MOST_PLACES: usize = 20_000;
/// More files being written at once than this: the rest are only known to exist.
const MOST_OPEN: usize = 4_096;

/// The changed names of one folder.
#[derive(Debug)]
pub(crate) enum Names {
    These(HashSet<Box<OsStr>>),
    /// Too many to list.
    All,
}

/// A time so far off that it never comes, yet can be reckoned with.
const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// `at + by`, which must not overflow: the times can be set to anything.
pub(crate) fn after(at: Instant, by: Duration) -> Instant {
    at + by.min(FOREVER)
}

/// A file written to and not closed since.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Open {
    /// Since when it has gone unreported.
    pub(crate) since: Instant,
    /// The last write.
    pub(crate) last: Instant,
    /// Only its creation was seen: it may be a link or a pipe, which nobody closes.
    pub(crate) unsure: bool,
    /// Perhaps it is closed or no longer there, and no event will say so: then it is not
    /// followed once it is quiet.
    pub(crate) doubtful: bool,
    /// It was reported quiet, and nothing is due until the next write.
    pub(crate) settled: bool,
    /// When a move brought it to this name.
    pub(crate) moved_in: Option<Instant>,
}

impl Open {
    /// The same, perhaps closed or gone unseen: due once more when quiet, then let go. Also when
    /// it was quiet already, or nothing would ever let it go.
    pub(crate) fn doubted(self) -> Self {
        Self {
            doubtful: true,
            settled: false,
            ..self
        }
    }

    fn due(&self, timing: &Timing) -> Option<Instant> {
        if self.settled {
            None
        } else if self.unsure {
            Some(after(self.last, timing.settle))
        } else {
            let quiet = after(self.last, timing.open_quiet);
            Some(quiet.min(after(self.since, timing.open_longest)))
        }
    }

    fn is_due(&self, timing: &Timing, now: Instant) -> bool {
        self.due(timing).is_some_and(|due| due <= now)
    }

    /// Nobody has written to it for long enough.
    pub(crate) fn is_quiet(&self, timing: &Timing, now: Instant) -> bool {
        !self.unsure && after(self.last, timing.open_quiet) <= now
    }
}

/// A file being written, by its folder and name.
pub(crate) type OpenKey = (i32, Box<OsStr>);

/// Everything waiting.
#[derive(Debug, Default)]
pub(crate) struct Pending {
    /// Folders to look at with everything below them; the sync folder stands for everything.
    pub(crate) trees: HashSet<i32>,
    pub(crate) folders: HashMap<i32, Names>,
    names: usize,
    /// The first and the last change that waits.
    span: Option<(Instant, Instant)>,
    /// The files being written, by folder and name.
    pub(crate) open: HashMap<i32, HashMap<Box<OsStr>, Open>>,
    open_count: usize,
    /// When settled files were last let go to make room.
    made_room: Option<Instant>,
    /// When files were last written that `open` does not know, or may have been.
    unknown_open: Option<Instant>,
    root: i32,
}

impl Pending {
    pub(crate) fn with_root(root: i32) -> Self {
        Self {
            root,
            ..Self::default()
        }
    }

    pub(crate) fn everything(&self) -> bool {
        self.trees.contains(&self.root)
    }

    fn touch(&mut self, at: Instant) {
        self.span = Some(match self.span {
            Some((first, last)) => (first.min(at), last.max(at)),
            None => (at, at),
        });
    }

    /// A name changed.
    pub(crate) fn entry(&mut self, folder: i32, name: &OsStr, at: Instant) {
        self.touch(at);
        if self.everything() {
            return;
        }
        let names = self
            .folders
            .entry(folder)
            .or_insert_with(|| Names::These(HashSet::new()));
        if let Names::These(these) = names {
            if !these.contains(name) {
                these.insert(Box::from(name));
                self.names += 1;
            }
            if these.len() > MOST_NAMES {
                self.names -= these.len();
                *names = Names::All;
            }
        }
        self.bound();
    }

    /// A folder has to be looked at with everything below it.
    pub(crate) fn tree(&mut self, folder: i32, at: Instant) {
        self.touch(at);
        if !self.everything() {
            self.trees.insert(folder);
        }
        self.bound();
    }

    fn bound(&mut self) {
        if self.trees.contains(&self.root)
            || self.names + self.folders.len() + self.trees.len() > MOST_PLACES
        {
            self.trees = HashSet::from([self.root]);
            self.folders = HashMap::new();
            self.names = 0;
        }
    }

    /// A folder is no longer watched; what is to be said about it was said about the folder it
    /// was in.
    pub(crate) fn forget(&mut self, folder: i32) {
        self.trees.remove(&folder);
        if let Some(Names::These(these)) = self.folders.remove(&folder) {
            self.names -= these.len();
        }
        if let Some(files) = self.open.remove(&folder) {
            self.open_count -= files.len();
        }
    }

    /// A file was created (`unsure`) or written to.
    pub(crate) fn written(
        &mut self,
        folder: i32,
        name: &OsStr,
        unsure: bool,
        timing: &Timing,
        now: Instant,
    ) {
        if let Some(open) = self.open.get_mut(&folder).and_then(|f| f.get_mut(name)) {
            if open.settled {
                open.settled = false;
                open.since = now;
            }
            open.last = now;
            open.unsure &= unsure;
            open.doubtful = false;
            return;
        }
        if self.open_count >= MOST_OPEN {
            self.make_room(timing, now);
        }
        if self.open_count < MOST_OPEN {
            let open = Open {
                since: now,
                last: now,
                unsure,
                doubtful: false,
                settled: false,
                moved_in: None,
            };
            self.put_open(folder, name, open);
        } else {
            // Not followed: reported like any change, with the warning that some are open.
            self.open_unknown(now);
            self.entry(folder, name, now);
        }
    }

    /// Settled files hold nothing back any more; they make room for those that do.
    fn make_room(&mut self, timing: &Timing, now: Instant) {
        if self
            .made_room
            .is_some_and(|at| now < after(at, timing.settle))
        {
            return;
        }
        self.made_room = Some(now);
        self.open.retain(|_, files| {
            files.retain(|_, open| !open.settled);
            !files.is_empty()
        });
        self.open_count = self.open.values().map(HashMap::len).sum();
    }

    pub(crate) fn put_open(&mut self, folder: i32, name: &OsStr, open: Open) {
        let files = self.open.entry(folder).or_default();
        if files.insert(Box::from(name), open).is_none() {
            self.open_count += 1;
        }
    }

    #[cfg(test)]
    fn is_open(&self, folder: i32, name: &OsStr) -> bool {
        self.open
            .get(&folder)
            .is_some_and(|files| files.contains_key(name))
    }

    /// Whether this file is open and will be reported for that anyway. A settled one is not.
    pub(crate) fn is_due_later(&self, folder: i32, name: &OsStr) -> bool {
        self.open
            .get(&folder)
            .and_then(|files| files.get(name))
            .is_some_and(|open| !open.settled)
    }

    /// The file was closed, moved or deleted.
    pub(crate) fn closed(&mut self, folder: i32, name: &OsStr) -> Option<Open> {
        let files = self.open.get_mut(&folder)?;
        let open = files.remove(name)?;
        self.open_count -= 1;
        if files.is_empty() {
            self.open.remove(&folder);
        }
        Some(open)
    }

    /// Files may have been written until now that `open` does not know.
    pub(crate) fn open_unknown(&mut self, now: Instant) {
        self.unknown_open = Some(now);
    }

    /// Whether a file changed lately may be one of those. Once as much time went by as makes a
    /// known one quiet, they are quiet too.
    pub(crate) fn more_open(&self, timing: &Timing, now: Instant) -> bool {
        self.unknown_open
            .is_some_and(|at| now < after(at, timing.open_quiet))
    }

    /// Events were lost, among them perhaps that a file was closed.
    pub(crate) fn doubt_open(&mut self) {
        for open in self.open.values_mut().flat_map(HashMap::values_mut) {
            *open = open.doubted();
        }
    }

    /// When the places may be reported, if there are any. `walking`: folders are still being
    /// added, and a scan is best asked for once they all are watched.
    pub(crate) fn due(&self, timing: &Timing, walking: bool) -> Option<Instant> {
        let (first, last) = self.span?;
        Some(if walking {
            after(first, timing.walk_longest)
        } else {
            after(last, timing.settle).min(after(first, timing.longest))
        })
    }

    /// When the next open file is due.
    pub(crate) fn open_due(&self, timing: &Timing) -> Option<Instant> {
        self.open
            .values()
            .flat_map(HashMap::values)
            .filter_map(|open| open.due(timing))
            .min()
    }

    /// The open files that are due and may turn out not to be open at all.
    pub(crate) fn unsure_due(&self, timing: &Timing, now: Instant) -> Vec<OpenKey> {
        self.open
            .iter()
            .flat_map(|(folder, files)| files.iter().map(move |(name, open)| (folder, name, open)))
            .filter(|(_, _, open)| open.unsure && open.is_due(timing, now))
            .map(|(folder, name, _)| (*folder, name.clone()))
            .collect()
    }

    /// Takes the open files to report now. One still written to is due again later; a quiet one
    /// stays known, and is due again after the next write.
    pub(crate) fn take_open(&mut self, timing: &Timing, now: Instant) -> Vec<(OpenKey, Open)> {
        let mut taken = Vec::new();
        self.open.retain(|folder, files| {
            files.retain(|name, open| {
                if open.unsure || !open.is_due(timing, now) {
                    return true;
                }
                open.since = now;
                open.settled = open.is_quiet(timing, now);
                taken.push(((*folder, name.clone()), *open));
                !(open.settled && open.doubtful)
            });
            !files.is_empty()
        });
        self.open_count = self.open.values().map(HashMap::len).sum();
        taken
    }

    /// Takes a name out, to report it later.
    pub(crate) fn hold_back(&mut self, folder: i32, name: &OsStr) -> bool {
        let Some(Names::These(these)) = self.folders.get_mut(&folder) else {
            return false;
        };
        let held = these.remove(name);
        self.names -= usize::from(held);
        held
    }

    /// Takes the places. `keep_trees`: some folders in them are not watched yet, so they are
    /// asked for again.
    pub(crate) fn take(
        &mut self,
        keep_trees: bool,
        now: Instant,
    ) -> (HashSet<i32>, HashMap<i32, Names>) {
        self.names = 0;
        self.span = None;
        let trees = std::mem::take(&mut self.trees);
        if keep_trees && !trees.is_empty() {
            self.trees.clone_from(&trees);
            self.touch(now);
        }
        (trees, std::mem::take(&mut self.folders))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: i32 = 1;

    fn timing() -> Timing {
        Timing::default()
    }

    #[test]
    fn a_report_waits_for_quiet_but_not_forever() {
        let start = Instant::now();
        let mut pending = Pending::with_root(ROOT);
        assert_eq!(pending.due(&timing(), false), None);
        pending.entry(2, OsStr::new("a"), start);
        assert_eq!(pending.due(&timing(), false), Some(start + timing().settle));
        for tick in 0..100 {
            pending.entry(2, OsStr::new("a"), start + timing().settle * tick / 2);
        }
        assert_eq!(
            pending.due(&timing(), false),
            Some(start + timing().longest)
        );
        assert_eq!(
            pending.due(&timing(), true),
            Some(start + timing().walk_longest)
        );
    }

    #[test]
    fn places_are_bounded() {
        let now = Instant::now();
        let mut pending = Pending::with_root(ROOT);
        for n in 0..=MOST_NAMES {
            pending.entry(2, OsStr::new(&n.to_string()), now);
        }
        assert!(matches!(pending.folders[&2], Names::All));
        assert_eq!(pending.names, 0);
        for folder in 3..=i32::try_from(MOST_PLACES).unwrap() / 2 + 3 {
            pending.entry(folder, OsStr::new("a"), now);
        }
        assert!(pending.everything());
        assert!(pending.folders.is_empty());
        pending.entry(5, OsStr::new("a"), now);
        assert!(pending.folders.is_empty(), "everything already covers it");
    }

    #[test]
    fn a_file_written_for_long_is_named_again_and_again_and_then_only_known() {
        let start = Instant::now();
        let timing = timing();
        let mut pending = Pending::with_root(ROOT);
        let log = OsStr::new("log");
        pending.written(2, log, false, &timing, start);
        let later = start + timing.open_longest;
        pending.written(2, log, false, &timing, later);
        let early = later.checked_sub(timing.settle).unwrap();
        assert_eq!(pending.take_open(&timing, early).len(), 0);
        assert!(!pending.take_open(&timing, later)[0].1.settled);
        assert_eq!(pending.take_open(&timing, later).len(), 0, "named just now");
        let quiet = later + timing.open_quiet;
        assert!(pending.take_open(&timing, quiet)[0].1.settled);
        assert!(pending.is_open(2, log));
        assert_eq!(pending.open_due(&timing), None, "nothing to wake up for");

        let again = quiet + timing.retry;
        pending.written(2, log, false, &timing, again);
        assert_eq!(
            pending.open_due(&timing),
            Some(again + timing.open_quiet),
            "as if it was opened now"
        );
        pending.forget(2);
        assert!(!pending.is_open(2, log));
        assert_eq!(pending.open_count, 0);
    }

    #[test]
    fn open_files_are_bounded() {
        let now = Instant::now();
        let timing = timing();
        let mut pending = Pending::with_root(ROOT);
        let write = |pending: &mut Pending, n: usize, now| {
            pending.written(2, OsStr::new(&n.to_string()), false, &timing, now);
        };
        for n in 0..=MOST_OPEN {
            write(&mut pending, n, now);
        }
        assert_eq!(pending.open_count, MOST_OPEN);
        assert!(pending.more_open(&timing, now));
        assert!(
            pending.folders.contains_key(&2),
            "the one too many is a change like any"
        );

        // Files nobody ever closes (truncated by path) do not keep the room for ever.
        let quiet = now + timing.open_quiet;
        assert!(!pending.more_open(&timing, quiet));
        pending.take_open(&timing, quiet);
        assert_eq!(pending.open_count, MOST_OPEN);
        write(&mut pending, MOST_OPEN + 1, quiet);
        assert_eq!(pending.open_count, 1);
        assert!(!pending.more_open(&timing, quiet));
    }

    #[test]
    fn no_time_is_too_long() {
        let now = Instant::now();
        let endless = Timing {
            settle: Duration::MAX,
            longest: Duration::MAX,
            walk_longest: Duration::MAX,
            open_quiet: Duration::MAX,
            open_longest: Duration::MAX,
            timed_scan: Duration::MAX,
            retry: Duration::MAX,
        };
        let mut pending = Pending::with_root(ROOT);
        pending.written(2, OsStr::new("a"), false, &endless, now);
        pending.entry(2, OsStr::new("b"), now);
        assert!(pending.due(&endless, false) > Some(now));
        assert!(pending.due(&endless, true) > Some(now));
        assert!(pending.open_due(&endless) > Some(now));
    }
}
