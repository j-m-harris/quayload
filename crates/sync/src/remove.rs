//! Deletes files from the phone, in three steps: [`survey`] reads what is there, [`Survey::plan`] decides what would
//! go, and [`remove`] deletes exactly that.

use crate::browse::{Entry, Wanted, check_all_found, read, walk};
use crate::computer;
use crate::execute::{Event, proceed};
use crate::progress::Stage;
use crate::scan;
use crate::session::{Source, begin};
use anyhow::{Context, Result};
use mtp_rs::ObjectHandle;
use mtp_rs::mtp::Storage;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub enum Choice {
    /// These files and folders. Folders go with everything in them.
    Named(Vec<String>),
    /// Every file directly in the folder. `all` adds hidden files and subfolders. The folder itself stays.
    Contents { all: bool },
}

impl Choice {
    fn includes(&self, entry: &Entry) -> bool {
        match self {
            Choice::Named(names) => names.contains(&entry.name),
            Choice::Contents { all } => *all || !(entry.is_dir || entry.name.starts_with('.')),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub source: Source,
    pub folder: String,
    pub choice: Choice,
}

/// What the phone holds. Nothing has been decided or changed.
#[derive(Debug, Clone)]
pub struct Survey {
    pub request: Request,
    files: Vec<Wanted>,
    folders: Vec<String>,
    left_out: Vec<(String, String)>,
    items: usize,
}

/// What a deletion would do.
#[derive(Debug, Clone)]
pub struct Removal {
    pub request: Request,
    pub files: Vec<Doomed>,
    /// Folders to delete if they end up empty.
    pub folders: Vec<String>,
    /// Paths that stay, and why.
    pub kept: Vec<(String, String)>,
    pub(crate) items: usize,
}

#[derive(Debug, Clone)]
pub struct Doomed {
    pub path: String,
    pub entry: Entry,
    /// The matching file on this computer, if one was asked for. Checked again just before deleting.
    pub copy: Option<PathBuf>,
}

impl Removal {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.entry.size).sum()
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub files: usize,
    pub bytes: u64,
    pub folders: usize,
    /// Files that were meant to go but didn't. Each was reported with [`Event::LeftOut`].
    pub left: usize,
}

pub async fn survey(
    request: Request,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Survey> {
    let (_device, volumes) = begin(&request.source, &mut on_event).await?;
    let folder = request.folder.clone();
    let (storage, folder) = volumes.locate(&folder)?;
    look_in(storage, folder, request, on_event).await
}

/// [`survey`], for a storage that is already connected. The request's folder is inside it.
pub async fn look(
    storage: &Storage,
    request: Request,
    on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Survey> {
    let folder = request.folder.clone();
    look_in(storage, &folder, request, on_event).await
}

async fn look_in(
    storage: &Storage,
    folder: &str,
    request: Request,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Survey> {
    let choice = &request.choice;
    let walked = walk(storage, folder, |e| choice.includes(e), &mut on_event).await?;
    let mut left_out: Vec<_> = walked
        .problems
        .into_iter()
        .map(|(path, why)| (path, format!("Kept: {why}")))
        .collect();
    match choice {
        Choice::Named(_) => {}
        Choice::Contents { .. } => left_out.extend(walked.others.iter().map(|entry| {
            let why = match entry.is_dir {
                true => "Kept: a subfolder",
                false => "Kept: a hidden file",
            };
            (entry.name.clone(), why.to_owned())
        })),
    }
    Ok(Survey {
        files: walked.files,
        folders: walked.folders.into_iter().map(|f| f.0).collect(),
        left_out,
        items: walked.items,
        request,
    })
}

impl Survey {
    /// For files the person picked from a list already read. `items` is how many that list had.
    /// They are checked against the phone again before anything is deleted.
    pub fn of_files(source: Source, folder: String, files: Vec<Entry>, items: usize) -> Self {
        let names = files.iter().map(|file| file.name.clone()).collect();
        let wanted = files.into_iter().map(|entry| Wanted {
            path: entry.name.clone(),
            entry,
        });
        Self {
            files: wanted.collect(),
            folders: Vec::new(),
            left_out: Vec::new(),
            items,
            request: Request {
                source,
                folder,
                choice: Choice::Named(names),
            },
        }
    }

    /// With `copies`, only files that also exist under that folder on this computer would go.
    pub fn plan(&self, copies: Option<&Path>) -> Removal {
        let mut kept = self.left_out.clone();
        let mut files = Vec::new();
        let places = copies.map(|copies| places(copies, &self.request.folder));
        for Wanted { path, entry } in &self.files {
            let copy = match &places {
                None => None,
                Some(places) => match find_copy(places, path, entry) {
                    Ok(copy) => Some(copy),
                    Err(why) => {
                        kept.push((path.clone(), format!("Kept: {why}")));
                        continue;
                    }
                },
            };
            files.push(Doomed {
                path: path.clone(),
                entry: entry.clone(),
                copy,
            });
        }
        kept.sort();
        Removal {
            request: self.request.clone(),
            files,
            folders: self.folders.clone(),
            kept,
            items: self.items,
        }
    }
}

/// Where a copy of `folder` could be. Someone who downloaded `DCIM/Camera` to `copies` has its files in
/// `copies/Camera`, but someone who downloaded the files themselves has them in `copies`.
fn places(copies: &Path, folder: &str) -> Vec<PathBuf> {
    let starts = folder.match_indices('/').map(|(at, _)| at + 1);
    let mut places = vec![copies.to_path_buf()];
    if !folder.is_empty() {
        let endings = std::iter::once(folder).chain(starts.map(|start| &folder[start..]));
        let usable = endings.filter(|ending| computer::can_hold(ending));
        places.extend(usable.map(|ending| copies.join(ending)));
    }
    places
}

fn find_copy(places: &[PathBuf], path: &str, entry: &Entry) -> Result<PathBuf, &'static str> {
    if entry.modified.is_none() {
        return Err("the phone gives no date to check your copy against");
    }
    let mut why = "no copy on this computer";
    if !computer::can_hold(path) {
        return Err(why);
    }
    for place in places {
        let copy = place.join(path);
        if is_copy(&copy, entry) {
            return Ok(copy);
        }
        if copy.exists() {
            why = "your copy has a different size or date";
        }
    }
    Err(why)
}

fn is_copy(copy: &Path, entry: &Entry) -> bool {
    std::fs::metadata(copy).is_ok_and(|meta| {
        meta.is_file()
            && meta.len() == entry.size
            && scan::modified(&meta).ok() == entry.modified
            && entry.modified.is_some()
    })
}

/// Delete what an approved plan names. Anything that has changed or appeared since then stays.
pub async fn remove(
    removal: &Removal,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Removed> {
    let source = &removal.request.source;
    let (_device, volumes) = begin(source, &mut on_event).await?;
    let (storage, folder) = volumes.locate(&removal.request.folder)?;
    delete_all(storage, folder, removal, || source.is_present(), on_event).await
}

/// [`remove`], for a storage that is already connected. The request's folder is inside it.
pub async fn carry_out(
    storage: &Storage,
    removal: &Removal,
    on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Removed> {
    let folder = &removal.request.folder;
    delete_all(storage, folder, removal, || true, on_event).await
}

async fn delete_all(
    storage: &Storage,
    folder: &str,
    removal: &Removal,
    is_present: impl Fn() -> bool,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Removed> {
    let choice = &removal.request.choice;
    // Read again, because the phone can give files other ids on each connection.
    let now = walk(storage, folder, |e| choice.includes(e), &mut on_event).await?;
    if let Choice::Named(names) = choice {
        check_all_found(&now, names)?;
    }
    let present: HashMap<_, _> = now.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut outcome = Removed::default();
    for doomed in &removal.files {
        let path = doomed.path.as_str();
        proceed(on_event(Event::Started {
            stage: Stage::Delete,
            path,
        }))?;
        let approved = &doomed.entry;
        let why = match present.get(path).map(|found| &found.entry) {
            None => "Not deleted: it's no longer there".to_owned(),
            Some(found) if (found.size, found.modified) != (approved.size, approved.modified) => {
                "Kept: it has changed since you approved this".to_owned()
            }
            Some(_) if doomed.copy.as_ref().is_some_and(|c| !is_copy(c, approved)) => {
                "Kept: your copy has changed or gone since you approved this".to_owned()
            }
            Some(found) => match storage.delete(ObjectHandle(found.id)).await {
                Ok(()) => {
                    outcome.files += 1;
                    outcome.bytes += found.size;
                    proceed(on_event(Event::Deleted { path }))?;
                    continue;
                }
                Err(e) => {
                    // One stubborn file shouldn't stop the rest, but a missing phone should.
                    let gone = e.is_disconnected()
                        || !is_present()
                        || storage.list_objects_stream(None).await.is_err();
                    if gone {
                        return Err(e).with_context(|| format!("deleting {path}"));
                    }
                    format!("Not deleted: {e}")
                }
            },
        };
        outcome.left += 1;
        proceed(on_event(Event::LeftOut { path, why: &why }))?;
    }
    // Children sort after their parents, so this empties from the bottom up.
    for (path, handle) in now.folders.iter().rev() {
        if !removal.folders.contains(path) {
            continue;
        }
        proceed(on_event(Event::Started {
            stage: Stage::Tidy,
            path,
        }))?;
        // Deleting a folder takes its contents with it, so only an empty one may go.
        let (left, unreadable) =
            read(storage, Some(*handle), |_, _| ControlFlow::Continue(())).await?;
        if left.is_empty() && unreadable == 0 {
            storage
                .delete(*handle)
                .await
                .with_context(|| format!("deleting the empty folder {path}"))?;
            outcome.folders += 1;
            proceed(on_event(Event::RemovedEmptyFolder { path }))?;
        }
    }
    Ok(outcome)
}
