# blackbebecomp (BBC)

**Nothing works yet.** This is an early, broken work in progress. You cannot play anything with it. If you came
here hoping to run a game, there is nothing for you here today.

## What this is

**blackbebecomp**, **BBC** for short, is a recompilation-style translation layer written from scratch in Rust. Its
goal is to run one Xbox Series X title natively on a Windows PC through Direct3D 12: it loads the title's own
executable, stands in for the console's system libraries, and translates the title's console GPU shader code into
shaders a PC graphics card can run.

**blackbebelauncher**, **BBL** for short, is the launcher: the small program you start, which loads the title's
executable and hands it to BBC. In this tree the launcher still builds under the name `blackbebe.exe` (with
`blackbebe_core.dll` beside it); it will be renamed.

No game is named here and no game files are in this repository.

## Honest status

What it does today:

- Loads the title's executable and runs it from its entry point into its render loop.
- Start screens, menus, the intro video and the title's own interface text draw.
- Renders part of the 3D scene into its internal buffers (measured with frame captures), but see below: it does
  not reach the screen.
- Keyboard input as a virtual controller (off by default, see below).

What does not work:

- **Gameplay is still a black screen.** The cause found so far: the last full-screen pass that puts the scene
  on the screen writes black, because the shader translator does not yet give pixel shaders their built-in
  inputs (such as the pixel's own position). That is being fixed. Even with it fixed the scene has holes.
- About a third of the title's shader pipelines do not translate yet (about 19,400 of 28,139 do). Every draw or
  compute job whose shader does not translate, or whose resources cannot be bound, is skipped, so geometry and
  effects are missing.
- Saving does not work: the title reports that it could not autosave.
- Several graphics interface calls are missing or only just written and barely tested in a real run.
- No ray tracing.
- Audio is partial.
- It is slow (single-digit to low double-digit frames per second) and it can lose the graphics device or hang.
- It has only been run on one PC with one NVIDIA card. Nothing else is tested.

There are no releases, and there is no date for when any of this will work.

## What is in the tree

| Path | What it is |
|---|---|
| `apps/blackbebe` | The launcher (BBL) and the core library it loads |
| `crates/bb-pe`, `crates/bb-loader` | Reading and mapping the title's executable |
| `crates/bb-xmem` | The console's memory library on Windows |
| `crates/bb-d3d12` | The console's Direct3D 12 interface on PC Direct3D 12 |
| `crates/bb-shader` | Decoder for the console's RDNA 2 shader machine code and its translation to HLSL |
| `crates/bb-dstorage` | The console's storage interface |
| `crates/bb-acp` | The console's audio interface |

The source comments were removed from this public copy because they referred to licensed material. They will come
back rewritten.

## What you would need (if it worked)

- Windows 11 and a Direct3D 12 graphics card with shader model 6.6 and mesh shaders.
- Rust and the Windows SDK (its `dxc` shader compiler).
- Your own legally obtained copy of the title. Nothing from it is included here.
- Two platform DLLs from your own SDK installation, `xg_xs.dll` and `BCPack.dll` (set `BLACKBEBE_XG_DLL` and
  `BLACKBEBE_BCPACK_DLL` to where they are). They are not included here and will not be.

Build with `cargo build --release`, then run `blackbebe.exe <path to the title's executable>`. Expect a black
screen.

### Keyboard controls

The title expects an Xbox controller. Set `BLACKBEBE_PAD_KEYS=1` to expose a virtual GameInput gamepad driven by the
keyboard: arrows for the D-pad, WASD for the left stick, Enter/Space for A, Escape/Backspace for B, X/Y keys for X/Y,
Q/E for the shoulders, Shift/Ctrl for the triggers, Tab for Menu and Z for View. Set it to `0` to disable.
`BLACKBEBE_PAD=A@2.5,B@5` still works as a scripted button schedule instead.

### Closing the game window

The launcher creates the game window hidden by default; set `BLACKBEBE_WINDOW=1` to show it. Closing the visible game
window with the X button, Alt+F4 or through system shutdown ends the host process and releases the title's memory.
A plain `WM_CLOSE` that did not come from one of those is logged and left to the title, so it does not end the
process.

### Looking inside a frame

These are for finding out why the picture is wrong; none of them makes it right.

- Frame notes: on selected frames every draw, compute job and texture copy is written to a text file, made or
  skipped, with what it read and wrote, plus sampled pixel values of the textures involved
  (`BLACKBEBE_FRAME_NOTES`, `BLACKBEBE_PROBE`, folder `BLACKBEBE_RUNS_DIR`).
- `BLACKBEBE_PIX=1` loads the capture library of PIX on Windows, if you have it installed, and saves one frame
  as a `.wpix` file shortly after a scene starts. The game freezes for a while when it does.

## Thanks

Keyboard controls and the first window-close handling were contributed by @aidenhrld (pull request 1).

## License

GPL-3.0-only (GNU General Public License, version 3). See `LICENSE`. Earlier snapshots and the first outside
contributions were under the MIT license; see `NOTICE`.
