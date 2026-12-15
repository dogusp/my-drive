// A card (DESIGN §12.12): `surface`, a 1 px `line` border, `radiusCard`, padded `space4`.
// Its children are laid out in a column.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

Rectangle {
    id: card

    default property alias content: column.data

    implicitWidth: column.implicitWidth + 2 * Theme.space4
    implicitHeight: column.implicitHeight + 2 * Theme.space4
    color: Theme.surface
    radius: Theme.radiusCard
    border.color: Theme.line
    border.width: Theme.lineWidth

    ColumnLayout {
        id: column

        anchors.fill: parent
        anchors.margins: Theme.space4
        spacing: Theme.space2
    }
}
