
use smithay::{
    backend::{
        renderer::{damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    utils::{Rectangle, Transform},
};

use crate::cursor::RubixRenderElement;
use crate::RubixState;

pub fn init_winit(
    event_loop: &mut EventLoop<RubixState>,
    data: &mut RubixState,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut backend, winit) = winit::init()?;

    // TODO(winit dmabuf): winit never creates the zwp_linux_dmabuf_v1 global
    // (unlike udev's device_added). Nested-dev clients fall back to SHM,
    // which is fine for the winit dev backend; the udev backend is the
    // daily-driver path and does advertise the dmabuf global.

    let mode = Mode {
        size: backend.window_size(),
        refresh: 60_000,
    };

    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Smithay".into(),
            model: "Winit".into(),
            serial_number: "Unknown".into(),
        },
    );
    let _global = output.create_global::<RubixState>(&data.display_handle);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);

    data.space.map_output(&output, (0, 0));
    data.bind_output_monitor(&output);

    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    // XDG_SESSION_TYPE=wayland steers Chromium/Electron `auto` backend detection
    // onto Wayland -- it keys off the session type, not WAYLAND_DISPLAY.
    // SAFETY: edition 2024 marks set_var unsafe because concurrent env reads
    // from other threads would be UB. We set this once at startup, before any
    // client threads exist, so there is no concurrent access.
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &data.socket_name);
        std::env::set_var("XDG_SESSION_TYPE", "wayland");
    }

    let mut presented_once = false;
    event_loop.handle().insert_source(winit, move |event, _, data| {
        match event {
            WinitEvent::Resized { size, .. } => {
                output.change_current_state(
                    Some(Mode {
                        size,
                        refresh: 60_000,
                    }),
                    None,
                    None,
                    None,
                );
                data.lock_reconfigure();
            }
            WinitEvent::Input(event) => data.process_input_event(event),
            WinitEvent::Redraw => {
                let size = backend.window_size();
                let damage = Rectangle::from_size(size);

                data.step_animations();

                {
                    let (renderer, mut framebuffer) = backend.bind().unwrap();

                    // Z-order, top-to-bottom: overlay -> top -> ghosts -> tiled
                    // windows (space) -> bottom -> background. `render_output`'s
                    // helper (smithay::desktop::space::render_output) only has a
                    // slot for `custom_elements` rendered ABOVE the space -- no
                    // slot below it -- so a background layer passed that way
                    // would draw on top of every window (the classic inversion).
                    // Building one combined element list ourselves and driving
                    // `OutputDamageTracker` directly is the only way to get the
                    // wallpaper beneath the tiled windows.
                    let scale = 1.0_f64;

                    // winit is the dev backend: no HDR output, no capture, so
                    // the wallpaper is drawn plainly. An HDR image here is not
                    // tone-mapped (`tonemap: false`) -- the nested window has
                    // no colour pipeline to tone-map into.
                    let elements: Vec<RubixRenderElement<GlesRenderer>> =
                        crate::compose::compose_output_elements(
                            data,
                            renderer,
                            &output,
                            crate::compose::ComposeOptions {
                                scale,
                                space_mode: crate::rounding::SpaceMode::Fixed(
                                    crate::rounding::RoundMode::Plain,
                                ),
                                wrap: crate::compose::WrapMode::Sdr { tonemap: false },
                                include_wallpaper: true,
                                cursor: crate::compose::CursorMode::Global,
                                suppress_chrome: false,
                                include_tweens: true,
                            },
                        );

                    damage_tracker
                        .render_output(renderer, &mut framebuffer, 0, &elements, [0.1, 0.1, 0.1, 1.0])
                        .unwrap();
                }
                backend.submit(Some(&[damage])).unwrap();
                if !presented_once {
                    presented_once = true;
                    tracing::info!("startup: first frame presented on {} at {:.3}s", output.name(), crate::since_start());
                }

                // Service any screencopy captures now that this frame is
                // presented. Re-bind to reach the renderer (the earlier bind's
                // borrow ended with the render block); fulfill re-renders the
                // output into its own offscreen buffer, so the winit surface we
                // just submitted is untouched.
                if !data.pending_screencopy.is_empty() {
                    let (renderer, _fb) = backend.bind().unwrap();
                    crate::screencopy::fulfill_pending(data, renderer, &output);
                }

                crate::udev::send_frames(&data.space, &output, data.start_time.elapsed());
                crate::session_lock::send_lock_frames(data, &output, data.start_time.elapsed());

                data.space.refresh();
                data.popups.cleanup();
                let _ = data.display_handle.flush_clients();

                // Ask for redraw to schedule new frame.
                backend.window().request_redraw();
            }
            WinitEvent::CloseRequested => {
                data.loop_signal.stop();
            }
            _ => (),
        };
    })?;

    Ok(())
}
