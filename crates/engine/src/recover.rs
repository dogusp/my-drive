//! What an interrupted download left, and the end every download comes to: its file under its
//! name, what was there put away, the base told, the journal's line closed. A crash anywhere in
//! that is taken up here in the next cycle, by the same code.

use std::path::PathBuf;

use my_drive_local::{
    AsExpected, Displaced, Error as DiskError, Name, Recovered, SyncRoot, Synced, Unexpected,
};
use my_drive_state::{BaseFacts, BaseKind, BaseUpdate, ItemId};

use crate::{
    convert,
    drive::Drive,
    journal::{Coming, Entry, Purpose},
    scan::Found,
    view::Done,
    worker::{Halt, Worker},
};

/// How many numbered names are tried for a copy.
const COPIES: u32 = 1000;

/// Where a download stands.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stands {
    /// Everything about it is done.
    Done,
    /// The temporary file is there and has no name yet.
    NotPlaced,
    /// It is nowhere to be found, or its folder is not: a scan has to look for it.
    Lost,
}

fn kept(id: &str) -> Result<ItemId, Halt> {
    ItemId::new(id).map_err(|error| Halt::Database(error.to_string()))
}

/// What the base gets of `coming`, for the file `here`.
pub(crate) fn update_of(coming: &Coming, here: &Synced) -> Result<BaseUpdate, Halt> {
    Ok(BaseUpdate {
        id: Some(kept(&coming.id)?),
        forget: coming.forget.as_deref().map(kept).transpose()?,
        replaces: coming.replaces.as_deref().map(kept).transpose()?,
        place: coming
            .place
            .as_ref()
            .map(|(parent, name)| Ok::<_, Halt>((kept(parent)?, name.clone())))
            .transpose()?,
        facts: Some(BaseFacts {
            kind: BaseKind::File,
            size: coming.size,
            hash: coming.hash.clone(),
            etag: coming.etag.clone(),
            ctag: coming.ctag.clone(),
            modified_ms: coming.modified_ms,
            local: convert::kept_file(here.state()),
            local_hash: Some(coming.local_hash.clone()),
        }),
        remove: Vec::new(),
        // The item is not gone: it has a newer version.
        deleted: None,
    })
}

impl<D: Drive> Worker<D> {
    /// Finishes, or keeps for going on with, every download the journal has.
    pub(crate) fn recover(&mut self, root: &mut SyncRoot) -> Result<(), Halt> {
        let entries = self.journal.temp_files(root.record().id)?;
        if entries.is_empty() {
            return Ok(());
        }
        self.begin(root)?;
        for entry in entries {
            self.recover_one(root, entry)?;
        }
        Ok(())
    }

    fn recover_one(&mut self, root: &SyncRoot, entry: Entry) -> Result<Stands, Halt> {
        let Some(record) = entry.record() else {
            // Only the name was written down: the file is empty, or was never made.
            let (Some(folder), Some(name)) = (entry.folder(), entry.temp_name()) else {
                self.journal.close(&entry)?;
                return Ok(Stands::Done);
            };
            return match root.discard_empty_temp(&folder, &name) {
                Ok(_) => {
                    self.journal.close(&entry)?;
                    Ok(Stands::Done)
                }
                Err(_) => Ok(Stands::Lost),
            };
        };
        let Some(target) = entry.target() else {
            self.journal.close(&entry)?;
            return Ok(Stands::Done);
        };
        let expected = entry.purpose.expected();
        match root.recover(&record, &target, expected.as_ref()) {
            Ok(Recovered::NotPlaced(_)) => {
                let item = entry.item.clone();
                if let Some(other) = self.partials.insert(item, entry) {
                    self.discard(root, &other)?;
                }
                Ok(Stands::NotPlaced)
            }
            Ok(stand) => self.finish(root, &entry, stand),
            Err(error) => {
                tracing::warn!(%error, "an interrupted download cannot be looked at now");
                Ok(Stands::Lost)
            }
        }
    }

    /// Goes on from where a rename or an exchange, done or cut short, left the file.
    pub(crate) fn finish(
        &mut self,
        root: &SyncRoot,
        entry: &Entry,
        stand: Recovered,
    ) -> Result<Stands, Halt> {
        let (new, previous) = match stand {
            Recovered::NotPlaced(_) => return Ok(Stands::NotPlaced),
            Recovered::NotFound => return Ok(Stands::Lost),
            Recovered::Placed(synced) => (Some(synced), None),
            Recovered::PlacedThenEdited(synced) => (synced, None),
            Recovered::Exchanged { new, previous } => {
                (new.map(|placed| placed.synced), Some(previous))
            }
        };
        let mut copy = None;
        if let Some(previous) = previous {
            match self.put_away(root, entry, &previous)? {
                Away::Trashed => {}
                Away::Kept(path) => copy = Some(path),
                // The line stays, and with it the way to the user's file.
                Away::Unknown => return Ok(Stands::Lost),
            }
        }
        if let (Some(synced), Some(coming)) = (new, &entry.coming) {
            crate::step("record a download").map_err(Halt::Database)?;
            let update = update_of(coming, &synced)?;
            self.record_base(&update)?;
            self.hashes.insert(
                synced.state().identity,
                (*synced.state(), coming.local_hash.clone()),
            );
        }
        self.journal.close(entry)?;
        let what = match (&entry.purpose, copy) {
            (Purpose::New, _) => Done::Downloaded,
            (_, Some(copy)) => Done::KeptBoth(copy),
            (_, None) => Done::Updated,
        };
        if let (Some(folder), Some(target)) = (entry.folder(), entry.target()) {
            self.did(what, folder.join(&target).as_path().to_owned());
        }
        Ok(Stands::Done)
    }

    /// The file that had the name: to the trash, or beside the new one.
    fn put_away(
        &mut self,
        root: &SyncRoot,
        entry: &Entry,
        previous: &Displaced,
    ) -> Result<Away, Halt> {
        let Some(target) = entry.target() else {
            return Ok(Away::Unknown);
        };
        let copy = match &entry.purpose {
            // Nothing had the name when the file was placed, so nothing was exchanged.
            Purpose::New => return Ok(Away::Unknown),
            Purpose::KeepBoth { copy, .. } => copy,
            Purpose::Replace { copy, .. } => {
                if previous.as_expected == AsExpected::Yes {
                    match root.trash_displaced(&self.settings.trash, previous, &target) {
                        Ok(_) => return Ok(Away::Trashed),
                        Err(DiskError::Changed(Unexpected::Gone)) => {
                            return Ok(Away::Unknown);
                        }
                        Err(error @ DiskError::Io { .. }) => {
                            tracing::warn!(%error, "a replaced file may not be in the trash");
                            let temp = previous.folder.join(previous.name.as_name());
                            if matches!(root.look(&temp), Ok(None)) {
                                return Ok(Away::Trashed);
                            }
                        }
                        Err(error) => {
                            tracing::info!(%error, "a replaced file is kept beside the new one");
                        }
                    }
                }
                copy
            }
        };
        for number in 1..=COPIES {
            let name = if number == 1 {
                copy.clone()
            } else {
                convert::numbered(copy, number)
            };
            let Ok(name) = Name::from_disk(&name) else {
                return Ok(Away::Unknown);
            };
            match root.keep_displaced(previous, &name) {
                Ok(_) => {
                    return Ok(Away::Kept(previous.folder.join(&name).as_path().to_owned()));
                }
                Err(DiskError::Occupied) => {}
                Err(DiskError::NoSpace) => return Err(Halt::DiskFull),
                Err(error) => {
                    tracing::warn!(%error, "a replaced file still has its temporary name");
                    return Ok(Away::Unknown);
                }
            }
        }
        Ok(Away::Unknown)
    }

    /// What a scan tells of the downloads that were lost; whether something was moved, so that the
    /// scan is out of date.
    pub(crate) fn recover_found(&mut self, root: &SyncRoot, found: &Found) -> Result<bool, Halt> {
        let entries = self.journal.temp_files(root.record().id)?;
        let lost: Vec<Entry> = entries
            .into_iter()
            .filter(|entry| {
                self.partials
                    .get(&entry.item)
                    .is_none_or(|partial| partial.temp_name() != entry.temp_name())
            })
            .collect();
        if lost.is_empty() {
            return Ok(false);
        }
        let there = found.temporaries();
        let mut moved = false;
        for mut entry in lost {
            let Some(name) = entry.temp_name() else {
                self.journal.close(&entry)?;
                continue;
            };
            match (there.get(&name), entry.record()) {
                (Some(folder), Some(record)) => {
                    // The user moved the folder it is in.
                    if let Ok(record) = root.found_temp(&record, folder) {
                        entry.take(&record);
                        self.journal.write(root.record().id, &entry)?;
                        moved |= self.recover_one(root, entry)? == Stands::Done;
                    }
                }
                (Some(folder), None) => {
                    entry.move_to(folder);
                    self.journal.write(root.record().id, &entry)?;
                    moved |= self.recover_one(root, entry)? == Stands::Done;
                }
                (None, Some(record)) if found.scanned.closes(&record) => {
                    self.journal.close(&entry)?;
                }
                (None, None) if found.is_whole() => self.journal.close(&entry)?,
                (None, _) => {}
            }
        }
        Ok(moved)
    }

    /// Removes the temporary file of `entry` and its line. What cannot be removed keeps its line.
    pub(crate) fn discard(&mut self, root: &SyncRoot, entry: &Entry) -> Result<(), Halt> {
        let removed = match (entry.record(), entry.folder(), entry.temp_name()) {
            (Some(record), _, _) => root.discard_temp(&record),
            (None, Some(folder), Some(name)) => root.discard_empty_temp(&folder, &name),
            _ => Ok(false),
        };
        match removed {
            Ok(_) => self.journal.close(entry)?,
            Err(error) => tracing::debug!(%error, "a temporary file is left for later"),
        }
        Ok(())
    }
}

/// Where what had the name went.
enum Away {
    Trashed,
    Kept(PathBuf),
    /// It still has the temporary name, wherever that is now.
    Unknown,
}
