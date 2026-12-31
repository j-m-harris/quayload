//! The window: tabs for syncing, browsing and seeing what uses space, which share one phone.

use crate::browse_view::{BackToSpace, BrowseView};
use crate::settings::Settings;
use crate::space_view::{Reveal, SpaceView};
use crate::view::SyncView;
use crate::worker::{PhoneChanged, PhoneInUse, Work};
use crate::{about, activity};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tab::TabBar;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quayload_sync::session::Source;
use std::time::Instant;

pub const TITLE: &str = "QuayLoad";

#[derive(Clone, Copy, PartialEq)]
enum View {
    Sync,
    Browse,
    Space,
}

impl View {
    const ALL: [View; 3] = [View::Sync, View::Browse, View::Space];
}

pub struct MainView {
    sync: Entity<SyncView>,
    browse: Entity<BrowseView>,
    space: Entity<SpaceView>,
    shown: View,
    title: String,
    _subscriptions: [Subscription; 7],
}

impl MainView {
    pub fn new(
        source: Source,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let phone = PhoneInUse::default();
        let sync =
            cx.new(|cx| SyncView::new(source.clone(), settings.clone(), phone.clone(), window, cx));
        let browse = cx.new(|cx| {
            BrowseView::new(
                source.clone(),
                settings.download_to,
                phone.clone(),
                window,
                cx,
            )
        });
        let space = cx.new(|cx| SpaceView::new(source, phone, window, cx));
        // Each tab's controls depend on whether the other is using the phone.
        let subscriptions = [
            cx.observe(&sync, |_, _, cx| cx.notify()),
            cx.observe(&browse, |_, _, cx| cx.notify()),
            cx.observe(&space, |_, _, cx| cx.notify()),
            cx.subscribe(&sync, |this, _, change, cx| this.changed(change, cx)),
            cx.subscribe(&browse, |this, _, change, cx| this.changed(change, cx)),
            cx.subscribe(&browse, |this, _, _: &BackToSpace, cx| {
                this.show(View::Space, cx)
            }),
            cx.subscribe(&space, |this, _, Reveal { folder, name }, cx| {
                this.shown = View::Browse;
                this.browse.update(cx, |browse, cx| {
                    browse.show_entry(folder.clone(), name.clone(), cx)
                });
                cx.notify();
            }),
        ];
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            view.update(cx, |this, cx| this.may_close(cx))
                .unwrap_or(true)
        });
        Self {
            sync,
            browse,
            space,
            shown: View::Sync,
            title: TITLE.into(),
            _subscriptions: subscriptions,
        }
    }

    /// Closing during a transfer would cut it off, so stop it first.
    fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        self.sync.update(cx, |sync, cx| sync.may_close(cx))
            && self.browse.update(cx, |browse, cx| browse.may_close(cx))
    }

    /// Keep the map in step with what the other tabs do.
    fn changed(&mut self, change: &PhoneChanged, cx: &mut Context<Self>) {
        self.space.update(cx, |space, cx| match change {
            PhoneChanged::Deleted(paths) => space.deleted(paths, cx),
            PhoneChanged::Synced => space.out_of_date(cx),
        });
    }

    fn show(&mut self, view: View, cx: &mut Context<Self>) {
        self.shown = view;
        if view == View::Browse {
            self.browse.update(cx, |browse, cx| browse.shown(cx));
        }
        cx.notify();
    }

    fn working(&self, cx: &App) -> Option<Work> {
        let sync = self.sync.read(cx).working();
        sync.or(self.browse.read(cx).working())
            .or(self.space.read(cx).working())
            .cloned()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The title shows in the taskbar, for when the window is hidden.
        let title = match self.working(cx) {
            Some(work) => activity::title(&work.tracker().snapshot(Instant::now())),
            None => TITLE.into(),
        };
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        div()
            .v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TabBar::new("views")
                    .selected_index(self.shown as usize)
                    .children(["Sync", "Browse phone", "Space"])
                    .on_click(
                        cx.listener(|this, index: &usize, _, cx| this.show(View::ALL[*index], cx)),
                    )
                    .suffix(
                        Button::new("about")
                            .ghost()
                            .label("About")
                            .on_click(|_, window, cx| about::open(window, cx)),
                    ),
            )
            .child(div().flex_1().min_h_0().map(|area| match self.shown {
                View::Sync => area.child(self.sync.clone()),
                View::Browse => area.child(self.browse.clone()),
                View::Space => area.child(self.space.clone()),
            }))
    }
}
