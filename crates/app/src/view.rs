//! The Sync tab.

use crate::activity::{self, capitalised, files};
use crate::rows::{Kind, Rows, add_finished, rows, size};
use crate::settings::Settings;
use crate::worker::{
    PhoneChanged, PhoneInUse, Work, needs_phone, start_compare, start_sync, when_ready,
};
use anyhow::Result;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quayload_sync::plan::Options;
use quayload_sync::progress::{Snapshot, Tracker, about, took};
use quayload_sync::session::{Comparison, Request, Source};
use quayload_sync::storage::Names;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

enum Phase {
    /// Nothing compared, or the settings changed since.
    Idle,
    Comparing(Work),
    Ready(Arc<Comparison>),
    /// Waiting for the person to approve the comparison.
    Confirming(Arc<Comparison>),
    Syncing(Work),
    /// A sync ended, or a comparison failed. Its stages and finished actions stay on show.
    Ended(Work),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Plain,
    Good,
    Bad,
}

impl Tone {
    pub fn color(self, cx: &App) -> Hsla {
        match self {
            Tone::Plain => cx.theme().foreground,
            Tone::Good => cx.theme().success,
            Tone::Bad => cx.theme().danger,
        }
    }
}

pub struct SyncView {
    source: Source,
    phone: PhoneInUse,
    local: Entity<InputState>,
    phone_folder: Entity<InputState>,
    /// The storage to sync to. `None` is the phone's own.
    storage: Option<String>,
    /// What the phone last offered.
    storages: Names,
    skip: Entity<InputState>,
    trust_size: bool,
    delete: bool,
    phase: Phase,
    kind: Kind,
    table: Entity<TableState<Rows>>,
    status: (Tone, SharedString),
    /// How long the comparison on show would take to sync.
    estimate: Option<Duration>,
    /// Set while a disconnected phone is expected back.
    waiting: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PhoneChanged> for SyncView {}

impl SyncView {
    pub fn new(
        source: Source,
        settings: Settings,
        phone: PhoneInUse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(placeholder)
            })
        };
        let local = input(settings.local, "Folder on this computer", cx);
        let phone_folder = input(
            settings.phone_folder,
            "Folder on the phone, such as Music",
            cx,
        );
        let skip = input(settings.skip, "None. For example: nfo, sfv, sh", cx);
        let subscriptions = [&local, &phone_folder, &skip]
            .map(|field| {
                cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.settings_changed(cx);
                    }
                })
            })
            .into();
        let table = cx.new(|cx| {
            TableState::new(Rows::new(), window, cx)
                .col_movable(false)
                .sortable(false)
        });

        Self {
            source,
            phone,
            local,
            phone_folder,
            storage: settings.phone_storage,
            storages: Names::default(),
            skip,
            trust_size: settings.trust_size,
            delete: false,
            phase: Phase::Idle,
            kind: Kind::Move,
            table,
            status: (
                Tone::Plain,
                "Comparing changes nothing on the phone.".into(),
            ),
            estimate: None,
            waiting: None,
            _subscriptions: subscriptions,
        }
    }

    /// Closing mid-sync would cut off a transfer, so stop it first.
    pub fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        let Phase::Syncing(work) = &self.phase else {
            return true;
        };
        work.stop();
        self.status = (
            Tone::Plain,
            "Stopping the sync. Close the window again once it has stopped.".into(),
        );
        cx.notify();
        false
    }

    pub fn working(&self) -> Option<&Work> {
        match &self.phase {
            Phase::Comparing(work) | Phase::Syncing(work) => Some(work),
            _ => None,
        }
    }

    fn busy(&self) -> bool {
        self.working().is_some()
    }

    fn comparison(&self) -> Option<&Arc<Comparison>> {
        match &self.phase {
            Phase::Ready(comparison) | Phase::Confirming(comparison) => Some(comparison),
            _ => None,
        }
    }

    /// An old comparison must not be applied under new settings.
    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        if self.comparison().is_some() {
            self.phase = Phase::Idle;
            self.status = (Tone::Plain, "The settings changed. Compare again.".into());
            self.show_rows(cx);
        }
        cx.notify();
    }

    fn show_rows(&mut self, cx: &mut Context<Self>) {
        let found = self.comparison().map(|c| rows(c, self.kind));
        let empty = match (&found, &self.phase) {
            (Some(_), _) => "Nothing in this list.",
            (None, Phase::Syncing(_)) => "Each action is listed here once it's done.",
            (None, Phase::Ended(_)) => "Nothing on the phone was changed.",
            (None, _) => "Compare the folders to see what a sync would do.",
        };
        self.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.rows = found.unwrap_or_default();
            delegate.empty = empty.into();
            if !table.delegate().rows.is_empty() {
                table.scroll_to_row(0, cx);
            }
            table.refresh(cx);
            cx.notify();
        });
    }

    fn select(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.show_rows(cx);
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        let path = path.display().to_string();
                        this.local
                            .update(cx, |field, cx| field.set_value(path, window, cx));
                        this.settings_changed(cx);
                    }
                }
                Ok(Err(e)) => {
                    this.status = (
                        Tone::Bad,
                        format!("Couldn't open the folder picker: {e}").into(),
                    );
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let (local, phone_folder) = (text(&self.local), text(&self.phone_folder));
        let skip = text(&self.skip);
        if self.phone.get() {
            return;
        }
        if local.is_empty() {
            self.status = (Tone::Bad, "Choose a folder on this computer first.".into());
            cx.notify();
            return;
        }
        let request = Request {
            source: self.source.clone(),
            local: PathBuf::from(&local),
            storage: self.storage.clone(),
            phone_folder: phone_folder.clone(),
            options: Options {
                delete: self.delete,
                trust_size: self.trust_size,
                skip: skip
                    .split([',', ' '])
                    .map(|e| e.trim_start_matches('.').to_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect(),
            },
        };
        let saved = Settings::update(|settings| {
            settings.local = local;
            settings.phone_folder = phone_folder;
            settings.phone_storage = self.storage.clone();
            settings.trust_size = self.trust_size;
            settings.skip = skip;
        });
        self.status = match saved {
            Ok(()) => (
                Tone::Plain,
                "Comparing. Nothing on the phone is being changed.".into(),
            ),
            Err(e) => (
                Tone::Bad,
                format!("Comparing. The settings couldn't be saved: {e}").into(),
            ),
        };
        self.waiting = None;
        let job = start_compare(request);
        self.phase = Phase::Comparing(job.work.clone());
        self.show_rows(cx);
        job.follow(&self.phone, cx, |_, _, _| {}, Self::compared);
        cx.notify();
    }

    fn review(&mut self, cx: &mut Context<Self>) {
        let Phase::Ready(comparison) = &self.phase else {
            return;
        };
        let plan = &comparison.plan;
        // Put what can't be undone in front of the person before they approve it.
        let first = if !plan.deletions.is_empty() {
            Some(Kind::Delete)
        } else if !plan.replacements.is_empty() {
            Some(Kind::Overwrite)
        } else {
            None
        };
        self.phase = Phase::Confirming(comparison.clone());
        if let Some(kind) = first {
            self.select(kind, cx);
        }
        cx.notify();
    }

    fn cancel_review(&mut self, cx: &mut Context<Self>) {
        if let Phase::Confirming(comparison) = &self.phase {
            self.phase = Phase::Ready(comparison.clone());
            cx.notify();
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let Phase::Confirming(comparison) = &self.phase else {
            return;
        };
        let comparison = comparison.clone();
        if self.phone.get() {
            return;
        }
        let job = start_sync(comparison);
        self.phase = Phase::Syncing(job.work.clone());
        self.status = (Tone::Plain, "Keep the phone connected and unlocked.".into());
        self.show_rows(cx);
        job.follow(
            &self.phone,
            cx,
            |this, work, cx| add_finished(&this.table, work, cx),
            Self::synced,
        );
        cx.notify();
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

    /// Compare again once the phone is back. That changes nothing on it.
    fn wait_for_phone(&mut self, cx: &mut Context<Self>) {
        self.waiting = Some(when_ready(&self.source, &self.phone, cx, Self::compare));
    }

    fn compared(&mut self, work: &Work, result: Result<Comparison>, cx: &mut Context<Self>) {
        let time = took(work.tracker().snapshot(Instant::now()).elapsed);
        // Even a failed comparison can say what there is to choose from.
        if let Some(storages) = work.tracker().storages.clone() {
            self.storages = storages;
        }
        let comparison = match result {
            Ok(comparison) => comparison,
            Err(_) if work.stopping() => {
                self.status = (Tone::Plain, "The comparison was stopped.".into());
                self.phase = Phase::Idle;
                self.show_rows(cx);
                return;
            }
            Err(e) => {
                let mut text = capitalised(&format!("{e:#}"));
                if needs_phone(&e) {
                    text += ". The comparison starts again once it's ready.";
                    self.wait_for_phone(cx);
                }
                self.status = (Tone::Bad, text.into());
                self.phase = Phase::Ended(work.clone());
                self.show_rows(cx);
                return;
            }
        };
        let plan = &comparison.plan;
        self.status = if !comparison.fits() {
            (
                Tone::Bad,
                "The phone doesn't have enough free space for this sync.".into(),
            )
        } else if plan.is_empty() {
            (
                Tone::Good,
                format!("The phone is up to date. Compared in {time}.").into(),
            )
        } else {
            (
                Tone::Plain,
                format!("Compared in {time}. Nothing has been changed yet.").into(),
            )
        };
        let start = Instant::now();
        self.estimate = Tracker::sync(&comparison, start)
            .snapshot(start)
            .left
            .filter(|_| comparison.fits() && !plan.is_empty());
        self.phase = Phase::Ready(Arc::new(comparison));
        let first = Kind::ALL.into_iter().find(|kind| self.count(*kind) > 0);
        self.select(first.unwrap_or(Kind::Move), cx);
    }

    fn synced(&mut self, work: &Work, result: Result<()>, cx: &mut Context<Self>) {
        let now = work.tracker().snapshot(Instant::now());
        let time = took(now.elapsed);
        let done = activity::summary(&now);
        self.status = match result {
            Ok(()) => (
                Tone::Good,
                format!("Sync finished in {time}: {done}.").into(),
            ),
            Err(_) if work.stopping() => (
                Tone::Plain,
                format!(
                    "Stopped after {time}: {done}. Compare again to continue where it left off."
                )
                .into(),
            ),
            Err(e) if needs_phone(&e) => {
                self.wait_for_phone(cx);
                let text = format!(
                    "{} after {time}: {done}. Reconnect and unlock it. The app then compares again, to show what is left.",
                    capitalised(&e.to_string())
                );
                (Tone::Bad, text.into())
            }
            Err(e) => (
                Tone::Bad,
                format!("The sync failed after {time}: {done}. {e:#}").into(),
            ),
        };
        add_finished(&self.table, work, cx);
        self.phase = Phase::Ended(work.clone());
        if !work.tracker().finished.is_empty() {
            cx.emit(PhoneChanged::Synced);
        }
    }

    fn count(&self, kind: Kind) -> usize {
        let Some(comparison) = self.comparison() else {
            return 0;
        };
        let plan = &comparison.plan;
        match kind {
            Kind::Move => plan.moves.len(),
            Kind::Upload => plan.uploads.len(),
            Kind::Overwrite => plan.replacements.len(),
            Kind::Delete => plan.deletions.len() + plan.leftovers.len(),
            Kind::OnlyOnPhone => plan.only_on_phone.len(),
            Kind::Skipped => plan.skipped.len() + comparison.hidden.len(),
            Kind::Problem => plan.problems.len(),
        }
    }

    fn choose_storage(&mut self, storage: Option<String>, cx: &mut Context<Self>) {
        if self.storage != storage {
            self.storage = storage;
            self.settings_changed(cx);
        }
    }

    /// What to call each storage that can be chosen, and what choosing it sets. Empty if there is no choice to make.
    fn storage_choices(&self) -> Vec<(String, Option<String>)> {
        let Names { all, main } = &self.storages;
        let mut choices: Vec<_> = all
            .iter()
            .map(|name| {
                let is_main = main.as_ref() == Some(name);
                (name.clone(), (!is_main).then(|| name.clone()))
            })
            .collect();
        if let Some(chosen) = &self.storage {
            if choices.is_empty() {
                choices.push(("Phone's own storage".into(), None));
            }
            // Chosen before, but not there now. It stays chosen until the person says otherwise.
            if !choices.iter().any(|(_, sets)| *sets == self.storage) {
                choices.push((chosen.clone(), self.storage.clone()));
            }
        }
        choices
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy();
        let choices = self.storage_choices().into_iter().enumerate();
        let choices: Vec<_> = choices
            .map(|(n, (name, sets))| {
                Button::new(("storage", n))
                    .outline()
                    .label(name)
                    .selected(self.storage == sets)
                    .disabled(busy)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.choose_storage(sets.clone(), cx)),
                    )
            })
            .collect();
        let field = |label: &'static str, control: AnyElement| {
            div()
                .h_flex()
                .gap_3()
                .child(div().w(px(110.)).flex_none().text_sm().child(label))
                .child(div().flex_1().child(control))
        };
        div()
            .v_flex()
            .gap_3()
            .p_4()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                field(
                    "Computer",
                    Input::new(&self.local)
                        .disabled(busy)
                        .aria_label("Computer folder")
                        .into_any_element(),
                )
                .child(
                    Button::new("browse")
                        .outline()
                        .label("Browse...")
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                ),
            )
            .child(field(
                "Phone",
                Input::new(&self.phone_folder)
                    .disabled(busy)
                    .aria_label("Phone folder")
                    .into_any_element(),
            ))
            .when(!choices.is_empty(), |settings| {
                settings.child(field(
                    "Phone storage",
                    div().h_flex().gap_2().children(choices).into_any_element(),
                ))
            })
            .child(field(
                "Skip file types",
                Input::new(&self.skip)
                    .disabled(busy)
                    .aria_label("File types to skip")
                    .into_any_element(),
            ))
            .child(
                div()
                    .h_flex()
                    .gap_6()
                    .child(
                        Checkbox::new("trust-size")
                            .label("Accept files with the same size but a different date")
                            .checked(self.trust_size)
                            .disabled(busy)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.trust_size = *checked;
                                this.settings_changed(cx);
                            })),
                    )
                    .child(
                        Checkbox::new("delete")
                            .label("Delete files that are only on the phone")
                            .checked(self.delete)
                            .disabled(busy)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.delete = *checked;
                                this.settings_changed(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("compare")
                            .label("Compare")
                            .loading(matches!(self.phase, Phase::Comparing(_)))
                            .disabled(self.phone.get())
                            .when(self.comparison().is_none(), |button| button.primary())
                            .on_click(cx.listener(|this, _, _, cx| this.compare(cx))),
                    ),
            )
    }

    fn render_lists(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let compared = self.comparison().is_some();
        let selected = Kind::ALL
            .iter()
            .position(|kind| *kind == self.kind)
            .unwrap_or(0);
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .p_4()
            .child(
                TabBar::new("kinds")
                    .underline()
                    .selected_index(selected)
                    .children(Kind::ALL.map(|kind| {
                        let title = kind.title();
                        let label = if compared {
                            format!("{title} {}", self.count(kind))
                        } else {
                            title.into()
                        };
                        Tab::new().label(label)
                    }))
                    .on_click(
                        cx.listener(|this, index: &usize, _, cx| {
                            this.select(Kind::ALL[*index], cx)
                        }),
                    ),
            )
            .when(compared, |lists| {
                lists.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(self.kind.explanation()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(DataTable::new(&self.table).accessibility_label("Files")),
            )
    }

    /// Stages, then what has been done. Takes the place of the lists while working.
    fn render_activity(&self, now: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let comparing = matches!(self.phase, Phase::Comparing(_));
        div()
            .v_flex()
            .flex_1()
            .min_h_0()
            .gap_4()
            .p_4()
            .child(activity::stages(now, cx))
            .when(!comparing, |activity| {
                activity.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(DataTable::new(&self.table).accessibility_label("Finished actions")),
                )
            })
    }

    fn render_summary(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (tone, status) = &self.status;
        let color = tone.color(cx);
        let by_size = self.comparison().map_or(0, |c| c.plan.would_match_by_size);
        let hint = (by_size > 0).then(|| {
            let are = if by_size == 1 { "is" } else { "are" };
            format!(
                "{} {are} on the phone with the same size but a different date. Tick the first box to keep them.",
                files(by_size)
            )
        });
        let estimate = self
            .comparison()
            .and(self.estimate)
            .map(|time| format!("Syncing should take {}.", about(time)));
        let busy = self
            .phone
            .get()
            .then_some("The phone is busy in another tab.");
        let details = self.comparison().map(|c| {
            let by_size = match c.plan.matched_by_size_only {
                0 => String::new(),
                n => format!(" ({n} by size only)"),
            };
            format!(
                "{}: {} of {} files match or only need moving{by_size}. {} to send, {} free.",
                c.device,
                c.plan.matched.len(),
                c.local_files,
                size(c.plan.upload_bytes()),
                size(c.free_space),
            )
        });
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .id("status")
                    .font_medium()
                    .text_color(color)
                    .child(status.clone()),
            )
            .children(busy.map(|busy| div().text_sm().child(busy)))
            .children(hint.map(|hint| div().text_sm().child(hint)))
            .children(estimate.map(|estimate| div().text_sm().child(estimate)))
            .children(details.map(|d| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(d)
            }))
    }

    fn render_actions(&self, now: Option<&Snapshot>, cx: &mut Context<Self>) -> impl IntoElement {
        let area = div().px_4().pt_4();
        match &self.phase {
            Phase::Confirming(comparison) => {
                let plan = &comparison.plan;
                let (moves, uploads) = (plan.moves.len(), plan.uploads.len());
                let (overwrites, deletes) = (plan.replacements.len(), plan.deletions.len());
                let time = self.estimate.map_or(String::new(), |time| {
                    format!(" This should take {}.", about(time))
                });
                let question = if plan.is_irreversible() {
                    format!(
                        "{} will be overwritten and {} deleted on the phone. \
                         This can't be undone. The lists below name every file.",
                        files(overwrites),
                        files(deletes)
                    )
                } else {
                    "No files will be overwritten or deleted.".into()
                };
                let start = Button::new("start")
                    .disabled(self.phone.get())
                    .on_click(cx.listener(|this, _, _, cx| this.sync(cx)));
                let tone = match plan.is_irreversible() {
                    true => Tone::Bad,
                    false => Tone::Plain,
                };
                let bar = activity::banner(tone, cx);
                let bar = bar
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().font_medium().child(format!(
                                "Move {} and upload {}?{time}",
                                items(moves),
                                files(uploads)
                            )))
                            .child(
                                div()
                                    .text_sm()
                                    .when(plan.is_irreversible(), |text| {
                                        text.text_color(cx.theme().danger)
                                    })
                                    .child(question),
                            ),
                    )
                    .child(
                        Button::new("cancel")
                            .outline()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_review(cx))),
                    )
                    .child(match plan.is_irreversible() {
                        true => start
                            .danger()
                            .label(format!("Overwrite {overwrites}, delete {deletes} and sync")),
                        false => start.primary().label("Start sync"),
                    });
                area.child(bar)
            }
            Phase::Comparing(work) | Phase::Syncing(work) => {
                let stop = cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx));
                area.children(
                    now.map(|now| activity::progress(now, work, &self.status.1, stop, cx)),
                )
            }
            _ => {
                let ready = !self.phone.get()
                    && self
                        .comparison()
                        .is_some_and(|c| c.fits() && !c.plan.is_empty());
                let bar = activity::banner(self.status.0, cx);
                let bar = bar.child(self.render_summary(cx)).child(
                    Button::new("sync")
                        .label("Sync...")
                        .disabled(!ready)
                        .when(ready, |button| button.primary())
                        .on_click(cx.listener(|this, _, _, cx| this.review(cx))),
                );
                area.child(bar)
            }
        }
    }
}

/// Moves can be of files or whole folders.
fn items(count: usize) -> String {
    if count == 1 {
        "1 item".into()
    } else {
        format!("{count} items")
    }
}

impl Render for SyncView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = match &self.phase {
            Phase::Comparing(work) | Phase::Syncing(work) | Phase::Ended(work) => {
                Some(work.tracker().snapshot(Instant::now()))
            }
            _ => None,
        };
        div()
            .v_flex()
            .size_full()
            .child(self.render_settings(cx))
            .child(self.render_actions(now.as_ref(), cx))
            .child(match &now {
                Some(now) => self.render_activity(now, cx).into_any_element(),
                None => self.render_lists(cx).into_any_element(),
            })
    }
}
