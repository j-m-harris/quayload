//! The Space tab: what takes up room on the phone, as a treemap beside a list.

mod list;
mod map;
mod storage;

use crate::activity::{self, capitalised};
use crate::rows::size;
use crate::view::Tone;
use crate::worker::{PhoneInUse, Work, needs_phone, start_scan, when_ready};
use anyhow::Result;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::label::Label;
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use list::Contents;
use map::Drawing;
use quayload_sync::progress::took;
use quayload_sync::session::Source;
use quayload_sync::usage::{Kind, Tree, Usage, lock};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the map is redrawn during a scan. More often, it would be too restless to read.
const REDRAW: Duration = Duration::from_millis(500);

/// Something with a size: part of the tree, or the space that file transfer doesn't show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Node(usize),
    Hidden,
}

/// Asks for a folder to be opened in the Browse tab, perhaps with a file in it selected.
pub struct Reveal {
    pub folder: String,
    pub name: Option<String>,
}

pub struct SpaceView {
    source: Source,
    phone: PhoneInUse,
    /// `None` until the first scan.
    usage: Option<Arc<Mutex<Usage>>>,
    scanning: Option<Work>,
    /// Set while a disconnected phone is expected back.
    waiting: Option<Task<()>>,
    /// Every folder was read.
    complete: bool,
    /// The folder filling the map.
    zoom: usize,
    selected: Option<Item>,
    /// Only this kind stands out.
    highlight: Option<Kind>,
    show_hidden: bool,
    list: Entity<TableState<Contents>>,
    /// The map chose the list's selection, so the event about it says nothing new.
    list_follows_map: bool,
    listed: (usize, Instant),
    drawing: Drawing,
    status: (Tone, SharedString),
    _subscription: Subscription,
}

impl EventEmitter<Reveal> for SpaceView {}

impl SpaceView {
    pub fn new(
        source: Source,
        phone: PhoneInUse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.weak_entity();
        let list = cx.new(|cx| {
            TableState::new(Contents::new(view, phone.clone()), window, cx)
                .col_movable(false)
                .col_selectable(false)
                .sortable(false)
        });
        let subscription = cx.subscribe(&list, |this, table, event: &TableEvent, cx| {
            match event {
                TableEvent::SelectRow(row) => {
                    if !std::mem::take(&mut this.list_follows_map) {
                        this.selected = table.read(cx).delegate().item(*row);
                    }
                }
                TableEvent::DoubleClickedRow(row) => {
                    if let Some(item) = table.read(cx).delegate().item(*row) {
                        this.open(item, cx);
                    }
                }
                _ => return,
            }
            cx.notify();
        });
        Self {
            source,
            phone,
            usage: None,
            scanning: None,
            waiting: None,
            complete: false,
            zoom: Tree::TOP,
            selected: None,
            highlight: None,
            show_hidden: true,
            list,
            list_follows_map: false,
            listed: (0, Instant::now()),
            drawing: Drawing::default(),
            status: (Tone::Plain, "".into()),
            _subscription: subscription,
        }
    }

    pub fn working(&self) -> Option<&Work> {
        self.scanning.as_ref()
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        if self.phone.get() {
            return;
        }
        self.waiting = None;
        let usage = Arc::new(Mutex::new(Usage::default()));
        let job = start_scan(self.source.clone(), usage.clone());
        self.usage = Some(usage);
        self.scanning = Some(job.work.clone());
        self.complete = false;
        self.zoom = Tree::TOP;
        self.selected = None;
        self.drawing = Drawing::default();
        self.status = (Tone::Plain, "Nothing on the phone is being changed.".into());
        self.show_list(cx);
        job.follow(
            &self.phone,
            cx,
            |this, _, cx| {
                let version = this.usage.as_ref().map_or(0, |usage| lock(usage).version);
                if version != this.listed.0 && this.listed.1.elapsed() > REDRAW {
                    this.show_list(cx);
                }
            },
            Self::scanned,
        );
        cx.notify();
    }

    fn scanned(&mut self, work: &Work, result: Result<()>, cx: &mut Context<Self>) {
        let time = took(work.tracker().snapshot(Instant::now()).elapsed);
        self.scanning = None;
        self.complete = result.is_ok();
        let unread = self
            .usage
            .as_ref()
            .map_or(Vec::new(), |usage| lock(usage).unread.clone());
        self.status = match result {
            Ok(()) if unread.is_empty() => (Tone::Plain, format!("Scanned in {time}.").into()),
            Ok(()) => {
                let folders = match unread.as_slice() {
                    [only] => only.clone(),
                    several => format!("{} folders", several.len()),
                };
                let text = format!("Scanned in {time}. Couldn't read all of {folders}.");
                (Tone::Plain, text.into())
            }
            Err(_) if work.stopping() => (
                Tone::Plain,
                "Stopped. The map only holds the folders read so far.".into(),
            ),
            Err(e) if needs_phone(&e) => {
                self.waiting = Some(when_ready(&self.source, &self.phone, cx, Self::scan));
                let text = format!(
                    "{}. The scan starts again once it's ready.",
                    capitalised(&e.to_string())
                );
                (Tone::Bad, text.into())
            }
            Err(e) => (Tone::Bad, format!("The scan failed: {e:#}").into()),
        };
        self.show_list(cx);
    }

    /// These paths were deleted from the phone.
    pub fn deleted(&mut self, paths: &[String], cx: &mut Context<Self>) {
        let Some(usage) = &self.usage else { return };
        {
            let mut usage = lock(usage);
            paths.iter().for_each(|path| usage.remove(path));
            let there = |index: usize| usage.tree.find(&usage.tree.path(index)) == Some(index);
            if !there(self.zoom) {
                self.zoom = Tree::TOP;
            }
            if matches!(self.selected, Some(Item::Node(node)) if !there(node)) {
                self.selected = None;
            }
        }
        self.show_list(cx);
        cx.notify();
    }

    /// A sync changed the phone in ways this can't follow.
    pub fn out_of_date(&mut self, cx: &mut Context<Self>) {
        if self.usage.is_some() {
            let text = "The phone has been synced since this scan. Rescan to update it.";
            self.status = (Tone::Plain, text.into());
            cx.notify();
        }
    }

    fn show_list(&mut self, cx: &mut Context<Self>) {
        let Some(usage) = &self.usage else { return };
        let usage = lock(usage);
        let hidden = self.hidden(&usage);
        let rows = list::rows(&usage.tree, self.zoom, hidden, self.hidden_name());
        self.listed = (usage.version, Instant::now());
        drop(usage);
        self.list.update(cx, |table, cx| {
            table.delegate_mut().rows = rows;
            table.refresh(cx);
            cx.notify();
        });
    }

    /// Bytes to show for apps and system. Only a whole storage, or the whole phone, has them.
    fn hidden(&self, usage: &Usage) -> u64 {
        match self.show_hidden && self.zoom == usage.storage_of(self.zoom) {
            true => usage.hidden(self.zoom),
            false => 0,
        }
    }

    fn hidden_name(&self) -> &'static str {
        match self.complete {
            true => "Apps, system and other",
            false => "Apps, system and folders not read",
        }
    }

    fn zoom_to(&mut self, folder: usize, cx: &mut Context<Self>) {
        self.zoom = folder;
        self.selected = None;
        self.list.update(cx, |table, cx| {
            table.clear_selection(cx);
            if !table.delegate().rows.is_empty() {
                table.scroll_to_row(0, cx);
            }
        });
        self.show_list(cx);
        cx.notify();
    }

    /// Go one folder closer to `item`, or show it in the Browse tab if it's a file in this folder.
    fn open(&mut self, item: Item, cx: &mut Context<Self>) {
        let (Item::Node(node), Some(usage)) = (item, &self.usage) else {
            return;
        };
        let next = {
            let usage = lock(usage);
            let next = child_on_the_way(&usage.tree, self.zoom, node);
            next.map(|next| (next, usage.tree.node(next).is_dir))
        };
        match next {
            Some((folder, true)) => self.zoom_to(folder, cx),
            Some((_, false)) => self.reveal(item, cx),
            None => {}
        }
    }

    /// Fill the map with this folder, or with the folder holding this file.
    fn zoom_in(&mut self, item: Item, cx: &mut Context<Self>) {
        let (Item::Node(node), Some(usage)) = (item, &self.usage) else {
            return;
        };
        let folder = {
            let tree = &lock(usage).tree;
            match tree.node(node).is_dir {
                true => Some(node),
                false => tree.node(node).parent,
            }
        };
        if let Some(folder) = folder {
            self.zoom_to(folder, cx);
        }
    }

    /// Something on the map was clicked. The list shows the part of the folder it is in.
    fn select(&mut self, item: Option<Item>, cx: &mut Context<Self>) {
        self.selected = item;
        let listed = match (item, &self.usage) {
            (Some(Item::Node(node)), Some(usage)) => {
                child_on_the_way(&lock(usage).tree, self.zoom, node).map(Item::Node)
            }
            _ => item,
        };
        let row = listed.and_then(|item| self.list.read(cx).delegate().row(item));
        self.list_follows_map = row.is_some();
        self.list.update(cx, |table, cx| match row {
            Some(row) => {
                table.set_selected_row(row, cx);
                table.scroll_to_row(row, cx);
            }
            None => table.clear_selection(cx),
        });
        cx.notify();
    }

    /// Show it in the Browse tab.
    fn reveal(&mut self, item: Item, cx: &mut Context<Self>) {
        let (Item::Node(node), Some(usage), false) = (item, &self.usage, self.phone.get()) else {
            return;
        };
        let (path, is_dir) = {
            let tree = &lock(usage).tree;
            (tree.path(node), tree.node(node).is_dir)
        };
        let (folder, name) = match path.rsplit_once('/') {
            _ if is_dir => (path.as_str(), None),
            Some((folder, name)) => (folder, Some(name)),
            None => ("", Some(path.as_str())),
        };
        cx.emit(Reveal {
            folder: folder.to_owned(),
            name: name.map(str::to_owned),
        });
    }

    /// Path, scan button and options.
    fn render_path(&self, usage: &Usage, cx: &mut Context<Self>) -> impl IntoElement {
        let mut folders = usage.tree.lineage(self.zoom);
        folders.reverse();
        let parent = usage.tree.node(self.zoom).parent;
        let crumbs: Vec<_> = folders
            .into_iter()
            .map(|folder| {
                let name = match folder {
                    Tree::TOP => "Phone".to_owned(),
                    _ => usage.tree.node(folder).name.clone(),
                };
                div()
                    .h_flex()
                    .flex_none()
                    .when(folder != Tree::TOP, |crumb| {
                        crumb.child(div().text_color(cx.theme().muted_foreground).child("/"))
                    })
                    .child(
                        Button::new(("space-crumb", folder))
                            .ghost()
                            .label(name)
                            .on_click(cx.listener(move |this, _, _, cx| this.zoom_to(folder, cx))),
                    )
            })
            .collect();
        div()
            .h_flex()
            .gap_3()
            .child(
                Button::new("space-up")
                    .outline()
                    .icon(IconName::ArrowUp)
                    .label("Up")
                    .disabled(parent.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(parent) = parent {
                            this.zoom_to(parent, cx);
                        }
                    })),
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
                Checkbox::new("show-hidden")
                    .label("Show apps and system")
                    .checked(self.show_hidden)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.show_hidden = *checked;
                        if this.selected == Some(Item::Hidden) {
                            this.selected = None;
                        }
                        this.show_list(cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("rescan")
                    .outline()
                    .label("Rescan")
                    .disabled(self.phone.get())
                    .on_click(cx.listener(|this, _, _, cx| this.scan(cx))),
            )
    }

    /// The kinds of file in the folder on show. Each is a switch that makes its files stand out.
    fn render_legend(&self, usage: &Usage, cx: &mut Context<Self>) -> impl IntoElement {
        let totals = usage.tree.node(self.zoom).by_kind;
        let entries = Kind::ALL.map(|kind| {
            let on = self.highlight == Some(kind);
            Button::new(("kind", kind as usize))
                .ghost()
                .selected(on)
                .accessibility_label(kind.title())
                .child(div().size(px(12.)).rounded(px(2.)).bg(map::color(kind, cx)))
                .child(kind.title())
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(size(totals[kind as usize])),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.highlight = (!on).then_some(kind);
                    cx.notify();
                }))
        });
        div().h_flex().gap_2().children(entries)
    }

    /// How a scan is going.
    fn render_progress(&self, work: &Work, usage: &Usage, cx: &mut Context<Self>) -> Div {
        let now = work.tracker().snapshot(Instant::now());
        let top = usage.tree.node(Tree::TOP);
        let note = format!(
            "{} found so far, {}. {}",
            activity::files(top.files),
            size(top.size),
            self.status.1
        );
        let stop = cx.listener(|this, _: &ClickEvent, _, cx| {
            if let Some(work) = &this.scanning {
                work.stop();
            }
            cx.notify();
        });
        div().child(activity::progress(&now, work, &note.into(), stop, cx))
    }

    /// What is selected, or the folder on show if nothing is.
    fn render_chosen(&self, usage: &Usage, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen = self.selected.unwrap_or(Item::Node(self.zoom));
        let (name, detail) = self.describe(usage, chosen);
        div()
            .h_flex()
            .gap_3()
            .child(Label::new(name).id("space-chosen").font_medium().truncate())
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
            )
            .child(
                Button::new("reveal")
                    .outline()
                    .label("Show in Browse")
                    .disabled(self.phone.get() || chosen == Item::Hidden)
                    .on_click(cx.listener(move |this, _, _, cx| this.reveal(chosen, cx))),
            )
    }

    /// Its path, then its size and share of the folder on show.
    fn describe(&self, usage: &Usage, item: Item) -> (SharedString, SharedString) {
        let whole = usage.tree.node(self.zoom).size + self.hidden(usage);
        let share = |bytes: u64| list::percent(bytes, whole);
        match item {
            Item::Hidden => (
                self.hidden_name().into(),
                format!(
                    "{}, {} of the space in use. File transfer can't show what is in it.",
                    size(usage.hidden(self.zoom)),
                    share(usage.hidden(self.zoom))
                )
                .into(),
            ),
            Item::Node(index) => {
                let node = usage.tree.node(index);
                let mut detail = size(node.size);
                if node.is_dir {
                    detail += &format!(" in {}", activity::files(node.files));
                }
                match self.zoom {
                    zoom if zoom == index => {}
                    Tree::TOP => detail += &format!(", {} of what is shown", share(node.size)),
                    _ => detail += &format!(", {} of this folder", share(node.size)),
                }
                let name = match index {
                    Tree::TOP => "Phone".to_owned(),
                    _ => usage.tree.path(index),
                };
                (name.into(), detail.into())
            }
        }
    }

    fn render_start(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(
                div()
                    .font_medium()
                    .child("See what is using space on the phone"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("This reads every folder, which can take a minute. Nothing is changed."),
            )
            .child(
                Button::new("scan")
                    .primary()
                    .label("Scan phone")
                    .disabled(self.phone.get())
                    .on_click(cx.listener(|this, _, _, cx| this.scan(cx))),
            )
            .children(
                self.phone
                    .get()
                    .then(|| div().text_sm().child("The phone is busy in another tab.")),
            )
    }
}

/// The entry of `folder` that is `node` or holds it.
fn child_on_the_way(tree: &Tree, folder: usize, node: usize) -> Option<usize> {
    let above = tree.lineage(node);
    above
        .into_iter()
        .find(|index| tree.node(*index).parent == Some(folder))
}

impl Render for SpaceView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shared) = self.usage.clone() else {
            return self.render_start(cx).into_any_element();
        };
        let usage = lock(&shared);
        div()
            .v_flex()
            .size_full()
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .children(
                        self.scanning
                            .as_ref()
                            .map(|work| self.render_progress(work, &usage, cx)),
                    )
                    .when(
                        self.scanning.is_none() && self.status.0 == Tone::Bad,
                        |view| {
                            view.child(
                                activity::banner(Tone::Bad, cx)
                                    .font_medium()
                                    .text_color(cx.theme().danger)
                                    .child(self.status.1.clone()),
                            )
                        },
                    )
                    .child(self.render_storage(&usage, cx))
                    .child(self.render_path(&usage, cx))
                    .child(self.render_legend(&usage, cx))
                    .child(self.render_chosen(&usage, cx))
                    .child(
                        div()
                            .h_flex()
                            .items_stretch()
                            .flex_1()
                            .min_h_0()
                            .gap_4()
                            .child(
                                div().w(px(400.)).flex_none().child(
                                    DataTable::new(&self.list)
                                        .accessibility_label("Folder contents by size"),
                                ),
                            )
                            .child(self.render_map(&usage, cx)),
                    ),
            )
            .into_any_element()
    }
}
