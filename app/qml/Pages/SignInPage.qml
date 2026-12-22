// Adding an account (DESIGN §7.1, §7.3, §15.3): one step, the sign-in, with **Cancel setup**
// pinned at the bottom.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

FocusScope {
    id: page

    required property QtObject accounts
    readonly property var signIn: accounts.signIn

    Accessible.role: Accessible.Pane
    Accessible.name: signIn.title

    // Sent with every announcement, as it is made.
    signal announced(string text)

    // The page opening or changing its state is said once: the title, and for an error the body
    // too (DESIGN §15.7).
    readonly property string words: signIn.stage === "error"
        ? signIn.title + ". " + signIn.body : signIn.title
    onWordsChanged: Qt.callLater(page.announce)
    Component.onCompleted: Qt.callLater(page.announce)

    property string said
    function announce() {
        // Asked for by a change that also took the page away.
        if (!page.parent || words === said)
            return
        said = words
        page.Accessible.announce(words)
        page.announced(words)
        takeFocus()
    }

    // A state that came while a dialog was open takes the focus once the dialog has closed.
    property bool landLater: false

    // The controls of the state before may be gone: this state's first one takes over, but never
    // from a field being typed in.
    function takeFocus() {
        landLater = accounts.dialog.kind !== ""
        if (!landLater && !field.input.activeFocus && !cancelSetup.activeFocus)
            page.land(Qt.OtherFocusReason)
    }

    // Gives the keyboard focus to the state's first action.
    function land(reason) {
        const candidates = signIn.stage === "waiting" && !signIn.addressFirst
            ? [content.cancelButton]
            : [content.primaryButton, content.cancelButton]
        if (signIn.addressFirst)
            candidates.unshift(content.copyButton)
        for (const item of candidates) {
            if (item.visible && item.enabled) {
                item.forceActiveFocus(reason)
                return true
            }
        }
        cancelSetup.forceActiveFocus(reason)
        return true
    }

    function scrollPage(direction) {
        scroller.scrollPage(direction)
    }

    ScrollArea {
        id: scroller

        objectName: "scroller"
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.bottom: bar.top
        columnWidth: Theme.flowWidth
        paddingTop: Theme.flowTopOffset

        SignInContent {
            id: content

            Layout.fillWidth: true
            accounts: page.accounts
            canStart: !advanced.visible || field.error === ""
        }

        ColumnLayout {
            id: advanced

            Layout.fillWidth: true
            visible: page.signIn.advanced
            spacing: Theme.space2

            Expander {
                id: expander

                objectName: "advanced"
                text: "Advanced"
                expanded: page.signIn.advancedOpen

                // It opens by itself on the errors a client ID of one's own can fix.
                Connections {
                    target: page

                    function onSignInChanged() {
                        if (page.signIn.advancedOpen)
                            expander.expanded = true
                    }
                }
            }

            ColumnLayout {
                Layout.fillWidth: true
                visible: expander.expanded
                spacing: Theme.space2

                Label {
                    text: "Your own client ID"
                    strong: true
                    Accessible.ignored: true
                }

                TextField {
                    id: field

                    objectName: "clientId"
                    Layout.fillWidth: true
                    name: "Your own client ID"
                    placeholder: "00000000-0000-0000-0000-000000000000"
                    help: "Only needed when your organisation blocks the built-in one. Leave it "
                          + "empty to use my-drive's. It applies to this account only."
                    onEdited: text => {
                        error = page.accounts.clientIdProblem(text)
                        page.accounts.typeClientId(text)
                    }
                    onAccepted: {
                        if (error === "")
                            page.accounts.act("startSignIn")
                    }
                    Component.onCompleted: {
                        text = page.signIn.clientId
                        error = page.accounts.clientIdProblem(text)
                    }
                }

                LinkButton {
                    objectName: "clientIdHelp"
                    text: "How to create one"
                    onClicked: page.accounts.act("clientIdHelp")
                }
            }
        }
    }

    Rectangle {
        id: bar

        anchors.left: parent.left
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        height: cancelSetup.height + 2 * Theme.space4
        color: Theme.surface

        Rectangle {
            width: parent.width
            height: Theme.lineWidth
            color: Theme.line
        }

        Button {
            id: cancelSetup

            objectName: "cancelSetup"
            x: Theme.space6
            anchors.verticalCenter: parent.verticalCenter
            variant: Button.Quiet
            text: "Cancel setup"
            onClicked: page.accounts.act("cancelSetup")
        }
    }
}
