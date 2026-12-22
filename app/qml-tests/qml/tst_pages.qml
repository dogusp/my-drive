// The pages the window shows for each state of the daemon, at the smallest window size, with
// the keyboard.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive

TestCase {
    id: testCase

    name: "Pages"
    width: Theme.windowMinWidth
    height: Theme.windowMinHeight
    visible: true
    when: windowShown

    Component {
        id: stoppedComponent

        StoppedPage {
            anchors.fill: parent
        }
    }

    Component {
        id: noBusComponent

        NoBusPage {
            anchors.fill: parent
        }
    }

    Component {
        id: notAnsweringComponent

        NotAnsweringPage {
            anchors.fill: parent
        }
    }

    Component {
        id: notOurServiceComponent

        // The longer of its two bodies, so "fits" is checked at its worst.
        NotOurServicePage {
            anchors.fill: parent
            body: testCase.bodyCouldNotMakeSure
        }
    }

    Component {
        id: connectingComponent

        ConnectingPage {
            anchors.fill: parent
        }
    }

    Component {
        id: aboutComponent

        AboutTab {
            anchors.fill: parent
        }
    }

    // What the About tab reads of `Accounts`. It outlives the pages made with it.
    component Versions: QtObject {
        property string version: "0.1.0-dev"
        property string service: ""
        property string installed: "A development build"
        property string sourceAddress: "https://example.com/source"
        property string issuesAddress: "https://example.com/issues"

        function act(name) {}
    }

    Versions {
        id: versions
    }

    Versions {
        id: longVersions

        version: "1.0.0-" + "x".repeat(120)
        service: "The background service is version " + version
    }

    SignalSpy {
        id: requests
    }

    function cleanup() {
        requests.clear()
        Theme.textScale = 1
    }

    function texts(item) {
        let found = []
        if (item.textFormat !== undefined && item.visible)
            found.push(item.text)
        for (const child of item.children)
            found = found.concat(texts(child))
        return found
    }

    function test_the_stopped_page_says_what_happened_and_offers_start_again() {
        const page = createTemporaryObject(stoppedComponent, testCase)
        const shown = texts(page)
        verify(shown.indexOf("my-drive stopped") >= 0, shown)
        verify(shown.indexOf("The part of my-drive that syncs in the background isn't running, "
                             + "so nothing is syncing.") >= 0, shown)
        compare(page.Accessible.name, "my-drive stopped")
        // The window gives the page focus (Main.qml); the page hands it to its action.
        page.forceActiveFocus()
        const button = findChild(page, "startAgain")
        compare(button.text, "Start again")
        verify(button.activeFocus, "Start again does not have the focus")
        requests.target = page
        requests.signalName = "startRequested"
        keyClick(Qt.Key_Return)
        compare(requests.count, 1)
        mouseClick(button)
        compare(requests.count, 2)
    }

    function test_the_detail_line_shows_only_when_there_is_one() {
        const page = createTemporaryObject(stoppedComponent, testCase)
        const before = texts(page).length
        page.detail = "It couldn't be started: exited with status 1"
        const shown = texts(page)
        compare(shown.length, before + 1)
        verify(shown.indexOf("It couldn't be started: exited with status 1") >= 0)
    }

    function test_starting_shows_progress_on_the_button() {
        const page = createTemporaryObject(stoppedComponent, testCase, { starting: true })
        const button = findChild(page, "startAgain")
        compare(button.text, "Starting…")
        verify(button.busy)
    }

    function test_without_a_bus_try_again_is_offered() {
        const page = createTemporaryObject(noBusComponent, testCase)
        page.forceActiveFocus()
        const button = findChild(page, "tryAgain")
        verify(button.activeFocus)
        requests.target = page
        requests.signalName = "retryRequested"
        keyClick(Qt.Key_Space)
        compare(requests.count, 1)
    }

    function test_connecting_says_so() {
        const page = createTemporaryObject(connectingComponent, testCase)
        verify(texts(page).indexOf("Connecting to my-drive…") >= 0)
        compare(page.Accessible.name, "Connecting to my-drive…")
    }

    // At the smallest window everything fits inside the page, centred, and nothing is cut off.
    function test_pages_fit_the_smallest_window_data() {
        return [
            { tag: "stopped", component: stoppedComponent, text: "my-drive stopped" },
            { tag: "no bus", component: noBusComponent, text: "my-drive can't be reached" },
            { tag: "not answering", component: notAnsweringComponent,
              text: "my-drive isn't answering" },
            { tag: "not our service", component: notOurServiceComponent,
              text: "my-drive can't trust its background service" }
        ]
    }

    function test_pages_fit_the_smallest_window(data) {
        const page = createTemporaryObject(data.component, testCase)
        waitForRendering(page)
        const items = []
        const collect = item => {
            if (item.visible && item.width > 0 && (item.textFormat !== undefined
                                                   || item.objectName !== ""))
                items.push(item)
            for (const child of item.children)
                collect(child)
        }
        collect(page)
        verify(items.length > 0)
        for (const item of items) {
            const box = item.mapToItem(page, 0, 0, item.width, item.height)
            verify(box.x >= 0 && box.x + box.width <= page.width + 0.5,
                   (item.text ?? item.objectName) + " is cut off horizontally: " + JSON.stringify(box))
            verify(box.y >= 0 && box.y + box.height <= page.height + 0.5,
                   (item.text ?? item.objectName) + " is cut off vertically: " + JSON.stringify(box))
        }
        // The card and the buttons are centred.
        for (const name of ["startAgain", "tryAgain", "appVersion"]) {
            const item = findChild(page, name)
            if (!item)
                continue
            const centred = name === "appVersion" ? item.parent.parent : item
            const box = centred.mapToItem(page, 0, 0, centred.width, centred.height)
            fuzzyCompare(box.x + box.width / 2, page.width / 2, 1)
        }
    }

    function test_a_daemon_that_does_not_answer_is_told_and_try_again_asks_again() {
        const page = createTemporaryObject(notAnsweringComponent, testCase,
                                           { detail: "It didn't answer in time." })
        const shown = texts(page)
        verify(shown.indexOf("my-drive isn't answering") >= 0, shown)
        verify(shown.indexOf("The part of my-drive that syncs in the background is running but "
                             + "doesn't answer.") >= 0, shown)
        verify(shown.indexOf("It didn't answer in time.") >= 0, shown)
        page.forceActiveFocus()
        const button = findChild(page, "tryAgain")
        verify(button.activeFocus)
        requests.target = page
        requests.signalName = "retryRequested"
        keyClick(Qt.Key_Return)
        compare(requests.count, 1)
        page.retrying = true
        compare(button.text, "Trying again…")
        verify(button.busy)
    }

    // The two bodies of the Not our service page, as DaemonStatus gives them (DESIGN §4.5).
    readonly property string bodyIsnt: "The program answering in its place isn't the my-drive "
        + "service installed on this system, so this window sends it nothing: no sign-in, no "
        + "settings."
    readonly property string bodyCouldNotMakeSure: "my-drive couldn't make sure the program "
        + "answering in its place is the my-drive service installed on this system, so this "
        + "window sends it nothing: no sign-in, no settings."

    // DESIGN §4.5: the owner of the daemon's name failed the owner check. The page says so,
    // shows the body and the reason it is given, and Try again asks the link again (which
    // checks, never starts). A screen reader reads the body and the detail as its description.
    function test_an_owner_that_fails_the_check_is_told_and_try_again_checks_again_data() {
        return [
            { tag: "proved not ours (A)", body: bodyIsnt,
              detail: "Its service file isn't one your system installed, or someone other than "
                      + "root can change it: "
                      + "\u2068/home/user/.config/systemd/user/my-drived.service\u2069." },
            { tag: "could not check (B)", body: bodyCouldNotMakeSure,
              detail: "my-drived.service isn't running right now (systemd says "
                      + "\u2068deactivating\u2069), so my-drive can't check it." }
        ]
    }

    function test_an_owner_that_fails_the_check_is_told_and_try_again_checks_again(data) {
        const page = createTemporaryObject(notOurServiceComponent, testCase,
                                           { body: data.body, detail: data.detail })
        const shown = texts(page)
        verify(shown.indexOf("my-drive can't trust its background service") >= 0, shown)
        verify(shown.indexOf(data.body) >= 0, shown)
        verify(shown.indexOf(data.detail) >= 0, shown)
        // Only the body it was given: never both.
        const other = data.body === bodyIsnt ? bodyCouldNotMakeSure : bodyIsnt
        verify(shown.indexOf(other) < 0, shown)
        compare(page.Accessible.name, "my-drive can't trust its background service")
        compare(page.Accessible.description, data.body + " " + data.detail)
        compare(page.announcement, "my-drive can't trust its background service. " + data.detail)
        compare(page.iconName, "shield-exclamation-point")
        verify(IconSet.path(page.iconName).length > 0)
        page.forceActiveFocus()
        const button = findChild(page, "tryAgain")
        compare(button.text, "Try again")
        verify(button.activeFocus)
        requests.target = page
        requests.signalName = "retryRequested"
        keyClick(Qt.Key_Return)
        compare(requests.count, 1)
        mouseClick(button)
        compare(requests.count, 2)
        page.retrying = true
        compare(button.text, "Trying again…")
        verify(button.busy)
    }

    // A page without a detail line describes itself with its body alone.
    function test_the_description_is_the_body_without_a_detail() {
        const page = createTemporaryObject(stoppedComponent, testCase)
        compare(page.Accessible.description, "The part of my-drive that syncs in the background "
                                             + "isn't running, so nothing is syncing.")
        page.detail = "It started but stopped again right away."
        compare(page.Accessible.description, "The part of my-drive that syncs in the background "
                                             + "isn't running, so nothing is syncing. It started "
                                             + "but stopped again right away.")
    }

    // Announcements made as pages are created, before a SignalSpy could be attached to them.
    property var announcedOnShow: []

    Component {
        id: announcingStoppedComponent

        StoppedPage {
            anchors.fill: parent
            onAnnounced: text => testCase.announcedOnShow.push(text)
        }
    }

    Component {
        id: announcingNotAnsweringComponent

        NotAnsweringPage {
            anchors.fill: parent
            detail: "It didn't answer in time."
            onAnnounced: text => testCase.announcedOnShow.push(text)
        }
    }

    SignalSpy {
        id: announcements

        signalName: "announced"
    }

    // What a screen reader is told: the title, and the detail when there is one.
    function test_each_page_announces_its_title_and_detail() {
        const page = createTemporaryObject(stoppedComponent, testCase)
        compare(page.announcement, "my-drive stopped")
        page.detail = "It started but stopped again right away."
        compare(page.announcement, "my-drive stopped. It started but stopped again right away.")
    }

    // The page is announced as it appears, with its detail.
    function test_a_page_is_announced_when_it_appears() {
        announcedOnShow = []
        createTemporaryObject(announcingStoppedComponent, testCase)
        compare(announcedOnShow, ["my-drive stopped"])
        createTemporaryObject(announcingNotAnsweringComponent, testCase)
        compare(announcedOnShow, ["my-drive stopped",
                                  "my-drive isn't answering. It didn't answer in time."])
    }

    // A new detail is announced; a detail and the end of the action that change together are
    // announced once.
    function test_a_new_detail_is_announced_once() {
        const page = createTemporaryObject(stoppedComponent, testCase, { starting: true })
        announcements.clear()
        announcements.target = page
        page.detail = "It couldn't be started: exited"
        page.starting = false
        announcements.wait(1000)
        compare(announcements.count, 1)
        compare(announcements.signalArguments[0][0],
                "my-drive stopped. It couldn't be started: exited")
        wait(50)
        compare(announcements.count, 1)
    }

    // Try again that fails the same way changes neither the page nor its detail: its end is
    // still announced, or a screen reader user would hear nothing.
    function test_the_end_of_an_action_without_a_change_is_announced() {
        const page = createTemporaryObject(notAnsweringComponent, testCase,
                                           { detail: "It didn't answer in time." })
        announcements.clear()
        announcements.target = page
        page.retrying = true
        wait(50)
        compare(announcements.count, 0)
        page.retrying = false
        announcements.wait(1000)
        compare(announcements.count, 1)
        compare(announcements.signalArguments[0][0],
                "my-drive isn't answering. It didn't answer in time.")
    }

    Component {
        id: plainLabelComponent

        Label {
            textStyle: Theme.Small
            strong: true
        }
    }

    // A version reads as text ("0.1.0-dev"), not as figures in a column: tabular figures
    // (Inter's `tnum`) also widen its hyphen and dots, which then stand apart.
    function test_a_version_is_set_as_plain_text() {
        const page = createTemporaryObject(aboutComponent, testCase, {
            accounts: versions
        })
        const label = findChild(page, "version")
        compare(label.text, "my-drive 0.1.0-dev")
        verify(!("tnum" in label.font.features), JSON.stringify(label.font.features))
        const plain = createTemporaryObject(plainLabelComponent, testCase, { text: "0.1.0-dev" })
        const tabular = createTemporaryObject(plainLabelComponent, testCase,
                                              { text: "0.1.0-dev", tabular: true })
        verify(tabular.implicitWidth > plain.implicitWidth,
               tabular.implicitWidth + " vs " + plain.implicitWidth)
    }

    // The daemon's own version, when it differs, however long: it wraps inside the page.
    function test_a_long_version_stays_inside_the_page() {
        const page = createTemporaryObject(aboutComponent, testCase, {
            accounts: longVersions
        })
        waitForRendering(page)
        for (const name of ["version", "service"]) {
            const label = findChild(page, name)
            verify(label.visible)
            verify(label.lineCount > 1, name)
            verify(label.contentWidth <= label.width, name + " " + label.contentWidth)
            verify(label.mapToItem(page, label.width, 0).x <= page.width, name)
        }
    }

    // At twice the text size in the smallest window, the page scrolls, and its action is
    // scrolled into view when it has the focus.
    function test_large_text_scrolls_to_the_focused_action_data() {
        return [
            { tag: "stopped", component: stoppedComponent, button: "startAgain",
              signal: "startRequested" },
            { tag: "no bus", component: noBusComponent, button: "tryAgain",
              signal: "retryRequested" },
            { tag: "not answering", component: notAnsweringComponent, button: "tryAgain",
              signal: "retryRequested" },
            { tag: "not our service", component: notOurServiceComponent, button: "tryAgain",
              signal: "retryRequested" }
        ]
    }

    function test_large_text_scrolls_to_the_focused_action(data) {
        Theme.textScale = 2
        const page = createTemporaryObject(data.component, testCase,
                                           { detail: "A detail long enough to take a few "
                                                     + "lines of its own at twice the size "
                                                     + "of the usual text, as a long message "
                                                     + "from the bus would." })
        waitForRendering(page)
        const scroller = findChild(page, "scroller")
        verify(scroller.contentHeight > scroller.height,
               "the page does not need to scroll at text scale 2; make the detail longer")
        verify(scroller.interactive)
        page.forceActiveFocus()
        const button = findChild(page, data.button)
        tryVerify(() => button.activeFocus)
        tryVerify(() => {
            const box = button.mapToItem(page, 0, 0, button.width, button.height)
            return box.y >= 0 && box.y + box.height <= page.height
        }, 2000, "the focused button is not scrolled into view")
        requests.target = page
        requests.signalName = data.signal
        keyClick(Qt.Key_Space)
        compare(requests.count, 1)
    }
}
