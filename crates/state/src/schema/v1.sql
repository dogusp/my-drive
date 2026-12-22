-- Schema version 1 of my-drive's state database (ARCHITECTURE §6, "The state database").
-- A migration is never edited once released: a change is a new file, v2.sql and on.
-- Every table is STRICT, so a value of the wrong type is an error, never silently converted.

-- What this database is: one row.
CREATE TABLE store (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    -- 32 hexadecimal digits, random, made when the file was created: the core keeps it to
    -- notice a database that was replaced.
    database_id TEXT NOT NULL CHECK (length(database_id) = 32),
    -- The account whose database this is; checked at every open.
    account_id TEXT NOT NULL CHECK (length(account_id) = 32),
    -- Unix seconds.
    created_at INTEGER NOT NULL,
    -- 'new'; 'replaced_unreadable' when an unreadable database was set aside for it; 'lost' when
    -- the caller knew of a database that was no longer there.
    origin TEXT NOT NULL CHECK (origin IN ('new', 'replaced_unreadable', 'lost')),
    -- The file name the unreadable database was set aside as.
    replaced_file TEXT,
    CHECK ((origin = 'replaced_unreadable') = (replaced_file IS NOT NULL))
) STRICT;

-- The account's drives: one in phase 1; shared libraries add more later (phase 4).
CREATE TABLE drive (
    drive_key INTEGER PRIMARY KEY,
    drive_id TEXT NOT NULL UNIQUE,
    -- The hash the provider reports for file content.
    hash_kind TEXT NOT NULL CHECK (hash_kind IN ('quick_xor')),
    -- Where the last complete change sequence ended (`@odata.deltaLink`); NULL before the
    -- first one and after a resync started.
    delta_link TEXT,
    -- The next page of the sequence in progress (`@odata.nextLink`); NULL at rest.
    next_link TEXT,
    -- 1 once a sequence has reached its last page: the tree has described the whole drive.
    complete INTEGER NOT NULL DEFAULT 0 CHECK (complete IN (0, 1)),
    -- 1 while the tree is exactly what a completed sequence left: 0 from a sequence's first page
    -- to its last one, through restarts, and from the start of a resync to its end. Nothing is
    -- planned against a tree that is not settled.
    settled INTEGER NOT NULL DEFAULT 0 CHECK (settled IN (0, 1)),
    -- Pages in a row, in this attempt at the sequence, that listed no item it had not listed.
    idle_pages INTEGER NOT NULL DEFAULT 0 CHECK (idle_pages >= 0),
    -- Times the feed could not go on (a link or page refused, a resync, a sequence without an
    -- end, a folder that came back) since a sequence of changes last completed without that. A
    -- full enumeration does not clear it: its delta link has yet to work.
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    -- 1 once a page of the sequence in progress listed an item (any attempt at it): its end then
    -- looks for present items whose folder is not there.
    listed_any INTEGER NOT NULL DEFAULT 0 CHECK (listed_any IN (0, 1)),
    -- Bumped when a sequence completes or restarts and when a full enumeration begins; items
    -- carry the generation that last listed them, so a sequence's last page knows what the
    -- sequence listed (deleted folders, full enumerations).
    generation INTEGER NOT NULL DEFAULT 1 CHECK (generation >= 1),
    -- Bumped by every applied page and every change of the exclusions: what was worked out from
    -- the tree (its totals) is out of date when this differs.
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    -- Why a full enumeration runs again (the provider's resync code), until the engine has
    -- compared it with the base; NULL otherwise, and for the first enumeration.
    resync TEXT CHECK (resync IN ('apply_differences', 'upload_differences')),
    CHECK (complete = 1 OR delta_link IS NULL),
    CHECK (settled = 0 OR (delta_link IS NOT NULL AND next_link IS NULL))
) STRICT;

-- The remote tree as the provider last described it, keyed by the provider's item id.
CREATE TABLE remote_item (
    drive_key INTEGER NOT NULL REFERENCES drive (drive_key) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    -- NULL for the drive's root and for an unusable item whose parent is not known. No foreign
    -- key: within a change sequence a child may arrive before its parent, and a parent may be
    -- outside what the drive lists.
    parent_id TEXT,
    -- NULL only for a tombstone whose name the provider left out (work drives do) and for an
    -- unusable item without one.
    name TEXT,
    -- NULL only for a tombstone of an item never seen whole.
    -- 'shortcut': an item standing for another drive's (Graph's remoteItem facet); 'unknown':
    -- none of the facets this version knows. Both are kept so a page stays whole; neither is
    -- synced as a file or entered as a folder.
    -- 'unusable_…': the item exists, but its name or parent cannot be used, for the reason the
    -- kind names. It is listed, so never 'missing', and reported; it and what is below it have
    -- no path and are never synced.
    kind TEXT CHECK (kind IN ('root', 'folder', 'file', 'package', 'shortcut', 'unknown',
                              'unusable_name', 'unusable_no_parent', 'unusable_invalid_parent',
                              'unusable_own_parent', 'unusable_other_drive')),
    size INTEGER CHECK (size >= 0),
    -- The content hash in the drive's hash kind, as the provider writes it.
    content_hash TEXT,
    etag TEXT,
    ctag TEXT,
    -- Milliseconds since 1970, the file system time the provider reports.
    modified_ms INTEGER,
    -- 'present'; 'deleted' when the provider said so. The others are our conclusion from its
    -- silence: 'with_folder' when a folder above it was deleted, 'missing' when a full enumeration
    -- did not list it; '…_confirmed' once a further sequence of changes completed without listing
    -- it. What is gone keeps its last known name, parent and content.
    state TEXT NOT NULL CHECK (state IN ('present', 'deleted', 'with_folder',
                                         'with_folder_confirmed', 'missing', 'missing_confirmed')),
    -- 1 when it is gone, yet something below it is present or only presumed gone: nothing may act
    -- on its absence.
    held INTEGER NOT NULL DEFAULT 0 CHECK (held IN (0, 1)),
    -- What it was before the sequence in progress (any attempt at it) made it gone or brought it
    -- back; NULL when it did neither. When a folder was gone before and is back at the end, the
    -- drive is listed in full.
    before TEXT CHECK (before IN ('present', 'gone')),
    seen_generation INTEGER NOT NULL CHECK (seen_generation >= 1),
    PRIMARY KEY (drive_key, item_id),
    CHECK (state <> 'present' OR kind IS NOT NULL),
    CHECK (state <> 'present' OR kind GLOB 'unusable_*'
           OR (kind = 'root') = (parent_id IS NULL)),
    CHECK (state <> 'present' OR kind GLOB 'unusable_*' OR kind = 'root' OR name IS NOT NULL),
    CHECK (parent_id IS NULL OR parent_id <> item_id),
    CHECK (state <> 'present' OR held = 0)
) STRICT, WITHOUT ROWID;

-- What a folder holds. With the kind before the name its subfolders are read without its files,
-- and with the size the whole tree is added up from this index alone. A query that walks the tree
-- names it (INDEXED BY) after a CROSS JOIN: SQLite's own choice, without statistics, reads the
-- whole drive for every folder.
CREATE INDEX remote_item_children ON remote_item (drive_key, parent_id, kind, name, size)
    WHERE state = 'present';

-- What a folder held, of what is gone.
CREATE INDEX remote_item_gone_children ON remote_item (drive_key, parent_id)
    WHERE state <> 'present';

-- The conclusions a further sequence of changes can confirm.
CREATE INDEX remote_item_unconfirmed ON remote_item (drive_key)
    WHERE state IN ('with_folder', 'missing');

CREATE INDEX remote_item_held ON remote_item (drive_key) WHERE held = 1;

-- What the sequence in progress made gone or brought back.
CREATE INDEX remote_item_turned ON remote_item (drive_key, before, state)
    WHERE before IS NOT NULL;

-- The tombstones by the generation that listed them: a sequence's last page finds the folders
-- it reported deleted without reading the whole drive.
CREATE INDEX remote_item_tombstones ON remote_item (drive_key, seen_generation)
    WHERE state = 'deleted';

-- A drive has one root at a time.
CREATE UNIQUE INDEX remote_item_one_root ON remote_item (drive_key)
    WHERE kind = 'root' AND state = 'present';

-- Selective sync: the folders the user chose not to keep on this computer, by item id, so a
-- rename or a move keeps the choice. Everything else syncs, new folders included.
CREATE TABLE excluded_folder (
    drive_key INTEGER NOT NULL REFERENCES drive (drive_key) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    PRIMARY KEY (drive_key, item_id)
) STRICT, WITHOUT ROWID;

-- A local folder bound to a drive folder (phase 1: the drive's root). Its local identity is
-- (file system id, inode, birth time), never st_dev (ARCHITECTURE §6).
CREATE TABLE sync_root (
    root_key INTEGER PRIMARY KEY,
    drive_key INTEGER NOT NULL REFERENCES drive (drive_key),
    remote_folder_id TEXT NOT NULL,
    -- The path's bytes: Linux paths need not be UTF-8.
    local_path BLOB NOT NULL CHECK (length(local_path) BETWEEN 1 AND 4096),
    -- statfs's f_fsid, 8 bytes.
    fs_id BLOB NOT NULL CHECK (length(fs_id) = 8),
    -- The inode number's 64 bits, stored as a signed integer.
    inode INTEGER NOT NULL,
    birth_sec INTEGER,
    birth_nsec INTEGER CHECK (birth_nsec BETWEEN 0 AND 999999999),
    created_at INTEGER NOT NULL,
    UNIQUE (drive_key, remote_folder_id),
    UNIQUE (local_path),
    CHECK ((birth_sec IS NULL) = (birth_nsec IS NULL))
) STRICT;

-- The base: what both sides had at the last successful sync of each item (ARCHITECTURE §6,
-- "Three trees"). Decisions compare each side with this, never the two sides directly.
CREATE TABLE base_item (
    root_key INTEGER NOT NULL REFERENCES sync_root (root_key) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    parent_id TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('folder', 'file')),
    -- The remote side.
    size INTEGER CHECK (size >= 0),
    content_hash TEXT,
    etag TEXT,
    ctag TEXT,
    modified_ms INTEGER,
    -- The local side: identity, then what tells a change.
    local_fs_id BLOB NOT NULL CHECK (length(local_fs_id) = 8),
    local_inode INTEGER NOT NULL,
    local_birth_sec INTEGER,
    local_birth_nsec INTEGER CHECK (local_birth_nsec BETWEEN 0 AND 999999999),
    local_size INTEGER NOT NULL CHECK (local_size >= 0),
    local_mtime_sec INTEGER NOT NULL,
    local_mtime_nsec INTEGER NOT NULL CHECK (local_mtime_nsec BETWEEN 0 AND 999999999),
    PRIMARY KEY (root_key, item_id),
    CHECK (parent_id <> item_id),
    CHECK ((local_birth_sec IS NULL) = (local_birth_nsec IS NULL))
) STRICT, WITHOUT ROWID;

CREATE INDEX base_item_children ON base_item (root_key, parent_id, name);

-- Hard links share an inode, so this index is not unique (ARCHITECTURE §6).
CREATE INDEX base_item_local ON base_item (root_key, local_fs_id, local_inode);
