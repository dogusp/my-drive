//! The schema and its versioned migrations.
//!
//! `PRAGMA user_version` is the schema version; `PRAGMA application_id` marks the file as
//! my-drive's. Each migration runs in one `IMMEDIATE` transaction with the version bump, so a
//! crash leaves the database at the version before or after it, never in between (SQLite's
//! DDL is transactional). Migrations are never edited once released: a change is a new one.

use rusqlite::{Connection, TransactionBehavior};

/// `PRAGMA application_id` of a my-drive state database: `MyDr` in ASCII.
pub(crate) const APPLICATION_ID: i32 = 0x4D79_4472;

/// One step of the schema.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Migration {
    /// The version this step brings the database to.
    pub(crate) version: i64,
    /// The statements.
    pub(crate) sql: &'static str,
}

/// Every migration, in order, from version 1.
pub(crate) const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    sql: include_str!("schema/v1.sql"),
}];

/// The version this build creates and the newest it reads.
pub(crate) const LATEST: i64 = 1;

/// The schema version of `conn`'s database.
pub(crate) fn version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// The application id of `conn`'s database.
pub(crate) fn application_id(conn: &Connection) -> rusqlite::Result<i32> {
    conn.pragma_query_value(None, "application_id", |row| row.get(0))
}

/// Brings `conn`'s database to [`LATEST`]. The caller has checked that it is not newer.
pub(crate) fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    migrate_with(conn, MIGRATIONS)
}

/// Runs every migration of `migrations` above the database's version, each in its own
/// transaction with its version bump.
pub(crate) fn migrate_with(
    conn: &mut Connection,
    migrations: &[Migration],
) -> rusqlite::Result<()> {
    for migration in migrations {
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Read inside the transaction: another connection may have migrated meanwhile.
        if version(&transaction)? >= migration.version {
            continue;
        }
        transaction.execute_batch(migration.sql)?;
        if migration.version == 1 {
            transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        }
        transaction.pragma_update(None, "user_version", migration.version)?;
        transaction.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a, 64 bits: enough to notice an edited migration.
    fn fingerprint(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    fn tables(conn: &Connection) -> Vec<String> {
        let mut statement = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn migrations_are_numbered_from_one_without_gaps() {
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(migration.version, i64::try_from(index).unwrap() + 1);
        }
        assert_eq!(MIGRATIONS.last().unwrap().version, LATEST);
    }

    /// A released migration is never edited (a database that ran it would differ from one that
    /// runs the edited one). When this fails, undo the edit and add a migration instead; only
    /// before the first release may the fingerprint be updated with the migration.
    #[test]
    fn released_migrations_are_not_edited() {
        let pinned: &[(i64, u64)] = &[(1, 0x27e9_9654_8cf7_5c03)];
        for (version, expected) in pinned {
            let migration = MIGRATIONS
                .iter()
                .find(|migration| migration.version == *version)
                .unwrap();
            assert_eq!(
                fingerprint(migration.sql),
                *expected,
                "migration {version} was edited: {:#x}",
                fingerprint(migration.sql)
            );
        }
    }

    #[test]
    fn a_new_database_is_brought_to_the_latest_version_once() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(version(&conn).unwrap(), LATEST);
        assert_eq!(application_id(&conn).unwrap(), APPLICATION_ID);
        let before = tables(&conn);
        assert_eq!(
            before,
            [
                "base_item",
                "drive",
                "excluded_folder",
                "recent_deletion",
                "remote_item",
                // SQLite's own, for the drive keys that are never given twice.
                "sqlite_sequence",
                "store",
                "sync_root"
            ]
        );
        // Running again changes nothing (the version says it is done).
        migrate(&mut conn).unwrap();
        assert_eq!(tables(&conn), before);
    }

    #[test]
    fn every_table_is_strict() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let mut statement = conn
            .prepare("SELECT name, strict FROM pragma_table_list WHERE schema = 'main' AND name NOT LIKE 'sqlite_%'")
            .unwrap();
        let rows: Vec<(String, i64)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 7);
        for (name, strict) in rows {
            assert_eq!(strict, 1, "{name} is not STRICT");
        }
    }

    /// A later migration keeps what the earlier ones stored, and one that fails leaves the
    /// database exactly at the version before it.
    #[test]
    fn a_failing_migration_leaves_the_version_before_it() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO drive (drive_id, hash_kind) VALUES ('d', 'quick_xor')",
            [],
        )
        .unwrap();
        let later = [
            MIGRATIONS[0],
            Migration {
                version: 2,
                sql: "ALTER TABLE drive ADD COLUMN note TEXT NOT NULL DEFAULT 'kept';",
            },
            Migration {
                version: 3,
                sql: "CREATE TABLE half (x INTEGER) STRICT; INSERT INTO nowhere VALUES (1);",
            },
        ];
        assert!(migrate_with(&mut conn, &later).is_err());
        assert_eq!(version(&conn).unwrap(), 2);
        assert!(!tables(&conn).contains(&"half".to_owned()));
        let (drive, note): (String, String) = conn
            .query_row("SELECT drive_id, note FROM drive", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!((drive.as_str(), note.as_str()), ("d", "kept"));
        // Fixed, it runs on from version 2.
        let fixed = [
            later[0],
            later[1],
            Migration {
                version: 3,
                sql: "CREATE TABLE half (x INTEGER) STRICT;",
            },
        ];
        migrate_with(&mut conn, &fixed).unwrap();
        assert_eq!(version(&conn).unwrap(), 3);
        assert!(tables(&conn).contains(&"half".to_owned()));
    }
}
