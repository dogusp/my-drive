//! `IconSet`, the QML singleton the `Icon` control asks for an icon's outline
//! (see [`crate::icons`]).

use cxx_qt_lib::QString;

#[cxx_qt::bridge]
pub(crate) mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        /// Qt's string.
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        /// The bundled icons.
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        type IconSet = super::IconSetRust;

        /// The SVG path data of the icon `name` on a 24×24 grid, or an empty string when there
        /// is no such icon.
        #[qinvokable]
        fn path(self: &IconSet, name: &QString) -> QString;
    }
}

/// The Rust side of `IconSet`; it holds nothing, the icons are static.
#[derive(Default)]
pub struct IconSetRust;

impl qobject::IconSet {
    #[allow(
        clippy::unused_self,
        reason = "an invokable is a method of the QObject; the icons themselves are static"
    )]
    fn path(&self, name: &QString) -> QString {
        let name = name.to_string();
        crate::icons::path_data(&name).map_or_else(
            || {
                tracing::warn!(?name, "the view asked for an icon that is not bundled");
                QString::default()
            },
            QString::from,
        )
    }
}
