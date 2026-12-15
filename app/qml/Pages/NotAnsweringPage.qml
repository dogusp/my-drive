// The daemon owns its name on the bus but does not answer (DESIGN §4.5). Nothing is started
// from here: **Try again** asks it again. The page leaves by itself when the daemon answers or
// another one takes its place.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    // **Try again** was pressed and the answer has not come yet.
    property bool retrying: false

    signal retryRequested()

    busy: retrying
    iconName: "cloud-exclamation-point"
    tone: Theme.Warning
    title: "my-drive isn't answering"
    body: "The part of my-drive that syncs in the background is running but doesn't answer."

    Button {
        objectName: "tryAgain"
        Layout.alignment: Qt.AlignHCenter
        variant: Button.Primary
        text: page.retrying ? "Trying again…" : "Try again"
        busy: page.retrying
        focus: true
        onClicked: page.retryRequested()
    }
}
