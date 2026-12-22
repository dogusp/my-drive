// Every dialog of M1 (DESIGN §4.5, §5.2, §9.4, §15.7): one is open at a time, and the Rust side
// says which and what it holds.
import QtQuick
import QtQuick.Layouts
import io.github.dogusp.MyDrive

Dialog {
    id: dialog

    required property QtObject accounts

    readonly property var wanted: accounts.dialog
    // What is drawn: the last open dialog's words while it fades out.
    property var shown: wanted
    onWantedChanged: if (wanted.kind !== "") shown = wanted

    readonly property string kind: shown.kind
    readonly property var signIn: accounts.signIn
    // The client ID dialog asks for the ID: before the sign-in, and while it starts.
    readonly property bool form: kind === "clientId"
        && (signIn.stage === "ready" || signIn.stage === "starting")
    readonly property bool signingIn: (kind === "signIn" || kind === "clientId") && !form

    // Sent with every announcement, as it is made.
    signal announced(string text)

    visible: wanted.kind !== ""
    title: shown.title
    sheetWidth: kind === "signIn" || kind === "clientId" || kind === "clientIdHelp"
        ? Theme.dialogWidthWide : Theme.dialogWidth

    // The action of the dialog.
    function accept() {
        if (!primary.visible || !primary.enabled || shown.primary.busy)
            return
        if (form)
            accounts.saveClientId(field.text)
        else
            accounts.act(shown.primary.action)
    }

    onCancelRequested: accounts.act("closeDialog")
    // Enter confirms, but nothing that removes something (DESIGN §12.14).
    onAccepting: if (!shown.danger) accept()

    // Where the focus goes as it opens and when its state changes.
    function land() {
        if (!visible)
            return
        let target = null
        if (form)
            target = field.input
        else if (signingIn && signIn.addressFirst)
            target = body.copyButton
        else if (primary.visible && !shown.danger)
            target = primary
        else if (cancel.visible && cancel.enabled)
            target = cancel
        target?.forceActiveFocus(Qt.OtherFocusReason)
    }

    // The words of the state it is in: said when they change, with the focus on its control.
    readonly property string words: signingIn
        ? title + ". " + signIn.title + ". " + signIn.body
        : title + ". " + shown.body
    property string said
    onWordsChanged: Qt.callLater(dialog.follow)
    onVisibleChanged: {
        if (visible) {
            field.text = signIn.clientId
            field.error = accounts.clientIdProblem(field.text)
        } else {
            said = ""
        }
    }
    onOpened: Qt.callLater(dialog.follow)
    onFormChanged: Qt.callLater(dialog.land)

    function follow() {
        if (!opened || wanted.kind === "" || words === said)
            return
        said = words
        land()
        heard.Accessible.announce(words)
        announced(words)
    }

    buttons: [
        ActionButton {
            objectName: "useBuiltIn"
            visible: dialog.form && dialog.shown.builtIn
            variant: Button.Quiet
            keysHeld: dialog.keysHeld
            enabled: !dialog.shown.primary.busy
            spec: ({ text: "Use the built-in ID", action: "useBuiltInId", busy: false })
            onRequested: action => dialog.accounts.act(action)
        },
        ActionButton {
            objectName: "dialogBack"
            variant: Button.Quiet
            keysHeld: dialog.keysHeld
            spec: dialog.shown.back
            onRequested: action => dialog.accounts.act(action)
        },
        Button {
            id: cancel

            objectName: "dialogCancel"
            visible: text !== ""
            enabled: !dialog.shown.cancel.busy
            keysHeld: dialog.keysHeld
            text: dialog.shown.cancel.text
            Accessible.description: note.text
            onClicked: dialog.accounts.act("closeDialog")
        },
        ActionButton {
            objectName: "dialogDestructive"
            variant: Button.Quiet
            danger: true
            keysHeld: dialog.keysHeld
            spec: dialog.shown.destructive
            onRequested: action => dialog.accounts.act(action)
        },
        ActionButton {
            id: primary

            objectName: "dialogPrimary"
            variant: dialog.shown.danger ? Button.Secondary : Button.Primary
            danger: dialog.shown.danger
            keysHeld: dialog.keysHeld
            enabled: !dialog.form || (field.error === "" && field.text.trim() !== "")
            spec: dialog.shown.primary
            onRequested: dialog.accept()
        }
    ]

    Label {
        id: heard

        objectName: "dialogBody"
        Layout.fillWidth: true
        visible: text !== "" && !dialog.signingIn
        text: dialog.shown.body
        color: Theme.textSoft
        wrapMode: Text.Wrap
    }

    Spinner {
        visible: !dialog.signingIn && dialog.shown.spinner !== ""
        Accessible.ignored: false
        Accessible.role: Accessible.Indicator
        Accessible.name: dialog.shown.spinner
    }

    EntraSettings {
        Layout.fillWidth: true
        visible: dialog.form || dialog.kind === "clientIdHelp"
        accounts: dialog.accounts
        redirectUri: dialog.shown.redirectUri
    }

    ColumnLayout {
        Layout.fillWidth: true
        visible: dialog.form
        spacing: Theme.space2

        Label {
            text: "Application (client) ID"
            strong: true
            Accessible.ignored: true
        }

        TextField {
            id: field

            objectName: "dialogClientId"
            Layout.fillWidth: true
            name: "Application (client) ID"
            placeholder: "00000000-0000-0000-0000-000000000000"
            onEdited: text => error = dialog.accounts.clientIdProblem(text)
        }
    }

    Label {
        id: note

        objectName: "dialogNote"
        Layout.fillWidth: true
        visible: text !== ""
        text: dialog.signingIn ? "" : dialog.shown.note
        textStyle: Theme.Caption
        color: Theme.muted
        wrapMode: Text.Wrap
    }

    SignInContent {
        id: body

        objectName: "dialogSignIn"
        Layout.fillWidth: true
        visible: dialog.signingIn
        actions: false
        titleStyle: Theme.Heading
        accounts: dialog.accounts
    }

    Loader {
        Layout.fillWidth: true
        active: dialog.kind === "shortcuts"
        visible: active
        sourceComponent: ShortcutList {}
    }

    DetailsSection {
        Layout.fillWidth: true
        accounts: dialog.accounts
        details: dialog.signingIn || dialog.form ? "" : dialog.shown.details
        report: !dialog.signingIn && dialog.shown.report
    }
}
