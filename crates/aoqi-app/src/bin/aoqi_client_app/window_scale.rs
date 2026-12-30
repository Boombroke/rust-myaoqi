//! Logical window size and egui zoom share a single scale. OS DPI is applied by
//! winit and egui-winit, not folded into the user's preference a second time.
use super::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
    TOOL_WINDOW_HEIGHT, TOOL_WINDOW_MIN_HEIGHT, TOOL_WINDOW_MIN_WIDTH, TOOL_WINDOW_WIDTH,
};
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::monitor::MonitorHandle;
use winit::window::Window;

#[derive(Clone, Copy)]
pub(super) enum WindowSizing {
    Game,
    Tools,
}

pub(super) struct Layout {
    pub size: LogicalSize<f64>,
    pub minimum: LogicalSize<f64>,
    pub zoom: f32,
}

impl WindowSizing {
    pub fn layout(self, percent: u32, monitor: Option<MonitorHandle>) -> Layout {
        let available = monitor.map(|m| m.size().to_logical::<f64>(m.scale_factor()));
        self.fit(percent, available)
    }

    fn fit(self, percent: u32, available: Option<LogicalSize<f64>>) -> Layout {
        let (w, h, min_w, min_h) = match self {
            Self::Game => (
                DEFAULT_WINDOW_WIDTH,
                DEFAULT_WINDOW_HEIGHT,
                MIN_WINDOW_WIDTH,
                MIN_WINDOW_HEIGHT,
            ),
            Self::Tools => (
                TOOL_WINDOW_WIDTH,
                TOOL_WINDOW_HEIGHT,
                TOOL_WINDOW_MIN_WIDTH,
                TOOL_WINDOW_MIN_HEIGHT,
            ),
        };
        let mut zoom = f64::from(percent.clamp(50, 300)) / 100.0;
        let mut height = h * zoom;
        if let Some(screen) = available {
            // Reserve room for the title bar, taskbar and resize frame.
            let safe_w = screen.width - 24.0;
            let safe_h = screen.height - 88.0;
            // Tools can scroll vertically, the game keeps its original aspect.
            let fit_h = if matches!(self, Self::Game) { h } else { min_h };
            zoom = zoom.min(safe_w / w).min(safe_h / fit_h).max(0.5);
            height = (h * zoom).min(safe_h).max(min_h * zoom);
        }
        Layout {
            size: LogicalSize::new(w * zoom, height),
            minimum: LogicalSize::new(min_w * zoom, min_h * zoom),
            zoom: zoom as f32,
        }
    }

    pub fn apply(self, percent: u32, window: &Window, ctx: &egui::Context) {
        let monitor = window.current_monitor();
        let layout = self.layout(percent, monitor.clone());
        ctx.set_zoom_factor(layout.zoom);
        window.set_min_inner_size(Some(layout.minimum));
        if !window.is_maximized() {
            let _ = window.request_inner_size(layout.size);
            if let (Some(screen), Ok(pos)) = (monitor, window.outer_position()) {
                let origin = screen.position();
                let bounds = screen.size();
                let size = window.outer_size();
                let bottom_gap = (48.0 * window.scale_factor()) as u32;
                let x = origin.x + bounds.width.saturating_sub(size.width) as i32;
                let y = origin.y + bounds.height.saturating_sub(size.height + bottom_gap) as i32;
                let clamped =
                    PhysicalPosition::new(pos.x.clamp(origin.x, x), pos.y.clamp(origin.y, y));
                if clamped != pos {
                    window.set_outer_position(clamped);
                }
            }
        }
        window.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_changes_window_and_input_scale_without_breaking_stage_aspect() {
        for percent in [50, 75, 100, 120, 150, 200, 300] {
            let game = WindowSizing::Game.fit(percent, None);
            let tools = WindowSizing::Tools.fit(percent, None);
            assert_eq!(game.zoom, percent as f32 / 100.0);
            assert_eq!(tools.zoom, game.zoom);
            assert_eq!(
                game.minimum.width,
                MIN_WINDOW_WIDTH * f64::from(percent) / 100.0
            );
            let aspect = game.size.width / (game.size.height - 38.0 * f64::from(game.zoom));
            assert!((aspect - 960.0 / 560.0).abs() < 1e-5);
            assert!((tools.size.width / f64::from(tools.zoom) - TOOL_WINDOW_WIDTH).abs() < 1e-4);
        }
    }

    #[test]
    fn large_preferences_fit_small_and_high_dpi_monitors() {
        for (w, h, dpi) in [(1366, 768, 1.0), (2560, 1600, 1.5), (1920, 1080, 2.0)] {
            let screen = winit::dpi::PhysicalSize::new(w, h).to_logical::<f64>(dpi);
            for kind in [WindowSizing::Game, WindowSizing::Tools] {
                let layout = kind.fit(300, Some(screen));
                assert!(layout.size.width <= screen.width - 23.9);
                assert!(layout.size.height <= screen.height - 87.9);
                assert!(layout.size.width >= layout.minimum.width);
                assert!(layout.size.height >= layout.minimum.height);
            }
        }
    }
}
