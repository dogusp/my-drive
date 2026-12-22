// What an account's storage shows (DESIGN §5.5), on its page's card and in Settings: the figure,
// the bar, the state line and how fresh it is.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

ColumnLayout {
    id: content

    // `StorageView` in app/src/accounts/view.rs.
    required property var storage
    property int figureStyle: Theme.Heading

    // **Try again**, with the name of what it asks for.
    signal requested(string action)
    // Sent with the announcement of a new level, as it is made.
    signal announced(string text)

    readonly property alias retryButton: retry
    readonly property string level: storage.level ?? ""

    // Only a change while it is shown is news; another account's level is not a change.
    property string spokenFor
    required property string account
    onLevelChanged: Qt.callLater(content.speak)
    onAccountChanged: Qt.callLater(content.speak)
    Component.onCompleted: spokenFor = account + "/" + level

    function speak() {
        const now = account + "/" + level
        if (now === spokenFor)
            return
        const same = spokenFor.startsWith(account + "/")
        spokenFor = now
        if (!same || level === "" || storage.state === "")
            return
        content.Accessible.announce(storage.state)
        content.announced(storage.state)
    }

    spacing: Theme.space2
    Accessible.role: Accessible.Grouping
    Accessible.name: "Storage"

    RowLayout {
        Layout.fillWidth: true
        spacing: Theme.space2

        Spinner {
            size: Theme.spinnerSmall
            visible: content.storage.firstCheck
        }

        Label {
            objectName: "storageFigure"
            Layout.fillWidth: true
            text: content.storage.figure
            textStyle: content.storage.known ? content.figureStyle : Theme.Body
            strong: content.storage.known
            tabular: true
            color: content.storage.firstCheck ? Theme.muted : Theme.text
            wrapMode: Text.Wrap
        }
    }

    ProgressBar {
        objectName: "storageBar"
        Layout.fillWidth: true
        visible: content.storage.bar
        name: "Storage used"
        description: [content.storage.valueText, content.storage.figure, content.storage.state]
            .filter(part => part).join(". ")
        value: content.storage.filled
        tone: Theme.toneNamed(content.storage.tone)
    }

    RowLayout {
        Layout.fillWidth: true
        visible: content.storage.state !== ""
        spacing: Theme.space2

        Icon {
            Layout.alignment: Qt.AlignTop
            name: content.storage.tone === "danger" ? "circle-exclamation-point"
                                                    : "triangle-exclamation-point"
            color: Theme.toneColour(Theme.toneNamed(content.storage.tone))
        }

        Label {
            objectName: "storageState"
            Layout.fillWidth: true
            text: content.storage.state
            textStyle: Theme.Small
            wrapMode: Text.Wrap
        }
    }

    Label {
        objectName: "storageNote"
        Layout.fillWidth: true
        visible: text !== ""
        text: content.storage.note
        textStyle: Theme.Caption
        color: Theme.muted
        wrapMode: Text.Wrap
    }

    RowLayout {
        Layout.fillWidth: true
        visible: freshness.text !== "" || retry.wanted
        spacing: Theme.space2

        Label {
            id: freshness

            objectName: "storageFreshness"
            Layout.fillWidth: true
            text: content.storage.freshness
            textStyle: Theme.Caption
            color: Theme.muted
            wrapMode: Text.Wrap
        }

        ActionButton {
            id: retry

            objectName: "storageRetry"
            variant: Button.Quiet
            spec: content.storage.retry
            onRequested: action => content.requested(action)
        }
    }
}
