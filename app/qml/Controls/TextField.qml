// A line of text the user types (DESIGN §12.7). What is wrong with the text is the Rust side's
// decision: `error` shows it under the field.
import QtQuick
import QtQuick.Templates as T
import io.github.dogusp.MyDrive

FocusScope {
    id: field

    property alias text: input.text
    property string placeholder
    // Under the field, always.
    property string help
    // What is wrong with the text; shown instead of `help`.
    property string error
    // What the field is called: a screen reader says it, the view draws it.
    required property string name
    property alias maximumLength: input.maximumLength
    readonly property alias input: input
    // The focus came by the keyboard; for text fields the ring is the border itself.
    readonly property bool visualFocus: input.activeFocus

    // The user changed the text.
    signal edited(string text)
    // Enter, or the focus left after an edit.
    signal committed(string text)
    // Enter.
    signal accepted()

    function selectAll() {
        input.selectAll()
    }

    implicitWidth: input.implicitWidth
    implicitHeight: column.implicitHeight

    Column {
        id: column

        width: parent.width
        spacing: Theme.space1

        T.TextField {
            id: input

            objectName: "input"
            width: parent.width
            focus: true
            implicitWidth: Theme.dialogWidth / 2
            implicitHeight: Math.max(Theme.controlHeight,
                                     contentHeight + topPadding + bottomPadding)
            leftPadding: Theme.space3
            rightPadding: Theme.space3
            topPadding: Theme.space2
            bottomPadding: Theme.space2
            verticalAlignment: TextInput.AlignVCenter
            font: Theme.font(Theme.Body, false, false)
            color: Theme.text
            selectionColor: Theme.accent
            selectedTextColor: Theme.textOnAccent
            selectByMouse: true
            activeFocusOnTab: true
            opacity: enabled ? 1 : Theme.disabledOpacity
            // Tab stops at the input itself before a key handler of the field would see it.
            Keys.forwardTo: [field]
            // Reached with Tab, typing replaces the text, as in every desktop's fields. The
            // reason is known only after the focus is.
            onActiveFocusChanged: if (activeFocus) Qt.callLater(input.selectOnTab)

            function selectOnTab() {
                if (activeFocus && (focusReason === Qt.TabFocusReason
                                    || focusReason === Qt.BacktabFocusReason))
                    selectAll()
            }

            onTextEdited: field.edited(text)
            onEditingFinished: field.committed(text)
            onAccepted: field.accepted()

            Label {
                x: input.leftPadding
                width: input.width - input.leftPadding - input.rightPadding
                height: input.height
                text: field.placeholder
                color: Theme.muted
                elide: Text.ElideRight
                visible: input.text === "" && input.preeditText === ""
                Accessible.ignored: true
            }

            background: Rectangle {
                radius: Theme.radiusControl
                color: Theme.field
                border.color: field.error !== "" ? Theme.danger
                    : (input.activeFocus ? Theme.accent : Theme.control)
                border.width: input.activeFocus ? Theme.focusRingWidth : Theme.lineWidth
            }

            Accessible.role: Accessible.EditableText
            Accessible.name: field.name
            Accessible.description: field.error !== "" ? field.error : field.help
        }

        Label {
            objectName: "message"
            width: parent.width
            visible: text !== ""
            text: field.error !== "" ? field.error : field.help
            textStyle: Theme.Caption
            color: field.error !== "" ? Theme.danger : Theme.muted
            wrapMode: Text.Wrap
        }
    }

    onErrorChanged: if (error !== "" && input.activeFocus) input.Accessible.announce(error)
}
