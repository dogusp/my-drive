// Settings › Accounts (DESIGN §9.4, §15.6): a card for each account. Only the cards in and near
// the view exist, so Tab from one card to the next is handed over here.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

ListView {
    id: list

    required property QtObject accounts

    // Tab went past the last card, or Shift+Tab before the first.
    signal leftForward()
    signal leftBackward()

    objectName: "cards"
    model: accounts
    boundsBehavior: Flickable.StopAtBounds
    clip: true
    spacing: Theme.space4
    topMargin: Theme.space5
    bottomMargin: Theme.pagePaddingVertical
    // One card more above and below, so a neighbour is there when Tab reaches it.
    cacheBuffer: Math.max(height, Theme.windowMinHeight)
    // No current item: the focus is the cards' own business.
    currentIndex: -1
    keyNavigationEnabled: false
    activeFocusOnTab: false
    T.ScrollBar.vertical: ScrollBar {}

    Accessible.role: Accessible.List
    Accessible.name: "Accounts"

    function scrollPage(direction) {
        const top = originY - topMargin
        const bottom = Math.max(top, originY + contentHeight + bottomMargin - height)
        contentY = Math.max(top, Math.min(bottom, contentY + direction * (height - Theme.space8)))
    }

    function cardAt(row, mode) {
        if (row < 0 || row >= count)
            return null
        positionViewAtIndex(row, mode)
        return itemAtIndex(row)
    }

    // The Name field of the card at `row`.
    function focusName(row) {
        cardAt(row, ListView.Contain)?.focusFirst(Qt.OtherFocusReason)
    }

    // Tab from the last control of a card, Shift+Tab from its first.
    function hand(row, step) {
        if (row + step >= count) {
            leftForward()
        } else if (row + step < 0) {
            leftBackward()
        } else {
            const card = cardAt(row + step, ListView.Contain)
            if (step > 0)
                card?.focusFirst(Qt.TabFocusReason)
            else
                card?.focusLast(Qt.BacktabFocusReason)
        }
    }

    // Keeps the control with the focus in view.
    readonly property Item focusedItem: {
        for (let item = Window.activeFocusItem; item; item = item.parent) {
            if (item === contentItem)
                return Window.activeFocusItem
        }
        return null
    }
    onFocusedItemChanged: if (focusedItem) Qt.callLater(list.showFocused)
    onHeightChanged: Qt.callLater(list.showFocused)

    function showFocused() {
        if (!focusedItem)
            return
        const box = focusedItem.mapToItem(contentItem, 0, 0, focusedItem.width, focusedItem.height)
        const top = Math.max(originY - topMargin, box.y - Theme.space8)
        const bottom = box.y + box.height + Theme.space6 - height
        if (contentY > top)
            contentY = top
        else if (contentY < bottom)
            contentY = bottom
    }

    delegate: AccountCard {
        required property int index

        width: list.width
        accounts: list.accounts
        onPassed: step => list.hand(index, step)
    }
}
