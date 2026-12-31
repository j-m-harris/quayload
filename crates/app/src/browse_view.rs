//! The Browse tab: look around the phone, copy files and folders to this computer, and delete them.

mod delete;
mod tree;

use crate::activity::{self, capitalised};
use crate::files::Files;
use crate::rows::{Rows, add_finished, size};
use crate::settings::Settings;
use crate::view::Tone;
use crate::worker::{
    Job, PhoneChanged, PhoneInUse, Work, needs_phone, start_download, start_list, when_ready,
};
use anyhow::Result;
use delete::Review;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::tree::{TreeEvent, TreeState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quayload_sync::browse::{Downloaded, Listing, Request};
use quayload_sync::progress::{about, took};
use quayload_sync::remove::Choice;
use quayload_sync::session::Source;
use quayload_sync::storage::Names;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Where a deletion happened, and to what.
#[derive(Clone)]
struct Place {
    folder: String,
    choice: Choice,
}

enum Phase {
    Files,
    Listing {
        work: Work,
        path: String,
        /// Read to expand it in the tree, not to open it.
        for_tree: bool,
    },
    Downloading(Work),
    /// Finding out what a deletion would do.
    Surveying {
        work: Work,
        check_copies: bool,
    },
    /// Waiting for the person to approve a deletion.
    Reviewing(Review),
    Deleting {
        work: Work,
        brief: bool,
        from: Place,
    },
    /// A download or deletion ended. What it did stays on show.
    Ended(Work),
}

pub struct BrowseView {
    source: Source,
    phone: PhoneInUse,
    phase: Phase,
    /// The phone's storages, once it has answered. If there are several, every path starts with the name of one.
    storages: Option<Names>,
    /// The folder on show. Empty for the top of the phone.
    path: String,
    /// The folder last asked for. Differs from `path` until its list arrives.
    wanted: String,
    /// The wanted folder has to be read once the phone is free.
    pending: bool,
    tree: Entity<TreeState>,
    /// Folders open in the tree.
    expanded: HashSet<String>,
    /// Folders to read for the tree, once the phone is free.
    to_expand: Vec<String>,
    /// An entry to select once the wanted folder is on show.
    reveal: Option<String>,
    /// Every folder read since the app started. Shown at once on a return visit, then checked against the phone.
    remembered: HashMap<String, Listing>,
    /// `None` until a folder has been read.
    about: Option<SharedString>,
    files: Entity<TableState<Files>>,
    finished: Entity<TableState<Rows>>,
    target: Entity<InputState>,
    status: (Tone, SharedString),
    /// The Space tab sent the person here, so offer the way back.
    from_space: bool,
    /// Set while a disconnected phone is expected back.
    waiting: Option<Task<()>>,
    /// The download to carry on with, and the folder to read, once it is.
    interrupted: Option<Request>,
    missed: Option<String>,
    _subscriptions: [Subscription; 3],
}

/// Asks for the Space tab, where the person came from.
pub struct BackToSpace;

impl EventEmitter<PhoneChanged> for BrowseView {}
impl EventEmitter<BackToSpace> for BrowseView {}

impl BrowseView {
    pub fn new(
        source: Source,
        download_to: String,
        phone: PhoneInUse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.weak_entity();
        let files = cx.new(|cx| {
            TableState::new(Files::new(view, phone.clone()), window, cx)
                .multiple(true)
                .col_selectable(false)
                .col_movable(false)
        });
        let finished = cx.new(|cx| {
            TableState::new(Rows::new(), window, cx)
                .col_movable(false)
                .sortable(false)
        });
        let target = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(download_to)
                .placeholder("Folder on this computer")
        });
        let tree = cx.new(|cx| TreeState::new(cx));
        let subscriptions = [
            cx.subscribe(&tree, |this, _, event: &TreeEvent, cx| match event {
                TreeEvent::Expanded(path) => this.expand(path.to_string(), cx),
                TreeEvent::Collapsed(path) => {
                    this.expanded.remove(path.as_ref());
                }
            }),
            cx.subscribe(&files, |this, table, event: &TableEvent, cx| {
                if let TableEvent::DoubleClickedRow(row) = event {
                    let folder = table.read(cx).delegate().folder(*row);
                    if let Some(name) = folder {
                        this.open_inside(&name, cx);
                    }
                }
                cx.notify();
            }),
            cx.subscribe(&target, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.plan_deletion(cx);
                    cx.notify();
                }
            }),
        ];
        Self {
            source,
            phone,
            phase: Phase::Files,
            storages: None,
            path: String::new(),
            wanted: String::new(),
            pending: false,
            tree,
            expanded: HashSet::from([String::new()]),
            to_expand: Vec::new(),
            reveal: None,
            remembered: HashMap::new(),
            about: None,
            files,
            finished,
            target,
            status: (Tone::Plain, "".into()),
            from_space: false,
            waiting: None,
            interrupted: None,
            missed: None,
            _subscriptions: subscriptions,
        }
    }

    /// What the person is waiting for. Checking a remembered folder doesn't count.
    pub fn working(&self) -> Option<&Work> {
        match &self.phase {
            Phase::Listing { .. } if self.wanted == self.path && self.about.is_some() => None,
            Phase::Listing { work, .. }
            | Phase::Downloading(work)
            | Phase::Surveying { work, .. }
            | Phase::Deleting { work, .. } => Some(work),
            _ => None,
        }
    }

    pub fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        let (Phase::Downloading(work) | Phase::Deleting { work, .. }) = &self.phase else {
            return true;
        };
        work.stop();
        self.status = (
            Tone::Plain,
            "Stopping. Close the window again once it has stopped.".into(),
        );
        cx.notify();
        false
    }

    /// The tab was opened: read the folder, or check it for changes such as those a sync made.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        self.from_space = false;
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Files) {
            self.open(self.path.clone(), cx);
        }
    }

    /// Something else has to finish first. Reading a folder doesn't stop anyone from opening another.
    fn blocked(&self) -> bool {
        match self.phase {
            Phase::Listing { .. } => false,
            Phase::Reviewing(_) => true,
            _ => self.phone.get(),
        }
    }

    /// Open a folder, perhaps with one of its entries selected. Abandons a deletion that wasn't approved.
    pub fn show_entry(&mut self, folder: String, name: Option<String>, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Reviewing(_)) {
            self.phase = Phase::Files;
        }
        self.from_space = true;
        self.go(folder, name, cx);
    }

    fn open(&mut self, path: String, cx: &mut Context<Self>) {
        self.go(path, None, cx);
    }

    fn go(&mut self, path: String, reveal: Option<String>, cx: &mut Context<Self>) {
        if self.blocked() {
            return;
        }
        self.waiting = None;
        self.reveal = reveal;
        self.wanted = path;
        // The tree needs the folders on the way down, which a jump from the Space tab skips.
        self.to_expand = tree::above(&self.wanted);
        self.status = (Tone::Plain, "".into());
        if self.remembered.contains_key(&self.wanted) {
            self.show_wanted(cx);
        }
        // Otherwise the folder being read finishes first, and `listed` goes on to this one.
        match self.phase {
            Phase::Listing { .. } => self.pending = true,
            _ => self.read_wanted(cx),
        }
        self.show_tree(cx);
        cx.notify();
    }

    fn read_wanted(&mut self, cx: &mut Context<Self>) {
        self.pending = false;
        self.read(self.wanted.clone(), false, cx);
    }

    fn read(&mut self, path: String, for_tree: bool, cx: &mut Context<Self>) {
        let job = start_list(self.source.clone(), path.clone());
        self.phase = Phase::Listing {
            work: job.work.clone(),
            path,
            for_tree,
        };
        job.follow(&self.phone, cx, |_, _, _| {}, Self::listed);
    }

    /// Put the remembered list of the wanted folder on show. The same folder keeps its selection and position.
    fn show_wanted(&mut self, cx: &mut Context<Self>) {
        let Some(listing) = self.remembered.get(&self.wanted) else {
            return;
        };
        let same_folder = self.path == self.wanted && self.about.is_some();
        let storages = self.wanted.is_empty() && self.several();
        self.path = self.wanted.clone();
        if !same_folder {
            self.expanded.extend(tree::above(&self.path));
        }
        self.about = Some(format!("{}, {} free", listing.device, size(listing.free_space)).into());
        self.status = match listing.unreadable {
            0 => (Tone::Plain, "".into()),
            n => (
                Tone::Bad,
                format!("The phone couldn't describe {n} items in this folder.").into(),
            ),
        };
        self.files.update(cx, |table, cx| {
            if same_folder && table.delegate().shows(&listing.entries) {
                return;
            }
            let selected = match same_folder {
                true => table.delegate().names(&table.selected_rows(cx)),
                false => Vec::new(),
            };
            table.clear_selection(cx);
            table.delegate_mut().storages = storages;
            table.delegate_mut().show(listing.entries.clone());
            table.refresh(cx);
            if !selected.is_empty() {
                let rows = table.delegate().rows(&selected);
                table.set_selected_rows(rows, cx);
            }
            if !same_folder && table.delegate().len() > 0 {
                table.scroll_to_row(0, cx);
            }
            cx.notify();
        });
        self.files.update(cx, |table, cx| {
            let wanted = self.reveal.as_slice();
            if let Some(row) = table.delegate().rows(wanted).first().copied() {
                table.set_selected_rows([row], cx);
                table.scroll_to_row(row, cx);
                self.reveal = None;
            }
        });
    }

    fn listed(&mut self, work: &Work, listing: Result<Listing>, cx: &mut Context<Self>) {
        let Phase::Listing { path, for_tree, .. } =
            std::mem::replace(&mut self.phase, Phase::Files)
        else {
            return;
        };
        let storages = work.tracker().storages.clone();
        if storages.is_some() && storages != self.storages {
            let is_change = self.storages.is_some();
            self.storages = storages;
            if is_change && !work.stopping() {
                self.start_over(path, listing, cx);
                return;
            }
        }
        let is_wanted = path == self.wanted;
        let name = path.clone();
        let failure = match listing {
            Ok(listing) => {
                self.remembered.insert(path, listing);
                None
            }
            Err(e) => Some(e),
        };
        if work.stopping() {
            self.wanted = self.path.clone();
            self.pending = false;
            self.to_expand.clear();
            self.status = (Tone::Plain, "Stopped.".into());
        } else if !is_wanted && for_tree && !self.pending {
            if let Some(e) = failure {
                self.expanded.remove(&name);
                self.status = (Tone::Bad, format!("{e:#}").into());
            }
        } else if !is_wanted {
            self.read_wanted(cx);
        } else if let Some(e) = failure {
            let from_memory = self.wanted == self.path && self.about.is_some();
            self.wanted = self.path.clone();
            let mut problem = capitalised(&format!("{e:#}"));
            if from_memory {
                problem = format!("This list may be out of date. {problem}");
            }
            if needs_phone(&e) {
                problem += ". The folder is read again once it's ready.";
                self.missed = Some(name);
                self.wait_for_phone(cx, |this, cx| {
                    let path = this.missed.take().unwrap_or_default();
                    this.open(path, cx);
                });
            }
            self.status = (Tone::Bad, problem.into());
        } else {
            self.show_wanted(cx);
        }
        self.expand_next(cx);
        self.show_tree(cx);
    }

    /// A card was put in or taken out. That changes every path, so forget them all. Go back to the top, unless the
    /// wanted folder was found regardless.
    fn start_over(&mut self, path: String, listing: Result<Listing>, cx: &mut Context<Self>) {
        self.remembered.clear();
        self.expanded = HashSet::from([String::new()]);
        self.to_expand.clear();
        match listing {
            Ok(listing) if path == self.wanted => {
                self.to_expand = tree::above(&path);
                self.show_nothing(path.clone(), cx);
                self.remembered.insert(path, listing);
                self.pending = false;
                self.show_wanted(cx);
                self.expand_next(cx);
            }
            _ => {
                self.reveal = None;
                self.show_nothing(String::new(), cx);
                self.read_wanted(cx);
            }
        }
        self.show_tree(cx);
    }

    /// Go to a folder that is about to be read.
    fn show_nothing(&mut self, path: String, cx: &mut Context<Self>) {
        self.path = path;
        self.wanted = self.path.clone();
        self.about = None;
        self.files.update(cx, |table, cx| {
            table.clear_selection(cx);
            table.delegate_mut().show(Vec::new());
            table.refresh(cx);
        });
    }

    fn several(&self) -> bool {
        let storages = self.storages.as_ref();
        storages.is_some_and(|storages| !storages.all.is_empty())
    }

    /// The top of the phone or of one of its storages, so not something to download or delete.
    fn is_top(&self, path: &str) -> bool {
        is_top(path, self.several())
    }

    /// The rows on show are storages, which can only be opened.
    fn only_opens(&self) -> bool {
        self.path.is_empty() && self.several()
    }

    /// Says so while a remembered list is being checked.
    fn checking(&self) -> Option<SharedString> {
        let Phase::Listing {
            work,
            path,
            for_tree,
        } = &self.phase
        else {
            return None;
        };
        if *for_tree {
            return Some(format!("Reading {path}").into());
        }
        let left = work.tracker().snapshot(Instant::now()).left;
        Some(match left {
            Some(left) if *path == self.path => {
                format!("Checking the phone for changes, {} left", about(left)).into()
            }
            _ => "Checking the phone for changes".into(),
        })
    }

    fn choose_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match chosen {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            let path = path.display().to_string();
                            this.target
                                .update(cx, |field, cx| field.set_value(path, window, cx));
                            this.plan_deletion(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        let problem = format!("Couldn't open the folder picker: {e}");
                        this.status = (Tone::Bad, problem.into());
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn target(&self, cx: &App) -> String {
        self.target.read(cx).value().trim().to_owned()
    }

    pub fn download_selected(&mut self, cx: &mut Context<Self>) {
        self.download(self.path.clone(), self.selected(cx), cx);
    }

    /// Copy these entries of `folder`. Asks for somewhere to put them if nothing is chosen yet.
    fn download(&mut self, folder: String, names: Vec<String>, cx: &mut Context<Self>) {
        let target = self.target(cx);
        if self.phone.get() || names.is_empty() {
            return;
        }
        if target.is_empty() {
            self.status = (
                Tone::Bad,
                "Choose a folder to copy to, then download again.".into(),
            );
            cx.notify();
            return;
        }
        let saved = Settings::update(|settings| settings.download_to = target.clone());
        let request = Request {
            source: self.source.clone(),
            folder,
            names,
            target: PathBuf::from(target),
        };
        let status = match saved {
            Ok(()) => (Tone::Plain, "Keep the phone connected and unlocked.".into()),
            Err(e) => (
                Tone::Plain,
                format!("The settings couldn't be saved: {e}").into(),
            ),
        };
        self.start_download(request, status, cx);
    }

    fn start_download(
        &mut self,
        request: Request,
        status: (Tone, SharedString),
        cx: &mut Context<Self>,
    ) {
        self.waiting = None;
        self.status = status;
        self.interrupted = Some(request.clone());
        let job: Job<Downloaded> = start_download(request);
        self.finished.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.rows.clear();
            delegate.empty = "Each file is listed here once it's copied.".into();
            table.refresh(cx);
        });
        self.phase = Phase::Downloading(job.work.clone());
        job.follow(
            &self.phone,
            cx,
            |this, work, cx| add_finished(&this.finished, work, cx),
            Self::downloaded,
        );
        cx.notify();
    }

    fn downloaded(&mut self, work: &Work, result: Result<Downloaded>, cx: &mut Context<Self>) {
        let now = work.tracker().snapshot(Instant::now());
        let time = took(now.elapsed);
        let done = activity::summary(&now);
        self.status = match result {
            Ok(outcome) => {
                let mut text = match outcome.files {
                    0 => "Nothing new to copy".to_owned(),
                    n => format!(
                        "Copied {} ({}) in {time}",
                        activity::files(n),
                        size(outcome.bytes)
                    ),
                };
                if outcome.already_here > 0 {
                    text += &format!(". {} already here", activity::files(outcome.already_here));
                }
                if outcome.not_copied > 0 {
                    text += &format!(". {} not copied: see the list", outcome.not_copied);
                }
                let tone = match outcome.not_copied {
                    0 => Tone::Good,
                    _ => Tone::Bad,
                };
                (tone, format!("{text}.").into())
            }
            Err(_) if work.stopping() => (
                Tone::Plain,
                format!("Stopped after {time}: {done}. Download again to get the rest.").into(),
            ),
            Err(e) if needs_phone(&e) => {
                self.wait_for_phone(cx, |this, cx| {
                    if let Some(request) = this.interrupted.take() {
                        let status = "The phone is back. Copying what is left.".into();
                        this.start_download(request, (Tone::Plain, status), cx);
                    }
                });
                let text = format!(
                    "{} after {time}: {done}. Reconnect and unlock it to get the rest.",
                    capitalised(&e.to_string())
                );
                (Tone::Bad, text.into())
            }
            Err(e) => (
                Tone::Bad,
                format!("The download failed after {time}: {done}. {e:#}").into(),
            ),
        };
        self.show_all_finished(work, "No files were copied.", cx);
        self.phase = Phase::Ended(work.clone());
    }

    fn wait_for_phone(&mut self, cx: &mut Context<Self>, back: fn(&mut Self, &mut Context<Self>)) {
        self.waiting = Some(when_ready(&self.source, &self.phone, cx, back));
    }

    fn show_all_finished(&mut self, work: &Work, empty: &'static str, cx: &mut Context<Self>) {
        add_finished(&self.finished, work, cx);
        self.finished.update(cx, |table, cx| {
            // What went wrong shouldn't be buried under what went right.
            table.delegate_mut().rows.sort_by_key(|row| !row.problem);
            table.delegate_mut().empty = empty.into();
            table.refresh(cx);
        });
    }

    fn selected(&self, cx: &App) -> Vec<String> {
        let table = self.files.read(cx);
        table.delegate().names(&table.selected_rows(cx))
    }

    /// A menu acts on the whole selection if it was opened on part of it.
    pub fn select_for_menu(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.selected(cx).iter().any(|selected| selected == name) {
            return;
        }
        self.files.update(cx, |table, cx| {
            let rows = table.delegate().rows(&[name.to_owned()]);
            table.set_selected_rows(rows, cx);
        });
    }

    pub fn open_inside(&mut self, name: &str, cx: &mut Context<Self>) {
        self.open(inside(&self.path, name), cx);
    }

    pub fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.files.read(cx);
        let (folders, ..) = table.delegate().totals(&table.selected_rows(cx));
        let names = self.selected(cx);
        match folders {
            _ if names.is_empty() => {}
            0 => self.confirm_files(&names, window, cx),
            // What is inside a folder isn't on show, so it needs a report.
            _ => self.ask_to_delete(self.path.clone(), Choice::Named(names), true, cx),
        }
    }

    /// Something was deleted, so what is remembered of it and of its folder is wrong.
    fn forget(&mut self, Place { folder, choice }: &Place, cx: &mut Context<Self>) {
        let affected = |path: &str| {
            path == folder
                || match choice {
                    Choice::Contents { .. } => is_inside(path, folder),
                    Choice::Named(names) => names.iter().any(|name| {
                        let gone = inside(folder, name);
                        path == gone || is_inside(path, &gone)
                    }),
                }
        };
        self.remembered.retain(|path, _| !affected(path));
        self.show_tree(cx);
        if !affected(&self.path) {
            return;
        }
        // The folder on show may be gone. This one isn't.
        self.show_nothing(folder.clone(), cx);
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(work) = self.working() {
            work.stop();
            self.status = (
                Tone::Plain,
                "Stopping once the phone finishes the current step.".into(),
            );
            cx.notify();
        }
    }

    /// The path as buttons, one for each folder.
    fn render_path(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let blocked = self.blocked();
        let checking = matches!(self.phase, Phase::Listing { .. });
        let browsing = matches!(self.phase, Phase::Files);
        let mut folders = vec![("Phone".to_owned(), String::new())];
        for (end, _) in self
            .path
            .match_indices('/')
            .chain((!self.path.is_empty()).then_some((self.path.len(), "")))
        {
            let path = &self.path[..end];
            let name = path.rsplit('/').next().unwrap_or(path);
            folders.push((name.to_owned(), path.to_owned()));
        }
        let parent = self.path.rsplit_once('/').map_or("", |(parent, _)| parent);
        let parent = parent.to_owned();
        let crumbs = folders.into_iter().enumerate().map(|(n, (name, path))| {
            div()
                .h_flex()
                .flex_none()
                .when(n > 0, |crumb| {
                    crumb.child(div().text_color(cx.theme().muted_foreground).child("/"))
                })
                .child(
                    Button::new(("crumb", n))
                        .ghost()
                        .label(name)
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, _, cx| this.open(path.clone(), cx))),
                )
        });
        let crumbs: Vec<_> = crumbs.collect();
        div()
            .h_flex()
            .gap_2()
            .px_4()
            .py_3()
            .when(self.from_space, |bar| {
                bar.child(
                    Button::new("back-to-space")
                        .outline()
                        .icon(IconName::ArrowLeft)
                        .label("Back to Space")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(BackToSpace))),
                )
            })
            .child(
                Button::new("up")
                    .outline()
                    .icon(IconName::ArrowUp)
                    .label("Up")
                    .disabled(blocked || self.path.is_empty())
                    .on_click(cx.listener(move |this, _, _, cx| this.open(parent.clone(), cx))),
            )
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .children(crumbs),
            )
            .child(
                Button::new("empty-folder")
                    .outline()
                    .label("Empty this folder...")
                    .disabled(self.phone.get() || !browsing || self.is_top(&self.path))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ask_to_delete(
                            this.path.clone(),
                            Choice::Contents { all: false },
                            true,
                            cx,
                        )
                    })),
            )
            .child(
                Button::new("refresh")
                    .outline()
                    .label("Refresh")
                    .disabled(blocked || checking)
                    .on_click(cx.listener(|this, _, _, cx| this.open(this.path.clone(), cx))),
            )
    }

    /// What the phone is doing, once it takes long enough to read.
    fn render_progress(&self, cx: &mut Context<Self>) -> Option<Div> {
        let work = self.working()?;
        let now = work.tracker().snapshot(Instant::now());
        // Most folders are quicker than this. The list would jump each time.
        if self.lists_files() && now.elapsed < Duration::from_millis(400) {
            return None;
        }
        // The phone finishes one folder before it starts another.
        let note = match &self.phase {
            Phase::Listing { path, .. } if *path != self.wanted => {
                format!("{} is next.", self.wanted).into()
            }
            Phase::Listing { .. } if self.status.1.is_empty() => {
                "Nothing on the phone is being changed.".into()
            }
            _ => self.status.1.clone(),
        };
        let stop = cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx));
        Some(
            div()
                .px_4()
                .pb_3()
                .child(activity::progress(&now, work, &note, stop, cx)),
        )
    }

    /// The phone's files are on show.
    fn lists_files(&self) -> bool {
        match self.phase {
            Phase::Files | Phase::Listing { .. } | Phase::Surveying { .. } => true,
            Phase::Deleting { brief, .. } => brief,
            Phase::Downloading(_) | Phase::Reviewing(_) | Phase::Ended(_) => false,
        }
    }

    /// How a download or deletion ended.
    fn render_ended(&self, cx: &mut Context<Self>) -> Div {
        let (tone, status) = &self.status;
        let bar = activity::banner(*tone, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_medium()
                    .text_color(tone.color(cx))
                    .child(status.clone()),
            )
            .child(
                Button::new("back")
                    .primary()
                    .label("Back to the phone's files")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.waiting = None;
                        this.phase = Phase::Files;
                        this.status = (Tone::Plain, "".into());
                        // A deletion leaves the folder to be read again.
                        this.refresh(cx);
                        cx.notify();
                    })),
            );
        div().px_4().pb_3().child(bar)
    }

    /// What is selected, and how to delete it.
    fn render_selection(&self, cx: &mut Context<Self>) -> Div {
        let (tone, status) = &self.status;
        let table = self.files.read(cx);
        let rows = table.selected_rows(cx);
        let (folders, files, bytes) = table.delegate().totals(&rows);
        let chosen = if let Phase::Deleting { .. } = self.phase {
            "Deleting...".into()
        } else if self.phone.get()
            && !matches!(self.phase, Phase::Listing { .. } | Phase::Surveying { .. })
        {
            "The phone is busy in another tab. Browsing continues when that ends.".into()
        } else if !status.is_empty() && (rows.is_empty() || *tone == Tone::Bad) {
            status.clone()
        } else if rows.is_empty() {
            "Ctrl or Shift selects several. Double-click opens a folder. Right-click for more."
                .into()
        } else {
            let mut parts = Vec::new();
            if folders > 0 {
                let s = if folders == 1 { "" } else { "s" };
                parts.push(format!("{folders} folder{s}"));
            }
            if files > 0 {
                parts.push(format!("{} ({})", activity::files(files), size(bytes)));
            }
            format!("Selected {}.", parts.join(" and ")).into()
        };
        let browsing = matches!(self.phase, Phase::Files);
        let usable = !rows.is_empty() && !self.only_opens();
        div().px_4().pb_3().child(
            div()
                .h_flex()
                .gap_4()
                .child(
                    match tone {
                        Tone::Bad => activity::banner(Tone::Bad, cx),
                        _ => div(),
                    }
                    .flex_1()
                    .min_w_0()
                    .font_medium()
                    .text_color(tone.color(cx))
                    .child(chosen),
                )
                .children(self.checking().or(self.about.clone()).map(|about| {
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(about)
                }))
                .child(
                    Button::new("delete-selected")
                        .outline()
                        .label("Delete selected...")
                        .disabled(self.phone.get() || !browsing || !usable)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.delete_selected(window, cx)),
                        ),
                ),
        )
    }

    /// Where to copy the selection. This stays on show during progress: replacing it would lose what someone is typing.
    fn render_target(&self, cx: &mut Context<Self>) -> Div {
        let any = !self.files.read(cx).selected_rows(cx).is_empty();
        let ready = !self.phone.get() && any && !self.only_opens() && !self.target(cx).is_empty();
        div().px_4().pb_3().child(
            div()
                .h_flex()
                .gap_3()
                .child(div().flex_none().text_sm().child("Copy to"))
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&self.target).aria_label("Folder to copy to")),
                )
                .child(
                    Button::new("browse-target")
                        .outline()
                        .label("Browse...")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.choose_target(window, cx)),
                        ),
                )
                .child(
                    Button::new("download")
                        .label("Download selected")
                        .disabled(!ready)
                        .when(ready, |button| button.primary())
                        .on_click(cx.listener(|this, _, _, cx| this.download_selected(cx))),
                ),
        )
    }
}

impl Render for BrowseView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let area = div().flex_1().min_h_0().px_4().pb_4();
        div()
            .v_flex()
            .size_full()
            .child(self.render_path(cx))
            // They take turns, so the list below moves less.
            .map(|view| match self.render_progress(cx) {
                Some(progress) => view.child(progress),
                None if self.lists_files() => view.child(self.render_selection(cx)),
                None => view,
            })
            .when(self.lists_files(), |view| {
                view.child(self.render_target(cx))
            })
            .when(matches!(self.phase, Phase::Ended(_)), |view| {
                view.child(self.render_ended(cx))
            })
            .child(match &self.phase {
                Phase::Reviewing(review) => area.child(self.render_review(review, cx)),
                Phase::Downloading(work)
                | Phase::Deleting {
                    work, brief: false, ..
                }
                | Phase::Ended(work) => {
                    let now = work.tracker().snapshot(Instant::now());
                    area.v_flex()
                        .gap_4()
                        .child(activity::stages(&now, cx))
                        .child(div().flex_1().min_h_0().child(
                            DataTable::new(&self.finished).accessibility_label("Finished files"),
                        ))
                }
                _ => area.child(
                    h_resizable("browse-panes")
                        .child(
                            resizable_panel()
                                .size(px(250.))
                                .size_range(px(140.)..px(500.))
                                .child(self.render_tree(cx)),
                        )
                        .child(resizable_panel().child(
                            DataTable::new(&self.files).accessibility_label("Files on the phone"),
                        )),
                ),
            })
    }
}

fn inside(folder: &str, name: &str) -> String {
    match folder {
        "" => name.to_owned(),
        folder => format!("{folder}/{name}"),
    }
}

/// `several` is whether the first part of a path names a storage.
fn is_top(path: &str, several: bool) -> bool {
    path.is_empty() || (several && !path.contains('/'))
}

/// Everything is inside the top, which has an empty path.
fn is_inside(path: &str, folder: &str) -> bool {
    let rest = path.strip_prefix(folder);
    rest.is_some_and(|rest| !path.is_empty() && (folder.is_empty() || rest.starts_with('/')))
}
