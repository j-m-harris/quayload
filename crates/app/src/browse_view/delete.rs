//! Deleting from the Browse tab: read the phone, show what would go, then delete it once approved.

use super::{BrowseView, Phase, Place, inside};
use crate::activity::{self, capitalised, files};
use crate::rows::{Row, add_finished, size};
use crate::view::Tone;
use crate::worker::{PhoneChanged, Work, needs_phone, start_remove, start_survey};
use anyhow::Result;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::Input;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quayload_sync::progress::{Tracker, What, about, took};
use quayload_sync::remove::{Choice, Removal, Removed, Request, Survey};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A deletion waiting for approval.
pub struct Review {
    survey: Arc<Survey>,
    /// `None` while the copies on this computer are being checked.
    plan: Option<(Arc<Removal>, Option<Duration>)>,
    /// Only delete files that match a copy on this computer.
    check_copies: bool,
    show_kept: bool,
    /// Counts plans, so that a slow check can't replace a newer one.
    version: usize,
}

impl BrowseView {
    /// Ask about files that are on show, without reading the phone.
    pub(super) fn confirm_files(
        &mut self,
        names: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(listing) = self.remembered.get(&self.path) else {
            return;
        };
        let names: HashSet<_> = names.iter().collect();
        let entries = listing.entries.iter();
        let mut files: Vec<_> = entries
            .filter(|entry| !entry.is_dir && names.contains(&entry.name))
            .cloned()
            .collect();
        files.sort_by_cached_key(|file| file.name.to_lowercase());
        let items = listing.entries.len();
        let survey = Survey::of_files(self.source.clone(), self.path.clone(), files, items);
        let (removal, time) = with_time(survey.plan(None));
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            question(dialog, &removal, time, view.clone(), cx)
        });
    }

    /// Read what is there now. The list on show could be a remembered one.
    pub(super) fn ask_to_delete(
        &mut self,
        folder: String,
        choice: Choice,
        check_copies: bool,
        cx: &mut Context<Self>,
    ) {
        if self.phone.get() {
            return;
        }
        let job = start_survey(Request {
            source: self.source.clone(),
            folder,
            choice,
        });
        self.status = (Tone::Plain, "Nothing has been deleted.".into());
        self.phase = Phase::Surveying {
            work: job.work.clone(),
            check_copies,
        };
        job.follow(&self.phone, cx, |_, _, _| {}, Self::surveyed);
        cx.notify();
    }

    fn surveyed(&mut self, work: &Work, survey: Result<Survey>, cx: &mut Context<Self>) {
        let Phase::Surveying { check_copies, .. } = self.phase else {
            return;
        };
        self.phase = Phase::Files;
        self.status = (Tone::Plain, "".into());
        match survey {
            Ok(survey) => {
                self.phase = Phase::Reviewing(Review {
                    survey: Arc::new(survey),
                    plan: None,
                    check_copies,
                    show_kept: false,
                    version: 0,
                });
                self.plan_deletion(cx);
            }
            Err(_) if work.stopping() => {}
            Err(e) => self.status = (Tone::Bad, capitalised(&format!("{e:#}")).into()),
        }
    }

    /// Decide what would go under the current options. Does nothing outside a review.
    pub(super) fn plan_deletion(&mut self, cx: &mut Context<Self>) {
        let target = PathBuf::from(self.target(cx));
        let Phase::Reviewing(review) = &mut self.phase else {
            return;
        };
        review.plan = None;
        review.version += 1;
        let version = review.version;
        let copies = review.check_copies.then_some(target);
        let survey = review.survey.clone();
        let planning = cx
            .background_executor()
            .spawn(async move { with_time(survey.plan(copies.as_deref())) });
        cx.spawn(async move |this, cx| {
            let plan = planning.await;
            let _ = this.update(cx, |this, cx| {
                if let Phase::Reviewing(review) = &mut this.phase
                    && review.version == version
                {
                    // Open on whichever list has something in it.
                    let removal = &plan.0;
                    review.show_kept = removal.files.is_empty() && !removal.kept.is_empty();
                    review.plan = Some(plan);
                    this.show_review(cx);
                }
            });
        })
        .detach();
        self.show_review(cx);
    }

    fn show_review(&mut self, cx: &mut Context<Self>) {
        let Phase::Reviewing(review) = &self.phase else {
            return;
        };
        let row = |path: &str, detail: String| Row {
            path: path.to_owned().into(),
            detail: detail.into(),
            problem: false,
        };
        let (rows, empty): (Vec<_>, _) = match &review.plan {
            None => (Vec::new(), "Checking your copies..."),
            Some((plan, _)) if review.show_kept => {
                let kept = plan.kept.iter();
                (
                    kept.map(|(path, why)| row(path, why.clone())).collect(),
                    "Nothing is being kept.",
                )
            }
            Some((plan, _)) => {
                let doomed = plan.files.iter().map(|file| {
                    let bytes = size(file.entry.size);
                    row(
                        &file.path,
                        match &file.copy {
                            Some(copy) => format!("{bytes}, matches {}", copy.display()),
                            None => bytes,
                        },
                    )
                });
                (doomed.collect(), "No files would be deleted.")
            }
        };
        self.finished.update(cx, |table, cx| {
            table.delegate_mut().rows = rows;
            table.delegate_mut().empty = empty.into();
            if !table.delegate().rows.is_empty() {
                table.scroll_to_row(0, cx);
            }
            table.refresh(cx);
        });
        cx.notify();
    }

    /// `brief` leaves the phone's files on show.
    fn delete(&mut self, removal: Arc<Removal>, brief: bool, cx: &mut Context<Self>) {
        if self.phone.get() || !worthwhile(&removal) {
            return;
        }
        let from = Place {
            folder: removal.request.folder.clone(),
            choice: removal.request.choice.clone(),
        };
        let job = start_remove(removal);
        self.status = (Tone::Plain, "Keep the phone connected and unlocked.".into());
        self.finished.update(cx, |table, cx| {
            table.delegate_mut().rows.clear();
            table.delegate_mut().empty = "Each file is listed here once it's deleted.".into();
            table.refresh(cx);
        });
        self.phase = Phase::Deleting {
            work: job.work.clone(),
            brief,
            from,
        };
        job.follow(
            &self.phone,
            cx,
            |this, work, cx| add_finished(&this.finished, work, cx),
            Self::deleted,
        );
        cx.notify();
    }

    fn deleted(&mut self, work: &Work, result: Result<Removed>, cx: &mut Context<Self>) {
        let now = work.tracker().snapshot(Instant::now());
        let time = took(now.elapsed);
        let done = activity::summary(&now);
        let Phase::Deleting { brief, from, .. } = &self.phase else {
            return;
        };
        let (brief, from) = (*brief, from.clone());
        let all_went = result.as_ref().is_ok_and(|outcome| outcome.left == 0);
        self.status = match result {
            Ok(outcome) => {
                let mut text = format!(
                    "Deleted {} ({}) in {time}",
                    files(outcome.files),
                    size(outcome.bytes)
                );
                if outcome.folders > 0 {
                    text += &format!(". Removed {}", folders(outcome.folders));
                }
                if outcome.left > 0 {
                    text += &format!(". {} not deleted: see the list", files(outcome.left));
                }
                let tone = match outcome.left {
                    0 => Tone::Good,
                    _ => Tone::Bad,
                };
                (tone, format!("{text}.").into())
            }
            Err(_) if work.stopping() => {
                (Tone::Plain, format!("Stopped after {time}: {done}.").into())
            }
            Err(e) if needs_phone(&e) => {
                let text = format!(
                    "{} after {time}: {done}. The rest were left alone. Reconnect it, then choose again.",
                    capitalised(&e.to_string())
                );
                (Tone::Bad, text.into())
            }
            Err(e) => (
                Tone::Bad,
                format!("Deleting failed after {time}: {done}. {e:#}").into(),
            ),
        };
        cx.emit(PhoneChanged::Deleted(deleted_paths(&from.folder, work)));
        if brief && all_went {
            self.phase = Phase::Files;
            self.take_off_list(work, cx);
            return;
        }
        self.show_all_finished(work, "No files were deleted.", cx);
        self.forget(&from, cx);
        self.phase = Phase::Ended(work.clone());
    }

    /// Update the list on show with what was deleted, which is quicker than reading the folder again.
    fn take_off_list(&mut self, work: &Work, cx: &mut Context<Self>) {
        let Some(listing) = self.remembered.get_mut(&self.path) else {
            return;
        };
        {
            let tracker = work.tracker();
            let gone = tracker.finished.iter();
            let gone: HashSet<_> = gone.map(|done| done.path.as_str()).collect();
            listing.entries.retain(|entry| {
                let goes = gone.contains(entry.name.as_str());
                if goes {
                    listing.free_space += entry.size;
                }
                !goes
            });
        }
        self.wanted = self.path.clone();
        let status = self.status.clone();
        self.show_wanted(cx);
        self.status = status;
    }

    /// The options and the two lists.
    pub(super) fn render_review(&self, review: &Review, cx: &mut Context<Self>) -> Div {
        let request = &review.survey.request;
        let title = match &request.choice {
            Choice::Contents { .. } => format!("Empty {}", request.folder),
            Choice::Named(names) => match names.as_slice() {
                [name] => format!("Delete {name}"),
                names => format!("Delete {} selected items", names.len()),
            },
        };
        let label = |title: &str, count: Option<usize>| match count {
            Some(count) => format!("{title} {count}"),
            None => title.to_owned(),
        };
        let plan = review.plan.as_ref().map(|plan| &plan.0);
        div()
            .v_flex()
            .size_full()
            .gap_3()
            .child(div().text_lg().font_medium().child(title))
            .child(self.render_approval(review, cx))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(
                        Checkbox::new("check-copies")
                            .label("Only delete files that match a copy in")
                            .checked(review.check_copies)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                if let Phase::Reviewing(review) = &mut this.phase {
                                    review.check_copies = *checked;
                                    this.plan_deletion(cx);
                                }
                            })),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&self.target)
                                .disabled(!review.check_copies)
                                .aria_label("Folder with your copy"),
                        ),
                    )
                    .child(
                        Button::new("browse-copies")
                            .outline()
                            .label("Browse...")
                            .disabled(!review.check_copies)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_target(window, cx)),
                            ),
                    ),
            )
            .when_some(
                match request.choice {
                    Choice::Contents { all } => Some(all),
                    Choice::Named(_) => None,
                },
                |area, all| {
                    area.child(
                        Checkbox::new("delete-all")
                            .label("Include subfolders and hidden files")
                            .checked(all)
                            .disabled(self.phone.get())
                            .on_change(cx.listener(|this, all: &bool, _, cx| {
                                if let Phase::Reviewing(review) = &this.phase {
                                    let check_copies = review.check_copies;
                                    let choice = Choice::Contents { all: *all };
                                    let folder = review.survey.request.folder.clone();
                                    this.ask_to_delete(folder, choice, check_copies, cx);
                                }
                            })),
                    )
                },
            )
            .child(
                TabBar::new("review")
                    .underline()
                    .selected_index(review.show_kept.into())
                    .children([
                        Tab::new().label(label("Delete", plan.map(|p| p.files.len()))),
                        Tab::new().label(label("Keep", plan.map(|p| p.kept.len()))),
                    ])
                    .on_click(cx.listener(|this, index: &usize, _, cx| {
                        if let Phase::Reviewing(review) = &mut this.phase {
                            review.show_kept = *index == 1;
                            this.show_review(cx);
                        }
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(DataTable::new(&self.finished).accessibility_label("Files to delete")),
            )
    }

    /// The question and its buttons.
    fn render_approval(&self, review: &Review, cx: &mut Context<Self>) -> Div {
        let (question, detail, ready) = match &review.plan {
            None => ("Checking your copies...".into(), String::new(), None),
            Some(_) if review.check_copies && self.target(cx).is_empty() => (
                "Choose the folder holding your copy.".into(),
                "Or untick the first box to delete without checking.".into(),
                None,
            ),
            Some((removal, _)) if !worthwhile(removal) => (
                "Nothing would be deleted.".into(),
                "The Keep list says why.".into(),
                None,
            ),
            Some((removal, time)) => {
                let time = time.map_or(String::new(), |time| {
                    format!(" This should take {}.", about(time))
                });
                let checked = match review.check_copies {
                    true => "Every file has a copy with the same name, size and date.",
                    false => "These files haven't been checked against a copy.",
                };
                let what = match removal.files.as_slice() {
                    [only] => only.path.clone(),
                    several => files(several.len()),
                };
                (
                    format!(
                        "Delete {what} ({}) from the phone?{time}",
                        size(removal.bytes())
                    ),
                    format!("This can't be undone. {checked}"),
                    Some(removal),
                )
            }
        };
        let label = match ready {
            Some(removal) if removal.files.is_empty() => {
                format!("Permanently delete {}", folders(removal.folders.len()))
            }
            Some(removal) => format!("Permanently delete {}", files(removal.files.len())),
            None => "Permanently delete".into(),
        };
        div()
            .h_flex()
            .gap_4()
            .p_3()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().font_medium().child(question))
                    .child(
                        div()
                            .text_sm()
                            .text_color(match ready {
                                Some(_) => cx.theme().danger,
                                None => cx.theme().muted_foreground,
                            })
                            .child(detail),
                    ),
            )
            .child(
                Button::new("cancel-delete")
                    .outline()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.phase = Phase::Files;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("delete")
                    .danger()
                    .label(label)
                    .disabled(ready.is_none() || self.phone.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Phase::Reviewing(review) = &this.phase
                            && let Some((removal, _)) = &review.plan
                        {
                            this.delete(removal.clone(), false, cx);
                        }
                    })),
            )
    }
}

/// The dialog for files picked by hand.
fn question(
    dialog: Dialog,
    removal: &Arc<Removal>,
    time: Option<Duration>,
    view: WeakEntity<BrowseView>,
    cx: &App,
) -> Dialog {
    const NAMED: usize = 5;
    let count = removal.files.len();
    let title = match removal.files.as_slice() {
        [only] => format!("Delete {}?", only.path),
        _ => format!("Delete {}?", files(count)),
    };
    let mut names: Vec<_> = Vec::new();
    if count > 1 {
        names.extend(removal.files.iter().take(NAMED).map(|f| f.path.clone()));
    }
    if count > NAMED {
        names.push(format!("and {} more", count - NAMED));
    }
    let time = time.map_or(String::new(), |time| {
        format!(" This should take {}.", about(time))
    });
    let act = |act: fn(&mut BrowseView, Arc<Removal>, &mut Context<BrowseView>)| {
        let (view, removal) = (view.clone(), removal.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            window.close_dialog(cx);
            // Fails only once the window has gone.
            let _ = view.update(cx, |this, cx| act(this, removal.clone(), cx));
        }
    };
    dialog
        .title(title)
        .centered()
        .child(
            div()
                .v_flex()
                .gap_3()
                .children((!names.is_empty()).then(|| {
                    let names = names.into_iter().map(|name| div().truncate().child(name));
                    div().v_flex().text_sm().children(names)
                }))
                .child(format!("{} on the phone.{time}", size(removal.bytes())))
                .child(
                    div()
                        .text_color(cx.theme().danger)
                        .child("This can't be undone."),
                ),
        )
        .footer(
            DialogFooter::new()
                .child(
                    Button::new("check-first")
                        .outline()
                        .label("Check for a copy...")
                        .on_click(act(|this, removal, cx| {
                            let Request { folder, choice, .. } = removal.request.clone();
                            this.ask_to_delete(folder, choice, true, cx);
                        })),
                )
                .child(
                    Button::new("cancel-delete")
                        .outline()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("delete")
                        .danger()
                        .label(format!("Permanently delete {}", files(count)))
                        .on_click(act(|this, removal, cx| this.delete(removal, true, cx))),
                ),
        )
}

/// Paths from the top of the phone.
fn deleted_paths(folder: &str, work: &Work) -> Vec<String> {
    let tracker = work.tracker();
    let gone = tracker
        .finished
        .iter()
        .filter(|done| matches!(done.what, What::Deleted | What::RemovedEmptyFolder));
    gone.map(|done| inside(folder, &done.path)).collect()
}

/// A plan with how long it should take.
fn with_time(removal: Removal) -> (Arc<Removal>, Option<Duration>) {
    let start = Instant::now();
    let left = Tracker::remove(&removal, start).snapshot(start).left;
    (Arc::new(removal), left)
}

/// Folders only go once empty, so with something kept there may be nothing to do.
fn worthwhile(removal: &Removal) -> bool {
    !removal.files.is_empty() || (!removal.folders.is_empty() && removal.kept.is_empty())
}

fn folders(count: usize) -> String {
    if count == 1 {
        "1 folder".into()
    } else {
        format!("{count} folders")
    }
}
