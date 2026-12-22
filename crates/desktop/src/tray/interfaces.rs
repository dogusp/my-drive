//! What a tray reads and calls: the item and its menu on the bus.

#![expect(
    clippy::unused_self,
    clippy::used_underscore_binding,
    reason = "the interfaces fix what methods and properties take, needed or not"
)]

use std::{collections::BTreeSet, sync::Arc, time::Instant};

use zbus::{OwnedObjectPath, OwnedVariant, fdo, interface};

use super::{
    MENU_PATH, Shared, TrayCommand, TrayIcon,
    icon::{self, Pixmap},
    menu::{Layout, Properties},
};
use crate::{APPLICATION_ID, ActivationToken, text::escape_markup};

/// The most characters of the summary in the tooltip.
const SUMMARY_LIMIT: usize = 120;
/// The most events a tray may send in one call.
const MOST_EVENTS: usize = 64;
/// The most items a tray may ask about in one call, and the most properties; there are fewer.
const MOST_ASKED: usize = 256;
const MOST_NAMES: usize = 32;

pub(super) struct StatusNotifierItem(pub(super) Arc<Shared>);

// `spawn = false`: calls are taken in order, so a token is there before its click.
#[interface(
    name = "org.kde.StatusNotifierItem",
    spawn = false,
    introspection_docs = false
)]
impl StatusNotifierItem {
    #[zbus(property(emits_changed_signal = "const"))]
    fn category(&self) -> &'static str {
        "ApplicationStatus"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn id(&self) -> &'static str {
        APPLICATION_ID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn title(&self) -> &'static str {
        "my-drive"
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn status(&self) -> &'static str {
        self.0.shown().state.status()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_theme_path(&self) -> &'static str {
        ""
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).unwrap_or_default()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn icon_name(&self) -> &'static str {
        self.0.shown().state.icon.name()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        icon::pixmaps(self.0.shown().state.icon)
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn overlay_icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn attention_icon_name(&self) -> &'static str {
        TrayIcon::Attention.name()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        icon::pixmaps(TrayIcon::Attention)
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn attention_movie_name(&self) -> &'static str {
        ""
    }

    /// The icon, the title, and the summary, which trays read as markup.
    #[zbus(property(emits_changed_signal = "false"))]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let shown = self.0.shown();
        let summary = escape_markup(&shown.state.summary.to_text(SUMMARY_LIMIT));
        (
            shown.state.icon.name().to_owned(),
            Vec::new(),
            "my-drive".to_owned(),
            summary,
        )
    }

    fn provide_xdg_activation_token(&self, token: &str) {
        self.0.shown().token = ActivationToken::new(token).map(|token| (token, Instant::now()));
    }

    fn activate(&self, _x: i32, _y: i32) {
        self.0.send(TrayCommand::OpenWindow);
    }

    /// Asked for by trays that cannot draw our menu. We cannot either; the window has all of it.
    fn context_menu(&self, _x: i32, _y: i32) {
        self.0.send(TrayCommand::OpenWindow);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

pub(super) struct DbusMenu(pub(super) Arc<Shared>);

fn no_such_item() -> fdo::Error {
    fdo::Error::InvalidArgs("there is no such menu item".to_owned())
}

#[interface(
    name = "com.canonical.dbusmenu",
    spawn = false,
    introspection_docs = false
)]
impl DbusMenu {
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn text_direction(&self) -> &'static str {
        "ltr"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &'static str {
        "normal"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        mut property_names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        property_names.truncate(MOST_NAMES);
        let shown = self.0.shown();
        let layout = shown
            .menu
            .layout(parent_id, recursion_depth, &property_names)
            .ok_or_else(no_such_item)?;
        Ok((shown.menu.revision, layout))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        mut property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        // Before the lock is taken: however much a tray asks, the menu is not held up.
        property_names.truncate(MOST_NAMES);
        let ids: BTreeSet<i32> = ids.into_iter().take(MOST_ASKED).collect();
        let ids: Vec<i32> = ids.into_iter().collect();
        self.0.shown().menu.group(&ids, &property_names)
    }

    fn get_property(&self, id: i32, name: &str) -> fdo::Result<OwnedVariant> {
        let shown = self.0.shown();
        let properties = shown.menu.properties(id, &[name.to_owned()]);
        properties
            .and_then(|mut properties| properties.remove(name))
            .ok_or_else(no_such_item)
    }

    fn event(
        &self,
        id: i32,
        event_id: &str,
        _data: OwnedVariant,
        _timestamp: u32,
    ) -> fdo::Result<()> {
        if self.0.menu_event(id, event_id) {
            Ok(())
        } else {
            Err(no_such_item())
        }
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "zbus hands arguments over by value"
    )]
    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        events
            .iter()
            .take(MOST_EVENTS)
            .filter(|(id, event, _, _)| !self.0.menu_event(*id, event))
            .map(|(id, ..)| *id)
            .collect()
    }

    /// The menu is always up to date.
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    #[zbus(out_args("updates_needed", "id_errors"))]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "zbus hands arguments over by value"
    )]
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let shown = self.0.shown();
        let unknown = ids
            .iter()
            .take(MOST_EVENTS)
            .filter(|id| shown.menu.properties(**id, &[]).is_none())
            .copied()
            .collect();
        (Vec::new(), unknown)
    }
}
