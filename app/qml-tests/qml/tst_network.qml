// The window makes no network requests and loads nothing from outside its own resources and
// QML modules (ARCHITECTURE §10). The engine's guard (`app/cpp/network_guard.*`) has two layers:
// a URL interceptor that lets the engine load only `qrc:` and the folders of its import path,
// and a network access manager that refuses every request should a remote URL get past it.
// The runner (`tests/qml.rs`) counts the connections that reach its listener and fails if
// there is one, and gives a local folder the interceptor must refuse.
import QtQuick
import QtTest
import io.github.dogusp.MyDrive.Testing

TestCase {
    id: testCase

    name: "Network"
    when: windowShown

    // QNetworkReply::ContentAccessDenied.
    readonly property int contentAccessDenied: 201

    function remote(name) {
        return TestSupport.listenerUrl + name
    }

    // An element whose source the interceptor refused fails to load the resource that does not
    // exist in its place, and says so.
    function expectRefused(element) {
        ignoreWarning(new RegExp("QML " + element + ": .*refused-by-the-url-guard"))
    }

    Component {
        id: imageComponent

        Image {
            asynchronous: true
        }
    }

    Component {
        id: borderImageComponent

        BorderImage {
            asynchronous: true
        }
    }

    Component {
        id: animatedImageComponent

        AnimatedImage {
            asynchronous: true
        }
    }

    Component {
        id: fontComponent

        FontLoader {}
    }

    Component {
        id: workerComponent

        WorkerScript {
            property var answer: null

            source: "network_worker.mjs"
            onMessage: message => answer = message
        }
    }

    function test_the_runner_gave_its_addresses() {
        verify(TestSupport.listenerUrl.startsWith("http://127.0.0.1:"), TestSupport.listenerUrl)
        verify(TestSupport.guardFolderUrl.startsWith("file:///"), TestSupport.guardFolderUrl)
    }

    function test_images_from_the_network_are_refused_data() {
        return [
            { tag: "Image", component: imageComponent, error: Image.Error },
            { tag: "BorderImage", component: borderImageComponent, error: BorderImage.Error },
            { tag: "AnimatedImage", component: animatedImageComponent, error: AnimatedImage.Error },
        ]
    }

    function test_images_from_the_network_are_refused(data) {
        const url = remote(data.tag + ".png")
        expectRefused(data.tag)
        const image = createTemporaryObject(data.component, testCase, { source: url })
        tryCompare(image, "status", data.error, 5000)
    }

    function test_a_font_from_the_network_is_refused() {
        const url = remote("font.ttf")
        expectRefused("FontLoader")
        const font = createTemporaryObject(fontComponent, testCase, { source: url })
        tryCompare(font, "status", FontLoader.Error, 5000)
    }

    function test_an_xml_http_request_is_refused() {
        let request = new XMLHttpRequest()
        let done = false
        request.onreadystatechange = () => {
            if (request.readyState === XMLHttpRequest.DONE)
                done = true
        }
        request.open("GET", remote("data.json"))
        request.send()
        tryVerify(() => done, 5000)
        compare(request.status, 0)
        compare(request.responseText, "")
    }

    function test_an_xml_http_request_in_a_worker_script_is_refused() {
        // Qt's own warning, guard or not, when a WorkerScript's engine starts: its `Qt` object
        // connects to the engine's QJSEngine, which a worker does not have (qtdeclarative
        // commit 9d7a32c43ee7, "QtObject: Give uiLanguage a signal in addition to BINDABLE",
        // first in Qt 6.10). Expected exactly where Qt prints it.
        if (engineProbe.qtAtLeast(6, 10))
            ignoreWarning("QObject::connect(QJSEngine, QtObject): invalid nullptr parameter")
        const worker = createTemporaryObject(workerComponent, testCase)
        tryCompare(worker, "ready", true, 5000)
        worker.sendMessage({ url: remote("worker.json") })
        tryVerify(() => worker.answer !== null, 5000)
        compare(worker.answer.status, 0)
        compare(worker.answer.text, "")
    }

    function test_a_remote_component_is_refused() {
        const url = remote("Remote.qml")
        const component = Qt.createComponent(url, Component.Asynchronous)
        tryVerify(() => component.status === Component.Error, 5000)
    }

    function test_a_remote_import_is_refused() {
        let created = null
        let failure = ""
        try {
            created = Qt.createQmlObject('import "' + remote("module/") + '"\nimport QtQml\nQtObject {}',
                                         testCase, "remote-import")
        } catch (error) {
            failure = String(error.qmlErrors ? error.qmlErrors[0].message : error)
        }
        compare(created, null)
        verify(failure !== "", "the remote import loaded")
    }

    // The second layer on its own: past the interceptor, the engine's network access manager
    // refuses the request before connecting.
    function test_the_engine_manager_refuses_every_request() {
        compare(engineProbe.managerError(remote("direct")), contentAccessDenied)
        compare(engineProbe.managerError("https://example.invalid/"), contentAccessDenied)
    }

    // Loads `url` as a component and returns its status once it is ready or has failed.
    function componentStatus(url) {
        const component = Qt.createComponent(url, Component.Asynchronous)
        tryVerify(() => component.status !== Component.Loading, 5000)
        return component.status
    }

    function guard(path) {
        return TestSupport.guardFolderUrl + path
    }

    // The control: a component in a folder of the import path loads.
    function test_a_component_in_an_allowed_folder_loads() {
        compare(componentStatus(guard("allowed/Allowed.qml")), Component.Ready)
    }

    function test_a_local_image_outside_the_allowed_folders_is_refused() {
        expectRefused("Image")
        const image = createTemporaryObject(imageComponent, testCase,
                                            { source: guard("outside/pixel.pbm") })
        tryCompare(image, "status", Image.Error, 5000)
    }

    // Each of these leads, one way or another, outside the allowed folder.
    function test_a_way_out_of_an_allowed_folder_is_refused_data() {
        return [
            { tag: "outside", path: "outside/Local.qml" },
            { tag: "dot-dot", path: "allowed/../outside/Local.qml" },
            { tag: "encoded dot-dot", path: "allowed/%2E%2E/outside/Local.qml" },
            { tag: "encoded dot-dot after a link", path: "allowed/link/%2E%2E/Local.qml" },
            { tag: "encoded dot", path: "allowed/%2E/Allowed.qml" },
            { tag: "symbolic link", path: "allowed/link/Local.qml" },
            { tag: "sibling with the same prefix", path: "allowed-evil/Local.qml" },
            { tag: "encoded slashes", path: "allowed%2F%2E%2E%2Foutside%2FLocal.qml" },
            { tag: "encoded slashes after a link", path: "allowed/link%2F%2E%2E%2FLocal.qml" },
            { tag: "NUL", path: "allowed/Allowed.qml%00" },
            { tag: "NUL before an extension", path: "allowed/Allowed.qml%00.png" },
            { tag: "writable folder on the import path", path: "writable/Local.qml" },
            { tag: "own read-only folder on the import path", path: "read-only/Local.qml" },
        ]
    }

    function test_a_way_out_of_an_allowed_folder_is_refused(data) {
        compare(componentStatus(guard(data.path)), Component.Error)
    }

    function test_a_file_on_another_host_is_refused() {
        const local = guard("allowed/Allowed.qml")
        compare(componentStatus(local.replace("file:///", "file://example.invalid/")),
                Component.Error)
    }

    // Qt puts the program's own folder on the import path; the guard takes it out.
    function test_a_file_next_to_the_program_is_refused() {
        verify(TestSupport.nextToProgramUrl.endsWith(".qml"), TestSupport.nextToProgramUrl)
        compare(componentStatus(TestSupport.nextToProgramUrl), Component.Error)
    }

    // A file of the user's in a folder of the user's, inside a folder of the import path they
    // cannot change (root's): refused, as a folder of their own inside Qt's would be.
    function test_a_file_of_the_users_inside_a_folder_of_roots_is_refused() {
        verify(TestSupport.usersFileUrl.endsWith(".qml"), TestSupport.usersFileUrl)
        compare(componentStatus(TestSupport.usersFileUrl), Component.Error)
    }

    // Qt puts the program's own folder on the import path; the guard takes it off, so a file
    // next to the program is not even looked for there.
    function test_the_programs_folder_is_not_on_the_import_path() {
        const program = engineProbe.programFolder()
        verify(program.length > 0)
        const folders = engineProbe.importPaths()
        verify(folders.length > 0)
        for (const folder of folders)
            verify(folder !== program, folder)
    }

    // The window's own resources load: its fonts are `qrc:`.
    function test_the_window_resources_load() {
        const font = createTemporaryObject(fontComponent, testCase,
            { source: "qrc:/qt/qml/io/github/dogusp/MyDrive/resources/fonts/Inter-Regular.ttf" })
        tryCompare(font, "status", FontLoader.Ready, 5000)
    }
}
