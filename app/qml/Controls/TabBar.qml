// A row of text tabs (DESIGN §12.18): one stop for Tab, Left and Right move inside it.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

FocusScope {
    id: bar

    required property list<string> tabs
    property int current: 0

    // Another tab was chosen.
    signal chosen(int index)

    implicitWidth: row.implicitWidth
    implicitHeight: row.implicitHeight
    Accessible.role: Accessible.PageTabList

    Row {
        id: row

        spacing: Theme.space5

        Repeater {
            id: repeater

            model: bar.tabs

            T.AbstractButton {
                id: tab

                required property int index
                required property string modelData
                readonly property bool active: index === bar.current

                objectName: "tab" + index
                text: modelData
                implicitWidth: implicitContentWidth
                implicitHeight: Math.max(Theme.controlHeight, implicitContentHeight
                                         + 2 * Theme.space2)
                hoverEnabled: true
                focus: active
                focusPolicy: active ? Qt.StrongFocus : Qt.ClickFocus
                onClicked: bar.chosen(index)
                Keys.onLeftPressed: bar.move(-1)
                Keys.onRightPressed: bar.move(1)

                contentItem: Label {
                    text: tab.text
                    strong: true
                    color: tab.active || tab.hovered ? Theme.text : Theme.muted
                    Accessible.ignored: true
                }

                background: Item {
                    Rectangle {
                        anchors.bottom: parent.bottom
                        width: parent.width
                        height: Theme.tabUnderline
                        color: Theme.accent
                        visible: tab.active
                    }

                    FocusRing {
                        objectName: "focusRing"
                        target: tab
                    }
                }

                Accessible.role: Accessible.PageTab
                Accessible.name: text
                Accessible.selectable: true
                Accessible.selected: active
            }
        }
    }

    // The arrow keys: the tab beside the current one, which takes the focus with it.
    function move(step) {
        const next = current + step
        if (next < 0 || next >= tabs.length)
            return
        bar.chosen(next)
        repeater.itemAt(next).forceActiveFocus(step > 0 ? Qt.TabFocusReason : Qt.BacktabFocusReason)
    }
}
