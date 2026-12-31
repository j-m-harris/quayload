//! Follows a comparison or sync, and estimates how long is left.
//!
//! Estimates start from how long this work took last time, and shift to the current pace as it runs.

use crate::execute::Event;
use crate::remove::Removal;
use crate::session::{Comparison, Request, Source};
use crate::state;
use crate::storage::Names;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    ReadComputer,
    Connect,
    ReadPhone,
    Move,
    Delete,
    Tidy,
    Overwrite,
    Upload,
    Download,
}

impl Stage {
    pub fn title(self) -> &'static str {
        match self {
            Stage::ReadComputer => "Read computer folder",
            Stage::Connect => "Connect to phone",
            Stage::ReadPhone => "Read phone folder",
            Stage::Move => "Move on the phone",
            Stage::Delete => "Delete from the phone",
            Stage::Tidy => "Remove emptied folders",
            Stage::Overwrite => "Overwrite on the phone",
            Stage::Upload => "Upload new files",
            Stage::Download => "Copy to this computer",
        }
    }

    fn sends(self) -> bool {
        matches!(self, Stage::Overwrite | Stage::Upload | Stage::Download)
    }

    /// Seconds each file costs besides sending its contents.
    fn per_file(self) -> f64 {
        match self {
            // Also deletes the old file and renames the new one.
            Stage::Overwrite => 0.3,
            Stage::Upload | Stage::Download => 0.05,
            _ => 0.,
        }
    }

    /// How much work it takes for the current pace to count as much as the remembered one.
    fn prior_weight(self) -> f64 {
        match self {
            Stage::ReadComputer => 1000.,
            Stage::ReadPhone => 500.,
            Stage::Overwrite | Stage::Upload | Stage::Download => 50e6,
            _ => 5.,
        }
    }
}

/// How long things took before. The defaults were measured on a Pixel over USB 2.0, except `move_item` and
/// `delete_item`, which are guesses until the first sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Timings {
    /// Seconds per unit.
    computer_file: f64,
    connect: f64,
    phone_item: f64,
    move_item: f64,
    delete_item: f64,
    byte: f64,
    download_byte: f64,
    /// Local files and phone items, by folder pair.
    counts: BTreeMap<String, (usize, usize)>,
    /// Seconds to list each phone folder on its own. Nearly all of it passes before the first item arrives.
    folders: BTreeMap<String, f64>,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            computer_file: 2e-5,
            connect: 0.3,
            phone_item: 7e-4,
            move_item: 0.2,
            delete_item: 0.1,
            byte: 1. / 32e6,
            download_byte: 1. / 40e6,
            counts: BTreeMap::new(),
            folders: BTreeMap::new(),
        }
    }
}

impl Timings {
    fn path(source: &Source) -> Option<PathBuf> {
        match source {
            Source::Usb => Some(state::folder().ok()?.join("timings.json")),
            #[cfg(feature = "virtual-device")]
            Source::Virtual(folder) => Some(folder.with_extension("timings.json")),
        }
    }

    /// Only estimates depend on these, so a missing or unreadable file gives the defaults.
    fn load(path: Option<&Path>) -> Self {
        path.and_then(|path| std::fs::read(path).ok())
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(path, serde_json::to_vec(self)?)?;
        Ok(())
    }

    fn unit(&mut self, stage: Stage) -> &mut f64 {
        match stage {
            Stage::ReadComputer => &mut self.computer_file,
            Stage::Connect => &mut self.connect,
            Stage::ReadPhone => &mut self.phone_item,
            Stage::Move => &mut self.move_item,
            Stage::Delete | Stage::Tidy => &mut self.delete_item,
            Stage::Overwrite | Stage::Upload => &mut self.byte,
            Stage::Download => &mut self.download_byte,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Running,
    Done,
    /// It was running when the work stopped or failed.
    Stopped,
}

#[derive(Debug, Clone)]
pub struct StageProgress {
    pub stage: Stage,
    pub status: Status,
    /// Files, folders or steps finished.
    pub done: usize,
    /// `None` when it can't be known in advance.
    pub total: Option<usize>,
    pub bytes: u64,
    pub total_bytes: u64,
    pub took: Duration,
    /// Seconds left. `None` when there is nothing to base it on.
    pub left: Option<f64>,
    started: Option<Instant>,
    /// When work last finished. Time after this belongs to an unfinished step.
    worked_until: Option<Instant>,
}

/// One finished action.
#[derive(Debug, Clone)]
pub struct Finished {
    pub path: String,
    pub what: What,
    pub took: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Moved { to: String },
    Deleted,
    RemovedEmptyFolder,
    Sent { size: u64 },
    Downloaded { size: u64 },
    LeftOut { why: String },
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub stages: Vec<StageProgress>,
    /// The file or folder being worked on.
    pub path: String,
    /// Bytes sent and size of the file being sent.
    pub sending: Option<(u64, u64)>,
    /// From 0 to 1. Never goes down.
    pub fraction: f32,
    pub elapsed: Duration,
    pub left: Option<Duration>,
    /// Bytes per second over the last few seconds, while sending.
    pub speed: Option<f64>,
    /// How long since anything was heard.
    pub quiet: Duration,
}

impl Snapshot {
    pub fn current(&self) -> Option<&StageProgress> {
        self.stages
            .iter()
            .find(|s| matches!(s.status, Status::Running | Status::Stopped))
    }
}

pub struct Tracker {
    stages: Vec<StageProgress>,
    timings: Timings,
    save_to: Option<PathBuf>,
    /// The folders being compared, if any.
    pair: Option<String>,
    /// The folder being listed, when that is the whole job.
    listing: Option<String>,
    path: String,
    sending: Option<(u64, u64)>,
    started: Instant,
    ended: Option<Instant>,
    step_started: Instant,
    heard: Instant,
    fraction: f32,
    /// Recalculated once a second, so the number shown is steady enough to read.
    shown_left: Option<(Instant, Option<Duration>)>,
    /// Total bytes sent at recent times.
    speed: VecDeque<(Instant, u64)>,
    pub finished: Vec<Finished>,
    /// `None` until the phone has answered.
    pub storages: Option<Names>,
}

const SPEED_WINDOW: Duration = Duration::from_secs(3);

impl Tracker {
    pub fn compare(request: &Request, now: Instant) -> Self {
        let path = Timings::path(&request.source);
        let timings = Timings::load(path.as_deref());
        Self::new(timings, path, request, now)
    }

    /// Follows [`crate::browse::list`].
    pub fn list(source: &Source, folder: &str, now: Instant) -> Self {
        let mut tracker = Self::phone_only(source, now);
        tracker.listing = Some(folder.to_owned());
        tracker
    }

    fn phone_only(source: &Source, now: Instant) -> Self {
        let path = Timings::path(source);
        let mut tracker = Self::empty(Timings::load(path.as_deref()), path, None, now);
        tracker.add(Stage::Connect, Some(1), 0);
        tracker.add(Stage::ReadPhone, None, 0);
        tracker
    }

    /// Follows [`crate::usage::scan`].
    pub fn scan(source: &Source, now: Instant) -> Self {
        // Can't clash with a folder: no path holds an empty name.
        Self::list(source, "//", now)
    }

    /// Follows [`crate::remove::survey`].
    pub fn survey(source: &Source, now: Instant) -> Self {
        Self::phone_only(source, now)
    }

    /// Follows [`crate::remove::remove`].
    pub fn remove(removal: &Removal, now: Instant) -> Self {
        let mut tracker = Self::phone_only(&removal.request.source, now);
        tracker.add(Stage::ReadPhone, Some(removal.items), 0);
        tracker.add(Stage::Delete, Some(removal.files.len()), 0);
        if !removal.folders.is_empty() {
            tracker.add(Stage::Tidy, None, 0);
        }
        tracker
    }

    /// Follows [`crate::browse::download`].
    pub fn download(source: &Source, now: Instant) -> Self {
        let mut tracker = Self::phone_only(source, now);
        tracker.add(Stage::Download, None, 0);
        tracker
    }

    /// Both sides are read again before a sync, so that is included.
    pub fn sync(comparison: &Comparison, now: Instant) -> Self {
        let mut tracker = Self::compare(&comparison.request, now);
        tracker.add_plan(comparison);
        tracker
    }

    fn new(timings: Timings, save_to: Option<PathBuf>, request: &Request, now: Instant) -> Self {
        let local = request
            .local
            .canonicalize()
            .unwrap_or_else(|_| request.local.clone());
        let pair = state::pair(&local, &request.phone_folder);
        let counts = timings.counts.get(&pair).copied();
        let mut tracker = Self::empty(timings, save_to, Some(pair), now);
        tracker.add(Stage::ReadComputer, counts.map(|c| c.0), 0);
        tracker.add(Stage::Connect, Some(1), 0);
        tracker.add(Stage::ReadPhone, counts.map(|c| c.1), 0);
        tracker
    }

    fn empty(
        timings: Timings,
        save_to: Option<PathBuf>,
        pair: Option<String>,
        now: Instant,
    ) -> Self {
        Self {
            stages: Vec::new(),
            timings,
            save_to,
            pair,
            listing: None,
            path: String::new(),
            sending: None,
            started: now,
            ended: None,
            step_started: now,
            heard: now,
            fraction: 0.,
            shown_left: None,
            speed: VecDeque::new(),
            finished: Vec::new(),
            storages: None,
        }
    }

    fn add_plan(&mut self, comparison: &Comparison) {
        let plan = &comparison.plan;
        let deletes = plan.leftovers.len() + plan.deletions.len();
        let overwritten = plan.replacements.iter().map(|r| r.file.size).sum();
        let uploaded = plan.uploads.iter().map(|f| f.size).sum();
        self.add(Stage::ReadComputer, Some(comparison.local_files), 0);
        for (stage, count, bytes) in [
            (Stage::Move, plan.moves.len(), 0),
            (Stage::Delete, deletes, 0),
            (Stage::Tidy, plan.moves.len() + deletes, 0),
            (Stage::Overwrite, plan.replacements.len(), overwritten),
            (Stage::Upload, plan.uploads.len(), uploaded),
        ] {
            if count > 0 {
                let total = (stage != Stage::Tidy).then_some(count);
                self.add(stage, total, bytes);
            }
        }
    }

    fn add(&mut self, stage: Stage, total: Option<usize>, total_bytes: u64) {
        if let Some(existing) = self.stages.iter_mut().find(|s| s.stage == stage) {
            existing.total = total;
            return;
        }
        self.stages.push(StageProgress {
            stage,
            status: Status::Waiting,
            done: 0,
            total,
            bytes: 0,
            total_bytes,
            took: Duration::ZERO,
            left: None,
            started: None,
            worked_until: None,
        });
    }

    fn running(&mut self) -> Option<&mut StageProgress> {
        self.stages.iter_mut().find(|s| s.status == Status::Running)
    }

    /// Finish the running stage and start `stage`, unless it is already running.
    fn enter(&mut self, stage: Stage, now: Instant) {
        if self.running().is_some_and(|s| s.stage == stage) {
            return;
        }
        self.leave(Status::Done, now);
        for s in &mut self.stages {
            if s.stage == stage {
                s.status = Status::Running;
                s.started = Some(now);
                s.worked_until = Some(now);
                break;
            }
            // A stage that turned out to have nothing to do.
            s.status = Status::Done;
        }
    }

    fn leave(&mut self, status: Status, now: Instant) {
        self.sending = None;
        let Some(stage) = self.running() else { return };
        stage.status = status;
        stage.took = now.duration_since(stage.started.unwrap_or(now));
        if status == Status::Done {
            if stage.stage == Stage::Connect {
                stage.done = 1;
                stage.worked_until = Some(now);
            }
            stage.total = Some(stage.done);
        }
        let stage = stage.clone();
        // Tidying shares the time for a delete, but also lists folders, so it would skew it.
        if stage.stage != Stage::Tidy {
            let pace = self.pace(&stage);
            *self.timings.unit(stage.stage) = pace;
        }
        if status != Status::Done {
            return;
        }
        if stage.stage == Stage::ReadPhone
            && let Some(folder) = &self.listing
        {
            let took = stage.took.as_secs_f64();
            self.timings.folders.insert(folder.clone(), took);
        }
        if let Some(pair) = &self.pair {
            let counts = self.timings.counts.entry(pair.clone()).or_default();
            match stage.stage {
                Stage::ReadComputer => counts.0 = stage.done,
                Stage::ReadPhone => counts.1 = stage.done,
                _ => {}
            }
        }
    }

    /// Seconds per file, item or byte: the remembered pace, blended with this run's.
    fn pace(&self, stage: &StageProgress) -> f64 {
        let prior = *self.timings.clone().unit(stage.stage);
        let (Some(started), Some(until)) = (stage.started, stage.worked_until) else {
            return prior;
        };
        let sends = stage.stage.sends();
        let work = if sends {
            stage.bytes as f64
        } else {
            stage.done as f64
        };
        let spent = until.duration_since(started).as_secs_f64()
            - stage.done as f64 * stage.stage.per_file();
        let weight = stage.stage.prior_weight();
        (prior * weight + spent.max(0.)) / (weight + work)
    }

    fn left(&self, stage: &StageProgress, now: Instant) -> Option<f64> {
        let kind = stage.stage;
        match stage.status {
            Status::Done | Status::Stopped => return Some(0.),
            // Usually a handful of folders. Not worth withholding the rest of the estimate for.
            _ if kind == Stage::Tidy => return Some(0.),
            _ => {}
        }
        if let (Stage::ReadPhone, Some(folder)) = (kind, &self.listing) {
            let expected = self.timings.folders.get(folder)?;
            let spent = stage
                .started
                .map_or(0., |at| now.duration_since(at).as_secs_f64());
            // Well past last time, that is no longer a guide.
            return (spent < expected * 1.5 + 0.5).then_some((expected - spent).max(0.));
        }
        let pace = self.pace(stage);
        let files = stage.total?.saturating_sub(stage.done) as f64;
        if kind.sends() {
            let bytes = stage.total_bytes.saturating_sub(stage.bytes) as f64;
            return Some(bytes * pace + files * kind.per_file());
        }
        // Take off the time already spent on the current step, up to what a step should take.
        let step = stage.worked_until.map_or(0., |t| {
            now.duration_since(t)
                .as_secs_f64()
                .min(pace)
                .min(files * pace)
        });
        Some(files * pace - step)
    }

    pub fn on(&mut self, event: &Event, now: Instant) {
        self.heard = now;
        match *event {
            Event::Connected { storages } => self.storages = Some(storages.clone()),
            Event::ReadComputer { files, folders } => {
                self.enter(Stage::ReadComputer, now);
                self.worked(files, now);
                // Until the phone has been read once, assume it holds about as much as the computer.
                let counts = &self.timings.counts;
                let known = self
                    .pair
                    .as_ref()
                    .and_then(|pair| counts.get(pair))
                    .is_some_and(|c| c.1 > 0);
                if !known {
                    self.add(Stage::ReadPhone, Some(files + folders), 0);
                }
            }
            Event::ReadPhone {
                folder,
                items,
                folders_left,
            } => {
                self.enter(Stage::ReadPhone, now);
                self.worked(items, now);
                self.path = folder.to_owned();
                // Without a count from last time or from the computer, any total would be made up.
                let guess = self.pair.is_some();
                if let Some(stage) = self.running().filter(|_| guess) {
                    let at_least = items + folders_left;
                    stage.total = Some(stage.total.unwrap_or(0).max(at_least));
                }
            }
            Event::Started { stage, path } => {
                self.enter(stage, now);
                self.path = path.to_owned();
                self.step_started = now;
            }
            Event::Moved { from, to } => {
                let to = to.to_owned();
                self.step_done(from, What::Moved { to }, now);
            }
            Event::Deleted { path } => self.step_done(path, What::Deleted, now),
            Event::RemovedEmptyFolder { path } => {
                self.step_done(path, What::RemovedEmptyFolder, now)
            }
            Event::Sending { sent, size, .. } => {
                let before = self.sending.map_or(0, |s| s.0);
                self.sending = Some((sent, size));
                self.sent(sent.saturating_sub(before), now);
            }
            Event::Sent { path, size } => {
                let before = self.sending.take().map_or(0, |s| s.0);
                self.sent(size.saturating_sub(before), now);
                let download = self.running().is_some_and(|s| s.stage == Stage::Download);
                let what = if download {
                    What::Downloaded { size }
                } else {
                    What::Sent { size }
                };
                self.step_done(path, what, now);
            }
            Event::DownloadPlanned { files, bytes } => {
                let stages = &mut self.stages;
                if let Some(stage) = stages.iter_mut().find(|s| s.stage == Stage::Download) {
                    (stage.total, stage.total_bytes) = (Some(files), bytes);
                }
            }
            Event::LeftOut { path, why } => {
                // A file given up on no longer needs time.
                self.sending = None;
                if let Some(stage) = self
                    .running()
                    .filter(|s| matches!(s.stage, Stage::Download | Stage::Delete))
                {
                    stage.total = stage.total.map(|total| total.saturating_sub(1));
                }
                self.finished.push(Finished {
                    path: path.to_owned(),
                    what: What::LeftOut {
                        why: why.to_owned(),
                    },
                    took: Duration::ZERO,
                });
            }
        }
    }

    fn worked(&mut self, done: usize, now: Instant) {
        if let Some(stage) = self.running() {
            stage.done = done;
            stage.worked_until = Some(now);
        }
    }

    fn sent(&mut self, bytes: u64, now: Instant) {
        if let Some(stage) = self.running() {
            stage.bytes += bytes;
            stage.worked_until = Some(now);
        }
        let total = self.stages.iter().map(|s| s.bytes).sum();
        self.speed.push_back((now, total));
    }

    fn step_done(&mut self, path: &str, what: What, now: Instant) {
        let done = self.running().map_or(0, |s| s.done + 1);
        self.worked(done, now);
        self.finished.push(Finished {
            path: path.to_owned(),
            what,
            took: now.duration_since(self.step_started),
        });
        self.step_started = now;
    }

    /// The work ended. Times stop, and this run's pace is remembered for the next one.
    pub fn end(&mut self, completed: bool, now: Instant) {
        if completed {
            self.leave(Status::Done, now);
            self.stages
                .iter_mut()
                .for_each(|stage| stage.status = Status::Done);
        } else {
            self.leave(Status::Stopped, now);
        }
        self.ended = Some(now);
        if let Some(path) = &self.save_to {
            // Losing these only makes the next estimate less accurate.
            let _ = self.timings.save(path);
        }
    }

    pub fn snapshot(&mut self, now: Instant) -> Snapshot {
        let now = self.ended.unwrap_or(now);
        let mut stages = self.stages.clone();
        for stage in &mut stages {
            stage.left = self.left(stage, now);
            if stage.status == Status::Running {
                stage.took = now.duration_since(stage.started.unwrap_or(now));
            }
        }
        let elapsed = now.duration_since(self.started);
        let left: Option<f64> = stages.iter().map(|s| s.left).sum();
        if let Some(left) = left {
            let done = elapsed.as_secs_f64();
            let fraction = (done / (done + left).max(1e-9)) as f32;
            let limit = if self.ended.is_some() { 1. } else { 0.99 };
            // After a failure `left` is only what the unfinished stages need.
            self.fraction = self.fraction.max(fraction.min(limit));
        }
        let left = left.map(Duration::from_secs_f64);
        let left = match self.shown_left {
            Some((at, shown))
                if now.duration_since(at) < Duration::from_secs(1) && shown.is_some() =>
            {
                shown
            }
            _ => {
                self.shown_left = Some((now, left));
                left
            }
        };
        Snapshot {
            stages,
            path: self.path.clone(),
            sending: self.sending,
            fraction: self.fraction,
            elapsed,
            left,
            speed: self.current_speed(now),
            quiet: now.duration_since(self.heard),
        }
    }

    fn current_speed(&mut self, now: Instant) -> Option<f64> {
        while self
            .speed
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) > SPEED_WINDOW)
        {
            self.speed.pop_front();
        }
        let sending = self.running().is_some_and(|s| s.stage.sends());
        let (at, before) = *self.speed.front()?;
        let (_, total) = *self.speed.back()?;
        let time = now.duration_since(at).as_secs_f64();
        (sending && time > 0.5).then(|| (total - before) as f64 / time)
    }
}

/// An exact time, such as "5.2 s" or "3 min 5 s".
pub fn took(time: Duration) -> String {
    if time < Duration::from_secs(10) {
        return format!("{:.1} s", time.as_secs_f64());
    }
    clock(time.as_secs())
}

/// An estimate, rounded so that it doesn't look more precise than it is.
pub fn about(time: Duration) -> String {
    let seconds = time.as_secs_f64();
    let rounded = |to: f64| ((seconds / to).round() * to) as u64;
    match seconds {
        ..5. => "a few seconds".into(),
        5.0..120. => format!("about {}", clock(rounded(5.))),
        120.0..600. => format!("about {}", clock(rounded(15.))),
        _ => format!("about {}", clock(rounded(60.))),
    }
}

fn clock(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (hours, minutes, seconds) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, 0, _) => format!("{h} h"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{LocalFile, Move, Options, Plan};

    fn request() -> Request {
        Request {
            source: Source::Usb,
            storage: None,
            local: "/nowhere".into(),
            phone_folder: "Music".into(),
            options: Options::default(),
        }
    }

    fn at(start: Instant, seconds: f64) -> Instant {
        start + Duration::from_secs_f64(seconds)
    }

    fn syncing(moves: usize, uploads: usize, size: u64, start: Instant) -> Tracker {
        let plan = Plan {
            moves: (0..moves)
                .map(|n| Move {
                    id: n as u64,
                    from: format!("old/{n}"),
                    to: format!("{n}"),
                    is_dir: true,
                })
                .collect(),
            uploads: (0..uploads)
                .map(|n| LocalFile {
                    path: format!("new/{n}"),
                    size,
                    modified: Default::default(),
                })
                .collect(),
            ..Plan::default()
        };
        let comparison = Comparison {
            request: request(),
            plan,
            device: String::new(),
            storage: "Internal shared storage".into(),
            local_files: 100,
            phone_files: 100,
            hidden: Vec::new(),
            free_space: u64::MAX,
        };
        let mut timings = Timings::default();
        let pair = state::pair(Path::new("/nowhere"), "Music");
        timings.counts.insert(pair, (100, 120));
        let mut tracker = Tracker::new(timings, None, &comparison.request, start);
        tracker.add_plan(&comparison);
        tracker
    }

    fn started(stage: Stage) -> Event<'static> {
        Event::Started { stage, path: "x" }
    }

    #[test]
    fn estimates_before_starting() {
        let start = Instant::now();
        let left = syncing(10, 10, 32_000_000, start)
            .snapshot(start)
            .left
            .unwrap()
            .as_secs_f64();
        // 10 moves at 0.2 s, 10 files at 1.05 s, and under half a second of reading.
        assert!((12.5..13.0).contains(&left), "{left}");
    }

    #[test]
    fn a_slow_phone_raises_the_estimate_and_the_bar_never_goes_back() {
        let start = Instant::now();
        let mut tracker = syncing(100, 0, 0, start);
        let mut last = 0.;
        for n in 0..50 {
            let begin = n as f64;
            tracker.on(&started(Stage::Move), at(start, begin));
            let done = at(start, begin + 1.);
            tracker.on(&Event::Moved { from: "a", to: "b" }, done);
            let fraction = tracker.snapshot(done).fraction;
            assert!(fraction >= last);
            last = fraction;
        }
        // 50 moves left at about 1 s each, not at the remembered 0.2 s.
        let left = tracker.snapshot(at(start, 50.)).left.unwrap();
        assert!((44.0..51.0).contains(&left.as_secs_f64()), "{left:?}");
        assert_eq!(tracker.finished.len(), 50);
        assert_eq!(tracker.finished[0].took, Duration::from_secs(1));
    }

    #[test]
    fn reports_speed_and_a_stalled_upload() {
        let start = Instant::now();
        let mut tracker = syncing(0, 2, 100_000_000, start);
        tracker.on(&started(Stage::Upload), start);
        for n in 1..=40u64 {
            let event = Event::Sending {
                path: "x",
                sent: n * 1_000_000,
                size: 100_000_000,
            };
            tracker.on(&event, at(start, n as f64 / 10.));
        }
        let now = tracker.snapshot(at(start, 4.));
        assert!((9e6..11e6).contains(&now.speed.unwrap()), "{:?}", now.speed);
        assert_eq!(now.sending, Some((40_000_000, 100_000_000)));
        let stalled = tracker.snapshot(at(start, 14.));
        assert_eq!(stalled.speed, None);
        assert_eq!(stalled.quiet, Duration::from_secs(10));
    }

    #[test]
    fn a_first_comparison_guesses_from_the_computer() {
        let start = Instant::now();
        let mut tracker = Tracker::new(Timings::default(), None, &request(), start);
        assert_eq!(tracker.snapshot(start).left, None);
        let read = Event::ReadComputer {
            files: 6000,
            folders: 400,
        };
        tracker.on(&read, at(start, 0.1));
        tracker.on(&started(Stage::Connect), at(start, 0.1));
        let left = tracker.snapshot(at(start, 0.1)).left.unwrap();
        assert!((4.0..5.5).contains(&left.as_secs_f64()), "{left:?}");

        // The phone turns out to hold more than expected.
        let listing = Event::ReadPhone {
            folder: "a",
            items: 7000,
            folders_left: 30,
        };
        tracker.on(&listing, at(start, 5.));
        let phone = &tracker.snapshot(at(start, 5.)).stages[2];
        assert_eq!((phone.done, phone.total), (7000, Some(7030)));
    }

    #[test]
    fn a_folder_is_only_estimated_once_its_time_is_known() {
        let start = Instant::now();
        let wait = Event::ReadPhone {
            folder: "Camera",
            items: 0,
            folders_left: 1,
        };
        let list = |timings: Timings| {
            let mut tracker = Tracker::empty(timings, None, None, start);
            tracker.listing = Some("Camera".into());
            tracker.add(Stage::ReadPhone, None, 0);
            tracker.on(&wait, start);
            tracker
        };
        let mut first = list(Timings::default());
        let now = first.snapshot(at(start, 2.));
        assert_eq!((now.left, now.fraction), (None, 0.));
        first.end(true, at(start, 4.));

        let mut second = list(first.timings.clone());
        let now = second.snapshot(at(start, 1.));
        assert_eq!(now.left, Some(Duration::from_secs(3)));
        assert_eq!(now.fraction, 0.25);
        assert_eq!(second.snapshot(at(start, 9.)).left, None);
    }

    #[test]
    fn stopping_keeps_what_was_done() {
        let start = Instant::now();
        let mut tracker = syncing(3, 3, 10, start);
        tracker.on(&started(Stage::Move), start);
        tracker.on(&Event::Moved { from: "a", to: "b" }, at(start, 1.));
        tracker.end(false, at(start, 2.));
        let end = tracker.snapshot(at(start, 60.));
        assert_eq!(end.elapsed, Duration::from_secs(2));
        let stage = end.current().unwrap();
        assert_eq!((stage.stage, stage.status), (Stage::Move, Status::Stopped));
        assert_eq!((stage.done, stage.total), (1, Some(3)));
        assert_eq!(end.stages.last().unwrap().status, Status::Waiting);
    }

    #[test]
    fn times_read_well() {
        let s = Duration::from_secs_f64;
        assert_eq!(took(s(5.23)), "5.2 s");
        assert_eq!(took(s(185.)), "3 min 5 s");
        assert_eq!(about(s(3.)), "a few seconds");
        assert_eq!(about(s(43.)), "about 45 s");
        assert_eq!(about(s(119.)), "about 2 min");
        assert_eq!(about(s(200.)), "about 3 min 15 s");
        assert_eq!(about(s(3660.)), "about 1 h 1 min");
    }
}
