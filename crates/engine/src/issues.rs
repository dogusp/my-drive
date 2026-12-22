//! What does not sync, and why (DESIGN §10.6): grouped, and kept over restarts with the time each
//! began and is tried again.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use my_drive_local::RootId;
use my_drive_sync::Reason;
use serde::{Deserialize, Serialize};

use crate::journal::{Journal, JournalError, path_bytes};

/// The first pause before a file that failed by itself is tried again, and the longest.
const FIRST_RETRY: Duration = Duration::from_secs(60);
const LONGEST_RETRY: Duration = Duration::from_secs(60 * 60);
/// The same for a file the drive is not ready to give.
const FIRST_LATER: Duration = Duration::from_secs(60 * 60);
const LONGEST_LATER: Duration = Duration::from_secs(24 * 60 * 60);

/// Why something does not sync, in the order in which one is chosen when several are true.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Group {
    /// This computer cannot hold its name.
    RenameThere,
    /// Something that does not sync, or was changed here, is in its place.
    NameTakenHere,
    /// It, or its folder, cannot be read or written.
    Unreadable,
    /// What the drive sends is not what it lists, or it refuses to send it.
    NotAsListed,
    /// It could not be removed or replaced.
    StillHere,
    /// A program has it open.
    InUse,
    /// The drive is not ready to give it.
    TryLater,
    /// Of a Live Photo only the still picture is here.
    LivePhoto,
    /// The drive sends another content than it lists.
    AsServed,
    /// Shared folders and notebooks.
    NotSupported,
    /// The drive does not say where it belongs.
    NoPlace,
    /// Another disk begins there.
    OtherDisk,
}

impl Group {
    /// The group of what the planner reports; `None` for what only matters when something is
    /// uploaded.
    pub(crate) fn of(reason: Reason) -> Option<Self> {
        Some(match reason {
            Reason::RemoteName | Reason::SameName | Reason::PathTooLong => Self::RenameThere,
            Reason::TakenHere | Reason::Blocked => Self::NameTakenHere,
            Reason::Unreadable => Self::Unreadable,
            Reason::HoldsUnsynced => Self::StillHere,
            Reason::NotEntered => Self::OtherDisk,
            _ => return None,
        })
    }
}

/// Something that does not sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// Why.
    pub group: Group,
    /// Where it is, or would be, relative to the sync folder.
    #[serde(with = "path_bytes")]
    pub path: PathBuf,
    /// What exactly is wrong, when more is known: a plain sentence.
    pub detail: Option<String>,
    /// Since when, seconds since 1970.
    pub since: i64,
    /// When it is tried again by itself, seconds since 1970.
    pub retry_at: Option<i64>,
    /// How often it was tried.
    tries: u32,
    /// The version of the file it is about: another one is tried at once.
    version: Option<String>,
}

/// When something that failed is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retry {
    /// It is found again by every cycle, which costs nothing.
    Seen,
    /// In a minute, then ever more rarely.
    Soon,
    /// In an hour, then ever more rarely.
    Later,
    /// When the file changes on the drive.
    WhenChanged,
}

/// Who an issue is about.
pub(crate) fn key(id: Option<&str>, path: &Path) -> String {
    id.map_or_else(
        || format!("p{}", path.as_os_str().as_encoded_bytes().escape_ascii()),
        |id| format!("i{id}"),
    )
}

/// The issues of one root.
#[derive(Debug, Default)]
pub(crate) struct Issues {
    kept: BTreeMap<String, Issue>,
    /// Those the cycle under way has met.
    met: BTreeMap<String, Issue>,
    /// The user asked to try everything again: nothing waits until a whole cycle has.
    all_now: bool,
}

impl Issues {
    pub(crate) fn load(journal: &Journal, root: RootId) -> Result<Self, JournalError> {
        let mut issues = Self::default();
        for (key, issue) in journal.issues::<(String, Issue)>(root)? {
            issues.kept.insert(key, issue);
        }
        Ok(issues)
    }

    /// A cycle begins.
    pub(crate) fn begin(&mut self) {
        self.met.clear();
    }

    /// `key` has the problem `group`.
    #[allow(clippy::too_many_arguments, reason = "one row of a table")]
    pub(crate) fn meet(
        &mut self,
        key: String,
        group: Group,
        path: &Path,
        detail: Option<String>,
        version: Option<String>,
        retry: Retry,
        now: i64,
    ) {
        if self.met.get(&key).is_some_and(|met| met.group < group) {
            return;
        }
        let before = self
            .kept
            .get(&key)
            .filter(|kept| kept.group == group && kept.version == version);
        let tries = before.map_or(0, |kept| kept.tries).saturating_add(1);
        let pause = |first: Duration, longest: Duration| {
            let pause = first
                .saturating_mul(1_u32.checked_shl(tries - 1).unwrap_or(u32::MAX))
                .min(longest);
            Some(now.saturating_add(i64::try_from(pause.as_secs()).unwrap_or(i64::MAX)))
        };
        let issue = Issue {
            group,
            path: path.to_owned(),
            detail,
            since: before.map_or(now, |kept| kept.since),
            retry_at: match retry {
                Retry::Seen | Retry::WhenChanged => None,
                Retry::Soon => pause(FIRST_RETRY, LONGEST_RETRY),
                Retry::Later => pause(FIRST_LATER, LONGEST_LATER),
            },
            tries: if retry == Retry::Seen { 0 } else { tries },
            version,
        };
        self.met.insert(key, issue);
    }

    /// Whether what `key` is about failed before and is not to be tried yet, in this `version`. It
    /// is an issue still.
    pub(crate) fn defers(&mut self, key: &str, version: &str, now: i64) -> bool {
        let Some(kept) = self.kept.get(key) else {
            return false;
        };
        let waits = !self.all_now
            && kept.version.as_deref() == Some(version)
            && kept.retry_at.is_none_or(|retry_at| now < retry_at);
        if waits {
            self.met.insert(key.to_owned(), kept.clone());
        }
        waits
    }

    /// The cycle ends: when it was `whole`, what it did not meet is over.
    pub(crate) fn end(
        &mut self,
        whole: bool,
        journal: &mut Journal,
        root: RootId,
    ) -> Result<(), JournalError> {
        let met = std::mem::take(&mut self.met);
        let gone: Vec<String> = self
            .kept
            .keys()
            .filter(|key| whole && !met.contains_key(*key))
            .cloned()
            .collect();
        let changed: Vec<(String, (String, Issue))> = met
            .into_iter()
            .filter(|(key, issue)| self.kept.get(key) != Some(issue))
            .map(|(key, issue)| (key.clone(), (key, issue)))
            .collect();
        journal.change_issues(root, &changed, &gone)?;
        self.all_now &= !whole;
        for key in gone {
            self.kept.remove(&key);
        }
        for (key, (_, issue)) in changed {
            self.kept.insert(key, issue);
        }
        Ok(())
    }

    /// The user asks to try everything again now.
    pub(crate) fn retry_now(&mut self) {
        self.all_now = true;
    }

    /// Something changed in the sync folder: a file that was open may be closed.
    pub(crate) fn maybe_closed(&mut self) {
        for issue in self.kept.values_mut() {
            if issue.group == Group::InUse {
                issue.retry_at = Some(0);
            }
        }
    }

    /// When the next one is to be tried again.
    pub(crate) fn next_retry(&self) -> Option<i64> {
        self.kept.values().filter_map(|issue| issue.retry_at).min()
    }

    #[cfg(test)]
    pub(crate) fn has(&self, id: &str) -> bool {
        self.kept.contains_key(&format!("i{id}"))
    }

    #[cfg(test)]
    pub(crate) fn any(&self) -> bool {
        !self.kept.is_empty()
    }

    /// All of them, by group and path.
    pub(crate) fn list(&self) -> Vec<Issue> {
        let mut list: Vec<Issue> = self.kept.values().cloned().collect();
        list.sort_by(|a, b| (a.group, &a.path).cmp(&(b.group, &b.path)));
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal(dir: &tempfile::TempDir) -> Journal {
        Journal::open(&dir.path().join("journal.db")).unwrap()
    }

    fn meet(issues: &mut Issues, group: Group, version: &str, retry: Retry, now: i64) {
        issues.meet(
            "ix".to_owned(),
            group,
            Path::new("d/x"),
            None,
            Some(version.to_owned()),
            retry,
            now,
        );
    }

    #[test]
    fn an_issue_keeps_its_beginning_over_restarts_and_waits_longer_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let root = RootId::from_bytes([7; 16]);
        let mut file = journal(&dir);
        let mut issues = Issues::default();
        meet(&mut issues, Group::TryLater, "v1", Retry::Later, 1_000);
        issues.end(true, &mut file, root).unwrap();
        assert!(issues.defers("ix", "v1", 1_000 + 3_599));
        assert!(!issues.defers("ix", "v2", 1_001), "another version");

        drop(file);
        let mut file = journal(&dir);
        let mut issues = Issues::load(&file, root).unwrap();
        assert!(
            !issues.defers("ix", "v1", 1_000 + 3_600),
            "its time has come"
        );
        issues.begin();
        meet(&mut issues, Group::TryLater, "v1", Retry::Later, 5_000);
        issues.end(true, &mut file, root).unwrap();
        let listed = issues.list();
        assert_eq!(
            (listed[0].since, listed[0].retry_at),
            (1_000, Some(5_000 + 7_200))
        );
        for _ in 0..40 {
            meet(&mut issues, Group::TryLater, "v1", Retry::Later, 5_000);
            issues.end(true, &mut file, root).unwrap();
        }
        assert_eq!(issues.next_retry(), Some(5_000 + 24 * 3_600));
    }

    #[test]
    fn only_a_whole_cycle_ends_an_issue_and_the_first_group_wins() {
        let dir = tempfile::tempdir().unwrap();
        let root = RootId::from_bytes([7; 16]);
        let mut file = journal(&dir);
        let mut issues = Issues::default();
        meet(&mut issues, Group::InUse, "v", Retry::Soon, 1);
        meet(&mut issues, Group::Unreadable, "v", Retry::Soon, 1);
        meet(&mut issues, Group::AsServed, "v", Retry::Seen, 1);
        issues.end(true, &mut file, root).unwrap();
        assert_eq!(issues.list()[0].group, Group::Unreadable);
        issues.end(false, &mut file, root).unwrap();
        assert_eq!(issues.list().len(), 1);
        issues.end(true, &mut file, root).unwrap();
        assert_eq!(issues.list(), Vec::new());
        assert_eq!(Issues::load(&file, root).unwrap().list(), Vec::new());
    }

    #[test]
    fn until_changed_waits_for_ever_and_a_request_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = journal(&dir);
        let mut issues = Issues::default();
        meet(&mut issues, Group::NotAsListed, "v", Retry::WhenChanged, 1);
        issues
            .end(true, &mut file, RootId::from_bytes([1; 16]))
            .unwrap();
        assert!(issues.defers("ix", "v", i64::MAX));
        issues.retry_now();
        assert!(!issues.defers("ix", "v", 2));
    }
}
