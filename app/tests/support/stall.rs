//! What a program was doing when a test gave up on it. A test that waits for a window and stops
//! waiting cannot tell a slow machine from a window that hangs; this saves what does tell, read
//! before the test panics and the program is killed: for every thread its name, `wchan` (where
//! in the kernel it sleeps), `stat` (its state and the processor time it used) and `syscall`
//! (what it waits in), and the machine's own `/proc/pressure/*`. Twice, a second apart: a thread
//! whose processor time grows is running slowly, one whose does not is waiting.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// How far apart the two readings are.
const APART: Duration = Duration::from_secs(1);

/// Saves the readings of the processes `pids` to a file named after `why` and the first of them
/// in the test's scratch folder (`target/tmp/stalls`), and returns them, with the file's path.
pub(crate) fn save(why: &str, pids: &[u32]) -> String {
    let mut text = format!("{why}\n");
    for reading in ["at once", "a second later"] {
        if reading != "at once" {
            std::thread::sleep(APART);
        }
        let _ = writeln!(text, "== {reading}");
        pressure(&mut text);
        for pid in pids {
            threads(&mut text, *pid);
        }
    }
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stalls");
    let file = folder.join(format!(
        "{}-{}.txt",
        std::process::id(),
        pids.first().copied().unwrap_or_default()
    ));
    match fs::create_dir_all(&folder).and_then(|()| fs::write(&file, &text)) {
        Ok(()) => {
            let _ = writeln!(text, "== saved to {}", file.display());
        }
        Err(error) => {
            let _ = writeln!(text, "== not saved to {}: {error}", file.display());
        }
    }
    text
}

/// A file's text on one line per line, or why it cannot be read.
fn read(path: &Path) -> String {
    fs::read_to_string(path).map_or_else(
        |error| format!("({error})"),
        |text| text.trim_end().replace('\n', "\n    "),
    )
}

/// The entries of `folder`, sorted.
fn entries(folder: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(folder)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    entries.sort();
    entries
}

fn pressure(text: &mut String) {
    let files = entries(Path::new("/proc/pressure"));
    if files.is_empty() {
        let _ = writeln!(
            text,
            "/proc/pressure: (none: the kernel does not measure it)"
        );
    }
    for file in files {
        let _ = writeln!(text, "{}:\n    {}", file.display(), read(&file));
    }
}

fn threads(text: &mut String, pid: u32) {
    let tasks = entries(Path::new(&format!("/proc/{pid}/task")));
    if tasks.is_empty() {
        let _ = writeln!(text, "process {pid}: (gone)");
    }
    for task in tasks {
        let _ = writeln!(text, "{}: {}", task.display(), read(&task.join("comm")));
        for name in ["wchan", "stat", "syscall"] {
            let _ = writeln!(text, "  {name}: {}", read(&task.join(name)));
        }
    }
}
