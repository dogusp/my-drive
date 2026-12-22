// What the window shows while the daemon runs (DESIGN §4.2): the sidebar, one page in the main
// pane, the open dialog and the toast; and the keys that work everywhere (§15.7).
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

FocusScope {
    id: workspace

    // `Accounts`, or a stand-in with its shape.
    required property QtObject accounts
    // The window was activated a moment ago: dialogs take no key yet.
    property bool keysHeld: false

    readonly property bool dialogOpen: accounts.dialog.kind !== ""
    readonly property alias pane: pane
    readonly property alias dialog: dialog
    readonly property alias toast: toast

    // Page Up and Page Down scroll the page from wherever nothing else takes them.
    Keys.onPressed: event => {
        if (event.key !== Qt.Key_PageUp && event.key !== Qt.Key_PageDown)
            return
        if (event.modifiers !== Qt.NoModifier || !pane.item?.scrollPage)
            return
        event.accepted = true
        pane.item.scrollPage(event.key === Qt.Key_PageDown ? 1 : -1)
    }

    component Key: Shortcut {
        enabled: !workspace.dialogOpen
    }

    Key {
        sequences: ["Ctrl+,", "Ctrl+Shift+,"]
        onActivated: workspace.accounts.act("openSettings")
    }
    Key {
        sequences: ["Ctrl+N"]
        onActivated: workspace.accounts.act("addAccount")
    }
    Key {
        sequences: ["F5"]
        onActivated: workspace.accounts.act("checkNow")
    }
    Key {
        sequences: ["Esc", "Alt+Left"]
        // Holding Esc closes a dialog, not the page behind it too.
        autoRepeat: false
        onActivated: workspace.accounts.act("back")
    }
    Key {
        sequences: ["Ctrl+?"]
        onActivated: workspace.accounts.act("shortcuts")
    }
    Key {
        sequences: ["F6", "Shift+F6"]
        onActivated: workspace.changeRegion()
    }
    Key {
        sequences: ["Ctrl+PgDown"]
        enabled: !workspace.dialogOpen && workspace.accounts.screen === "settings"
        onActivated: workspace.accounts.showTab(Math.min(1, workspace.accounts.tab + 1))
    }
    Key {
        sequences: ["Ctrl+PgUp"]
        enabled: !workspace.dialogOpen && workspace.accounts.screen === "settings"
        onActivated: workspace.accounts.showTab(Math.max(0, workspace.accounts.tab - 1))
    }
    Instantiator {
        model: 9

        Shortcut {
            required property int index

            enabled: !workspace.dialogOpen && workspace.accounts.sidebar
            sequence: "Ctrl+" + (index + 1)
            onActivated: {
                workspace.landing = true
                workspace.accounts.showAccount(index)
            }
        }
    }

    // ---- Focus (DESIGN §15.7) ---------------------------------------------------------------

    // What the pane shows; another account is another page.
    readonly property string place: accounts.screen === "account"
        ? "account/" + accounts.account.id : accounts.screen
    property string placeBefore
    // What the pane showed before the add-account flow.
    property string beforeFlow
    // The next page takes the focus even from the sidebar's list.
    property bool landing: false

    onPlaceChanged: Qt.callLater(workspace.arrive)
    Component.onCompleted: Qt.callLater(workspace.arrive)

    function arrive() {
        if (place === placeBefore || place === "loading")
            return
        const from = placeBefore
        placeBefore = place
        if (place === "addAccount")
            beforeFlow = from
        const asked = landing
        landing = false
        if (dialogOpen)
            return
        if (from === "addAccount" && place === beforeFlow && accounts.sidebar) {
            // The setup was cancelled: back to where it was started.
            sidebar.focusAdd(Qt.OtherFocusReason)
        } else if (from === "" && accounts.screen === "account") {
            sidebar.focusAccount(Qt.OtherFocusReason)
        } else if (asked || !(accounts.screen === "account" && sidebar.onAccounts)) {
            workspace.land(Qt.OtherFocusReason)
        }
    }

    // The page's first control, or the account's row where the page has none.
    function land(reason) {
        if (!pane.item?.land(reason))
            sidebar.focusAccount(reason)
    }

    function changeRegion() {
        if (sidebar.visible && !sidebar.activeFocus)
            sidebar.land(Qt.TabFocusReason)
        else if (!pane.item?.land(Qt.TabFocusReason) && sidebar.visible)
            sidebar.focusAccount(Qt.TabFocusReason)
    }

    // A control that had the focus is gone (a button of a state that ended): the focus is then
    // on nothing the user can see, and moves to where the page starts.
    readonly property Item focusItem: Window.activeFocusItem
    readonly property bool astray: {
        // A dialog gives the focus back itself, once it has faded out.
        if (!Window.active || dialogOpen || dialog.visible)
            return false
        // Hiding an item does not take the focus from it.
        if (focusItem !== null && !focusItem.visible)
            return true
        for (let item = pane; item; item = item.parent) {
            if (item === focusItem)
                return true
        }
        return focusItem === null || focusItem === pane.item || focusItem === sidebar
    }
    onAstrayChanged: if (astray) Qt.callLater(workspace.recover)

    function recover() {
        if (dialogOpen)
            return
        if (astray && place === placeBefore)
            land(Qt.OtherFocusReason)
        else if (pane.item?.landLater)
            pane.item.takeFocus()
    }

    Connections {
        target: workspace.accounts

        function onCardFocused(row) {
            // After the dialog gave the focus back.
            Qt.callLater(() => {
                if (!workspace.dialogOpen)
                    pane.item?.focusCard?.(row)
            })
        }
    }

    // ---- What shows -------------------------------------------------------------------------

    Sidebar {
        id: sidebar

        objectName: "sidebar"
        anchors.left: parent.left
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        visible: workspace.accounts.sidebar
        accounts: workspace.accounts
    }

    Loader {
        id: pane

        objectName: "pane"
        anchors.left: sidebar.visible ? sidebar.right : parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        focus: true
        sourceComponent: {
            switch (workspace.accounts.screen) {
            case "welcome": return welcome
            case "addAccount": return addAccount
            case "settings": return settings
            case "account": return account
            default: return null
            }
        }
        onLoaded: arrival.restart()

        // A page fades in and slides in from the right (DESIGN §13).
        ParallelAnimation {
            id: arrival

            NumberAnimation {
                target: pane.item
                property: "opacity"
                from: 0
                to: 1
                duration: Theme.slow
                easing.type: Theme.easeOut
            }
            NumberAnimation {
                target: pane.item
                property: "x"
                from: Theme.slideDistance
                to: 0
                duration: Theme.slow
                easing.type: Theme.easeOut
            }
        }
    }

    Toast {
        id: toast

        objectName: "toast"
        paneWidth: pane.width
        held: !Window.active || workspace.dialogOpen
        message: workspace.accounts.toast
        onFinished: serial => workspace.accounts.toastShown(serial)
        anchors.horizontalCenter: pane.horizontalCenter
        anchors.bottom: pane.bottom
        anchors.bottomMargin: Theme.space4
    }

    AccountDialog {
        id: dialog

        accounts: workspace.accounts
        keysHeld: workspace.keysHeld
        // Its button may have left with the state the dialog changed.
        onClosed: Qt.callLater(workspace.recover)
    }

    Component {
        id: welcome

        WelcomePage {
            accounts: workspace.accounts
        }
    }

    Component {
        id: addAccount

        SignInPage {
            accounts: workspace.accounts
        }
    }

    Component {
        id: account

        AccountPage {
            accounts: workspace.accounts
        }
    }

    Component {
        id: settings

        SettingsPage {
            accounts: workspace.accounts
            onLeftForward: sidebar.focusAccount(Qt.TabFocusReason)
        }
    }
}
