//! Decides what a sync has to do. Pure: it takes two listings and returns a [`Plan`].

use chrono::NaiveDateTime;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Suffix of the temporary name a replacement is uploaded under.
pub const PART_SUFFIX: &str = ".quayload.part";

const DATE_TOLERANCE_SECONDS: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    /// Path relative to the sync folder, separated by `/`.
    pub path: String,
    pub size: u64,
    /// Local wall-clock time, which is what MTP carries.
    pub modified: NaiveDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneEntry {
    pub path: String,
    pub id: u64,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<NaiveDateTime>,
}

/// Local size and date of each file when it was last known to match the phone, by [`key`].
pub type Known = BTreeMap<String, (u64, NaiveDateTime)>;

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Delete files that exist only on the phone.
    pub delete: bool,
    /// Accept a phone file whose size matches but whose date doesn't.
    pub trust_size: bool,
    /// File extensions to leave out, in lower case and without the dot. The phone's copies are left alone too.
    pub skip: Vec<String>,
}

impl Options {
    fn skips(&self, path: &str) -> bool {
        let extension = name(path)
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_lowercase());
        extension.is_some_and(|e| self.skip.contains(&e))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub id: u64,
    pub from: String,
    pub to: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    pub file: LocalFile,
    pub id: u64,
    /// The phone's path, which can differ from the local one in letter case.
    pub phone_path: String,
    pub old_size: u64,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Relocations on the phone. No data is sent.
    pub moves: Vec<Move>,
    pub uploads: Vec<LocalFile>,
    /// Irreversible: the phone's version is lost.
    pub replacements: Vec<Replacement>,
    /// Irreversible. Empty unless [`Options::delete`] is set.
    pub deletions: Vec<PhoneEntry>,
    /// Files only on the phone that this sync leaves alone.
    pub only_on_phone: Vec<PhoneEntry>,
    /// Temporary files left by an interrupted sync.
    pub leftovers: Vec<PhoneEntry>,
    /// Files that match, including any that `moves` puts in place.
    pub matched: Vec<LocalFile>,
    /// How many of `matched` were accepted on size alone.
    pub matched_by_size_only: usize,
    /// Files to be sent that [`Options::trust_size`] would accept from the phone instead.
    pub would_match_by_size: usize,
    /// Local files left out by [`Options::skip`].
    pub skipped: Vec<LocalFile>,
    /// Local files that can't be synced, with the reason.
    pub problems: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
            && self.uploads.is_empty()
            && self.replacements.is_empty()
            && self.deletions.is_empty()
            && self.leftovers.is_empty()
    }

    /// Whether this sync overwrites or deletes any of the phone's files.
    pub fn is_irreversible(&self) -> bool {
        !self.replacements.is_empty() || !self.deletions.is_empty()
    }

    /// Number of actions that change the phone.
    pub fn steps(&self) -> usize {
        self.moves.len()
            + self.leftovers.len()
            + self.deletions.len()
            + self.replacements.len()
            + self.uploads.len()
    }

    /// Whether both plans do the same things to the same files. Phone ids can change between scans.
    pub fn same_actions(&self, other: &Plan) -> bool {
        let moves = |p: &Plan| -> BTreeSet<_> {
            p.moves
                .iter()
                .map(|m| (m.from.clone(), m.to.clone(), m.is_dir))
                .collect()
        };
        let deletions = |p: &Plan| -> BTreeSet<_> {
            let entries = p.deletions.iter().chain(&p.leftovers);
            entries
                .map(|e| (e.path.clone(), e.size, e.modified))
                .collect()
        };
        let replacements = |p: &Plan| -> Vec<_> {
            p.replacements
                .iter()
                .map(|r| (r.file.clone(), r.phone_path.clone(), r.old_size))
                .collect()
        };
        moves(self) == moves(other)
            && deletions(self) == deletions(other)
            && replacements(self) == replacements(other)
            && self.uploads == other.uploads
    }

    pub fn upload_bytes(&self) -> u64 {
        self.uploads.iter().map(|f| f.size).sum::<u64>()
            + self.replacements.iter().map(|r| r.file.size).sum::<u64>()
    }

    /// Free space the phone needs at the fullest point of the sync.
    pub fn space_needed(&self) -> u64 {
        let new: u64 = self.uploads.iter().map(|f| f.size).sum();
        let growth: u64 = self
            .replacements
            .iter()
            .map(|r| r.file.size.saturating_sub(r.old_size))
            .sum();
        // The old and new versions of a replaced file exist together for a moment.
        let largest = self
            .replacements
            .iter()
            .map(|r| r.file.size)
            .max()
            .unwrap_or(0);
        let freed: u64 = self
            .deletions
            .iter()
            .chain(&self.leftovers)
            .map(|d| d.size)
            .sum();
        (new + growth + largest).saturating_sub(freed)
    }
}

/// Android's shared storage ignores letter case, so paths are compared in lower case.
pub fn key(path: &str) -> String {
    path.to_lowercase()
}

pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub fn name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn unsupported(path: &str) -> bool {
    path.split('/').any(|part| {
        part.ends_with(['.', ' '])
            || part.encode_utf16().count() > 254
            || part
                .chars()
                .any(|c| c.is_control() || r#"\:*?"<>|"#.contains(c))
    })
}

pub fn plan(local: &[LocalFile], phone: &[PhoneEntry], known: &Known, options: &Options) -> Plan {
    let mut plan = Plan::default();
    let by_key: HashMap<String, &PhoneEntry> = phone.iter().map(|e| (key(&e.path), e)).collect();

    let mut wanted: BTreeMap<String, &LocalFile> = BTreeMap::new();
    for file in local {
        if options.skips(&file.path) {
            plan.skipped.push(file.clone());
        } else if unsupported(&file.path) {
            plan.problems
                .push(format!("{}: the phone doesn't accept this name", file.path));
        } else if let Some(other) = wanted.get(&key(&file.path)) {
            plan.problems.push(format!(
                "{}: differs from {} only by case",
                file.path, other.path
            ));
        } else {
            wanted.insert(key(&file.path), file);
        }
    }
    let wanted_dirs: HashSet<String> = wanted
        .keys()
        .flat_map(|k| ancestors(k))
        .map(str::to_owned)
        .collect();

    let date_matches = |file: &LocalFile, entry: &PhoneEntry| {
        entry.modified.is_some_and(|date| {
            (date - file.modified).num_seconds().abs() <= DATE_TOLERANCE_SECONDS
        })
    };

    // First, files already at the right path.
    let mut used: HashSet<u64> = HashSet::new();
    let mut missing: Vec<&LocalFile> = Vec::new();
    for (path, file) in &wanted {
        // A folder in place of a file, or a file in place of a folder, needs a person to decide.
        let blocker = ancestors(path).find_map(|dir| by_key.get(dir).filter(|e| !e.is_dir));
        if let Some(blocker) = blocker {
            plan.problems.push(format!(
                "{}: {} is a file on the phone",
                file.path, blocker.path
            ));
            continue;
        }
        let Some(entry) = by_key.get(path) else {
            missing.push(file);
            continue;
        };
        if entry.is_dir {
            plan.problems
                .push(format!("{}: is a folder on the phone", file.path));
            continue;
        }
        used.insert(entry.id);
        let same_size = entry.size == file.size;
        let known_match = known.get(path) == Some(&(file.size, file.modified));
        if same_size && (date_matches(file, entry) || known_match) {
            plan.matched.push((*file).clone());
        } else if same_size && options.trust_size {
            plan.matched.push((*file).clone());
            plan.matched_by_size_only += 1;
        } else {
            plan.would_match_by_size += usize::from(same_size);
            plan.replacements.push(Replacement {
                file: (*file).clone(),
                id: entry.id,
                phone_path: entry.path.clone(),
                old_size: entry.size,
            });
        }
    }

    // Then missing files that exist deeper in the sync folder, such as primary/<album>/<track>.
    let mut spare: HashMap<String, Vec<&PhoneEntry>> = HashMap::new();
    for entry in phone.iter().filter(|e| !e.is_dir && !used.contains(&e.id)) {
        let path = key(&entry.path);
        for (at, _) in path.match_indices('/') {
            spare
                .entry(path[at + 1..].to_owned())
                .or_default()
                .push(entry);
        }
    }
    let mut relocated: Vec<(&LocalFile, &PhoneEntry)> = Vec::new();
    for file in missing {
        let candidates = spare
            .get(&key(&file.path))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let usable = |e: &&&PhoneEntry| !used.contains(&e.id) && e.size == file.size;
        let dated = candidates
            .iter()
            .filter(usable)
            .find(|e| date_matches(file, e));
        let sized = || {
            candidates
                .iter()
                .filter(usable)
                .find(|_| options.trust_size)
        };
        if let Some(entry) = dated.or_else(sized) {
            used.insert(entry.id);
            plan.matched_by_size_only += usize::from(dated.is_none());
            plan.matched.push(file.clone());
            relocated.push((file, entry));
        } else {
            plan.would_match_by_size += usize::from(candidates.iter().any(|e| usable(&e)));
            plan.uploads.push(file.clone());
        }
    }
    plan.moves = group_moves(&relocated, phone, &by_key);

    for entry in phone.iter().filter(|e| !e.is_dir && !used.contains(&e.id)) {
        if entry.path.ends_with(PART_SUFFIX) {
            plan.leftovers.push(entry.clone());
        } else if options.delete
            && !options.skips(&entry.path)
            && !wanted_dirs.contains(&key(&entry.path))
        {
            plan.deletions.push(entry.clone());
        } else {
            plan.only_on_phone.push(entry.clone());
        }
    }
    plan.deletions.sort_by(|a, b| a.path.cmp(&b.path));
    plan.only_on_phone.sort_by(|a, b| a.path.cmp(&b.path));
    plan
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(at, _)| &path[..at])
}

/// Move a folder in one step when everything in it goes to one folder the phone doesn't have yet.
fn group_moves(
    relocated: &[(&LocalFile, &PhoneEntry)],
    phone: &[PhoneEntry],
    by_key: &HashMap<String, &PhoneEntry>,
) -> Vec<Move> {
    let mut contents: HashMap<&str, usize> = HashMap::new();
    for entry in phone {
        *contents.entry(parent(&entry.path)).or_default() += 1;
    }
    let mut by_source: BTreeMap<&str, Vec<&(&LocalFile, &PhoneEntry)>> = BTreeMap::new();
    for pair in relocated {
        by_source
            .entry(parent(&pair.1.path))
            .or_default()
            .push(pair);
    }

    let mut moves = Vec::new();
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (source, files) in by_source {
        let targets: BTreeSet<&str> = files.iter().map(|(file, _)| parent(&file.path)).collect();
        let target = *targets.first().expect("a source has at least one file");
        let folder = by_key.get(&key(source)).filter(|_| {
            targets.len() == 1
                && !target.is_empty()
                && name(source) == name(target)
                && contents.get(source) == Some(&files.len())
                && files
                    .iter()
                    .all(|(file, entry)| name(&file.path) == name(&entry.path))
                && !by_key.contains_key(&key(target))
                && !taken.contains(&key(target))
        });
        if let Some(folder) = folder {
            moves.push(Move {
                id: folder.id,
                from: source.to_owned(),
                to: target.to_owned(),
                is_dir: true,
            });
        } else {
            moves.extend(files.iter().map(|(file, entry)| Move {
                id: entry.id,
                from: entry.path.clone(),
                to: file.path.clone(),
                is_dir: false,
            }));
        }
        taken.extend(targets.iter().map(|t| key(t)));
    }
    moves
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(day: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 1, day)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
    }

    fn here(path: &str, size: u64) -> LocalFile {
        LocalFile {
            path: path.into(),
            size,
            modified: date(1),
        }
    }

    /// Phone files with the given date, plus the folders that hold them.
    fn there(files: &[(&str, u64)], day: u32) -> Vec<PhoneEntry> {
        let dirs: BTreeSet<&str> = files.iter().flat_map(|(p, _)| ancestors(p)).collect();
        let dirs = dirs.into_iter().map(|p| (p, 0, true));
        dirs.chain(files.iter().map(|(p, s)| (*p, *s, false)))
            .enumerate()
            .map(|(id, (path, size, is_dir))| PhoneEntry {
                path: path.into(),
                id: id as u64 + 1,
                is_dir,
                size,
                modified: Some(date(day)),
            })
            .collect()
    }

    const NONE: &Options = &Options {
        delete: false,
        trust_size: false,
        skip: Vec::new(),
    };
    const TRUST: &Options = &Options {
        delete: false,
        trust_size: true,
        skip: Vec::new(),
    };
    const DELETE: &Options = &Options {
        delete: true,
        trust_size: false,
        skip: Vec::new(),
    };

    #[test]
    fn matching_files_need_nothing() {
        let p = plan(
            &[here("a/1.mp3", 5)],
            &there(&[("a/1.mp3", 5)], 1),
            &Known::new(),
            DELETE,
        );
        assert!(p.is_empty());
        assert_eq!((p.matched.len(), p.matched_by_size_only), (1, 0));
    }

    #[test]
    fn a_changed_size_or_date_is_a_replacement() {
        let local = [here("a/1.mp3", 5)];
        for phone in [there(&[("a/1.mp3", 6)], 1), there(&[("a/1.mp3", 5)], 9)] {
            let p = plan(&local, &phone, &Known::new(), NONE);
            assert_eq!(p.replacements.len(), 1);
        }
    }

    #[test]
    fn a_wrong_date_is_accepted_when_trusted_or_known() {
        let local = [here("a/1.mp3", 5)];
        let phone = there(&[("a/1.mp3", 5)], 9);
        assert_eq!(
            plan(&local, &phone, &Known::new(), TRUST).matched_by_size_only,
            1
        );

        let known = Known::from([("a/1.mp3".into(), (5, date(1)))]);
        assert!(plan(&local, &phone, &known, NONE).is_empty());
        // Edited locally since, at the same size.
        let known = Known::from([("a/1.mp3".into(), (5, date(3)))]);
        assert_eq!(plan(&local, &phone, &known, NONE).replacements.len(), 1);
    }

    #[test]
    fn a_whole_folder_moves_in_one_step() {
        let local = [here("a/1.mp3", 5), here("a/2.mp3", 6), here("b/1.mp3", 7)];
        let phone = there(&[("primary/a/1.mp3", 5), ("primary/a/2.mp3", 6)], 9);
        let p = plan(&local, &phone, &Known::new(), TRUST);
        assert_eq!(p.moves.len(), 1);
        assert!(p.moves[0].is_dir);
        assert_eq!(
            (p.moves[0].from.as_str(), p.moves[0].to.as_str()),
            ("primary/a", "a")
        );
        assert_eq!(p.uploads, [here("b/1.mp3", 7)]);
    }

    #[test]
    fn files_move_singly_when_the_folder_holds_others_or_the_target_exists() {
        let local = [here("a/1.mp3", 5), here("a/2.mp3", 6)];
        let extra = there(&[("primary/a/1.mp3", 5), ("primary/a/other.mp3", 1)], 1);
        let p = plan(&local, &extra, &Known::new(), NONE);
        assert!(p.moves.len() == 1 && !p.moves[0].is_dir);
        assert_eq!(p.only_on_phone.len(), 1);

        let split = there(&[("a/1.mp3", 5), ("primary/a/2.mp3", 6)], 1);
        let p = plan(&local, &split, &Known::new(), NONE);
        assert!(p.moves.len() == 1 && !p.moves[0].is_dir);
    }

    #[test]
    fn an_album_split_over_two_folders_never_claims_the_target_twice() {
        let local = [here("a/1.mp3", 5), here("a/2.mp3", 6)];
        let phone = there(&[("p/a/1.mp3", 5), ("s/a/2.mp3", 6)], 1);
        let p = plan(&local, &phone, &Known::new(), NONE);
        assert_eq!(p.moves.iter().filter(|m| m.is_dir).count(), 1);
        assert_eq!(p.moves.len(), 2);
    }

    #[test]
    fn a_file_is_not_moved_without_a_trusted_match() {
        let phone = there(&[("primary/a/1.mp3", 5)], 9);
        let p = plan(&[here("a/1.mp3", 5)], &phone, &Known::new(), NONE);
        assert!(p.moves.is_empty());
        assert_eq!((p.uploads.len(), p.would_match_by_size), (1, 1));
    }

    #[test]
    fn deletion_is_opt_in_and_leftovers_are_separate() {
        let phone = there(&[("a/old.mp3", 5), ("a/1.mp3.quayload.part", 2)], 1);
        let p = plan(&[], &phone, &Known::new(), NONE);
        assert_eq!(
            (p.deletions.len(), p.only_on_phone.len(), p.leftovers.len()),
            (0, 1, 1)
        );
        let p = plan(&[], &phone, &Known::new(), DELETE);
        assert_eq!(
            (p.deletions.len(), p.only_on_phone.len(), p.leftovers.len()),
            (1, 0, 1)
        );
    }

    #[test]
    fn letter_case_is_ignored_on_the_phone_and_reported_locally() {
        let phone = there(&[("A/1.MP3", 5)], 1);
        assert!(plan(&[here("a/1.mp3", 5)], &phone, &Known::new(), DELETE).is_empty());
        let p = plan(
            &[here("a/x", 1), here("A/x", 1)],
            &[],
            &Known::new(),
            DELETE,
        );
        assert_eq!((p.uploads.len(), p.problems.len()), (1, 1));
    }

    #[test]
    fn unusable_names_and_type_clashes_are_problems() {
        let p = plan(&[here("a/what?.mp3", 1)], &[], &Known::new(), DELETE);
        assert_eq!((p.uploads.len(), p.problems.len()), (0, 1));
        // The phone has a file called `a`. It must not be deleted to make room.
        let p = plan(
            &[here("a/1.mp3", 1)],
            &there(&[("a", 3)], 1),
            &Known::new(),
            DELETE,
        );
        assert_eq!(
            (p.uploads.len(), p.problems.len(), p.deletions.len()),
            (0, 1, 0)
        );
    }

    #[test]
    fn skipped_files_are_reported_and_never_deleted_from_the_phone() {
        let options = Options {
            delete: true,
            skip: vec!["nfo".into()],
            ..Options::default()
        };
        let phone = there(&[("a/old.nfo", 1), ("a/old.mp3", 1)], 1);
        let p = plan(
            &[here("a/1.NFO", 1), here("a/1.mp3", 1)],
            &phone,
            &Known::new(),
            &options,
        );
        assert_eq!((p.skipped.len(), p.uploads.len()), (1, 1));
        assert_eq!(
            p.deletions
                .iter()
                .map(|d| d.path.as_str())
                .collect::<Vec<_>>(),
            ["a/old.mp3"]
        );
        assert_eq!(p.only_on_phone.len(), 1);
    }
}
