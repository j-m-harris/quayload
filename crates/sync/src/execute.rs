//! Carries out a [`Plan`] on the phone.

use crate::plan::{Known, LocalFile, PART_SUFFIX, PhoneEntry, Plan, key, name, parent};
use crate::progress::Stage;
use crate::scan;
use crate::storage::Names;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use chrono::{Datelike, Timelike};
use mtp_rs::mtp::{DateTime, Storage};
use mtp_rs::{NewObjectInfo, ObjectHandle, UploadPacing};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::ops::ControlFlow;
use std::path::Path;

const CHUNK: usize = 1 << 20;

#[derive(Debug)]
pub enum Event<'a> {
    /// The phone answered. These are the storages it has now.
    Connected {
        storages: &'a Names,
    },
    /// So far. Sent after each folder.
    ReadComputer {
        files: usize,
        folders: usize,
    },
    /// About to read `folder`. `items` counts the files and folders found so far.
    ReadPhone {
        folder: &'a str,
        items: usize,
        folders_left: usize,
    },
    /// About to work on `path`, which is empty for a stage without one.
    Started {
        stage: Stage,
        path: &'a str,
    },
    Moved {
        from: &'a str,
        to: &'a str,
    },
    Deleted {
        path: &'a str,
    },
    RemovedEmptyFolder {
        path: &'a str,
    },
    /// Also reports downloads, as does `Sent`.
    Sending {
        path: &'a str,
        sent: u64,
        size: u64,
    },
    Sent {
        path: &'a str,
        size: u64,
    },
    /// What a download will copy, now that the phone's folders have been read.
    DownloadPlanned {
        files: usize,
        bytes: u64,
    },
    /// A file or folder that a download or deletion passed over.
    LeftOut {
        path: &'a str,
        why: &'a str,
    },
}

/// Run `plan` against the phone folder `root`, whose listing was `phone`.
///
/// `known` is updated as files are finished, so it is right even if this stops partway. Returning
/// `Break` from `on_event` stops the sync. Running it again picks up what is left.
pub async fn execute(
    storage: &Storage,
    root: ObjectHandle,
    phone: &[PhoneEntry],
    local_root: &Path,
    plan: &Plan,
    known: &mut Known,
    mut on_event: impl FnMut(Event) -> ControlFlow<()> + Send,
) -> Result<()> {
    let mut folders = Folders::new(root, phone);
    let mut moved_out_of: BTreeSet<String> = BTreeSet::new();

    for step in &plan.moves {
        start(&mut on_event, Stage::Move, &step.from)?;
        let to = folders.ensure(storage, parent(&step.to)).await?;
        storage
            .move_object(ObjectHandle(step.id), to, None)
            .await
            .with_context(|| format!("moving {}", step.from))?;
        if name(&step.from) != name(&step.to) {
            storage
                .rename(ObjectHandle(step.id), name(&step.to))
                .await?;
        }
        if step.is_dir {
            folders.moved(&step.from, &step.to);
        }
        moved_out_of.insert(parent(&step.from).to_owned());
        proceed(on_event(Event::Moved {
            from: &step.from,
            to: &step.to,
        }))?;
    }
    // Everything in `matched` is now in place.
    known.extend(
        plan.matched
            .iter()
            .map(|f| (key(&f.path), (f.size, f.modified))),
    );

    for entry in plan.leftovers.iter().chain(&plan.deletions) {
        start(&mut on_event, Stage::Delete, &entry.path)?;
        storage
            .delete(ObjectHandle(entry.id))
            .await
            .with_context(|| format!("deleting {}", entry.path))?;
        known.remove(&key(&entry.path));
        moved_out_of.insert(parent(&entry.path).to_owned());
        proceed(on_event(Event::Deleted { path: &entry.path }))?;
    }
    remove_emptied(storage, &mut folders, moved_out_of, &mut on_event).await?;

    for replacement in &plan.replacements {
        start(&mut on_event, Stage::Overwrite, &replacement.phone_path)?;
        let folder = folders
            .ensure(storage, parent(&replacement.phone_path))
            .await?;
        let final_name = name(&replacement.phone_path);
        let temporary = format!("{final_name}{PART_SUFFIX}");
        let sent = send(
            storage,
            folder,
            &temporary,
            local_root,
            &replacement.file,
            &mut on_event,
        )
        .await?;
        storage.delete(ObjectHandle(replacement.id)).await?;
        storage.rename(sent.0, final_name).await?;
        finished(known, &replacement.file.path, sent.1, &mut on_event)?;
    }
    for file in &plan.uploads {
        start(&mut on_event, Stage::Upload, &file.path)?;
        let folder = folders.ensure(storage, parent(&file.path)).await?;
        let sent = send(
            storage,
            folder,
            name(&file.path),
            local_root,
            file,
            &mut on_event,
        )
        .await?;
        finished(known, &file.path, sent.1, &mut on_event)?;
    }
    Ok(())
}

fn start(
    on_event: &mut impl FnMut(Event) -> ControlFlow<()>,
    stage: Stage,
    path: &str,
) -> Result<()> {
    proceed(on_event(Event::Started { stage, path }))
}

pub(crate) fn proceed(flow: ControlFlow<()>) -> Result<()> {
    if flow.is_break() {
        bail!("stopped");
    }
    Ok(())
}

fn finished(
    known: &mut Known,
    path: &str,
    sent: (u64, chrono::NaiveDateTime),
    on_event: &mut (impl FnMut(Event) -> ControlFlow<()> + Send),
) -> Result<()> {
    known.insert(key(path), sent);
    proceed(on_event(Event::Sent { path, size: sent.0 }))
}

async fn send(
    storage: &Storage,
    folder: ObjectHandle,
    phone_name: &str,
    local_root: &Path,
    file: &LocalFile,
    on_event: &mut (impl FnMut(Event) -> ControlFlow<()> + Send),
) -> Result<(ObjectHandle, (u64, chrono::NaiveDateTime))> {
    let mut source =
        std::fs::File::open(local_root.join(&file.path)).with_context(|| file.path.clone())?;
    // Read again: the file may have changed since the scan.
    let meta = source.metadata()?;
    let (size, modified) = (meta.len(), scan::modified(&meta)?);
    // No UTC offset: the phone reads this as wall-clock time in its own zone.
    let date = DateTime::new(
        modified.year() as u16,
        modified.month() as u8,
        modified.day() as u8,
        modified.hour() as u8,
        modified.minute() as u8,
        modified.second() as u8,
    )
    .with_context(|| format!("{}: unusable date", file.path))?;

    let chunks = std::iter::from_fn(move || {
        let mut chunk = vec![0; CHUNK];
        match source.read(&mut chunk) {
            Ok(0) => None,
            Ok(read) => {
                chunk.truncate(read);
                #[cfg(feature = "virtual-device")]
                crate::session::simulate_cable(read);
                Some(Ok(Bytes::from(chunk)))
            }
            Err(e) => Some(Err(e)),
        }
    });
    let info = NewObjectInfo::file(phone_name, size).with_modified(date);
    let path = file.path.as_str();
    let uploaded = storage
        .upload_with_pacing(
            Some(folder),
            info,
            futures::stream::iter(chunks),
            // Uploads in windows lose the modification date on a Pixel.
            UploadPacing::HeldOpen,
            |p| {
                on_event(Event::Sending {
                    path,
                    sent: p.bytes_transferred,
                    size,
                })
            },
        )
        .await;
    match uploaded {
        Ok(handle) => Ok((handle, (size, modified))),
        Err(e) => {
            let removed = match e.partial {
                Some(partial) => storage.delete(partial).await.is_ok(),
                None => true,
            };
            Err(e.source).with_context(|| match removed {
                true => format!("sending {}", file.path),
                // Its size is wrong, so the next comparison finds it.
                false => format!(
                    "sending {}, which may be incomplete on the phone",
                    file.path
                ),
            })
        }
    }
}

/// Remove folders this sync emptied, and their parents if those are now empty too.
async fn remove_emptied(
    storage: &Storage,
    folders: &mut Folders,
    candidates: BTreeSet<String>,
    on_event: &mut (impl FnMut(Event) -> ControlFlow<()> + Send),
) -> Result<()> {
    let mut candidates = candidates;
    // Deepest first: a child sorts after its parent.
    while let Some(path) = candidates.pop_last() {
        if path.is_empty() {
            continue;
        }
        let Some(&handle) = folders.handles.get(&key(&path)) else {
            continue;
        };
        start(on_event, Stage::Tidy, &path)?;
        // Deleting a folder can take its contents with it, so look first. This sees hidden files.
        let contents = storage.collect_objects(Some(handle)).await?;
        if !contents.objects.is_empty() || !contents.skipped.is_empty() {
            continue;
        }
        storage.delete(handle).await?;
        folders.handles.remove(&key(&path));
        candidates.insert(parent(&path).to_owned());
        proceed(on_event(Event::RemovedEmptyFolder { path: &path }))?;
    }
    Ok(())
}

struct Folders {
    handles: HashMap<String, ObjectHandle>,
}

impl Folders {
    fn new(root: ObjectHandle, phone: &[PhoneEntry]) -> Self {
        let mut handles: HashMap<_, _> = phone
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| (key(&e.path), ObjectHandle(e.id)))
            .collect();
        handles.insert(String::new(), root);
        Self { handles }
    }

    fn moved(&mut self, from: &str, to: &str) {
        if let Some(handle) = self.handles.remove(&key(from)) {
            self.handles.insert(key(to), handle);
        }
    }

    /// The folder's handle, creating it and any missing parents.
    async fn ensure(&mut self, storage: &Storage, path: &str) -> Result<ObjectHandle> {
        let mut handle = self.handles[""];
        let ends = path
            .match_indices('/')
            .map(|(at, _)| at)
            .chain([path.len()]);
        for end in ends.filter(|end| *end > 0) {
            let folder = &path[..end];
            handle = match self.handles.get(&key(folder)) {
                Some(handle) => *handle,
                None => {
                    let created = storage.create_folder(Some(handle), name(folder)).await?;
                    self.handles.insert(key(folder), created);
                    created
                }
            };
        }
        Ok(handle)
    }
}
