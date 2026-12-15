// The window follows the Settings portal live: the runner serves a fake portal on the tests'
// private bus (dark, no high contrast), and TestSupport changes its settings as a user would.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive
import io.github.dogusp.MyDrive.Testing

TestCase {
    id: testCase

    name: "Portal"

    readonly property string appearance: "org.freedesktop.appearance"

    function cleanup() {
        TestSupport.changeSetting(appearance, "color-scheme", 1)
        TestSupport.changeSetting(appearance, "contrast", 0)
        tryCompare(Appearance, "scheme", Appearance.Dark, 5000)
        tryCompare(Appearance, "highContrast", false, 5000)
    }

    function test_the_scheme_follows_the_portal() {
        Theme.choice = Theme.FollowSystem
        tryCompare(Appearance, "scheme", Appearance.Dark, 5000)
        tryCompare(Theme, "dark", true, 5000)
        TestSupport.changeSetting(appearance, "color-scheme", 2)
        tryCompare(Theme, "dark", false, 5000)
        TestSupport.changeSetting(appearance, "color-scheme", 1)
        tryCompare(Theme, "dark", true, 5000)
        // "No preference" is light.
        TestSupport.changeSetting(appearance, "color-scheme", 0)
        tryCompare(Theme, "dark", false, 5000)
    }

    function test_high_contrast_follows_the_portal() {
        TestSupport.changeSetting(appearance, "contrast", 1)
        tryCompare(Appearance, "highContrast", true, 5000)
    }
}
