//! The folders beside the file list. It only knows folders that have been read, and reads others as they are expanded.

use super::{BrowseView, Phase, inside, is_top};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::tree::{TreeItem, tree};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _};
use gpui_kit::*;
use quayload_sync::remove::Choice;

type Action = fn(&mut BrowseView, String, &mut Context<BrowseView>);

/// Every folder that holds this one.
pub fn above(path: &str) -> Vec<String> {
    let ends = path.match_indices('/').map(|(end, _)| end);
    let folders = ends.map(|end| path[..end].to_owned());
    folders.chain([String::new()]).collect()
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

impl BrowseView {
    /// The person expanded a folder in the tree.
    pub(super) fn expand(&mut self, path: String, cx: &mut Context<Self>) {
        self.expanded.insert(path.clone());
        if self.remembered.contains_key(&path) {
            return;
        }
        self.to_expand.push(path);
        self.expand_next(cx);
        self.show_tree(cx);
        cx.notify();
    }

    /// Read the next folder to expand, unless the phone is busy. `listed` calls this again after each folder.
    pub(super) fn expand_next(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Listing { .. }) {
            return;
        }
        while let Some(path) = self.to_expand.pop() {
            if self.remembered.contains_key(&path) {
                continue;
            }
            if self.phone.get() {
                // Something slow is running, so let the person ask again later.
                self.expanded.remove(&path);
                continue;
            }
            self.read(path, true, cx);
            return;
        }
    }

    /// Match the tree to what is known, with the folder on show selected.
    pub(super) fn show_tree(&mut self, cx: &mut Context<Self>) {
        let top = self.tree_item(String::new(), "Phone");
        let path = SharedString::from(self.path.clone());
        self.tree.update(cx, |tree, cx| {
            tree.set_items(vec![top], cx);
            let row = tree.index_of(&path);
            tree.set_selected_index(row, cx);
            if let Some(row) = row {
                tree.scroll_to_item(row, ScrollStrategy::Nearest);
            }
        });
    }

    fn tree_item(&self, path: String, name: &str) -> TreeItem {
        let listing = self.remembered.get(&path);
        let entries = listing.map_or(&[][..], |listing| &listing.entries);
        let mut folders: Vec<_> = entries.iter().filter(|entry| entry.is_dir).collect();
        folders.sort_by_cached_key(|folder| folder.name.to_lowercase());
        TreeItem::new(path.clone(), name.to_owned())
            // Until it has been read, it might hold folders.
            .folder(listing.is_none())
            .expanded(self.expanded.contains(&path))
            .children(
                folders
                    .into_iter()
                    .map(|folder| self.tree_item(inside(&path, &folder.name), &folder.name)),
            )
    }

    pub(super) fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let menu_view = view.clone();
        let phone = self.phone.clone();
        let several = self.several();
        let muted = cx.theme().muted_foreground;
        let tree = tree(&self.tree, move |row, entry, _, _, _| {
            let item = entry.item();
            let (view, path) = (view.clone(), item.id.to_string());
            let arrow = match (entry.is_folder(), entry.is_expanded()) {
                (false, _) => None,
                (_, true) => Some(IconName::ChevronDown),
                (_, false) => Some(IconName::ChevronRight),
            };
            ListItem::new(row)
                .text_sm()
                .py_0p5()
                .pl(px(4. + 14. * entry.depth() as f32))
                .child(
                    div()
                        .h_flex()
                        .gap_1()
                        .min_w_0()
                        // A click here reaches the tree, which expands or collapses the folder.
                        .child(
                            div()
                                .size(px(16.))
                                .flex_none()
                                .children(arrow.map(|arrow| Icon::new(arrow).small())),
                        )
                        .child(
                            div()
                                .id(("tree-name", row))
                                .h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .child(Icon::new(IconName::Folder).small().text_color(muted))
                                .child(div().truncate().child(item.label.clone()))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = view.update(cx, |this, cx| this.open(path.clone(), cx));
                                }),
                        ),
                )
        })
        .context_menu(move |_, entry, menu, _, _| {
            let path = entry.item().id.to_string();
            let is_top = is_top(&path, several);
            let busy = phone.get();
            let action = |label: &'static str, act: Action| {
                let (view, path) = (menu_view.clone(), path.clone());
                PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| act(this, path.clone(), cx));
                })
            };
            menu.item(action("Open", |this, path, cx| this.open(path, cx)))
                .item(
                    action("Download", |this, path, cx| {
                        let (folder, name) = split(&path);
                        this.download(folder.to_owned(), vec![name.to_owned()], cx);
                    })
                    .disabled(busy || is_top),
                )
                .item(
                    action("Empty this folder...", |this, path, cx| {
                        this.ask_to_delete(path, Choice::Contents { all: false }, true, cx);
                    })
                    .disabled(busy || is_top),
                )
                .item(
                    action("Delete...", |this, path, cx| {
                        let (folder, name) = split(&path);
                        let choice = Choice::Named(vec![name.to_owned()]);
                        this.ask_to_delete(folder.to_owned(), choice, true, cx);
                    })
                    .disabled(busy || is_top),
                )
        });
        div().size_full().pr_2().text_sm().child(tree)
    }
}

#[cfg(test)]
mod tests {
    // Not everything: gpui has a `test` macro of its own.
    use super::{above, split};
    use crate::browse_view::{inside, is_inside, is_top};

    #[test]
    fn paths() {
        assert_eq!(above(""), [""]);
        assert_eq!(above("a/b/c"), ["a", "a/b", ""]);
        assert_eq!(split("a/b/c"), ("a/b", "c"));
        assert_eq!(split("a"), ("", "a"));
        assert_eq!(
            (inside("", "a"), inside("a", "b")),
            ("a".into(), "a/b".into())
        );
        assert!(is_inside("a/b", "a") && is_inside("a", ""));
        assert!(is_top("", false) && is_top("", true) && is_top("SD card", true));
        assert!(!is_top("DCIM", false) && !is_top("SD card/DCIM", true));
        assert!(!is_inside("ab", "a") && !is_inside("a", "a") && !is_inside("", ""));
    }
}
