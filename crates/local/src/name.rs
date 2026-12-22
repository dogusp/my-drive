//! Names and paths below the sync root. A path is only ever built by joining checked single names,
//! so none can climb out of the root, whatever the provider sends.

use std::{
    ffi::{OsStr, OsString},
    fmt,
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::Path,
};

use icu_normalizer::ComposingNormalizerBorrowed;

use crate::error::Error;

/// What the names of our temporary files begin with. No synced item can have such a name.
const TEMP_PREFIX: &str = ".my-drive-tmp-";
/// The file that marks a sync root.
pub(crate) const MARKER: &str = ".my-drive-root";
/// The marker while it is written; also the first of the two files the renames are tried on.
pub(crate) const MARKER_NEW: &str = ".my-drive-root-new";
/// The second one.
pub(crate) const MARKER_TRY: &str = ".my-drive-root-try";
/// The longest name Linux takes, in bytes.
pub const NAME_MAX: usize = 255;
/// The longest path a program can open in one go, in bytes (`PATH_MAX` counts the closing NUL).
pub const PATH_MAX: usize = 4095;

/// Why an item of the provider cannot have its name here. It is reported, never renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NameProblem {
    /// It is empty.
    Empty,
    /// It is `.` or `..`.
    Dots,
    /// It holds `/`, which separates folders on Linux.
    Slash,
    /// It holds a NUL character.
    Nul,
    /// It is longer than the file system takes (255 bytes on every Linux file system; `OneDrive`
    /// counts characters, so long names in most scripts overflow).
    TooLong,
    /// The path to it would be longer than programs can open.
    PathTooLong,
    /// my-drive keeps this name for its temporary files or the root's marker.
    Reserved,
    /// The system keeps this name at the top of a disk (`.Trash`, `.Trash-1000`, `lost+found`).
    System,
}

/// The name of one item in its folder: never empty, `.` or `..`, no `/` and no NUL, at most
/// [`NAME_MAX`] bytes. It need not be valid UTF-8 when it was read from the disk.
///
/// It may hold line breaks and characters that turn the direction of the text, so that
/// `photo<U+202E>gpj.exe` looks like `photoexe.jpg`. Linux and the providers allow them, so the name is
/// kept as it is; making them visible is the job of whatever shows a name (the window, the CLI).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(OsString);

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Name {
    /// A name as the local file system has it.
    ///
    /// # Errors
    ///
    /// A [`NameProblem`]; a name read from a Linux file system has none.
    pub fn from_disk(name: impl AsRef<OsStr>) -> Result<Self, NameProblem> {
        let bytes = name.as_ref().as_bytes();
        if bytes.is_empty() {
            Err(NameProblem::Empty)
        } else if bytes == b"." || bytes == b".." {
            Err(NameProblem::Dots)
        } else if bytes.contains(&b'/') {
            Err(NameProblem::Slash)
        } else if bytes.contains(&0) {
            Err(NameProblem::Nul)
        } else if bytes.len() > NAME_MAX {
            Err(NameProblem::TooLong)
        } else {
            Ok(Self(name.as_ref().to_owned()))
        }
    }

    /// A name the provider gives, or any name something is to be created with here.
    /// [`SyncRoot::new_name`](crate::SyncRoot::new_name) also checks where it would go.
    ///
    /// # Errors
    ///
    /// A [`NameProblem`]: the item is reported and not synced.
    pub fn from_remote(name: &str) -> Result<Self, NameProblem> {
        let name = Self::from_disk(name)?;
        if name.is_ours() {
            Err(NameProblem::Reserved)
        } else {
            Ok(name)
        }
    }

    /// The name as bytes the system uses.
    #[must_use]
    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }

    /// The name as text; `None` when it is not valid UTF-8, and so cannot be uploaded.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        self.0.to_str()
    }

    /// Whether my-drive keeps this name for itself: a temporary file or the root's marker.
    #[must_use]
    pub fn is_ours(&self) -> bool {
        self.is_temp() || self.is_marker()
    }

    /// Whether this is the name of a sync root's marker, or of one being written.
    pub(crate) fn is_marker(&self) -> bool {
        [MARKER, MARKER_NEW, MARKER_TRY]
            .iter()
            .any(|marker| self.0 == *marker)
    }

    /// Whether this is the name of a temporary file of ours (or of a user's file on its way out of
    /// a replacement, see [`Displaced`](crate::Displaced)).
    #[must_use]
    pub fn is_temp(&self) -> bool {
        self.0.as_bytes().starts_with(TEMP_PREFIX.as_bytes())
    }

    /// Whether the system keeps this name at the top of a mounted disk.
    pub(crate) fn is_system_at_top(&self) -> bool {
        let bytes = self.0.as_bytes();
        bytes == b".Trash"
            || bytes == b"lost+found"
            || bytes
                .strip_prefix(b".Trash-")
                .is_some_and(|uid| !uid.is_empty() && uid.iter().all(u8::is_ascii_digit))
    }

    /// A key two names share when a provider that ignores upper and lower case, or takes composed
    /// and decomposed letters (`é` as one character or two) for one, could take them for the same.
    /// Linux keeps such names apart, so the engine reports them instead of letting one replace the
    /// other. `None` for a name that is not text.
    ///
    /// Case is folded by each character's single upper-case form (Unicode's simple mapping), so `ß`
    /// is not `SS`, and the dotless `ı` is only itself.
    #[must_use]
    pub fn clash_key(&self) -> Option<String> {
        fn upper(letter: char) -> char {
            // Greek letters with an iota below: written in full their upper case is two letters,
            // which is all `to_uppercase` gives, but each has a single one too.
            let single = match letter {
                '\u{1f80}'..='\u{1f87}' | '\u{1f90}'..='\u{1f97}' | '\u{1fa0}'..='\u{1fa7}' => 8,
                '\u{1fb3}' | '\u{1fc3}' | '\u{1ff3}' => 9,
                _ => 0,
            };
            if single != 0 {
                return char::from_u32(u32::from(letter) + single).unwrap_or(letter);
            }
            let mut upper = letter.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) if letter.is_ascii() || !single.is_ascii() => single,
                _ => letter,
            }
        }
        let nfc = ComposingNormalizerBorrowed::new_nfc();
        let composed: String = nfc.normalize(self.as_text()?).chars().map(upper).collect();
        // Upper case of a composed letter may itself be written in two ways.
        Some(nfc.normalize(&composed).into_owned())
    }
}

/// The name of a temporary file: random, so it is never one the user has, and recorded before the
/// file is created.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TempName(Name);

impl TempName {
    /// A new one.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the system gives no random numbers.
    pub fn new() -> Result<Self, Error> {
        Ok(Self(Name(format!("{TEMP_PREFIX}{}", random_hex()?).into())))
    }

    /// One that was recorded, or that a scan found; `None` when it is not one of ours.
    #[must_use]
    pub fn from_name(name: &Name) -> Option<Self> {
        name.is_temp().then(|| Self(name.clone()))
    }

    /// As a name in its folder.
    #[must_use]
    pub fn as_name(&self) -> &Name {
        &self.0
    }
}

/// 128 random bits as 32 hexadecimal digits.
pub(crate) fn random_hex() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| Error::Io {
        what: "get random numbers",
        source: error.into(),
    })?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// A path below the sync root, or the root itself when empty.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct RelPath(OsString);

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl RelPath {
    /// The sync root itself.
    #[must_use]
    pub fn root() -> Self {
        Self::default()
    }

    /// The item called `name` in this folder.
    #[must_use]
    pub fn join(&self, name: &Name) -> Self {
        let mut bytes = Vec::with_capacity(self.0.len() + 1 + name.0.len());
        bytes.extend_from_slice(self.0.as_bytes());
        if !bytes.is_empty() {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(name.0.as_bytes());
        Self(OsString::from_vec(bytes))
    }

    /// Whether this is the root itself.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// The folder it is in and its name; `None` for the root.
    #[must_use]
    pub fn split(&self) -> Option<(Self, Name)> {
        let bytes = self.0.as_bytes();
        if bytes.is_empty() {
            return None;
        }
        let (folder, name) = match bytes.iter().rposition(|byte| *byte == b'/') {
            Some(at) => (&bytes[..at], &bytes[at + 1..]),
            None => (&bytes[..0], bytes),
        };
        Some((
            Self(OsStr::from_bytes(folder).to_owned()),
            Name(OsStr::from_bytes(name).to_owned()),
        ))
    }

    /// Its names, from the root down.
    pub fn names(&self) -> impl Iterator<Item = Name> + '_ {
        self.parts().map(|part| Name(part.to_owned()))
    }

    pub(crate) fn parts(&self) -> impl Iterator<Item = &OsStr> {
        self.0
            .as_bytes()
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty())
            .map(OsStr::from_bytes)
    }

    /// As a relative path, for showing it and for joining it to the root's own path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    /// Whether it is somewhere below `folder`.
    pub(crate) fn is_below(&self, folder: &Self) -> bool {
        if folder.is_root() {
            return !self.is_root();
        }
        self.bytes()
            .strip_prefix(folder.bytes())
            .is_some_and(|rest| rest.first() == Some(&b'/'))
    }

    /// Its length in bytes.
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn key(name: &str) -> String {
        Name::from_remote(name).unwrap().clash_key().unwrap()
    }

    #[test]
    fn names_that_could_leave_the_folder_are_refused() {
        for (name, problem) in [
            ("", NameProblem::Empty),
            (".", NameProblem::Dots),
            ("..", NameProblem::Dots),
            ("a/b", NameProblem::Slash),
            ("/", NameProblem::Slash),
            ("../x", NameProblem::Slash),
            ("a\0b", NameProblem::Nul),
            (".my-drive-tmp-1", NameProblem::Reserved),
            (".my-drive-root", NameProblem::Reserved),
            (".my-drive-root-new", NameProblem::Reserved),
            (".my-drive-root-try", NameProblem::Reserved),
        ] {
            assert_eq!(Name::from_remote(name), Err(problem), "{name:?}");
        }
        assert_eq!(
            Name::from_remote(&"字".repeat(86)),
            Err(NameProblem::TooLong)
        );
        assert!(Name::from_remote(&"字".repeat(85)).is_ok());
        assert!(Name::from_remote("...").is_ok());
        assert!(Name::from_remote(".my-drive").is_ok());
    }

    #[test]
    fn names_a_provider_could_confuse_share_a_key() {
        assert_eq!(key("Report.TXT"), key("report.txt"));
        assert_eq!(key("caf\u{e9}"), key("CAFE\u{301}"));
        assert_ne!(key("stra\u{df}e"), key("strasse"));
        assert_ne!(key("\u{131}"), key("I"));
        assert_ne!(key("\u{17f}"), key("S"));
        for (lower, upper) in [
            ("\u{1f80}", "\u{1f88}"),
            ("\u{1f97}", "\u{1f9f}"),
            ("\u{1fa3}", "\u{1fab}"),
            ("\u{1fb3}", "\u{1fbc}"),
            ("\u{1fc3}", "\u{1fcc}"),
            ("\u{1ff3}", "\u{1ffc}"),
        ] {
            assert_eq!(key(lower), key(upper));
        }
        assert_ne!(key("a"), key("b"));
        let not_text = Name::from_disk(OsStr::from_bytes(b"\xff")).unwrap();
        assert_eq!(not_text.clash_key(), None);
        assert_eq!(not_text.as_text(), None);
    }

    #[test]
    fn a_temporary_name_is_ours_and_random() {
        let (one, two) = (TempName::new().unwrap(), TempName::new().unwrap());
        assert_ne!(one, two);
        assert!(one.as_name().is_ours());
        assert_eq!(TempName::from_name(one.as_name()), Some(one));
        assert_eq!(TempName::from_name(&Name::from_disk("x").unwrap()), None);
    }

    proptest! {
        #[test]
        fn a_path_is_exactly_the_names_joined(names in prop::collection::vec(any::<String>(), 0..6)) {
            let names: Vec<Name> = names.iter().filter_map(|name| Name::from_remote(name).ok()).collect();
            let mut path = RelPath::root();
            for name in &names {
                let next = path.join(name);
                prop_assert_eq!(next.split(), Some((path, name.clone())));
                path = next;
            }
            prop_assert_eq!(path.names().collect::<Vec<_>>(), names);
            prop_assert!(!path.as_path().is_absolute());
            prop_assert!(path.as_path().components().all(|part| matches!(part, std::path::Component::Normal(_))));
        }

        /// However a name is written, small, in capitals or with its letters taken apart, it has
        /// one key; and names that differ in anything else have two.
        #[test]
        fn every_way_to_write_a_name_has_one_key(
            name in "[a-zA-Z0-9\u{c0}-\u{24f}\u{386}-\u{3ce}\u{410}-\u{44f}\u{1f00}-\u{1f15} ]{1,40}",
            other in "[a-z0-9]{1,3}",
        ) {
            // Only letters that are a pair: `ſ` and `ı` have a capital that is another letter's.
            let paired = |letter: char| {
                let swapped = if letter.is_lowercase() {
                    letter.to_uppercase().collect::<Vec<_>>()
                } else {
                    letter.to_lowercase().collect()
                };
                let back = |letter: char| if letter.is_lowercase() {
                    letter.to_uppercase().collect::<Vec<_>>()
                } else {
                    letter.to_lowercase().collect()
                };
                match swapped[..] {
                    [single] if back(single) == [letter] => single,
                    _ => letter,
                }
            };
            let swapped: String = name.chars().map(paired).collect();
            let apart = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
            let (Ok(first), Ok(swapped), Ok(apart)) = (
                Name::from_disk(&name),
                Name::from_disk(&swapped),
                Name::from_disk(&*apart.normalize(&name)),
            ) else {
                return Ok(());
            };
            let key = first.clash_key().unwrap();
            prop_assert_eq!(swapped.clash_key().unwrap(), key.clone());
            prop_assert_eq!(apart.clash_key().unwrap(), key.clone());
            if let Ok(longer) = Name::from_disk(format!("{name}{other}")) {
                prop_assert_ne!(longer.clash_key().unwrap(), key);
            }
        }
    }
}
