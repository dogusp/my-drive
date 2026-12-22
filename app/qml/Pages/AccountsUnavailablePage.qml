// The daemon runs but could not read its accounts (DESIGN §4.5): never the welcome page, which
// would invite adding them again.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    required property QtObject accounts

    iconName: "circle-exclamation-point"
    tone: Theme.Danger
    title: "my-drive can't load your accounts"
    body: "Nothing was changed. The part of my-drive that syncs in the background couldn't read "
          + "its list of accounts, so this window shows none rather than an empty list."
    detail: page.accounts.unavailable.detail
    busy: page.accounts.unavailable.retrying

    Button {
        objectName: "tryAgain"
        Layout.alignment: Qt.AlignHCenter
        variant: Button.Primary
        text: page.busy ? "Trying…" : "Try again"
        busy: page.busy
        focus: true
        onClicked: page.accounts.act("loadAccounts")
    }

    Button {
        objectName: "copyDetails"
        Layout.alignment: Qt.AlignHCenter
        variant: Button.Quiet
        text: "Copy details"
        onClicked: page.accounts.act("copyDetails")
    }
}
