//! How the window should look on this desktop: light or dark, high contrast, reduced motion and
//! the text scale (DESIGN §3.1, §3.2, §13), read from the Settings portal
//! (`org.freedesktop.portal.Settings`) and followed live through its `SettingChanged` signal.
//!
//! The portal is the one source that answers the same way on GNOME, Plasma and the other
//! desktops, natively and in Flatpak. Where it does not run, or says nothing about the colour
//! scheme, [`Scheme::Unknown`] tells the view to use what Qt's platform theme says
//! (`Qt.styleHints.colorScheme`).
//!
//! The rules ([`Settings::appearance`]):
//!
//! - **Scheme**: `org.freedesktop.appearance` `color-scheme`: 1 is dark; 2, and 0 ("no
//!   preference", which GNOME's default style sends), are light.
//! - **High contrast**: `org.freedesktop.appearance` `contrast` = 1.
//! - **Reduced motion**: `org.freedesktop.appearance` `reduced-motion` = 1; where the portal does
//!   not have that key, GNOME's `enable-animations` = false or Plasma's
//!   `AnimationDurationFactor` = 0, through the same portal.
//! - **Text scale**: on Plasma, the general font's size over Plasma's default of 10 points; on
//!   other desktops, GNOME's `text-scaling-factor`; 1.0 when neither is known; always clamped to
//!   1.0–2.0.

use std::{collections::HashMap, time::Duration};

use futures_util::StreamExt as _;
use tokio::{runtime::Handle, task::JoinHandle};
use tracing::{debug, info};
use zbus::{Connection, OwnedVariant, Variant};

use my_drive_log::chain;

use crate::connection::Bus;

/// The portal's appearance namespace.
const APPEARANCE: &str = "org.freedesktop.appearance";
/// GNOME's interface settings, as the portal relays them.
const GNOME_INTERFACE: &str = "org.gnome.desktop.interface";
/// Plasma's `kdeglobals` `[General]` group, as the portal relays it.
const KDE_GENERAL: &str = "org.kde.kdeglobals.General";
/// Plasma's `kdeglobals` `[KDE]` group, as the portal relays it.
const KDE_KDE: &str = "org.kde.kdeglobals.KDE";

/// The namespaces the window reads and follows.
pub const NAMESPACES: [&str; 4] = [APPEARANCE, GNOME_INTERFACE, KDE_GENERAL, KDE_KDE];

/// The settings the rules read, by namespace and key; everything else a namespace holds is
/// dropped as it arrives.
pub const KEYS: [(&str, &str); 7] = [
    (APPEARANCE, "color-scheme"),
    (APPEARANCE, "contrast"),
    (APPEARANCE, "reduced-motion"),
    (GNOME_INTERFACE, "enable-animations"),
    (GNOME_INTERFACE, "text-scaling-factor"),
    (KDE_GENERAL, "font"),
    (KDE_KDE, "AnimationDurationFactor"),
];

/// Plasma's default general font size, in points: a font of this size is a text scale of 1.
const KDE_DEFAULT_POINT_SIZE: f64 = 10.0;

/// The text scale's bounds (DESIGN §3.2).
const MIN_TEXT_SCALE: f64 = 1.0;
const MAX_TEXT_SCALE: f64 = 2.0;

/// How long the portal may take to answer before the window goes on without it.
const PORTAL_TIMEOUT: Duration = Duration::from_secs(5);

/// Light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scheme {
    /// The portal said nothing: follow Qt's platform theme.
    #[default]
    Unknown,
    /// Light.
    Light,
    /// Dark.
    Dark,
}

/// How the window should look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Appearance {
    /// Light or dark.
    pub scheme: Scheme,
    /// The user asked for high contrast.
    pub high_contrast: bool,
    /// The user asked for less motion.
    pub reduced_motion: bool,
    /// The factor every text size is multiplied by, 1.0–2.0.
    pub text_scale: f64,
}

impl Default for Appearance {
    /// What the window uses until the portal answers, and when it never does.
    fn default() -> Self {
        Self {
            scheme: Scheme::Unknown,
            high_contrast: false,
            reduced_motion: false,
            text_scale: MIN_TEXT_SCALE,
        }
    }
}

/// Which desktop's settings decide where the portal relays more than one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    /// KDE Plasma.
    Plasma,
    /// GNOME and every other desktop.
    Other,
}

impl Desktop {
    /// The desktop named by `XDG_CURRENT_DESKTOP`, a colon-separated list such as
    /// `ubuntu:GNOME` or `KDE`.
    #[must_use]
    pub fn from_current_desktop(value: Option<&str>) -> Self {
        let is_plasma =
            value.is_some_and(|list| list.split(':').any(|name| name.eq_ignore_ascii_case("KDE")));
        if is_plasma { Self::Plasma } else { Self::Other }
    }

    /// The desktop this process runs on.
    #[must_use]
    pub fn current() -> Self {
        Self::from_current_desktop(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref())
    }
}

/// One setting's value, in the types the portal uses.
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    /// `u`
    U32(u32),
    /// `i`
    I32(i32),
    /// `b`
    Bool(bool),
    /// `d`
    F64(f64),
    /// `s`; Plasma's portal sends every `kdeglobals` value as text.
    Text(String),
    /// Any other type; never used by the rules.
    Other,
}

impl Setting {
    /// The setting a D-Bus value holds, looking through variants nested in variants (some
    /// portal versions wrap values twice).
    #[must_use]
    pub fn from_value(value: &Variant<'_>) -> Self {
        match value {
            Variant::U32(number) => Self::U32(*number),
            Variant::I32(number) => Self::I32(*number),
            Variant::Bool(flag) => Self::Bool(*flag),
            Variant::F64(number) => Self::F64(*number),
            Variant::Str(text) => Self::Text(text.as_str().to_owned()),
            Variant::Variant(inner) => Self::from_value(inner),
            _ => Self::Other,
        }
    }

    fn as_u32(&self) -> Option<u32> {
        match self {
            Self::U32(number) => Some(*number),
            Self::I32(number) => u32::try_from(*number).ok(),
            Self::Text(text) => text.trim().parse().ok(),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(flag) => Some(*flag),
            Self::Text(text) => match text.trim() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::F64(number) => Some(*number),
            Self::U32(number) => Some(f64::from(*number)),
            Self::I32(number) => Some(f64::from(*number)),
            Self::Text(text) => text.trim().parse().ok(),
            _ => None,
        }
    }

    fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }
}

/// The portal's settings the window follows, by namespace and key: only those in [`KEYS`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    values: HashMap<(&'static str, &'static str), Setting>,
}

impl Settings {
    /// Settings from a `ReadAll` answer.
    #[must_use]
    pub fn from_read_all(answer: &HashMap<String, HashMap<String, OwnedVariant>>) -> Self {
        let mut settings = Self::default();
        for (namespace, keys) in answer {
            for (key, value) in keys {
                settings.set(namespace, key, Setting::from_value(value));
            }
        }
        settings
    }

    /// Records one setting, as a `SettingChanged` signal reports it. Settings the rules do
    /// not read (any not in [`KEYS`]) are ignored.
    pub fn set(&mut self, namespace: &str, key: &str, value: Setting) {
        if let Some(&pair) = KEYS
            .iter()
            .find(|(known_namespace, known_key)| *known_namespace == namespace && *known_key == key)
        {
            self.values.insert(pair, value);
        }
    }

    fn get(&self, namespace: &'static str, key: &'static str) -> Option<&Setting> {
        self.values.get(&(namespace, key))
    }

    /// How the window should look on `desktop` with these settings.
    #[must_use]
    pub fn appearance(&self, desktop: Desktop) -> Appearance {
        let scheme = match self
            .get(APPEARANCE, "color-scheme")
            .and_then(Setting::as_u32)
        {
            Some(1) => Scheme::Dark,
            Some(0 | 2) => Scheme::Light,
            _ => Scheme::Unknown,
        };
        let high_contrast = self.get(APPEARANCE, "contrast").and_then(Setting::as_u32) == Some(1);
        let reduced_motion = match self
            .get(APPEARANCE, "reduced-motion")
            .and_then(Setting::as_u32)
        {
            Some(value) => value == 1,
            None => match desktop {
                Desktop::Plasma => self
                    .get(KDE_KDE, "AnimationDurationFactor")
                    .and_then(Setting::as_f64)
                    .is_some_and(|factor| factor <= 0.0),
                Desktop::Other => {
                    self.get(GNOME_INTERFACE, "enable-animations")
                        .and_then(Setting::as_bool)
                        == Some(false)
                }
            },
        };
        let text_scale = match desktop {
            Desktop::Plasma => self
                .get(KDE_GENERAL, "font")
                .and_then(Setting::as_text)
                .and_then(kde_font_point_size)
                .map(|size| size / KDE_DEFAULT_POINT_SIZE),
            Desktop::Other => self
                .get(GNOME_INTERFACE, "text-scaling-factor")
                .and_then(Setting::as_f64),
        };
        Appearance {
            scheme,
            high_contrast,
            reduced_motion,
            text_scale: clamp_text_scale(text_scale),
        }
    }
}

/// The point size in a Qt font description as Plasma stores it: `Family,10,-1,5,400,…`.
/// `None` when the font is given in pixels (point size -1) or the text does not parse.
fn kde_font_point_size(description: &str) -> Option<f64> {
    let size: f64 = description.split(',').nth(1)?.trim().parse().ok()?;
    (size > 0.0).then_some(size)
}

fn clamp_text_scale(scale: Option<f64>) -> f64 {
    match scale {
        Some(scale) if scale.is_finite() => scale.clamp(MIN_TEXT_SCALE, MAX_TEXT_SCALE),
        _ => MIN_TEXT_SCALE,
    }
}

/// The Settings portal, as the window uses it.
#[zbus::proxy(
    interface = "org.freedesktop.portal.Settings",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
trait Portal {
    /// Every setting in `namespaces`.
    fn read_all(
        &self,
        namespaces: &[&str],
    ) -> zbus::Result<HashMap<String, HashMap<String, OwnedVariant>>>;

    /// A setting changed.
    #[zbus(signal)]
    fn setting_changed(&self, namespace: &str, key: &str, value: Variant<'_>) -> zbus::Result<()>;
}

/// Follows the portal's settings. Dropping it stops following.
#[derive(Debug)]
pub struct Watch {
    task: JoinHandle<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Watch {
    /// Starts reading the portal on `bus` and calls `report` with the appearance once it
    /// answers and again on every change, on the runtime's thread. Without a portal, `report`
    /// is never called and the window keeps [`Appearance::default`].
    pub fn spawn<F>(runtime: &Handle, bus: Bus, desktop: Desktop, report: F) -> Self
    where
        F: Fn(Appearance) + Send + 'static,
    {
        let task = runtime.spawn(async move {
            if let Err(error) = follow(bus, desktop, report).await {
                info!(
                    error = %chain(&error),
                    "the Settings portal is not available; following Qt's platform theme"
                );
            }
        });
        Self { task }
    }
}

async fn follow<F>(bus: Bus, desktop: Desktop, report: F) -> zbus::Result<()>
where
    F: Fn(Appearance),
{
    let connection = match bus {
        Bus::Session => Connection::session().await?,
        Bus::Address(address) => {
            zbus::connection::Builder::address(address.as_str())
                .build()
                .await?
        }
    };
    let portal = PortalProxy::builder(&connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    // Subscribe first, so a change made while the settings are read is not missed.
    let mut changes = portal.receive_setting_changed().await?;
    let answer = tokio::time::timeout(PORTAL_TIMEOUT, portal.read_all(&NAMESPACES))
        .await
        .map_err(|_| zbus::Error::Failure("the portal did not answer in time".to_owned()))??;
    let mut settings = Settings::from_read_all(&answer);
    let mut current = settings.appearance(desktop);
    debug!(?current, "appearance from the Settings portal");
    report(current);

    while let Some(signal) = changes.next().await {
        let Ok(arguments) = signal.args() else {
            continue;
        };
        settings.set(
            arguments.namespace(),
            arguments.key(),
            Setting::from_value(arguments.value()),
        );
        let next = settings.appearance(desktop);
        if next != current {
            debug!(?next, "appearance changed");
            current = next;
            report(current);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn settings(entries: &[(&str, &str, Setting)]) -> Settings {
        let mut settings = Settings::default();
        for (namespace, key, value) in entries {
            settings.set(namespace, key, value.clone());
        }
        settings
    }

    #[test]
    fn the_colour_scheme_follows_the_portal() {
        let scheme = |value: u32| {
            settings(&[(APPEARANCE, "color-scheme", Setting::U32(value))])
                .appearance(Desktop::Other)
                .scheme
        };
        assert_eq!(scheme(0), Scheme::Light);
        assert_eq!(scheme(1), Scheme::Dark);
        assert_eq!(scheme(2), Scheme::Light);
        assert_eq!(scheme(7), Scheme::Unknown);
        assert_eq!(
            Settings::default().appearance(Desktop::Other),
            Appearance::default()
        );
    }

    #[test]
    fn high_contrast_and_reduced_motion_come_from_the_appearance_namespace_first() {
        let appearance = settings(&[
            (APPEARANCE, "contrast", Setting::U32(1)),
            (APPEARANCE, "reduced-motion", Setting::U32(1)),
            (GNOME_INTERFACE, "enable-animations", Setting::Bool(true)),
        ])
        .appearance(Desktop::Other);
        assert!(appearance.high_contrast);
        assert!(appearance.reduced_motion);

        let appearance = settings(&[
            (APPEARANCE, "reduced-motion", Setting::U32(0)),
            (GNOME_INTERFACE, "enable-animations", Setting::Bool(false)),
        ])
        .appearance(Desktop::Other);
        assert!(!appearance.reduced_motion);
    }

    #[test]
    fn without_the_key_each_desktop_says_whether_animations_are_off() {
        let gnome = settings(&[(GNOME_INTERFACE, "enable-animations", Setting::Bool(false))]);
        assert!(gnome.appearance(Desktop::Other).reduced_motion);
        assert!(!gnome.appearance(Desktop::Plasma).reduced_motion);

        let plasma = settings(&[(
            KDE_KDE,
            "AnimationDurationFactor",
            Setting::Text("0".into()),
        )]);
        assert!(plasma.appearance(Desktop::Plasma).reduced_motion);
        let plasma = settings(&[(
            KDE_KDE,
            "AnimationDurationFactor",
            Setting::Text("0.5".into()),
        )]);
        assert!(!plasma.appearance(Desktop::Plasma).reduced_motion);
    }

    #[test]
    fn the_text_scale_is_the_desktops_and_clamped() {
        let kde = |font: &str| {
            settings(&[(KDE_GENERAL, "font", Setting::Text(font.to_owned()))])
                .appearance(Desktop::Plasma)
                .text_scale
        };
        assert!((kde("Noto Sans,10,-1,5,400,0,0,0,0,0,0,0,0,0,0,1") - 1.0).abs() < 1e-9);
        assert!((kde("Noto Sans,12,-1,5,400,0,0,0,0,0,0,0,0,0,0,1") - 1.2).abs() < 1e-9);
        assert!((kde("Noto Sans,8,-1,5,400,0,0,0,0,0,0,0,0,0,0,1") - 1.0).abs() < 1e-9);
        assert!((kde("Noto Sans,40,-1,5,400") - 2.0).abs() < 1e-9);
        assert!((kde("Noto Sans,-1,14,5,400") - 1.0).abs() < 1e-9);
        assert!((kde("garbage") - 1.0).abs() < 1e-9);

        let gnome = |factor: f64| {
            settings(&[(GNOME_INTERFACE, "text-scaling-factor", Setting::F64(factor))])
                .appearance(Desktop::Other)
                .text_scale
        };
        assert!((gnome(1.25) - 1.25).abs() < 1e-9);
        assert!((gnome(0.8) - 1.0).abs() < 1e-9);
        assert!((gnome(f64::NAN) - 1.0).abs() < 1e-9);
        assert!((gnome(f64::INFINITY) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn plasma_is_recognised_in_the_desktop_list() {
        assert_eq!(Desktop::from_current_desktop(Some("KDE")), Desktop::Plasma);
        assert_eq!(
            Desktop::from_current_desktop(Some("foo:kde")),
            Desktop::Plasma
        );
        assert_eq!(
            Desktop::from_current_desktop(Some("ubuntu:GNOME")),
            Desktop::Other
        );
        assert_eq!(Desktop::from_current_desktop(None), Desktop::Other);
    }

    #[test]
    fn values_are_read_through_nested_variants_and_other_namespaces_are_ignored() {
        let nested = Variant::Variant(Box::new(Variant::U32(1)));
        assert_eq!(Setting::from_value(&nested), Setting::U32(1));
        let mut settings = Settings::default();
        settings.set("org.example.other", "color-scheme", Setting::U32(1));
        settings.set(
            APPEARANCE,
            "accent-color",
            Setting::Text("x".repeat(1 << 20)),
        );
        settings.set(KDE_GENERAL, "Name", Setting::Text("anything".to_owned()));
        assert_eq!(settings, Settings::default());
        settings.set(APPEARANCE, "color-scheme", Setting::U32(1));
        assert_eq!(settings.values.len(), 1);
    }

    #[test]
    fn a_read_all_answer_is_taken_whole() {
        let mut appearance = HashMap::new();
        appearance.insert("color-scheme".to_owned(), OwnedVariant::from(1_u32));
        appearance.insert("contrast".to_owned(), OwnedVariant::from(1_u32));
        let mut answer = HashMap::new();
        answer.insert(APPEARANCE.to_owned(), appearance);
        let result = Settings::from_read_all(&answer).appearance(Desktop::Other);
        assert_eq!(result.scheme, Scheme::Dark);
        assert!(result.high_contrast);
    }

    proptest! {
        #[test]
        fn the_text_scale_is_always_within_bounds(factor in any::<f64>(), size in any::<i32>()) {
            let gnome = settings(&[(GNOME_INTERFACE, "text-scaling-factor", Setting::F64(factor))])
                .appearance(Desktop::Other)
                .text_scale;
            prop_assert!((MIN_TEXT_SCALE..=MAX_TEXT_SCALE).contains(&gnome));
            let font = format!("Inter,{size},-1,5,400");
            let kde = settings(&[(KDE_GENERAL, "font", Setting::Text(font))])
                .appearance(Desktop::Plasma)
                .text_scale;
            prop_assert!((MIN_TEXT_SCALE..=MAX_TEXT_SCALE).contains(&kde));
        }
    }
}
