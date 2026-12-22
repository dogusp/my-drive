//! `Accounts`, the `QObject` that shows QML the account screens (DESIGN §15): a list model of
//! the accounts, for the sidebar and Settings, and one property for each part of the window.
//! [`crate::accounts`] decides everything; this turns its [`Report`]s into properties, rows and
//! signals on the Qt thread, and sends what the user does to it.
//!
//! The parts are maps of finished texts and names ([`View`]'s records): each is set only when
//! it differs, so a page redraws only what changed.

use std::{path::Path, pin::Pin, sync::Arc};

use cxx_qt::{CxxQtType as _, Threading as _};
use cxx_qt_lib::{
    QByteArray, QHash, QHashPair_i32_QByteArray, QList, QMap, QMapPair_QString_QVariant,
    QModelIndex, QString, QVariant,
};

use super::desktop;
use crate::{
    accounts::{
        Limits, Link, Report,
        machine::{Input, ProjectPage},
        rows::{RowChange, changes},
        view::{Action, Record, Row, Value, View},
        words,
    },
    window_state,
};

type Map = QMap<QMapPair_QString_QVariant>;

#[cxx_qt::bridge]
pub(crate) mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        /// Qt's string.
        type QString = cxx_qt_lib::QString;
        include!("cxx-qt-lib/qvariant.h");
        /// Qt's variant.
        type QVariant = cxx_qt_lib::QVariant;
        include!("cxx-qt-lib/qmodelindex.h");
        /// A row's index.
        type QModelIndex = cxx_qt_lib::QModelIndex;
        include!("cxx-qt-lib/qmap.h");
        /// Named values.
        type QMap_QString_QVariant = cxx_qt_lib::QMap<cxx_qt_lib::QMapPair_QString_QVariant>;
        include!("cxx-qt-lib/qhash.h");
        /// The names of the roles.
        type QHash_i32_QByteArray = cxx_qt_lib::QHash<cxx_qt_lib::QHashPair_i32_QByteArray>;
        include!("cxx-qt-lib/qlist.h");
        /// Role numbers.
        type QList_i32 = cxx_qt_lib::QList<i32>;
    }

    unsafe extern "C++" {
        include!(<QtCore/QAbstractListModel>);
        /// Qt's base of list models.
        type QAbstractListModel;
    }

    extern "RustQt" {
        /// The account screens. One per window, created by `App.qml`.
        #[qobject]
        #[base = QAbstractListModel]
        #[qml_element]
        #[qproperty(QString, screen, READ, NOTIFY)]
        #[qproperty(bool, sidebar, READ, NOTIFY)]
        #[qproperty(i32, current, READ, NOTIFY)]
        #[qproperty(QMap_QString_QVariant, unavailable, READ, NOTIFY)]
        #[qproperty(QMap_QString_QVariant, account, READ, NOTIFY)]
        #[qproperty(QMap_QString_QVariant, storage, READ, NOTIFY)]
        #[qproperty(QMap_QString_QVariant, sign_in, cxx_name = "signIn", READ, NOTIFY)]
        #[qproperty(QMap_QString_QVariant, dialog, READ, NOTIFY)]
        #[qproperty(i32, tab, READ, NOTIFY)]
        #[qproperty(QMap_QString_QVariant, toast, READ, NOTIFY)]
        #[qproperty(QString, service, READ, NOTIFY)]
        #[qproperty(QString, version, READ, CONSTANT)]
        #[qproperty(QString, installed, READ, CONSTANT)]
        #[qproperty(QString, source_address, cxx_name = "sourceAddress", READ, CONSTANT)]
        #[qproperty(QString, issues_address, cxx_name = "issuesAddress", READ, CONSTANT)]
        type Accounts = super::AccountsRust;

        /// An account left from Settings: the Name field of the card at `row` takes the focus.
        #[qsignal]
        #[cxx_name = "cardFocused"]
        fn card_focused(self: Pin<&mut Accounts>, row: i32);

        /// Starts following the daemon, if that did not work when this was made (the window's
        /// background thread could not start). Does nothing otherwise.
        #[qinvokable]
        fn start(self: Pin<&mut Accounts>);

        /// A button or a key: the name of a `crate::accounts::view::Action`.
        #[qinvokable]
        fn act(self: &Accounts, action: &QString);

        /// The account at `row` was chosen in the sidebar.
        #[qinvokable]
        #[cxx_name = "showAccount"]
        fn show_account(self: &Accounts, row: i32);

        /// A tab of Settings was chosen.
        #[qinvokable]
        #[cxx_name = "showTab"]
        fn show_tab(self: &Accounts, tab: i32);

        /// The window became the active one, or no longer is.
        #[qinvokable]
        #[cxx_name = "setFocused"]
        fn set_focused(self: &Accounts, focused: bool);

        /// The toast with this number was on screen for its time.
        #[qinvokable]
        #[cxx_name = "toastShown"]
        fn toast_shown(self: &Accounts, serial: i32);

        /// The text in the Sign in page's client ID field changed.
        #[qinvokable]
        #[cxx_name = "typeClientId"]
        fn type_client_id(self: &Accounts, text: &QString);

        /// **Save and sign in** in the client ID dialog.
        #[qinvokable]
        #[cxx_name = "saveClientId"]
        fn save_client_id(self: &Accounts, text: &QString);

        /// What is wrong with `text` as a client ID; empty when it is one, or empty itself.
        #[qinvokable]
        #[cxx_name = "clientIdProblem"]
        fn client_id_problem(self: &Accounts, text: &QString) -> QString;

        /// Settings: the card of `account` came into view.
        #[qinvokable]
        #[cxx_name = "cardShown"]
        fn card_shown(self: &Accounts, account: &QString);

        /// Settings: the text in the Name field of `account` changed.
        #[qinvokable]
        #[cxx_name = "typeName"]
        fn type_name(self: &Accounts, account: &QString, name: &QString);

        /// The window closes: what was typed is saved.
        #[qinvokable]
        fn closing(self: &Accounts);

        /// Settings: the name typed for `account` is to be saved.
        #[qinvokable]
        fn rename(self: &Accounts, account: &QString, name: &QString);

        /// Settings: **Try again** in the Storage row of `account`.
        #[qinvokable]
        #[cxx_name = "checkAccount"]
        fn check_account(self: &Accounts, account: &QString);

        /// Settings: **Change…** for the client ID of `account`.
        #[qinvokable]
        #[cxx_name = "changeClientId"]
        fn change_client_id(self: &Accounts, account: &QString);

        /// Settings: **Sign out** of `account`; the dialog asks first.
        #[qinvokable]
        #[cxx_name = "signOut"]
        fn sign_out(self: &Accounts, account: &QString);
    }

    extern "RustQt" {
        #[qinvokable]
        #[cxx_override]
        fn data(self: &Accounts, index: &QModelIndex, role: i32) -> QVariant;

        #[qinvokable]
        #[cxx_override]
        #[cxx_name = "rowCount"]
        fn row_count(self: &Accounts, parent: &QModelIndex) -> i32;

        #[qinvokable]
        #[cxx_override]
        #[cxx_name = "roleNames"]
        fn role_names(self: &Accounts) -> QHash_i32_QByteArray;
    }

    unsafe extern "RustQt" {
        /// `QAbstractItemModel::beginInsertRows`.
        #[inherit]
        #[cxx_name = "beginInsertRows"]
        fn begin_insert_rows(self: Pin<&mut Accounts>, parent: &QModelIndex, first: i32, last: i32);

        /// `QAbstractItemModel::endInsertRows`.
        #[inherit]
        #[cxx_name = "endInsertRows"]
        fn end_insert_rows(self: Pin<&mut Accounts>);

        /// `QAbstractItemModel::beginRemoveRows`.
        #[inherit]
        #[cxx_name = "beginRemoveRows"]
        fn begin_remove_rows(self: Pin<&mut Accounts>, parent: &QModelIndex, first: i32, last: i32);

        /// `QAbstractItemModel::endRemoveRows`.
        #[inherit]
        #[cxx_name = "endRemoveRows"]
        fn end_remove_rows(self: Pin<&mut Accounts>);

        /// `QAbstractListModel::index`.
        #[inherit]
        fn index(self: &Accounts, row: i32, column: i32, parent: &QModelIndex) -> QModelIndex;

        /// `QAbstractItemModel::dataChanged`.
        #[inherit]
        #[qsignal]
        #[cxx_name = "dataChanged"]
        fn data_changed(
            self: Pin<&mut Accounts>,
            top_left: &QModelIndex,
            bottom_right: &QModelIndex,
            roles: &QList_i32,
        );
    }

    impl cxx_qt::Threading for Accounts {}
    impl cxx_qt::Initialize for Accounts {}
}

/// `Qt::UserRole`: the first role number of a model's own.
const FIRST_ROLE: i32 = 0x0100;

/// What a role gives of a row.
type Read = fn(&Row) -> QVariant;

/// The roles, numbered from [`FIRST_ROLE`], and what each gives.
const ROLES: [(&str, Read); 11] = [
    ("accountId", |row| text(&row.id)),
    ("name", |row| text(&row.name)),
    ("initial", |row| text(&row.initial)),
    ("stateText", |row| text(&row.state)),
    ("dot", |row| text(row.dot.name())),
    ("spoken", |row| text(&row.accessible)),
    ("identity", |row| text(&row.identity)),
    ("storage", |row| QVariant::from(&map(row.storage.record()))),
    ("clientId", |row| text(&row.client_id)),
    ("givenName", |row| text(&row.given_name)),
    ("nameError", |row| text(row.name_error)),
];

fn text(text: &str) -> QVariant {
    QVariant::from(&QString::from(text))
}

/// A record as a `QVariantMap`, which QML reads as an object.
fn map(record: Record) -> Map {
    let mut map = Map::default();
    for (name, value) in record {
        let value = match value {
            Value::Text(value) => text(&value),
            Value::Flag(value) => QVariant::from(&value),
            Value::Number(value) => QVariant::from(&value),
            Value::Record(value) => QVariant::from(&self::map(value)),
        };
        map.insert(QString::from(name), value);
    }
    map
}

/// How the window was installed (DESIGN §9.5): `flatpak` is whether it runs in one, `program` its
/// own file.
fn installed(flatpak: bool, program: &Path) -> &'static str {
    if flatpak {
        "Installed as a Flatpak"
    } else if program.starts_with("/usr") {
        "Installed from a package"
    } else {
        "A development build"
    }
}

/// The Rust side of `Accounts`: the view as QML has it.
pub struct AccountsRust {
    shown: View,
    screen: QString,
    sidebar: bool,
    current: i32,
    unavailable: Map,
    account: Map,
    storage: Map,
    sign_in: Map,
    dialog: Map,
    tab: i32,
    toast: Map,
    service: QString,
    version: QString,
    installed: QString,
    source_address: QString,
    issues_address: QString,
    link: Option<Link>,
}

impl Default for AccountsRust {
    fn default() -> Self {
        let shown = View::default();
        let program = std::env::current_exe().unwrap_or_default();
        Self {
            screen: QString::from(shown.screen.name()),
            sidebar: shown.sidebar,
            current: number(shown.current),
            unavailable: map(shown.unavailable.record()),
            account: map(shown.account.record()),
            storage: map(shown.storage.record()),
            sign_in: map(shown.sign_in.record()),
            dialog: map(shown.dialog.record()),
            tab: 0,
            toast: map(shown.toast.record()),
            service: QString::default(),
            version: QString::from(crate::VERSION),
            installed: QString::from(installed(Path::new("/.flatpak-info").exists(), &program)),
            source_address: QString::from(ProjectPage::Source.address()),
            issues_address: QString::from(ProjectPage::Issues.address()),
            shown,
            link: None,
        }
    }
}

impl Drop for AccountsRust {
    /// The window is gone from the screen: a name typed last still reaches the daemon.
    fn drop(&mut self) {
        if let Some(link) = &self.link {
            link.finish();
        }
    }
}

/// A row as QML counts them, -1 for none.
fn number(row: Option<usize>) -> i32 {
    row.and_then(|row| i32::try_from(row).ok()).unwrap_or(-1)
}

impl cxx_qt::Initialize for qobject::Accounts {
    fn initialize(self: Pin<&mut Self>) {
        self.start();
    }
}

impl qobject::Accounts {
    fn start(mut self: Pin<&mut Self>) {
        if self.link.is_some() {
            return;
        }
        let thread = self.qt_thread();
        // Without the runtime there is no connection either; its page says so and tries again,
        // and `Main.qml` comes back here once the daemon runs.
        let Ok(runtime) = crate::runtime::handle() else {
            return;
        };
        let link = Link::spawn(
            &runtime,
            crate::connection::window_sessions().subscribe(),
            Arc::new(desktop::SystemClock),
            Limits::default(),
            window_state::remembered_account(),
            move |report| {
                // Fails only when the QObject is gone, as the window closes.
                let _ = thread.queue(move |object| object.take(report));
            },
        );
        self.as_mut().rust_mut().link = Some(link);
    }

    fn send(&self, input: Input) {
        if let Some(link) = &self.link {
            link.send(input);
        }
    }

    fn act(&self, action: &QString) {
        let name = action.to_string();
        if let Some(action) = Action::from_name(&name) {
            self.send(Input::Act(action));
        } else {
            tracing::warn!(?name, "the view asked for an action there is not");
        }
    }

    fn show_account(&self, row: i32) {
        // The account the user saw in this row, whatever the list has become since.
        let row = usize::try_from(row)
            .ok()
            .and_then(|row| self.shown.rows.get(row));
        if let Some(row) = row {
            self.send(Input::Show(row.id.clone()));
        }
    }

    fn show_tab(&self, tab: i32) {
        if let Ok(tab) = usize::try_from(tab) {
            self.send(Input::Tab(tab));
        }
    }

    fn set_focused(&self, focused: bool) {
        self.send(Input::Focused(focused));
    }

    fn toast_shown(&self, serial: i32) {
        if let Ok(serial) = u32::try_from(serial) {
            self.send(Input::ToastShown(serial));
        }
    }

    fn type_client_id(&self, text: &QString) {
        self.send(Input::TypeClientId(text.to_string()));
    }

    fn save_client_id(&self, text: &QString) {
        self.send(Input::SaveClientId(text.to_string()));
    }

    #[allow(
        clippy::unused_self,
        reason = "an invokable is a method of the QObject; the rule is the same for every account"
    )]
    fn client_id_problem(&self, text: &QString) -> QString {
        let text = text.to_string();
        if text.trim().is_empty() || words::client_id(&text).is_some() {
            QString::default()
        } else {
            QString::from(words::NOT_A_CLIENT_ID)
        }
    }

    fn card_shown(&self, account: &QString) {
        self.send(Input::CardShown(account.to_string()));
    }

    fn type_name(&self, account: &QString, name: &QString) {
        self.send(Input::TypeName(account.to_string(), name.to_string()));
    }

    fn closing(&self) {
        self.send(Input::Closing);
    }

    fn rename(&self, account: &QString, name: &QString) {
        self.send(Input::Rename(account.to_string(), name.to_string()));
    }

    fn check_account(&self, account: &QString) {
        self.send(Input::CheckAccount(account.to_string()));
    }

    fn change_client_id(&self, account: &QString) {
        self.send(Input::ChangeClientId(account.to_string()));
    }

    fn sign_out(&self, account: &QString) {
        self.send(Input::AskSignOut(account.to_string()));
    }

    fn data(&self, index: &QModelIndex, role: i32) -> QVariant {
        let row = usize::try_from(index.row())
            .ok()
            .and_then(|row| self.shown.rows.get(row));
        let role = role
            .checked_sub(FIRST_ROLE)
            .and_then(|role| usize::try_from(role).ok())
            .and_then(|role| ROLES.get(role));
        match (row, role) {
            (Some(row), Some((_, value))) => value(row),
            _ => QVariant::default(),
        }
    }

    fn row_count(&self, parent: &QModelIndex) -> i32 {
        // A list's rows have no rows of their own.
        if parent.is_valid() {
            return 0;
        }
        i32::try_from(self.shown.rows.len()).unwrap_or(i32::MAX)
    }

    #[allow(
        clippy::unused_self,
        reason = "Qt asks the model; the roles are the same for every one"
    )]
    fn role_names(&self) -> QHash<QHashPair_i32_QByteArray> {
        let mut names = QHash::<QHashPair_i32_QByteArray>::default();
        for (role, (name, _)) in (FIRST_ROLE..).zip(ROLES) {
            names.insert(role, QByteArray::from(name));
        }
        names
    }

    /// A report of the link, on the Qt thread.
    fn take(self: Pin<&mut Self>, report: Report) {
        match report {
            Report::View(view) => self.show(*view),
            Report::Copy(text) => desktop::copy(&text, false),
            Report::CopyAddress(address) => desktop::copy(address.as_str(), true),
            Report::Alert => super::window_system::alert(),
            Report::Remember(account) => window_state::show_account(account),
        }
    }

    /// Shows `view`: the rows first, then the parts, the page last, so a page that appears
    /// reads its new texts; then the toast, and what happens once.
    pub(crate) fn show(mut self: Pin<&mut Self>, view: View) {
        self.as_mut().show_rows(&view.rows);
        // The parts that differ, each stored and announced.
        macro_rules! part {
            ($part:ident, $changed:ident, $value:expr) => {
                if self.shown.$part != view.$part {
                    self.as_mut().rust_mut().$part = $value;
                    self.as_mut().$changed();
                }
            };
        }
        part!(current, current_changed, number(view.current));
        part!(
            unavailable,
            unavailable_changed,
            map(view.unavailable.record())
        );
        part!(storage, storage_changed, map(view.storage.record()));
        part!(account, account_changed, map(view.account.record()));
        part!(sign_in, sign_in_changed, map(view.sign_in.record()));
        part!(tab, tab_changed, number(Some(view.tab)));
        part!(
            service,
            service_changed,
            QString::from(view.service.as_str())
        );
        part!(sidebar, sidebar_changed, view.sidebar);
        part!(screen, screen_changed, QString::from(view.screen.name()));
        part!(dialog, dialog_changed, map(view.dialog.record()));
        part!(toast, toast_changed, map(view.toast.record()));
        let card = (self.shown.focus_card.serial != view.focus_card.serial)
            .then(|| number(Some(view.focus_card.value)));
        self.as_mut().rust_mut().shown = view;
        if let Some(row) = card {
            self.card_focused(row);
        }
    }

    fn show_rows(mut self: Pin<&mut Self>, rows: &[Row]) {
        let parent = QModelIndex::default();
        for change in changes(&self.shown.rows, rows) {
            match change {
                RowChange::Remove(index) => {
                    let row = number(Some(index));
                    self.as_mut().begin_remove_rows(&parent, row, row);
                    self.as_mut().rust_mut().shown.rows.remove(index);
                    self.as_mut().end_remove_rows();
                }
                RowChange::Insert(index, value) => {
                    let row = number(Some(index));
                    self.as_mut().begin_insert_rows(&parent, row, row);
                    self.as_mut().rust_mut().shown.rows.insert(index, value);
                    self.as_mut().end_insert_rows();
                }
                RowChange::Change(index, value) => {
                    self.as_mut().rust_mut().shown.rows[index] = value;
                    let index = self.index(number(Some(index)), 0, &parent);
                    // No roles named: every one may differ.
                    self.as_mut()
                        .data_changed(&index, &index, &QList::<i32>::default());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::{
        accounts::view::{Screen, Toast},
        bridge::test_objects::{ffi::new_accounts, on_qt_thread},
    };

    fn row(id: &str, name: &str) -> Row {
        Row {
            id: id.to_owned(),
            name: name.to_owned(),
            ..Row::default()
        }
    }

    #[test]
    fn a_view_becomes_rows_properties_and_signals_once() {
        on_qt_thread(|| {
            crate::runtime::tests::UNAVAILABLE.set(true);
            let mut object = new_accounts();
            let mut object = object.pin_mut();
            assert_eq!(object.screen().to_string(), "loading");
            assert_eq!(object.row_count(&QModelIndex::default()), 0);
            assert_eq!(*object.current(), -1);

            let events = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&events);
            let _toasts = object.as_mut().on_toast_changed(move |object| {
                // The page is there before its toast.
                let text = object
                    .toast()
                    .get(&QString::from("text"))
                    .and_then(|text| text.value::<QString>())
                    .unwrap_or_default();
                seen.lock()
                    .unwrap()
                    .push(format!("{} {}", object.screen(), text));
            });
            let seen = Arc::clone(&events);
            let _accounts = object.as_mut().on_account_changed(move |_| {
                seen.lock().unwrap().push("account".to_owned());
            });

            let mut view = View {
                screen: Screen::Account,
                rows: vec![row("1", "Personal"), row("2", "Work")],
                current: Some(1),
                ..View::default()
            };
            view.toast = Toast {
                serial: 1,
                text: "Signed in".to_owned(),
                waiting: false,
            };
            view.account.title = "Not syncing yet".to_owned();
            object.as_mut().show(view.clone());
            object.as_mut().show(view.clone());
            assert_eq!(*events.lock().unwrap(), ["account", "account Signed in"]);
            assert_eq!(*object.current(), 1);
            let title = object
                .account()
                .get(&QString::from("title"))
                .and_then(|title| title.value::<QString>());
            assert_eq!(title, Some(QString::from("Not syncing yet")));

            let names = object.role_names();
            let name = (FIRST_ROLE..FIRST_ROLE + 11)
                .find(|role| names.get(role) == Some(QByteArray::from("name")))
                .unwrap();
            let read = |object: &qobject::Accounts, row| {
                let index = object.index(row, 0, &QModelIndex::default());
                object.data(&index, name).value::<QString>()
            };
            assert_eq!(read(&object, 1), Some(QString::from("Work")));
            view.rows = vec![row("2", "Office")];
            view.current = Some(0);
            object.as_mut().show(view);
            assert_eq!(object.row_count(&QModelIndex::default()), 1);
            assert_eq!(read(&object, 0), Some(QString::from("Office")));
            assert_eq!(read(&object, 1), None);
            crate::runtime::tests::UNAVAILABLE.set(false);
        });
    }

    #[test]
    fn a_client_id_is_judged_while_it_is_typed() {
        on_qt_thread(|| {
            crate::runtime::tests::UNAVAILABLE.set(true);
            let object = new_accounts();
            let problem = |text: &str| object.client_id_problem(&QString::from(text)).to_string();
            assert_eq!(problem(""), "");
            assert_eq!(problem(" 1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f "), "");
            assert_eq!(problem("1a2b"), words::NOT_A_CLIENT_ID);
            crate::runtime::tests::UNAVAILABLE.set(false);
        });
    }

    #[test]
    fn the_install_kind_is_told_from_where_the_program_is() {
        let of = |flatpak, path: &str| installed(flatpak, Path::new(path));
        assert_eq!(of(true, "/app/bin/my-drive"), "Installed as a Flatpak");
        assert_eq!(of(false, "/usr/bin/my-drive"), "Installed from a package");
        assert_eq!(of(false, "/home/a/my-drive"), "A development build");
        assert_eq!(of(false, "/usrlocal/my-drive"), "A development build");
    }
}
