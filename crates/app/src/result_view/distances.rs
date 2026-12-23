//! A distance plot (`tangul_assist::vector::Plot`): the distances from one row on
//! one axis, true distances without a projection. The nearest neighbors and the
//! random sample in their own colors, the neighbors optional (they make the slice
//! look more related than it is), a histogram above the dots.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tangul_assist::vector::Plot;

use super::ResultView;

/// Bars of the histogram.
const BINS: usize = 60;
/// Labels on the axis.
const TICKS: usize = 5;
/// Room left and right of the axis, for the end labels.
const MARGIN: f32 = 24.;
const DOT: f32 = 4.;

/// What is drawn of a plot.
#[derive(Clone, Copy)]
pub(super) struct PlotOptions {
    pub neighbors: bool,
    pub log: bool,
}

/// The plot, with its options above it.
pub(super) fn render(
    plot: &Plot,
    options: PlotOptions,
    cx: &mut Context<ResultView>,
) -> AnyElement {
    let theme = cx.theme();
    let colors = crate::theme::chart_colors(2, cx);
    let (near, sample) = (colors[0], colors[1]);
    let neighbors = plot.points.iter().filter(|p| p.neighbor).count();
    let sampled = plot.points.len() - neighbors;
    let metric = plot.metric.map_or("distance", |m| m.label());
    let legend = |id: &'static str, color: Hsla, text: String| {
        h_flex()
            .id(id)
            .test_support()
            .gap_1()
            .items_center()
            .child(div().size(px(DOT * 2.)).rounded_full().bg(color))
            .child(text)
    };
    let range = plot.range(options.neighbors);
    let ticks = Plot::ticks(range, options.log, TICKS);
    let bar = h_flex()
        .px_2()
        .py_1()
        .gap_3()
        .flex_wrap()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .text_xs()
        .child(
            div()
                .text_color(theme.muted_foreground)
                .child(format!("{metric} from the row")),
        )
        .child(legend("plot-sample", sample, format!("{sampled} sampled")))
        .when(options.neighbors, |bar| {
            bar.child(legend("plot-near", near, format!("{neighbors} nearest")))
        })
        .child(div().flex_1())
        .child(
            Button::new("plot-neighbors")
                .label("Nearest neighbors")
                .xsmall()
                .ghost()
                .selected(options.neighbors)
                .tooltip("They make the sample look more related than it is")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plot_options.neighbors = !this.plot_options.neighbors;
                    cx.notify();
                })),
        )
        .child(
            Button::new("plot-log")
                .label("Log axis")
                .xsmall()
                .ghost()
                .selected(options.log)
                .tooltip("Spreads the near distances, squeezes the far ones")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plot_options.log = !this.plot_options.log;
                    cx.notify();
                })),
        )
        .child(
            Button::new("plot-table")
                .label("Table")
                .xsmall()
                .ghost()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plot_table = true;
                    cx.notify();
                })),
        );
    let histogram = plot.histogram(options.neighbors, options.log, BINS);
    let points: Vec<(f64, bool, usize)> = plot
        .shown(options.neighbors)
        .map(|p| {
            (
                Plot::position(p.distance, range, options.log),
                p.neighbor,
                p.row,
            )
        })
        .collect();
    let (bars, axis) = (theme.muted_foreground.opacity(0.3), theme.border);
    let drawing = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let inner = (w - 2. * MARGIN).max(1.);
            let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
            // The histogram above, the dots below, the axis under them.
            let (hist_bottom, strip_top, strip_bottom) = (h * 0.5, h * 0.58, h - 4.);
            let most = histogram.iter().copied().max().unwrap_or(1).max(1) as f32;
            let bin = inner / histogram.len() as f32;
            for (i, &n) in histogram.iter().enumerate().filter(|(_, n)| **n > 0) {
                let top = hist_bottom - (n as f32 / most) * (hist_bottom - 4.);
                let x = MARGIN + i as f32 * bin;
                window.paint_quad(fill(
                    Bounds::from_corners(at(x, top), at(x + (bin - 1.).max(1.), hist_bottom)),
                    bars,
                ));
            }
            window.paint_quad(fill(
                Bounds::from_corners(at(MARGIN, h - 1.), at(MARGIN + inner, h)),
                axis,
            ));
            // The sample first, the neighbors over it.
            for neighbor_pass in [false, true] {
                for &(pos, neighbor, row) in points.iter().filter(|p| p.1 == neighbor_pass) {
                    let x = MARGIN + pos as f32 * inner;
                    let y = strip_top + jitter(row) * (strip_bottom - strip_top - DOT);
                    let color = if neighbor { near } else { sample };
                    window.paint_quad(
                        fill(
                            Bounds::new(at(x - DOT / 2., y), size(px(DOT), px(DOT))),
                            color,
                        )
                        .corner_radii(px(DOT / 2.)),
                    );
                }
            }
        },
    )
    .size_full();
    let labels = div()
        .mx(px(MARGIN))
        .relative()
        .h(px(18.))
        .children(ticks.into_iter().map(|(pos, label)| {
            div()
                .absolute()
                .top_0()
                .left(relative(pos as f32))
                .w(px(0.))
                .flex()
                .justify_center()
                .child(div().whitespace_nowrap().child(label))
        }));
    v_flex()
        .id("distance-plot")
        .test_support()
        .size_full()
        .child(bar)
        .child(div().flex_1().min_h_0().p_2().child(drawing))
        .child(
            div()
                .pb_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(labels),
        )
        .into_any_element()
}

/// Above the table of a result that is a distance plot: back to the plot.
pub(super) fn render_back(cx: &mut Context<ResultView>) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(theme.border)
        .child(
            Button::new("plot-show")
                .label("Distance plot")
                .xsmall()
                .ghost()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plot_table = false;
                    cx.notify();
                })),
        )
        .into_any_element()
}

/// Where a row's dot sits across the strip (0 to 1): the same on every frame,
/// so dots don't move, spread so they overlap less.
fn jitter(row: usize) -> f32 {
    let x = (row as u64).wrapping_mul(2_654_435_761) % 1000;
    x as f32 / 1000.
}
