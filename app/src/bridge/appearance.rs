//! `Appearance`, the QML singleton `Theme` reads: what the Settings portal says about light or
//! dark, contrast, motion and text size (see [`crate::appearance`]).

use std::pin::Pin;

use cxx_qt::{CxxQtType as _, Threading as _};

use crate::{
    appearance::{Appearance, Desktop, Scheme, Watch},
    connection::Bus,
};

#[cxx_qt::bridge]
pub(crate) mod qobject {
    /// Light or dark, as the portal says (see `crate::appearance::Scheme`).
    #[qenum(Appearance)]
    enum Scheme {
        /// The portal said nothing: follow `Qt.styleHints.colorScheme`.
        Unknown,
        /// Light.
        Light,
        /// Dark.
        Dark,
    }

    extern "RustQt" {
        /// How the window should look on this desktop, followed live.
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        #[qproperty(Scheme, scheme, READ, NOTIFY)]
        #[qproperty(bool, high_contrast, cxx_name = "highContrast", READ, NOTIFY)]
        #[qproperty(bool, reduced_motion, cxx_name = "reducedMotion", READ, NOTIFY)]
        #[qproperty(f64, text_scale, cxx_name = "textScale", READ, NOTIFY)]
        type Appearance = super::AppearanceRust;
    }

    impl cxx_qt::Threading for Appearance {}
    impl cxx_qt::Initialize for Appearance {}
}

/// The Rust side of `Appearance`.
pub struct AppearanceRust {
    scheme: qobject::Scheme,
    high_contrast: bool,
    reduced_motion: bool,
    text_scale: f64,
    watch: Option<Watch>,
}

impl Default for AppearanceRust {
    fn default() -> Self {
        let appearance = Appearance::default();
        Self {
            scheme: qt_scheme(appearance.scheme),
            high_contrast: appearance.high_contrast,
            reduced_motion: appearance.reduced_motion,
            text_scale: appearance.text_scale,
            watch: None,
        }
    }
}

impl cxx_qt::Initialize for qobject::Appearance {
    fn initialize(mut self: Pin<&mut Self>) {
        let thread = self.qt_thread();
        match crate::runtime::handle() {
            Ok(runtime) => {
                let watch = Watch::spawn(&runtime, Bus::Session, Desktop::current(), move |next| {
                    // Fails only when the singleton is gone, as the window closes.
                    let _ = thread.queue(move |object| object.apply(next));
                });
                self.as_mut().rust_mut().watch = Some(watch);
            }
            // The defaults stand: Qt's platform theme decides light or dark.
            Err(error) => tracing::error!(
                error = %my_drive_log::chain(&error),
                "cannot follow the desktop's appearance"
            ),
        }
    }
}

impl qobject::Appearance {
    fn apply(mut self: Pin<&mut Self>, next: Appearance) {
        let scheme = qt_scheme(next.scheme);
        if self.scheme != scheme {
            self.as_mut().rust_mut().scheme = scheme;
            self.as_mut().scheme_changed();
        }
        if self.high_contrast != next.high_contrast {
            self.as_mut().rust_mut().high_contrast = next.high_contrast;
            self.as_mut().high_contrast_changed();
        }
        if self.reduced_motion != next.reduced_motion {
            self.as_mut().rust_mut().reduced_motion = next.reduced_motion;
            self.as_mut().reduced_motion_changed();
        }
        if (self.text_scale - next.text_scale).abs() > f64::EPSILON {
            self.as_mut().rust_mut().text_scale = next.text_scale;
            self.as_mut().text_scale_changed();
        }
    }
}

fn qt_scheme(scheme: Scheme) -> qobject::Scheme {
    match scheme {
        Scheme::Unknown => qobject::Scheme::Unknown,
        Scheme::Light => qobject::Scheme::Light,
        Scheme::Dark => qobject::Scheme::Dark,
    }
}
