// A full-pane page that tells the state of the whole app: a status circle, a title, a paragraph,
// an optional detail line and whatever the page adds below (buttons, a card). Centred in the
// pane; when the window is too short for it, the page scrolls as a whole (DESIGN §4.1).
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

FocusScope {
    id: page

    property string iconName
    // An image in place of the circle and its icon.
    property url picture
    // One of Theme.Tone.
    property int tone: Theme.Accent
    required property string title
    property string body
    // A further line, such as why the daemon could not be started; hidden when empty.
    property string detail
    // The page's action is under way ("Starting…", "Trying again…").
    property bool busy: false

    // What the page adds under its text (buttons, a card), each centred with
    // `Layout.alignment: Qt.AlignHCenter`.
    default property alias content: scroller.content

    Accessible.role: Accessible.Pane
    Accessible.name: title
    // The body followed by the detail line, when there is one (DESIGN §4.5).
    Accessible.description: detail !== "" ? body + " " + detail : body

    // What a screen reader is told when the page appears, when its detail changes, and when
    // its action ends without either (a Try again that failed the same way): the page's title
    // and, when there is one, its detail (DESIGN §4.5).
    readonly property string announcement: detail !== "" ? title + ". " + detail : title
    property bool shown: false

    // Sent with every announcement, as it is made.
    signal announced(string text)

    function announce() {
        page.Accessible.announce(page.announcement)
        page.announced(page.announcement)
    }

    Component.onCompleted: {
        shown = true
        announce()
    }
    // A detail and the end of the action often change together: one announcement for both.
    onDetailChanged: if (shown) Qt.callLater(page.announce)
    onBusyChanged: if (shown && !busy) Qt.callLater(page.announce)

    function scrollPage(direction) {
        scroller.scrollPage(direction)
    }

    ScrollArea {
        id: scroller

        objectName: "scroller"
        anchors.fill: parent
        columnWidth: Theme.paragraphWidth
        centred: true

        Image {
            Layout.alignment: Qt.AlignHCenter
            visible: page.picture.toString() !== ""
            source: page.picture
            sourceSize: Qt.size(3 * Theme.appIconLarge, 3 * Theme.appIconLarge)
            Layout.preferredWidth: Theme.appIconLarge
            Layout.preferredHeight: Theme.appIconLarge
            mipmap: true
            Accessible.ignored: true
        }

        StatusCircle {
            Layout.alignment: Qt.AlignHCenter
            visible: page.iconName !== ""
            iconName: page.iconName
            tone: page.tone
        }

        Label {
            Layout.fillWidth: true
            text: page.title
            textStyle: Theme.Title
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
        }

        Label {
            Layout.fillWidth: true
            visible: text !== ""
            text: page.body
            color: Theme.textSoft
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
        }

        Label {
            Layout.fillWidth: true
            visible: text !== ""
            text: page.detail
            textStyle: Theme.Small
            color: Theme.muted
            wrapMode: Text.Wrap
            horizontalAlignment: Text.AlignHCenter
        }
    }
}
