//! The accounts as the rows of a list model: which rows a new list removes, inserts and
//! changes, so the views keep the delegates (and the field the user is typing in) of every
//! account that stays.

use super::view::Row;

/// One change of the rows, in the order they are made.
#[derive(Debug, Clone, PartialEq)]
pub enum RowChange {
    /// The row at this index leaves.
    Remove(usize),
    /// This row comes in at the index.
    Insert(usize, Row),
    /// The row at this index, the same account, now reads so.
    Change(usize, Row),
}

/// What turns `old` into `new`. Accounts are matched by id; one that moved leaves and comes in
/// again (the daemon keeps the order accounts were added in, so none does).
#[must_use]
pub fn changes(old: &[Row], new: &[Row]) -> Vec<RowChange> {
    let mut changes = Vec::new();
    let mut kept: Vec<&Row> = old.iter().collect();
    for index in (0..kept.len()).rev() {
        if !new.iter().any(|row| row.id == kept[index].id) {
            kept.remove(index);
            changes.push(RowChange::Remove(index));
        }
    }
    for (index, row) in new.iter().enumerate() {
        if let Some(now) = kept.get(index)
            && now.id == row.id
        {
            if *now != row {
                kept[index] = row;
                changes.push(RowChange::Change(index, row.clone()));
            }
            continue;
        }
        if let Some(later) = kept.iter().skip(index).position(|now| now.id == row.id) {
            kept.remove(index + later);
            changes.push(RowChange::Remove(index + later));
        }
        kept.insert(index, row);
        changes.push(RowChange::Insert(index, row.clone()));
    }
    // Only ids seen twice in `new` can leave rows behind; the machine never sends them.
    for index in (new.len()..kept.len()).rev() {
        changes.push(RowChange::Remove(index));
    }
    changes
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn row(id: u8, name: u8) -> Row {
        Row {
            id: id.to_string(),
            name: name.to_string(),
            ..Row::default()
        }
    }

    fn rows() -> impl Strategy<Value = Vec<Row>> {
        prop::collection::hash_map(0u8..8, 0u8..3, 0..8)
            .prop_map(|map| map.into_iter().map(|(id, name)| row(id, name)).collect())
    }

    #[test]
    fn only_what_differs_changes() {
        let old = [row(1, 0), row(2, 0), row(3, 0)];
        assert_eq!(changes(&old, &old), []);
        assert_eq!(
            changes(&old, &[row(1, 0), row(3, 1), row(4, 0)]),
            [
                RowChange::Remove(1),
                RowChange::Change(1, row(3, 1)),
                RowChange::Insert(2, row(4, 0)),
            ]
        );
    }

    proptest! {
        #[test]
        fn the_changes_turn_the_old_rows_into_the_new(old in rows(), new in rows()) {
            let mut rows = old.clone();
            for change in changes(&old, &new) {
                match change {
                    RowChange::Remove(index) => {
                        rows.remove(index);
                    }
                    RowChange::Insert(index, row) => rows.insert(index, row),
                    RowChange::Change(index, row) => {
                        prop_assert_eq!(&rows[index].id, &row.id);
                        rows[index] = row;
                    }
                }
            }
            prop_assert_eq!(rows, new);
        }
    }
}
