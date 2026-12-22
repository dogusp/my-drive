//! Folders, renames and moves. None ever replaces anything.

use rustix::{
    fs::{Mode, OFlags},
    io::Errno,
};

use crate::{
    error::{During as _, Error, Unexpected},
    item::{Expected, FolderState, Item, Stat},
    name::{Name, RelPath},
    root::{SyncRoot, rename_new},
    steps::step,
    write::{refuse_ours, rename_error},
};

/// An item that has a new name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Moved {
    /// What it is now. A rename moves `ctime`.
    pub item: Item,
    /// Whether its content is still what was expected. If not, it was edited at the last moment,
    /// the edit went with it, and the next scan has to find it: this state is not a synced one.
    pub as_expected: bool,
}

impl SyncRoot {
    /// Creates the folder `name` in `folder`, with the permissions any new folder of the user's
    /// gets there.
    ///
    /// # Errors
    ///
    /// [`Error::Occupied`] when something has the name (after a crash it may be the folder itself:
    /// [`look`](Self::look)), [`Error::NotFound`], [`Error::Name`], [`Error::NoSpace`],
    /// [`Error::Denied`], [`Error::Io`].
    pub fn create_folder(&self, folder: &RelPath, name: &Name) -> Result<FolderState, Error> {
        refuse_ours(name)?;
        let dir = self.folder(folder)?;
        step("create a folder")?;
        rustix::fs::mkdirat(&dir, name.as_os_str(), Mode::from_raw_mode(0o777))
            .during("create a folder")?;
        self.sync_folder(&dir)?;
        let created = rustix::fs::openat(
            &dir,
            name.as_os_str(),
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .and_then(Stat::of)
        .during("read a folder")
        .map_err(Error::late)?;
        Ok(created.folder(self.fs_id()))
    }

    /// Renames or moves the file or folder `from`, when it is still `expected`, to `name` in
    /// `folder`. The base keeps the synced state it has of a file: a rename changes no content, and
    /// what is found here may hold an edit ([`Moved::as_expected`]).
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when `from` is another item (one that took its place in the last moment
    /// is put back) or a file changed since, [`Error::Occupied`] when something has the new name, [`Error::IntoItself`],
    /// [`Error::OtherFileSystem`], [`Error::NotFound`] when the new folder is gone,
    /// [`Error::Name`], [`Error::Denied`]: then nothing changed. After [`Error::Io`] the item may
    /// be at either place: [`look`](Self::look) at both.
    pub fn rename(
        &self,
        from: &RelPath,
        expected: &Expected,
        folder: &RelPath,
        name: &Name,
    ) -> Result<Moved, Error> {
        refuse_ours(name)?;
        let (old_folder, old_name) = from.split().ok_or(Error::Name)?;
        let old_dir = match self.folder(&old_folder) {
            Err(Error::NotFound) => return Err(Error::Changed(Unexpected::Gone)),
            dir => dir?,
        };
        let new_dir = self.folder(folder)?;
        expected.before(self.item_at(&old_dir, &old_name)?)?;
        step("rename an item")?;
        rename_new(&old_dir, &old_name, &new_dir, name.as_os_str()).map_err(
            |errno| match errno {
                Errno::NOENT => Error::Changed(Unexpected::Gone),
                Errno::INVAL if *folder == *from || folder.is_below(from) => Error::IntoItself,
                errno => rename_error("rename an item", errno),
            },
        )?;
        let moved = step("look at the renamed item")
            .and_then(|()| self.item_at(&new_dir, name))
            .and_then(|item| item.ok_or(Error::Changed(Unexpected::Gone)))
            .map_err(Error::late)?;
        if moved.identity() != expected.identity() {
            // Something else took the old name between the look and the rename.
            rename_new(&new_dir, name, &old_dir, old_name.as_os_str())
                .map_err(|errno| rename_error("put an item back", errno).late())?;
            self.sync_folder(&new_dir)?;
            self.sync_folder(&old_dir)?;
            return Err(Error::Changed(Unexpected::Other));
        }
        self.sync_folder(&new_dir)?;
        if old_folder != *folder {
            self.sync_folder(&old_dir)?;
        }
        Ok(Moved {
            item: moved,
            as_expected: expected.after(&moved),
        })
    }
}
