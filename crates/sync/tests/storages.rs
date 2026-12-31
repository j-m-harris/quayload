//! A phone with an SD card, which it lists before its own storage.
#![cfg(feature = "virtual-device")]

use quayload_sync::browse::{self, download, list};
use quayload_sync::execute::Event;
use quayload_sync::plan::Options;
use quayload_sync::remove::{self, Choice, remove, survey};
use quayload_sync::session::{Request, Source, apply, compare};
use quayload_sync::storage::Names;
use quayload_sync::usage::{Tree, Usage, scan};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Mutex;
use tempfile::TempDir;

const OWN: &str = "Internal shared storage";

struct Rig {
    folder: TempDir,
    source: Source,
}

impl Rig {
    /// `phone/` is the phone's own storage and `phone.sd/` is the card. Each file holds its path.
    fn new(files: &[&str]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        for name in ["phone", "phone.sd", "here"] {
            std::fs::create_dir(folder.path().join(name)).unwrap();
        }
        for file in files {
            let path = folder.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, file).unwrap();
        }
        let source = Source::Virtual(folder.path().join("phone"));
        Self { folder, source }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.path().join(path)
    }

    fn take_card_out(&self) {
        std::fs::rename(self.path("phone.sd"), self.path("card")).unwrap();
    }

    fn put_card_in(&self) {
        std::fs::rename(self.path("card"), self.path("phone.sd")).unwrap();
    }

    async fn names(&self, path: &str) -> Vec<String> {
        let listing = list(&self.source, path, go).await.unwrap();
        let mut names: Vec<_> = listing.entries.into_iter().map(|e| e.name).collect();
        names.sort();
        names
    }

    fn sync(&self, storage: Option<&str>) -> Request {
        Request {
            source: self.source.clone(),
            local: self.path("here"),
            storage: storage.map(str::to_owned),
            phone_folder: "Music".into(),
            options: Options {
                delete: true,
                ..Options::default()
            },
        }
    }
}

fn go(_: Event) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

#[tokio::test]
async fn both_storages_can_be_browsed() {
    let rig = Rig::new(&["phone/DCIM/own.jpg", "phone.sd/DCIM/card.jpg"]);
    let mut seen = Names::default();
    let top = list(&rig.source, "", |event| {
        if let Event::Connected { storages } = event {
            seen = storages.clone();
        }
        ControlFlow::Continue(())
    });
    let top = top.await.unwrap();
    assert!(top.entries.iter().all(|entry| entry.is_dir));
    assert_eq!(rig.names("").await, [OWN, "SD card"]);
    assert_eq!(seen.all, [OWN, "SD card"]);
    assert_eq!(seen.main.as_deref(), Some(OWN));
    assert_eq!(rig.names(OWN).await, ["DCIM"]);
    assert_eq!(rig.names(&format!("{OWN}/DCIM")).await, ["own.jpg"]);
    assert_eq!(rig.names("SD card/DCIM").await, ["card.jpg"]);

    // Without the card, paths are as they were before phones had several storages.
    rig.take_card_out();
    assert_eq!(rig.names("").await, ["DCIM"]);
    assert_eq!(rig.names("DCIM").await, ["own.jpg"]);
    assert!(list(&rig.source, "SD card/DCIM", go).await.is_err());
    rig.put_card_in();
    assert!(list(&rig.source, "DCIM", go).await.is_err());
}

#[tokio::test]
async fn downloads_come_from_the_storage_asked_for() {
    let rig = Rig::new(&["phone/DCIM/a.jpg", "phone.sd/DCIM/a.jpg"]);
    let mut request = browse::Request {
        source: rig.source.clone(),
        folder: "SD card".into(),
        names: vec!["DCIM".into()],
        target: rig.path("here"),
    };
    assert_eq!(download(&request, go).await.unwrap().files, 1);
    let copy = std::fs::read_to_string(rig.path("here/DCIM/a.jpg")).unwrap();
    assert_eq!(copy, "phone.sd/DCIM/a.jpg");
    request.folder = String::new();
    assert!(download(&request, go).await.is_err(), "no storage chosen");
}

#[tokio::test]
async fn a_deletion_stays_on_its_storage() {
    // The same size, date and path on both.
    let rig = Rig::new(&["phone/DCIM/a.jpg", "phone.sd/DCIM/a.jpg"]);
    let date = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for file in ["phone/DCIM/a.jpg", "phone.sd/DCIM/a.jpg"] {
        std::fs::write(rig.path(file), "same").unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(rig.path(file))
            .unwrap();
        file.set_modified(date).unwrap();
    }
    let request = |folder: &str| remove::Request {
        source: rig.source.clone(),
        folder: folder.into(),
        choice: Choice::Contents { all: false },
    };
    let on_card = survey(request("SD card/DCIM"), go)
        .await
        .unwrap()
        .plan(None);
    assert_eq!(on_card.files.len(), 1);

    // Approved for the card, which then goes. The phone's own copy has to survive.
    rig.take_card_out();
    assert!(remove(&on_card, go).await.is_err());
    assert!(rig.path("phone/DCIM/a.jpg").exists());

    // Approved without a card, which then arrives.
    let on_phone = survey(request("DCIM"), go).await.unwrap().plan(None);
    rig.put_card_in();
    assert!(remove(&on_phone, go).await.is_err());
    assert!(rig.path("phone.sd/DCIM/a.jpg").exists());

    assert_eq!(remove(&on_card, go).await.unwrap().files, 1);
    assert!(rig.path("phone/DCIM/a.jpg").exists());
    assert!(!rig.path("phone.sd/DCIM/a.jpg").exists());
    let everything = Choice::Contents { all: true };
    let everything = remove::Request {
        choice: everything,
        ..request("")
    };
    assert!(survey(everything, go).await.is_err(), "no storage chosen");
}

#[tokio::test]
async fn a_sync_uses_the_phones_own_storage_unless_told() {
    let rig = Rig::new(&[
        "here/new.mp3",
        "phone/Music/old.mp3",
        "phone.sd/Music/other.mp3",
    ]);
    let own = compare(rig.sync(None), go).await.unwrap();
    assert_eq!(own.storage, OWN);
    apply(&own, go).await.unwrap();
    assert_eq!(rig.names(&format!("{OWN}/Music")).await, ["new.mp3"]);
    assert_eq!(rig.names("SD card/Music").await, ["other.mp3"]);

    let card = compare(rig.sync(Some("SD card")), go).await.unwrap();
    assert_eq!(card.storage, "SD card");
    rig.take_card_out();
    assert!(apply(&card, go).await.is_err(), "the card has gone");
    assert_eq!(rig.names("Music").await, ["new.mp3"]);
    rig.put_card_in();
    apply(&card, go).await.unwrap();
    assert_eq!(rig.names("SD card/Music").await, ["new.mp3"]);

    // Each storage has its own record, and the phone's own keeps the one it had.
    rig.take_card_out();
    let alone = compare(rig.sync(None), go).await.unwrap();
    assert!(alone.plan.is_empty());
    let record = std::fs::read_to_string(rig.path("phone.state.json")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    let pairs: Vec<_> = record["pairs"].as_object().unwrap().keys().collect();
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    assert!(pairs[0].ends_with("-> music"), "{pairs:?}");
    assert!(pairs[1].ends_with("-> music on sd card"), "{pairs:?}");
}

#[tokio::test]
async fn a_folder_missing_from_one_storage_says_which() {
    let rig = Rig::new(&["here/a.mp3", "phone.sd/Music/a.mp3"]);
    let error = compare(rig.sync(None), go).await.unwrap_err().to_string();
    assert_eq!(error, format!("Music isn't a folder on {OWN}"));
    assert!(compare(rig.sync(Some("SD card")), go).await.is_ok());
}

#[tokio::test]
async fn a_scan_covers_both_storages() {
    let rig = Rig::new(&[
        "phone/DCIM/a.jpg",
        "phone/Android/data/x",
        "phone.sd/Music/b.mp3",
    ]);
    let usage = Mutex::new(Usage::default());
    let mut order = Vec::new();
    scan(&rig.source, &usage, |event| {
        if let Event::ReadPhone { folder, .. } = event {
            order.push(folder.to_owned());
        }
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    let usage = usage.into_inner().unwrap();
    assert!(usage.unread.is_empty());
    assert_eq!(usage.tree.node(Tree::TOP).files, 3);
    for (path, files) in [(OWN, 2), ("SD card", 1), ("SD card/Music/b.mp3", 1)] {
        let node = usage.tree.find(path).unwrap();
        assert_eq!(usage.tree.node(node).files, files, "{path}");
    }
    let card = usage.tree.find("SD card").unwrap();
    assert_eq!(usage.capacity(card) * 2, usage.capacity(Tree::TOP));
    let first = |name: &str| order.iter().position(|p| p == name).unwrap();
    assert!(first(&format!("{OWN}/Android")) > first("SD card/Music"));
}
