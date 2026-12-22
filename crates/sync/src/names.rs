//! What the planner has to know about names (ARCHITECTURE §6, "Names one side cannot hold"), and
//! the names it makes itself.

/// The most bytes a name may have on Linux (`NAME_MAX`).
const MAX_NAME: usize = 255;

/// The rules for names, which belong to the two sides: the provider's `check_name`
/// (`crates/onedrive`), and `new_name` and `clash_key` of `crates/local`. The engine puts them
/// together; the planner only asks.
pub trait NameRules {
    /// Whether the provider can hold this local name; `at_top` directly in the remote folder this
    /// root syncs, which may be the top of a library, where more names are forbidden
    /// (`check_name_at_library_root`).
    fn fits_there(&self, name: &[u8], folder: bool, at_top: bool) -> bool;

    /// Whether the sync folder can hold this remote name; `at_top` directly in the sync folder,
    /// where the system keeps some names for itself. Names of our own temporary files do not fit.
    fn fits_here(&self, name: &str, at_top: bool) -> bool;

    /// The key two names share when the provider may take them for one: names that differ only in
    /// upper and lower case, or in how a letter is composed.
    fn clash_key(&self, name: &str) -> String;
}

/// `stem` cut so that `stem` and `rest` together have at most `most` bytes.
fn fit(stem: &str, rest: usize, most: usize) -> &str {
    let mut end = stem.len().min(most.saturating_sub(rest));
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    &stem[..end]
}

/// A name before its extension, and the extension with its dot. A folder has none; neither has a
/// name whose only dot comes first, or one whose last dot is followed by a space or by more than
/// 16 bytes.
fn split(name: &str, folder: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if !folder && dot > 0 && name.len() - dot <= 17 && !name[dot..].contains(' ') => {
            name.split_at(dot)
        }
        _ => (name, ""),
    }
}

/// `name` with ` (note)` before its extension: `Recipes (conflict, laptop, 2026-12-15).md`, cut to
/// what a name may have and to `most` bytes; `None` when nothing of the name itself would be left.
pub(crate) fn with_note(name: &str, note: &str, folder: bool, most: usize) -> Option<String> {
    let (stem, extension) = split(name, folder);
    let stem = fit(stem, note.len() + 3 + extension.len(), most.min(MAX_NAME));
    (!stem.is_empty()).then(|| format!("{stem} ({note}){extension}"))
}

/// Whether `name` is `wanted` with a note about a conflict, from whatever day and computer.
pub(crate) fn is_conflict_of(name: &str, wanted: &str, folder: bool) -> bool {
    let (stem, extension) = split(wanted, folder);
    name.strip_suffix(extension)
        .and_then(|name| name.strip_suffix(')'))
        .and_then(|name| name.rsplit_once(" (conflict, "))
        .is_some_and(|(found, _)| {
            found == stem || !found.is_empty() && found.len() > 100 && stem.starts_with(found)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noted(name: &str, folder: bool, most: usize) -> Option<String> {
        with_note(name, "conflict, laptop, 2026-12-15", folder, most)
    }

    #[test]
    fn notes_go_before_the_extension() {
        for (name, folder, expected) in [
            (
                "Recipes.md",
                false,
                "Recipes (conflict, laptop, 2026-12-15).md",
            ),
            ("v1.0", true, "v1.0 (conflict, laptop, 2026-12-15)"),
            (".bashrc", false, ".bashrc (conflict, laptop, 2026-12-15)"),
        ] {
            assert_eq!(noted(name, folder, 1000).as_deref(), Some(expected));
            assert!(is_conflict_of(expected, name, folder));
        }
        let name = format!("{}.txt", "字".repeat(83));
        let long = noted(&name, false, 1000).unwrap_or_default();
        assert!(long.len() <= MAX_NAME && long.ends_with("2026-12-15).txt"));
        assert!(is_conflict_of(&long, &name, false));
    }

    #[test]
    fn a_noted_name_is_cut_to_the_path_or_not_given() {
        assert_eq!(
            noted("Recipes.md", false, 36).as_deref(),
            Some("Re (conflict, laptop, 2026-12-15).md")
        );
        assert_eq!(noted("Recipes.md", false, 34), None);
    }

    #[test]
    fn other_names_are_no_conflict_names() {
        for (name, wanted) in [
            ("a.txt", "a.txt"),
            ("b (conflict, laptop, 2026-12-15).txt", "a.txt"),
            ("a (conflict, laptop, 2026-12-15).md", "a.txt"),
            ("a (copy).txt", "a.txt"),
        ] {
            assert!(!is_conflict_of(name, wanted, false), "{name}");
        }
    }
}
