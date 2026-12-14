use super::*;

struct RipplePoint {
    x: f32,
    y: f32,
    sin: f32,
    cos: f32,
    fade: f32,
}

pub(crate) struct PromptRipple {
    started: Instant,
    geometry: Rc<RefCell<RippleGeometry>>,
}

#[derive(Default)]
struct RippleGeometry {
    size: (f32, f32),
    points: Vec<RipplePoint>,
}

impl RippleGeometry {
    fn resize(&mut self, width: f32, height: f32) {
        if self.size == (width, height) {
            return;
        }
        self.size = (width, height);
        self.points.clear();
        if width < 24. || height < 12. {
            return;
        }
        let step = 6.;
        let rows = ((height - 4.) / step).floor().max(1.) as usize;
        let columns = (width / step).floor() as usize;
        let x_offset = (width - columns.saturating_sub(1) as f32 * step) * 0.5;
        let y_offset = (height - (rows - 1) as f32 * step) * 0.5;
        let mid_row = (rows as f32 - 1.) * 0.5;
        self.points.reserve(rows * columns);
        for row in 0..rows {
            let wave_y = (row as f32 - mid_row) * 12.;
            for column in 0..columns {
                let x = column as f32 * step;
                let distance = (x - width * 0.5).hypot(wave_y);
                let (sin, cos) = (distance / 44. * TAU).sin_cos();
                self.points.push(RipplePoint {
                    x: x_offset + x,
                    y: y_offset + row as f32 * step,
                    sin,
                    cos,
                    fade: (x / 28.).min((width - x) / 28.).clamp(0., 1.),
                });
            }
        }
    }
}

impl Default for PromptRipple {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            geometry: Rc::default(),
        }
    }
}

impl Render for PromptRipple {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
        let animate = !reduced && window.is_window_active();
        let phase = if reduced {
            0.
        } else {
            self.started.elapsed().as_secs_f32()
        };
        let view = cx.entity_id();
        let geometry = self.geometry.clone();
        canvas(
            move |bounds, window, _| {
                let mut points = geometry.borrow_mut();
                points.resize(bounds.size.width.into(), bounds.size.height.into());
                if animate
                    && !points.points.is_empty()
                    && bounds.intersects(&window.content_mask().bounds)
                {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
                drop(points);
                geometry
            },
            move |bounds, geometry, window, _| {
                let (sin, cos) = (phase * 0.65 * TAU).sin_cos();
                for dot in &geometry.borrow().points {
                    let wave = dot.cos * cos + dot.sin * sin;
                    let strength = (0.5 + 0.5 * wave).powi(4) * dot.fade;
                    let (dot_size, alpha) = if strength > 0.78 {
                        (2.0, 0x32)
                    } else if strength > 0.54 {
                        (1.75, 0x24)
                    } else if strength > 0.31 {
                        (1.5, 0x18)
                    } else if strength > 0.13 {
                        (1.0, 0x0e)
                    } else {
                        continue;
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            bounds.origin
                                + point(px(dot.x - dot_size * 0.5), px(dot.y - dot_size * 0.5)),
                            size(px(dot_size), px(dot_size)),
                        ),
                        rgba(0xffffff00 | alpha),
                    ));
                }
            },
        )
        .size_full()
    }
}
