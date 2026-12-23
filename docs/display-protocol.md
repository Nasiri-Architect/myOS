# MyOS Display, Input & Compositor Protocol (Phase 4 — v0.4.0)

## 1. Architecture Separation

```text
  [Demo Clients / Future WASM Apps]
        |  (per-client badged IPC + isolated SHM surface WxH)
        v
   [compositor]  <--- grid config (default 16x9), focus, z-order, fullscreen, margins
     |       |
     |       +---> [input]   (virtio-input 1.x primary, PS/2 fallback, US/Persian ISIRI 9147)
     v
   [display]     (owns GOP framebuffer MMIO cap; ready for future virtio-gpu backend)
```

Clients **never** know about grid dimensions (`cols`, `rows`), screen resolution, margins, or other clients' surfaces. Each client receives only a `W x H` shared-memory surface and resize/input events addressed exclusively to the focused client capability.

## 2. Display Service Protocol (`abi::display`)

Future `virtio-gpu` backends will implement the exact same IPC surface without changing `compositor`:

| Label | Name | Inputs | Outputs |
|-------|------|--------|---------|
| `0x7001` | `LABEL_INFO` | - | `w0=width`, `w1=height`, `w2=stride \| (fmt<<32)` |
| `0x7002` | `LABEL_PRESENT_RECT` | `w0=pack(x,y)`, `w1=pack(w,h)` | status + frame profiling over serial |
| `0x7003` | `LABEL_PRESENT_FULL` | - | status |
| `0x7004` | `LABEL_PRESENT_MULTI` | `w0=count` (rects staged in backbuffer metadata or header) | status |

- Double buffering: `compositor` draws into the RAM backbuffer mapped via shared memory (`SLOT_BACKBUF`); `display` blits **only dirty rectangles** to linear VRAM (`WRITE_THROUGH` mapping) using runtime-dispatched **AVX2** (256-bit) or baseline **SSE2** (128-bit) SIMD routines.

## 3. Input Service Protocol (`abi::input`)

Unifies modern `virtio-input` (`0x1AF4:0x1052`) and i8042 PS/2 fallback (`IoPort(0x60..=0x64)`, `IRQ 1`, `IRQ 12`):

| Label | Name | Inputs | Outputs |
|-------|------|--------|---------|
| `0x7101` | `LABEL_POLL` | - | `label=kind`, `w0=scancode\|(mods<<32)` or `(dx,dy)`, `w1=unicode_char` or `buttons`, `w2=layout` |
| `0x7102` | `LABEL_SET_LAYOUT` | `w0=0(US)\|1(FA)` | status |
| `0x7103` | `LABEL_VIRTIO_HANDSHAKE` | virtio PCI offsets | status |

- Hotkeys:
  - `Ctrl+Space`: switch keyboard layout (`US` <-> `Persian ISIRI 9147`).
  - `Shift+Space` (Persian layout): emit ZWNJ (`U+200C` half-space).
  - `Tab`: cycle focused client.
  - `Ctrl+G`: toggle grid layout (`16x9` <-> `4x3`).
  - `F11`: toggle full-screen on the focused client.

## 4. Compositor Protocol & Grid Model (`abi::compositor`)

### Grid Geometry
Given screen `(screen_w, screen_h)` and grid `(cols, rows)` (default `16 x 9`):
- `cell_w = screen_w / cols`, `cell_h = screen_h / rows`
- `margin_x = (screen_w - cell_w * cols) / 2`, `margin_y = (screen_h - cell_h * rows) / 2`
- Client grid placement `(col, row, span_w, span_h)` resolves to pixel rectangle:
  - `x = margin_x + col * cell_w`, `y = margin_y + row * cell_h`
  - `w = span_w * cell_w`, `h = span_h * cell_h`
- Full-screen expands the focused client to `(0, 0, screen_w, screen_h)` above all tiled clients.

### IPC Endpoints
`compositor` multiplexes admin (`badge == 0`) and badged per-client (`badge == client_id >= 1`) calls on one endpoint:
- **Admin:**
  - `0x7201` `LABEL_REGISTER_CLIENT`: returns badged client endpoint cap + SHM surface cap.
  - `0x7202` `LABEL_SET_GRID (cols, rows)`: live grid reconfiguration (e.g. control panel), queues `EV_RESIZE` to every client.
  - `0x7203` `LABEL_TICK`: polls input, composites dirty regions + focus highlight + cursor, calls `display` present.
- **Client (strictly bound to `msg.badge`):**
  - `0x7301` `LABEL_CLIENT_POLL`: returns `EV_NONE`, `EV_RESIZE`, `EV_KEY_DOWN`, `EV_MOUSE_BTN`, or `EV_FOCUS`.
  - `0x7302` `LABEL_CLIENT_COMMIT`: notifies compositor of changed surface rectangle.
  - `0x7303` `LABEL_CLIENT_SET_FULLSCREEN`: requests full-screen toggle.

### Security & Fault Isolation
- Input events are queued **only** on the focused client's mailbox; unfocused clients never see keystrokes or clicks.
- If a client crashes (`#PF`/exit), the compositor clears its slot, repaints the vacated grid cells, moves focus safely, and continues running without interruption.

## 5. Self-Contained Text Rendering (`text-engine`)

- Clients pass their own TTF/OTF byte slice directly to `TextEngine::from_font_bytes`.
- Pipeline per line:
  1. `unicode-bidi` (UAX #9) splits paragraph into visually ordered LTR/RTL runs.
  2. `rustybuzz` shapes each run with OpenType Arabic/Persian joining, ligatures, marks, digits, and ZWNJ (`U+200C`) support.
  3. `fontdue` rasterizes glyph indices into a bounded 512-entry `(glyph_id, px_key)` cache and alpha-blends onto the client surface.
