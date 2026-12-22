// **Show details**, **Report a problem** beside it, and the details it opens (DESIGN §5.2,
// §7.3). Closed again whenever the error is another one.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

ColumnLayout {
    id: section

    required property QtObject accounts
    // The details; empty for none.
    required property string details
    // **Report a problem** shows.
    property bool report: false

    onDetailsChanged: expander.expanded = false
    spacing: Theme.space2
    visible: details !== "" || report

    Flow {
        Layout.fillWidth: true
        spacing: Theme.space4

        Expander {
            id: expander

            objectName: "showDetails"
            visible: section.details !== ""
            text: "Show details"
        }

        LinkButton {
            objectName: "reportProblem"
            height: expander.height
            visible: section.report
            text: "Report a problem"
            address: section.accounts.issuesAddress
            onClicked: section.accounts.act("reportProblem")
        }
    }

    DetailsBox {
        objectName: "detailsBox"
        Layout.fillWidth: true
        visible: expander.expanded && section.details !== ""
        text: section.details
        onCopyRequested: section.accounts.act("copyDetails")
    }
}
