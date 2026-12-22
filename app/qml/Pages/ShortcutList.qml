// The keyboard shortcuts this version has (DESIGN §15.7), for the dialog Ctrl+? opens.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

ColumnLayout {
    id: list

    readonly property var groups: [
        { name: "General", shortcuts: [
            ["Settings", "Ctrl+,"],
            ["Keyboard shortcuts", "Ctrl+?"],
            ["Move between the sidebar and the page", "F6"],
            ["Back", "Esc"],
            ["Close the window", "Ctrl+W"],
        ] },
        { name: "Accounts", shortcuts: [
            ["Add account", "Ctrl+N"],
            ["Show account 1 to 9", "Ctrl+1 … Ctrl+9"],
            ["Check again", "F5"],
        ] },
        { name: "Settings", shortcuts: [
            ["Next tab, previous tab", "Ctrl+Page Down, Ctrl+Page Up"],
        ] },
    ]

    spacing: Theme.space3

    Repeater {
        model: list.groups

        ColumnLayout {
            id: group

            required property var modelData

            Layout.fillWidth: true
            spacing: 0

            Label {
                text: group.modelData.name
                textStyle: Theme.Heading
                Accessible.role: Accessible.Heading
            }

            Repeater {
                model: group.modelData.shortcuts

                RowLayout {
                    id: line

                    required property var modelData

                    Layout.fillWidth: true
                    Layout.minimumHeight: Theme.scaled(Theme.rowHeightCompact)
                    spacing: Theme.space4
                    Accessible.role: Accessible.StaticText
                    Accessible.name: modelData[0] + ": " + modelData[1]

                    Label {
                        Layout.fillWidth: true
                        text: line.modelData[0]
                        wrapMode: Text.Wrap
                        Accessible.ignored: true
                    }

                    Label {
                        Layout.maximumWidth: Theme.dialogWidth / 2
                        text: line.modelData[1]
                        textStyle: Theme.Small
                        tabular: true
                        color: Theme.textSoft
                        wrapMode: Text.Wrap
                        horizontalAlignment: Text.AlignRight
                        Accessible.ignored: true
                    }
                }
            }
        }
    }
}
