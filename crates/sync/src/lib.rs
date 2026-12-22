//! my-drive's sync planner (ARCHITECTURE §6): pure code that compares the base, the remote tree
//! and the local tree, and gives a [`Plan`]. It reads and changes nothing itself.
//!
//! # How a plan is made
//!
//! 1. **Which items are one item** (`merge`): the base's items are found on the remote side by
//!    id, and here by identity (file system id, inode, birth time) or, for a file saved by
//!    renaming, by place; what is left on both sides at the same place becomes one item too.
//! 2. **What becomes of each**: each side is compared with the base, never with the other. A
//!    change wins over a deletion; two changes of one content keep both versions; a deletion needs
//!    proof; a folder goes only when everything in it goes.
//! 3. **Names** (`naming`): who gets a name both want, and what one side cannot hold.
//! 4. **Order** (`order`): steps that can run one by one, deletions last.
//!
//! The same input always gives the same plan, and two sides in step give an empty one.
//!
//! # Running a plan
//!
//! A step is done when its [`checks`](Step::checks) hold right before it, and does nothing when
//! one does not. **A plan is never resumed:** after a crash, or a step that did nothing, the next
//! plan is made from what is there. That works because every step can be cut short anywhere: what
//! was done but not recorded looks as if both sides had made the same change, which only needs
//! recording. Four things are written down *before* a step acts, for the same reason:
//! [`BaseUpdate::forget`], [`BaseUpdate::adopt`], the name an [`Interim`] renaming gives, and the
//! mark [`BaseItem::removing`] on everything a deletion takes away.

mod input;
mod merge;
mod names;
mod naming;
mod order;
mod plan;

#[cfg(feature = "fuzzing")]
pub mod simulation;

pub use input::{
    Base, BaseItem, Binding, Existence, Hash, Identity, InputError, Interim, Kind, Lately,
    LocalFacts, LocalHash, LocalItem, LocalKind, LocalRef, LocalTree, RemoteId, RemoteItem,
    RemoteKind, RemoteRef, RemoteTree, Scan, Side, Timestamp,
};
pub use names::NameRules;
pub use plan::{
    Action, Adopt, BaseUpdate, Check, Choice, Decision, Limits, LocalPath, Mode, Options, Plan,
    Question, Reason, RemoteFolder, Report, Resync, Step, StepId, Stop, StopReason, Why,
};

use input::{NONE, at};
use merge::{Fate, Merge};

/// Compares the three trees and says what to do now.
///
/// `remote` must come from a settled state of the provider's change feed, read after everything
/// earlier plans did there; `local` from one scan. Older ones cost only steps that find their
/// checks failing. `rules` are the ones `remote` was made with.
#[must_use]
pub fn plan(
    base: &Base,
    remote: &RemoteTree,
    local: &LocalTree,
    options: &Options,
    rules: &dyn NameRules,
) -> Plan {
    if !local.present {
        return Plan {
            stops: vec![Stop {
                side: Side::Remote,
                reason: StopReason::FolderMissing,
                files: Vec::new(),
                synced: files(&base.items),
            }],
            ..Plan::default()
        };
    }
    // Another folder at the path: nothing that was synced before says anything about it.
    let fresh_base = base.binding.local_root != local.item(0).facts.identity;
    let root = &remote.item(remote.root).id;
    let old_root = (!fresh_base && base.binding.remote_root != *root)
        .then(|| base.binding.remote_root.clone());
    let lately = if fresh_base {
        Lately::default()
    } else {
        base.lately
    };
    let mut merge = Merge::new(base, fresh_base, remote, local, options, rules);
    let (stops, withheld) = safety(&mut merge, lately);
    let names = naming::name(&mut merge);
    let ordered = if withheld {
        Vec::new()
    } else {
        let (ordered, stuck) = order::steps(&merge, &names);
        // While there are steps, one of them may still clear the way.
        if ordered.is_empty() && merge.questions.is_empty() {
            for node in stuck {
                merge.report_node(node, Reason::Blocked);
            }
        }
        ordered
    };
    let mut questions = merge.questions;
    questions.sort_unstable_by(|a, b| match (a, b) {
        (Question::Hash(a), Question::Hash(b)) => a.cmp(b),
        (Question::Exists(a), Question::Exists(b)) => a.cmp(b),
        (Question::Hash(_), _) => std::cmp::Ordering::Less,
        _ => std::cmp::Ordering::Greater,
    });
    questions.dedup();
    let mut reports = merge.reports;
    reports.sort_by_key(|report| (report.local, report.remote));
    reports.dedup();
    Plan {
        fresh_base,
        old_root,
        stops,
        questions,
        steps: ordered,
        reports,
    }
}

fn files(items: &[BaseItem]) -> usize {
    items.iter().filter(|item| item.kind == Kind::File).count()
}

/// The safety limits: the stops, and whether nothing may be done now. Deletions not proven yet and
/// those of the last hours count too, or a mass deletion in many parts would pass below the limits.
fn safety(merge: &mut Merge<'_>, lately: Lately) -> (Vec<Stop>, bool) {
    let synced = files(merge.base);
    // What there was before those deletions.
    let before = synced + lately.local + lately.remote;
    let empty = merge.remote.order.is_empty();
    let mut stops = Vec::new();
    let mut withheld = false;
    for side in [Side::Local, Side::Remote] {
        let mut asked = 0;
        let mut done = match side {
            Side::Local => lately.local,
            Side::Remote => lately.remote,
        };
        let mut pending: Vec<&RemoteId> = Vec::new();
        for (index, node) in (0..).zip(&merge.nodes) {
            // Deleted before a crash, and not recorded yet.
            done += usize::from(merge.was_deleted(index) == Some(side));
            if node.folder || node.base == NONE {
                continue;
            }
            let id = &merge.base[at(node.base)].id;
            let ask = side == Side::Local && node.doomed && node.fate == Fate::Frozen;
            let counts = ask || merge.deletes(node) == Some(side);
            let looks_empty = empty && side == Side::Local;
            if counts && (looks_empty || merge.choice(side, node.base) != Some(Choice::Delete)) {
                asked += usize::from(ask);
                pending.push(id);
            }
        }
        let reason = if side == Side::Local && empty && !pending.is_empty() {
            StopReason::LooksEmpty
        } else if !pending.is_empty() && merge.options.limits.exceeded(done + pending.len(), before)
        {
            StopReason::TooMany
        } else {
            continue;
        };
        withheld = true;
        // The user is asked only about what is certain; until then there are the questions.
        if reason == StopReason::LooksEmpty || asked == 0 {
            let mut files: Vec<RemoteId> = pending.into_iter().cloned().collect();
            files.sort_unstable();
            stops.push(Stop {
                side,
                reason,
                files,
                synced,
            });
        }
    }
    if stops
        .iter()
        .any(|stop| stop.reason == StopReason::LooksEmpty)
    {
        // Asking for every single item would not say more than asking for all of them again.
        merge
            .questions
            .retain(|question| matches!(question, Question::Hash(_)));
    }
    (stops, withheld)
}
