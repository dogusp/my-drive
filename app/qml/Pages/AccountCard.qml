// One account in Settings (DESIGN §9.4): its name, storage, client ID and **Sign out**.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

// The card's place in the list: the list decides its item's x, so the margins beside the card
// are inside it.
Item {
    id: card

    required property QtObject accounts
    required property string accountId
    required property string name
    required property string initial
    required property string identity
    required property var storage
    required property string clientId
    // Its name once everything sent is done.
    required property string givenName
    required property string nameError

    // Tab (1) or Shift+Tab (-1) went past the card's last or first control.
    signal passed(int step)

    function focusFirst(reason) {
        nameField.input.forceActiveFocus(reason)
        nameField.selectAll()
    }

    function focusLast(reason) {
        signOut.forceActiveFocus(reason)
    }

    implicitHeight: column.implicitHeight
    Accessible.role: Accessible.Grouping
    Accessible.name: name

    // Its storage and client ID are asked for when the card is first needed.
    Component.onCompleted: accounts.cardShown(accountId)

    component Divider: Rectangle {
        Layout.fillWidth: true
        implicitHeight: Theme.lineWidth
        color: Theme.divider
    }

    component SettingsRow: GridLayout {
        id: row

        required property string label
        property string description
        readonly property bool narrow: sheet.width < Theme.flowWidth

        Layout.fillWidth: true
        Layout.margins: Theme.space4
        Layout.minimumHeight: Theme.scaled(Theme.settingsRowMin) - 2 * Theme.space4
        columns: narrow ? 1 : 2
        columnSpacing: Theme.space5
        rowSpacing: Theme.space2

        ColumnLayout {
            Layout.preferredWidth: row.narrow ? -1 : sheet.width / 3
            Layout.maximumWidth: row.narrow ? Infinity : sheet.width / 3
            Layout.alignment: Qt.AlignTop
            spacing: 0

            Label {
                Layout.fillWidth: true
                text: row.label
                strong: true
                wrapMode: Text.Wrap
            }

            Label {
                Layout.fillWidth: true
                visible: text !== ""
                text: row.description
                textStyle: Theme.Caption
                color: Theme.muted
                wrapMode: Text.Wrap
            }
        }
    }

    Rectangle {
        id: sheet

        objectName: "cardSheet"
        x: Theme.pagePaddingHorizontal
        width: card.width - 2 * x
        height: column.implicitHeight
        color: Theme.surface
        radius: Theme.radiusCard
        border.color: Theme.line
        border.width: Theme.lineWidth

        ColumnLayout {
            id: column

            width: parent.width
            spacing: 0

            RowLayout {
                Layout.fillWidth: true
                Layout.margins: Theme.space4
                spacing: Theme.space3

                Avatar {
                    initial: card.initial
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 0

                    Label {
                        Layout.fillWidth: true
                        text: card.name
                        textStyle: Theme.Heading
                        elide: Text.ElideRight
                        Accessible.role: Accessible.Heading
                    }

                    Label {
                        id: identityLabel

                        Layout.fillWidth: true
                        text: card.identity
                        textStyle: Theme.Caption
                        color: Theme.muted
                        elide: Text.ElideRight

                        HoverHandler {
                            id: identityHover
                        }

                        ToolTip {
                            text: card.identity
                            visible: identityLabel.truncated && identityHover.hovered
                        }
                    }
                }
            }

            Divider {}

            SettingsRow {
                label: "Name"
                description: "Shown in the sidebar."

                TextField {
                    id: nameField

                    objectName: "name"
                    Layout.fillWidth: true
                    name: "Name"
                    error: card.nameError
                    Accessible.description: "Shown in the sidebar."
                    onEdited: text => card.accounts.typeName(card.accountId, text)
                    onCommitted: text => card.accounts.rename(card.accountId, text)

                    // Esc gives up the change; without one it goes back, as everywhere.
                    Keys.onShortcutOverride: event => {
                        event.accepted = event.key === Qt.Key_Escape
                            && nameField.text !== card.givenName
                    }
                    Keys.onEscapePressed: event => {
                        event.accepted = nameField.text !== card.givenName
                        if (event.accepted) {
                            nameField.text = card.givenName
                            card.accounts.typeName(card.accountId, card.givenName)
                            nameField.selectAll()
                            if (card.nameError !== "")
                                card.accounts.rename(card.accountId, card.givenName)
                        }
                    }
                    Keys.onBacktabPressed: card.passed(-1)

                    Component.onCompleted: text = card.name

                    Connections {
                        target: card

                        // The daemon's name wins, but never over text being typed.
                        function onNameChanged() {
                            if (!nameField.input.activeFocus || nameField.text.trim() === card.name)
                                nameField.text = card.name
                        }
                    }
                }
            }

            Divider {}

            SettingsRow {
                label: "Storage"

                StorageContent {
                    Layout.fillWidth: true
                    figureStyle: Theme.Body
                    account: card.accountId
                    storage: card.storage
                    onRequested: card.accounts.checkAccount(card.accountId)
                }
            }

            Divider {}

            Expander {
                id: advanced

                objectName: "cardAdvanced"
                Layout.margins: Theme.space2
                text: "Advanced"
            }

            SettingsRow {
                visible: advanced.expanded
                Layout.topMargin: 0
                label: "Client ID"

                RowLayout {
                    Layout.fillWidth: true
                    spacing: Theme.space3

                    Label {
                        objectName: "cardClientId"
                        Layout.fillWidth: true
                        text: card.clientId
                        wrapMode: Text.WrapAnywhere
                    }

                    Button {
                        objectName: "changeClientId"
                        enabled: card.clientId !== ""
                        text: "Change…"
                        Accessible.name: "Change client ID"
                        onClicked: card.accounts.changeClientId(card.accountId)
                    }
                }
            }

            Divider {}

            Button {
                id: signOut

                objectName: "signOut"
                Layout.margins: Theme.space2
                variant: Button.Quiet
                danger: true
                text: "Sign out"
                Keys.onTabPressed: card.passed(1)
                onClicked: card.accounts.signOut(card.accountId)
            }
        }
    }
}
