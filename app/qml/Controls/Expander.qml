// A quiet button that opens and closes what stands under it (DESIGN §12.16): its chevron turns
// when it is open. What it opens is the view's: bind it to `expanded`.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.AbstractButton {
    id: control

    property bool expanded: false

    implicitWidth: implicitContentWidth + leftPadding + rightPadding
    implicitHeight: Math.max(Theme.controlHeight,
                             implicitContentHeight + topPadding + bottomPadding)
    leftPadding: Theme.space2
    rightPadding: Theme.space3
    topPadding: Theme.space2
    bottomPadding: Theme.space2
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus
    onClicked: expanded = !expanded

    Keys.onReturnPressed: event => { if (!event.isAutoRepeat) clicked() }
    Keys.onEnterPressed: event => { if (!event.isAutoRepeat) clicked() }

    contentItem: Row {
        spacing: Theme.space1

        Icon {
            anchors.verticalCenter: parent.verticalCenter
            name: "chevron-right"
            rotation: control.expanded ? Theme.chevronOpen : 0

            Behavior on rotation {
                enabled: !Theme.reducedMotion
                NumberAnimation { duration: Theme.base; easing.type: Theme.easeOut }
            }
        }

        Label {
            anchors.verticalCenter: parent.verticalCenter
            text: control.text
            strong: true
            color: Theme.textSoft
            Accessible.ignored: true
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

    Accessible.role: Accessible.Button
    Accessible.name: text
    Accessible.expandable: true
    Accessible.expanded: expanded
}
