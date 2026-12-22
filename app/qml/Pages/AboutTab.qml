// Settings › About (DESIGN §9.5, §15.6).
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

ScrollArea {
    id: tab

    required property QtObject accounts

    objectName: "about"
    paddingTop: Theme.space5
    spacing: Theme.space5

    ColumnLayout {
        Layout.fillWidth: true
        spacing: Theme.space1

        Label {
            objectName: "version"
            Layout.fillWidth: true
            text: "my-drive " + tab.accounts.version
            textStyle: Theme.Heading
            wrapMode: Text.Wrap
        }

        Label {
            Layout.fillWidth: true
            text: tab.accounts.installed
            textStyle: Theme.Caption
            color: Theme.muted
            wrapMode: Text.Wrap
        }

        Label {
            objectName: "service"
            Layout.fillWidth: true
            visible: text !== ""
            text: tab.accounts.service
            textStyle: Theme.Caption
            color: Theme.muted
            wrapMode: Text.Wrap
        }
    }

    Label {
        Layout.fillWidth: true
        text: "Free software under the GNU GPL, version 3 or later. No ads, no tracking, no "
              + "server of ours."
        color: Theme.textSoft
        wrapMode: Text.Wrap
    }

    RowLayout {
        spacing: Theme.space5

        LinkButton {
            objectName: "sourceCode"
            text: "Source code"
            address: tab.accounts.sourceAddress
            onClicked: tab.accounts.act("openSource")
        }

        LinkButton {
            objectName: "reportProblem"
            text: "Report a problem"
            address: tab.accounts.issuesAddress
            onClicked: tab.accounts.act("reportProblem")
        }
    }
}
