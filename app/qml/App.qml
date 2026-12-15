// The window as the app runs it: Main with its real link to the daemon and its remembered size.
// Tests create Main themselves with a stand-in for `status` and, when they need one, for `memory`.
import QtQuick
import io.github.dogusp.MyDrive

Main {
    status: DaemonStatus {}
    memory: WindowMemory {}
}
