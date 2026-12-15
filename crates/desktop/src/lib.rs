//! my-drive on the Linux desktop: freedesktop standards and portals only, nothing tied to one
//! desktop (ARCHITECTURE §8). The daemon wires these in; none of them decides what to sync.
//!
//! - [`browser`]: opening the sign-in page in the user's browser (the OpenURI portal, then
//!   `xdg-open` in a transient systemd user service).
//!
//! The rest of §8 (trash, notifications, the tray icon, inhibit, metered network) comes here with
//! the milestones that need it.

pub mod browser;

pub use browser::{
    AddressRefused, Browser, FallbackFailure, Launcher, NotOpened, Opened, PortalFailure,
    SIGN_IN_HOST, SignInAddress,
};
