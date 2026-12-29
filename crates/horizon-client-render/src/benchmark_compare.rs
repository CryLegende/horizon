//! A graphics benchmark suggestion's two pictures over each other, with a slider that moves the
//! line between them: without it on the left, with it on the right.

use winit::keyboard::KeyCode;

use crate::{
    hud::{Blend, HudAtlas, HudBatch, rgba},
    lang,
    text::Text,
    ui,
};

/// How far a Left or Right press moves the line.
const STEP: f32 = 0.05;

pub struct Compare {
    /// The dynamic textures holding the pictures, without and with the change.
    pub textures: [u32; 2],
    /// The pictures' size in pixels.
    pub size: [u32; 2],
    pub title: String,
    pub split: f32,
    pub dragging: bool,
}

struct Layout {
    /// The picture: x, y, width, height.
    picture: [f32; 4],
    slider: (f32, f32, f32),
    done: (f32, f32, f32),
}

impl Compare {
    pub fn new(textures: [u32; 2], size: [u32; 2], title: String) -> Self {
        Self {
            textures,
            size,
            title,
            split: 0.5,
            dragging: false,
        }
    }

    fn layout(&self, (w, h): (f32, f32)) -> Layout {
        let [pw, ph] = self.size.map(|v| v.max(1) as f32);
        let scale = (w / pw).min((h - 66.0).max(1.0) / ph);
        let (iw, ih) = (pw * scale, ph * scale);
        let sw = (w - 20.0).min(200.0);
        Layout {
            picture: [(w - iw) / 2.0, 18.0, iw, ih],
            slider: ((w - sw) / 2.0, h - 46.0, sw),
            done: ((w - 100.0) / 2.0, h - 23.0, 100.0),
        }
    }

    pub(crate) fn draw(&self, batch: &mut HudBatch, atlas: &HudAtlas, cursor: (f32, f32)) {
        let (w, h) = (batch.width, batch.height);
        let l = self.layout((w, h));
        batch.fill(atlas, 0.0, 0.0, w, h, rgba(0, 0, 0, 255));
        let [x, y, iw, ih] = l.picture;
        // Each picture's part: the columns from `from` to `to`, as fractions of its width.
        for (texture, from, to) in [
            (self.textures[0], 0.0, self.split),
            (self.textures[1], self.split, 1.0),
        ] {
            let (left, right) = (x + iw * from, x + iw * to);
            let corners = [[left, y], [right, y], [right, y + ih], [left, y + ih]];
            let uvs = [[from, 0.0], [to, 0.0], [to, 1.0], [from, 1.0]];
            let start = batch.vertices.len();
            for [a, b, c] in [[0, 1, 2], [0, 2, 3]] {
                batch.textured_triangle(
                    [corners[a], corners[b], corners[c]],
                    [uvs[a], uvs[b], uvs[c]],
                    [u32::MAX; 3],
                );
            }
            batch.blend_since(start, Blend::DynamicTexture(texture));
        }
        batch.fill(atlas, x + iw * self.split - 0.5, y, 1.0, ih, u32::MAX);
        ui::centered_text(
            batch,
            atlas,
            &Text::literal(self.title.clone()),
            0.0,
            5.0,
            w,
            u32::MAX,
        );
        for (name, at) in [("Before", x), ("After", x + iw - 60.0)] {
            ui::centered_text(
                batch,
                atlas,
                &Text::literal(lang::get(name)),
                at,
                y + 4.0,
                60.0,
                u32::MAX,
            );
        }
        let (sx, sy, sw) = l.slider;
        ui::slider(
            batch,
            atlas,
            sx,
            sy,
            sw,
            &Text::literal(lang::get("Before and after")),
            self.split,
            over(cursor, l.slider) || self.dragging,
            true,
            self.dragging,
        );
        let (dx, dy, dw) = l.done;
        crate::widgets::declare_action(crate::widgets::Action::Back, [dx, dy, dw, 20.0], true);
        ui::button(
            batch,
            atlas,
            dx,
            dy,
            dw,
            20.0,
            &Text::literal(lang::get_or("gui.done", "Done")),
            true,
            over(cursor, l.done),
        );
    }

    /// A press, or a drag with `drag`, at `cursor`. True: Done was pressed.
    pub(crate) fn click(&mut self, cursor: (f32, f32), size: (f32, f32), drag: bool) -> bool {
        let l = self.layout(size);
        let (x, _, sw) = l.slider;
        if !drag {
            if over(cursor, l.done) {
                return true;
            }
            self.dragging = over(cursor, l.slider);
        }
        let [px, py, iw, ih] = l.picture;
        // The line follows the slider, or the pointer dragged across the picture.
        if self.dragging {
            self.split = ui::slider_value(x, sw, cursor.0);
        } else if (px..=px + iw).contains(&cursor.0) && (py..=py + ih).contains(&cursor.1) {
            self.split = ((cursor.0 - px) / iw).clamp(0.0, 1.0);
        }
        false
    }

    /// True: the key closes the comparison.
    pub(crate) fn key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::ArrowLeft => self.split = (self.split - STEP).max(0.0),
            KeyCode::ArrowRight => self.split = (self.split + STEP).min(1.0),
            KeyCode::Escape | KeyCode::Enter => return true,
            _ => {}
        }
        false
    }
}

fn over(cursor: (f32, f32), (x, y, w): (f32, f32, f32)) -> bool {
    (x..x + w).contains(&cursor.0) && (y..y + 20.0).contains(&cursor.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_across_the_picture_moves_the_line_and_done_closes() {
        let mut compare = Compare::new([1, 2], [1280, 720], String::new());
        let size = (320.0, 246.0);
        // The picture is 320 by 180, from y 18.
        assert!(!compare.click((80.0, 100.0), size, false));
        assert!((compare.split - 0.25).abs() < 1e-6);
        assert!(!compare.click((240.0, 100.0), size, true));
        assert!((compare.split - 0.75).abs() < 1e-6);
        assert!(compare.click((160.0, 233.0), size, false));
    }
}
