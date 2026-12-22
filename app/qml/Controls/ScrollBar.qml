// A thin scroll bar that shows while there is more to scroll.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.ScrollBar {
    id: control

    padding: Theme.focusRingGap
    implicitWidth: Theme.scrollBarWidth + 2 * padding
    visible: size < 1
    minimumSize: Theme.pointerTarget / Math.max(Theme.pointerTarget, height)

    contentItem: Rectangle {
        implicitWidth: Theme.scrollBarWidth
        radius: width / 2
        color: control.hovered || control.pressed ? Theme.muted : Theme.control
    }

    Accessible.ignored: true
}
