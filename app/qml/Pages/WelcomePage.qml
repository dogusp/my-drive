// The first run: no account yet (DESIGN §7.2).
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    required property QtObject accounts

    picture: Qt.resolvedUrl("../../resources/images/app-icon.png")
    title: "Welcome to my-drive"
    body: "my-drive keeps a folder on this computer in step with your OneDrive. It works quietly "
          + "in the background. Anything my-drive removes goes to the trash or the recycle bin "
          + "first."
    // Until syncing exists (DESIGN §15.10).
    detail: "This early version signs in and shows your storage. It doesn't sync files yet."

    // Gives the keyboard focus to the page's first control.
    function land(reason) {
        add.forceActiveFocus(reason)
        return true
    }

    Button {
        id: add

        objectName: "addAccount"
        Layout.alignment: Qt.AlignHCenter
        variant: Button.Primary
        text: "Add account"
        focus: true
        onClicked: page.accounts.act("addAccount")
    }
}
