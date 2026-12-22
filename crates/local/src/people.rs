//! Who else can write to something of the user's.

use std::path::Path;

use rustix::io::Errno;

use crate::{item::Stat, write::access_list};

/// What is known of users and groups.
#[derive(Debug)]
pub(crate) struct Groups {
    mine: u32,
    user: u32,
    /// The user's own group is theirs alone, as most distributions set it up.
    private: bool,
    /// Nobody but `root` and the user is in the group 0.
    root_alone: bool,
    /// Whom `root` shows as: somebody else in a sandbox that maps only the user.
    root: u32,
}

impl Groups {
    pub(crate) fn read() -> Self {
        let read = |path| std::fs::read_to_string(path).ok();
        // A name in them may be in any encoding.
        let list = |path| std::fs::read(path).ok();
        let user = rustix::process::getuid().as_raw();
        let mine = rustix::process::getgid().as_raw();
        let root_is_mapped = read("/proc/self/uid_map")
            .unwrap_or_default()
            .lines()
            .any(|line| line.split_ascii_whitespace().next() == Some("0"));
        let root = if root_is_mapped {
            0
        } else {
            read("/proc/sys/kernel/overflowuid")
                .and_then(|uid| uid.trim().parse().ok())
                .unwrap_or(0)
        };
        let lists = if Path::new("/.flatpak-info").exists() {
            Lists::OfTheSandbox
        } else {
            list("/etc/passwd").zip(list("/etc/group")).map_or(
                Lists::Unreadable,
                |(passwd, group)| Lists::Read { passwd, group },
            )
        };
        Self {
            mine,
            user,
            private: lists.is_private(user, mine),
            root_alone: lists.is_roots_alone(user),
            root,
        }
    }

    /// Whether somebody other than the user and `root` can write to `item`, which `path` leads to.
    pub(crate) fn others_can_write(&self, stat: &Stat, path: &str) -> Result<bool, Errno> {
        Ok(others_can_write(stat, access_list(path)?.as_deref(), self))
    }

    pub(crate) fn is_root(&self, uid: u32) -> bool {
        uid == 0 || uid == self.root
    }

    fn is_mine_alone(&self, group: u32) -> bool {
        (self.root_alone && group == 0) || (self.private && group == self.mine)
    }
}

/// The system's lists of users and groups.
enum Lists {
    Read {
        passwd: Vec<u8>,
        group: Vec<u8>,
    },
    /// A Flatpak's own: they do not know who else is in a group.
    OfTheSandbox,
    Unreadable,
}

impl Lists {
    fn is_private(&self, uid: u32, gid: u32) -> bool {
        match self {
            Self::Read { passwd, group } => is_private(uid, gid, passwd, group),
            Self::OfTheSandbox => uid == gid,
            Self::Unreadable => false,
        }
    }

    /// Whether nobody but `root` and the user `uid` is in the group 0.
    fn is_roots_alone(&self, uid: u32) -> bool {
        match self {
            Self::Read { passwd, group } => is_roots_alone(uid, passwd, group),
            Self::OfTheSandbox | Self::Unreadable => false,
        }
    }
}

/// The first number of people's own accounts (`login.defs`).
const FIRST_PERSON: u32 = 1000;

fn entries(list: &[u8]) -> impl Iterator<Item = Vec<&[u8]>> {
    list.split(|byte| *byte == b'\n')
        .map(|line| line.split(|byte| *byte == b':').collect())
}

fn number(fields: &[&[u8]], at: usize) -> Option<u32> {
    std::str::from_utf8(fields.get(at)?).ok()?.parse().ok()
}

/// The members a group's line names.
fn members<'a>(fields: &[&'a [u8]]) -> Vec<&'a [u8]> {
    let list = fields.get(3).copied().unwrap_or_default();
    list.split(|byte| *byte == b',')
        .map(<[u8]>::trim_ascii)
        .filter(|member| !member.is_empty())
        .collect()
}

/// Whether the group 0 has no member but `root` and the user `uid`. System accounts that have it as
/// their own group (`sync`, `halt` and `operator` on Fedora) do not count: nobody works as them.
fn is_roots_alone(uid: u32, passwd: &[u8], group: &[u8]) -> bool {
    let mut may = Vec::new();
    for line in entries(passwd) {
        match number(&line, 2) {
            Some(user) if user == 0 || user == uid => may.extend(line.first().copied()),
            Some(user) if user >= FIRST_PERSON && number(&line, 3) == Some(0) => return false,
            _ => {}
        }
    }
    entries(group)
        .filter(|line| number(line, 2) == Some(0))
        .flat_map(|line| members(&line))
        .all(|member| may.contains(&member))
}

/// Whether nobody but the user `uid` is in the group `gid`, by the system's own lists. A group
/// they do not list (a network account's) counts as private when it has the user's number, the
/// usual way such groups are made.
fn is_private(uid: u32, gid: u32, passwd: &[u8], group: &[u8]) -> bool {
    let mut name = None;
    for line in entries(passwd) {
        if number(&line, 2) == Some(uid) {
            name = line.first().copied();
        } else if number(&line, 3) == Some(gid) {
            return false;
        }
    }
    match entries(group).find(|line| number(line, 2) == Some(gid)) {
        Some(line) => members(&line)
            .into_iter()
            .all(|member| Some(member) == name),
        None => uid == gid,
    }
}

/// Whether somebody other than the user and `root` can change a file, or add and rename things in a folder.
fn others_can_write(stat: &Stat, list: Option<&[u8]>, groups: &Groups) -> bool {
    const WRITE: u32 = 0o2;
    if stat.mode & WRITE != 0 {
        return true;
    }
    if stat.mode & (WRITE << 3) == 0 {
        // Without a list the group cannot; with one, these bits limit everybody in it.
        return false;
    }
    match list {
        None => !groups.is_mine_alone(stat.gid),
        Some(list) => {
            // Version 2: 4 bytes, then entries of tag, permissions (2 bytes each) and id (4).
            let Some((version, entries)) = list.split_at_checked(4) else {
                return true;
            };
            let (entries, []) = entries.as_chunks::<8>() else {
                return true;
            };
            if version != 2_u32.to_le_bytes() {
                return true;
            }
            entries.iter().any(|entry| {
                let tag = u16::from_le_bytes([entry[0], entry[1]]);
                let writes = u32::from(u16::from_le_bytes([entry[2], entry[3]])) & WRITE != 0;
                let id = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
                writes
                    && match tag {
                        0x02 => id != groups.user && !groups.is_root(id),
                        0x04 => !groups.is_mine_alone(stat.gid),
                        0x08 => !groups.is_mine_alone(id),
                        _ => false,
                    }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_private(uid: u32, gid: u32, passwd: &str, group: &str) -> bool {
        super::is_private(uid, gid, passwd.as_bytes(), group.as_bytes())
    }

    #[test]
    fn the_group_of_root_is_private_only_without_others() {
        let passwd = b"root:x:0:0::/root:/bin/sh\nhalt:x:7:0::/sbin:/sbin/halt\n\
            u:x:1000:1000::/home/u:/bin/sh\nv:x:1001:1001::/home/v:/bin/sh\n";
        let alone = |passwd: &[u8], group: &[u8]| {
            let lists = Lists::Read {
                passwd: passwd.into(),
                group: group.into(),
            };
            lists.is_roots_alone(1000)
        };
        for group in [&b"root:x:0:\n"[..], b"root:x:0:root,u\n", b""] {
            assert!(alone(passwd, group));
        }
        assert!(!alone(passwd, b"root:x:0:root,v\n"));
        assert!(!alone(passwd, b"root:x:0:somebody\n"));
        assert!(!alone(passwd, b"root:x:0:\nwheel:x:0:v\n"));
        let with_w = [&passwd[..], b"w:x:1002:0::/home/w:/bin/sh\n"].concat();
        assert!(!alone(&with_w, b"root:x:0:\n"));
        assert!(!Lists::OfTheSandbox.is_roots_alone(1000));
        assert!(!Lists::Unreadable.is_roots_alone(1000));
        let groups = |root_alone| Groups {
            mine: 1000,
            user: 1000,
            private: false,
            root_alone,
            root: 0,
        };
        assert!(groups(true).is_mine_alone(0));
        assert!(!groups(false).is_mine_alone(0));
    }

    #[test]
    fn lists_in_any_encoding_are_read() {
        let passwd = b"m\xfcller:x:1001:1001:M\xfcller:/home/m:/bin/sh\nu:x:1000:1000:\xff::\n";
        assert!(super::is_private(1000, 1000, passwd, b"u:x:1000:u\n"));
        assert!(!super::is_private(
            1000,
            1000,
            passwd,
            b"u:x:1000:m\xfcller\n"
        ));
        assert!(super::is_private(
            1001,
            1001,
            passwd,
            b"m:x:1001:m\xfcller\n"
        ));
    }

    #[test]
    fn a_group_is_private_only_without_others() {
        let passwd = "root:x:0:0::/root:/bin/sh\nu:x:1000:1000::/home/u:/bin/sh\n";
        let group = "root:x:0:\nu:x:1000:\nwheel:x:10:u\n";
        assert!(is_private(1000, 1000, passwd, group));
        assert!(is_private(1000, 1000, passwd, "u:x:1000:u\n"));
        assert!(!is_private(1000, 1000, passwd, "u:x:1000:u,v\n"));
        let shared = format!("{passwd}v:x:1001:1000::/home/v:/bin/sh\n");
        assert!(!is_private(1000, 1000, &shared, group));
        // A network account, which the files do not list.
        assert!(is_private(5000, 5000, passwd, group));
        assert!(!is_private(5000, 100, passwd, group));
    }

    #[test]
    fn a_group_nobody_can_look_up_is_not_private() {
        assert!(!Lists::Unreadable.is_private(1000, 1000));
        assert!(Lists::OfTheSandbox.is_private(1000, 1000));
        assert!(!Lists::OfTheSandbox.is_private(1000, 100));
        let empty = Lists::Read {
            passwd: Vec::new(),
            group: b"users:x:100:v\n".to_vec(),
        };
        assert!(!empty.is_private(1000, 100));
    }

    #[test]
    fn an_access_list_that_lets_somebody_write_is_seen() {
        let groups = Groups {
            mine: 1000,
            user: 1000,
            private: true,
            root_alone: true,
            root: 0,
        };
        let mut stat = Stat::at(rustix::fs::CWD, "/").unwrap();
        stat.gid = 1000;
        let list = |entries: &[(u16, u16, u32)]| {
            let mut list = 2_u32.to_le_bytes().to_vec();
            for (tag, permissions, id) in entries {
                list.extend(tag.to_le_bytes());
                list.extend(permissions.to_le_bytes());
                list.extend(id.to_le_bytes());
            }
            list
        };
        let can = |mode: u32, entries: Option<&[(u16, u16, u32)]>| {
            let mut stat = stat;
            stat.mode = mode;
            others_can_write(&stat, entries.map(list).as_deref(), &groups)
        };
        assert!(!can(0o755, None));
        assert!(!can(0o775, None));
        assert!(can(0o777, None));
        assert!(can(0o775, Some(&[(0x02, 7, 1001), (0x10, 7, u32::MAX)])));
        assert!(!can(0o755, Some(&[(0x02, 7, 1001), (0x10, 5, u32::MAX)])));
        assert!(!can(0o775, Some(&[(0x02, 7, 1000), (0x04, 7, u32::MAX)])));
        assert!(can(0o775, Some(&[(0x08, 7, 100)])));
        stat.gid = 100;
        assert!(others_can_write(
            &Stat {
                mode: 0o775,
                ..stat
            },
            None,
            &groups
        ));
    }
}
