# Design

How my-drive's window looks, reads and behaves. `qml-ui` builds from this file; `app/qml/Theme.qml`
holds the same tokens. When the code and this file disagree, one of them is wrong: fix it in the
same change.

The owner approved the look on 2026-12-15 from mock-ups of the main window on GNOME (light) and on
KDE Plasma (dark, with the tray menu), the safety stop, and the tokens and controls. Those mock-ups
are not kept in this repository: **this file is the complete reference**, and everything they
showed is written out below. The first run, selective sync, settings and conflicts screens were
designed on the same day by the same rules.

## 1. Principles

1. **Nothing lost, nothing hidden.** Every screen that removes something says where it goes (the
   trash, the provider's recycle bin) before and after. The first words of a safety screen say
   what did *not* happen.
2. **Fewest steps for the common task.** Adding an account is three steps; the default answer to
   every question is the safe one and is already selected.
3. **Undo instead of "Are you sure?".** Actions that can be undone show Undo in a toast and wait
   before they touch anything (§4.5). A confirmation dialog is used only where undo is impossible
   (signing out, starting a folder again from scratch, leaving unsaved folder choices).
4. **At home on GNOME and KDE Plasma without copying either.** Our own controls, the desktop's own
   window frame, folder chooser, notifications and password store.
5. **The window and notifications are enough.** The tray icon is a shortcut; stock GNOME has none.
6. **Plain words.** No "sync root", "delta", "token", "tenant" or "OAuth" in the interface.
   "Sync" is the verb; "folder", "this computer", "OneDrive", "trash", "recycle bin" are the nouns.
7. **Keyboard first, accessible always.** Every action is reachable by keyboard, every control has
   an accessible name, every colour pair meets WCAG AA.

## 2. Decisions

Each with its date and one line of reasoning. Headlines are mirrored in `CLAUDE.md`.

### Approved by the owner (2026-12-15)

- **Our own controls with a blue accent** (`#2457D6` light, `#7EA2FF` dark): one look on every
  desktop; blue is the colour users read as "storage, links, safe".
- **Inter, bundled**, with the type scale of §3.2: text measures the same on every distribution.
- **Radius 8 for controls, 10 for cards; controls 38 px high; spacing on a 4 px grid**: calm,
  roomy desktop proportions between GNOME's and Plasma's.
- **The window frame is drawn by the desktop** (KWin's server-side decorations on Plasma, Qt's
  Wayland decoration plugin on GNOME, the window manager on X11). On GNOME Qt picks its Adwaita
  decoration plugin by itself (checked with M0 on GNOME Shell 51): it follows dark mode and shows
  only a close button, as GNOME does; Fedora installs it with GNOME and Debian 13's `qt6-wayland`
  ships it, so the packages need not depend on it: the frame matches every other
  window on that desktop, and we draw no title bar of our own.
- **Accounts in a 236 px left sidebar with a status dot each; the main pane shows the selected
  account** (§4.2, §5): status header (icon, title, one-line detail, Pause, Open folder), cards for
  folder and storage, recent activity. Several accounts read at a glance, like a mail client's
  folders.
- **The safety stop** (§6): "nothing was deleted" first, two choices (bring them back, or move them
  to the provider's recycle bin), the file list, Esc changes nothing.
- **The tray is only a shortcut** (§11.2); the window and notifications suffice.
- **Default window about 820×600, resizable**: a status window, not a workspace.
- **No file browser in the app**: browsing files is the file manager's job; the remote folder tree
  exists only for selective sync.
- **English only** (the owner's decision): no translations and no language setting; every string
  in this file is the final wording.

### Decided by ux-designer (2026-12-15)

Window and layout

- **Minimum window 640×480**: half of a 1280 px screen when tiled side by side, and the height of
  the smallest laptop panels still in use.
- **At small sizes every page scrolls as a whole, bottom bars stay pinned**, the folder tree keeps at
  least three rows, dialogs shrink to the window and scroll their body: nothing is ever cut off.
- **Narrow layout below 760 px wide**: the cards stack and the header's buttons move under the
  title.
- **The window remembers its size and maximised state** (both HIGs ask for it); Wayland gives no
  position, so none is stored.
- **One window, pages inside it**: settings, conflicts, selective sync and the add-account flow open
  in the main pane. A second top-level window is awkward on tiling window managers and on Wayland,
  and every page is one Esc away from the account.
- **Dialogs are in-window sheets over a scrim** (libadwaita and Kirigami both moved to this), for
  the same reason.
- **No menu bar, no hamburger menu**: the app has few actions and all of them are visible;
  Settings sits at the foot of the sidebar.

Wording and keys

- **Sentence case everywhere** ("Open folder", not "Open Folder"): GNOME wants header case on
  buttons and KDE wants title case, so we take the case both read naturally and OneDrive uses.
- **Dialog buttons: Cancel on the left, the action on the right**; flow pages: forward at the bottom
  right. GNOME's order, chosen over KDE's because forward is always bottom-right in the flow.
- **Ctrl+, opens Settings** (GNOME's shortcut); Ctrl+Shift+, (KDE's) works too.
- **Ctrl+Q and Ctrl+W close the window; sync carries on.** Stopping the daemon is the explicit
  "Quit my-drive" in Settings and the tray, so nobody stops syncing by habit.
- **"Quit my-drive" closes the window too, and the window never starts the daemon again by
  itself**: only a new start of the app does (§4.5), so a Quit means quit.
- **Ctrl+Z belongs to a focused text field first**; elsewhere it undoes the toast's action.

Colour and type

- **Our accent stays blue**; the desktop's accent colour is not followed: contrast is checked once
  and the product looks the same everywhere.
- **One extra colour, `control`** (§3.1), for the edges that carry a control's state (text field
  border, unchecked check box, switch track when off): the approved line colours are 1.6:1 and
  1.9:1 against the surface, below WCAG's 3:1 for such edges.
- **Success green is never small text in light mode**: `#1E8A4C` is 4.4:1 on white, enough for
  icons, dots and large text (3:1) but not for body text (4.5:1).
- **Status words are in `text` or `muted`; the state colour is only for the dot and the icon**,
  including "Needs attention": one rule, and every pair passes AA.
- **The state is always written, never only a dot**: the sidebar's second line names it, so colour
  is never the only carrier (WCAG 1.4.1).
- **Account avatars**: the first letter of the account's name; accent when selected, neutral
  otherwise.
- **Account names**: "Personal" for a personal account, the organisation's name for a work or school
  account ("Work" if Microsoft gives none); a name already in use gets " 2", " 3"; renamed in
  Settings › Accounts.
- **Sizes in the provider's units**: 1024-based labelled KB, MB, GB, TB, at most one decimal, as
  OneDrive shows them, so "1 TB" matches the user's plan rather than reading "1.1 TB". Speed
  limits in KB/s use the same KB (1024 bytes).
- **Icons**: Lucide (ISC licence, GPL-compatible), 2 px stroke, tinted from `Theme`. No provider
  logos: trademark rules, and a name reads as well.
- **System text size, reduced motion and high contrast are honoured** (§3.2, §13, §3.1).

Flows

- **No provider step while OneDrive is the only provider**; Google Drive is not mentioned in the
  interface until it works (no dead buttons, no promises).
- **Sign-in happens in the system browser**, with a waiting page, a way to copy the address, and
  Cancel; the password store is checked *before* the browser opens, so nobody signs in for nothing.
- **The client ID is per account**: two accounts of different organisations may need different
  ones. "Use your own client ID" lives under Advanced on the sign-in page and opens by itself when
  Microsoft says the organisation must approve the app.
- **Signing in again must be the same Microsoft account**: the daemon compares one canonical
  identity (the Graph `/me` id, plus the tenant id for work or school accounts, plus the `/me/drive`
  id and drive type) with the stored one and refuses another, keeping the old sign-in and
  discarding the other account's tokens unstored; otherwise one account's folder could start
  syncing with another account's files.
- **"Sign in" is the one word for signing in again** (button, dialog title, notification): one
  action, one name.
- **An account exists from the moment sign-in succeeds**, as "Setup not finished" until the folder
  is chosen: closing the window mid-way loses nothing and leaves no orphan key.
- **The folder step offers "Use another account"**, not Back: going back to sign-in means dropping
  this sign-in, and the button says so.
- **Sync folder: `~/OneDrive` for personal, `~/OneDrive - <organisation>` for work or school**, as
  Microsoft's own client names them, at most 255 bytes, with bidirectional overrides removed; a
  taken name gets " (2)". Refused places say why, in one sentence, under the field.
- **A folder that already holds files is merged, not refused**: re-adding an account over its old
  folder is common and safe, because conflicts keep both copies.
- **A missing folder is found again only by its identity**: "Locate folder…" resumes only when the
  chosen folder has the stored file system id, inode and birth time; any other folder is a new
  folder merged with OneDrive (nothing deleted there). "Download again" asks first, because the
  likeliest cause is a disk that isn't connected.
- **Selective sync stores exclusions**: everything not unchecked syncs, so new folders sync by
  default (OneDrive's behaviour); files outside folders always sync.
- **Unchecking a folder never trashes a file that exists only on this computer**: right before
  trashing, each file is compared with its OneDrive copy; files without one stay and are listed.
- **Every Undo is a pending change** (§4.5): nothing is touched until the grace period ends; when
  in doubt (the window closes, the daemon stops, the account signs out) the change is cancelled,
  because cancelling is the side that keeps files.
- **Conflicts**: "Keep both" is the default and needs no action; "Keep only this" puts the other
  copy in the trash and the recycle bin, with Undo.
- **The safety limit can be changed but never turned off**: 1–90 % of the files in the OneDrive
  folder and 1–10,000 files; above 90 % it would no longer stop anything real. "Your OneDrive
  folder itself disappears" (for example a disk that isn't connected) and "OneDrive suddenly looks
  empty" always stop, whatever the limit.
- **When OneDrive suddenly looks empty, "Check again" is the answer**, uploading is a secondary
  choice for someone who knows it was emptied, and deleting here is not offered at all: an empty
  listing is far more often a fault than a wish.
- **Approvals cover exactly what was shown**: a safety stop and a conflict carry an id or
  generation that changes when their files change; an approval for an old list is refused and the
  page refreshes. A conflict is checked again when its grace period ends.
- **The safety-stop footnote shows the live limits and links to Settings › Sync**: safety is a
  section of the Sync page.
- **The ignore list is global**, edited as rows rather than a text file, and applies both ways.
  **Ignoring is never a deletion**: a newly ignored item stays on both sides as it is.
- **Sync folders are checked again at the moment they are used**: the check returns a token bound to
  the folder's identity, and the daemon repeats every check when setup, locate or move uses it, so a
  folder swapped in between is caught. Hidden folders in home, `~/bin`, folders on `$PATH`, temporary
  folders, folders owned by someone else and folders under a parent others can write to are refused.
  A new sync folder is created private (0700).
- **A merge says what will be uploaded**: "The {n} files in it will be uploaded to OneDrive", so
  nobody publishes a folder's contents without being told.
- **Programs from OneDrive are never opened**: executables, scripts, `.desktop` files, AppImages,
  Flatpak references and files with an exec bit get **Show in folder** instead of **Open**. A
  double-click must not run something a stranger shared. (Since 2026-12-22 no file is opened, below.)
- **Every name inside a sentence is wrapped in a Unicode isolate** and control and bidirectional
  override characters are shown escaped, so a name can neither reorder the sentence around it nor
  hide its real ending.
- **Conflict copies carry a short computer name the user can see and change** (Settings ›
  General), not the full host name, which may say more than the user wants on a shared folder.
- **Notifications only when the user is needed**, never for a finished sync; none while the window
  is focused on that account (the window tells the daemon what it shows). Notification settings
  are the desktop's.
- **Bandwidth limits in whole KB/s**, as every sync client users know.
- **Signing out asks first** (signing in again takes the browser); it never deletes a file.
- **Moving the sync folder is one rename on the same file system**: the target is the chosen place
  plus the folder's current name, and must not exist; another disk or Btrfs subvolume is refused
  with the way to do it, since a copy across disks is a sync of its own.
- **Files are opened through the OpenURI portal with a file descriptor** (replaced 2026-12-22: only
  folders are opened, below), never by handing a path to
  another program: the daemon has already checked the file is inside the folder. Without the
  portal, Show in folder uses `org.freedesktop.FileManager1.ShowItems`, Open folder runs `xdg-open`
  on the sync folder only, and single files are not opened: the fd is what makes opening safe.
- **The commands the window offers to copy are built by the daemon**: the watch-limit command
  names the limit actually reached with a value above the current one; the Flatpak command is built
  only for paths it can quote safely. A command the user pastes into a root shell must be exact.

### Decided by ux-designer for M1 (2026-12-15)

What the window shows while it can sign in but not sync (§15), and the rules M1 adds to the full
design.

- **M1 shows only what works**: the add-account flow ends at sign-in, the account page has no
  Folder card, activity or sync state, and the daemon's "Setup not finished" reads **Not syncing
  yet** until the folder step exists. A button that leads nowhere, or a sentence that promises
  syncing, would be a lie the owner tests against.
- **The step label shows only when a flow has two steps or more**: "Step 1 of 1" says nothing.
- **The account page names the account's address and type above its status**: the sidebar shows
  only the name, and two personal accounts ("Personal", "Personal 2") are told apart by address.
- **An account without a folder has no Folder card and no activity; its Storage card spans the
  page**: nothing can have synced, and an empty card would only say so.
- **Storage figures: used and free space are rounded down, totals to the nearest, "over the
  limit" up; one decimal below 10, whole numbers from 10**: "used" never reads full before it is,
  free space is never promised, and plans read as sold ("1 TB", "5 GB").
- **Storage says its state in words, not only in the bar's colour**: almost full (90 %), full,
  over the limit, no limit reported, not checked yet (WCAG 1.4.1).
- **"Last updated" shows only when the last check failed or cannot run**: a fresh figure needs no
  timestamp, a stale one must say how old it is. The daemon refreshes at start, every 30 minutes,
  when the window shows a figure older than 5 minutes, and on F5.
- **A missing password store is an account state of its own** ("Needs attention", **Try again**):
  a store that disappears after sign-in must not look like a sign-out, which would send the user
  to the browser for nothing.
- **Signing out keeps its confirmation dialog, without Undo**: it deletes the sign-in from the
  password store at once and getting it back takes the browser; OneDrive's "Unlink this PC",
  Dropbox and GNOME Online Accounts all ask first. Undo stays the rule for settings values.
- **Signing out never revokes anything at Microsoft**: Microsoft has no per-app revocation for a
  public client, and revoking sign-in sessions would sign the user out on every device. The key
  is deleted here and the copy in memory zeroised.
- **When the password store can't be reached at sign-out, "Remove anyway" removes the account now
  and the daemon deletes the key the next time the store answers**: no dead end, and no key left
  behind without a note to delete it. The daemon also keeps that note, without saying so, when a
  sign-out finds no key in an open keyring (2026-12-22, §9.4): it may be in another, closed one.
- **Signing out from Settings stays in Settings**: the user is managing accounts there; jumping to
  another account's page loses their place. The welcome page shows when no account is left.
- **The password store item is labelled "my-drive: OneDrive sign-in for {email}"**: what users see
  in Seahorse or KWalletManager says what it is and whose.
- **A work account without a OneDrive is refused at sign-in with its own message**: Microsoft
  creates a work OneDrive only on its first visit, and "Sign-in didn't work" would hide the fix.
- **Single instance through `org.freedesktop.Application.Activate`**, passing on the launcher's
  activation token: the freedesktop standard GNOME and Plasma apps use; on Wayland only a token
  brings an existing window to the front. The token goes only to a holder of the name proven to be
  this very program: whoever holds a token can take the focus with it.
- **The window remembers its normal size, maximised state and the account shown last** in
  `$XDG_STATE_HOME/my-drive/window.toml`, written on close; a stored size larger than the screen
  is shrunk to fit, without forgetting the stored size. Window state is the window's, not the
  daemon's.
- **A daemon that fails the owner check gets its own connection page**, "my-drive can't trust its
  background service", with the reason, and the window sends it nothing: the check is pointless if
  the window goes on talking.
- **After a sign-in in the browser the window asks for the desktop's attention**
  (`QWindow::alert`): the user is in the browser; GNOME shows "my-drive is ready", Plasma
  highlights the task. The window cannot take focus by itself on Wayland, and should not.
- **The browser's reply page is static, our colours, no logo**, and says to go back to my-drive.
- **Numbers are written the English way whatever the system locale** ("1,204", "5.3 GB"): the
  interface is English only, and a German "5,3 GB" inside an English sentence reads wrong.
- **Settings shows only the tabs whose settings exist**: M1 has Accounts and About; General and
  Sync come with what they set.

Added the same day, for the states the core crates gained (`crates/onedrive`, `crates/secrets`,
the owner check in `crates/ipc`):

- **A failure on this computer never says "Microsoft answered with an error"**: it has its own
  page, **Sign-in couldn't start** (§7.3), and "Sign-in didn't work" is kept for Microsoft's own
  answers. Blaming Microsoft for a local fault sends the user to the wrong place for help.
- **Throttling, missing permissions and an unreadable answer each get their own sign-in page**
  (§7.3): each has a different thing to do (wait until a time we can name, accept every
  permission, report it), and one generic page would hide it.
- **Every sign-in error carries a stable code and a details text**, shown under **Show details**
  with **Copy details**: a problem report then names the exact case, in every version.
- **A replaced OneDrive** (same person, new drive: the organisation recreated it) **stops an account
  that has a folder and asks before syncing with the new drive**, as a merge where nothing is
  deleted; **an account without a folder takes the new drive silently** (§5.2): with nothing
  synced there is nothing to protect and no choice to make, so a question would be noise.
- **A saved sign-in that turns out to belong to another account reads as "signed out", with its own
  sentence** (§5.2): the action is the same (sign in as this account), only the cause differs.
- **No keyring yet: my-drive asks the password store to create one at once**, as libsecret does,
  with a page saying why a "new keyring" window appeared (§7.3): pressing **Sign in with browser**
  was the decision, so a second button would be one more step for nothing.
- **No default keyring: the user picks one**, and my-drive never creates a second keyring next to
  theirs (§7.3, §5.2): which of their keyrings should hold passwords is theirs to say.
- **A password store that only takes unencrypted messages is refused with its own reason** (§7.3,
  §5.2), naming stores that work: a token sent in the clear could be read by any program on the
  session bus.
- **"None is running" is said only when none is**: a store that runs but fails or doesn't answer
  has its own sentence (§7.3, §5.2, §9.4), so the user is not told to install what they have.
- **my-drive never closes the desktop's unlock window** (§7.3, §9.4): GNOME Keyring before 51
  crashes when an app dismisses its prompt, taking the user's whole keyring down; **Cancel** stops
  my-drive waiting, the window stays until the user answers it, and the page says so.
- **"Not our service" has two bodies** (§4.5): "isn't" when the check proved the owner is not our
  service, "couldn't make sure" when the check could not be made; every reason has its own detail
  line. Saying "isn't" about a daemon we merely could not check would accuse our own service.

Added the same day, for the states the daemon reports (ARCHITECTURE §4, "The interface in M1",
§8):

- **Every way an account can end up signed out says why and what fixes it** (§5.2): Microsoft
  ended the sign-in, it belongs to another account, the password store no longer has it, the
  organisation must approve my-drive, a policy blocks it, permissions were withdrawn, Microsoft
  refuses the client ID. "Sign in" alone fixes only some of these, and a sign-in missing from the
  password store is never blamed on Microsoft.
- **A status that comes from an error has Show details with its code** (§5.2), like the sign-in
  pages, and the daemon keeps the details with the reason, so a report written after a restart
  still names the case.
- **A user's own client ID that Microsoft refuses gets "Sign in with the built-in ID" as the
  primary action** (§5.2): one sign-in fixes it for everyone whose organisation needs no approval,
  and where it does, the sign-in says so and offers the request to copy.
- **"Waiting for your keyring" also covers a renewed sign-in waiting to be saved** (§5.2): the
  user does the same thing (Unlock) in both cases, so one state and one sentence; the store's
  window appears only when the user presses **Unlock** (or signs in or out), never on its own.
- **A sign-out that fails says first that nothing changed** (§9.4): "Couldn't sign out of
  {account}", with the reason, Show details and **Try again**; the account stays as it was.
- **When the accounts can't be loaded the window says so and never shows the welcome page**
  (§4.5): an empty list would invite adding accounts again over ones that exist.
- **The limit of 1,000 accounts is said in plain words if ever reached** (§7.3), and told apart
  from "too many sign-ins at once" by the daemon's own errors, `TooManyAccounts` and
  `TooManySignIns` (2026-12-22; before, both were `Busy` and the window counted accounts, which
  is wrong while others are being added).
- **An account that is already signing in or out elsewhere says where to finish it** (§5.2, §9.4):
  another my-drive window or the command line; the user is not left with a dead button.

### Decided by ux-designer for M3 to M5 (2026-12-22)

What the window needs for the folder, selective sync and syncing itself, now that the core says what
can happen (§5.6, §5.7, §7.4, §8, §10.6, §17).

Problems, and how loud they are

- **What doesn't sync has three classes: To fix, Waiting, Good to know** (§10.6). Only the first
  gets a banner, a warning dot and a notification: a warning that never leaves, because a folder
  holds symbolic links, teaches people to ignore warnings.
- **Problems are grouped by what the user has to do**, not by cause or file: a hundred names to
  change are one job.
- **What waits by itself becomes "To fix" after 24 hours**: a file open in a program is normal, one
  that has not synced for a day is news.
- **A single failed check is not shown**; one that lasts 10 minutes is (§5.6). Networks fail for
  seconds all the time and my-drive tries again by itself.
- **An account that has not synced for 24 hours for a reason that isn't the user's gives one
  notification** (§11.1), so a quiet waiting state can't last for weeks unseen.

The folder on this computer

- **"The disk isn't connected" is said only when that is known**, and is then a quiet state without
  a notification: people unplug disks every day, and syncing goes on by itself. Otherwise the page
  says what it sees: missing, or another folder in its place.
- **An empty folder never deletes OneDrive and never offers to**: the page offers to download again.
  Someone who meant it can delete the files on OneDrive's website; a fault can't be told from a wish.
- **A folder others can write to stops syncing** and says how to change that: whatever they put in
  it would be uploaded in the user's name.
- **A place without a usable trash is refused** when it is chosen (§7.4), with the command that makes
  one where there is one. my-drive replaces and removes nothing without the trash, so a folder there
  would only half sync. When the trash is lost later, those changes wait and one banner says so.
- **"Not enough disk space", not "The disk is full"**: my-drive stops while a little is still free,
  and leaves that to other programs.
- **The space my-drive uses in the trash is shown** where space is the question and in Settings ›
  Accounts; my-drive never empties the trash. It is the user's, and holds other programs' files too.
- **Unchecking folders says that the space comes back only when the trash is emptied** (§8.4):
  people do it to free space, and would otherwise think it didn't work.

OneDrive's side

- **When my-drive's record of an account was lost, the account asks for its folder and its folder
  choice again before it syncs** (§5.6): the folders left out were only in that record, and
  downloading all of them unasked could fill the disk.
- **Files OneDrive sends differently are synced and explained once** (§10.6): they are usable, so
  they are no error; what the user has to know is that an edit becomes a second copy, and that the
  moving part of a Live Photo is only on OneDrive.
- **A full OneDrive is one banner, not a list of files**: one cause, one fix, and downloads go on.
- **Shared folders and notebooks appear in the folder tree without a check box**, with the reason:
  leaving them out would look like missing files.

Syncing

- **The page changes to Syncing only after a second, and the cards only after three** (§5.7): most
  syncs are shorter, and a flickering page looks like trouble.
- **No remaining time is shown**, only files and size: an estimate that jumps is worse than none.
- **Ten or more files of one kind in one folder are one line in the activity list**: one copied
  photo folder must not push everything else out.

Choosing folders

- **Choosing folders and starting don't wait for the first listing to end** (§8.5): on a large
  drive it takes minutes, and everything not unchecked syncs anyway.
- **Files are shown in their folder, never opened, by my-drive** (§10.1; replaces "Open" and the
  2026-12-15 rule on opening files): `crates/desktop` opens only folders, because opening could
  run something, and one button that always does the same is easier than two that depend on the file.
- **Early versions say what they don't do** (§17): while my-drive only downloads, the folder step and
  the account page say that changes made here are not uploaded.

## 3. Tokens

All live in `Theme`. Views never write a colour, size or duration inline.

### 3.1 Colour

| Token | Light | Dark | Use |
| --- | --- | --- | --- |
| `ground` | `#F4F5F7` | `#1A1C20` | sidebar |
| `surface` | `#FFFFFF` | `#202328` | main pane, cards, dialogs |
| `field` | `#FFFFFF` | `#2A2E34` | text fields, combo boxes, secondary buttons |
| `subtle` | `#F0F2F5` | `#2A2E34` | icon chips, list header bands |
| `line` | `#E2E4E9` | `#30343B` | card borders, the sidebar edge, progress track |
| `divider` | `#EDEEF1` | `#2C3036` | separators between list rows |
| `lineStrong` | `#C9CDD5` | `#4A505A` | secondary button border, dashed "Add account" border, neutral avatar (dark) |
| `control` | `#7D838E` | `#7A808B` | text field border, unchecked check box, switch track off |
| `text` | `#1B1C1F` | `#ECEDEF` | body text, titles, status words |
| `textSoft` | `#2E3138` | `#D5D8DD` | quiet buttons, the action column of lists, paragraphs on cards |
| `muted` | `#5B606A` | `#A3A8B1` | captions, second lines, placeholders, neutral avatar (light) |
| `accent` | `#2457D6` | `#7EA2FF` | primary buttons, checked controls, focus ring, selected avatar, syncing dot |
| `accentHover` | `#1B44A8` | `#96B4FF` | primary button hover |
| `accentPressed` | `#163A8F` | `#6B8FEB` | primary button pressed |
| `textOnAccent` | `#FFFFFF` | `#0E1730` | text and marks on `accent` (not `onAccent`: QML reads a property named `on` + capital as a signal handler) |
| `link` | `#2457D6` | `#8FB0FF` | links |
| `linkHover` | `#1B44A8` | `#B5CBFF` | link hover |
| `selected` | `#E3EAFB` | `#26324F` | selected sidebar row, selected list row |
| `success` | `#1E8A4C` | `#4CC38A` | up-to-date dot and icon (light: never small text) |
| `warning` | `#A65A00` | `#F0A54A` | needs-attention dot and icon, warning lines |
| `danger` | `#C2362B` | `#FF8A7A` | errors, refusal messages, "Sign out" |
| `successTint` / `successLine` | `#E3F3EA` / `#A8D5BA` | `#18271F` / `#3A6B52` | up-to-date icon circle, the recommended card on the safety page |
| `accentTint` / `accentLine` | `#E3EAFB` / `#B7C8F2` | `#22304E` / `#3B5285` | syncing icon circle, info banner |
| `warningTint` / `warningLine` | `#FBF0E1` / `#E8C79A` | `#3A2C17` / `#6B5129` | attention icon circle, warning banner |
| `dangerTint` / `dangerLine` | `#FCEBE9` / `#EDB7B1` | `#3B1E1B` / `#6E3A34` | error banner |
| `hoverOverlay` | `text` at 6 % | `text` at 6 % | laid over any control or row on hover |
| `pressedOverlay` | `text` at 12 % | `text` at 12 % | laid over any control or row while pressed |
| `scrim` | `#000000` at 32 % | `#000000` at 50 % | behind dialogs |
| `shadow` | `0 12 40` black at 28 % | `0 12 40` black at 50 % | dialogs, toasts |

**Contrast** (computed from the values above, WCAG 2.x):

| Pair | Light | Dark | Needs |
| --- | --- | --- | --- |
| `text` on `surface` | 17.0 | 13.5 | 4.5 |
| `text` on `selected` | 14.1 | 10.9 | 4.5 |
| `muted` on `surface` / `ground` / `selected` | 6.3 / 5.8 / 5.2 | 6.6 / 7.1 / 5.3 | 4.5 |
| `textOnAccent` on `accent` | 6.2 | 7.2 | 4.5 |
| `accent` on `surface` | 6.2 | 6.4 | 4.5 |
| `link` on `surface` | 6.2 | 7.4 | 4.5 |
| `warning` on `surface` | 5.1 | 7.6 | 4.5 |
| `danger` on `surface` | 5.4 | 6.9 | 4.5 |
| `success` on `surface` | **4.4** (icons, dots and large text only) | 7.1 | 3 / 4.5 |
| `control` on `surface` / `ground` / `selected` | 3.8 / 3.5 / 3.2 | 4.0 / 4.3 / 3.2 | 3 |
| `lineStrong` on `surface` | 1.6 | 1.9 | decorative only |
| focus ring (`accent`) on `surface` | 6.2 | 6.4 | 3 |

**High contrast** (`org.freedesktop.appearance` `contrast` = 1): `line`, `divider` and
`lineStrong` take the `control` colour, `muted` takes `textSoft`, and the focus ring grows to 3 px.

**Light or dark**: follows the Settings portal's `color-scheme` unless Settings › General says
otherwise; switches live, without a restart.

### 3.2 Type

Inter, bundled (`app/resources/fonts`, SIL OFL), weights 400, 600, 700. Sizes in pixels at a text
scale of 1.0.

| Token | Size / weight | Line height | Use |
| --- | --- | --- | --- |
| `title` | 24 / 700 | 30 | page and status titles |
| `dialogTitle` | 18 / 700 | 24 | dialog titles |
| `heading` | 15 / 700 | 20 | section and card titles (600 for the folder path and storage figure on cards) |
| `body` | 14 / 400 (600 for names and buttons) | 20 | everything else |
| `small` | 13 / 400 (600 for links and the "Add account" and "Settings" rows) | 18 | card details, list actions, paragraphs on cards |
| `caption` | 12 / 400 (600 for card labels) | 16 | second lines, times, sizes, footnotes |
| `label` | 11 / 600, upper case, tracking 0.06 em | 14 | sidebar section label ("ACCOUNTS") |

Paths and client IDs use the same font; tabular figures (`font.features: { "tnum": 1 }`) for sizes,
speeds and counts so columns line up.

**Text scale**: every size above is multiplied by the system's text scale (the ratio of the system
UI font to the desktop's default, as Qt's platform theme reports it), clamped to 1.0–2.0; heights
of rows that hold text grow with it. Its source, checked with M0: on GNOME the
`text-scaling-factor` setting (1.5 reaches the window as 1.5, with no double scaling; GNOME Shell
51), on Plasma the general font size divided by 10 (15 pt gives 1.5; KWin 6.8).

### 3.3 Spacing, sizes, radius

| Token | Value | Use |
| --- | --- | --- |
| `space1`…`space8` | 4, 8, 12, 16, 20, 24, 28, 32 | the only gaps and paddings |
| `pagePadding` | 28 (`space7`) top and bottom, 32 (`space8`) sides | main pane |
| `flowWidth` | 480 max | first-run and add-account column |
| `flowTopOffset` | 64 | the flow column's distance from the top |
| `paragraphWidth` | 560 max | long paragraphs (safety stop) |
| `sidebarWidth` | 236 | fixed |
| `controlHeight` | 38 | buttons, text fields, combo boxes, "Add account", "Settings" row |
| `rowHeight` | 48 | two-line rows: sidebar accounts, activity, file lists with a second line |
| `rowHeightCompact` | 40 | one-line rows (file lists) |
| `settingsRowMin` | 56 | settings rows |
| `tableHeaderHeight` | 32 | header rows of the tree and lists |
| `treeRowHeight` | 36 | selective sync tree; also combo box popup rows |
| `treeIndent` | 20 | per level |
| `treeMinRows` | 3 | the tree card never gets shorter than three rows |
| `disclosureTarget` | 24 | chevron target in the tree |
| `columnSize` / `columnTime` / `columnAction` / `columnFolder` | 80 / 70 / 150 / 200 | fixed list columns |
| `avatar` | 32 | sidebar and settings avatars |
| `statusDot` | 8 | sidebar status dot |
| `chip` | 30 | icon chip in list rows |
| `statusCircle` | 52 | the status icon circle in page headers and error pages |
| `appIconLarge` | 64 | welcome page |
| `checkBox` | 18 | check box |
| `switchTrack` / `switchThumb` / `switchInset` | 40×22 / 16 / 3 | switch |
| `progressHeight` | 6 | progress bars |
| `radiusControl` | 8 | buttons, fields, rows, avatars |
| `radiusCard` | 10 | cards |
| `radiusDialog` | 12 | dialogs, toasts |
| `radiusChip` | 7 | icon chips |
| `radiusCheck` | 5 | check boxes |
| `radiusSwitch` | 11 | switch track (thumb fully round) |
| `radiusProgress` | 3 | progress track and fill |
| `dialogWidth` / `dialogWidthWide` / `dialogWidthLarge` | 440 / 480 / 560 | dialogs; always at most the window width minus 2×`space6` |
| `toastMaxWidth` | 480 | toasts; always at most the main pane minus 2×`space4` |
| `focusRing` | 2 px `accent`, 2 px outside the control | every focusable control |
| `iconSmall` / `icon` / `iconStatus` | 16 / 20 / 28 | buttons and rows / banners / status circle |
| `pointerTarget` | 32 minimum | every clickable thing (a check box's target is its whole row) |
| `disabledOpacity` | 0.45 | disabled controls |
| `spinnerSmall` / `spinnerLarge` | 16 / 24 | spinners in rows and lines / on pages and in cards |
| `checkBoxBorder` | 1.5 | the unchecked check box's border |
| `tabUnderline` | 2 | the active tab's underline |

### 3.4 Elevation

Flat by default: cards have a 1 px `line` border and no shadow. Only dialogs and toasts float, with
`shadow`.

### 3.5 Timing

See §13 for motion. Other timings, also in `Theme`: `checkDelay` 300 ms (the pause after typing
before a path is checked), `undoGrace` 8 s (a toast's Undo window), `undoHoldLimit` 60 s (the
daemon's upper limit for a held change, §4.5), `toastTurn` 3 s (how long a toast shows at least
while another one waits).

## 4. The window

### 4.1 Frame and size

- The frame and title ("my-drive") are the desktop's. The window title does not change per page.
- Default 820×600; minimum 640×480; remembers size and maximised state (kept by the window's Rust
  side under `$XDG_STATE_HOME/my-drive/`, never in the daemon's database).
- **What is remembered, and how** (2026-12-15). The window's Rust side keeps
  `$XDG_STATE_HOME/my-drive/window.toml` (in the Flatpak, the sandbox's own state folder): `width`
  and `height`, the last *normal* (not maximised) size in logical pixels, so a change of display
  scale does not change it; `maximized`; and `account`, the id of the account shown last (an
  opaque id, never an address). The folder is created 0700 and the file 0600, written whole to a
  temporary file in the same folder and renamed over the old one. It is written when the window
  closes (Ctrl+W, Ctrl+Q, the frame's close button, the daemon's `Quitting`, and `SIGTERM` or
  `SIGINT`, which close the window the same way: a logout, `systemctl --user stop`, Ctrl+C in a
  terminal), not on every resize; a failed write is logged and nothing else happens. Once the new
  file is in place, a failure to flush the folder is logged, not counted as a failed write: the
  rename may then not survive a system crash, and the old file would be read.
- **Restoring** (before the window is first shown). A missing or unreadable file, or one larger
  than 4 KiB, gives the defaults; a key that is missing, of the wrong type or out of range (a width
  or height below the minimum or above 32,768) gives that key's default; unknown keys are
  ignored; an `account` that is not 1 to 64 ASCII letters, digits, `-` or `_` (the shape of the
  daemon's ids) is dropped and never written back. A file that is a symbolic link, not a regular
  file, or another user's, or in a folder that is a link, another user's, or one its group or
  others may write in, is not read (and a link in the file's place is replaced, never written
  through; writing makes the folder 0700 again). The size the window opens at is the stored one
  shrunk to the largest available area among the screens (2026-12-15: before the window is mapped
  nobody knows which screen it lands on, and Wayland never tells a position; on Wayland Qt knows
  no panels, so the area is the whole output and the compositor fits the frame), never below the
  minimum: on a screen smaller than 640×480 the minimum wins and the desktop handles the rest.
  When the window turns out to be on another screen, or moves to one, the stored size is fitted
  to that screen again, until the user resizes the window; a screen with no area is none (Qt's
  placeholder while a Wayland compositor that crashed starts again, seen in the KDE desktop
  test: fitting to it shrank the window to the minimum). The fitted size is not the user's
  choice and is never written: a window opened on a laptop's screen and closed without resizing
  keeps the size chosen on the large monitor (2026-12-15, the code review). Nor is anything the
  compositor does while it maps the window, before its first frame is shown (fitting the frame
  beside its panels, a tiling layout). And while the window is at such a fitted size, smaller
  than the remembered one, becoming maximised is not remembered: on that screen the window already
  fills what it can, and GNOME maximises a window that large on its own just after its first frame
  (Mutter's `auto-maximize`, seen in the desktop test), so the window would otherwise reopen
  maximised on the large monitor too. Once the user resizes it, it is their window again and a
  maximise is remembered; un-maximising always is. `maximized = true`
  opens the window maximised; un-maximising returns to the stored size. The account shown first
  is `account` when it still exists, otherwise the first in the sidebar.
- **Single instance** (2026-12-15): starting the app again raises the open window (ARCHITECTURE
  §4). The window serves `org.freedesktop.Application` at `/io/github/dogusp/MyDrive`, then asks
  for `io.github.dogusp.MyDrive` on the session bus without queueing (serving first, so an
  `Activate` that arrives the moment the name is its own is answered; one that arrives before the
  window exists is kept and carried out once it does). A second start that finds the name taken
  first **checks its holder** (2026-12-15, the security review): the bus's
  `GetConnectionCredentials` must give a pidfd, and the holder must run as the same user, under
  the same security label, in the same pid, mount and user namespaces, without `/.flatpak-info`,
  and from the same executable file (`/proc/<pid>/exe` the same device and inode as
  `/proc/self/exe`; or, after an upgrade replaced the file while the window ran, shown as this
  program's own path with ` (deleted)`). Only then does it call `Activate(platform_data)` on the
  checked unique name (so no new holder can slip in between), with `activation-token` set to its
  own `XDG_ACTIVATION_TOKEN` and `desktop-startup-id` to its `DESKTOP_STARTUP_ID`, each only when
  present and at most 512 bytes of printable ASCII, and then exits with status 0 without showing
  anything. The running window, on `Activate`: shows itself if minimised, keeps the page it
  shows, and asks for focus with the token it received (xdg-activation on Wayland, the startup id
  on X11). Without a usable token the desktop decides, as it does for every app: GNOME shows
  "my-drive is ready", Plasma highlights the task. Tokens longer than the limit or with other
  characters are dropped, never passed on. `Open` and `ActivateAction` answer with an error (the
  window opens no files and has no actions).
- **When the holder is not the window** (2026-12-15). The whole claim, from connecting to the bus
  to the holder's answer, has one deadline of 5 seconds. A holder that fails the check gets
  nothing, not even the token, and the log says who it is (unique name, pid, control group) and
  why ("held by a program that is not my-drive's window"); a holder that does not answer within
  the deadline is "held by a program that doesn't answer"; one that answers with an error is
  "held by a program that answered with an error" (a window that is closing answers so). In each
  case the start asks for the name again (the holder may just have quit) and, still taken when it
  may wait no longer, opens its own window; without a session bus it opens its own window too
  (which shows the No session bus page). How long it waits depends on the holder (2026-12-22, the
  code review):
  - One that **fails the check** gets one second request, at once, and no waiting: a program
    squatting on the name cannot delay a start by the 5 seconds. If another holder has come in
    its place by then, that one is looked at too, once.
  - One that **answered with an error** is our own window, closing: it refuses requests some
    milliseconds before it gives the name up. The start subscribes to `NameOwnerChanged` for the
    name, asks for it again, and then once more on every change until the deadline. Asking just
    once (as before) lost that race in 1 start of 9 to 33 on a busy machine and left a window
    without the name, beside which every later start opened another, all writing one
    `window.toml`. When another start that waited gets the name first, this one hands over to it.
  - One that **does not answer** is given up on 500 ms before the deadline; that time is for the
    second request and for waiting for a release the same way. (Before, the deadline had passed by
    then and the second request was never sent.)
- **A window that is closing** (2026-12-15). From the moment the user closes the window (or a
  signal asks it to quit), `Activate` answers `org.freedesktop.DBus.Error.Failed` ("the window is
  closing"), and right after its event loop ends the window gives the name up, before it writes
  its size. A start at that moment therefore opens its own window instead of exiting on a promise
  nobody keeps. `Activate` is answered only once the window has taken the request to show itself
  (2026-12-15, after the desktop and integration tests caught a start answered, then dropped by a
  close that came before the showing): a request queued but not yet taken when the window closes
  is refused the same way, so every start that exits 0 was shown. Before the window exists (it is
  still starting) a request is answered at once, since the window shows itself anyway; the
  start's 5-second deadline covers the wait.
- **Many starts at once** (2026-12-15). At most one showing of the window is queued at a time;
  requests that arrive meanwhile are merged into it (the newest launch ids win) and are answered
  together when it is taken. A request
  without any launch id is acted on at most once a second (a loop in a terminal does not keep
  raising the window). The log has the first request of a burst at info, the rest at debug and
  counted in the next info line, at most one every 10 seconds.
- **No launch id is proof that the user asked** (2026-12-22, the security review: any printable
  text passes for one, and 500 made-up tokens raised the window 500 times in 0.35 s). So every
  showing for another start counts against one limit, whatever ids it brings: 3 in a row, then one
  every 500 ms. That is more than a person starts an app by hand, and bounds what a program in a
  loop costs; it does not stop such a program, which can open windows of its own just as well. A
  request beyond the limit is not lost: it
  waits for its turn, merged with those that come meanwhile (the newest launch ids win), and is
  answered when it is shown, well within the start's 5 seconds, or refused if the window closes
  first. An id the window system does nothing with counts as none: an activation token alone on
  X11, a startup id alone on Wayland. The warning about an unusable id and the line "shown for
  another start" follow the same spacing as the line about the request: at most one every 10
  seconds at info or above, the rest at debug.
- **A window that hangs can still be ended** (2026-12-22). `SIGTERM` and `SIGINT` ask the Qt
  thread to close the window, which a hung one never does. A process that is still there 3
  seconds after the first of them did not serve it: the next one gets its default action back and
  is raised again, so it ends the process at once, and whoever waits for it sees that the signal
  did. The window's size is then not written. The signals have a thread of their own and wait for
  the log at most 200 ms, because a Qt thread stuck writing a log line (a terminal stopped with
  Ctrl+S) would otherwise hold them up too. A second signal within the 3 seconds (an impatient
  second Ctrl+C) changes nothing; closing takes some tens of milliseconds, at most about a second
  when the bus does not answer the release of the name.
- **Flatpak** (recorded 2026-12-15, built with the Flatpak package, ROADMAP). Inside the sandbox
  the bus gives the holder's credentials as the sandbox's and `/proc/<pid>/exe` cannot be compared
  with a host file, so the check above cannot prove the holder. There, the second start proves it
  with the app-private runtime folder instead: the window writes a random 32-byte key to
  `$XDG_RUNTIME_DIR/app/io.github.dogusp.MyDrive/` (0600, only this app's sandboxes see that
  folder), and a second start sends a random challenge and accepts the holder only if it answers
  with the challenge's HMAC-SHA-256 under that key, before any launch id is sent.
- **How the launch ids reach the window system** (2026-12-15, decided when single instance was
  built; it closes the open point §16 had). The first thing `main` does, while the process still
  has one thread, is read `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` and remove both from the
  environment, so no thread, child process or later start inherits them and nothing ever sets an
  environment variable while Tokio's threads run. From then on the ids are values:
  The ids are removed only after checking that the process has exactly one thread
  (`/proc/self/task`); otherwise the environment is left as it is and the log says so.
  - **Wayland**: the window binds the compositor's `xdg_activation_v1` itself, on Qt's own
    `wl_display` with a private event queue (generated by `wayland-scanner` from the protocol's
    XML, vendored in `app/cpp/protocols/` and checked against its recorded SHA-256 at every
    build), and calls `activate(token, surface)` with the window's `wl_surface` (from Qt's
    platform native interface): once when the window is first shown, with the token it was
    launched with, and on every `Activate` that brings one. The global is bound for each
    activation and every object is destroyed right after (2026-12-15, the code review): nothing
    is kept that would dangle when Qt reconnects to a restarted compositor
    (`QT_WAYLAND_RECONNECT`); the KDE desktop test restarts KWin under an open window and
    checks that a launcher's start still activates it with its token. Qt's own path
    (`QWaylandWindow::setXdgActivationToken`) is private API that changes between Qt versions;
    `requestActivate()` reads the token only from the environment. Without a token the window
    calls `requestActivate()`, and Qt asks the compositor for a token of its own.
  - **X11**: before the window is first shown, the startup id goes to Qt's xcb plugin through its
    native function `setstartupid` and the launch time (the number after `_TIME` in the id) through
    `setappusertime`/`setapptime`; Qt then ends the launcher's startup sequence when it maps the
    window, as it does for any app it starts. An already open window cannot use `setstartupid`
    (Qt sends the "remove" message only on mapping), so for a later start it raises and activates
    (`_NET_ACTIVE_WINDOW` with Qt's own last user time) and ends the start's sequence itself with
    the standard `remove: ID="…"` message on the root window (the startup-notification
    specification, 20-byte `_NET_STARTUP_INFO` client messages) over Qt's own xcb connection. The
    time in a later start's id is never used (2026-12-15, the security review): it comes from
    another process, and a time from the future would let any start take the focus whenever it
    likes; the window manager's own focus rules decide. Qt 6.8 and later have all of these.
  What it needs to build: Qt Gui's QPA header `qpa/qplatformnativeinterface.h` (Qt's private
  development package), `wayland-scanner` and libwayland-client, libxcb, and a Qt Gui built with
  both Wayland and X11 support (`QT_CONFIG(wayland)`, `QT_CONFIG(xcb)`; the build stops with an
  error otherwise, so no package silently loses one of them). QPA is Qt's semi-private API: it
  may change in any minor release and the code calls its virtual functions, so the binary is
  built for one Qt minor version and the packages pin it (2026-12-15, the code review corrected
  the earlier claim that it was not tied to one version; ARCHITECTURE §9).
  Checked in the desktop tests (GNOME 49 and Plasma's KWin on Wayland, and an X11 session): a
  start from the launcher with a token raises and focuses the minimised window; a start from a
  terminal, without a token, makes GNOME mark the window as ready and KWin bring it forward, each
  by its own focus rules; on X11 the window carries its launch id and the sequence of a later
  start is ended.
- **Wide layout** (760 px and wider): as described per page. **Narrow layout** (below 760 px): the
  folder and storage cards stack; the header's buttons wrap to a row under the title; the safety
  page's two choices stack; the conflict columns stack.
- **Small heights**: every page scrolls as a whole; bottom bars (flow, selective sync) stay pinned
  to the bottom of the pane; the tree card keeps at least `treeMinRows` rows and the page scrolls
  around it; dialogs centre on the whole window, are `min(their width, window − 2×space6)` wide and
  scroll their body while title and buttons stay put.

### 4.2 Regions and the sidebar

```
┌──────────── sidebar 236 ────────────┬──────────────── main pane ─────────────────────┐
│ ACCOUNTS                            │  page (padding 28 / 32)                        │
│ [P] Personal                      ● │                                                │
│     OneDrive · up to date           │                                                │
│ [W] Work                          ● │                                                │
│     OneDrive · syncing 3 files      │                                                │
│ [+ Add account]                     │                                                │
│                                     │                                                │
│ [⚙ Settings              Ctrl+,]   │                         toast (bottom centre)  │
└─────────────────────────────────────┴────────────────────────────────────────────────┘
```

**Sidebar** (`ground`, 1 px `line` on its right edge, padding `space5` top and bottom, `space3`
sides, rows `space1` apart):

- The label "ACCOUNTS" (`label`, `muted`), `space2` below it.
- One row per account (`rowHeight`, padding `space2` × `space3`, `radiusControl`): avatar
  (`avatar`, `radiusControl`, the first letter in `small` 700; `accent` fill with `textOnAccent` when
  selected, else `muted` fill with `surface` text in light and `lineStrong` fill with `text` in
  dark), `space3`, the name (`body` 600, `text`) over the state (`caption`, `muted`), and at the
  right the `statusDot`. Selected row: `selected` fill. Hover: `hoverOverlay`.
- `space2` below the last account: **Add account** (`controlHeight`, dashed 1 px `lineStrong`
  border, `radiusControl`, plus icon `iconSmall`, `small` 600 `textSoft`).
- A spacer, then **Settings** (`controlHeight`, no border, gear icon, `small` 600 `textSoft`, the
  shortcut "Ctrl+," at the right in `caption` `muted`).
- The sidebar is hidden during the first run (no account yet).

**Main pane** (`surface`): one page at a time. Pages: the account page (§5), its sub-pages
(Activity, Conflicts, Choose folders, the safety stop), Settings, and the add-account flow.
Sub-pages show a quiet **Back** button (arrow icon) at the top left and the account's name as a
`caption` above the title.

**Toasts** float at the bottom centre of the main pane (§12.10).

### 4.3 Keyboard, everywhere

| Key | Does |
| --- | --- |
| Tab / Shift+Tab | next / previous control; order: sidebar list → Add account → Settings → page, top to bottom, left to right → toast (last, when one shows) |
| F6 / Shift+F6 | jump between regions: sidebar, page, toast |
| Up / Down in the sidebar | move between accounts; the page follows (navigation list) |
| Ctrl+1 … Ctrl+9 | show account 1–9 |
| Ctrl+, (also Ctrl+Shift+,) | Settings |
| Ctrl+N | Add account |
| Ctrl+O | open the current account's folder in the file manager |
| F5 | check for changes now (current account) |
| Esc, Alt+Left | back to the account page from a sub-page or Settings; cancel a dialog |
| Ctrl+Z | in a focused text field: the field's own undo; elsewhere, while an Undo toast shows: Undo |
| Ctrl+? | the keyboard shortcuts dialog |
| Ctrl+W, Ctrl+Q | close the window (sync carries on) |

Opening a page moves focus to its first control and the page's accessible name (its title) is
announced. Focus is always visible (`focusRing`), including on list rows.

### 4.4 Where GNOME and KDE differ, and what we chose

| Topic | GNOME HIG | KDE HIG | my-drive |
| --- | --- | --- | --- |
| Capitalisation | header case on buttons | title case | sentence case (§2) |
| Dialog buttons | Cancel left, action right | OK, Cancel at right | Cancel left, action right |
| Preferences | separate dialog, applies at once | separate window, often Apply/OK | page in the window, applies at once |
| Preferences shortcut | Ctrl+, | Ctrl+Shift+, | both |
| Menus | primary menu in the header bar | menu bar | none needed |
| Window frame | client-side header bar | server-side title bar | the desktop's own |
| Tray | none | system tray | a shortcut only (§11.2) |
| Sizes | decimal (GB = 10⁹) | binary (GiB) | the provider's, 1024-based labelled GB (§14) |

### 4.5 How the window talks to the daemon

These rules apply to every "What the daemon provides" table below. Names there are indicative;
`crates/ipc` owns the final shapes.

- **Who may call.** The daemon identifies every caller (ARCHITECTURE §4) and refuses the ones it
  cannot place: no pidfd, a sandbox other than our own app, or (natively) another pid namespace,
  such as a CLI run inside toolbox or distrobox, which is told to run on the host. In the Flatpak
  each sandbox has its own pid namespace, so our window and CLI identify themselves once per
  connection by proving they hold the random token the daemon wrote at start to
  `$XDG_RUNTIME_DIR/app/io.github.dogusp.MyDrive/` (a mutual `Hello`/`Prove` handshake that never
  sends the token itself, ARCHITECTURE §4). Of the callers it admits:
  - **own**: our own window and CLI only. This guards against mistakes and against other sandboxed
    apps; it is **not** a wall against the user's own unsandboxed programs, which can run
    `my-drive-cli` like the user can.
  - **any**: any admitted caller.
  - The rule for "own": a call is "own" when it adds, moves or re-points a sync folder; changes a
    sign-in, a client ID or the safety limits; removes or uploads files (including changing what is
    ignored); opens a file in another program; renames an account; stops the daemon; or returns
    remote listings beyond what syncs here (the OneDrive folder tree, safety-stop file lists,
    conflicts and files that can't sync, who changed a file, Microsoft's messages). Everything else
    is "any": the names of files that sync, in status and activity, are the user's own files.
- **What the daemon broadcasts.** Signals and property changes reach every listener on the bus, so
  the caller check cannot cover them. Signals that carry own-only data (`SignInProgress`, and any
  other that carries a remote listing, a Microsoft message or another account's e-mail) are sent
  unicast, only to our own window's and CLI's connections. Own-only properties announce a change
  with an invalidation only, never their values. The broadcast `*Changed(account)` signals carry
  ids only.
- **Bounds, checked in the daemon.** Paths are valid UTF-8 and at most `PATH_MAX` bytes; only a
  leading `~/` is expanded. List calls take `limit` ≤ 500. `page`, `sort` and every choice are
  enums. An `excluded` folder list holds at most 10,000 ids, each checked against the account's
  drive. `grace` is 0…`undoHoldLimit`. Ids handed out (pending changes, check tokens, diagnostic
  previews, sign-ins) are random 128-bit values bound to the bus connection that received them.
- **Pending changes (Undo).** An undoable action is sent with a grace period and returns a change
  id; the daemon applies it when the grace ends, never before. **A grace of 0 applies at once**: the
  CLI sends 0, since a terminal has no toast.
  - `HoldPendingChange(id)` / `ReleasePendingChange(id)`: the window holds the change while the
    toast is hovered or focused, or while a screen reader keeps the toast open. The daemon applies a
    held change at `undoHoldLimit` (60 s) at the latest, whatever the window says.
  - `CommitPendingChange(id)`: a newer toast replaces an older one, and the older change is
    applied at once.
  - `CancelPendingChange(id)`: Undo.
  - Hold, Release, Commit and Cancel are accepted only from the bus connection that created the
    change; any other caller gets "unknown change".
  - A pending change is **cancelled**, never applied, when the window that made it closes (its bus
    connection drops), when the daemon stops, or when its account signs out. Cancelling is the safe
    side: nothing moves. The next time the window opens, the choice is as it was before.
  - Signal `PendingChangeFinished(id, applied | cancelled | failed{reason})`.
- **What the window shows.** `ReportView(account?, page, focused)` (own) tells the daemon which
  account and page the window shows and whether it has focus, so notifications about what the user
  is already looking at are not sent (§11.1). A dropped connection means "no window".
- **No automatic restart.** The window starts the daemon (D-Bus activation) only once, when the
  window itself starts. Every later call is sent with the bus's "no auto-start" flag. When the
  daemon announces `Quitting` (Quit from the tray, the CLI or Settings), the window closes too. When
  the daemon disappears without announcing it, the window shows a full-pane page: title **my-drive
  stopped**, body "The part of my-drive that syncs in the background isn't running, so nothing is
  syncing.", primary **Start again** (the one explicit way to start it from an open window). The
  page watches the bus's `NameOwnerChanged` and leaves by itself when the daemon's name has an owner
  again (for example when systemd restarted it).
- **The connection pages.** Until the first answer, and whenever the daemon cannot be reached, the
  main pane holds one centred status page (§4.2's sidebar is hidden on these pages):

  | Page | Title | Body | Action |
  | --- | --- | --- | --- |
  | Connecting | Connecting to my-drive… | (a spinner) | none |
  | my-drive stopped | my-drive stopped | The part of my-drive that syncs in the background isn't running, so nothing is syncing. | **Start again** (reads "Starting…" while it starts) |
  | my-drive isn't answering | my-drive isn't answering | The part of my-drive that syncs in the background is running but doesn't answer. | **Try again** (asks again, never starts anything; the page leaves by itself on an answer or when the daemon changes) |
  | No session bus | my-drive can't be reached | The window talks to the part of my-drive that syncs over your session's message bus, and the bus can't be reached. | **Try again** |
  | Not our service (2026-12-15) | my-drive can't trust its background service | (A) The program answering in its place isn't the my-drive service installed on this system, so this window sends it nothing: no sign-in, no settings. (B) my-drive couldn't make sure the program answering in its place is the my-drive service installed on this system, so this window sends it nothing: no sign-in, no settings. Which body shows depends on the reason (the owner check, below). | **Try again** (checks the owner again; never starts anything) |

  Under the body, one detail line says why, in plain text, with any text from the bus escaped
  (§14): "It isn't installed for this session, so it can't be started from here.", "It couldn't be
  started: {error}", "It started but stopped again right away.", "It didn't answer in time.",
  "It's running but didn't answer: {error}", "The session bus refused the request: {error}",
  "The connection to the session's message bus closed.", and on the No session bus page the bus's
  own error alone ("Details: {error}"), since the body already says the bus can't be reached.
  **Try again** reconnects and then starts the daemon, like **Start again**: both are explicit
  user actions, so they may start a daemon the user had quit. Text from the bus is cut to 512
  characters before it is escaped, and the version is shown only when it looks like a version
  (letters, digits, `.`, `+`, `-`, at most 64 characters); anything else counts as no answer.
  M0's page "my-drive is running" is gone from M1 on: when the daemon answers, the window shows
  the accounts (§15.2), and both versions are in Settings › About (§9.5).
- **When the accounts can't be loaded** (2026-12-15). `ListAccounts` answers `Failed` when the
  daemon's core could not start (its state folder can't be used, its account file can't be read).
  The window then shows one more page of this kind, never the welcome page: an empty list would
  say "no accounts" and invite adding them again over ones that exist.

  | Page | Title | Body | Action |
  | --- | --- | --- | --- |
  | Accounts couldn't be loaded | my-drive can't load your accounts | Nothing was changed. The part of my-drive that syncs in the background couldn't read its list of accounts, so this window shows none rather than an empty list. | **Try again** (calls `ListAccounts` again; reads "Trying…" while it runs) |

  Under the body, the detail line "Details: {message}" (the daemon's message, cut, escaped and
  isolated as on the other pages) and a quiet **Copy details**, whose text is "my-drive error:
  accounts_unavailable", a line break and the message. The sidebar is hidden. The page leaves by
  itself when the daemon's name changes owner (the window then starts again from Connecting and
  the owner check) and when **Try again** gets the list. A daemon that stops after the failure (the
  M1 daemon exits when its core can't start) shows **my-drive stopped** instead, as any daemon
  that disappears. `ListAccounts` failing with anything else (no answer, a bus error) shows the
  matching page above. Icon `circle-alert` in a `dangerTint` circle.
- **The owner check** (ARCHITECTURE §4, 2026-12-15). Before its first call, and again whenever
  `NameOwnerChanged` names a new owner, the window checks that the owner of the daemon's name is
  our daemon. Until the check passes the Connecting page shows; when it fails, the Not our service
  page above. The page leaves by itself when the name gets an owner that passes.

  **Every failure of the check shows Not our service** (2026-12-15), the bus's own errors and the
  check's internal ones included, never "my-drive isn't answering": the owner was asked nothing,
  so the window cannot say it didn't answer. Only `NotRunning` (nobody owns the name, or its
  process is gone) leads elsewhere, to **my-drive stopped**.

  **Body and detail line per reason** (`OwnerError` in `crates/ipc/src/owner/mod.rs`; 2026-12-15).
  Body A says the check proved the owner is not our service; body B says the check could not be
  made, which is also true of our own daemon on a system the check cannot read. `{path}`,
  `{state}` and `{error}` are text from outside: cut to 512 characters, escaped and wrapped in
  isolates (§14), as for the other detail lines.

  | `OwnerError` | Body | Detail line |
  | --- | --- | --- |
  | `OtherUser`, `NoUnit`, `WrongUnit`, `Transient`, `NoUnitFile`, `UnitGone` | A | It wasn't started by your session's systemd as my-drived.service. |
  | `NotMainProcess` | A | It runs inside my-drived.service but isn't the service's own program. |
  | `UntrustedFile { path }` | A | Its service file isn't one your system installed, or someone other than root can change it: {path}. |
  | (the Flatpak handshake, not built yet) | A | It didn't prove it belongs to my-drive. |
  | `NotActive { state }` | B | my-drived.service isn't running right now (systemd says {state}), so my-drive can't check it. |
  | `NoSystemd` | B | This session has no systemd user manager, so my-drive can't check it. |
  | `SystemdTooOld` | B | Your systemd is older than version 253, so my-drive can't check it. |
  | `ManagerNotVouched` | B | The program answering as your session's systemd isn't the one your system started, so my-drive can't trust its answers. |
  | `NoProcessFd` | B | Your session's message bus can't name the program safely (that needs dbus 1.15.8 or dbus-broker 34, and Linux 6.5), so my-drive can't check it. |
  | `TimedOut` | B | The check didn't finish in time: systemd or the message bus didn't answer. |
  | `SystemBus(error)` | B | my-drive couldn't ask the system's message bus: {error} |
  | `Bus(error)`, `Systemd(error)` | B | my-drive couldn't check it: {error} |
  | `Internal(text)` | B | my-drive couldn't check it: {text} |
  | `OtherBus` | B | my-drive couldn't check it: the check was made on another connection to the message bus. |
  | any reason added later | B | my-drive couldn't check it: {the reason's own text} |

  `NotActive` takes body B: a unit that is stopping or reloading is most often our own daemon on
  its way out, and the page leaves by itself when the name changes owner. `{error}` is the bus's
  or systemd's error as the window already words it for the other pages (its name and message).
  The page's accessible description is the body followed by the detail line.
- **A call the daemon refuses as not ours** (`io.github.dogusp.MyDrive.Error.NotAllowed`, which
  our installed window never gets): a dialog **my-drive's background service refused this** —
  "It accepts this only from the my-drive installed on this system. If you started this window
  another way, start my-drive from your applications menu instead." — with **Close**. Nothing
  else changes.
- **One keyring prompt at a time.** The daemon keeps at most one Secret Service unlock prompt open
  (2026-12-22: and stops waiting for one of its background work as soon as the user signs in, signs
  out or unlocks, so theirs never waits behind it);
  a second request while one is showing waits for it.

## 5. The account page

### 5.1 Layout

From top to bottom, `space6` between blocks (`space3` between the identity line and the header):

0. **Identity line** (2026-12-15): "{email} · {personal account | work or school account}"
   (`caption`, `muted`, plain text, selectable with the mouse so the address can be copied, not a
   tab stop; elided at the end, the full text as tooltip). The sidebar names the account only;
   this line says which Microsoft account it is.
1. **Status header** (one row in the wide layout): the `statusCircle` (the state's tint, §5.2) with
   an `iconStatus` icon in the state's colour; `space4`; the title (`title`, `text`) over the
   detail (`body`, `muted`); then the state's buttons, `space4` apart, secondary first, primary last.
   A state may have no buttons.
2. **A banner**, when something needs a look but sync goes on (§5.3).
3. **Cards** (two equal columns, `space4` apart; stacked in the narrow layout), each `radiusCard`,
   1 px `line`, padding `space4`:
   - **Folder**: label "Folder" (`caption` 600, `muted`); the path (`heading` at 600, `text`,
     middle-elided); "{kept} of {total} folders on this computer · [Choose folders]" (`small`,
     `muted`, the link in `link`).
   - **Storage**: label "Storage"; "{used} of {total} used" (`heading` at 600); a progress bar,
     `space2` below.
   While the account is syncing, a single **Transfers** card replaces both: up to three rows, each
   the file name (`small` 600, `text`) with "{done} of {size}" or "queued" at the right (`small`,
   `muted`) over a progress bar, `space3` between rows; then "and {n} more" (`caption`) when there
   are more. The cards come back when syncing ends.
4. **Recent activity**: heading "Recent activity" (`heading`) with **Show all** (link) at the right;
   then six rows (`rowHeight`, 1 px `divider` on top of each): an icon `chip` (`subtle`,
   `radiusChip`, `iconSmall` `muted` icon by kind), `space3`, the name (`body` 600) over the folder
   (`caption`, `muted`), the action (`small`, `textSoft`, `columnAction` wide), the time
   (`caption`, `muted`, `columnTime`, right-aligned). Actions: Uploaded · Downloaded · Renamed ·
   Moved · Moved to trash · Moved to recycle bin · Conflict · both kept · Removed from this
   computer (in the trash) · Can't sync. A row that has a page (conflict, can't sync) opens it.
   **Show all** opens the Activity page: the same list, all of it, newest first, loaded as it
   scrolls. Empty: "Nothing yet. Changes appear here as they sync."

**An account without a folder** (setup not finished, and every account in M1; 2026-12-15) has no
Folder card, no Transfers card, no banners and no Recent activity: nothing can have synced. Its
Storage card spans both columns. The page is then: identity line, status header, Storage card.

### 5.2 States

| State | Circle / dot | Title | Detail | Buttons (secondary…, primary) |
| --- | --- | --- | --- | --- |
| Up to date | success | Up to date | Checked 2 minutes ago | Pause, **Open folder** |
| Syncing | accent | Syncing | 3 files uploading · 48 MB left | Pause, **Open folder** |
| Paused | muted | Paused | Nothing syncs until you resume. | Open folder, **Resume** |
| Metered | muted | Waiting for an unmetered network | Small changes still sync; large files wait. | Sync anyway, **Open folder** |
| Offline | muted | Offline | Changes will sync when you're back online. | **Open folder** |
| Safety stop | warning | Syncing stopped to keep your files safe | {n} files would be deleted. Nothing was deleted. | Open folder, **Review** |
| OneDrive looks empty | warning | Syncing stopped: OneDrive suddenly looks empty | my-drive deleted nothing on this computer. This often passes; my-drive checks again every few minutes. | Review, **Check again** |
| Signed out | warning | Sign in to keep syncing | Microsoft ended the sign-in for {email}. Your files are safe. | Open folder, **Sign in** |
| Keyring locked | muted | Waiting for your keyring | Unlock it so my-drive can keep syncing. | **Unlock** |
| Folder missing | warning | Your OneDrive folder is missing | {path} isn't there. If it's on a disk that isn't connected, connect it. Nothing was deleted on OneDrive. | Download again, **Locate folder…** |
| Disk full (reworded 2026-12-22, §5.6) | warning | Not enough disk space | Syncing waits: too little is free on the disk with {path}, and my-drive leaves the last of it to other programs. Nothing was deleted. | Choose folders…, **Check again** |
| Setup not finished | muted | Finish setting up | Choose where your files go. | **Continue setup** |
| Password store missing (2026-12-15) | warning | my-drive can't reach your password store | my-drive keeps your sign-in in your system's password store, and none is running. Start it, or log out and back in. | **Try again** |
| Signed out, no folder yet (2026-12-15) | warning | You're signed out | Microsoft ended the sign-in for {email}. Sign in to continue. | **Sign in** |
| Keyring locked, no folder yet (2026-12-15; reworded the same day) | muted | Waiting for your keyring | my-drive keeps your sign-in in your keyring, and it's locked. Unlock it so my-drive can read and save your sign-in. | **Unlock** |
| Signed out, saved sign-in of another account (2026-12-15) | warning | Sign in to keep syncing | The saved sign-in for {email} belongs to a different account, so my-drive stopped using it. Sign in to keep syncing; your files are safe. | Open folder, **Sign in** |
| The same, no folder yet (2026-12-15) | warning | You're signed out | The saved sign-in for {email} belongs to a different account, so my-drive stopped using it. Sign in to continue. | **Sign in** |
| Signed out, sign-in missing from the password store (2026-12-15; `missing`) | warning | my-drive can't find your sign-in | Your password store's default keyring has no sign-in for {email}. If you changed your default keyring, make the old one the default again and try again; otherwise sign in again. | Try again, **Sign in** |
| Signed out, the organisation must approve (2026-12-15; `admin_consent_required`) | warning | Your organisation has to approve my-drive | {Organisation} now lets only approved apps reach work files, so my-drive can't reach the files of {email}. Ask your IT administrator to approve my-drive, then sign in again. | Copy a request for your administrator, **Sign in** |
| Signed out, blocked by policy (2026-12-15; `blocked_by_policy`) | warning | Your organisation blocked the sign-in | A rule of {organisation} no longer lets {email} sign in from this app or this device. Your IT administrator can tell you why, and the details help them; then sign in again. | Copy details, **Sign in** |
| Signed out, permissions withdrawn (2026-12-15; `permissions_not_granted`) | warning | my-drive lost permissions it needs | The sign-in for {email} no longer gives my-drive every permission it needs. Sign in again and accept every permission my-drive asks for. If your organisation decides which permissions apps get, your IT administrator can grant them. | **Sign in** |
| Signed out, own client ID refused (2026-12-15; `client_refused`, the account uses its own client ID) | warning | Microsoft refused your client ID | {email} signs in with a client ID of your own, and Microsoft no longer accepts it: it may have been deleted or changed in the Microsoft Entra admin center. Sign in with my-drive's built-in ID, or change the client ID. | Change client ID…, **Sign in with the built-in ID** |
| Signed out, built-in client ID refused (2026-12-15; `client_refused`, the account uses the built-in ID) | warning | Microsoft refused my-drive's sign-in | Microsoft no longer accepts the sign-in my-drive uses for {email}. Sign in again; if that fails too, use a client ID of your own and report the problem. | Use your own client ID…, **Sign in** |
| Signed out, a reason this window doesn't know (2026-12-15; a newer daemon) | warning | You're signed out | my-drive can't use the sign-in for {email} any more. Sign in to continue. | **Sign in** |
| Password store not answering (2026-12-15) | warning | my-drive can't reach your password store | my-drive keeps your sign-in in your system's password store, and it isn't answering. Try again, or log out and back in. | **Try again** |
| Password store can't encrypt (2026-12-15) | warning | my-drive can't use your password store | The password store running here only takes sign-ins sent unencrypted, which other programs could read on the way, so my-drive won't use it. Switch to one that encrypts them, such as GNOME Keyring, KWallet or KeePassXC. | **Try again** |
| No default keyring (2026-12-15) | warning | my-drive can't find your keyring | Your sign-in for {email} is kept in your password store's default keyring, and none is set. In the app that manages your passwords, make the keyring that holds it the default, then try again. | **Try again** |
| OneDrive replaced (2026-12-15; accounts with a folder only) | warning | Your OneDrive was replaced | {email} now has a different OneDrive from the one {path} syncs with; your organisation may have recreated it. Syncing stopped to keep your files safe. Nothing was deleted. | Open folder, **Sync with the new OneDrive…** |

The circle's fill is the matching tint (`successTint`, `accentTint`, `warningTint`; `subtle` for
muted states).

**Which password store row shows** (2026-12-15), from what the store answered when the daemon
last needed it (`crates/secrets`, ARCHITECTURE §8):

| The store answered | Row |
| --- | --- |
| no Secret Service runs and none can be started (`NoService`) | Password store missing |
| it went away, didn't answer within 25 seconds, refused, broke the protocol, the encrypted session failed, or another bus error (`ServiceVanished`, `TimedOut`, `Refused`, `Protocol`, `Crypto`, `Bus`); the daemon's own bus connection closed (`BusClosed`; the window then usually shows a connection page instead, §4.5) | Password store not answering |
| only unencrypted sessions (`EncryptionUnsupported`) | Password store can't encrypt |
| the keyring, or an item that may be ours, is locked (`Locked`); the store shows no keyring at all (`NoKeyring` with no collection: GNOME Keyring without one, or KeePassXC with its database closed, which looks the same) | Keyring locked (**Unlock** asks the store to unlock, or, with no keyring, to create one: KeePassXC then asks to open its database; a store that creates a new empty keyring has no sign-in in it, and the account then shows as signed out) |
| keyrings exist but none is the default (`NoKeyring` with collections) | No default keyring |

**Try again** on every one of these rows calls `CheckNow`; the daemon also tries again by itself
when a Secret Service appears on the bus or a collection changes.

**Signed out, and why.** Microsoft ending the sign-in (`sign_in_again`: expired, revoked, password
changed, consent withdrawn) and a saved sign-in that names another account when it is renewed
(`account_mismatch`, ARCHITECTURE §5) are the same state, `signed_out`, with the same action; only
the detail differs, so the user is not told Microsoft did something it didn't. The other account's
tokens are never used or stored; signing in again as {email} replaces the saved sign-in.

**The other reasons for "signed out"** (2026-12-15). The daemon sends one `reason` with
`signed_out` (ARCHITECTURE §4, "The interface in M1"); each has its own row above, because each
has its own fix:

| `reason` | Where it comes from | Row |
| --- | --- | --- |
| `ended` | Microsoft's `sign_in_again` at a renewal: expired, revoked, password changed, consent withdrawn | Signed out (with or without a folder) |
| `account_mismatch` | the renewed sign-in names another account | Signed out, saved sign-in of another account |
| `missing` | the password store answers, its default keyring is open, and it holds no sign-in for the account: deleted there (Seahorse, KWalletManager), or kept in a keyring that is no longer the default (my-drive reads only the default keyring, ARCHITECTURE §8). This is the store's answer, not Microsoft's, so the row never names Microsoft | Signed out, sign-in missing |
| `admin_consent_required` | Microsoft, at a renewal: the organisation now requires an administrator to approve the app | Signed out, the organisation must approve |
| `blocked_by_policy` | Microsoft, at a renewal: a Conditional Access or other policy refuses it | Signed out, blocked by policy |
| `permissions_not_granted` | Microsoft, at a renewal: the token no longer carries `Files.ReadWrite.All` or `User.Read` | Signed out, permissions withdrawn |
| `client_refused` | Microsoft, at a renewal: a lasting client error (`invalid_client`, `unauthorized_client`, another 4xx it does not document as temporary) | own client ID refused, or built-in client ID refused, by `AccountDetails`' `builtin_client_id` |
| anything else | a newer daemon | Signed out, a reason this window doesn't know |

- **With a folder** (M3 on), every one of these rows adds "Syncing has stopped; your files are
  safe." to its detail and **Open folder** as the first secondary button, as the first two do.
- **"{Organisation}"** is the organisation's display name the daemon stored with the account's
  identity (Graph's `organization.displayName`); without one the sentence starts "Your
  organisation" and "A rule of your organisation".
- **Copy a request for your administrator** copies the request of §7.3 with this account's client
  ID (built-in or its own) and the admin consent address the daemon built from fixed parts; toast
  "Request copied".
- **Copy details** copies the details text below; toast "Details copied".
- **Try again** (`missing`) calls `CheckNow`: the daemon reads the store again. It also reads it
  again by itself when a keyring is unlocked, created or changed and when a Secret Service appears
  (the same watch as the password store rows), and at start: the reason is never written to the
  account file, so a sign-in that comes back with its keyring clears it.
- **Sign in** opens the Sign in dialog below, with the account's current client ID. **Sign in with
  the built-in ID** opens the same dialog, which calls `SetClientId(account, none)` instead of
  `ReauthenticateAccount`: on success the account signs in with the built-in ID from then on.
  **Change client ID…** and **Use your own client ID…** open the dialog **Use your own client ID**
  of §9.4 for this account.
- **Report a problem** shows on the built-in client ID row only, as a quiet link beside **Show
  details** (§7.3's link): there the fault may be my-drive's own registration.

**Show details on the status header** (2026-12-15). Every row that comes from an error (every
signed-out row, the password store rows, no default keyring, OneDrive replaced) has a quiet **Show
details** expander (§12.16) under the detail line, as the sign-in error pages do (§7.3). Open, it
shows the details as plain, selectable text in a read-only box the width of the title column, at
most 12 lines tall before it scrolls, with a quiet **Copy details** under it. The text is the
daemon's (first line "my-drive error: {code}", then Microsoft's answer or the store's error, as
§7.3); the window adds nothing. When the daemon sends none (a newer reason without details, or an
older daemon), the expander is not shown. The expander is closed whenever the account page opens
or the state changes. The details come from the own-only call `AccountProblem` (§5.4), never from
the broadcast status, because Microsoft's messages are own-only (§4.5). The daemon keeps the
details with the reason in its account file (they hold no secret, §7.3), so they are still there
after a restart; `missing` is not kept (above), and its details are rebuilt at each check.

**Keyring locked, and why** (2026-12-15). "Waiting for your keyring" has two causes the user deals
with the same way: the daemon needs to read the sign-in and the keyring is locked (or the store
shows no keyring at all), or the daemon has a renewed sign-in from Microsoft that it must save and
the keyring is locked (ARCHITECTURE §4, "Background work never prompts"). Work the user did not
start never opens the store's unlock window: the daemon hands the store's prompt back unshown and
waits. **Unlock** (`UnlockKeyring`) is the user's own request, and only then does the store's
window appear; a sign-in or a sign-out that reaches the store releases the waiting work the same
way. While a renewed sign-in waits, the account works from the copy in memory (the storage figure
stays fresh) and the saved one is not lost: it is the one used if my-drive stops before the user
unlocks. One state and one sentence for both, because a second sentence would ask the user to
tell apart two things that need the same click.

**OneDrive replaced** (`drive_replaced`, 2026-12-15). The same person signed in (same user, and
tenant for work or school), but `/me/drive` is another drive: an organisation that deleted and
recreated the user's OneDrive. The daemon finds it on every start before any sync, on `CheckNow`
and when a sign-in renews the account (ARCHITECTURE §5).
- **An account with a folder** stops syncing, deletes nothing, and shows the row above; the sidebar
  reads "Needs attention". The daemon keeps checking: if the organisation restores the old OneDrive
  (the stored drive comes back), the state clears by itself and syncing resumes.
- **An account without a folder** (setup not finished, every account in M1) takes the new drive
  without asking: the daemon records the new drive in the account's identity and checks the
  storage again; nothing shows but the new figures. Nothing has synced, so nothing can be confused.
- **When it is found by the Sign in dialog** (§5.2's dialog, or the client ID dialog of §9.4), the
  sign-in was the same person, so its tokens are stored; the dialog closes without the "Signed in"
  toast, and the account page shows this state with focus on **Sync with the new OneDrive…**.
- **Adding an account** that is already added, with a new drive, shows "Already added" (§7.3) as
  always; the existing account's own check finds the new drive.

**Sync with the new OneDrive…** opens a dialog (`dialogWidth`) titled **Sync with the new
OneDrive?** — "my-drive will treat {path} as a new folder and merge it with the new OneDrive:
nothing is deleted on either side, and files that differ are both kept. The {n} files in it will
be uploaded to the new OneDrive. Folders you chose not to sync were on the old OneDrive, so every
folder syncs." (the upload sentence only when the folder holds files; the last sentence only when
folders were excluded) — **Cancel** (focused), **Sync with the new OneDrive**. The figures come
from `PrepareAdoptDrive`, whose token names the new drive; if the drive changed again before the
answer (restored, or replaced once more), the choice is refused, the dialog closes and the page
shows the current state. On success the account starts its first sync with the new drive (a fresh
base, ARCHITECTURE §6); toast "Syncing with the new OneDrive".

The circle and icon of the new rows: Signed out (both), saved sign-in of another account (both)
and a reason this window doesn't know `warningTint`, `log-in`; sign-in missing, the password store
rows and No default keyring `warningTint`, `key-round`; the organisation must approve, blocked by
policy, permissions withdrawn and both client ID rows `warningTint`, `shield-alert` (as their
sign-in error pages, §15.1); OneDrive replaced `warningTint`, `cloud-exclamation-point`.

**Which state shows** (2026-12-15) when several hold: the password store rows (missing, not
answering, can't encrypt, no default keyring), then keyring locked, then signed out, then OneDrive
replaced, before every other state but the two safety stops (Safety stop, OneDrive looks empty),
which stay on screen until the user answers them: without the sign-in nothing else can be checked,
without the right drive nothing may sync, but a stop that says what was not deleted is never
hidden. **Try again** on the password store rows calls `CheckNow` (above). The rows "no folder
yet" replace "Signed out" and "Keyring locked" for an account without a folder, whose wording would
otherwise promise syncing and offer a folder that does not exist. Every signed-out row, whatever
its reason (2026-12-15), stands at the "signed out" level of this order; the daemon sends one
reason at a time, and `missing` only once the store answered with its default keyring open, so it
never hides a password store row or "Keyring locked".

Icons (Lucide, 2026-12-15, for the states M1 shows): `cloud` (not syncing yet, setup not
finished), `log-in` (signed out), `key-round` (keyring locked, password store missing, sign-in
missing), `shield-alert` (the organisation's and the client ID's signed-out rows).

**Sidebar state line** (`caption`, `muted`, never coloured): "OneDrive · up to date",
"OneDrive · syncing 3 files", "OneDrive · paused", "OneDrive · waiting for network",
"OneDrive · offline", "Needs attention" (safety stop, OneDrive looks empty, signed out, folder
missing, disk full, every password store row, no default keyring, OneDrive replaced), "OneDrive ·
waiting for keyring", "Setup not finished". The dot takes the state's colour from the table. The row's accessible name is "{name},
{provider}, {state}".

**Sign in** opens a dialog (`dialogWidthWide`) titled **Sign in to {account}** with the Waiting,
keyring and error states of §7.3, plus one more: if Microsoft returns a different account, the
dialog shows **That's a different account** — "You signed in as {other}. Sign in as {email} to
continue." — with **Try again**; the stored sign-in stays as it was and the other account's tokens
are discarded without being stored. On success the dialog closes and syncing resumes; toast
"Signed in". The same word, **Sign in**, is used on the account page, in this dialog and in the
notification (§11.1).

The dialog (2026-12-15) starts the sign-in as it opens, in its Waiting state: pressing **Sign in**
was the decision, so there is no second button to press. It uses the account's own client ID
(built-in or its own; changed only in Settings › Accounts, §9.4) and has no Advanced section.
**Cancel** (left; Esc) stops the attempt and closes the dialog; the error states have **Cancel**
and their own action. Closing the window while the dialog waits cancels the attempt too (the
sign-in id belongs to the window's connection). On success the account's storage is checked again
at once. If the window is not the active window when the sign-in succeeds, it asks for the
desktop's attention (`QWindow::alert`), as after adding an account (§7.3).

**Already signing in or out elsewhere** (2026-12-15). When `ReauthenticateAccount` or `SetClientId`
answers `Busy` (the account is signing in, or being signed out, from another my-drive window or
the command line), the dialog shows, in the layout of §7.3's errors with a `subtle` circle and
`log-in`: title **{account} is busy**, body "Another my-drive window or the command line is
signing in to this account or signing out of it. Finish or cancel it there, then try again.",
**Cancel**, **Try again** (primary), and **Show details** with "my-drive error: busy" and the
daemon's message. If the account was signed out meanwhile it leaves the sidebar and the dialog
closes with it (§15.2).

**Locate folder…** opens the desktop's folder chooser; the daemon checks the folder with the rules
of §7.4 and returns a check token bound to the folder's identity, then:
- the folder has the stored identity (file system id, inode, birth time): syncing resumes there;
  toast "Found {path}. Syncing again.";
- it is another folder: a dialog **Use this folder instead?** — "This isn't the folder my-drive
  synced before. my-drive will treat it as a new folder and merge it with OneDrive: nothing on
  OneDrive is deleted, and files that differ are both kept. Files deleted since the last sync may
  come back. The {n} files in it will be uploaded to OneDrive." (the last sentence only when it holds
  files; the one before it since 2026-12-22, §5.6) — **Cancel**, **Use this folder**. The
  daemon repeats every check when **Use this folder** sends the token back.

**Download again** opens a dialog **Download again into {path}?** — "my-drive creates this folder
again and downloads your chosen folders into it. If this folder is on a disk that isn't connected,
connect it instead." — **Cancel** (focused), **Download again**. The path is checked with the rules
of §7.4 first; the folder starts from an empty record of what was synced, so nothing is deleted on
OneDrive.

**Review** on "OneDrive looks empty" opens the remote-side safety stop (§6), where **Check again**
is the recommended action.

### 5.3 Banners

- Conflicts (info): "2 files changed in two places. Both copies were kept." · **Review**
- Files that can't sync (warning): "3 files can't sync." · **Review**. Only what is "To fix" counts
  (2026-12-22, §10.6).
- OneDrive full (warning, 2026-12-22, M4): "Your OneDrive is full, so {n} files wait to be uploaded.
  They're safe on this computer, and downloads go on. Free up space on OneDrive (its recycle bin
  counts too) or get more storage from Microsoft." · **Check again**. It leaves when the uploads go
  on. The files are not listed one by one.
- No usable trash (warning, 2026-12-22, M3): "my-drive can't use the trash on this disk, so {n}
  changes from OneDrive that would replace or remove files here are waiting. New files still
  arrive." · **Check again**, with **Show details**. Nothing is replaced or removed until the trash
  works.
- Little space (warning, 2026-12-22, M3; under 10 % of the disk or 2 GB free, as §8.4, and still
  syncing): "Only {free} is left on this disk." and, from 100 MB, "{size} is in the trash from
  my-drive; emptying the trash frees it." · **Check again**
- Live Photos (info, 2026-12-22, M3; news, see below): "OneDrive sent only the still picture of {n}
  Live Photos. The moving part is only on OneDrive, so don't delete them there if you want to keep
  it." · **Got it**
- Watch limit (info; M4): "my-drive looks for changes in this folder every 5 minutes instead of at
  once, because your system's limit on watched folders is reached. Nothing is missed, it only takes
  longer. To raise the limit, run:" (reworded 2026-12-22) then the command the daemon built in a
  read-only field, · **Copy**. The banner leaves by itself once the limit was raised. When
  following changes fails for another reason and a new try fails too, the banner is "my-drive looks
  for changes in this folder every 5 minutes, because it couldn't follow them as they happen." with
  **Show details**. The daemon names the limit that was reached
  (`fs.inotify.max_user_watches`, `fs.inotify.max_user_instances`, or both), each with an integer
  above the current value, in one command that writes one file with both lines (for a limit that
  was not reached, the larger of its current value and the one already in the file, so an earlier
  setting is never lost):
  `printf 'fs.inotify.max_user_watches=<integer>\nfs.inotify.max_user_instances=<integer>\n' | sudo tee /etc/sysctl.d/90-my-drive.conf && sudo sysctl --system`

**Which banners show** (2026-12-22). At most two, in this order: OneDrive full, no usable trash,
little space, files that can't sync, conflicts, watch limit, news. When there are more, the rest
follow as links in one line under them (`small`): "Also: 2 files changed in two places". A banner
that is **news** (Live Photos) has **Got it**, which the daemon remembers for the account; it comes
back only when more such files arrive. Every other banner stays while its cause does (§12.11).

### 5.4 What the daemon provides

| Kind | Name | Caller | Carries |
| --- | --- | --- | --- |
| property | `AccountStatus(account)` | any | `{state, detail_values, last_checked, transfers: [{name, done, size, queued}], more_transfers}`; with 2026-12-15's rows, `state` adds `no_default_keyring` and `drive_replaced`, `signed_out` carries `reason: ended\|account_mismatch\|missing\|admin_consent_required\|blocked_by_policy\|permissions_not_granted\|client_refused` (the last five added later that day), and `secret_store_missing` carries `reason: not_running\|not_answering\|no_encryption` (§5.2); the window reads an unknown reason as §5.2's "a reason this window doesn't know" |
| method | `AccountProblem(account)` (2026-12-15) | own | for the status header's **Show details** and the signed-out rows' buttons (§5.2): `{details?, organisation?, admin_consent_address?}`; `details` the text of §7.3 (first line "my-drive error: {code}") for every state that comes from an error, kept with the reason across restarts; `organisation` the stored display name (work or school accounts); `admin_consent_address` for `admin_consent_required` only, built from fixed parts (§7.3). Own-only: it carries Microsoft's messages (§4.5) |
| property | `AccountStorage(account)` | any | `{used?, total?, level: normal\|nearly_full\|full\|over\|no_limit, updated_at?, checking, last_error?: offline\|throttled\|provider\|needs_sign_in\|keyring_locked\|no_secret_store\|no_default_keyring\|drive_replaced}` (§5.5); `used` and `total` in bytes, `updated_at` the time of the last successful check; absent `used` means never checked |
| method | `Pause(account)`, `Resume(account)` | any | |
| method | `SyncAnyway(account)` | any | lets large transfers run on the metered network until the queue is empty |
| method | `CheckNow(account)` | any | F5, "Check again" and the storage card's "Try again": checks the sign-in and the storage too; ignored while a check runs and within 30 seconds of the last one |
| method | `UnlockKeyring()` | any | asks the Secret Service to unlock (its own prompt shows; one prompt at a time), or, when it shows no keyring at all, to create the default one (2026-12-15); never dismisses the prompt (§7.3); once it is unlocked, the work that waited without prompting (a renewed sign-in to save, sign-ins queued for deletion) goes on (2026-12-15, §5.2) |
| method | `ReauthenticateAccount(account)` | own | starts a sign-in as in §7.8; `Failed{DifferentAccount{other_email}}` when the canonical identity (Graph `/me` id, plus the tenant id for work or school, plus the `/me/drive` id and drive type) differs from the stored one; the other account's tokens are discarded, never stored. The same person with another drive (2026-12-15) is `Succeeded`: the tokens are stored and the account takes the `drive_replaced` state, or, without a folder, the new drive (§5.2). `Busy` (2026-12-15) when the account is signing in or being signed out already (§5.2, "Already signing in or out elsewhere") |
| method | `LocateSyncRoot(account, path)` | own | `SameFolder` (resumes), `OtherFolder{file_count, check_token}`, or `Refused{reason}` |
| method | `UseSyncRoot(account, check_token)` | own | after the dialog; the daemon repeats every check against the token's folder identity |
| method | `DownloadAgain(account)` | own | re-checks the path, recreates it (0700), starts from an empty base |
| method | `PrepareAdoptDrive(account)` (2026-12-15) | own | for **Sync with the new OneDrive…**: `{file_count, excluded_folders, drive_token}`, the token naming the new drive and bound to the connection; `NotReplaced` when the account is not in that state |
| method | `AdoptReplacedDrive(account, drive_token)` (2026-12-15) | own | checks the drive again; `Ok` (the new drive is recorded, the exclusions dropped, a fresh base merged as ARCHITECTURE §6), `Changed` (the drive is no longer the one the token names; nothing done) |
| method | `Activity(account, offset, limit ≤ 500)` | any | `[{kind, name, folder, time, page?}]`; signal `ActivityAdded(account)` |
| method | `WatchLimitCommand()` | any | the command of §5.3, integers filled in by the daemon |
| method | `OpenSyncRoot(account, activation_token)` | any | opens the folder through the OpenURI portal's `OpenFile` with the folder's fd; where the portal can't, `org.freedesktop.FileManager1` (2026-12-22, as `crates/desktop` does it; before, `xdg-open`); the result as §5.8 |
| signal | `AccountChanged(account)` | | ids only; status, storage or details of that account changed |

### 5.5 The Storage card (2026-12-15)

What OneDrive reports for the account's drive (`quota` of `/me/drive`), refreshed by the daemon
when it starts, every 30 minutes, when the window starts showing the account (`ReportView`, §4.5)
and its figure is older than 5 minutes, after a sign-in, and on `CheckNow`. Microsoft's
`Retry-After` is obeyed.

**Layout**, top to bottom, `space2` apart: the label "Storage" (`caption` 600, `muted`); the
figure (`heading` at 600, tabular figures); the progress bar (§12.9) for the share used; the state
line, when there is one (`small`, `text`, with an `iconSmall` icon in the state's colour); the
freshness line, when there is one (`caption`, `muted`, with a quiet **Try again** at its right when
the cause is one a retry can fix).

**Levels** (decided by the daemon from Microsoft's `quota.state` and the figures; the window only
draws them):

| Level | When | Figure | Bar | State line |
| --- | --- | --- | --- | --- |
| Normal | under 90 % used | {used} of {total} used | `accent` | none |
| Almost full | 90 % or more used, or Microsoft says `nearing` or `critical` | {used} of {total} used | `warning` | `triangle-alert`: "Your OneDrive is almost full: {free} left." |
| Full | nothing left and not over, or Microsoft says `exceeded` while used is at most the total | {used} of {total} used | `danger`, full | `circle-alert`: "Your OneDrive is full. Free up space or get more storage from Microsoft to add files to it." |
| Over the limit | used is more than the total (after a smaller plan, for example) | {used} of {total} used | `danger`, full | `circle-alert`: "Your OneDrive is {over} over its limit. Free up space or get more storage from Microsoft to add files to it." |
| No limit reported | Microsoft gives no total, or 0 | {used} used | none | none; caption "Microsoft doesn't report a storage limit for this account." |

`{free}` is total minus used; `{over}` is used minus total. Sizes follow §14: used and `{free}`
are rounded down, the total to the nearest, `{over}` up, so "used" never reads as full before it
is, free space is never promised, and the amount to free up is never understated. No percentage is
written: the bar shows it, and OneDrive's own figure is the size.

**Not known yet, or not fresh:**

| Case | What shows |
| --- | --- |
| Never checked, checking | "Checking storage…" (`body`, `muted`) with a `spinnerSmall`, no bar |
| Never checked, the check failed | "Couldn't check your storage." (`body`, `text`), then the freshness line without its first sentence |
| Checked, the last check succeeded | the figure; no freshness line |
| Checked, the last check failed or cannot run | the last figure, and the freshness line "Last updated {when}. {reason}" |

Reasons (`last_error`): `offline` "You're offline." · `provider` "Microsoft didn't answer." ·
`throttled` "Microsoft asked my-drive to wait; it tries again by itself." · `needs_sign_in`,
`keyring_locked`, `no_secret_store`, and from 2026-12-15 `no_default_keyring` and
`drive_replaced` (the figure stays the old drive's until the user chooses): no reason (the status
header says it and offers the action), so the line is "Last updated {when}." alone. **Try again** shows for `offline` and `provider` only,
calls `CheckNow`, and reads "Checking…" (disabled) while `checking` is true. A routine refresh with
a figure on screen changes nothing visible until it ends.

`{when}` (§14): "just now" (under a minute), "{n} minutes ago", "{n} hours ago" (under a day),
"yesterday at {time}", then "on {d MMM} at {time}" ("on 12 Dec at 10:24"), with the year when it
is not this year. It is refreshed every minute while shown.

**Accessibility.** The card is a group named "Storage". The bar has the role `ProgressBar`,
accessible name "Storage used", value text "{percent} percent" (rounded down; "less than 1
percent" above 0 and under 1; "full" for Full; "over the limit" for Over the limit), and the
figure and state line as its description. Changes of the figure are not announced; a change of
level to Almost full, Full or Over the limit is announced politely once.

The same figure, bar and lines appear in the Storage row of Settings › Accounts (§9.4), with the
figure in `body` 600.

### 5.6 The other states of a syncing account (2026-12-22)

Rows like those of §5.2, for an account with a folder. Codes are the daemon's (§17.4). Every one of
them leaves by itself when its cause does; **Check again** calls `CheckNow` and reads "Checking…"
while it runs. "Details" means **Show details** (§5.2).

**The folder on this computer** (`folder_problem` with a reason; `RootProblem` in `crates/local`,
`RootLost` in `crates/watch`). In all of them my-drive has deleted nothing, here or on OneDrive.

| Reason | Circle, icon | Title | Detail | Buttons |
| --- | --- | --- | --- | --- |
| `missing` | `warningTint`, `folder-x` | Your OneDrive folder is missing | {path} isn't there. If it's on a disk that isn't connected, connect it. Nothing was deleted on OneDrive. | Download again, **Locate folder…** (§5.2) |
| `disk_not_connected` (the folder's disk is known not to be there) | `subtle`, `hard-drive` | The disk with your OneDrive folder isn't connected | Syncing goes on by itself when you connect it. Nothing was deleted on OneDrive. | Locate folder…, **Check again** |
| `replaced` (also a marker of another folder, a link or a file in its place, or an unsuitable file system) | `warningTint`, `folder-x` | Another folder is in its place | What is at {path} isn't the folder my-drive synced. A disk may not be connected, or the folder may come from a backup. Nothing was changed in it or on OneDrive. | Use this folder…, **Locate folder…** |
| `other_time` (`Older`, `Newer`) | `warningTint`, `folder-x` | Your folder and my-drive's record don't match | {path} and what my-drive remembers of it are from different times, as after restoring a backup. Syncing stopped so that nothing is deleted by mistake. | Locate folder…, **Use this folder…** |
| `emptied` (the same folder, without its marker and without files) | `warningTint`, `folder-x` | Your OneDrive folder is empty | Everything in {path} is gone, so syncing stopped. my-drive deleted nothing on OneDrive. | Open folder, **Download again** |
| `unmarked` (the same folder, with files, without its marker) | `warningTint`, `folder-x` | Is this still your OneDrive folder? | The file my-drive knows {path} by, .my-drive-root, was deleted. If this is the folder you have been syncing, go on with it. Nothing was changed. | Locate folder…, **Go on with this folder** |
| `others_can_write` | `warningTint`, `shield-alert` | Other people can change your OneDrive folder | Other users of this computer can write to {path}, and what they put there would be uploaded as yours. In your file manager, open the folder's properties and let only you change it. | Open folder, **Check again** |
| `unreadable` | `warningTint`, `folder-x` | my-drive can't open your OneDrive folder | {You don't have permission to open {path}. \| The system reported an error when my-drive opened {path}.} Syncing waits, and nothing was deleted. | **Check again**; details |
| `read_only` | `warningTint`, `hard-drive` | Your OneDrive folder can't be changed | The disk with {path} is read-only at the moment; Linux does that after a disk error, for example. Syncing waits. | Open folder, **Check again** |

- **Use this folder…** opens §5.2's dialog **Use this folder instead?** for the folder at {path};
  its body gains, for every way into it, "Files deleted since the last sync may come back." (a merge
  can't know what was deleted). **Locate folder…** and **Download again** are §5.2's.
- **Download again** on `emptied` has its own body: "my-drive downloads your files into {path}
  again. If you also want them gone from OneDrive, delete them on OneDrive's website." The files are
  downloaded into the folder that is there; it is not created again.
- **Go on with this folder** marks the folder again (`mark_again`), without a dialog: what was
  deleted in it since then is an ordinary change, and the safety limits (§6) apply.
- A folder on a disk that isn't connected is never offered "Download again": it would fill the
  empty folder the disk belongs on.

**Space and trash**

| State | Circle, icon | Title | Detail | Buttons |
| --- | --- | --- | --- | --- |
| `disk_full` (`NoSpace`) | `warningTint`, `hard-drive` | Not enough disk space | Syncing waits: too little is free on the disk with {path}, and my-drive leaves the last of it to other programs. Nothing was deleted. When my-drive has put 100 MB or more in the trash of this disk, also: "{size} is in the trash from my-drive; emptying the trash frees it." | Choose folders… (from M5; before, Open folder), **Check again** |

It goes on by itself within a minute of space being there. No usable trash is a banner (§5.3), not a
state: everything else goes on.

**OneDrive and my-drive's record of it** (`TreeProblem` and `TreeNotice` of `FolderTreeStatus`)

| Problem | Circle, icon | Title | Detail | Buttons |
| --- | --- | --- | --- | --- |
| `changes_unreadable` | `subtle`, `clock` | Waiting to check OneDrive again | my-drive couldn't read Microsoft's list of changes to its end several times, so it waits before it asks again, at {time}. Your files stay as they are; changes sync after that. | Open folder, **Check now** |
| `listed_too_often` | `subtle`, `clock` | Waiting to check OneDrive again | OneDrive kept asking my-drive to list all your files from the start, so it waits before it does, until {time}. Your files stay as they are; changes sync after that. | Open folder, **Check now** |
| `throttled`, when the wait is over a minute | `subtle`, `clock` | Waiting for Microsoft | Microsoft asked my-drive to slow down. Syncing goes on by itself at {time}. | **Open folder** |
| `provider`, after 10 minutes | `subtle`, `cloud-off` | Waiting for Microsoft | Microsoft keeps answering with an error. my-drive tries again by itself; your files stay as they are. | Open folder, **Check again**; details |
| `drive_not_found` | `warningTint`, `cloud-exclamation-point` | Microsoft can't find your OneDrive | Microsoft says the OneDrive of {email} isn't there. That can pass; if it doesn't, {it may have been closed \| your organisation may have removed it}. my-drive deleted nothing on this computer and keeps checking. | Open folder, **Check again**; details |
| `database` | `warningTint`, `triangle-alert` | my-drive can't use its record of your files | It is a file on this computer; the disk may be full, or its folder not writable. Nothing syncs until my-drive can use it, and your files stay as they are. | Open folder, **Try again**; details |
| `database_newer` | `warningTint`, `triangle-alert` | This account needs a newer my-drive | A newer version of my-drive has synced it, and this one can't read what it left. Update my-drive to go on. Nothing was changed. | **Open folder** |
| a problem the window doesn't know | `warningTint`, `triangle-alert` | Syncing is waiting | my-drive ran into a problem it can't describe here. Your files stay as they are. | Open folder, **Check again**; details |

- `offline` is §5.2's Offline; `needs_sign_in` and the password store's are §5.2's rows.
- "{time}" is §7.3's ("10:24", "tomorrow at 10:24"), from `retry_at`; without one, "in a few hours"
  for the first two and "in a few minutes" for `throttled`.
- **Check now** ends a rest, at most once in 5 minutes. When it changes nothing within 3 seconds the
  toast says "my-drive checked a few minutes ago. It checks again at {time}."

**Setting up again** (`setup_again`, when `notice` is there and the account had a folder). Circle
`warningTint`, icon `folder`. Title **Check your folders to go on**. The detail begins by `notice`,
then "Your files here and on OneDrive were not touched. Check your folder and which folders you want,
and syncing goes on.":

| `notice` | First sentence |
| --- | --- |
| `replaced` | my-drive's record of this account couldn't be read, so it was set aside and a new one was started. |
| `lost`, or one the window doesn't know | my-drive's record of this account was gone, so a new one was started. |
| `exchanged` | my-drive's record of this account was replaced by another, such as an old copy from a backup. |

Button **Continue setup**: the Folder step (§7.4) with the folder of before proposed when the daemon
knows it, whose merge line says what will happen, then (from M5) Choose folders (§8). There the
folders that are not on this computer start unchecked, with the line "Folders that aren't on this
computer are unchecked. Check the ones you want." when the daemon can tell which. Finishing the
steps dismisses the notice. Nothing syncs before that. An account that had no folder shows nothing
of a notice; the window dismisses it.

**Which state shows**, after §5.2's order (safety stops, password store, keyring, signed out,
OneDrive replaced): `database_newer`, `database`, setting up again, the folder on this computer, disk
space, `drive_not_found`, Paused, Offline, the two rests, `throttled`, Metered, `provider`, Getting
ready, Syncing, Up to date.

**Sidebar.** "Needs attention" with the `warning` dot for every row with `warningTint`; "Disk not
connected", "Waiting to check again" and "Waiting for Microsoft" with the `muted` dot; "Getting ready"
and "Syncing 3 files" with `accent`. When the account is up to date but files need fixing (§10.6),
"3 files can't sync" with the `warning` dot: a green dot would hide that a file never arrives. While
OneDrive is the only provider the line has no "OneDrive · " (§15.11).

### 5.7 What syncing looks like (2026-12-22)

| Phase | Circle, icon | Title | Detail |
| --- | --- | --- | --- |
| The first listing isn't complete (`complete` false) | `accentTint`, spinner | Getting ready | Listing what's in your OneDrive. A large one can take a few minutes. |
| Looking through or comparing the local files, over 3 seconds, nothing transferring | `accentTint`, spinner | Getting ready | Looking through the files in your folder. |
| Transfers run or wait | `accentTint`, `refresh-cw` | Syncing | see below |
| Only renames, moves, new folders or removals | `accentTint`, `refresh-cw` | Syncing | Applying {n} changes |
| Nothing to do | `successTint`, `cloud-check` | Up to date | Checked 2 minutes ago |

- **The detail while transferring**: "{n} files downloading · {size} left", "{n} files uploading ·
  {size} left", or "{n} downloading, {m} uploading · {size} left". {n} counts running and queued
  files. In "{size} left" sizes are rounded up (§14's "over"), so it never reads 0 before the end.
- **Waiting files** add nothing to the title. With only those left the state is Up to date and the
  detail reads "Checked 2 minutes ago · 2 files wait"; "2 files wait" is a link to their group
  (§10.6).
- **Calm changes.** Syncing shows once it has lasted 1 second and stays at least 1 second. The
  Transfers card replaces the two cards once syncing has lasted 3 seconds, and the cards come back 1
  second after it ended. Figures change at most twice a second. If the focus was in a card that
  leaves, it goes to the header's primary button.
- **The Transfers card** (§5.1) lists running files first (uploads and downloads as they started),
  then queued ones. Its rows are not focusable; the card's accessible name is "Transfers", each bar's
  "{name}, {percent} percent". Progress is not announced; the state's title is, once (polite), when
  it changes, but not a change between Syncing and Up to date that happened by itself.
- **Before the first sync ends** the Folder card's second line reads "{done} of {total} files are on
  this computer" while the total is known.
- **Activity** (§5.1): ten or more files of one kind, in one folder, in one sync make one row, "{n}
  files" over the folder, with the action. Its page lists the same rows. New action names: "Kept as a
  second copy" (an edit of a file OneDrive sends differently, §10.6), "Folder added".

### 5.8 When a folder or file can't be shown (2026-12-22)

**Open folder**, Ctrl+O and every **Show in folder** say nothing when they work. The button is busy
until the desktop answered, at most 2 seconds, then free again. When it fails (`NotShown` in
`crates/desktop`), a toast without Undo:

| Result | Toast |
| --- | --- |
| `Gone`, `NotAFolder` | {name} isn't there any more. |
| `Unreadable` | You don't have permission to open {name}. |
| `PortalTimedOut` | Your desktop hasn't opened the folder yet. If nothing appears, try again. |
| `Failed` | my-drive couldn't open a file manager. The folder is {path}. · **Copy path** |
| `Cancelled` | none: the user closed the desktop's own question |

For the account's own folder `Gone` shows no toast: the daemon checks the folder and the page shows
§5.6's state.

## 6. The safety stop

A sub-page of the account, opened from **Review** or the notification. Layout, top to bottom,
`space5` between blocks:

1. **Header**: the `statusCircle` in `warningTint` with a shield icon in `warning`; `space4`; the
   title **Syncing stopped to keep your files safe** (`title`) and a paragraph (`body`, `textSoft`,
   `paragraphWidth`): "{n} files disappeared on this computer, most of them from **{folder}**. That
   is {percent} of the files in your OneDrive folder, far more than usual, so my-drive deleted
   nothing on OneDrive and is waiting for you."
2. **Two choice cards** side by side (`space4` apart; stacked in the narrow layout), padding
   `space4`, `space2` between their lines:
   - **Bring them back** (recommended: `successTint` fill, `successLine` border): `heading`, then
     "Download the {n} files from OneDrive into this folder again. Choose this if you did not mean
     to delete them, or a disk was not mounted." (`small`, `textSoft`), then primary **Restore {n}
     files**.
   - **Delete them on OneDrive too** (plain card): "They go to the OneDrive recycle bin, where they
     stay for up to 30 days. Choose this if you removed them on purpose." then secondary **Move to
     recycle bin**. For work and school accounts the sentence uses the number of days the daemon
     reports, or "where your organisation keeps them for a while" when it reports none.
3. **File list card** (`radiusCard`, 1 px `line`, no padding): a `subtle` header band
   (`tableHeaderHeight` + `space2`, padding `space4` sides) with "Files that would be deleted"
   (`small` 700) and the link **Review all {n}** at the right; then as many `rowHeightCompact` rows
   as fit (at least four): name (`small`, `text`), folder (`small`, `muted`, `columnFolder`), size
   (`small`, `muted`, `columnSize`, right-aligned). **Review all** opens the full list on its own
   page, sortable by name, folder and size.
4. **Footnote** (`caption`, `muted`), with the live values: "my-drive stops when one sync would
   delete more than {percent}% of the files in your OneDrive folder or more than {files} files.
   Change it in [Settings › Sync] (opens the Safety section). Esc closes, nothing changes."

**The remote-side variant** (files disappeared on OneDrive): paragraph "{n} files disappeared from
OneDrive, most of them from **{folder}**. That is {percent} of the files in your OneDrive folder,
far more than usual, so my-drive deleted nothing on this computer and is waiting for you.";
**Bring them back** — "Upload the {n} files from this computer to OneDrive again. Choose this if
they were deleted by mistake or on another device." — **Upload {n} files**; **Delete them here
too** — "They go to the trash on this computer. Choose this if you removed them on purpose." —
**Move to trash**.

**OneDrive suddenly looks empty** (reason `looks_empty`): title **Syncing stopped: OneDrive
suddenly looks empty**; paragraph "OneDrive answered as if your files were gone. That is usually a
passing fault at Microsoft's end, so my-drive deleted nothing on this computer and checks again
every few minutes." Instead of the two cards: primary **Check again** (recommended, focused) and,
below it, a plain card **Upload them again** — "Only if you know your OneDrive was emptied. The
{n} files on this computer are uploaded to OneDrive again." — secondary **Upload {n} files**.
Deleting the local copies is not offered (the daemon refuses `ApplyDeletions` for this reason).
Footnote: "my-drive always stops when OneDrive suddenly looks empty. Esc closes, nothing changes."

**The approval covers only what is listed.** The stop's set of files is frozen when the stop is
raised; deletions that arrive later wait for the next sync cycle and are checked against the
limits again, so a deletion still in progress cannot keep changing the page. The stop carries a
`stop_id` that changes only when that frozen set or the limits change. If it changed between
showing and choosing, the choice is refused, the page reloads and shows the line "The list
changed. Look at it again." above the cards; nothing is applied.

Focus starts on the recommended button; Esc goes back to the account page with nothing changed; the
page stays reachable from the header's **Review** until the user picks one. The choice is applied
at once (no Undo toast: both choices are themselves reversible, from the trash or the recycle bin)
and the account page shows the result.

**More cases** (2026-12-22):
- **Before the page can ask.** my-drive raises a stop only for files it is sure about; while it
  still asks OneDrive about some of them nothing is deleted, and the account page reads Syncing with
  the detail "Checking with OneDrive whether {n} files were really deleted".
- **Both sides at once.** The page shows the stop of this computer first and the other after it was
  answered, with the line "One more to look at." above the header. Nothing syncs until both are.
- **While the choice is applied** both buttons are disabled and the chosen one is busy; when the
  daemon can't be asked, the line "Nothing was changed. Try again." shows above the cards.
- **While my-drive only downloads (M3 only)** there is only the remote-side variant, and nothing can
  be uploaded. **Keep them here** (recommended) — "The {n} files stay on this computer and no longer
  sync. Choose this if they were deleted by mistake or on another device." — **Keep {n} files**;
  **Delete them here too** as above. "OneDrive suddenly looks empty" has **Check again** only. The
  footnote ends before "Change it in", as Settings › Sync comes with M4.

| Kind | Name | Caller | Carries |
| --- | --- | --- | --- |
| property | `SafetyStop(account)` | any | `{stop_id, side: local\|remote, reason: limit\|looks_empty, count, percent, main_folder, limits: {percent, files}, retention_days?}` |
| method | `SafetyStopFiles(account, stop_id, offset, limit ≤ 500, sort: name\|folder\|size)` | own | `[{name, folder, size}]` |
| method | `ResolveSafetyStop(account, stop_id, BringBack \| ApplyDeletions)` | own | `Ok`, `Changed` (the page reloads), `NotOffered` (`ApplyDeletions` for `looks_empty`); applies to exactly the files of that `stop_id` |

## 7. First run and adding an account

### 7.1 Layout

No sidebar on the first run (there is no account); when another account is added, the flow fills
the main pane and the sidebar stays, with "Add account" shown as selected.

```
┌───────────────────────────── main pane / window ──────────────────────────────┐
│                     column, max 480 px, centred, 64 px from the top           │
│                     STEP 1 OF 3        (caption, muted)                       │
│                     Title                                                     │
│                     Body                                                      │
│                     content (fields, tree card)                               │
│                                                                               │
├──────────────────────────── bottom bar, 1 px line on top ─────────────────────┤
│ Cancel setup (quiet)                          [secondary]   [primary]         │
└───────────────────────────────────────────────────────────────────────────────┘
```

The bottom bar has `space4` vertical and `space6` horizontal padding, `line` on top, and stays
pinned while the column scrolls. The welcome page has no step label and no bottom bar; it is
centred vertically (a status page, as both HIGs do for empty states).

Steps: **Sign in → Folder → Choose folders**. A provider step appears before "Sign in" only when
more than one provider is supported (§7.8); then it is a list of providers by name, each a
`rowHeight` row with a neutral cloud icon. The step label ("Step {n} of {total}") shows only when
the flow has two steps or more (2026-12-15): M1's flow is Sign in alone (§15.3), so it has none.

| Page | Bottom bar left | Bottom bar right | Esc |
| --- | --- | --- | --- |
| Welcome | (no bar) | (no bar) | nothing |
| Sign in, ready | Cancel setup | — (the action is in the column) | Cancel setup |
| Sign in, waiting or keyring | Cancel setup | — (the page's own **Cancel** stops this attempt) | stop this attempt |
| Sign in, error pages | Cancel setup | — | Cancel setup |
| Folder | Cancel setup | Use another account, **Continue** | nothing |
| Choose folders | Cancel setup | Back, **Start syncing** | Back |

**Cancel setup** is on every page but the welcome page. Before sign-in succeeded it stops any
attempt and leaves the flow (the first run returns to the welcome page; otherwise the previous
account shows). After sign-in it removes the half-added account and its key from the password
store, then leaves the same way; no dialog, as no file exists yet; toast "Setup cancelled". **Use
another account** does the same removal and returns to Sign in (ready).

### 7.2 Welcome (first run only)

- App icon (`appIconLarge`), title **Welcome to my-drive**.
- Body: "my-drive keeps a folder on this computer in step with your OneDrive. It works quietly in
  the background. Anything my-drive removes goes to the trash or the recycle bin first."
- Primary button **Add account** (focused; Enter).
- Accessible name of the page: "Welcome to my-drive".

### 7.3 Sign in

**Ready.** Step "Step 1 of 3". Title **Sign in to OneDrive**. Body: "Personal, work and school
accounts all work. You sign in on Microsoft's own page in your browser; my-drive never sees your
password." Primary **Sign in with browser** (focused). Below it a collapsed expander **Advanced**
holding:

- Text field **Your own client ID** (placeholder `00000000-0000-0000-0000-000000000000`), help:
  "Only needed when your organisation blocks the built-in one. Leave it empty to use my-drive's.
  It applies to this account only. [How to create one]" (the link opens a read-only help variant of
  the client ID dialog of §9.4: the same list of Entra settings and the redirect address, with only
  a **Close** button, since there is no account yet to save it to).
- Invalid text shows "That isn't a client ID. It looks like 1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f."
  and disables **Sign in with browser** until fixed or cleared.

Before the browser opens, the daemon checks the password store; if it is missing, not answering,
can't encrypt, has no default keyring, or is locked or without a keyring and stays so, the matching
state below shows instead, and no browser opens. The same states show if the store fails when the
sign-in is saved after the browser: on **Unlock your keyring** and **Set up your keyring** the
sign-in is saved once the keyring is open; on the error pages the new tokens are discarded and
**Try again** starts a new sign-in.

**Waiting.** Title **Continue in your browser**. Body: "A sign-in page from
login.microsoftonline.com opened in your browser. Come back here when you're done." A spinner
(accessible name "Waiting for sign-in"). Quiet button **Copy sign-in address** with the caption
"If no browser opened, paste the address into one." (toast "Address copied"; the clipboard entry is
marked secret, `x-kde-passwordManagerHint` = `secret`, so clipboard managers do not keep it in
their history). Secondary button
**Cancel** (Esc) stops this attempt and returns to Ready. When the browser could not be started at
all, the body reads "my-drive couldn't open a browser. Copy the sign-in address and paste it into
one." and the copy button is primary.

**Keyring locked.** Title **Unlock your keyring**. Body: "my-drive keeps your sign-in in your
system's password store, and it is locked. Unlock it in the window your desktop opened." Spinner,
**Cancel**. If the user dismisses the unlock prompt: title **The keyring is still locked**, body
"my-drive can't save your sign-in until it is unlocked.", **Try again** (primary), **Cancel**.

**No keyring yet** (2026-12-15; the store shows no keyring at all: GNOME Keyring before its first
keyring, KWallet without a wallet, KeePassXC with its database closed, which looks the same over
the bus). The daemon asks the store to create its default keyring at once (ARCHITECTURE §8), and
the store shows its own window: GNOME Keyring and KWallet ask for a new keyring's password,
KeePassXC asks to open or create its database. Title **Set up your keyring**. Body: "my-drive
keeps your sign-in in your system's password store, and it has no keyring open yet. Create one, or
unlock your existing one, in the window your desktop opened." Spinner (accessible name "Waiting for
your keyring"), **Cancel**. When the keyring exists, the flow goes on with no page of its own
(the browser opens, or the sign-in is saved). If the user closes the store's window: title **No
keyring is open**, body "my-drive can't save your sign-in until your password store has a keyring
open.", **Try again** (primary), **Cancel**. If the store then says it has keyrings but none is
the default, the "No default keyring" error below shows.

**Cancel while the desktop's window is open** (2026-12-15). my-drive never closes the window the
password store opened (it never sends `Prompt.Dismiss` for a prompt that was shown): GNOME Keyring
before version 51 crashes when an app dismisses its prompt, and takes the user's keyring down with
it (ARCHITECTURE §8). So **Cancel** on **Unlock your keyring** and **Set up your keyring** stops
my-drive waiting and returns to Ready, and the store's window stays until the user answers or closes
it there. Whatever they answer there still counts for the store (a keyring unlocked or created there
stays so), but this sign-in attempt is over: nothing of it is kept, and if the store saves the
sign-in after all, the daemon deletes it again. Under **Cancel** on both pages, one line (`caption`,
`muted`): "If you cancel, your desktop's window stays open; close it there." On GNOME the store's
window is a modal of the shell, so **Cancel** is usually reached only after it; on Plasma and with
KeePassXC it is a separate window. A second request while the window is open waits for it (one
prompt at a time, §4.5); a store other than GNOME Keyring may show a second window.

**Success.** No page of its own: the flow moves to the folder step, whose first line reads "Signed
in as {email} · {personal account | work or school account}". If the window is not the active
window at that moment (the user is still in the browser), it asks for the desktop's attention with
`QWindow::alert` (2026-12-15): GNOME shows "my-drive is ready", Plasma highlights the task. It
never tries to take focus by itself.

**The browser's reply page** (2026-12-15), served by the daemon's loopback listener once Microsoft
sends the browser back. A static page: no script, no image, no font or style from anywhere else
(headers `Content-Security-Policy: default-src 'none'; style-src 'sha256-…'` naming only the hash of the page's own style, ARCHITECTURE §5,
`Cache-Control: no-store`, `Referrer-Policy: no-referrer`), `<meta name="color-scheme"
content="light dark">`, the system's sans-serif font, a centred column 480 px wide, our `text`,
`muted` and `surface` colours for light and dark (`prefers-color-scheme`), HTML title "my-drive".

| Case | Heading | Text |
| --- | --- | --- |
| Signed in | You're signed in | You can close this tab and go back to my-drive. |
| Microsoft sent an error | Sign-in didn't finish | Go back to my-drive to see what happened and try again. Then, in `muted`: "Microsoft said: {error}: {error_description}" (HTML-escaped, cut to 1,000 characters) |

The page says nothing about the account: the window does, once the daemon has checked it.

**Errors.** Same layout: a `statusCircle` with the state's icon (warning or danger tint), a title,
a body, actions. A quiet **Show details** expander holds the error's details, in plain text,
selectable, with **Copy details**.

**Every error has a code and details** (2026-12-15). The daemon sends each failure with a stable
`code` (the same in every version: `crates/onedrive`'s `Error::code()` for Microsoft's side, the
daemon's own codes below for the password store and this computer) and a `details` text: for an
answer from Microsoft, Microsoft's code, `AADSTS` numbers, message, HTTP status, trace and
correlation ids and time; for anything else, what failed and the system's error. The window shows
`details` exactly, as plain text (§14); its first line is always "my-drive error: {code}", added
by the daemon, so a copied report names the case even when Microsoft's text is long or missing.
The daemon builds `details` from fields that are not meant to hold a secret (never a token, code,
verifier or address with a query). Microsoft's message is still text from outside, so the daemon
takes out of every `details` the secrets it holds at that moment, anything that looks like one, and
the characters that hide themselves or turn the direction of text (2026-12-22, ARCHITECTURE §4,
"The account file", which also says what this cannot recognise).

**Which row shows** for each `code` (2026-12-15):

| `code` | Row below |
| --- | --- |
| `no_secret_store` (with `reason`), `keyring_still_locked`, `no_keyring_open`, `no_default_keyring` | the password store rows; `keyring_still_locked` and `no_keyring_open` are the dismissed pages above |
| `admin_consent_required` | Organisation must approve |
| `blocked_by_policy` | Blocked by policy |
| `cancelled_by_user` | Cancelled in the browser |
| `timed_out` | Took too long |
| `offline` | Offline |
| `throttled` | Microsoft asked to wait |
| `permissions_not_granted` | Permissions missing |
| `already_added` | Already added (either row) |
| `different_account` | Different account |
| `no_drive` | No OneDrive |
| `invalid_response` | Unreadable answer |
| `local_failure` | Couldn't start |
| `provider_error` | Any other |
| `aborted` | none: the user cancelled here; the page returns to Ready |
| `sign_in_again`, `account_mismatch`, `drive_replaced` | none at sign-in: they come from a saved sign-in, and show on the account page (§5.2); `drive_replaced` from the Sign in dialog is a success there (§5.2) |
| `too_many_accounts` (2026-12-22: the call answered the D-Bus error `TooManyAccounts`, so no sign-in started) | Too many accounts |
| `too_many_sign_ins` (2026-12-22: the D-Bus error `TooManySignIns`, from `BeginSignIn`, `ReauthenticateAccount` or `SetClientId`; no sign-in started) | Too many sign-ins at once |
| `busy` (the D-Bus error `Busy`, only from the Sign in dialog of an existing account) | §5.2's "Already signing in or out elsewhere" |
| any code the window doesn't know (a newer daemon) | Any other, with the body "my-drive ran into a problem it can't describe here. The details below say what it was." |

Only `provider_error` uses the words "Microsoft answered with an error": a fault on this computer
or in the password store never says Microsoft did it.

| Error | Title | Body | Actions |
| --- | --- | --- | --- |
| No password store (`reason: not_running`) | my-drive needs a password store | To keep you signed in, my-drive stores a key in your system's password store (the Secret Service), and none is running. Install one of these, log out and back in, then try again: GNOME Keyring (`gnome-keyring`), KWallet (`kwalletd6`), or KeePassXC with its Secret Service integration turned on. | **Try again** |
| Password store not answering (`reason: not_answering`, 2026-12-15) | my-drive couldn't use your password store | Your system's password store didn't answer as expected, so my-drive couldn't save your sign-in. Try again; if it keeps happening, log out and back in. | **Try again** |
| Password store can't encrypt (`reason: no_encryption`, 2026-12-15) | Your password store can't take your sign-in safely | my-drive sends your sign-in to the password store only encrypted, and the one running here doesn't accept that: other programs could read an unencrypted one on its way. Use a password store that does, such as GNOME Keyring, KWallet or KeePassXC, then try again. | **Try again** |
| No default keyring (2026-12-15) | Choose a default keyring | my-drive saves your sign-in in your password store's default keyring, and none is set. In the app that manages your passwords, make one of your keyrings the default, then try again. | **Try again** |
| Organisation must approve | Your organisation has to approve my-drive | {Organisation} lets only approved apps reach work files. Ask your IT administrator to approve my-drive, or use a client ID of your own under Advanced. | **Copy a request for your administrator**, Try again; Advanced opens by itself |
| Blocked by policy | Your organisation blocked this sign-in | Its rules don't allow signing in from this app or this device. Your IT administrator can tell you why; the details below help them. | Copy details, **Try again**; Advanced opens by itself |
| Cancelled in the browser | Sign-in was cancelled | Nothing was changed. You can try again whenever you like. | **Try again** |
| Took too long (10 minutes) | Sign-in took too long | The sign-in page stopped waiting after 10 minutes. Start again to get a new one. | **Try again** |
| Offline | Can't reach Microsoft | Check your internet connection, then try again. | **Try again** |
| Already added | This account is already added | {email} already syncs to {path}. | **Show account** |
| Already added, setup not finished | This account is already added | {email} is already added; its setup isn't finished. | **Continue setup** |
| No OneDrive (work or school, 2026-12-15) | This account has no OneDrive yet | Microsoft creates a work or school OneDrive the first time it is opened. Open OneDrive on the web once with {email}, then try again. If your organisation doesn't give you OneDrive, your IT administrator can tell you. | **Try again** |
| Different account (signing in again only) | That's a different account | You signed in as {other}. Sign in as {email} to continue. | **Try again** |
| Microsoft asked to wait (2026-12-15; `Retry-After` longer than the 5 minutes my-drive waits by itself) | Microsoft asked my-drive to wait | Microsoft is handling too many requests and asked my-drive to wait before signing in. Try again after {time}. ("Try again in a few minutes." when Microsoft gave no time) | **Try again** |
| Permissions missing (2026-12-15) | my-drive didn't get the permissions it needs | The sign-in finished without permission to {what}. Try again and accept every permission my-drive asks for. If your organisation decides which permissions apps get, your IT administrator can grant them. | Copy details, **Try again** |
| Unreadable answer (2026-12-15) | Sign-in didn't work | Microsoft's answer wasn't what my-drive expected. Try again; if it happens again, copy the details and report the problem. | Copy details, Report a problem, **Try again** |
| Couldn't start (2026-12-15; `local_failure`) | Sign-in couldn't start | The problem is on this computer, not at Microsoft. Try again; if it happens again, copy the details and report the problem. | Copy details, Report a problem, **Try again** |
| Any other (`provider_error` only) | Sign-in didn't work | Microsoft answered with an error. The details below say what it was. | Copy details, **Try again** |
| Too many accounts (2026-12-15; `too_many_accounts`) | my-drive can't add more accounts | my-drive keeps at most 1,000 accounts, and that many are added. Sign out of one you no longer use, then try again. | **Try again** |
| Too many sign-ins at once (2026-12-15; `too_many_sign_ins`) | Too many sign-ins at once | Other my-drive windows or the command line are signing in right now. Finish or cancel one of those sign-ins, then try again. | **Try again** |

Neither "too many" row sends anything to Microsoft, and its details, made by the window since no
sign-in exists to carry them, read "my-drive error: too_many_accounts" or
"my-drive error: too_many_sign_ins" and the daemon's message. The limit is
the daemon's (ARCHITECTURE §4, the account file holds at most 1,000 accounts); nobody is expected
to reach it, so it is only said when it happens, not shown in advance.

"{time}" (2026-12-15) is when Microsoft's wait ends, rounded up to the minute, in the system's 12
or 24 hour clock: "10:24" today, "tomorrow at 10:24" otherwise (the wait is capped at a day,
ARCHITECTURE §5). **Try again** is not disabled before then: a new attempt is throttled on its
own, and Microsoft may have recovered.

"{what}" names the missing permissions in plain words, from the `missing` list the daemon sends:
`Files.ReadWrite.All` "read and change your files", `User.Read` "read your profile"; both: "read
and change your files, and read your profile". The scope names themselves are in the details.

**Report a problem** is a quiet link that opens the project's fixed issue address through the
OpenURI portal, as in Settings › About (§9.5); its tooltip and accessible description are the
address. It shows only on the two rows where the fault may be my-drive's own, and on the account
page's "built-in client ID refused" row (§5.2, 2026-12-15).

A locally caused failure (`local_failure`) comes from opening the sign-in listener, the random
number generator, or setting up the secure connection, all before the browser opens. Its details
read "What failed: {the crate's fixed sentence}", "System error: {error}" and the OS error number.

"{Organisation}" comes only from a structured field Microsoft returns (the organisation's display
name), never parsed out of an error message; without it the sentence starts "Your organisation".
The administrator request copied to the clipboard is plain text: "Please approve the app my-drive
(client ID {id}) for our organisation. It syncs OneDrive files on Linux and asks for: read and write
the user's files, read the user's profile, stay signed in. Approve it here: {admin consent
address}". The daemon builds that address from fixed parts only,
`https://login.microsoftonline.com/{tid}/adminconsent?client_id={id}`, with both the tenant id and
the client id validated as GUIDs; without a valid tenant id the request has no address and says
"Approve it in the Microsoft Entra admin center under Enterprise applications."

### 7.4 Folder

Step "Step 2 of 3". Above the title, a line in `body` 600 with the account's avatar: "Signed in as
{email}", and under it "{personal account | work or school account}" (`caption`), so the user sees
which account the folder is for before anything syncs. This line is also a safety step, and it is
never skipped (2026-12-15): a program that watched the sign-in address could finish the sign-in with
its own account (the limit of loopback sign-in, ARCHITECTURE §5). An account gets a folder, and so
can upload anything, only through **Continue** on this step, after its address was shown here.
This holds for every way into the step (2026-12-15): the add-account flow, **Continue setup** on
the account page and **Continue setup** on "Already added" all land here, and the address shown is
the one the daemon read from Microsoft's Graph for the stored account, never text from the
browser. Signing in again (the Sign in dialog, a new client ID) needs no such step: the daemon
refuses any account but the stored one (§5.2), so the folder can only ever sync with the account
that was confirmed here. Until this step exists (M1, M2) no account has a folder and nothing can
upload; the new account's address is shown at once in the toast "Signed in as {email}" and on its
page's identity line (§15.3), so a sign-in finished by someone else's account is visible there and
can be removed with **Sign out**.

Title **Where should your files go?** Body: "my-drive keeps a copy of your OneDrive in this folder."

Field **Folder**: an editable text field holding the proposed path (shown with `~` for the home
folder) and a secondary button **Choose…** that opens the desktop's folder chooser (FileChooser
portal; GNOME's or Plasma's own dialog). The daemon checks the path `checkDelay` after typing stops
and at once after **Choose…**; under the field one line shows the result:

| Result | Line (icon, colour) | Continue |
| --- | --- | --- |
| Checking | "Checking…" (spinner, `muted`) | disabled |
| New folder | "my-drive will create this folder, readable only by you." (`muted`) | enabled |
| Empty folder | "This folder is empty and ready." (success icon, `text`) | enabled |
| Holds files | Warning banner: "This folder already holds {n} files. They will be merged with your OneDrive: files that exist in both places and differ are both kept, and nothing is overwritten. The {n} files in it will be uploaded to OneDrive." When the count was ended (2026-12-22, `more`): "more than 100,000 files" and "The files in it will be uploaded to OneDrive." | enabled |
| Holds folders but no files (2026-12-22) | "This folder holds folders but no files. They will be merged with your OneDrive." (`muted`) | enabled |
| Link | "This is a link to {target}; my-drive will use {target}." (`muted`); then the target is checked | per target |
| Refused | the reason below (danger icon, `danger` text) | disabled |
| Couldn't be checked (2026-12-22, `Failed`) | "my-drive couldn't look at this folder." (danger icon, `danger` text) with **Try again** and **Show details** (the system's error) | disabled |

**Space** (2026-12-22). When the folder can be used, one more line under the result, from the same
check (`free_bytes`, and `needed_bytes`: what has to be downloaded, less what is there already):

| Case | Line | Continue |
| --- | --- | --- |
| It fits | "Downloads {needed} · {free} free on this disk" (`muted`) | enabled |
| Tight (§8.4's limits) | Warning line: "Downloads {needed}, which leaves only {left} free on this disk." | enabled |
| It doesn't fit | Warning line: "Your OneDrive needs {needed} and only {free} is free on this disk. You can leave folders out in the next step." While there is no such step (M3, M4), an error line instead: "Your OneDrive needs {needed} and only {free} is free on this disk. Choose a folder on a bigger disk." | enabled; disabled in M3 and M4 |
| The size isn't known, because the first listing isn't complete | "my-drive is still listing your OneDrive, so its size isn't known yet. {free} is free on this disk." (`muted`); it changes into one of the others by itself | enabled |

| Refused because | Wording |
| --- | --- |
| It is the home folder | This is your home folder. Choose a folder inside it, such as ~/OneDrive. |
| It contains the home folder | This folder contains your home folder. Choose a folder inside your home folder. |
| Settings or programs (`$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_STATE_HOME`, `$XDG_CACHE_HOME`, `~/.local/bin`, `~/.var`, inside or around them) | This folder holds settings and programs. Files from the cloud placed here could change what runs when you log in, so my-drive won't sync here. |
| A hidden folder in home (`~/.*`) or inside one, also when it is reached through a link or is where a hidden name in home leads (2026-12-22: then the first sentence is "A hidden folder in your home folder leads here, where settings and programs live.") | This is a hidden folder, where settings and programs live. Files from the cloud placed here could change what runs on your computer, so my-drive won't sync here. |
| `~/bin` or a folder on `$PATH`, inside one, or containing one (the user's login `$PATH` from systemd's user environment, not the sandbox's; empty, relative, `/` and `$HOME` entries ignored) | This folder holds programs you can run by name. Files from the cloud placed here could run in their place, so my-drive won't sync here. |
| A temporary folder (`/tmp`, `/var/tmp`, `/dev/shm`, or inside one) | This is a temporary folder that the system empties. Choose a folder that stays. |
| Not owned by you | This folder belongs to another user. Choose a folder of your own. |
| A parent other users can write to (other than a root-owned folder with the sticky bit) | Other users can change a folder above this one, so they could swap it for another. Choose a folder inside your home folder. |
| Other users can write to it (2026-12-22, `OthersWrite`) | Other users of this computer can write to this folder, and what they put there would be uploaded as yours. Choose another folder, or let only you change this one in its properties in your file manager. |
| No usable trash for it (2026-12-22, `TrashProblem::NoneHere`) | my-drive removes and replaces files only through the trash, and this disk has none it can use. Choose a folder inside your home folder, or make a trash on this disk with this command, then try again: (read-only field with the command the daemon built, **Copy**; without a command the sentence ends at "home folder.") |
| In a Btrfs subvolume without a trash of its own (2026-12-22, `TrashProblem::Subvolume`) | my-drive removes and replaces files only through the trash, and files in this place (a Btrfs subvolume) can't be moved there. Choose another folder inside your home folder. |
| A link that leads nowhere (2026-12-22) | This is a link to a place that isn't there. |
| A file named .my-drive-root in it isn't my-drive's (2026-12-22, `OtherMarker`) | This folder holds a file named .my-drive-root that my-drive can't read, and it needs that name. Choose another folder, or move the file away. |
| Path not valid UTF-8, or longer than the system allows | my-drive can't use this path: its name isn't valid text, or it is too long. Choose another folder. |
| Keys (`~/.ssh`, `~/.gnupg`, inside or around them) | This folder holds your private keys. my-drive won't sync here: they would be uploaded, and files from the cloud could replace them. |
| A trash folder | This is a trash folder. Choose another one. |
| my-drive's own data | my-drive keeps its own data here. Choose another folder. |
| Same as another account | This folder is already synced for {account}. |
| Inside another account's folder | This folder is inside the folder of {account}. |
| Contains another account's folder | This folder contains the folder of {account}. |
| Network or virtual file system (NFS, SMB, sshfs, FUSE) | This folder is on a network or virtual drive ({fs}). my-drive can't see changes made to it from elsewhere, so it couldn't keep it safely in step. |
| FAT, exFAT, and since 2026-12-22 NTFS, OverlayFS, eCryptfs (`Unsuitable`) and a disk without the kinds of rename my-drive needs (`Unsupported`) | This disk uses {fs}, where my-drive can't sync safely. Choose a folder on a Linux disk (ext4, Btrfs or XFS). |
| Not writable | You can't write to this folder. |
| A file | This is a file, not a folder. |
| Not a full path | Enter a full path, such as ~/OneDrive. |
| Outside home in the Flatpak | my-drive can reach only your home folder. To use this place, run this command, then try again: (read-only field with the command the daemon built, **Copy**) |
| Outside home in the Flatpak, path can't be given safely | my-drive can reach only your home folder, and this path can't be given to Flatpak safely. Choose a folder whose name has no ' \ : or control characters, or one inside your home folder. |

When several reasons apply, the most specific one shows (keys before hidden folders, for example). A
reason the window doesn't know reads "my-drive can't use this folder. Choose another one."

The trash command (2026-12-22) is `sudo install -d -m 700 -o {uid} -g {gid} '{top}/.Trash-{uid}'`, `{top}`
being the top of that disk. The daemon builds it under the rules of the Flatpak command below, and
only for `NoneHere` on a disk that is not the one of the home folder.

The Flatpak command is `flatpak override --user --filesystem='{path}' io.github.dogusp.MyDrive`. The
daemon builds it only when the path is valid UTF-8, holds no `'`, `\`, `:` or control character,
and is a path on the host (not a portal document path); otherwise the second Flatpak line shows.

Every check runs in the daemon. `CheckSyncRoot` returns a **check token** bound to the folder's
identity (file system id, inode, birth time, or the parent's identity for a folder still to be
created). **Continue** sends the token back, and the daemon repeats every check before it creates or
uses anything; if the folder changed in between, the line under the field shows the new result and
the flow stays on this step. A new folder is created private (0700).

**Proposed path**: `~/OneDrive` for a personal account, `~/OneDrive - {organisation}` for work or
school. The organisation's name loses `/`, NUL, control characters, the bidirectional controls of
§14 and leading or trailing spaces; the whole folder name, including any " (2)" suffix, is cut to
at most 255 bytes at a character boundary. If the path belongs to another account, " (2)",
" (3)"… is added. A folder that exists but belongs to no account is proposed as is (the merge
banner explains it).

**Use another account** removes this sign-in and returns to Sign in. **Continue** (Enter) goes on.

### 7.5 Choose folders (first run)

Step "Step 3 of 3". Title **Choose what to download**. Body: "Unchecked folders stay on OneDrive and
are not downloaded. You can change this later." Then the tree card of §8 (fills the remaining
height, at least `treeMinRows`), with **Select all** and **Clear** as quiet buttons above it, and
the summary line below it. Everything is checked at first.

When the chosen folder already holds files (a merge), a folder left unchecked that also exists
locally is not touched: what is on this computer under that name stays, is not uploaded, and is
listed under "Files that can't sync" (§10.1, "In a folder you don't sync").

The step doesn't wait for the first listing to end (2026-12-22, §8.5): **Start syncing** is enabled
from the start, since everything not unchecked syncs. When the folder can't be used any more at that
moment (`Changed`), the flow goes back to the Folder step, which shows the new result; the checked
and unchecked folders are kept.

**Start syncing** creates the account's folder, stores the choice and starts the first sync; the
account page opens with the toast "{Account} is ready. Your files are downloading to {path}." On
the first account only, start at login is turned on at this moment; in the Flatpak the Background
portal may show the desktop's own question.

### 7.6 Leaving the flow

- Cancel setup, Use another account and Esc: as the table in §7.1.
- Closing the window mid-flow keeps the account as "Setup not finished"; its row in the sidebar and
  its page's **Continue setup** resume at the folder step.

### 7.7 Accessibility and focus

Each step's page has the accessible name "Step {n} of 3: {title}", or only "{title}" when the
flow has a single step (§7.1). Focus lands on the primary
button on Sign in, on the folder field on Folder, on the first tree row on Choose folders. Refusal
and merge lines are linked to the field as its accessible description and announced when they
change (a polite live region).

### 7.8 What the daemon provides

| Kind | Name | Caller | Carries |
| --- | --- | --- | --- |
| property | `Accounts` | any | `[{id, name, provider, kind: personal\|work, email, state, setup_finished}]` in the order the accounts were added (the sidebar's order); empty means first run; a failure is never read as empty (2026-12-15, §4.5); announced by invalidation only, since it carries e-mail addresses (§4.5) |
| property | `Providers` | any | `[{id, display_name}]`; the provider step shows only with two or more |
| method | `CheckSecretStore()` | any | `Available \| Locked \| NoKeyring \| NoDefaultKeyring \| Missing{reason: not_running\|not_answering\|no_encryption}` (2026-12-15; `NoKeyring`: the daemon will ask the store to create one) |
| method | `BeginSignIn(provider, client_id?)` | own | a sign-in id; refuses a malformed client id; the client id is stored with the new account; the errors `TooManySignIns` when four sign-ins run already and `TooManyAccounts` when the accounts and the ones being added reach 1,000 (2026-12-22, §7.3) |
| method | `CancelSignIn(id)` | own | |
| signal | `SignInProgress(id, step)` | | `CheckingStore`, `WaitingForKeyring`, `CreatingKeyring` (2026-12-15: **Set up your keyring**), `BrowserOpened{host}`, `BrowserFailed`, `Succeeded{account_id}`, `Failed{error}` |
| method | `SignInAddress(id)` | own | the authorisation address for Copy (it holds the client id, PKCE challenge and state only; nothing pre-authenticated) |
| enum | `SignInError` (extended 2026-12-15) | | every variant is sent as `{code, details, …}`: `code` the stable code of §7.3's table, `details` the plain text for **Show details** (first line "my-drive error: {code}"). Variants: `NoSecretStore{reason: not_running\|not_answering\|no_encryption}` (`no_secret_store`), `KeyringStillLocked` (`keyring_still_locked`), `NoKeyringOpen` (`no_keyring_open`: the store's window to create one was closed), `NoDefaultKeyring` (`no_default_keyring`), `AdminConsentRequired{organisation?, admin_consent_address?}` (address built from fixed parts, §7.3), `BlockedByPolicy`, `CancelledByUser`, `TimedOut`, `Offline`, `Throttled{retry_at?}` (`throttled`; unix seconds, when Microsoft gave a time), `PermissionsNotGranted{missing: [scope]}`, `AlreadyAdded{account_id, path?}` (no path while setup isn't finished), `DifferentAccount{other_email}`, `NoDrive{email}` (a work or school account whose `/me/drive` does not exist yet; its tokens are discarded, never stored), `InvalidResponse` (`invalid_response`), `LocalFailure` (`local_failure`), `Provider` (`provider_error`; Microsoft's code and message are in `details`, shown as plain text). Codes not listed with a variant are the snake-case of its name (`admin_consent_required`, `blocked_by_policy`, `cancelled_by_user`, `timed_out`, `offline`, `permissions_not_granted`, `already_added`, `different_account`, `no_drive`). The window must accept a code it doesn't know (§7.3, "Which row shows") |
| method | `ProposedSyncRoot(account)` | own | the default path (§7.4) |
| method | `CheckSyncRoot(account, path)` | own | `New{check_token}`, `Empty{check_token}`, `HoldsFiles{count, check_token}`, `Link{target, then}`, `Refused{reason, detail, command?}`; `detail` is the other account's name or the file system type, `command` the Flatpak command. Since 2026-12-22 also `folders`, `more`, `free_bytes`, `disk_bytes`, `needed_bytes?` (absent until the size is known) with every result that can be used, the new reasons of §7.4 (`others_can_write`, `no_trash` with its `command?`, `trash_out_of_reach`, `dead_link`, `foreign_marker`), and `Failed{details}` |
| method | `FinishSetup(account, check_token, excluded_folder_ids)` | own | repeats every check, creates the folder (0700) if needed, stores the selection, starts the sync; `Changed{result}` when the folder no longer matches the token |
| method | `RemoveAccount(account)` | own | Cancel setup, Use another account (and Sign out, §9.7) |

## 8. Selective sync ("Choose folders")

Opened from the folder card's **Choose folders** link, Settings › Accounts, the disk-full state, or
the first run's last step (§7.5), which uses the same tree.

### 8.1 Layout

Sub-page in the main pane. Top: **Back**, caption "{Account} · {path}", title **Choose folders**,
body "Checked folders are kept on this computer. Unchecked folders stay on OneDrive only."
Then a card (`radiusCard`, 1 px `line`) taking the remaining height (at least `treeMinRows` rows),
containing:

- a header row (`tableHeaderHeight`, `subtle`, `caption` 600): **Folder** on the left, **Size** on
  the right;
- the fixed first row: a checked, disabled check box, "Files outside folders", `caption` "always
  kept · {n} files", size;
- the tree, scrolling inside the card.

Above the card at the right: quiet buttons **Select all** and **Clear**. Below the card, the
summary area, then the pinned bottom bar (as §7.1) with **Cancel** and **Apply** (primary; disabled
while nothing changed or while the choice does not fit).

Tree row (`treeRowHeight`): `treeIndent` per level · disclosure chevron (`iconSmall` in a
`disclosureTarget`; none for a folder without subfolders) · `checkBox` · `space2` · folder icon
(`iconSmall`, `muted`) · `space2` · name (`body`, middle-elided) · size (`caption`, `muted`,
`columnSize`, right-aligned, tabular figures). Selected row: `selected`; hover: `hoverOverlay`.

**Order and long lists** (2026-12-22). Folders are sorted by name without regard to capitals. The
daemon gives 500 at a time in byte order, so the window reads all of an opened folder before it shows
them; in a folder with more than 5,000 subfolders it keeps the daemon's order and reads on as the
user scrolls, ending in the row "Loading more…".

**What isn't synced yet** (2026-12-22). A folder someone shared with the user and a OneNote notebook
have a row at their place in the tree, without a check box, dimmed to `muted`, with their own icon
(`users`, `notebook`), and a `caption` after the name: "Shared folder · my-drive doesn't sync these
yet", "OneNote notebook · open it on the web". Anything else my-drive doesn't know reads "my-drive
can't sync this". They can be reached with the arrow keys; Space does nothing. They don't count in
sizes or totals, and nothing in them is ever changed.

### 8.2 The check boxes

- **Checked**: the folder and everything in it are kept on this computer, including subfolders
  created later.
- **Unchecked**: the folder stays on OneDrive only.
- **Partly checked** (a dash): some of its subfolders are unchecked. Clicking a partly checked box
  checks it fully; clicking a checked box unchecks it and all below.
- The model is a list of **excluded** folders: anything not excluded is kept, so new folders, at
  the top or inside any kept folder, sync by default.
- **What is stored** (2026-12-22): the topmost unchecked folders only. Checking a folder inside an
  unchecked one makes the folders above it partly checked and unchecks their other subfolders. The
  files directly in those folders, and subfolders added to them later, then come too: "partly" is
  never less than what the dash says.
- **Clear** unchecks every folder at the top level, **Select all** checks everything. At more than
  10,000 unchecked folders the last click is taken back and the summary says "At most 10,000 folders
  can be left out one by one. Uncheck the folder above them instead."

### 8.3 What unchecking does

The local copy of an unchecked folder goes to the trash and the folder stops syncing; OneDrive keeps
it. Right before trashing, the daemon compares each file with its OneDrive copy (hash); a file that
has no OneDrive copy or differs from it — skipped files, links, names OneDrive forbids, failed or
pending uploads — is **not** trashed: it stays where it is and is listed under "Files that can't
sync" (§10.1, "In a folder you don't sync"). Pending uploads are uploaded first where they can be.

**When it has to wait** (2026-12-22). Offline, signed out, with a full OneDrive or without a usable
trash the folder stays where it is and still counts as unchecked: nothing new comes into it, and it
is removed once its files are safely on OneDrive. The account page says so under the Folder card's
second line: "{n} folders are waiting to be removed from this computer." A file OneDrive sends
differently from what it stores (§10.6) doesn't count as safely on OneDrive: it stays and is listed.

### 8.4 Summary area

One line in `body`, live as boxes change, then more lines in `caption` when they help:

| Situation | First line | More |
| --- | --- | --- |
| First run | Downloads {size} · {free} free on this disk | |
| Nothing changed | No changes | {kept} of {total} folders are on this computer. |
| More selected | Downloads {size} more · {free} free on this disk | |
| Some unchecked | Removes {n} folders ({size}) from this computer | They stay on OneDrive. The copies on this computer go to the trash; empty it to get the space back. (The last clause since 2026-12-22: the trash is on the same disk.) |
| Both | Downloads {size} more and removes {n} folders ({size}) from this computer | As above. "Doesn't fit" counts without the space in the trash. |
| Working it out (2026-12-22) | Working out the sizes… (small spinner) | Apply stays enabled |
| Sizes not known yet, because the first listing isn't complete (2026-12-22) | {free} free on this disk | my-drive is still listing your OneDrive, so sizes aren't known yet. If the disk gets too full, my-drive stops and tells you. |
| Changes not uploaded yet in an unchecked folder | (as above) | Warning line: "{folder} has {n} changes that aren't uploaded yet. my-drive uploads them first, then removes the folder." |
| Files only on this computer in an unchecked folder | (as above) | Line: "{n} files in {folder} exist only on this computer and stay where they are." |
| Doesn't fit | Error banner: "Not enough space: {size} to download, {free} free. Uncheck some folders, or move the folder to a bigger disk." | Apply disabled |
| Tight (less than 10 % of the disk or 2 GB would be left) | Warning line: "This leaves only {left} free on this disk." | Apply enabled |

### 8.5 States of the tree

- **Loading the top level**: the card shows a centred spinner and "Loading your folders…".
- **Loading a subfolder** (on expand): one indented row with a small spinner, "Loading…".
- **Size not known yet**: the size column reads "…" with the accessible text "size not known yet".
- **Empty drive**: in the card, "Your OneDrive has no folders yet. Everything you add later will
  sync." **Start syncing** / **Apply** stay enabled.
- **Error (top level)**: in the card, "Couldn't load your folders." with **Try again**, and the
  reason in `caption`: "You're offline." / "Microsoft didn't answer. Try again in a minute."
- **Throttled**: in the card (or the row, for a subfolder), "Microsoft asked my-drive to slow down.
  Trying again in {n} seconds." with a countdown; it retries by itself, and **Try again** is
  disabled until the time is up.
- **Error (subfolder)**: an inline row "Couldn't load this folder · Try again".
- **Applied**: back to the account page; for removals, the toast "Removing {n} folders from this
  computer · Undo" (`undoGrace`, a pending change, §4.5). Afterwards the activity list shows
  "Removed from this computer (in the trash)" per folder. Only additions: toast "Downloading
  {size}" (no Undo; uncheck again to undo).
- **Still being listed for the first time** (2026-12-22; `FolderTreeStatus` without `complete`): what
  was found so far shows and grows in place, without moving the focus, the scroll position or a
  choice. Under the header row, one line (`caption`, `muted`, small spinner): "Still listing your
  OneDrive; more folders may appear." Nothing found yet (`TreeNotReady`) is "Loading the top level".
  Sizes read "…". Every box works.
- **Maybe out of date** (2026-12-22; `complete` without `up_to_date`): the same line reads "Checking
  for changes…" while `reading`; otherwise "As of {when}. {reason}" with {when} as §5.5, from
  `checked_at` (left out without one), and {reason}: `offline` "You're offline.", `throttled`
  "Microsoft asked my-drive to wait.", `provider`, `changes_unreadable`, `listed_too_often` and
  anything unknown "my-drive checks again by itself.", none for the rest. Everything can still be
  chosen: a choice names folders, not a moment.
- **Busy** (2026-12-22; the daemon answers `Busy`): the window asks again every second and shows
  what it showed. Only after 10 seconds the row or card reads "my-drive is busy with your files.
  Trying again…".
- **my-drive's record can't be read** (2026-12-22; `database`, `database_newer`): the card shows
  §5.6's title and detail, with **Try again** for the first; Apply is disabled.
- **Changed while the page is open** (2026-12-22). A folder that was renamed or moved shows its new
  place and keeps its choice; one that was deleted leaves. When the choice was changed elsewhere (the
  command line), the line "The folders were changed somewhere else." with **Show them** stands
  above the card, and **Apply** replaces that choice with this one. When Apply answers
  `UnknownFolder`, nothing was changed: the tree is read again and the line reads "A folder you
  changed isn't on OneDrive any more. Look at the list again, then apply."
- **Leaving with changes** (Back, Esc, Cancel): a dialog **Discard your folder changes?** — "The
  folders you checked or unchecked stay as they were." — **Keep editing**, **Discard**.

### 8.6 Keyboard

The tree is one tab stop; inside it the WAI-ARIA tree pattern, which GTK and Qt both follow:

| Key | Does |
| --- | --- |
| Up / Down | previous / next visible row |
| Right | expand; if expanded, go to the first child |
| Left | collapse; if collapsed, go to the parent |
| Home / End | first / last visible row |
| Space | toggle the row's check box |
| Enter | expand or collapse |
| * (asterisk) | expand all siblings |
| typing letters | jump to the next visible folder whose name starts with them |
| Ctrl+Enter | Apply (Start syncing on the first run) |
| Esc | Back (with the discard question when something changed) |

Tab order: Back → Select all → Clear → tree → Cancel → Apply.

### 8.7 Accessibility

Tree role `Tree`; rows `TreeItem` with `expandable`, `expanded`, `checkable`, `checked` and
`checkStateMixed`; name "{folder name}", description "{size}, {checked | not checked | partly
checked}, {n} subfolders". The summary area is a polite live region.

### 8.8 What the daemon provides

Rewritten 2026-12-22 to what `crates/ipc` has since M2 (signatures in its `src/lib.rs`, records in
`types.rs`). All answers are `a{sv}`; an absent key means "not known".

| Kind | Name and signature | Caller | What the page takes from it |
| --- | --- | --- | --- |
| method | `FolderTreeStatus(s account) → a{sv}` | any | `complete`, `up_to_date`, `reading`, `checked_at`, `problem` with `retry_at` (§8.5, §5.6), `notice` with `notice_at` (§5.6), `revision` |
| method | `FolderTreeSummary(s account) → a{sv}` | own | `folders`, `kept_folders` ("{kept} of {total} folders"), `files`, `kept_files`, `bytes`, `kept_bytes`, `unusable`, `revision`; the error `Busy` while the figures are of an earlier choice |
| method | `ListRemoteFolders(s account, s folder, s after_name, s after_id, u limit) → a{sv}` | own | `folder` empty for the top level; `id`, `path`, `excluded`, `files` and `file_bytes` (at the top level: the row "Files outside folders"), `contents{folders, files, bytes}`, `subfolders[{id, name, has_subfolders, excluded, contents}]`, `more`. At most 500 at a time, after the name and id of the last one |
| method | `FindRemoteFolder(s account, as path) → a{sv}` | own | not used by the window (the command line's paths) |
| method | `ListUnusableItems(s account, s after_id, u limit) → a{sv}` | own | for §10.6 |
| method | `Selection(s account) → a{sv}` | own (not "any", as planned: the ids say which private folders are left out) | `excluded`, the ids |
| method | `SetSelection(s account, as excluded) → ()` | own | replaces the choice whole, at once: for an account without a folder; at most 10,000 ids; `UnknownFolder` refuses all of it |
| method | `DismissTreeNotice(s account) → ()` | own | §5.6, "Setting up again" |
| signal | `FolderTreeChanged(s account)` | to all | the tree, its status **or the choice** changed (there is no signal of its own for the choice); at most about once a second. The page reads the status first and the open folders again only when `revision` moved |
| errors | `TreeNotReady`, `Busy`, `UnknownFolder` | | §8.5 |

**Still to come, with M5** (names indicative):

| Kind | Name and signature | Caller | Carries |
| --- | --- | --- | --- |
| method | `PreviewSelection(s account, as excluded) → a{sv}` | own | `{download_bytes?, remove_folders, remove_bytes?, unuploaded: [{folder, count}], local_only: [{folder, count}], free_bytes, disk_bytes, fits?, tight?}`; the page asks 300 ms after the last click and drops an older answer |
| method | `ApplySelection(s account, as excluded, u grace) → s change` | own | for an account with a folder: a pending change (§4.5). A new member, since `SetSelection` keeps its signature |
| keys | in each of `subfolders` | own | `partly`: a folder below it is excluded (the dash). The window can't work it out: the ids in `Selection` don't say where those folders are |
| keys | in `ListRemoteFolders` | own | `others: [{id, name, kind: shared_folder\|notebook\|unknown}]` with its own paging: what §8.1 shows without a check box |

Sizes are my-drive's own sums of the files it lists (2026-12-22; earlier planned from the folder sizes
OneDrive states). They are absent until the drive was listed whole once and leave out what can't be
synced, so they may differ a little from what OneDrive's website shows; the page doesn't explain it.

## 9. Settings

### 9.1 Layout

A page in the main pane; the sidebar's **Settings** row is selected. Top: title **Settings**, then a
tab row: **General · Sync · Accounts · About** (Ctrl+PageUp / Ctrl+PageDown switch tabs; Left and
Right move within the tab row). Content scrolls; groups are cards, each with a `heading` above it;
each row is at least `settingsRowMin` high: label (`body` 600) and description (`caption`, `muted`)
on the left, the control on the right, padding `space4`, `divider` between rows. Esc goes back to
the account that was showing. Every change applies at once; the daemon stores settings.

Only the tabs whose settings exist are shown (2026-12-15), in this order; Settings opens on the
first one shown. M1 shows **Accounts · About** (§15.6).

### 9.2 General

| Row | Control | Description |
| --- | --- | --- |
| Start my-drive when you log in | Switch (on after the first account) | Keeps your files in step after you close this window. |
| Show in the system tray | Switch (on) | Where your desktop has a tray. The window and notifications always work. |
| Appearance | ComboBox: Follow system · Light · Dark | |
| Name of this computer in conflict copies | text field (default: the first label of the host name, such as "laptop") | Shown in the names of conflict copies, such as "Recipes (conflict, laptop, 2026-12-15).md". Other people who share the folder can see it. |
| Quit my-drive | Secondary button **Quit** | Stops syncing and closes this window until you open my-drive or log in again. |

If the desktop refuses start at login (Background portal), the switch goes back off and a line
under it reads "Your desktop didn't allow my-drive to start at login. You can allow it in your
desktop's settings for background apps."

**Every answer of the desktop** (2026-12-22, M6; `AutostartError` in `crates/desktop`). The line
stands under the switch (`caption`; `warning` icon where it says so) and stays until the switch is
used again or the state changes. my-drive syncs the same while it runs, whatever the answer.

| Answer | Switch | Line |
| --- | --- | --- |
| Asked, no answer yet | where it was, busy | after 2 seconds: "Waiting for your desktop's answer. It may be asking you in a window of its own." |
| `Denied` | off | the sentence above, `warning` |
| `Unanswered` (5 minutes) | where it was | Your desktop didn't answer. If it still asks, answer there and this changes by itself; otherwise try again. |
| `NotTurnedOff` | on | my-drive couldn't turn this off, because your desktop doesn't let it run in the background. Turn it off in your desktop's settings for background apps. |
| `OnForEveryone` | on, disabled | Turned on for every user of this computer by its administrator. |
| `Masked` | off, disabled | The service my-drived is blocked (masked) on this computer, so it can't start by itself. |
| `Systemd` unavailable | off, disabled | This system has no systemd for your user, which my-drive needs to start at login. Open my-drive after you log in, or start my-drived from your desktop's autostart settings. |
| `NotInstalled` | off, disabled | This is a development build. Start at login works once my-drive is installed. |
| `NoEffect`, `Portal`, anything unknown | where it was | This couldn't be changed. **Show details** · **Try again** |
| `Untold` (the desktop doesn't say) | what was last set | none |

There is no notification setting: GNOME and Plasma both let the user silence an app's
notifications in their own settings.

### 9.3 Sync

**Network**

| Row | Control | Description |
| --- | --- | --- |
| Pause large transfers on metered networks | Switch (on) | Files over 10 MB wait for an unmetered network. Small changes still sync. |
| Limit download speed | Switch (off) + number field "KB/s" (enabled when on, default 1000) | |
| Limit upload speed | Switch (off) + number field "KB/s" (default 500) | |

Number fields apply on Enter or when focus leaves; outside 10–1,000,000 they show "Enter a number
from 10 to 1,000,000." and keep the previous value. A KB is 1024 bytes. Accessible names "Download
limit, kilobytes per second" and "Upload limit, kilobytes per second".

**Safety** (the section the safety stop links to)

Description above the card: "When one sync would delete more than either of these, my-drive
deletes nothing and asks you first. It also always stops when your OneDrive folder itself
disappears (for example a disk that isn't connected) or OneDrive suddenly looks empty. These checks
can't be turned off."

| Row | Control | Description |
| --- | --- | --- |
| Share of your files | number field, "%", default 30, range 1–90 | of the files in your OneDrive folder |
| Number of files | number field, default 500, range 1–10,000 | in one sync |

Out of range: "Enter a number from 1 to 90." / "Enter a number from 1 to 10,000.", the previous
value kept. Quiet button **Restore defaults** under the card (toast "Safety limits restored ·
Undo", a pending change).

**Skipped files**

Description: "Files and folders matching these are neither uploaded nor downloaded. Nothing is
deleted: copies that already exist stay where they are, on this computer and on OneDrive."

**Ignoring is never a deletion.** A newly ignored item stays on both sides exactly as it is; my-drive
only stops syncing it. Removing a pattern makes matching files sync again, so they may be uploaded.

- One row per pattern: the pattern (plain text), an icon button **Remove** (accessible name
  "Remove {pattern}"). Removing shows the toast "Files matching {pattern} will sync again. ·
  Undo" (a pending change).
- Below: a text field (placeholder "Add a name or pattern, such as *.tmp or node_modules") and a
  secondary button **Add** (Enter adds). Invalid: "This pattern can't be used: {reason}."
  Duplicate: "This pattern is already in the list." Too long (over 1,024 bytes): "This pattern is
  too long." A line break is refused: "A pattern is one line." At 1,000 patterns the field is
  disabled with "The list is full: at most 1,000 patterns."
- A collapsed expander **Always skipped** lists the built-in patterns (editor temporary and lock
  files), read-only, with "my-drive always skips temporary and lock files of common editors."
- Pattern rules (under the field, `caption`): "`*` matches any characters, `?` one character, `**`
  any folders. A pattern without `/` matches a name anywhere; with `/` it matches a path from the
  top of the folder. End it with `/` to match folders only."
- Empty list: "No patterns yet. Only temporary and lock files are skipped."

### 9.4 Accounts

One card per account, in sidebar order. Card header: avatar, name (`heading`), "{email} ·
{personal account | work or school account}" (`caption`). Rows:

| Row | Control | Notes |
| --- | --- | --- |
| Name | text field | "Shown in the sidebar." Applies on Enter or focus out; spaces at the ends are trimmed. Empty: "Enter a name." Over 64 characters: "Use at most 64 characters." Control or text-direction characters: "A name can't contain control or text-direction characters." |
| Folder | the path, then secondary **Open** and **Move…** | |
| Folders on this computer | "{kept} of {total} folders", secondary **Choose folders…** | opens §8 |
| Storage | "{used} of {total} used" with a progress bar | |
| In the trash (2026-12-22, M3; shown from 1 MB) | "About {size}", secondary **Open trash** where the desktop can show it | "Older versions and removed files my-drive put there. my-drive never empties the trash; emptying it frees the space." |
| Advanced (expander) → Client ID | "Built-in" or this account's own ID, secondary **Change…** | per account |
| | danger quiet button **Sign out** at the card's foot | |

An account without a folder (2026-12-15) has no Folder and Folders on this computer rows; its
card holds Name, Storage, Advanced and Sign out. The Storage row shows what the Storage card does
(§5.5).

**Move…** opens the folder chooser to pick *where* the folder goes; the new path is the chosen
place plus the folder's current name ("Move ~/OneDrive into ~/Cloud" gives `~/Cloud/OneDrive`),
shown under the chooser's result before anything happens. The daemon checks it with the rules of
§7.4 (returning a check token, as there) and three more:
- the new path already exists: "{path} already exists. Choose another place.";
- the chosen place is the folder itself or inside it: "You can't move the folder into itself.";
- it is on another disk or another Btrfs subvolume (the rename fails with `EXDEV`): "Moving to
  another disk isn't possible yet. Sign out, add the account again and choose the new folder; your
  files stay where they are."
Otherwise the window sends the check token back, the daemon repeats every check, sync pauses, the
folder is renamed in one step (`renameat2` with `RENAME_NOREPLACE`), and sync resumes; toast "Moved
to {path}".

**Change client ID** (dialog, `dialogWidthWide`): title **Use your own client ID**. Body:
"Register an app in the Microsoft Entra admin center with these settings, then paste its
Application (client) ID below. It applies to {account} only." A list: "Supported account types:
accounts in any organizational directory and personal Microsoft accounts" · "Platform: Mobile and
desktop applications, redirect URI {redirect}" (the value the daemon uses, copyable) · "Allow
public client flows: Yes" · "API permissions (delegated): Files.ReadWrite.All, User.Read,
offline_access". Field **Application (client) ID** with the validation of §7.3. Caption: "You'll
sign in again with the new ID, as {email}. Until that works, my-drive keeps using the current
sign-in." (2026-12-15: the earlier "keeps syncing" promised syncing to accounts that have no folder.)
Buttons: quiet **Use the built-in ID** (left, shown when an own ID is set), **Cancel**, primary
**Save and sign in**. The sign-in then runs inside the dialog with the states of §7.3, including
"That's a different account"; the stored sign-in and ID are replaced only when the new sign-in
succeeds as the same account.

**Sign out** (dialog): title **Sign out of {account}?** Body: "my-drive stops syncing {path}. The
files stay on this computer and on OneDrive; nothing is deleted." For an account without a folder
(2026-12-15): "my-drive forgets this account and deletes its sign-in from your password store.
Nothing on OneDrive changes." When changes are waiting to
upload, a warning line: "{n} changes haven't been uploaded yet. They stay in the folder but won't
reach OneDrive." Buttons **Cancel** (focused), **Sign out** (danger). Signing out cancels the
account's pending changes (§4.5), stops any sign-in running for it, and deletes its key from the
password store. The only files it
removes are the engine's own unfinished temporary downloads: those recorded in its database whose
identity still matches the record. Nothing else in the folder is touched.

**Why a dialog and not Undo** (2026-12-15): settings values are undone from a toast, but signing
out deletes the sign-in from the password store at once, and getting it back takes the browser;
holding a deleted sign-in alive for an Undo window would keep a key the user asked to remove.
Nothing at Microsoft is revoked: Microsoft offers no per-app revocation for a public client, and
revoking sign-in sessions would sign the user out on every device. The key is deleted and the copy
in the daemon's memory zeroised.

**While it runs** the action button reads "Signing out…" and both buttons are disabled. When the
keyring is locked, the daemon asks the Secret Service to unlock it (one prompt at a time, §4.5) and
the dialog shows title **Unlock your keyring**, body "my-drive needs your keyring unlocked to delete
the sign-in. Unlock it in the window your desktop opened.", a spinner (accessible name "Waiting for
your keyring") and **Cancel**, which leaves the account as it was. Under **Cancel**, the line of
§7.3 (2026-12-15): "If you cancel, your desktop's window stays open; close it there." my-drive
never closes the store's window (§7.3), and what the user answers there still counts: a keyring
unlocked there stays unlocked, and a store that was asking to allow the deletion may still carry
it out; the account then stays and shows as signed out, and signing out again finishes it. A store
that shows no keyring at all (KeePassXC with its database closed) is handled the same way: the
daemon asks it to open one and the dialog shows these texts. When the keyring stays locked or
the password store can't be used, the dialog shows title **The sign-in couldn't be deleted**, body
"{Your keyring is still locked. | No password store is running. | Your password store isn't
answering. | Your password store has no default keyring.} Try again, or remove {account}
now: my-drive deletes its sign-in from the password store the next time it can reach it." (the
four sentences answer `KeyringStillLocked`, `NoSecretStore{not_running}`,
`NoSecretStore{not_answering}` and `NoDefaultKeyring`, §9.7). Buttons
**Cancel**, **Remove anyway** (quiet, danger), **Try again** (primary, focused). **Remove anyway**
removes the account at once and the daemon keeps the account's id on a list of sign-ins to delete,
which it works through whenever the store answers (at start, when a collection unlocks, when a
Secret Service appears); the key is never left without that entry. The list takes no new entry at
10,000 (2026-12-22): **Remove anyway** then ends in `failed`, nothing is removed, and the details
say the list is full. Giving up an older entry instead would leave its key behind unnoticed.

**When the keyring is open but holds no sign-in** (2026-12-22). The sign-out ends in `ok` and the
account leaves, as the user asked. The daemon cannot tell a sign-in deleted elsewhere from one in
another, closed keyring, so it puts the account on the same list and deletes the sign-in should
that keyring open. The entry has no end by age: Microsoft gives no lifetime for the sign-ins of
personal accounts, and a list that forgets would leave a working key behind (ARCHITECTURE §4). The
same goes for a sign-in the user may still let the password store save, at a window of its own left
open when a sign-in was cancelled: the sign-out is `ok`, and what that window saves later is
deleted again. The dialog and the toast say nothing of it: there is nothing for the user to do, and a
warning would be wrong most of the time.

**Every step and result of the dialog** (2026-12-15). `SignOut` returns an id at once; the dialog
then follows `SignOutProgress` (ARCHITECTURE §4, "The interface in M1"), which only this window's
connection receives:

| The daemon sends | The dialog shows | Buttons |
| --- | --- | --- |
| (the call returned an id; nothing else yet) | the confirmation, its action reading "Signing out…", both buttons disabled | — |
| `waiting_for_keyring` (the keyring is locked, or the store shows no keyring and was asked to open one) | **Unlock your keyring**, as above, spinner, the line under **Cancel** | **Cancel** (`CancelSignOut`) |
| `finished` `ok` | closes; **Afterwards** below | — |
| `finished` `keyring_still_locked` (the user dismissed or closed the store's window, or opened no keyring) | **The sign-in couldn't be deleted**, "Your keyring is still locked." | Cancel, Remove anyway, **Try again** |
| `finished` `no_secret_store` `not_running` / `not_answering` | **The sign-in couldn't be deleted**, "No password store is running." / "Your password store isn't answering." | Cancel, Remove anyway, **Try again** |
| `finished` `no_default_keyring` | **The sign-in couldn't be deleted**, "Your password store has no default keyring." | Cancel, Remove anyway, **Try again** |
| `finished` `cancelled` | closes, after the user's own **Cancel**; the account stays as it was, no toast | — |
| `finished` `failed` (the account list couldn't be saved; or, 2026-12-22, the list of sign-ins to delete is full, which the details say) | **Couldn't sign out of {account}**, "Nothing was changed: my-drive couldn't save its list of accounts on this computer, so {account} stays as it was. Try again; if it happens again, copy the details and report the problem." | Cancel, **Try again**; Report a problem beside Show details |
| `finished` with a result this window doesn't know (a newer daemon) | if the account has left `ListAccounts`, as `ok`; otherwise **Couldn't sign out of {account}**, "my-drive couldn't finish signing out. The details below say what it was." | Cancel, **Try again** |
| the call itself answers `Busy` (the account is being signed out already, from another my-drive window or the command line) | **{account} is busy**, "Another my-drive window or the command line is signing out of this account already. When it's done, the account leaves this list." | **Close** |

- **Try again** sends `SignOut` again with the same choice (`refuse`, or `defer` after **Remove
  anyway**); **Remove anyway** sends `defer`. A `failed` after **Remove anyway** shows the same
  "Couldn't sign out" state: nothing was removed and nothing queued.
- **Show details** (a quiet expander, §7.3) is on every state but the confirmation, the waiting
  state and `ok`. Its text is the daemon's `details` when it sends one (`failed` does: "my-drive
  error: local_failure" and what failed); otherwise the window writes "my-drive error: {result}"
  and, when there is one, "Reason: {reason}" on the next line (`keyring_still_locked`,
  `no_secret_store` with `not_running` or `not_answering`, `no_default_keyring`, `busy`), so a
  copied report names the case.
- A sign-out only removes: a `failed` result never leaves half an account (ARCHITECTURE §4,
  "Changes cut short"). Signing in again is not offered from this dialog.
- Focus: on **Try again** in the error states, on **Close** in the busy state, on **Cancel** while
  waiting. The new title and its first sentence are announced (polite).

**Afterwards** Settings › Accounts stays open: the card leaves, and focus moves to the next card's
Name field (the previous card's when it was the last). When no account is left, the welcome page
shows (§7.2), with focus on **Add account**. Toast "Signed out of {account}" in both cases.

The password store item of an account is labelled "my-drive: OneDrive sign-in for {email}"
(2026-12-15), so the user can tell it apart in Seahorse or KWalletManager; its attributes are the
core's choice (ARCHITECTURE §8).

**Empty**: no accounts: "No accounts yet." with primary **Add account**.

### 9.5 About

- my-drive {version}, "{Installed as a Flatpak | Installed from a package}" (`caption`). When the
  background service reports another version (an update while it kept running), one more
  `caption` line (2026-12-15): "The background service is version {version}. It updates when you
  log out and back in." Both versions follow the shape rule of §4.5.
- "Free software under the GNU GPL, version 3 or later. No ads, no tracking, no server of ours."
- Links: **Source code**, **Report a problem** (open the project's fixed addresses through the
  OpenURI portal; the address is the link's tooltip and accessible description), **Third-party
  licences** (a dialog listing bundled components and their licences: Qt, Inter, Lucide, the Rust
  crates).
- Group **Diagnostics**: row "Save diagnostics", description "An archive to attach to a problem
  report. You see what's in it before it's saved; my-drive never sends anything.", secondary
  **Save diagnostics…**.

**Save diagnostics** (dialog, `dialogWidthLarge`): title **Save diagnostics**; "Preparing…" with a
spinner while the daemon builds it; then "The archive holds:" and its files with sizes
(`version.txt`, `system.txt`, `settings.toml`, `log.txt`…), each expandable to a read-only,
scrollable plain-text preview. Check box **Include file, folder and account names**, off, with
"Adds file and folder names, account names and email addresses. Helps when one file won't sync;
anyone who gets the archive can read them." Ticking it rebuilds the preview.

- **Names** (replaced by placeholders unless the box is ticked): file and folder names, sync folder
  paths (anywhere, in or outside home), account names, email addresses, Microsoft's free-text
  messages, ignore patterns, and conflict copy names.
- **Always replaced**, ticked or not: item, tenant and drive IDs, host names, this computer's name
  (and the conflict-copy name of §9.2), and your user name in paths. A final pass then removes
  anything shaped like a token or a pre-authenticated address (ARCHITECTURE §10), and a test
  plants a fake token in every source to prove the archive never holds it.
- **Never included**: environment variables, the machine id, the state database, and anything from
  the password store.
- The preview id is bound to the window's bus connection; only that window can save it.

Buttons **Cancel**, primary **Save…** (the desktop's save dialog,
suggested name `my-drive-diagnostics-{date}.tar.gz`). Toast "Diagnostics saved · Show in folder".

### 9.6 Keyboard and accessibility

Tab order: tab row → controls in reading order. Each row's control takes the row's label as its
accessible name and the description as its accessible description. Switches use Qt's switch role
where the Qt version has one, otherwise check box. The tab row has role `PageTabList`.

### 9.7 What the daemon provides

| Kind | Name | Caller | Carries |
| --- | --- | --- | --- |
| property | `Settings` | any | `{start_at_login, show_tray, appearance, conflict_device_name, pause_on_metered, download_limit?, upload_limit?, safety_percent, safety_files, ignore_patterns}`, with change signals |
| method | `SetConflictDeviceName(name)` | own | 1–64 characters, trimmed, no `/`, control or text-direction characters (the errors of the account name field), and none of the characters OneDrive forbids in names (`" * : < > ? \ \|`), no trailing space or dot; the host-name default is cleaned the same way |
| method | `SetStartAtLogin(bool)` | any | `Ok` or one of §9.2's answers by its code (2026-12-22; before, only `RefusedByDesktop`), with `details`; a later answer arrives as a change of `Settings` |
| method | `SetShowTray`, `SetAppearance`, `SetPauseOnMetered`, `SetDownloadLimit(kbps?)`, `SetUploadLimit(kbps?)` | any | range-checked in the daemon |
| method | `SetSafetyLimits(percent, files)`, `RestoreSafetyDefaults(grace)` | own | 1–90 %, 1–10,000; the second returns a pending change id |
| method | `ValidateIgnorePattern(text)` | any | `Ok \| Invalid{reason} \| TooLong \| HasLineBreak \| ListFull` (at most 1,024 bytes, 1,000 patterns) |
| method | `AddIgnorePattern(text)` | own | the same checks |
| method | `RemoveIgnorePattern(text, grace)` | own | a pending change id |
| property | `BuiltinIgnorePatterns` | any | read-only list |
| method | `RenameAccount(account, name)` | own | 1–64 characters after trimming, no control or text-direction characters; `Invalid{reason}` with the wording of §9.4 |
| method | `CheckMoveTarget(account, parent_path)` | own | the results of `CheckSyncRoot` plus `TargetExists`, `IntoItself`; `Ok{target, check_token}` |
| method | `MoveSyncRoot(account, check_token)` | own | repeats every check; `Changed`, `OtherDisk` (`EXDEV`), `Ok` |
| method | `SetClientId(account, id?)` | own | starts a sign-in for that account; `DifferentAccount` as in §5.4; no `id` means the built-in one (also **Sign in with the built-in ID**, §5.2); the error `Busy` as `ReauthenticateAccount` (2026-12-15) |
| method | `SignOut(account, when_store_unreachable: refuse\|defer)` | own | cancels pending changes and any running sign-in for the account, deletes the key, removes only the engine's recorded temporary downloads whose identity matches. The account is marked "signing out" before the key is deleted and its record removed after, so a sign-out cut short finishes at the next start. With `refuse`: `Ok`, `KeyringStillLocked`, `NoSecretStore{reason: not_running\|not_answering}` or (2026-12-15) `NoDefaultKeyring` (nothing changed; the four sentences of §9.4). With `defer` (**Remove anyway**): `Ok` once the account is gone, its key deleted or queued for deletion (§9.4). With either (2026-12-15): `Cancelled` after `CancelSignOut`, `Failed` with `details` when the account file couldn't be written (nothing changed), and the error `Busy` when the account is being signed out already; the table "Every step and result of the dialog" in §9.4 |
| property | `AccountDetails(account)` | any | `{path?, kept_folders?, total_folders?, client_id: builtin\|own(id), unuploaded_changes?}`; the folder fields are absent while the account has no folder; storage is `AccountStorage` (§5.4) |
| property | `RedirectUri` | any | for the client ID help |
| method | `PrepareDiagnostics(include_names)` | own | a preview `{id, files: [{name, size, text}]}` |
| method | `SaveDiagnostics(preview_id, fd)` | own | the window passes the file the save dialog returned |
| method | `Quit()` | own | announces `Quitting`, then stops (§4.5) |
| property | `Version`, `InstallKind` | any | |

## 10. Conflicts and files that can't sync

### 10.1 Layout

Sub-page of an account, opened from the account page's banner, an activity row ("Conflict · both
kept"), or a notification. Top: **Back**, caption "{Account}", title **Conflicts**, body "These
files changed in two places. Both copies were kept; choose one only if you want to." At the right
of the title, secondary **Keep both for all** (marks every conflict reviewed; toast "Marked {n}
conflicts as reviewed · Undo").

One card per conflict, newest first:

```
┌ [file icon] Recipes.md                                   in Notes ────────────────┐
│ ┌ OneDrive version ─────────────────┐  ┌ This computer's version ──────────────┐ │
│ │ Recipes.md                         │  │ Recipes (conflict, laptop,            │ │
│ │ Changed 15 Dec 2026, 10:24 by Alex │  │   2026-12-15).md                      │ │
│ │ 12 KB                              │  │ Changed 15 Dec 2026, 10:21 on this    │ │
│ │ [Show in folder]  Keep only this   │  │   computer                            │ │
│ └────────────────────────────────────┘  │ 14 KB                                 │ │
│                                          │ [Show in folder]  Keep only this      │ │
│                                          └───────────────────────────────────────┘ │
│                                                                   [Keep both]      │
└────────────────────────────────────────────────────────────────────────────────────┘
```

- Card title row: file icon, the original name (`heading`), "in {folder}" (`caption`).
- Two equal columns (stacked in the narrow layout), each a box with 1 px `line`, `radiusControl`,
  padding `space3`: label (`caption` 600, `muted`) **OneDrive version** / **This computer's
  version**; the name the copy has now (`body`, middle-elided); "Changed {date, time} by {person}"
  for OneDrive (person from the provider, plain text; "by someone else" when unknown) and
  "Changed {date, time} on this computer" for the local copy; size. Buttons: secondary **Show in
  folder** (selects the file in the file manager), quiet **Keep only this**.
- **my-drive opens no file, only its folder** (2026-12-22; before, an **Open** button for files that
  are not programs): the user opens it from there, with the program and the warnings of their
  desktop.
- Card foot: secondary **Keep both** (marks this one reviewed; the card leaves the list).

**Files that can't sync** have a page of their own since 2026-12-22 (§10.6; before, a second section
of this one). The table gives the wording of each reason.

| Reason | Wording (then the fix as a second sentence) |
| --- | --- |
| Character OneDrive forbids | The name has a character OneDrive doesn't allow: {characters}. Rename it, and it will sync. |
| Name OneDrive forbids | OneDrive doesn't allow this name. Rename it, and it will sync. |
| Leading or trailing space | The name starts or ends with a space. Rename it, and it will sync. |
| Differs only in capitals | Another file here has the same name with different capitals: {other}. Rename one of them. |
| Not valid text | The name isn't valid text (not UTF-8). Rename it, and it will sync. |
| Symbolic link | Links aren't synced. The file it points to isn't affected. |
| Special file | Sockets, pipes and device files aren't synced. |
| In a folder you don't sync | It's in a folder you chose not to sync, so it stays only on this computer. Move it elsewhere, or check that folder in Choose folders. |
| Local folder named like an unsynced OneDrive folder | This folder has the same name as a OneDrive folder you chose not to sync, so it isn't uploaded. Rename it, or check that folder in Choose folders. |
| Name my-drive reserves | OneDrive has a name my-drive uses for its own temporary files. Rename it on OneDrive. |
| Name from OneDrive too long | The name on OneDrive is too long for Linux. Rename it on OneDrive. |
| Path too long | The folder path is too long for Linux. Move it higher up on OneDrive. |
| Name from OneDrive not allowed here | The name on OneDrive can't exist on Linux ({detail}). Rename it on OneDrive. |
| Trash refused | It couldn't be moved to the trash, so it was left in place. Delete it yourself if you meant to. |
| Unreadable | You don't have permission to read it. |

### 10.2 Actions and what they do

- **Keep both**: nothing moves; the conflict is marked reviewed. This is the default: a conflict
  that is never reviewed is still safe.
- **Keep only this** on the OneDrive version: the local conflict copy goes to the trash, and its
  uploaded twin on OneDrive goes to the recycle bin. Toast: "Kept the OneDrive version. The other
  copy is going to the trash and the OneDrive recycle bin. · Undo".
- **Keep only this** on this computer's version: the conflict copy takes the original name (so
  OneDrive records it as a new version of the same file, keeping its history); the file it replaces
  goes to the trash, and the conflict copy's twin on OneDrive goes to the recycle bin. Toast: "Kept
  this computer's version under the original name. The other copy is going to the trash and the
  OneDrive recycle bin. · Undo".
- All three are pending changes (§4.5); nothing changes before the grace ends.
- Each conflict carries a **generation** (each local copy's identity, size and modification time,
  and the OneDrive copy's eTag). The action sends the generation it was shown; the daemon checks it
  when the action is sent **and again when the grace period ends**. If either copy changed, the
  action is refused, nothing moves, the line "This file changed since it was listed. Look at it
  again." shows on the card, and the card refreshes.
- If the trash refuses the copy that should go, both copies stay, the conflict stays in the list
  with the line "The other copy couldn't be moved to the trash, so both are still here.", and the
  file appears under "Files that can't sync" with the reason "Trash refused".

### 10.3 States

- **Loading**: a spinner in place of the list.
- **Empty**: icon, **No conflicts**, "When a file changes in two places, my-drive keeps both copies
  and lists them here."
- **Error**: "Couldn't read the list of conflicts." with **Try again**.

### 10.4 Keyboard and accessibility

Each card is a group (accessible name "Conflict: {name} in {folder}"); Tab moves through Show in
folder, Keep only this (OneDrive), Show in folder, Keep only this (this computer), Keep both, then
the next card. Up and Down move between cards. The buttons' accessible names carry the side: "Show
the OneDrive version in its folder",
"Keep only the OneDrive version", and so on. Ctrl+Z undoes while the toast shows.

### 10.5 What the daemon provides

| Kind | Name | Caller | Carries |
| --- | --- | --- | --- |
| property | `Conflicts(account)` | own | `[{id, generation, original_name, folder, remote: {name, size, modified, modified_by?}, local: {name, size, modified}}]` (own: `modified_by` comes from OneDrive) |
| method | `ResolveConflict(id, generation, KeepBoth)`, `MarkAllReviewed(account, grace)` | any | KeepBoth moves nothing; the second returns a pending change id |
| method | `ResolveConflict(id, generation, KeepRemote \| KeepLocal, grace)` | own | a pending change id; `Changed` when the generation differs, now or when the grace ends; `TrashRefused` |
| method | `SyncIssues(account)` (2026-12-22, replaces `Unsyncable`) | any | `{groups: [{group, class: fix\|waiting\|info, count, oldest_at?, retry_at?}]}`: counts only, no names |
| method | `SyncIssueItems(account, group, after?, limit ≤ 500)` | own | `{items: [{id, name, folder, reason, detail?, local: bool, since, retry_at?}], more}` (own: it names files that exist only on OneDrive); includes what `ListUnusableItems` lists |
| method | `RetrySyncIssues(account, group)` | any | tries the group's files in the next cycle; never sooner than Microsoft allows |
| method | `DismissSyncIssues(account, group)` | own | for "Only on this computer" and the Live Photos banner; back when a new file joins |
| method | `ShowInFolder(account, relative_path, activation_token)` | any | the daemon resolves the path inside the folder (no links followed), then the portal's `OpenDirectory` with the file's fd; without the portal, `org.freedesktop.FileManager1.ShowItems`; the result as §5.8 |
| signal | `ConflictsChanged(account)`, `SyncIssuesChanged(account)` | | |

Names from the provider (files, folders, people) arrive as raw strings; the window's Rust side makes
the display string (§14: the escaped set, isolates inside sentences) and QML draws it as plain
text.

### 10.6 The page "Files that can't sync" (2026-12-22)

A sub-page of the account, opened from the banner, "2 files wait", the notification or the activity
list. Top: **Back**, caption "{Account}", title **Files that can't sync**, body "Everything else
syncs. my-drive doesn't delete any of these files." Then up to three sections with a `heading`:
**To fix**, **Waiting**, **Good to know**; an empty one isn't shown.

Each section is a card of groups. A group is an expander: its title with the count (`body` 600), one
sentence saying what happens to the files and what to do (`caption`), its button at the right.
Opened, it lists the files in `rowHeight` rows: name, "in {folder}", the reason of the file where
the group has several (§10.1's wording, `caption`), and **Show in folder** when the file is on this
computer. It shows 50 and then **Show more**. The only group in "To fix" is open from the start.

**To fix**

| Group | Title | Sentence | Reasons (§10.1's rows and the core's) |
| --- | --- | --- | --- |
| `rename_here` | {n} names to change on this computer | OneDrive can't take these names, so the files are only on this computer. Rename them, and they sync. | character, forbidden name, outer space, only capitals, not valid text, longer than 255 characters, path longer than 400, name taken on OneDrive |
| `rename_there` | {n} names to change on OneDrive | This computer can't take these names, so the files are only on OneDrive. Rename them there, and they sync. | too long for Linux, path too long, not allowed here, reserved by my-drive, two items with one name in a folder (`SameName`: "Another item in this folder has the same name. Rename one of them on OneDrive."), `name` of `ListUnusableItems` |
| `name_taken_here` | {n} files are in the way | Something that doesn't sync, such as a link, has the name of a file on OneDrive. Move it away, and the file comes. | `TakenHere` |
| `like_unsynced` | {n} folders share a name with a folder you don't sync | They are only on this computer. Rename them, or check the folder in Choose folders. | `LikeExcluded` |
| `only_here` | {n} files are only on this computer | They are in folders you chose not to sync. Move them elsewhere to sync them. Button **Leave them here**: the group goes until another file joins it. | `InExcluded` |
| `unreadable` | {n} files or folders can't be read | You don't have permission to read them, or the disk reported an error. Nothing in them counts as deleted. | `Unreadable` |
| `too_large` | {n} files are too large | OneDrive takes files up to 250 GB. They stay on this computer only. | `TooLarge` |
| `no_permission` | {n} changes OneDrive doesn't allow | You can't change these files on OneDrive. Your versions stay on this computer. | `NoPermission` |
| `refused` | {n} files OneDrive refused | {OneDrive says these files hold malware. \| OneDrive didn't accept these files.} **Show details**. **Try again** | `Malware`, `Rejected`, `TooManyItems` |
| `not_as_listed` | {n} files don't arrive complete | What OneDrive sends isn't the file it lists, so my-drive didn't keep it. The files are on OneDrive; open them there. my-drive tries again when they change. | `ContentDiffers` without `try_later` |
| `still_here` | {n} files couldn't be removed or replaced | {They couldn't be moved to the trash. \| Their folder holds files that don't sync.} They were left in place; delete them yourself if you don't need them. | `Trash refused`, `HoldsUnsynced` |

**Waiting** (my-drive tries again by itself; no banner, no dot, no notification)

| Group | Title | Sentence |
| --- | --- | --- |
| `in_use` | {n} files are open in another program | They sync once they are saved and closed. |
| `changing` | {n} files keep changing | They sync once they haven't changed for a moment. |
| `locked` | {n} files are locked on OneDrive | Someone has them open or checked out. Your changes stay on this computer until then. |
| `try_later` | {n} files aren't ready on OneDrive | OneDrive is still working on them. my-drive tries again {in about an hour \| at {time}}. |
| `quota` | {n} files wait for space on OneDrive | They're safe on this computer. (The banner of §5.3 is louder than the group.) |

A file that has waited 24 hours moves to **To fix** in a group with the same title, and its sentence
begins "For more than a day now." with **Try again**. `quota` doesn't move; its banner is there from
the start.

**Good to know** (nothing to do; never a banner, except Live Photos once)

| Group | Title | Sentence |
| --- | --- | --- |
| `live_photo` | {n} Live Photos have only the still picture here | OneDrive sends only that part. The moving part is on OneDrive only, so don't delete the photos there if you want to keep it. |
| `as_served` | {n} files differ from what OneDrive stores | OneDrive changes some files as it sends them, protected Office files for example. They open as usual. If you edit one here, my-drive keeps your version as a second copy and leaves the one on OneDrive alone. |
| `not_supported` | {n} shared folders and notebooks aren't synced | my-drive doesn't sync these yet. They stay on OneDrive as they are. |
| `no_place` | {n} items have no place in your OneDrive | OneDrive lists them without saying where they belong, so my-drive leaves them alone. **Show details** (`folder`, `folder_missing`, `loop`, `too_deep`, `other_drive`) |
| `links` | {n} links aren't synced | The files they point to aren't affected. |
| `special` | {n} system files aren't synced | Sockets, pipes, and folders such as lost+found. |
| `other_disk` | {n} folders are on another disk | Another disk or a Btrfs subvolume begins there. my-drive syncs only the disk your folder is on. |

- A file is in one group: the first that fits, in the order of these tables.
- **States.** Loading: a spinner. Empty: `cloud-check`, **Everything syncs**, "Files that need your
  attention are listed here." Error: "Couldn't read the list." with **Try again**.
- **Changes while open.** A group whose last file was fixed leaves; the focus goes to the next group
  (polite: "{title}: done"). Opened groups and the scroll position stay.
- **Keyboard.** Tab goes through the groups and, in an open one, its rows' buttons; Space or Enter
  opens and closes a group; Up and Down move between rows. A group's accessible name is its title,
  its description the sentence, with the state `expanded`.

## 11. Notifications and the tray

### 11.1 Notifications

Sent by the daemon (notification portal in the Flatpak, `org.freedesktop.Notifications`
otherwise), only when the user is needed, and not while the window is focused on that account's
matching page (`ReportView`, §4.5). One notification per kind and account, replaced in place when it
updates; a burst becomes one ("{n} files…"). The default action opens the window on the matching
page.

- **Title (summary)**: always plain text; names in it have the §14 escapes and isolates, and the
  whole title is cut to 100 characters with "…".
- **Body**: `&`, `<` and `>` are escaped only when the notification server reports the
  `body-markup` capability (otherwise the text goes as it is, since the server will not parse it);
  names get the same escapes and isolates.
- **Actions**: a button press (`ActionInvoked`, or the portal's `ActionInvoked`) is accepted only
  from the current owner of `org.freedesktop.Notifications` or from the portal, and only for a
  notification the daemon sent.

| When | Title | Body | Button |
| --- | --- | --- | --- |
| Safety stop (this computer) | Syncing stopped to keep your files safe | {n} files would be deleted from OneDrive. Nothing was deleted. | Review |
| Safety stop (OneDrive) | Syncing stopped to keep your files safe | {n} files would be deleted from this computer. Nothing was deleted. | Review |
| OneDrive looks empty | Syncing stopped to keep your files safe | OneDrive suddenly looks empty. Nothing was deleted on this computer. | Review |
| Conflict | {name} changed in two places | Both copies were kept in {folder}. | Review |
| Conflicts (several) | {n} files changed in two places | Both copies of each were kept. | Review |
| Signed out | Sign in to keep syncing | Microsoft ended the sign-in for {account}. Your files are safe. | Sign in |
| Signed out, saved sign-in of another account (2026-12-15) | Sign in to keep syncing | The saved sign-in for {account} belongs to a different account. Your files are safe. | Sign in |
| Signed out for another reason (2026-12-15: sign-in missing, the organisation must approve, blocked by policy, permissions withdrawn, client ID refused) | the account page's title for it (§5.2) | Syncing stopped for {account}. Your files are safe. | Open my-drive |
| OneDrive replaced (2026-12-15) | Your OneDrive was replaced | Syncing stopped for {account}. Nothing was deleted. | Review |
| Password store problem (2026-12-15: not running, not answering, can't encrypt, no default keyring) | my-drive can't reach your password store | {account} can't sync until it can. | Open my-drive |
| Folder missing | Your OneDrive folder is missing | {path} isn't there. Nothing was deleted on OneDrive. | Open my-drive |
| Disk full (reworded 2026-12-22) | Not enough disk space | {account} waits until there is more space. Nothing was deleted. | Open my-drive |
| Files can't sync (2026-12-22: only "To fix" of §10.6, once the count has stood still for a minute; at most one a day, and only when files were added) | {n} files can't sync | Open my-drive to see why and what to do. | Review |
| No usable trash (2026-12-22, replaces one notification per refused file) | my-drive can't use the trash | Changes that replace or remove files wait. Nothing was deleted. | Open my-drive |
| OneDrive full (2026-12-22) | Your OneDrive is full | {n} files wait to be uploaded. They're safe on this computer. | Open my-drive |
| The folder: replaced, from another time, emptied, unmarked, others can write to it, unreadable, read-only (2026-12-22) | the page's title (§5.6) | Syncing stopped for {account}. Nothing was deleted. | Open my-drive |
| OneDrive not found, the record unusable, a newer my-drive needed, folders to check (2026-12-22) | the page's title (§5.6) | Syncing stopped for {account}. Your files are safe. | Open my-drive |
| Nothing synced for 24 hours though the computer was online, for a reason of Microsoft's or my-drive's (2026-12-22; once until it syncs again) | {account} hasn't synced since yesterday | my-drive keeps trying. Your files are safe. | Open my-drive |

No notification for: a finished sync, downloads and uploads, a successful sign-in, going offline;
and (2026-12-22) a disk that isn't connected, files that wait, everything under "Good to know", and
the watch limit, which slows my-drive down but needs nobody (its banner stays, §5.3).

### 11.2 The tray

Where the desktop shows StatusNotifierItems (Plasma, Xfce, Cinnamon, most bars; not stock GNOME):

- **Icon**: a cloud outline; with an up arrow while syncing, a pause mark when paused, "!" when an
  account needs attention; monochrome, as tray icons are on both Plasma and the GNOME extensions.
- **Left click** opens the window (raises it if open).
- **Menu**: a header "my-drive" (bold) with the overall state below it ("Syncing · 3 files", "Up to
  date", "Paused", "Needs attention"), a separator, **Open my-drive**, **Pause syncing** /
  **Resume syncing** (all accounts), **Open {account} folder** (one per account), a separator,
  **Quit**. The desktop draws the menu.

## 12. Components

All in `app/qml/Controls/`, built on Qt Quick Templates; every state from `Theme`. Common to all:
disabled = `disabledOpacity`, no hover; focus = `focusRing`; hover and pressed = the overlays over
the control's own fill; minimum target `pointerTarget`; text is plain text.

| # | Control | Look | States and notes |
| --- | --- | --- | --- |
| 12.1 | **Button, primary** | `accent` fill, `textOnAccent` text, `body` 600, `controlHeight`, padding 0 `space4`, `radiusControl` | hover `accentHover`, pressed `accentPressed`; one per view, the default action (Enter) |
| 12.2 | **Button, secondary** | `field` fill, 1 px `lineStrong`, `text` | hover/pressed overlays |
| 12.3 | **Button, quiet** | no fill, `textSoft`, padding 0 `space3` | overlays on hover/pressed; a **danger** variant uses `danger` text |
| 12.4 | **Icon button** | `pointerTarget` square, `iconSmall` `textSoft`, no fill | tooltip and accessible name always |
| 12.5 | **Switch** | `switchTrack`, `radiusSwitch`; `switchThumb` at `switchInset` | on: `accent` track, `textOnAccent` thumb; off: `control` track, `surface` thumb; the label toggles it too; Space toggles; thumb slides (§13) |
| 12.6 | **CheckBox** | `checkBox`, `radiusCheck` | unchecked: `checkBoxBorder` `control` border on `field`; checked: `accent` fill, `textOnAccent` check mark; partly: `accent` fill, `textOnAccent` dash; the label and its row are the target; Space toggles |
| 12.7 | **TextField** | `controlHeight`, `field` fill, 1 px `control` border, `radiusControl`, padding 0 `space3`, placeholder `muted` | focused: 2 px `accent` border (the ring); error: `danger` border and a message line under it linked as the accessible description; read-only: `subtle` fill, no border; keeps its own Ctrl+Z |
| 12.8 | **ComboBox** | as TextField with a chevron at the right | popup: `surface`, `shadow`, `radiusControl`, rows `treeRowHeight`, selected row `selected` with a check mark; Up/Down change the value without opening, Alt+Down or Space opens |
| 12.9 | **ProgressBar** | `progressHeight` track `line`, `radiusProgress`, fill `accent` | indeterminate: a 30 % segment sliding (still with reduced motion); the storage bar takes its colour from the level of §5.5: `warning` from 90 %, `danger` when full or over the limit (then drawn full) |
| 12.10 | **Toast** | inverted: fill `text`, text `surface`, the action in the other theme's `link`; `radiusDialog`, `shadow`, padding `space3` × `space4`, width `min(toastMaxWidth, pane − 2×space4)`, bottom centre, `space4` above the edge | shows for `undoGrace`; hovered or focused, the window holds the pending change (§4.5); one at a time (a newer toast commits the older one's change); reachable by F6 and last in Tab order; Undo also on Ctrl+Z; announced politely to screen readers; **while a screen reader is active, an Undo toast stays until dismissed** (the daemon still applies the change at `undoHoldLimit`, and the toast then says "Done" without Undo) |
| 12.11 | **Banner** | inside the page, full width, `radiusCard`, 1 px tint line, tint fill, `icon` in the state colour, `body` `text`, action as quiet button at the right | info (accent), warning, error (danger), success; not dismissible while the condition holds |
| 12.12 | **Card** | `surface`, 1 px `line`, `radiusCard`, padding `space4` | a card that is a recommended choice (safety stop) takes `successTint` / `successLine` |
| 12.13 | **ListItem** | `rowHeight` (two lines) or `rowHeightCompact`; `chip` (`subtle`, `radiusChip`) with an `iconSmall` icon; name `body` 600, second line `caption` `muted`; trailing columns `small` | rows divided by 1 px `divider`; hover overlay; selected `selected`; navigation lists (sidebar) select on focus, others on Enter |
| 12.14 | **Dialog** | sheet over `scrim`, centred on the window, `surface`, `radiusDialog`, `shadow`, width `min(dialogWidth…, window − 2×space6)`, padding `space6`; title `dialogTitle`; buttons right-aligned, Cancel then action, `space2` apart; the body scrolls when tall | focus trapped; Esc = Cancel; Enter = the action unless it is destructive (then Enter does nothing until it is focused); opens on the first field, or on Cancel when the action is destructive; never focuses a destructive button by default, and ignores keys for 500 ms (a `Theme` duration, added with the control) after the window was activated from outside (another start, a notification), so keys typed for another window cannot confirm it (2026-12-15, the security review) |
| 12.15 | **TreeView row** | §8.1 | §8.6, §8.7 |
| 12.16 | **Expander** | quiet button with a chevron that turns 90° | Space/Enter toggle; `expanded` exposed |
| 12.17 | **Spinner** | `spinnerSmall` or `spinnerLarge`, a 2 px `accent` arc | one turn per `spinnerTurn`; reduced motion: a still ring, the text beside it does the talking |
| 12.18 | **TabBar** | text tabs, `body` 600, active tab `text` with a `tabUnderline` `accent` underline, inactive `muted` | Left/Right move, Ctrl+PageUp/PageDown from anywhere on the page |

## 13. Motion

Short and calm, never decorative.

| Token | Value | Use |
| --- | --- | --- |
| `fast` | 100 ms | colour changes: hover, press |
| `base` | 160 ms | switch thumb, expander, check mark |
| `slow` | 220 ms | page change, dialog and toast in and out |
| `spinnerTurn` | 1000 ms | one spinner turn |
| `easeIn` / `easeOut` | in-cubic / out-cubic | leaving / entering |
| `slideDistance` | 8 px | page changes slide this far in the direction of travel, with a cross-fade |
| `dialogScaleFrom` | 0.98 | dialogs fade and scale up from this |

**Reduced motion**: read from the Settings portal (`org.freedesktop.appearance` `reduced-motion`;
where a portal does not have it, GNOME's `enable-animations` and Plasma's `AnimationDurationFactor`
through the same portal). When reduced: no slides, scales or spins; colour changes and cross-fades
only, at `fast`; indeterminate progress and spinners stand still.

## 14. Text, names, numbers

- **Plain text always**: file, folder, account and people names and the provider's messages are
  drawn with `Text.PlainText` (ARCHITECTURE §10).
- **Escaped characters**: exactly U+202A–U+202E (bidirectional embeddings and overrides),
  U+2066–U+2069 (bidirectional isolates), U+2028 and U+2029 (line and paragraph separators), the
  C0 controls (U+0000–U+001F), DEL (U+007F) and the C1 controls (U+0080–U+009F) are shown as
  `\u{XXXX}` (the logs escape more, for example zero-width characters and backslashes; that is
  the log formatter's rule, ARCHITECTURE §12, not the interface's), by the window's Rust side before QML sees them
  (and by the daemon in notifications and logs). The marks LRM (U+200E), RLM (U+200F) and ALM
  (U+061C) are left alone: they cannot reorder text outside the name.
- **Isolates**: every name placed inside a sentence ("{name} changed in two places") is wrapped in
  FSI (U+2068) … PDI (U+2069), so a right-to-left name cannot reorder the words around it. A name
  that stands alone in its own label needs none. The order is fixed: a name is escaped first and
  wrapped second, and nothing escapes the finished sentence, so our own isolates stay isolates.
- **Eliding**: file names and paths elide in the middle (the extension and the last folder stay);
  other text at the end. The full text is the tooltip and the accessible name.
- **Paths** show the home folder as `~`.
- **Sizes**: 1024-based, labelled bytes, KB, MB, GB, TB; at most one decimal, and a trailing ".0" is
  dropped ("512 bytes", "12 KB", "1.2 MB", "312 GB", "1 TB"); tabular figures. Speeds use the same
  KB (1024 bytes per second). This is what OneDrive shows: a 1 TB plan is 1,099,511,627,776 bytes
  and the free plan 5,368,709,120, which OneDrive calls "1 TB" and "5 GB"; decimal units would
  read "1.1 TB" and "5.4 GB" and contradict the plan, and IEC labels (GiB) would match neither
  OneDrive nor what users read elsewhere. Exactly (2026-12-15):
  - under 1024 bytes: "{n} bytes" ("1 byte"), with thousands separators;
  - otherwise the largest of KB (2¹⁰), MB (2²⁰), GB (2³⁰), TB (2⁴⁰), PB (2⁵⁰) that is at most the
    value; the value in that unit is written with one decimal below 10 and as a whole number from
    10, then a trailing ".0" is dropped;
  - rounding depends on what the figure means: space **used** and space **free** are rounded down,
    totals (a plan's size, a file's size) to the nearest (half away from zero), and an amount
    **over** a limit up; when rounding reaches 1024 in a unit, the next unit is used ("1 TB", not
    "1,024 GB"); rounding down never leaves a unit (1,023.9 GB used reads "1,023 GB");
  - the unit is chosen once per figure, so "{used} of {total}" may mix units ("312 MB of 5 GB").
- **Numbers are written the English way whatever the system locale** (2026-12-15): "." for
  decimals and "," for thousands, like the rest of the English text.
- **Counts**: with thousands separators ("1,204 files"); singular and plural written out ("1 file",
  "2 files").
- **Times**: in lists relative ("now", "2 min", "1 h", "Yesterday", then "12 Dec"); in conflicts and
  details absolute ("15 Dec 2026, 10:24", in the system's 12 or 24 hour clock). "Checked 2 minutes
  ago" in the status header. In "Last updated {when}" (§5.5): "just now", "1 minute ago", "{n}
  minutes ago", "1 hour ago", "{n} hours ago", "yesterday at 10:24", "on 12 Dec at 10:24", "on 12
  Dec 2025 at 10:24".
- **Conflict copies** are named "{name} (conflict, {device}, {YYYY-MM-DD}){.ext}" (ARCHITECTURE §6),
  where {device} is the "Name of this computer in conflict copies" of Settings › General (by default
  the first label of the host name).

## 15. What M1 shows

Decided by ux-designer, 2026-12-15. M1 (ROADMAP) adds and removes OneDrive accounts, keeps each
sign-in in the Secret Service and shows each account's storage. Nothing syncs yet: the folder step,
selective sync and every sync state come with M2–M5. This section says exactly what the window
holds in M1 and points to the sections that define each part. Everything here belongs to the full
design and stays, except the items marked **M1 only**; §15.10 says which milestone replaces each.

### 15.1 What is in the window

| Part | In M1 | Defined in |
| --- | --- | --- |
| Connection pages, including "Not our service" and (2026-12-15) "Accounts couldn't be loaded" | yes | §4.5 |
| Welcome | yes, with one M1-only line | §7.2, §15.3 |
| Sign in page: Ready, Waiting, keyring states and every error | yes, without a step label | §7.3, §15.3 |
| Folder and Choose folders steps | no (M3, M5) | |
| Sidebar | yes | §4.2, §15.4 |
| Account page: identity line, status header, Storage card | yes | §5.1, §5.2, §5.5, §15.5 |
| Folder and Transfers cards, banners, Recent activity, Activity, Conflicts, safety stop, Choose folders | no | |
| Sign in dialog | yes | §5.2 |
| Settings: Accounts and About tabs | yes | §9, §15.6 |
| Settings: General and Sync tabs, Quit my-drive | no (M4–M6, with what they set) | |
| Dialogs Sign out and Use your own client ID | yes | §9.4 |
| Keyboard shortcuts dialog (Ctrl+?) | yes, with M1's shortcuts | §15.7 |
| Toasts | yes; none has Undo, as nothing in M1 is a pending change | §12.10 |
| Notifications and the tray | no (M6); a signed-out account shows in the sidebar and on its page | §11 |

**Icons M1 uses** (Lucide): the bundled `cloud-check`, `cloud-exclamation-point`, `cloud-off` and
`unplug`, plus `cloud`, `log-in`, `key-round`, `shield-alert`, `triangle-alert`, `circle-alert`,
`plus`, `settings`, `copy`, `chevron-right` and (2026-12-15, for "Microsoft asked to wait")
`clock`. The Not our service page uses the bundled `shield-exclamation-point`.

**Sign-in error pages** (§7.3 says "the state's icon (warning or danger tint)"; exactly):

| Error | Circle | Icon |
| --- | --- | --- |
| No password store (every reason), no default keyring, keyring still locked, no keyring open | `warningTint` | `key-round` |
| Organisation must approve, blocked by policy, permissions missing | `warningTint` | `shield-alert` |
| Different account | `warningTint` | `triangle-alert` |
| No OneDrive | `warningTint` | `cloud-exclamation-point` |
| Cancelled in the browser, took too long | `subtle` | `log-in` |
| Offline | `subtle` | `cloud-off` |
| Microsoft asked to wait | `subtle` | `clock` |
| Already added | `subtle` | `cloud-check` |
| Unreadable answer, couldn't start, any other | `dangerTint` | `circle-alert` |
| Too many accounts (2026-12-15) | `warningTint` | `triangle-alert` |
| Too many sign-ins at once, and the Sign in dialog's "{account} is busy" (2026-12-15) | `subtle` | `log-in` |

The sign-out dialog's states (§9.4) are text in a dialog and carry no icon. The account page's
signed-out rows take the icons of §5.2 (2026-12-15).

**Light and dark**: M1 adds no colour. The storage bar's fills (`accent`, `warning`, `danger`) are
5.1:1 or more against `surface` in both themes, above WCAG's 3:1 for graphics; the state words are
in `text` and `muted` (§2).

### 15.2 Starting the window

1. Connecting (§4.5); the owner check (§4.5) runs before the first call.
2. The window reads `Accounts` (`ListAccounts`). None: the welcome page, without the sidebar.
   Otherwise: the sidebar and the page of the account stored in `window.toml` (§4.1), or of the
   first account. When the call fails (2026-12-15): `Failed` shows the page "Accounts couldn't
   be loaded" (§4.5), any other failure its connection page; never the welcome page.
3. Whenever a connection page interrupts (§4.5) and the daemon answers again, the window returns to
   the page and account it showed, if the account still exists.

Accounts added or removed from elsewhere (the CLI) appear and leave in the sidebar as `Accounts`
changes. If the account on screen leaves, the next one shows (the previous one when it was the
last; the welcome page when none is left), with no toast: this window did not do it.

### 15.3 Adding an account

**Welcome** (first run): §7.2, plus one line under the body, `space3` below it (`small`, `muted`),
**M1 only**: "This early version signs in and shows your storage. It doesn't sync files yet."

**Starting**: **Add account** on the welcome page; on later runs **Add account** in the sidebar or
Ctrl+N (anywhere a dialog isn't open). The Sign in page fills the main pane; when accounts exist
the sidebar stays, with the Add account row drawn selected.

**Sign in**: §7.3 exactly, with no step label (the flow has one step, §7.1); accessible name "Sign
in to OneDrive". The bottom bar holds **Cancel setup** at the left and nothing at the right. Esc is
Cancel setup on Ready and on the error pages, and on Waiting or a keyring state stops this attempt
and returns to Ready (§7.1's table).

**Cancel setup** stops any attempt and leaves the flow: to the welcome page on the first run,
otherwise to the page shown before (the account page or Settings). No toast: nothing was added.
Choosing an account in the sidebar, Ctrl+1…9 or Ctrl+, while the flow shows leaves it the same way.

**Success**: M1 has no folder step, so the flow ends here. The daemon has created the account (in
its state "Setup not finished", §2); the window selects it in the sidebar, shows its page and the
toast "Signed in as {email}", and asks for attention if it is not the active window (§7.3).
With no folder step there is nothing to confirm before anything uploads (nothing can), so the
address is shown at once instead: in that toast and on the account page's identity line (§7.4,
2026-12-15). The folder step that comes with M3 is where an account is confirmed.

**Keyring pages**: **Unlock your keyring**, **Set up your keyring** and their dismissed pages, with
the line under **Cancel** (§7.3, 2026-12-15).

**Errors**: §7.3's table, every row including those added on 2026-12-15 (the password store rows,
no default keyring, Microsoft asked to wait, permissions missing, unreadable answer, couldn't start,
and the two "too many" rows, accounts and sign-ins at once),
with the icons of §15.1, each with **Show details** and the code and details of §7.3.
**M1 only**: both "Already added" rows read title **This account is already added**, body
"{email} is already added.", action **Show account**, which leaves the flow and shows that account. The new sign-in's tokens were discarded by
the daemon; the existing account is untouched.

**Closing the window** while the flow shows cancels a running attempt (the sign-in id belongs to
the window's connection); nothing is stored. An account whose sign-in already succeeded is
complete as far as M1 goes.

### 15.4 The sidebar

As §4.2: "ACCOUNTS", one row per account in the order added, **Add account**, a spacer,
**Settings**. It shows with one account too (it holds Add account and Settings) and is hidden on the
welcome page and the connection pages. Long names are elided at the end, with the full name as
tooltip.

| Account state | Dot | Second line |
| --- | --- | --- |
| Setup not finished | `muted` | **M1 only**: "Not syncing yet" |
| Signed out, every reason (2026-12-15: ended, another account's sign-in, sign-in missing, the organisation must approve, blocked by policy, permissions withdrawn, client ID refused, a reason the window doesn't know) | `warning` | "Needs attention" |
| Keyring locked (also a store that shows no keyring at all, and a renewed sign-in waiting to be saved, §5.2) | `muted` | "Waiting for keyring" |
| Password store missing, not answering, can't encrypt (2026-12-15) | `warning` | "Needs attention" |
| No default keyring (2026-12-15) | `warning` | "Needs attention" |

M1 never shows "OneDrive replaced": its accounts have no folder, so they take a replaced drive
without asking (§5.2).

Accessible name of a row: "{name}, OneDrive, {second line}", for example "Personal, OneDrive, Not
syncing yet". The selected row follows the page.

### 15.5 The account page

Identity line, status header, Storage card across both columns (§5.1, an account without a
folder). The header shows one of:

| Account state | Circle, icon | Title | Detail | Buttons |
| --- | --- | --- | --- | --- |
| Setup not finished | `subtle`, `cloud` in `muted` | **M1 only**: Not syncing yet | This version of my-drive signs in and shows your storage; syncing comes later. Nothing on OneDrive is changed. | none |
| Signed out | `warningTint`, `log-in` | You're signed out | Microsoft ended the sign-in for {email}. Sign in to continue. | **Sign in** (the dialog of §5.2) |
| Keyring locked (also a renewed sign-in waiting to be saved, §5.2; reworded 2026-12-15) | `subtle`, `key-round` | Waiting for your keyring | my-drive keeps your sign-in in your keyring, and it's locked. Unlock it so my-drive can read and save your sign-in. | **Unlock** |
| Password store missing | `warningTint`, `key-round` | my-drive can't reach your password store | my-drive keeps your sign-in in your system's password store, and none is running. Start it, or log out and back in. | **Try again** |
| Signed out, saved sign-in of another account (2026-12-15) | `warningTint`, `log-in` | You're signed out | The saved sign-in for {email} belongs to a different account, so my-drive stopped using it. Sign in to continue. | **Sign in** |
| Password store not answering (2026-12-15) | `warningTint`, `key-round` | my-drive can't reach your password store | my-drive keeps your sign-in in your system's password store, and it isn't answering. Try again, or log out and back in. | **Try again** |
| Password store can't encrypt (2026-12-15) | `warningTint`, `key-round` | my-drive can't use your password store | The password store running here only takes sign-ins sent unencrypted, which other programs could read on the way, so my-drive won't use it. Switch to one that encrypts them, such as GNOME Keyring, KWallet or KeePassXC. | **Try again** |
| No default keyring (2026-12-15) | `warningTint`, `key-round` | my-drive can't find your keyring | Your sign-in for {email} is kept in your password store's default keyring, and none is set. In the app that manages your passwords, make the keyring that holds it the default, then try again. | **Try again** |
| Signed out, sign-in missing (2026-12-15; `missing`) | `warningTint`, `key-round` | my-drive can't find your sign-in | Your password store's default keyring has no sign-in for {email}. If you changed your default keyring, make the old one the default again and try again; otherwise sign in again. | Try again, **Sign in** |
| Signed out, the organisation must approve (2026-12-15; `admin_consent_required`) | `warningTint`, `shield-alert` | Your organisation has to approve my-drive | {Organisation} now lets only approved apps reach work files, so my-drive can't reach the files of {email}. Ask your IT administrator to approve my-drive, then sign in again. | Copy a request for your administrator, **Sign in** |
| Signed out, blocked by policy (2026-12-15; `blocked_by_policy`) | `warningTint`, `shield-alert` | Your organisation blocked the sign-in | A rule of {organisation} no longer lets {email} sign in from this app or this device. Your IT administrator can tell you why, and the details help them; then sign in again. | Copy details, **Sign in** |
| Signed out, permissions withdrawn (2026-12-15; `permissions_not_granted`) | `warningTint`, `shield-alert` | my-drive lost permissions it needs | The sign-in for {email} no longer gives my-drive every permission it needs. Sign in again and accept every permission my-drive asks for. If your organisation decides which permissions apps get, your IT administrator can grant them. | **Sign in** |
| Signed out, own client ID refused (2026-12-15; `client_refused`, `builtin_client_id` false) | `warningTint`, `shield-alert` | Microsoft refused your client ID | {email} signs in with a client ID of your own, and Microsoft no longer accepts it: it may have been deleted or changed in the Microsoft Entra admin center. Sign in with my-drive's built-in ID, or change the client ID. | Change client ID…, **Sign in with the built-in ID** |
| Signed out, built-in client ID refused (2026-12-15; `client_refused`, `builtin_client_id` true) | `warningTint`, `shield-alert` | Microsoft refused my-drive's sign-in | Microsoft no longer accepts the sign-in my-drive uses for {email}. Sign in again; if that fails too, use a client ID of your own and report the problem. | Use your own client ID…, **Sign in**; Report a problem beside Show details |
| Signed out, a reason the window doesn't know (2026-12-15) | `warningTint`, `log-in` | You're signed out | my-drive can't use the sign-in for {email} any more. Sign in to continue. | **Sign in** |

The order when several hold, and which store answer gives which row, are §5.2's. **Try again**
calls `CheckNow`. What each signed-out row's buttons do, where "{Organisation}" comes from, and
the **Show details** expander under the detail line (on every row above but Not syncing yet and
Keyring locked, whenever `AccountProblem` gives details) are §5.2's too (2026-12-15). "Change
client ID…" and "Use your own client ID…" open the dialog **Use your own client ID** (§9.4) over
the account page; when it succeeds the dialog closes and the page shows the new state, as after
the Sign in dialog.

The Storage card shows every level and case of §5.5. F5 calls `CheckNow`. Ctrl+O does nothing
(there is no folder) and is not listed. The page's accessible name is "{account}: {title}", for
example "Personal: Not syncing yet".

### 15.6 Settings

Tabs **Accounts · About**; Settings opens on Accounts (§9.1). It is reached from the sidebar's
Settings row, Ctrl+, and Ctrl+Shift+,; not from the welcome page or the first run's flow, where
there is nothing to set and no page for Esc to return to (so §9.4's "No accounts yet" does not show
in M1). Esc returns to the page shown before.

- **Accounts**: one card per account (§9.4) with Name, Storage (§5.5), Advanced → Client ID with
  **Change…** (the dialog **Use your own client ID**, including **Use the built-in ID**), and
  **Sign out** (the dialog with the body for an account without a folder, its keyring and
  password-store states, and what follows, §9.4; every step and result of its 2026-12-15 table,
  including "Couldn't sign out of {account}" and "{account} is busy"). Renaming applies on Enter or when focus leaves;
  the sidebar follows; no toast.
- **About**: §9.5 without Third-party licences (before R1) and Diagnostics (M6): "my-drive
  {version}", the install kind, the background service's line when its version differs, the
  free-software sentence, and the links **Source code** and **Report a problem**.

### 15.7 Keyboard, focus and announcements

**Keys that work in M1**: Tab and Shift+Tab, F6, Up and Down in the sidebar, Ctrl+1…9, Ctrl+, and
Ctrl+Shift+,, Ctrl+N, F5, Esc and Alt+Left, Ctrl+?, Ctrl+W and Ctrl+Q, Ctrl+PageUp and
Ctrl+PageDown in Settings, and Ctrl+Z inside text fields. Not in M1: Ctrl+O, and Ctrl+Z outside a
text field (nothing to undo).

**Keyboard shortcuts** (dialog, `dialogWidth`, opened by Ctrl+? anywhere): title **Keyboard
shortcuts**; groups with a `heading` each; one `rowHeightCompact` row per shortcut, the action in
`body` at the left and the keys in `small`, `textSoft`, tabular, at the right; one primary
**Close** (Esc closes too). It lists only what works in the running build. In M1:

| Group | Action | Keys |
| --- | --- | --- |
| General | Settings | Ctrl+, |
| | Keyboard shortcuts | Ctrl+? |
| | Move between the sidebar and the page | F6 |
| | Back | Esc |
| | Close the window | Ctrl+W |
| Accounts | Add account | Ctrl+N |
| | Show account 1 to 9 | Ctrl+1 … Ctrl+9 |
| | Check again | F5 |
| Settings | Next tab, previous tab | Ctrl+Page Down, Ctrl+Page Up |

**Tab order** (the sidebar, when shown, always comes first: its list as one stop, then Add account,
then Settings; a toast, when shown, always last):

| Page | Order after the sidebar |
| --- | --- |
| Welcome | Add account |
| Sign in, Ready | Sign in with browser → Advanced → (open) Your own client ID → How to create one → Cancel setup |
| Sign in, Waiting | Copy sign-in address → Cancel → Cancel setup |
| Sign in, keyring states | the page's buttons in visual order (Cancel, then Try again when shown) → Cancel setup (the line under Cancel is text, not a stop; it is Cancel's accessible description) |
| Sign in, errors | the actions in reading order (Copy details, Report a problem when shown, then the primary) → Show details → (open) Copy details → Cancel setup |
| Account page | the header's buttons → Show details (when shown, 2026-12-15) → Report a problem (when shown) → (open) Copy details → the Storage card's Try again (when shown) |
| Accounts couldn't be loaded (2026-12-15) | Try again → Copy details |
| Sign-out dialog, error states (2026-12-15) | Cancel → Remove anyway (when shown) → Try again → Show details → Report a problem (when shown) → (open) Copy details; the busy state: Close → Show details → (open) Copy details |
| Settings › Accounts | the tab row → per card: Name → the Storage row's Try again (when shown) → Advanced → (open) Change… → Sign out |
| Settings › About | the tab row → Source code → Report a problem |

**Where focus lands**:
- At start: the selected account's row in the sidebar, or **Add account** on the welcome page.
- On an account page: its first control in tab order (the header's primary button, else the
  Storage card's Try again). A page with no control (Not syncing yet, with no Try again showing)
  leaves focus on the account's row in the sidebar; the page's name is still announced.
- After adding an account: as on its page, so usually its row in the sidebar.
- After Cancel setup: where it was before the flow started (the Add account row, or **Add
  account** on the welcome page).
- After the Sign in dialog succeeds: the account page's first control, else its sidebar row.
- Dialogs as §12.14; after signing out as §9.4.

**Announcements** (polite): a page's accessible name when it opens (§4.3); the Sign in page's new
title when its state changes, and an error page's title and body; "{title}. {detail}" when the
shown account's status changes; the storage level as §5.5; toasts. The connection pages announce
their title.

### 15.8 What the daemon provides for M1

Collected from the sections above, so `rust-core` and `provider-api` can build the interface in one
pass. The rules of §4.5 apply (callers, broadcasts, bounds).

| Kind | Name | Caller | Carries | Defined in |
| --- | --- | --- | --- | --- |
| method | `Hello(nonce)`, `Prove(mac)` | any | the handshake that marks a Flatpak connection as ours | ARCHITECTURE §4 |
| property | `Version` | any | the daemon's version (M0) | §9.5 |
| property | `Providers` | any | one entry, OneDrive | §7.8 |
| property | `Accounts` | any | `[{id, name, provider, kind, email, state, setup_finished}]`, order added; M1's states: `setup_not_finished`, `signed_out`, `keyring_locked`, `secret_store_missing`, `no_default_keyring` (2026-12-15); invalidation only | §7.8 |
| property | `AccountStatus(account)` | any | `{state, detail_values: {email}}`, plus `reason: ended\|account_mismatch\|missing\|admin_consent_required\|blocked_by_policy\|permissions_not_granted\|client_refused` for `signed_out` and `reason: not_running\|not_answering\|no_encryption` for `secret_store_missing` (2026-12-15); no transfers in M1; an unknown reason reads as §5.2's "a reason this window doesn't know" | §5.2, §5.4 |
| method | `AccountProblem(account)` (2026-12-15) | own | `{details?, organisation?, admin_consent_address?}` for the status header's Show details and the signed-out rows' buttons; details kept with the reason across restarts (not for `missing`) | §5.2, §5.4 |
| property | `AccountStorage(account)` | any | figures, level, freshness | §5.4, §5.5 |
| property | `AccountDetails(account)` | any | `{client_id: builtin\|own(id)}`; no folder fields in M1; also picks the `client_refused` row (§5.2) | §9.7 |
| signal | `AccountChanged(account)` | | ids only | §5.4 |
| method | `CheckNow(account)` | any | checks the sign-in and the storage | §5.4 |
| method | `CheckSecretStore()` | any | `Available \| Locked \| NoKeyring \| NoDefaultKeyring \| Missing{reason}` | §7.8 |
| method | `UnlockKeyring()` | any | one prompt at a time; creates the default keyring when there is none; never dismisses a prompt | §5.4 |
| method | `BeginSignIn(provider, client_id?)` | own | a sign-in id bound to the connection; the errors `TooManySignIns` at four sign-ins and `TooManyAccounts` at 1,000 accounts (2026-12-22, §7.3) | §7.8 |
| method | `CancelSignIn(id)` | own | | §7.8 |
| method | `SignInAddress(id)` | own | for **Copy sign-in address** | §7.8 |
| signal | `SignInProgress(id, step)` | unicast to own | `CheckingStore`, `WaitingForKeyring`, `CreatingKeyring`, `BrowserOpened{host}`, `BrowserFailed`, `Succeeded{account_id}`, `Failed{SignInError}`: every error as `{code, details, …}`, with the variants of §7.8 (2026-12-15: `NoSecretStore{reason}`, `NoKeyringOpen`, `NoDefaultKeyring`, `Throttled{retry_at?}`, `PermissionsNotGranted{missing}`, `InvalidResponse`, `LocalFailure`, besides `NoDrive` and the rest) | §7.3, §7.8 |
| method | `ReauthenticateAccount(account)` | own | a sign-in id; `Failed{DifferentAccount{other_email}}`; a replaced drive is taken without asking, since M1's accounts have no folder; the error `Busy` while the account signs in or out elsewhere (2026-12-15), `TooManySignIns` at four sign-ins | §5.2, §5.4 |
| method | `SetClientId(account, id?)` | own | a sign-in id; the ID is replaced only when it succeeds as the same account; no `id` is the built-in one (**Sign in with the built-in ID**); `Busy` as above | §5.2, §9.7 |
| property | `RedirectUri` | any | for the client ID dialogs | §9.7 |
| method | `RenameAccount(account, name)` | own | `Invalid{reason}` | §9.7 |
| method | `SignOut(account, when_store_unreachable: refuse\|defer)` | own | `Ok`, `KeyringStillLocked`, `NoSecretStore{reason: not_running\|not_answering}`, `NoDefaultKeyring`, and (2026-12-15) `Cancelled`, `Failed{details}`; the error `Busy` | §9.4, §9.7 |
| method | `ReportView(account?, page, focused)` | own | M1's pages: `welcome`, `add_account`, `account`, `settings`; drives the storage refresh of §5.5 | §4.5 |
| signal | `Quitting` | | the window closes (§4.5) | §4.5 |

How the daemon carries this (2026-12-15, ARCHITECTURE §4, "The interface in M1"): the four
"properties" with an account are methods (`ListAccounts`, `AccountStatus`, `AccountStorage`,
`AccountDetails`) announced by `AccountsChanged` and `AccountChanged(account)`, since a property
takes no argument and no caller check; `SignOut` returns an id and ends in a unicast
`SignOutProgress` (a keyring prompt can outlast a method call), with `CancelSignOut` for the
dialog's Cancel; `AccountStatus` carries `email` in place of `detail_values`. `Quitting` comes
with `Quit` (M6), `Hello` and `Prove` with the Flatpak. The signatures are in
`crates/ipc/src/lib.rs`. `ListAccounts` answers `Failed` when the core could not start, never an
empty list (§4.5, "When the accounts can't be loaded"). `AccountProblem` (2026-12-15) and the
errors `TooManyAccounts` and `TooManySignIns` are in the daemon since 2026-12-22; when an older
daemon answers `AccountProblem` with an unknown method, the status header shows no Show details
and the admin request has no address (§7.3's sentence without one).

The daemon also keeps, for M1: the Secret Service item per account labelled "my-drive: OneDrive
sign-in for {email}" (§9.4); the list of sign-ins to delete when the store answers again (§9.4);
the account's canonical identity from its first sign-in (§2), whose drive it replaces when the
same person's OneDrive was recreated (§5.2: M1's accounts have no folder, so this is taken without
asking and logged); its name ("Personal", the organisation's name, "Work", with " 2" when
taken, §2); and (2026-12-15) why it is signed out with that error's details text, except
`missing`, which is found again at each check (§5.2).

### 15.9 What the window serves

| Kind | Name | Carries |
| --- | --- | --- |
| bus name | `io.github.dogusp.MyDrive` | owned without queueing; the single-instance lock (§4.1) |
| method | `org.freedesktop.Application.Activate(platform_data)` at `/io/github/dogusp/MyDrive` | raises the window with `activation-token` or `desktop-startup-id` (§4.1) |
| method | `org.freedesktop.Application.Open`, `ActivateAction` | answer with an error |

### 15.10 When the M1-only items go

| Item | Replaced in | By |
| --- | --- | --- |
| The welcome page's "This early version…" line | reworded in M3 for download-only sync, removed in M4 | nothing: §7.2's body is then true |
| "Not syncing yet" (header and sidebar line) | M3, with the folder step | §5.2's "Setup not finished" (**Continue setup**) and the sidebar's "Setup not finished" |
| "Already added" with **Show account** | M3 | §7.3's rows with their paths and **Continue setup** |
| The flow ending at sign-in | M3 (Folder), M5 (Choose folders) | §7.4, §7.5, with the step label |

§17 has the whole list for M3, M4 and M5 (2026-12-22). In M3 the welcome page's line reads "This early
version only downloads: your files come to this computer, but changes you make here aren't uploaded
yet."

### 15.11 Decided while building (2026-12-22)

Where this is more exact than the sections above, it is what was built.

**Sidebar.** The second line has no "OneDrive · " in M1: in the 236 px sidebar "OneDrive · waiting
for keyring" was cut at "waiting f…", which lost the part that matters, and OneDrive is the only
provider. The accessible name still says OneDrive. Home and End go to the first and last account.

**The sign-in.**

- **Open it again**, a quiet button beside **Copy sign-in address**, opens the same address again:
  a closed tab is the usual reason to be stuck. The window asks the daemon for the address
  (`SignInAddress`), checks it and opens it through the portal.
- While the password store is checked, the page keeps its words with its button busy; the dialog
  of an existing account says "Getting ready to sign in".
- On the two pages an organisation causes, **Advanced** is open already, and **Try again** uses the
  client ID typed there. A dialog has no Advanced, so its sentence names Settings › Accounts.
- In the client ID dialog an error has **Back**, which returns to the field with what was typed.
- A daemon that fails to begin a sign-in shows "Sign-in couldn't start"; a code the window doesn't
  know, "Sign-in didn't work". "Already added" without a known account has no button.
- **No account is added in silence.** A sign-in the user cancelled or left, or that the window lost
  sight of when a call went unanswered, is cancelled at the daemon and followed to its end. If it
  succeeds all the same (the browser was quicker), the window shows that account and says "Signed in
  as {email}"; only a sign-in or a question on screen keeps its page. The toast comes once a page can
  show it, also after the daemon was lost meanwhile.
- A wait that ends later than tomorrow has its date: "Try again after 24 Dec at 10:24."
- The administrator's request names the client ID the sign-in used, and always the one in its link.

**The account page.** Below 760 px of window width the header's buttons stand under its text. A
state the window doesn't know shows "my-drive can't show this account's state". A call without an
answer for 10 seconds (30 for one that changes something) shows "my-drive isn't answering".

**Settings.** Esc in a changed Name field restores the name; without a change it goes back. A
program outside the folders packages use reads "A development build".

**A name being typed** is saved when its field leaves the screen, also when the window closes, which
waits up to 2 seconds for the daemon to take it; a text that can't be a name is dropped. Names of one
account are sent one at a time, and only the last of those typed meanwhile. A name the daemon was not
there for is sent once when it is back. Esc gives back the name entered last, even while the daemon is
still taking it.

**Dialogs and focus.**

- A page whose state changes under a dialog says so and takes the focus only once the dialog has
  closed. Holding Esc closes a dialog, not the page behind it too.
- A toast's 8 seconds start once the window is active and no dialog is open. Toasts show one after
  the other, in order, each until it has had its time, also when the page was replaced meanwhile;
  while another one waits, a toast shows for 3 seconds. A toast that came while the window was not
  active is announced again once it is.
- A dialog's buttons come before its text in the tab order. Text longer than the dialog scrolls
  with Up, Down, Page Up and Page Down. Page Up and Page Down scroll a page, too.
- What removes something is never the filled button: **Sign out** and **Remove anyway** have
  `danger` text.
- A busy button keeps the focus and ignores presses instead of being disabled, so the focus does
  not jump. When a control disappears with the focus, the page's first control gets it.
- Reaching a text field with Tab selects its text. Details longer than 12 lines scroll and are
  then a stop for the keyboard. Toasts without an action take no focus.

**Copying and opening.** The sign-in address is marked as a secret for clipboard managers. An
account's address has direction isolates (§14) only when it holds a non-ASCII character, so an
ordinary one is copied clean. Copied details are the text shown. The project's own links are fixed
in the program; they open through the portal, or `xdg-open` where there is none.

**Times** use the 12 or 24 hour clock of the system's locale.

**How it is built.** The account screens are one pure state machine
(`app/src/accounts/machine.rs`): inputs in, effects out, every word in `words.rs`; QML draws its
view. An answer that is late, for another account or from an earlier daemon is dropped.
`QtQuick.Effects` draws the shadows; Debian packages it separately
(`qml6-module-qtquick-effects`).

## 16. Open points

- **A session bus that accepts but never answers**: Qt's own Wayland platform plugin waits on the
  session bus inside `QGuiApplication`'s constructor, with no timeout, before any of our code runs,
  so the window cannot show the Connecting page in that case (found with M0). The daemon and the
  window's own link time out; the Qt side needs an upstream report or a way to start without that
  wait.
- **"Failed to register with host portal … Connection already associated with an application
  ID"** (a warning of Qt's, category `qt.qpa.services`, found with M0 on KWin): harmless, and
  Qt's own. Qt 6.12's `QDesktopUnixServices` (`src/gui/platform/unix/qdesktopunixservices.cpp`)
  sends `org.freedesktop.host.portal.Registry.Register` when it is created, and again from a
  `QDBusServiceWatcher` each time `org.freedesktop.portal.Desktop` appears on the bus; its
  `registered` flag is set only when a reply arrives. When the window is the first program of
  the session to call the portal, its own calls start the portal through D-Bus activation: the
  first `Register` waits in the bus until the portal owns its name, the watcher sees the name
  appear and sends a second `Register` before the first one's reply, and xdg-desktop-portal
  (`src/registry.c`, 1.22) answers the second with that error because the first already
  registered the connection. The registration succeeds; only the warning is wrong. It shows once
  per session at most, on the first start: reproduced every time on a private bus (three runs out
  of three, two `Register` calls with serials 3 and 19, the first answered with success);
  plasma-integration is not involved (it happens with the `gtk3` theme too); on GNOME the shell
  starts the portal first, so it never shows there. No workaround: the only one in our hands is
  starting the portal before Qt, a blocking call at every start for a warning. Upstream: Qt
  should not register again while a registration is pending.
- **Work accounts' recycle bin retention** (§6): the daemon may not be able to read the
  organisation's figure; the wording without a number is the fallback.
- **The 10 MB metered threshold** (§9.3) is a design default; `sync-engine` confirms it is a
  sensible cut for "large".
- **The new thresholds** (2026-12-22: 24 hours until a waiting file or account is news, 10 minutes
  for a failing provider, 1 and 3 seconds before the page changes, 100 MB in the trash) are design
  defaults, to be checked in the runs against the test accounts.
- **Opening the trash** (§9.4, 2026-12-22): there is no portal for it; whether file managers take
  `trash:///` through `org.freedesktop.FileManager1` has to be tried on GNOME and Plasma. Until it
  has, the row has no button.

## 17. What M3, M4 and M5 each show (2026-12-22)

As §15 for M1: what is built when. A part not named waits for the milestone that has its function; a
button without a function is not shown. No release comes out between these milestones, so their
interim wording is for the owner's own trials.

### 17.1 M3, one-way sync

| Part | In M3 | Defined in |
| --- | --- | --- |
| Add an account | Provider-less sign-in, then **Folder** as the last step, button **Start syncing**; the step label counts two steps | §7.4 |
| Merge line, while nothing is uploaded | "This folder already holds {n} files. They stay as they are: files that differ are both kept, and nothing is overwritten. This early version doesn't upload, so they are only on this computer for now." | §7.4 |
| Account page | header, Folder card, Storage card, Transfers (downloads only), Recent activity | §5.1, §5.7 |
| One more line in the Folder card (`caption`, `muted`) | "This early version only downloads. What you change here stays here." | here |
| States | all of §5.6 except `others_can_write`'s words "and what they put there would be uploaded as yours" (then: "so my-drive doesn't sync into it"); Offline, Signed out, keyring and password store, OneDrive replaced, Setup not finished | §5.2, §5.6 |
| Setting up again | the Folder step only | §5.6 |
| Safety stop | the remote side, with **Keep them here** | §6 |
| Banners | no usable trash, little space, files that can't sync, Live Photos | §5.3 |
| Files that can't sync | `rename_there`, `name_taken_here`, `unreadable`, `not_as_listed`, `still_here`, `try_later`, `in_use`, and "Good to know" without `links` and `special` | §10.6 |
| A file changed on both sides | both copies are kept here; an activity row "Conflict · both kept", no page yet | §5.1 |
| Settings | Accounts gains Folder (**Open** only) and In the trash | §9.4 |

### 17.2 M4, two-way sync

| Part | New in M4 | Defined in |
| --- | --- | --- |
| Wording | the interim lines of 17.1 and the welcome page's line leave; the merge line of §7.4 is true | §7.2, §7.4 |
| Transfers, activity | uploads | §5.7 |
| Safety stop | both sides, all choices, the link to Settings › Sync | §6 |
| Banners | OneDrive full, conflicts, watch limit | §5.3 |
| Pages | **Conflicts**; every group of §10.6 except `like_unsynced` and `only_here` | §10 |
| Settings | the Sync tab with Safety and Skipped files; the computer's name for conflict copies; **Move…** | §9.2–§9.4 |
| Signing out | the count of changes not uploaded yet | §9.4 |

### 17.3 M5, selective sync

| Part | New in M5 | Defined in |
| --- | --- | --- |
| Add an account | the step **Choose folders** after Folder | §7.5 |
| **Choose folders…** | on the Folder card, in `disk_full`, in Settings › Accounts | §5.1, §8 |
| Setting up again | the second step | §5.6 |
| Groups | `like_unsynced`, `only_here` | §10.6 |

**With M6**: Pause and Metered, every notification of §11.1, start at login, the tray, the Network
settings, diagnostics. Until then the states are on the page and in the sidebar only.

**Icons to bundle** (Lucide, as §15's; each in the milestone that first shows it): M3 `folder`,
`folder-x`, `hard-drive`, `refresh-cw`, `arrow-down`, `trash-2`, `file`; M4 `arrow-up`, `files`; M5
`users`, `notebook`; M6 `pause`.

### 17.4 What the core still has to provide

The daemon's interface has the folder tree (§8.8) and nothing of syncing yet. By milestone; names
are indicative where no section defines them.

| For | Needed | Used in |
| --- | --- | --- |
| M3 | `ProposedSyncRoot`, `CheckSyncRoot` with counts, space, trash and the new reasons, `FinishSetup`, `LocateFolder`, `DownloadAgain`, and `ContinueWithFolder(account)` (`mark_again`) | §5.2, §5.6, §7.8 |
| M3 | `AccountState` values `up_to_date`, `getting_ready` (with which phase), `syncing`, `offline`, `folder_problem{reason}`, `disk_full`, `setup_again`, `waiting` (from the tree's problem, with `retry_at`), `database`, `database_newer`, `safety_stop` | §5.6, §5.7 |
| M3 | The disk's absence told apart from a deleted folder: whether the file system recorded for the folder is mounted anywhere. Today both are `Missing` or `Replaced`; until then the window uses those rows | §5.6 |
| M3 | A folder emptied told apart from one that lost only its marker: today both are `Unmarked` | §5.6 |
| M3 | A folder on a read-only file system told apart from other failures when the root is opened | §5.6 |
| M3 | Transfers, counts, bytes left, last sync, activity with grouping | §5.4, §5.7 |
| M3 | `SyncIssues` and its three other members; each file's group, `since` and `retry_at` kept over restarts | §10.5, §10.6 |
| M3 | Files kept as OneDrive sends them, marked as such, and Live Photos told apart from the others | §10.6 |
| M3 | The bytes my-drive put in the trash, per disk, less what is no longer there | §5.6, §9.4 |
| M3 | `TrashProblem` per account, with the count of changes waiting and the command | §5.3, §7.4 |
| M3 | Nothing synced after a `TreeNotice` until the user finished the steps, and whether the account had a folder | §5.6 |
| M3 | The members of the safety stop, with "keep them here" while only downloading, and the count still being confirmed | §6 |
| M3 | `OpenSyncRoot` and `ShowInFolder` with `NotShown`'s results | §5.8 |
| M3 to M5 | The `Page` values of the new pages for `ReportView`: `safety_stop`, `files`, `activity` (M3), `conflicts` (M4), `choose_folders` (M5); `AccountDetails` with the folder's fields | §4.5, §9.7 |
| M3 | Shared folders and notebooks from the listing, which leaves them out today | §8.1, §10.6 |
| M4 | `quota_full` with its count, the watcher's mode and `WatchLimitCommand`, `Conflicts` and `ResolveConflict`, pending changes (§4.5), the settings of §9.3 | §5.3, §9, §10 |
| M5 | `PreviewSelection`, `ApplySelection`, `partly`, folders waiting to be removed, and which folders are not on this computer when setting up again | §8.3, §8.8, §5.6 |
| M6 | `SetStartAtLogin` with every answer, and the time of the last sync for the 24-hour notification | §9.2, §11.1 |
