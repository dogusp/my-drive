// A program owns the daemon's name but failed the owner check (DESIGN §4.5, "Not our service";
// ARCHITECTURE §4): the window sends it nothing and says why. Which body shows (A: the check
// proved it isn't our service; B: the check couldn't be made) is decided by the reason, in Rust,
// and given with the detail line. **Try again** checks the owner again and never starts
// anything; the page leaves by itself when the name gets an owner that passes.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    // **Try again** was pressed and the answer has not come yet.
    property bool retrying: false

    signal retryRequested()

    busy: retrying
    iconName: "shield-exclamation-point"
    tone: Theme.Warning
    title: "my-drive can't trust its background service"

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
