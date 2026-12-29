//! Lays out a [`Tree`] as nested rectangles whose areas follow size.
//!
//! Uses the squarified layout (Bruls, Huizing and van Wijk, 2000), which keeps rectangles close to square.

use crate::usage::Tree;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn inset(self, by: f32, top: f32) -> Self {
        Self {
            x: self.x + by,
            y: self.y + top,
            w: (self.w - 2. * by).max(0.),
            h: (self.h - by - top).max(0.),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    /// A folder whose contents follow. `titled` if there is room for its name at the top.
    Frame { titled: bool },
    /// A file, or a folder too small to look inside.
    Block,
    /// Space that isn't in the tree. Its `node` means nothing.
    Hidden,
}

#[derive(Debug, Clone, Copy)]
pub struct Tile {
    pub node: usize,
    pub rect: Rect,
    pub shape: Shape,
}

/// Room for a folder's name.
pub const TITLE: f32 = 18.;
const BORDER: f32 = 2.;
/// Smaller than this on either side, a folder is drawn as one block.
const SMALLEST_FRAME: f32 = 10.;
/// Thinner than this, nothing would show.
const THINNEST: f32 = 0.6;

/// Tiles for the contents of `folder`, with each folder before its contents. `hidden` bytes get their own tile.
pub fn layout(tree: &Tree, folder: usize, hidden: u64, area: Rect) -> Vec<Tile> {
    let mut tiles = Vec::new();
    contents(tree, folder, hidden, area, &mut tiles);
    tiles
}

fn contents(tree: &Tree, folder: usize, hidden: u64, area: Rect, tiles: &mut Vec<Tile>) {
    let children = tree.largest_first(folder).into_iter();
    let mut items: Vec<_> = children.map(|c| (Some(c), tree.node(c).size)).collect();
    if hidden > 0 {
        let at = items.partition_point(|item| item.1 > hidden);
        items.insert(at, (None, hidden));
    }
    items.retain(|item| item.1 > 0);
    let sizes: Vec<_> = items.iter().map(|item| item.1).collect();
    for ((node, _), rect) in items.into_iter().zip(squarify(&sizes, area)) {
        if rect.w < THINNEST || rect.h < THINNEST {
            continue;
        }
        let Some(node) = node else {
            tiles.push(Tile {
                node: 0,
                rect,
                shape: Shape::Hidden,
            });
            continue;
        };
        if !tree.node(node).is_dir || rect.w.min(rect.h) < SMALLEST_FRAME {
            tiles.push(Tile {
                node,
                rect,
                shape: Shape::Block,
            });
            continue;
        }
        let titled = rect.w > 60. && rect.h > 2.5 * TITLE;
        tiles.push(Tile {
            node,
            rect,
            shape: Shape::Frame { titled },
        });
        let inside = rect.inset(BORDER, if titled { TITLE } else { BORDER });
        contents(tree, node, 0, inside, tiles);
    }
}

/// Rectangles filling `area`, one for each of `sizes`, which must be positive and largest first.
fn squarify(sizes: &[u64], mut area: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().map(|s| *s as f64).sum();
    let scale = area.w as f64 * area.h as f64 / total.max(1.);
    let areas: Vec<_> = sizes.iter().map(|s| *s as f64 * scale).collect();
    let mut rects = Vec::with_capacity(areas.len());
    let mut start = 0;
    while start < areas.len() {
        let side = area.w.min(area.h) as f64;
        // Grow the row while that makes its worst rectangle squarer.
        let (mut end, mut sum) = (start + 1, areas[start]);
        let mut worst = stretch(areas[start], areas[start], sum, side);
        while end < areas.len() {
            let next = stretch(areas[start], areas[end], sum + areas[end], side);
            if next > worst {
                break;
            }
            (worst, sum) = (next, sum + areas[end]);
            end += 1;
        }
        let across = area.w >= area.h;
        let long = if across { area.w } else { area.h };
        let thickness = match side > 0. {
            true => ((sum / side) as f32).min(long),
            false => 0.,
        };
        let mut along = 0.;
        for size in &areas[start..end] {
            let length = if sum > 0. { size / sum * side } else { 0. } as f32;
            rects.push(match across {
                true => Rect {
                    x: area.x,
                    y: area.y + along,
                    w: thickness,
                    h: length,
                },
                false => Rect {
                    x: area.x + along,
                    y: area.y,
                    w: length,
                    h: thickness,
                },
            });
            along += length;
        }
        if across {
            area.x += thickness;
            area.w -= thickness;
        } else {
            area.y += thickness;
            area.h -= thickness;
        }
        start = end;
    }
    rects
}

/// The longest side over the shortest, at worst, for a row holding `sum` along `side`.
fn stretch(largest: f64, smallest: f64, sum: f64, side: f64) -> f64 {
    let (side, sum) = (side * side, sum * sum);
    (side * largest / sum).max(sum / (side * smallest).max(1e-12))
}

/// The innermost tile at a point.
pub fn hit<'a>(
    tiles: impl IntoIterator<Item = &'a Tile, IntoIter: DoubleEndedIterator>,
    x: f32,
    y: f32,
) -> Option<&'a Tile> {
    let mut tiles = tiles.into_iter();
    tiles.rfind(|tile| tile.rect.contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browse::Entry;

    const AREA: Rect = Rect {
        x: 10.,
        y: 20.,
        w: 600.,
        h: 400.,
    };

    fn entry(name: String, is_dir: bool, size: u64) -> Entry {
        Entry {
            id: 0,
            name,
            is_dir,
            size,
            modified: None,
        }
    }

    #[test]
    fn areas_follow_sizes_and_fill_the_space() {
        // The example from the paper.
        let sizes = [6, 6, 4, 3, 2, 2, 1];
        let rects = squarify(&sizes, AREA);
        for (size, rect) in sizes.iter().zip(&rects) {
            let expected = *size as f32 / 24. * AREA.w * AREA.h;
            assert!((rect.w * rect.h - expected).abs() < 1., "{rect:?}");
            assert!(rect.w.max(rect.h) / rect.w.min(rect.h) < 3.1, "{rect:?}");
        }
        for (n, a) in rects.iter().enumerate() {
            assert!(a.x + a.w <= AREA.x + AREA.w + 0.01 && a.y + a.h <= AREA.y + AREA.h + 0.01);
            for b in &rects[n + 1..] {
                let overlaps =
                    |a: f32, al: f32, b: f32, bl: f32| a + al > b + 0.01 && b + bl > a + 0.01;
                assert!(!(overlaps(a.x, a.w, b.x, b.w) && overlaps(a.y, a.h, b.y, b.h)));
            }
        }
    }

    #[test]
    fn contents_stay_inside_their_folder() {
        let mut tree = Tree::default();
        let top = [
            entry("a".into(), true, 0),
            entry("empty".into(), true, 0),
            entry("b.txt".into(), false, 500),
        ];
        let folder = tree.add(0, &top)[0];
        let files: Vec<_> = (0..50)
            .map(|n| entry(format!("{n}"), false, 10 + n))
            .collect();
        tree.add(folder, &files);
        let tiles = layout(&tree, 0, 1000, AREA);
        let frame = tiles.iter().find(|t| t.node == folder).unwrap();
        assert_eq!(frame.shape, Shape::Frame { titled: true });
        let inside = |t: &&Tile| tree.node(t.node).parent == Some(folder);
        assert_eq!(tiles.iter().filter(inside).count(), 50);
        for tile in tiles.iter().filter(inside) {
            assert!(tile.rect.y >= frame.rect.y + TITLE - 0.01);
            assert!(tile.rect.x + tile.rect.w <= frame.rect.x + frame.rect.w);
        }
        let hidden = tiles.iter().filter(|t| t.shape == Shape::Hidden).count();
        assert_eq!(hidden, 1);
        let file = tiles.last().unwrap().rect;
        let found = hit(&tiles, file.x + file.w / 2., file.y + file.h / 2.).unwrap();
        assert_eq!(found.rect, file);
        assert!(hit(&tiles, 0., 0.).is_none());
    }

    #[test]
    fn a_large_phone_lays_out_quickly() {
        let mut tree = Tree::default();
        let folders: Vec<_> = (0..1000).map(|n| entry(format!("{n}"), true, 0)).collect();
        for folder in tree.add(0, &folders) {
            let files: Vec<_> = (0..60)
                .map(|n| entry(format!("{n}"), false, (n * 7919 + 13) % 1000 * 5000))
                .collect();
            tree.add(folder, &files);
        }
        let started = std::time::Instant::now();
        let tiles = layout(&tree, 0, 0, AREA);
        assert!(!tiles.is_empty());
        // Generous: this runs unoptimised, and perhaps on a busy machine.
        assert!(started.elapsed().as_millis() < 500);
    }
}
