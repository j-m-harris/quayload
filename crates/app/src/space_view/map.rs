//! Draws the treemap, and works out what the pointer is on.

use super::list::add_actions;
use super::{Item, REDRAW, SpaceView};
use crate::rows::size;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _};
use gpui_kit::*;
use quayload_sync::treemap::{Rect, Shape, TITLE, Tile, hit, layout};
use quayload_sync::usage::{Kind, Usage, lock};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

/// Everything the layout depends on.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Basis {
    area: (f32, f32),
    zoom: usize,
    hidden: bool,
    version: usize,
}

struct Drawn {
    tile: Tile,
    kind: Kind,
    /// Empty if there is no room for it.
    label: SharedString,
}

#[derive(Default)]
pub struct Drawing {
    tiles: Rc<Vec<Drawn>>,
    basis: Option<(Basis, Instant)>,
    /// Where the map is in the window.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The pointer, relative to the map.
    pointer: Option<(f32, f32)>,
}

impl Drawing {
    fn at(&self, x: f32, y: f32) -> Option<Item> {
        hit(self.tiles.iter().map(|drawn| &drawn.tile), x, y).map(item)
    }
}

fn item(tile: &Tile) -> Item {
    match tile.shape {
        Shape::Hidden => Item::Hidden,
        _ => Item::Node(tile.node),
    }
}

/// Any two kinds can be neighbours on the map. These three hues were checked for telling apart in every pairing,
/// including with colour blindness, in both themes. No fourth hue passed, so the rest is grey.
pub fn color(kind: Kind, cx: &App) -> Hsla {
    let (light, dark) = match kind {
        Kind::Photo => (0x257de0, 0x338ced),
        Kind::Video => (0xf47230, 0xe76624),
        Kind::Audio => (0x00b894, 0x00a888),
        Kind::Other => (0x9a9a9a, 0x858585),
    };
    rgb(if cx.theme().is_dark() { dark } else { light }).into()
}

/// Dark enough to read on every tile color, in both themes.
pub const INK: u32 = 0x111111;

fn bounds(rect: Rect, origin: Point<Pixels>) -> Bounds<Pixels> {
    Bounds {
        origin: point(origin.x + px(rect.x), origin.y + px(rect.y)),
        size: Size {
            width: px(rect.w),
            height: px(rect.h),
        },
    }
}

impl SpaceView {
    /// The tiles for a map of this size, laid out again only when something changed.
    fn tiles(&mut self, area: Size<Pixels>) -> Rc<Vec<Drawn>> {
        let Some(usage) = &self.usage else {
            return Rc::default();
        };
        let usage = lock(usage);
        let basis = Basis {
            area: (area.width.into(), area.height.into()),
            zoom: self.zoom,
            hidden: self.show_hidden,
            version: usage.version,
        };
        if let Some((last, when)) = self.drawing.basis {
            let only_grew = Basis {
                version: basis.version,
                ..last
            } == basis;
            let too_soon = self.scanning.is_some() && when.elapsed() < REDRAW;
            if last == basis || (only_grew && too_soon) {
                return self.drawing.tiles.clone();
            }
        }
        let area = Rect {
            x: 0.,
            y: 0.,
            w: basis.area.0,
            h: basis.area.1,
        };
        let hidden = self.hidden(&usage);
        let drawn = |tile: Tile| {
            let node = usage.tree.node(tile.node);
            let roomy = tile.rect.w > 70. && tile.rect.h > 20.;
            let label = match tile.shape {
                Shape::Hidden if roomy => format!("{}  {}", self.hidden_name(), size(hidden)),
                Shape::Frame { titled: true } => format!("{}  {}", node.name, size(node.size)),
                Shape::Block if roomy => node.name.clone(),
                _ => String::new(),
            };
            Drawn {
                tile,
                kind: node.main_kind(),
                // Shaping a line fails on these.
                label: label.replace(['\n', '\r'], " ").into(),
            }
        };
        let tiles = layout(&usage.tree, self.zoom, hidden, area);
        let tiles = Rc::new(tiles.into_iter().map(drawn).collect());
        drop(usage);
        self.drawing.tiles = tiles;
        self.drawing.basis = Some((basis, Instant::now()));
        self.drawing.tiles.clone()
    }

    pub(super) fn render_map(&self, usage: &Usage, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let place = self.drawing.bounds.clone();
        let hovered = self
            .drawing
            .pointer
            .and_then(|(x, y)| self.drawing.at(x, y));
        let (selected, highlight) = (self.selected, self.highlight);
        let map = canvas(
            move |bounds, _, cx| {
                place.set(bounds);
                view.update(cx, |this, _| this.tiles(bounds.size))
            },
            move |bounds, tiles, window, cx| {
                let mask = ContentMask { bounds };
                window.with_content_mask(Some(mask), |window| {
                    paint(&tiles, bounds, [hovered, selected], highlight, window, cx);
                });
            },
        )
        .size_full();
        div()
            .id("map")
            .role(Role::Image)
            .aria_label("Map of space used. The list beside it has the same figures.")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(map)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let pointer = Some(this.relative(event.position));
                if this.drawing.pointer != pointer {
                    this.drawing.pointer = pointer;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                if !inside {
                    this.drawing.pointer = None;
                    cx.notify();
                }
            }))
            // Shows what the menu is about.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let (x, y) = this.relative(event.position);
                    this.select(this.drawing.at(x, y), cx);
                }),
            )
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                let (x, y) = this.relative(event.position());
                let item = this.drawing.at(x, y);
                match item {
                    Some(item) if event.click_count() == 2 => this.open(item, cx),
                    _ => this.select(item, cx),
                }
            }))
            .children(self.render_tooltip(usage, hovered, cx))
            .context_menu({
                let view = cx.entity().downgrade();
                move |menu, _, cx| {
                    let Some(this) = view.upgrade() else {
                        return menu;
                    };
                    let this = this.read(cx);
                    let pointer = this.drawing.pointer;
                    let item = pointer.and_then(|(x, y)| this.drawing.at(x, y));
                    let busy = this.phone.get();
                    match item {
                        Some(item) => add_actions(menu, item, busy, view.clone()),
                        None => menu,
                    }
                }
            })
    }

    fn relative(&self, position: Point<Pixels>) -> (f32, f32) {
        let origin = self.drawing.bounds.get().origin;
        (
            (position.x - origin.x).into(),
            (position.y - origin.y).into(),
        )
    }

    fn render_tooltip(
        &self,
        usage: &Usage,
        hovered: Option<Item>,
        cx: &App,
    ) -> Option<impl IntoElement> {
        const WIDTH: f32 = 320.;
        let (x, y) = self.drawing.pointer?;
        let hovered = hovered?;
        let (name, detail) = self.describe(usage, hovered);
        let hint = match hovered {
            Item::Hidden => None,
            Item::Node(node) => {
                let node = usage.tree.node(node);
                Some(match !node.is_dir && node.parent == Some(self.zoom) {
                    true => "Double-click to show it in Browse",
                    false => "Double-click to zoom in",
                })
            }
        };
        let area = self.drawing.bounds.get().size;
        let (width, height): (f32, f32) = (area.width.into(), area.height.into());
        let tip = div()
            .absolute()
            .max_w(px(WIDTH))
            .v_flex()
            .gap_1()
            .px_3()
            .py_2()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .shadow_md()
            .text_sm()
            .child(div().font_medium().child(name))
            .child(div().text_color(cx.theme().muted_foreground).child(detail))
            .children(hint.map(|hint| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint)
            }));
        // Beside the pointer, on whichever side has room.
        let tip = match x + 16. + WIDTH > width {
            true => tip.right(px((width - x + 12.).max(0.))),
            false => tip.left(px(x + 16.)),
        };
        Some(match y > height / 2. {
            true => tip.bottom(px((height - y + 8.).max(0.))),
            false => tip.top(px(y + 16.)),
        })
    }
}

fn paint(
    tiles: &[Drawn],
    area: Bounds<Pixels>,
    outlined: [Option<Item>; 2],
    highlight: Option<Kind>,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = cx.theme();
    let (back, frame, line) = (
        theme.background,
        theme.secondary,
        theme.muted_foreground.opacity(0.45),
    );
    let (text, strong) = (theme.muted_foreground, theme.foreground);
    let colors = Kind::ALL.map(|kind| color(kind, cx));
    window.paint_quad(fill(area, back));
    for Drawn { tile, kind, label } in tiles {
        let all = bounds(tile.rect, area.origin);
        let ink = match tile.shape {
            Shape::Frame { .. } => {
                window.paint_quad(quad(all, px(0.), frame, px(1.), line, BorderStyle::Solid));
                text
            }
            Shape::Hidden => {
                window.paint_quad(quad(all, px(0.), frame, px(1.), line, BorderStyle::Solid));
                text
            }
            Shape::Block => {
                let mut fill_color = colors[*kind as usize];
                if highlight.is_some_and(|wanted| wanted != *kind) {
                    fill_color = fill_color.opacity(0.15);
                }
                // The gap tells neighbours apart. Tiny tiles would vanish into it.
                let gap = if tile.rect.w.min(tile.rect.h) > 4. {
                    0.5
                } else {
                    0.
                };
                let shaded = Hsla {
                    l: fill_color.l * 0.86,
                    ..fill_color
                };
                let shading = linear_gradient(
                    135.,
                    linear_color_stop(fill_color, 0.),
                    linear_color_stop(shaded, 1.),
                );
                window.paint_quad(fill(all.inset(px(gap)), shading));
                rgb(INK).into()
            }
        };
        if !label.is_empty() {
            paint_label(label, all, ink, window, cx);
        }
    }
    for (item_wanted, width) in outlined.into_iter().zip([1., 3.]) {
        let Some(wanted) = item_wanted else { continue };
        if let Some(found) = tiles.iter().find(|drawn| item(&drawn.tile) == wanted) {
            let all = bounds(found.tile.rect, area.origin);
            window.paint_quad(quad(
                all,
                px(0.),
                transparent_black(),
                px(width),
                strong,
                BorderStyle::Solid,
            ));
        }
    }
}

fn paint_label(
    label: &SharedString,
    tile: Bounds<Pixels>,
    ink: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: label.len(),
        font: window.text_style().font(),
        color: ink,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(label.clone(), px(11.), &[run], None);
    let inside = tile.inset(px(3.));
    window.with_content_mask(Some(ContentMask { bounds: inside }), |window| {
        // A label that can't be drawn is only missing: the tooltip has the same text.
        let origin = point(tile.origin.x + px(4.), tile.origin.y + px(1.));
        let _ = line.paint(origin, px(TITLE - 2.), TextAlign::Left, None, window, cx);
    });
}
