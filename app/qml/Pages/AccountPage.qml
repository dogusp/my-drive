// An account's page in M1 (DESIGN §5.1, §15.5): who it is, how it is, and its storage.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

FocusScope {
    id: page

    required property QtObject accounts
    readonly property var account: accounts.account
    readonly property bool narrow: Window.width < Theme.wideLayout

    Accessible.role: Accessible.Pane
    Accessible.name: account.ready ? account.name + ": " + account.title : account.name

    // Sent with every announcement, as it is made.
    signal announced(string text)

    // What was said last, so each thing is said once: a page as it opens by its name, a status
    // that changes while it shows by its title and detail.
    property string saidAccount
    property string saidStatus

    function announce() {
        // A page that was just taken away has no parent.
        if (!page.parent || !account.ready)
            return
        const status = account.title + ". " + account.detail
        if (account.id !== saidAccount)
            say(page.Accessible.name)
        else if (status !== saidStatus)
            say(status)
        saidAccount = account.id
        saidStatus = status
    }

    function say(text) {
        page.Accessible.announce(text)
        page.announced(text)
    }

    onAccountChanged: Qt.callLater(page.announce)
    Component.onCompleted: Qt.callLater(page.announce)

    // Gives the keyboard focus to the page's first control: the header's primary button, else
    // the Storage card's **Try again**. False when it has neither.
    function land(reason) {
        for (const item of [primary, secondary, storage.retryButton]) {
            if (item.visible) {
                item.forceActiveFocus(reason)
                return true
            }
        }
        return false
    }

    function scrollPage(direction) {
        scroller.scrollPage(direction)
    }

    ScrollArea {
        id: scroller

        objectName: "scroller"
        anchors.fill: parent
        spacing: Theme.space6

        ColumnLayout {
            Layout.fillWidth: true
            spacing: Theme.space3

            Item {
                Layout.fillWidth: true
                implicitHeight: identity.implicitHeight

                // Selectable with the mouse, so the address can be copied; the keyboard has no
                // stop here.
                TextInput {
                    id: identity

                    objectName: "identity"
                    readonly property bool cut: contentWidth > width

                    width: parent.width
                    text: page.account.identity
                    readOnly: true
                    selectByMouse: true
                    activeFocusOnTab: false
                    clip: true
                    autoScroll: activeFocus
                    visible: !cutIdentity.visible
                    font: Theme.font(Theme.Caption, false, false)
                    color: Theme.muted
                    selectionColor: Theme.accent
                    selectedTextColor: Theme.textOnAccent
                    Accessible.role: Accessible.StaticText
                    Accessible.name: text
                }

                // Too long for the pane: elided, the whole of it as the tooltip.
                Label {
                    id: cutIdentity

                    objectName: "cutIdentity"
                    width: parent.width
                    visible: implicitWidth > width
                    text: page.account.identity
                    textStyle: Theme.Caption
                    color: Theme.muted
                    elide: Text.ElideRight

                    HoverHandler {
                        id: identityHover
                    }

                    ToolTip {
                        text: page.account.identity
                        visible: identityHover.hovered
                    }
                }
            }

            GridLayout {
                Layout.fillWidth: true
                visible: page.account.ready
                columns: page.narrow ? 2 : 3
                columnSpacing: Theme.space4
                rowSpacing: Theme.space3

                StatusCircle {
                    Layout.alignment: Qt.AlignTop
                    iconName: page.account.icon
                    tone: Theme.toneNamed(page.account.tone)
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.alignment: Qt.AlignVCenter
                    spacing: Theme.space1

                    Label {
                        objectName: "statusTitle"
                        Layout.fillWidth: true
                        text: page.account.title
                        textStyle: Theme.Title
                        wrapMode: Text.Wrap
                        Accessible.role: Accessible.Heading
                    }

                    Label {
                        objectName: "statusDetail"
                        Layout.fillWidth: true
                        text: page.account.detail
                        color: Theme.muted
                        wrapMode: Text.Wrap
                    }
                }

                Flow {
                    id: buttons

                    // Beside the text while there is room for both; under it otherwise.
                    Layout.column: page.narrow ? 1 : 2
                    Layout.row: page.narrow ? 1 : 0
                    Layout.fillWidth: page.narrow
                    Layout.preferredWidth: page.narrow ? -1 : beside
                    Layout.alignment: page.narrow ? Qt.AlignLeft : Qt.AlignVCenter
                    visible: primary.wanted || secondary.wanted
                    spacing: page.narrow ? Theme.space2 : Theme.space4

                    readonly property real both: primary.implicitWidth
                        + (secondary.wanted ? secondary.implicitWidth + spacing : 0)
                    // One above the other when both would take more than their share of the row.
                    readonly property real beside:
                        both <= scroller.column.width / 3
                        ? both : Math.max(primary.implicitWidth,
                                          secondary.wanted ? secondary.implicitWidth : 0)

                    ActionButton {
                        id: secondary

                        objectName: "secondary"
                        spec: page.account.secondary
                        onRequested: action => page.accounts.act(action)
                    }

                    ActionButton {
                        id: primary

                        objectName: "primary"
                        variant: Button.Primary
                        spec: page.account.primary
                        onRequested: action => page.accounts.act(action)
                    }
                }

                DetailsSection {
                    Layout.column: 1
                    Layout.row: page.narrow ? 2 : 1
                    Layout.columnSpan: page.narrow ? 1 : 2
                    Layout.fillWidth: true
                    accounts: page.accounts
                    details: page.account.details
                    report: page.account.report
                }
            }
        }

        Card {
            Layout.fillWidth: true
            visible: page.accounts.storage.figure !== ""

            Label {
                text: "Storage"
                textStyle: Theme.Caption
                strong: true
                color: Theme.muted
                // The group below says it.
                Accessible.ignored: true
            }

            StorageContent {
                id: storage

                Layout.fillWidth: true
                account: page.account.id
                storage: page.accounts.storage
                onRequested: action => page.accounts.act(action)
                onAnnounced: text => page.announced(text)
            }
        }
    }
}
