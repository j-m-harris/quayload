//! Whole syncs against mtp-rs's virtual device, checked through the folder behind it.

use mtp_rs::mtp::{MtpDevice, Storage};
use mtp_rs::virtual_device::{VirtualDeviceConfig, VirtualStorageConfig};
use quayload_sync::browse::{Downloaded, fetch};
use quayload_sync::execute::{Event, execute};
use quayload_sync::plan::{Known, Options, Plan, plan};
use quayload_sync::remove::{Choice, Removal, Removed, Request, carry_out, look};
use quayload_sync::scan;
use quayload_sync::session::Source;
use quayload_sync::usage::{Tree, Usage, read_all};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const NONE: &Options = &Options {
    delete: false,
    trust_size: false,
    skip: Vec::new(),
};
const TRUST: &Options = &Options {
    delete: false,
    trust_size: true,
    skip: Vec::new(),
};
const DELETE: &Options = &Options {
    delete: true,
    trust_size: false,
    skip: Vec::new(),
};

fn write(root: &Path, path: &str, content: &str, age_days: u64) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    let time = SystemTime::now() - Duration::from_secs(age_days * 86_400);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn tree(root: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace(std::path::MAIN_SEPARATOR, "/");
            if path.is_dir() {
                out.push((format!("{name}/"), String::new()));
                walk(root, &path, out);
            } else {
                out.push((name, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

struct Rig {
    local: TempDir,
    phone: TempDir,
    known: Known,
}

impl Rig {
    fn new() -> Self {
        let phone = tempfile::tempdir().unwrap();
        std::fs::create_dir(phone.path().join("Music")).unwrap();
        Self {
            local: tempfile::tempdir().unwrap(),
            phone,
            known: Known::new(),
        }
    }

    fn here(&self, path: &str, content: &str, age: u64) {
        write(self.local.path(), path, content, age);
    }

    fn there(&self, path: &str, content: &str, age: u64) {
        write(&self.phone.path().join("Music"), path, content, age);
    }

    async fn storage(&self) -> Storage {
        let device = MtpDevice::builder()
            .open_virtual(VirtualDeviceConfig {
                serial: format!("{:?}", self.phone.path()),
                storages: vec![VirtualStorageConfig {
                    description: "Internal".into(),
                    capacity: 1 << 30,
                    backing_dir: self.phone.path().to_path_buf(),
                    read_only: false,
                }],
                event_poll_interval: Duration::ZERO,
                watch_backing_dirs: false,
                ..Default::default()
            })
            .await
            .unwrap();
        device.storages().await.unwrap().remove(0)
    }

    /// Plan, and run it unless `stop_at` names a file: then stop once that file starts sending.
    async fn sync(&mut self, options: &Options, stop_at: Option<&str>) -> (Plan, bool) {
        let storage = self.storage().await;
        let root = scan::find_folder(&storage, "Music").await.unwrap().unwrap();
        let there = scan::phone(&storage, root, |_| ControlFlow::Continue(()))
            .await
            .unwrap();
        let here = scan::local(self.local.path(), |_| ControlFlow::Continue(()))
            .unwrap()
            .0;
        let plan = plan(&here, &there, &self.known, options);
        let local = self.local.path();
        let done = execute(
            &storage,
            root,
            &there,
            local,
            &plan,
            &mut self.known,
            |e| match e {
                Event::Sending { path, .. } if Some(path) == stop_at => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            },
        )
        .await;
        (plan, done.is_ok())
    }

    fn mirrors(&self) -> bool {
        tree(self.local.path()) == tree(&self.phone.path().join("Music"))
    }
}

#[tokio::test]
async fn a_new_library_is_copied_and_then_left_alone() {
    let mut rig = Rig::new();
    rig.here("a/1.mp3", "one", 30);
    rig.here("a/deep/2.mp3", "two", 20);
    rig.here("loose.mp3", "three", 10);
    let (plan, ok) = rig.sync(NONE, None).await;
    assert!(ok && plan.uploads.len() == 3);
    assert!(rig.mirrors());
    // The dates alone must be enough, without the saved record.
    rig.known.clear();
    assert!(rig.sync(NONE, None).await.0.is_empty());
}

#[tokio::test]
async fn a_split_library_is_merged_without_sending_it_again() {
    let mut rig = Rig::new();
    for (path, content) in [
        ("a/1.mp3", "one"),
        ("a/2.mp3", "two"),
        ("b/1.mp3", "bee"),
        ("c.mp3", "sea"),
    ] {
        rig.here(path, content, 30);
    }
    rig.there("primary/a/1.mp3", "one", 1);
    rig.there("primary/a/2.mp3", "two", 1);
    rig.there("primary/c.mp3", "sea", 1);
    rig.there("secondary/b/1.mp3", "bee", 1);
    let (plan, ok) = rig.sync(TRUST, None).await;
    assert!(ok && plan.uploads.is_empty() && plan.replacements.is_empty());
    assert_eq!(plan.moves.len(), 3);
    assert!(
        rig.mirrors(),
        "primary and secondary should be gone: {:?}",
        tree(rig.phone.path())
    );
    // Accepted files stay accepted without trusting sizes again.
    assert!(rig.sync(NONE, None).await.0.is_empty());
}

#[tokio::test]
async fn phone_only_and_hidden_files_survive_a_merge() {
    let mut rig = Rig::new();
    rig.here("a/1.mp3", "one", 30);
    rig.there("secondary/a/1.mp3", "one", 1);
    rig.there("secondary/other/x.mp3", "keep", 1);
    rig.there("primary/.nomedia", "keep", 1);
    let (plan, ok) = rig.sync(TRUST, None).await;
    assert!(ok && plan.only_on_phone.len() == 1);
    let files = tree(&rig.phone.path().join("Music"));
    for kept in ["a/1.mp3", "secondary/other/x.mp3", "primary/.nomedia"] {
        assert!(
            files.iter().any(|(path, _)| path == kept),
            "{kept} is missing from {files:?}"
        );
    }
}

#[tokio::test]
async fn an_emptied_folder_with_a_hidden_file_is_kept() {
    let mut rig = Rig::new();
    rig.here("1.mp3", "one", 30);
    rig.there("primary/1.mp3", "one", 1);
    rig.there("primary/.keep", "hidden", 1);
    assert!(rig.sync(TRUST, None).await.1);
    assert!(rig.phone.path().join("Music/primary/.keep").exists());
    assert!(rig.phone.path().join("Music/1.mp3").exists());
}

#[tokio::test]
async fn changed_files_are_replaced_and_extras_deleted_on_request() {
    let mut rig = Rig::new();
    rig.here("a/1.mp3", "new version", 1);
    rig.there("a/1.mp3", "old", 30);
    rig.there("gone/2.mp3", "extra", 30);
    let (plan, ok) = rig.sync(DELETE, None).await;
    assert!(ok && plan.replacements.len() == 1 && plan.deletions.len() == 1);
    assert!(rig.mirrors(), "{:?}", tree(rig.phone.path()));
}

#[tokio::test]
async fn stopping_a_replacement_keeps_the_old_file_and_a_rerun_finishes() {
    let mut rig = Rig::new();
    rig.here("a/1.mp3", "new version", 1);
    rig.here("a/2.mp3", "second", 1);
    rig.there("a/1.mp3", "old", 30);
    assert!(!rig.sync(NONE, Some("a/1.mp3")).await.1);
    let old = std::fs::read_to_string(rig.phone.path().join("Music/a/1.mp3")).unwrap();
    assert_eq!(old, "old");
    assert!(rig.sync(NONE, None).await.1);
    assert!(rig.mirrors(), "{:?}", tree(rig.phone.path()));
}

#[tokio::test]
async fn stopping_an_upload_leaves_no_partial_file_under_its_name() {
    let mut rig = Rig::new();
    rig.here("a/1.mp3", "one", 1);
    assert!(!rig.sync(NONE, Some("a/1.mp3")).await.1);
    assert!(!rig.phone.path().join("Music/a/1.mp3").exists());
    assert!(rig.sync(NONE, None).await.1);
    assert!(rig.mirrors());
}

/// Copies `Music/<names>` to the local folder. Returns the outcome and the reported problems.
async fn copy_here(rig: &Rig, names: &[&str]) -> (Downloaded, Vec<String>) {
    let storage = rig.storage().await;
    let names: Vec<_> = names.iter().map(|n| n.to_string()).collect();
    let mut problems = Vec::new();
    let outcome = fetch(&storage, "Music", &names, rig.local.path(), |event| {
        if let Event::LeftOut { path, .. } = event {
            problems.push(path.to_owned());
        }
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    (outcome, problems)
}

#[tokio::test]
async fn downloads_whole_folders_with_their_dates() {
    let rig = Rig::new();
    rig.there("album/disc 1/a.mp3", "aaaa", 10);
    rig.there("album/.hidden", "h", 10);
    rig.there("song.mp3", "song", 20);
    rig.there("not chosen.mp3", "no", 20);
    std::fs::create_dir(rig.phone.path().join("Music/album/empty")).unwrap();

    let (outcome, _) = copy_here(&rig, &["album", "song.mp3"]).await;
    let expected = Downloaded {
        files: 3,
        bytes: 9,
        ..Downloaded::default()
    };
    assert_eq!(outcome, expected);
    let paths: Vec<_> = tree(rig.local.path()).into_iter().map(|e| e.0).collect();
    let expected = [
        "album/",
        "album/.hidden",
        "album/disc 1/",
        "album/disc 1/a.mp3",
        "album/empty/",
        "song.mp3",
    ];
    assert_eq!(paths, expected);
    let date = |root: &Path| {
        let meta = root.join("album/disc 1/a.mp3").metadata().unwrap();
        scan::modified(&meta).unwrap()
    };
    assert_eq!(
        date(rig.local.path()),
        date(&rig.phone.path().join("Music"))
    );

    let (again, _) = copy_here(&rig, &["album", "song.mp3"]).await;
    assert_eq!((again.files, again.already_here), (0, 3));
}

#[tokio::test]
async fn a_download_never_overwrites() {
    let rig = Rig::new();
    rig.there("album/a.mp3", "phone", 10);
    rig.there("album/b.mp3", "phone", 10);
    // The same size, but a different date.
    rig.here("album/a.mp3", "local", 5);

    let (outcome, problems) = copy_here(&rig, &["album"]).await;
    assert_eq!((outcome.files, outcome.not_copied), (1, 1));
    assert_eq!(problems, ["album/a.mp3"]);
    let kept = std::fs::read_to_string(rig.local.path().join("album/a.mp3")).unwrap();
    assert_eq!(kept, "local");
}

#[tokio::test]
async fn a_stopped_download_leaves_no_partial_file() {
    let rig = Rig::new();
    rig.there("a.mp3", "aaaa", 10);
    rig.there("b.mp3", &"b".repeat(3 << 20), 10);
    let storage = rig.storage().await;
    let names = ["a.mp3".to_owned(), "b.mp3".to_owned()];
    let stopped = fetch(
        &storage,
        "Music",
        &names,
        rig.local.path(),
        |event| match event {
            Event::Sending { path: "b.mp3", .. } => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        },
    )
    .await;
    assert!(stopped.is_err());
    assert_eq!(tree(rig.local.path()), [("a.mp3".into(), "aaaa".into())]);
    drop(storage);

    let (rest, _) = copy_here(&rig, &["a.mp3", "b.mp3"]).await;
    assert_eq!((rest.files, rest.already_here), (1, 1));
}

async fn plan_removal(rig: &Rig, folder: &str, choice: Choice, copies: bool) -> Removal {
    let request = Request {
        source: Source::Usb, // Not used: the simulated phone is passed in.
        folder: folder.into(),
        choice,
    };
    let survey = look(&rig.storage().await, request, |_| ControlFlow::Continue(()))
        .await
        .unwrap();
    survey.plan(copies.then_some(rig.local.path()))
}

async fn remove_now(rig: &Rig, removal: &Removal) -> (Removed, Vec<String>) {
    let mut left = Vec::new();
    let removed = carry_out(&rig.storage().await, removal, |event| {
        if let Event::LeftOut { path, .. } = event {
            left.push(path.to_owned());
        }
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    (removed, left)
}

fn doomed(removal: &Removal) -> Vec<&str> {
    removal.files.iter().map(|f| f.path.as_str()).collect()
}

fn left_on_phone(rig: &Rig) -> Vec<String> {
    let entries = tree(&rig.phone.path().join("Music"));
    entries.into_iter().map(|entry| entry.0).collect()
}

#[tokio::test]
async fn emptying_a_folder_keeps_it_and_its_subfolders() {
    let rig = Rig::new();
    for path in [
        "Camera/1.jpg",
        "Camera/2.jpg",
        "Camera/.nomedia",
        "Camera/sub/3.jpg",
    ] {
        rig.there(path, "x", 5);
    }
    let files_only = Choice::Contents { all: false };
    let removal = plan_removal(&rig, "Music/Camera", files_only, false).await;
    assert_eq!(doomed(&removal), ["1.jpg", "2.jpg"]);
    assert_eq!(removal.kept.len(), 2);
    assert_eq!(left_on_phone(&rig).len(), 6, "planning changes nothing");
    let (removed, _) = remove_now(&rig, &removal).await;
    assert_eq!((removed.files, removed.folders), (2, 0));
    let expected = [
        "Camera/",
        "Camera/.nomedia",
        "Camera/sub/",
        "Camera/sub/3.jpg",
    ];
    assert_eq!(left_on_phone(&rig), expected);

    let everything = Choice::Contents { all: true };
    let removal = plan_removal(&rig, "Music/Camera", everything, false).await;
    remove_now(&rig, &removal).await;
    assert_eq!(left_on_phone(&rig), ["Camera/"]);
}

#[tokio::test]
async fn only_files_with_a_matching_copy_go() {
    let rig = Rig::new();
    for name in ["same", "other size", "other date", "missing"] {
        rig.there(&format!("Camera/{name}.jpg"), "photo", 5);
    }
    // As left by downloading the Camera folder.
    let date = |name: &str| {
        let path = rig.phone.path().join(format!("Music/Camera/{name}.jpg"));
        path.metadata().unwrap().modified().unwrap()
    };
    rig.here("Camera/same.jpg", "photo", 5);
    rig.here("Camera/other size.jpg", "pho", 5);
    rig.here("Camera/other date.jpg", "photo", 9);
    for name in ["same", "other size"] {
        let copy = rig.local.path().join(format!("Camera/{name}.jpg"));
        let copy = std::fs::File::options().write(true).open(copy).unwrap();
        copy.set_modified(date(name)).unwrap();
    }

    // From inside the folder, and by choosing the folder from its parent.
    let contents = Choice::Contents { all: false };
    let removal = plan_removal(&rig, "Music/Camera", contents, true).await;
    assert_eq!(doomed(&removal), ["same.jpg"]);
    let named = Choice::Named(vec!["Camera".into()]);
    let removal = plan_removal(&rig, "Music", named, true).await;
    assert_eq!(doomed(&removal), ["Camera/same.jpg"]);

    let (removed, _) = remove_now(&rig, &removal).await;
    assert_eq!((removed.files, removed.folders), (1, 0));
    assert_eq!(left_on_phone(&rig).len(), 4);
}

#[tokio::test]
async fn deleting_spares_what_changed_after_approval() {
    let rig = Rig::new();
    for name in ["go", "edited", "uncopied"] {
        rig.there(&format!("album/{name}.mp3"), "music", 5);
    }
    let storage = rig.storage().await;
    let names = ["album".to_owned()];
    fetch(&storage, "Music", &names, rig.local.path(), |_| {
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    drop(storage);
    let removal = plan_removal(&rig, "Music", Choice::Named(names.into()), true).await;
    assert_eq!(removal.files.len(), 3);

    rig.there("album/edited.mp3", "changed", 1);
    rig.there("album/new.mp3", "new", 1);
    std::fs::remove_file(rig.local.path().join("album/uncopied.mp3")).unwrap();
    let (removed, left) = remove_now(&rig, &removal).await;
    assert_eq!((removed.files, removed.left, removed.folders), (1, 2, 0));
    assert_eq!(left, ["album/edited.mp3", "album/uncopied.mp3"]);
    let expected = [
        "album/",
        "album/edited.mp3",
        "album/new.mp3",
        "album/uncopied.mp3",
    ];
    assert_eq!(left_on_phone(&rig), expected);
}

#[tokio::test]
async fn deleting_a_folder_takes_everything_in_it() {
    let rig = Rig::new();
    rig.there("album/disc 1/.hidden", "h", 5);
    rig.there("album/disc 1/a.mp3", "a", 5);
    rig.there("other/b.mp3", "b", 5);
    let removal = plan_removal(&rig, "Music", Choice::Named(vec!["album".into()]), false).await;
    let (removed, _) = remove_now(&rig, &removal).await;
    assert_eq!((removed.files, removed.folders), (2, 2));
    assert_eq!(left_on_phone(&rig), ["other/", "other/b.mp3"]);
}

#[tokio::test]
async fn a_scan_measures_everything_and_reads_android_last() {
    let rig = Rig::new();
    rig.there("album/a.mp3", "aaaa", 5);
    rig.there("album/.hidden", "h", 5);
    write(rig.phone.path(), "Android/data/app/cache", "cached", 5);
    write(rig.phone.path(), "Zoo/z.txt", "z", 5);
    let usage = std::sync::Mutex::new(Usage::default());
    let mut order = Vec::new();
    read_all(&rig.storage().await, &usage, |event| {
        if let Event::ReadPhone { folder, .. } = event {
            order.push(folder.to_owned());
        }
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    let usage = usage.into_inner().unwrap();
    let top = usage.tree.node(Tree::TOP);
    assert_eq!((top.size, top.files), (12, 4));
    let album = usage.tree.find("Music/album").unwrap();
    assert_eq!(usage.tree.node(album).size, 5);
    assert!(usage.unread.is_empty());
    let last = |name: &str| order.iter().rposition(|p| p.starts_with(name)).unwrap();
    let first_android = order.iter().position(|p| p == "Android").unwrap();
    assert!(first_android > last("Music") && first_android > last("Zoo"));
}

/// Phones allow names that Windows can't store or would take for something else.
#[cfg(windows)]
#[tokio::test]
async fn names_windows_cannot_use_are_reported_and_the_rest_is_copied() {
    let rig = Rig::new();
    // The simulated phone is a Windows folder, so only the long form of its path can hold these.
    let phone = rig.phone.path().canonicalize().unwrap();
    std::fs::create_dir_all(phone.join(r"Music\album\live.")).unwrap();
    for name in [r"a.mp3", r"a.mp3.", r"nul.mp3", r"live.\b.mp3"] {
        std::fs::write(phone.join(r"Music\album").join(name), name).unwrap();
    }

    let (outcome, mut problems) = copy_here(&rig, &["album"]).await;
    problems.sort();
    assert_eq!(
        problems,
        ["album/a.mp3.", "album/live./b.mp3", "album/nul.mp3"]
    );
    assert_eq!((outcome.files, outcome.not_copied), (1, 3));
    let copied = [
        ("album/".into(), "".into()),
        ("album/a.mp3".into(), "a.mp3".into()),
    ];
    assert_eq!(tree(rig.local.path()), copied);
    // `TempDir` can't delete them by their short paths.
    std::fs::remove_dir_all(&phone).unwrap();
}

#[cfg(windows)]
#[test]
fn files_windows_marks_as_hidden_are_left_out() {
    let rig = Rig::new();
    rig.here("album/a.mp3", "a", 1);
    rig.here("album/desktop.ini", "settings", 1);
    let marked = std::process::Command::new("attrib")
        .arg("+h")
        .arg(rig.local.path().join(r"album\desktop.ini"))
        .status();
    assert!(marked.unwrap().success());
    let (files, hidden) = scan::local(rig.local.path(), |_| ControlFlow::Continue(())).unwrap();
    let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["album/a.mp3"]);
    assert_eq!(hidden, ["album/desktop.ini"]);
}
