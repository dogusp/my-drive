// The window: the desktop's own frame, one page at a time, picked by what the Rust side knows
// about the daemon (DESIGN §4, §4.5).
import QtQuick
import io.github.dogusp.MyDrive

Window {
    id: window

    // What the window shows, with the shape of DaemonStatus: `phase`, `appVersion`,
    // `daemonVersion`, `problem`, `body`, `busy` and `startAgain()`. App.qml gives it the real
    // link; tests give it a stand-in. The bindings below read it with `?.`: when the window closes,
    // its status can be destroyed first.
    required property QtObject status

    // The size and state the window opens with, with the shape of WindowMemory: `width`,
    // `height`, `maximized`, `report(width, height, visibility)`, which hears every change, and
    // `screenChanged()`, after which `width` and `height` may change, and `shown()`, once, after
    // the first frame. App.qml gives the real one
    // (DESIGN §4.1: remembered, fitted to the screen); without one the window opens at its
    // default size and nothing is remembered.
    property QtObject memory: null

    title: "my-drive"
    width: memory?.width ?? Theme.windowWidth
    height: memory?.height ?? Theme.windowHeight
    minimumWidth: Theme.windowMinWidth
    minimumHeight: Theme.windowMinHeight
    color: Theme.surface
    visibility: (memory?.maximized ?? false) ? Window.Maximized : Window.Windowed

    function reportSize() {
        window.memory?.report(window.width, window.height, window.visibility)
    }

    onWidthChanged: reportSize()
    onHeightChanged: reportSize()
    onVisibilityChanged: reportSize()
    onScreenChanged: window.memory?.screenChanged()

    // Once, after the first frame: sizes from then on are the user's (DESIGN §4.1). The
    // connection is dropped right after, so nothing runs per frame.
    property bool firstFrameShown: false
    Connections {
        target: window
        enabled: !window.firstFrameShown

        function onFrameSwapped() {
            window.firstFrameShown = true
            window.memory?.shown()
        }
    }

    // Closing the window never stops syncing (DESIGN §2).
    Shortcut {
        sequences: ["Ctrl+W", "Ctrl+Q"]
        context: Qt.ApplicationShortcut
        onActivated: window.close()
    }

    Loader {
        id: page

        anchors.fill: parent
        focus: true
        sourceComponent: {
            switch (window.status?.phase) {
            case DaemonStatus.Running: return running
            case DaemonStatus.Stopped:
            case DaemonStatus.Starting: return stopped
            case DaemonStatus.NoBus: return noBus
            case DaemonStatus.NotAnswering: return notAnswering
            case DaemonStatus.NotOurService: return notOurService
            default: return connecting
            }
        }

        // Tab or Shift+Tab where focus has nowhere else to go, such as the only button of a
        // page: Qt leaves focus where it is, with the reason the page gave it, so the focus ring
        // would never show. Give focus again as Tab would have (DESIGN §4.3).
        Keys.onPressed: event => {
            if (event.key !== Qt.Key_Tab && event.key !== Qt.Key_Backtab)
                return
            // Ctrl+Tab and Alt+Tab are not focus keys, as in Qt's own focus handling.
            if (event.modifiers & (Qt.ControlModifier | Qt.AltModifier))
                return
            const forward = event.key === Qt.Key_Tab && !(event.modifiers & Qt.ShiftModifier)
            const current = window.activeFocusItem
            if (!current || current.nextItemInFocusChain(forward) !== current)
                return
            current.focus = false
            current.forceActiveFocus(forward ? Qt.TabFocusReason : Qt.BacktabFocusReason)
            event.accepted = true
        }

        // A new page fades in (DESIGN §13).
        onLoaded: fadeIn.restart()

        NumberAnimation {
            id: fadeIn

            target: page.item
            property: "opacity"
            from: 0
            to: 1
            duration: Theme.slow
            easing.type: Theme.easeOut
        }
    }

    Component {
        id: connecting

        ConnectingPage {
            focus: true
        }
    }

    Component {
        id: running

        RunningPage {
            focus: true
            appVersion: window.status?.appVersion ?? ""
            daemonVersion: window.status?.daemonVersion ?? ""
        }
    }

    Component {
        id: stopped

        StoppedPage {
            focus: true
            detail: window.status?.problem ?? ""
            starting: window.status?.busy ?? false
            onStartRequested: window.status?.startAgain()
        }
    }

    Component {
        id: noBus

        NoBusPage {
            focus: true
            detail: window.status?.problem ?? ""
            retrying: window.status?.busy ?? false
            onRetryRequested: window.status?.startAgain()
        }
    }

    Component {
        id: notOurService

        NotOurServicePage {
            focus: true
            body: window.status?.body ?? ""
            detail: window.status?.problem ?? ""
            retrying: window.status?.busy ?? false
            onRetryRequested: window.status?.startAgain()
        }
    }

    Component {
        id: notAnswering

        NotAnsweringPage {
            focus: true
            detail: window.status?.problem ?? ""
            retrying: window.status?.busy ?? false
            onRetryRequested: window.status?.startAgain()
        }
    }
}
