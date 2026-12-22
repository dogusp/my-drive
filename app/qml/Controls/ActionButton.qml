// A button the Rust side describes (`Button` in app/src/accounts/view.rs): its words, whether
// its work is under way, and the name of what it asks for. Without words it is not there.
import QtQuick
import io.github.dogusp.MyDrive

Button {
    id: control

    // `{text, action, busy}`.
    required property var spec

    signal requested(string action)

    // Whether it is there at all. A parent that hides with its buttons goes by this: `visible`
    // is false for every child of a hidden parent, which would then never show again.
    readonly property bool wanted: text !== ""

    visible: wanted
    // In a row that wraps (Flow), a long text at a large size wraps instead of leaving the row.
    // In a layout, the layout decides.
    width: parent ? Math.min(implicitWidth, parent.width) : implicitWidth
    text: spec?.text ?? ""
    busy: spec?.busy ?? false
    onClicked: if (!busy) requested(spec.action)
}
