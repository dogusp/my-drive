// The status icon circle of page headers and error pages (DESIGN §3.3 `statusCircle`): the
// tone's tint behind its icon in the tone's colour.
import QtQuick
import io.github.dogusp.MyDrive

Rectangle {
    id: circle

    required property string iconName
    // One of Theme.Tone.
    property int tone: Theme.Accent

    implicitWidth: Theme.statusCircle
    implicitHeight: Theme.statusCircle
    radius: width / 2
    color: Theme.toneTint(tone)
    border.color: Theme.toneLine(tone)
    border.width: Theme.lineWidth
    Accessible.ignored: true

    Icon {
        anchors.centerIn: parent
        name: circle.iconName
        size: Theme.iconStatus
        color: Theme.toneColour(circle.tone)
    }
}
