# Changelog

All notable changes to Birdman64 are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Experimental: fly the gyrocopter tests in a plane. Switch "Gyrocopter" to
  "Small plane" or "Big plane" in the pause menu; it applies from the next
  test (Ever-Frost has only the small plane).
  Hold the stick back to take off, close the throttle (B) to land and brake.
  Plane flights never save scores or medals. Flight model based on
  MegaMech's plane prototype.
- Controller setup for generic USB controllers and N64 clones that aren't
  in the controller database (Controls › Controller setup): every connected
  controller is listed with its GUID, whether it is recognised and its live
  raw input (axes, hats, buttons), and a guided setup binds the stick and
  buttons to its raw inputs. The setup is saved per controller model and
  applies again on reconnect.
- The controller's settings button can be a combination, such as Select +
  Start (Controls › Open settings, or `settings_pad_button = "Select+Start"`).
  Pressed together on one controller they open the settings screen; each
  still works on its own as a normal, rebindable game button. The default
  stays Select alone.
- Your own SDL2 controller mappings: put them in `gamecontrollerdb.txt` in
  the data folder (or `SDL_GAMECONTROLLERCONFIG`). GUIDs from newer SDL tools
  are matched too.
- macOS (Apple Silicon, experimental): build `Birdman64.app` yourself with
  one script, `packaging/macos/build-app.sh` (steps in the README). Saves and
  settings go to `~/Library/Application Support/Birdman64`.

### Fixed

- Linux: the game no longer crashes at startup on some Wayland setups whose
  graphics driver offers a 16-bit display format first.
- iOS: opening the pause menu (the touch menu button or a controller's
  settings button) no longer crashes the game.
- Windows: the 8BitDo 64 controller in DInput mode now has working C buttons
  (up/down were swapped with left/right) and pressing R no longer leaves
  C-up stuck.
- Windows: the Switch Online N64 controller (USB) now has working C buttons
  (C-left read as C-right and C-up/C-down did nothing).
- Added an opt-in controller log for bug reports: create an empty
  `pad-debug.txt` next to the exe (or set `PW64_PAD_LOG`).

## [1.5.1] - 2026-10-21

### Changed

- iOS: the project no longer provides ready-made test builds. Build the app
  yourself in a private copy of the repository (free, no Mac needed) or on a
  Mac; the README's iPhone section has the steps.

### Fixed

- Android: the analog sticks, analog triggers and hat-style d-pads of
  controllers now work, including the built-in controls of Android handhelds
  (Retroid Pocket, AYN and similar). Before, only the buttons were read, so
  you couldn't steer, and Z (on LT by default) never fired. The triggers and
  d-pad can also be picked when rebinding.
- Android: Settings › Controls no longer says "No controller connected" while
  a controller works. It now names the controllers your phone or handheld
  reports and shows the last button you pressed, so you can test your
  controller there. The Switch 2 Bluetooth option is hidden on Android, where
  it never worked.

## [1.5.0] - 2026-10-18

### Added

- Early iOS support (iPhone and iPad): full-screen play with on-screen touch
  controls or a paired controller, and the ROM and save in the Files app's
  Birdman64 folder. iOS builds are unsigned test builds for now (you sign
  them yourself when sideloading) and not part of the release downloads. As
  on Android, a save change asks you to reopen the app.
- "Unlock everything" in the pause menu: gives a gold medal on every test in
  both save files, which opens every class, the bonus games and Birdman
  (on Android it asks you to reopen the app). Your scores are only ever
  raised, and your previous save is kept as `pw64.eep.before-unlock` in the
  save folder. "Restore save from before unlock" in the same menu puts that
  save back.
- Move your save between PC and Android (or keep a backup): the pause menu has
  "Export save…" and "Import save…". Importing keeps your old save next to it
  as `pw64.eep.before-import` and restarts the game (on Android it asks you to
  reopen the app). On Android, "Open save folder" is replaced by these two.
- Move the HUD: pause menu "Move HUD" lets you drag the flight gauges (speed,
  timer, radar, altimeter, fuel, photo count, messages, cannonball gauges) and
  the performance overlay anywhere on screen, by touch or mouse. Reset puts
  everything back; your layout is saved.

### Changed

- Android/iOS: the touch Z button (take a photo) now sits on the right, next to
  the C buttons, so you can steer while taking pictures.

### Fixed

- The settings menu keeps its size while you move between rows on a page; it
  only changes size when you go to another page.
- Android: the settings lists scroll by dragging with a finger, and a new drag
  continues from where the list was. The rows are bigger and easier to tap.
- Android: the Controls page fits the screen, with the controller beside the
  list, and the close button and dimmed background line up with the screen.
- Android: picking the ROM from some storage apps could close the app
  instead of falling back to a default file name.

## [1.4.1] - 2026-10-17

### Added

- Android: choose the ROM with the system file picker. On first start, tap
  "Choose a game file" and pick your Pilotwings 64 (USA) file from anywhere
  the Files app can reach (Downloads, Drive, USB); it is copied into the
  app's storage and remembered, so every later launch starts straight away.

## [1.4.0] - 2026-10-17

### Added

- Android (arm64, experimental): a sideloadable APK with on-screen touch controls, which
  you can move or hide from the pause menu. Bring your own ROM; the first launch builds
  the game on the phone (needs internet once).
- Linux on 64-bit ARM (aarch64): the game now builds and runs from source.

### Fixed

- Very short button taps (shorter than one game frame) are no longer lost.
- Stray red dots under the altitude readout and slight edge smudges on the medal icons
  on the results screens are gone.

## [1.3.0] - 2026-10-17

### Added

- Performance overlay (Pause menu > Performance overlay): a small corner readout
  that works in fullscreen. The FPS counter is on its own; frame time, 1% lows,
  a frame-time graph, CPU load (busiest core), GPU load and the screen corner are each optional.
  The old "Show FPS" option is now the counter here.

- Texture packs without command-line setup: put a pack folder in the new
  `packs` folder (Settings > Display & graphics > "Open texture packs
  folder"), pick it under "Texture pack" and restart.

## [1.2.0] - 2026-10-14

### Added

- Linux: `linux_window` setting in `pw64.toml` (`auto`, `wayland` or `x11`)
  to choose between a native Wayland window and X11 (XWayland).
- Two new Display & graphics options, both off by default and applied after a
  restart: Infinite LOD draws every model at full detail however far away, and
  Infinite view distance lets you see the whole island instead of the haze
  about 2 km out (it can lower the frame rate, more so in split-screen).
  Contributed by djultra64.

### Changed

- The controller's D-pad now moves the stick, so it works in menus and can steer. Rebind any
  D-pad direction to another button (C buttons, A, ...) under Settings > Controls.

### Fixed

- Linux (Wayland) on laptops with an NVIDIA GPU next to an AMD or Intel one:
  the picture no longer freezes before the main menu, and the game no longer
  crashes right after choosing Start game. The game now opens its window
  through X11 (XWayland) on these laptops.
- Linux: the first-start ROM tip now names the AppImage (or the birdman64
  program) instead of Birdman64.exe.

## [1.1.0] - 2026-10-13

### Added

- Two-player split-screen: pick 1 Player or 2 Players on the title menu.
  Both players fly the same test at once, each with their own pilot,
  controller, HUD, objectives, sounds, results, replay and photos. Works with
  every vehicle and bonus game (hang glider, rocket belt, gyrocopter,
  cannonball, sky diving, jumble hopper, birdman) and with Free flight, which
  you can start from the test menu.
- A Split-screen page in the settings/pause menu: Assign player 2 (picks
  the next controller you press, including a second pad of the same model),
  Split layout (top/bottom or side by side), Pilots collide, and Share best
  score (when player 2 scores higher, the run counts for player 1's save
  file and class totals). The Assign row names player 2's controller.
- Split-screen: each player's radar shows the other player as a cyan arrow.

### Fixed

- The game no longer crashes when a matrix translation goes out of range,
  which could happen after saving a photo.
- Snowy levels in widescreen: falling snow no longer shrinks the picture to
  a 4:3 box, and now covers the whole screen.
- Settings: when rebinding a controller button times out, the
  "No button pressed" message now stays visible.

## [1.0.2] - 2026-10-10

### Fixed

- The settings screen (and the notifications and first-run setup screen) is
  centered again on windows taller than 720 pixels, such as 1080p; it used to
  sit right of and below the middle.

## [1.0.1] - 2026-10-08

### Fixed

- Linux: on systems without a file chooser (no xdg-desktop-portal, zenity or
  kdialog) the game no longer quits on first start. The window now asks for
  the ROM itself: drag the file onto it, or copy it next to the AppImage and
  choose Check again.
- Linux AppImage: no longer crashes at start on systems without
  libxkbcommon-x11; the AppImage carries a fallback copy.

## [1.0.0] - 2026-10-03

First public release.

### Added

- Native Windows and Linux port of Pilotwings 64: the decompiled game runs on
  a Rust replacement for the N64's operating system (libultra), rendered by a
  high-level Fast3D/RDP graphics engine. No emulator.
- One-time setup on first start: the game's open-source decompiled code is
  downloaded (hash-checked) and built on the player's PC; the download itself
  contains no game code. Bring your own Pilotwings 64 (US) ROM, picked in a
  dialog or placed next to the exe (zipped ROMs work).
- Widescreen (16:9, 21:9 or a custom ratio) with the HUD at the true screen
  edges; menu backgrounds stay 4:3 by design.
- High frame rates: the game runs at the monitor's refresh rate (144 Hz,
  240 Hz and beyond, or uncapped), with gameplay timing matched to the
  original.
- Graphics options: MSAA (up to 8x), render scale up to 400%, the N64's
  3-point texture filter, windowed, borderless and exclusive fullscreen.
- Texture packs: PNG files keyed by content hash can replace any texture.
- Full audio: music and sound effects synthesised from the ROM, with a
  volume control.
- In-game settings and pause menu (Esc, F10 or pad Select), saved
  automatically.
- Controllers: keyboard, Xbox, PlayStation and Switch Pro pads with hot-plug,
  fully rebindable in the settings; Switch 2 controllers over Bluetooth LE
  (experimental).
- OLED care: optional HUD drift and dimming.
- Saves as `pw64.eep`, interchangeable with common N64 emulator saves, stored
  in the per-user data folder or next to the exe (portable mode).
- Windows zip (no installer, no runtime to install) and Linux AppImage plus
  tar.gz, with checksums and build provenance attestations.
- `--version`, and crash reports written to `crash.log` in the data folder.

[Unreleased]: https://github.com/NoahVl/Birdman64/compare/v1.5.1...HEAD
[1.5.1]: https://github.com/NoahVl/Birdman64/compare/v1.5.0...v1.5.1
[1.4.0]: https://github.com/NoahVl/Birdman64/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/NoahVl/Birdman64/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/NoahVl/Birdman64/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/NoahVl/Birdman64/compare/v1.0.2...v1.1.0
[1.0.2]: https://github.com/NoahVl/Birdman64/compare/v1.0.1...v1.0.2
[1.0.1]: https://github.com/NoahVl/Birdman64/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/NoahVl/Birdman64/releases/tag/v1.0.0
