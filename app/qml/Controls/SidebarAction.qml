// **Add account** and **Settings** in the sidebar (DESIGN §4.2): an icon, the words and, at the
// right, the shortcut.
import QtQuick
import QtQuick.Shapes
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.AbstractButton {
    id: control

    required property string iconName
    // The keys that do the same, as shown and spoken; empty for none.
    property string shortcut
    property bool dashed: false
    // Its page shows.
    property bool selected: false

    implicitHeight: Math.max(Theme.scaled(Theme.controlHeight),
                             words.implicitHeight + 2 * Theme.space2)
    leftPadding: Theme.space3
    rightPadding: Theme.space3
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus

    Keys.onReturnPressed: event => { if (!event.isAutoRepeat) clicked() }
    Keys.onEnterPressed: event => { if (!event.isAutoRepeat) clicked() }

    contentItem: Item {
        Icon {
            id: icon

            anchors.verticalCenter: parent.verticalCenter
            name: control.iconName
        }

        Label {
            id: words

            anchors.left: icon.right
            anchors.right: keys.left
            anchors.leftMargin: Theme.space2
            anchors.verticalCenter: parent.verticalCenter
            text: control.text
            textStyle: Theme.Small
            strong: true
            color: Theme.textSoft
            elide: Text.ElideRight
            Accessible.ignored: true
        }

        Label {
            id: keys

            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            text: control.shortcut
            textStyle: Theme.Caption
            color: Theme.muted
            Accessible.ignored: true
        }
    }

    // Large text can cut the words.
    ToolTip {
        text: control.text
        visible: words.truncated && (control.hovered || control.visualFocus)
    }

    background: Rectangle {
        radius: Theme.radiusControl
        color: control.selected ? Theme.selected : Theme.none

        Rectangle {
            anchors.fill: parent
            radius: parent.radius
            color: control.down ? Theme.pressedOverlay
                : (control.hovered ? Theme.hoverOverlay : Theme.none)
        }

        Shape {
            anchors.fill: parent
            visible: control.dashed
            preferredRendererType: Shape.CurveRenderer

            ShapePath {
                strokeColor: Theme.lineStrong
                strokeWidth: Theme.lineWidth
                strokeStyle: ShapePath.DashLine
                dashPattern: Theme.dashes
                fillColor: Theme.none

                PathRectangle {
                    x: Theme.lineWidth / 2
                    y: Theme.lineWidth / 2
                    width: control.width - Theme.lineWidth
                    height: control.height - Theme.lineWidth
                    radius: Theme.radiusControl
                }
            }
        }

        FocusRing {
            objectName: "focusRing"
            target: control
        }
    }

    Accessible.role: Accessible.Button
    Accessible.name: text
    Accessible.description: shortcut
}
