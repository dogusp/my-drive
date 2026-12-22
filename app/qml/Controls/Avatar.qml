// An account's letter on a rounded square (DESIGN §4.2).
import QtQuick
import io.github.dogusp.MyDrive

Rectangle {
    id: avatar

    required property string initial
    property bool selected: false

    implicitWidth: Theme.avatar
    implicitHeight: Theme.avatar
    radius: Theme.radiusControl
    color: selected ? Theme.accent : Theme.avatarFill
    Accessible.ignored: true

    Label {
        anchors.centerIn: parent
        text: avatar.initial
        textStyle: Theme.Small
        strong: true
        color: avatar.selected ? Theme.textOnAccent : Theme.textOnAvatar
        Accessible.ignored: true
    }
}
