// A column that scrolls when it is taller than the pane, and follows the keyboard focus so the
// focused control is always in view (large text, a short window).
import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

Flickable {
    id: scroller

    // What scrolls. Its width and place are the page's choice.
    default property alias content: column.data
    readonly property alias column: column
    property real columnWidth: width - 2 * Theme.pagePaddingHorizontal
    property real paddingTop: Theme.pagePaddingVertical
    property real paddingBottom: Theme.pagePaddingVertical
    property alias spacing: column.spacing
    // Centred when it is shorter than the pane.
    property bool centred: false

    // The item with keyboard focus, when it is in the column.
    readonly property Item focusedItem: {
        for (let item = Window.activeFocusItem; item; item = item.parent) {
            if (item === column)
                return Window.activeFocusItem
        }
        return null
    }

    onFocusedItemChanged: if (focusedItem) Qt.callLater(scroller.showFocused)
    onHeightChanged: Qt.callLater(scroller.showFocused)

    function showFocused() {
        if (!focusedItem)
            return
        const box = focusedItem.mapToItem(column, 0, 0, focusedItem.width, focusedItem.height)
        const top = column.y + box.y - Theme.pagePaddingVertical
        const bottom = column.y + box.y + box.height + Theme.pagePaddingVertical - height
        if (contentY > top)
            contentY = Math.max(0, top)
        else if (contentY < bottom)
            contentY = Math.min(bottom, contentHeight - height)
    }

    // Page Up and Page Down, for what holds no control to walk to.
    function scrollPage(direction) {
        const most = Math.max(0, contentHeight - height)
        contentY = Math.max(0, Math.min(most, contentY + direction * (height - Theme.space8)))
    }

    contentWidth: width
    contentHeight: Math.max(height, column.implicitHeight + paddingTop + paddingBottom)
    boundsBehavior: Flickable.StopAtBounds
    interactive: contentHeight > height
    clip: true

    T.ScrollBar.vertical: ScrollBar {}

    ColumnLayout {
        id: column

        width: Math.min(scroller.columnWidth, scroller.width - 2 * Theme.pagePaddingHorizontal)
        x: (scroller.width - width) / 2
        y: scroller.centred
            ? Math.max(scroller.paddingTop, (scroller.height - implicitHeight) / 2)
            : scroller.paddingTop
        spacing: Theme.space4
    }
}
