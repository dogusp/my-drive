// The window itself: its size, the page it shows for each state of the link, what its buttons
// ask the link, and, on the tests' private bus where no daemon can be started, the real link's
// answer.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive

TestCase {
    id: testCase

    name: "Main"
    when: windowShown

    // Stands in for DaemonStatus, so each state can be shown on demand.
    Component {
        id: fakeComponent

        QtObject {
            property int phase: DaemonStatus.Connecting
            property string appVersion: "1.0.0"
            property string daemonVersion: ""
            property string problem: ""
            property string body: ""
            property bool busy: false
            property int startRequests: 0

            function startAgain() {
                startRequests += 1
            }
        }
    }

    Component {
        id: mainComponent

        Main {}
    }

    // Stands in for WindowMemory: the size the window opens with, and what it hears.
    Component {
        id: fakeMemoryComponent

        QtObject {
            property int width: 900
            property int height: 650
            property bool maximized: false
            property var reports: []
            property int screenChanges: 0
            property int shownCalls: 0

            function report(width, height, visibility) {
                reports = reports.concat([[width, height, visibility]])
            }

            function screenChanged() {
                screenChanges += 1
            }

            function shown() {
                shownCalls += 1
            }
        }
    }

    // The real one; the test runner gives it a state folder holding 700×500, not maximised.
    Component {
        id: realMemoryComponent

        WindowMemory {}
    }

    // The real link to the daemon, as App.qml gives the window.
    Component {
        id: realStatusComponent

        DaemonStatus {}
    }

    SignalSpy {
        id: phaseChanges

        signalName: "phaseChanged"
    }

    function cleanup() {
        phaseChanges.clear()
    }

    function pageText(window, objectName) {
        return findChild(window.contentItem, objectName)
    }

    function shown(window) {
        tryVerify(() => window.visible)
        waitForRendering(window.contentItem)
        return window
    }

    function test_the_window_has_its_title_and_sizes() {
        const fake = createTemporaryObject(fakeComponent, testCase)
        const window = createTemporaryObject(mainComponent, testCase, { status: fake })
        compare(window.title, "my-drive")
        compare(window.width, 820)
        compare(window.height, 600)
        compare(window.minimumWidth, 640)
        compare(window.minimumHeight, 480)
    }

    function test_the_window_opens_with_the_remembered_size() {
        const fake = createTemporaryObject(fakeComponent, testCase)
        const memory = createTemporaryObject(fakeMemoryComponent, testCase)
        const window = shown(createTemporaryObject(mainComponent, testCase,
                                                   { status: fake, memory: memory }))
        compare(window.width, 900)
        compare(window.height, 650)
        compare(window.visibility, Window.Windowed)
        // Every change of size or state is reported, with the window's visibility.
        window.width = 1000
        tryVerify(() => memory.reports.some(r => r[0] === 1000 && r[1] === window.height
                                                 && r[2] === Window.Windowed))
        window.height = 700
        tryVerify(() => memory.reports.some(r => r[0] === 1000 && r[1] === 700))
        const before = memory.reports.length
        window.showMinimized()
        tryVerify(() => memory.reports.length > before
                        && memory.reports[memory.reports.length - 1][2] === Window.Minimized)
    }

    // The memory hears once that the first frame was shown, however many frames follow.
    function test_the_first_frame_is_reported_once() {
        const fake = createTemporaryObject(fakeComponent, testCase)
        const memory = createTemporaryObject(fakeMemoryComponent, testCase)
        const window = shown(createTemporaryObject(mainComponent, testCase,
                                                   { status: fake, memory: memory }))
        tryCompare(memory, "shownCalls", 1)
        window.width = 950
        waitForRendering(window.contentItem)
        window.width = 960
        waitForRendering(window.contentItem)
        compare(memory.shownCalls, 1)
    }

    // A size fitted again for another screen reaches the window.
    function test_a_refitted_size_resizes_the_window() {
        const fake = createTemporaryObject(fakeComponent, testCase)
        const memory = createTemporaryObject(fakeMemoryComponent, testCase)
        const window = shown(createTemporaryObject(mainComponent, testCase,
                                                   { status: fake, memory: memory }))
        memory.width = 760
        memory.height = 560
        tryCompare(window, "width", 760)
        tryCompare(window, "height", 560)
    }

    function test_a_window_remembered_maximised_opens_maximised() {
        const fake = createTemporaryObject(fakeComponent, testCase)
        const memory = createTemporaryObject(fakeMemoryComponent, testCase, { maximized: true })
        const window = shown(createTemporaryObject(mainComponent, testCase,
                                                   { status: fake, memory: memory }))
        tryCompare(window, "visibility", Window.Maximized)
        verify(memory.reports.some(r => r[2] === Window.Maximized))
    }

    function test_the_real_memory_reads_the_state_file() {
        const memory = createTemporaryObject(realMemoryComponent, testCase)
        compare(memory.width, 700)
        compare(memory.height, 500)
        compare(memory.maximized, false)
        const fake = createTemporaryObject(fakeComponent, testCase)
        const window = shown(createTemporaryObject(mainComponent, testCase,
                                                   { status: fake, memory: memory }))
        compare(window.width, 700)
        compare(window.height, 500)
        compare(window.visibility, Window.Windowed)
        // The remembered size fits this screen: on it, nothing is refitted.
        memory.screenChanged()
        compare(memory.width, 700)
        compare(memory.height, 500)
    }

    function test_each_state_shows_its_page() {
        const fake = createTemporaryObject(fakeComponent, testCase)
        const window = shown(createTemporaryObject(mainComponent, testCase, { status: fake }))
        tryVerify(() => window.contentItem.children[0].item?.Accessible.name === "Connecting to my-drive…")

        fake.daemonVersion = "1.0.1"
        fake.phase = DaemonStatus.Running
        tryVerify(() => pageText(window, "daemonVersion")?.text === "1.0.1")
        compare(pageText(window, "appVersion").text, "1.0.0")

        fake.daemonVersion = ""
        fake.problem = "It didn't answer in time."
        fake.phase = DaemonStatus.Stopped
        tryVerify(() => pageText(window, "startAgain") !== null)
        const button = pageText(window, "startAgain")
        compare(button.text, "Start again")
        // The page's one action has the focus as soon as the page shows.
        tryVerify(() => button.activeFocus)
        waitForRendering(button)
        mouseClick(button)
        compare(fake.startRequests, 1)

        fake.busy = true
        fake.phase = DaemonStatus.Starting
        tryCompare(pageText(window, "startAgain"), "text", "Starting…")
        verify(pageText(window, "startAgain").busy)
        fake.busy = false

        fake.phase = DaemonStatus.NoBus
        tryVerify(() => pageText(window, "tryAgain") !== null)
        waitForRendering(pageText(window, "tryAgain"))
        mouseClick(pageText(window, "tryAgain"))
        compare(fake.startRequests, 2)

        fake.problem = "It didn't answer in time."
        fake.phase = DaemonStatus.NotAnswering
        tryVerify(() => window.contentItem.children[0].item?.Accessible.name === "my-drive isn't answering")
        const retry = pageText(window, "tryAgain")
        compare(retry.text, "Try again")
        tryVerify(() => retry.activeFocus)
        keyClick(Qt.Key_Return)
        compare(fake.startRequests, 3)
        fake.busy = true
        tryCompare(retry, "text", "Trying again…")
        verify(retry.busy)
        fake.busy = false

        // The owner of the daemon's name failed the owner check (DESIGN §4.5): the page shows
        // the body the link gives, and follows it when the reason changes.
        const isnt = "The program answering in its place isn't the my-drive service installed "
                     + "on this system, so this window sends it nothing: no sign-in, no settings."
        fake.problem = "It wasn't started by your session's systemd as my-drived.service."
        fake.body = isnt
        fake.phase = DaemonStatus.NotOurService
        tryVerify(() => window.contentItem.children[0].item?.Accessible.name
                  === "my-drive can't trust its background service")
        compare(window.contentItem.children[0].item.body, isnt)
        compare(window.contentItem.children[0].item.Accessible.description, isnt + " "
                + "It wasn't started by your session's systemd as my-drived.service.")
        const couldNot = "my-drive couldn't make sure the program answering in its place is the "
                         + "my-drive service installed on this system, so this window sends it "
                         + "nothing: no sign-in, no settings."
        fake.body = couldNot
        fake.problem = "The check didn't finish in time: systemd or the message bus didn't answer."
        compare(window.contentItem.children[0].item.body, couldNot)
        fake.body = isnt
        fake.problem = "It wasn't started by your session's systemd as my-drived.service."
        const check = pageText(window, "tryAgain")
        compare(check.text, "Try again")
        tryVerify(() => check.activeFocus)
        verify(window.contentItem.children[0].item.announcement.endsWith(
                   "It wasn't started by your session's systemd as my-drived.service."))
        keyClick(Qt.Key_Space)
        compare(fake.startRequests, 4)
        fake.busy = true
        tryCompare(check, "text", "Trying again…")
    }

    // Tab and Shift+Tab on a page whose one control already has the focus: Qt finds nowhere
    // else to go and would leave the focus as the page set it, with no ring; the window gives it
    // again as Tab would, so the ring shows (DESIGN §4.3; found with tools/desktop-tests on GNOME
    // and Plasma). Each key from a fresh page, whose focus came with it and shows no ring.
    function test_tab_shows_the_focus_ring_on_a_page_with_one_control_data() {
        return [
            { tag: "Tab", key: Qt.Key_Tab, modifiers: Qt.NoModifier },
            { tag: "Shift+Tab", key: Qt.Key_Tab, modifiers: Qt.ShiftModifier },
            { tag: "Backtab", key: Qt.Key_Backtab, modifiers: Qt.ShiftModifier },
        ]
    }

    function test_tab_shows_the_focus_ring_on_a_page_with_one_control(data) {
        const fake = createTemporaryObject(fakeComponent, testCase,
                                           { phase: DaemonStatus.Stopped })
        const window = shown(createTemporaryObject(mainComponent, testCase, { status: fake }))
        tryVerify(() => pageText(window, "startAgain") !== null)
        const button = pageText(window, "startAgain")
        const ring = findChild(button, "focusRing")
        tryVerify(() => button.activeFocus)
        // Opening a page is not a keyboard action: no ring yet.
        verify(!button.visualFocus)
        verify(!ring.visible)

        keyClick(data.key, data.modifiers)
        verify(button.activeFocus)
        verify(button.visualFocus)
        verify(ring.visible)
        // And again: the ring stays, the focus does not wander.
        keyClick(data.key, data.modifiers)
        verify(button.activeFocus)
        verify(ring.visible)

        keyClick(Qt.Key_Space)
        compare(fake.startRequests, 1)
    }

    // Ctrl+Tab and Alt+Tab are not focus keys (Qt's own rule): the page's focus stays as it
    // came, with no ring.
    function test_ctrl_and_alt_tab_do_not_move_the_focus_data() {
        return [
            { tag: "Ctrl+Tab", modifiers: Qt.ControlModifier },
            { tag: "Alt+Tab", modifiers: Qt.AltModifier },
            { tag: "Ctrl+Shift+Tab", modifiers: Qt.ControlModifier | Qt.ShiftModifier },
        ]
    }

    function test_ctrl_and_alt_tab_do_not_move_the_focus(data) {
        const fake = createTemporaryObject(fakeComponent, testCase,
                                           { phase: DaemonStatus.Stopped })
        const window = shown(createTemporaryObject(mainComponent, testCase, { status: fake }))
        tryVerify(() => pageText(window, "startAgain") !== null)
        const button = pageText(window, "startAgain")
        const ring = findChild(button, "focusRing")
        tryVerify(() => button.activeFocus)
        keyClick(Qt.Key_Tab, data.modifiers)
        verify(button.activeFocus)
        verify(!button.visualFocus)
        verify(!ring.visible)
    }

    // When the window's background thread could not start, Try again on the No session bus
    // page pulses `busy` (DaemonStatus.startAgain); a retry that fails the same way changes no
    // text, and its end is still shown and announced.
    function test_a_retry_that_fails_the_same_way_is_shown_and_announced() {
        const fake = createTemporaryObject(fakeComponent, testCase,
            { phase: DaemonStatus.NoBus,
              problem: "cannot start the window's background thread: Resource temporarily unavailable" })
        const window = shown(createTemporaryObject(mainComponent, testCase, { status: fake }))
        tryVerify(() => pageText(window, "tryAgain") !== null)
        const page = window.contentItem.children[0].item
        const button = pageText(window, "tryAgain")
        announcements.target = page
        announcements.clear()
        fake.busy = true
        compare(button.text, "Trying again…")
        verify(button.busy)
        fake.busy = false
        announcements.wait(1000)
        compare(announcements.count, 1)
        compare(announcements.signalArguments[0][0],
                "my-drive can't be reached. cannot start the window's background thread: "
                + "Resource temporarily unavailable")
        compare(button.text, "Try again")
    }

    SignalSpy {
        id: announcements

        signalName: "announced"
    }

    // The real link, on the tests' private bus: nothing can start the daemon there, so the
    // window shows "my-drive stopped" and says why, and Start again asks again.
    function test_the_real_link_reports_a_daemon_that_cannot_be_started() {
        const status = createTemporaryObject(realStatusComponent, testCase)
        const window = shown(createTemporaryObject(mainComponent, testCase, { status: status }))
        compare(status.appVersion.length > 0, true)
        tryCompare(status, "phase", DaemonStatus.Stopped, 15000)
        compare(status.problem,
                "It isn't installed for this session, so it can't be started from here.")
        tryVerify(() => pageText(window, "startAgain") !== null)
        // Start again goes through Starting, then back to Stopped: at least two changes.
        phaseChanges.target = status
        phaseChanges.clear()
        mouseClick(pageText(window, "startAgain"))
        tryVerify(() => phaseChanges.count >= 2, 15000)
        compare(status.phase, DaemonStatus.Stopped)
        compare(status.busy, false)
        compare(status.daemonVersion, "")
    }
}
