// The daemon is not running (DESIGN §4.5): it stopped, was quit, or could not be started. The
// window never starts it again by itself; **Start again** is the one way from here.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    // **Start again** was pressed and the daemon is starting.
    property bool starting: false

    signal startRequested()

    busy: starting
    iconName: "cloud-off"
    tone: Theme.Warning
    title: "my-drive stopped"
    body: "The part of my-drive that syncs in the background isn't running, so nothing is syncing."

    Button {
        id: startAgain

        objectName: "startAgain"
        Layout.alignment: Qt.AlignHCenter
        variant: Button.Primary
        text: page.starting ? "Starting…" : "Start again"
        busy: page.starting
        focus: true
        onClicked: page.startRequested()
    }
}
