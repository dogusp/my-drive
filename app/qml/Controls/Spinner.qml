// Something is under way (DESIGN §12.17): an `accent` arc that turns once per `spinnerTurn`.
// With reduced motion it is a still, full ring (`Theme.spinnerArc` is then 360); the text beside
// it says what is happening.
import QtQuick
import QtQuick.Shapes
import io.github.dogusp.MyDrive

Item {
    id: spinner

    property real size: Theme.spinnerLarge
    property color color: Theme.accent
    // Whether it turns; it turns only while visible and motion is not reduced.
    property bool running: true
    readonly property bool turning: running && visible && !Theme.reducedMotion
    // The arc drawn, in degrees: a full, still ring with reduced motion.
    readonly property real sweep: Theme.spinnerArc

    implicitWidth: size
    implicitHeight: size
    Accessible.ignored: true

    Shape {
        id: arc

        anchors.fill: parent
        preferredRendererType: Shape.CurveRenderer

        ShapePath {
            strokeColor: spinner.color
            strokeWidth: Theme.spinnerStroke
            fillColor: Theme.none
            capStyle: ShapePath.RoundCap
            objectName: "arc"

            PathAngleArc {
                centerX: spinner.size / 2
                centerY: spinner.size / 2
                radiusX: (spinner.size - Theme.spinnerStroke) / 2
                radiusY: (spinner.size - Theme.spinnerStroke) / 2
                startAngle: 0
                sweepAngle: spinner.sweep
            }
        }

        RotationAnimator on rotation {
            from: 0
            to: 360
            duration: Theme.spinnerTurn
            loops: Animation.Infinite
            running: spinner.turning
        }
    }
}
