// The controls: plain text, keyboard, focus ring, accessibility, light and dark, reduced motion.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive

TestCase {
    id: testCase

    name: "Controls"
    width: 400
    height: 300
    visible: true
    when: windowShown

    Component {
        id: buttonComponent

        Button {
            text: "Start again"
            variant: Button.Primary
        }
    }

    Component {
        id: labelComponent

        Label {}
    }

    Component {
        id: spinnerComponent

        Spinner {}
    }

    Component {
        id: iconComponent

        Icon {
            name: "cloud-off"
        }
    }

    SignalSpy {
        id: clicks

        signalName: "clicked"
    }

    function cleanup() {
        Theme.choice = Theme.FollowSystem
        Theme.reducedMotion = false
        clicks.clear()
    }

    function test_labels_are_plain_text() {
        const label = createTemporaryObject(labelComponent, testCase, { text: "<b>bold</b>" })
        compare(label.textFormat, Text.PlainText)
        compare(label.Accessible.role, Accessible.StaticText)
        compare(label.Accessible.name, "<b>bold</b>")
        compare(label.font.family, "Inter")
    }

    function test_a_button_is_pressed_by_mouse_space_and_enter() {
        const button = createTemporaryObject(buttonComponent, testCase)
        clicks.target = button
        mouseClick(button)
        compare(clicks.count, 1)
        button.forceActiveFocus(Qt.TabFocusReason)
        keyClick(Qt.Key_Space)
        compare(clicks.count, 2)
        keyClick(Qt.Key_Return)
        compare(clicks.count, 3)
        keyClick(Qt.Key_Enter)
        compare(clicks.count, 4)
    }

    function test_a_disabled_button_does_nothing() {
        const button = createTemporaryObject(buttonComponent, testCase, { enabled: false })
        clicks.target = button
        mouseClick(button)
        compare(clicks.count, 0)
        fuzzyCompare(button.opacity, Theme.disabledOpacity, 0.001)
    }

    function test_keyboard_focus_shows_the_ring() {
        const button = createTemporaryObject(buttonComponent, testCase)
        const ring = findChild(button, "focusRing")
        verify(ring)
        verify(!ring.visible)
        button.forceActiveFocus(Qt.TabFocusReason)
        verify(button.visualFocus)
        verify(ring.visible)
        verify(Qt.colorEqual(ring.border.color, Theme.accent))
        // A mouse press focuses without the ring, as everywhere on the desktop.
        button.focus = false
        mouseClick(button)
        verify(!ring.visible)
    }

    function test_buttons_are_accessible() {
        const button = createTemporaryObject(buttonComponent, testCase)
        compare(button.Accessible.role, Accessible.Button)
        compare(button.Accessible.name, "Start again")
        verify(button.width >= Theme.pointerTarget)
        verify(button.height >= Theme.controlHeight)
        button.busy = true
        compare(button.Accessible.description, "Working")
    }

    function test_button_colours_follow_the_theme_data() {
        return [
            { tag: "light", choice: Theme.Light },
            { tag: "dark", choice: Theme.Dark }
        ]
    }

    function test_button_colours_follow_the_theme(data) {
        Theme.choice = data.choice
        const button = createTemporaryObject(buttonComponent, testCase)
        verify(Qt.colorEqual(button.background.color, Theme.accent))
        verify(Qt.colorEqual(button.textColour, Theme.textOnAccent))
        button.variant = Button.Secondary
        // The fill changes colour over `Theme.fast`.
        tryVerify(() => Qt.colorEqual(button.background.color, Theme.field))
        verify(Qt.colorEqual(button.textColour, Theme.text))
        button.variant = Button.Quiet
        verify(Qt.colorEqual(button.textColour, Theme.textSoft))
    }

    function test_the_spinner_stands_still_with_reduced_motion() {
        const spinner = createTemporaryObject(spinnerComponent, testCase)
        verify(spinner.turning)
        compare(spinner.sweep, 270)
        Theme.reducedMotion = true
        verify(!spinner.turning)
        // A still, full ring.
        compare(spinner.sweep, 360)
        compare(spinner.Accessible.ignored, true)
    }

    function test_icons_draw_the_bundled_outline() {
        verify(IconSet.path("cloud-off").length > 0)
        verify(IconSet.path("cloud-check").length > 0)
        verify(IconSet.path("unplug").length > 0)
        verify(IconSet.path("cloud-exclamation-point").length > 0)
        compare(IconSet.path("no-such-icon"), "")
        const icon = createTemporaryObject(iconComponent, testCase, { size: Theme.iconStatus })
        compare(icon.width, Theme.iconStatus)
        compare(icon.Accessible.ignored, true)
    }
}
