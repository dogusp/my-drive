// Every colour, size, radius, spacing, font and duration the window uses (DESIGN §3, §12, §13).
// Views and controls read these and never write a value of their own.
//
// Light or dark, high contrast, reduced motion and the text scale come from `Appearance`, which
// the Rust side keeps in step with the Settings portal. `choice`, `highContrast`, `reducedMotion`
// and `textScale` are writable only so that Settings › General (later) and the QML tests can set
// them; views never write them.
pragma Singleton

import QtQuick
import io.github.dogusp.MyDrive

QtObject {
    id: theme

    // ---- Inputs ---------------------------------------------------------------------------

    enum Choice {
        FollowSystem,
        Light,
        Dark
    }

    property int choice: Theme.FollowSystem
    property bool highContrast: Appearance.highContrast
    property bool reducedMotion: Appearance.reducedMotion
    property real textScale: Appearance.textScale

    // The portal decides; when it says nothing, Qt's platform theme does.
    readonly property bool systemDark: Appearance.scheme === Appearance.Dark
        || (Appearance.scheme === Appearance.Unknown
            && Qt.styleHints.colorScheme === Qt.ColorScheme.Dark)
    readonly property bool dark: choice === Theme.Dark
        || (choice === Theme.FollowSystem && systemDark)

    // ---- Colour (DESIGN §3.1) -------------------------------------------------------------

    readonly property color ground: dark ? "#1A1C20" : "#F4F5F7"
    readonly property color surface: dark ? "#202328" : "#FFFFFF"
    readonly property color field: dark ? "#2A2E34" : "#FFFFFF"
    readonly property color subtle: dark ? "#2A2E34" : "#F0F2F5"
    readonly property color control: dark ? "#7A808B" : "#7D838E"
    readonly property color line: highContrast ? control : (dark ? "#30343B" : "#E2E4E9")
    readonly property color divider: highContrast ? control : (dark ? "#2C3036" : "#EDEEF1")
    readonly property color lineStrong: highContrast ? control : (dark ? "#4A505A" : "#C9CDD5")
    readonly property color text: dark ? "#ECEDEF" : "#1B1C1F"
    readonly property color textSoft: dark ? "#D5D8DD" : "#2E3138"
    readonly property color muted: highContrast ? textSoft : (dark ? "#A3A8B1" : "#5B606A")
    readonly property color accent: dark ? "#7EA2FF" : "#2457D6"
    readonly property color accentHover: dark ? "#96B4FF" : "#1B44A8"
    readonly property color accentPressed: dark ? "#6B8FEB" : "#163A8F"
    // DESIGN's `onAccent`. QML reads a name made of "on" and a capital letter as a signal
    // handler, so the token cannot keep that name here.
    readonly property color textOnAccent: dark ? "#0E1730" : "#FFFFFF"
    readonly property color link: dark ? "#8FB0FF" : "#2457D6"
    readonly property color linkHover: dark ? "#B5CBFF" : "#1B44A8"
    readonly property color selected: dark ? "#26324F" : "#E3EAFB"
    readonly property color success: dark ? "#4CC38A" : "#1E8A4C"
    readonly property color warning: dark ? "#F0A54A" : "#A65A00"
    readonly property color danger: dark ? "#FF8A7A" : "#C2362B"
    readonly property color successTint: dark ? "#18271F" : "#E3F3EA"
    readonly property color successLine: dark ? "#3A6B52" : "#A8D5BA"
    readonly property color accentTint: dark ? "#22304E" : "#E3EAFB"
    readonly property color accentLine: dark ? "#3B5285" : "#B7C8F2"
    readonly property color warningTint: dark ? "#3A2C17" : "#FBF0E1"
    readonly property color warningLine: dark ? "#6B5129" : "#E8C79A"
    readonly property color dangerTint: dark ? "#3B1E1B" : "#FCEBE9"
    readonly property color dangerLine: dark ? "#6E3A34" : "#EDB7B1"
    readonly property color hoverOverlay: Qt.rgba(text.r, text.g, text.b, 0.06)
    readonly property color pressedOverlay: Qt.rgba(text.r, text.g, text.b, 0.12)
    readonly property color scrim: Qt.rgba(0, 0, 0, dark ? 0.5 : 0.32)
    readonly property color shadow: Qt.rgba(0, 0, 0, dark ? 0.5 : 0.28)
    // The neutral avatar (DESIGN §4.2).
    readonly property color avatarFill: dark ? lineStrong : muted
    readonly property color textOnAvatar: dark && !highContrast ? text : surface
    // How far down a shadow falls and how far it spreads (DESIGN §3.1, `shadow`).
    readonly property int shadowOffset: 12
    readonly property int shadowBlur: 40
    // Nothing drawn: the fill of shapes that are only stroked.
    readonly property color none: "transparent"

    // The tones a status circle or banner can take (DESIGN §12.11).
    enum Tone {
        Accent,
        Success,
        Warning,
        Danger,
        Muted
    }

    // The tone the Rust side names (`Tone` in app/src/accounts/view.rs).
    function toneNamed(name) {
        switch (name) {
        case "accent": return Theme.Accent
        case "warning": return Theme.Warning
        case "danger": return Theme.Danger
        default: return Theme.Muted
        }
    }

    function toneColour(tone) {
        switch (tone) {
        case Theme.Success: return success
        case Theme.Warning: return warning
        case Theme.Danger: return danger
        case Theme.Muted: return muted
        default: return accent
        }
    }

    function toneTint(tone) {
        switch (tone) {
        case Theme.Success: return successTint
        case Theme.Warning: return warningTint
        case Theme.Danger: return dangerTint
        case Theme.Muted: return subtle
        default: return accentTint
        }
    }

    function toneLine(tone) {
        switch (tone) {
        case Theme.Success: return successLine
        case Theme.Warning: return warningLine
        case Theme.Danger: return dangerLine
        case Theme.Muted: return line
        default: return accentLine
        }
    }

    // ---- Type (DESIGN §3.2) ---------------------------------------------------------------

    enum TextStyle {
        Title,
        DialogTitle,
        Heading,
        Body,
        Small,
        Caption,
        Label
    }

    readonly property string fontFamily: "Inter"

    // Bundled, so text measures the same on every distribution (DESIGN §2).
    readonly property list<QtObject> fonts: [
        FontLoader { source: Qt.resolvedUrl("../resources/fonts/Inter-Regular.ttf") },
        FontLoader { source: Qt.resolvedUrl("../resources/fonts/Inter-SemiBold.ttf") },
        FontLoader { source: Qt.resolvedUrl("../resources/fonts/Inter-Bold.ttf") }
    ]

    // Size, regular weight, strong weight and line height of each style, at a text scale of 1.
    readonly property var textStyles: ({
        [Theme.Title]: { size: 24, weight: Font.Bold, strongWeight: Font.Bold, line: 30 },
        [Theme.DialogTitle]: { size: 18, weight: Font.Bold, strongWeight: Font.Bold, line: 24 },
        [Theme.Heading]: { size: 15, weight: Font.Bold, strongWeight: Font.DemiBold, line: 20 },
        [Theme.Body]: { size: 14, weight: Font.Normal, strongWeight: Font.DemiBold, line: 20 },
        [Theme.Small]: { size: 13, weight: Font.Normal, strongWeight: Font.DemiBold, line: 18 },
        [Theme.Caption]: { size: 12, weight: Font.Normal, strongWeight: Font.DemiBold, line: 16 },
        [Theme.Label]: { size: 11, weight: Font.DemiBold, strongWeight: Font.DemiBold, line: 14 }
    })

    // Upper case and 0.06 em tracking for the `label` style.
    readonly property real labelTracking: 0.06

    function scaled(value) {
        return Math.round(value * textScale)
    }

    // The font of a text style; `strong` picks the heavier weight the style allows (names,
    // buttons, card labels); `tabular` lines figures up in columns.
    function font(style, strong, tabular) {
        const spec = textStyles[style] ?? textStyles[Theme.Body]
        const size = scaled(spec.size)
        return Qt.font({
            family: fontFamily,
            pixelSize: size,
            weight: strong ? spec.strongWeight : spec.weight,
            capitalization: style === Theme.Label ? Font.AllUppercase : Font.MixedCase,
            letterSpacing: style === Theme.Label ? labelTracking * size : 0,
            features: tabular ? { "tnum": 1 } : {}
        })
    }

    function lineHeight(style) {
        return scaled((textStyles[style] ?? textStyles[Theme.Body]).line)
    }

    // ---- Spacing, sizes, radius (DESIGN §3.3) ---------------------------------------------

    readonly property int space1: 4
    readonly property int space2: 8
    readonly property int space3: 12
    readonly property int space4: 16
    readonly property int space5: 20
    readonly property int space6: 24
    readonly property int space7: 28
    readonly property int space8: 32
    readonly property int pagePaddingVertical: space7
    readonly property int pagePaddingHorizontal: space8
    readonly property int paragraphWidth: 560
    readonly property int controlHeight: 38
    readonly property int statusCircle: 52
    readonly property int flowWidth: 480
    readonly property int flowTopOffset: 64
    readonly property int sidebarWidth: 236
    readonly property int rowHeight: 48
    readonly property int rowHeightCompact: 40
    readonly property int settingsRowMin: 56
    readonly property int avatar: 32
    readonly property int statusDot: 8
    readonly property int appIconLarge: 64
    readonly property int progressHeight: 6
    readonly property int dialogWidth: 440
    readonly property int dialogWidthWide: 480
    readonly property int toastMaxWidth: 480
    readonly property int tabUnderline: 2
    // The lines a box of details shows before it scrolls (DESIGN §5.2).
    readonly property int detailsLines: 12
    readonly property int scrollBarWidth: 6
    // The dash and the gap of a dashed border, in line widths.
    readonly property list<real> dashes: [4, 3]
    readonly property int radiusControl: 8
    readonly property int radiusCard: 10
    readonly property int radiusDialog: 12
    readonly property int radiusProgress: 3
    readonly property int focusRingWidth: highContrast ? 3 : 2
    readonly property int focusRingGap: 2
    readonly property int iconSmall: 16
    readonly property int icon: 20
    readonly property int iconStatus: 28
    readonly property int iconStroke: 2
    // Lucide's grid: every icon's outline is drawn on 24×24.
    readonly property int iconGrid: 24
    readonly property int spinnerSmall: 16
    readonly property int spinnerLarge: 24
    readonly property int spinnerStroke: 2
    // The arc of a turning spinner, in degrees; with reduced motion it stands still as a full
    // ring, which reads as "under way" without moving (DESIGN §12.17).
    readonly property int spinnerArc: reducedMotion ? 360 : 270
    readonly property int pointerTarget: 32
    readonly property real disabledOpacity: 0.45
    readonly property int lineWidth: 1

    // The window (DESIGN §4.1).
    readonly property int windowWidth: 820
    readonly property int windowHeight: 600
    readonly property int windowMinWidth: 640
    readonly property int windowMinHeight: 480
    // Narrower than this, cards stack and a page header's buttons move under its text.
    readonly property int wideLayout: 760

    // ---- Motion (DESIGN §13) --------------------------------------------------------------

    readonly property int fast: 100
    readonly property int base: reducedMotion ? fast : 160
    readonly property int slow: reducedMotion ? fast : 220
    readonly property int spinnerTurn: 1000
    readonly property int easeIn: Easing.InCubic
    readonly property int easeOut: Easing.OutCubic
    readonly property real dialogScaleFrom: reducedMotion ? 1 : 0.98
    // The angle an expander's chevron turns to when it is open.
    readonly property int chevronOpen: 90
    readonly property int slideDistance: reducedMotion ? 0 : 8

    // ---- Other timings (DESIGN §3.5) ------------------------------------------------------

    // How long a toast shows.
    readonly property int undoGrace: 8000
    // How long it shows at least while another one waits.
    readonly property int toastTurn: 3000
    readonly property int toolTipDelay: 600
    // Dialogs take no key for this long after the window was activated (DESIGN §12.14).
    readonly property int keyGuard: 500
}
