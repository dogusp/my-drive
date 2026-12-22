// One of the bundled Lucide icons, stroked in a Theme colour (DESIGN §2: 2 px stroke). Icons
// are decoration: the text beside them carries the meaning, so screen readers skip them.
import QtQuick
import QtQuick.Shapes
import io.github.dogusp.MyDrive

Item {
    id: icon

    // The icon's name, as in app/resources/icons.
    required property string name
    property color color: Theme.textSoft
    property real size: Theme.iconSmall

    implicitWidth: size
    implicitHeight: size
    Accessible.ignored: true

    Shape {
        anchors.fill: parent
        preferredRendererType: Shape.CurveRenderer

        ShapePath {
            strokeColor: icon.color
            strokeWidth: Theme.iconStroke
            fillColor: Theme.none
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            scale: Qt.size(icon.size / Theme.iconGrid, icon.size / Theme.iconGrid)

            PathSvg {
                // Hidden circles and buttons without an icon have no name.
                path: icon.name === "" ? "" : IconSet.path(icon.name)
            }
        }
    }
}
