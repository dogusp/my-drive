// The window cannot reach the session bus, so it cannot reach the daemon at all.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    // **Try again** was pressed and the answer has not come yet.
    property bool retrying: false

    signal retryRequested()

    busy: retrying
    iconName: "unplug"
    tone: Theme.Danger
    title: "my-drive can't be reached"
    body: "The window talks to the part of my-drive that syncs over your session's message bus, and the bus can't be reached."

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
