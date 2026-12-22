// A dialog (DESIGN §12.14): a sheet over the window, with its title, what it says and its
// buttons. It keeps the focus inside, and closes only when the view says so: Esc and the
// buttons are requests.
//
// The buttons come first in the tab order and the body after them, as DESIGN §15.7 lists the
// stops of the dialogs with details.
import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.Dialog {
    id: dialog

    property real sheetWidth: Theme.dialogWidth
    // The buttons, left to right.
    property alias buttons: footerRow.data
    default property alias body: column.data
    // Keys do nothing for now: the window was activated from outside a moment ago.
    property bool keysHeld: false

    // Esc.
    signal cancelRequested()
    // Enter, where the control with the focus does nothing with it.
    signal accepting()

    parent: T.Overlay.overlay
    x: Math.round((parent.width - width) / 2)
    y: Math.round((parent.height - height) / 2)
    width: Math.min(sheetWidth, parent.width - 2 * Theme.space6)
    height: Math.min(sheet.implicitHeight, parent.height - 2 * Theme.space6)
    padding: 0
    modal: true
    focus: true
    closePolicy: T.Popup.NoAutoClose

    T.Overlay.modal: Rectangle {
        color: Theme.scrim

        Behavior on opacity {
            NumberAnimation { duration: Theme.slow }
        }
    }

    enter: Transition {
        NumberAnimation {
            property: "opacity"
            from: 0
            to: 1
            duration: Theme.slow
            easing.type: Theme.easeOut
        }
        NumberAnimation {
            property: "scale"
            from: Theme.dialogScaleFrom
            to: 1
            duration: Theme.slow
            easing.type: Theme.easeOut
        }
    }
    exit: Transition {
        NumberAnimation {
            property: "opacity"
            from: 1
            to: 0
            duration: Theme.slow
            easing.type: Theme.easeIn
        }
    }

    background: Rectangle {
        color: Theme.surface
        radius: Theme.radiusDialog
        border.color: Theme.highContrast ? Theme.line : Theme.none
        border.width: Theme.lineWidth

        Shadow {}
    }

    contentItem: FocusScope {
        id: sheet

        implicitHeight: heading.implicitHeight + footer.height + column.implicitHeight
                        + 2 * Theme.space4 + 2 * Theme.space6
        focus: true

        // Text longer than the window scrolls from wherever nothing else takes these keys.
        function scrollKey(key) {
            const page = scroller.height - Theme.space8
            switch (key) {
            case Qt.Key_Up: return -Theme.space8
            case Qt.Key_Down: return Theme.space8
            case Qt.Key_PageUp: return -page
            case Qt.Key_PageDown: return page
            default: return 0
            }
        }

        Keys.onPressed: event => {
            const step = scrollKey(event.key)
            if (step !== 0) {
                event.accepted = true
                scroller.contentY = Math.max(0, Math.min(scroller.contentHeight - scroller.height,
                                                         scroller.contentY + step))
                return
            }
            const enter = event.key === Qt.Key_Return || event.key === Qt.Key_Enter
            if (event.key !== Qt.Key_Escape && !enter)
                return
            event.accepted = true
            if (dialog.keysHeld || event.isAutoRepeat)
                return
            if (enter)
                dialog.accepting()
            else
                dialog.cancelRequested()
        }

        Label {
            id: heading

            objectName: "dialogTitle"
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            anchors.margins: Theme.space6
            text: dialog.title
            textStyle: Theme.DialogTitle
            wrapMode: Text.Wrap
            Accessible.role: Accessible.Heading
        }

        Item {
            id: footer

            anchors.left: parent.left
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            anchors.margins: Theme.space6
            height: footerRow.implicitHeight

            // Right to left when the buttons do not fit beside each other: they wrap.
            Flow {
                id: footerRow

                readonly property real wanted: {
                    let sum = 0
                    let count = 0
                    for (const child of children) {
                        if (child.visible) {
                            sum += child.implicitWidth
                            count += 1
                        }
                    }
                    return sum + Math.max(0, count - 1) * spacing
                }

                anchors.right: parent.right
                width: Math.min(parent.width, Math.ceil(wanted))
                spacing: Theme.space2
            }
        }

        Flickable {
            id: scroller

            objectName: "dialogScroller"
            readonly property Item focusedItem: {
                for (let item = Window.activeFocusItem; item; item = item.parent) {
                    if (item === column)
                        return Window.activeFocusItem
                }
                return null
            }

            function showFocused() {
                if (!focusedItem)
                    return
                const box = focusedItem.mapToItem(column, 0, 0, focusedItem.width,
                                                  focusedItem.height)
                if (box.y - Theme.space2 < contentY)
                    contentY = Math.max(0, box.y - Theme.space2)
                else if (box.y + box.height + Theme.space2 > contentY + height)
                    contentY = Math.max(0, Math.min(contentHeight - height,
                                                    box.y + box.height + Theme.space2 - height))
            }

            onFocusedItemChanged: if (focusedItem) Qt.callLater(scroller.showFocused)
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: heading.bottom
            anchors.bottom: footer.top
            anchors.topMargin: Theme.space4
            anchors.bottomMargin: Theme.space4
            contentWidth: width
            contentHeight: column.implicitHeight
            boundsBehavior: Flickable.StopAtBounds
            interactive: contentHeight > height
            clip: true
            T.ScrollBar.vertical: ScrollBar {}

            ColumnLayout {
                id: column

                x: Theme.space6
                width: scroller.width - 2 * Theme.space6
                spacing: Theme.space4
            }
        }
    }
}
