//! What takes up space on the phone, as a tree of folders and files.

use crate::browse::{Entry, read};
use crate::execute::{Event, proceed};
use crate::progress::Stage;
use crate::session::{Source, connect};
use anyhow::{Context, Result};
use mtp_rs::ObjectHandle;
use mtp_rs::mtp::Storage;
use std::ops::ControlFlow;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Apps keep files here in many small folders. Reading it takes most of a scan, so it goes last.
const SLOWEST: &str = "Android";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Photo,
    Video,
    Audio,
    Other,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Photo, Kind::Video, Kind::Audio, Kind::Other];

    pub fn title(self) -> &'static str {
        match self {
            Kind::Photo => "Photos and images",
            Kind::Video => "Video",
            Kind::Audio => "Music and audio",
            Kind::Other => "Documents and other",
        }
    }

    fn of(name: &str) -> Self {
        let extension = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
        match extension.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "heif" | "avif" | "bmp" | "dng"
            | "raw" | "tif" | "tiff" | "svg" => Kind::Photo,
            "mp4" | "mkv" | "mov" | "avi" | "webm" | "3gp" | "m4v" | "ts" | "mpg" | "mpeg" => {
                Kind::Video
            }
            "mp3" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "m4b" | "aac" | "wav" | "wma"
            | "amr" | "mid" => Kind::Audio,
            _ => Kind::Other,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub is_dir: bool,
    /// Bytes, including everything inside.
    pub size: u64,
    /// Files inside, or 1 for a file.
    pub files: usize,
    /// `size` split by [`Kind`], in the order of [`Kind::ALL`].
    pub by_kind: [u64; Kind::ALL.len()],
}

impl Node {
    /// The kind taking up most of it.
    pub fn main_kind(&self) -> Kind {
        let largest = Kind::ALL.iter().max_by_key(|k| self.by_kind[**k as usize]);
        *largest.unwrap_or(&Kind::Other)
    }
}

/// Node 0 is the top of the storage. Removed nodes stay in `nodes`, but nothing leads to them.
#[derive(Debug, Clone)]
pub struct Tree {
    nodes: Vec<Node>,
}

impl Default for Tree {
    fn default() -> Self {
        Self {
            nodes: vec![Node {
                name: String::new(),
                parent: None,
                children: Vec::new(),
                is_dir: true,
                size: 0,
                files: 0,
                by_kind: Default::default(),
            }],
        }
    }
}

impl Tree {
    pub const TOP: usize = 0;

    pub fn node(&self, index: usize) -> &Node {
        &self.nodes[index]
    }

    /// Add a folder's contents. Returns the index of each entry, in order.
    pub fn add(&mut self, folder: usize, entries: &[Entry]) -> Vec<usize> {
        let first = self.nodes.len();
        let (mut size, mut files, mut by_kind) = (0, 0, <[u64; Kind::ALL.len()]>::default());
        for entry in entries {
            let mut node = Node {
                name: entry.name.clone(),
                parent: Some(folder),
                children: Vec::new(),
                is_dir: entry.is_dir,
                size: 0,
                files: 0,
                by_kind: Default::default(),
            };
            if !entry.is_dir {
                let kind = Kind::of(&entry.name) as usize;
                (node.size, node.files) = (entry.size, 1);
                node.by_kind[kind] = entry.size;
                by_kind[kind] += entry.size;
                size += entry.size;
                files += 1;
            }
            self.nodes.push(node);
        }
        let added: Vec<_> = (first..self.nodes.len()).collect();
        self.nodes[folder].children.extend(&added);
        for index in self.lineage(folder) {
            let node = &mut self.nodes[index];
            node.size += size;
            node.files += files;
            (0..by_kind.len()).for_each(|k| node.by_kind[k] += by_kind[k]);
        }
        added
    }

    /// The node and everything it is inside, ending at the top.
    pub fn lineage(&self, index: usize) -> Vec<usize> {
        std::iter::successors(Some(index), |i| self.nodes[*i].parent).collect()
    }

    /// The path from the top. Empty for the top itself.
    pub fn path(&self, index: usize) -> String {
        let mut names: Vec<_> = self.lineage(index);
        names.pop();
        let names = names.iter().rev().map(|i| self.nodes[*i].name.as_str());
        names.collect::<Vec<_>>().join("/")
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        let mut parts = path.split('/').filter(|part| !part.is_empty());
        parts.try_fold(Self::TOP, |at, part| {
            let children = &self.nodes[at].children;
            children
                .iter()
                .copied()
                .find(|c| self.nodes[*c].name == part)
        })
    }

    /// Take out something that was deleted. Does nothing if it isn't there.
    pub fn remove(&mut self, path: &str) {
        let Some(index) = self.find(path).filter(|index| *index != Self::TOP) else {
            return;
        };
        let gone = self.nodes[index].clone();
        for above in self.lineage(index).into_iter().skip(1) {
            let node = &mut self.nodes[above];
            node.size -= gone.size;
            node.files -= gone.files;
            (0..gone.by_kind.len()).for_each(|k| node.by_kind[k] -= gone.by_kind[k]);
        }
        if let Some(parent) = gone.parent {
            self.nodes[parent].children.retain(|child| *child != index);
        }
    }

    /// The contents of a folder, largest first.
    pub fn largest_first(&self, folder: usize) -> Vec<usize> {
        let mut children = self.nodes[folder].children.clone();
        children.sort_by(|a, b| {
            let (a, b) = (&self.nodes[*a], &self.nodes[*b]);
            b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name))
        });
        children
    }
}

/// A scan's results. It fills in as folders are read.
#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub tree: Tree,
    pub device: String,
    pub capacity: u64,
    pub free: u64,
    /// Folders that couldn't be read, or only partly.
    pub unread: Vec<String>,
    /// Goes up with every change.
    pub version: usize,
}

impl Usage {
    /// Space in use that file transfer doesn't show: apps, their private data and Android itself.
    pub fn hidden(&self) -> u64 {
        (self.capacity.saturating_sub(self.free)).saturating_sub(self.tree.node(Tree::TOP).size)
    }

    pub fn remove(&mut self, path: &str) {
        let before = self.tree.node(Tree::TOP).size;
        self.tree.remove(path);
        self.free += before - self.tree.node(Tree::TOP).size;
        self.version += 1;
    }
}

pub fn lock(usage: &Mutex<Usage>) -> MutexGuard<'_, Usage> {
    usage.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read every folder on the phone into `usage`. What was read stays there if this stops or fails.
pub async fn scan(
    source: &Source,
    usage: &Mutex<Usage>,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    proceed(on_event(Event::Started {
        stage: Stage::Connect,
        path: "",
    }))?;
    let (device, storage) = connect(source).await?;
    let info = device.device_info();
    {
        let mut usage = lock(usage);
        usage.device = format!("{} {}", info.manufacturer, info.model);
        usage.capacity = storage.info().total_capacity;
        usage.free = storage.info().free_space;
    }
    read_all(&storage, usage, on_event).await
}

/// [`scan`], for a phone that is already connected.
pub async fn read_all(
    storage: &Storage,
    usage: &Mutex<Usage>,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    let mut queue: Vec<(usize, Option<ObjectHandle>)> = vec![(Tree::TOP, None)];
    let mut items = 0;
    while let Some((folder, handle)) = queue.pop() {
        let path = lock(usage).tree.path(folder);
        let left = queue.len();
        let found = read(storage, handle, |read, more| {
            on_event(Event::ReadPhone {
                folder: &path,
                items: items + read,
                folders_left: left + more,
            })
        })
        .await;
        let (entries, unreadable) = match found {
            Ok(found) => found,
            Err(e) => {
                // Asks again, so that stopping isn't mistaken for a folder that can't be read.
                proceed(on_event(Event::ReadPhone {
                    folder: &path,
                    items,
                    folders_left: left,
                }))?;
                // Apps can delete a folder during a scan. A missing phone should end it.
                let connected = storage.list_objects_stream(None).await.is_ok();
                if !connected || folder == Tree::TOP {
                    return Err(e).with_context(|| format!("reading {path}"));
                }
                lock(usage).unread.push(path);
                continue;
            }
        };
        items += entries.len();
        let mut usage = lock(usage);
        if unreadable > 0 {
            usage.unread.push(path);
        }
        let added = usage.tree.add(folder, &entries);
        usage.version += 1;
        drop(usage);
        let folders = entries.iter().zip(added).filter(|(e, _)| e.is_dir);
        let folders = folders.map(|(e, index)| (e.name.as_str(), index, ObjectHandle(e.id)));
        // The last one in is read first.
        let (slowest, others): (Vec<_>, Vec<_>) =
            folders.partition(|(name, ..)| folder == Tree::TOP && *name == SLOWEST);
        let order = slowest.into_iter().chain(others);
        queue.extend(order.map(|(_, index, handle)| (index, Some(handle))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64) -> Entry {
        Entry {
            id: 0,
            name: name.trim_end_matches('/').into(),
            is_dir: name.ends_with('/'),
            size,
            modified: None,
        }
    }

    fn usage() -> Usage {
        let mut usage = Usage {
            capacity: 1000,
            free: 200,
            ..Usage::default()
        };
        let top = usage
            .tree
            .add(0, &[entry("DCIM/", 0), entry("notes.txt", 5)]);
        let dcim = usage
            .tree
            .add(top[0], &[entry("Camera/", 0), entry("a.JPG", 10)]);
        usage
            .tree
            .add(dcim[0], &[entry("b.mp4", 300), entry("c.jpg", 20)]);
        usage
    }

    #[test]
    fn folders_add_up() {
        let usage = usage();
        let tree = &usage.tree;
        let dcim = tree.node(tree.find("DCIM").unwrap());
        assert_eq!((dcim.size, dcim.files), (330, 3));
        assert_eq!(dcim.by_kind, [30, 300, 0, 0]);
        assert_eq!(dcim.main_kind(), Kind::Video);
        assert_eq!(tree.node(Tree::TOP).size, 335);
        assert_eq!(usage.hidden(), 465);
        let clip = tree.find("DCIM/Camera/b.mp4").unwrap();
        assert_eq!(tree.path(clip), "DCIM/Camera/b.mp4");
        let names = tree.largest_first(Tree::TOP);
        assert_eq!(tree.node(names[0]).name, "DCIM");
    }

    #[test]
    fn deleting_frees_space() {
        let mut usage = usage();
        usage.remove("DCIM/Camera/b.mp4");
        usage.remove("DCIM/nothing here");
        usage.remove("DCIM/Camera");
        let top = usage.tree.node(Tree::TOP);
        assert_eq!((top.size, top.files, usage.free), (15, 2, 520));
        assert_eq!(usage.hidden(), 465);
        assert_eq!(usage.tree.find("DCIM/Camera"), None);
    }
}
