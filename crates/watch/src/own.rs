//! Our own writes, told apart from the user's without ever hiding one.
//!
//! The engine says beforehand what a name will look like once it is done; the next report that
//! covers the name marks it as ours if the disk shows exactly that. Nothing is left out of a
//! report, and nothing is guessed from times or from who was faster.
//!
//! An announcement is good for one report, whatever its outcome. Were it kept, it could speak for
//! the user: a downloaded file put in the trash and taken back is the same file with the same
//! times, and yet the engine has seen it deleted in between.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io,
    ops::Bound,
    os::fd::{AsFd, BorrowedFd},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rustix::{fs::Statx, io::Errno};

use crate::{report::Depth, root};

/// How many announcements are kept; the oldest go first.
const MOST: usize = 10_000;
/// How long one is kept: longer than any report is put off.
const KEPT: Duration = Duration::from_secs(10 * 60);

/// What a file or folder is, without its name: what the engine's scan compares with its base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    inode: u64,
    born: Option<(i64, u32)>,
    /// Size and modification time, for everything but folders: those of a folder change with
    /// what is in it.
    content: Option<(u64, i64, u32)>,
}

impl Stamp {
    /// Reads the stamp of an open file or folder. For a download: of the temporary file, once it
    /// is complete and has its final modification time, **before** it is renamed into place;
    /// read afterwards, it could already hold a change of the user's.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn of(file: impl AsFd) -> io::Result<Self> {
        Ok(Self::from_stat(&root::stat(file.as_fd())?))
    }

    fn from_stat(stat: &Statx) -> Self {
        Self {
            inode: stat.stx_ino,
            born: root::born(stat),
            content: (!root::is_folder(stat)).then_some((
                stat.stx_size,
                stat.stx_mtime.tv_sec,
                stat.stx_mtime.tv_nsec,
            )),
        }
    }
}

/// What a name will be once an operation of ours is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    /// Nothing: moved away or put in the trash.
    Nothing,
    /// This file or folder.
    This(Stamp),
}

/// The announcements.
#[derive(Debug, Default)]
pub(crate) struct Own {
    /// By path: what is below a folder comes right after it.
    expected: BTreeMap<PathBuf, (Expected, u64)>,
    /// In the order they came, to let the oldest go; a number that is no longer in `expected`
    /// was spent, withdrawn or replaced.
    order: VecDeque<(PathBuf, u64, Instant)>,
    next: u64,
}

impl Own {
    pub(crate) fn announce(&mut self, path: PathBuf, expected: Expected, now: Instant) {
        self.expire(now);
        self.next += 1;
        self.order.push_back((path.clone(), self.next, now));
        self.expected.insert(path, (expected, self.next));
        while self.order.len() > MOST {
            self.drop_oldest();
        }
    }

    pub(crate) fn withdraw(&mut self, path: &Path) {
        self.expected.remove(path);
    }

    /// A report of everything: whatever was announced is part of it.
    pub(crate) fn spend_all(&mut self) {
        self.expected.clear();
        self.order.clear();
    }

    /// Spends every announcement these places cover, and gives those made for exactly one of
    /// them. The disk is looked at afterwards, by the caller, without holding this up.
    pub(crate) fn spend(
        &mut self,
        places: &[(PathBuf, Depth)],
        now: Instant,
    ) -> HashMap<PathBuf, Expected> {
        self.expire(now);
        let mut spent = HashMap::new();
        for (path, depth) in places {
            if self.expected.is_empty() {
                break;
            }
            let covered: Vec<PathBuf> = self
                .expected
                .range::<Path, _>((Bound::Included(&**path), Bound::Unbounded))
                .map(|(announced, _)| announced)
                .take_while(|announced| announced.starts_with(path))
                .filter(|announced| match depth {
                    Depth::Folder => announced.parent() == Some(path),
                    // Of a folder that went, what was in it went too.
                    Depth::Tree | Depth::Entry => true,
                })
                .cloned()
                .collect();
            for announced in covered {
                if let Some((expected, _)) = self.expected.remove(&announced)
                    && *depth == Depth::Entry
                    && announced == *path
                {
                    spent.insert(announced, expected);
                }
            }
        }
        spent
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.expected.len()
    }

    fn expire(&mut self, now: Instant) {
        while let Some((_, _, at)) = self.order.front() {
            if now.saturating_duration_since(*at) < KEPT {
                break;
            }
            self.drop_oldest();
        }
    }

    fn drop_oldest(&mut self) {
        if let Some((path, number, _)) = self.order.pop_front()
            && self
                .expected
                .get(&path)
                .is_some_and(|(_, last)| *last == number)
        {
            self.expected.remove(&path);
        }
    }
}

impl Expected {
    /// Whether `path` is now exactly as announced.
    pub(crate) fn is_at(&self, from: BorrowedFd<'_>, path: &Path) -> bool {
        match (self, root::look(from, path)) {
            (Self::Nothing, Err(Errno::NOENT)) => true,
            (Self::This(stamp), Ok(stat)) => Stamp::from_stat(&stat) == *stamp,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        io::Write,
        time::SystemTime,
    };

    use super::*;

    #[test]
    fn a_name_is_as_announced_only_while_nothing_about_it_differs() {
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        let doc = Path::new("doc");
        let temporary = dir.path().join("tmp");
        let mut file = File::create(&temporary).unwrap();
        file.write_all(b"remote").unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))
            .unwrap();
        let expected = Expected::This(Stamp::of(&file).unwrap());
        assert!(!expected.is_at(root.as_fd(), doc), "not there yet");
        fs::rename(&temporary, dir.path().join("doc")).unwrap();
        assert!(expected.is_at(root.as_fd(), doc));

        // The user writes the same number of bytes: only the time gives it away.
        fs::write(dir.path().join("doc"), b"edited").unwrap();
        assert!(!expected.is_at(root.as_fd(), doc));

        let nothing = Expected::Nothing;
        assert!(nothing.is_at(root.as_fd(), Path::new("gone")));
        std::os::unix::fs::symlink("nowhere", dir.path().join("gone")).unwrap();
        assert!(!nothing.is_at(root.as_fd(), Path::new("gone")));
    }

    #[test]
    fn a_report_spends_what_it_covers_and_nothing_else() {
        let now = Instant::now();
        let paths = ["a", "a/b", "a/b/c", "a b", "d"];
        let left = |depth: Depth| {
            let mut own = Own::default();
            for path in paths {
                own.announce(path.into(), Expected::Nothing, now);
            }
            let spent = own.spend(&[("a".into(), depth)], now);
            let marked = spent.contains_key(Path::new("a"));
            assert_eq!(spent.len(), usize::from(marked));
            let left: Vec<_> = own.expected.into_keys().collect();
            (marked, left)
        };
        let paths = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(left(Depth::Entry), (true, paths(&["a b", "d"])));
        assert_eq!(left(Depth::Tree), (false, paths(&["a b", "d"])));
        assert_eq!(
            left(Depth::Folder),
            (false, paths(&["a", "a/b/c", "a b", "d"]))
        );
    }

    #[test]
    fn announcements_are_bounded_and_run_out() {
        let now = Instant::now();
        let mut own = Own::default();
        for n in 0..=MOST {
            own.announce(format!("{n}").into(), Expected::Nothing, now);
        }
        assert_eq!(own.expected.len(), MOST);
        assert!(!own.expected.contains_key(Path::new("0")));
        own.withdraw(Path::new("1"));
        assert!(!own.expected.contains_key(Path::new("1")));
        assert_eq!(
            own.spend(&[("2".into(), Depth::Entry)], now + KEPT).len(),
            0
        );
        assert!(own.expected.is_empty() && own.order.is_empty());
    }

    #[test]
    fn an_old_announcement_running_out_leaves_a_newer_one_of_the_same_name() {
        let now = Instant::now();
        let mut own = Own::default();
        own.announce("a".into(), Expected::Nothing, now);
        own.announce("a".into(), Expected::Nothing, now + KEPT / 2);
        assert_eq!(
            own.spend(&[("a".into(), Depth::Entry)], now + KEPT).len(),
            1
        );
    }
}
