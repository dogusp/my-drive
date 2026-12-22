// The sidebar (DESIGN §4.2, §15.4): the accounts, **Add account** and **Settings**.
import QtQuick
import io.github.dogusp.MyDrive

FocusScope {
    id: sidebar

    required property QtObject accounts

    implicitWidth: Theme.sidebarWidth
    Accessible.role: Accessible.Pane
    Accessible.name: "Sidebar"

    // The keyboard is on an account.
    readonly property bool onAccounts: list.activeFocus

    // Gives the keyboard focus to the account's row.
    function focusAccount(reason) {
        if (list.count === 0) {
            focusAdd(reason)
            return
        }
        if (!list.currentItem)
            list.currentIndex = 0
        list.positionViewAtIndex(list.currentIndex, ListView.Contain)
        list.currentItem?.forceActiveFocus(reason)
    }

    function focusAdd(reason) {
        add.forceActiveFocus(reason)
    }

    // F6: the row of what the page shows.
    function land(reason) {
        if (accounts.screen === "settings")
            settings.forceActiveFocus(reason)
        else if (accounts.screen === "addAccount")
            add.forceActiveFocus(reason)
        else
            focusAccount(reason)
    }

    Rectangle {
        anchors.fill: parent
        color: Theme.ground

        Rectangle {
            anchors.right: parent.right
            width: Theme.lineWidth
            height: parent.height
            color: Theme.line
        }
    }

    Label {
        id: heading

        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.topMargin: Theme.space5
        anchors.leftMargin: Theme.space3 + Theme.space3
        anchors.rightMargin: Theme.space3
        text: "Accounts"
        textStyle: Theme.Label
        color: Theme.muted
        Accessible.role: Accessible.Heading
    }

    ListView {
        id: list

        objectName: "accountList"
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: heading.bottom
        anchors.topMargin: Theme.space2
        anchors.leftMargin: Theme.space3
        anchors.rightMargin: Theme.space3
        // As tall as its rows while they fit; **Add account** follows the last one.
        height: Math.min(contentHeight, settings.y - Theme.space2 - add.height - Theme.space2 - y)
        model: sidebar.accounts
        spacing: Theme.space1
        boundsBehavior: Flickable.StopAtBounds
        interactive: contentHeight > height
        clip: true
        keyNavigationEnabled: false
        highlightFollowsCurrentItem: true
        highlightMoveDuration: 0
        activeFocusOnTab: true
        // Shift+Tab from a row would stop at the list itself, which gives it the row again.
        Keys.onBacktabPressed: list.nextItemInFocusChain(false).forceActiveFocus(Qt.BacktabFocusReason)

        Accessible.role: Accessible.List
        Accessible.name: "Accounts"

        // The row the keyboard is on: the account shown, or the one shown last while Settings
        // or the add-account flow fill the pane.
        readonly property int shown: sidebar.accounts.current
        onShownChanged: if (shown >= 0) currentIndex = shown
        onCountChanged: if (shown >= 0) currentIndex = shown
        Component.onCompleted: if (shown >= 0) currentIndex = shown

        Keys.onPressed: event => {
            if (event.modifiers & (Qt.ControlModifier | Qt.AltModifier | Qt.ShiftModifier))
                return
            let row = currentIndex
            if (event.key === Qt.Key_Up)
                row = Math.max(0, row - 1)
            else if (event.key === Qt.Key_Down)
                row = Math.min(count - 1, row + 1)
            else if (event.key === Qt.Key_Home)
                row = 0
            else if (event.key === Qt.Key_End)
                row = count - 1
            else if (event.key !== Qt.Key_Return && event.key !== Qt.Key_Enter)
                return
            event.accepted = true
            sidebar.choose(row, Qt.TabFocusReason)
        }

        delegate: SidebarRow {
            id: row

            required property int index

            objectName: "account" + index
            width: ListView.view.width
            selected: index === sidebar.accounts.current && sidebar.accounts.screen === "account"
            // The list is the stop for Tab, and gives the focus to its current row.
            focusPolicy: Qt.ClickFocus
            onClicked: sidebar.choose(index, Qt.MouseFocusReason)
        }
    }

    function choose(row, reason) {
        list.currentIndex = row
        list.currentItem?.forceActiveFocus(reason)
        accounts.showAccount(row)
    }

    SidebarAction {
        id: add

        objectName: "sidebarAdd"
        anchors.left: list.left
        anchors.right: list.right
        anchors.top: list.bottom
        anchors.topMargin: Theme.space2
        iconName: "plus"
        text: "Add account"
        dashed: true
        selected: sidebar.accounts.screen === "addAccount"
        onClicked: sidebar.accounts.act("addAccount")
    }

    SidebarAction {
        id: settings

        objectName: "sidebarSettings"
        anchors.left: list.left
        anchors.right: list.right
        anchors.bottom: parent.bottom
        anchors.bottomMargin: Theme.space5
        iconName: "settings"
        text: "Settings"
        shortcut: "Ctrl+,"
        selected: sidebar.accounts.screen === "settings"
        onClicked: sidebar.accounts.act("openSettings")
    }
}
