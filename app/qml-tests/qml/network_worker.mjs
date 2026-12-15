// A WorkerScript for tst_network.qml: makes the XMLHttpRequest it is sent the URL of, from the
// worker's own thread and engine, and answers with the request's status.
WorkerScript.onMessage = function (message) {
    const request = new XMLHttpRequest()
    request.onreadystatechange = function () {
        if (request.readyState === XMLHttpRequest.DONE)
            WorkerScript.sendMessage({ status: request.status, text: request.responseText })
    }
    request.open("GET", message.url)
    request.send()
}
