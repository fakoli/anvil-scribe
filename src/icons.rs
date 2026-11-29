//! Crisp Retina-sharp vector icons rendered natively with GPUI `canvas` + `PathBuilder`.
//!
//! Zero external SVGs, asset bundles, or emoji fallbacks. Every icon uses a
//! normalized `24x24` coordinate space scaled cleanly to `size_px` (typically 14–16px).

use std::f32::consts::TAU;

use gpui::{Bounds, Hsla, IntoElement, PathBuilder, Pixels, Point, Window, canvas, point, prelude::*, px};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Anvil,
    NewMemo,
    Gear,
    Copy,
    Check,
    Share,
    Mic,
    Stop,
    Waveform,
    Upload,
    Refresh,
    Trash,
    Sliders,
    Cpu,
    Sun,
    Info,
    Plus,
    Edit,
}

/// Renders an [`Icon`] at `size_px` with `color`.
pub fn icon(kind: Icon, size_px: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            paint_icon(kind, bounds, color, window);
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
}

struct Pen<'a> {
    bounds: Bounds<Pixels>,
    scale: f32,
    stroke_w: Pixels,
    color: Hsla,
    window: &'a mut Window,
}

impl<'a> Pen<'a> {
    fn new(bounds: Bounds<Pixels>, color: Hsla, window: &'a mut Window) -> Self {
        let side = f32::from(bounds.size.width.min(bounds.size.height));
        let scale = side / 24.0;
        let stroke_w = px((side / 14.0 * 1.45).clamp(1.25, 2.0));
        Self {
            bounds,
            scale,
            stroke_w,
            color,
            window,
        }
    }

    fn pt(&self, x: f32, y: f32) -> Point<Pixels> {
        point(
            self.bounds.left() + px(x * self.scale),
            self.bounds.top() + px(y * self.scale),
        )
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        let mut pb = PathBuilder::stroke(self.stroke_w);
        pb.move_to(self.pt(x1, y1));
        pb.line_to(self.pt(x2, y2));
        if let Ok(p) = pb.build() {
            self.window.paint_path(p, self.color);
        }
    }

    fn polyline(&mut self, pts: &[(f32, f32)], closed: bool) {
        if pts.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::stroke(self.stroke_w);
        pb.move_to(self.pt(pts[0].0, pts[0].1));
        for &(x, y) in &pts[1..] {
            pb.line_to(self.pt(x, y));
        }
        if closed {
            pb.close();
        }
        if let Ok(p) = pb.build() {
            self.window.paint_path(p, self.color);
        }
    }

    fn rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, filled: bool) {
        let r = r.min(w * 0.5).min(h * 0.5);
        let mut pb = if filled {
            PathBuilder::fill()
        } else {
            PathBuilder::stroke(self.stroke_w)
        };
        pb.move_to(self.pt(x + r, y));
        pb.line_to(self.pt(x + w - r, y));
        pb.curve_to(self.pt(x + w, y + r), self.pt(x + w, y));
        pb.line_to(self.pt(x + w, y + h - r));
        pb.curve_to(self.pt(x + w - r, y + h), self.pt(x + w, y + h));
        pb.line_to(self.pt(x + r, y + h));
        pb.curve_to(self.pt(x, y + h - r), self.pt(x, y + h));
        pb.line_to(self.pt(x, y + r));
        pb.curve_to(self.pt(x + r, y), self.pt(x, y));
        pb.close();
        if let Ok(p) = pb.build() {
            self.window.paint_path(p, self.color);
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, filled: bool) {
        let steps = 20;
        let mut pb = if filled {
            PathBuilder::fill()
        } else {
            PathBuilder::stroke(self.stroke_w)
        };
        for i in 0..steps {
            let angle = (i as f32 / steps as f32) * TAU;
            let p = self.pt(cx + r * angle.cos(), cy + r * angle.sin());
            if i == 0 {
                pb.move_to(p);
            } else {
                pb.line_to(p);
            }
        }
        pb.close();
        if let Ok(p) = pb.build() {
            self.window.paint_path(p, self.color);
        }
    }

    fn arc(&mut self, cx: f32, cy: f32, r: f32, start_deg: f32, end_deg: f32, steps: usize) {
        let mut pb = PathBuilder::stroke(self.stroke_w);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let deg = start_deg + (end_deg - start_deg) * t;
            let rad = deg.to_radians();
            let p = self.pt(cx + r * rad.cos(), cy + r * rad.sin());
            if i == 0 {
                pb.move_to(p);
            } else {
                pb.line_to(p);
            }
        }
        if let Ok(p) = pb.build() {
            self.window.paint_path(p, self.color);
        }
    }
}

fn paint_icon(kind: Icon, bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let mut pen = Pen::new(bounds, color, window);
    match kind {
        Icon::Anvil => {
            pen.polyline(
                &[
                    (4.0, 8.0),
                    (20.0, 8.0),
                    (18.0, 12.0),
                    (15.0, 12.0),
                    (17.0, 18.0),
                    (7.0, 18.0),
                    (9.0, 12.0),
                    (6.0, 12.0),
                ],
                true,
            );
            pen.line(2.0, 8.0, 6.0, 8.0);
            pen.line(5.0, 20.0, 19.0, 20.0);
        }
        Icon::NewMemo => {
            // Square-and-pencil compose mark
            pen.polyline(
                &[(12.0, 4.5), (5.0, 4.5), (5.0, 19.5), (19.5, 19.5), (19.5, 12.5)],
                false,
            );
            pen.polyline(
                &[(17.5, 3.5), (20.5, 6.5), (12.0, 15.0), (9.0, 15.5), (9.5, 12.5)],
                true,
            );
        }
        Icon::Gear => {
            pen.circle(12.0, 12.0, 3.2, false);
            pen.circle(12.0, 12.0, 6.6, false);
            for i in 0..8 {
                let rad = (i as f32 * 45.0).to_radians();
                let x1 = 12.0 + 6.6 * rad.cos();
                let y1 = 12.0 + 6.6 * rad.sin();
                let x2 = 12.0 + 9.4 * rad.cos();
                let y2 = 12.0 + 9.4 * rad.sin();
                pen.line(x1, y1, x2, y2);
            }
        }
        Icon::Copy => {
            pen.rounded_rect(9.0, 9.0, 11.0, 11.5, 2.2, false);
            pen.polyline(
                &[(15.0, 9.0), (15.0, 5.0), (4.5, 5.0), (4.5, 15.5), (9.0, 15.5)],
                false,
            );
        }
        Icon::Check => {
            pen.polyline(&[(4.5, 12.5), (9.5, 17.5), (19.5, 6.5)], false);
        }
        Icon::Share => {
            // Classic Apple arrow-up-out-of-box
            pen.line(12.0, 3.5, 12.0, 14.5);
            pen.polyline(&[(8.0, 7.5), (12.0, 3.5), (16.0, 7.5)], false);
            pen.polyline(
                &[(8.5, 10.5), (5.0, 10.5), (5.0, 20.0), (19.0, 20.0), (19.0, 10.5), (15.5, 10.5)],
                false,
            );
        }
        Icon::Mic => {
            pen.rounded_rect(9.0, 3.5, 6.0, 10.5, 3.0, false);
            pen.arc(12.0, 11.5, 6.0, 0.0, 180.0, 14);
            pen.line(12.0, 17.5, 12.0, 21.0);
            pen.line(8.5, 21.0, 15.5, 21.0);
        }
        Icon::Stop => {
            pen.rounded_rect(6.0, 6.0, 12.0, 12.0, 2.5, true);
        }
        Icon::Waveform => {
            pen.line(4.0, 10.0, 4.0, 14.0);
            pen.line(8.0, 7.0, 8.0, 17.0);
            pen.line(12.0, 4.0, 12.0, 20.0);
            pen.line(16.0, 7.5, 16.0, 16.5);
            pen.line(20.0, 10.0, 20.0, 14.0);
        }
        Icon::Upload => {
            pen.line(12.0, 15.0, 12.0, 4.5);
            pen.polyline(&[(8.0, 8.5), (12.0, 4.5), (16.0, 8.5)], false);
            pen.polyline(&[(4.5, 15.0), (4.5, 19.5), (19.5, 19.5), (19.5, 15.0)], false);
        }
        Icon::Refresh => {
            pen.arc(12.0, 12.0, 7.2, -55.0, 255.0, 20);
            pen.polyline(&[(14.2, 3.8), (16.8, 6.4), (13.2, 8.2)], false);
        }
        Icon::Trash => {
            pen.line(4.5, 6.5, 19.5, 6.5);
            pen.polyline(&[(9.0, 6.5), (9.5, 4.0), (14.5, 4.0), (15.0, 6.5)], false);
            pen.polyline(
                &[(6.5, 6.5), (7.3, 19.5), (16.7, 19.5), (17.5, 6.5)],
                false,
            );
            pen.line(10.2, 10.0, 10.2, 16.2);
            pen.line(13.8, 10.0, 13.8, 16.2);
        }
        Icon::Sliders => {
            pen.line(4.0, 7.0, 20.0, 7.0);
            pen.circle(9.0, 7.0, 2.0, true);
            pen.line(4.0, 12.0, 20.0, 12.0);
            pen.circle(15.5, 12.0, 2.0, true);
            pen.line(4.0, 17.0, 20.0, 17.0);
            pen.circle(10.5, 17.0, 2.0, true);
        }
        Icon::Cpu => {
            pen.rounded_rect(7.0, 7.0, 10.0, 10.0, 1.8, false);
            pen.rounded_rect(10.0, 10.0, 4.0, 4.0, 0.8, true);
            for offset in [9.5, 14.5] {
                pen.line(offset, 3.5, offset, 7.0);
                pen.line(offset, 17.0, offset, 20.5);
                pen.line(3.5, offset, 7.0, offset);
                pen.line(17.0, offset, 20.5, offset);
            }
        }
        Icon::Sun => {
            pen.circle(12.0, 12.0, 4.2, false);
            for i in 0..8 {
                let rad = (i as f32 * 45.0).to_radians();
                pen.line(
                    12.0 + 6.8 * rad.cos(),
                    12.0 + 6.8 * rad.sin(),
                    12.0 + 9.5 * rad.cos(),
                    12.0 + 9.5 * rad.sin(),
                );
            }
        }
        Icon::Info => {
            pen.circle(12.0, 12.0, 8.5, false);
            pen.circle(12.0, 8.2, 1.0, true);
            pen.line(12.0, 11.2, 12.0, 16.2);
        }
        Icon::Plus => {
            pen.line(12.0, 5.0, 12.0, 19.0);
            pen.line(5.0, 12.0, 19.0, 12.0);
        }
        Icon::Edit => {
            pen.polyline(
                &[(16.5, 4.0), (20.0, 7.5), (9.0, 18.5), (5.0, 19.5), (6.0, 15.5)],
                true,
            );
            pen.line(14.0, 6.5, 17.5, 10.0);
        }
    }
}
