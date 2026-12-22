// The shadow under what floats, dialogs and toasts (DESIGN §3.4): put it in the floating
// rectangle, which must have `radiusDialog`.
import QtQuick
import QtQuick.Effects
import io.github.dogusp.MyDrive

MultiEffect {
    z: -1
    anchors.fill: parent
    source: shape
    autoPaddingEnabled: true
    shadowEnabled: true
    shadowColor: Theme.shadow
    shadowVerticalOffset: Theme.shadowOffset
    shadowBlur: 1
    blurMax: Theme.shadowBlur
    Accessible.ignored: true

    Rectangle {
        id: shape

        width: parent.width
        height: parent.height
        radius: Theme.radiusDialog
        color: Theme.surface
        visible: false
        layer.enabled: true
    }
}
