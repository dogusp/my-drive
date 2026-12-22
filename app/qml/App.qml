// The window as the app runs it: Main with its real link to the daemon, its remembered
// size and its accounts.
// Tests create Main themselves with a stand-in for `status` and, when they need one, for `memory`.
import QtQuick
import io.github.dogusp.MyDrive

Main {
    status: DaemonStatus {}
    memory: WindowMemory {}
    // After the memory, which knows the account shown last.
    accounts: Accounts {}
}
