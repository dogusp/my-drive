//! Opening the browser: a sign-in's page once more, through `my-drive-desktop`, whose
//! [`SignInAddress`] admits Microsoft's sign-in page and nothing else; and the project's own two
//! pages, whose addresses are constants of this program, through the OpenURI portal and, where
//! there is none, `xdg-open`.

use std::{collections::HashMap, path::Path, process::Stdio, time::Duration};

use futures_util::StreamExt as _;
use my_drive_desktop::{Browser, NotOpened, SignInAddress};
use tracing::{info, warn};
use zbus::{
    Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Variant, message::Type,
    names::BusName,
};

use super::machine::ProjectPage;
use my_drive_log::chain;

/// How long the portal may take to take the request.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the user may take in the portal's chooser.
const CHOOSER_TIMEOUT: Duration = Duration::from_secs(120);
/// How long `xdg-open` is watched: one that fails does so at once.
const LAUNCH_GRACE: Duration = Duration::from_secs(5);

/// Opens the sign-in page again: whether a browser opened, or `None` when nobody can say (the
/// user closed the desktop's chooser, or it is still open).
pub(super) async fn sign_in(connection: Connection, address: &SignInAddress) -> Option<bool> {
    match Browser::new(connection).open(address).await {
        Ok(_) => Some(true),
        Err(NotOpened::Cancelled | NotOpened::PortalTimedOut) => None,
        Err(error) => {
            info!(reason = %error, "the sign-in page was not opened again");
            Some(false)
        }
    }
}

/// Opens a page of the project; false when no browser could be opened.
pub(super) async fn project(connection: &Connection, page: ProjectPage) -> bool {
    match portal(connection, page.address()).await {
        Ok(opened) => opened || fallback(page.address()).await,
        Err(error) => {
            info!(reason = %chain(&error), "the OpenURI portal did not open a page");
            fallback(page.address()).await
        }
    }
}

/// Asks the portal. True when it opened the address or the user closed its chooser (or left it
/// open), false when it could not.
async fn portal(connection: &Connection, address: &str) -> zbus::Result<bool> {
    let late = || zbus::Error::Failure("the portal did not answer in time".to_owned());
    // Listened to before asking, so the response cannot come first.
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface("org.freedesktop.portal.Request")
        .member("Response")
        .build()?;
    let mut responses = MessageStream::for_match_rule(rule, connection, None).await?;
    let options: HashMap<&str, Variant<'_>> = HashMap::new();
    let arguments = ("", address, options);
    let call = connection.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.OpenURI"),
        "OpenURI",
        &arguments,
    );
    let reply = tokio::time::timeout(CALL_TIMEOUT, call)
        .await
        .map_err(|_| late())??;
    let portal = reply.header().sender().cloned().map(|name| name.to_owned());
    let request: OwnedObjectPath = reply.body().deserialize()?;
    let response = async {
        while let Some(message) = responses.next().await {
            let message = message?;
            let header = message.header();
            if header
                .path()
                .is_some_and(|path| path.as_str() == request.as_str())
                && header.sender().map(|name| BusName::from(name.clone()))
                    == portal.clone().map(BusName::from)
            {
                let (code, _): (u32, HashMap<String, OwnedVariant>) =
                    message.body().deserialize()?;
                return Ok(code);
            }
        }
        Err(zbus::Error::Failure("the bus closed".to_owned()))
    };
    match tokio::time::timeout(CHOOSER_TIMEOUT, response).await {
        // 0: opened; 1: the user closed the chooser.
        Ok(code) => Ok(code? <= 1),
        Err(_) => Ok(true),
    }
}

/// Hands the address to `xdg-open`; not in the Flatpak, where only the portal can open it.
async fn fallback(address: &str) -> bool {
    if Path::new("/.flatpak-info").exists() {
        return false;
    }
    let child = tokio::process::Command::new("xdg-open")
        .arg(address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own process group: Ctrl+C in the window's terminal is not for the browser.
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            warn!(%error, "xdg-open could not be started");
            return false;
        }
    };
    match tokio::time::timeout(LAUNCH_GRACE, child.wait()).await {
        Ok(Ok(status)) => status.success(),
        Ok(Err(_)) => false,
        // It runs the browser itself: opened, and the browser outlives this window.
        Err(_) => true,
    }
}
