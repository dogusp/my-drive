// A link: `small` 600 text in the link colour, underlined while the pointer is on it or it has
// the focus. It opens an address outside the window when it has one (`address`, its tooltip and
// accessible description), or something in it.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.AbstractButton {
    id: control

    // Where it leads, when that is outside the window.
    property string address

    implicitWidth: implicitContentWidth
    implicitHeight: Math.max(Theme.pointerTarget, implicitContentHeight)
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus
    opacity: enabled ? 1 : Theme.disabledOpacity

    Keys.onReturnPressed: event => { if (!event.isAutoRepeat) clicked() }
    Keys.onEnterPressed: event => { if (!event.isAutoRepeat) clicked() }

    contentItem: Label {
        text: control.text
        textStyle: Theme.Small
        strong: true
        underlined: control.hovered || control.visualFocus
        color: control.hovered ? Theme.linkHover : Theme.link
        Accessible.ignored: true
    }

    background: Item {
        FocusRing {
            objectName: "focusRing"
            target: control
        }
    }

    ToolTip {
        text: control.address
        visible: control.address !== "" && (control.hovered || control.visualFocus)
    }

    Accessible.role: Accessible.Link
    Accessible.name: text
    Accessible.description: address
}
