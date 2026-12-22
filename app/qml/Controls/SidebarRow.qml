// An account in the sidebar (DESIGN §4.2): its avatar, name, state and dot.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.AbstractButton {
    id: row

    required property string name
    required property string initial
    required property string stateText
    // A tone's name.
    required property string dot
    required property string spoken
    property bool selected: false

    text: name
    implicitHeight: Math.max(Theme.scaled(Theme.rowHeight),
                             lines.implicitHeight + 2 * Theme.space1)
    leftPadding: Theme.space3
    rightPadding: Theme.space3
    hoverEnabled: true

    contentItem: Item {
        Avatar {
            id: avatar

            anchors.verticalCenter: parent.verticalCenter
            initial: row.initial
            selected: row.selected
        }

        Column {
            id: lines

            anchors.left: avatar.right
            anchors.right: circle.left
            anchors.leftMargin: Theme.space3
            anchors.rightMargin: Theme.space2
            anchors.verticalCenter: parent.verticalCenter

            Label {
                id: nameLabel

                width: parent.width
                text: row.name
                strong: true
                elide: Text.ElideRight
                Accessible.ignored: true
            }

            Label {
                id: stateLabel

                objectName: "stateLine"
                width: parent.width
                text: row.stateText
                textStyle: Theme.Caption
                color: Theme.muted
                elide: Text.ElideRight
                Accessible.ignored: true
            }
        }

        Rectangle {
            id: circle

            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            width: Theme.statusDot
            height: Theme.statusDot
            radius: width / 2
            color: Theme.toneColour(Theme.toneNamed(row.dot))
        }
    }

    background: Rectangle {
        radius: Theme.radiusControl
        color: row.selected ? Theme.selected : Theme.none

        Rectangle {
            anchors.fill: parent
            radius: parent.radius
            color: row.down ? Theme.pressedOverlay
                : (row.hovered ? Theme.hoverOverlay : Theme.none)
        }

        FocusRing {
            objectName: "focusRing"
            target: row
            inside: true
        }
    }

    ToolTip {
        text: stateLabel.truncated ? row.name + "\n" + row.stateText : row.name
        visible: (nameLabel.truncated || stateLabel.truncated) && (row.hovered || row.visualFocus)
    }

    Accessible.role: Accessible.ListItem
    Accessible.name: spoken
    Accessible.selectable: true
    Accessible.selected: selected
}
