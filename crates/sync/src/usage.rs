//! What takes up space on the phone, as a tree of folders and files.

use crate::browse::{Entry, read};
use crate::execute::{Event, proceed};
use crate::session::{Source, begin};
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

/// Node 0 is the top of the phone. If the phone has several storages, they are its children. Removed nodes stay in
/// `nodes`, but nothing leads to them.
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

/// How full a storage is.
#[derive(Debug, Clone)]
pub struct Space {
    /// Its place in the tree.
    pub node: usize,
    pub capacity: u64,
    pub free: u64,
}

/// A scan's results. It fills in as folders are read.
#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub tree: Tree,
    pub device: String,
    pub storages: Vec<Space>,
    /// Folders that couldn't be read, or only partly.
    pub unread: Vec<String>,
    /// Goes up with every change.
    pub version: usize,
}

impl Usage {
    /// The storage holding this folder or file. The top, if that is what was asked about.
    pub fn storage_of(&self, index: usize) -> usize {
        let mut above = self.tree.lineage(index).into_iter();
        let storage = above.find(|node| self.storages.iter().any(|s| s.node == *node));
        storage.unwrap_or(Tree::TOP)
    }

    /// One storage, or all of them for the top.
    fn within(&self, top: usize) -> impl Iterator<Item = &Space> {
        let storages = self.storages.iter();
        storages.filter(move |s| top == Tree::TOP || s.node == top)
    }

    /// Of a storage, or of the whole phone for the top.
    pub fn capacity(&self, top: usize) -> u64 {
        self.within(top).map(|s| s.capacity).sum()
    }

    /// Of a storage, or of the whole phone for the top.
    pub fn free(&self, top: usize) -> u64 {
        self.within(top).map(|s| s.free).sum()
    }

    /// Space in use that file transfer doesn't show: apps, their private data and Android itself. Of a storage, or of
    /// the whole phone for the top.
    pub fn hidden(&self, top: usize) -> u64 {
        let hidden = |s: &Space| {
            let used = s.capacity.saturating_sub(s.free);
            used.saturating_sub(self.tree.node(s.node).size)
        };
        self.within(top).map(hidden).sum()
    }

    pub fn remove(&mut self, path: &str) {
        self.version += 1;
        let Some(index) = self.tree.find(path) else {
            return;
        };
        let storage = self.storage_of(index);
        let before = self.tree.node(storage).size;
        self.tree.remove(path);
        let freed = before - self.tree.node(storage).size;
        if let Some(space) = self.storages.iter_mut().find(|s| s.node == storage) {
            space.free += freed;
        }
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
    let (device, volumes) = begin(source, &mut on_event).await?;
    let info = device.device_info();
    let storages: Vec<_> = {
        let mut usage = lock(usage);
        usage.device = format!("{} {}", info.manufacturer, info.model);
        let nodes = match volumes.several() {
            true => usage.tree.add(Tree::TOP, &volumes.entries()),
            false => vec![Tree::TOP],
        };
        let storages = volumes.iter().map(|volume| &volume.storage);
        nodes.into_iter().zip(storages).collect()
    };
    lock(usage).storages = storages
        .iter()
        .map(|(node, storage)| Space {
            node: *node,
            capacity: storage.info().total_capacity,
            free: storage.info().free_space,
        })
        .collect();
    read_storages(&storages, usage, on_event).await
}

/// [`scan`], for the only storage of a phone that is already connected.
pub async fn read_all(
    storage: &Storage,
    usage: &Mutex<Usage>,
    on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    read_storages(&[(Tree::TOP, storage)], usage, on_event).await
}

/// Takes each storage with its place in the tree.
async fn read_storages(
    storages: &[(usize, &Storage)],
    usage: &Mutex<Usage>,
    mut on_event: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    let is_storage = |folder: usize| storages.iter().any(|(node, _)| *node == folder);
    // The last one in is read first.
    let tops = storages.iter().rev();
    let mut queue: Vec<_> = tops
        .map(|(node, storage)| (*node, *storage, None))
        .collect();
    let mut items = 0;
    while let Some((folder, storage, handle)) = queue.pop() {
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
                let mut connected = false;
                for (_, storage) in storages {
                    connected = connected || storage.list_objects_stream(None).await.is_ok();
                }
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
        let (slowest, others): (Vec<_>, Vec<_>) =
            folders.partition(|(name, ..)| is_storage(folder) && *name == SLOWEST);
        let step = |(_, index, handle)| (index, storage, Some(handle));
        queue.splice(0..0, slowest.into_iter().map(step));
        queue.extend(others.into_iter().map(step));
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
            storages: vec![Space {
                node: Tree::TOP,
                capacity: 1000,
                free: 200,
            }],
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
        assert_eq!(usage.hidden(Tree::TOP), 465);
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
        assert_eq!((top.size, top.files), (15, 2));
        assert_eq!(usage.free(Tree::TOP), 520);
        assert_eq!(usage.hidden(Tree::TOP), 465);
        assert_eq!(usage.tree.find("DCIM/Camera"), None);
    }

    #[test]
    fn storages_are_counted_apart_and_together() {
        let mut usage = Usage::default();
        let nodes = usage.tree.add(0, &[entry("Own/", 0), entry("Card/", 0)]);
        let sizes = [(1000, 200), (500, 400)];
        let storages = nodes.iter().zip(sizes);
        usage.storages = storages
            .map(|(node, (capacity, free))| Space {
                node: *node,
                capacity,
                free,
            })
            .collect();
        let [own, card] = nodes[..] else { panic!() };
        let dcim = usage.tree.add(own, &[entry("DCIM/", 0)])[0];
        usage.tree.add(dcim, &[entry("a.jpg", 300)]);
        let song = usage.tree.add(card, &[entry("b.mp3", 60)])[0];
        assert_eq!(
            (usage.storage_of(dcim), usage.storage_of(song)),
            (own, card)
        );
        assert_eq!(usage.storage_of(Tree::TOP), Tree::TOP);
        let hidden = [own, card, Tree::TOP].map(|top| usage.hidden(top));
        assert_eq!(hidden, [500, 40, 540]);
        usage.remove("Card/b.mp3");
        let free = [own, card, Tree::TOP].map(|top| usage.free(top));
        assert_eq!(free, [200, 460, 660]);
        assert_eq!(usage.capacity(Tree::TOP), 1500);
    }
}
