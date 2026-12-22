// The settings an app of one's own needs in the Microsoft Entra admin center (DESIGN §9.4), with
// the redirect address the daemon uses, to copy.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

Rectangle {
    id: box

    required property QtObject accounts
    required property string redirectUri

    implicitHeight: column.implicitHeight + 2 * Theme.space3
    color: Theme.subtle
    radius: Theme.radiusControl

    component Setting: ColumnLayout {
        id: setting

        required property string label
        required property string value

        Layout.fillWidth: true
        spacing: 0
        Accessible.role: Accessible.StaticText
        Accessible.name: label + ": " + value

        Label {
            Layout.fillWidth: true
            text: setting.label
            textStyle: Theme.Caption
            color: Theme.muted
            wrapMode: Text.Wrap
            Accessible.ignored: true
        }

        Label {
            Layout.fillWidth: true
            text: setting.value
            textStyle: Theme.Small
            wrapMode: Text.Wrap
            Accessible.ignored: true
        }
    }

    ColumnLayout {
        id: column

        anchors.fill: parent
        anchors.margins: Theme.space3
        spacing: Theme.space2

        Setting {
            label: "Supported account types"
            value: "Accounts in any organizational directory and personal Microsoft accounts"
        }

        RowLayout {
            Layout.fillWidth: true

            Setting {
                label: "Platform"
                value: "Mobile and desktop applications, redirect URI " + box.redirectUri
            }

            IconButton {
                objectName: "copyRedirectUri"
                iconName: "copy"
                text: "Copy the redirect URI"
                onClicked: box.accounts.act("copyRedirectUri")
            }
        }

        Setting {
            label: "Allow public client flows"
            value: "Yes"
        }

        Setting {
            label: "API permissions (delegated)"
            value: "Files.ReadWrite.All, User.Read, offline_access"
        }
    }
}
