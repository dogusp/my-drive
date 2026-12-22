// The account screens in the real window (DESIGN §15): App with its real Rust side, on the
// tests' private bus, against a fake daemon whose accounts and answers each test sets
// (TestSupport.tell). What each page says and does, where the focus is, and the keys.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive
import io.github.dogusp.MyDrive.Testing

TestCase {
    id: testCase

    name: "Accounts"
    when: windowShown

    Component {
        id: appComponent

        App {}
    }

    // Pastes what the window put on the clipboard.
    TextEdit {
        id: clipboard
    }

    // Another program's window: without a parent, or the app's window would count as active with
    // it.
    Window {
        id: other

        transientParent: null
        width: 100
        height: 100
    }

    property var app: null

    function init() {
        compare(TestSupport.runDaemon(true), "")
    }

    function cleanup() {
        if (app)
            app.destroy()
        app = null
        TestSupport.runDaemon(false)
        Theme.textScale = 1
        wait(0)
    }

    function tell(line) {
        compare(TestSupport.tell(line), "", line)
    }

    // Opens the window with these accounts, once its first page shows.
    function open(accounts) {
        if (accounts)
            tell("accounts " + accounts)
        app = appComponent.createObject(testCase)
        verify(app)
        tryVerify(() => app.visible)
        app.requestActivate()
        tryVerify(() => app.active)
        tryVerify(() => work() !== null, 10000, "the daemon's accounts never showed")
        // Past the moment in which dialogs take no key.
        wait(Theme.keyGuard + 50)
        return app
    }

    // The Workspace.
    function work() {
        const item = app.contentItem.children[0].item
        return item && item.pane !== undefined ? item : null
    }

    function find(name) {
        return item(name, app.contentItem) ?? item(name, work()?.dialog.contentItem)
    }

    // The visible item of this name.
    function item(name, root) {
        if (!root || !root.visible)
            return null
        if (root.objectName === name)
            return root
        const children = root.contentItem && root.contentItem !== root && root.children.length === 0
            ? [root.contentItem] : root.children
        for (let i = 0; i < children.length; ++i) {
            const found = item(name, children[i])
            if (found)
                return found
        }
        return null
    }

    function shows(name) {
        tryVerify(() => find(name) !== null, 5000, "no " + name)
        return find(name)
    }

    // Clicks `target` where it is once the layout has settled: one that has just appeared is
    // still moved by it.
    function click(target) {
        waitForPolish(app)
        mouseClick(target)
    }

    // Without the isolates around names (DESIGN §14), which nobody sees.
    function plain(text) {
        return (text ?? "").replace(/[\u2068\u2069]/g, "")
    }

    // Waits for `done`, and says what `seen` gives when it never comes.
    function until(done, seen) {
        for (let i = 0; i < 100 && !done(); ++i)
            wait(50)
        verify(done(), done() ? "" : seen())
    }

    function says(name, text) {
        until(() => plain(find(name)?.text) === text,
              () => name + " reads: " + plain(find(name)?.text) + "\nwanted: " + text)
    }

    function focused(name) {
        until(() => (find(name)?.activeFocus ?? false),
              () => name + " has no focus; it is on " + app.activeFocusItem + " "
                    + app.activeFocusItem?.objectName)
    }

    function dialogIs(title) {
        until(() => work().dialog.opened && plain(work().dialog.title) === title,
              () => "the dialog is: " + plain(work().dialog.title) + "\nwanted: " + title)
        // It has said its words and put the focus on the control of its state.
        tryVerify(() => work().dialog.said === work().dialog.words)
    }

    function noDialog() {
        tryVerify(() => !work().dialog.visible, 5000)
    }

    // The name of each control Tab stops at, from the one with the focus back to it.
    function stops() {
        const names = []
        const first = app.activeFocusItem
        do {
            const now = app.activeFocusItem
            names.push(now.objectName === "input" ? now.parent.parent.objectName : now.objectName)
            keyClick(Qt.Key_Tab)
        } while (app.activeFocusItem !== first && names.length < 40)
        return names
    }

    // No text under `root` ends right of `edge`.
    function nothingLeaves(root, edge) {
        waitForPolish(app)
        for (const label of texts(root, [])) {
            const right = label.mapToItem(edge, label.width, 0).x
            verify(right <= edge.width + 1, label.text + " reaches " + right)
        }
    }

    // Everything is set in our font, and nothing on screen is an empty box: every text has the room its shortest line needs, and
    // one that does not wrap or end in "…" has all of its width.
    function nothingIsCut() {
        waitForRendering(app.contentItem)
        for (const root of [work() ?? app.contentItem, work()?.dialog.contentItem]) {
            for (const label of texts(root, [])) {
                // Ours, whatever the desktop's font is.
                compare(label.font.family, Theme.font(Theme.Body, false, false).family,
                        label.text)
                verify(label.width > 0 && label.height > 0, "no room for: " + label.text)
                if (label.wrapMode === Text.NoWrap && label.elide === Text.ElideNone)
                    verify(label.width >= label.implicitWidth - 1, "cut: " + label.text)
                verify(label.lineCount === undefined || label.text.includes(" ")
                       || label.lineCount === 1 || label.contentWidth > label.width / 2,
                       "broken up: " + label.text)
            }
        }
    }

    function calls(start) {
        return TestSupport.calls().split("\n").filter(call => call.startsWith(start)).length
    }

    // Every text on screen, to look for what must not be there or would be cut.
    function texts(root, found) {
        if (!root || !root.visible)
            return found
        if (root.textFormat !== undefined && root.text !== undefined && root.text !== "")
            found.push(root)
        for (const child of root.children)
            texts(child, found)
        return found
    }

    // ---- Adding an account ------------------------------------------------------------------

    function test_the_first_run() {
        open("")
        compare(find("sidebar"), null)
        compare(work().pane.item.Accessible.name, "Welcome to my-drive")
        const all = texts(work(), []).map(label => label.text)
        verify(all.includes("This early version signs in and shows your storage. "
                            + "It doesn't sync files yet."), all)
        focused("addAccount")
        nothingIsCut()
        // Settings has nothing to set yet.
        keyClick(Qt.Key_Comma, Qt.ControlModifier)
        keyClick(Qt.Key_Escape)
        verify(find("addAccount") !== null)

        keyClick(Qt.Key_Return)
        says("signInTitle", "Sign in to OneDrive")
        focused("signInPrimary")
        compare(stops(), ["signInPrimary", "advanced", "cancelSetup"])
        // Esc is Cancel setup here, and the focus is back where it was.
        keyClick(Qt.Key_Escape)
        focused("addAccount")

        keyClick(Qt.Key_N, Qt.ControlModifier)
        focused("signInPrimary")
        keyClick(Qt.Key_Return)
        says("signInTitle", "Continue in your browser")
        says("signInBody", "A sign-in page from login.microsoftonline.com opened in your browser. "
                           + "Come back here when you're done.")
        focused("signInCancel")
        compare(work().pane.item.Accessible.name, "Continue in your browser")
        compare(shows("signInSpinner").Accessible.name, "Waiting for sign-in")
        compare(stops(), ["signInCancel", "cancelSetup", "copyAddress", "openAddress"])
        // Esc stops this attempt only.
        keyClick(Qt.Key_Escape)
        says("signInTitle", "Sign in to OneDrive")
        focused("signInPrimary")

        keyClick(Qt.Key_Space)
        says("signInTitle", "Continue in your browser")
        tell("sign-in ok")
        says("statusTitle", "Not syncing yet")
        says("statusDetail", "This version of my-drive signs in and shows your storage; syncing "
                             + "comes later. Nothing on OneDrive is changed.")
        compare(work().pane.item.Accessible.name, "Personal: Not syncing yet")
        verify(work().toast.text.startsWith("Signed in as "), work().toast.text)
        verify(work().toast.open)
        // The page has no control: the account's row has the focus.
        focused("account0")
        verify(find("account0").selected)
    }

    function test_the_address_is_copied_and_the_keyring_pages_wait() {
        open("")
        tell("sign-in no_browser")
        click(shows("addAccount"))
        focused("signInPrimary")
        keyClick(Qt.Key_Return)
        says("signInBody", "my-drive couldn't open a browser. Copy the sign-in address and paste "
                           + "it into one.")
        focused("copyAddress")
        compare(find("copyAddress").variant, Button.Primary)
        keyClick(Qt.Key_Return)
        tryCompare(work().toast, "text", "Address copied")
        clipboard.clear()
        clipboard.paste()
        verify(clipboard.text.startsWith("https://login.microsoftonline.com/common/oauth2/"))

        for (const [plan, title] of [["keyring", "Unlock your keyring"],
                                     ["creating", "Set up your keyring"]]) {
            tell("sign-in " + plan)
            says("signInTitle", title)
            focused("signInCancel")
            says("signInNote", "If you cancel, your desktop's window stays open; close it there.")
            compare(find("signInCancel").Accessible.description, find("signInNote").text)
            compare(find("copyAddress"), null)
        }
        click(find("signInCancel"))
        says("signInTitle", "Sign in to OneDrive")
        tryVerify(() => calls("CancelSignIn(") === 1)
    }

    function test_every_error_has_its_page_data() {
        const again = ["Try again"]
        return [
            ["no_secret_store not_running", "my-drive needs a password store"],
            ["no_secret_store not_answering", "my-drive couldn't use your password store"],
            ["no_secret_store no_encryption", "Your password store can't take your sign-in safely"],
            ["no_default_keyring", "Choose a default keyring"],
            ["keyring_still_locked", "The keyring is still locked"],
            ["no_keyring_open", "No keyring is open"],
            ["admin_consent_required", "Your organisation has to approve my-drive"],
            ["blocked_by_policy", "Your organisation blocked this sign-in"],
            ["cancelled_by_user", "Sign-in was cancelled"],
            ["timed_out", "Sign-in took too long"],
            ["offline", "Can't reach Microsoft"],
            ["throttled", "Microsoft asked my-drive to wait"],
            ["permissions_not_granted", "my-drive didn't get the permissions it needs"],
            ["no_drive", "This account has no OneDrive yet"],
            ["invalid_response", "Sign-in didn't work"],
            ["local_failure", "Sign-in couldn't start"],
            ["provider_error", "Sign-in didn't work"],
            ["something_new", "Sign-in didn't work"],
            ["too_many_accounts", "my-drive can't add more accounts"],
            ["too_many_sign_ins", "Too many sign-ins at once"],
        ].map(row => ({ tag: row[0], title: row[1] }))
    }

    function test_every_error_has_its_page(data) {
        open("")
        tell("sign-in " + data.tag)
        keyClick(Qt.Key_Return)
        focused("signInPrimary")
        keyClick(Qt.Key_Return)
        says("signInTitle", data.title)
        // The page has said the error and put the focus on its first control.
        tryVerify(() => work().pane.item.said.startsWith(data.title))
        focused("signInPrimary")
        verify(find("signInBody").text.length > 0)
        // The details are behind Show details, and copied as they are shown.
        const expander = shows("showDetails")
        compare(find("detailsBox"), null)
        expander.forceActiveFocus(Qt.TabFocusReason)
        keyClick(Qt.Key_Space)
        const box = shows("detailsBox")
        const code = data.tag.split(" ")[0]
        verify(box.text.startsWith("my-drive error: " + code), box.text)
        verify(expander.Accessible.expanded)
        const copy = item("copyDetails", box)
        copy.forceActiveFocus(Qt.TabFocusReason)
        keyClick(Qt.Key_Return)
        tryCompare(work().toast, "text", "Details copied")
        clipboard.clear()
        clipboard.paste()
        compare(clipboard.text, box.text)
        nothingIsCut()
        const organisation = ["admin_consent_required", "blocked_by_policy"].includes(code)
        compare(find("clientId") !== null, organisation, "Advanced is open")
        const blames = ["invalid_response", "local_failure"].includes(code)
        compare(find("reportProblem") !== null, blames)
    }

    function test_already_added_shows_the_account() {
        open("Personal Work")
        keyClick(Qt.Key_N, Qt.ControlModifier)
        focused("signInPrimary")
        // The sidebar stays, with Add account drawn selected.
        verify(find("sidebarAdd").selected)
        verify(!find("account0").selected)
        tell("sign-in already_added")
        keyClick(Qt.Key_Return)
        says("signInTitle", "This account is already added")
        compare(find("signInPrimary").text, "Show account")
        keyClick(Qt.Key_Return)
        tryVerify(() => find("account0")?.selected ?? false)
        says("statusTitle", "Not syncing yet")
    }

    function test_a_client_id_of_ones_own() {
        open("")
        keyClick(Qt.Key_Return)
        focused("signInPrimary")
        keyClick(Qt.Key_Tab)
        focused("advanced")
        keyClick(Qt.Key_Return)
        keyClick(Qt.Key_Tab)
        const field = shows("clientId")
        verify(field.input.activeFocus)
        for (const letter of "1a2b")
            keyClick(letter)
        compare(field.error, "That isn't a client ID. It looks like "
                             + "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f.")
        compare(field.input.Accessible.description, field.error)
        verify(!find("signInPrimary").enabled)
        // Enter does not start a sign-in with it either.
        keyClick(Qt.Key_Return)
        compare(calls("BeginSignIn("), 0)
        field.input.selectAll()
        for (const letter of "9f8e7d6c-9f8e-9f8e-9f8e-9f8e7d6c5b4a")
            keyClick(letter)
        compare(field.error, "")
        verify(find("signInPrimary").enabled)

        keyClick(Qt.Key_Tab)
        focused("clientIdHelp")
        keyClick(Qt.Key_Return)
        dialogIs("Use your own client ID")
        focused("dialogPrimary")
        compare(find("dialogPrimary").text, "Close")
        compare(find("dialogClientId"), null)
        click(shows("copyRedirectUri"))
        tryVerify(() => {
            clipboard.clear()
            clipboard.paste()
            return clipboard.text === "http://localhost"
        })
        keyClick(Qt.Key_Escape)
        noDialog()
        focused("clientIdHelp")

        field.input.forceActiveFocus()
        keyClick(Qt.Key_Return)
        tryVerify(() => TestSupport.calls().includes(
                      "BeginSignIn(onedrive, 9f8e7d6c-9f8e-9f8e-9f8e-9f8e7d6c5b4a)"))
    }

    function test_cancelling_the_setup_goes_back_to_add_account() {
        open("Personal")
        focused("account0")
        click(find("sidebarAdd"))
        focused("signInPrimary")
        keyClick(Qt.Key_Escape)
        says("statusTitle", "Not syncing yet")
        focused("sidebarAdd")
    }

    // ---- The account page -------------------------------------------------------------------

    function test_each_state_has_its_header_data() {
        return [
            ["signed_out ended", "You're signed out", "", "Sign in"],
            ["signed_out account_mismatch", "You're signed out", "", "Sign in"],
            ["signed_out missing", "my-drive can't find your sign-in", "Try again", "Sign in"],
            ["signed_out admin_consent_required", "Your organisation has to approve my-drive",
             "Copy a request for your administrator", "Sign in"],
            ["signed_out blocked_by_policy", "Your organisation blocked the sign-in",
             "Copy details", "Sign in"],
            ["signed_out permissions_not_granted", "my-drive lost permissions it needs", "",
             "Sign in"],
            ["signed_out client_refused", "Microsoft refused my-drive's sign-in",
             "Use your own client ID…", "Sign in"],
            ["signed_out unknown", "You're signed out", "", "Sign in"],
            ["keyring_locked", "Waiting for your keyring", "", "Unlock"],
            ["secret_store_missing not_running", "my-drive can't reach your password store", "",
             "Try again"],
            ["secret_store_missing not_answering", "my-drive can't reach your password store", "",
             "Try again"],
            ["secret_store_missing no_encryption", "my-drive can't use your password store", "",
             "Try again"],
            ["no_default_keyring", "my-drive can't find your keyring", "", "Try again"],
        ].map(row => ({ tag: row[0], title: row[1], secondary: row[2], primary: row[3] }))
    }

    function test_each_state_has_its_header(data) {
        open("Personal")
        says("statusTitle", "Not syncing yet")
        compare(find("primary"), null)
        const spoken = []
        work().pane.item.announced.connect(text => spoken.push(text))
        tell("state 1 " + data.tag)
        says("statusTitle", data.title)
        compare(find("primary").text, data.primary)
        compare(find("secondary")?.text ?? "", data.secondary)
        tryVerify(() => spoken.length === 1)
        compare(spoken[0], data.title + ". " + find("statusDetail").text)
        // Everything but a locked keyring comes from an error, and says which.
        if (data.tag === "keyring_locked")
            compare(find("showDetails"), null)
        else
            shows("showDetails")
        compare(find("reportProblem") !== null, data.tag === "signed_out client_refused")
        // The sidebar says it in a few words, and to a screen reader.
        const state = data.tag === "keyring_locked" ? "Waiting for keyring"
                                                    : "Needs attention"
        compare(find("account0").stateText, state)
        verify(find("account0").Accessible.name.startsWith("Personal, OneDrive, "))
        nothingIsCut()
        // F6 goes to the page's first action and back.
        keyClick(Qt.Key_F6)
        focused("primary")
        keyClick(Qt.Key_F6)
        focused("account0")
    }

    function test_the_buttons_of_the_header() {
        open("Personal")
        tell("state 1 keyring_locked")
        says("statusTitle", "Waiting for your keyring")
        click(find("primary"))
        tryVerify(() => calls("UnlockKeyring(") === 1)

        tell("state 1 signed_out admin_consent_required")
        tryVerify(() => find("secondary")?.text === "Copy a request for your administrator")
        click(find("secondary"))
        tryCompare(work().toast, "text", "Request copied")
        clipboard.clear()
        clipboard.paste()
        verify(clipboard.text.startsWith("Please approve the app my-drive (client ID "))
        verify(clipboard.text.includes("/adminconsent?client_id="))

        // The control with the focus leaves with its state: the focus is not lost.
        find("primary").forceActiveFocus()
        tell("state 1 setup_not_finished")
        says("statusTitle", "Not syncing yet")
        focused("account0")
        keyClick(Qt.Key_F5)
        tryVerify(() => calls("CheckNow(") === 1)
    }

    function test_the_storage_card() {
        open("Personal")
        says("storageFigure", "312 GB of 1 TB used")
        const bar = find("storageBar")
        compare(bar.Accessible.name, "Storage used")
        verify(bar.Accessible.description.startsWith("30 percent. 312 GB of 1 TB used"))
        const spoken = []
        work().pane.item.announced.connect(text => spoken.push(text))
        for (const [level, tone, state] of [
            ["nearly_full", Theme.Warning, "Your OneDrive is almost full: 204 MB left."],
            ["full", Theme.Danger, "Your OneDrive is full. Free up space or get more storage "
                                   + "from Microsoft to add files to it."],
            ["over", Theme.Danger, "Your OneDrive is 2 GB over its limit. Free up space or get "
                                   + "more storage from Microsoft to add files to it."],
        ]) {
            tell("storage 1 " + level)
            says("storageState", state)
            compare(find("storageBar").tone, tone)
            tryVerify(() => spoken[spoken.length - 1] === state)
        }
        compare(spoken.length, 3)
        tell("storage 1 no_limit")
        says("storageFigure", "9 GB used")
        says("storageNote", "Microsoft doesn't report a storage limit for this account.")
        compare(find("storageBar"), null)

        tell("storage 1 offline")
        says("storageFreshness", "Last updated 2 hours ago. You're offline.")
        keyClick(Qt.Key_F6)
        focused("storageRetry")
        keyClick(Qt.Key_Space)
        tryVerify(() => calls("CheckNow(") === 1)
        tell("storage 1 checking")
        tryCompare(find("storageRetry"), "text", "Checking…")

        tell("storage 1 never")
        tell("storage 1 checking")
        says("storageFigure", "Checking storage…")
        compare(find("storageBar"), null)
        tell("storage 1 provider")
        says("storageFigure", "Couldn't check your storage.")
        compare(spoken.length, 3, spoken.join("|"))
    }

    // The page behind a dialog says its new state and leaves the keyboard to the dialog.
    function test_a_state_that_comes_under_a_dialog_leaves_it_the_keyboard_data() {
        return [
            {tag: "Enter", key: Qt.Key_Return},
            {tag: "Esc", key: Qt.Key_Escape},
        ]
    }

    function test_a_state_that_comes_under_a_dialog_leaves_it_the_keyboard(data) {
        open("Personal")
        keyClick(Qt.Key_N, Qt.ControlModifier)
        says("signInTitle", "Sign in to OneDrive")
        tell("sign-in waiting")
        click(shows("signInPrimary"))
        says("signInTitle", "Continue in your browser")
        keyClick(Qt.Key_Question, Qt.ControlModifier)
        dialogIs("Keyboard shortcuts")
        focused("dialogPrimary")
        tell("sign-in offline")
        says("signInTitle", "Can't reach Microsoft")
        const page = work().pane.item
        tryVerify(() => page.said === page.words)
        focused("dialogPrimary")
        keyClick(data.key)
        noDialog()
        compare(calls("BeginSignIn("), 1)
        focused("signInPrimary")
    }

    // Whose account was added is there to read when the user comes back to the window.
    function test_a_toast_waits_for_someone_to_read_it() {
        open("Personal")
        keyClick(Qt.Key_N, Qt.ControlModifier)
        tell("sign-in waiting")
        click(shows("signInPrimary"))
        says("signInTitle", "Continue in your browser")
        other.show()
        other.requestActivate()
        tryVerify(() => !app.active)
        tell("sign-in ok")
        const toast = work().toast
        tryVerify(() => toast.open)
        verify(plain(toast.text).startsWith("Signed in as "))
        verify(!toast.counting)
        app.requestActivate()
        tryVerify(() => app.active)
        tryVerify(() => toast.counting)
        keyClick(Qt.Key_Question, Qt.ControlModifier)
        dialogIs("Keyboard shortcuts")
        verify(!toast.counting)
        wait(Theme.keyGuard)
        keyClick(Qt.Key_Escape)
        noDialog()
        tryVerify(() => toast.counting)
        verify(toast.open)
        other.hide()
    }

    // Nobody hears what is said while another window is active, so it is said again; under a
    // dialog of this one it was heard.
    function test_a_toast_is_announced_to_who_can_hear_it() {
        open("Personal")
        const toast = work().toast
        const spoken = []
        toast.announced.connect(text => spoken.push(plain(text)))
        keyClick(Qt.Key_N, Qt.ControlModifier)
        tell("sign-in waiting")
        click(shows("signInPrimary"))
        says("signInTitle", "Continue in your browser")
        other.show()
        other.requestActivate()
        tryVerify(() => !app.active)
        tell("sign-in ok")
        tryVerify(() => spoken.length === 1)
        app.requestActivate()
        tryVerify(() => toast.counting)
        compare(spoken.length, 2)
        compare(spoken[1], spoken[0])
        keyClick(Qt.Key_Question, Qt.ControlModifier)
        dialogIs("Keyboard shortcuts")
        wait(Theme.keyGuard)
        keyClick(Qt.Key_Escape)
        noDialog()
        tryVerify(() => toast.counting)
        wait(50)
        compare(spoken.length, 2)
        other.hide()
    }

    // Two accounts added while the user was elsewhere, and the daemon gone in between: each is
    // named, in order.
    function test_toasts_wait_for_their_turn_and_outlive_the_page() {
        open("Personal")
        other.show()
        other.requestActivate()
        tryVerify(() => !app.active)
        app.accounts.act("addAccount")
        tell("sign-in waiting")
        tryVerify(() => find("signInPrimary") !== null)
        app.accounts.act("startSignIn")
        says("signInTitle", "Continue in your browser")
        app.accounts.act("copySignInAddress")
        tryCompare(work().toast, "text", "Address copied")
        tell("sign-in ok")
        tryVerify(() => work().toast.message.waiting)
        compare(work().toast.text, "Address copied")

        TestSupport.runDaemon(false)
        tryVerify(() => app.contentItem.children[0].item?.title === "my-drive stopped")
        compare(TestSupport.runDaemon(true), "")
        tryVerify(() => work() !== null, 10000)
        const toast = work().toast
        tryCompare(toast, "open", true)
        compare(toast.text, "Address copied")
        verify(!toast.counting)
        app.requestActivate()
        tryVerify(() => toast.counting)
        // With another one waiting its turn is short.
        const started = Date.now()
        tryVerify(() => plain(toast.text).startsWith("Signed in as "), Theme.toastTurn + 2000)
        verify(Date.now() - started > Theme.toastTurn - 500)
        verify(toast.open)
        verify(!toast.message.waiting)
        // On screen for its time, it is over.
        tryCompare(toast, "open", false, Theme.undoGrace + 2000)
        tryVerify(() => app.accounts.toast.serial === 0)
        other.hide()
    }

    function test_signing_in_again() {
        open("Personal")
        tell("state 1 signed_out ended")
        says("statusTitle", "You're signed out")
        find("primary").forceActiveFocus(Qt.TabFocusReason)
        keyClick(Qt.Key_Return)
        dialogIs("Sign in to Personal")
        says("signInTitle", "Continue in your browser")
        focused("dialogCancel")
        compare(find("signInCancel"), null, "one Cancel only")
        // Shortcuts rest while the dialog is open.
        keyClick(Qt.Key_Comma, Qt.ControlModifier)
        verify(!find("sidebarSettings").selected)

        tell("sign-in different_account")
        says("signInTitle", "That's a different account")
        focused("dialogPrimary")
        compare(stops(), ["dialogPrimary", "showDetails", "dialogCancel"])
        // Enter is the action, from anywhere without one of its own.
        tell("sign-in waiting")
        keyClick(Qt.Key_Return)
        says("signInTitle", "Continue in your browser")
        tell("sign-in ok")
        noDialog()
        says("statusTitle", "Not syncing yet")
        tryCompare(work().toast, "text", "Signed in")
        focused("account0")

        // Busy elsewhere; Esc closes.
        tell("state 1 signed_out ended")
        tell("sign-in busy")
        says("statusTitle", "You're signed out")
        click(find("primary"))
        says("signInTitle", "Personal is busy")
        focused("dialogPrimary")
        keyClick(Qt.Key_Escape)
        noDialog()
        focused("primary")
    }

    function test_changing_the_client_id_from_the_account_page() {
        open("Personal")
        tell("own-client 1")
        tell("state 1 signed_out client_refused")
        says("statusTitle", "Microsoft refused your client ID")
        compare(find("primary").text, "Sign in with the built-in ID")
        click(find("secondary"))
        dialogIs("Use your own client ID")
        const field = shows("dialogClientId")
        tryVerify(() => field.input.activeFocus)
        shows("useBuiltIn")
        verify(!find("dialogPrimary").enabled, "nothing typed yet")
        for (const letter of "nope")
            keyClick(letter)
        verify(field.error !== "")
        keyClick(Qt.Key_Return)
        compare(calls("SetClientId("), 0)
        field.input.selectAll()
        for (const letter of "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e60")
            keyClick(letter)
        tell("sign-in timed_out")
        keyClick(Qt.Key_Return)
        tryVerify(() => calls("SetClientId(") === 1)
        says("signInTitle", "Sign-in took too long")
        // Back to the field, which keeps what was typed.
        click(shows("dialogBack"))
        tryVerify(() => find("dialogClientId")?.input.activeFocus ?? false)
        compare(find("dialogClientId").text, "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e60")
        tell("sign-in waiting")
        click(find("useBuiltIn"))
        says("signInTitle", "Continue in your browser")
        tell("sign-in ok")
        noDialog()
        says("statusTitle", "Not syncing yet")
    }

    // ---- The sidebar and the keys -----------------------------------------------------------

    function test_the_sidebar_with_the_keyboard() {
        // Whatever a test before had open, the account remembered is now none of these.
        open("Personal")
        focused("account0")
        app.destroy()
        wait(0)
        open("Personal Work Third")
        focused("account0")
        verify(!find("account0").visualFocus)
        // The list is one stop.
        compare(stops(), ["account0", "sidebarAdd", "sidebarSettings"])
        verify(find("account0").visualFocus)
        verify(item("focusRing", find("account0")) !== null)
        keyClick(Qt.Key_Down)
        focused("account1")
        tryVerify(() => find("account1").selected && !find("account0").selected)
        tryCompare(work().pane.item.Accessible, "name", "Work: Not syncing yet")
        keyClick(Qt.Key_End)
        focused("account2")
        keyClick(Qt.Key_Down)
        focused("account2")
        keyClick(Qt.Key_Home)
        focused("account0")
        keyClick(Qt.Key_3, Qt.ControlModifier)
        tryVerify(() => find("account2").selected)
        keyClick(Qt.Key_9, Qt.ControlModifier)
        wait(50)
        verify(find("account2").selected, "there is no ninth account")
        // Shift+Tab leaves the list backwards.
        focused("account2")
        keyClick(Qt.Key_Backtab, Qt.ShiftModifier)
        focused("sidebarSettings")
        keyClick(Qt.Key_Return)
        tryVerify(() => find("tabs") !== null)
        verify(find("sidebarSettings").selected)
        keyClick(Qt.Key_Escape)
        tryVerify(() => find("account2")?.selected ?? false)
        // Alt+Left does the same.
        keyClick(Qt.Key_Comma, Qt.ControlModifier)
        tryVerify(() => find("tabs") !== null)
        keyClick(Qt.Key_Left, Qt.AltModifier)
        tryVerify(() => find("tabs") === null)
    }

    function test_accounts_come_and_go_from_elsewhere() {
        open("Personal Work")
        keyClick(Qt.Key_Down)
        tryVerify(() => find("account1").selected)
        tell("accounts Other")
        tryVerify(() => find("account1") === null && (find("account0")?.selected ?? false))
        compare(find("account0").name, "Other")
        verify(!work().toast.open)
        tell("accounts")
        focused("addAccount")
    }

    function test_the_shortcuts_dialog() {
        open("Personal")
        keyClick(Qt.Key_Question, Qt.ControlModifier)
        dialogIs("Keyboard shortcuts")
        focused("dialogPrimary")
        const all = texts(work().dialog.contentItem, []).map(label => label.text)
        for (const words of ["General", "Ctrl+,", "Ctrl+?", "F6", "Ctrl+1 … Ctrl+9", "F5",
                             "Ctrl+Page Down, Ctrl+Page Up"])
            verify(all.includes(words), words)
        verify(!all.includes("Ctrl+O"))
        // In a small window the list is longer than the dialog: the keyboard scrolls it.
        app.width = 640
        app.height = 480
        const scroller = shows("dialogScroller")
        tryVerify(() => scroller.contentHeight > scroller.height)
        keyClick(Qt.Key_Down)
        verify(scroller.contentY > 0)
        for (let i = 0; i < 5; ++i)
            keyClick(Qt.Key_PageDown)
        compare(scroller.contentY, scroller.contentHeight - scroller.height)
        keyClick(Qt.Key_PageUp)
        keyClick(Qt.Key_PageUp)
        keyClick(Qt.Key_PageUp)
        compare(scroller.contentY, 0)
        focused("dialogPrimary")
        keyClick(Qt.Key_Escape)
        noDialog()
        focused("account0")
    }

    // Keys typed for another window do not confirm a dialog as this one is activated (§12.14).
    function test_a_dialog_takes_no_key_right_after_the_window_is_activated() {
        open("Personal")
        keyClick(Qt.Key_Question, Qt.ControlModifier)
        dialogIs("Keyboard shortcuts")
        focused("dialogPrimary")
        work().keysHeld = true
        keyClick(Qt.Key_Return)
        keyClick(Qt.Key_Space)
        keyClick(Qt.Key_Escape)
        wait(50)
        verify(work().dialog.opened)
        work().keysHeld = false
        keyClick(Qt.Key_Space)
        noDialog()
    }

    // ---- Settings ---------------------------------------------------------------------------

    function settings(accounts) {
        open(accounts)
        keyClick(Qt.Key_Comma, Qt.ControlModifier)
        focused("tab0")
        tryVerify(() => find("name") !== null)
    }

    function card(row) {
        return find("cards").itemAtIndex(row)
    }

    function test_the_tabs() {
        settings("Personal")
        keyClick(Qt.Key_Right)
        focused("tab1")
        says("version", "my-drive " + app.accounts.version)
        compare(find("service"), null, "the same version")
        nothingIsCut()
        compare(find("sourceCode").Accessible.description, "https://github.com/dogusp/my-drive")
        compare(find("reportProblem").Accessible.role, Accessible.Link)
        compare(stops(), ["tab1", "sourceCode", "reportProblem", "account0", "sidebarAdd",
                          "sidebarSettings"])
        keyClick(Qt.Key_PageUp, Qt.ControlModifier)
        tryVerify(() => find("cards") !== null)
        keyClick(Qt.Key_PageDown, Qt.ControlModifier)
        tryVerify(() => find("cards") === null)
    }

    function test_tab_walks_every_card_in_order() {
        settings("One Two Three Four Five")
        const names = []
        for (let i = 0; i < 10; ++i) {
            keyClick(Qt.Key_Tab)
            let owner = app.activeFocusItem
            while (owner && owner.accountId === undefined)
                owner = owner.parent
            if (!owner)
                break
            const what = app.activeFocusItem.objectName
            if (what === "input")
                names.push(owner.name)
            // In view, whatever card it is on.
            const list = find("cards")
            tryVerify(() => {
                const y = app.activeFocusItem.mapToItem(list, 0, 0).y
                return y >= 0 && y + app.activeFocusItem.height <= list.height
            }, 2000, what + " of " + owner.name + " is out of view")
        }
        compare(names, ["One", "Two", "Three", "Four"])
        // And back again.
        for (let i = 0; i < 10; ++i)
            keyClick(Qt.Key_Backtab, Qt.ShiftModifier)
        focused("tab0")
        // Past the last card, on to the sidebar.
        for (let i = 0; i < 16; ++i)
            keyClick(Qt.Key_Tab)
        focused("account0")
    }

    function test_the_cards_stand_inside_the_page() {
        settings("Personal Work")
        for (let row = 0; row < 2; ++row) {
            const sheet = item("cardSheet", card(row))
            const left = sheet.mapToItem(find("cards"), 0, 0).x
            compare(left, Theme.pagePaddingHorizontal)
            compare(sheet.width, find("cards").width - 2 * left)
        }
        // The line under a name is never cut at the usual size of text.
        const state = item("stateLine", find("account0"))
        verify(!state.truncated, state.text)
    }

    function test_renaming() {
        settings("Personal Work")
        keyClick(Qt.Key_Tab)
        const field = item("name", card(0))
        verify(field.input.activeFocus)
        tryCompare(field.input, "selectedText", "Personal")
        for (const letter of "Home")
            keyClick(letter)
        keyClick(Qt.Key_Return)
        tryCompare(find("account0"), "name", "Home")
        verify(TestSupport.calls().includes(", Home)"))
        verify(!work().toast.open)

        // Nothing left: said under the field; Esc gives the name back, and only then goes back.
        field.input.selectAll()
        keyClick(Qt.Key_Backspace)
        keyClick(Qt.Key_Return)
        tryCompare(field, "error", "Enter a name.")
        keyClick(Qt.Key_Escape)
        tryCompare(field, "error", "")
        compare(field.text, "Home")
        // The focus leaving applies the name too.
        keyClick("x")
        keyClick(Qt.Key_Tab)
        tryCompare(find("account0"), "name", "x")
        field.input.forceActiveFocus()
        keyClick(Qt.Key_Escape)
        tryVerify(() => find("cards") === null)
    }

    // The old name entered again before the daemon took the new one counts, and Esc gives back
    // what was entered last, not what the daemon still says.
    function test_renaming_while_a_rename_is_under_way() {
        settings("Personal Work")
        tell("hang RenameAccount")
        keyClick(Qt.Key_Tab)
        const field = item("name", card(0))
        tryCompare(field.input, "selectedText", "Personal")
        for (const letter of "Home")
            keyClick(letter)
        keyClick(Qt.Key_Return)
        tryVerify(() => calls("RenameAccount(") === 1)
        tryCompare(card(0), "givenName", "Home")
        compare(card(0).name, "Personal")
        keyClick("s")
        keyClick(Qt.Key_Escape)
        compare(field.text, "Home")

        field.input.selectAll()
        for (const letter of "Personal")
            keyClick(letter)
        keyClick(Qt.Key_Return)
        tryCompare(card(0), "givenName", "Personal")
        compare(calls("RenameAccount("), 1)
        tell("answer RenameAccount")
        tryVerify(() => calls("RenameAccount(") === 2)
        verify(TestSupport.calls().includes(", Personal)"))
        tryCompare(card(0), "name", "Personal")
        compare(field.text, "Personal")
    }

    // A name still in its field when its page or the window goes is saved all the same.
    function test_a_name_being_typed_is_saved_when_the_page_goes_data() {
        return [
            {tag: "Ctrl+2", key: Qt.Key_2, screen: "account"},
            {tag: "Ctrl+N", key: Qt.Key_N, screen: "addAccount"},
            {tag: "Ctrl+W", key: Qt.Key_W, screen: ""},
        ]
    }

    function test_a_name_being_typed_is_saved_when_the_page_goes(data) {
        settings("Personal Work")
        keyClick(Qt.Key_Tab)
        const field = item("name", card(0))
        tryCompare(field.input, "selectedText", "Personal")
        for (const letter of "Home")
            keyClick(letter)
        compare(calls("RenameAccount("), 0)
        keyClick(data.key, Qt.ControlModifier)
        if (data.screen !== "")
            tryVerify(() => app.accounts.screen === data.screen)
        else
            tryVerify(() => !app.visible)
        tryVerify(() => calls("RenameAccount(") === 1)
        verify(TestSupport.calls().includes(", Home)"))
        wait(100)
        compare(calls("RenameAccount("), 1)
    }

    function test_the_client_id_in_settings() {
        settings("Personal")
        const first = card(0)
        item("cardAdvanced", first).forceActiveFocus()
        keyClick(Qt.Key_Space)
        tryVerify(() => find("cardClientId")?.text === "Built-in")
        // The row opens below the edge of this window: once it has its place there, Tab brings it
        // into view.
        const change = find("changeClientId")
        const bottom = () => change.mapToItem(app.contentItem, 0, change.height).y
        tryVerify(() => bottom() > app.height)
        keyClick(Qt.Key_Tab)
        focused("changeClientId")
        tryVerify(() => bottom() <= app.height)
        click(change)
        dialogIs("Use your own client ID")
        compare(find("useBuiltIn"), null)
        keyClick(Qt.Key_Escape)
        noDialog()
        focused("changeClientId")
    }

    function askToSignOut(row) {
        const button = item("signOut", card(row))
        button.forceActiveFocus(Qt.TabFocusReason)
        keyClick(Qt.Key_Return)
        dialogIs("Sign out of " + card(row).name + "?")
        focused("dialogCancel")
    }

    function test_signing_out() {
        settings("Personal Work")
        askToSignOut(0)
        says("dialogBody", "my-drive forgets this account and deletes its sign-in from your "
                           + "password store. Nothing on OneDrive changes.")
        // Enter never signs out by itself: it presses Cancel, which has the focus.
        keyClick(Qt.Key_Return)
        noDialog()
        compare(calls("SignOut("), 0)
        askToSignOut(0)
        keyClick(Qt.Key_Tab)
        focused("dialogPrimary")
        verify(find("dialogPrimary").danger)
        keyClick(Qt.Key_Return)
        noDialog()
        until(() => plain(work().toast.text) === "Signed out of Personal", () => work().toast.text)
        // The next card's name has the focus.
        tryVerify(() => find("cards")?.count === 1 && find("name").input.activeFocus)
        compare(card(0).name, "Work")
        askToSignOut(0)
        click(find("dialogPrimary"))
        focused("addAccount")
        compare(plain(work().toast.text), "Signed out of Work")
    }

    function test_every_step_of_signing_out() {
        settings("Personal")
        tell("sign-out keyring")
        askToSignOut(0)
        click(find("dialogPrimary"))
        dialogIs("Unlock your keyring")
        focused("dialogCancel")
        says("dialogNote", "If you cancel, your desktop's window stays open; close it there.")
        keyClick(Qt.Key_Escape)
        noDialog()
        compare(find("cards").count, 1)

        for (const [plan, sentence] of [
            ["keyring_still_locked", "Your keyring is still locked."],
            ["no_secret_store not_running", "No password store is running."],
            ["no_secret_store not_answering", "Your password store isn't answering."],
            ["no_default_keyring", "Your password store has no default keyring."],
        ]) {
            tell("sign-out " + plan)
            askToSignOut(0)
            click(find("dialogPrimary"))
            dialogIs("The sign-in couldn't be deleted")
            says("dialogBody", sentence + " Try again, or remove Personal now: my-drive deletes "
                               + "its sign-in from the password store the next time it can "
                               + "reach it.")
            focused("dialogPrimary")
            nothingIsCut()
            compare(stops(), ["dialogPrimary", "showDetails", "dialogCancel",
                              "dialogDestructive"])
            keyClick(Qt.Key_Escape)
            noDialog()
        }

        tell("sign-out failed")
        askToSignOut(0)
        click(find("dialogPrimary"))
        dialogIs("Couldn't sign out of Personal")
        shows("reportProblem")
        keyClick(Qt.Key_Escape)
        noDialog()

        tell("sign-out busy")
        askToSignOut(0)
        click(find("dialogPrimary"))
        dialogIs("Personal is busy")
        compare(find("dialogPrimary").text, "Close")
        focused("dialogPrimary")
        keyClick(Qt.Key_Return)
        noDialog()

        tell("sign-out keyring_still_locked")
        askToSignOut(0)
        click(find("dialogPrimary"))
        dialogIs("The sign-in couldn't be deleted")
        click(find("dialogDestructive"))
        focused("addAccount")
        verify(TestSupport.calls().includes(", defer)"))
    }

    // ---- The daemon goes, or cannot say -----------------------------------------------------

    function test_accounts_that_cannot_be_loaded() {
        tell("list-fails")
        app = appComponent.createObject(testCase)
        app.requestActivate()
        const page = () => app.contentItem.children[0].item
        tryVerify(() => page()?.title === "my-drive can't load your accounts", 10000)
        const retry = item("tryAgain", app.contentItem)
        tryVerify(() => retry.activeFocus)
        verify(page().detail.startsWith("Details: "), page().detail)
        click(item("copyDetails", app.contentItem))
        clipboard.clear()
        tryVerify(() => {
            clipboard.clear()
            clipboard.paste()
            return clipboard.text.startsWith("my-drive error: accounts_unavailable\n")
        })
        tell("accounts Personal")
        tell("list-works")
        click(retry)
        tryVerify(() => work() !== null)
        says("statusTitle", "Not syncing yet")
    }

    function test_the_daemon_leaves_in_the_middle() {
        open("Personal Work")
        keyClick(Qt.Key_Down)
        tell("state 2 signed_out ended")
        says("statusTitle", "You're signed out")
        click(find("primary"))
        dialogIs("Sign in to Work")
        TestSupport.runDaemon(false)
        tryVerify(() => app.contentItem.children[0].item?.title === "my-drive stopped")
        compare(TestSupport.runDaemon(true), "")
        tell("accounts Personal Work")
        tryVerify(() => work() !== null && (find("account1")?.selected ?? false), 10000)
        noDialog()
        says("statusTitle", "Not syncing yet")
    }

    // ---- Looks ------------------------------------------------------------------------------

    // At the smallest window and the largest text nothing is wider than the window, and the
    // page scrolls to what has the focus.
    function test_large_text_in_the_smallest_window() {
        open("Personal")
        app.width = 640
        app.height = 480
        Theme.textScale = 2
        tell("state 1 signed_out client_refused")
        says("statusTitle", "Microsoft refused my-drive's sign-in")
        waitForRendering(app.contentItem)
        nothingLeaves(work(), app.contentItem)
        nothingIsCut()
        keyClick(Qt.Key_F6)
        focused("primary")
        tryVerify(() => {
            const button = find("primary")
            const top = button.mapToItem(app.contentItem, 0, 0).y
            return top >= 0 && top + button.height <= app.height
        })
        click(find("primary"))
        dialogIs("Sign in to Personal")
        verify(work().dialog.width <= app.width - 2 * Theme.space6)
        verify(work().dialog.height <= app.height - 2 * Theme.space6)
        nothingLeaves(work().dialog.contentItem, work().dialog.contentItem)
        nothingIsCut()
        keyClick(Qt.Key_Escape)
        noDialog()
        click(find("secondary"))
        dialogIs("Use your own client ID")
        nothingLeaves(work().dialog.contentItem, work().dialog.contentItem)
    }
}
