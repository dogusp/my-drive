//! The first half of planning: which items of the three trees are one item, where each belongs,
//! and what becomes of it. No order and no steps yet: those are `naming` and `order`.

use std::{borrow::Cow, collections::HashMap};

use crate::{
    input::{
        Base, BaseItem, Existence, Identity, Kind, LocalHash, LocalItem, LocalKind, LocalRef,
        LocalTree, NONE, RemoteId, RemoteItem, RemoteKind, RemoteRef, RemoteTree, Scope, Side, at,
        index,
    },
    names::NameRules,
    plan::{Choice, Mode, Options, Question, Reason, Report, Resync},
};

/// The node of the sync folder itself.
pub(crate) const ROOT: u32 = 0;

/// What a side has of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// It never had it, as far as the base knows.
    Never,
    Present,
    /// It had it, and there is proof that it is gone.
    Gone,
    /// It may be gone; the provider has to be asked.
    Ask,
    /// Nothing may be concluded.
    Held,
}

/// What becomes of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Both sides should have it.
    Keep,
    DeleteLocal,
    DeleteRemote,
    /// Its folder is no longer synced: the local copy goes, the remote one stays.
    Evict,
    /// It stays here and takes no part any more.
    Leave,
    /// It is left alone on both sides, with its base.
    Frozen,
    /// Neither side has it.
    Forget,
    /// It became part of another node.
    Dead,
}

/// What a kept file's content needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Content {
    Nothing,
    Record,
    Update,
    Replace,
    KeepBoth,
}

/// Why a file's content cannot be compared yet.
enum Waits {
    /// It has to be hashed first.
    Hash,
    Unreadable,
    Open,
}

#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // Independent facts, each named.
pub(crate) struct Node<'a> {
    /// Its base, where one is still trusted.
    pub(crate) base: u32,
    /// A base whose id this node replaces once it is recorded.
    pub(crate) replaced: u32,
    pub(crate) remote: u32,
    pub(crate) local: u32,
    pub(crate) r: Seen,
    pub(crate) l: Seen,
    pub(crate) folder: bool,
    pub(crate) fate: Fate,
    /// Where it belongs: the folder's node, and the name in it.
    pub(crate) parent: u32,
    pub(crate) name: Cow<'a, [u8]>,
    /// The node of the folder its base has it in.
    pub(crate) home: u32,
    pub(crate) content: Content,
    /// The local content differs from the base, or may.
    edited_l: bool,
    edited_r: bool,
    moved_l: bool,
    moved_r: bool,
    /// A folder above it moved on the side that still has it, and is gone on the other.
    carried_l: bool,
    carried_r: bool,
    /// The file that was synced is still here under another name, while this one took its place.
    pub(crate) split: bool,
    /// It stays where it is on both sides, wherever it belongs.
    pub(crate) stay: bool,
    /// It cannot be made on this side.
    pub(crate) no_local: bool,
    pub(crate) no_remote: bool,
    /// It would go from this computer, once something still to be found out is certain.
    pub(crate) doomed: bool,
}

impl Node<'_> {
    pub(crate) fn has_local(&self) -> bool {
        self.l == Seen::Present
    }

    pub(crate) fn has_remote(&self) -> bool {
        self.r == Seen::Present
    }
}

/// The two sides brought together.
pub(crate) struct Merge<'a> {
    pub(crate) base: &'a [BaseItem],
    pub(crate) remote: &'a RemoteTree,
    pub(crate) local: &'a LocalTree,
    pub(crate) options: &'a Options,
    pub(crate) rules: &'a dyn NameRules,
    pub(crate) nodes: Vec<Node<'a>>,
    pub(crate) kids: Vec<Vec<u32>>,
    /// The live nodes that hang on the root, each after its folder.
    pub(crate) order: Vec<u32>,
    pub(crate) remote_node: Vec<u32>,
    pub(crate) local_node: Vec<u32>,
    /// Base items that take no part any more.
    pub(crate) dropped: Vec<u32>,
    pub(crate) questions: Vec<Question>,
    pub(crate) reports: Vec<Report>,
    /// Entries that never sync, by local index.
    pub(crate) local_out: Vec<bool>,
    /// Folders that hold something that does not sync, by index in their tree.
    local_extra: Vec<bool>,
    remote_extra: Vec<bool>,
    /// Remote folders that hold something of which nothing is certain.
    remote_unsure: Vec<bool>,
    /// By remote folder: what was in it, or still is, but is not certain to be gone.
    unsure_in: HashMap<u32, Vec<u32>>,
    /// By node: it is in a folder the user no longer syncs, on both sides or on neither any more.
    closed: Vec<bool>,
    /// By node: closed because somebody moved it there on the remote side.
    moved_in: Vec<bool>,
    decisions: HashMap<(Side, &'a RemoteId), Choice>,
}

/// The base as a tree, with what each item is on either side.
struct Links {
    /// The base index of the folder; `items.len()` for the root.
    parent: Vec<u32>,
    /// Every item, after its folder where that is known.
    order: Vec<u32>,
    remote: Vec<u32>,
    r: Vec<Seen>,
    local: Vec<u32>,
    l: Vec<Seen>,
    /// The base is no longer trusted: both sides count as new.
    dropped: Vec<bool>,
    /// Another file is at its place, and the one that was synced is still here elsewhere.
    split: Vec<bool>,
}

fn base_order(parent: &[u32]) -> Vec<u32> {
    let count = parent.len();
    let mut kids: Vec<Vec<u32>> = vec![Vec::new(); count + 1];
    let mut starts = vec![index(count)];
    for (item, folder) in parent.iter().enumerate() {
        if *folder == NONE {
            starts.push(index(item));
        } else {
            kids[at(*folder)].push(index(item));
        }
    }
    // What only a loop holds together comes last.
    starts.extend(0..index(count));
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count + 1];
    for start in starts {
        if std::mem::replace(&mut seen[at(start)], true) {
            continue;
        }
        let mut next = order.len();
        if at(start) == count {
            order.extend(&kids[count]);
            for kid in &kids[count] {
                seen[at(*kid)] = true;
            }
        } else {
            order.push(start);
        }
        while next < order.len() {
            let folder: u32 = order[next];
            next += 1;
            for kid in &kids[at(folder)] {
                if !std::mem::replace(&mut seen[at(*kid)], true) {
                    order.push(*kid);
                }
            }
        }
    }
    order
}

/// Whether the remote content is still what was synced. A missing hash proves nothing by itself;
/// then the provider's own tags of this same item decide, and without them it may have changed.
fn remote_edited(base: &BaseItem, remote: &RemoteItem) -> bool {
    if let (Some(before), Some(now)) = (base.size, remote.size)
        && before != now
    {
        return true;
    }
    if let (Some(before), Some(now)) = (&base.hash, &remote.hash) {
        return before != now;
    }
    if let (Some(before), Some(now)) = (&base.ctag, &remote.ctag) {
        return before != now;
    }
    match (&base.etag, &remote.etag) {
        (Some(before), Some(now)) => before != now,
        _ => true,
    }
}

/// Indices sorted by identity, and those with one identity.
struct ByIdentity {
    sorted: Vec<(Key, u32)>,
}

type Key = (u64, u64, Option<(i64, u32)>);

fn key(identity: &Identity) -> Key {
    (
        identity.fs_id,
        identity.inode,
        identity.birth.map(|birth| (birth.sec, birth.nsec)),
    )
}

impl ByIdentity {
    fn new<'i>(items: impl Iterator<Item = (u32, &'i Identity)>) -> Self {
        let mut sorted: Vec<_> = items
            .map(|(item, identity)| (key(identity), item))
            .collect();
        sorted.sort_unstable();
        Self { sorted }
    }

    fn of(&self, identity: &Identity) -> impl Iterator<Item = u32> + '_ {
        let wanted = key(identity);
        let start = self.sorted.partition_point(|(key, _)| *key < wanted);
        self.sorted[start..]
            .iter()
            .take_while(move |(key, _)| *key == wanted)
            .map(|(_, item)| *item)
    }
}

fn is_kind(entry: &LocalItem, kind: Kind) -> bool {
    match kind {
        Kind::Folder => entry.kind == LocalKind::Folder,
        Kind::File => entry.kind == LocalKind::File,
    }
}

impl Links {
    fn new(
        base: &[BaseItem],
        roots: [&RemoteId; 2],
        remote: &RemoteTree,
        local: &LocalTree,
        resync: Option<Resync>,
        rules: &dyn NameRules,
    ) -> Self {
        let count = base.len();
        let find = |id: &RemoteId| {
            if roots.contains(&id) {
                index(count)
            } else {
                base.binary_search_by(|item| item.id.cmp(id))
                    .map_or(NONE, index)
            }
        };
        let parent: Vec<u32> = base.iter().map(|item| find(&item.parent)).collect();
        let mut links = Self {
            order: base_order(&parent),
            parent,
            remote: vec![NONE; count],
            r: vec![Seen::Held; count],
            local: vec![NONE; count],
            l: vec![Seen::Held; count],
            dropped: vec![false; count],
            split: vec![false; count],
        };
        links.link_remote(base, remote, resync, rules);
        links.link_local(base, local);
        links
    }

    fn link_remote(
        &mut self,
        base: &[BaseItem],
        remote: &RemoteTree,
        resync: Option<Resync>,
        rules: &dyn NameRules,
    ) {
        let mut claimed = vec![false; remote.items.len()];
        for place in 0..self.order.len() {
            let item = at(self.order[place]);
            let known = &base[item];
            let found = remote.find(&known.id);
            let state = if found == NONE {
                Seen::Ask
            } else {
                let now = remote.item(found);
                match now.existence {
                    Existence::Present if !remote.reachable[at(found)] => Seen::Held,
                    Existence::Present => {
                        match (now.kind, known.kind) {
                            (RemoteKind::Other, _) => Seen::Held,
                            (RemoteKind::Folder, Kind::Folder) | (RemoteKind::File, Kind::File) => {
                                self.remote[item] = found;
                                // What a pattern skips leaves the base.
                                self.dropped[item] = remote.scope[at(found)] == Scope::Out;
                                Seen::Present
                            }
                            // Another thing under the same id.
                            _ => {
                                self.dropped[item] = true;
                                Seen::Held
                            }
                        }
                    }
                    Existence::Deleted | Existence::NotFound => Seen::Gone,
                    Existence::Unlisted => Seen::Ask,
                    Existence::Waiting => Seen::Held,
                }
            };
            self.r[item] = state;
            if !matches!(state, Seen::Gone | Seen::Ask) {
                continue;
            }
            // Its place may be taken by an item with a new id: a root whose id changed, or a
            // file replaced by deleting and creating it.
            let folder = match self.parent[item] {
                NONE => continue,
                folder if at(folder) == base.len() => remote.root,
                folder => self.remote[at(folder)],
            };
            let key = rules.clash_key(&known.name);
            let mut same = remote.named(folder, &key, rules).filter(|other| {
                let other_item = remote.item(*other);
                other_item.name == known.name
                    && remote.scope[at(*other)] != Scope::Out
                    && !claimed[at(*other)]
                    && base
                        .binary_search_by(|item| item.id.cmp(&other_item.id))
                        .is_err()
            });
            let (Some(other), None) = (same.next(), same.next()) else {
                continue;
            };
            let now = remote.item(other);
            let take = match (now.kind, known.kind) {
                (RemoteKind::Folder, Kind::Folder) => true,
                (RemoteKind::File, Kind::File) => {
                    let equal = known.hash.is_some()
                        && known.hash == now.hash
                        && !remote_edited(known, now);
                    if !equal && state == Seen::Gone && resync == Some(Resync::UploadDifferences) {
                        self.dropped[item] = true;
                    }
                    // What my-drive deleted there itself was not replaced by anybody.
                    equal || state == Seen::Gone && known.removing != Some(Side::Remote)
                }
                _ => false,
            };
            if take && !self.dropped[item] {
                claimed[at(other)] = true;
                self.remote[item] = other;
                self.r[item] = Seen::Present;
            }
        }
    }

    /// The entry at the place the base has for `item`, in the folder that is its folder now.
    fn at_place(&self, base: &[BaseItem], local: &LocalTree, item: usize) -> u32 {
        let folder = match self.parent[item] {
            NONE => return NONE,
            folder if at(folder) == base.len() => 0,
            folder => self.local[at(folder)],
        };
        if folder == NONE {
            return NONE;
        }
        let known = &base[item];
        if let Some(interim) = &known.interim
            && interim.side == Side::Local
        {
            let found = local.named(folder, interim.name.as_bytes());
            if found != NONE && interim.identity == Some(local.item(found).facts.identity) {
                return found;
            }
        }
        local.named(folder, known.name.as_bytes())
    }

    #[allow(
        clippy::too_many_lines,
        reason = "passes whose order matters, best read together"
    )]
    fn link_local(&mut self, base: &[BaseItem], local: &LocalTree) {
        let mut claimed = vec![false; local.items.len()];
        let entries = ByIdentity::new(
            (1..index(local.items.len())).map(|entry| (entry, &local.item(entry).facts.identity)),
        );
        let owners = ByIdentity::new(
            (0..index(base.len())).map(|item| (item, &base[at(item)].local.identity)),
        );
        let link = |links: &mut Self, claimed: &mut Vec<bool>, item: usize, entry: u32| {
            links.local[item] = entry;
            links.l[item] = Seen::Present;
            claimed[at(entry)] = true;
            // What a pattern skips leaves the base.
            links.dropped[item] |= local.skipped[at(entry)];
        };
        let order = std::mem::take(&mut self.order);
        let of_kind = |kind| {
            order
                .iter()
                .map(|item| at(*item))
                .filter(move |item| base[*item].kind == kind)
        };
        // Folders first, since the place of everything else depends on them. A folder is itself
        // wherever it is.
        for item in of_kind(Kind::Folder) {
            let identity = &base[item].local.identity;
            let place = self.at_place(base, local, item);
            let itself = entries
                .of(identity)
                .filter(|entry| identity.birth.is_some() || *entry == place)
                .find(|entry| is_kind(local.item(*entry), Kind::Folder) && !claimed[at(*entry)]);
            if let Some(entry) = itself {
                link(self, &mut claimed, item, entry);
            } else if place != NONE
                && base[item].removing != Some(Side::Local)
                && is_kind(local.item(place), Kind::Folder)
                && !claimed[at(place)]
                && !owned(&owners, local.item(place), |_| true)
                // Without birth times: another item with the same place that knows this very
                // folder. Two have one place while the drive's new name for one cannot be held.
                && !owners.of(&local.item(place).facts.identity).any(|owner| {
                    at(owner) != item
                        && base[at(owner)].parent == base[item].parent
                        && base[at(owner)].name == base[item].name
                })
            {
                link(self, &mut claimed, item, place);
            }
        }
        // A file at its own place, for the items the remote side has first: when one is gone there,
        // and the file is that of another which is not at its own place, it was moved here. Then
        // the first says nothing about it.
        let mut stale = vec![false; base.len()];
        let gone = |links: &Self, item: usize| matches!(links.r[item], Seen::Gone | Seen::Ask);
        let present = of_kind(Kind::File).filter(|item| !gone(self, *item));
        let present: Vec<usize> = present.collect();
        let others: Vec<usize> = of_kind(Kind::File)
            .filter(|item| gone(self, *item))
            .collect();
        for item in present.into_iter().chain(others) {
            let place = self.at_place(base, local, item);
            if place != NONE
                && !claimed[at(place)]
                && is_kind(local.item(place), Kind::File)
                && local.item(place).facts.identity == base[item].local.identity
                // An inode is used again where there are no birth times.
                && (base[item].removing != Some(Side::Local)
                    || local.item(place).facts == base[item].local)
            {
                let identity = &base[item].local.identity;
                stale[item] = gone(self, item)
                    && owners.of(identity).any(|owner| {
                        let owner = at(owner);
                        self.r[owner] == Seen::Present && self.local[owner] == NONE
                    });
                if !stale[item] {
                    link(self, &mut claimed, item, place);
                }
            }
        }
        // Another file at its place, that is not a synced file moved there: an editor's save by
        // renaming. An identity whose own path still has it is a hard link, no move. What is at
        // the place of a file my-drive took away is a new file.
        for item in of_kind(Kind::File) {
            if self.local[item] != NONE || stale[item] || base[item].removing == Some(Side::Local) {
                continue;
            }
            let place = self.at_place(base, local, item);
            if place != NONE
                && is_kind(local.item(place), Kind::File)
                && !claimed[at(place)]
                && !owned(&owners, local.item(place), |owner| {
                    self.local[at(owner)] == NONE
                        || local.item(self.local[at(owner)]).facts.identity
                            != base[at(owner)].local.identity
                })
            {
                self.split[item] =
                    !local.complete || entries.of(&base[item].local.identity).next().is_some();
                link(self, &mut claimed, item, place);
            }
        }
        // A file somewhere else was moved. Hard links have several names and items for one file:
        // the items whose own name is gone get the names nobody has, first those that know the
        // file as it is now.
        for exact in [true, false] {
            for item in of_kind(Kind::File) {
                let known = &base[item].local;
                if self.local[item] != NONE || stale[item] || known.identity.birth.is_none() {
                    continue;
                }
                let found = entries.of(&known.identity).find(|entry| {
                    let here = local.item(*entry);
                    is_kind(here, Kind::File)
                        && !claimed[at(*entry)]
                        && (!exact || here.facts == *known)
                });
                if let Some(entry) = found {
                    link(self, &mut claimed, item, entry);
                }
            }
        }
        for item in order.iter().map(|item| at(*item)) {
            if self.local[item] != NONE {
                continue;
            }
            if stale[item] {
                self.dropped[item] = true;
                continue;
            }
            let place = self.at_place(base, local, item);
            let folder = self.parent[item];
            // It is still here as something that does not sync, such as a folder too deep to be
            // read: that is no deletion, and nothing else can be said of it.
            let identity = &base[item].local.identity;
            let differs = |entry| !is_kind(local.item(entry), base[item].kind);
            let itself = if identity.birth.is_some() {
                entries.of(identity).find(|entry| differs(*entry))
            } else {
                let is_itself = place != NONE
                    && local.item(place).facts.identity == *identity
                    && local.item(place).kind == LocalKind::NotEntered;
                is_itself.then_some(place)
            };
            if let Some(entry) = itself {
                // What a pattern skips leaves the base, as anywhere else.
                self.dropped[item] = local.skipped[at(entry)];
                continue;
            }
            // Nor of what was in such a folder.
            if folder != NONE
                && at(folder) != base.len()
                && self.l[at(folder)] == Seen::Held
                && !self.dropped[at(folder)]
            {
                continue;
            }
            let hidden = folder != NONE
                && at(folder) != base.len()
                && self.dropped[at(folder)]
                && (self.local[at(folder)] == NONE || local.skipped[at(self.local[at(folder)])]);
            // Another item was synced with the very file or folder at this one's place, or without
            // birth times something of another kind has its number, so nothing tells what happened to
            // this one: that is no deletion either.
            let is_taken = |place: u32| {
                place != NONE
                    && (claimed[at(place)] || differs(place))
                    && local.item(place).facts.identity == *identity
            };
            // It may also have the name of a renaming that began when its file was another one.
            let interim = base[item].interim.as_ref();
            let interim = interim.filter(|interim| interim.side == Side::Local);
            let home = if folder == NONE {
                NONE
            } else if at(folder) == base.len() {
                0
            } else {
                self.local[at(folder)]
            };
            let for_now = interim
                .filter(|_| home != NONE)
                .map_or(NONE, |interim| local.named(home, interim.name.as_bytes()));
            let taken = is_taken(place)
                || is_taken(for_now)
                || base[item].kind == Kind::Folder
                    && identity.birth.is_some()
                    && entries.of(identity).next().is_some();
            // Without birth times a file is known by its place alone, which nobody knows once its
            // folder has left the base.
            let lost = folder == NONE && identity.birth.is_none();
            // And while nothing is certain about it, a file with its number elsewhere can become
            // that of another item. Both must not have it, or this one's end would be that file's.
            let elsewhere = identity.birth.is_none()
                && base[item].kind == Kind::File
                && self.r[item] != Seen::Present
                && !(local.complete && self.r[item] == Seen::Gone)
                && entries.of(identity).next().is_some();
            if taken
                || lost
                || elsewhere
                || hidden && self.l[at(folder)] != Seen::Gone
                || place != NONE
                    && (local.skipped[at(place)]
                        || !matches!(local.item(place).kind, LocalKind::File | LocalKind::Folder))
            {
                // Its place no longer syncs: that is no deletion.
                self.dropped[item] = true;
            } else if local.complete {
                self.l[item] = Seen::Gone;
            }
        }
        self.order = order;
    }
}

/// Whether `entry` is a synced file or folder that has been moved here: some base item for which
/// `counts` has its identity.
fn owned(owners: &ByIdentity, entry: &LocalItem, counts: impl Fn(u32) -> bool) -> bool {
    entry.facts.identity.birth.is_some() && owners.of(&entry.facts.identity).any(counts)
}

impl<'a> Merge<'a> {
    pub(crate) fn new(
        base: &'a Base,
        fresh: bool,
        remote: &'a RemoteTree,
        local: &'a LocalTree,
        options: &'a Options,
        rules: &'a dyn NameRules,
    ) -> Self {
        let items: &[BaseItem] = if fresh { &[] } else { &base.items };
        let roots = [&base.binding.remote_root, &remote.item(remote.root).id];
        let links = Links::new(items, roots, remote, local, options.resync, rules);
        let mut merge = Self {
            base: items,
            remote,
            local,
            options,
            rules,
            nodes: Vec::with_capacity(remote.items.len().max(local.items.len()) + 1),
            kids: Vec::new(),
            order: Vec::new(),
            remote_node: vec![NONE; remote.items.len()],
            local_node: vec![NONE; local.items.len()],
            dropped: Vec::new(),
            questions: Vec::new(),
            reports: Vec::new(),
            local_out: vec![false; local.items.len()],
            local_extra: vec![false; local.items.len()],
            remote_extra: vec![false; remote.items.len()],
            remote_unsure: vec![false; remote.items.len()],
            unsure_in: HashMap::new(),
            closed: Vec::new(),
            moved_in: Vec::new(),
            decisions: options
                .decisions
                .iter()
                .map(|decision| ((decision.side, &decision.id), decision.choice))
                .collect(),
        };
        let base_node = merge.make_nodes(&links);
        merge.place(&links, &base_node);
        merge.break_loops();
        merge.judge(&links, &base_node);
        drop(links);
        merge.join();
        merge.settle_folders();
        merge.compare_contents();
        merge
    }

    fn node(l: Seen, local: u32, r: Seen, remote: u32, folder: bool) -> Node<'a> {
        Node {
            base: NONE,
            replaced: NONE,
            remote,
            local,
            r,
            l,
            folder,
            fate: Fate::Keep,
            parent: ROOT,
            name: Cow::Borrowed(b""),
            home: NONE,
            content: Content::Nothing,
            edited_l: false,
            edited_r: false,
            moved_l: false,
            moved_r: false,
            carried_l: false,
            carried_r: false,
            split: false,
            stay: false,
            no_local: false,
            no_remote: false,
            doomed: false,
        }
    }

    fn report(&mut self, local: u32, remote: u32, reason: Reason) {
        self.reports.push(Report {
            local: (local != NONE).then_some(LocalRef(local)),
            remote: (remote != NONE).then_some(RemoteRef(remote)),
            reason,
        });
    }

    pub(crate) fn report_node(&mut self, node: u32, reason: Reason) {
        let Node { local, remote, .. } = self.nodes[at(node)];
        self.report(local, remote, reason);
    }

    /// One node for each item, whatever sides have it; the base's first. Returns each base
    /// item's node.
    fn make_nodes(&mut self, links: &Links) -> Vec<u32> {
        let mut base_node = vec![NONE; self.base.len()];
        self.nodes.push(Self::node(
            Seen::Present,
            0,
            Seen::Present,
            self.remote.root,
            true,
        ));
        self.local_node[0] = ROOT;
        self.remote_node[at(self.remote.root)] = ROOT;
        for item in 0..self.base.len() {
            if links.dropped[item] {
                self.dropped.push(index(item));
                continue;
            }
            let (local, remote) = (links.local[item], links.remote[item]);
            let made = index(self.nodes.len());
            base_node[item] = made;
            if local != NONE {
                self.local_node[at(local)] = made;
            }
            if remote != NONE {
                self.remote_node[at(remote)] = made;
            }
            let mut node = Self::node(
                links.l[item],
                local,
                links.r[item],
                remote,
                self.base[item].kind == Kind::Folder,
            );
            node.base = index(item);
            node.split = links.split[item];
            self.nodes.push(node);
        }
        self.close(links, &base_node);
        self.add_remote();
        self.add_local();
        self.closed.resize(self.nodes.len(), false);
        self.moved_in.resize(self.nodes.len(), false);
        base_node
    }

    /// Which items are in a folder the user no longer syncs. Here that is only what lies in such a
    /// folder on this computer as well: what the user moved out of it takes part like anything else,
    /// and so does what is in it. Everything here has a base, since nothing else of such a folder
    /// has a node.
    fn close(&mut self, links: &Links, base_node: &[u32]) {
        let (local, remote) = (self.local, self.remote);
        self.closed = vec![false; self.nodes.len()];
        self.moved_in = vec![false; self.nodes.len()];
        let home = |merge: &Self, node: u32| match links.parent[at(merge.nodes[at(node)].base)] {
            NONE => NONE,
            folder if at(folder) == merge.base.len() => ROOT,
            folder => base_node[at(folder)],
        };
        let is_excluded = |item: u32| item != NONE && remote.scope[at(item)] == Scope::Excluded;
        // Whether somebody moved it there into the excluded folder, from one that is synced.
        let moved_in = |merge: &Self, node: u32, home: u32| {
            home != NONE
                && merge.remote_parent(node) != home
                && !is_excluded(merge.nodes[at(home)].remote)
        };
        let mut inside = vec![(false, false); local.items.len()];
        for entry in 1..index(local.items.len()) {
            let above = inside[at(local.parent[at(entry)])];
            let node = self.local_node[at(entry)];
            inside[at(entry)] = above;
            if node == NONE || !is_excluded(self.nodes[at(node)].remote) {
                continue;
            }
            let home = home(self, node);
            let found = if remote.item(self.nodes[at(node)].remote).excluded {
                (true, false)
            } else if above.0 {
                above
            } else {
                let moved = moved_in(self, node, home);
                (moved || home == NONE, moved)
            };
            (self.closed[at(node)], self.moved_in[at(node)]) = found;
            if found.0 {
                inside[at(entry)] = found;
            }
        }
        for item in &remote.order {
            let node = self.remote_node[at(*item)];
            if node == NONE || !is_excluded(*item) || self.nodes[at(node)].local != NONE {
                continue;
            }
            let above = self.remote_parent(node);
            let moved = moved_in(self, node, home(self, node));
            let is_here = above != NONE && !self.closed[at(above)] && !moved;
            self.closed[at(node)] = remote.item(*item).excluded || !is_here;
            self.moved_in[at(node)] = !remote.item(*item).excluded
                && (moved || above != NONE && self.moved_in[at(above)]);
        }
    }

    fn add_remote(&mut self) {
        let remote = self.remote;
        let mut out = vec![false; remote.items.len()];
        for item in &remote.order {
            let folder = remote.parent[at(*item)];
            if self.remote_node[at(*item)] != NONE {
                if self.closed(self.remote_node[at(*item)]) {
                    self.remote_extra[at(folder)] = true;
                }
                continue;
            }
            let known = remote.item(*item);
            let bad = !self.rules.fits_here(&known.name, folder == remote.root);
            if out[at(folder)] || bad || remote.scope[at(*item)] != Scope::Synced {
                if bad && !out[at(folder)] && remote.scope[at(*item)] == Scope::Synced {
                    self.report(NONE, *item, Reason::RemoteName);
                }
                out[at(*item)] = true;
                self.remote_extra[at(folder)] = true;
                continue;
            }
            let made = index(self.nodes.len());
            self.remote_node[at(*item)] = made;
            self.nodes.push(Self::node(
                Seen::Never,
                NONE,
                Seen::Present,
                *item,
                known.kind == RemoteKind::Folder,
            ));
        }
        for item in 0..remote.items.len() {
            let folder = remote.parent[item];
            let unsure = match remote.items[item].existence {
                Existence::Present => !remote.reachable[item],
                Existence::Deleted | Existence::NotFound => false,
                Existence::Unlisted | Existence::Waiting => true,
            };
            if unsure && folder != NONE {
                self.remote_unsure[at(folder)] = true;
                self.unsure_in.entry(folder).or_default().push(index(item));
            }
        }
    }

    fn add_local(&mut self) {
        let local = self.local;
        for entry in 1..index(local.items.len()) {
            let known = local.item(entry);
            let folder = local.parent[at(entry)];
            if local.partial[at(entry)] && !local.skipped[at(entry)] {
                self.report(entry, NONE, Reason::Unreadable);
            }
            if self.local_node[at(entry)] != NONE {
                continue;
            }
            let reason = match known.kind {
                _ if self.local_out[at(folder)] || local.skipped[at(entry)] => None,
                LocalKind::Link => Some(Reason::Link),
                LocalKind::Special => Some(Reason::Special),
                LocalKind::NotEntered => Some(Reason::NotEntered),
                kind => {
                    (!self
                        .rules
                        .fits_there(&known.name, kind == LocalKind::Folder, folder == 0))
                    .then_some(Reason::LocalName)
                }
            };
            if reason.is_some() || self.local_out[at(folder)] || local.skipped[at(entry)] {
                if let Some(reason) = reason {
                    self.report(entry, NONE, reason);
                }
                self.local_out[at(entry)] = true;
                self.local_extra[at(folder)] = true;
                continue;
            }
            let made = index(self.nodes.len());
            self.local_node[at(entry)] = made;
            self.nodes.push(Self::node(
                Seen::Present,
                entry,
                Seen::Never,
                NONE,
                known.kind == LocalKind::Folder,
            ));
        }
        if local.partial[0] {
            self.report(0, NONE, Reason::Unreadable);
        }
    }

    /// Whether the user no longer syncs the folder this node is in, or this folder.
    pub(crate) fn closed(&self, node: u32) -> bool {
        self.closed.get(at(node)).is_some_and(|closed| *closed)
    }

    /// Whether it leaves this computer because it was moved, on the remote side, into a folder that
    /// is not synced: nobody chose that for this item.
    pub(crate) fn moved_in(&self, node: u32) -> bool {
        self.moved_in[at(node)]
    }

    /// The side a file goes from without anybody having chosen that for it.
    pub(crate) fn deletes(&self, node: &Node<'_>) -> Option<Side> {
        match node.fate {
            _ if node.folder => None,
            Fate::DeleteLocal => Some(Side::Local),
            Fate::Evict if self.moved_in[at(self.local_node[at(node.local)])] => Some(Side::Local),
            Fate::DeleteRemote => Some(Side::Remote),
            _ => None,
        }
    }

    /// The side my-drive deleted a file on before a crash, as far as it can be told, when the user
    /// was not asked about it.
    pub(crate) fn was_deleted(&self, node: u32) -> Option<Side> {
        let Node {
            base,
            replaced,
            local,
            remote,
            l,
            r,
            moved_l,
            ..
        } = self.nodes[at(node)];
        // What took its place may be one item with something new on the other side by now.
        let united = base == NONE;
        let base = if united { replaced } else { base };
        let known = self.base.get(at(base))?;
        let is_file = |entry| self.local.item(entry).facts.identity == known.local.identity;
        known.removing.filter(|side| {
            // Another hard link of the file may be left, which looks as if it had moved.
            let gone = match side {
                Side::Local => {
                    l != Seen::Present || moved_l || united && local != NONE && !is_file(local)
                }
                Side::Remote => {
                    let is_item = |item| self.remote.item(item).id == known.id;
                    r != Seen::Present || united && remote != NONE && !is_item(remote)
                }
            };
            gone && known.kind == Kind::File
                && (!self.closed(node) || self.moved_in(node))
                && self.choice(*side, base) != Some(Choice::Delete)
        })
    }

    /// What `folder` had on the remote side, by their index there, that may be gone or not.
    pub(crate) fn unsure_in(&self, folder: u32) -> &[u32] {
        self.unsure_in.get(&folder).map_or(&[], Vec::as_slice)
    }

    /// The node of the folder an item is in here, unless nothing in it syncs.
    pub(crate) fn local_parent(&self, node: u32) -> u32 {
        let local = self.nodes[at(node)].local;
        if local == NONE {
            NONE
        } else {
            self.local_node[at(self.local.parent[at(local)])]
        }
    }

    pub(crate) fn remote_parent(&self, node: u32) -> u32 {
        let remote = self.nodes[at(node)].remote;
        if remote == NONE {
            NONE
        } else {
            self.remote_node[at(self.remote.parent[at(remote)])]
        }
    }

    /// Where every item belongs: its folder and its name are two changes, each taken from the
    /// side that made it, and from the remote side when both did.
    #[allow(clippy::too_many_lines, reason = "one decision for name and folder")]
    fn place(&mut self, links: &Links, base_node: &[u32]) {
        for node in 1..index(self.nodes.len()) {
            let current = &self.nodes[at(node)];
            let (base, l, r) = (current.base, current.has_local(), current.has_remote());
            let (local, remote) = (self.local, self.remote);
            let here: &'a [u8] = if l {
                &local.item(current.local).name
            } else {
                b""
            };
            let there: &'a str = if r {
                &remote.item(current.remote).name
            } else {
                ""
            };
            let known: Option<&'a BaseItem> = (base != NONE).then(|| &self.base[at(base)]);
            let folder = match known {
                None => NONE,
                Some(_) => match links.parent[at(base)] {
                    NONE => NONE,
                    folder if at(folder) == self.base.len() => ROOT,
                    folder => base_node[at(folder)],
                },
            };
            let (from_l, from_r) = (self.local_parent(node), self.remote_parent(node));
            let interim = |side| {
                known
                    .and_then(|known| known.interim.as_ref())
                    .filter(|interim| interim.side == side)
                    .map(|interim| interim.name.as_str())
            };
            // Compared with the base; a name we gave for a moment is no change.
            let renamed_l = l
                && known.is_some_and(|known| {
                    here != known.name.as_bytes()
                        && interim(Side::Local).is_none_or(|name| here != name.as_bytes())
                });
            let renamed_r = r
                && known.is_some_and(|known| {
                    there != known.name && interim(Side::Remote) != Some(there)
                });
            let given = |name: &'a [u8], side: Side| match (known, interim(side)) {
                (Some(known), Some(interim)) if name == interim.as_bytes() => known.name.as_bytes(),
                _ => name,
            };
            let moved_l = l && known.is_some() && (renamed_l || from_l != folder);
            let moved_r = r && known.is_some() && (renamed_r || from_r != folder);
            let bad_l = renamed_l && !self.rules.fits_there(here, current.folder, from_l == ROOT);
            let bad_r = renamed_r && !self.rules.fits_here(there, from_r == ROOT);
            let mut stay = false;
            let mut reason = None;
            let (parent, name): (u32, &'a [u8]) = if l && r && !self.closed(node) {
                let name = if renamed_r && !bad_r {
                    there.as_bytes()
                } else if renamed_l && !bad_l {
                    here
                } else {
                    known.map_or(here, |known| known.name.as_bytes())
                };
                // A name one side cannot hold stays where it is until somebody changes it.
                if bad_r {
                    (stay, reason) = (true, Some(Reason::RemoteName));
                } else if bad_l && !renamed_r {
                    (stay, reason) = (true, Some(Reason::LocalName));
                }
                let usable_l = from_l != NONE && !self.closed(from_l);
                let moved_out = self.remote.scope[at(current.remote)] == Scope::Excluded;
                let parent = match (usable_l, from_r != NONE) {
                    // The user moved it out of a folder that is no longer synced.
                    (true, _) if moved_out => from_l,
                    (true, true) if from_r != folder => from_r,
                    (true, true) => from_l,
                    (true, false) => {
                        stay = true;
                        from_l
                    }
                    // Somebody moved it out there.
                    (false, true) if from_l != NONE && from_r != folder => from_r,
                    (false, there) => {
                        stay = true;
                        if from_l != NONE {
                            reason = Some(Reason::InExcluded);
                        }
                        if there { from_r } else { ROOT }
                    }
                };
                (parent, name)
            } else if l {
                stay = from_l == NONE;
                let name = given(here, Side::Local);
                if bad_l {
                    (stay, reason) = (true, Some(Reason::LocalName));
                }
                (if stay && from_l == NONE { ROOT } else { from_l }, name)
            } else if r {
                stay = from_r == NONE;
                let name = given(there.as_bytes(), Side::Remote);
                if bad_r {
                    (stay, reason) = (true, Some(Reason::RemoteName));
                }
                (if from_r == NONE { ROOT } else { from_r }, name)
            } else {
                let above = if folder == NONE { ROOT } else { folder };
                (above, known.map_or(b"", |known| known.name.as_bytes()))
            };
            // A name that was fine in one folder may not be at the top.
            if !stay {
                let there = r && (from_r, there.as_bytes()) != (parent, name) || !r && moved_l;
                let here = l && (from_l, here) != (parent, name) || !l && moved_r;
                let top = parent == ROOT;
                if there && !self.rules.fits_there(name, current.folder, top) {
                    (stay, reason) = (true, Some(Reason::LocalName));
                } else if here
                    && std::str::from_utf8(name).is_ok_and(|name| !self.rules.fits_here(name, top))
                {
                    (stay, reason) = (true, Some(Reason::RemoteName));
                }
            }
            let current = &mut self.nodes[at(node)];
            current.parent = parent;
            current.name = Cow::Borrowed(name);
            current.home = folder;
            current.moved_l = moved_l;
            current.moved_r = moved_r;
            current.stay = stay;
            if let Some(reason) = reason {
                self.report_node(node, reason);
            }
        }
    }

    /// Two folders moved into each other, one on each side, would hang on nothing: there the
    /// remote moves win, whose tree has no loops.
    fn break_loops(&mut self) {
        // 0: not seen, 1: on the way, 2: reaches the root.
        let mut state = vec![0_u8; self.nodes.len()];
        state[at(ROOT)] = 2;
        let mut way = Vec::new();
        for start in 1..index(self.nodes.len()) {
            loop {
                let mut node = start;
                while state[at(node)] == 0 {
                    state[at(node)] = 1;
                    way.push(node);
                    node = self.nodes[at(node)].parent;
                }
                if state[at(node)] == 2 {
                    for passed in way.drain(..) {
                        state[at(passed)] = 2;
                    }
                    break;
                }
                // A loop, from `node` round to itself.
                let begin = way.iter().position(|passed| *passed == node).unwrap_or(0);
                let turned = way[begin..]
                    .iter()
                    .copied()
                    .filter(|node| {
                        let there = self.remote_parent(*node);
                        there != NONE && there != self.nodes[at(*node)].parent
                    })
                    .min();
                if let Some(turned) = turned {
                    self.nodes[at(turned)].parent = self.remote_parent(turned);
                } else {
                    // Each side alone is a tree, so this does not happen; if it did, the item
                    // would stay where it is.
                    self.nodes[at(node)].parent = ROOT;
                    self.nodes[at(node)].stay = true;
                }
                for passed in way.drain(..) {
                    state[at(passed)] = 0;
                }
            }
        }
    }

    pub(crate) fn choice(&self, side: Side, base: u32) -> Option<Choice> {
        self.decisions
            .get(&(side, &self.base[at(base)].id))
            .copied()
    }

    /// Whether the content here differs from the base; `None` when only its hash can tell.
    fn local_edited(&self, node: &Node<'_>) -> Option<bool> {
        let known = &self.base[at(node.base)];
        let entry = self.local.item(node.local);
        match (&entry.hash, &known.local_hash) {
            (LocalHash::Known(now), Some(before)) => Some(now != before),
            _ if entry.facts == known.local => Some(false),
            (LocalHash::Unknown, Some(_)) if entry.facts.size == known.local.size => None,
            _ => Some(true),
        }
    }

    /// What becomes of every item with a base, from what each side did to it. A change of
    /// content, name or folder wins over a deletion.
    fn judge(&mut self, links: &Links, base_node: &[u32]) {
        for item in &links.order {
            let node = base_node[at(*item)];
            if node == NONE {
                continue;
            }
            let mut current = self.nodes[at(node)].clone();
            let folder = links.parent[at(*item)];
            if folder != NONE
                && at(folder) != self.base.len()
                && let Some(above) = self.nodes.get(at(base_node[at(folder)]))
            {
                current.carried_l = above.r == Seen::Gone && (above.moved_l || above.carried_l);
                current.carried_r = above.l == Seen::Gone && (above.moved_r || above.carried_r);
            }
            let mut unsure = false;
            if !current.folder && current.has_local() {
                let edited = self.local_edited(&current);
                (current.edited_l, unsure) = (edited.unwrap_or(true), edited.is_none());
            }
            if !current.folder && current.has_remote() {
                current.edited_r =
                    remote_edited(&self.base[at(*item)], self.remote.item(current.remote));
            }
            current.fate = if self.brought_back(*item, &mut current) {
                Fate::Keep
            } else if self.closed(node) {
                self.evict(node, &mut current, unsure)
            } else if self.options.mode == Mode::DownloadOnly
                && current.has_remote()
                && self.remote.scope[at(current.remote)] == Scope::Excluded
            {
                // Moved out of a folder that is no longer synced: the drive cannot follow, and what
                // happens there no longer concerns this computer.
                if current.has_local() && self.local_parent(node) != current.home {
                    self.report_node(node, Reason::InExcluded);
                }
                Fate::Frozen
            } else {
                self.fate(*item, &mut current, unsure)
            };
            self.nodes[at(node)] = current;
        }
    }

    /// Whether an item that is absent on one side is kept: the user chose so, or it was my-drive
    /// that deleted it there and it is back on the other. Its base is forgotten at once: from then on
    /// it is new, and nothing can take it for deleted again.
    fn brought_back(&mut self, base: u32, node: &mut Node<'_>) -> bool {
        let side = match (node.l, node.r) {
            (Seen::Present, Seen::Gone | Seen::Ask) => Side::Local,
            (Seen::Gone, Seen::Present) => Side::Remote,
            _ => return false,
        };
        let removing = self.base[at(base)].removing;
        let ours = removing.is_some_and(|there| there != side)
            && (node.l, node.r) != (Seen::Present, Seen::Ask);
        if !ours && self.choice(side, base) != Some(Choice::BringBack) {
            return false;
        }
        match side {
            Side::Local => node.r = Seen::Never,
            Side::Remote => node.l = Seen::Never,
        }
        node.base = NONE;
        self.dropped.push(base);
        true
    }

    fn fate(&mut self, base: u32, node: &mut Node<'_>, unsure: bool) -> Fate {
        let upload = self.options.resync == Some(Resync::UploadDifferences);
        match (node.l, node.r) {
            (Seen::Present | Seen::Gone, Seen::Ask) => {
                node.doomed = node.has_local();
                self.questions
                    .push(Question::Exists(self.base[at(base)].id.clone()));
                Fate::Frozen
            }
            (Seen::Present, Seen::Gone) => {
                let listed = self.remote.find(&self.base[at(base)].id);
                let concluded =
                    listed == NONE || self.remote.item(listed).existence != Existence::Deleted;
                if node.moved_l || node.carried_l || upload && concluded {
                    Fate::Keep
                } else if unsure {
                    self.questions.push(Question::Hash(LocalRef(node.local)));
                    node.doomed = true;
                    Fate::Frozen
                } else if node.edited_l {
                    Fate::Keep
                } else {
                    Fate::DeleteLocal
                }
            }
            (Seen::Gone, Seen::Present) => {
                if node.edited_r || node.moved_r || node.carried_r {
                    Fate::Keep
                } else {
                    Fate::DeleteRemote
                }
            }
            (Seen::Gone, Seen::Gone) => Fate::Forget,
            (Seen::Held, _) | (_, Seen::Held) => Fate::Frozen,
            _ => Fate::Keep,
        }
    }

    /// An item in a folder the user no longer syncs: its local copy goes when the remote side has
    /// the same content; what was not uploaded is uploaded first; the rest stays.
    fn evict(&mut self, index: u32, node: &mut Node<'_>, unsure: bool) -> Fate {
        match node.l {
            Seen::Gone => return Fate::Forget,
            Seen::Present => {}
            _ => return Fate::Frozen,
        }
        node.stay = true;
        if node.folder {
            return Fate::Evict;
        }
        if self.moved_in(index) && self.choice(Side::Local, node.base) == Some(Choice::BringBack) {
            // It stays where it is, as a new file.
            return Fate::Leave;
        }
        let there = self.remote.item(node.remote).hash.as_ref();
        let same = match &self.local.item(node.local).hash {
            LocalHash::Known(here) => there == Some(here),
            _ => {
                !node.edited_l
                    && !node.edited_r
                    && there.is_some()
                    && !self.base[at(node.base)].served_otherwise()
            }
        };
        if same {
            Fate::Evict
        } else if unsure && there.is_some() {
            self.questions.push(Question::Hash(LocalRef(node.local)));
            node.doomed = self.moved_in(index);
            Fate::Frozen
        } else if node.edited_l
            && !node.edited_r
            && !self.base[at(node.base)].served_otherwise()
            && self.options.mode == Mode::TwoWay
            && !matches!(
                self.local.item(node.local).hash,
                LocalHash::Unreadable | LocalHash::Open
            )
        {
            node.content = Content::Update;
            Fate::Frozen
        } else if node.edited_l && self.local.item(node.local).hash == LocalHash::Open {
            Fate::Frozen
        } else {
            self.report_node(index, Reason::InExcluded);
            Fate::Leave
        }
    }

    /// Whether an item is only here and wanted on the other side, or the other way round.
    fn half(&self, node: u32) -> Option<Side> {
        let node = &self.nodes[at(node)];
        if node.fate != Fate::Keep || node.stay {
            return None;
        }
        match (node.has_local(), node.has_remote()) {
            (true, false) => Some(Side::Local),
            (false, true) => Some(Side::Remote),
            _ => None,
        }
    }

    /// Walks from the root, and makes one of two items that are each only on one side and have
    /// the same place: the first sync with files already there, or a step whose record was lost.
    fn join(&mut self) {
        self.kids = vec![Vec::new(); self.nodes.len()];
        for node in 1..index(self.nodes.len()) {
            self.kids[at(self.nodes[at(node)].parent)].push(node);
        }
        self.order.reserve(self.nodes.len());
        self.order.push(ROOT);
        let mut next = 0;
        while let Some(folder) = self.order.get(next).copied() {
            next += 1;
            self.join_in(folder);
            let nodes = &self.nodes;
            self.kids[at(folder)].retain(|kid| nodes[at(*kid)].fate != Fate::Dead);
            self.order.extend(&self.kids[at(folder)]);
        }
    }

    fn join_in(&mut self, folder: u32) {
        let halves = |merge: &Self, side| -> Vec<u32> {
            merge.kids[at(folder)]
                .iter()
                .copied()
                .filter(|kid| merge.half(*kid) == Some(side))
                .collect()
        };
        let here = halves(self, Side::Local);
        if here.is_empty() {
            return;
        }
        let mut there = halves(self, Side::Remote);
        if there.is_empty() {
            return;
        }
        let mut exact: HashMap<(Cow<'a, [u8]>, bool), Vec<u32>> = HashMap::new();
        for kid in here {
            let node = &self.nodes[at(kid)];
            exact
                .entry((node.name.clone(), node.folder))
                .or_default()
                .push(kid);
        }
        there.retain(|kid| {
            let node = &self.nodes[at(*kid)];
            let Some(found) = exact
                .get_mut(&(node.name.clone(), node.folder))
                .and_then(Vec::pop)
            else {
                return true;
            };
            self.unite(found, *kid);
            false
        });
        // The same but for upper and lower case, when nothing else could be meant.
        let mut by_key: HashMap<(String, bool), (Vec<u32>, Vec<u32>)> = HashMap::new();
        let rules = self.rules;
        let text = |node: &Node<'_>| {
            std::str::from_utf8(&node.name)
                .ok()
                .map(|name| rules.clash_key(name))
        };
        for kid in exact.into_values().flatten() {
            let node = &self.nodes[at(kid)];
            if let Some(name) = text(node) {
                by_key.entry((name, node.folder)).or_default().0.push(kid);
            }
        }
        for kid in there {
            let node = &self.nodes[at(kid)];
            if let Some(name) = text(node)
                && let Some(pair) = by_key.get_mut(&(name, node.folder))
            {
                pair.1.push(kid);
            }
        }
        let place = self.nodes[at(folder)].local;
        for (left, right) in by_key.into_values() {
            if let ([left], [right]) = (&*left, &*right)
                && self.local.named(place, &self.nodes[at(*right)].name) == NONE
            {
                self.unite(*left, *right);
            }
        }
    }

    /// `left`, which is only here, and `right`, which is only there, are one item.
    fn unite(&mut self, left: u32, right: u32) {
        let other = self.nodes[at(right)].clone();
        self.nodes[at(right)].fate = Fate::Dead;
        self.remote_node[at(other.remote)] = left;
        let node = &mut self.nodes[at(left)];
        node.remote = other.remote;
        node.r = Seen::Present;
        node.name = other.name;
        // What was synced once says nothing about this pair: both are new.
        if node.base != NONE {
            node.replaced = node.base;
        }
        if other.base != NONE {
            if node.replaced != NONE {
                self.dropped.push(node.replaced);
            }
            node.replaced = other.base;
        }
        node.base = NONE;
        let kids = std::mem::take(&mut self.kids[at(right)]);
        for kid in &kids {
            self.nodes[at(*kid)].parent = left;
        }
        self.kids[at(left)].extend(kids);
    }

    /// Folders last, from the bottom: one goes only when everything in it goes.
    fn settle_folders(&mut self) {
        let mut partial = self.local.partial.clone();
        for entry in (1..partial.len()).rev() {
            if partial[entry] {
                partial[at(self.local.parent[entry])] = true;
            }
        }
        for place in (1..self.order.len()).rev() {
            let node = self.order[place];
            let current = &self.nodes[at(node)];
            if !current.folder {
                continue;
            }
            let (fate, local, remote) = (current.fate, current.local, current.remote);
            let bare = current.base == NONE && current.replaced == NONE && !current.has_remote();
            let kids = || self.kids[at(node)].iter().map(|kid| &self.nodes[at(*kid)]);
            let any = |fate: Fate| kids().any(|kid| kid.fate == fate);
            let settled = match fate {
                Fate::DeleteLocal | Fate::DeleteRemote if any(Fate::Keep) => Fate::Keep,
                Fate::DeleteLocal
                    if partial[at(local)]
                        || kids().any(|kid| kid.fate == Fate::Frozen && kid.l != Seen::Gone) =>
                {
                    Fate::Frozen
                }
                Fate::DeleteLocal if self.local_extra[at(local)] || any(Fate::Leave) => Fate::Leave,
                Fate::DeleteRemote
                    if self.remote_unsure[at(remote)]
                        || kids().any(|kid| kid.fate == Fate::Frozen && kid.r != Seen::Gone) =>
                {
                    Fate::Frozen
                }
                // What is not synced must not go with it, so the folder comes back.
                Fate::DeleteRemote if self.remote_extra[at(remote)] => Fate::Keep,
                Fate::Evict
                    if partial[at(local)]
                        || kids().any(|kid| kid.fate == Fate::Frozen && kid.has_local()) =>
                {
                    Fate::Frozen
                }
                Fate::Evict
                    if self.local_extra[at(local)] || any(Fate::Leave) || any(Fate::Keep) =>
                {
                    Fate::Leave
                }
                // A new folder that holds only what does not sync is not made on the other side:
                // one that was deleted there would come back again and again.
                Fate::Keep
                    if bare
                        && !any(Fate::Keep)
                        && (partial[at(local)]
                            || self.local_extra[at(local)]
                            || any(Fate::Leave)) =>
                {
                    Fate::Leave
                }
                other => other,
            };
            if settled == Fate::Frozen && fate == Fate::DeleteRemote {
                self.ask_inside(remote);
            }
            if settled == Fate::Leave && fate != Fate::Keep {
                self.report_node(node, Reason::HoldsUnsynced);
            }
            self.nodes[at(node)].fate = settled;
        }
        for place in 1..self.order.len() {
            let node = self.order[place];
            let current = &self.nodes[at(node)];
            // What is only here, in a folder that is no longer synced, stays here.
            if current.fate == Fate::Keep
                && (self.closed(current.parent)
                    || current.base == NONE
                        && current.replaced == NONE
                        && !current.has_remote()
                        && current.parent != ROOT
                        && self.nodes[at(current.parent)].fate == Fate::Leave)
                && !current.has_remote()
            {
                self.nodes[at(node)].fate = Fate::Leave;
                self.report_node(node, Reason::InExcluded);
            }
            if self.nodes[at(node)].fate == Fate::DeleteRemote
                && self.options.mode == Mode::DownloadOnly
            {
                self.nodes[at(node)].fate = Fate::Frozen;
            }
        }
    }

    /// Asks for what may still be in a folder that would go, and was never synced.
    fn ask_inside(&mut self, folder: u32) {
        for item in self.unsure_in.get(&folder).into_iter().flatten() {
            let known = self.remote.item(*item);
            if known.existence == Existence::Unlisted
                && self
                    .base
                    .binary_search_by(|base| base.id.cmp(&known.id))
                    .is_err()
            {
                self.questions.push(Question::Exists(known.id.clone()));
            }
        }
    }

    /// What the content of the files needs that both sides have.
    fn compare_contents(&mut self) {
        for place in 1..self.order.len() {
            let node = self.order[place];
            let current = &self.nodes[at(node)];
            if current.fate != Fate::Keep || !current.has_local() {
                continue;
            }
            let entry = self.local.item(current.local);
            if !current.has_remote() {
                if !current.folder && entry.hash == LocalHash::Unreadable {
                    self.nodes[at(node)].no_remote = true;
                    self.report_node(node, Reason::Unreadable);
                } else if !current.folder && entry.hash == LocalHash::Open {
                    self.nodes[at(node)].no_remote = true;
                }
                continue;
            }
            let content = if current.folder {
                self.folder_record(current)
            } else {
                match self.file_content(current) {
                    Ok(content) => content,
                    Err(waits) => {
                        let local = current.local;
                        self.nodes[at(node)].stay = true;
                        match waits {
                            Waits::Unreadable => self.report_node(node, Reason::Unreadable),
                            Waits::Hash => self.questions.push(Question::Hash(LocalRef(local))),
                            Waits::Open => {}
                        }
                        continue;
                    }
                }
            };
            self.nodes[at(node)].content = content;
        }
    }

    fn folder_record(&self, node: &Node<'_>) -> Content {
        let same = node.base != NONE && {
            let known = &self.base[at(node.base)];
            known.id == self.remote.item(node.remote).id
                && known.local.identity == self.local.item(node.local).facts.identity
                && known.removing.is_none()
        };
        if same {
            Content::Nothing
        } else {
            Content::Record
        }
    }

    fn file_content(&self, node: &Node<'_>) -> Result<Content, Waits> {
        let here = self.local.item(node.local);
        let there = self.remote.item(node.remote);
        let (edited_l, edited_r) = if node.base == NONE {
            (true, true)
        } else {
            (node.edited_l, node.edited_r)
        };
        let equal = match (&here.hash, &there.hash) {
            (LocalHash::Known(here), Some(there)) => Some(here == there),
            _ if there.size.is_some_and(|size| size != here.facts.size) => Some(false),
            (LocalHash::Unknown, Some(_)) => None,
            _ => Some(false),
        };
        match here.hash {
            LocalHash::Unreadable if edited_l => return Err(Waits::Unreadable),
            LocalHash::Open if edited_l => return Err(Waits::Open),
            _ => {}
        }
        let upload = self.options.resync == Some(Resync::UploadDifferences);
        Ok(match (edited_l, edited_r) {
            (false, false) => {
                let known = &self.base[at(node.base)];
                let stale = known.id != there.id
                    || known.local != here.facts
                    // It was not deleted after all: from now on its absence is the user's doing.
                    || known.removing.is_some()
                    // Without a hash the tags are what tells the next change.
                    || known.hash.is_none() && (known.etag != there.etag || known.ctag != there.ctag)
                    || known.hash.is_none() && there.hash.is_some();
                if stale {
                    Content::Record
                } else {
                    Content::Nothing
                }
            }
            (true, false) if equal == Some(true) => Content::Record,
            (true, false) if self.options.mode == Mode::DownloadOnly => Content::Nothing,
            // What is here is not what the provider has, so an edit of it is no newer version of
            // that: it becomes a file of its own.
            (true, false) if self.base[at(node.base)].served_otherwise() => Content::KeepBoth,
            (true, false) => Content::Update,
            (false, true) if !upload => Content::Replace,
            // The local file is what was synced, and that is what changed there.
            (false, true) => Content::KeepBoth,
            _ => match equal {
                Some(true) => Content::Record,
                Some(false) => Content::KeepBoth,
                None => return Err(Waits::Hash),
            },
        })
    }
}
