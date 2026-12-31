//! The storage that the map is showing part of, as one bar. At the top, that is all of the phone's storages.

use super::{SpaceView, map};
use crate::rows::size;
use crate::view::Tone;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use quayload_sync::usage::{Kind, Tree, Usage};

/// A part this wide has room for its name and size, even in the smallest window.
const ROOM_FOR_LABEL: f32 = 0.2;

impl SpaceView {
    pub(super) fn render_storage(&self, usage: &Usage, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ink: Hsla = rgb(map::INK).into();
        let shown = usage.storage_of(self.zoom);
        let (capacity, free) = (usage.capacity(shown), usage.free(shown));
        let by_kind = usage.tree.node(shown).by_kind;
        let kinds = Kind::ALL.map(|kind| {
            let bytes = by_kind[kind as usize];
            (kind.title(), bytes, map::color(kind, cx), ink)
        });
        let hidden = match self.complete {
            true => "Apps and system",
            false => "Apps, system, not read yet",
        };
        let others = [
            (
                hidden,
                usage.hidden(shown),
                theme.muted_foreground.opacity(0.3),
                theme.foreground,
            ),
            ("Free", free, theme.background, theme.foreground),
        ];
        let parts = kinds.into_iter().chain(others);
        let parts = parts
            .filter(|part| part.1 > 0)
            .map(|(name, bytes, back, text)| {
                let share = bytes as f32 / capacity.max(1) as f32;
                div()
                    .w(relative(share))
                    .h_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .line_height(px(22.))
                    .bg(back)
                    .text_color(text)
                    .when(share > ROOM_FOR_LABEL, |part| {
                        part.px_2().child(format!("{name} {}", size(bytes)))
                    })
            });
        let mut headline = match capacity {
            0 => "Waiting for the phone".to_owned(),
            _ => format!("{} free of {}", size(free), size(capacity)),
        };
        if shown != Tree::TOP {
            headline = format!("{}: {headline}", usage.tree.node(shown).name);
        } else if usage.storages.len() > 1 {
            headline += &format!(" on {} storages", usage.storages.len());
        }
        div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(
                        Label::new(headline)
                            .id("free-space")
                            .text_lg()
                            .font_medium(),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(usage.device.clone()),
                    )
                    // Progress and problems are shown above this.
                    .when(
                        self.scanning.is_none() && self.status.0 != Tone::Bad,
                        |line| {
                            line.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_right()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(self.status.1.clone()),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .h(px(24.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(theme.muted_foreground.opacity(0.45))
                    .overflow_hidden()
                    .children(parts),
            )
    }
}
