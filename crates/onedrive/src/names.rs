//! Names Linux allows and `OneDrive` does not (ARCHITECTURE §5, "Writing to the drive").
//!
//! From Microsoft's "Restrictions and limitations in `OneDrive` and `SharePoint`" and Graph's
//! "Address resources in a drive on `OneDrive`", as read on 2026-12-22. A name that breaks a rule
//! is reported with the reason and never changed or sent (ARCHITECTURE §6).
//!
//! Not rules, on purpose: `#` and `%` (a few organisations still refuse them; the server says
//! so), a leading `~` other than `~$` (Graph's page forbids it, the newer support page does not),
//! and `.tmp` or `.ds_store` files (Microsoft's own client skips them, the service takes them).

use std::fmt;

/// The longest name, in UTF-16 code units.
const MAX_NAME_UNITS: usize = 255;

/// The longest path inside the drive, the names and the `/` between them, in UTF-16 code units:
/// "The entire decoded file path, including the file name, can't contain more than 400
/// characters" (Microsoft's
/// [SharePoint limits](https://learn.microsoft.com/office365/servicedescriptions/sharepoint-online-service-description/sharepoint-online-limits),
/// which name `OneDrive` too).
pub const MAX_PATH_UNITS: usize = 400;

/// What the name is for: some rules are about folders only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NameFor {
    /// A file.
    File,
    /// A folder.
    Folder,
}

/// Why `OneDrive` cannot hold a name. `Display` is a plain sentence about the name, without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NameProblem {
    /// It is empty.
    Empty,
    /// It is not UTF-8, and Graph's JSON and addresses can only hold text.
    NotUtf8,
    /// It holds one of `" * : < > ? / \ |`.
    Character(char),
    /// It holds a control character (a line break, for example).
    Control,
    /// It begins or ends with a space.
    OuterSpace,
    /// It is `.` or `..`, which mean a folder and the one above it.
    Dots,
    /// It is a folder's name and ends with a full stop.
    FolderEndsWithDot,
    /// It is a name Windows or `SharePoint` keeps for itself: `.lock`, `CON`, `PRN`, `AUX`,
    /// `NUL`, `COM0` to `COM9`, `LPT0` to `LPT9`, `desktop.ini`, in any letter case.
    Reserved,
    /// It begins with `~$`, as the lock files of Microsoft Office do.
    OfficeLockFile,
    /// It holds `_vti_`, in any letter case.
    Vti,
    /// It is a folder's name and begins with a character folders cannot begin with (`゛`, `ဧ`).
    FolderStart(char),
    /// It is `forms`, in any letter case, directly in the root of a work or school drive.
    FormsAtRoot,
    /// It is longer than 255 UTF-16 code units.
    TooLong,
}

impl fmt::Display for NameProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the name is empty",
            Self::NotUtf8 => "the name is not valid UTF-8 text",
            Self::Character(character) => {
                return write!(f, "OneDrive names cannot contain {character}");
            }
            Self::Control => "OneDrive names cannot contain control characters",
            Self::OuterSpace => "OneDrive names cannot begin or end with a space",
            Self::Dots => "OneDrive names cannot be . or ..",
            Self::FolderEndsWithDot => "OneDrive folder names cannot end with a full stop",
            Self::Reserved => "the name is reserved in OneDrive",
            Self::OfficeLockFile => "OneDrive names cannot begin with ~$",
            Self::Vti => "OneDrive names cannot contain _vti_",
            Self::FolderStart(character) => {
                return write!(f, "OneDrive folder names cannot begin with {character}");
            }
            Self::FormsAtRoot => "the name forms is reserved in the top folder of OneDrive",
            Self::TooLong => "OneDrive names cannot be longer than 255 characters",
        })
    }
}

impl std::error::Error for NameProblem {}

/// Whether `OneDrive` can hold a file or folder called `name`, as the bytes Linux gives it.
///
/// Whether two names of one folder differ only in letter case, which Linux allows and `OneDrive`
/// does not, takes both names and is the caller's to see.
///
/// # Errors
///
/// The first [`NameProblem`] found.
pub fn check_name(name: &[u8], what: NameFor) -> Result<(), NameProblem> {
    let name = std::str::from_utf8(name).map_err(|_| NameProblem::NotUtf8)?;
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name == "." || name == ".." {
        return Err(NameProblem::Dots);
    }
    for character in name.chars() {
        if character.is_control() {
            return Err(NameProblem::Control);
        }
        if r#""*:<>?/\|"#.contains(character) {
            return Err(NameProblem::Character(character));
        }
    }
    if name.starts_with(' ') || name.ends_with(' ') {
        return Err(NameProblem::OuterSpace);
    }
    if name.starts_with("~$") {
        return Err(NameProblem::OfficeLockFile);
    }
    let lower = name.to_ascii_lowercase();
    if is_reserved(&lower) {
        return Err(NameProblem::Reserved);
    }
    if lower.contains("_vti_") {
        return Err(NameProblem::Vti);
    }
    if what == NameFor::Folder {
        if name.ends_with('.') {
            return Err(NameProblem::FolderEndsWithDot);
        }
        if let Some(first) = name
            .chars()
            .next()
            .filter(|c| "\u{309b}\u{1027}".contains(*c))
        {
            return Err(NameProblem::FolderStart(first));
        }
    }
    if name.encode_utf16().count() > MAX_NAME_UNITS {
        return Err(NameProblem::TooLong);
    }
    Ok(())
}

/// [`check_name`] for an item directly in the root of a work or school drive, which is a
/// `SharePoint` library: "You can't use forms when the folder or file is at the root level of a
/// library".
///
/// # Errors
///
/// The first [`NameProblem`] found.
pub fn check_name_at_library_root(name: &[u8], what: NameFor) -> Result<(), NameProblem> {
    check_name(name, what)?;
    if name.eq_ignore_ascii_case(b"forms") {
        return Err(NameProblem::FormsAtRoot);
    }
    Ok(())
}

/// Whether the path these names make inside the drive is short enough for `OneDrive`
/// ([`MAX_PATH_UNITS`]). `names` are the folders from below the root down to the item itself.
#[must_use]
pub fn path_fits<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    let mut units: usize = 0;
    for name in names {
        // Each name and the `/` before it, which the first has not.
        units = units.saturating_add(name.encode_utf16().count() + usize::from(units > 0));
        if units > MAX_PATH_UNITS {
            return false;
        }
    }
    true
}

fn is_reserved(lower: &str) -> bool {
    if matches!(
        lower,
        ".lock" | "con" | "prn" | "aux" | "nul" | "desktop.ini"
    ) {
        return true;
    }
    lower
        .strip_prefix("com")
        .or_else(|| lower.strip_prefix("lpt"))
        .is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn file(name: &str) -> Result<(), NameProblem> {
        check_name(name.as_bytes(), NameFor::File)
    }

    #[test]
    fn forms_is_refused_at_a_librarys_root_alone() {
        for what in [NameFor::File, NameFor::Folder] {
            assert_eq!(check_name(b"Forms", what), Ok(()));
            assert_eq!(
                check_name_at_library_root(b"Forms", what),
                Err(NameProblem::FormsAtRoot)
            );
            assert_eq!(check_name_at_library_root(b"forms.txt", what), Ok(()));
        }
        assert_eq!(
            check_name_at_library_root(b"a:b", NameFor::File),
            Err(NameProblem::Character(':'))
        );
    }

    #[test]
    fn every_rule_has_its_reason() {
        for (name, problem) in [
            ("", NameProblem::Empty),
            (".", NameProblem::Dots),
            ("..", NameProblem::Dots),
            ("a:b", NameProblem::Character(':')),
            ("say \"hi\"", NameProblem::Character('"')),
            ("a\\b", NameProblem::Character('\\')),
            ("a/b", NameProblem::Character('/')),
            ("what?", NameProblem::Character('?')),
            ("a*b", NameProblem::Character('*')),
            ("a<b", NameProblem::Character('<')),
            ("a>b", NameProblem::Character('>')),
            ("a|b", NameProblem::Character('|')),
            ("two\nlines", NameProblem::Control),
            (" a", NameProblem::OuterSpace),
            ("a ", NameProblem::OuterSpace),
            ("CON", NameProblem::Reserved),
            ("nul", NameProblem::Reserved),
            ("Com0", NameProblem::Reserved),
            ("LPT9", NameProblem::Reserved),
            (".lock", NameProblem::Reserved),
            ("Desktop.ini", NameProblem::Reserved),
            ("~$report.docx", NameProblem::OfficeLockFile),
            ("a_VTI_b", NameProblem::Vti),
        ] {
            assert_eq!(file(name), Err(problem), "{name:?}");
            assert_eq!(
                check_name(name.as_bytes(), NameFor::Folder),
                Err(problem),
                "{name:?}"
            );
            assert_ne!(problem.to_string(), "");
        }
        assert_eq!(
            check_name(b"\xff\xfe", NameFor::File),
            Err(NameProblem::NotUtf8)
        );
    }

    #[test]
    fn what_onedrive_takes_is_not_refused() {
        for name in [
            "v1.0.0",
            "#1 50%.txt",
            "~backup",
            "con.txt",
            "com10",
            "COM",
            "lpt",
            ".hidden",
            "a.",
            "it's",
            "Ünïcode 文件 🎉",
            "x.tmp",
            "file.lock",
        ] {
            assert_eq!(file(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn folders_have_rules_of_their_own() {
        for (name, problem) in [
            ("a.", NameProblem::FolderEndsWithDot),
            ("\u{309b}a", NameProblem::FolderStart('\u{309b}')),
            ("\u{1027}a", NameProblem::FolderStart('\u{1027}')),
        ] {
            assert_eq!(file(name), Ok(()));
            assert_eq!(check_name(name.as_bytes(), NameFor::Folder), Err(problem));
        }
    }

    #[test]
    fn lengths_count_utf16() {
        assert_eq!(file(&"a".repeat(255)), Ok(()));
        assert_eq!(file(&"a".repeat(256)), Err(NameProblem::TooLong));
        assert_eq!(file(&"文".repeat(255)), Ok(()));
        // Outside the basic plane a character is two units.
        assert_eq!(file(&"🎉".repeat(128)), Err(NameProblem::TooLong));
        let long = "a".repeat(200);
        assert!(path_fits([long.as_str(), &long[..199]]));
        assert!(!path_fits([long.as_str(), long.as_str()]));
        assert!(path_fits([]));
    }

    proptest! {
        #[test]
        fn a_name_that_passes_breaks_no_rule(bytes in proptest::collection::vec(any::<u8>(), 0..40)) {
            for what in [NameFor::File, NameFor::Folder] {
                if check_name(&bytes, what).is_ok() {
                    let name = std::str::from_utf8(&bytes).unwrap();
                    prop_assert!(!name.is_empty() && name.trim_matches(' ') == name);
                    prop_assert!(!name.chars().any(|c| c.is_control() || "\"*:<>?/\\|".contains(c)));
                }
            }
        }
    }
}
