//! The watched folders: only folders, never files, so the memory follows their number.
//!
//! A folder is known by its watch's number: the kernel never gives a number twice within one
//! instance (it counts up to 2³¹ before it starts again), and gives a folder already watched its
//! old number whatever its path is now.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    path::PathBuf,
};

/// No folder: watch numbers begin at 1.
const NONE: i32 = 0;

#[derive(Debug)]
struct Folder {
    parent: i32,
    name: Box<OsStr>,
    first_child: i32,
    next: i32,
    previous: i32,
    /// The walk that last listed it; 0 before the first.
    round: u32,
}

/// The tree of watched folders.
#[derive(Debug, Default)]
pub(crate) struct Folders {
    folders: HashMap<i32, Folder>,
    root: i32,
}

/// Moving a folder there would put it inside itself: what is known no longer holds.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Inconsistent;

impl Folders {
    /// Starts over with only the sync folder.
    pub(crate) fn with_root(watch: i32) -> Self {
        let mut folders = HashMap::new();
        folders.insert(
            watch,
            Folder {
                parent: NONE,
                name: Box::from(OsStr::new("")),
                first_child: NONE,
                next: NONE,
                previous: NONE,
                round: 0,
            },
        );
        Self {
            folders,
            root: watch,
        }
    }

    pub(crate) fn root(&self) -> i32 {
        self.root
    }

    pub(crate) fn len(&self) -> usize {
        self.folders.len()
    }

    pub(crate) fn contains(&self, watch: i32) -> bool {
        self.folders.contains_key(&watch)
    }

    /// Where a folder is: the folder it is in, and its name there. `None` for the sync folder.
    pub(crate) fn place(&self, watch: i32) -> Option<(i32, &OsStr)> {
        let folder = self.folders.get(&watch)?;
        (folder.parent != NONE).then_some((folder.parent, &*folder.name))
    }

    pub(crate) fn round(&self, watch: i32) -> Option<u32> {
        Some(self.folders.get(&watch)?.round)
    }

    pub(crate) fn set_round(&mut self, watch: i32, round: u32) {
        if let Some(folder) = self.folders.get_mut(&watch) {
            folder.round = round;
        }
    }

    /// The path relative to the sync folder.
    pub(crate) fn path(&self, watch: i32) -> Option<PathBuf> {
        let mut names = Vec::new();
        let mut at = self.folders.get(&watch)?;
        while at.parent != NONE {
            names.push(&*at.name);
            at = self.folders.get(&at.parent)?;
        }
        Some(names.into_iter().rev().collect())
    }

    /// Whether `watch` is `top` or below it.
    pub(crate) fn is_within(&self, mut watch: i32, top: i32) -> bool {
        while watch != top {
            match self.folders.get(&watch) {
                Some(folder) => watch = folder.parent,
                None => return false,
            }
        }
        true
    }

    /// The folder `name` in `parent`. Walks the siblings, so not for every event.
    pub(crate) fn child(&self, parent: i32, name: &OsStr) -> Option<i32> {
        let mut at = self.folders.get(&parent)?.first_child;
        while at != NONE {
            let folder = self.folders.get(&at)?;
            if &*folder.name == name {
                return Some(at);
            }
            at = folder.next;
        }
        None
    }

    /// The folders in `parent` with one of these names. For a while two can have the same: one
    /// that is gone, and the one after it.
    pub(crate) fn children_named(&self, parent: i32, names: &HashSet<Box<OsStr>>) -> Vec<i32> {
        let mut found = Vec::new();
        let mut at = self.folders.get(&parent).map_or(NONE, |f| f.first_child);
        while let Some(folder) = self.folders.get(&at) {
            if names.contains(&folder.name) {
                found.push(at);
            }
            at = folder.next;
        }
        found
    }

    /// Adds a folder that was not known.
    pub(crate) fn insert(&mut self, watch: i32, parent: i32, name: &OsStr) {
        self.folders.insert(
            watch,
            Folder {
                parent: NONE,
                name: Box::from(name),
                first_child: NONE,
                next: NONE,
                previous: NONE,
                round: 0,
            },
        );
        self.link(watch, parent);
    }

    /// Moves a known folder, with everything below it.
    pub(crate) fn relocate(
        &mut self,
        watch: i32,
        parent: i32,
        name: &OsStr,
    ) -> Result<(), Inconsistent> {
        if self.is_within(parent, watch) {
            return Err(Inconsistent);
        }
        self.unlink(watch);
        if let Some(folder) = self.folders.get_mut(&watch) {
            folder.name = Box::from(name);
        }
        self.link(watch, parent);
        Ok(())
    }

    /// Forgets a folder and everything below it, and says which watches that were.
    pub(crate) fn remove(&mut self, watch: i32) -> Vec<i32> {
        if !self.contains(watch) {
            return Vec::new();
        }
        self.unlink(watch);
        let mut removed = vec![watch];
        let mut next = 0;
        while let Some(at) = removed.get(next).copied() {
            next += 1;
            let mut child = self.folders.remove(&at).map_or(NONE, |f| f.first_child);
            while child != NONE {
                removed.push(child);
                child = self.folders.get(&child).map_or(NONE, |f| f.next);
            }
        }
        removed
    }

    /// The folders the walk `round` did not come across.
    pub(crate) fn not_in_round(&self, round: u32) -> Vec<i32> {
        self.folders
            .iter()
            .filter(|(_, folder)| folder.round != round)
            .map(|(watch, _)| *watch)
            .collect()
    }

    fn link(&mut self, watch: i32, parent: i32) {
        let Some(above) = self.folders.get_mut(&parent) else {
            debug_assert!(false, "the folder above is known");
            return;
        };
        let next = std::mem::replace(&mut above.first_child, watch);
        if let Some(sibling) = self.folders.get_mut(&next) {
            sibling.previous = watch;
        }
        if let Some(folder) = self.folders.get_mut(&watch) {
            folder.parent = parent;
            folder.next = next;
            folder.previous = NONE;
        }
    }

    fn unlink(&mut self, watch: i32) {
        let Some(folder) = self.folders.get_mut(&watch) else {
            return;
        };
        let (parent, previous, next) = (folder.parent, folder.previous, folder.next);
        folder.parent = NONE;
        folder.previous = NONE;
        folder.next = NONE;
        if let Some(sibling) = self.folders.get_mut(&next) {
            sibling.previous = previous;
        }
        if let Some(sibling) = self.folders.get_mut(&previous) {
            sibling.next = next;
        } else if let Some(above) = self.folders.get_mut(&parent) {
            above.first_child = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn sample() -> Folders {
        // 1 / { 2 a / { 4 c, 5 d }, 3 b }
        let mut folders = Folders::with_root(1);
        folders.insert(2, 1, OsStr::new("a"));
        folders.insert(3, 1, OsStr::new("b"));
        folders.insert(4, 2, OsStr::new("c"));
        folders.insert(5, 2, OsStr::new("d"));
        folders
    }

    #[test]
    fn paths_follow_a_move() {
        let mut folders = sample();
        assert_eq!(folders.path(1).as_deref(), Some(Path::new("")));
        assert_eq!(folders.path(5).as_deref(), Some(Path::new("a/d")));
        assert_eq!(folders.relocate(2, 3, OsStr::new("x")), Ok(()));
        assert_eq!(folders.path(5).as_deref(), Some(Path::new("b/x/d")));
        assert_eq!(folders.child(3, OsStr::new("x")), Some(2));
        assert_eq!(folders.child(1, OsStr::new("a")), None);
    }

    #[test]
    fn a_folder_never_ends_up_inside_itself() {
        let mut folders = sample();
        assert_eq!(folders.relocate(2, 4, OsStr::new("a")), Err(Inconsistent));
        assert_eq!(folders.relocate(2, 2, OsStr::new("a")), Err(Inconsistent));
        assert_eq!(folders.path(4).as_deref(), Some(Path::new("a/c")));
    }

    #[test]
    fn removing_takes_everything_below_and_nothing_else() {
        let mut folders = sample();
        let mut removed = folders.remove(2);
        removed.sort_unstable();
        assert_eq!(removed, [2, 4, 5]);
        assert_eq!(folders.len(), 2);
        assert_eq!(folders.child(1, OsStr::new("b")), Some(3));
        assert_eq!(folders.remove(2), Vec::<i32>::new());
    }
}
