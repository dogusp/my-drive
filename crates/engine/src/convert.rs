//! The same things in the words of the three crates the engine joins: `my-drive-state` keeps them,
//! `my-drive-local` finds them on the disk, `my-drive-sync` compares them.

use std::{os::unix::ffi::OsStrExt as _, path::Path};

use my_drive_local as local;
use my_drive_onedrive as provider;
use my_drive_state as state;
use my_drive_sync as sync;

/// A local identity for the planner.
pub(crate) fn identity(identity: local::Identity) -> sync::Identity {
    sync::Identity {
        fs_id: identity.fs_id,
        inode: identity.inode,
        birth: identity.birth.map(time),
    }
}

fn time(time: local::Timestamp) -> sync::Timestamp {
    sync::Timestamp {
        sec: time.sec(),
        nsec: time.nsec(),
    }
}

/// A local identity for the database.
#[must_use]
pub fn kept_identity(identity: local::Identity) -> state::LocalIdentity {
    state::LocalIdentity {
        fs_id: identity.fs_id,
        inode: identity.inode,
        birth: identity.birth.map(kept_time),
    }
}

fn kept_time(time: local::Timestamp) -> state::Timestamp {
    state::Timestamp {
        sec: time.sec(),
        nsec: time.nsec(),
    }
}

/// A file as the planner compares it.
pub(crate) fn file_facts(file: &local::FileState) -> sync::LocalFacts {
    sync::LocalFacts {
        identity: identity(file.identity),
        size: file.size,
        mtime: time(file.mtime),
    }
}

/// A file as the database keeps it.
pub(crate) fn kept_file(file: &local::FileState) -> state::LocalState {
    state::LocalState {
        identity: kept_identity(file.identity),
        size: file.size,
        mtime: kept_time(file.mtime),
    }
}

/// A folder as the database keeps it: who it is counts, its time does not.
pub(crate) fn kept_folder(folder: local::Identity) -> state::LocalState {
    state::LocalState {
        identity: kept_identity(folder),
        size: 0,
        mtime: state::Timestamp { sec: 0, nsec: 0 },
    }
}

/// What the planner was told of a local item, as the database keeps it.
pub(crate) fn kept_facts(facts: &sync::LocalFacts) -> state::LocalState {
    let time = |time: sync::Timestamp| state::Timestamp {
        sec: time.sec,
        nsec: time.nsec,
    };
    state::LocalState {
        identity: state::LocalIdentity {
            fs_id: facts.identity.fs_id,
            inode: facts.identity.inode,
            birth: facts.identity.birth.map(time),
        },
        size: facts.size,
        mtime: time(facts.mtime),
    }
}

fn planned_identity(identity: &state::LocalIdentity) -> sync::Identity {
    sync::Identity {
        fs_id: identity.fs_id,
        inode: identity.inode,
        birth: identity.birth.map(planned_time),
    }
}

fn planned_time(time: state::Timestamp) -> sync::Timestamp {
    sync::Timestamp {
        sec: time.sec,
        nsec: time.nsec,
    }
}

fn side(side: state::Side) -> sync::Side {
    match side {
        state::Side::Local => sync::Side::Local,
        state::Side::Remote => sync::Side::Remote,
    }
}

/// An id for the planner.
pub(crate) fn remote_id(id: &state::ItemId) -> sync::RemoteId {
    sync::RemoteId::new(id.as_str())
}

fn text(text: Option<&String>) -> Option<Box<str>> {
    text.map(|text| text.as_str().into())
}

fn hash(hash: Option<&String>) -> Option<sync::Hash> {
    hash.map(|hash| sync::Hash::new(hash))
}

/// A base item for the planner.
pub(crate) fn base_item(item: &state::BaseItem) -> sync::BaseItem {
    sync::BaseItem {
        id: remote_id(&item.id),
        parent: remote_id(&item.parent),
        name: item.name.clone(),
        kind: match item.kind {
            state::BaseKind::Folder => sync::Kind::Folder,
            state::BaseKind::File => sync::Kind::File,
        },
        size: item.size,
        hash: hash(item.hash.as_ref()),
        etag: text(item.etag.as_ref()),
        ctag: text(item.ctag.as_ref()),
        local: sync::LocalFacts {
            identity: planned_identity(&item.local.identity),
            size: item.local.size,
            mtime: planned_time(item.local.mtime),
        },
        local_hash: hash(item.local_hash.as_ref()),
        interim: item.interim.as_ref().map(|interim| sync::Interim {
            side: side(interim.side),
            name: interim.name.clone(),
            identity: interim.identity.as_ref().map(planned_identity),
        }),
        removing: item.removing.map(side),
    }
}

/// A remote item for the planner, of which `existence` is known.
pub(crate) fn remote_item(
    item: &state::RemoteItem,
    existence: sync::Existence,
    excluded: bool,
) -> sync::RemoteItem {
    let is_file = item.kind == Some(state::ItemKind::File);
    sync::RemoteItem {
        id: remote_id(&item.id),
        parent: item.parent.as_ref().map(remote_id),
        name: item.name.clone().unwrap_or_default(),
        kind: match item.kind {
            Some(state::ItemKind::Folder | state::ItemKind::Root) => sync::RemoteKind::Folder,
            Some(state::ItemKind::File) => sync::RemoteKind::File,
            _ => sync::RemoteKind::Other,
        },
        size: item.size.filter(|_| is_file),
        hash: hash(item.hash.as_ref()).filter(|_| is_file),
        etag: text(item.etag.as_ref()),
        ctag: text(item.ctag.as_ref()),
        existence,
        excluded,
        skipped: false,
    }
}

/// What the drive says of a file's content, as a download asks for it.
pub(crate) fn version(item: &state::RemoteItem) -> provider::FileVersion {
    provider::FileVersion {
        size: item.size,
        hash: match item.hash.as_deref().map(provider::QuickXorHash::parse) {
            Some(Ok(hash)) => provider::FileHash::Known(hash),
            Some(Err(_)) => provider::FileHash::Malformed,
            None => provider::FileHash::Missing,
        },
        etag: item.etag.clone(),
        ctag: item.ctag.clone(),
    }
}

/// The drive's time of a file, for the local one.
pub(crate) fn modified(item: &state::RemoteItem) -> Option<local::Timestamp> {
    let millis = item.modified_ms?;
    let nsec = u32::try_from(millis.rem_euclid(1000)).ok()? * 1_000_000;
    local::Timestamp::new(millis.div_euclid(1000), nsec)
}

/// `path`, relative to the sync folder, as `my-drive-local` takes it; `None` when a part of it is
/// no name.
pub(crate) fn rel_path(path: &Path) -> Option<local::RelPath> {
    path.as_os_str()
        .as_bytes()
        .split(|byte| *byte == b'/')
        .filter(|part| !part.is_empty())
        .try_fold(local::RelPath::root(), |folder, part| {
            let name = local::Name::from_disk(std::ffi::OsStr::from_bytes(part)).ok()?;
            Some(folder.join(&name))
        })
}

/// What the database is to keep of a folder's marker.
#[must_use]
pub fn kept_mark(record: &my_drive_local::RootRecord) -> my_drive_state::RootMark {
    my_drive_state::RootMark {
        id: record.id.to_bytes(),
        disk: record.disk.map(my_drive_local::DiskId::to_bytes),
        round: record.round,
    }
}

/// What `crates/state` keeps of a root, as `crates/local` opens it.
pub(crate) fn root_record(root: &state::SyncRoot) -> local::RootRecord {
    let time = |time: state::Timestamp| local::Timestamp::new(time.sec, time.nsec);
    local::RootRecord {
        identity: local::Identity {
            fs_id: root.identity.fs_id,
            inode: root.identity.inode,
            birth: root.identity.birth.and_then(time),
        },
        id: local::RootId::from_bytes(root.mark.id),
        disk: root.mark.disk.map(local::DiskId::from_bytes),
        round: root.mark.round,
    }
}

/// The names both sides can hold.
pub(crate) struct Rules<'a> {
    /// The open root: how long its names may be, and what the system keeps at the top of a disk.
    pub(crate) root: &'a local::SyncRoot,
    /// Whether the drive is a `SharePoint` library, which forbids one more name at its top.
    pub(crate) is_library: bool,
}

impl sync::NameRules for Rules<'_> {
    fn fits_there(&self, name: &[u8], folder: bool, at_top: bool) -> bool {
        let what = if folder {
            provider::NameFor::Folder
        } else {
            provider::NameFor::File
        };
        if at_top && self.is_library {
            provider::check_name_at_library_root(name, what).is_ok()
        } else {
            provider::check_name(name, what).is_ok()
        }
    }

    fn fits_here(&self, name: &str, at_top: bool) -> bool {
        match self.root.new_name(&local::RelPath::root(), name) {
            Ok(_) => true,
            // Only the top of the folder has names of the system's; how long the path gets is
            // `Options::path_limit`'s.
            Err(local::NameProblem::System) => !at_top,
            Err(_) => false,
        }
    }

    fn clash_key(&self, name: &str) -> String {
        local::Name::from_disk(name)
            .ok()
            .and_then(|name| name.clash_key())
            .unwrap_or_else(|| name.to_owned())
    }
}

/// `name` with a number before its extension: what a copy is called when its name is taken too.
pub(crate) fn numbered(name: &str, number: u32) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= 17 && !name[dot..].contains(' ') => {
            name.split_at(dot)
        }
        _ => (name, ""),
    };
    let note = format!(" ({number})");
    let mut end = stem
        .len()
        .min(local::NAME_MAX.saturating_sub(note.len() + extension.len()));
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{note}{extension}", &stem[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_go_before_the_extension_and_the_name_still_fits() {
        assert_eq!(numbered("a (conflict).md", 2), "a (conflict) (2).md");
        assert_eq!(numbered(".bashrc", 3), ".bashrc (3)");
        let long = numbered(&format!("{}.txt", "字".repeat(83)), 12);
        assert!(long.len() <= local::NAME_MAX && long.ends_with(" (12).txt"));
    }

    #[test]
    fn paths_keep_their_bytes() {
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"a/\xff b/c"));
        assert_eq!(rel_path(odd).unwrap().as_path(), odd);
        assert!(rel_path(Path::new("a/../b")).is_none());
        assert!(rel_path(Path::new("")).unwrap().is_root());
    }
}
