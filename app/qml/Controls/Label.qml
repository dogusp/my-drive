// Text in one of Theme's text styles. Plain text always: names and messages may come from
// outside and must never be read as markup (DESIGN §14, ARCHITECTURE §10).
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.Label {
    id: control

    // One of Theme.TextStyle.
    property int textStyle: Theme.Body
    // The style's heavier weight: names, buttons, card labels.
    property bool strong: false
    // Tabular figures, for versions, sizes and counts that line up.
    property bool tabular: false
    // Underlined, for links. Never `font.underline` from outside: setting one part of the font
    // there replaces this whole font with the desktop's.
    property bool underlined: false

    textFormat: Text.PlainText
    color: Theme.text
    font: {
        const font = Theme.font(textStyle, strong, tabular)
        font.underline = underlined
        return font
    }
    lineHeightMode: Text.FixedHeight
    lineHeight: Theme.lineHeight(textStyle)
    verticalAlignment: Text.AlignVCenter

    Accessible.role: Accessible.StaticText
    Accessible.name: text
}
