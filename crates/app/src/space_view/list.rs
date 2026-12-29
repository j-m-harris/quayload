//! A folder's contents by size.

use super::{Item, SpaceView};
use crate::rows::size;
use crate::worker::PhoneInUse;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, SelectionKey, Sizable as _, StyledExt as _,
};
use gpui_kit::*;
use quayload_sync::usage::{Kind, Tree};

pub struct Row {
    item: Item,
    /// `None` for folders and hidden space.
    kind: Option<Kind>,
    cells: [SharedString; 4],
}

/// "12.3%", or "<0.1%".
pub fn percent(part: u64, whole: u64) -> String {
    let share = part as f64 / whole.max(1) as f64 * 100.;
    match share {
        0. => "0%".into(),
        ..0.1 => "<0.1%".into(),
        _ => format!("{share:.1}%"),
    }
}

pub fn rows(tree: &Tree, folder: usize, hidden: u64, hidden_name: &str) -> Vec<Row> {
    let whole = tree.node(folder).size + hidden;
    let mut rows: Vec<_> = tree
        .largest_first(folder)
        .into_iter()
        .map(|index| {
            let node = tree.node(index);
            Row {
                item: Item::Node(index),
                kind: (!node.is_dir).then(|| node.main_kind()),
                cells: [
                    node.name.clone().into(),
                    size(node.size).into(),
                    percent(node.size, whole).into(),
                    match node.is_dir {
                        true => node.files.to_string().into(),
                        false => "".into(),
                    },
                ],
            }
        })
        .collect();
    if hidden > 0 {
        let children = &tree.node(folder).children;
        let larger = children
            .iter()
            .filter(|child| tree.node(**child).size > hidden)
            .count();
        let row = Row {
            item: Item::Hidden,
            kind: None,
            cells: [
                hidden_name.to_owned().into(),
                size(hidden).into(),
                percent(hidden, whole).into(),
                "".into(),
            ],
        };
        rows.insert(larger, row);
    }
    rows
}

/// What can be done with something on the map or in the list.
pub fn add_actions(
    menu: PopupMenu,
    item: Item,
    busy: bool,
    view: WeakEntity<SpaceView>,
) -> PopupMenu {
    let action = |label: &'static str, act: fn(&mut SpaceView, Item, &mut Context<SpaceView>)| {
        let view = view.clone();
        PopupMenuItem::new(label).on_click(move |_, _, cx| {
            // Fails only once the window has gone.
            let _ = view.update(cx, |this, cx| act(this, item, cx));
        })
    };
    let hidden = item == Item::Hidden;
    menu.item(action("Show in Browse", SpaceView::reveal).disabled(hidden || busy))
        .item(action("Zoom in", SpaceView::zoom_in).disabled(hidden))
}

pub struct Contents {
    pub rows: Vec<Row>,
    view: WeakEntity<SpaceView>,
    phone: PhoneInUse,
    columns: [Column; 4],
}

impl Contents {
    pub fn new(view: WeakEntity<SpaceView>, phone: PhoneInUse) -> Self {
        Self {
            rows: Vec::new(),
            view,
            phone,
            columns: [
                Column::new("name", "Name").width(px(178.)),
                Column::new("size", "Size").width(px(82.)).text_right(),
                Column::new("share", "Share").width(px(68.)).text_right(),
                Column::new("files", "Files").width(px(62.)).text_right(),
            ],
        }
    }

    pub fn item(&self, row: usize) -> Option<Item> {
        self.rows.get(row).map(|row| row.item)
    }

    pub fn row(&self, item: Item) -> Option<usize> {
        self.rows.iter().position(|row| row.item == item)
    }
}

impl TableDelegate for Contents {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, column: usize, _: &App) -> Column {
        self.columns[column].clone()
    }

    /// Keeps the selection on the same item while a scan reorders the list.
    fn row_key(&self, row: usize, _: &App) -> Option<SelectionKey> {
        self.rows.get(row).map(|row| {
            let key = match row.item {
                Item::Node(index) => index as u64,
                Item::Hidden => u64::MAX,
            };
            key.into()
        })
    }

    fn context_menu(
        &mut self,
        row: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        match self.item(row) {
            Some(item) => add_actions(menu, item, self.phone.get(), self.view.clone()),
            None => menu,
        }
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = &self.rows[row];
        let text = div().truncate().child(row.cells[column].clone());
        if column > 0 {
            return text.w_full().text_right();
        }
        let mark = match (row.item, row.kind) {
            (Item::Node(_), None) => Icon::new(IconName::Folder)
                .small()
                .text_color(cx.theme().muted_foreground)
                .into_any_element(),
            (_, kind) => div()
                .size(px(12.))
                .mx(px(1.))
                .flex_none()
                .rounded(px(2.))
                .bg(kind.map_or(cx.theme().border, |kind| super::map::color(kind, cx)))
                .into_any_element(),
        };
        div().h_flex().gap_2().min_w_0().child(mark).child(text)
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        self.rows.get(row).map(|row| row.cells[column].clone())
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
            .child("Nothing here yet.")
    }
}
