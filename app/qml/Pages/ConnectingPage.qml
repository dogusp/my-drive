// While the window connects to the daemon, or starts it when the window opens.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

FocusScope {
    id: page

    readonly property string title: "Connecting to my-drive…"

    Accessible.role: Accessible.Pane
    Accessible.name: title

    ColumnLayout {
        anchors.centerIn: parent
        width: Math.min(Theme.paragraphWidth, page.width - 2 * Theme.pagePaddingHorizontal)
        spacing: Theme.space3

        Spinner {
            Layout.alignment: Qt.AlignHCenter
            size: Theme.spinnerLarge
        }

        Label {
            Layout.fillWidth: true
            text: page.title
            color: Theme.muted
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
        }
    }
}
