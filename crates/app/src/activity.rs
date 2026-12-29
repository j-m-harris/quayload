//! What the window shows while it works: stages, times, the current file and finished actions.

use crate::main_view::TITLE;
use crate::rows::{Row, size};
use crate::view::Tone;
use crate::worker::Work;
use gpui_kit::component::button::Button;
use gpui_kit::component::progress::Progress as ProgressBar;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quayload_sync::progress::{
    Finished, Snapshot, Stage, StageProgress, Status, What, about, took,
};
use std::time::Duration;

/// Longer than any normal step seen so far, so silence past this is worth pointing out.
const QUIET: Duration = Duration::from_secs(5);

pub fn row(finished: &Finished) -> Row {
    let time = took(finished.took);
    Row {
        path: finished.path.clone().into(),
        detail: match &finished.what {
            What::Moved { to } => format!("Moved to {to}"),
            What::Deleted => "Deleted".into(),
            What::RemovedEmptyFolder => "Removed the empty folder".into(),
            What::Sent { size: bytes } => format!("Sent {} in {time}", size(*bytes)),
            What::Downloaded { size: bytes } => format!("Copied {} in {time}", size(*bytes)),
            What::LeftOut { why } => why.clone(),
        }
        .into(),
        problem: matches!(finished.what, What::LeftOut { .. }),
    }
}

/// "42%, about 2 min left, 35 s so far, 31.2 MB/s". Leaves out what isn't known.
fn headline(now: &Snapshot) -> String {
    let mut parts = Vec::new();
    if let Some(left) = now.left {
        parts.push(format!("{:.0}%", now.fraction * 100.));
        parts.push(format!("{} left", about(left)));
    }
    parts.push(format!("{} so far", took(now.elapsed)));
    if let Some(speed) = now.speed {
        parts.push(format!("{}/s", size(speed as u64)));
    }
    parts.join(", ")
}

/// The file or folder being worked on.
fn doing(now: &Snapshot) -> String {
    let Some(stage) = now.current() else {
        return "Starting".into();
    };
    let path = &now.path;
    match stage.stage {
        Stage::ReadComputer => "Looking for files on this computer".into(),
        Stage::Connect => "Connecting to the phone".into(),
        // The phone prepares a folder's whole list before sending any of it.
        Stage::ReadPhone if now.quiet > Duration::from_millis(500) => {
            let folder = if path.is_empty() { "this folder" } else { path };
            format!("Waiting for the phone to list {folder}. Large folders take a few seconds.")
        }
        Stage::ReadPhone if path.is_empty() => "Reading the phone folder".into(),
        Stage::ReadPhone => format!("Reading {path}"),
        Stage::Move => format!("Moving {path}"),
        Stage::Delete => format!("Deleting {path}"),
        Stage::Tidy => format!("Checking whether {path} is empty"),
        Stage::Overwrite | Stage::Upload | Stage::Download => {
            let verb = match stage.stage {
                Stage::Download => "Copying",
                _ => "Sending",
            };
            match now.sending {
                Some((sent, total)) => {
                    format!("{verb} {path}, {} of {}", size(sent), size(total))
                }
                None => format!("{verb} {path}"),
            }
        }
    }
}

/// Error messages start in lower case, for use after a colon.
pub fn capitalised(text: &str) -> String {
    let mut rest = text.chars();
    let first = rest.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + rest.as_str()
}

/// Shown when nothing has been heard for a while.
fn waiting(now: &Snapshot) -> Option<String> {
    let stage = now.current()?.stage;
    (now.quiet >= QUIET).then(|| {
        let quiet = took(now.quiet);
        match stage {
            Stage::ReadComputer => format!("Waiting for the disk for {quiet}."),
            _ => format!(
                "Nothing from the phone for {quiet}. Check that it's connected and unlocked."
            ),
        }
    })
}

/// What a sync got done, whether or not it finished.
pub fn summary(now: &Snapshot) -> String {
    let parts: Vec<_> = now
        .stages
        .iter()
        .filter(|s| s.done > 0)
        .filter_map(|s| {
            let verb = match s.stage {
                Stage::Move => "moved",
                Stage::Delete => "deleted",
                Stage::Overwrite => "overwrote",
                Stage::Upload => "uploaded",
                Stage::Download => "copied",
                _ => return None,
            };
            let bytes = match s.bytes {
                0 => String::new(),
                bytes => format!(" ({})", size(bytes)),
            };
            Some(format!("{verb} {}{bytes}", count(s)))
        })
        .collect();
    if parts.is_empty() {
        "nothing was changed".into()
    } else {
        parts.join(", ")
    }
}

pub fn files(count: usize) -> String {
    if count == 1 {
        "1 file".into()
    } else {
        format!("{count} files")
    }
}

/// The window title while working.
pub fn title(now: &Snapshot) -> String {
    match now.left {
        Some(left) => format!(
            "{:.0}%, {} left | {TITLE}",
            now.fraction * 100.,
            about(left)
        ),
        None => format!("Working | {TITLE}"),
    }
}

/// The overall bar, what is happening now, and a Stop button.
/// Holds what the person should read next. Good and bad news is tinted, to stand out on a large screen.
pub fn banner(tone: Tone, cx: &App) -> Div {
    let theme = cx.theme();
    let (border, background) = match tone {
        Tone::Plain => (theme.border, theme.background),
        Tone::Good => (theme.success, theme.success.opacity(0.08)),
        Tone::Bad => (theme.danger, theme.danger.opacity(0.08)),
    };
    div()
        .h_flex()
        .gap_4()
        .p_3()
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(background)
}

pub fn progress(
    now: &Snapshot,
    work: &Work,
    note: &SharedString,
    stop: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let stopping = work.stopping();
    let note = match waiting(now) {
        Some(warning) => div().text_color(cx.theme().danger).child(warning),
        None => div()
            .text_color(cx.theme().muted_foreground)
            .child(note.clone()),
    };
    banner(Tone::Plain, cx)
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(
                    ProgressBar::new("progress")
                        .value(now.fraction * 100.)
                        .loading(now.left.is_none()),
                )
                .child(div().id("headline").font_medium().child(headline(now)))
                .child(div().text_sm().truncate().child(doing(now)))
                .child(note.text_sm()),
        )
        .child(
            Button::new("stop")
                .outline()
                .label(if stopping { "Stopping" } else { "Stop" })
                .loading(stopping)
                .disabled(stopping)
                .on_click(stop),
        )
}

fn count(stage: &StageProgress) -> String {
    match stage.total {
        Some(total) if total != stage.done => format!("{} of {total}", stage.done),
        _ => stage.done.to_string(),
    }
}

fn amount(stage: &StageProgress) -> String {
    // These totals are what was there last time, or a guess.
    let guess = matches!(stage.stage, Stage::ReadComputer | Stage::ReadPhone);
    let one = stage.total.unwrap_or(stage.done) == 1;
    let unit = match stage.stage {
        Stage::Connect => return String::new(),
        Stage::Move if one => "item",
        Stage::Tidy if one => "folder",
        Stage::Delete | Stage::Overwrite | Stage::Upload | Stage::Download if one => "file",
        Stage::ReadPhone => "files and folders",
        Stage::Move => "items",
        Stage::Tidy => "folders",
        _ => "files",
    };
    let total = stage.total.map(|total| {
        if guess {
            format!("about {total}")
        } else {
            total.to_string()
        }
    });
    let bytes = |text: String| {
        if stage.total_bytes == 0 {
            String::new()
        } else {
            format!(", {text}")
        }
    };
    match (stage.status, total) {
        (Status::Waiting, None) => String::new(),
        (Status::Waiting, Some(total)) => {
            format!("{total} {unit}{}", bytes(size(stage.total_bytes)))
        }
        (Status::Done, _) => format!("{} {unit}{}", stage.done, bytes(size(stage.bytes))),
        (_, None) => format!("{} {unit}", stage.done),
        (_, Some(total)) => format!(
            "{} of {total} {unit}{}",
            stage.done,
            bytes(format!(
                "{} of {}",
                size(stage.bytes),
                size(stage.total_bytes)
            ))
        ),
    }
}

fn time(stage: &StageProgress) -> String {
    let left = stage.left.map(|left| about(Duration::from_secs_f64(left)));
    match stage.status {
        Status::Done => took(stage.took),
        Status::Stopped => format!("stopped after {}", took(stage.took)),
        // Not estimated.
        _ if stage.stage == Stage::Tidy => String::new(),
        Status::Running => left.map_or(String::new(), |left| format!("{left} left")),
        Status::Waiting => left.unwrap_or_default(),
    }
}

/// Every stage, with what is done, what is left, and how long each takes.
pub fn stages(now: &Snapshot, cx: &App) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let line = |stage: &StageProgress| {
        let icon = match stage.status {
            Status::Waiting => Icon::new(IconName::Minus)
                .small()
                .text_color(muted)
                .into_any_element(),
            Status::Running => Spinner::new().small().into_any_element(),
            Status::Done => Icon::new(IconName::CircleCheck)
                .small()
                .text_color(cx.theme().success)
                .into_any_element(),
            Status::Stopped => Icon::new(IconName::CircleX)
                .small()
                .text_color(cx.theme().danger)
                .into_any_element(),
        };
        div()
            .h_flex()
            .gap_3()
            .text_sm()
            .when(stage.status == Status::Waiting, |line| {
                line.text_color(muted)
            })
            .child(div().w(px(18.)).flex_none().child(icon))
            .child(
                div()
                    .w(px(200.))
                    .flex_none()
                    .when(stage.status == Status::Running, |title| title.font_medium())
                    .child(stage.stage.title()),
            )
            .child(div().flex_1().min_w_0().truncate().child(amount(stage)))
            .child(div().flex_none().child(time(stage)))
    };
    div()
        .v_flex()
        .gap_2()
        .children(now.stages.iter().map(line).collect::<Vec<_>>())
}
