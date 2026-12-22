// Settings (DESIGN §9, §15.6): in M1 its Accounts and About tabs.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

FocusScope {
    id: page

    required property QtObject accounts

    // Tab went past the last control of the page.
    signal leftForward()
    signal announced(string text)

    Accessible.role: Accessible.Pane
    Accessible.name: "Settings"

    Component.onCompleted: {
        page.Accessible.announce("Settings")
        page.announced("Settings")
    }

    // Gives the keyboard focus to the tab row.
    function land(reason) {
        tabs.forceActiveFocus(reason)
        return true
    }

    function scrollPage(direction) {
        tab.item?.scrollPage(direction)
    }

    // An account left: the card at `row` takes the focus (DESIGN §9.4, "Afterwards").
    function focusCard(row) {
        tab.item?.focusName?.(row)
    }

    ColumnLayout {
        id: header

        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.topMargin: Theme.pagePaddingVertical
        anchors.leftMargin: Theme.pagePaddingHorizontal
        anchors.rightMargin: Theme.pagePaddingHorizontal
        spacing: Theme.space3

        Label {
            Layout.fillWidth: true
            text: "Settings"
            textStyle: Theme.Title
            Accessible.role: Accessible.Heading
        }

        TabBar {
            id: tabs

            objectName: "tabs"
            tabs: ["Accounts", "About"]
            current: page.accounts.tab
            onChosen: index => page.accounts.showTab(index)
        }

        Rectangle {
            Layout.fillWidth: true
            Layout.topMargin: -header.spacing
            implicitHeight: Theme.lineWidth
            color: Theme.line
        }
    }

    Loader {
        id: tab

        objectName: "tabPage"
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: header.bottom
        anchors.bottom: parent.bottom
        sourceComponent: page.accounts.tab === 1 ? about : accountCards
    }

    Component {
        id: accountCards

        AccountCards {
            accounts: page.accounts
            onLeftBackward: tabs.forceActiveFocus(Qt.BacktabFocusReason)
            onLeftForward: page.leftForward()
        }
    }

    Component {
        id: about

        AboutTab {
            accounts: page.accounts
        }
    }
}
