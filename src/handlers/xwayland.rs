use std::os::unix::io::OwnedFd;

use smithay::{
    desktop::Window,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Rectangle},
    wayland::{
        selection::{
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            SelectionTarget,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge, XwmId},
        X11Surface, X11Wm, XwmHandler,
    },
};

use crate::{
    focus::KeyboardFocusTarget,
    model::{geometry::Rect, tiling::SplitDirection},
    RubixState,
};

/// Below this gap between two XWayland exits, a respawn counts as "rapid" --
/// see `XwmHandler::disconnected`.
const XWAYLAND_MIN_RESPAWN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
/// Give up respawning after this many rapid exits in a row.
const XWAYLAND_MAX_RESPAWN_ATTEMPTS: u32 = 3;

impl XWaylandShellHandler for RubixState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    // Completion of the focus handover started in `map_window_request`, not a
    // new focus-stealing path: at map time the `wl_surface` didn't exist yet,
    // so `focus_by_id` there silently resolved to nothing and recorded its
    // intent in `pending_x11_focus`. This fires once that surface exists. Only
    // the window whose focus attempt was actually lost is re-focused here --
    // every other surface association is left alone.
    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, window: X11Surface) {
        // The window entered `windows` before it had a surface, so the reverse index
        // could not see it; this is the first point it can.
        let tracked = self.windows.iter().find(|(_, w)| w.x11_surface() == Some(&window)).map(|(id, _)| *id);
        if let Some(id) = tracked {
            self.track_surface(&wl_surface, id);
        }
        if let Some(id) = self.window_id_for_x11(&window) {
            if self.pending_x11_focus == Some(id) {
                self.pending_x11_focus = None;
                self.focus_by_id(id);
                self.ipc_dirty = true;
            }
        }
    }
}

// Reverse-lookup the tracked id whose `Window` wraps this X11 surface (by
// comparing `wl_surface`s), then evict it from the model, the registry, and
// the space, and re-tile. Mirrors `xdg_shell::toplevel_destroyed`, but also
// unmaps from `space` explicitly -- unlike a destroyed wayland toplevel, an
// unmapped/destroyed X11Surface isn't guaranteed to go `!alive()` in time for
// `space.refresh()` to prune it on its own.
fn remove_x11_window(state: &mut RubixState, window: &X11Surface) {
    let target = window.wl_surface();
    // `target.as_ref()` below compares `Option<&WlSurface> == Option<&WlSurface>`,
    // so a `None` target would match the first tracked window that also has no
    // surface -- an arbitrary victim, since `self.windows` is a HashMap and its
    // iteration order isn't stable. This is the common path for repeat removals
    // of a window that is already gone: `unmapped_window` fires twice per
    // window and `destroyed_window` follows, so the second and third calls
    // find the wl_surface already detached.
    if target.is_none() {
        return;
    }
    let id = target.as_ref().and_then(|s| state.window_id_for_surface(s));

    if let Some(id) = id {
        // Was this a menu rather than a window? Decided BEFORE the removal,
        // while the entry still exists.
        let unmanaged = state.windows.get(&id).is_some_and(crate::state::is_unmanaged);
        // No-op if this id was never added to the tiling model (OR windows) --
        // `remove_window_by_id` is id-based throughout.
        state.remove_window_by_id(id);
        // A menu closing changes nothing about the grid, and `apply_layout` is
        // not free of side effects: it re-maps every tiled window, which used to
        // hoist them all to the top of the stack. Menu-bar navigation destroys
        // the old menu as it opens the next one, so that pass ran *between* the
        // new menu's map and its first frame and buried it behind the window it
        // belongs to -- the "blinks and disappears" report.
        if !unmanaged {
            state.apply_layout();
        }
        state.ipc_dirty = true;
        // Mirrors the `new X11 toplevel` log at `map_window_request` below --
        // this is the other half of that accounting, and previously logged
        // nothing at all.
        tracing::info!(
            "X11 window destroyed -> window {id} ({} tracked, {} mapped in space)",
            state.windows.len(),
            state.space.elements().count(),
        );
    }
}

impl XwmHandler for RubixState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("xwm started")
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        tracing::debug!(window = window.window_id(), "new X11 window");
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        tracing::debug!(window = window.window_id(), "new X11 override-redirect window");
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(true);

        // A managed window that declares itself a menu is still a menu. Steam's
        // menu-bar dropdowns arrive here rather than at
        // `mapped_override_redirect_window`, and handing one a tile and the
        // keyboard makes Steam dismiss it instantly. Same treatment as an
        // override-redirect surface: it renders, it is destroyable, and the
        // model never hears about it.
        if crate::state::is_unmanaged_x11(&window) {
            let rect = window.last_configure();
            // The client owns this geometry; echo it back so the frame lands
            // where it asked rather than wherever it was created.
            let _ = window.configure(Some(rect));
            let id = self.next_window_id();
            let win = Window::new_x11_window(window);
            self.track_window_surface(id, &win);
            self.windows.insert(id, win.clone());
            self.space.map_element(win, rect.loc, false);
            self.ipc_dirty = true;
            tracing::info!(
                "new unmanaged X11 window {id} at {:?} ({} tracked)",
                rect,
                self.windows.len(),
            );
            return;
        }

        // Read before the surface is moved into `Window::new_x11_window` below:
        // EWMH clients that want to start fullscreen set `_NET_WM_STATE` before
        // `XMapWindow`, and the pinned smithay fork already folds that into
        // `net_state` ahead of dispatching here, so `is_fullscreen()` is accurate
        // at this point. The post-map `_NET_WM_STATE` ClientMessage path
        // (`fullscreen_request`) never fires for this case.
        let starts_fullscreen = window.is_fullscreen();
        let requested = self.x11_requested_geometry.get(&window.window_id()).copied();
        let class = window.class();
        let title = window.title();
        let win = Window::new_x11_window(window);
        let id = self.next_window_id();
        self.track_window_surface(id, &win);
        self.windows.insert(id, win);

        if starts_fullscreen {
            self.set_window_fullscreen_on(id, true, None, requested);
            tracing::info!(
                "X11 window {id} maps already fullscreen (pre-map _NET_WM_STATE): class={class:?} title={title:?}"
            );
        }

        // Mirror `xdg_shell::new_toplevel`: split the currently-focused window.
        // A window that mapped already fullscreen lives outside the grid, so it
        // must not be given a tile slot here.
        if !starts_fullscreen {
            let focused_id = self.focused_window_id();
            let direction = focused_id
                .and_then(|fid| self.window_rect(fid))
                .map(Rect::longer_axis)
                .unwrap_or(SplitDirection::Horizontal);
            if let Some(monitor) = self.workspace.active_monitor_mut() {
                monitor.add_window(direction, id, focused_id.unwrap_or(0));
            }
        }
        // Focus BEFORE laying out. A fullscreen window is hidden when another
        // window on its output holds focus, so laying out first can hand a window
        // that mapped already fullscreen no rect at all -- it never reaches the
        // Space, and `sync_x11_iconic` immediately hides it for good measure.
        // Focus follows spawn (mirrors xdg_shell::new_toplevel): name the new id
        // directly, since the focus-agnostic model won't surface it via re-derive.
        self.focus_by_id(id);
        // XWayland associates the `wl_surface` in a separate ClientMessage that
        // usually lands after this one, and focus is resolved by matching that
        // surface -- so the focus above quietly went nowhere. Record the intent
        // and let `surface_associated` finish the job. Left unrecorded, a window
        // that maps fullscreen is never the focused window, never gets a rect,
        // and is iconified before it has drawn a frame.
        if self.focused_window_id() != Some(id) {
            self.pending_x11_focus = Some(id);
        }
        self.apply_layout();
        self.ipc_dirty = true;
        tracing::info!(
            "new X11 toplevel -> window {id} ({} tracked, {} mapped in space)",
            self.windows.len(),
            self.space.elements().count(),
        );
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        // OR windows own their own geometry -- no tiling, no configure. Insert
        // into `self.windows` (so it renders + is destroyable) but do NOT add
        // to any monitor in `self.workspace`.
        // `X11Surface::geometry()` is `bbox() - frame_extents()`, and `bbox()`
        // is built with `Rectangle::from_size` -- its location is ALWAYS (0, 0),
        // whatever the client asked for. Reading placement from it mapped every
        // menu, tooltip and combobox at the top-left corner of the global space
        // (Steam's dropdowns blinking in the upper-left). `last_configure()` is
        // the rect the X server actually reported for this window, position
        // included, and smithay keeps it current for override-redirect windows
        // from ConfigureNotify -- including the one that lands *before* the map,
        // which `configure_notify` below cannot use because the window is not
        // tracked yet.
        let loc = window.last_configure().loc;
        let id = self.next_window_id();
        let win = Window::new_x11_window(window);
        self.track_window_surface(id, &win);
        self.windows.insert(id, win.clone());
        // activate=FALSE. Stacking does not depend on it -- `map_element`
        // appends, and the topmost element is the last one inserted -- but
        // `Space::insert_elem` reads `activate` as "this is now the active
        // window", so a `true` here clears the activated state of every other
        // element, the parent toplevel included. On an X11 window that is an
        // immediate `_NET_WM_STATE_FOCUSED` property write, so opening a menu
        // told Steam it had just been deactivated and Steam dismissed the menu
        // it was in the middle of opening.
        self.space.map_element(win, (loc.x, loc.y), false);
        self.ipc_dirty = true;
        self.nudge_paced_all();
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(false);
        remove_x11_window(self, &window);
        self.nudge_paced_all();
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        // Kept across `unmapped_window` on purpose: a client that unmaps and
        // remaps itself around going fullscreen still owes us its monitor choice.
        self.x11_requested_geometry.remove(&window.window_id());
        remove_x11_window(self, &window);
        self.nudge_paced_all();
    }

    // Fires when the X11 connection to XWayland breaks -- the only signal
    // smithay gives for XWayland dying after `XWaylandEvent::Ready` fired
    // (that event source disables itself for good once Ready has fired once,
    // see smithay's `xwayland/xserver.rs`; there is no `Exited`/`Error` variant
    // for a post-Ready death). Root cause of the 2026-08-25 incident: Xwayland
    // crashed, nobody noticed, and three X11 windows (including an
    // undismissable blank box) sat in the model with no client behind them
    // because `destroyed_window` never fires for a server that's gone.
    fn disconnected(&mut self, _xwm: XwmId) {
        self.xwm = None;
        self.xdisplay = None;

        // Sweep every tracked X11 window -- `destroyed_window` will never
        // fire for these now that the server that would report it is gone.
        let stale: Vec<u32> = self
            .windows
            .iter()
            .filter(|(_, w)| w.x11_surface().is_some())
            .map(|(id, _)| *id)
            .collect();
        let evicted = stale.len();
        self.x11_requested_geometry.clear();
        for id in stale {
            self.remove_window_by_id(id);
        }
        if evicted > 0 {
            self.apply_layout();
            self.ipc_dirty = true;
        }
        tracing::warn!("XWayland connection lost; evicted {evicted} X11 window(s)");

        // Crash-loop guard: an XWayland that dies immediately and repeatedly
        // (bad binary, broken install) must not spin the event loop
        // respawning it forever.
        let now = std::time::Instant::now();
        let rapid = self
            .xwayland_last_exit
            .is_some_and(|t| now.duration_since(t) < XWAYLAND_MIN_RESPAWN_INTERVAL);
        self.xwayland_last_exit = Some(now);
        self.xwayland_respawn_attempts = if rapid { self.xwayland_respawn_attempts + 1 } else { 1 };
        if self.xwayland_respawn_attempts > XWAYLAND_MAX_RESPAWN_ATTEMPTS {
            tracing::warn!(
                "XWayland exited {} times within {:?} of each other; giving up on X11 app support for this session",
                self.xwayland_respawn_attempts,
                XWAYLAND_MIN_RESPAWN_INTERVAL,
            );
            return;
        }

        tracing::info!("respawning XWayland (attempt {})", self.xwayland_respawn_attempts);
        let loop_handle = self.loop_handle.clone();
        let display_handle = self.display_handle.clone();
        crate::init_xwayland(&loop_handle, &display_handle);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        if crate::state::is_unmanaged_x11(&window) {
            // Menus own their geometry -- honor the request, filling any
            // missing fields from the current geometry.
            let current = window.geometry();
            let rect = Rectangle::<i32, Logical>::new(
                (x.unwrap_or(current.loc.x), y.unwrap_or(current.loc.y)).into(),
                (
                    w.map(|w| w as i32).unwrap_or(current.size.w),
                    h.map(|h| h as i32).unwrap_or(current.size.h),
                )
                    .into(),
            );
            let _ = window.configure(Some(rect));
            return;
        }

        // Tiled: deny the client geometry, tiling owns it. Reply with our
        // current tile rect if we have one yet, else echo the request so the
        // handshake completes. Fullscreen windows get their output's full bounds.
        let id = self.window_id_for_x11(&window);

        // Remember what was asked, merged over the previous request (or where we
        // last put the window) since either axis may be omitted. A game picks its
        // monitor by positioning itself here, typically just before or after
        // setting _NET_WM_STATE_FULLSCREEN.
        let base = self
            .x11_requested_geometry
            .get(&window.window_id())
            .copied()
            .unwrap_or_else(|| window.last_configure());
        let requested = Rectangle::<i32, Logical>::new(
            (x.unwrap_or(base.loc.x), y.unwrap_or(base.loc.y)).into(),
            (
                w.map(|w| w as i32).unwrap_or(base.size.w),
                h.map(|h| h as i32).unwrap_or(base.size.h),
            )
                .into(),
        );
        self.x11_requested_geometry.insert(window.window_id(), requested);

        // An already-fullscreen game that repositions itself onto another
        // monitor has changed its mind about which one it owns.
        let mut retargeted = false;
        if let Some(id) = id.filter(|i| self.fullscreen_windows.contains(i)) {
            let outputs = self.output_geometries();
            if let Some(name) = crate::state::output_containing_center(requested, &outputs)
                && self.fullscreen_outputs.get(&id).map(|p| p.output.as_str()) != Some(name.as_str())
            {
                self.place_fullscreen(id, name);
                retargeted = true;
            }
        }

        let rect = if let Some(id) = id {
            if self.fullscreen_windows.contains(&id) {
                // Fullscreen: provide the full geometry of the output it owns
                self.fullscreen_output_for(id)
                    .and_then(|output| self.space.output_geometry(&output))
            } else {
                // Tiled: provide the current tile rect
                self.window_rect(id).map(|rect| {
                    Rectangle::<i32, Logical>::new(
                        (rect.x as i32, rect.y as i32).into(),
                        (rect.width as i32, rect.height as i32).into(),
                    )
                })
            }
        } else {
            None
        };

        // A game that "goes fullscreen" by sizing itself to the screen, rather
        // than by setting _NET_WM_STATE_FULLSCREEN, is indistinguishable from an
        // ordinary resize unless the request itself is visible. Logging what was
        // asked for against what tiling granted is what separates "the client
        // never asked" from "we said no". Clients ask rarely, so this is not a
        // per-frame path.
        tracing::info!(
            "X11 configure_request: class={:?} asked={:?}x{:?} at {:?},{:?} -> granted {:?} (window {:?}, fullscreen={})",
            window.class(),
            w,
            h,
            x,
            y,
            rect,
            id,
            id.is_some_and(|i| self.fullscreen_windows.contains(&i)),
        );

        match rect {
            Some(rect) => {
                let _ = window.configure(Some(rect));
                if retargeted {
                    self.apply_layout();
                    self.ipc_dirty = true;
                }
            }
            None => {
                let current = window.geometry();
                let echoed = Rectangle::<i32, Logical>::new(
                    (x.unwrap_or(current.loc.x), y.unwrap_or(current.loc.y)).into(),
                    (
                        w.map(|w| w as i32).unwrap_or(current.size.w),
                        h.map(|h| h as i32).unwrap_or(current.size.h),
                    )
                        .into(),
                );
                let _ = window.configure(Some(echoed));
            }
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        // Only matters for unmanaged windows -- tiled geometry is what we
        // drove ourselves, so this is a no-op for those.
        if !crate::state::is_unmanaged_x11(&window) {
            return;
        }
        let id = self.window_id_for_x11(&window);
        if let Some(win) = id.and_then(|id| self.windows.get(&id).cloned()) {
            self.space.map_element(win, geometry.loc, false);
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32, _resize_edge: ResizeEdge) {
        // Rubix owns layout -- no client-driven resize.
    }

    fn move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {
        // Rubix owns layout -- no client-driven move.
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        // Logged because the post-map path was previously silent: a game that
        // sets _NET_WM_STATE_FULLSCREEN after mapping left no trace at all, so
        // "the game never went fullscreen" and "the game never asked" were
        // indistinguishable in a session log. Rare enough not to be noise.
        tracing::info!(
            "X11 fullscreen_request: class={:?} title={:?} geometry={:?} -> window {:?}",
            window.class(),
            window.title(),
            window.geometry(),
            self.window_id_for_x11(&window),
        );
        if let Some(id) = self.window_id_for_x11(&window) {
            let requested = self.x11_requested_geometry.get(&window.window_id()).copied();
            self.set_window_fullscreen_on(id, true, None, requested);
            self.focus_fullscreen_requester(id);
            self.apply_layout();
            self.ipc_dirty = true;
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        tracing::info!(
            "X11 unfullscreen_request: class={:?} title={:?} -> window {:?}",
            window.class(),
            window.title(),
            self.window_id_for_x11(&window),
        );
        if let Some(id) = self.window_id_for_x11(&window) {
            self.set_window_fullscreen(id, false);
            self.apply_layout();
            self.ipc_dirty = true;
        }
    }

    /// `_NET_ACTIVE_WINDOW` -- the X11 half of the reveal seam.
    ///
    /// This is what `wmctrl -a`, a taskbar click, and an app raising its own
    /// existing window all send, and it is the exact counterpart to
    /// wlr-foreign-toplevel's `Activate` (see `foreign_toplevel.rs`). Both route
    /// to `focus_by_id`, which is what makes the request meaningful rather than
    /// merely accepted: an X11 window can be off-screen in two ways the grid
    /// won't fix on its own -- scrolled to a non-active row, or in a column past
    /// `visible_columns` -- and `focus_by_id` reveals it, syncs the active
    /// monitor, and arms the matching transition before handing over the
    /// keyboard.
    ///
    /// Honoured unconditionally except for one refusal, matching the Wayland
    /// path otherwise. Neither seam gates on focus-stealing heuristics today;
    /// if one ever grows them, both should, or the two protocols disagree about
    /// what a window is allowed to do.
    ///
    /// `timestamp` and `currently_active_window` are unused: Rubix has no
    /// focus-stealing-prevention window to compare the timestamp against, and
    /// the source window only matters for same-client focus handoff, which ends
    /// at the same place regardless of where it came from.
    fn active_window_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _timestamp: u32,
        _currently_active_window: Option<X11Surface>,
    ) {
        // An override-redirect window is the X11 spelling of an xdg popup --
        // a menu, not a toplevel -- and is never a focus target. Steam sends
        // `_NET_ACTIVE_WINDOW` for its own menu bar dropdowns; honouring that
        // used to call `focus_by_id` on the menu, which deactivated the Steam
        // toplevel that owns it. On an X11 surface `set_activated(false)` is
        // an immediate `_NET_WM_STATE_FOCUSED` property write, so Steam saw
        // its main window lose focus and dismissed the menu a frame after
        // opening it. `window_id_at` already refuses ids for unmanaged
        // windows; this closes the back door around that rule.
        if crate::state::is_unmanaged_x11(&window) {
            return;
        }
        if let Some(id) = self.window_id_for_x11(&window) {
            self.focus_by_id(id);
            self.ipc_dirty = true;
        }
    }

    // The other half of the bridge in handlers/mod.rs's `SelectionHandler`:
    // that side forwards Wayland -> X11, these four forward X11 -> Wayland.
    // Together they make CLIPBOARD one selection regardless of which side a
    // client is on. Rubix has no primary-selection support anywhere (see
    // `DataControlState::new` in state.rs), so only `Clipboard` is bridged.

    // Only the X11 window currently holding keyboard focus may claim the
    // selection -- otherwise a background XWayland client could hijack the
    // clipboard out from under whatever the user is actually looking at.
    fn allow_selection_access(&mut self, xwm: XwmId, selection: SelectionTarget) -> bool {
        if selection != SelectionTarget::Clipboard {
            return false;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return false };
        matches!(
            keyboard.current_focus(),
            Some(KeyboardFocusTarget::X11(surface)) if surface.xwm_id() == Some(xwm)
        )
    }

    // An X11 client wants to read the Wayland-owned clipboard -- pull it from
    // whichever Wayland client currently owns the selection and hand the
    // bytes back through `fd`.
    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        if let Err(err) = request_data_device_client_selection(&self.seat, mime_type, fd) {
            tracing::error!(?err, "failed to request wayland clipboard for an XWayland client");
        }
    }

    // An X11 client just claimed CLIPBOARD -- mirror it into the Wayland data
    // device so a Wayland client's next paste sees the X11 side's data.
    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        set_data_device_selection(&self.display_handle, &self.seat, mime_types, ());
    }

    // X11 released CLIPBOARD. Only clear the Wayland side if X11 is still the
    // one that owns it there -- a Wayland client claiming the selection in
    // the meantime already replaced it, and clearing here would wipe that out
    // from under it.
    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        if current_data_device_selection_userdata(&self.seat).is_some() {
            clear_data_device_selection(&self.display_handle, &self.seat);
        }
    }
}

impl RubixState {
    /// Rubix's window id for an `X11Surface`, matched through its `WlSurface`.
    ///
    /// XWayland hands the handlers an `X11Surface`, but every Rubix-side map is
    /// keyed by the compositor's own u32, so each entry point has to cross that
    /// boundary before it can do anything.
    fn window_id_for_x11(&self, window: &X11Surface) -> Option<u32> {
        // An X11 window has no `wl_surface` until XWayland associates one, which
        // lands in its own ClientMessage some time after the window exists. Match
        // on `None` and `None == None` makes the FIRST unassociated window in the
        // map answer for any other one -- a configure or a move landing on a
        // window that merely happened to be waiting for its surface too.
        let target = window.wl_surface()?;
        self.window_id_for_surface(&target)
    }
}

// NOTE: there is no `delegate_xwm!` macro -- `XwmHandler` is consumed directly
// by calloop's X11 event source (`handle_event` in smithay::xwayland::xwm),
// not through a wayland-server `Dispatch` impl. It's still required on
// `RubixState` because the fork's unified `delegate_dispatch2!(RubixState)`
// (handlers/mod.rs) generates `Dispatch<XwaylandShellV1, ..>` for any state
// implementing `XWaylandShellHandler`, and the surface bind path additionally
// needs `XwmHandler` bound, with `D` there being `RubixState` (the `Display`'s
// state type).
//
// `RubixState` is now the calloop event-loop `Data` type directly (the
// `CalloopData` wrapper was removed), so the impls above already satisfy
// `X11Wm::start_wm`'s `D: XwmHandler + XWaylandShellHandler` bound with no
// forwarding shim needed.
//
// The fork's `X11Wm::start_wm` additionally requires `D: SeatHandler +
// DndGrabHandler` (plus `DndFocus<D>` on the pointer/touch focus types, which
// is blanket-implemented for `WlSurface` given `SeatHandler + DataDeviceHandler`
// -- both already implemented for `RubixState` in `handlers/mod.rs`).
// Rubix owns layout/focus itself and doesn't need custom XWayland
// drag'n'drop behavior, but both hooks below must clear `dnd_icon` -- left at
// the default no-op, a drag ending here (or being torn down some other way)
// would leave the ghost icon stuck on screen forever.
impl smithay::input::dnd::DndGrabHandler for RubixState {
    fn dropped(
        &mut self,
        _target: Option<smithay::input::dnd::DndTarget<'_, Self>>,
        _validated: bool,
        _seat: smithay::input::Seat<Self>,
        _location: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) {
        self.dnd_icon = None;
        self.nudge_paced_all();
    }

    fn cancelled(
        &mut self,
        _seat: smithay::input::Seat<Self>,
        _location: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) {
        self.dnd_icon = None;
        self.nudge_paced_all();
    }
}
