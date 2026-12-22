//! What the commands do: ask the daemon, print the answers.

use std::{
    io::{self, Write as _},
    sync::Arc,
    time::Duration,
};

use my_drive_ipc::{
    Activation, DaemonClient, DaemonError, Error as IpcError, OwnerCheck, connect,
    types::{
        AccountSummary, FindResult, FolderContents, FolderTreeStatus, PAGE_MAX, RemoteFolderPage,
        RemoteSubfolder,
    },
};
use my_drive_log::{chain, escape};
use serde_json::{Value, json};

use crate::{
    arguments::{Command, Folders},
    exit::Status,
    show,
};

/// How often a folder that cannot be read during a write is asked for again, and the wait between.
const BUSY_TRIES: u32 = 10;
const BUSY_WAIT: Duration = Duration::from_secs(1);

/// Why a command failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    /// The daemon could not be reached, or did not do as asked.
    #[error(transparent)]
    Daemon(#[from] IpcError),
    /// There is no such account or folder, in a sentence.
    #[error("{0}")]
    NotFound(String),
    /// Several accounts, and none was named.
    #[error("there are several accounts; name one of them: {0}")]
    WhichAccount(String),
    /// Nothing of the drive was read yet, and why.
    #[error("nothing of this drive was read yet. {0}")]
    NotReady(String),
    /// Standard output did not take the text.
    #[error("cannot write the output")]
    Output(#[from] io::Error),
}

impl Failure {
    /// The program's exit status.
    pub(crate) fn status(&self) -> Status {
        match self {
            Self::Daemon(error) => match error {
                IpcError::Call(_) | IpcError::NotAllowed(_) | IpcError::Refused(_) => {
                    match error.daemon_error() {
                        Some(DaemonError::UnknownAccount(_) | DaemonError::UnknownFolder(_)) => {
                            Status::NotFound
                        }
                        Some(DaemonError::TreeNotReady(_)) => Status::NotReady,
                        _ => Status::Failure,
                    }
                }
                _ => Status::NoDaemon,
            },
            Self::NotFound(_) => Status::NotFound,
            Self::WhichAccount(_) => Status::Usage,
            Self::NotReady(_) => Status::NotReady,
            // Whoever read the output has seen enough (`my-drive-cli folders | head`).
            Self::Output(error) if error.kind() == io::ErrorKind::BrokenPipe => Status::Success,
            Self::Output(_) => Status::Failure,
        }
    }

    /// What to print; `None` when there is nothing to say.
    pub(crate) fn message(&self) -> Option<String> {
        if matches!(self.status(), Status::Success) {
            return None;
        }
        let text = match self {
            // An error's text can hold an answer from the bus.
            Self::Daemon(error) => match error.daemon_error() {
                Some(
                    DaemonError::UnknownAccount(text)
                    | DaemonError::UnknownFolder(text)
                    | DaemonError::TreeNotReady(text)
                    | DaemonError::Busy(text)
                    | DaemonError::Failed(text)
                    | DaemonError::NotAllowed(text),
                ) => escape(&text),
                _ => escape(&chain(error)),
            },
            // Their parts were escaped where they were put in.
            Self::NotFound(_) | Self::WhichAccount(_) | Self::NotReady(_) => self.to_string(),
            Self::Output(_) => escape(&chain(self)),
        };
        Some(text)
    }
}

/// Runs `command`, which is one that asks the daemon.
pub(crate) async fn run(command: &Command) -> Result<(), Failure> {
    // The daemon is started when it is not running, and checked before anything is asked of it.
    let daemon = connect(&OwnerCheck::for_this_program(), Activation::Allow).await?;
    match command {
        Command::Accounts { json } => accounts(&daemon, *json).await,
        Command::Folders(folders) => show_folders(&daemon, folders).await,
        Command::Help | Command::Version => Ok(()),
    }
}

fn print(text: &str) -> io::Result<()> {
    let mut output = io::stdout().lock();
    output.write_all(text.as_bytes())?;
    output.flush()
}

fn note(text: &str) {
    // Nothing useful is left to do if standard error is closed.
    let _ = writeln!(io::stderr().lock(), "{text}");
}

async fn accounts(daemon: &DaemonClient, as_json: bool) -> Result<(), Failure> {
    let accounts = daemon.list_accounts().await?;
    let mut entries = Vec::new();
    let mut text = String::new();
    for account in &accounts {
        let reason = match daemon.account_status(&account.id).await {
            Ok(status) => status.reason,
            // Removed since the list was made.
            Err(error) if matches!(error.daemon_error(), Some(DaemonError::UnknownAccount(_))) => {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if as_json {
            entries.push(json!({
                "id": account.id,
                "name": account.name,
                "provider": account.provider,
                "kind": account.kind,
                "email": account.email,
                "state": account.state,
                "reason": reason,
            }));
        } else {
            text.push_str(&show::account_lines(account, reason));
        }
    }
    if as_json {
        print(&show::json(&json!({ "accounts": entries })))?;
    } else if accounts.is_empty() {
        note("No accounts yet. Add one in the my-drive window.");
    } else {
        print(&text)?;
    }
    Ok(())
}

/// The account `wanted` names: by its id, else by its name or e-mail address, whatever the case.
fn pick<'a>(
    accounts: &'a [AccountSummary],
    wanted: Option<&str>,
) -> Result<&'a AccountSummary, Failure> {
    let names = |accounts: &[&AccountSummary]| {
        accounts
            .iter()
            .map(|account| {
                format!(
                    "\"{}\" ({}, id {})",
                    escape(&account.name),
                    escape(&account.email),
                    escape(&account.id)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let Some(wanted) = wanted else {
        return match accounts {
            [] => Err(Failure::NotFound(
                "there are no accounts yet; add one in the my-drive window".to_owned(),
            )),
            [only] => Ok(only),
            several => Err(Failure::WhichAccount(names(
                &several.iter().collect::<Vec<_>>(),
            ))),
        };
    };
    if let Some(account) = accounts.iter().find(|account| account.id == wanted) {
        return Ok(account);
    }
    let same = |text: &str| text.to_lowercase() == wanted.to_lowercase();
    let found: Vec<&AccountSummary> = accounts
        .iter()
        .filter(|account| same(&account.name) || same(&account.email))
        .collect();
    match found.as_slice() {
        [] => Err(Failure::NotFound(format!(
            "no account is called \"{}\"; `my-drive-cli accounts` lists them",
            escape(wanted)
        ))),
        [one] => Ok(one),
        several => Err(Failure::WhichAccount(names(several))),
    }
}

/// Runs a read of the tree until it is not in the way of a write any more.
async fn patiently<T>(read: impl AsyncFn() -> Result<T, IpcError>) -> Result<T, IpcError> {
    let mut tries = 1;
    loop {
        match read().await {
            Err(error)
                if tries < BUSY_TRIES
                    && matches!(error.daemon_error(), Some(DaemonError::Busy(_))) =>
            {
                tries += 1;
                tokio::time::sleep(BUSY_WAIT).await;
            }
            result => return result,
        }
    }
}

/// `folder` with all of its subfolders.
async fn whole_folder(
    daemon: &DaemonClient,
    account: &str,
    folder: &str,
) -> Result<RemoteFolderPage, IpcError> {
    let page = async |after: Option<(&str, &str)>| {
        patiently(async || {
            daemon
                .list_remote_folders(account, Some(folder), after, PAGE_MAX)
                .await
        })
        .await
    };
    let mut whole = page(None).await?;
    while whole.more {
        let Some(last) = whole.subfolders.last() else {
            break;
        };
        let next = page(Some((&last.name, &last.id))).await?;
        whole.more = next.more && !next.subfolders.is_empty();
        whole.subfolders.extend(next.subfolders);
    }
    Ok(whole)
}

/// Nothing was read yet: with what the daemon knows of why.
fn not_ready(status: &FolderTreeStatus) -> Failure {
    Failure::NotReady(match status.problem {
        Some(problem) => show::problem(problem).to_owned(),
        None => "It is being read now; try again in a moment.".to_owned(),
    })
}

fn contents_json(contents: Option<FolderContents>) -> Value {
    contents.map_or(Value::Null, |contents| {
        json!({
            "folders": contents.folders,
            "files": contents.files,
            "bytes": contents.bytes,
        })
    })
}

fn status_json(status: &FolderTreeStatus) -> Value {
    json!({
        "complete": status.complete,
        "up_to_date": status.up_to_date,
        "reading": status.reading,
        "checked_at": status.checked_at,
        "problem": status.problem,
        "retry_at": status.retry_at,
        "notice": status.notice,
        "notice_at": status.notice_at,
        "revision": status.revision,
    })
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or(0)
}

/// The id of the folder at `path` on the account's drive.
async fn locate(
    daemon: &DaemonClient,
    account: &str,
    path: &[String],
    status: &FolderTreeStatus,
) -> Result<String, Failure> {
    let names: Vec<&str> = path.iter().map(String::as_str).collect();
    let found = patiently(async || daemon.find_remote_folder(account, &names).await)
        .await
        .map_err(|error| match error.daemon_error() {
            Some(DaemonError::TreeNotReady(_)) => not_ready(status),
            _ => Failure::Daemon(error),
        })?;
    let shown = show::path(path);
    Err(Failure::NotFound(match (found.result, found.id) {
        (FindResult::Found, Some(id)) => return Ok(id),
        (FindResult::NotAFolder, _) => format!("{shown} is not a folder"),
        (FindResult::Ambiguous, _) => {
            format!("several folders match {shown}; write the name exactly as it is on OneDrive")
        }
        _ if status.complete => format!("there is no folder {shown}"),
        _ => format!("there is no folder {shown} in what was read so far"),
    }))
}

/// A folder still to show.
struct Waiting {
    folder: RemoteSubfolder,
    /// The path of the folder it is in.
    parent: Arc<Vec<String>>,
    /// Its level below the folder asked for.
    level: u32,
}

/// Puts the subfolders of `folder` on `left`, the first one last.
fn queue(left: &mut Vec<Waiting>, folder: RemoteFolderPage, level: u32) {
    let parent = Arc::new(folder.path);
    left.extend(folder.subfolders.into_iter().rev().map(|folder| Waiting {
        folder,
        parent: Arc::clone(&parent),
        level,
    }));
}

async fn show_folders(daemon: &DaemonClient, asked: &Folders) -> Result<(), Failure> {
    let accounts = daemon.list_accounts().await?;
    let account = pick(&accounts, asked.account.as_deref())?;
    let status = daemon.folder_tree_status(&account.id).await?;
    let id = locate(daemon, &account.id, &asked.path, &status).await?;
    let top = whole_folder(daemon, &account.id, &id).await?;
    let top_json = json!({
        "id": top.id,
        "path": top.path,
        "excluded": top.excluded,
        "files": top.files,
        "file_bytes": top.file_bytes,
        "contents": contents_json(top.contents),
    });
    if !asked.json {
        for text in show::notes(&status, now()) {
            note(&text);
        }
        print(show::HEADING)?;
        let name = show::path(&top.path);
        print(&show::folder_line(top.contents, 0, &name, top.excluded))?;
    }
    let mut entries = Vec::new();
    // The folders still to show, the next one last: no recursion, so a drive made to be deep
    // cannot exhaust the stack.
    let mut left = Vec::new();
    queue(&mut left, top, 1);
    while let Some(Waiting {
        folder,
        parent,
        level,
    }) = left.pop()
    {
        if asked.json {
            let mut path = parent.to_vec();
            path.push(folder.name.clone());
            entries.push(json!({
                "id": folder.id,
                "path": path,
                "has_subfolders": folder.has_subfolders,
                "excluded": folder.excluded,
                "contents": contents_json(folder.contents),
            }));
        } else {
            let indent = usize::try_from(level).unwrap_or(usize::MAX);
            let name = escape(&folder.name);
            print(&show::folder_line(
                folder.contents,
                indent,
                &name,
                folder.excluded,
            ))?;
        }
        if level < asked.depth && folder.has_subfolders {
            match whole_folder(daemon, &account.id, &folder.id).await {
                Ok(inside) => queue(&mut left, inside, level + 1),
                // Deleted or moved since its line was read.
                Err(error)
                    if matches!(error.daemon_error(), Some(DaemonError::UnknownFolder(_))) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    if asked.json {
        print(&show::json(&json!({
            "account": { "id": account.id, "name": account.name },
            "status": status_json(&status),
            "folder": top_json,
            "folders": entries,
        })))?;
    }
    Ok(())
}
