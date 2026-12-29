//! The plan as table rows, one list per kind of action.

use crate::activity;
use crate::worker::Work;
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _};
use gpui_kit::*;
use quayload_sync::session::Comparison;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Move,
    Upload,
    Overwrite,
    Delete,
    OnlyOnPhone,
    Skipped,
    Problem,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Move,
        Kind::Upload,
        Kind::Overwrite,
        Kind::Delete,
        Kind::OnlyOnPhone,
        Kind::Skipped,
        Kind::Problem,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Kind::Move => "Move",
            Kind::Upload => "Upload",
            Kind::Overwrite => "Overwrite",
            Kind::Delete => "Delete",
            Kind::OnlyOnPhone => "Only on phone",
            Kind::Skipped => "Skipped",
            Kind::Problem => "Problems",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Kind::Move => {
                "Already on the phone in another folder. These move into place without being sent again."
            }
            Kind::Upload => "Not on the phone yet.",
            Kind::Overwrite => {
                "Different on the phone. The phone's version is replaced, which can't be undone."
            }
            Kind::Delete => "Deleted from the phone, which can't be undone.",
            Kind::OnlyOnPhone => "Not on this computer. This sync leaves them alone.",
            Kind::Skipped => "Left out of the sync.",
            Kind::Problem => "These can't be synced. Everything else still can.",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub path: SharedString,
    pub detail: SharedString,
    /// Something that couldn't be done.
    pub problem: bool,
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

pub fn rows(comparison: &Comparison, kind: Kind) -> Vec<Row> {
    let row = |path: &str, detail: String| Row {
        path: path.to_owned().into(),
        detail: detail.into(),
        problem: false,
    };
    let plan = &comparison.plan;
    match kind {
        Kind::Move => plan
            .moves
            .iter()
            .map(|m| row(&m.from, format!("to {}", m.to)))
            .collect(),
        Kind::Upload => plan
            .uploads
            .iter()
            .map(|f| row(&f.path, size(f.size)))
            .collect(),
        Kind::Overwrite => plan
            .replacements
            .iter()
            .map(|r| {
                row(
                    &r.phone_path,
                    format!("{} replaces {}", size(r.file.size), size(r.old_size)),
                )
            })
            .collect(),
        Kind::Delete => {
            let leftovers = plan
                .leftovers
                .iter()
                .map(|e| row(&e.path, "left by an interrupted sync".into()));
            plan.deletions
                .iter()
                .map(|e| row(&e.path, size(e.size)))
                .chain(leftovers)
                .collect()
        }
        Kind::OnlyOnPhone => plan
            .only_on_phone
            .iter()
            .map(|e| row(&e.path, size(e.size)))
            .collect(),
        Kind::Skipped => {
            let hidden = comparison
                .hidden
                .iter()
                .map(|path| row(path, "hidden: its name starts with a dot".into()));
            plan.skipped
                .iter()
                .map(|f| row(&f.path, "skipped file type".into()))
                .chain(hidden)
                .collect()
        }
        Kind::Problem => plan
            .problems
            .iter()
            .map(|p| row(p, String::new()))
            .collect(),
    }
}

pub struct Rows {
    pub rows: Vec<Row>,
    pub empty: SharedString,
    columns: [Column; 2],
}

impl Rows {
    pub fn new() -> Self {
        Self {
            rows: Vec::new(),
            empty: "Compare the folders to see what a sync would do.".into(),
            columns: [
                Column::new("path", "File").width(px(640.)),
                Column::new("detail", "Details").width(px(420.)),
            ],
        }
    }
}

/// Add newly finished actions to a list, newest first. The list must hold nothing else.
pub fn add_finished(table: &Entity<TableState<Rows>>, work: &Work, cx: &mut App) {
    table.update(cx, |table, cx| {
        let rows = &mut table.delegate_mut().rows;
        let new: Vec<_> = {
            let tracker = work.tracker();
            let new = tracker.finished.get(rows.len()..).unwrap_or_default();
            new.iter().rev().map(activity::row).collect()
        };
        if !new.is_empty() {
            rows.splice(0..0, new);
            cx.notify();
        }
    });
}

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = &self.rows[row_ix];
        let cell = div().truncate();
        match col_ix {
            0 => cell.child(row.path.clone()),
            _ => cell
                .text_color(if row.problem {
                    cx.theme().danger
                } else {
                    cx.theme().muted_foreground
                })
                .child(row.detail.clone()),
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let row = self.rows.get(row_ix)?;
        Some(if col_ix == 0 {
            row.path.clone()
        } else {
            row.detail.clone()
        })
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(div().font_medium().child(self.empty.clone()))
    }
}
