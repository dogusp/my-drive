// The daemon runs: what M0 has to show, which part runs and the versions of both.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

StatusPage {
    id: page

    required property string appVersion
    required property string daemonVersion

    iconName: "cloud-check"
    tone: Theme.Success
    title: "my-drive is running"
    body: "The part of my-drive that syncs in the background is running."

    Card {
        Layout.alignment: Qt.AlignHCenter
        Layout.preferredWidth: Math.min(implicitWidth, page.width)
        Accessible.role: Accessible.Grouping
        Accessible.name: "Versions"

        GridLayout {
            columns: 2
            columnSpacing: Theme.space6
            rowSpacing: Theme.space2

            Label {
                text: "Window"
                textStyle: Theme.Small
                color: Theme.muted
            }

            Label {
                objectName: "appVersion"
                Layout.maximumWidth: Theme.versionWidth
                elide: Text.ElideRight
                text: page.appVersion
                textStyle: Theme.Small
                strong: true
                Accessible.name: "Window version " + text
            }

            Label {
                text: "Background service"
                textStyle: Theme.Small
                color: Theme.muted
            }

            Label {
                objectName: "daemonVersion"
                Layout.maximumWidth: Theme.versionWidth
                elide: Text.ElideRight
                text: page.daemonVersion
                textStyle: Theme.Small
                strong: true
                Accessible.name: "Background service version " + text
            }
        }
    }
}
