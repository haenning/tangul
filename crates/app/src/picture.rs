//! Small pictures that tell the rows of a list apart: the kind of result a bookmark
//! shows, and a board's layout.

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::*;
use tangul_core::board::{Row, Tile, rows};
use tangul_core::chart::ChartStyle;

use crate::theme::result_color;

const WIDTH: f32 = 38.;
const HEIGHT: f32 = 32.;
/// Rows of a board drawn at most; more would be too thin to see.
const BOARD_ROWS: usize = 4;

fn frame(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex_none()
        .w(px(WIDTH))
        .h(px(HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
}

/// The kind of result: the table (`None`) or a chart, in its color.
pub fn result(style: Option<ChartStyle>, cx: &App) -> impl IntoElement {
    let color = result_color(style, cx);
    frame(cx).child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| paint(style, color, bounds, window),
        )
        .w(px(24.))
        .h(px(18.)),
    )
}

/// The line of the pictures of lines and areas, as parts of the width and height.
const LINE: [(f32, f32); 5] = [
    (0., 0.75),
    (0.27, 0.42),
    (0.5, 0.62),
    (0.75, 0.12),
    (1., 0.3),
];
const BARS: [f32; 5] = [0.45, 0.72, 0.34, 0.9, 0.6];

fn paint(style: Option<ChartStyle>, color: Hsla, bounds: Bounds<Pixels>, window: &mut Window) {
    let at = |x: f32, y: f32| bounds.origin + point(bounds.size.width * x, bounds.size.height * y);
    let mut block = |x: f32, y: f32, right: f32, bottom: f32, color: Hsla| {
        window.paint_quad(fill(
            Bounds::from_corners(at(x, y), at(right, bottom)),
            color,
        ))
    };
    match style {
        None => {
            for (y, strength) in [(0.05, 1.), (0.42, 0.5), (0.79, 0.5)] {
                let color = color.opacity(strength);
                block(0., y, 0.28, y + 0.14, color);
                block(0.4, y, 1., y + 0.14, color);
            }
        }
        Some(ChartStyle::Bars | ChartStyle::StackedBars) => {
            for (i, height) in BARS.into_iter().enumerate() {
                let x = i as f32 * 0.21;
                let top = 1. - height;
                if style == Some(ChartStyle::StackedBars) {
                    let middle = top + height * 0.45;
                    block(x, top, x + 0.15, middle, color.opacity(0.5));
                    block(x, middle, x + 0.15, 1., color);
                } else {
                    block(x, top, x + 0.15, 1., color);
                }
            }
        }
        Some(ChartStyle::Line | ChartStyle::Area | ChartStyle::StackedArea) => {
            if style != Some(ChartStyle::Line) {
                let mut area = PathBuilder::fill();
                area.move_to(at(0., 1.));
                for (x, y) in LINE {
                    area.line_to(at(x, y));
                }
                area.line_to(at(1., 1.));
                area.close();
                if let Ok(area) = area.build() {
                    window.paint_path(area, color.opacity(0.35));
                }
            }
            let mut line = PathBuilder::stroke(px(2.));
            line.move_to(at(LINE[0].0, LINE[0].1));
            for (x, y) in &LINE[1..] {
                line.line_to(at(*x, *y));
            }
            if let Ok(line) = line.build() {
                window.paint_path(line, color);
            }
        }
    }
}

/// A board's first rows as they are laid out, each tile in its result's color.
pub fn board(tiles: &[Tile], cx: &App) -> impl IntoElement {
    let block = |i: usize| {
        let style = tiles[i].view.map(|v| v.style);
        div()
            .flex_1()
            .rounded(px(1.5))
            .bg(result_color(style, cx).opacity(if style.is_none() { 0.5 } else { 0.85 }))
    };
    frame(cx).child(v_flex().w(px(28.)).h(px(22.)).gap(px(2.)).children(
        rows(tiles).into_iter().take(BOARD_ROWS).map(|row| {
            let line = h_flex().flex_1().items_stretch().gap(px(2.));
            match row {
                Row::Full(i) => line.child(block(i)),
                Row::Halves(i, Some(next)) => line.child(block(i)).child(block(next)),
                Row::Halves(i, None) => line.child(block(i)).child(div().flex_1()),
            }
        }),
    ))
}
