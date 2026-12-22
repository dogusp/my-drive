// A sign-in as it goes (DESIGN §7.3): waiting for the browser or the keyring, or what went
// wrong. The Sign in page puts it in its column and the Sign in dialogs in their body; there the
// dialog's own buttons do what `actions` does here.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

ColumnLayout {
    id: content

    required property QtObject accounts
    readonly property var signIn: accounts.signIn
    // Draws its **Cancel** and primary button itself.
    property bool actions: true
    property int titleStyle: Theme.Title

    readonly property alias primaryButton: primary
    readonly property alias secondaryButton: secondary
    readonly property alias cancelButton: cancel
    readonly property alias copyButton: copyAddress

    spacing: Theme.space4

    StatusCircle {
        visible: content.signIn.icon !== ""
        iconName: visible ? content.signIn.icon : "log-in"
        tone: Theme.toneNamed(content.signIn.tone)
    }

    Label {
        objectName: "signInTitle"
        Layout.fillWidth: true
        visible: text !== ""
        text: content.signIn.title
        textStyle: content.titleStyle
        wrapMode: Text.Wrap
        Accessible.role: Accessible.Heading
    }

    Label {
        objectName: "signInBody"
        Layout.fillWidth: true
        visible: text !== ""
        text: content.signIn.body
        color: Theme.textSoft
        wrapMode: Text.Wrap
    }

    Spinner {
        objectName: "signInSpinner"
        visible: content.signIn.spinner !== ""
        Accessible.ignored: false
        Accessible.role: Accessible.Indicator
        Accessible.name: content.signIn.spinner
    }

    ColumnLayout {
        Layout.fillWidth: true
        visible: content.signIn.address
        spacing: Theme.space1

        Flow {
            Layout.fillWidth: true
            spacing: Theme.space2

            Button {
                id: copyAddress

                objectName: "copyAddress"
                variant: content.signIn.addressFirst ? Button.Primary : Button.Quiet
                text: "Copy sign-in address"
                onClicked: content.accounts.act("copySignInAddress")
            }

            Button {
                objectName: "openAddress"
                variant: Button.Quiet
                text: "Open it again"
                onClicked: content.accounts.act("openSignInAddress")
            }
        }

        Label {
            Layout.fillWidth: true
            visible: !content.signIn.addressFirst
            text: "If no browser opened, paste the address into one."
            textStyle: Theme.Caption
            color: Theme.muted
            wrapMode: Text.Wrap
        }
    }

    Flow {
        Layout.fillWidth: true
        visible: secondary.wanted
                 || (content.actions && (content.signIn.cancel || primary.wanted))
        spacing: Theme.space2

        ActionButton {
            id: secondary

            objectName: "signInSecondary"
            spec: content.signIn.secondary
            onRequested: action => content.accounts.act(action)
        }

        Button {
            id: cancel

            objectName: "signInCancel"
            visible: content.actions && content.signIn.cancel
            text: "Cancel"
            Accessible.description: content.signIn.note
            onClicked: content.accounts.act("cancelAttempt")
        }

        ActionButton {
            id: primary

            objectName: "signInPrimary"
            visible: content.actions && wanted
            enabled: content.canStart
            variant: Button.Primary
            spec: content.signIn.primary
            onRequested: action => content.accounts.act(action)
        }
    }

    // The client ID typed on the page is one, or none is.
    property bool canStart: true

    Label {
        objectName: "signInNote"
        Layout.fillWidth: true
        visible: text !== ""
        text: content.signIn.note
        textStyle: Theme.Caption
        color: Theme.muted
        wrapMode: Text.Wrap
    }

    DetailsSection {
        Layout.fillWidth: true
        accounts: content.accounts
        details: content.signIn.details
        report: content.signIn.report
    }
}
