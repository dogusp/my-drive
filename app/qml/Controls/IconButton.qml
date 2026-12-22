// A button that is only an icon (DESIGN §12.4): a `pointerTarget` square with a tooltip, whose
// text is also its accessible name.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.AbstractButton {
    id: control

    required property string iconName

    implicitWidth: Theme.pointerTarget
    implicitHeight: Theme.pointerTarget
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus
    opacity: enabled ? 1 : Theme.disabledOpacity

    Keys.onReturnPressed: event => { if (!event.isAutoRepeat) clicked() }
    Keys.onEnterPressed: event => { if (!event.isAutoRepeat) clicked() }

    contentItem: Item {
        Icon {
            anchors.centerIn: parent
            name: control.iconName
        }
    }

    background: Rectangle {
        radius: Theme.radiusControl
        color: control.down ? Theme.pressedOverlay
            : (control.hovered ? Theme.hoverOverlay : Theme.none)

        FocusRing {
            objectName: "focusRing"
            target: control
        }
    }

    ToolTip {
        text: control.text
        visible: control.hovered || control.visualFocus
    }

    Accessible.role: Accessible.Button
    Accessible.name: text
}
