//! A draggable desktop companion. Only regenerate its bitmap on a visible state change.
use super::app::ClientRuntime;
use std::time::{Duration, Instant};
use winit::{
    dpi::{LogicalSize, PhysicalPosition},
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::ActiveEventLoop,
    window::{Window, WindowLevel},
};

pub(super) struct Companion {
    pub window: Window,
    born: Instant,
    pressed: Option<Instant>,
    last: Option<(i32, bool, bool)>,
}

impl ClientRuntime {
    pub(super) fn sync_companion(&mut self, event_loop: &ActiveEventLoop, now: Instant) {
        if !self.settings.display.pet_enabled {
            self.companion = None;
            return;
        }
        if let Err(err) = self.paint_companion(event_loop, now) {
            self.settings.display.pet_enabled = false;
            self.companion = None;
            self.show_toast(format!("无法显示桌宠：{err}"));
        }
    }

    fn paint_companion(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: Instant,
    ) -> anyhow::Result<()> {
        let logical = self.settings.display.pet_scale_percent.clamp(25, 300) as f64 * 1.28;
        if self.companion.is_none() {
            let attrs = Window::default_attributes()
                .with_title("奥奇传说 · 桌宠")
                .with_visible(false)
                .with_active(false)
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_window_level(WindowLevel::AlwaysOnTop)
                .with_inner_size(LogicalSize::new(logical, logical));
            #[cfg(windows)]
            let attrs = {
                use winit::platform::windows::WindowAttributesExtWindows;
                attrs.with_skip_taskbar(true).with_undecorated_shadow(false)
            };
            let window = event_loop.create_window(attrs)?;
            if let Some(mon) = self.window.current_monitor() {
                let origin = mon.position();
                let dim = mon.size();
                let offset = ((logical + 24.) * mon.scale_factor()) as i32;
                window.set_outer_position(PhysicalPosition::new(
                    origin.x + (dim.width as i32 - offset).max(0),
                    origin.y + (dim.height as i32 - offset - 72).max(0),
                ));
            }
            self.companion = Some(Companion {
                window,
                born: now,
                pressed: None,
                last: None,
            });
        }
        let online = self.companion_connected();
        let pet = self.companion.as_mut().unwrap();
        let side = (logical * pet.window.scale_factor())
            .round()
            .clamp(32., 768.) as i32;
        let blink = now.saturating_duration_since(pet.born).as_millis() % 4500 >= 4330;
        let frame = (side, blink, online);
        if pet.last != Some(frame) {
            #[cfg(windows)]
            {
                let hwnd = super::app::extract_hwnd(&pet.window)
                    .ok_or_else(|| anyhow::anyhow!("桌宠窗口不可用"))?;
                let pixels = draw(side, blink, online);
                // SAFETY: pet.window owns this HWND on the winit event thread.
                unsafe {
                    aoqi_win32::layered::show_frame(hwnd, side, &pixels)?;
                }
            }
            #[cfg(not(windows))]
            anyhow::bail!("仅支持 Windows");
            if pet.last.is_none() {
                pet.window.set_visible(true);
            }
            if pet.last.map(|v| v.0) != Some(side) {
                self.logger.log_src(
                    aoqi_telemetry::LogLevel::Info,
                    "companion",
                    format!(
                        "桌宠图层已绘制 {side}x{side} visible={:?}",
                        pet.window.is_visible()
                    ),
                );
            }
            pet.last = Some(frame);
        }
        Ok(())
    }

    pub(super) fn companion_input(&mut self, event: WindowEvent) {
        let Some(pet) = self.companion.as_mut() else {
            return;
        };
        match event {
            WindowEvent::CloseRequested
            | WindowEvent::MouseInput {
                button: MouseButton::Right,
                state: ElementState::Pressed,
                ..
            } => {
                self.settings.display.pet_enabled = false;
                self.mark_tool_window_dirty();
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Pressed,
                ..
            } => {
                let now = Instant::now();
                if pet
                    .pressed
                    .replace(now)
                    .is_some_and(|t| now.duration_since(t) < Duration::from_millis(350))
                {
                    pet.pressed = None;
                    self.window.set_minimized(false);
                    self.window.focus_window();
                } else {
                    let _ = pet.window.drag_window();
                }
            }
            _ => {}
        }
    }
}

#[cfg(windows)]
fn draw(side: i32, blink: bool, online: bool) -> Vec<u8> {
    // Vector layers in a 128-unit design space, with coverage at the actual monitor DPI.
    let mut frame = vec![0u8; (side * side * 4) as usize];
    let k = side as f32 / 128.;
    let mut oval = |x: f32, y: f32, rx: f32, ry: f32, rgb: u32| {
        let (x, y, rx, ry) = (x * k, y * k, rx * k, ry * k);
        let color = [
            (rgb & 255) as f32,
            ((rgb >> 8) & 255) as f32,
            (rgb >> 16) as f32,
            255.,
        ];
        for j in ((y - ry - 1.) as i32).max(0)..((y + ry + 2.) as i32).min(side) {
            for i in ((x - rx - 1.) as i32).max(0)..((x + rx + 2.) as i32).min(side) {
                let d = ((i as f32 + 0.5 - x) / rx).hypot((j as f32 + 0.5 - y) / ry);
                let alpha = ((1. - d) * rx.min(ry) + 0.5).clamp(0., 1.);
                let start = ((j * side + i) * 4) as usize;
                for (c, b) in frame[start..start + 4].iter_mut().zip(color) {
                    *c = (b * alpha + *c as f32 * (1. - alpha)).round() as u8;
                }
            }
        }
    };
    let navy = 0x16264b;
    let white = 0xf0faff;
    let amber = 0xffba42;
    for x in [32., 96.] {
        oval(x, 30., 14., 21., navy);
        oval(x, 31., 10., 17., 0x66c9fd);
        oval(x, 32., 6., 10., 0xffadb1);
        oval(x, 109., 14., 8., navy);
        oval(x, 108., 11., 6., amber);
    }
    oval(64., 78., 46., 35., navy);
    oval(64., 79., 41., 30., 0x4281c4);
    oval(64., 84., 29., 24., white);
    oval(64., 56., 55., 39., navy);
    oval(64., 56., 51., 35., 0x82ddff);
    oval(64., 64., 47., 29., white);
    for x in [43., 85.] {
        oval(x, 56., 8., if blink { 1.8 } else { 11. }, navy);
        if !blink {
            oval(x - 2., 52., 3., 3., white);
            oval(x + 3., 61., 1.7, 1.7, 0x6dd4ff);
        }
        oval(64. + (x - 64.) * 1.48, 70., 7., 3., 0xffa5a5);
    }
    oval(64., 65., 5., 3., navy);
    oval(64., 26., 3., 10., amber);
    oval(64., 26., 9., 3., amber);
    oval(64., 92., 10., 10., navy);
    oval(64., 92., 7., 7., if online { 0x27e0a1 } else { amber });
    oval(62., 90., 2., 2., white);
    frame
}
