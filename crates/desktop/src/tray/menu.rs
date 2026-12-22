//! The tray's menu (`docs/DESIGN.md` §11.2) over `com.canonical.dbusmenu`, the interface every
//! such tray reads menus from. The desktop draws it.

use std::collections::{BTreeMap, HashMap};

use zbus::{OwnedVariant, Variant};

use super::{TrayCommand, TrayState};
use crate::Sentence;

/// The most folders in the menu; the window shows the others.
pub(super) const MOST_FOLDERS: usize = 20;
/// The most characters of a label.
const LABEL_LIMIT: usize = 80;

/// The menu itself; its items follow.
pub(super) const ROOT: i32 = 0;
const HEADER: i32 = 1;
const SUMMARY: i32 = 2;
const FIRST_SEPARATOR: i32 = 3;
const OPEN: i32 = 4;
const PAUSE: i32 = 5;
const RESUME: i32 = 6;
const MORE_FOLDERS: i32 = 7;
const LAST_SEPARATOR: i32 = 8;
const QUIT: i32 = 9;
/// Folders are numbered from here.
const FIRST_FOLDER: i32 = 100;

/// An item's properties, as the interface names them.
pub(super) type Properties = HashMap<String, OwnedVariant>;
/// An item: its number, its properties and the items below it.
pub(super) type Layout = (i32, Properties, Vec<OwnedVariant>);

/// The menu and the numbers of its items.
///
/// A number means one thing for as long as the tray lives: a click that crosses a change of the
/// menu does what the user saw, or nothing. So "Pause" and "Resume" have a number each, and an
/// account's number is never given to another.
#[derive(Debug, Default)]
pub(super) struct Menu {
    items: Vec<Item>,
    folders: BTreeMap<String, i32>,
    /// Counts the changes, for the tray.
    pub(super) revision: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    id: i32,
    kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Separator,
    /// A line that cannot be pressed.
    Heading(String),
    Command(String, TrayCommand),
}

impl Menu {
    /// Makes the menu for `state`; whether anything changed.
    pub(super) fn set(&mut self, state: &TrayState) -> bool {
        let heading = |id, label: &Sentence| Item {
            id,
            kind: Kind::Heading(self::label(label)),
        };
        let separator = |id| Item {
            id,
            kind: Kind::Separator,
        };
        let command = |id, label: &Sentence, command| Item {
            id,
            kind: Kind::Command(self::label(label), command),
        };
        let mut items = vec![
            heading(HEADER, &"my-drive".into()),
            heading(SUMMARY, &state.summary),
            separator(FIRST_SEPARATOR),
            command(OPEN, &"Open my-drive".into(), TrayCommand::OpenWindow),
            if state.paused {
                command(RESUME, &"Resume syncing".into(), TrayCommand::Resume)
            } else {
                command(PAUSE, &"Pause syncing".into(), TrayCommand::Pause)
            },
        ];
        for folder in state.folders.iter().take(MOST_FOLDERS) {
            let Some(id) = self.folder_number(&folder.account) else {
                continue;
            };
            let label = Sentence::new()
                .words("Open ")
                .name(&folder.name)
                .words(" folder");
            let open = TrayCommand::OpenFolder(folder.account.clone());
            items.push(command(id, &label, open));
        }
        if state.folders.len() > MOST_FOLDERS {
            items.push(command(
                MORE_FOLDERS,
                &"More folders in my-drive…".into(),
                TrayCommand::OpenWindow,
            ));
        }
        items.push(separator(LAST_SEPARATOR));
        items.push(command(QUIT, &"Quit".into(), TrayCommand::Quit));
        let changed = items != self.items;
        if changed {
            self.items = items;
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    /// The number of an account's folder, a new one the first time; `None` when all are used up.
    fn folder_number(&mut self, account: &str) -> Option<i32> {
        if let Some(&id) = self.folders.get(account) {
            return Some(id);
        }
        let used = i32::try_from(self.folders.len()).ok()?;
        let id = FIRST_FOLDER.checked_add(used)?;
        self.folders.insert(account.to_owned(), id);
        Some(id)
    }

    /// What pressing the item `id` does, if it is in the menu and can be pressed.
    pub(super) fn command(&self, id: i32) -> Option<TrayCommand> {
        self.items
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| match &item.kind {
                Kind::Command(_, command) => Some(command.clone()),
                Kind::Separator | Kind::Heading(_) => None,
            })
    }

    /// The item `id` with what is below it, `depth` levels of it or, below zero, all; `None` when
    /// there is no such item. Only the properties in `wanted` are given, or all when it is empty.
    pub(super) fn layout(&self, id: i32, depth: i32, wanted: &[String]) -> Option<Layout> {
        let properties = self.properties(id, wanted)?;
        let below = if id == ROOT && depth != 0 {
            self.items
                .iter()
                .filter_map(|item| {
                    let nothing_below: Vec<OwnedVariant> = Vec::new();
                    let layout = (item.id, item.properties(wanted), nothing_below);
                    Variant::from(layout).try_into_owned().ok()
                })
                .collect()
        } else {
            Vec::new()
        };
        Some((id, properties, below))
    }

    /// The properties of the item `id`; `None` when there is no such item.
    pub(super) fn properties(&self, id: i32, wanted: &[String]) -> Option<Properties> {
        if id == ROOT {
            let submenu = ("children-display", Variant::from("submenu"));
            return Some(chosen(vec![submenu], wanted));
        }
        self.items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.properties(wanted))
    }

    /// The properties of the items `ids`, or of all when it is empty; unknown ones are left out.
    pub(super) fn group(&self, ids: &[i32], wanted: &[String]) -> Vec<(i32, Properties)> {
        let with = |id: i32| Some((id, self.properties(id, wanted)?));
        if ids.is_empty() {
            let every = self.items.iter().map(|item| item.id);
            std::iter::once(ROOT)
                .chain(every)
                .filter_map(with)
                .collect()
        } else {
            ids.iter().copied().filter_map(with).collect()
        }
    }
}

impl Item {
    fn properties(&self, wanted: &[String]) -> Properties {
        let all = match &self.kind {
            Kind::Separator => vec![("type", Variant::from("separator"))],
            Kind::Heading(label) => vec![
                ("label", Variant::from(label.as_str())),
                ("enabled", Variant::from(false)),
            ],
            Kind::Command(label, _) => vec![("label", Variant::from(label.as_str()))],
        };
        chosen(all, wanted)
    }
}

fn chosen(all: Vec<(&str, Variant<'_>)>, wanted: &[String]) -> Properties {
    all.into_iter()
        .filter(|(name, _)| wanted.is_empty() || wanted.iter().any(|wanted| wanted == name))
        .filter_map(|(name, value)| Some((name.to_owned(), value.try_into_owned().ok()?)))
        .collect()
}

/// A label. One underscore marks a shortcut's letter there, so each is written twice.
fn label(sentence: &Sentence) -> String {
    sentence.to_text(LABEL_LIMIT).replace('_', "__")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::{TrayFolder, TrayIcon};
    use proptest::prelude::*;

    fn state(paused: bool, accounts: &[&str]) -> TrayState {
        TrayState {
            icon: TrayIcon::Idle,
            summary: "Up to date".into(),
            paused,
            folders: accounts
                .iter()
                .map(|account| TrayFolder {
                    account: (*account).to_owned(),
                    name: format!("Drive_{account}"),
                })
                .collect(),
        }
    }

    fn labels(menu: &Menu) -> Vec<String> {
        menu.items
            .iter()
            .map(|item| match &item.kind {
                Kind::Separator => "-".to_owned(),
                Kind::Heading(label) => format!("({label})"),
                Kind::Command(label, _) => label.clone(),
            })
            .collect()
    }

    #[test]
    fn the_menu_is_as_designed() {
        let mut menu = Menu::default();
        assert!(menu.set(&state(false, &["a"])));
        assert_eq!(
            labels(&menu),
            [
                "(my-drive)",
                "(Up to date)",
                "-",
                "Open my-drive",
                "Pause syncing",
                "Open \u{2068}Drive__a\u{2069} folder",
                "-",
                "Quit"
            ]
        );
        assert!(!menu.set(&state(false, &["a"])));
        assert_eq!(menu.revision, 1);
        assert!(menu.set(&state(true, &["a"])));
        assert_eq!(labels(&menu)[4], "Resume syncing");
    }

    #[test]
    fn a_click_on_an_old_menu_does_what_was_seen_or_nothing() {
        let mut menu = Menu::default();
        menu.set(&state(false, &["a", "b"]));
        assert_eq!(menu.command(PAUSE), Some(TrayCommand::Pause));
        assert_eq!(
            menu.command(FIRST_FOLDER),
            Some(TrayCommand::OpenFolder("a".to_owned()))
        );
        // "a" is removed and "c" added: the number of "a" now means nothing.
        menu.set(&state(true, &["b", "c"]));
        assert_eq!(menu.command(PAUSE), None);
        assert_eq!(menu.command(FIRST_FOLDER), None);
        assert_eq!(
            menu.command(FIRST_FOLDER + 1),
            Some(TrayCommand::OpenFolder("b".to_owned()))
        );
        assert_eq!(
            menu.command(FIRST_FOLDER + 2),
            Some(TrayCommand::OpenFolder("c".to_owned()))
        );
        for id in [
            HEADER,
            SUMMARY,
            FIRST_SEPARATOR,
            ROOT,
            -1,
            i32::MAX,
            i32::MIN,
        ] {
            assert_eq!(menu.command(id), None);
        }
    }

    #[test]
    fn many_accounts_end_in_the_window() {
        let names: Vec<String> = (0..50).map(|number| number.to_string()).collect();
        let accounts: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut menu = Menu::default();
        menu.set(&state(false, &accounts));
        assert_eq!(menu.items.len(), 5 + MOST_FOLDERS + 3);
        assert_eq!(menu.command(MORE_FOLDERS), Some(TrayCommand::OpenWindow));
    }

    #[test]
    fn a_tray_gets_the_depth_and_the_properties_it_asks_for() {
        let mut menu = Menu::default();
        menu.set(&state(false, &["a"]));
        assert_eq!(menu.layout(ROOT, 0, &[]).unwrap().2.len(), 0);
        assert_eq!(menu.layout(ROOT, -1, &[]).unwrap().2.len(), 8);
        assert_eq!(menu.layout(QUIT, -1, &[]).unwrap().0, QUIT);
        assert!(menu.layout(77, -1, &[]).is_none());
        assert_eq!(menu.group(&[], &[]).len(), 9);
        assert_eq!(menu.group(&[QUIT, 77], &[]).len(), 1);
        let only = menu.properties(HEADER, &["enabled".to_owned()]).unwrap();
        assert_eq!(only.keys().collect::<Vec<_>>(), ["enabled"]);
    }

    proptest! {
        #[test]
        fn a_number_never_changes_its_meaning(
            states in proptest::collection::vec(
                (any::<bool>(), proptest::collection::vec("[a-e]{1,2}", 0..25)),
                1..12,
            ),
        ) {
            let mut menu = Menu::default();
            let mut meanings: HashMap<i32, TrayCommand> = HashMap::new();
            for (paused, accounts) in states {
                let accounts: Vec<&str> = accounts.iter().map(String::as_str).collect();
                menu.set(&state(paused, &accounts));
                for item in &menu.items {
                    if let Some(command) = menu.command(item.id) {
                        let before = meanings.insert(item.id, command.clone());
                        prop_assert!(before.is_none_or(|before| before == command));
                    }
                }
            }
        }
    }
}
