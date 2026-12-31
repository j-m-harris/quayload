//! Drives the real window against a folder that stands in for a phone.
//!
//! Needs a display, and on Linux a Vulkan driver. `test-app.sh` runs these there, and so does CI, with a virtual display
//! and software rendering. A failing test then saves a picture of the display in `target/window-tests`.

use serde_json::Value;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

/// Clicks closer together than this can count as one double-click.
const BETWEEN_CLICKS: Duration = Duration::from_millis(900);

struct App {
    name: &'static str,
    process: Child,
    commands: ChildStdin,
    replies: BufReader<ChildStdout>,
    folder: TempDir,
}

/// Sparse, so large files cost nothing. All get the same date.
fn write(root: &Path, path: &str, size: u64) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(&path).unwrap();
    file.set_len(size).unwrap();
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    file.set_modified(date).unwrap();
}

/// Windows refuses to move a folder while a file in it is open, so this waits for a gap between files.
fn move_folder(from: &Path, to: &Path) {
    let started = Instant::now();
    while let Err(e) = fs::rename(from, to) {
        let busy = cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied;
        assert!(busy && started.elapsed() < Duration::from_secs(5), "{e}");
        sleep(Duration::from_millis(1));
    }
}

impl App {
    /// `phone` and `local` hold paths and sizes.
    fn start(name: &'static str, phone: &[(&str, u64)], local: &[(&str, u64)]) -> Self {
        Self::start_with_card(name, phone, None, local)
    }

    /// The phone takes this many milliseconds to list a folder.
    fn start_slow(name: &'static str, phone: &[(&str, u64)], delay: &str) -> Self {
        Self::start_with(
            name,
            phone,
            None,
            &[],
            &[("QUAYLOAD_SIMULATED_LIST_DELAY", delay)],
        )
    }

    fn start_with_card(
        name: &'static str,
        phone: &[(&str, u64)],
        card: Option<&[(&str, u64)]>,
        local: &[(&str, u64)],
    ) -> Self {
        Self::start_with(name, phone, card, local, &[])
    }

    fn start_with(
        name: &'static str,
        phone: &[(&str, u64)],
        card: Option<&[(&str, u64)]>,
        local: &[(&str, u64)],
        variables: &[(&str, &str)],
    ) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let card = card.map(|files| ("phone.sd", files));
        for (root, files) in [("phone", phone), ("local", local)].into_iter().chain(card) {
            fs::create_dir(folder.path().join(root)).unwrap();
            for (path, size) in files {
                write(&folder.path().join(root), path, *size);
            }
        }
        let mut process = Command::new(env!("CARGO_BIN_EXE_quayload"))
            .arg("--virtual")
            .arg(folder.path().join("phone"))
            .arg(folder.path().join("local"))
            .arg("Music")
            .env("GPUI_KIT_DRIVER", "stdin")
            // Keeps clear of the settings of whoever runs this.
            .env("XDG_CONFIG_HOME", folder.path().join("config"))
            .env("XDG_STATE_HOME", folder.path().join("state"))
            .envs(variables.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let commands = process.stdin.take().unwrap();
        let replies = BufReader::new(process.stdout.take().unwrap());
        let mut app = Self {
            name,
            process,
            commands,
            replies,
            folder,
        };
        app.wait_for("the window", |app| {
            !app.find("label:\"Browse phone\"").is_empty()
        });
        app
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.path().join(path)
    }

    /// Moving the simulated phone's folder away stands in for pulling the cable.
    fn unplug(&self) {
        let phone = self.path("phone");
        move_folder(&phone, &self.path("away"));
        // A file still being sent would make its folder again. A plain file in the way stops that.
        while fs::File::create_new(&phone).is_err() {
            let _ = fs::remove_dir_all(&phone);
        }
    }

    fn replug(&self) {
        fs::remove_file(self.path("phone")).unwrap();
        move_folder(&self.path("away"), &self.path("phone"));
    }

    fn exists(&self, path: &str) -> bool {
        self.path(path).exists()
    }

    fn ask(&mut self, command: &str) -> Value {
        writeln!(self.commands, "{command}").expect("the app has gone");
        let mut reply = String::new();
        self.replies.read_line(&mut reply).unwrap();
        serde_json::from_str(&reply)
            .unwrap_or_else(|e| panic!("{command}: {e}, reply {reply:?}: has the app crashed?"))
    }

    fn act(&mut self, command: &str) {
        let reply = self.ask(command);
        assert_eq!(reply["ok"], true, "{command}: {reply}");
    }

    fn find(&mut self, target: &str) -> Vec<Value> {
        let reply = self.ask(&format!("find {target}"));
        reply["elements"].as_array().cloned().unwrap_or_default()
    }

    fn wait_for(&mut self, what: &str, mut ready: impl FnMut(&mut Self) -> bool) {
        // CI draws without a graphics card.
        let patience = match std::env::var_os("CI") {
            Some(_) => Duration::from_secs(30),
            None => Duration::from_secs(8),
        };
        let started = Instant::now();
        while !ready(self) {
            if started.elapsed() > patience {
                let (tree, rows) = (self.tree(), self.rows());
                panic!("gave up waiting for {what}. Tree: {tree:?}. Rows: {rows:?}");
            }
            sleep(Duration::from_millis(50));
        }
    }

    fn enabled(&mut self, id: &str) -> bool {
        let found = self.find(&format!("id:{id}"));
        found.first().is_some_and(|e| e["disabled"] != true)
    }

    /// Click a button once it's there and enabled, and has stopped moving: dialogs slide in.
    fn press(&mut self, id: &str) {
        let mut last = Value::Null;
        self.wait_for(id, |app| {
            let found = app.find(&format!("id:{id}"));
            let place = found.first().map_or(Value::Null, |e| e["bounds"].clone());
            let settled = place == last;
            last = place;
            settled && app.enabled(id)
        });
        self.act(&format!("click id:{id}"));
    }

    fn label(&mut self, id: &str) -> String {
        let found = self.find(&format!("id:{id}"));
        let label = found.first().and_then(|e| e["label"].as_str());
        label.unwrap_or_default().to_owned()
    }

    /// The text of a label.
    fn value(&mut self, id: &str) -> String {
        let found = self.find(&format!("id:{id}"));
        let value = found.first().and_then(|e| e["value"].as_str());
        value.unwrap_or_default().to_owned()
    }

    /// The rows on show, as the text of their cells.
    fn rows(&mut self) -> Vec<String> {
        let rows = self.find("role:row").into_iter();
        rows.filter_map(|row| row["label"].as_str().map(str::to_owned))
            .collect()
    }

    fn names(&mut self) -> Vec<String> {
        let rows = self.rows().into_iter();
        rows.map(|row| row.split(", ").next().unwrap().to_owned())
            .collect()
    }

    fn click_row(&mut self, name: &str, options: &str) {
        self.wait_for(name, |app| {
            // A closing dialog still takes clicks while it fades.
            app.find("id:dialog").is_empty() && app.names().iter().any(|n| n == name)
        });
        let rows = self.find("role:row");
        let starts = |row: &&Value| {
            let label = row["label"].as_str().unwrap_or_default();
            label.split(", ").next() == Some(name)
        };
        let bounds = &rows.iter().find(starts).unwrap()["bounds"];
        let (x, y) = (bounds["x"].as_f64().unwrap(), bounds["y"].as_f64().unwrap());
        self.act(&format!("click {} {} {options}", x + 100., y + 16.));
    }

    fn open_row(&mut self, name: &str) {
        sleep(BETWEEN_CLICKS);
        self.click_row(name, "count=2");
    }

    /// The folders in the tree, from the top down.
    fn tree(&mut self) -> Vec<String> {
        let items = self.find("role:treeitem").into_iter();
        items
            .filter_map(|item| item["label"].as_str().map(str::to_owned))
            .collect()
    }

    /// Click a folder's name in the tree, or the arrow that expands it.
    fn click_tree(&mut self, name: &str, arrow: bool, options: &str) {
        self.wait_for(name, |app| app.tree().iter().any(|n| n == name));
        let items = self.find("role:treeitem");
        let item = items.iter().find(|item| item["label"] == name).unwrap();
        let bounds = &item["bounds"];
        let (x, y) = (bounds["x"].as_f64().unwrap(), bounds["y"].as_f64().unwrap());
        // The tests only expand folders at the top of the phone, one step in.
        let x = x + if arrow { 26. } else { 70. };
        self.act(&format!("click {x} {} {options}", y + 12.));
    }

    /// Choose from the open menu. A button can have the same label, so this looks only at menu items.
    fn choose(&mut self, label: &str) {
        let mut found = None;
        self.wait_for(label, |app| {
            let mut items = app.find("role:menuitem").into_iter();
            found = items.find(|item| item["label"] == label);
            found.is_some()
        });
        let bounds = &found.unwrap()["bounds"];
        let (x, y) = (bounds["x"].as_f64().unwrap(), bounds["y"].as_f64().unwrap());
        self.act(&format!("click {} {}", x + 10., y + 10.));
    }

    /// Replace the text of a field.
    fn fill(&mut self, label: &str, text: &str) {
        self.act(&format!("click label:\"{label}\""));
        self.act("key ctrl-a");
        self.act(&format!("type {text}"));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Takes in the whole display, so only where that is a virtual one.
        if std::thread::panicking() && std::env::var_os("CI").is_some() {
            let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/window-tests");
            let _ = fs::create_dir_all(&folder);
            let _ = Command::new("import")
                .args(["-silent", "-window", "root"])
                .arg(folder.join(format!("{}.png", self.name)))
                .status();
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn sync_reports_before_it_deletes() {
    let mut app = App::start(
        "sync",
        &[
            ("Music/old/gone.mp3", 700),
            ("Music/primary/right/b.mp3", 900),
        ],
        &[("album/a.mp3", 800), ("right/b.mp3", 900)],
    );
    app.press("delete");
    app.press("compare");
    app.press("sync");
    app.wait_for("the review", |app| !app.find("id:start").is_empty());
    assert_eq!(app.label("start"), "Overwrite 0, delete 1 and sync");
    assert!(app.exists("phone/Music/old/gone.mp3"));
    assert!(!app.exists("phone/Music/album"));

    app.press("cancel");
    app.press("sync");
    app.press("start");
    app.wait_for("the sync", |app| {
        app.exists("phone/Music/album/a.mp3")
            && app.exists("phone/Music/right/b.mp3")
            && !app.exists("phone/Music/old")
    });
    assert!(!app.exists("phone/Music/primary"));
}

#[test]
fn browse_downloads_files_and_folders() {
    let mut app = App::start(
        "browse",
        &[
            ("DCIM/Camera/a.jpg", 5_000),
            ("DCIM/Camera/b.jpg", 6_000),
            ("notes.txt", 20),
            ("other.txt", 30),
        ],
        &[],
    );
    app.act("click label:\"Browse phone\"");
    let target = app.path("got");
    fs::create_dir(&target).unwrap();
    app.fill("Folder to copy to", target.to_str().unwrap());
    app.click_row("DCIM", "");
    app.click_row("notes.txt", "mods=ctrl");
    app.press("download");
    app.press("back");
    let size = |path: &str| fs::metadata(target.join(path)).unwrap().len();
    assert_eq!(size("DCIM/Camera/b.jpg"), 6_000);
    assert_eq!(size("notes.txt"), 20);
    assert!(!target.join("other.txt").exists());

    app.open_row("DCIM");
    app.open_row("Camera");
    app.wait_for("the folder", |app| app.names() == ["a.jpg", "b.jpg"]);
}

#[test]
fn a_slow_list_does_not_interrupt_typing() {
    let mut app = App::start_slow("slow-list", &[("notes.txt", 20)], "2000");
    app.act("click label:\"Browse phone\"");
    let target = app.path("got");
    fs::create_dir(&target).unwrap();
    app.act("click label:\"Folder to copy to\"");
    app.wait_for("the progress", |app| !app.find("id:stop").is_empty());
    assert!(app.names().is_empty(), "the list is still loading");
    app.act(&format!("type {}", target.display()));

    app.click_row("notes.txt", "");
    app.press("download");
    app.press("back");
    assert_eq!(fs::metadata(target.join("notes.txt")).unwrap().len(), 20);
}

/// Enough data that the cable can come out partway.
const PART: u64 = 10_000_000;

fn many(folder: &str) -> Vec<String> {
    (0..60).map(|n| format!("{folder}/{n:02}.mp3")).collect()
}

#[test]
fn an_unplugged_sync_compares_again_by_itself() {
    let files = many("album");
    let local: Vec<_> = files.iter().map(|path| (path.as_str(), PART)).collect();
    let mut app = App::start("unplug-sync", &[("Music/keep.mp3", 5)], &local);
    app.press("compare");
    app.press("sync");
    app.press("start");
    app.wait_for("some files", |app| app.exists("phone/Music/album/05.mp3"));
    app.unplug();
    app.wait_for("the sync to fail", |app| app.enabled("compare"));
    assert!(!app.exists("away/Music/album/59.mp3"), "it was cut off");

    app.replug();
    app.wait_for("the comparison", |app| app.enabled("sync"));
    assert!(
        !app.exists("phone/Music/album/59.mp3"),
        "nothing is sent without approval"
    );
    app.press("sync");
    app.press("start");
    app.wait_for("the rest", |app| {
        let sent = |path: &String| {
            let phone = app.path("phone/Music").join(path);
            fs::metadata(phone).is_ok_and(|meta| meta.len() == PART)
        };
        files.iter().all(sent)
    });
}

#[test]
fn an_unplugged_download_carries_on_by_itself() {
    let files = many("DCIM");
    let sizes: Vec<_> = files.iter().map(|path| (path.as_str(), PART)).collect();
    let mut app = App::start("unplug-download", &sizes, &[]);
    app.unplug();
    app.act("click label:\"Browse phone\"");
    app.replug();
    app.wait_for("the folder", |app| app.names() == ["DCIM"]);

    let target = app.path("got");
    fs::create_dir(&target).unwrap();
    app.fill("Folder to copy to", target.to_str().unwrap());
    app.click_row("DCIM", "");
    app.press("download");
    app.wait_for("a file", |app| app.exists("got/DCIM/00.mp3"));
    app.unplug();
    app.wait_for("the download to fail", |app| app.enabled("back"));
    assert!(!app.exists("got/DCIM/59.mp3"), "it was cut off");
    app.replug();
    app.wait_for("the rest", |app| {
        let whole = |path: &String| {
            fs::metadata(app.path("got").join(path)).is_ok_and(|meta| meta.len() == PART)
        };
        files.iter().all(whole)
    });
}

#[test]
fn emptying_a_folder_spares_what_has_no_copy() {
    let mut app = App::start(
        "delete",
        &[
            ("DCIM/Camera/a.jpg", 5_000),
            ("DCIM/Camera/b.jpg", 6_000),
            ("DCIM/Camera/differs.jpg", 7_000),
            ("DCIM/Camera/missing.jpg", 8_000),
            ("DCIM/Camera/.hidden", 10),
            ("DCIM/Camera/sub/c.jpg", 10),
        ],
        &[
            ("Camera/a.jpg", 5_000),
            ("Camera/b.jpg", 6_000),
            ("Camera/differs.jpg", 7_001),
        ],
    );
    let camera = |app: &App| {
        let entries = fs::read_dir(app.path("phone/DCIM/Camera")).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    app.act("click label:\"Browse phone\"");
    app.open_row("DCIM");
    app.open_row("Camera");
    app.wait_for("the folder", |app| {
        app.names().contains(&"missing.jpg".to_owned())
    });
    app.press("empty-folder");
    app.wait_for("the review", |app| !app.find("id:delete").is_empty());
    assert!(!app.enabled("delete"), "no folder to check against yet");
    let copies = app.path("local");
    app.fill("Folder with your copy", copies.to_str().unwrap());
    app.wait_for("the check", |app| app.enabled("delete"));
    assert!(app.label("delete").contains('2'), "{}", app.label("delete"));
    assert_eq!(camera(&app).len(), 6, "nothing goes before approval");

    // This arrived after the report, so it wasn't approved.
    write(&app.path("phone"), "DCIM/Camera/new.jpg", 5_000);
    app.press("delete");
    app.press("back");
    let left = [".hidden", "differs.jpg", "missing.jpg", "new.jpg", "sub"];
    assert_eq!(camera(&app), left);
}

#[test]
fn chosen_files_go_after_one_question() {
    let mut app = App::start(
        "delete-files",
        &[
            ("DCIM/a.jpg", 5_000),
            ("DCIM/b.jpg", 6_000),
            ("DCIM/c.jpg", 7_000),
            ("DCIM/sub/d.jpg", 8_000),
        ],
        &[],
    );
    app.act("click label:\"Browse phone\"");
    app.open_row("DCIM");
    app.click_row("a.jpg", "");
    app.press("delete-selected");
    app.wait_for("the question", |app| app.enabled("delete"));
    assert_eq!(app.label("delete"), "Permanently delete 1 file");
    assert!(app.find("id:check-copies").is_empty(), "no report");
    app.press("cancel-delete");
    app.wait_for("the question to go", |app| app.find("id:delete").is_empty());
    assert!(
        app.exists("phone/DCIM/a.jpg"),
        "nothing goes before approval"
    );

    // A menu opened on part of a selection is about all of it.
    app.click_row("b.jpg", "mods=ctrl");
    app.click_row("a.jpg", "right");
    app.choose("Delete...");
    app.wait_for("the question", |app| app.enabled("delete"));
    assert_eq!(app.label("delete"), "Permanently delete 2 files");
    app.press("delete");
    app.wait_for("the list", |app| app.names() == ["sub", "c.jpg"]);
    assert!(!app.exists("phone/DCIM/a.jpg") && !app.exists("phone/DCIM/b.jpg"));
    assert!(app.exists("phone/DCIM/c.jpg"));

    // The full check is still there for files, and always comes up for folders.
    app.click_row("c.jpg", "right");
    app.choose("Delete...");
    app.press("check-first");
    app.wait_for("the report", |app| {
        app.find("id:dialog").is_empty() && !app.find("id:check-copies").is_empty()
    });
    app.press("cancel-delete");
    app.click_row("sub", "");
    app.press("delete-selected");
    app.wait_for("the report", |app| !app.find("id:check-copies").is_empty());
    assert!(app.exists("phone/DCIM/c.jpg") && app.exists("phone/DCIM/sub/d.jpg"));
}

#[test]
fn the_tree_expands_opens_and_deletes() {
    let mut app = App::start(
        "tree",
        &[
            ("DCIM/Camera/a.jpg", 5_000),
            ("Music/Album/song.mp3", 6_000),
            ("notes.txt", 20),
        ],
        &[],
    );
    app.act("click label:\"Browse phone\"");
    app.wait_for("the top", |app| app.tree() == ["Phone", "DCIM", "Music"]);

    // The arrow expands a folder without leaving the one on show.
    app.click_tree("Music", true, "");
    app.wait_for("the album", |app| {
        app.tree() == ["Phone", "DCIM", "Music", "Album"]
    });
    assert_eq!(app.names(), ["DCIM", "Music", "notes.txt"]);

    // The name opens it. Opening a folder in the list expands the tree down to it.
    app.click_tree("Music", false, "");
    app.wait_for("the list", |app| app.names() == ["Album"]);
    app.click_tree("Phone", false, "");
    app.wait_for("the list", |app| app.names().len() == 3);
    app.open_row("DCIM");
    app.open_row("Camera");
    app.wait_for("the tree", |app| {
        app.tree() == ["Phone", "DCIM", "Camera", "Music", "Album"]
    });

    // Deleting the folder that holds the one on show goes back to where it was.
    app.wait_for("the phone", |app| app.enabled("empty-folder"));
    app.click_tree("DCIM", false, "right");
    app.choose("Delete...");
    app.press("check-copies");
    app.press("delete");
    app.press("back");
    assert!(!app.exists("phone/DCIM"));
    app.wait_for("the list", |app| app.names() == ["Music", "notes.txt"]);
    app.wait_for("the tree", |app| app.tree() == ["Phone", "Music", "Album"]);
    assert!(app.exists("phone/Music/Album/song.mp3"));
}

#[test]
fn space_shows_sizes_and_follows_deletions() {
    let mut app = App::start(
        "space",
        &[
            ("DCIM/Camera/clip.mp4", 600_000_000),
            ("DCIM/Camera/a.jpg", 100_000_000),
            ("Music/song.mp3", 300_000_000),
            ("empty.txt", 0),
        ],
        &[],
    );
    app.act("click label:Space");
    app.press("scan");
    app.wait_for("the scan", |app| app.enabled("rescan"));
    let expected = [
        "DCIM, 700.0 MB, 70.0%, 2",
        "Music, 300.0 MB, 30.0%, 1",
        "empty.txt, 0 B, 0%",
    ];
    let rows = app.rows();
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (row, expected) in rows.iter().zip(expected) {
        assert!(row.starts_with(expected), "{row}");
    }
    assert_eq!(app.value("free-space"), "127.00 GB free of 128.00 GB");
    // Making a kind stand out changes only colours.
    app.press("kind-1");
    app.press("kind-1");

    app.open_row("DCIM");
    app.open_row("Camera");
    app.wait_for("the folder", |app| app.names() == ["clip.mp4", "a.jpg"]);
    // With nothing selected, the button is about the folder on show.
    app.press("reveal");
    app.wait_for("the folder", |app| {
        !app.find("id:download").is_empty() && app.names() == ["a.jpg", "clip.mp4"]
    });
    app.wait_for("the tree", |app| {
        app.tree() == ["Phone", "DCIM", "Camera", "Music"]
    });
    // The way back leads to the same place on the map.
    app.press("back-to-space");
    app.wait_for("the map", |app| {
        app.enabled("rescan") && app.names() == ["clip.mp4", "a.jpg"]
    });
    app.act("click label:\"Browse phone\"");
    app.wait_for("the files", |app| !app.find("id:download").is_empty());
    assert!(app.find("id:back-to-space").is_empty(), "came by the tab");
    app.act("click label:Space");
    app.wait_for("the phone", |app| app.enabled("rescan"));
    // On the map, the clip fills the left of the window's right side.
    app.act("move 700 400");
    app.act("click 700 400 right");
    app.choose("Show in Browse");

    app.press("delete-selected");
    app.press("delete");
    app.wait_for("the deletion", |app| {
        !app.exists("phone/DCIM/Camera/clip.mp4") && app.names() == ["a.jpg"]
    });
    assert!(app.exists("phone/DCIM/Camera/a.jpg"));

    app.act("click label:Space");
    app.wait_for("the map", |app| app.names() == ["a.jpg"]);
    assert_eq!(app.value("free-space"), "127.60 GB free of 128.00 GB");
    // A file goes straight to the Browse tab.
    app.open_row("a.jpg");
    app.wait_for("the selection", |app| app.enabled("delete-selected"));
    app.act("click label:Space");
    app.press("space-up");
    app.press("space-up");
    app.wait_for("the top", |app| app.names().len() == 3);
    let music = &app.rows()[0];
    assert!(music.starts_with("Music, 300.0 MB, 75.0%"), "{music}");
}

const OWN: &str = "Internal shared storage";

#[test]
fn browse_shows_both_storages() {
    let mut app = App::start_with_card(
        "storages-browse",
        &[("DCIM/own.jpg", 5_000)],
        Some(&[("DCIM/card.jpg", 6_000), ("song.mp3", 7_000)]),
        &[],
    );
    app.act("click label:\"Browse phone\"");
    app.wait_for("the storages", |app| app.names() == [OWN, "SD card"]);
    assert_eq!(app.tree(), ["Phone", OWN, "SD card"]);
    let target = app.path("got");
    fs::create_dir(&target).unwrap();
    app.fill("Folder to copy to", target.to_str().unwrap());

    // A storage can be opened, but not downloaded, emptied or deleted.
    app.click_row("SD card", "");
    app.wait_for("the phone", |app| app.enabled("refresh"));
    for id in ["download", "delete-selected", "empty-folder"] {
        assert!(!app.enabled(id), "{id}");
    }
    app.open_row("SD card");
    app.wait_for("the card", |app| app.names() == ["DCIM", "song.mp3"]);
    assert!(!app.enabled("empty-folder"));
    app.open_row("DCIM");
    app.click_row("card.jpg", "");
    app.press("download");
    app.press("back");
    assert!(target.join("card.jpg").exists());

    app.click_tree(OWN, false, "");
    app.wait_for("the phone's own storage", |app| app.names() == ["DCIM"]);
    app.open_row("DCIM");
    app.wait_for("the folder", |app| app.names() == ["own.jpg"]);

    // Taking the card out leaves one storage, whose folders are at the top.
    move_folder(&app.path("phone.sd"), &app.path("card"));
    app.press("refresh");
    app.wait_for("the top", |app| app.names() == ["DCIM"]);
    app.wait_for("the tree", |app| app.tree() == ["Phone", "DCIM"]);
    move_folder(&app.path("card"), &app.path("phone.sd"));
    app.press("refresh");
    app.wait_for("the storages", |app| app.names() == [OWN, "SD card"]);
}

#[test]
fn sync_goes_to_the_storage_chosen() {
    let mut app = App::start_with_card(
        "storages-sync",
        &[("Music/own.mp3", 500)],
        Some(&[("Music/card.mp3", 600)]),
        &[("new.mp3", 700)],
    );
    assert!(app.find("id:storage-0").is_empty(), "nothing to choose yet");
    app.press("compare");
    app.wait_for("the choice", |app| app.enabled("storage-1"));
    assert_eq!(app.label("storage-0"), OWN);
    assert_eq!(app.label("storage-1"), "SD card");
    app.wait_for("the comparison", |app| app.enabled("sync"));

    // Choosing another storage throws away the comparison.
    app.press("storage-1");
    app.wait_for("the comparison to go", |app| !app.enabled("sync"));
    app.press("compare");
    app.press("sync");
    app.press("start");
    app.wait_for("the sync", |app| app.exists("phone.sd/Music/new.mp3"));
    assert!(!app.exists("phone/Music/new.mp3"));

    app.press("storage-0");
    app.press("compare");
    app.press("sync");
    app.press("start");
    app.wait_for("the sync", |app| app.exists("phone/Music/new.mp3"));
}

#[test]
fn space_covers_both_storages() {
    let mut app = App::start_with_card(
        "storages-space",
        &[("DCIM/clip.mp4", 600_000_000)],
        Some(&[("Music/song.mp3", 400_000_000)]),
        &[],
    );
    // The Browse tab last saw the phone without its card.
    move_folder(&app.path("phone.sd"), &app.path("card"));
    app.act("click label:\"Browse phone\"");
    app.wait_for("the phone", |app| app.names() == ["DCIM"]);
    move_folder(&app.path("card"), &app.path("phone.sd"));

    app.act("click label:Space");
    app.press("scan");
    app.wait_for("the scan", |app| app.enabled("rescan"));
    assert_eq!(app.names(), [OWN, "SD card"]);
    let both = "255.00 GB free of 256.00 GB on 2 storages";
    assert_eq!(app.value("free-space"), both);
    app.open_row("SD card");
    app.wait_for("the card", |app| app.names() == ["Music"]);
    let card = "SD card: 127.60 GB free of 128.00 GB";
    assert_eq!(app.value("free-space"), card);
    app.open_row("Music");
    app.wait_for("the folder", |app| app.names() == ["song.mp3"]);
    assert_eq!(app.value("free-space"), card);
    app.press("reveal");
    app.wait_for("the folder", |app| {
        !app.find("id:download").is_empty() && app.names() == ["song.mp3"]
    });
    app.click_row("song.mp3", "");
    app.press("delete-selected");
    app.press("delete");
    app.wait_for("the deletion", |app| !app.exists("phone.sd/Music/song.mp3"));
    app.wait_for("the phone", |app| app.enabled("refresh"));
    app.act("click label:Space");
    app.wait_for("the map", |app| {
        app.value("free-space") == "SD card: 128.00 GB free of 128.00 GB"
    });
    assert!(app.exists("phone/DCIM/clip.mp4"));
}

#[test]
fn about_says_which_build_this_is() {
    let mut app = App::start("about", &[], &[]);
    app.press("about");
    let version = env!("CARGO_PKG_VERSION");
    app.wait_for("the version", |app| app.value("about-version") == version);
    assert!(app.value("about-build").contains(", 20"));
    let home = "j-m-harris.github.io/quayload";
    let source = "github.com/j-m-harris/quayload";
    // Pressing one would open a browser.
    for (id, shown) in [
        ("about-home", home.to_owned()),
        ("about-source", source.to_owned()),
        ("about-report", format!("{source}/issues/new")),
    ] {
        assert!(app.enabled(id), "{id}");
        assert_eq!(app.label(id), shown);
    }
    app.act("key escape");
    app.wait_for("it to close", |app| app.find("id:about-home").is_empty());
}

/// Windows needs no installer.
#[cfg(not(windows))]
#[test]
fn the_installer_adds_a_menu_entry_and_removes_it() {
    let home = tempfile::tempdir().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../install-app.sh");
    let run = |args: &[&str]| {
        let done = Command::new(&script)
            .args(args)
            .env("HOME", home.path())
            .env("BINARY", env!("CARGO_BIN_EXE_quayload"))
            .env_remove("XDG_DATA_HOME")
            // Keeps the desktop of whoever runs this out of it.
            .env("XDG_CACHE_HOME", home.path().join("cache"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    let installed = [
        ".local/bin/quayload",
        ".local/share/applications/quayload.desktop",
        ".local/share/icons/hicolor/256x256/apps/quayload.png",
        ".local/share/icons/hicolor/scalable/apps/quayload.svg",
    ];
    run(&[]);
    // Again, as an update.
    run(&[]);
    for file in installed {
        assert!(home.path().join(file).is_file(), "{file}");
    }
    let entry = fs::read_to_string(home.path().join(installed[1])).unwrap();
    let exec = format!("Exec=\"{}\"", home.path().join(installed[0]).display());
    assert!(entry.lines().any(|line| line == exec), "{entry}");

    run(&["--uninstall"]);
    for file in installed {
        assert!(!home.path().join(file).exists(), "{file}");
    }
}
