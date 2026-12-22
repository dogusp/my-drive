//! Plans from trees written as text, and plans as text.
//!
//! A tree is entries joined with ` | `: `<number> <path>` with `/` at the end for a folder or
//! `=<content>` for a file, then flags (` !deleted`). An entry's number is its remote id, and
//! here its inode, so the same number on both sides and in the base is the same item. Content is
//! its own hash.

use std::{collections::HashMap, fmt::Write as _};

use my_drive_sync::{
    Action, Base, BaseItem, Binding, Existence, Hash, Identity, Interim, Kind, Limits, LocalFacts,
    LocalHash, LocalItem, LocalKind, LocalRef, LocalTree, Mode, NameRules, Options, Plan, Question,
    RemoteFolder, RemoteId, RemoteItem, RemoteKind, RemoteRef, RemoteTree, Side, Timestamp, plan,
};

/// The files every tree has besides the ones of the case, so that one deletion is no mass
/// deletion.
const OTHERS: u32 = 20;

/// Rules like `OneDrive`'s and Linux's, as far as the cases need them.
#[derive(Debug)]
pub(crate) struct Rules;

impl NameRules for Rules {
    fn fits_there(&self, name: &[u8], folder: bool, at_top: bool) -> bool {
        std::str::from_utf8(name).is_ok_and(|name| {
            let ends_badly = folder && name.ends_with('.');
            let is_forms = at_top && name.eq_ignore_ascii_case("forms");
            !(name.contains([':', '?']) || ends_badly || is_forms)
        })
    }

    fn fits_here(&self, name: &str, at_top: bool) -> bool {
        name.len() <= 255 && !(at_top && name == "lost+found")
    }

    fn clash_key(&self, name: &str) -> String {
        name.to_uppercase()
    }
}

pub(crate) struct Entry {
    pub(crate) number: String,
    pub(crate) path: String,
    /// `None` for a folder.
    pub(crate) content: Option<String>,
    pub(crate) flags: Vec<String>,
}

impl Entry {
    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|other| other == flag)
    }

    fn value(&self, flag: &str) -> Option<&str> {
        self.flags
            .iter()
            .find_map(|other| other.strip_prefix(flag)?.strip_prefix(':'))
    }

    fn split(&self) -> (&str, &str) {
        self.path.rsplit_once('/').unwrap_or(("", &self.path))
    }

    fn inode(&self) -> u64 {
        self.value("inode").unwrap_or(&self.number).parse().unwrap()
    }
}

pub(crate) fn entries(text: &str) -> Vec<Entry> {
    text.split(" | ")
        .filter(|entry| !entry.trim().is_empty())
        .map(|entry| {
            let mut parts = entry.trim().split(" !");
            let item = parts.next().unwrap();
            let (number, path) = item.split_once(' ').unwrap();
            let (path, content) = path.strip_suffix('/').map_or_else(
                || {
                    let (path, content) = path.split_once('=').unwrap();
                    (path, Some(content.to_owned()))
                },
                |path| (path, None),
            );
            Entry {
                number: number.to_owned(),
                path: path.to_owned(),
                content,
                flags: parts.map(str::to_owned).collect(),
            }
        })
        .collect()
}

fn others() -> impl Iterator<Item = Entry> {
    (0..OTHERS).map(|other| Entry {
        number: format!("{}", 9000 + other),
        path: format!("other{other}"),
        content: Some("same".to_owned()),
        flags: Vec::new(),
    })
}

fn identity(entry: &Entry) -> Identity {
    Identity {
        fs_id: if entry.has("other-disk") { 2 } else { 1 },
        inode: entry.inode(),
        birth: (!entry.has("no-birth")).then_some(Timestamp { sec: 1, nsec: 0 }),
    }
}

fn facts(entry: &Entry) -> LocalFacts {
    let text = entry.content.as_deref().unwrap_or_default();
    LocalFacts {
        identity: identity(entry),
        size: text.len() as u64,
        // A changed content always has another time.
        mtime: Timestamp {
            sec: text.bytes().map(i64::from).sum::<i64>() + i64::from(entry.has("touched")),
            nsec: 0,
        },
    }
}

fn root(number: u64) -> Identity {
    Identity {
        fs_id: 1,
        inode: number,
        birth: Some(Timestamp { sec: 1, nsec: 0 }),
    }
}

/// Folder paths to ids; the first of a path that is there counts.
fn folders(entries: &[Entry], top: &str) -> HashMap<String, String> {
    let mut found = HashMap::from([(String::new(), top.to_owned())]);
    for entry in entries {
        let gone = ["deleted", "notfound", "unlisted"]
            .iter()
            .any(|flag| entry.has(flag));
        if entry.content.is_none() && !gone {
            found.insert(entry.path.clone(), entry.number.clone());
        }
    }
    for entry in entries {
        if entry.content.is_none() {
            found
                .entry(entry.path.clone())
                .or_insert_with(|| entry.number.clone());
        }
    }
    found
}

pub(crate) fn base(text: &str, binding: Binding) -> Base {
    let mut all = entries(text);
    all.extend(others());
    let folders = folders(&all, "root");
    let items = all
        .iter()
        .map(|entry| {
            let (folder, name) = entry.split();
            let hash = entry.content.as_deref().map(Hash::new);
            let served = entry.value("served");
            let mut local = facts(entry);
            if let Some(served) = served {
                local.size = served.len() as u64;
                local.mtime.sec = served.bytes().map(i64::from).sum();
            }
            // An update had begun: what it wrote into the base before it acted.
            let begun = entry.has("begun");
            if begun {
                local.mtime = Timestamp::NEVER;
            }
            BaseItem {
                id: RemoteId::new(&entry.number),
                parent: RemoteId::new(&folders[folder]),
                name: name.to_owned(),
                kind: if hash.is_some() {
                    Kind::File
                } else {
                    Kind::Folder
                },
                size: entry.content.as_ref().map(|text| text.len() as u64),
                etag: None,
                ctag: None,
                local,
                local_hash: served
                    .map(Hash::new)
                    .or_else(|| hash.clone())
                    .filter(|_| !begun),
                hash,
                interim: entry
                    .value("interim-here")
                    .map(|name| (Side::Local, name))
                    .or_else(|| {
                        entry
                            .value("interim-there")
                            .map(|name| (Side::Remote, name))
                    })
                    .map(|(side, name)| Interim {
                        side,
                        name: name.to_owned(),
                        identity: (side == Side::Local).then(|| Identity {
                            inode: entry
                                .value("interim-inode")
                                .map_or(entry.inode(), |inode| inode.parse().unwrap()),
                            ..identity(entry)
                        }),
                    }),
                removing: if entry.has("removing-here") {
                    Some(Side::Local)
                } else {
                    entry.has("removing-there").then_some(Side::Remote)
                },
            }
        })
        .collect();
    Base::new(binding, items).unwrap()
}

pub(crate) fn remote(text: &str, top: &str, with_others: bool) -> RemoteTree {
    let mut all = entries(text);
    if with_others {
        all.extend(others());
    }
    let folders = folders(&all, top);
    let items = all
        .iter()
        .map(|entry| {
            let (folder, name) = entry.split();
            RemoteItem {
                id: RemoteId::new(&entry.number),
                parent: folders.get(folder).map(|folder| RemoteId::new(folder)),
                name: name.to_owned(),
                kind: if entry.has("other") {
                    RemoteKind::Other
                } else if entry.content.is_some() {
                    RemoteKind::File
                } else {
                    RemoteKind::Folder
                },
                size: entry.content.as_ref().map(|text| text.len() as u64),
                hash: entry
                    .content
                    .as_deref()
                    .filter(|_| !entry.has("no-hash"))
                    .map(Hash::new),
                etag: None,
                ctag: None,
                existence: match &entry.flags {
                    flags if flags.iter().any(|flag| flag == "deleted") => Existence::Deleted,
                    flags if flags.iter().any(|flag| flag == "notfound") => Existence::NotFound,
                    flags if flags.iter().any(|flag| flag == "unlisted") => Existence::Unlisted,
                    flags if flags.iter().any(|flag| flag == "waiting") => Existence::Waiting,
                    _ => Existence::Present,
                },
                excluded: entry.has("excluded"),
                skipped: entry.has("skipped"),
            }
        })
        .collect();
    RemoteTree::new(&RemoteId::new(top), items, &Rules).unwrap()
}

pub(crate) fn local(text: &str, top: u64, with_others: bool) -> (LocalTree, Vec<String>) {
    if text == "missing" {
        return (LocalTree::missing(), vec![String::new()]);
    }
    let mut all = entries(text);
    if with_others {
        all.extend(others());
    }
    all.sort_by(|a, b| a.path.cmp(&b.path));
    let mut scan = LocalTree::scan(root(top));
    let mut folders = HashMap::from([(String::new(), LocalRef::ROOT)]);
    let mut paths = vec![String::new()];
    for entry in &all {
        if entry.path == "." {
            scan.incomplete(LocalRef::ROOT);
            continue;
        }
        let (folder, name) = entry.split();
        let kind = if entry.has("link") {
            LocalKind::Link
        } else if entry.has("special") {
            LocalKind::Special
        } else if entry.has("not-entered") {
            LocalKind::NotEntered
        } else if entry.content.is_some() {
            LocalKind::File
        } else {
            LocalKind::Folder
        };
        let added = scan
            .add(
                folders[folder],
                LocalItem {
                    name: name
                        .replace("\\xff", "\u{0}")
                        .bytes()
                        .map(|byte| if byte == 0 { 0xff } else { byte })
                        .collect(),
                    kind,
                    facts: facts(entry),
                    hash: match &entry.content {
                        _ if entry.has("unhashed") => LocalHash::Unknown,
                        _ if entry.has("unreadable") => LocalHash::Unreadable,
                        _ if entry.has("open") => LocalHash::Open,
                        Some(content) => LocalHash::Known(Hash::new(content)),
                        None => LocalHash::Unknown,
                    },
                    skipped: entry.has("skipped"),
                },
            )
            .unwrap();
        paths.push(entry.path.clone());
        folders.insert(entry.path.clone(), added);
        if entry.has("partial") {
            scan.incomplete(added);
        }
    }
    (scan.finish().unwrap(), paths)
}

pub(crate) fn options() -> Options {
    Options {
        mode: Mode::TwoWay,
        limits: Limits::default(),
        device: "laptop".to_owned(),
        date: "2026-12-22".to_owned(),
        resync: None,
        decisions: Vec::new(),
        path_limit: 4000,
    }
}

pub(crate) fn binding() -> Binding {
    Binding {
        remote_root: RemoteId::new("root"),
        local_root: root(1),
    }
}

/// The trees of a case. `=` as a side is the base as it is.
pub(crate) fn planned(before: &str, there: &str, here: &str, options: &Options) -> Vec<String> {
    let pick = |side: &str| {
        if side == "=" {
            before.to_owned()
        } else {
            side.to_owned()
        }
    };
    let base = base(before, binding());
    let remote = remote(&pick(there), "root", true);
    let (local, paths) = local(&pick(here), 1, true);
    let first = plan(&base, &remote, &local, options, &Rules);
    let second = plan(&base, &remote, &local, options, &Rules);
    assert_eq!(first, second, "the same input gave another plan");
    text(&first, &remote, &paths)
}

fn number(reference: &impl std::fmt::Debug) -> usize {
    let text = format!("{reference:?}");
    text.trim_end_matches(')')
        .rsplit('(')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// A plan as lines: the steps, then what is asked, what stops it and what is reported.
#[allow(
    clippy::too_many_lines,
    reason = "one line for each kind of thing in a plan"
)]
pub(crate) fn text(plan: &Plan, remote: &RemoteTree, paths: &[String]) -> Vec<String> {
    let id = |item: &RemoteRef| remote.get(*item).id.as_str().to_owned();
    let here = |item: &LocalRef| paths[number(item)].clone();
    let folder = |folder: &RemoteFolder| match folder {
        RemoteFolder::Id(id) if id.as_str() == "root" => String::new(),
        RemoteFolder::Id(id) => format!("{}/", id.as_str()),
        RemoteFolder::MadeBy(step) => format!("step{}/", step.0),
    };
    let mut lines = Vec::new();
    if plan.fresh_base {
        lines.push("empty the base".to_owned());
    }
    if let Some(old) = &plan.old_root {
        lines.push(format!("the drive's folder was {}", old.as_str()));
    }
    for step in &plan.steps {
        let mut line = match &step.action {
            Action::Record { local, remote } => format!("record {} = {}", here(local), id(remote)),
            Action::Forget => "forget".to_owned(),
            Action::CreateLocalFolder { remote, to } => {
                format!("make here {} for {}", to.path().display(), id(remote))
            }
            Action::MoveLocal {
                from, to, interim, ..
            } => format!(
                "move here {} to {}{}",
                from.path().display(),
                to.path().display(),
                if *interim { " for now" } else { "" }
            ),
            Action::CreateRemoteFolder {
                from, parent, name, ..
            } => format!(
                "make there {}{name} for {}",
                folder(parent),
                from.path().display()
            ),
            Action::MoveRemote {
                remote,
                parent,
                name,
                interim,
            } => format!(
                "move there {} to {}{name}{}",
                id(remote),
                parent
                    .as_ref()
                    .map_or_else(|| "./".to_owned(), |parent| format!("/{}", folder(parent))),
                if *interim { " for now" } else { "" }
            ),
            Action::Download { remote, to } => {
                format!("download {} to {}", id(remote), to.path().display())
            }
            Action::Replace { remote, at, .. } => {
                format!("replace {} with {}", at.path().display(), id(remote))
            }
            Action::KeepBoth {
                remote, at, copy, ..
            } => format!(
                "keep both {} and {} as {copy}",
                id(remote),
                at.path().display()
            ),
            Action::Upload {
                from, parent, name, ..
            } => format!(
                "upload {} to {}{name}",
                from.path().display(),
                folder(parent)
            ),
            Action::Update { remote, from, .. } => {
                format!("update {} from {}", id(remote), from.path().display())
            }
            Action::TrashLocal {
                at, contents, why, ..
            } => format!("trash {} +{} {why:?}", at.path().display(), contents.len()),
            Action::DeleteRemote {
                remote, contents, ..
            } => {
                format!("recycle {} +{}", id(remote), contents.len())
            }
        };
        if step.action == Action::Forget {
            let gone = step.base.forget.as_ref().or(step.base.remove.first());
            write!(line, " {}", gone.unwrap().as_str()).unwrap();
        } else if let Some(old) = &step.base.forget {
            write!(line, ", forget {} first", old.as_str()).unwrap();
        }
        let update = matches!(step.action, Action::Update { .. });
        if update {
            // Once an upload has begun, the old content counts for nothing.
            assert!(step.base.adopt.as_ref().unwrap().local_hash.is_none());
        }
        if step.base.adopt.is_some() && !update {
            line.push_str(", adopt it first");
        }
        if step.action == Action::Forget && step.base.deleted.is_some() {
            line.push_str(", and count it");
        }
        if let Some(old) = &step.base.replaces {
            write!(line, ", was {}", old.as_str()).unwrap();
        }
        lines.push(line);
    }
    for question in &plan.questions {
        lines.push(match question {
            Question::Hash(item) => format!("hash {}?", here(item)),
            Question::Exists(id) => format!("exists {}?", id.as_str()),
        });
    }
    for stop in &plan.stops {
        lines.push(format!(
            "stop: {} of {} {:?} {:?}",
            stop.files.len(),
            stop.synced,
            stop.side,
            stop.reason
        ));
    }
    for report in &plan.reports {
        lines.push(format!(
            "tell {:?} {}{}",
            report.reason,
            report.local.as_ref().map(here).unwrap_or_default(),
            report
                .remote
                .as_ref()
                .map(|item| format!(" ({})", id(item)))
                .unwrap_or_default(),
        ));
    }
    lines
}
