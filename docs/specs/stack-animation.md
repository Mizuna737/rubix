# Stack-switch animation

When the visible window of a stacked group changes (StackNext/StackPrev, focus
landing on another member), the swap is animated in 3D instead of cutting.

## Knobs (`[animation]`, hot-reloadable)

| Key | Default | Meaning |
|---|---|---|
| `stack_switch` | `Flip` | `Flip`, `Swing` or `None` (instant, the old behavior) |
| `stack_duration_ms` | `320` | full duration of one switch |
| `stack_easing` | `EaseInOut` | `Linear`, `EaseOut`, `EaseInOut` |
| `stack_perspective` | `2.5` | camera distance in multiples of the window's larger side, clamped 1.5 to 20 |
| `stack_dim` | `0.35` | darkening as a window turns edge-on, 0 to 1 |

- `Flip`: the old top turns 0 to 90 degrees around its vertical center line, then the new top turns 90 to 0 from the other side.
- `Swing`: the old top swings open around one vertical edge toward the viewer, revealing the new top already sitting behind it.
- Direction follows walk order: moving to a later member turns one way (Swing hinges on the left), an earlier member the other way. StackNext/StackPrev and focus jumps use the same rule.

## How it works

- `src/stack_anim.rs` (pure): the timeline (`StackAnim`), the face/angle schedule, the perspective projection and its inverse, and the direction rule.
- One progress coordinate `x` per animation (flip 0..2, swing 0..1) moves from `x0` to `x1`. A second switch mid-animation only changes `x1` (and swaps the face that is not showing for the new target), so the turn never jumps and a stack never has two animations.
- `apply_layout` (`src/state.rs`) compares the new stack views with the previous ones and starts or retargets an animation. Skipped (instant swap) for a maximize toggle, a changed rect, a layout transition, a fullscreen member, or a closed top (its surface is gone).
- `step_animations` advances stack animations on the existing per-output frame clock and fills `active_flips`; no new timer.
- The incoming top stays mapped in the Space, so input goes to it at once; the renderer skips it there and draws it from `active_flips`. The outgoing top is unmapped and drawn from its last buffer, so no frame shows neither.
- With `stack_switch != None`, hidden members are configured to the stack rect while hidden, so the incoming window already has a buffer of the right size.

## Rendering

`rounding.rs`: each surface of a turning window is a `RoundedElement` whose geometry is the turned window's projected bounding rect. The shared rounding fragment shader (every decode variant, so SDR, tone-mapped and HDR-composite passes all work) gets a flip path: per pixel it recovers the screen position from `v_coords`, intersects the view ray with the turned window plane (`rubixFlipLocal`), gets the window-local pixel, discards outside the element, samples, and scales the color by the dim factor. The rounded-corner mask is evaluated at that window-local pixel, so corners stay round through the turn.

## Known gaps

- The border ring and backdrop (blur/refract/tone-map quad) of a turning window are not drawn during the turn; both return when it lands.
- A top that closes switches instantly.
- Dimming scales the encoded value, which on an HDR (PQ) window darkens a little differently from true luminance scaling.
- No `Slide` style.
- Edges are anti-aliased only through the corner mask (radius above 0).
- Not run in a live compositor.
