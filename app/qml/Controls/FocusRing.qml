// The visible focus ring (DESIGN §3.3 `focusRing`): `accent`, outside the control, shown while
// the control has keyboard focus. Put it inside the control's background and set `target`.
import QtQuick
import io.github.dogusp.MyDrive

Rectangle {
    id: ring

    // The control whose focus the ring shows; it needs a `visualFocus` property.
    required property Item target
    // The radius of the control's own shape.
    property real targetRadius: Theme.radiusControl
    // Drawn just inside the control: for rows of a list, which cuts off what is outside.
    property bool inside: false

    anchors.fill: parent
    anchors.margins: inside ? 0 : -(Theme.focusRingGap + Theme.focusRingWidth)
    radius: inside ? targetRadius : targetRadius + Theme.focusRingGap + Theme.focusRingWidth
    color: Theme.none
    border.color: Theme.accent
    border.width: Theme.focusRingWidth
    visible: target.visualFocus
    Accessible.ignored: true
}
