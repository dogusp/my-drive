//! The case table (`cases.txt`): every pair of changes, and the plan each must give.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic is how a test fails"
)]

mod support;

use my_drive_sync::{
    Action, Check, Choice, Decision, Hash, Lately, Limits, LocalTree, Mode, Options, Plan,
    RemoteId, RemoteTree, Resync, Side, Step, StepId, StopReason, Timestamp, plan,
};
use support::{Rules, base, binding, local, options, planned, remote, text};

/// Runs the table. With `MY_DRIVE_SYNC_CASES=print` it prints the plans as the table would have
/// them, for writing new cases: read every line before it goes into the file.
#[test]
fn every_case_gives_its_plan() {
    let print = std::env::var_os("MY_DRIVE_SYNC_CASES").is_some_and(|value| value == "print");
    let table = include_str!("cases.txt");
    let mut wrong = Vec::new();
    let mut count = 0;
    for case in table.split("\n== ").skip(1) {
        let mut lines = case.lines().filter(|line| !line.is_empty());
        let title = lines.next().unwrap();
        let (mut base, mut there, mut here) = ("", "=", "=");
        let mut expected = Vec::new();
        for line in lines {
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            match word {
                "base" => base = rest,
                "there" => there = rest,
                "here" => here = rest,
                ">" => expected.push(rest.to_owned()),
                _ => panic!("{title}: what is {line:?}?"),
            }
        }
        let found = planned(base, there, here, &options());
        count += 1;
        if print {
            println!("== {title}\nbase {base}\nthere {there}\nhere {here}");
            for line in &found {
                println!("> {line}");
            }
            println!();
        } else if found != expected {
            wrong.push(format!(
                "{title}\n  expected {expected:#?}\n  found {found:#?}"
            ));
        }
    }
    assert!(count > 100, "only {count} cases were read");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn with(change: impl FnOnce(&mut Options)) -> Options {
    let mut options = options();
    change(&mut options);
    options
}

fn download_only() -> Options {
    with(|options| options.mode = Mode::DownloadOnly)
}

/// Lines of a plan whose trees do not have the twenty other files.
fn alone(before: &str, there: &str, here: &str, options: &Options) -> Vec<String> {
    let remote = remote(there, "root", false);
    let (local, paths) = local(here, 1, false);
    let base = base_alone(before);
    text(
        &plan(&base, &remote, &local, options, &Rules),
        &remote,
        &paths,
    )
}

fn base_alone(before: &str) -> my_drive_sync::Base {
    let all = base(before, binding());
    let items = all
        .items()
        .iter()
        .filter(|item| !item.name.starts_with("other"))
        .cloned()
        .collect();
    my_drive_sync::Base::new(binding(), items).unwrap()
}

fn many(count: usize) -> String {
    (1..=count)
        .map(|number| format!("{number} f{number:04}=x"))
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn download_only_never_changes_the_drive() {
    let options = download_only();
    for (what, before, there, here, expected) in [
        ("edited here", "1 a=x", "=", "1 a=new", vec![]),
        ("created here", "", "=", "1 a=x", vec![]),
        ("deleted here", "1 a=x", "=", "", vec![]),
        ("renamed here", "1 a=x", "=", "1 b=x", vec![]),
        (
            "created there",
            "",
            "1 d/ | 2 d/a=x",
            "",
            vec!["make here d for 1", "download 2 to d/a"],
        ),
        (
            "edited there",
            "1 a=x",
            "1 a=new",
            "=",
            vec!["replace a with 1"],
        ),
        (
            "renamed there",
            "1 a=x",
            "1 b=x",
            "=",
            vec!["move here a to b"],
        ),
        (
            "deleted there",
            "1 a=x",
            "1 a=x !deleted",
            "=",
            vec!["trash a +0 Deleted"],
        ),
        (
            "edited on both",
            "1 a=x",
            "1 a=new",
            "1 a=mine",
            vec!["keep both 1 and a as a (conflict, laptop, 2026-12-22), forget 1 first"],
        ),
    ] {
        assert_eq!(planned(before, there, here, &options), expected, "{what}");
    }
}

#[test]
fn a_file_deleted_there_and_edited_here_stays_in_download_only() {
    let found = planned("1 a=x", "1 a=x !deleted", "1 a=new", &download_only());
    assert!(
        found.iter().all(|line| line.starts_with("forget")),
        "{found:?}"
    );
}

#[test]
fn first_sync_with_files_already_there_deletes_nothing() {
    // The same on both sides, only there, only here, and different.
    let found = alone(
        "",
        "1 same=x | 2 there=x | 3 d/ | 4 d/other.txt=drive",
        "51 same=x | 52 here=y | 53 d/ | 54 d/other.txt=mine",
        &options(),
    );
    assert_eq!(
        found,
        [
            "download 2 to there",
            "record d = 3",
            "upload here to here",
            "record same = 1",
            "keep both 4 and d/other.txt as other (conflict, laptop, 2026-12-22).txt",
        ]
    );
}

#[test]
fn a_folder_that_is_another_one_empties_the_base_and_deletes_nothing() {
    let before = base("1 a=x | 2 b=y", binding());
    let there = remote("1 a=x | 2 b=y", "root", true);
    let (here, paths) = local("51 a=x", 2, true);
    let found = plan(&before, &there, &here, &options(), &Rules);
    assert!(found.fresh_base);
    assert!(
        found
            .steps
            .iter()
            .all(|step| matches!(step.action, Action::Record { .. } | Action::Download { .. }))
    );
    assert!(text(&found, &there, &paths).contains(&"download 2 to b".to_owned()));
}

#[test]
fn a_missing_folder_stops_everything() {
    let before = base("1 a=x", binding());
    let there = remote("1 a=x", "root", true);
    let found = plan(&before, &there, &LocalTree::missing(), &options(), &Rules);
    assert_eq!(found.stops.len(), 1);
    assert_eq!(found.stops[0].reason, StopReason::FolderMissing);
    assert_eq!(found.steps, []);
}

#[test]
fn a_root_with_a_new_id_keeps_its_items() {
    let before = base("1 a=x | 2 d/ | 3 d/b=y", binding());
    let there = remote("1 a=x | 2 d/ | 3 d/b=y", "new-root", true);
    let (here, paths) = local("1 a=x | 2 d/ | 3 d/b=y", 1, true);
    let found = plan(&before, &there, &here, &options(), &Rules);
    assert!(!found.is_empty());
    assert_eq!(
        text(&found, &there, &paths),
        ["the drive's folder was root"]
    );
}

#[test]
fn a_drive_listed_with_new_ids_keeps_its_files() {
    let options = with(|options| options.resync = Some(Resync::UploadDifferences));
    let found = planned(
        "1 a=x | 2 d/ | 3 d/b=y",
        "71 a=x | 72 d/ | 73 d/b=y",
        "=",
        &options,
    );
    assert_eq!(
        found,
        [
            "record a = 71, was 1",
            "record d = 72, was 2",
            "record d/b = 73, was 3"
        ]
    );
}

#[test]
fn what_a_resync_does_not_list_is_uploaded_again_or_asked_for() {
    let upload = with(|options| options.resync = Some(Resync::UploadDifferences));
    // The drive may only have left it out, so it is asked first.
    assert_eq!(planned("1 a=x", "", "=", &upload), ["exists 1?"]);
    assert_eq!(
        planned("1 a=x", "1 a=x !notfound", "=", &upload),
        ["upload a to a, was 1"]
    );
    // Unless the drive listed it as deleted.
    assert_eq!(
        planned("1 a=x", "1 a=x !deleted", "=", &upload),
        ["trash a +0 Deleted"]
    );
    let apply = with(|options| options.resync = Some(Resync::ApplyDifferences));
    assert_eq!(planned("1 a=x", "", "=", &apply), ["exists 1?"]);
}

#[test]
fn a_mass_deletion_stops_and_asks() {
    let before = many(100);
    let few = many(70);
    let more = many(69);
    let deleted = |kept: usize| {
        (1..=100)
            .map(|number| {
                let gone = if number > kept { " !deleted" } else { "" };
                format!("{number} f{number:04}=x{gone}")
            })
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let options = options();
    // Exactly the limit passes, one more does not; on either side.
    assert_eq!(alone(&before, &before, &few, &options).len(), 30);
    assert_eq!(
        alone(&before, &before, &more, &options),
        ["stop: 31 of 100 Remote TooMany"]
    );
    assert_eq!(alone(&before, &deleted(70), &before, &options).len(), 30);
    assert_eq!(
        alone(&before, &deleted(69), &before, &options),
        ["stop: 31 of 100 Local TooMany"]
    );
    // The number counts as well as the share.
    let five = with(|options| options.limits = Limits::new(90, 5).unwrap());
    assert_eq!(
        alone(&before, &before, &many(94), &five),
        ["stop: 6 of 100 Remote TooMany"]
    );
    // Moving them all is no deletion.
    let moved = format!("900 d/ | {}", before.replace(" f", " d/f"));
    assert_eq!(alone(&before, &before, &moved, &options).len(), 101);
}

#[test]
fn deletions_not_proven_yet_count_and_are_asked_for_first() {
    let found = alone(&many(100), &many(60), &many(100), &options());
    assert_eq!(found.len(), 40);
    assert!(
        found.iter().all(|line| line.starts_with("exists ")),
        "{found:?}"
    );
}

#[test]
fn a_drive_that_looks_empty_never_deletes() {
    let all = many(10);
    let stopped = ["stop: 10 of 10 Local LooksEmpty"];
    let gone = all.replace("=x", "=x !deleted");
    assert_eq!(alone(&all, &gone, &all, &options()), stopped);
    assert_eq!(alone(&all, "", &all, &options()), stopped);
    let decided = with(|options| options.decisions = decide(Side::Local, 10, Choice::Delete));
    assert_eq!(alone(&all, &gone, &all, &decided), stopped);
    let back = with(|options| options.decisions = decide(Side::Local, 10, Choice::BringBack));
    let found = alone(&all, &gone, &all, &back);
    assert_eq!(
        found
            .iter()
            .filter(|line| line.starts_with("upload"))
            .count(),
        10
    );
}

fn decide(side: Side, count: usize, choice: Choice) -> Vec<Decision> {
    (1..=count)
        .map(|number| Decision {
            side,
            id: RemoteId::new(&number.to_string()),
            choice,
        })
        .collect()
}

#[test]
fn the_answer_to_a_stop_is_done() {
    let all = many(4);
    let delete = with(|options| options.decisions = decide(Side::Remote, 4, Choice::Delete));
    let found = alone(&all, &all, "", &delete);
    assert_eq!(
        found,
        [
            "recycle 1 +0",
            "recycle 2 +0",
            "recycle 3 +0",
            "recycle 4 +0"
        ]
    );
    let back = with(|options| options.decisions = decide(Side::Remote, 4, Choice::BringBack));
    let found = alone(&all, &all, "", &back);
    assert_eq!(
        found
            .iter()
            .filter(|line| line.starts_with("download"))
            .count(),
        4
    );
    assert!(!found.iter().any(|line| line.starts_with("recycle")));
}

#[test]
fn a_conflict_name_that_is_taken_gets_a_number() {
    let found = planned(
        "1 a.txt=x",
        "1 a.txt=drive | 2 A (Conflict, laptop, 2026-12-22).txt=z",
        "1 a.txt=mine | 53 a (conflict, laptop, 2026-12-22, 2).txt=w",
        &options(),
    );
    assert!(
        found.contains(
            &"keep both 1 and a.txt as a (conflict, laptop, 2026-12-22, 3).txt, forget 1 first"
                .to_owned()
        ),
        "{found:?}"
    );
}

#[test]
fn a_path_that_would_be_too_long_is_reported() {
    let short = with(|options| options.path_limit = 10);
    let found = planned("", "1 folder/ | 2 folder/long.txt=x", "", &short);
    assert_eq!(found, ["make here folder for 1", "tell PathTooLong  (2)"]);
}

/// Every deletion looks again at what proves it, and at everything that goes with it.
#[test]
fn a_deletion_checks_its_proof_and_what_is_inside() {
    let before = "1 d/ | 2 d/a=x";
    let run = |there: &str, here: &str| -> (Plan, RemoteTree) {
        let there = remote(there, "root", true);
        let (here, _) = local(here, 1, true);
        (
            plan(&base(before, binding()), &there, &here, &options(), &Rules),
            there,
        )
    };
    let (found, _) = run("1 d/ !deleted | 2 d/a=x !deleted", before);
    let checks = found.steps[0].checks();
    assert!(checks.contains(&Check::RemoteGone(RemoteId::new("1"))));
    assert!(
        checks.iter().any(
            |check| matches!(check, Check::LocalHoldsOnly(_, contents) if contents.len() == 1)
        )
    );
    assert_eq!(found.steps[0].base.remove.len(), 2);
    let (found, _) = run(before, "");
    let checks = found.steps[0].checks();
    assert!(checks.iter().any(
        |check| matches!(check, Check::LocalStillAbsent(path, _) if path.path().ends_with("d/a"))
    ));
    assert!(
        checks.iter().any(
            |check| matches!(check, Check::RemoteHoldsOnly(_, contents) if contents.len() == 1)
        )
    );
}

/// `before` and `here` with a hundred files each, `gone` of them deleted here, after others were
/// deleted there lately.
fn after_others(gone: usize, lately: usize) -> Vec<String> {
    let before = many(100);
    let there = remote(&before, "root", false);
    let (here, paths) = local(&many(100 - gone), 1, false);
    let base = base_alone(&before).deleted_lately(Lately {
        local: 0,
        remote: lately,
    });
    let found = plan(&base, &there, &here, &options(), &Rules);
    text(&found, &there, &paths)
}

#[test]
fn what_was_deleted_lately_counts_too() {
    // 30 % of the 120 files there were before.
    assert_eq!(after_others(16, 20).len(), 16);
    assert_eq!(after_others(17, 20), ["stop: 17 of 100 Remote TooMany"]);
    // Nothing left to delete is nothing to ask.
    assert_eq!(after_others(0, 90), [""; 0]);
    // The other side has its own count.
    let before = many(100);
    let there = remote(&before, "root", false);
    let (here, _) = local(&many(75), 1, false);
    let base = base_alone(&before).deleted_lately(Lately {
        local: 40,
        remote: 0,
    });
    let found = plan(&base, &there, &here, &options(), &Rules);
    assert_eq!((found.stops.len(), found.steps.len()), (0, 25));
}

#[test]
fn deletions_waiting_for_a_hash_count() {
    let before = many(100);
    let gone = before.replace("=x", "=x !deleted") + " | 900 stays=x";
    let here = before.replace("=x", "=x !touched !unhashed");
    let found = alone(&before, &gone, &here, &options());
    let asks = found.iter().filter(|line| line.starts_with("hash "));
    assert_eq!(asks.count(), 100, "{found:?}");
    // One of them proven would be deleted alone, were the others not counted.
    let one = here.replacen(" !touched !unhashed", "", 1);
    let found = alone(&before, &gone, &one, &options());
    assert!(
        !found.iter().any(|line| line.starts_with("trash")),
        "{found:?}"
    );
    assert!(
        !found.iter().any(|line| line.starts_with("stop")),
        "{found:?}"
    );
}

#[test]
fn only_an_exclusion_the_user_chose_is_not_counted() {
    let inside = many(100).replace(" f", " d/f");
    // The folder with all of them is excluded.
    let all = format!("900 d/ | {inside}");
    let excluded = all.replacen("d/ ", "d/ !excluded ", 1);
    let found = alone(&all, &excluded, &all, &options());
    assert_eq!(found, ["trash d +100 Excluded"]);
    // They are moved there into one that is.
    let before = format!("900 d/ | {}", many(100));
    let here = many(100);
    let found = alone(&before, &excluded, &here, &options());
    assert_eq!(found, ["stop: 100 of 100 Local TooMany"]);
    let back = with(|options| options.decisions = decide(Side::Local, 100, Choice::BringBack));
    let found = alone(&before, &excluded, &here, &back);
    assert!(
        !found.iter().any(|line| line.starts_with("trash")),
        "{found:?}"
    );
    let delete = with(|options| options.decisions = decide(Side::Local, 100, Choice::Delete));
    let found = alone(&before, &excluded, &here, &delete);
    let trashed = found.iter().filter(|line| line.starts_with("trash"));
    assert_eq!(trashed.count(), 100, "{found:?}");
}

#[test]
fn download_only_leaves_what_was_moved_out_of_an_excluded_folder() {
    let options = download_only();
    for (before, there, here) in [
        (
            "1 d/ | 2 d/a=x | 3 d/b=y",
            "1 d/ !excluded | 2 d/a=x | 3 d/b=y",
            "1 d/ | 2 a=x | 3 d/b=y",
        ),
        (
            "1 d/ | 2 d/a=x | 3 d/b=y",
            "1 d/ !excluded | 2 d/a=x | 3 d/b=y",
            "1 d/ | 2 a=new | 3 d/b=y",
        ),
        (
            "1 d/ | 2 d/a/ | 4 d/a/c=x | 3 d/b=y",
            "1 d/ !excluded | 2 d/a/ | 4 d/a/c=x | 3 d/b=y",
            "1 d/ | 2 a/ | 4 a/c=x | 3 d/b=y",
        ),
    ] {
        let found = planned(before, there, here, &options);
        assert!(
            found.contains(&"trash d +1 Excluded".to_owned()),
            "{found:?}"
        );
        assert!(
            found.contains(&"tell InExcluded a (2)".to_owned()),
            "{found:?}"
        );
        assert_eq!(found.len(), 2, "{found:?}");
    }
}

fn plan_of(before: &str, there: &str, here: &str) -> Plan {
    let there = remote(there, "root", true);
    let (here, _) = local(here, 1, true);
    plan(&base(before, binding()), &there, &here, &options(), &Rules)
}

/// The path is the one the folder has here now, not the one the base has.
#[test]
fn a_deletion_is_proven_at_the_path_the_folder_has_now() {
    let found = plan_of("1 d/ | 2 d/a=x", "1 d/ | 2 d/a=x", "1 d:x/");
    let checks: Vec<Check> = found.steps.iter().flat_map(Step::checks).collect();
    let absent = checks.iter().find_map(|check| match check {
        Check::LocalStillAbsent(path, identity) => Some((path.path(), identity.inode)),
        _ => None,
    });
    assert_eq!(absent, Some(("d:x/a".into(), 2)));
}

fn step(found: &Plan, is: impl Fn(&Action) -> bool) -> (StepId, &Step) {
    (0..)
        .map(StepId)
        .zip(&found.steps)
        .find(|(_, step)| is(&step.action))
        .unwrap()
}

/// Whether `later` waits for `earlier`, itself or through others.
fn waits(found: &Plan, later: StepId, earlier: StepId) -> bool {
    found.steps[later.0 as usize]
        .after
        .iter()
        .any(|step| *step == earlier || waits(found, *step, earlier))
}

#[test]
fn a_folder_moves_after_every_step_whose_path_goes_through_it() {
    let found = plan_of(
        "1 d/ | 2 x/ | 3 y=x | 4 e/",
        "4 f/ | 1 e/ | 2 d/ | 3 e/y=x",
        "1 d/ | 2 x/ | 3 y=x | 4 e/",
    );
    let move_from = |name: &'static str| {
        step(&found, move |action| {
            matches!(action, Action::MoveLocal { from, .. } if from.name.to_str() == Some(name))
        })
        .0
    };
    assert!(waits(&found, move_from("d"), move_from("y")));
    assert!(waits(&found, move_from("x"), move_from("d")));
}

/// Folders turned inside out: no order of the steps ever has the base say that each is in the other.
#[test]
fn a_place_is_recorded_after_that_of_its_folder() {
    let found = plan_of(
        "1 a/ | 2 a/b/ | 3 a/f=x",
        "2 b/ | 1 b/a/ | 3 b/a/f=x",
        "2 b/ | 1 b/a/ | 3 b/a/f=x",
    );
    let recorded = |id: &str| {
        (0..)
            .map(StepId)
            .zip(&found.steps)
            .find(|(_, step)| step.id == Some(RemoteId::new(id)) && step.base.place.is_some())
            .unwrap()
            .0
    };
    assert!(waits(&found, recorded("1"), recorded("2")));
    // Where the folder itself is still inside it by the base, the place has to wait.
    let found = plan_of(
        "1 a/ | 2 a/b/ | 3 a/f=x",
        "1 a/ !deleted | 2 b/ | 3 a/f=x !deleted",
        "2 b/ | 1 b/a/ | 3 b/a/f=x",
    );
    let (_, made) = step(&found, |action| {
        matches!(action, Action::CreateRemoteFolder { .. })
    });
    assert_eq!(made.base.place, None);
}

/// Without birth times only its place tells what became of a file.
#[test]
fn a_file_whose_folder_left_the_base_is_not_deleted_without_birth_times() {
    let kept = |text: &str| {
        let items = base(text, binding()).items().to_vec();
        let items = items.into_iter().filter(|item| item.id.as_str() != "1");
        my_drive_sync::Base::new(binding(), items.collect()).unwrap()
    };
    let run = |before: &str| {
        let before = kept(before);
        let there = remote("1 lost+found/ | 2 lost+found/a=x", "root", true);
        let (here, _) = local("", 1, true);
        let found = plan(&before, &there, &here, &options(), &Rules);
        let deletes = |step: &Step| matches!(step.action, Action::DeleteRemote { .. });
        found.steps.iter().any(deletes)
    };
    assert!(!run("1 lost+found/ | 2 lost+found/a=x !no-birth"));
    assert!(run("1 lost+found/ | 2 lost+found/a=x"));
}

#[test]
fn what_is_forgotten_goes_before_what_takes_its_place() {
    for (before, there, here) in [
        ("1 a=x !removing-here", "1 a=x !deleted | 2 a=y", "52 a=z"),
        ("1 c/ | 2 d/", "1 e/ | 2 d/ !deleted", "2 e/"),
    ] {
        let found = plan_of(before, there, here);
        let (forget, _) = step(&found, |action| *action == Action::Forget);
        let (other, _) = step(&found, |action| {
            matches!(action, Action::KeepBoth { .. } | Action::Record { .. })
        });
        assert!(waits(&found, other, forget), "{found:?}");
    }
}

/// A step that fails leaves the base as good as it was.
#[test]
fn an_upload_or_a_download_over_a_file_never_forgets_its_item_first() {
    // The file was saved by renaming, and the old one is still here.
    let found = plan_of("1 a=x", "1 a=x", "51 a=new | 1 a~=x");
    let (_, update) = step(&found, |action| matches!(action, Action::Update { .. }));
    let adopt = update.base.adopt.as_ref().unwrap();
    assert_eq!(update.base.forget, None);
    assert_eq!(adopt.local.identity.inode, 51);
    assert_eq!(adopt.local.mtime, Timestamp::NEVER);
    assert_eq!(adopt.local_hash, None);
    // The same with a newer version there: here nothing was changed.
    let found = plan_of("1 a=x", "1 a=new", "51 a=x | 1 a~=x");
    let (_, replace) = step(&found, |action| matches!(action, Action::Replace { .. }));
    let adopt = replace.base.adopt.as_ref().unwrap();
    assert_eq!(replace.base.forget, None);
    assert_eq!(adopt.local.identity.inode, 51);
    assert_eq!(adopt.local_hash, Some(Hash::new("x")));
}

/// What is left of a file my-drive deleted before a crash may be another hard link of it, which is
/// one item with a new file on the drive by now. The deletion counts all the same.
#[test]
fn a_deletion_before_a_crash_counts_when_a_hard_link_is_left() {
    let options = with(|options| options.limits = Limits::new(50, 10).unwrap());
    let found = alone(
        "1 a=x !removing-here | 2 b=y | 3 c=z",
        "1 a=x !deleted | 2 b=y !deleted | 3 c=z | 4 d=n",
        "1 d=x | 2 b=y | 3 c=z",
        &options,
    );
    assert_eq!(found, ["stop: 1 of 3 Local TooMany"]);
}

#[test]
fn a_conflict_name_fits_the_path_limit() {
    let short = with(|options| options.path_limit = 40);
    let long = "a-name-of-thirty-letters-or-so";
    let found = planned(
        &format!("1 {long}=x"),
        &format!("1 {long}=drive"),
        &format!("1 {long}=here"),
        &short,
    );
    let [line] = &found[..] else {
        panic!("{found:?}")
    };
    let copy = line.split(" as ").nth(1).unwrap();
    let copy = copy.trim_end_matches(", forget 1 first");
    assert!(copy.len() <= 40 && copy.contains("(conflict"), "{copy}");
}

/// Every file gets the name of the next one, and the last one's new name is taken: looked at again
/// one by one, without starting over for each.
#[test]
fn a_long_chain_of_names_blocked_at_its_end_is_quick() {
    let count = 20_000;
    let named = |shift: usize| {
        (1..=count)
            .map(|number| format!("{} f{:04}=x", 10_000 + number, number + shift))
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let (before, there) = (named(0), named(1));
    let here = format!("{before} | 90001 f{:04}=x !link", count + 1);
    let there = remote(&there, "root", false);
    let (here, _) = local(&here, 1, false);
    let start = std::time::Instant::now();
    let found = plan(&base_alone(&before), &there, &here, &options(), &Rules);
    assert_eq!(found.steps, []);
    assert!(found.reports.len() >= count);
    // A second at most, were it not for the slowest of machines.
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
}
