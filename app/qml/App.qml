// The window as the app runs it: Main with its real link to the daemon. Tests create Main
// themselves with a stand-in for `status`.
import QtQuick
import io.github.dogusp.MyDrive

Main {
    status: DaemonStatus {}
}
