// The details of an error (DESIGN §5.2, §7.3): plain text to read and select, at most
// `detailsLines` tall before it scrolls, with **Copy details** under it. Longer than that, it is
// a stop for the keyboard too, and Up and Down scroll it.
import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

ColumnLayout {
    id: box

    required property string text

    signal copyRequested()

    spacing: Theme.space2

    Rectangle {
        Layout.fillWidth: true
        implicitHeight: Math.min(words.implicitHeight,
                                 Theme.detailsLines * Theme.lineHeight(Theme.Small))
                        + 2 * Theme.space3
        radius: Theme.radiusControl
        color: Theme.subtle

        Flickable {
            id: scroller

            readonly property bool visualFocus: activeFocus

            objectName: "details"
            anchors.fill: parent
            anchors.margins: Theme.space3
            contentWidth: width
            contentHeight: words.implicitHeight
            boundsBehavior: Flickable.StopAtBounds
            interactive: contentHeight > height
            activeFocusOnTab: interactive
            clip: true
            Keys.onUpPressed: contentY = Math.max(0, contentY - Theme.lineHeight(Theme.Small))
            Keys.onDownPressed: contentY = Math.min(contentHeight - height,
                                                    contentY + Theme.lineHeight(Theme.Small))
            T.ScrollBar.vertical: ScrollBar {}
            Accessible.role: Accessible.Pane
            Accessible.name: "Details"

            TextEdit {
                id: words

                objectName: "detailsText"
                width: scroller.width - Theme.space2
                text: box.text
                textFormat: TextEdit.PlainText
                readOnly: true
                selectByMouse: true
                activeFocusOnTab: false
                wrapMode: TextEdit.Wrap
                font: Theme.font(Theme.Small, false, false)
                color: Theme.text
                selectionColor: Theme.accent
                selectedTextColor: Theme.textOnAccent
                Accessible.role: Accessible.StaticText
                Accessible.name: text
            }
        }

        FocusRing {
            target: scroller
        }
    }

    Button {
        objectName: "copyDetails"
        variant: Button.Quiet
        text: "Copy details"
        onClicked: box.copyRequested()
    }
}
