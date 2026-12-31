//! Lists phone folders and copies files from the phone.

use crate::computer;
use crate::execute::{Event, proceed};
use crate::progress::Stage;
use crate::scan;
use crate::session::{Source, begin};
use anyhow::{Context, Result, bail};
use chrono::{Local, NaiveDateTime};
use mtp_rs::ObjectHandle;
use mtp_rs::mtp::{ByteRange, DEFAULT_CANCEL_TIMEOUT, ListingItem, Storage};
use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: u64,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<NaiveDateTime>,
}

#[derive(Debug)]
pub struct Listing {
    pub device: String,
    pub free_space: u64,
    pub entries: Vec<Entry>,
    /// How many items the phone wouldn't describe.
    pub unreadable: usize,
}

/// List a phone folder. An empty `path` is the top of the phone, which lists its storages if there are several.
pub async fn list(
    source: &Source,
    path: &str,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Listing> {
    let (device, volumes) = begin(source, &mut on_event).await?;
    #[cfg(feature = "virtual-device")]
    crate::session::simulate_slow_list();
    let info = device.device_info();
    let device = format!("{} {}", info.manufacturer, info.model);
    if path.is_empty() && volumes.several() {
        return Ok(Listing {
            device,
            free_space: volumes.free_space(),
            entries: volumes.entries(),
            unreadable: 0,
        });
    }
    let (storage, inside) = volumes.locate(path)?;
    let folder = find(storage, inside).await?;
    let (entries, unreadable) = read(storage, folder, |items, left| {
        on_event(Event::ReadPhone {
            folder: path,
            items,
            folders_left: left,
        })
    })
    .await?;
    Ok(Listing {
        device,
        free_space: storage.info().free_space,
        entries,
        unreadable,
    })
}

/// `None` is the top of the storage.
async fn find(storage: &Storage, path: &str) -> Result<Option<ObjectHandle>> {
    if path.is_empty() {
        return Ok(None);
    }
    let found = scan::find_folder(storage, path).await?;
    Ok(Some(found.with_context(|| {
        format!("{path} isn't a folder on the phone")
    })?))
}

/// The folder's contents, and how many items couldn't be read. `on_items` gets the numbers read and left.
pub(crate) async fn read(
    storage: &Storage,
    folder: Option<ObjectHandle>,
    mut on_items: impl FnMut(usize, usize) -> ControlFlow<()>,
) -> Result<(Vec<Entry>, usize)> {
    let (mut entries, mut unreadable) = (Vec::new(), 0);
    proceed(on_items(0, 1))?;
    let mut listing = storage.list_objects_stream(folder).await?;
    while let Some(item) = listing.next().await {
        match item? {
            ListingItem::Object(object) => entries.push(Entry {
                id: object.handle.0,
                is_dir: object.is_folder(),
                size: object.size,
                modified: object.modified.and_then(scan::naive),
                name: object.filename,
            }),
            ListingItem::Skipped(_) => unreadable += 1,
        }
        let read = listing.fetched();
        if read % 100 == 0 {
            proceed(on_items(read, listing.total().saturating_sub(read)))?;
        }
    }
    proceed(on_items(entries.len(), 0))?;
    Ok((entries, unreadable))
}

#[derive(Debug, Clone)]
pub struct Request {
    pub source: Source,
    /// The phone folder holding `names`. Empty for the top of the only storage.
    pub folder: String,
    /// Files and folders to copy. Folders are copied whole, including hidden files.
    pub names: Vec<String>,
    /// An existing folder on this computer.
    pub target: PathBuf,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Downloaded {
    pub files: usize,
    pub bytes: u64,
    /// Files that were already here, with the same size and date.
    pub already_here: usize,
    /// Files not copied. Each was reported with [`Event::LeftOut`].
    pub not_copied: usize,
}

/// Copy files and folders from the phone. Files already on this computer are never overwritten.
pub async fn download(
    request: &Request,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Downloaded> {
    check_target(&request.target)?;
    let (_device, volumes) = begin(&request.source, &mut on_event).await?;
    let (storage, folder) = volumes.locate(&request.folder)?;
    fetch(storage, folder, &request.names, &request.target, on_event).await
}

fn check_target(target: &Path) -> Result<()> {
    if !target.is_dir() {
        bail!("{} isn't a folder on this computer", target.display());
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Wanted {
    /// Relative to the folder it was chosen from.
    pub path: String,
    pub entry: Entry,
}

/// [`download`], for a phone that is already connected.
pub async fn fetch(
    storage: &Storage,
    folder: &str,
    names: &[String],
    target: &Path,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Downloaded> {
    check_target(target)?;
    let mut outcome = Downloaded::default();
    let walked = walk(storage, folder, |e| names.contains(&e.name), &mut on_event).await?;
    check_all_found(&walked, names)?;
    // Unchosen items the phone can't describe in the folder itself don't matter here.
    for (path, why) in walked.problems.iter().filter(|(path, _)| path != folder) {
        outcome.not_copied += 1;
        let why = &format!("Not copied: {why}");
        proceed(on_event(Event::LeftOut { path, why }))?;
    }

    let mut wanted = Vec::new();
    for file in walked.files {
        if !computer::can_hold(&file.path) {
            outcome.not_copied += 1;
            let (path, why) = (&file.path, "Not copied: Windows doesn't allow this name");
            proceed(on_event(Event::LeftOut { path, why }))?;
            continue;
        }
        match std::fs::symlink_metadata(target.join(&file.path)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => wanted.push(file),
            Err(e) => return Err(e).with_context(|| file.path.clone()),
            Ok(meta) => {
                let same_date = match file.entry.modified {
                    Some(date) => scan::modified(&meta)? == date,
                    None => true,
                };
                if meta.is_file() && meta.len() == file.entry.size && same_date {
                    outcome.already_here += 1;
                } else {
                    kept(&file.path, &mut outcome, &mut on_event)?;
                }
            }
        }
    }
    let bytes = wanted.iter().map(|f| f.entry.size).sum();
    let free = computer::free_space(target).context("checking free space")?;
    if bytes > free {
        bail!(
            "not enough free space on this computer: {:.1} MB needed, {:.1} MB free",
            bytes as f64 / 1e6,
            free as f64 / 1e6
        );
    }
    proceed(on_event(Event::DownloadPlanned {
        files: wanted.len(),
        bytes,
    }))?;
    let folders = walked.folders.iter().map(|f| &f.0);
    for folder in folders.filter(|folder| computer::can_hold(folder)) {
        std::fs::create_dir_all(target.join(folder))
            .with_context(|| format!("creating the folder {folder}"))?;
    }
    for file in &wanted {
        copy(storage, file, target, &mut outcome, &mut on_event).await?;
    }
    Ok(outcome)
}

/// What [`walk`] found under a phone folder. Paths are relative to that folder.
#[derive(Default)]
pub(crate) struct Walked {
    pub files: Vec<Wanted>,
    /// Parents come before their children.
    pub folders: Vec<(String, ObjectHandle)>,
    /// Items directly in the folder that weren't chosen.
    pub others: Vec<Entry>,
    /// Paths that can't be handled, and why.
    pub problems: Vec<(String, &'static str)>,
    /// How many items were read.
    pub items: usize,
}

/// Read everything under the items of `folder` that `choose` accepts, including hidden files.
pub(crate) async fn walk(
    storage: &Storage,
    folder: &str,
    choose: impl Fn(&Entry) -> bool,
    on_event: &mut impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Walked> {
    let mut walked = Walked::default();
    let top = find(storage, folder).await?;
    let (found, unreadable) = read(storage, top, |items, folders_left| {
        on_event(Event::ReadPhone {
            folder,
            items,
            folders_left,
        })
    })
    .await?;
    if unreadable > 0 {
        let why = "the phone couldn't describe something in this folder";
        walked.problems.push((folder.to_owned(), why));
    }
    walked.items = found.len();
    let (found, others) = found.into_iter().partition(choose);
    walked.others = others;
    let mut queue = Vec::new();
    walked.sort("", found, &mut queue);
    while let Some((path, handle)) = queue.pop() {
        let (items, left) = (walked.items, queue.len());
        let (found, unreadable) = read(storage, Some(handle), |read, more| {
            on_event(Event::ReadPhone {
                folder: &path,
                items: items + read,
                folders_left: left + more,
            })
        })
        .await
        .with_context(|| format!("reading {path}"))?;
        if unreadable > 0 {
            let why = "the phone couldn't describe something in this folder";
            walked.problems.push((path.clone(), why));
        }
        walked.items += found.len();
        walked.sort(&path, found, &mut queue);
    }
    walked.files.sort_by(|a, b| a.path.cmp(&b.path));
    walked.folders.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(walked)
}

impl Walked {
    fn sort(&mut self, parent: &str, found: Vec<Entry>, queue: &mut Vec<(String, ObjectHandle)>) {
        for entry in found {
            // A name like this could lead outside the chosen folder on this computer.
            if entry.name.contains(['/', '\0']) || matches!(entry.name.as_str(), "" | "." | "..") {
                let why = "it holds a file with an unusable name";
                self.problems.push((parent.to_owned(), why));
                continue;
            }
            let path = match parent {
                "" => entry.name.clone(),
                parent => format!("{parent}/{}", entry.name),
            };
            if entry.is_dir {
                let handle = ObjectHandle(entry.id);
                self.folders.push((path.clone(), handle));
                queue.push((path, handle));
            } else {
                self.files.push(Wanted { path, entry });
            }
        }
    }
}

/// Fails if any of `names` isn't among the chosen items.
pub(crate) fn check_all_found(walked: &Walked, names: &[String]) -> Result<()> {
    let files = walked.files.iter().map(|f| f.path.as_str());
    let found: HashSet<_> = files
        .chain(walked.folders.iter().map(|f| f.0.as_str()))
        .collect();
    if let Some(gone) = names.iter().find(|name| !found.contains(name.as_str())) {
        bail!("{gone} is no longer on the phone");
    }
    Ok(())
}

fn kept(
    path: &str,
    outcome: &mut Downloaded,
    on_event: &mut impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    outcome.not_copied += 1;
    let why = "Not copied: a different file with this name is already here";
    proceed(on_event(Event::LeftOut { path, why }))
}

async fn copy(
    storage: &Storage,
    file: &Wanted,
    target: &Path,
    outcome: &mut Downloaded,
    on_event: &mut impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    let path = file.path.as_str();
    proceed(on_event(Event::Started {
        stage: Stage::Download,
        path,
    }))?;
    let local = target.join(path);
    // One file is copied at a time, so a fixed name can't clash. It also can't be too long.
    let temporary = local.with_file_name(".quayload.part");
    let received = receive(storage, &file.entry, path, &temporary, on_event).await;
    let size = match received {
        Ok(size) => size,
        Err(failure) => {
            let _ = std::fs::remove_file(&temporary);
            let e = match failure {
                Failure::Phone(e) => e,
                Failure::Fatal(e) => return Err(e),
            };
            // One bad file shouldn't cost the rest, but a missing phone should end it.
            if storage
                .get_object_info(ObjectHandle(file.entry.id))
                .await
                .is_err()
            {
                return Err(e).with_context(|| format!("copying {path}"));
            }
            outcome.not_copied += 1;
            let why = format!("Not copied: {e:#}");
            return proceed(on_event(Event::LeftOut { path, why: &why }));
        }
    };
    // Renaming would replace a file that appeared since the check.
    if std::fs::symlink_metadata(&local).is_ok() {
        std::fs::remove_file(&temporary)?;
        return kept(path, outcome, on_event);
    }
    std::fs::rename(&temporary, &local).with_context(|| format!("saving {path}"))?;
    outcome.files += 1;
    outcome.bytes += size;
    proceed(on_event(Event::Sent { path, size }))
}

enum Failure {
    /// The phone didn't deliver this file.
    Phone(anyhow::Error),
    /// Stopped, or this computer couldn't save it.
    Fatal(anyhow::Error),
}

async fn receive(
    storage: &Storage,
    entry: &Entry,
    path: &str,
    temporary: &Path,
    on_event: &mut impl FnMut(Event) -> ControlFlow<()>,
) -> Result<u64, Failure> {
    let phone = |e: mtp_rs::Error| Failure::Phone(e.into());
    let fatal = |e: std::io::Error| {
        Failure::Fatal(anyhow::Error::from(e).context(format!("saving {path}")))
    };
    let mut local = File::create(temporary).map_err(fatal)?;
    let mut remote = storage
        .download(ObjectHandle(entry.id), ByteRange::Full)
        .await
        .map_err(phone)?;
    let size = remote.size();
    let mut received = 0;
    while let Some(chunk) = remote.next_chunk().await {
        let chunk = chunk.map_err(phone)?;
        received += chunk.len() as u64;
        #[cfg(feature = "virtual-device")]
        crate::session::simulate_cable(chunk.len());
        let saved = local.write_all(&chunk).map_err(fatal).and_then(|()| {
            proceed(on_event(Event::Sending {
                path,
                sent: received,
                size,
            }))
            .map_err(Failure::Fatal)
        });
        if let Err(e) = saved {
            // Leaves the connection usable.
            let _ = remote.cancel(DEFAULT_CANCEL_TIMEOUT).await;
            return Err(e);
        }
    }
    if received != size {
        return Err(Failure::Phone(anyhow::anyhow!(
            "the phone sent {received} of {size} bytes"
        )));
    }
    // The phone gives wall-clock time with no zone. An hour skipped by a clock change has no local equivalent.
    if let Some(date) = entry
        .modified
        .and_then(|date| date.and_local_timezone(Local).earliest())
    {
        local.set_modified(date.into()).map_err(fatal)?;
    }
    Ok(received)
}
