// A push button (DESIGN §12.1–12.3) in one of three variants. Space and Enter press it when it
// has focus. A busy button shows a spinner; whether a second press does anything is the Rust
// side's decision, not the button's.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

T.Button {
    id: control

    enum Variant {
        Primary,
        Secondary,
        Quiet
    }

    property int variant: Button.Secondary
    // Work started by this button is under way: a spinner shows beside the text.
    property bool busy: false
    // What it does removes something: `danger` text (DESIGN §12.3).
    property bool danger: false
    // Keys do not press it for now (DESIGN §12.14).
    property bool keysHeld: false

    readonly property color textColour: {
        if (danger)
            return Theme.danger
        if (variant === Button.Primary)
            return Theme.textOnAccent
        return variant === Button.Quiet ? Theme.textSoft : Theme.text
    }
    readonly property color fillColour: {
        if (variant === Button.Primary)
            return control.down ? Theme.accentPressed
                : (control.hovered ? Theme.accentHover : Theme.accent)
        if (variant === Button.Secondary)
            return Theme.field
        return Theme.none
    }

    implicitWidth: Math.max(Theme.pointerTarget,
                            implicitContentWidth + leftPadding + rightPadding)
    implicitHeight: Math.max(Theme.controlHeight,
                             implicitContentHeight + topPadding + bottomPadding)
    leftPadding: variant === Button.Quiet ? Theme.space3 : Theme.space4
    rightPadding: leftPadding
    topPadding: Theme.space2
    bottomPadding: Theme.space2
    spacing: Theme.space2
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus
    opacity: enabled ? 1 : Theme.disabledOpacity

    Keys.onPressed: event => {
        const enter = event.key === Qt.Key_Return || event.key === Qt.Key_Enter
        if (!enter && event.key !== Qt.Key_Space) {
            event.accepted = false
        } else if (control.keysHeld) {
            event.accepted = true
        } else if (enter) {
            event.accepted = true
            if (!event.isAutoRepeat)
                clicked()
        } else {
            // T.Button presses on Space itself.
            event.accepted = false
        }
    }

    contentItem: Item {
        // From the text's own width, never from the one it was given: that one follows the
        // button's width, which follows this.
        implicitWidth: label.implicitWidth
                       + (control.busy ? spinner.implicitWidth + control.spacing : 0)
        implicitHeight: row.implicitHeight

        Row {
            id: row

            anchors.centerIn: parent
            spacing: control.spacing

            Spinner {
                id: spinner

                anchors.verticalCenter: parent.verticalCenter
                size: Theme.spinnerSmall
                color: control.textColour
                visible: control.busy
            }

            Label {
                id: label

                anchors.verticalCenter: parent.verticalCenter
                // Long words on a narrow pane wrap rather than leave the button.
                width: Math.min(implicitWidth, control.availableWidth
                                - (spinner.visible ? spinner.width + control.spacing : 0))
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
                text: control.text
                textStyle: Theme.Body
                strong: true
                color: control.textColour
            }
        }
    }

    background: Rectangle {
        implicitHeight: Theme.controlHeight
        radius: Theme.radiusControl
        color: control.fillColour
        border.color: control.variant === Button.Secondary ? Theme.lineStrong : Theme.none
        border.width: control.variant === Button.Secondary ? Theme.lineWidth : 0

        Behavior on color {
            ColorAnimation { duration: Theme.fast }
        }

        // Hover and press for the variants whose fill does not change (DESIGN §12).
        Rectangle {
            anchors.fill: parent
            radius: parent.radius
            visible: control.variant !== Button.Primary && control.enabled
            color: control.down ? Theme.pressedOverlay
                : (control.hovered ? Theme.hoverOverlay : Theme.none)
        }

        FocusRing {
            objectName: "focusRing"
            target: control
        }
    }

    // T.Button already answers the press action, and only when enabled.
    Accessible.role: Accessible.Button
    Accessible.name: text
    Accessible.description: busy ? "Working" : ""
}
