//! A phone's storages: its own, and perhaps an SD card.
//!
//! With one storage, a phone path starts inside it, such as `DCIM/Camera`. With several, the storage's name comes
//! first, such as `SD card/DCIM/Camera`. Phones list their storages in no particular order, so nothing here relies on
//! it.

use crate::browse::Entry;
use anyhow::{Result, bail};
use mtp_rs::mtp::{Storage, StorageInfo, StorageType};

/// What the simulated phone calls its card.
#[cfg(feature = "virtual-device")]
pub(crate) const SIMULATED_CARD: &str = "SD card";

/// The storages to choose from. Empty if there is only one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names {
    pub all: Vec<String>,
    /// The phone's own storage, if it's clear which one that is.
    pub main: Option<String>,
}

pub(crate) struct Volume<T = Storage> {
    pub name: String,
    removable: bool,
    pub storage: T,
}

/// Never empty. The phone's own storage comes first.
pub(crate) struct Volumes<T = Storage>(Vec<Volume<T>>);

fn is_removable(info: &StorageInfo) -> bool {
    // The simulator reports every storage as fixed.
    #[cfg(feature = "virtual-device")]
    if info.description == SIMULATED_CARD {
        return true;
    }
    matches!(
        info.storage_type,
        StorageType::RemovableRam | StorageType::RemovableRom
    )
}

impl Volumes {
    /// `None` if the phone shows no storage, as a locked one does.
    pub fn new(found: Vec<Storage>) -> Option<Self> {
        let found = found.into_iter().map(|storage| {
            let info = storage.info();
            (info.description.clone(), is_removable(info), storage)
        });
        Self::arrange(found.collect())
    }

    /// The storages as folders.
    pub fn entries(&self) -> Vec<Entry> {
        let volumes = self.0.iter().zip(0..);
        let entries = volumes.map(|(volume, id)| Entry {
            id,
            name: volume.name.clone(),
            is_dir: true,
            size: 0,
            modified: None,
        });
        entries.collect()
    }

    pub fn free_space(&self) -> u64 {
        self.0.iter().map(|v| v.storage.info().free_space).sum()
    }
}

impl<T> Volumes<T> {
    /// Takes descriptions, and whether each storage is removable.
    fn arrange(found: Vec<(String, bool, T)>) -> Option<Self> {
        let mut volumes: Vec<_> = found
            .into_iter()
            .map(|(description, removable, storage)| Volume {
                name: match description.trim() {
                    "" => "Storage".to_owned(),
                    // The name is one part of a path.
                    name => name.replace('/', "-"),
                },
                removable,
                storage,
            })
            .collect();
        volumes.sort_by_cached_key(|volume| (volume.removable, volume.name.to_lowercase()));
        for at in 1..volumes.len() {
            let (before, rest) = volumes.split_at_mut(at);
            let taken = |name: &str| before.iter().any(|volume| same(&volume.name, name));
            let name = rest[0].name.clone();
            let numbered = (2..).map(|n| format!("{name} {n}"));
            let free = std::iter::once(name.clone()).chain(numbered);
            rest[0].name = free.into_iter().find(|name| !taken(name)).unwrap_or(name);
        }
        (!volumes.is_empty()).then_some(Self(volumes))
    }

    pub fn several(&self) -> bool {
        self.0.len() > 1
    }

    pub fn iter(&self) -> impl Iterator<Item = &Volume<T>> {
        self.0.iter()
    }

    /// The phone's own storage. Unclear if several, or none, claim to be fixed.
    fn main(&self) -> Option<usize> {
        let fixed = self.0.iter().filter(|volume| !volume.removable).count();
        (!self.several() || fixed == 1).then_some(0)
    }

    pub fn names(&self) -> Names {
        if !self.several() {
            return Names::default();
        }
        Names {
            all: self.0.iter().map(|volume| volume.name.clone()).collect(),
            main: self.main().map(|at| self.0[at].name.clone()),
        }
    }

    fn listed(&self) -> String {
        let names: Vec<_> = self.0.iter().map(|volume| volume.name.as_str()).collect();
        names.join(", ")
    }

    /// The storage a path is on, and the path inside it.
    pub fn locate<'p>(&self, path: &'p str) -> Result<(&T, &'p str)> {
        if !self.several() {
            return Ok((&self.0[0].storage, path));
        }
        let (name, rest) = path.split_once('/').unwrap_or((path, ""));
        if name.is_empty() {
            bail!(
                "choose one of the phone's storages first: {}",
                self.listed()
            );
        }
        match self.0.iter().find(|volume| same(&volume.name, name)) {
            Some(volume) => Ok((&volume.storage, rest)),
            None => bail!(
                "{name} isn't one of the phone's storages: {}",
                self.listed()
            ),
        }
    }

    /// The named storage, or the phone's own. Also whether it is the phone's own. Never settles for another one.
    pub fn choose(mut self, name: Option<&str>) -> Result<(Volume<T>, bool)> {
        let main = self.main();
        let at = match name {
            Some(name) => self.0.iter().position(|volume| same(&volume.name, name)),
            None => main,
        };
        match (at, name) {
            (Some(at), _) => Ok((self.0.swap_remove(at), main == Some(at))),
            (None, Some(name)) => bail!(
                "the phone doesn't show a storage named {name}. It shows: {}",
                self.listed()
            ),
            (None, None) => bail!("choose one of the phone's storages: {}", self.listed()),
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERNAL: (&str, bool, char) = ("Internal shared storage", false, 'i');
    const CARD: (&str, bool, char) = ("SD card", true, 'c');

    fn volumes(found: &[(&str, bool, char)]) -> Volumes<char> {
        let found = found
            .iter()
            .map(|(name, r, id)| (name.to_string(), *r, *id));
        Volumes::arrange(found.collect()).unwrap()
    }

    #[test]
    fn order_on_the_phone_doesnt_matter() {
        for found in [[CARD, INTERNAL], [INTERNAL, CARD]] {
            let names = volumes(&found).names();
            assert_eq!(names.all, ["Internal shared storage", "SD card"]);
            assert_eq!(names.main.as_deref(), Some("Internal shared storage"));
            assert_eq!(
                volumes(&found).locate("SD card/a/b").unwrap(),
                (&'c', "a/b")
            );
            assert_eq!(volumes(&found).locate("sd card").unwrap(), (&'c', ""));
            let (chosen, is_main) = volumes(&found).choose(None).unwrap();
            assert_eq!((chosen.storage, is_main), ('i', true));
            let (chosen, is_main) = volumes(&found).choose(Some("SD card")).unwrap();
            assert_eq!((chosen.storage, is_main), ('c', false));
        }
    }

    #[test]
    fn one_storage_needs_no_name() {
        let one = volumes(&[INTERNAL]);
        assert_eq!(one.names(), Names::default());
        assert_eq!(one.locate("SD card/a").unwrap(), (&'i', "SD card/a"));
        assert_eq!(one.locate("").unwrap(), (&'i', ""));
        assert_eq!(volumes(&[INTERNAL]).choose(None).unwrap().0.storage, 'i');
        // Even if some phone calls its only storage removable.
        assert_eq!(volumes(&[CARD]).choose(None).unwrap().0.storage, 'c');
        assert!(Volumes::<char>::arrange(Vec::new()).is_none());
    }

    #[test]
    fn nothing_falls_back_to_another_storage() {
        let both = || volumes(&[CARD, INTERNAL]);
        assert!(both().locate("").is_err());
        assert!(both().locate("DCIM/Camera").is_err());
        assert!(both().choose(Some("Other card")).is_err());
        assert!(volumes(&[INTERNAL]).choose(Some("SD card")).is_err());
        // Two that claim to be the phone's own.
        let unclear = || volumes(&[("A", false, 'a'), ("B", false, 'b')]);
        assert_eq!(unclear().names().main, None);
        assert!(unclear().choose(None).is_err());
        assert_eq!(unclear().choose(Some("b")).unwrap().0.storage, 'b');
    }

    #[test]
    fn names_are_single_and_unlike() {
        let found = [
            ("SD card", true, 'x'),
            ("SD card", true, 'y'),
            ("", false, 'z'),
            ("SD/MMC", true, 'w'),
        ];
        let names = volumes(&found).names().all;
        assert_eq!(names, ["Storage", "SD card", "SD card 2", "SD-MMC"]);
    }
}
