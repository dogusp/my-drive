// Theme: the DESIGN §3 tokens in light and dark, their WCAG contrast, high contrast, the text
// scale, reduced motion and the bundled font.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive

TestCase {
    id: testCase

    name: "Theme"

    function cleanup() {
        Theme.choice = Theme.FollowSystem
        Theme.highContrast = false
        Theme.reducedMotion = false
        Theme.textScale = 1
    }

    // WCAG 2.x relative luminance and contrast ratio.
    function luminance(colour) {
        const channel = c => c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)
        return 0.2126 * channel(colour.r) + 0.7152 * channel(colour.g) + 0.0722 * channel(colour.b)
    }

    function contrast(a, b) {
        const la = luminance(a)
        const lb = luminance(b)
        return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05)
    }

    function sameColour(actual, expected, what) {
        verify(Qt.colorEqual(actual, expected), what + ": " + actual + " is not " + expected)
    }

    function test_tokens_data() {
        return [
            { tag: "light", choice: Theme.Light, surface: "#FFFFFF", ground: "#F4F5F7",
              text: "#1B1C1F", muted: "#5B606A", accent: "#2457D6", textOnAccent: "#FFFFFF",
              control: "#7D838E", success: "#1E8A4C", warning: "#A65A00", danger: "#C2362B" },
            { tag: "dark", choice: Theme.Dark, surface: "#202328", ground: "#1A1C20",
              text: "#ECEDEF", muted: "#A3A8B1", accent: "#7EA2FF", textOnAccent: "#0E1730",
              control: "#7A808B", success: "#4CC38A", warning: "#F0A54A", danger: "#FF8A7A" }
        ]
    }

    function test_tokens(data) {
        Theme.choice = data.choice
        compare(Theme.dark, data.tag === "dark")
        for (const token of ["surface", "ground", "text", "muted", "accent", "textOnAccent",
                             "control", "success", "warning", "danger"])
            sameColour(Theme[token], data[token], token)
        // Overlays are `text` at 6 % and 12 %.
        fuzzyCompare(Theme.hoverOverlay.a, 0.06, 0.005)
        fuzzyCompare(Theme.pressedOverlay.a, 0.12, 0.005)
        sameColour(Qt.rgba(Theme.hoverOverlay.r, Theme.hoverOverlay.g, Theme.hoverOverlay.b, 1),
                   data.text, "hoverOverlay")
    }

    function test_contrast_data() {
        return [
            { tag: "light", choice: Theme.Light, highContrast: false },
            { tag: "dark", choice: Theme.Dark, highContrast: false },
            { tag: "light, high contrast", choice: Theme.Light, highContrast: true },
            { tag: "dark, high contrast", choice: Theme.Dark, highContrast: true }
        ]
    }

    // Every pair of DESIGN §3.1's contrast table meets the WCAG level it needs.
    function test_contrast(data) {
        Theme.choice = data.choice
        Theme.highContrast = data.highContrast
        const body = [
            ["text", "surface"], ["text", "selected"], ["textSoft", "surface"],
            ["muted", "surface"], ["muted", "ground"], ["muted", "selected"],
            ["textOnAccent", "accent"], ["textOnAccent", "accentHover"], ["textOnAccent", "accentPressed"],
            ["accent", "surface"], ["link", "surface"], ["warning", "surface"],
            ["danger", "surface"], ["text", "field"], ["muted", "warningTint"],
            ["muted", "successTint"], ["muted", "dangerTint"], ["text", "successTint"]
        ]
        for (const [fore, back] of body)
            verify(contrast(Theme[fore], Theme[back]) >= 4.5,
                   fore + " on " + back + ": " + contrast(Theme[fore], Theme[back]).toFixed(2))
        const large = [
            ["control", "surface"], ["control", "ground"], ["control", "selected"],
            ["success", "surface"], ["accent", "surface"], ["success", "successTint"],
            ["warning", "warningTint"], ["danger", "dangerTint"], ["accent", "accentTint"]
        ]
        for (const [fore, back] of large)
            verify(contrast(Theme[fore], Theme[back]) >= 3,
                   fore + " on " + back + ": " + contrast(Theme[fore], Theme[back]).toFixed(2))
    }

    function test_high_contrast() {
        Theme.highContrast = true
        for (const scheme of [Theme.Light, Theme.Dark]) {
            Theme.choice = scheme
            sameColour(Theme.line, Theme.control, "line")
            sameColour(Theme.divider, Theme.control, "divider")
            sameColour(Theme.lineStrong, Theme.control, "lineStrong")
            sameColour(Theme.muted, Theme.textSoft, "muted")
            compare(Theme.focusRingWidth, 3)
        }
        Theme.highContrast = false
        compare(Theme.focusRingWidth, 2)
    }

    function test_text_scale() {
        compare(Theme.font(Theme.Body, false, false).pixelSize, 14)
        compare(Theme.font(Theme.Title, false, false).weight, Font.Bold)
        compare(Theme.font(Theme.Body, true, false).weight, Font.DemiBold)
        compare(Theme.lineHeight(Theme.Body), 20)
        Theme.textScale = 1.5
        compare(Theme.font(Theme.Body, false, false).pixelSize, 21)
        compare(Theme.font(Theme.Title, false, false).pixelSize, 36)
        compare(Theme.lineHeight(Theme.Body), 30)
    }

    function test_reduced_motion() {
        compare(Theme.base, 160)
        compare(Theme.slow, 220)
        compare(Theme.slideDistance, 8)
        Theme.reducedMotion = true
        compare(Theme.base, Theme.fast)
        compare(Theme.slow, Theme.fast)
        compare(Theme.slideDistance, 0)
    }

    function test_the_bundled_font_is_loaded() {
        for (const loader of Theme.fonts)
            compare(loader.status, FontLoader.Ready)
        verify(Qt.fontFamilies().indexOf("Inter") >= 0, "Inter is not among the font families")
        compare(Theme.font(Theme.Body, false, false).family, "Inter")
    }

    function test_the_scheme_follows_the_system_until_chosen() {
        compare(Theme.choice, Theme.FollowSystem)
        compare(Theme.dark, Theme.systemDark)
        Theme.choice = Theme.Dark
        verify(Theme.dark)
        Theme.choice = Theme.Light
        verify(!Theme.dark)
    }
}
