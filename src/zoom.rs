//! User zoom is relative to the current monitor's scale. Keep the native
//! surface in physical pixels and let Slint lay out and draw at the new DPI.
mod shortcuts;

use crate::{AppWindow, View};
use slint::{
    ComponentHandle, Window,
    platform::WindowEvent as SlintEvent,
    winit_030::{
        EventResult, WinitWindowAccessor, invoke_from_active_event_loop,
        winit::{
            event::{MouseScrollDelta, WindowEvent},
            keyboard::{Key, ModifiersState},
        },
    },
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const fn default_percent() -> i32 {
    100
}

fn bounded(percent: i32) -> i32 {
    percent.clamp(75, 150)
}

fn shortcut(key: &str, current: i32) -> Option<i32> {
    match key {
        "+" | "=" => Some(current + 10),
        "-" | "_" => Some(current - 10),
        "0" => Some(100),
        _ => None,
    }
}

#[derive(Default)]
struct Wheel {
    remainder: f64,
    last_notch: Option<(f64, Instant)>,
}

impl Wheel {
    // Trackpads can emit many fractional deltas in one gesture.
    fn steps(&mut self, delta: MouseScrollDelta, dpi: f32) -> i32 {
        let lines = match delta {
            // X11 can send a matching press/release pair for a single notch.
            MouseScrollDelta::LineDelta(_, y) if y.abs() >= 1. => {
                let direction = f64::from(y.signum());
                if let Some((last, time)) = self.last_notch.take()
                    && last == direction
                    && time.elapsed() < Duration::from_millis(12)
                {
                    return 0;
                }
                self.last_notch = Some((direction, Instant::now()));
                direction
            }
            MouseScrollDelta::LineDelta(_, y) => f64::from(y),
            MouseScrollDelta::PixelDelta(p) => p.y / f64::from(dpi) / 40.,
        };
        if lines * self.remainder < 0. {
            self.remainder = 0.;
        }
        self.remainder += lines;
        let steps = self.remainder.trunc();
        self.remainder -= steps;
        steps.clamp(-15., 15.) as i32
    }
}

#[derive(Clone)]
struct Scale {
    dpi: Rc<Cell<f32>>,
    cursor: Arc<Mutex<Option<WindowEvent>>>,
}

impl Scale {
    fn apply(&self, ui: &AppWindow, percent: i32) {
        let window = ui.window();
        let scale_factor = self.dpi.get() * (percent as f32 / 100.);
        if window.scale_factor() == scale_factor {
            return;
        }
        let physical = window.size();
        window.dispatch_event(SlintEvent::ScaleFactorChanged { scale_factor });
        if physical.width > 0 && physical.height > 0 {
            window.dispatch_event(SlintEvent::Resized {
                size: physical.to_logical(scale_factor),
            });
        }
        window.request_redraw();

        // Winit caches the pointer in logical coordinates until the next move.
        // Reproject the latest physical position once the input handler returns.
        let cursor = self.cursor.clone();
        let weak = ui.as_weak();
        let _ = invoke_from_active_event_loop(move |event_loop| {
            let event = cursor.lock().unwrap().clone();
            if let (Some(ui), Some(event)) = (weak.upgrade(), event) {
                let _ = ui.window().dispatch_winit_window_event(event_loop, &event);
            }
        });
    }
}

pub fn install(ui: &AppWindow, saved: i32) {
    // The native window may not exist yet. Winit resolves the monitor's DPI
    // (including any SLINT_SCALE_FACTOR override) when the event loop starts.
    let scale = Scale {
        dpi: Rc::new(Cell::new(ui.window().scale_factor())),
        cursor: Arc::default(),
    };
    let view = ui.global::<View>();
    let shortcuts = shortcuts::provider();
    view.set_shortcut_modifier(shortcuts.label().into());
    let mut initialized = false;

    let weak = ui.as_weak();
    let controller = scale.clone();
    let feedback = slint::Timer::default();
    view.on_change_zoom(move |requested| {
        let Some(ui) = weak.upgrade() else { return };
        let view = ui.global::<View>();
        let percent = bounded(requested);
        if view.get_zoom() != percent {
            view.set_zoom(percent);
            controller.apply(&ui, percent);
            view.invoke_persist();
            view.set_zoom_feedback(view.get_dialog().is_empty());
            let weak = ui.as_weak();
            feedback.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(1500),
                move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<View>().set_zoom_feedback(false);
                    }
                },
            );
        }
    });

    let weak = ui.as_weak();
    let mut modifiers = ModifiersState::empty();
    let mut wheel = Wheel::default();
    let follow_monitor = std::env::var_os("SLINT_SCALE_FACTOR").is_none();
    ui.window()
        .on_winit_window_event(move |window: &Window, event| {
            let Some(ui) = weak.upgrade() else {
                return EventResult::Propagate;
            };
            let view = ui.global::<View>();
            if !initialized {
                initialized = true;
                view.set_zoom(bounded(saved));
                scale.dpi.set(window.scale_factor());
                scale.apply(&ui, view.get_zoom());
            }
            match event {
                WindowEvent::CursorMoved { .. } => {
                    *scale.cursor.lock().unwrap() = Some(event.clone())
                }
                WindowEvent::CursorLeft { .. } => *scale.cursor.lock().unwrap() = None,
                WindowEvent::ScaleFactorChanged { scale_factor, .. } if follow_monitor => {
                    scale.dpi.set(*scale_factor as f32);
                    // Slint caches logical constraints, so update the new monitor's physical bounds.
                    window.with_winit_window(|w| {
                        w.set_min_inner_size(Some(slint::winit_030::winit::dpi::LogicalSize::new(
                            850., 620.,
                        )));
                    });
                    scale.apply(&ui, view.get_zoom());
                    return EventResult::PreventDefault;
                }
                WindowEvent::ModifiersChanged(m) => {
                    modifiers = m.state();
                    if !shortcuts.active(modifiers) {
                        wheel = Wheel::default();
                    }
                }
                WindowEvent::Focused(false) => {
                    modifiers = ModifiersState::empty();
                    wheel = Wheel::default();
                }
                // Handle shortcuts at the window boundary, including inside editors and dialogs.
                WindowEvent::KeyboardInput { event, .. } if shortcuts.active(modifiers) => {
                    let Key::Character(key) = event.logical_key.as_ref() else {
                        return EventResult::Propagate;
                    };
                    if shortcuts.closes_window(modifiers, key) {
                        if event.state.is_pressed() {
                            window.dispatch_event(SlintEvent::CloseRequested);
                        }
                        return EventResult::PreventDefault;
                    }
                    if let Some(next) = shortcut(key, view.get_zoom()) {
                        if event.state.is_pressed() {
                            view.invoke_change_zoom(next);
                        }
                        return EventResult::PreventDefault;
                    }
                }
                WindowEvent::MouseWheel { delta, .. } if shortcuts.active(modifiers) => {
                    let steps = wheel.steps(*delta, scale.dpi.get());
                    if steps != 0 {
                        view.invoke_change_zoom(view.get_zoom() + 5 * steps);
                    }
                    return EventResult::PreventDefault;
                }
                _ => {}
            }
            EventResult::Propagate
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::winit_030::winit::dpi::PhysicalPosition;

    #[test]
    fn shortcuts_and_limits() {
        assert_eq!(shortcut("=", 100), Some(110));
        assert_eq!(shortcut("+", 125), Some(135));
        assert_eq!(shortcut("-", 90), Some(80));
        assert_eq!(shortcut("0", 150), Some(100));
        assert_eq!(shortcut("t", 75), None);
        assert_eq!(bounded(72), 75);
        assert_eq!(bounded(175), 150);
    }

    #[test]
    fn fractional_wheel_deltas_accumulate_and_reverse() {
        let mut wheel = Wheel::default();
        let pixels = |y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., y));
        assert_eq!(wheel.steps(pixels(40.), 2.), 0);
        assert_eq!(wheel.steps(pixels(40.), 2.), 1);
        assert_eq!(wheel.steps(pixels(20.), 2.), 0);
        assert_eq!(wheel.steps(pixels(-80.), 2.), -1);
        assert_eq!(wheel.steps(MouseScrollDelta::LineDelta(0., 1.), 2.), 1);
        assert_eq!(wheel.steps(MouseScrollDelta::LineDelta(0., -2.), 1.), -1);
    }
}
