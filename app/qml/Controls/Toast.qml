// A short message at the bottom of the main pane (DESIGN §12.10), gone after `undoGrace`, or
// after `toastTurn` when another one waits; the pointer on it holds it, and so does `held`. The
// Rust side keeps it until `finished`. In M1 no toast has an action, so none takes the keyboard focus.
import QtQuick
import io.github.dogusp.MyDrive

Rectangle {
    id: toast

    // What to say: `serial`, another number for every message and 0 for none, `text`, and
    // `waiting`, whether another one follows.
    required property var message
    property string text
    property bool open: false
    // Nobody can read it now: the window is not the active one, or a dialog is over it. Its time
    // starts when this ends.
    property bool held: false
    // Its time runs.
    readonly property alias counting: life.running
    property real paneWidth: parent?.width ?? 0
    // The message on screen.
    property int serial: 0
    // It was announced while the window was the active one: a screen reader read it out.
    property bool heard: true
    // When its time started.
    property double since: 0

    // Sent with the announcement, as it is made.
    signal announced(string text)
    // The message with this number was on screen for its time.
    signal finished(int serial)

    onMessageChanged: take()
    Component.onCompleted: take()

    function take() {
        if (message.serial === serial) {
            // One that has had its turn makes room.
            if (message.waiting && counting) {
                life.interval = Math.max(1, Theme.toastTurn - Math.max(0, Date.now() - since))
                life.restart()
            }
            return
        }
        serial = message.serial
        open = serial !== 0
        life.stop()
        if (!open)
            return
        text = message.text
        heard = true
        Qt.callLater(toast.announce)
        if (!held)
            count()
    }

    function count() {
        since = Date.now()
        life.interval = message.waiting ? Theme.toastTurn : Theme.undoGrace
        life.restart()
    }

    function announce() {
        heard = Window.active
        Accessible.announce(text)
        announced(text)
    }

    onHeldChanged: {
        if (held) {
            life.stop()
        } else if (open) {
            // Said to nobody the first time: a screen reader follows the active window.
            if (!heard)
                announce()
            count()
        }
    }

    width: Math.min(Theme.toastMaxWidth, paneWidth - 2 * Theme.space4,
                    words.implicitWidth + 2 * Theme.space4)
    height: words.height + 2 * Theme.space3
    radius: Theme.radiusDialog
    color: Theme.text
    visible: opacity > 0
    opacity: open ? 1 : 0

    Behavior on opacity {
        NumberAnimation { duration: Theme.slow; easing.type: toast.open ? Theme.easeOut : Theme.easeIn }
    }

    Shadow {}

    Timer {
        id: life

        onTriggered: {
            if (hover.hovered) {
                toast.count()
            } else {
                toast.open = false
                toast.finished(toast.serial)
            }
        }
    }

    HoverHandler {
        id: hover
    }

    Label {
        id: words

        objectName: "toastText"
        anchors.centerIn: parent
        width: Math.min(implicitWidth, Math.min(Theme.toastMaxWidth,
                                                toast.paneWidth - 2 * Theme.space4)
                        - 2 * Theme.space4)
        text: toast.text
        color: Theme.surface
        wrapMode: Text.Wrap
        Accessible.ignored: true
    }

    Accessible.role: Accessible.StaticText
    Accessible.name: text
}
