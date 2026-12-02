use smithay::desktop::Window;
use crate::{
    grabs::resize_grab,
    model::{geometry::Rect, tiling::SplitDirection},
    state::ClientState,
    RubixState,
};
use smithay::{
    backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    reexports::wayland_server::{
        protocol::{wl_buffer, wl_surface::WlSurface},
        Client,
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            get_parent, is_sync_subsurface, with_states, CompositorClientState, CompositorHandler,
            CompositorState, SurfaceAttributes,
        },
        shm::{ShmHandler, ShmState},
    },
    xwayland::XWaylandClientData,
};

use super::{layer_shell, xdg_shell};

impl CompositorHandler for RubixState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // XWayland's client is created by smithay's own machinery and carries
        // `XWaylandClientData`, not our `ClientState`, so check it first. All
        // other clients connect through the listening socket with `ClientState`.
        if let Some(state) = client.get_data::<XWaylandClientData>() {
            return &state.compositor_state;
        }
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);

        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }

        // A title or app id change arrives with a commit of the window's surface;
        // only worth a layer re-check when some layer matches on one of them.
        if self.config.bindings.layers_watch_identity()
            && self.seat.get_keyboard().and_then(|k| k.current_focus()).and_then(|t| t.surface()).as_ref() == Some(surface)
        {
            self.layers_dirty = true;
        }

        // The DnD icon surface re-attaches its buffer like any other surface
        // as the drag progresses, each time reporting where the new buffer
        // sits relative to the old one (`buffer_delta`). Accumulate it into
        // the tracked offset so the icon holds its position under the cursor
        // instead of drifting -- same trick anvil uses (anvil/src/shell/mod.rs).
        if let Some(icon) = self.dnd_icon.as_mut() {
            if &icon.surface == surface {
                let delta = with_states(surface, |states| {
                    states.cached_state.get::<SurfaceAttributes>().current().buffer_delta.take()
                })
                .unwrap_or_default();
                icon.offset += delta;
            }
        }

        if !is_sync_subsurface(surface) {
            // First buffer commit for a staged (unmapped) toplevel: this is the
            // point a client actually "maps" -- promote it into the model now,
            // running exactly what `new_toplevel` used to do eagerly at creation
            // time. A client that creates a toplevel and never attaches a buffer
            // (e.g. a headless clipboard reader grabbing the selection) never
            // reaches this path and leaves no trace.
            let unmapped_id = self.unmapped_id_for_surface(&root);
            if let Some(id) = unmapped_id {
                let has_buffer =
                    with_renderer_surface_state(&root, |s| s.buffer().is_some()).unwrap_or(false);
                if has_buffer {
                    let window = self.unmapped.remove(&id).unwrap();
                    self.windows.insert(id, window);

                    // A window that asked for fullscreen before its first commit
                    // is already recorded as fullscreen, and fullscreen windows
                    // live outside the grid -- adding it here would hand it a
                    // tile slot it must not have.
                    if !self.fullscreen_windows.contains(&id) {
                        // Window placement rules (`[[rule]]`, see
                        // `Config::window_placement_for`) can pin a matching
                        // window to another output and/or an exact grid slot --
                        // the Rubix equivalent of `awful.rules` moving a client
                        // to another screen and tag. No match resolves to an
                        // all-`None` placement, which falls straight through to
                        // the pre-existing behaviour below.
                        let (app_id, title) = self.window_identity(id);
                        let placement = self.config.window_placement_for(app_id.as_deref(), title.as_deref());
                        let ruled_monitor_id = placement
                            .output
                            .as_deref()
                            .and_then(|name| self.config.outputs.iter().position(|o| o.name == name))
                            .map(|i| i as u32)
                            .filter(|mid| self.workspace.monitor(*mid).is_some());

                        if let Some(monitor_id) = ruled_monitor_id {
                            // Split the DESTINATION monitor's own focused window
                            // (not necessarily the one holding keyboard focus),
                            // computed the same way `move_focused_window_to_monitor`
                            // does for a non-active monitor -- `window_rect` is no
                            // help here, it's scoped to the active monitor only.
                            let direction = self
                                .workspace
                                .monitor(monitor_id)
                                .and_then(|monitor| {
                                    let bounds = self.output_bounds_for(monitor.id)?;
                                    let active = monitor.active_window()?;
                                    monitor
                                        .compute_layout(bounds, self.config.outer_gap, self.config.inner_gap)
                                        .into_iter()
                                        .find(|(wid, _)| *wid == active)
                                        .map(|(_, rect)| rect)
                                })
                                .map(Rect::longer_axis)
                                .unwrap_or(SplitDirection::Horizontal);
                            let dest_focused = self.workspace.monitor(monitor_id).and_then(|m| m.active_window());

                            if let Some(monitor) = self.workspace.monitor_mut(monitor_id) {
                                let placed_at_slot = match (placement.column, placement.row) {
                                    // A rule names a screen slot, so offset it into the centered band.
                                    (Some(col), Some(row)) => {
                                        let col = monitor.band().start + col;
                                        monitor.add_window_at_slot(col, row, id)
                                    }
                                    _ => false,
                                };
                                if !placed_at_slot {
                                    monitor.add_window(direction, id, dest_focused.unwrap_or(0));
                                }
                            }
                        } else {
                            let focused_id = self.focused_window_id();
                            let direction = focused_id
                                .and_then(|fid| self.window_rect(fid))
                                .map(Rect::longer_axis)
                                .unwrap_or(SplitDirection::Horizontal);
                            if let Some(monitor) = self.workspace.active_monitor_mut() {
                                monitor.add_window(direction, id, focused_id.unwrap_or(0));
                            }
                        }
                    }
                    self.apply_layout();
                    // Focus follows spawn: name the new id directly. The model is
                    // focus-agnostic, so focus_active_window would re-derive the
                    // group's top leaf and never land on the window we just mapped.
                    self.focus_by_id(id);
                    self.ipc_dirty = true;
                    tracing::info!(
                        "toplevel mapped -> window {id} ({} tracked, {} mapped in space)",
                        self.windows.len(),
                        self.space.elements().count(),
                    );
                }
            }

        };

        // Resolved once, after any first-buffer promotion above has registered it.
        let window = self.window_id_for_surface(&root).and_then(|id| self.windows.get(&id)).cloned();
        if !is_sync_subsurface(surface) {
            if let Some(window) = window.as_ref().filter(|w| w.toplevel().is_some()) {
                window.on_commit();
            }
        }
        let toplevel_window =
            window.clone().filter(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface));

        xdg_shell::handle_commit(&mut self.popups, toplevel_window.as_ref(), surface);
        if layer_shell::handle_commit(&self.space, surface) {
            // A bar committed; if it changed the reserved area (exclusive zone),
            // reflow tiled windows into the new bounds -- once per change, not
            // every repaint frame.
            // reserved_bounds tracks only the active monitor's exclusive zone
            // for now -- a bar reflow on a non-active monitor is a known
            // multi-monitor follow-up, not addressed in this stage.
            let bounds = self.workspace.active_monitor().and_then(|m| self.output_bounds_for(m.id));
            if bounds != self.reserved_bounds {
                self.reserved_bounds = bounds;
                self.apply_layout();
            }
            // A layer surface committed; if it asked for keyboard interactivity
            // (a launcher like rofi), route focus to it now that it's mapped.
            self.focus_interactive_layer(surface);
        }
        if let Some(window) = &toplevel_window {
            resize_grab::handle_commit(&mut self.space, window, surface);
        }
        self.nudge_commit(&root, window.as_ref());
    }

    // Safety net for idle-inhibit-unstable-v1: Smithay's own dispatch only
    // calls `IdleInhibitHandler::uninhibit` on an explicit
    // `zwp_idle_inhibitor_v1.destroy` request (see handlers/idle.rs's doc
    // comment). `CompositorHandler::destroyed` fires for a `wl_surface` on
    // EVERY teardown path -- explicit `wl_surface.destroy`, and every surface
    // owned by a client that disconnects or crashes -- so purging by surface
    // identity here catches exactly the case an explicit-destroy-only handler
    // misses: a dead client that never got to send `destroy` at all.
    fn destroyed(&mut self, surface: &WlSurface) {
        // Whatever the surface showed is gone; nothing else tells the renderer.
        self.nudge_paced_all();
        if self.idle_inhibitors.remove(surface) {
            self.sync_idle_inhibited();
        }
    }
}

impl RubixState {
    /// Schedule a repaint of the output(s) `surface` is visible on. Redraws are
    /// commit-driven: an idle output renders nothing on its own. When the surface
    /// cannot be placed (cursor, DnD icon, unmapped, unknown role) every output
    /// repaints, which is always safe.
    fn nudge_commit(&self, root: &WlSurface, window: Option<&Window>) {
        let Some(udev) = &self.udev_handle else { return };
        let mut root = root.clone();
        let mut window = window.cloned();
        if window.is_none() {
            if let Some(popup) = self.popups.find_popup(&root) {
                // A popup repaints wherever its parent does.
                if let Ok(parent) = smithay::desktop::find_popup_root_surface(&popup) {
                    window = self.window_id_for_surface(&parent).and_then(|id| self.windows.get(&id)).cloned();
                    root = parent;
                }
            }
        }
        let placed = if let Some(window) = &window {
            let outputs: Vec<_> = self.space.outputs_for_element(window);
            (!outputs.is_empty()).then_some(outputs)
        } else {
            self.space
                .outputs()
                .find(|o| {
                    smithay::desktop::layer_map_for_output(o)
                        .layer_for_surface(&root, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                        .is_some()
                })
                .map(|o| vec![o.clone()])
        };
        crate::udev::nudge_paced(udev, placed.as_deref());
    }

    /// Paced repaint of every output; see `udev::nudge_paced`.
    pub(crate) fn nudge_paced_all(&self) {
        if let Some(udev) = &self.udev_handle {
            crate::udev::nudge_paced(udev, None);
        }
    }
}

impl BufferHandler for RubixState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for RubixState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

// `delegate_compositor!`/`delegate_shm!` (and every other per-protocol
// `delegate_*!` macro) were removed by the HDR fork's dispatch2 rework; all
// protocols now go through a single `delegate_dispatch2!(RubixState)` call
// in `handlers/mod.rs`.
