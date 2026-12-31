//! A phone folder's contents as a table.

use crate::browse_view::BrowseView;
use crate::rows::size;
use crate::worker::PhoneInUse;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, SelectionKey, Sizable as _, StyledExt as _,
};
use gpui_kit::*;
use quayload_sync::browse::Entry;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

type Action = fn(&mut BrowseView, &str, &mut Window, &mut Context<BrowseView>);

pub struct Files {
    entries: Vec<Entry>,
    sort: (usize, ColumnSort),
    columns: [Column; 3],
    view: WeakEntity<BrowseView>,
    phone: PhoneInUse,
    /// The rows are the phone's storages, which can only be opened.
    pub storages: bool,
}

impl Files {
    pub fn new(view: WeakEntity<BrowseView>, phone: PhoneInUse) -> Self {
        Self {
            entries: Vec::new(),
            sort: (0, ColumnSort::Ascending),
            columns: [
                Column::new("name", "Name").width(px(540.)),
                Column::new("size", "Size").width(px(130.)),
                Column::new("modified", "Modified").width(px(190.)),
            ],
            view,
            phone,
            storages: false,
        }
    }

    pub fn show(&mut self, entries: Vec<Entry>) {
        self.entries = entries;
        self.arrange();
    }

    /// Whether these are the entries on show. Ids are ignored: the phone can change them between connections.
    pub fn shows(&self, entries: &[Entry]) -> bool {
        let facts = |entry: &Entry| (entry.is_dir, entry.size, entry.modified);
        let shown: HashMap<_, _> = self
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), facts(entry)))
            .collect();
        self.entries.len() == entries.len()
            && entries
                .iter()
                .all(|entry| shown.get(entry.name.as_str()) == Some(&facts(entry)))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The row's name, if it is a folder.
    pub fn folder(&self, row: usize) -> Option<String> {
        let entry = self.entries.get(row)?;
        entry.is_dir.then(|| entry.name.clone())
    }

    pub fn names(&self, rows: &[usize]) -> Vec<String> {
        let entries = rows.iter().filter_map(|row| self.entries.get(*row));
        entries.map(|entry| entry.name.clone()).collect()
    }

    pub fn rows(&self, names: &[String]) -> Vec<usize> {
        let names: HashSet<_> = names.iter().collect();
        let entries = self.entries.iter().enumerate();
        entries
            .filter(|(_, entry)| names.contains(&entry.name))
            .map(|(row, _)| row)
            .collect()
    }

    /// Folders, files, and the size of the files.
    pub fn totals(&self, rows: &[usize]) -> (usize, usize, u64) {
        let entries = rows.iter().filter_map(|row| self.entries.get(*row));
        entries.fold((0, 0, 0), |(folders, files, bytes), entry| {
            if entry.is_dir {
                (folders + 1, files, bytes)
            } else {
                (folders, files + 1, bytes + entry.size)
            }
        })
    }

    /// Names start from A. Sizes and dates start from the largest and newest. A second click reverses it.
    fn sort_by(&mut self, column: usize) {
        self.sort = match (self.sort, column) {
            ((sorted, ColumnSort::Ascending), _) if sorted == column => {
                (column, ColumnSort::Descending)
            }
            ((sorted, ColumnSort::Descending), _) if sorted == column => {
                (column, ColumnSort::Ascending)
            }
            (_, 0) => (column, ColumnSort::Ascending),
            _ => (column, ColumnSort::Descending),
        };
        self.arrange();
    }

    /// Folders first, then by the chosen column.
    fn arrange(&mut self) {
        let (column, sort) = self.sort;
        let by_name = |a: &Entry, b: &Entry| {
            let names = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            names.then_with(|| a.name.cmp(&b.name))
        };
        self.entries.sort_by(|a, b| {
            let order = match (sort, column) {
                (ColumnSort::Default, _) => Ordering::Equal,
                (_, 1) => a.size.cmp(&b.size),
                (_, 2) => a.modified.cmp(&b.modified),
                _ => by_name(a, b),
            };
            let order = match sort {
                ColumnSort::Descending => order.reverse(),
                _ => order,
            };
            b.is_dir
                .cmp(&a.is_dir)
                .then(order)
                .then_with(|| by_name(a, b))
        });
    }

    fn text(&self, row: usize, column: usize) -> Option<SharedString> {
        let entry = self.entries.get(row)?;
        Some(match column {
            0 => entry.name.clone().into(),
            1 if entry.is_dir => "".into(),
            1 => size(entry.size).into(),
            _ => entry.modified.map_or("".into(), |date| {
                date.format("%Y-%m-%d %H:%M").to_string().into()
            }),
        })
    }
}

impl TableDelegate for Files {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.entries.len()
    }

    fn column(&self, column: usize, _: &App) -> Column {
        let sort = match self.sort {
            (sorted, sort) if sorted == column => sort,
            _ => ColumnSort::Default,
        };
        self.columns[column].clone().sort(sort)
    }

    /// The whole title sorts, because the table's own sort arrow is a small target.
    fn render_th(
        &mut self,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .id(("sort", column))
            .w_full()
            .cursor_pointer()
            .child(self.columns[column].name.clone())
            .on_click(cx.listener(move |table, _, _, cx| {
                table.delegate_mut().sort_by(column);
                table.refresh(cx);
                cx.notify();
            }))
    }

    /// Keeps the same files selected when the order changes.
    fn row_key(&self, row: usize, _: &App) -> Option<SelectionKey> {
        self.entries.get(row).map(|entry| entry.id.into())
    }

    fn perform_sort(
        &mut self,
        column: usize,
        sort: ColumnSort,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        self.sort = (column, sort);
        self.arrange();
    }

    fn context_menu(
        &mut self,
        row: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(entry) = self.entries.get(row) else {
            return menu;
        };
        let action = |label: &'static str, act: Action| {
            let (view, name) = (self.view.clone(), entry.name.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                // Fails only once the window has gone.
                let _ = view.update(cx, |this, cx| act(this, &name, window, cx));
            })
        };
        let busy = self.phone.get() || self.storages;
        let menu = match entry.is_dir {
            true => menu.item(action("Open", |this, name, _, cx| {
                this.open_inside(name, cx)
            })),
            false => menu,
        };
        menu.item(
            action("Download", |this, name, _, cx| {
                this.select_for_menu(name, cx);
                this.download_selected(cx);
            })
            .disabled(busy),
        )
        .item(
            action("Delete...", |this, name, window, cx| {
                this.select_for_menu(name, cx);
                this.delete_selected(window, cx);
            })
            .disabled(busy),
        )
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = div()
            .truncate()
            .child(self.text(row, column).unwrap_or_default());
        if column > 0 {
            return text.text_color(cx.theme().muted_foreground);
        }
        let icon = match self.entries[row].is_dir {
            true => IconName::Folder,
            false => IconName::File,
        };
        div()
            .h_flex()
            .gap_2()
            .min_w_0()
            .child(
                Icon::new(icon)
                    .small()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(text)
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        self.text(row, column)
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
            .child("Nothing to show.")
    }
}
