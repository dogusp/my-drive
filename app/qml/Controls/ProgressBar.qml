// How much of something is done or used (DESIGN §12.9).
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.ProgressBar {
    id: control

    // One of Theme.Tone.
    property int tone: Theme.Accent
    required property string name
    // The value in words, and what goes with it.
    property string description

    implicitHeight: Theme.progressHeight

    contentItem: Item {
        Rectangle {
            objectName: "fill"
            // A little is never nothing: a full round end at least.
            width: control.position > 0
                ? Math.max(height, control.position * parent.width) : 0
            height: parent.height
            radius: Theme.radiusProgress
            color: Theme.toneColour(control.tone)
        }
    }

    background: Rectangle {
        radius: Theme.radiusProgress
        color: Theme.line
    }

    Accessible.role: Accessible.ProgressBar
    Accessible.name: name
    Accessible.description: description
}
