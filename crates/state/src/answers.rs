//! What the provider says of an item when it is asked for it by id: the only thing that settles
//! an absence it did not report itself (see [`ItemState`](crate::ItemState)).
//!
//! The daemon asks for each [`Question`] (Graph: `GET /drives/{drive-id}/items/{id}`) and records
//! the [`Answer`]s here:
//!
//! - **It is not there** (`404`): the item is [`Deleted`](crate::ItemState::Deleted), as if the
//!   change feed had said so. Nothing else means that: a `403`, a throttled request, a server
//!   error or no network is no answer, and the question stays. What was still there in it, as far
//!   as anyone knew, went with it or was moved out of it, so it becomes a question in turn
//!   ([`Answered::questions`]): read the questions again until there are none.
//! - **It is there**: it is written as the provider describes it, where it is now. When it is a
//!   folder, what is in it may have been left out as well, new items among it that nothing here
//!   knows; so the drive is listed in full ([`Relisting`]). Only once for each folder: one that
//!   the provider leaves out of every listing is asked about after each, and stays, but does not
//!   have the drive listed for ever.
//!
//! # Late answers
//!
//! An answer tells of the moment it was given, and the tree may be ahead of it by then: the item
//! asked about can have come back with a folder that was listed in between. So an answer is used
//! only as long as no sequence that listed anything has completed since the question was made
//! ([`Answered::outdated`] otherwise), and the item stays a question. For the questions to end,
//! the change feed waits while they are asked: read the questions, ask, record the answers, and
//! only then apply the next page.
//!
//! Record all of them in one call. Each call that finds a folder there after all has the drive
//! listed in full, once for the call: with one folder to a call that is one full listing each.

use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior};
use tracing::{info, warn};

use crate::{
    delta::{
        DriveRow, check, drive_row, mark_held, relisting, to_sql_size, write_present,
        write_unusable,
    },
    error::{Error, from_sqlite, is_constraint},
    ids::ItemId,
    model::{DeltaItem, ItemKind, Relisting},
    store::{DriveKey, Store},
    tree::Question,
};

/// What the provider said of an item it was asked for by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The provider proved that there is no such item: a `404` it has checked to be about the item
    /// and not the drive, and nothing else.
    NotFound,
    /// The item, as the provider describes it now. One it describes as deleted is gone.
    Item(DeltaItem),
}

/// What recording answers did ([`Store::record_answers`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Answered {
    /// Items that are gone, now by the provider's word.
    pub deleted: usize,
    /// Items that are there after all, the unusable ones included.
    pub present: usize,
    /// Items that were there in a folder that is gone by these answers, and are questions now.
    pub questions: usize,
    /// Answers not used, because a sequence of changes that listed something, or another answer,
    /// came since the question. The item is a question still, if nothing else settled it.
    pub outdated: usize,
    /// Items whose answer cannot be used: it describes another item, or breaks a rule of the
    /// tree. They stay questions, so nothing is done because of them.
    pub refused: Vec<ItemId>,
    /// Whether the drive has to be listed in full now: a folder is there after all.
    pub relisting: Relisting,
    /// The drive's tree revision afterwards.
    pub revision: u64,
}

/// What became of one answer.
enum Outcome {
    Deleted {
        /// How many items became questions with it.
        questions: usize,
    },
    /// Whether the drive has to be listed in full because of it.
    Present {
        relist: bool,
    },
    Outdated,
    Refused,
}

/// What is there below the item `?2`, which is gone, as far as anyone knew. The walk goes through
/// what is gone already, and `UNION` ends it on a loop.
pub(crate) const WENT_WITH: &str = "\
    WITH RECURSIVE below (item_id) AS ( \
      SELECT item_id FROM remote_item WHERE drive_key = ?1 AND item_id = ?2 \
      UNION \
      SELECT child.item_id FROM below \
          CROSS JOIN remote_item AS child INDEXED BY remote_item_children \
          ON child.drive_key = ?1 AND child.parent_id = below.item_id \
         AND child.state = 'present' \
      UNION \
      SELECT child.item_id FROM below \
          CROSS JOIN remote_item AS child INDEXED BY remote_item_gone_children \
          ON child.drive_key = ?1 AND child.parent_id = below.item_id \
         AND child.state <> 'present') \
    UPDATE remote_item SET state = 'with_folder' \
     WHERE drive_key = ?1 AND state = 'present' AND was_root = 0 \
       AND item_id IN (SELECT item_id FROM below)";

/// Takes one answer in.
fn record(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    row: &DriveRow,
    question: &Question,
    answer: &Answer,
) -> rusqlite::Result<Outcome> {
    if question.drive != drive || question.listed_in != row.listed_in {
        return Ok(Outcome::Outdated);
    }
    let id = question.id();
    // The generation went up when the last sequence completed.
    let completed = (row.generation - 1).max(1);
    let vouched: Option<bool> = transaction
        .prepare_cached(
            "SELECT vouched FROM remote_item WHERE drive_key = ?1 AND item_id = ?2 \
             AND seen_generation = ?3 AND (state IN ('with_folder', 'missing') \
              OR state = 'deleted' AND seen_generation < \
                 (SELECT doubted_before FROM drive WHERE drive_key = ?1))",
        )?
        .query_row((drive.0, id, question.seen), |row| row.get(0))
        .optional()?;
    let Some(vouched) = vouched else {
        return Ok(Outcome::Outdated);
    };
    let (kind, parent) = match answer {
        Answer::NotFound | Answer::Item(DeltaItem::Deleted(_)) => {
            if matches!(answer, Answer::Item(item) if item.id() != id) {
                return Ok(Outcome::Refused);
            }
            // As late as the last sequence, and no entry of the next one.
            transaction
                .prepare_cached(
                    "UPDATE remote_item SET state = 'deleted', seen_generation = ?3 \
                     WHERE drive_key = ?1 AND item_id = ?2",
                )?
                .execute((drive.0, id, completed))?;
            let questions = transaction
                .prepare_cached(WENT_WITH)?
                .execute((drive.0, id))?;
            return Ok(Outcome::Deleted { questions });
        }
        Answer::Item(item) if item.id() != id || check(std::slice::from_ref(item)).is_err() => {
            return Ok(Outcome::Refused);
        }
        // A second root: only a full enumeration can put one in the other's place.
        Answer::Item(DeltaItem::Present(entry)) if entry.kind == ItemKind::Root => {
            return Ok(Outcome::Refused);
        }
        Answer::Item(DeltaItem::Present(entry)) => {
            // `check` has refused a size that does not fit.
            let size = entry.size.and_then(|size| to_sql_size(size, id).ok());
            write_present(transaction, drive, completed, entry, size)?;
            (entry.kind, entry.parent.as_ref())
        }
        Answer::Item(DeltaItem::Unusable(item)) => {
            write_unusable(transaction, drive, completed, item)?;
            (ItemKind::Unusable(item.reason), None)
        }
    };
    // It did not come back in a sequence, which `before` is for.
    transaction
        .prepare_cached(
            "UPDATE remote_item SET vouched = 1, before = NULL \
             WHERE drive_key = ?1 AND item_id = ?2",
        )?
        .execute((drive.0, id))?;
    let may_be_a_folder = matches!(kind, ItemKind::Folder | ItemKind::Unusable(_));
    // It is in a folder that nobody listed, or that is gone: then that one is there as well.
    let in_unknown_folder = match parent {
        Some(parent) => !is_present(transaction, drive, parent)?,
        None => false,
    };
    Ok(Outcome::Present {
        relist: (may_be_a_folder || in_unknown_folder) && !vouched,
    })
}

fn is_present(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    id: &ItemId,
) -> rusqlite::Result<bool> {
    transaction
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM remote_item \
             WHERE drive_key = ?1 AND item_id = ?2 AND state = 'present')",
        )?
        .query_row((drive.0, id), |row| row.get(0))
}

impl Store {
    /// Records what the provider said of the items it was asked about, in one transaction (see
    /// the [module documentation](crate::Answer)). An answer that cannot be used is counted and
    /// does not stop the others.
    ///
    /// Give it the answers to all open questions at once, and apply no page of the change feed
    /// between asking and this: an answer from before a sequence that listed something is not
    /// used, and has to be asked for again.
    ///
    /// # Errors
    ///
    /// [`Error::NotSettled`]: a sequence of changes is being applied, or the drive is listed in
    /// full. Nothing is recorded, and waiting for its end does not help these answers: if it lists
    /// anything they are out of date. Ask again then. [`Error::UnknownDrive`],
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn record_answers(
        &mut self,
        drive: DriveKey,
        answers: &[(Question, Answer)],
    ) -> Result<Answered, Error> {
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let row = drive_row(&transaction, drive)
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        if !row.settled {
            return Err(Error::NotSettled);
        }
        let mut answered = Answered {
            revision: u64::try_from(row.revision).unwrap_or(0),
            ..Answered::default()
        };
        let mut relist = false;
        for (question, answer) in answers {
            match record(&transaction, drive, &row, question, answer) {
                Ok(Outcome::Deleted { questions }) => {
                    answered.deleted += 1;
                    answered.questions += questions;
                }
                Ok(Outcome::Present { relist: ask }) => {
                    answered.present += 1;
                    relist |= ask;
                }
                Ok(Outcome::Outdated) => answered.outdated += 1,
                Ok(Outcome::Refused) => answered.refused.push(question.id().clone()),
                // The statement that broke a rule wrote nothing; the others stand.
                Err(error) if is_constraint(&error) => {
                    answered.refused.push(question.id().clone());
                }
                Err(error) => return Err(fail(error)),
            }
        }
        for id in &answered.refused {
            warn!(%id, "the drive's answer about an item cannot be used");
        }
        if answered.deleted + answered.present == 0 {
            return Ok(answered);
        }
        mark_held(&transaction, drive).map_err(fail)?;
        let revision = row.revision.saturating_add(1);
        transaction
            .execute(
                "UPDATE drive SET revision = ?2 WHERE drive_key = ?1",
                (drive.0, revision),
            )
            .map_err(fail)?;
        if relist {
            let failures = row.failures.saturating_add(1);
            info!("something that was not listed is there; the drive is listed in full");
            transaction
                .execute(
                    "UPDATE drive SET delta_link = NULL, settled = 0, failures = ?2, \
                     generation = generation + 1 WHERE drive_key = ?1",
                    (drive.0, failures),
                )
                .map_err(fail)?;
            answered.relisting = relisting(failures);
        }
        transaction.commit().map_err(fail)?;
        answered.revision = u64::try_from(revision).unwrap_or(0);
        Ok(answered)
    }
}
