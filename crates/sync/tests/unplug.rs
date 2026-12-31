//! What happens when the cable comes out partway. Moving the simulated phone's folder away stands in for that.
#![cfg(feature = "virtual-device")]

use quayload_sync::browse::{self, download};
use quayload_sync::execute::Event;
use quayload_sync::plan::Options;
use quayload_sync::remove::{self, Choice, remove, survey};
use quayload_sync::session::{NotReady, Request, Source, apply, compare};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct Rig {
    folder: TempDir,
    source: Source,
}

impl Rig {
    fn new(files: &[&str]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("phone/Music")).unwrap();
        std::fs::create_dir(folder.path().join("here")).unwrap();
        for file in files {
            let path = folder.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content(file)).unwrap();
        }
        let source = Source::Virtual(folder.path().join("phone"));
        Self { folder, source }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.path().join(path)
    }

    fn unplug(&self) {
        std::fs::rename(self.path("phone"), self.path("away")).unwrap();
    }

    fn replug(&self) {
        std::fs::rename(self.path("away"), self.path("phone")).unwrap();
    }

    fn names(&self, folder: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.path(folder)).unwrap();
        let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    fn is_whole(&self, path: &str) -> bool {
        let name = Path::new(path).file_name().unwrap().to_str().unwrap();
        std::fs::read(self.path(path)).unwrap() == content(name)
    }

    fn lost(&self, error: anyhow::Error) {
        let why = NotReady::from_error(&self.source, &error);
        assert_eq!(why, Some(NotReady::Lost), "{error:#}");
    }
}

/// Several chunks, and different for each file.
fn content(path: &str) -> Vec<u8> {
    let name = path.rsplit('/').next().unwrap();
    name.bytes().cycle().take(3_000_000).collect()
}

fn go(_: Event) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

#[tokio::test]
async fn a_sync_picks_up_where_it_was_cut_off() {
    let rig = Rig::new(&["here/1.mp3", "here/2.mp3", "here/3.mp3"]);
    let request = Request {
        source: rig.source.clone(),
        local: rig.path("here"),
        storage: None,
        phone_folder: "Music".into(),
        options: Options::default(),
    };
    let approved = compare(request.clone(), go).await.unwrap();
    let cut = apply(&approved, |event| {
        if let Event::Sending {
            path: "2.mp3",
            sent,
            ..
        } = event
            && sent > 0
            && rig.source.is_present()
        {
            rig.unplug();
        }
        ControlFlow::Continue(())
    });
    rig.lost(cut.await.unwrap_err());
    let gone = compare(request.clone(), go).await.unwrap_err();
    assert_eq!(gone.downcast_ref(), Some(&NotReady::Missing));
    assert!(!rig.source.is_ready().await);

    rig.replug();
    assert!(rig.source.is_ready().await);
    let left = compare(request.clone(), go).await.unwrap();
    assert_eq!(left.plan.matched.len(), 1, "1.mp3 had finished");
    apply(&left, go).await.unwrap();
    assert_eq!(rig.names("phone/Music"), ["1.mp3", "2.mp3", "3.mp3"]);
    for file in rig.names("phone/Music") {
        assert!(rig.is_whole(&format!("phone/Music/{file}")), "{file}");
    }
    assert!(compare(request, go).await.unwrap().plan.is_empty());
}

#[tokio::test]
async fn a_download_leaves_no_partial_file() {
    let rig = Rig::new(&["phone/DCIM/1.jpg", "phone/DCIM/2.jpg", "phone/DCIM/3.jpg"]);
    let request = browse::Request {
        source: rig.source.clone(),
        folder: String::new(),
        names: vec!["DCIM".into()],
        target: rig.path("here"),
    };
    let cut = download(&request, |event| {
        if let Event::Started {
            path: "DCIM/2.jpg", ..
        } = event
        {
            rig.unplug();
        }
        ControlFlow::Continue(())
    });
    rig.lost(cut.await.unwrap_err());
    assert_eq!(rig.names("here/DCIM"), ["1.jpg"]);

    rig.replug();
    let rest = download(&request, go).await.unwrap();
    assert_eq!((rest.files, rest.already_here), (2, 1));
    for file in ["1.jpg", "2.jpg", "3.jpg"] {
        assert!(rig.is_whole(&format!("here/DCIM/{file}")), "{file}");
    }
}

#[tokio::test]
async fn a_deletion_stops_and_says_so() {
    let rig = Rig::new(&["phone/DCIM/1.jpg", "phone/DCIM/2.jpg", "phone/DCIM/3.jpg"]);
    let request = remove::Request {
        source: rig.source.clone(),
        folder: "DCIM".into(),
        choice: Choice::Contents { all: false },
    };
    let removal = survey(request, go).await.unwrap().plan(None);
    let cut = remove(&removal, |event| {
        if let Event::Started { path: "2.jpg", .. } = event {
            rig.unplug();
        }
        ControlFlow::Continue(())
    });
    rig.lost(cut.await.unwrap_err());
    rig.replug();
    assert_eq!(rig.names("phone/DCIM"), ["2.jpg", "3.jpg"]);
}
