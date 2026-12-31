//! Reads the local folder and the phone folder.
//!
//! Hidden files and folders are left out on both sides, as are those that Windows marks as hidden. Android keeps its own `.thumbnails` in Music.

use crate::computer;
use crate::execute::{Event, proceed};
use crate::plan::{LocalFile, PhoneEntry};
use anyhow::{Context, Result, bail};
use chrono::{DateTime as ChronoDateTime, Local, NaiveDate, NaiveDateTime};
use mtp_rs::ObjectHandle;
use mtp_rs::mtp::{DateTime, Storage};
use std::fs::Metadata;
use std::ops::ControlFlow;
use std::path::Path;

/// The files to consider, and the paths of hidden files and folders left out.
pub fn local(
    root: &Path,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<(Vec<LocalFile>, Vec<String>)> {
    let mut files = Vec::new();
    let mut hidden = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    let mut folders_read = 0;
    while let Some(folder) = folders.pop() {
        let entries = std::fs::read_dir(&folder).with_context(|| folder.display().to_string())?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root)?;
            let relative = computer::with_slashes(relative)
                .with_context(|| format!("{}: the name isn't Unicode", path.display()))?;
            let is_hidden = crate::plan::name(&relative).starts_with('.')
                || computer::is_marked_hidden(&entry)
                    .with_context(|| path.display().to_string())?;
            if is_hidden {
                hidden.push(relative);
                continue;
            }
            let meta = path
                .metadata()
                .with_context(|| path.display().to_string())?;
            if meta.is_dir() {
                folders.push(path);
            } else if meta.is_file() {
                files.push(LocalFile {
                    path: relative,
                    size: meta.len(),
                    modified: modified(&meta)?,
                });
            }
        }
        folders_read += 1;
        proceed(on_event(Event::ReadComputer {
            files: files.len(),
            folders: folders_read,
        }))?;
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    hidden.sort();
    Ok((files, hidden))
}

/// Modification time in local wall-clock time, to the second.
pub fn modified(meta: &Metadata) -> Result<NaiveDateTime> {
    use chrono::Timelike;
    let time = ChronoDateTime::<Local>::from(meta.modified()?).naive_local();
    Ok(time.with_nanosecond(0).unwrap_or(time))
}

/// The handle of a folder given by path from the storage root, or `None` if it doesn't exist.
pub async fn find_folder(storage: &Storage, path: &str) -> Result<Option<ObjectHandle>> {
    let mut found = None;
    for part in path.split('/').filter(|p| !p.is_empty()) {
        let children = storage.list_objects(found).await?;
        let Some(child) = children
            .iter()
            .find(|o| o.filename.to_lowercase() == part.to_lowercase())
        else {
            return Ok(None);
        };
        if !child.is_folder() {
            bail!("{path}: {part} is a file on the phone");
        }
        found = Some(child.handle);
    }
    Ok(found)
}

pub async fn phone(
    storage: &Storage,
    root: ObjectHandle,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<Vec<PhoneEntry>> {
    let mut entries: Vec<PhoneEntry> = Vec::new();
    let mut folders = vec![(String::new(), root)];
    while let Some((folder, handle)) = folders.pop() {
        proceed(on_event(Event::ReadPhone {
            folder: &folder,
            items: entries.len(),
            folders_left: folders.len() + 1,
        }))?;
        let found = storage.collect_objects(Some(handle)).await?;
        // A file missing from the listing would look like one to upload again.
        if !found.skipped.is_empty() {
            bail!(
                "the phone couldn't describe {} items in '{folder}'",
                found.skipped.len()
            );
        }
        for object in found
            .objects
            .iter()
            .filter(|o| !o.filename.starts_with('.'))
        {
            let path = match folder.as_str() {
                "" => object.filename.clone(),
                folder => format!("{folder}/{}", object.filename),
            };
            if object.is_folder() {
                folders.push((path.clone(), object.handle));
            }
            entries.push(PhoneEntry {
                path,
                id: object.handle.0,
                is_dir: object.is_folder(),
                size: object.size,
                modified: object.modified.and_then(naive),
            });
        }
    }
    proceed(on_event(Event::ReadPhone {
        folder: "",
        items: entries.len(),
        folders_left: 0,
    }))?;
    Ok(entries)
}

pub(crate) fn naive(d: DateTime) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(d.year.into(), d.month.into(), d.day.into())?.and_hms_opt(
        d.hour.into(),
        d.minute.into(),
        d.second.into(),
    )
}
