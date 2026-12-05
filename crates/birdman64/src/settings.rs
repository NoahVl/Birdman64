//! In-game settings screen (`docs/notes/settings.md`): an egui overlay drawn
//! over the game frame by the window thread.
//!
//! - **Trigger:** the configured keyboard key (default **F10**) or, on every
//!   pad, the configured button (default **Select** / Create / Capture). Both
//!   are inputs the game never reads — `input.rs` never binds them — so only
//!   the overlay consumes a press. Configurable in `pw64.toml`
//!   `[input] settings_key` / `settings_pad_button`.
//! - **Pause model:** while open, the OS core is paused (`pw64_platform::os`
//!   `PAUSED`: the clock is frozen, so threads sit in their waits and no
//!   timer/retrace fires — nothing to replay on resume), and the input thread
//!   routes pad input here instead of to the game.
//! - **Rendering:** plain egui + egui-wgpu on the shared wgpu device, own
//!   render pass on top of the game frame, window thread only. When closed,
//!   none of this runs — game rendering is untouched.
//! - **Pages (U2):** Main ("Paused": Resume, Controls, Display & graphics,
//!   Volume, Open save folder, Quit), Graphics (display + picture quality
//!   rows, Reset to defaults, Back) and Controls (rebinding). B / Escape on a
//!   sub-page goes back to Main with the selection on the row that opened it.
//! - **Quit (U3):** the Main page's "Quit Birdman64" row asks twice: the
//!   first confirm arms a red "Press again to quit" for 3 s, the second
//!   exits (`App::redraw` takes it after the D2 auto-save above ran). Any
//!   other row or navigation disarms.
//! - **Settings → effect:** display mode (with the exclusive resolution and
//!   its keep-it countdown), render resolution, scale filter, volume, frame
//!   rate (`fps`) and V-Sync apply live (display mode / fps / vsync via
//!   `Gpu::present_dirty` → `App::apply_present`); MSAA, widescreen and
//!   fill screen need a restart (always marked with a weak " (restart)",
//!   the value turns orange when the staged value differs from the running
//!   one, and a banner lists what a restart would apply).
//! - **Auto-save (D2):** there is no Save row. Every close path (Esc / B /
//!   Start on Main, Resume, the settings key, the panel's X) funnels into
//!   [`Overlay::close`], which writes `pw64.toml` (`config::save_settings`,
//!   round-trip through `toml::Table`, so unknown keys survive; comments
//!   don't) when anything differs from the values staged at open. A
//!   restart-pending close queues the usual toast; a failed save queues
//!   "Couldn't save settings: {e}".
//! - **UI zoom (U1):** the panel and toasts scale with the window height
//!   ([`ui_zoom`]): 1 at 720 logical px, up to 2.5, so the text is readable
//!   on a TV. The panel is centered with a dimmed backdrop.
//! - **Bindings:** the Controls page (the "Controls ›" row) rebinds
//!   live: a Bind row captures the next key (Escape cancels; the settings
//!   key and F11 are rejected) or pad button (the input thread's pad
//!   capture, 5 s timeout); Reset rows restore the defaults. Save writes
//!   the resulting `[input.keyboard]` / `[input.gamepad]` maps.
//! - **Controller setup** (Controls › Controller setup, desktop): generic
//!   controllers with their GUID, status and live raw inputs, and the
//!   guided raw setup (`input/raw.rs`), saved per model to
//!   `[input.devices]` as soon as it finishes (docs/notes/input.md
//!   "Generic controllers").

use crate::window::Gpu;
use crate::{audio, config, input, opts};
use egui_wgpu::Renderer as EguiRenderer;
use gilrs::Button;
use pw64_gfx::TexFilter;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wgpu::FilterMode;
use winit::keyboard::KeyCode;

static OPEN: AtomicBool = AtomicBool::new(false);

/// egui UI zoom (U1): 1 at 720 logical px tall (the 960x720 window), more on
/// bigger windows, so the panel is readable on a TV. Pointer coordinates
/// must be divided by `ppp * zoom` (`Overlay::ppp` stores the product).
pub(crate) fn ui_zoom(height_px: u32, ppp: f32) -> f32 {
    (height_px as f32 / ppp / 720.0).clamp(1.0, 2.5)
}

/// Is the overlay open (the game paused, pads routed here)? Read by the
/// input thread and the window.
pub fn is_open() -> bool {
    OPEN.load(Ordering::Acquire)
}

/// The keyboard trigger (`[input] settings_key`, default F10).
pub fn key() -> KeyCode {
    static KEY: OnceLock<KeyCode> = OnceLock::new();
    *KEY.get_or_init(|| {
        let name = config::get().input.settings.key.as_deref();
        name.and_then(|n| {
            let k = input::parse_key(n);
            if k.is_none() {
                eprintln!("[config] input.settings_key = {n:?}: unknown key; using F10");
            }
            k
        })
        .unwrap_or(KeyCode::F10)
    })
}

/// One selectable row (R4/U2): per page, in navigation order
/// ([`Overlay::rows`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// A settings option (Graphics: display + picture quality; Main: Volume).
    Opt(Opt),
    /// A binding slot of one input kind (Controls page): capture the next
    /// input and bind it to the slot.
    Bind(Kind, usize),
    /// Reset one input kind to its defaults (Controls page).
    Reset(Kind),
    /// Split-screen page: capture the next pad / BLE press (or any key) as player 2's
    /// input ("Assign player 2…", directly under the Player-2 controller
    /// row). Greyed while the staged Split value is off.
    P2Assign,
    /// Main: back to the game (closes the screen, D2 auto-save applies).
    Resume,
    /// Main: open the Graphics page.
    Graphics,
    /// Main: open the Performance overlay page.
    PerfPage,
    /// Graphics: stage the built-in defaults and apply the live ones.
    ResetGraphics,
    /// Open the Controls page (Main page).
    Controls,
    /// Open the Split-screen page (Main page).
    SplitScreen,
    /// Leave a sub-page (back to Main).
    Back,
    /// Main: open the save/data folder in the file manager (U15).
    OpenSaveFolder,
    /// Graphics: open (creating if missing) the texture packs folder in the
    /// file manager — where the Texture pack row's choices come from.
    OpenPacksFolder,
    /// Main: quit the game (two confirms, U3).
    Quit,
    /// Graphics: the restart banner's "Restart now" row (U16). Only on the
    /// page while restart-only changes are pending (the banner's row).
    RestartNow,
    /// Main (Android/iOS only): move the on-screen touch controls.
    TouchLayout,
    /// Main (Android/iOS only): on-screen buttons shown / only the menu button.
    TouchHidden,
    /// Main: drag the flight-HUD elements and the performance overlay
    /// (`hud_edit.rs`).
    HudLayout,
    /// Main: raise every test in both save files to gold, which opens every
    /// class, bonus game and Birdman (`unlock.rs`). Two confirms like Quit,
    /// then a restart (Android: close and reopen, like an import).
    UnlockAll,
    /// Main, under Unlock everything, only while `pw64.eep.before-unlock`
    /// exists: copy that (first) backup back over the save, then reload it
    /// like Unlock everything.
    RestoreUnlock,
    /// Main: copy the save out to a file the player picks.
    ExportSave,
    /// Main: replace the save with a picked file, then restart.
    ImportSave,
    /// Main (Android only, after an import): close the app so the next
    /// start loads the imported save.
    CloseApp,
    /// Controls (desktop): the controller's settings trigger: capture one
    /// button, or two or three held together (`input::PadTrigger`).
    PadTrigger,
    /// Controls (desktop): open the Controller setup page.
    PadSetup,
    /// Controller setup: start the guided setup of a controller's raw
    /// inputs; while it runs, confirming skips the current step.
    SetupStart,
    /// Controller setup: remove the custom setup of the n-th connected pad
    /// (an index into `input::generic::diagnostics`).
    SetupRemove(usize),
}

/// Which input kind a Bind / Reset row edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Keyboard,
    Gamepad,
}

/// The overlay pages (U2): Main ("Paused": Resume / Controls / Display &
/// graphics / Volume), Graphics (display + picture quality), Controls
/// (rebinding) and Split (two players: player 2's input, layout, rules).
/// B / Escape on a sub-page goes back to Main.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    Graphics,
    Controls,
    Split,
    /// The performance overlay (`perf.rs`): what it shows and where.
    Perf,
    /// Controller setup (under Controls): generic controllers, their GUIDs
    /// and live raw inputs, the guided raw setup (`input/raw.rs`).
    PadSetup,
}

impl Page {
    /// Index into the per-page panel-height cache (`Overlay::page_body`).
    fn index(self) -> usize {
        match self {
            Page::Main => 0,
            Page::Graphics => 1,
            Page::Controls => 2,
            Page::Split => 3,
            Page::Perf => 4,
            Page::PadSetup => 5,
        }
    }
}

/// How many pages (`Page::index` is the slot).
const N_PAGES: usize = 6;

/// The conditions a panel height was measured at: the safe egui screen
/// (points) and the zoom. A change of either re-measures (text wraps and
/// the drawing's height cap follow the screen, heights follow the zoom).
#[derive(Debug, Clone, Copy, PartialEq)]
struct PanelKey {
    screen: egui::Vec2,
    zoom: f32,
}

/// Android/iOS: touch-sized rows, no file manager, and an app that can't
/// relaunch itself.
const MOBILE: bool = cfg!(any(target_os = "android", target_os = "ios"));

/// The least height the Controls binding list gets under the controller
/// drawing (about two rows; the rest scrolls). Rows are finger-sized on
/// Android/iOS.
const MIN_LIST_H: f32 = if MOBILE { 100.0 } else { 64.0 };
/// The smallest body the panel takes (a measurement can come back tiny on a
/// degenerate first frame; the cap governs on really small screens).
const MIN_BODY: f32 = 120.0;
/// Panel chrome (title bar + frame margins) in points, estimated until the
/// first pass measures it (outer height minus body height).
const CHROME_EST: f32 = 64.0;
/// The body height the panel starts with (the old one-size height) until
/// the current page's content is measured.
const BODY_DEFAULT: f32 = 430.0;

/// The display-cutout safe insets in surface px (Android reads them in
/// `android.rs`; the other platforms have none).
#[cfg(target_os = "android")]
fn safe_insets_px() -> [f32; 4] {
    crate::android::cutout_insets()
}

/// The display-cutout safe insets in surface px (desktop: none).
#[cfg(not(target_os = "android"))]
fn safe_insets_px() -> [f32; 4] {
    [0.0; 4]
}

/// The area the panel fits in: `full` (egui points) shrunk by the cutout
/// insets (`[left, top, right, bottom]` surface px, `ppp` px per point)
/// symmetrically — each axis loses its larger inset on both sides, so the
/// centre stays the screen's centre.
fn safe_screen(full: egui::Rect, insets_px: [f32; 4], ppp: f32) -> egui::Rect {
    let [l, t, r, b] = insets_px.map(|v| v / ppp.max(f32::EPSILON));
    full.shrink2(egui::vec2(l.max(r), t.max(b)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    /// Performance overlay page: frame time, graph, 1% lows, CPU, GPU, corner
    /// (all live; `perf::set_cfg` from `apply_live`).
    PerfFrametime,
    PerfGraph,
    PerfLows,
    PerfCpu,
    PerfGpu,
    PerfCorner,
    Msaa,
    Scale,
    Filter,
    TexFilter,
    /// Texture pack (`[graphics] texture_pack`): the pack folder the game
    /// replaces decoded textures from (`packs.rs`). Restart-only, exactly
    /// like Fill screen. Overridden by `PW64_TEX_PACKS` (disabled row).
    TexturePack,
    Widescreen,
    FillScreen,
    InfiniteLod,
    InfiniteViewDistance,
    Fps,
    Vsync,
    DisplayMode,
    Resolution,
    Volume,
    /// OLED care (O3): the HUD drifts (spreads burn-in) and dims.
    OledDrift,
    OledBrightness,
    /// U25: the window title shows the frame rate.
    ShowFps,
    /// U26: pause (open the overlay) when the window loses focus or the
    /// last controller disconnects (Main page).
    PauseBackground,
    /// Experimental plane variant of the gyrocopter (Main page): live from
    /// the next test start (`pw64_game::set_plane`); plane runs save nothing.
    Plane,
    /// Switch 2 pads over Bluetooth LE (`ble.rs`, Controls page): live,
    /// switches the scanner on/off without a restart.
    Ble,
    /// Split-screen, two players on one screen (Split-screen page): live, the
    /// game switches in its next menu state that holds no test (same switch
    /// as the main menu's Players item).
    Split,
    /// Which input method drives player 2 in split-screen (Split-screen page):
    /// live while split-screen runs (`input::set_p2`).
    P2Input,
    /// Split-screen pilot collisions (Split-screen page): live from the next
    /// test start (`pw64_game::set_split_collide`, read at each test start).
    Collisions,
    /// Split-screen "Share best score" (Split-screen page): live, read when the
    /// results close (`pw64_game::set_split_share`).
    ShareScores,
    /// Split-screen view layout, top/bottom or left/right (Split-screen page):
    /// live from the next test start (`pw64_game::set_split_layout`).
    SplitLayout,
}

/// Frame-rate choices (the running one is added if it's another rate).
const FPS_STEPS: [opts::Fps; 8] = [
    opts::Fps::Monitor,
    opts::Fps::Hz(30),
    opts::Fps::Hz(60),
    opts::Fps::Hz(120),
    opts::Fps::Hz(144),
    opts::Fps::Hz(165),
    opts::Fps::Hz(240),
    opts::Fps::Uncapped,
];

const MSAA_STEPS: [u32; 3] = [1, 4, 8];
/// Render resolution steps (`PW64_SCALE`), fractions of the window size;
/// below 1 upscales (blurry), above 1 supersamples.
const SCALE_STEPS: [f32; 7] = [0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0];
/// Volume in permille, 10 % steps.
const VOLUME_STEPS: [u32; 11] = [0, 100, 200, 300, 400, 500, 600, 700, 800, 900, 1000];
/// Stick deflection (raw N64 units) that counts as a d-pad press.
const NAV_STICK: i8 = 40;
const REPEAT_DELAY: Duration = Duration::from_millis(350);
const REPEAT_RATE: Duration = Duration::from_millis(120);
/// The keep-resolution countdown (S8b): how long an applied exclusive
/// resolution stays up without a confirm before it reverts.
const REVERT: Duration = Duration::from_secs(10);
/// A gamepad capture gives up after this long (a keyboard capture waits
/// indefinitely: the next `on_key` press ends it).
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the Quit row stays armed ("Press again to quit", U3).
const QUIT_ARM: Duration = Duration::from_secs(3);
/// How long the Unlock everything row stays armed: long enough to read the
/// warning under it.
const UNLOCK_ARM: Duration = Duration::from_secs(15);
/// The backup of the save an unlock replaces (`<eep>` + this, then `-2`, …).
const UNLOCK_BACKUP: &str = ".before-unlock";
/// The backup of the save a restore replaces (same numbering).
const RESTORE_BACKUP: &str = ".before-restore";
/// What follows a save change, in the warnings below ([`reload_command`]).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
macro_rules! then_reload {
    () => {
        "Birdman64 then restarts."
    };
}
#[cfg(any(target_os = "android", target_os = "ios"))]
macro_rules! then_reload {
    () => {
        "Then close Birdman64 and open it again."
    };
}
/// The armed restore row's warning.
const RESTORE_WARNING: &str = concat!(
    "This puts back your save from before you first used Unlock everything. Anything you \
     played since then is lost. ",
    then_reload!(),
    " Your current save is kept as pw64.eep.before-restore in the save folder."
);
/// The armed Unlock everything row's warning (the confirm dialog).
const UNLOCK_WARNING: &str = concat!(
    "This gives a gold medal on every test in both save files and unlocks every class, the \
     bonus games and Birdman. ",
    then_reload!(),
    " It can't be undone by playing: your current save is kept as pw64.eep.before-unlock in \
     the save folder, and \"Restore save from before unlock\" here puts it back."
);
/// How long the Assign-player-2 row confirms a just-applied assignment
/// ("Player 2 now uses: …") before naming the current controller again.
const P2_ASSIGN_CONFIRM: Duration = Duration::from_secs(4);
/// A nav move scrolls the selected row into view for this long after the
/// overlay opens: the panel fades in over egui's animation time, and a
/// scroll queued on the first (still tiny, invisible) frame — nav keys fed
/// at open, a pad press right at open — centres the row in a viewport that
/// isn't at its final size and is lost. Re-applying until the fade is done
/// centres it at the real one.
const FADE_FOLLOW: Duration = Duration::from_millis(500);

/// Menu actions use physical positions independently of game rebinding.
/// Nintendo's south/east buttons are B/A, the reverse of Xbox's A/B.
fn navigation_footer(family: Option<input::PadFamily>) -> String {
    let (confirm, back) = match family {
        Some(input::PadFamily::Generic) => ("South button", "East button"),
        Some(family) => (
            input::button_name(Button::South, family),
            input::button_name(Button::East, family),
        ),
        None => return "Up/Down: Select   Left/Right: Change   Enter: Confirm   Esc: Back".into(),
    };
    format!(
        "Up/Down: Select   Left/Right: Change   Enter / {confirm}: Confirm   Esc / {back}: Back"
    )
}

/// A binding capture in progress (`Overlay::capture`): which kind + slot
/// row is being captured, the slot's name (bind target), and when it
/// started (the gamepad capture times out).
struct Capture {
    kind: Kind,
    slot: usize,
    name: &'static str,
    started: Instant,
}

/// A player-2 assignment capture in progress (`Overlay::p2_capture`, the
/// "Assign player 2" row): when it started (it times out like a Bind
/// capture). What to assign arrives via `input::take_captured_source` (pad /
/// BLE press) or `on_key` (any key but Escape → keyboard).
struct P2Capture {
    started: Instant,
}

/// Restart-only options as the running game uses them (env > config >
/// default; captured once, they can't change until a restart). Frame rate
/// and V-Sync are live (in `Gpu`), so they are not here any more.
#[derive(Clone)]
struct Running {
    msaa: u32,
    widescreen: Option<f32>,
    fill_screen: bool,
    /// The config's texture pack name (None = off); what a restart runs
    /// with unless `PW64_TEX_PACKS` overrides it (`opts::texture_pack_env`).
    texture_pack: Option<String>,
    infinite_lod: bool,
    infinite_view_distance: bool,
}

/// The S8b keep-resolution countdown: what to go back to when an applied
/// exclusive resolution is not confirmed in time (the previous display mode
/// and `fullscreen_res`).
struct Revert {
    mode: opts::DisplayMode,
    res: Option<opts::Res>,
    deadline: Instant,
}

/// The previous display mode + resolution a revert restores.
type RevertTo = (opts::DisplayMode, Option<opts::Res>);

/// The overlay: staged restart options, mirrors of the live ones, and the
/// egui state. Created on first open.
pub struct Overlay {
    ctx: egui::Context,
    renderer: Option<EguiRenderer>,
    /// Cleared by Escape / B / Start / Close / the window's X; the window
    /// closes the overlay when `render` returns false.
    show: bool,
    running: Running,
    // Staged (restart) options.
    msaa: u32,
    widescreen: Vec<Option<String>>,
    widescreen_sel: usize,
    /// Staged fill screen (restart-only, like widescreen).
    fill_screen: bool,
    /// Texture pack choices — Off first, then the pack folders in the data
    /// dir's `packs/` (`packs::list_packs`, read once at creation) — and the
    /// staged index. Restart-only, exactly like fill screen.
    pack_choices: Vec<Option<String>>,
    texture_pack_sel: usize,
    /// Staged infinite LOD / view distance (restart-only, read before boot).
    infinite_lod: bool,
    infinite_view_distance: bool,
    /// S8: the staged widescreen is the monitor default from "Reset to
    /// defaults": saving removes the key (the file follows the display)
    /// instead of pinning a value. Cleared by any Widescreen row change.
    widescreen_follow: bool,
    /// S7: the restart-only values (MSAA, widescreen aspect, fill screen,
    /// texture pack, infinite LOD / view distance) this session last saved;
    /// `open` stages these instead of the running ones while that restart is
    /// pending.
    saved_restart: Option<Running>,
    fps: Vec<opts::Fps>,
    fps_sel: usize,
    vsync: bool,
    // Live options: pushed to the window's `Gpu` every frame.
    scale: f32,
    filter: FilterMode,
    /// Texture filter (`PW64_FILTER`): the window renderer's, live.
    tex_filter: TexFilter,
    /// Display mode choices (Exclusive left out when the window can't do
    /// it) and the staged index. Left/right only stages; A/Enter applies
    /// (a monitor mode switch per step would flicker for seconds).
    display_choices: Vec<opts::DisplayMode>,
    display_mode_sel: usize,
    /// Resolution choices for an exclusive fullscreen: the desktop mode
    /// (`None`, labelled `res_desktop`) first, then the monitor's video
    /// modes, highest first.
    res_choices: Vec<Option<opts::Res>>,
    res_sel: usize,
    /// The desktop choice's label (the monitor's current mode).
    res_desktop: String,
    /// A resolution change waiting to be applied (staged like the mode).
    apply_display_mode: bool,
    apply_res: bool,
    /// The running display mode / exclusive resolution (mirrored from the
    /// window every frame; the staged values are compared against these
    /// for the restart banner and the Save toast).
    running_mode: opts::DisplayMode,
    running_res: Option<opts::Res>,
    /// The keep-resolution countdown (`None`: not running).
    revert: Option<Revert>,
    /// A revert decision (timeout / B) waiting for `apply_live`, which
    /// alone can reach the window.
    pending_revert: Option<RevertTo>,
    /// Volume in permille (0..1000); applied live on change.
    volume: u32,
    /// OLED care (O3, live): the HUD drifts and dims by these.
    oled_drift: bool,
    oled_brightness: f32,
    /// U25 (live): the performance overlay's FPS counter (and the frame rate
    /// in the window title).
    show_fps: bool,
    /// The overlay's extras (live); `fps` mirrors `show_fps` in `perf_cfg`.
    perf: crate::perf::Cfg,
    /// U26 (live): pause when the window loses focus / the last pad
    /// disconnects (Main page row).
    pause_background: bool,
    /// Staged gyrocopter plane variant (live from the next test start).
    plane: opts::PlaneMode,
    /// Switch 2 pads over BLE (live: `ble::set_enabled` on change).
    ble: bool,
    /// Split-screen (live: `input::request_split` on change; the game
    /// applies it in its next menu state that holds no test).
    split: bool,
    /// Staged pilot collisions (live from the next test start, like P2's
    /// controller routing; greyed while the staged Split value is off).
    collisions: bool,
    /// Staged best-score sharing (live; greyed like collisions).
    share_scores: bool,
    /// Staged split-screen layout (live from the next test start, like
    /// collisions; greyed while the staged Split value is off).
    split_layout: input::SplitLayout,
    /// The Player-2 controller choices ([`p2_choices`]: all gamepads, one
    /// per connected pad, keyboard, BLE — plus a saved-but-unconnected pad)
    /// and the staged index. Restaged at open.
    p2_choices: Vec<P2Choice>,
    p2_sel: usize,
    /// Toast queued by a close that saved restart-pending changes (or
    /// failed to save); the window takes it (`take_toast`) and shows it
    /// over the game.
    saved_toast: Option<String>,
    /// The staged values as they were at open (D2): close() saves only what
    /// differs from this snapshot.
    snapshot: config::SavedSettings,
    /// The staged scale's target size in px (`Gpu::fb_size_for_scale`,
    /// shown next to the Render resolution row).
    fb: (u32, u32),
    /// Quit row state (U3): the arm time while "Press again to quit" shows
    /// (`None`: not armed), and a confirmed quit the window takes with
    /// [`Overlay::take_quit`] after the close-save.
    quit_armed: Option<Instant>,
    quit_requested: bool,
    /// Unlock everything row: armed like Quit (the warning shows), and the
    /// last attempt's outcome when it didn't restart (shown under the row).
    unlock_armed: Option<Instant>,
    unlock_status: Option<String>,
    /// The restore row: same arm + status, and whether the unlock backup
    /// exists (checked at open, so `rows()` touches no files).
    restore_armed: Option<Instant>,
    restore_status: Option<String>,
    restore_available: bool,
    /// "Move touch controls" chosen ([`Overlay::take_touch_edit`]).
    touch_edit_requested: bool,
    /// "Move HUD" chosen ([`Overlay::take_hud_edit`]).
    hud_edit_requested: bool,
    /// A confirmed "Restart now" (U16) the window takes with
    /// [`Overlay::take_restart`] after the close-save: spawn + exit there.
    restart_requested: bool,
    /// Why the last "Restart now" failed to spawn (shown under the restart
    /// banner, U16); cleared with the banner itself.
    restart_error: Option<String>,
    /// The last save export / import result for the Main page's status line
    /// (text, is an error).
    transfer_status: Option<(String, bool)>,
    /// The save on disk was replaced (import, Unlock everything, restore)
    /// and the app can't restart itself (Android): the "Close Birdman64"
    /// row shows.
    reopen_pending: bool,
    /// The monitor's refresh rate in whole Hz (the Frame-rate row's
    /// "Match display ({hz} Hz)" value, U5); `None`: unknown.
    monitor_hz: Option<u32>,
    /// A binding capture in progress (`None`: idle).
    capture: Option<Capture>,
    /// A player-2 assignment capture in progress ("Assign player 2", None:
    /// idle).
    p2_capture: Option<P2Capture>,
    /// The last successful player-2 assignment (`apply_p2`): when it was
    /// applied and its row label, so the Assign row can confirm it for a few
    /// seconds (`None`: nothing applied since the last capture armed).
    p2_assigned: Option<(Instant, String)>,
    /// Red line for a rejected key ("reserved") or a timed-out pad capture.
    capture_error: Option<String>,
    /// The "Open settings" row's capture in progress: when it started
    /// (`None`: idle).
    trigger_capture: Option<Instant>,
    /// Controller setup: the guided raw setup in progress (`None`: idle).
    wizard: Option<input::raw::Wizard>,
    /// Controller setup's status line (text, is an error): a step's
    /// rejection, the saved / removed confirmation.
    setup_status: Option<(String, bool)>,
    /// Window scale factor (physical px per egui point) times the UI zoom
    /// (U1): pointer events divide by this.
    ppp: f32,
    /// Queued pointer events for the next frame (positions in egui points).
    events: Vec<egui::Event>,
    /// Selection and pad-nav edge/repeat state. `sel` indexes the current
    /// page's `rows()` vector.
    sel: usize,
    /// The page shown (U2: Main, Graphics, Controls).
    page: Page,
    /// The Main row that opened the current sub-page (`back()` rests the
    /// selection on it).
    main_row: Row,
    /// The chosen panel body height (`fixed_size` height) for each page
    /// (`Page::index`), measured from that page's content and keyed by the
    /// conditions ([`PanelKey`]) it was measured at: the panel changes size
    /// between pages but never within one (row changes, banners and capture
    /// prompts scroll instead). `None`: not measured yet.
    page_body: [Option<(f32, PanelKey)>; N_PAGES],
    /// The body height in use right now: set from `page_body` on page entry
    /// (`apply_page_body`), otherwise while a page is shown only when its
    /// measurement first arrives (unmeasured page: the first open of each
    /// page and after a resize).
    body_h: f32,
    /// Measured panel chrome (title bar + frame margins) in points: the
    /// outer height minus the body height of the last drawn panel. Caps the
    /// body (the total stays inside the screen); estimated before the first
    /// pass ([`CHROME_EST`]).
    chrome: f32,
    /// The display-cutout safe insets in surface px (`safe_insets_px`): the
    /// panel is sized to stay off the cutout (`safe_screen`); the egui
    /// screen rect, backdrop and pointer coordinates stay surface-wide.
    insets_px: [f32; 4],
    /// True while pad/keyboard navigation just moved the selection: the
    /// ScrollArea scrolls the selected row back into view (U1). Hover/click
    /// don't move the view (the pointer is already there).
    follow_sel: bool,
    prev_pad: input::Pad,
    held_dir: Option<i32>,
    next_repeat: Option<Instant>,
    started: Instant,
}

impl Overlay {
    pub fn new() -> Self {
        let running = Running {
            msaa: opts::msaa(),
            widescreen: opts::widescreen(),
            fill_screen: opts::fill_screen(),
            texture_pack: crate::config::get().graphics.texture_pack.clone(),
            infinite_lod: opts::infinite_lod(),
            infinite_view_distance: opts::infinite_view_distance(),
        };
        let staged_fill = running.fill_screen;
        let staged_lod = running.infinite_lod;
        let staged_distance = running.infinite_view_distance;
        // Staged lists up front so the overlay is consistent before open()
        // (open re-stages from the live values; `staged_settings` reads
        // these in tests).
        let (widescreen, widescreen_sel) = widescreen_choices(running.widescreen);
        let (fps, fps_sel) = fps_choices(opts::Fps::Monitor);
        // The Texture pack row: Off first, then the packs folder's folders.
        let (pack_choices, texture_pack_sel) = pack_choices(&running.texture_pack);
        // The Player-2 controller row: the configured routing (the live one
        // while split-screen runs) and the connected pads.
        let saved_p2 = input::p2_current();
        let pads = input::connected_pad_names();
        let p2 = p2_choices(&pads, &saved_p2);
        let p2_sel = p2_select(&p2, &pads, &saved_p2);
        Self {
            ctx: egui::Context::default(),
            renderer: None,
            show: false,
            msaa: running.msaa,
            running,
            widescreen,
            widescreen_sel,
            fill_screen: staged_fill,
            pack_choices,
            texture_pack_sel,
            infinite_lod: staged_lod,
            infinite_view_distance: staged_distance,
            widescreen_follow: false,
            saved_restart: None,
            split: input::split_wanted(),
            collisions: input::live_split_collisions(),
            share_scores: input::live_split_share(),
            split_layout: input::live_split_layout(),
            p2_choices: p2,
            p2_sel,
            fps,
            fps_sel,
            vsync: false,
            scale: 1.0,
            filter: FilterMode::Linear,
            tex_filter: TexFilter::Bilinear,
            display_choices: display_mode_choices(true),
            display_mode_sel: 0,
            res_choices: vec![None],
            res_sel: 0,
            res_desktop: "Desktop".into(),
            apply_display_mode: false,
            apply_res: false,
            running_mode: opts::DisplayMode::Windowed,
            running_res: None,
            revert: None,
            pending_revert: None,
            volume: 1000,
            oled_drift: opts::oled_drift(),
            oled_brightness: opts::oled_brightness(),
            show_fps: opts::show_fps(),
            perf: crate::perf::cfg(),
            pause_background: opts::pause_in_background(),
            plane: opts::live_plane(),
            ble: crate::ble::is_on(),
            saved_toast: None,
            snapshot: config::SavedSettings::default(),
            fb: (960, 720),
            quit_armed: None,
            quit_requested: false,
            unlock_armed: None,
            unlock_status: None,
            restore_armed: None,
            restore_status: None,
            restore_available: false,
            touch_edit_requested: false,
            hud_edit_requested: false,
            restart_requested: false,
            restart_error: None,
            transfer_status: None,
            reopen_pending: false,
            monitor_hz: None,
            capture: None,
            p2_capture: None,
            p2_assigned: None,
            capture_error: None,
            trigger_capture: None,
            wizard: None,
            setup_status: None,
            ppp: 1.0,
            events: Vec::new(),
            sel: 0,
            page: Page::Main,
            main_row: Row::Resume,
            page_body: [None; N_PAGES],
            body_h: BODY_DEFAULT,
            chrome: CHROME_EST,
            insets_px: [0.0; 4],
            follow_sel: false,
            prev_pad: input::Pad::default(),
            held_dir: None,
            next_repeat: None,
            started: Instant::now(),
        }
    }

    /// Opens: stage the current settings, then route the pads here. The
    /// caller pauses the OS core.
    pub fn open(&mut self, gpu: &Gpu) {
        self.show = true;
        self.sel = 0;
        self.page = Page::Main;
        // The panel keeps each page's measured size across opens.
        self.apply_page_body();
        self.events.clear();
        self.capture = None;
        self.capture_error = None;
        self.apply_display_mode = false;
        self.apply_res = false;
        self.revert = None;
        self.pending_revert = None;
        self.restart_error = None;
        self.unlock_armed = None;
        self.restore_armed = None;
        self.restore_available = pw64_platform::headless::eep_backup_path(UNLOCK_BACKUP).is_file();
        self.stage_restart_rows();
        // Frame rate and V-Sync are live: stage from the running values.
        (self.fps, self.fps_sel) = fps_choices(gpu.fps);
        self.vsync = gpu.vsync;
        self.scale = gpu.scale;
        self.filter = gpu.filter;
        self.tex_filter = gpu.renderer.options.filter;
        // OLED care is live: stage from the running values (O3).
        self.oled_drift = gpu.oled_drift;
        self.oled_brightness = gpu.oled_brightness;
        // U25/U26 live rows stage from the window too.
        self.show_fps = gpu.show_fps;
        self.perf = crate::perf::cfg();
        self.pause_background = gpu.pause_background;
        // Plane variant (live): the value in force.
        self.plane = opts::live_plane();
        // BLE pads (live): the switch as it stands.
        self.ble = crate::ble::is_on();
        // Pilot collisions, score sharing, layout (live): the values in
        // force (env, file or a live change from an earlier open).
        self.collisions = input::live_split_collisions();
        self.share_scores = input::live_split_share();
        self.split_layout = input::live_split_layout();
        self.fb = gpu.fb_size_for_scale(self.scale);
        // Display mode (live): stage the running one; Exclusive is left out
        // of the choices when this window can't do it (Wayland).
        self.display_choices = display_mode_choices(gpu.exclusive_ok);
        self.display_mode_sel = self
            .display_choices
            .iter()
            .position(|&m| m == gpu.display_mode)
            .unwrap_or(0);
        // Resolution choices (used in exclusive fullscreen only): the
        // monitor's current mode first, then every video mode.
        let monitor = gpu.window.current_monitor();
        // U5: the Frame-rate row names the rate it tracks.
        self.monitor_hz = crate::window::monitor_mhz(&gpu.window)
            .filter(|hz| *hz > 0)
            .map(|hz| (hz + 500) / 1000);
        self.res_desktop = monitor.as_ref().map_or_else(
            || "Desktop".into(),
            |m| {
                let s = m.size();
                match m.refresh_rate_millihertz() {
                    None | Some(0) => "Desktop".into(),
                    Some(hz) => format!(
                        "Desktop ({}×{} @ {} Hz)",
                        s.width,
                        s.height,
                        (hz + 500) / 1000
                    ),
                }
            },
        );
        let modes = monitor
            .as_ref()
            .map(|m| {
                m.video_modes()
                    .map(|v| {
                        (
                            v.size().width,
                            v.size().height,
                            (v.refresh_rate_millihertz() + 500) / 1000,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.res_choices = resolution_choices(modes);
        self.res_sel = self
            .res_choices
            .iter()
            .position(|r| *r == gpu.fullscreen_res)
            .unwrap_or(0);
        self.running_mode = gpu.display_mode;
        self.running_res = gpu.fullscreen_res;
        // U1: pointer coordinates divide by ppp * zoom.
        let native_ppp = gpu.window.scale_factor() as f32;
        self.ppp = native_ppp * ui_zoom(gpu.config.height, native_ppp);
        self.volume = (audio::volume() * 1000.0).round().clamp(0.0, 1000.0) as u32;
        // D2: what the screen shows right now; close() saves what differs.
        self.snapshot = self.staged_settings();
        OPEN.store(true, Ordering::Release);
        input::overlay_toggled(true);
        // Whatever is held right now (the pad that opened it) is not a press.
        self.prev_pad = input::overlay_pad();
        self.held_dir = nav_dir(self.prev_pad);
        self.next_repeat = None;
    }

    /// Closes: hand the pads back to the game. The caller unpauses the OS
    /// core (window.rs). Every close path funnels here (D2): the staged
    /// values that differ from the snapshot taken in `open` are saved.
    pub fn close(&mut self) {
        self.show = false;
        // A pad capture still armed (the pad Select that closed the overlay)
        // must not outlive it.
        self.end_capture();
        self.end_p2_capture();
        // The guided setup and the setup page's diagnostics end with it.
        self.end_trigger_capture();
        self.stop_wizard(false);
        input::generic::set_diagnostics(false);
        // Closing keeps what was applied: the countdown has nothing to revert
        // to once the overlay stops redrawing.
        self.revert = None;
        // D2 auto-save: write what changed since open. A restart-pending
        // close queues the usual toast, a failed save the error toast.
        self.save_changes();
        if OPEN.swap(false, Ordering::AcqRel) {
            input::overlay_toggled(false);
        }
    }

    /// S7: stages the restart-only rows (MSAA, widescreen, fill screen, ...)
    /// from what this session last saved (that restart is still pending),
    /// else from the running values, so a saved change can be undone before
    /// the restart. The banner and "(restart)" marks keep comparing against
    /// `running`. Split-screen (live) stages the game's state, or a switch
    /// still waiting for a menu (the main menu's item may have changed it).
    fn stage_restart_rows(&mut self) {
        let saved = self
            .saved_restart
            .clone()
            .unwrap_or_else(|| self.running.clone());
        self.msaa = saved.msaa;
        (self.widescreen, self.widescreen_sel) = widescreen_choices(saved.widescreen);
        self.fill_screen = saved.fill_screen;
        // Re-read the packs folder on every open: the player opens it from
        // here, drops a pack in and comes back to pick it.
        (self.pack_choices, self.texture_pack_sel) = pack_choices(&saved.texture_pack);
        self.infinite_lod = saved.infinite_lod;
        self.infinite_view_distance = saved.infinite_view_distance;
        self.split = input::split_wanted();
        self.widescreen_follow = false;
        // The Player-2 controller row stages the routing as it stands: the
        // live one while split-screen runs (a live change has been saved by
        // then), this session's choice or the configured one otherwise.
        let saved_p2 = input::p2_current();
        let pads = input::connected_pad_names();
        self.p2_choices = p2_choices(&pads, &saved_p2);
        self.p2_sel = p2_select(&self.p2_choices, &pads, &saved_p2);
    }

    /// The D2 auto-save, shared by `close` and the "Restart now" row (U16):
    /// writes what changed since the snapshot taken at open. A restart-pending
    /// save queues the usual toast, a failed save the error toast.
    fn save_changes(&mut self) {
        let staged = self.staged_settings();
        if staged != self.snapshot {
            match config::save_settings(changed_since(staged, &self.snapshot)) {
                Ok(()) => {
                    // S7: the next open stages these, not the running ones.
                    self.saved_restart = Some(Running {
                        msaa: self.msaa,
                        widescreen: choice_aspect(&self.widescreen[self.widescreen_sel]),
                        fill_screen: self.fill_screen,
                        texture_pack: self.pack_choices[self.texture_pack_sel].clone(),
                        infinite_lod: self.infinite_lod,
                        infinite_view_distance: self.infinite_view_distance,
                    });
                    let pending = self.pending_restart();
                    if !pending.is_empty() {
                        self.saved_toast = Some(format!(
                            "Saved. Restart Birdman64 to apply: {}",
                            pending.join(", ")
                        ));
                    }
                }
                Err(e) => {
                    eprintln!("[settings] {e}");
                    self.saved_toast = Some(format!("Couldn't save settings: {e}"));
                }
            }
        }
    }

    /// The toast from the last successful Save (`None`: nothing pending).
    /// Taken by the window after the overlay frame (`saved_toast`).
    pub fn take_toast(&mut self) -> Option<String> {
        self.saved_toast.take()
    }

    /// A confirmed quit (U3): taken by the window after `close` ran (the
    /// D2 auto-save has written the staged settings by then).
    pub fn take_quit(&mut self) -> bool {
        std::mem::take(&mut self.quit_requested)
    }

    /// "Move touch controls" was chosen (Android/iOS): taken by the window
    /// when the overlay closes, which then keeps the game paused.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
    pub fn take_touch_edit(&mut self) -> bool {
        std::mem::take(&mut self.touch_edit_requested)
    }

    /// "Move HUD" was chosen: taken by the window once the overlay closed
    /// (it enters the HUD edit mode; the game stays paused).
    pub fn take_hud_edit(&mut self) -> bool {
        std::mem::take(&mut self.hud_edit_requested)
    }

    /// A confirmed "Restart now" (U16): taken by the window like
    /// [`Overlay::take_quit`] after `close` ran (the D2 auto-save and the
    /// spawn have both happened; only the exit is left).
    pub fn take_restart(&mut self) -> bool {
        std::mem::take(&mut self.restart_requested)
    }

    /// Takes a finished save export / import (`save_transfer`): the Main
    /// page's status line says what happened. An import restarts the game
    /// (desktop) or asks to close the app (Android) to load the new save.
    fn poll_transfer(&mut self) {
        use crate::save_transfer::Outcome;
        let Some(outcome) = crate::save_transfer::poll() else {
            return;
        };
        self.transfer_status = match outcome {
            Outcome::Cancelled => None,
            Outcome::Exported => Some(("Save exported.".to_string(), false)),
            Outcome::Failed(e) => Some((e, true)),
            Outcome::Imported => match self.reload_saved(reload_command()) {
                Reload::Restarting => None,
                Reload::Reopen => Some((format!("Save imported. {REOPEN}"), false)),
                // A failed restart keeps the overlay: say what to do.
                Reload::Failed(e) => Some((
                    format!("Save imported. {e} Close Birdman64 and open it again."),
                    true,
                )),
            },
        };
    }

    /// Loads a save just replaced on disk (import, Unlock everything,
    /// restore; the game's writes are already frozen): restart with `cmd`
    /// (U16), or, with `None` (Android/iOS, which can't relaunch), show
    /// the "Close Birdman64" row and leave the player to reopen the app.
    fn reload_saved(&mut self, cmd: Option<std::io::Result<std::process::Command>>) -> Reload {
        let Some(cmd) = cmd else {
            self.reopen_pending = true;
            return Reload::Reopen;
        };
        self.restart_with(cmd);
        if self.restart_requested {
            return Reload::Restarting;
        }
        Reload::Failed(self.restart_error.take().unwrap_or_default())
    }

    /// Disarms the Quit row once its 3 s window has passed (U3). Called
    /// each overlay frame; a later confirm then arms it again instead of
    /// quitting.
    fn quit_check(&mut self) {
        if self.quit_armed.is_some_and(|t| t.elapsed() >= QUIT_ARM) {
            self.quit_armed = None;
        }
        if self.unlock_armed.is_some_and(|t| t.elapsed() >= UNLOCK_ARM) {
            self.unlock_armed = None;
        }
        if self
            .restore_armed
            .is_some_and(|t| t.elapsed() >= UNLOCK_ARM)
        {
            self.restore_armed = None;
        }
    }

    /// The restore row's second confirm: the first unlock backup back over
    /// the save (the current one backed up as `.before-restore`), then the
    /// restart. The unlock backup itself stays.
    fn restore_now(&mut self) {
        self.restore_with(
            || {
                use pw64_platform::headless as h;
                let backup = h::eep_read_backup(&h::eep_backup_path(UNLOCK_BACKUP))?;
                h::eep_edit_and_freeze(
                    |image| {
                        image.copy_from_slice(&backup);
                        true
                    },
                    RESTORE_BACKUP,
                )
            },
            reload_command(),
        );
    }

    /// `restore_now`'s body with the edit and the restart command injected
    /// (tests); outcomes as in [`Overlay::unlock_with`].
    fn restore_with(
        &mut self,
        apply: impl FnOnce() -> Result<pw64_platform::headless::EepEdit, String>,
        cmd: Option<std::io::Result<std::process::Command>>,
    ) {
        use pw64_platform::headless::EepEdit;
        self.restore_armed = None;
        self.restore_status = Some(match apply() {
            Err(e) => {
                eprintln!("[unlock] restore: {e}");
                format!("Couldn't restore: {e}. Your save wasn't changed.")
            }
            Ok(EepEdit::Unchanged) => "Your save already is the one from before the unlock.".into(),
            Ok(EepEdit::Written { backup }) => {
                eprintln!(
                    "[unlock] save restored; previous save kept as {}",
                    backup.display()
                );
                match self.reload_saved(cmd) {
                    Reload::Restarting => return,
                    Reload::Reopen => format!("Restored. {REOPEN}"),
                    Reload::Failed(e) => format!(
                        "Restored, but {}. Quit and start Birdman64 again: until then your \
                         progress isn't saved.",
                        lower_first(&e)
                    ),
                }
            }
        });
    }

    /// The Unlock everything row's second confirm: edit the save, then
    /// restart so the game loads it.
    fn unlock_now(&mut self) {
        self.unlock_with(
            || {
                let mut results = None;
                let edit = pw64_platform::headless::eep_edit_and_freeze(
                    |image| {
                        let r = crate::unlock::unlock_image(image);
                        let changed = r.contains(&crate::unlock::FileResult::Unlocked);
                        results = Some(r);
                        changed
                    },
                    UNLOCK_BACKUP,
                );
                edit.map(|e| {
                    (
                        e,
                        results.unwrap_or([crate::unlock::FileResult::AlreadyUnlocked; 2]),
                    )
                })
            },
            reload_command(),
        );
    }

    /// `unlock_now`'s body with the save edit and the restart command
    /// injected (tests). The save is edited first (backup + atomic write;
    /// further game writes are kept off the disk), then the U16 restart
    /// runs. Every way out that doesn't restart leaves a status line.
    fn unlock_with(
        &mut self,
        apply: impl FnOnce() -> Result<
            (
                pw64_platform::headless::EepEdit,
                [crate::unlock::FileResult; crate::unlock::FILES],
            ),
            String,
        >,
        cmd: Option<std::io::Result<std::process::Command>>,
    ) {
        use crate::unlock::FileResult;
        use pw64_platform::headless::EepEdit;
        self.unlock_armed = None;
        let (edit, files) = match apply() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[unlock] {e}");
                self.unlock_status =
                    Some(format!("Couldn't unlock: {e}. Your save wasn't changed."));
                return;
            }
        };
        let refused: Vec<String> = files
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r, FileResult::Refused(_)))
            .map(|(i, _)| format!("file {}", i + 1))
            .collect();
        match edit {
            EepEdit::Unchanged if refused.is_empty() => {
                self.unlock_status = Some("Everything is already unlocked.".into());
            }
            EepEdit::Unchanged => {
                self.unlock_status = Some(format!(
                    "Couldn't unlock: the save ({}) isn't one this game can read, so it was left \
                     as it is.",
                    refused.join(", ")
                ));
            }
            EepEdit::Written { backup } => {
                eprintln!(
                    "[unlock] save unlocked; previous save kept as {}",
                    backup.display()
                );
                // Unlocked, but if the restart fails this copy keeps running
                // with the old saves in memory (and no longer writes them):
                // say so plainly.
                self.unlock_status = match self.reload_saved(cmd) {
                    Reload::Restarting => None,
                    Reload::Reopen => Some(format!("Unlocked. {REOPEN}")),
                    Reload::Failed(e) => Some(format!(
                        "Unlocked, but {}. Quit and start Birdman64 again: until then your \
                         progress isn't saved.",
                        lower_first(&e)
                    )),
                };
            }
        }
    }

    /// The "Restart now" row (U16): save (the D2 auto-save), start this exe
    /// again with the original command line, then quit. A spawn failure
    /// keeps the overlay open: the banner stays and the status line says why.
    fn restart_now(&mut self) {
        self.restart_with(restart_command());
    }

    /// `restart_now`'s body, taking the command so tests can inject one
    /// without spawning anything real.
    fn restart_with(&mut self, cmd: std::io::Result<std::process::Command>) {
        self.save_changes();
        // Drop the U14 running marker before the new instance starts, or it
        // can find it (we quit only after the spawn) and toast "didn't close
        // properly".
        let lock = crate::paths::running_lock();
        // Only a marker that was there goes back on failure (tests and
        // non-window runs have none; creating one would leave a stray file).
        let had_lock = std::fs::remove_file(&lock).is_ok();
        // S9: hand over the single-instance lock; the new copy also waits a
        // few seconds for it (`sys::RESTARTED_ENV`) in case of a race.
        crate::sys::release_instance();
        let err = match cmd {
            Ok(mut cmd) => match cmd.env(crate::sys::RESTARTED_ENV, "1").spawn() {
                Ok(_) => {
                    // The window takes this after `close` ran (which already
                    // happened below via `show = false`) and exits the
                    // process; the spawned copy takes over.
                    self.restart_requested = true;
                    self.show = false;
                    return;
                }
                Err(e) => format!("Couldn't restart: {e}"),
            },
            Err(e) => format!("Couldn't restart: {e}"),
        };
        // Still running: put the marker and the instance lock back.
        if had_lock {
            let _ = std::fs::File::create(&lock);
        }
        crate::sys::reclaim_instance();
        self.restart_error = Some(err);
    }

    /// Arms a capture on a Bind row (confirm). A still-running capture is
    /// ended first (its pad capture disarmed).
    fn start_capture(&mut self, kind: Kind, slot: usize, name: &'static str) {
        self.end_capture();
        if kind == Kind::Gamepad {
            input::start_pad_capture();
        }
        self.capture_error = None;
        self.capture = Some(Capture {
            kind,
            slot,
            name,
            started: Instant::now(),
        });
    }

    /// Ends the running capture (done, cancelled, or the overlay closed):
    /// disarms the pad capture and re-syncs the pad edge state, so the
    /// button that ended the capture doesn't re-confirm the row.
    fn end_capture(&mut self) {
        if self.capture.take().is_some() {
            input::cancel_pad_capture();
            self.capture_error = None;
            self.prev_pad = input::overlay_pad();
        }
    }

    /// Gamepad capture poll + timeout, each overlay frame (the keyboard
    /// capture is driven by `on_key` instead).
    fn poll_capture(&mut self) {
        let Some(cap) = &self.capture else { return };
        if cap.kind != Kind::Gamepad {
            return;
        }
        if let Some(b) = input::take_captured_button() {
            let name = cap.name;
            input::bind_button(name, b);
            self.end_capture();
        } else if input::take_unknown_press() {
            // gilrs can't name that button: the pad needs a custom setup.
            self.end_capture();
            self.capture_error = Some(
                "That controller isn't recognised. Set it up in Controller setup (below the \
                 controller rows)."
                    .into(),
            );
        } else if cap.started.elapsed() >= CAPTURE_TIMEOUT {
            // Ended first (it clears the red line), then the message.
            self.end_capture();
            self.capture_error = Some("No button pressed. Select the row to try again.".into());
        }
    }

    /// The player-2 assignment poll + timeout, each overlay frame (the
    /// keyboard path is driven by `on_key` instead).
    fn poll_p2_capture(&mut self) {
        let Some(cap) = &self.p2_capture else { return };
        if let Some(p2) = input::take_captured_source() {
            self.apply_p2(p2);
            self.end_p2_capture();
        } else if cap.started.elapsed() >= CAPTURE_TIMEOUT {
            // Ended first (it clears the red line), then the message.
            self.end_p2_capture();
            self.capture_error = Some("No button pressed. Select the row to try again.".into());
        }
    }

    /// Ends the running player-2 assignment (done, cancelled, or the overlay
    /// closed): disarms the source capture and re-syncs the pad edge state,
    /// so the button that ended the capture doesn't re-confirm the row.
    fn end_p2_capture(&mut self) {
        if self.p2_capture.take().is_some() {
            input::cancel_source_capture();
            self.capture_error = None;
            self.prev_pad = input::overlay_pad();
        }
    }

    /// The "Open settings" capture poll + timeout, each overlay frame: the
    /// captured button or combination applies at once and is saved.
    fn poll_trigger_capture(&mut self) {
        let Some(started) = self.trigger_capture else {
            return;
        };
        if let Some(t) = input::trigger::take_capture() {
            self.end_trigger_capture();
            if !t.capturable() {
                let family = input::active_pad().map_or(input::PadFamily::Generic, |p| p.family);
                self.capture_error = Some(format!(
                    "{} on its own can't open settings: the game and this menu need it. \
                     Pick another button, or hold two or three together.",
                    t.label(family)
                ));
                return;
            }
            if let Err(e) = input::set_pad_trigger(t) {
                self.capture_error = Some(format!("Applied until you quit, but not saved: {e}"));
            }
        } else if started.elapsed() >= CAPTURE_TIMEOUT {
            self.end_trigger_capture();
            self.capture_error = Some("No button pressed. Select the row to try again.".into());
        }
    }

    /// Ends the trigger capture (done, cancelled, timed out, overlay
    /// closed); the buttons that ended it don't confirm a row.
    fn end_trigger_capture(&mut self) {
        if self.trigger_capture.take().is_some() {
            input::trigger::cancel_capture();
            self.prev_pad = input::overlay_pad();
        }
    }

    /// Opens Controller setup (from Controls): the input thread starts
    /// publishing the pads' raw state for it.
    fn enter_setup(&mut self) {
        input::generic::set_diagnostics(true);
        self.setup_status = None;
        self.page = Page::PadSetup;
        self.sel = 0;
        self.follow_sel = true;
        self.apply_page_body();
    }

    /// Back from Controller setup to Controls, selection on its row.
    fn leave_setup(&mut self) {
        self.stop_wizard(false);
        input::generic::set_diagnostics(false);
        self.page = Page::Controls;
        self.sel = self
            .rows()
            .iter()
            .position(|r| *r == Row::PadSetup)
            .unwrap_or(0);
        self.follow_sel = true;
        self.apply_page_body();
    }

    /// Starts the guided setup: the first step's capture takes any pad
    /// (the one that answers is the one set up).
    fn start_wizard(&mut self) {
        self.end_capture();
        self.end_p2_capture();
        self.wizard = Some(input::raw::Wizard::default());
        self.setup_status = None;
        self.arm_step();
    }

    /// Arms the capture for the current step, locked to the pad being set
    /// up once it is known.
    fn arm_step(&mut self) {
        let Some(w) = &self.wizard else { return };
        if let Some((_, _, want)) = w.current() {
            input::generic::start_capture(want, w.pad.as_ref().map(|(g, _)| g.clone()));
        }
    }

    /// Backspace / Delete / a click on the row: no input for this step.
    fn skip_step(&mut self) {
        if let Some(w) = self.wizard.as_mut() {
            w.skip();
            self.setup_status = None;
        }
        self.next_step();
    }

    /// After a step: arm the next one, or save once all are done.
    fn next_step(&mut self) {
        match &self.wizard {
            Some(w) if w.done() => self.finish_wizard(),
            Some(_) => self.arm_step(),
            None => {}
        }
    }

    /// The last step is done: apply the setup to that controller model
    /// (live, every connected pad of it) and save it to pw64.toml.
    fn finish_wizard(&mut self) {
        input::generic::cancel_capture();
        let Some(w) = self.wizard.take() else { return };
        // The press that finished it must not confirm a row.
        self.prev_pad = input::overlay_pad();
        let Some((guid, name)) = w.pad.clone() else {
            self.setup_status = Some(("Nothing was captured, so nothing changed.".into(), false));
            return;
        };
        self.setup_status = Some(
            match input::generic::set_profile(&guid, Some(w.profile())) {
                Ok(()) => (
                    format!("Saved: {name} now uses this setup, also after reconnecting."),
                    false,
                ),
                Err(e) => (format!("Applied until you quit, but not saved: {e}"), true),
            },
        );
    }

    /// Stops the guided setup without saving (Escape, another row, leaving
    /// the page, the overlay closing). `say`: leave a status line.
    fn stop_wizard(&mut self, say: bool) {
        if self.wizard.take().is_some() {
            input::generic::cancel_capture();
            self.prev_pad = input::overlay_pad();
            if say {
                self.setup_status = Some(("Setup stopped; nothing changed.".into(), false));
            }
        }
    }

    /// The guided setup's poll, each overlay frame: a captured input fills
    /// the step (or is refused as already used), then the next step arms.
    fn poll_setup(&mut self) {
        if self.wizard.is_none() {
            return;
        }
        if input::generic::take_refused() {
            self.setup_status = Some((
                "That controller is fully supported already and needs no setup. Use the \
                 one you want to set up, or Esc."
                    .into(),
                false,
            ));
        }
        let Some(c) = input::generic::take_capture() else {
            return;
        };
        let Some(w) = self.wizard.as_mut() else {
            return;
        };
        if w.pad.is_none() {
            w.pad = Some((c.guid.clone(), c.name.clone()));
        }
        let shown = c
            .inputs
            .iter()
            .map(input::raw::RawInput::to_config)
            .collect::<Vec<_>>()
            .join("+");
        self.setup_status = match w.take(c.inputs) {
            Ok(()) => None,
            Err(slot) => Some((
                format!(
                    "{shown} is already used for {}. Use another one, or Backspace to skip.",
                    slot_label(slot)
                ),
                true,
            )),
        };
        self.next_step();
    }

    /// A Remove row: the pad's model goes back to the controller bindings.
    fn remove_setup(&mut self, i: usize) {
        let pads = input::generic::diagnostics();
        // The list may have changed since the row was built: only a pad that
        // still has a custom setup can be the one meant.
        let Some(p) = pads.get(i).filter(|p| p.custom) else {
            return;
        };
        self.setup_status = Some(match input::generic::set_profile(&p.guid, None) {
            Ok(()) => (
                format!("Removed. {} uses the controller bindings again.", p.name),
                false,
            ),
            Err(e) => (format!("Removed until you quit, but not saved: {e}"), true),
        });
    }

    /// The Controller setup page: what the pads are, their live raw inputs,
    /// the guided setup, and where SDL mappings go.
    fn ui_pad_setup(&mut self, ui: &mut egui::Ui, rows: &[Row]) {
        let at = |r: Row| rows.iter().position(|&x| x == r).unwrap();
        ui.label(
            egui::RichText::new(
                "For controllers Birdman64 doesn't recognise, like generic USB joysticks and \
                 N64 clones: set up their raw buttons, axes and hats here.",
            )
            .size(14.0),
        );
        if let Some((text, is_error)) = &self.setup_status {
            let color = if *is_error {
                egui::Color32::LIGHT_RED
            } else {
                egui::Color32::LIGHT_GREEN
            };
            ui.colored_label(color, text);
        }
        let pads = input::generic::diagnostics();
        if pads.is_empty() {
            ui.weak(
                egui::RichText::new(
                    "No controller found. Plug one in: it shows here even without a mapping.",
                )
                .size(14.0),
            );
        }
        for p in &pads {
            ui.add_space(2.0);
            ui.strong(&p.name);
            ui.label(egui::RichText::new(pad_status_text(p)).size(14.0));
            ui.weak(egui::RichText::new(format!("GUID {}", p.guid)).size(13.0));
            ui.weak(egui::RichText::new(live_text(&p.readings)).size(13.0));
        }
        ui.add_space(4.0);
        let (row_text, hint) = match &self.wizard {
            None => ("Set up a controller\u{2026}".to_string(), None),
            Some(w) => {
                let step = match w.current() {
                    Some((_, prompt, _)) => format!(
                        "{prompt}\u{2026}  ({}/{})",
                        w.step + 1,
                        input::raw::STEPS.len()
                    ),
                    None => String::new(),
                };
                let hint = match &w.pad {
                    Some((_, n)) => {
                        format!("Setting up {n}. Backspace skips a step (or click it), Esc stops.")
                    }
                    None => "Use the controller you want to set up. Backspace skips a step \
                             (or click it), Esc stops."
                        .to_string(),
                };
                (step, Some(hint))
            }
        };
        let mut text = egui::RichText::new(row_text).size(16.0);
        if self.wizard.is_some() {
            text = text.color(egui::Color32::YELLOW);
        }
        self.selectable(ui, at(Row::SetupStart), text.into());
        if let Some(h) = hint {
            ui.weak(egui::RichText::new(h).size(13.0));
        }
        for &row in rows {
            if let Row::SetupRemove(i) = row {
                let name = pads.get(i).map_or("", |p| p.name.as_str());
                self.text_row(ui, at(row), &format!("Remove custom setup: {name}"));
            }
        }
        ui.add_space(4.0);
        for (line, warn) in mappings_lines(input::generic::mappings_info().as_ref()) {
            if warn {
                ui.colored_label(egui::Color32::ORANGE, egui::RichText::new(line).size(13.0));
            } else {
                ui.weak(egui::RichText::new(line).size(13.0));
            }
        }
        ui.add_space(4.0);
        self.text_row(ui, at(Row::Back), "\u{2039} Back");
    }

    /// Applies a captured player-2 input exactly like cycling the
    /// "Player 2 controller" row: the choices are restaged, the new value is
    /// selected (so that row shows it) and — while split-screen runs — the
    /// routing changes at once (`staged_settings` saves it either way).
    /// The captured pad was connected a press ago; if it dropped since, it
    /// keeps its own row, so the screen shows what was applied.
    fn apply_p2(&mut self, p2: input::P2Input) {
        let saved_p2 = input::p2_current();
        self.p2_choices = p2_choices(&input::connected_pad_names(), &saved_p2);
        let sel = self.p2_choices.iter().position(|c| c.input == p2);
        self.p2_sel = match sel {
            Some(i) => i,
            None => {
                let label = match &p2 {
                    input::P2Input::Gamepad(Some(n)) => format!("{n} (not connected)"),
                    input::P2Input::Keyboard => "Keyboard".into(),
                    input::P2Input::Ble => "Switch 2 (Bluetooth)".into(),
                    input::P2Input::Gamepad(None) => "All gamepads".into(),
                };
                self.p2_choices.push(P2Choice {
                    input: p2.clone(),
                    label,
                });
                self.p2_choices.len() - 1
            }
        };
        // Confirmation for the Assign row (a few seconds of "Player 2 now
        // uses: …" after the capture).
        self.p2_assigned = Some((Instant::now(), self.p2_choices[self.p2_sel].label.clone()));
        // Live: while split-screen runs, the routing changes at once (else
        // it is kept for the next switch-on).
        input::stage_p2(p2);
    }

    /// The next key of a keyboard capture (`on_key` routed it here).
    /// Reserved keys are rejected with a red line (the settings key never
    /// reaches the game, and F11 fullscreens instead of reaching it); any
    /// other key binds and ends the capture.
    fn capture_key(&mut self, code: KeyCode) {
        let Some(cap) = &self.capture else { return };
        if code == key() || code == KeyCode::F11 {
            // Reserved keys (U5 wording): the settings key by name, F11 by
            // what it actually does.
            let name = key_label(&format!("{code:?}"));
            self.capture_error = Some(if code == key() {
                format!(
                    "{name} opens settings and can't be used. Press another key, or Esc to cancel."
                )
            } else {
                format!(
                    "{name} switches fullscreen and can't be used. Press another key, or Esc to cancel."
                )
            });
            return;
        }
        let name = cap.name;
        input::bind_key(name, code);
        self.end_capture();
    }

    /// A on the banner (any confirm): keep the applied resolution (S8b).
    fn revert_confirm(&mut self) {
        self.revert = None;
    }

    /// B / Escape: revert now. `None` when nothing was pending.
    fn revert_action(&mut self) -> Option<RevertTo> {
        let r = self.revert.take()?;
        Some((r.mode, r.res))
    }

    /// Checked once per overlay frame: past the deadline, revert (S8b).
    fn revert_check(&mut self, now: Instant) -> Option<RevertTo> {
        if self.revert.as_ref().is_some_and(|r| now >= r.deadline) {
            self.revert_action()
        } else {
            None
        }
    }

    /// Points the staged Display mode / Resolution rows at `mode` / `res`
    /// (after a revert). A value missing from the choices keeps the row.
    fn restage_display(&mut self, mode: opts::DisplayMode, res: Option<opts::Res>) {
        if let Some(i) = self.display_choices.iter().position(|&m| m == mode) {
            self.display_mode_sel = i;
        }
        if let Some(i) = self.res_choices.iter().position(|r| *r == res) {
            self.res_sel = i;
        }
    }

    /// The staged Display mode choice.
    fn display_mode_choice(&self) -> opts::DisplayMode {
        self.display_choices[self.display_mode_sel]
    }

    /// The staged Resolution choice (`None` = the desktop mode).
    fn res_choice(&self) -> Option<opts::Res> {
        self.res_choices[self.res_sel]
    }

    /// Feeds one winit key event (called only while open). Repeats are
    /// allowed for the direction keys so holding scrolls. While a capture
    /// runs it owns the keyboard: Escape cancels, a keyboard capture binds
    /// the next key, everything else (nav, repeats) is ignored.
    pub fn on_key(&mut self, code: KeyCode, repeat: bool, pressed: bool) {
        if !pressed {
            return;
        }
        // The settings-trigger capture: Escape cancels, other keys wait.
        if self.trigger_capture.is_some() {
            if code == KeyCode::Escape {
                self.end_trigger_capture();
            }
            return;
        }
        // The guided controller setup owns the keyboard: Escape stops it
        // (nothing saved), Backspace / Delete skip the step.
        if self.wizard.is_some() {
            match code {
                KeyCode::Escape => self.stop_wizard(true),
                KeyCode::Backspace | KeyCode::Delete if !repeat => self.skip_step(),
                _ => {}
            }
            return;
        }
        if self.capture.is_some() {
            if code == KeyCode::Escape {
                self.end_capture();
            } else if !repeat
                && self
                    .capture
                    .as_ref()
                    .is_some_and(|c| c.kind == Kind::Keyboard)
            {
                self.capture_key(code);
            }
            return;
        }
        // The "Assign player 2" capture owns the keyboard: Escape cancels,
        // any other key assigns the keyboard to player 2.
        if self.p2_capture.is_some() {
            if code == KeyCode::Escape {
                self.end_p2_capture();
            } else if !repeat && !matches!(code, KeyCode::F10 | KeyCode::F11) {
                // F10/F11 are the overlay/fullscreen hotkeys, not a choice.
                self.apply_p2(input::P2Input::Keyboard);
                self.end_p2_capture();
            }
            return;
        }
        match code {
            KeyCode::ArrowUp => self.move_sel(-1),
            KeyCode::ArrowDown => self.move_sel(1),
            KeyCode::ArrowLeft => self.change(-1, false),
            KeyCode::ArrowRight => self.change(1, false),
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space if !repeat => self.confirm(),
            KeyCode::Escape => {
                // While the keep-resolution countdown runs, back reverts
                // instead of closing (the timeout would never fire once the
                // overlay stops redrawing). On a sub-page, back goes to
                // Main instead of closing.
                if self.revert.is_some() {
                    self.pending_revert = self.revert_action();
                } else if self.page != Page::Main {
                    self.back();
                } else {
                    self.show = false;
                }
            }
            _ => {}
        }
    }

    /// Cursor position from the window, physical px (surface coordinates,
    /// like the egui screen rect: no cutout shift).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        let pos = egui::pos2(x / self.ppp, y / self.ppp);
        self.events.push(egui::Event::PointerMoved(pos));
    }

    /// A finger lifted (Android touch end): egui forgets the pointer, so the
    /// next touch-down starts with a zero pointer delta. Without it the jump
    /// from the last finger position to the new one lands in the ScrollArea's
    /// first drag frame (drag-only sense: dragged on press) and throws the
    /// list back towards the top.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn pointer_gone(&mut self) {
        self.events.push(egui::Event::PointerGone);
    }

    /// Primary mouse button at physical px `(x, y)`.
    pub fn pointer_button(&mut self, x: f32, y: f32, pressed: bool) {
        self.events.push(egui::Event::PointerButton {
            pos: egui::pos2(x / self.ppp, y / self.ppp),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        });
    }

    /// Runs one overlay frame over the game frame already in `view` (after
    /// the game render, before present): pad navigation, the egui pass, the
    /// live settings. Returns false once the overlay wants to close.
    pub fn render(&mut self, gpu: &mut Gpu, view: &wgpu::TextureView) -> bool {
        self.poll_capture();
        self.poll_p2_capture();
        self.poll_setup();
        self.poll_trigger_capture();
        // The setup page's rows follow the connected pads: a pad unplugged
        // under the selection must not leave it past the end.
        self.sel = self.sel.min(self.rows().len().saturating_sub(1));
        self.poll_transfer();
        self.quit_check();
        self.pad_nav();
        self.running_mode = gpu.display_mode;
        self.running_res = gpu.fullscreen_res;
        // U1: the UI zooms with the window height (readable on a TV).
        // Pointer coordinates divide by ppp * zoom.
        let native_ppp = gpu.window.scale_factor() as f32;
        let zoom = ui_zoom(gpu.config.height, native_ppp);
        if (self.ctx.zoom_factor() - zoom).abs() > f32::EPSILON {
            // Takes effect at the start of the next pass. Only on change:
            // while it is pending egui replaces the fresh screen rect with
            // the previous pass's (its anti-jitter hack), so calling it
            // every frame would freeze the layout.
            self.ctx.set_zoom_factor(zoom);
        }
        self.ppp = native_ppp * zoom;
        // Follow the window size (the row shows the staged scale's pixels).
        self.fb = gpu.fb_size_for_scale(self.scale);
        let raw = raw_input_zoom(
            gpu,
            native_ppp,
            zoom,
            self.started.elapsed().as_secs_f64(),
            std::mem::take(&mut self.events),
        );
        // The display cutout (Android): `build_ui` keeps the panel out of
        // it. The egui screen rect stays the whole surface (backdrop and
        // pointer coordinates are surface-wide).
        self.insets_px = safe_insets_px();
        let ctx = self.ctx.clone();
        let out = ctx.run(raw, |ctx| self.build_ui(ctx));
        // S8b: the keep-resolution deadline is checked each overlay frame
        // (after the UI pass, so an expired banner never shows).
        if let Some(a) = self.revert_check(Instant::now()) {
            self.pending_revert = Some(a);
        }
        self.apply_live(gpu);
        // Load: draw over the game frame already in the target.
        paint(
            gpu,
            &self.ctx,
            &mut self.renderer,
            out,
            view,
            wgpu::LoadOp::Load,
        );
        if self.show {
            // The game is paused, so no Frame events drive the loop.
            gpu.window.request_redraw();
        }
        self.show
    }

    /// Pushes the live options to the window.
    fn apply_live(&mut self, gpu: &mut Gpu) {
        if std::mem::take(&mut self.apply_display_mode) {
            gpu.set_display_mode(self.display_mode_choice());
            // The monitor (refresh) may change with the mode: re-read the
            // present rate/mode (R-a).
            gpu.present_dirty = true;
        }
        if std::mem::take(&mut self.apply_res) {
            // The previous mode + resolution are what a timeout / B goes
            // back to (S8b).
            let prev = (gpu.display_mode, gpu.fullscreen_res);
            gpu.fullscreen_res = self.res_choice();
            gpu.set_display_mode(opts::DisplayMode::Exclusive);
            gpu.present_dirty = true;
            self.revert = Some(Revert {
                mode: prev.0,
                res: prev.1,
                deadline: Instant::now() + REVERT,
            });
        }
        if let Some((mode, res)) = std::mem::take(&mut self.pending_revert) {
            gpu.fullscreen_res = res;
            gpu.set_display_mode(mode);
            gpu.present_dirty = true;
            // Re-stage what was reverted to: otherwise the auto-save on close
            // writes the rejected mode + resolution and the next launch
            // starts in it.
            self.restage_display(mode, res);
        }
        gpu.scale = self.scale;
        gpu.filter = self.filter;
        // Shaders/pipelines are cached per filter: the next frame just uses
        // the other set (the dump renderer keeps the startup value).
        gpu.renderer.options.filter = self.tex_filter;
        // OLED care (O3): live, like the filters. The drift time comes from
        // the window's clock at the next drain.
        gpu.oled_drift = self.oled_drift;
        gpu.oled_brightness = self.oled_brightness;
        // U25/U26: live rows the window reads itself.
        gpu.show_fps = self.show_fps;
        crate::perf::set_cfg(self.perf_cfg());
        gpu.pause_background = self.pause_background;
        // Frame rate and V-Sync are live: the window recomputes the present
        // rate + mode (`present_dirty` → `App::apply_present`).
        if gpu.fps != self.fps[self.fps_sel] || gpu.vsync != self.vsync {
            gpu.fps = self.fps[self.fps_sel];
            gpu.vsync = self.vsync;
            gpu.present_dirty = true;
        }
    }

    /// The staged overlay options as `perf` reads them (the counter is the
    /// separate `show_fps` row).
    fn perf_cfg(&self) -> crate::perf::Cfg {
        crate::perf::Cfg {
            fps: self.show_fps,
            ..self.perf
        }
    }

    /// Builds the panel (inside the egui pass): a centered, fixed-width
    /// window over a dimmed backdrop (U1).
    fn build_ui(&mut self, ctx: &egui::Context) {
        let full = ctx.content_rect();
        // The backdrop dims the whole surface, cutout strip included.
        ctx.layer_painter(egui::LayerId::background()).rect_filled(
            full,
            0.0,
            egui::Color32::from_black_alpha(140),
        );
        // The panel is sized to the cutout-safe area but stays centred on
        // the screen: the larger inset of each axis comes off both sides
        // (an inset only on the left would otherwise push it right).
        let screen = safe_screen(full, self.insets_px, self.ppp);
        let title = match self.page {
            Page::Main => "Paused",
            Page::Controls => "Controls",
            Page::Graphics => "Display & graphics",
            Page::Split => "Split-screen",
            Page::Perf => "Performance overlay",
            Page::PadSetup => "Controller setup",
        };
        // The wide Controls page (U9): with room for both, the binding list
        // scrolls on the left and the controller drawing sits fixed on the
        // right, vertically centred. Narrower windows stack them: the
        // drawing fixed above the scrolling list.
        // Android/iOS (landscape phones) use the side-by-side layout from a
        // lower width: stacked, the drawing left the list a sliver of the
        // short screen. A narrow column scales the drawing, not the list.
        let wide_min = if MOBILE { 640.0 } else { 1000.0 };
        let wide = self.page == Page::Controls && screen.width() >= wide_min;
        let width = if wide {
            880.0_f32.min(screen.width() * 0.85)
        } else {
            460.0
        };
        // One panel width for every page; never wider than the screen
        // (phones).
        let width = width.min(screen.width() - 32.0);
        // U11: the panel is sized per page from that page's content and
        // keeps its size while the page is shown (`body_h`, set on page
        // entry or when a page's first measurement arrives — never by a row
        // change: lists scroll instead). The cap keeps the whole panel
        // (body + `chrome`) at 80% of the (safe) screen height.
        let cap = (0.8 * screen.height() - self.chrome).max(MIN_BODY);
        let body = self.body_h.min(cap);
        if MOBILE {
            // Finger-sized rows with a gap between them, and a wider scroll
            // bar to grab. Rows only react to taps; a drag scrolls the list.
            ctx.style_mut(|s| {
                s.spacing.interact_size.y = 44.0;
                s.spacing.item_spacing.y = 6.0;
                s.spacing.scroll.bar_width = 10.0;
                s.spacing.scroll.floating = false;
            });
        }
        let mut open = self.show;
        let shown = egui::Window::new(egui::RichText::new(title).size(18.0))
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .fixed_size([width, body])
            .show(ctx, |ui| {
                let body_h = ui.max_rect().height();
                // What the page's content asks the body to be (the
                // `fixed_size` height at which it fits without scrolling).
                let content_h = if self.page != Page::Controls {
                    let out = egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.ui_rows(ui));
                    out.content_size.y
                } else if wide {
                    self.controls_wide(ui, body_h)
                } else {
                    // The drawing never scrolls (U10): fixed above the list,
                    // shrunk so the list keeps `MIN_LIST_H` (the rest of it
                    // scrolls).
                    let draw_h = ui.available_height() - MIN_LIST_H - 4.0;
                    let drawn = crate::pad_art::draw(ui, self.selected_slot().as_deref(), draw_h);
                    ui.add_space(4.0);
                    let out = egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.ui_rows(ui));
                    drawn + 4.0 + out.content_size.y
                };
                (body_h, content_h)
            });
        if let Some(r) = shown
            && let Some((body_h, content_h)) = r.inner
        {
            // The measured chrome (title bar + frame margins) improves the
            // cap on the next frames (the estimate covers the first one).
            self.chrome = (r.response.rect.height() - body_h).max(0.0);
            self.record_body(content_h, screen.size(), cap);
        }
        self.show &= open;
    }

    /// The wide Controls page (U9): the binding list (with its help line and
    /// footer) scrolls in a left column; the controller drawing sits fixed in
    /// the right one, vertically centred, so its highlight tracks the
    /// selection while the list scrolls. Returns the height the page's
    /// content asks for (the taller column).
    fn controls_wide(&mut self, ui: &mut egui::Ui, max_h: f32) -> f32 {
        const LIST_W: f32 = 440.0;
        // Main axis left-to-right, children centred vertically (the drawing
        // column: the list sizes itself).
        // A narrow panel (phones) keeps room for the drawing: it scales to
        // what is left.
        let list_w = LIST_W.min((ui.available_width() - 8.0) * 0.62);
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            // The list column: its own region with a vertical layout (the
            // left-to-right one must not leak into the rows).
            let list = ui.allocate_ui_with_layout(
                egui::vec2(list_w, max_h),
                egui::Layout::top_down_justified(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(max_h)
                        .id_salt("pw64 controls wide")
                        .show(ui, |ui| self.ui_rows(ui))
                },
            );
            ui.add_space(8.0);
            // The drawing, centred in what is left (`draw` clamps its own
            // width to MAX_W and its height to the body).
            let drawn = ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                crate::pad_art::draw(ui, self.selected_slot().as_deref(), max_h)
            });
            list.inner.content_size.y.max(drawn.inner)
        })
        .inner
    }

    /// Every selectable row of the current page, in navigation order
    /// (U2 pages). `ui_rows` draws exactly these, so keyboard/pad selection
    /// and mouse clicks stay in sync.
    fn rows(&self) -> Vec<Row> {
        match self.page {
            Page::Main => {
                let mut rows = vec![
                    Row::Resume,
                    Row::Controls,
                    Row::SplitScreen,
                    Row::Graphics,
                    Row::PerfPage,
                    Row::Opt(Opt::Volume),
                    // U26: pause when the window goes to the background.
                    Row::Opt(Opt::PauseBackground),
                    // Experimental: the gyrocopter's plane variant.
                    Row::Opt(Opt::Plane),
                    Row::UnlockAll,
                    Row::RestoreUnlock,
                    Row::OpenSaveFolder,
                    Row::ExportSave,
                    Row::ImportSave,
                    Row::Quit,
                ];
                if !self.restore_available {
                    rows.retain(|&r| r != Row::RestoreUnlock);
                }
                // Android/iOS: the touch controls' edit mode and the "only
                // menu" switch, under Controls. No file manager opens from
                // the app. Android's save folder is private: export / import
                // replace it. iOS's is the Files app's Birdman64 folder (the
                // player copies pw64.eep there), and there is no file dialog.
                if MOBILE {
                    rows.insert(2, Row::TouchLayout);
                    rows.insert(3, Row::TouchHidden);
                    rows.retain(|r| *r != Row::OpenSaveFolder);
                    if cfg!(target_os = "ios") {
                        rows.retain(|r| !matches!(r, Row::ExportSave | Row::ImportSave));
                    }
                    if self.reopen_pending {
                        rows.insert(rows.len() - 1, Row::CloseApp);
                    }
                }
                // Move HUD: after the touch rows (Android), else after
                // Controls.
                let at = rows
                    .iter()
                    .position(|r| *r == Row::SplitScreen)
                    .unwrap_or(2);
                rows.insert(at, Row::HudLayout);
                rows
            }
            Page::Graphics => {
                let mut rows = vec![
                    Row::Opt(Opt::DisplayMode),
                    Row::Opt(Opt::Resolution),
                    Row::Opt(Opt::Widescreen),
                    Row::Opt(Opt::FillScreen),
                    Row::Opt(Opt::Fps),
                    Row::Opt(Opt::Vsync),
                    Row::Opt(Opt::Scale),
                    Row::Opt(Opt::Filter),
                    Row::Opt(Opt::TexFilter),
                    // Restart-only, exactly like Fill screen.
                    Row::Opt(Opt::TexturePack),
                    Row::OpenPacksFolder,
                    Row::Opt(Opt::Msaa),
                    Row::Opt(Opt::InfiniteLod),
                    Row::Opt(Opt::InfiniteViewDistance),
                    // OLED care (O3): live, no restart.
                    Row::Opt(Opt::OledDrift),
                    Row::Opt(Opt::OledBrightness),
                    Row::ResetGraphics,
                    Row::Back,
                ];
                // U16: the restart banner's "Restart now" row, first on the
                // page so it sits directly under the banner text (which only
                // shows while changes are pending).
                if !self.pending_restart().is_empty() {
                    rows.insert(0, Row::RestartNow);
                }
                rows
            }
            // The Controls page (U9 order): the keyboard slots in player
            // order, the keyboard reset, the gamepad slots, the gamepad
            // reset, and Back.
            Page::Controls => {
                let kb = input::keyboard_binding_rows();
                let gp = input::gamepad_binding_rows();
                let mut rows: Vec<Row> = ordered_slots(&kb)
                    .into_iter()
                    .map(|i| Row::Bind(Kind::Keyboard, i))
                    .collect();
                rows.push(Row::Reset(Kind::Keyboard));
                rows.extend(
                    ordered_slots(&gp)
                        .into_iter()
                        .map(|i| Row::Bind(Kind::Gamepad, i)),
                );
                rows.push(Row::Reset(Kind::Gamepad));
                // The settings trigger and generic controllers (gilrs,
                // desktop only).
                if !MOBILE {
                    rows.push(Row::PadTrigger);
                    rows.push(Row::PadSetup);
                }
                // Switch 2 pads over Bluetooth (experimental), under the
                // controller section. Not on Android: the scanner never
                // starts there.
                if !cfg!(target_os = "android") {
                    rows.push(Row::Opt(Opt::Ble));
                }
                rows.push(Row::Back);
                rows
            }
            // Split-screen (2 players), all live: on/off, player 2's
            // controller ("Assign player 2" directly under it), the layout
            // and the two rules.
            Page::Split => vec![
                Row::Opt(Opt::Split),
                Row::Opt(Opt::P2Input),
                Row::P2Assign,
                Row::Opt(Opt::SplitLayout),
                Row::Opt(Opt::Collisions),
                Row::Opt(Opt::ShareScores),
                Row::Back,
            ],
            // Controller setup: the guided setup, one Remove row per
            // connected pad whose model has a custom setup, Back (to
            // Controls).
            Page::PadSetup => {
                let mut rows = vec![Row::SetupStart];
                rows.extend(
                    input::generic::diagnostics()
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| p.custom)
                        .map(|(i, _)| Row::SetupRemove(i)),
                );
                rows.push(Row::Back);
                rows
            }
            // Performance overlay: the counter first (the simple case), then
            // the opt-in extras.
            Page::Perf => vec![
                Row::Opt(Opt::ShowFps),
                Row::Opt(Opt::PerfFrametime),
                Row::Opt(Opt::PerfLows),
                Row::Opt(Opt::PerfGraph),
                Row::Opt(Opt::PerfCpu),
                Row::Opt(Opt::PerfGpu),
                Row::Opt(Opt::PerfCorner),
                Row::Back,
            ],
        }
    }

    /// Opens a sub-page, remembering the Main row that opened it (for
    /// `back`).
    fn enter_page(&mut self, page: Page, from: Row) {
        self.main_row = from;
        self.page = page;
        self.sel = 0;
        self.follow_sel = true;
        self.apply_page_body();
    }

    /// B / Escape / the Back row on a sub-page: back to Main, with the
    /// selection resting on the row that opened it.
    fn back(&mut self) {
        // Controller setup is a page under Controls: back goes there.
        if self.page == Page::PadSetup {
            self.leave_setup();
            return;
        }
        if self.page != Page::Main {
            self.page = Page::Main;
            self.sel = self
                .rows()
                .iter()
                .position(|r| *r == self.main_row)
                .unwrap_or(0);
            self.follow_sel = true;
            self.apply_page_body();
        }
    }

    /// Applies the current page's measured body height (`page_body`): the
    /// panel takes that size for as long as the page is shown. Pages that
    /// have not been measured yet keep the previous size for one frame
    /// (`record_body` fills the cache from that frame's pass — the fade-in
    /// covers the first one).
    fn apply_page_body(&mut self) {
        if let Some((h, _)) = self.page_body[self.page.index()] {
            self.body_h = h;
        }
    }

    /// Records the page's measured content height as its body height (the
    /// content fits without scrolling), clamped to `cap` (the safe screen).
    /// Applied right away only while the page has no measurement for the
    /// current conditions ([`PanelKey`]) — the first frame of each page and
    /// after a resize/zoom change; a valid measurement never resizes the
    /// panel mid-visit (row changes, banners and capture prompts scroll
    /// instead).
    fn record_body(&mut self, content_h: f32, screen: egui::Vec2, cap: f32) {
        let key = PanelKey {
            screen,
            zoom: self.ctx.zoom_factor(),
        };
        let slot = &mut self.page_body[self.page.index()];
        let stale = slot.as_ref().is_none_or(|(_, k)| *k != key);
        let wanted = content_h.max(MIN_BODY).min(cap);
        *slot = Some((wanted, key));
        if stale {
            self.body_h = wanted;
        }
    }

    fn ui_rows(&mut self, ui: &mut egui::Ui) {
        let rows = self.rows();
        let at = |r: Row| rows.iter().position(|&x| x == r).unwrap();
        match self.page {
            Page::Main => {
                self.text_row(ui, at(Row::Resume), "Resume game");
                self.text_row(ui, at(Row::Controls), "Controls \u{203a}");
                if rows.contains(&Row::TouchLayout) {
                    self.text_row(ui, at(Row::TouchLayout), "Move touch controls");
                    let shown = if crate::touch::hidden_setting() {
                        "Touch buttons: only menu"
                    } else {
                        "Touch buttons: shown"
                    };
                    self.text_row(ui, at(Row::TouchHidden), shown);
                }
                self.text_row(ui, at(Row::HudLayout), "Move HUD");
                self.text_row(ui, at(Row::SplitScreen), "Split-screen \u{203a}");
                self.text_row(ui, at(Row::Graphics), "Display & graphics \u{203a}");
                self.text_row(ui, at(Row::PerfPage), "Performance overlay \u{203a}");
                self.opt_row(ui, at(Row::Opt(Opt::Volume)), Opt::Volume);
                self.opt_row(ui, at(Row::Opt(Opt::PauseBackground)), Opt::PauseBackground);
                self.opt_row(ui, at(Row::Opt(Opt::Plane)), Opt::Plane);
                if rows.contains(&Row::UnlockAll) {
                    self.unlock_row(ui, at(Row::UnlockAll));
                }
                if rows.contains(&Row::RestoreUnlock) {
                    self.restore_row(ui, at(Row::RestoreUnlock));
                }
                if rows.contains(&Row::OpenSaveFolder) {
                    self.text_row(ui, at(Row::OpenSaveFolder), "Open save folder");
                }
                // Not on iOS (`rows`): `at` would panic on a missing row.
                if rows.contains(&Row::ExportSave) {
                    let busy = crate::save_transfer::busy();
                    self.text_row(
                        ui,
                        at(Row::ExportSave),
                        if busy {
                            "Export save\u{2026} (waiting)"
                        } else {
                            "Export save\u{2026}"
                        },
                    );
                    self.text_row(ui, at(Row::ImportSave), "Import save\u{2026}");
                }
                if rows.contains(&Row::CloseApp) {
                    self.text_row(ui, at(Row::CloseApp), "Close Birdman64");
                }
                if let Some((text, is_error)) = &self.transfer_status {
                    let color = if *is_error {
                        egui::Color32::LIGHT_RED
                    } else {
                        egui::Color32::LIGHT_GREEN
                    };
                    ui.colored_label(color, text);
                }
                // Quit (U3): armed, the row turns into a red second chance.
                let quit_text = if self.quit_armed.is_some() {
                    egui::RichText::new("Press again to quit")
                        .size(16.0)
                        .color(egui::Color32::LIGHT_RED)
                } else {
                    egui::RichText::new("Quit Birdman64").size(16.0)
                };
                self.selectable(ui, at(Row::Quit), quit_text.into());
            }
            Page::Graphics => {
                // S8b: the keep-resolution countdown, above everything.
                if let Some(r) = &self.revert {
                    let ms = r
                        .deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u64;
                    ui.colored_label(
                        egui::Color32::YELLOW,
                        format!(
                            "Keep this resolution? Confirm to keep, reverting in {} s",
                            ms.div_ceil(1000)
                        ),
                    );
                    ui.add_space(2.0);
                }
                // S5: restart-only options whose staged value differs, listed
                // at the top so the rows below can't be missed.
                let pending = self.pending_restart();
                if !pending.is_empty() {
                    ui.colored_label(
                        egui::Color32::ORANGE,
                        format!("Restart Birdman64 to apply: {}", pending.join(", ")),
                    );
                    ui.add_space(2.0);
                    // U16: the banner's own row: save and restart now.
                    self.text_row(ui, at(Row::RestartNow), "Restart now");
                    ui.add_space(2.0);
                    // A failed restart spawn (U16): the banner stays and the
                    // status line says why.
                    if let Some(e) = &self.restart_error {
                        ui.colored_label(egui::Color32::LIGHT_RED, e);
                        ui.add_space(2.0);
                    }
                }
                for o in [
                    Opt::DisplayMode,
                    Opt::Resolution,
                    Opt::Widescreen,
                    Opt::FillScreen,
                    Opt::Fps,
                    Opt::Vsync,
                    Opt::Scale,
                    Opt::Filter,
                    Opt::TexFilter,
                    Opt::TexturePack,
                ] {
                    self.opt_row(ui, at(Row::Opt(o)), o);
                }
                // Where the Texture pack row's folders live (created when
                // missing on confirm), like "Open save folder" on Main.
                // Drawn in `rows` order: right under the Texture pack row.
                self.text_row(ui, at(Row::OpenPacksFolder), "Open texture packs folder");
                for o in [
                    Opt::Msaa,
                    Opt::InfiniteLod,
                    Opt::InfiniteViewDistance,
                    Opt::OledDrift,
                    Opt::OledBrightness,
                ] {
                    self.opt_row(ui, at(Row::Opt(o)), o);
                }
                self.text_row(ui, at(Row::ResetGraphics), "Reset to defaults");
                self.text_row(ui, at(Row::Back), "\u{2039} Back");
            }
            Page::Controls => {
                if let Some(e) = &self.capture_error {
                    ui.colored_label(egui::Color32::LIGHT_RED, e);
                    ui.add_space(2.0);
                }
                let kb = input::keyboard_binding_rows();
                let gp = input::gamepad_binding_rows();
                // (The controller drawing is drawn by `build_ui`, outside
                // this list, so it never scrolls away: U10.)
                ui.strong("Keyboard");
                for (p, i) in ordered_slots(&kb).into_iter().enumerate() {
                    let (name, value) = &kb[i];
                    self.bind_row(
                        ui,
                        p,
                        self.is_capturing(Kind::Keyboard, i)
                            .then_some("press a key\u{2026} (Esc cancels)"),
                        &slot_label(name),
                        &value_labels(value, key_label),
                        slot_action(name),
                    );
                }
                self.text_row(ui, kb.len(), "Reset keyboard to defaults");
                ui.add_space(4.0);
                ui.strong("Controller");
                // Android: no gilrs pad list. The controllers Android
                // reports, and the last input that reached the app (a
                // press test: does a handheld's pad arrive at all?).
                #[cfg(target_os = "android")]
                {
                    let pads = input::android_pads();
                    if pads.is_empty() {
                        ui.weak(egui::RichText::new("No controller found.").size(14.0));
                    } else {
                        ui.label(format!("{} connected", pads.join(", ")));
                    }
                    let last = input::last_pad_input();
                    ui.weak(
                        egui::RichText::new(if last.is_empty() {
                            "Press a controller button to test it.".to_string()
                        } else {
                            format!("Last input: {last}")
                        })
                        .size(14.0),
                    );
                }
                // U9 status line: which pad the button names below come
                // from.
                #[cfg(not(target_os = "android"))]
                match input::active_pad() {
                    Some(pad) => {
                        ui.label(format!("{} connected", pad.name));
                    }
                    None => {
                        ui.weak(
                            egui::RichText::new(
                                "No controller connected. Plug one in: it works right away.",
                            )
                            .size(14.0),
                        );
                    }
                }
                for (p, i) in ordered_slots(&gp).into_iter().enumerate() {
                    let (name, value) = &gp[i];
                    self.bind_row(
                        ui,
                        kb.len() + 1 + p,
                        self.is_capturing(Kind::Gamepad, i)
                            .then_some("press a button\u{2026} (5 s)"),
                        &slot_label(name),
                        &value_labels(value, button_label),
                        slot_action(name),
                    );
                }
                // Not rebindable (the sticks drive them): weak, no row.
                ui.weak(egui::RichText::new("Stick: left stick").size(14.0));
                let family = input::active_pad().map_or(input::PadFamily::Generic, |p| p.family);
                ui.weak(
                    egui::RichText::new(format!(
                        "C buttons: right stick (C Up also {})",
                        input::button_name(Button::North, family)
                    ))
                    .size(14.0),
                );
                self.text_row(ui, kb.len() + 1 + gp.len(), "Reset gamepad to defaults");
                if rows.contains(&Row::PadTrigger) {
                    let family =
                        input::active_pad().map_or(input::PadFamily::Generic, |p| p.family);
                    let value = if self.trigger_capture.is_some() {
                        "hold the button(s), then let go\u{2026} (Esc cancels)".to_string()
                    } else {
                        input::pad_trigger().label(family)
                    };
                    self.bind_row(
                        ui,
                        at(Row::PadTrigger),
                        None,
                        "Open settings",
                        &value,
                        "One button, or two or three held together (they still work in the game)",
                    );
                }
                if rows.contains(&Row::PadSetup) {
                    let unrecognised = input::generic::unrecognised_connected();
                    self.text_row(
                        ui,
                        at(Row::PadSetup),
                        if unrecognised {
                            "Controller setup \u{203a}  (a controller needs it)"
                        } else {
                            "Controller setup \u{203a}"
                        },
                    );
                }
                ui.add_space(4.0);
                // Not on Android: the BLE scanner never starts there.
                if !cfg!(target_os = "android") {
                    self.opt_row(ui, at(Row::Opt(Opt::Ble)), Opt::Ble);
                    // What BLE is doing right now (redrawn every overlay frame).
                    for line in ble_status_lines(crate::ble::locked_by(), &crate::ble::status()) {
                        ui.weak(egui::RichText::new(line).size(14.0));
                    }
                }
                ui.add_space(4.0);
                self.text_row(ui, at(Row::Back), "\u{2039} Back");
            }
            Page::Split => {
                if let Some(e) = &self.capture_error {
                    ui.colored_label(egui::Color32::LIGHT_RED, e);
                    ui.add_space(2.0);
                }
                for row in self.rows() {
                    match row {
                        Row::Opt(o) => self.opt_row(ui, at(row), o),
                        Row::P2Assign => self.p2_assign_row(ui, at(row)),
                        _ => {}
                    }
                }
                ui.add_space(4.0);
                self.text_row(ui, at(Row::Back), "\u{2039} Back");
            }
            Page::Perf => {
                for row in self.rows() {
                    if let Row::Opt(o) = row {
                        self.opt_row(ui, at(row), o);
                    }
                }
                ui.add_space(4.0);
                self.text_row(ui, at(Row::Back), "\u{2039} Back");
            }
            Page::PadSetup => self.ui_pad_setup(ui, &rows),
        }
        // U5: one weak, wrapped help line for the selected row, above the
        // footer.
        ui.add_space(4.0);
        ui.weak(egui::RichText::new(rows.get(self.sel).map_or("", |&r| help(r))).size(14.0));
        // Footer (U1): how to navigate, then the version line.
        ui.add_space(6.0);
        ui.weak(
            egui::RichText::new(navigation_footer(input::active_pad().map(|p| p.family)))
                .size(13.0),
        );
        ui.weak(egui::RichText::new(crate::version_line()).small());
        // Consume the follow only once the fade-in is done (FADE_FOLLOW):
        // while it runs the scroll re-applies at the growing panel's real
        // viewport each frame.
        if self.started.elapsed() >= FADE_FOLLOW {
            self.follow_sel = false;
        }
    }

    /// One selectable row: highlight the current selection, support clicks.
    /// Disabled while they do nothing: the Frame-rate row with V-Sync on
    /// (the display paces the ticks), the Resolution row outside an
    /// exclusive fullscreen.
    fn opt_row(&mut self, ui: &mut egui::Ui, i: usize, o: Opt) {
        let disabled = (o == Opt::Fps && self.vsync)
            || (o == Opt::Resolution && self.display_mode_choice() != opts::DisplayMode::Exclusive)
            || (o == Opt::Ble && crate::ble::locked_by().is_some())
            // Player 2's controller only matters in split-screen: greyed
            // while the staged Split value is off (like Frame rate under
            // V-Sync).
            || (o == Opt::P2Input && !self.split)
            // Pilot collisions only matter in split-screen: same greying.
            || (o == Opt::Collisions && !self.split)
            || (o == Opt::ShareScores && !self.split)
            || (o == Opt::SplitLayout && !self.split)
            // Set by the PW64_TEX_PACKS env var: the config choice has no
            // effect until it is unset (like Frame rate under V-Sync).
            || (o == Opt::TexturePack && opts::texture_pack_env());
        if disabled {
            let (name, value, hint) = self.row_text(o);
            let text = format!("{name}: {value}  {hint}");
            self.disabled_row(ui, i, &text);
            return;
        }
        // Restart rows get their value in orange while it differs from the
        // running one, and a weak "(restart)" suffix (always, so the label
        // can't be missed).
        let text: egui::WidgetText = match self.restart_row(o, ui.visuals()) {
            Some(t) => t,
            None => {
                let (name, value, hint) = self.row_text(o);
                egui::RichText::new(format!("{name}: {value}  {hint}").trim_end())
                    .size(16.0)
                    .into()
            }
        };
        self.selectable(ui, i, text);
    }

    /// A disabled row (greyed out): clicks don't act; the selection still
    /// shows where keyboard/pad navigation is, and still scrolls into view
    /// (U1).
    fn disabled_row(&mut self, ui: &mut egui::Ui, i: usize, text: &str) {
        ui.add_enabled_ui(false, |ui| {
            let resp = ui.selectable_label(
                self.sel == i,
                egui::RichText::new(text.trim_end()).size(16.0),
            );
            if self.sel == i && self.follow_sel {
                resp.scroll_to_me(Some(egui::Align::Center));
            }
        });
    }

    /// The "Assign player 2" row (under the Player-2 controller row): while
    /// its capture runs, the row says what to press; greyed while the staged
    /// Split value is off (like the Pilots-collide row).
    fn p2_assign_row(&mut self, ui: &mut egui::Ui, i: usize) {
        if self.p2_capture.is_some() {
            self.text_row(
                ui,
                i,
                "Press any button on player 2's controller (Esc cancels)",
            );
        } else if !self.split {
            self.disabled_row(ui, i, "Assign player 2\u{2026}");
        } else {
            self.text_row(ui, i, &self.p2_assign_text());
        }
    }

    /// The Assign row's idle text while split-screen is on: a just-applied
    /// assignment confirms itself for a few seconds ("Player 2 now uses:
    /// …"), otherwise the row names player 2's current controller.
    fn p2_assign_text(&self) -> String {
        if let Some((at, label)) = &self.p2_assigned
            && at.elapsed() < P2_ASSIGN_CONFIRM
        {
            return format!("Player 2 now uses: {label}");
        }
        format!(
            "Assign player 2\u{2026} ({})",
            self.p2_choices[self.p2_sel].label
        )
    }

    /// The restore row: like [`Overlay::unlock_row`] (greyed, armed with
    /// its warning, status line).
    fn restore_row(&mut self, ui: &mut egui::Ui, i: usize) {
        if pw64_platform::headless::eep_read_failed() {
            self.disabled_row(
                ui,
                i,
                "Restore save from before unlock (save file couldn't be read)",
            );
            return;
        }
        if self.restore_armed.is_some() {
            self.selectable(
                ui,
                i,
                egui::RichText::new("Press again to restore the old save")
                    .size(16.0)
                    .color(egui::Color32::LIGHT_RED)
                    .into(),
            );
            ui.colored_label(egui::Color32::YELLOW, RESTORE_WARNING);
        } else {
            self.text_row(ui, i, "Restore save from before unlock");
        }
        if let Some(s) = &self.restore_status {
            ui.colored_label(egui::Color32::YELLOW, s);
        }
    }

    /// The Unlock everything row: greyed while the save couldn't be read;
    /// armed (first confirm), it turns red with the warning under it; the
    /// last attempt's outcome sits under it when it didn't restart.
    fn unlock_row(&mut self, ui: &mut egui::Ui, i: usize) {
        if pw64_platform::headless::eep_read_failed() {
            self.disabled_row(ui, i, "Unlock everything (save file couldn't be read)");
            return;
        }
        if self.unlock_armed.is_some() {
            self.selectable(
                ui,
                i,
                egui::RichText::new("Press again to unlock everything")
                    .size(16.0)
                    .color(egui::Color32::LIGHT_RED)
                    .into(),
            );
            ui.colored_label(egui::Color32::YELLOW, UNLOCK_WARNING);
        } else {
            self.text_row(ui, i, "Unlock everything");
        }
        if let Some(s) = &self.unlock_status {
            ui.colored_label(egui::Color32::YELLOW, s);
        }
    }

    /// A plain selectable row (Resume / the sub-page rows / Back): same look
    /// as the option rows.
    fn text_row(&mut self, ui: &mut egui::Ui, i: usize, text: &str) {
        self.selectable(ui, i, egui::RichText::new(text).size(16.0).into());
    }

    /// True while this slot is being rebound (its row shows the prompt).
    fn is_capturing(&self, kind: Kind, slot: usize) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|c| c.kind == kind && c.slot == slot)
    }

    /// One Bind row of the Controls page (`i`: the row's index in
    /// `rows()`, `prompt`: the waiting text while this slot is being
    /// rebound): "{slot} {binding}" plus a weak second line saying what
    /// the slot does (U9).
    fn bind_row(
        &mut self,
        ui: &mut egui::Ui,
        i: usize,
        prompt: Option<&'static str>,
        name: &str,
        value: &str,
        action: &'static str,
    ) {
        let value = prompt.unwrap_or(value);
        let text = egui::RichText::new(format!("{name}  {value}"))
            .size(16.0)
            .into();
        self.selectable(ui, i, text);
        // The slot's action, weak and under the row (U9).
        ui.weak(egui::RichText::new(action).size(13.0));
    }

    /// The slot name of the selected Bind row (the pad drawing highlights
    /// it, U10). `None` for the other rows.
    fn selected_slot(&self) -> Option<String> {
        let rows = self.rows();
        match rows.get(self.sel) {
            Some(Row::Bind(kind, i)) => {
                let rows = match kind {
                    Kind::Keyboard => input::keyboard_binding_rows(),
                    Kind::Gamepad => input::gamepad_binding_rows(),
                };
                rows.get(*i).map(|(n, _)| n.to_string())
            }
            _ => None,
        }
    }

    /// Shared selectable-row tail: hover selects (only while the pointer
    /// moves), click selects + confirms. Pad/keyboard navigation scrolls the
    /// selected row back into view (`follow_sel`, U1).
    fn selectable(&mut self, ui: &mut egui::Ui, i: usize, text: egui::WidgetText) {
        let resp = ui.selectable_label(self.sel == i, text);
        // Hover selects only while the mouse moves: a cursor resting over the
        // panel must not snap keyboard / pad navigation back every frame.
        if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
            self.sel = i;
        }
        if resp.clicked() {
            self.sel = i;
            self.confirm();
        }
        if self.sel == i && self.follow_sel {
            resp.scroll_to_me(Some(egui::Align::Center));
        }
    }

    /// (label, value, hint) of one row. Hints are gone (U1): restart rows
    /// keep the weak " (restart)" suffix, live rows say nothing. Labels and
    /// values are the player-facing wording (U5).
    fn row_text(&self, o: Opt) -> (&'static str, String, &'static str) {
        let restart = |changed: bool| if changed { "(restart)" } else { "" };
        match o {
            Opt::Msaa => (
                "Anti-aliasing",
                msaa_value(self.msaa),
                restart(self.msaa != self.running.msaa),
            ),
            Opt::Scale => {
                let pct = (self.scale * 100.0).round() as u32;
                (
                    "Render resolution",
                    format!("{pct}% ({}×{})", self.fb.0, self.fb.1),
                    "",
                )
            }
            Opt::Filter => (
                "Scaling filter",
                match self.filter {
                    FilterMode::Linear => "Smooth".into(),
                    FilterMode::Nearest => "Sharp pixels".into(),
                },
                "",
            ),
            Opt::TexFilter => (
                "Texture filter",
                match self.tex_filter {
                    TexFilter::Bilinear => "Smooth".into(),
                    TexFilter::N64 => "N64 original".into(),
                },
                "",
            ),
            // The env override wins and can't be changed here (row disabled,
            // like Frame rate under V-Sync).
            Opt::TexturePack if opts::texture_pack_env() => {
                ("Texture pack", "Set by PW64_TEX_PACKS".into(), "")
            }
            Opt::TexturePack => (
                "Texture pack",
                self.pack_choices[self.texture_pack_sel]
                    .clone()
                    .unwrap_or_else(|| "Off".into()),
                "",
            ),
            Opt::Widescreen => {
                let staged = &self.widescreen[self.widescreen_sel];
                (
                    "Widescreen",
                    staged.clone().unwrap_or_else(|| "Off (4:3)".into()),
                    restart(choice_aspect(staged) != self.running.widescreen),
                )
            }
            Opt::FillScreen => (
                "Fill screen",
                if self.fill_screen { "On" } else { "Off" }.into(),
                restart(self.fill_screen != self.running.fill_screen),
            ),
            Opt::InfiniteLod => (
                "Infinite LOD",
                if self.infinite_lod { "On" } else { "Off" }.into(),
                restart(self.infinite_lod != self.running.infinite_lod),
            ),
            Opt::InfiniteViewDistance => (
                "Infinite view distance",
                if self.infinite_view_distance {
                    "On"
                } else {
                    "Off"
                }
                .into(),
                restart(self.infinite_view_distance != self.running.infinite_view_distance),
            ),
            Opt::Fps if self.vsync => ("Frame rate", "Set by V-Sync".into(), ""),
            Opt::Fps => {
                let staged = self.fps[self.fps_sel];
                (
                    "Frame rate",
                    match staged {
                        opts::Fps::Monitor => match self.monitor_hz {
                            Some(hz) => format!("Match display ({hz} Hz)"),
                            None => "Match display".into(),
                        },
                        opts::Fps::Hz(n) => format!("{n} fps"),
                        opts::Fps::Uncapped => "Uncapped".into(),
                    },
                    "",
                )
            }
            Opt::Vsync => ("V-Sync", if self.vsync { "On" } else { "Off" }.into(), ""),
            Opt::DisplayMode => (
                "Display mode",
                mode_label(self.display_mode_choice()).into(),
                "",
            ),
            Opt::Resolution if self.display_mode_choice() != opts::DisplayMode::Exclusive => {
                ("Resolution", "Only for exclusive fullscreen".into(), "")
            }
            Opt::Resolution => (
                "Resolution",
                self.res_choice()
                    .map_or_else(|| self.res_desktop.clone(), res_label),
                "",
            ),
            Opt::Volume => (
                "Volume",
                match self.volume {
                    0 => "Muted".into(),
                    v => format!("{}%", v / 10),
                },
                "",
            ),
            Opt::OledDrift => (
                "HUD drift",
                if self.oled_drift { "On" } else { "Off" }.into(),
                "",
            ),
            Opt::OledBrightness => (
                "HUD brightness",
                format!("{}%", (self.oled_brightness * 100.0).round() as u32),
                "",
            ),
            Opt::ShowFps => (
                "FPS counter",
                if self.show_fps { "On" } else { "Off" }.into(),
                "",
            ),
            Opt::PerfFrametime => ("Frame time", on_off(self.perf.frametime), ""),
            Opt::PerfLows => ("1% lows", on_off(self.perf.lows), ""),
            Opt::PerfGraph => ("Frame-time graph", on_off(self.perf.graph), ""),
            Opt::PerfCpu => ("CPU core load", on_off(self.perf.cpu), ""),
            Opt::PerfGpu => ("GPU load", on_off(self.perf.gpu), ""),
            Opt::PerfCorner => (
                "Position",
                if self.perf.pos.is_some() {
                    "Moved (Move HUD)".into()
                } else {
                    self.perf.corner.label().into()
                },
                "",
            ),
            Opt::PauseBackground => (
                "Pause when in the background",
                if self.pause_background { "On" } else { "Off" }.into(),
                "",
            ),
            Opt::Plane => ("Gyrocopter", self.plane.label().into(), "(experimental)"),
            Opt::Ble => (
                "Switch 2 controllers (Bluetooth)",
                if self.ble { "On" } else { "Off" }.into(),
                "(experimental)",
            ),
            Opt::Split => (
                "Split-screen (2 players)",
                if self.split { "On" } else { "Off" }.into(),
                "",
            ),
            Opt::P2Input => (
                "Player 2 controller",
                self.p2_choices[self.p2_sel].label.clone(),
                "",
            ),
            Opt::Collisions => (
                "Pilots collide",
                if self.collisions { "On" } else { "Off" }.into(),
                "",
            ),
            Opt::ShareScores => (
                "Share best score",
                if self.share_scores { "On" } else { "Off" }.into(),
                "",
            ),
            Opt::SplitLayout => (
                "Split layout",
                match self.split_layout {
                    input::SplitLayout::TopBottom => "Top / bottom",
                    input::SplitLayout::LeftRight => "Side by side",
                }
                .into(),
                "",
            ),
        }
    }

    // --- navigation ---------------------------------------------------------

    /// Restart-only options whose staged value differs from the running one
    /// (row names; the banner list and the Save toast use the same).
    fn pending_restart(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.msaa != self.running.msaa {
            out.push("Anti-aliasing");
        }
        if choice_aspect(&self.widescreen[self.widescreen_sel]) != self.running.widescreen {
            out.push("Widescreen");
        }
        if self.fill_screen != self.running.fill_screen {
            out.push("Fill screen");
        }
        if self.pack_choices[self.texture_pack_sel] != self.running.texture_pack {
            out.push("Texture pack");
        }
        if self.infinite_lod != self.running.infinite_lod {
            out.push("Infinite LOD");
        }
        if self.infinite_view_distance != self.running.infinite_view_distance {
            out.push("Infinite view distance");
        }
        // Live rows staged but not confirmed yet: Save writes them, so a
        // restart applies them.
        if self.display_mode_choice() != self.running_mode {
            out.push("Display mode");
        }
        if self.res_choice() != self.running_res {
            out.push("Resolution");
        }
        out
    }

    /// The restart rows (Anti-aliasing, Widescreen, Fill screen) as rich
    /// text: the value turns orange while the staged
    /// value differs from the running one, and the weak "(restart)" suffix
    /// is always there. `None` for the other rows (plain text, built in
    /// `opt_row`).
    fn restart_row(&self, o: Opt, v: &egui::Visuals) -> Option<egui::WidgetText> {
        let (name, value, changed) = match o {
            Opt::Msaa => (
                "Anti-aliasing",
                msaa_value(self.msaa),
                self.msaa != self.running.msaa,
            ),
            Opt::Widescreen => (
                "Widescreen",
                self.widescreen[self.widescreen_sel]
                    .clone()
                    .unwrap_or_else(|| "Off (4:3)".into()),
                choice_aspect(&self.widescreen[self.widescreen_sel]) != self.running.widescreen,
            ),
            Opt::FillScreen => (
                "Fill screen",
                if self.fill_screen { "On" } else { "Off" }.into(),
                self.fill_screen != self.running.fill_screen,
            ),
            Opt::TexturePack => (
                "Texture pack",
                self.pack_choices[self.texture_pack_sel]
                    .clone()
                    .unwrap_or_else(|| "Off".into()),
                self.pack_choices[self.texture_pack_sel] != self.running.texture_pack,
            ),
            Opt::InfiniteLod => (
                "Infinite LOD",
                if self.infinite_lod { "On" } else { "Off" }.into(),
                self.infinite_lod != self.running.infinite_lod,
            ),
            Opt::InfiniteViewDistance => (
                "Infinite view distance",
                if self.infinite_view_distance {
                    "On"
                } else {
                    "Off"
                }
                .into(),
                self.infinite_view_distance != self.running.infinite_view_distance,
            ),
            _ => return None,
        };
        Some(rich_row(
            name,
            &value,
            changed,
            "(restart)",
            // The plain rows' base color: the inactive widget's text stroke
            // (egui's `text_color()` is the noninteractive gray, which reads
            // dimmer than the selectable rows next to it).
            v.widgets.inactive.fg_stroke.color,
            v.weak_text_color(),
        ))
    }

    fn move_sel(&mut self, d: i32) {
        let n = self.rows().len() as i32;
        self.sel = (self.sel as i32 + d).rem_euclid(n) as usize;
        // Any navigation disarms the Quit row (U3) and Unlock everything.
        self.quit_armed = None;
        self.unlock_armed = None;
        self.restore_armed = None;
        self.follow_sel = true;
    }

    /// A / Enter / click on the selected row: actions run, values cycle.
    fn confirm(&mut self) {
        // While the keep-resolution countdown runs, A confirms it first
        // ("A = keep"); the row's own action still runs (Save + keep is the
        // natural combination).
        self.revert_confirm();
        let rows = self.rows();
        // The Controller setup rows follow the live pad list (a pad unplugged
        // since the last frame drops its Remove row): never index past it.
        let Some(&row) = rows.get(self.sel) else {
            return;
        };
        // A click (mouse) can land on any row while a capture runs; only a
        // Bind row replaces the capture, everything else ends it first.
        let capturing = self.capture.is_some() || self.p2_capture.is_some();
        let is_bind = matches!(row, Row::Bind(..) | Row::P2Assign);
        if capturing && !is_bind {
            self.end_capture();
            self.end_p2_capture();
        }
        // A running trigger capture ends with any confirm (a click elsewhere,
        // or re-confirming its own row restarts it below).
        self.end_trigger_capture();
        // The guided setup: its own row skips a step (a click), any other
        // row stops it.
        if self.wizard.is_some() && row != Row::SetupStart {
            self.stop_wizard(true);
        }
        // Confirming anything but Quit disarms the Quit row (U3).
        if row != Row::Quit {
            self.quit_armed = None;
        }
        if row != Row::UnlockAll {
            self.unlock_armed = None;
        }
        if row != Row::RestoreUnlock {
            self.restore_armed = None;
        }
        match row {
            Row::Opt(o) => match o {
                Opt::DisplayMode => self.apply_display_mode = true,
                Opt::Resolution => self.apply_res = true,
                _ => self.change(1, true),
            },
            Row::Resume => self.show = false,
            // The window enters the touch edit mode once the overlay closed
            // (`take_touch_edit`); the game stays paused.
            Row::TouchLayout => {
                self.touch_edit_requested = true;
                self.show = false;
            }
            // Same for the HUD edit mode (`take_hud_edit`).
            Row::HudLayout => {
                self.hud_edit_requested = true;
                self.show = false;
            }
            Row::TouchHidden => {
                let hidden = !crate::touch::hidden_setting();
                crate::touch::set_hidden_setting(hidden);
                if let Err(e) = config::save_touch_hidden(hidden) {
                    eprintln!("[touch] setting not saved: {e}");
                }
            }
            Row::Controls => self.enter_page(Page::Controls, Row::Controls),
            Row::SplitScreen => self.enter_page(Page::Split, Row::SplitScreen),
            Row::Graphics => self.enter_page(Page::Graphics, Row::Graphics),
            Row::PerfPage => self.enter_page(Page::Perf, Row::PerfPage),
            // U15: the save/data folder in the OS file manager.
            Row::OpenSaveFolder => crate::paths::open_in_file_manager(crate::paths::data_dir()),
            Row::ExportSave | Row::ImportSave => {
                let kind = if row == Row::ExportSave {
                    crate::save_transfer::Kind::Export
                } else {
                    crate::save_transfer::Kind::Import
                };
                self.transfer_status = None;
                crate::save_transfer::start(kind);
            }
            Row::CloseApp => std::process::exit(0),
            // The texture packs folder: created when missing (the Texture
            // pack row's choices come from it), then opened like above.
            Row::OpenPacksFolder => {
                let dir = crate::paths::packs_dir();
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    eprintln!("[settings] could not create {}: {e}", dir.display());
                }
                crate::paths::open_in_file_manager(&dir);
            }
            // U16: the restart banner's row: save, spawn, quit.
            Row::RestartNow => self.restart_now(),
            // Quit (U3): the first confirm arms "Press again to quit" for
            // 3 s, the second one inside the window quits.
            Row::Quit => {
                if self.quit_armed.is_some_and(|t| t.elapsed() < QUIT_ARM) {
                    self.quit_requested = true;
                    self.show = false;
                } else {
                    self.quit_armed = Some(Instant::now());
                }
            }
            // Unlock everything: the first confirm arms it (the warning
            // shows), the second one inside the window unlocks + restarts.
            // Inert while the save couldn't be read (the row is greyed).
            Row::UnlockAll if pw64_platform::headless::eep_read_failed() => {}
            Row::UnlockAll => {
                if self.unlock_armed.is_some_and(|t| t.elapsed() < UNLOCK_ARM) {
                    self.unlock_now();
                } else {
                    self.unlock_status = None;
                    self.unlock_armed = Some(Instant::now());
                }
            }
            // Restore: the same two-confirm pattern.
            Row::RestoreUnlock if pw64_platform::headless::eep_read_failed() => {}
            Row::RestoreUnlock => {
                if self.restore_armed.is_some_and(|t| t.elapsed() < UNLOCK_ARM) {
                    self.restore_now();
                } else {
                    self.restore_status = None;
                    self.restore_armed = Some(Instant::now());
                }
            }
            // Reset to defaults: stage the built-in defaults and apply the
            // live ones (U2).
            Row::ResetGraphics => self.reset_graphics(),
            // The Back row (sub-pages only; on Main, B / Escape close).
            Row::Back => self.back(),
            Row::PadSetup => self.enter_setup(),
            Row::PadTrigger => {
                self.end_capture();
                self.capture_error = None;
                input::trigger::start_capture();
                self.trigger_capture = Some(Instant::now());
            }
            Row::SetupStart => {
                if self.wizard.is_some() {
                    self.skip_step();
                } else {
                    self.start_wizard();
                }
            }
            Row::SetupRemove(i) => self.remove_setup(i),
            // A Bind row: capture the next input for the slot. The row
            // names come straight from the live bindings, so the capture
            // binds what the list shows.
            Row::Bind(kind, i) => {
                let rows = match kind {
                    Kind::Keyboard => input::keyboard_binding_rows(),
                    Kind::Gamepad => input::gamepad_binding_rows(),
                };
                if let Some((name, _)) = rows.get(i) {
                    self.start_capture(kind, i, name);
                }
            }
            // A Reset row: the kind's defaults back.
            Row::Reset(kind) => match kind {
                Kind::Keyboard => input::reset_keyboard(),
                Kind::Gamepad => input::reset_gamepad(),
            },
            // "Assign player 2" (split-screen only): arm the source capture —
            // the next pad / BLE press (or any key) becomes player 2's input.
            // Re-confirming re-arms it (the 5 s timeout restarts).
            Row::P2Assign if !self.split => {}
            Row::P2Assign => {
                input::start_source_capture();
                self.capture_error = None;
                // A new capture replaces the confirmation message at once.
                self.p2_assigned = None;
                self.p2_capture = Some(P2Capture {
                    started: Instant::now(),
                });
            }
        }
    }

    /// Steps the selected value by `d` (±1). `wrap`: cycle past the ends
    /// (confirm); otherwise stop there (left / right).
    fn change(&mut self, d: i32, wrap: bool) {
        let Some(&row) = self.rows().get(self.sel) else {
            return;
        };
        match row {
            Row::Opt(o) => match o {
                Opt::Msaa => self.msaa = step(&MSAA_STEPS, self.msaa, d, wrap),
                Opt::Scale => self.scale = step(&SCALE_STEPS, self.scale, d, wrap),
                Opt::Filter => {
                    self.filter = match self.filter {
                        FilterMode::Linear => FilterMode::Nearest,
                        FilterMode::Nearest => FilterMode::Linear,
                    }
                }
                Opt::TexFilter => {
                    self.tex_filter = match self.tex_filter {
                        TexFilter::Bilinear => TexFilter::N64,
                        TexFilter::N64 => TexFilter::Bilinear,
                    }
                }
                Opt::Widescreen => {
                    let n = self.widescreen.len() as i32;
                    let old =
                        opts::fill_default(choice_aspect(&self.widescreen[self.widescreen_sel]));
                    self.widescreen_sel = (self.widescreen_sel as i32 + d).rem_euclid(n) as usize;
                    // An explicit choice now: saved as a value (S8).
                    self.widescreen_follow = false;
                    // Fill screen follows widescreen unless the user set it apart
                    // (else Widescreen Off would save a 4:3 fill_screen = true).
                    if self.fill_screen == old {
                        self.fill_screen = opts::fill_default(choice_aspect(
                            &self.widescreen[self.widescreen_sel],
                        ));
                    }
                }
                Opt::Fps if self.vsync => {} // the display paces the ticks
                Opt::Fps => {
                    let n = self.fps.len() as i32;
                    let next = self.fps_sel as i32 + d;
                    self.fps_sel = if wrap {
                        next.rem_euclid(n)
                    } else {
                        next.clamp(0, n - 1)
                    } as usize;
                }
                Opt::DisplayMode => {
                    let n = self.display_choices.len() as i32;
                    let next = self.display_mode_sel as i32 + d;
                    self.display_mode_sel = if wrap {
                        next.rem_euclid(n)
                    } else {
                        next.clamp(0, n - 1)
                    } as usize;
                }
                // The Resolution row is disabled outside an exclusive fullscreen.
                Opt::Resolution if self.display_mode_choice() != opts::DisplayMode::Exclusive => {}
                Opt::Resolution => {
                    let n = self.res_choices.len() as i32;
                    let next = self.res_sel as i32 + d;
                    self.res_sel = if wrap {
                        next.rem_euclid(n)
                    } else {
                        next.clamp(0, n - 1)
                    } as usize;
                }
                Opt::Volume => {
                    self.volume = step(&VOLUME_STEPS, self.volume, d, wrap);
                    audio::set_volume(self.volume as f32 / 1000.0);
                }
                Opt::Vsync => self.vsync = !self.vsync,
                Opt::FillScreen => self.fill_screen = !self.fill_screen,
                // Restart-only, like Fill screen; left/right and confirm
                // both cycle with wrap. Set by PW64_TEX_PACKS: disabled.
                Opt::TexturePack if opts::texture_pack_env() => {}
                Opt::TexturePack => {
                    let n = self.pack_choices.len() as i32;
                    self.texture_pack_sel =
                        (self.texture_pack_sel as i32 + d).rem_euclid(n) as usize;
                }
                Opt::InfiniteLod => self.infinite_lod = !self.infinite_lod,
                Opt::InfiniteViewDistance => {
                    self.infinite_view_distance = !self.infinite_view_distance
                }
                // The Player-2 controller row is disabled while the staged
                // Split value is off (greyed, like Frame rate under V-Sync).
                Opt::P2Input if !self.split => {}
                Opt::P2Input => {
                    let n = self.p2_choices.len() as i32;
                    let next = self.p2_sel as i32 + d;
                    self.p2_sel = if wrap {
                        next.rem_euclid(n)
                    } else {
                        next.clamp(0, n - 1)
                    } as usize;
                    // Live: while split-screen runs, the routing changes at
                    // once (staged_settings saves it either way).
                    input::stage_p2(self.p2_choices[self.p2_sel].input.clone());
                }
                // Live: the game switches in its next menu state that holds
                // no test (at once on the menus).
                Opt::Split => {
                    self.split = !self.split;
                    input::request_split(self.split);
                }
                // The Pilot-collisions row is disabled while the staged
                // Split value is off (greyed, like the P2 row above).
                Opt::Collisions if !self.split => {}
                Opt::Collisions => {
                    self.collisions = !self.collisions;
                    // Live: the game reads the flag at each test start, so
                    // the change applies from the next test (staged_settings
                    // saves it either way).
                    input::apply_split_collide(self.collisions);
                }
                Opt::ShareScores if !self.split => {}
                Opt::ShareScores => {
                    self.share_scores = !self.share_scores;
                    // Live: read when a test's results close.
                    input::apply_split_share(self.share_scores);
                }
                // Same greying as the collisions row.
                Opt::SplitLayout if !self.split => {}
                Opt::SplitLayout => {
                    self.split_layout = match self.split_layout {
                        input::SplitLayout::TopBottom => input::SplitLayout::LeftRight,
                        input::SplitLayout::LeftRight => input::SplitLayout::TopBottom,
                    };
                    // Live: the game latches the layout at each test start.
                    input::apply_split_layout(self.split_layout);
                }
                Opt::OledDrift => self.oled_drift = !self.oled_drift,
                Opt::ShowFps => self.show_fps = !self.show_fps,
                Opt::PerfFrametime => self.perf.frametime = !self.perf.frametime,
                Opt::PerfLows => self.perf.lows = !self.perf.lows,
                Opt::PerfGraph => self.perf.graph = !self.perf.graph,
                Opt::PerfCpu => self.perf.cpu = !self.perf.cpu,
                Opt::PerfGpu => self.perf.gpu = !self.perf.gpu,
                // A moved card snaps back to a corner (the one it was
                // anchored to first, then stepping on).
                Opt::PerfCorner if self.perf.pos.is_some() => self.perf.pos = None,
                Opt::PerfCorner => self.perf.corner = self.perf.corner.step(d),
                Opt::PauseBackground => self.pause_background = !self.pause_background,
                Opt::Plane => {
                    // Gyrocopter, Small plane, Big plane (wrapping).
                    self.plane = self.plane.step(d);
                    // Live: the game latches it at each test start.
                    opts::apply_plane(self.plane);
                }
                // Set by an env var, or no controller input at all: the row
                // is disabled and shows why (`ble_status_lines`).
                Opt::Ble if crate::ble::locked_by().is_some() => {}
                Opt::Ble => {
                    self.ble = !self.ble;
                    // Live, like Volume: the scanner starts / pads drop now.
                    crate::ble::set_enabled(self.ble);
                }
                Opt::OledBrightness => {
                    self.oled_brightness = step(
                        &config::OLED_BRIGHTNESS_STEPS,
                        self.oled_brightness,
                        d,
                        wrap,
                    );
                }
            },
            // The Controls / Back / Quit / "Open save folder" /
            // "Assign player 2" rows have nothing to cycle.
            Row::Controls
            | Row::Back
            | Row::Bind(..)
            | Row::Reset(..)
            | Row::P2Assign
            | Row::Quit
            | Row::OpenSaveFolder
            | Row::TouchLayout
            | Row::TouchHidden
            | Row::HudLayout
            | Row::ExportSave
            | Row::ImportSave
            | Row::CloseApp
            | Row::OpenPacksFolder
            | Row::UnlockAll
            | Row::RestoreUnlock
            | Row::RestartNow
            | Row::PadTrigger
            | Row::PadSetup
            | Row::SetupStart
            | Row::SetupRemove(_) => {}
            // Neither do Resume / the page-open rows / Reset to defaults.
            Row::Resume | Row::Graphics | Row::PerfPage | Row::SplitScreen | Row::ResetGraphics => {
            }
        }
    }

    /// Stages the built-in defaults on the Graphics page (ResetGraphics, U2):
    /// the low-end preset is honoured; live ones (scale, filters, fps,
    /// V-Sync, display mode) apply right away, restart ones (MSAA,
    /// widescreen, fill screen) become pending as usual.
    fn reset_graphics(&mut self) {
        self.msaa = 1;
        self.infinite_lod = false;
        self.infinite_view_distance = false;
        // S8: the D3 default is the monitor's aspect (Off on a 4:3 one);
        // saved by removing the key, so the file keeps following the display.
        let widescreen = opts::widescreen_default();
        self.widescreen_sel = select_aspect(&mut self.widescreen, widescreen);
        self.widescreen_follow = true;
        self.fill_screen = opts::fill_default(widescreen);
        // The texture pack default is Off (row 0; the choices list starts
        // with it).
        self.texture_pack_sel = 0;
        let fps_default = if opts::low_end() {
            opts::Fps::Hz(60)
        } else {
            opts::Fps::Monitor
        };
        if let Some(i) = self.fps.iter().position(|&f| f == fps_default) {
            self.fps_sel = i;
        }
        self.vsync = false;
        self.scale = if opts::low_end() { 0.75 } else { 1.0 };
        self.filter = FilterMode::Linear;
        self.tex_filter = TexFilter::Bilinear;
        // OLED care (O3): the built-in defaults.
        self.oled_drift = false;
        self.oled_brightness = 1.0;
        // Display mode Window (the built-in default): applying it leaves an
        // exclusive fullscreen, so the resolution goes back to the desktop
        // choice too (staged; applying it would start the keep-it countdown).
        self.display_mode_sel = self
            .display_choices
            .iter()
            .position(|&m| m == opts::DisplayMode::Windowed)
            .unwrap_or(0);
        self.apply_display_mode = true;
        self.res_sel = self
            .res_choices
            .iter()
            .position(|r| r.is_none())
            .unwrap_or(0);
    }

    /// The settings that would be written now (the staged values): written
    /// by close() when they differ from the snapshot taken in `open` (D2).
    fn staged_settings(&self) -> config::SavedSettings {
        config::SavedSettings {
            msaa: Some(self.msaa),
            scale: Some(self.scale),
            scale_filter: Some(match self.filter {
                FilterMode::Linear => "linear",
                FilterMode::Nearest => "nearest",
            }),
            filter: Some(match self.tex_filter {
                TexFilter::Bilinear => "bilinear",
                TexFilter::N64 => "n64",
            }),
            // "" removes the key (S8: follow the monitor default).
            widescreen: Some(if self.widescreen_follow {
                String::new()
            } else {
                self.widescreen[self.widescreen_sel]
                    .clone()
                    .unwrap_or_else(|| "0".into())
            }),
            // The key is removed when it equals the default derived from the
            // staged widescreen choice (renderer.md "Fill screen"), so the
            // file keeps following widescreen.
            fill_screen: Some(save_fill(
                self.fill_screen,
                choice_aspect(&self.widescreen[self.widescreen_sel]),
            )),
            // Off (None) removes the key, a pack name writes it
            // (`config::apply`'s `Some(None)` sentinel).
            texture_pack: Some(self.pack_choices[self.texture_pack_sel].clone()),
            fps: Some(self.fps[self.fps_sel].to_config()),
            vsync: Some(self.vsync),
            infinite_lod: Some(self.infinite_lod),
            infinite_view_distance: Some(self.infinite_view_distance),
            display_mode: Some(self.display_mode_choice().as_str()),
            fullscreen_resolution: Some(self.res_choice().map(|r| r.to_config())),
            volume: Some(self.volume as f32 / 1000.0),
            oled_drift: Some(self.oled_drift),
            oled_brightness: Some(self.oled_brightness),
            // U25/U26: the live rows the window keeps (`apply_live`).
            show_fps: Some(self.show_fps),
            perf: Some(self.perf),
            pause_in_background: Some(self.pause_background),
            // BLE pads (live). An env-set value can't change here, so it is
            // never saved (`changed_since`).
            ble: Some(self.ble),
            // Split-screen and player 2's controller: the staged values (a
            // live p2 change applies at once; Save pins it either way).
            splitscreen_enabled: Some(self.split),
            p2_input: Some(self.p2_choices[self.p2_sel].input.to_config()),
            splitscreen_collisions: Some(self.collisions),
            splitscreen_share: Some(self.share_scores),
            split_layout: Some(self.split_layout.to_config()),
            plane: Some(self.plane.to_config()),
            // The rebinding maps as they stand now (empty = defaults, so
            // the sub-table is dropped from the file).
            keyboard: Some(input::keyboard_overrides()),
            gamepad: Some(input::gamepad_overrides()),
        }
    }

    /// Pad navigation: the input thread routes the merged pad here while the
    /// overlay is open (d-pad / left stick move, A confirm, B or Start back).
    /// Skipped while a capture runs: the A that arms it must not confirm
    /// again, and a captured button must not navigate.
    fn pad_nav(&mut self) {
        if self.capture.is_some()
            || self.p2_capture.is_some()
            || self.wizard.is_some()
            || self.trigger_capture.is_some()
        {
            return;
        }
        let pad = input::overlay_pad();
        let prev = std::mem::replace(&mut self.prev_pad, pad);
        let edge = |bit: u16| pad.button & bit != 0 && prev.button & bit == 0;
        if edge(input::CONT_A) {
            self.confirm();
        }
        if edge(input::CONT_B) {
            // While the keep-resolution countdown runs, B reverts now
            // instead of closing (the timeout would never fire once the
            // overlay stops redrawing). On the Controls page, B goes back
            // to Main instead of closing.
            if self.revert.is_some() {
                self.pending_revert = self.revert_action();
            } else if self.page != Page::Main {
                // Any sub-page, like Escape (U2).
                self.back();
            } else {
                self.show = false; // back
            }
        }
        if edge(input::CONT_START) {
            self.show = false;
        }
        let h = nav_horizontal(pad);
        if h != 0 && h != nav_horizontal(prev) {
            self.change(h, false);
        }
        // Up/down move with hold repeat.
        let dir = nav_dir(pad);
        let t = Instant::now();
        match dir {
            Some(d) if self.held_dir == Some(d) => {
                if self.next_repeat.is_some_and(|n| t >= n) {
                    self.move_sel(d);
                    self.next_repeat = Some(t + REPEAT_RATE);
                }
            }
            Some(d) => {
                self.move_sel(d);
                self.next_repeat = Some(t + REPEAT_DELAY);
            }
            None => self.next_repeat = None,
        }
        self.held_dir = dir;
    }
}

/// egui input for one frame over the whole surface; `native_ppp` = the
/// window's physical px per point, `zoom` = the UI zoom (U1) also set on
/// the egui context (`set_zoom_factor`). egui takes the screen rect in
/// zoomed points (px / (native * zoom)); dividing by the native factor
/// alone made egui see a screen `zoom` times too big, so anchored windows
/// drifted right/down above 720 px. Shared with the first-run setup screen
/// (firstrun.rs) and the toasts.
pub(crate) fn raw_input_zoom(
    gpu: &Gpu,
    native_ppp: f32,
    zoom: f32,
    time: f64,
    events: Vec<egui::Event>,
) -> egui::RawInput {
    let (w, h) = (gpu.config.width, gpu.config.height);
    let ppp = native_ppp * zoom;
    let mut raw = egui::RawInput {
        time: Some(time),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(w as f32 / ppp, h as f32 / ppp),
        )),
        events,
        ..Default::default()
    };
    // Without this egui assumes 1 px per point: on a HiDPI display the UI
    // would paint into the top-left 1/ppp of the window while the pointer
    // (divided by ppp) hits elsewhere. `zoom_factor` supplies the rest.
    raw.viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(native_ppp);
    raw
}

/// Paints one egui frame (`out` of `ctx.run`) onto `view` in its own render
/// pass: `load` = `Load` draws over the game frame already there, `Clear`
/// fills the background first. `renderer` is created on first use.
pub(crate) fn paint(
    gpu: &Gpu,
    ctx: &egui::Context,
    renderer: &mut Option<EguiRenderer>,
    out: egui::FullOutput,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) {
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    let renderer = renderer.get_or_insert_with(|| {
        EguiRenderer::new(
            &gpu.device,
            gpu.config.format,
            egui_wgpu::RendererOptions::default(),
        )
    });
    for (id, delta) in &out.textures_delta.set {
        renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
    }
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: [gpu.config.width, gpu.config.height],
        pixels_per_point: out.pixels_per_point,
    };
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pw64 egui"),
        });
    renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, &prims, &screen);
    let mut pass = encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pw64 egui"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        })
        .forget_lifetime();
    renderer.render(&mut pass, &prims, &screen);
    drop(pass);
    gpu.queue.submit(Some(encoder.finish()));
    for id in &out.textures_delta.free {
        renderer.free_texture(id);
    }
}

/// Up/down on the pad (d-pad or stick): -1 up, 1 down.
fn nav_dir(p: input::Pad) -> Option<i32> {
    if p.button & input::CONT_UP != 0 || p.stick_y > NAV_STICK {
        Some(-1)
    } else if p.button & input::CONT_DOWN != 0 || p.stick_y < -NAV_STICK {
        Some(1)
    } else {
        None
    }
}

/// Left/right on the pad: -1, 1 or 0.
fn nav_horizontal(p: input::Pad) -> i32 {
    if p.button & input::CONT_LEFT != 0 || p.stick_x < -NAV_STICK {
        -1
    } else if p.button & input::CONT_RIGHT != 0 || p.stick_x > NAV_STICK {
        1
    } else {
        0
    }
}

/// The next step after `cur` in direction `d` (±1). `cur` between steps (a
/// hand-edited config value) moves to the neighbouring step. At the ends:
/// wrap around if `wrap`, else stay.
fn step<T: Copy + PartialOrd>(steps: &[T], cur: T, d: i32, wrap: bool) -> T {
    let next = if d > 0 {
        steps.iter().copied().find(|&s| s > cur)
    } else {
        steps.iter().rev().copied().find(|&s| s < cur)
    };
    match next {
        Some(s) => s,
        None if wrap && d > 0 => steps[0],
        None if wrap => steps[steps.len() - 1],
        None => cur,
    }
}

/// Aspect of one widescreen choice (`None` = off).
fn choice_aspect(c: &Option<String>) -> Option<f32> {
    c.as_deref().and_then(opts::parse_widescreen).flatten()
}

/// Rich row text with a coloured value and a weak suffix, built as a
/// `LayoutJob` because one label can't mix colors. Used by the restart rows
/// (`Overlay::restart_row`).
fn rich_row(
    name: &str,
    value: &str,
    changed: bool,
    suffix: &str,
    base: egui::Color32,
    weak: egui::Color32,
) -> egui::WidgetText {
    use egui::text::{LayoutJob, TextFormat};
    // Same size as the other rows (bug: this was 14.0, which shrank every
    // row that carried the "(restart)" suffix); only the suffix is weak.
    let fmt = |c: egui::Color32| TextFormat::simple(egui::FontId::proportional(16.0), c);
    let mut job = LayoutJob::default();
    job.append(&format!("{name}: "), 0.0, fmt(base));
    job.append(
        value,
        0.0,
        fmt(if changed { egui::Color32::ORANGE } else { base }),
    );
    if !suffix.is_empty() {
        job.append(&format!("  {suffix}"), 0.0, fmt(weak));
    }
    egui::WidgetText::from(job)
}

/// The `fill_screen` value to save: `Some(staged)` unless it equals the
/// default derived from the staged widescreen choice (then None, leaving the
/// key out so the file keeps following widescreen).
fn save_fill(staged: bool, staged_widescreen: Option<f32>) -> Option<bool> {
    (staged != opts::fill_default(staged_widescreen)).then_some(staged)
}

/// One "Player 2 controller" choice: the input it stands for and its
/// player-facing label.
struct P2Choice {
    input: input::P2Input,
    label: String,
}

/// The Player-2 controller choices (`P2Input` cycling): All gamepads, one
/// per connected pad (by name), the keyboard and the Switch 2 pads over
/// Bluetooth. Pads sharing a name (two "Xbox Controller"s) list as
/// distinct rows labelled `name (k)`: the first is spelled `name`, the
/// k-th `name#k` (`input::pad_value`, as the capture spells them); unique
/// names are unchanged. A configured pad that isn't connected keeps its row
/// ("\<name> (not connected)"), so cycling doesn't lose it. Pure: the pad
/// names come from `input::connected_pad_names`, the configured value from
/// `input::resolve_p2` / `input::p2_input`.
fn p2_choices(pads: &[String], saved: &input::P2Input) -> Vec<P2Choice> {
    let mut out = vec![P2Choice {
        input: input::P2Input::Gamepad(None),
        label: "All gamepads".into(),
    }];
    for (i, name) in pads.iter().enumerate() {
        let same = pads.iter().filter(|n| *n == name).count();
        let k = pads[..i].iter().filter(|n| *n == name).count() + 1;
        // Same spelling as the "Assign player 2" capture (`pad_value`).
        let label = if same > 1 {
            format!("{name} ({k})")
        } else {
            name.clone()
        };
        out.push(P2Choice {
            input: input::P2Input::Gamepad(Some(input::pad_value(name, k))),
            label,
        });
    }
    if let input::P2Input::Gamepad(Some(n)) = saved {
        // The routing's own rule decides whether the saved pad is here.
        let names: Vec<&str> = pads.iter().map(String::as_str).collect();
        if input::pick_p2_pad(n, &names).is_none() {
            out.push(P2Choice {
                input: input::P2Input::Gamepad(Some(n.clone())),
                label: format!("{n} (not connected)"),
            });
        }
    }
    out.push(P2Choice {
        input: input::P2Input::Keyboard,
        label: "Keyboard".into(),
    });
    out.push(P2Choice {
        input: input::P2Input::Ble,
        label: "Switch 2 (Bluetooth)".into(),
    });
    out
}

/// The index of the configured player-2 input among [`p2_choices`] built
/// from the same `pads`: a saved pad selects the pad the routing picks
/// (`input::pick_p2_pad`), else its "(not connected)" row.
fn p2_select(choices: &[P2Choice], pads: &[String], saved: &input::P2Input) -> usize {
    if let input::P2Input::Gamepad(Some(n)) = saved {
        let names: Vec<&str> = pads.iter().map(String::as_str).collect();
        // Row 0 is "All gamepads", then one row per pad.
        if let Some(i) = input::pick_p2_pad(n, &names) {
            return i + 1;
        }
    }
    choices.iter().position(|c| c.input == *saved).unwrap_or(0)
}

fn on_off(v: bool) -> String {
    if v { "On" } else { "Off" }.into()
}

/// Texture pack choices — Off, then the pack folders in the data dir's
/// `packs/` folder (`packs::list_packs`, read once at creation) — and the
/// index of the running one. A configured pack that isn't in the folder
/// (moved away, renamed) keeps its row, so cycling doesn't lose it (like a
/// saved-but-unconnected pad).
fn pack_choices(running: &Option<String>) -> (Vec<Option<String>>, usize) {
    let mut list: Vec<Option<String>> = vec![None];
    list.extend(
        crate::packs::list_packs(&crate::paths::packs_dir())
            .into_iter()
            .map(Some),
    );
    let sel = match list.iter().position(|c| c.as_deref() == running.as_deref()) {
        Some(i) => i,
        None => {
            list.push(running.clone());
            list.len() - 1
        }
    };
    (list, sel)
}

/// The D2 auto-save update: only the fields that differ from the snapshot
/// taken at open (None = leave the key as-is), so values the player never
/// touched (env-var overrides, the low-end preset, hand-edited keys) are not
/// pinned into `pw64.toml`. Fill screen is written whenever widescreen
/// changes too: its saved form depends on the widescreen choice.
fn changed_since(s: config::SavedSettings, snap: &config::SavedSettings) -> config::SavedSettings {
    fn keep<T: PartialEq>(v: Option<T>, old: &Option<T>) -> Option<T> {
        if v == *old { None } else { v }
    }
    let fill_changed = s.fill_screen != snap.fill_screen || s.widescreen != snap.widescreen;
    config::SavedSettings {
        msaa: keep(s.msaa, &snap.msaa),
        scale: keep(s.scale, &snap.scale),
        scale_filter: keep(s.scale_filter, &snap.scale_filter),
        filter: keep(s.filter, &snap.filter),
        widescreen: keep(s.widescreen, &snap.widescreen),
        fps: keep(s.fps, &snap.fps),
        vsync: keep(s.vsync, &snap.vsync),
        infinite_lod: keep(s.infinite_lod, &snap.infinite_lod),
        infinite_view_distance: keep(s.infinite_view_distance, &snap.infinite_view_distance),
        fill_screen: if fill_changed { s.fill_screen } else { None },
        texture_pack: keep(s.texture_pack, &snap.texture_pack),
        display_mode: keep(s.display_mode, &snap.display_mode),
        fullscreen_resolution: keep(s.fullscreen_resolution, &snap.fullscreen_resolution),
        volume: keep(s.volume, &snap.volume),
        oled_drift: keep(s.oled_drift, &snap.oled_drift),
        oled_brightness: keep(s.oled_brightness, &snap.oled_brightness),
        show_fps: keep(s.show_fps, &snap.show_fps),
        perf: keep(s.perf, &snap.perf),
        pause_in_background: keep(s.pause_in_background, &snap.pause_in_background),
        ble: keep(s.ble, &snap.ble),
        splitscreen_enabled: keep(s.splitscreen_enabled, &snap.splitscreen_enabled),
        p2_input: keep(s.p2_input, &snap.p2_input),
        splitscreen_collisions: keep(s.splitscreen_collisions, &snap.splitscreen_collisions),
        splitscreen_share: keep(s.splitscreen_share, &snap.splitscreen_share),
        split_layout: keep(s.split_layout, &snap.split_layout),
        plane: keep(s.plane, &snap.plane),
        keyboard: keep(s.keyboard, &snap.keyboard),
        gamepad: keep(s.gamepad, &snap.gamepad),
    }
}

/// The U16 restart command: this exe with the original command-line arguments
/// (`argv[0]` dropped), so a restart re-applies how the player started the
/// game. `Err` only when `current_exe` fails (exotic sandboxing).
fn restart_command() -> std::io::Result<std::process::Command> {
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.args(std::env::args_os().skip(1));
    Ok(cmd)
}

/// How [`Overlay::reload_saved`] loads a replaced save: the U16 restart, or
/// `None` on Android/iOS (an app can't relaunch itself; the player reopens
/// it).
fn reload_command() -> Option<std::io::Result<std::process::Command>> {
    (!MOBILE).then(restart_command)
}

/// [`Overlay::reload_saved`]'s outcome.
#[derive(Debug, PartialEq, Eq)]
enum Reload {
    /// The new copy is starting; this one exits.
    Restarting,
    /// Android: the player has to close and reopen the app ([`REOPEN`]).
    Reopen,
    /// The restart spawn failed: why ("Couldn't restart: …").
    Failed(String),
}

/// The status-line ask after a save change on Android.
const REOPEN: &str = "Close Birdman64 and open it again to use it.";

/// `s` with its first letter in lower case (an error inside a sentence).
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}

/// Widescreen choices — Off, 16:9, 21:9, plus the running aspect if it is a
/// custom one — and the index of the running one.
fn widescreen_choices(running: Option<f32>) -> (Vec<Option<String>>, usize) {
    let mut list = vec![None, Some("16:9".into()), Some("21:9".into())];
    let sel = select_aspect(&mut list, running);
    (list, sel)
}

/// The index of the choice with `aspect` in `list`, appending it as a custom
/// choice when missing (a 16:10 monitor default, a hand-edited ratio).
fn select_aspect(list: &mut Vec<Option<String>>, aspect: Option<f32>) -> usize {
    match list.iter().position(|c| choice_aspect(c) == aspect) {
        Some(i) => i,
        None => {
            // f32 Display round-trips, so saving it keeps the aspect exact.
            list.push(aspect.map(|a| a.to_string()));
            list.len() - 1
        }
    }
}

/// Frame-rate choices ([`FPS_STEPS`] plus the running rate if it's another
/// one) and the index of the running one.
fn fps_choices(running: opts::Fps) -> (Vec<opts::Fps>, usize) {
    let mut list = FPS_STEPS.to_vec();
    let sel = match list.iter().position(|&f| f == running) {
        Some(i) => i,
        None => {
            // Keep the list in rate order (Monitor first, Uncapped last).
            list.push(running);
            list.sort_by_key(|f| match f {
                opts::Fps::Monitor => 0,
                opts::Fps::Hz(n) => *n,
                opts::Fps::Uncapped => u32::MAX,
            });
            list.iter().position(|&f| f == running).unwrap()
        }
    };
    (list, sel)
}

/// The Display mode row's choices: Exclusive only when this window can do
/// it (not Wayland), so cycling skips it there.
fn display_mode_choices(exclusive_ok: bool) -> Vec<opts::DisplayMode> {
    if exclusive_ok {
        vec![
            opts::DisplayMode::Windowed,
            opts::DisplayMode::Borderless,
            opts::DisplayMode::Exclusive,
        ]
    } else {
        vec![opts::DisplayMode::Windowed, opts::DisplayMode::Borderless]
    }
}

/// The Resolution row's choices: the monitor's current mode first
/// (`None`, the "Desktop" choice), then every video mode as a
/// `(w, h, hz)` triple (Hz already rounded), deduped, highest first.
fn resolution_choices(mut modes: Vec<(u32, u32, u32)>) -> Vec<Option<opts::Res>> {
    use std::cmp::Reverse;
    modes.sort_unstable_by_key(|&(w, h, hz)| Reverse((w, h, hz)));
    modes.dedup();
    std::iter::once(None)
        .chain(
            modes
                .into_iter()
                .map(|(w, h, hz)| Some(opts::Res { w, h, hz: Some(hz) })),
        )
        .collect()
}

/// The Display mode row's label for one mode (D4 player-facing names).
fn mode_label(m: opts::DisplayMode) -> &'static str {
    match m {
        opts::DisplayMode::Windowed => "Window",
        opts::DisplayMode::Borderless => "Fullscreen",
        opts::DisplayMode::Exclusive => "Exclusive fullscreen",
    }
}

/// The Anti-aliasing row's value (U5): 1× is shown as "Off".
fn msaa_value(msaa: u32) -> String {
    match msaa {
        1 => "Off".into(),
        n => format!("{n}\u{d7}"),
    }
}

/// The weak status lines under the Switch 2 controllers row: why the row is
/// locked (`ble::locked_by`), else what BLE is doing, with the one thing a
/// beginner has to know (press Sync, don't pair in the OS).
fn ble_status_lines(locked_by: Option<&str>, status: &crate::ble::Status) -> Vec<String> {
    use crate::ble::Status;
    let pair_hint = if cfg!(windows) {
        "Don't pair them in Windows Bluetooth settings: just press Sync."
    } else {
        "Don't pair them in your system's Bluetooth settings: just press Sync."
    };
    let mut lines = Vec::new();
    match locked_by {
        Some("PW64_NO_INPUT") => {
            lines.push("Controller input is turned off (PW64_NO_INPUT).".into());
            return lines;
        }
        Some(var) => lines.push(format!("Set by {var}; change it there.")),
        None => {}
    }
    match status {
        Status::Off => {}
        Status::Starting => lines.push("Starting Bluetooth\u{2026}".into()),
        Status::NoAdapter => lines
            .push("No Bluetooth found on this PC. Turn Bluetooth on, or add an adapter.".into()),
        Status::Searching => {
            lines.push("Searching\u{2026} press the small Sync button on each controller.".into());
            lines.push(pair_hint.into());
        }
        Status::Connected(pads) => lines.push(format!("Connected: {}", pads.join(", "))),
    }
    lines
}

/// The weak help line for one row (U5), shown under the rows for whatever
/// the selection is on. One line per row, jargon-free.
fn help(row: Row) -> &'static str {
    match row {
        Row::Opt(o) => match o {
            Opt::DisplayMode => "Window or fullscreen. F11 or Alt+Enter also switches.",
            Opt::Resolution => {
                "Screen resolution in exclusive fullscreen. Confirm to try it: it switches \
                 back after 10 s unless you keep it."
            }
            Opt::Widescreen => {
                "Shows more of the world on wide screens. Menus stay 4:3. Off = original 4:3 \
                 look. Needs a restart."
            }
            Opt::FillScreen => {
                "Draws flights to the screen edges instead of with the original black bars. \
                 Needs a restart."
            }
            Opt::InfiniteLod => {
                "Draws every model at full detail, however far away. Off = original look. \
                 Needs a restart."
            }
            Opt::InfiniteViewDistance => {
                "Lets you see the whole island instead of the haze about 2 km out. Can lower \
                 the frame rate, more so with split-screen. Needs a restart."
            }
            Opt::Fps => {
                "How smoothly the game runs. Match display is best; pick 60 if the game \
                 stutters."
            }
            Opt::Vsync => {
                "Paces frames to your display: removes stutter and tearing, adds a little \
                 input delay."
            }
            Opt::Scale => "Higher is sharper but slower. Below 100% helps slow PCs.",
            Opt::Filter => "How the rendered image is fitted to your screen when it isn't 100%.",
            Opt::TexFilter => {
                "Smooth is the modern look; N64 original copies the console's texture \
                 filtering."
            }
            Opt::TexturePack => {
                "Replaces the game's textures with a pack you put in the texture packs \
                 folder. Needs a restart."
            }
            Opt::Msaa => {
                "Smooths jagged edges. 4\u{d7} is a good choice; 8\u{d7} needs a strong \
                 graphics card. Needs a restart."
            }
            Opt::Volume => "Music and sound effects.",
            Opt::OledDrift => {
                "Slowly moves the flight HUD a few pixels so an OLED screen wears evenly. \
                 Leave off on other screens."
            }
            Opt::OledBrightness => {
                "Dims the flight HUD so an OLED screen wears less. Full brightness is the \
                 original look."
            }
            Opt::ShowFps => "A small frame-rate counter in the corner of the screen.",
            Opt::PerfFrametime => "Adds how long the last frame took, in milliseconds.",
            Opt::PerfLows => {
                "Adds the 1% low: the frame rate of the slowest frames. Low numbers mean \
                 stutter even when the average looks fine."
            }
            Opt::PerfGraph => {
                "A tiny graph of recent frame times. Spikes are stutters; green is smooth."
            }
            Opt::PerfCpu => {
                "How busy the game's busiest thread keeps one processor core. Near 100% means \
                 the processor is the limit, however many cores you have."
            }
            Opt::PerfGpu => {
                "An estimate of how busy your graphics card is. At 100% the graphics card \
                 is the limit."
            }
            Opt::PerfCorner => {
                "Which corner of the screen the overlay sits in. To put it anywhere, drag it \
                 in Move HUD on the main page."
            }
            Opt::PauseBackground => {
                "Pauses the game when you switch to another window or your last controller \
                 disconnects."
            }
            Opt::Plane => {
                "Experimental: fly the gyrocopter tests in a small or a big plane. Applies from \
                 the next test. Plane flights don't save scores."
            }
            Opt::Ble => {
                "Play with Switch 2 Joy-Con or a Pro Controller 2 over Bluetooth. Experimental: \
                 may not work with every PC."
            }
            Opt::Split => {
                "Two players on one screen (also on the main menu). \
                 Switched during a test, it applies after the test."
            }
            Opt::P2Input => "Which controller player 2 uses. Everything else is player 1.",
            Opt::Collisions => {
                "On: the two pilots can crash into each other. Applies from the next test."
            }
            Opt::ShareScores => {
                "On: when player 2 scores more, player 2's run is saved to player 1's file \
                 (only player 1's file is saved)."
            }
            Opt::SplitLayout => {
                "Player 1 on top or on the left. Side by side suits a wide screen. Applies \
                 from the next test."
            }
        },
        Row::Bind(..) => "Press a key or button to bind it to this slot.",
        Row::Reset(..) => "Restores this section's default keys and buttons.",
        Row::P2Assign => {
            "Press a button on player 2's controller (or any key) to assign it to player 2. \
             Esc cancels."
        }
        Row::Resume => "Back to the game.",
        Row::Graphics => "Fullscreen, widescreen, frame rate and picture quality.",
        Row::PerfPage => "A frame-rate counter with optional graph, CPU and GPU load.",
        Row::ResetGraphics => "Puts every option on this page back to its default.",
        Row::Controls => "See and change keyboard and controller buttons.",
        Row::SplitScreen => "Two players on one screen: player 2's controller, layout and rules.",
        Row::Back => "Back to the previous page.",
        Row::Quit => "Closes Birdman64. Progress since the game last saved is lost.",
        Row::OpenSaveFolder => {
            "Your save (pw64.eep), settings and crash reports. Copy pw64.eep to back up \
             your progress."
        }
        Row::ExportSave => {
            "Copies your save to a file you choose: a backup, or to carry it to another \
             device (PC or Android)."
        }
        Row::ImportSave => {
            "Replaces your save with one from a file. Your current save is kept next to it \
             as pw64.eep.before-import; Birdman64 restarts to load the new one."
        }
        Row::CloseApp => "Closes the app. Open it again to play with the new save.",
        Row::OpenPacksFolder => {
            "The folder texture packs live in: one folder per pack. Opened here after \
             dropping one in, pick it on the Texture pack row."
        }
        Row::RestartNow => "Saves your changes and starts Birdman64 again so they take effect.",
        Row::UnlockAll => {
            "Cheat: gives a gold medal on every test in both save files, which opens every \
             class, the bonus games and Birdman. Your scores are only ever raised."
        }
        Row::RestoreUnlock => {
            "Undo Unlock everything: puts back the save you had before you first used it."
        }
        Row::TouchLayout => "Drag the on-screen buttons and stick to where your thumbs want them.",
        Row::HudLayout => {
            "Drag the speed, timer, radar and other flight gauges (and the performance \
             overlay) to new spots. Open it during a flight."
        }
        Row::TouchHidden => {
            "Playing with a controller? Hide the on-screen buttons. The menu button always \
             stays."
        }
        Row::PadTrigger => {
            "The controller button that opens this screen. Hold two or three together \
             (say Select and Start) and let go to use a combination: then each of them \
             still works in the game. F10 and Esc always work on the keyboard."
        }
        Row::PadSetup => {
            "For controllers that aren't recognised, like generic USB joysticks and N64 \
             clones: see their raw inputs and set them up."
        }
        Row::SetupStart => {
            "Walks through the stick and every button: do each on the controller. The \
             setup is saved for that controller model and comes back when it reconnects. \
             Backspace skips a step, Esc stops."
        }
        Row::SetupRemove(_) => {
            "Forgets this controller's custom setup: it uses the controller bindings again."
        }
    }
}

/// One pad's status line on the Controller setup page.
fn pad_status_text(p: &input::generic::PadDiag) -> String {
    use input::generic::Status;
    if p.custom {
        return "Custom setup in use (instead of the controller bindings).".into();
    }
    if !p.settable {
        return "Fully supported: no setup needed.".into();
    }
    match &p.status {
        Status::Mapped { name, user: true } => format!("Uses your SDL mapping \"{name}\"."),
        Status::Mapped { name, user: false } => format!("Recognised (SDL mapping \"{name}\")."),
        Status::Standard => "Recognised (standard gamepad layout).".into(),
        Status::Unrecognised => {
            "Not recognised: set it up below, or add an SDL mapping for it.".into()
        }
    }
}

/// The live raw readout: held buttons, every axis seen with its value (two
/// decimals: an analog stick shows the values in between, a stick that only
/// reports its ends doesn't), hats as whole directions.
fn live_text(readings: &[input::generic::Reading]) -> String {
    use input::generic::Kind;
    const MAX: usize = 16;
    if readings.is_empty() {
        return "Live: press a button or move the stick".into();
    }
    let mut parts: Vec<String> = readings
        .iter()
        .take(MAX)
        .map(|r| match r.kind {
            Kind::Button => format!("{} pressed", r.code),
            Kind::Axis => format!("{} axis {:+.2}", r.code, r.value),
            Kind::Hat => format!("{} hat {:+.0}", r.code, r.value),
        })
        .collect();
    if readings.len() > MAX {
        parts.push(format!("+{} more", readings.len() - MAX));
    }
    format!("Live: {}", parts.join(" \u{b7} "))
}

/// The SDL-mapping lines under the setup (text, is a warning): what loaded
/// at startup, where a mapping file goes, and up to three problems with it.
fn mappings_lines(info: Option<&input::generic::MappingsInfo>) -> Vec<(String, bool)> {
    let file = input::generic::MAPPINGS_FILE;
    let Some(m) = info else {
        return vec![(
            "SDL mappings: not loaded (controller support is off).".into(),
            false,
        )];
    };
    let mut out = vec![if m.loaded.is_empty() {
        (
            format!(
                "Have an SDL2 mapping for it? Put it in {} and restart.",
                m.path.display()
            ),
            false,
        )
    } else {
        (
            format!(
                "SDL mappings: {} of yours loaded from {file} (restart after editing it).",
                m.loaded.len()
            ),
            false,
        )
    }];
    if !m.file_found && !m.loaded.is_empty() {
        out[0].0 = format!(
            "SDL mappings: {} of yours loaded from SDL_GAMECONTROLLERCONFIG.",
            m.loaded.len()
        );
    }
    for note in m.notes.iter().take(3) {
        out.push((note.clone(), true));
    }
    if m.notes.len() > 3 {
        out.push((
            format!("\u{2026}and {} more in the log.", m.notes.len() - 3),
            true,
        ));
    }
    out
}

/// The Resolution row's label for one video mode.
fn res_label(r: opts::Res) -> String {
    match r.hz {
        Some(hz) => format!("{}×{} @ {} Hz", r.w, r.h, hz),
        None => format!("{}×{}", r.w, r.h),
    }
}

// The Controls page reads like a manual, not a config file: slots, keys and
// pad buttons in player-facing wording. Display only: config files keep the
// code names (`C_UP`, `KeyP`, `South`).

/// The Controls page's Bind-row order within a section (U9): the game's
/// controls first (A, B, Z, R, Start, C buttons, stick), the slots the game
/// never uses (L, D-pad) last. A stable sort, so same-rank rows keep the
/// slot-table order (Stick Up, Down, Left, Right).
fn slot_rank(name: &str) -> u8 {
    match name {
        "A" => 0,
        "B" => 1,
        "Z" => 2,
        "R" => 3,
        "START" => 4,
        "C_UP" => 5,
        "C_DOWN" => 6,
        "C_LEFT" => 7,
        "C_RIGHT" => 8,
        "STICK_UP" | "STICK_DOWN" | "STICK_LEFT" | "STICK_RIGHT" => 9,
        _ => 10, // L and the D-pad: not used by the game
    }
}

/// Indices of `rows` in Controls-page order ([`slot_rank`]).
fn ordered_slots(rows: &[(&'static str, String)]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..rows.len()).collect();
    idx.sort_by_key(|&i| slot_rank(rows[i].0));
    idx
}

/// What the slot does in the game (U9; input.md "What each N64 input does"),
/// shown as a weak line under each Bind row. Code slot names, as in
/// `KEYBOARD_SLOTS` / `GAMEPAD_SLOTS`.
fn slot_action(slot: &str) -> &'static str {
    match slot {
        "A" => "Confirm · thrust, flap, jump, fire",
        "B" => "Back · gentle thrust, parachute",
        "Z" => "Hold to aim camera/missile, release to shoot",
        "R" => "Change camera view",
        "START" => "Pause · confirm",
        "C_UP" | "C_DOWN" | "C_LEFT" | "C_RIGHT" => "Look around",
        "STICK_UP" | "STICK_DOWN" | "STICK_LEFT" | "STICK_RIGHT" => "Steer · move in menus",
        "L" | "UP" | "DOWN" | "LEFT" | "RIGHT" => "Not used in this game",
        _ => "",
    }
}

/// A binding slot's player-facing label (`START` → "Start"). `A`, `B`, `Z`,
/// `L`, `R` read fine as is.
fn slot_label(code: &str) -> String {
    match code {
        "START" => "Start".into(),
        "C_UP" => "C Up".into(),
        "C_DOWN" => "C Down".into(),
        "C_LEFT" => "C Left".into(),
        "C_RIGHT" => "C Right".into(),
        "UP" => "D-Pad Up".into(),
        "DOWN" => "D-Pad Down".into(),
        "LEFT" => "D-Pad Left".into(),
        "RIGHT" => "D-Pad Right".into(),
        "STICK_UP" => "Stick Up".into(),
        "STICK_DOWN" => "Stick Down".into(),
        "STICK_LEFT" => "Stick Left".into(),
        "STICK_RIGHT" => "Stick Right".into(),
        "STICK_X" => "Stick left/right".into(),
        "STICK_Y" => "Stick up/down".into(),
        "SETTINGS" => "Settings".into(),
        other => other.to_string(),
    }
}

/// One key's player-facing name from its winit Debug name: strip the
/// `Key`/`Digit` prefix ("KeyP" → "P", "Digit5" → "5"), move a modifier's
/// Left/Right side to the front ("ShiftLeft" → "Left Shift"), else the raw
/// name with readable spacing ("ArrowUp" → "Arrow Up", "Numpad5" → "Num 5").
fn key_label(code: &str) -> String {
    let base = code
        .strip_suffix("Left")
        .or_else(|| code.strip_suffix("Right"));
    if let Some(base) = base
        && matches!(base, "Shift" | "Control" | "Alt" | "Super")
    {
        // Arrow keys end in Left/Right too: only modifiers move the side.
        let side = &code[base.len()..];
        let word = if base == "Control" { "Ctrl" } else { base };
        return format!("{side} {word}");
    }
    if let Some(d) = code.strip_prefix("Numpad")
        && d.len() == 1
        && d.chars().all(|c| c.is_ascii_digit())
    {
        return format!("Num {d}");
    }
    if let Some(w) = code
        .strip_prefix("Key")
        .or_else(|| code.strip_prefix("Digit"))
    {
        return w.to_string();
    }
    camel(code)
}

/// One pad button's player-facing name (U6): the active pad's family
/// labels via `input::button_name` (`Generic` = the Xbox names, D5); a
/// name that doesn't parse (gilrs extras) keeps readable spacing.
fn button_label(name: &str) -> String {
    let family = input::active_pad().map_or(input::PadFamily::Generic, |p| p.family);
    match input::parse_gamepad_button(name) {
        Some(b) => input::button_name(b, family).into(),
        None => camel(name),
    }
}

/// Labels every " / " part of a binding row's value ("KeyW / ArrowUp" →
/// "W / Arrow Up").
fn value_labels(value: &str, one: fn(&str) -> String) -> String {
    value.split(" / ").map(one).collect::<Vec<_>>().join(" / ")
}

/// The first-launch welcome card (U8): title + lines for
/// `Toast::show_card`. The keys and buttons come from the live bindings,
/// so rebinds show.
pub(crate) fn welcome_card() -> (String, Vec<String>) {
    let keyboard = |slot: &str| {
        input::keyboard_binding_rows()
            .iter()
            .find(|(name, _)| *name == slot)
            .map(|(_, value)| value_labels(value, key_label))
            .unwrap_or_else(|| "?".into())
    };
    let mut lines = Vec::new();
    // With a pad: name it and say which of its buttons is Z (U6 names).
    if let Some(pad) = input::active_pad() {
        let z = input::gamepad_binding_rows()
            .iter()
            .find(|(name, _)| *name == "Z")
            .map(|(_, value)| value_labels(value, button_label))
            .unwrap_or_else(|| "?".into());
        lines.push(format!(
            "Controller: {}. It works like an N64 controller: Z is {z}.",
            pad.name
        ));
    }
    lines.push(format!(
        "Keyboard: move with W A S D \u{b7} A = {} \u{b7} B = {} \u{b7} Z = {} \u{b7} Start = {}",
        keyboard("A"),
        keyboard("B"),
        keyboard("Z"),
        keyboard("START")
    ));
    lines.push("C buttons (camera): I J K L \u{b7} F11: fullscreen".to_string());
    // The settings triggers, as configured (the pad button named family-style).
    let family = input::active_pad().map_or(input::PadFamily::Generic, |p| p.family);
    let f10 = key_label(config::get().input.settings.key.as_deref().unwrap_or("F10"));
    lines.push(format!(
        "Esc, {f10} or {}: settings, controls and quit",
        input::pad_trigger().label(family)
    ));
    ("Welcome to Birdman64".to_string(), lines)
}

/// Splits camel case for display: "ArrowUp" → "Arrow Up", "F10" stays.
fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if let Some(&next) = chars.peek()
            && c.is_ascii_lowercase()
            && next.is_ascii_uppercase()
        {
            out.push(' ');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths;

    #[test]
    fn key_names_are_player_facing() {
        // Prefixes stripped.
        assert_eq!(key_label("KeyP"), "P");
        assert_eq!(key_label("Digit5"), "5");
        // Modifiers: the side moves in front, Control abbreviates.
        assert_eq!(key_label("ShiftLeft"), "Left Shift");
        assert_eq!(key_label("ShiftRight"), "Right Shift");
        assert_eq!(key_label("ControlLeft"), "Left Ctrl");
        assert_eq!(key_label("ControlRight"), "Right Ctrl");
        assert_eq!(key_label("AltRight"), "Right Alt");
        // Raw-name fallback with readable spacing; digits don't split.
        assert_eq!(key_label("Enter"), "Enter");
        assert_eq!(key_label("Space"), "Space");
        assert_eq!(key_label("ArrowUp"), "Arrow Up");
        assert_eq!(key_label("ArrowLeft"), "Arrow Left");
        assert_eq!(key_label("PageUp"), "Page Up");
        assert_eq!(key_label("CapsLock"), "Caps Lock");
        assert_eq!(key_label("F10"), "F10");
        assert_eq!(key_label("Numpad5"), "Num 5");
        assert_eq!(key_label("NumpadEnter"), "Numpad Enter");
        assert_eq!(key_label("Backquote"), "Backquote");
    }

    /// The welcome card (U8): always the keyboard, C-button and settings
    /// lines; with the default bindings the keys read player-style.
    #[test]
    fn welcome_card_lines() {
        let (title, lines) = welcome_card();
        assert_eq!(title, "Welcome to Birdman64");
        let find = |start: &str| {
            lines
                .iter()
                .find(|l| l.starts_with(start))
                .unwrap_or_else(|| panic!("no line starting {start:?}: {lines:?}"))
        };
        // No pad in tests: the keyboard line carries the defaults.
        let kb = find("Keyboard: ");
        assert!(kb.contains("A = Space"), "{kb}");
        assert!(kb.contains("B = Left Shift"), "{kb}");
        assert!(kb.contains("Start = Enter"), "{kb}");
        assert_eq!(
            find("C buttons (camera): "),
            "C buttons (camera): I J K L \u{b7} F11: fullscreen"
        );
        assert!(find("Esc, ").ends_with(": settings, controls and quit"));
    }

    #[test]
    fn controls_rows_are_labelled() {
        // A slot's value lists its keys with " / ".
        assert_eq!(value_labels("KeyW / ArrowUp", key_label), "W / Arrow Up");
        assert_eq!(value_labels("(unbound)", key_label), "(unbound)");
        // Pad buttons are named for the active pad's family (Generic: the
        // Xbox names, D5).
        assert_eq!(value_labels("South / East", button_label), "A / B");
        assert_eq!(slot_label("C_UP"), "C Up");
        assert_eq!(slot_label("START"), "Start");
        assert_eq!(slot_label("A"), "A");
        assert_eq!(button_label("South"), "A");
        assert_eq!(button_label("LeftTrigger2"), "LT");
        assert_eq!(button_label("DPadUp"), "D-pad up");
    }

    /// Every slot of both tables has an action line, and the wording is the
    /// decided one (U9).
    #[test]
    fn every_slot_has_an_action() {
        for (_, slot, _) in input::KEYBOARD_SLOTS {
            assert!(!slot_action(slot).is_empty(), "{slot} has no action");
        }
        for (_, slot, _) in input::GAMEPAD_SLOTS {
            assert!(!slot_action(slot).is_empty(), "{slot} has no action");
        }
        assert_eq!(slot_action("A"), "Confirm · thrust, flap, jump, fire");
        assert_eq!(slot_action("B"), "Back · gentle thrust, parachute");
        assert_eq!(
            slot_action("Z"),
            "Hold to aim camera/missile, release to shoot"
        );
        assert_eq!(slot_action("R"), "Change camera view");
        assert_eq!(slot_action("START"), "Pause · confirm");
        assert_eq!(slot_action("C_LEFT"), "Look around");
        assert_eq!(slot_action("STICK_RIGHT"), "Steer · move in menus");
        assert_eq!(slot_action("L"), "Not used in this game");
        assert_eq!(slot_action("UP"), "Not used in this game");
    }

    #[test]
    fn fps_choices_select_running() {
        let (l, i) = fps_choices(opts::Fps::Monitor);
        assert_eq!((l.len(), i), (8, 0));
        let (l, i) = fps_choices(opts::Fps::Hz(180));
        assert_eq!(l.len(), 9);
        assert_eq!(l[i], opts::Fps::Hz(180));
        assert_eq!(l[i - 1], opts::Fps::Hz(165));
        assert_eq!(l[i + 1], opts::Fps::Hz(240));
    }

    #[test]
    fn step_wraps_or_clamps() {
        assert_eq!(step(&MSAA_STEPS, 1, 1, true), 4);
        assert_eq!(step(&MSAA_STEPS, 8, 1, true), 1);
        assert_eq!(step(&MSAA_STEPS, 8, 1, false), 8);
        assert_eq!(step(&MSAA_STEPS, 1, -1, false), 1);
        assert_eq!(step(&MSAA_STEPS, 1, -1, true), 8);
        // Off-grid values (hand-edited config) reach the neighbours; the old
        // exact-match table got stuck on them.
        assert_eq!(step(&SCALE_STEPS, 2.5, 1, false), 3.0);
        assert_eq!(step(&SCALE_STEPS, 2.5, -1, false), 2.0);
        assert_eq!(step(&VOLUME_STEPS, 350, 1, true), 400);
        assert_eq!(step(&VOLUME_STEPS, 1000, 1, true), 0);
    }

    #[test]
    fn widescreen_choices_select_running() {
        let (l, i) = widescreen_choices(None);
        assert_eq!((l.len(), i), (3, 0));
        let (l, i) = widescreen_choices(Some(16.0 / 9.0));
        assert_eq!(l[i].as_deref(), Some("16:9"));
        let (l, i) = widescreen_choices(Some(2.33));
        assert_eq!((l.len(), i), (4, 3));
        assert_eq!(choice_aspect(&l[i]), Some(2.33));
    }

    #[test]
    fn display_choices_skip_exclusive_when_unavailable() {
        use opts::DisplayMode::{Borderless, Exclusive, Windowed};
        assert_eq!(
            display_mode_choices(true),
            vec![Windowed, Borderless, Exclusive]
        );
        // No exclusive on Wayland: the cycle skips it.
        assert_eq!(display_mode_choices(false), vec![Windowed, Borderless]);
    }

    #[test]
    fn resolution_choices_desktop_first_highest_first() {
        let c = resolution_choices(vec![
            (1920, 1080, 60),
            (1280, 720, 60),
            (1920, 1080, 144),
            (1920, 1080, 60), // deduped
            (640, 480, 59),
        ]);
        assert_eq!(c[0], None, "the desktop choice first");
        let res = |w, h, hz| Some(opts::Res { w, h, hz: Some(hz) });
        assert_eq!(c[1], res(1920, 1080, 144));
        assert_eq!(c[2], res(1920, 1080, 60));
        assert_eq!(c[3], res(1280, 720, 60));
        assert_eq!(c[4], res(640, 480, 59));
        assert_eq!(c.len(), 5);
        // Empty monitor (none detected): just the desktop choice.
        assert_eq!(resolution_choices(Vec::new()), vec![None]);
    }

    #[test]
    fn exclusive_revert_state_machine() {
        let mut o = Overlay::new();
        let res = opts::Res {
            w: 640,
            h: 480,
            hz: Some(59),
        };
        // Not yet due: nothing happens.
        o.revert = Some(Revert {
            mode: opts::DisplayMode::Borderless,
            res: Some(res),
            deadline: Instant::now() + Duration::from_secs(10),
        });
        assert_eq!(o.revert_check(Instant::now()), None);
        // A = keep: the pending state is dropped.
        o.revert_confirm();
        assert!(o.revert.is_none());
        // B reverts right away: the previous mode + resolution.
        o.revert = Some(Revert {
            mode: opts::DisplayMode::Windowed,
            res: None,
            deadline: Instant::now() + Duration::from_secs(10),
        });
        assert_eq!(o.revert_action(), Some((opts::DisplayMode::Windowed, None)));
        // Past the deadline (checked each overlay frame): revert.
        o.revert = Some(Revert {
            mode: opts::DisplayMode::Borderless,
            res: Some(res),
            deadline: Instant::now(),
        });
        assert_eq!(
            o.revert_check(Instant::now() + Duration::from_secs(1)),
            Some((opts::DisplayMode::Borderless, Some(res)))
        );
    }

    #[test]
    fn fill_screen_saves_only_when_off_default() {
        // Default (follows widescreen) → the key is left out.
        assert_eq!(save_fill(true, Some(16.0 / 9.0)), None);
        assert_eq!(save_fill(false, None), None);
        // Diverging from the default → saved.
        assert_eq!(save_fill(false, Some(16.0 / 9.0)), Some(false));
        assert_eq!(save_fill(true, None), Some(true));
        // The row order keeps Fill screen right after Widescreen.
        let mut o = Overlay::new();
        o.page = Page::Graphics;
        let rows = o.rows();
        let i_w = rows
            .iter()
            .position(|r| *r == Row::Opt(Opt::Widescreen))
            .unwrap();
        assert_eq!(rows[i_w + 1], Row::Opt(Opt::FillScreen));
    }

    #[test]
    fn visibility_options_toggle_independently_and_request_restart() {
        let mut o = Overlay::new();
        o.page = Page::Graphics;
        for label in ["Infinite LOD", "Infinite view distance"] {
            let index = o
                .rows()
                .iter()
                .position(|row| match row {
                    Row::Opt(opt) => o.row_text(*opt).0 == label,
                    _ => false,
                })
                .expect("visibility option must be in the graphics menu");
            o.sel = index;
            o.confirm();
            // Toggling creates a restart-banner row, so locate the option
            // again instead of relying on its previous navigation index.
            let opt = o
                .rows()
                .into_iter()
                .find_map(|row| match row {
                    Row::Opt(opt) if o.row_text(opt).0 == label => Some(opt),
                    _ => None,
                })
                .unwrap();
            assert_eq!(o.row_text(opt).1, "On");
            assert!(o.pending_restart().contains(&label));
        }
        assert_eq!(
            o.pending_restart(),
            vec!["Infinite LOD", "Infinite view distance"]
        );
        o.reset_graphics();
        assert!(!o.pending_restart().contains(&"Infinite LOD"));
        assert!(!o.pending_restart().contains(&"Infinite view distance"));
    }

    #[test]
    fn visibility_changes_are_saved_and_restaged_before_restart() {
        let mut o = Overlay::new();
        let snapshot = o.staged_settings();
        o.infinite_lod = true;
        let changes = changed_since(o.staged_settings(), &snapshot);
        assert_eq!(changes.infinite_lod, Some(true));
        assert_eq!(changes.infinite_view_distance, None);
        o.saved_restart = Some(Running {
            infinite_lod: true,
            infinite_view_distance: true,
            ..o.running.clone()
        });
        o.stage_restart_rows();
        assert!(o.infinite_lod);
        assert!(o.infinite_view_distance);
        assert_eq!(
            o.pending_restart(),
            vec!["Infinite LOD", "Infinite view distance"]
        );
        o.infinite_lod = false;
        o.infinite_view_distance = false;
        assert!(o.pending_restart().is_empty());
    }

    #[test]
    fn graphics_navigation_names_match_physical_controller_buttons() {
        use input::PadFamily::*;
        assert!(navigation_footer(Some(Xbox)).contains("Enter / A: Confirm   Esc / B: Back"));
        assert!(navigation_footer(Some(Nintendo)).contains("Enter / B: Confirm   Esc / A: Back"));
        assert!(
            navigation_footer(Some(PlayStation))
                .contains("Enter / Cross: Confirm   Esc / Circle: Back")
        );
        assert!(navigation_footer(Some(Generic)).contains("South button: Confirm"));
        assert_eq!(
            navigation_footer(None),
            "Up/Down: Select   Left/Right: Change   Enter: Confirm   Esc: Back"
        );
    }

    /// D2 auto-save writes only what changed since open; a widescreen
    /// change also writes fill screen (its saved form depends on it).
    #[test]
    fn auto_save_writes_only_changes() {
        let snap = Overlay::new().staged_settings();
        let mut s = snap.clone();
        s.volume = Some(0.35);
        let d = changed_since(s, &snap);
        assert_eq!(d.volume, Some(0.35));
        assert_eq!(
            d,
            config::SavedSettings {
                volume: Some(0.35),
                ..Default::default()
            },
            "nothing else is written"
        );
        let mut s = snap.clone();
        s.widescreen = Some("21:9".into());
        let d = changed_since(s, &snap);
        assert_eq!(d.widescreen.as_deref(), Some("21:9"));
        assert_eq!(d.fill_screen, snap.fill_screen, "fill follows widescreen");
    }

    /// U18 chain: values the player reset to the built-in defaults reach
    /// `config::apply` as removals, so a later default change (the low-end
    /// preset, the monitor's rate) still applies; only real choices are
    /// pinned.
    #[test]
    fn reset_defaults_are_removed_not_pinned() {
        let snap = config::SavedSettings {
            msaa: Some(4),
            scale: Some(2.0),
            scale_filter: Some("nearest"),
            filter: Some("n64"),
            widescreen: Some("16:9".into()),
            fps: Some("60".into()),
            vsync: Some(true),
            fill_screen: Some(Some(true)),
            texture_pack: Some(Some("hd".into())),
            infinite_lod: Some(true),
            infinite_view_distance: Some(true),
            display_mode: Some("exclusive"),
            fullscreen_resolution: Some(Some("640x480".into())),
            volume: Some(0.35),
            oled_drift: Some(true),
            oled_brightness: Some(0.7),
            show_fps: Some(true),
            pause_in_background: Some(false),
            ble: Some(true),
            splitscreen_enabled: Some(true),
            p2_input: Some("keyboard".into()),
            splitscreen_collisions: Some(true),
            splitscreen_share: Some(true),
            split_layout: Some("left_right"),
            plane: Some("big"),
            perf: Some(crate::perf::Cfg {
                graph: true,
                cpu: true,
                corner: crate::perf::Corner::BottomLeft,
                ..Default::default()
            }),
            keyboard: Some(
                [("A".to_string(), "KeyX".to_string())]
                    .into_iter()
                    .collect(),
            ),
            gamepad: Some(
                [("A".to_string(), "East".to_string())]
                    .into_iter()
                    .collect(),
            ),
        };
        // Everything back to the built-in defaults ("Reset to defaults").
        let staged = config::SavedSettings {
            msaa: Some(1),
            scale: Some(1.0),
            scale_filter: Some("linear"),
            filter: Some("bilinear"),
            widescreen: Some(String::new()),
            fps: Some("monitor".into()),
            vsync: Some(false),
            fill_screen: Some(None),
            texture_pack: Some(None),
            infinite_lod: Some(false),
            infinite_view_distance: Some(false),
            display_mode: Some("windowed"),
            fullscreen_resolution: Some(None),
            volume: Some(1.0),
            oled_drift: Some(false),
            oled_brightness: Some(1.0),
            show_fps: Some(false),
            pause_in_background: Some(true),
            ble: Some(false),
            splitscreen_enabled: Some(false),
            p2_input: Some("gamepad".into()),
            splitscreen_collisions: Some(false),
            splitscreen_share: Some(false),
            split_layout: Some("top_bottom"),
            plane: Some("off"),
            perf: Some(crate::perf::Cfg::default()),
            keyboard: Some(std::collections::BTreeMap::new()),
            gamepad: Some(std::collections::BTreeMap::new()),
        };
        let d = changed_since(staged, &snap);
        let mut table: toml::Table = toml::from_str(
            "[graphics]\nmsaa = 4\nscale = 2.0\nscale_filter = \"nearest\"\nfilter = \"n64\"\n\
             widescreen = \"16:9\"\nfps = 60\nvsync = true\nfill_screen = true\n\
             display_mode = \"exclusive\"\nfullscreen_resolution = \"640x480\"\nvolume = 0.35\n\
             texture_pack = \"hd\"\nshow_fps = true\n\
             \n[oled]\ndrift = true\nbrightness = 0.7\n\
             \n[ui]\npause_in_background = false\n\
             \n[input.keyboard]\nA = \"KeyX\"\n\n[input.gamepad]\nA = \"East\"\n\
             \n[input.ble]\nenabled = true\n\
             \n[splitscreen]\nenabled = true\np2_input = \"keyboard\"\ncollisions = true\n\
             share_scores = true\nlayout = \"left_right\"\n\n[extras]\nplane = \"big\"\n",
        )
        .unwrap();
        config::apply(&mut table, &d, false).unwrap();
        // The plane variant's default removes the key and its table.
        assert!(table.get("extras").is_none());
        let g = &table["graphics"];
        for k in [
            "msaa",
            "scale",
            "scale_filter",
            "filter",
            "widescreen",
            "fps",
            "vsync",
            "fill_screen",
            "texture_pack",
            "display_mode",
            "fullscreen_resolution",
            "volume",
            "show_fps",
        ] {
            assert!(g.get(k).is_none(), "{k}: the default removes the key");
        }
        assert!(table["oled"].get("drift").is_none());
        assert!(table["oled"].get("brightness").is_none());
        // U26: the pause setting's default is removed from [ui] too.
        assert!(table["ui"].get("pause_in_background").is_none());
        let i = &table["input"];
        assert!(i.get("keyboard").is_none());
        assert!(i.get("gamepad").is_none());
        // BLE off (the default) removes the key and its sub-table.
        assert!(i.get("ble").is_none());
        // Split-screen defaults removed too.
        let ss = &table["splitscreen"];
        assert!(ss.get("enabled").is_none());
        assert!(ss.get("p2_input").is_none());
        assert!(ss.get("collisions").is_none());
        assert!(ss.get("share_scores").is_none());
        assert!(ss.get("layout").is_none());
    }

    /// A reverted exclusive resolution is re-staged, so the auto-save does
    /// not write the rejected mode.
    #[test]
    fn revert_restages_display_rows() {
        let mut o = Overlay::new();
        let res = opts::Res {
            w: 640,
            h: 480,
            hz: Some(60),
        };
        o.res_choices = vec![None, Some(res)];
        o.res_sel = 1;
        o.display_mode_sel = 2; // Exclusive
        o.restage_display(opts::DisplayMode::Windowed, None);
        assert_eq!(o.display_mode_choice(), opts::DisplayMode::Windowed);
        assert_eq!(o.res_choice(), None);
    }

    #[test]
    fn ui_zoom_scales_with_window_height() {
        // 720 px at the standard density: the old layout, no zoom.
        assert_eq!(ui_zoom(720, 1.0), 1.0);
        // 1440 px doubles the text height.
        assert_eq!(ui_zoom(1440, 1.0), 2.0);
        // The clamp keeps absurdly tall windows sane.
        assert_eq!(ui_zoom(4320, 1.0), 2.5);
        // HiDPI: the zoom works in egui points, the native scale is
        // separate (Windows at 200 %: 1440 px is only 720 points).
        assert_eq!(ui_zoom(1440, 2.0), 1.0);
    }

    /// U11: the panel's body height follows the page (no empty chin on
    /// short pages) and never changes while the page is shown — a changed
    /// measurement (banner, capture prompt) only updates the cache, a page
    /// entry applies it, and a new screen size re-measures.
    #[test]
    fn panel_height_per_page_and_stable() {
        let mut o = Overlay::new();
        let screen = egui::vec2(480.0, 720.0);
        let cap = 0.8 * screen.y - 40.0;
        // Main measures short: the body is its content, not the old
        // one-size 430.
        o.record_body(230.0, screen, cap);
        assert_eq!(o.body_h, 230.0);
        // Controls has no measurement yet: the previous size survives until
        // this frame's pass measures (one frame, under the fade-in).
        o.enter_page(Page::Controls, Row::Graphics);
        assert_eq!(o.body_h, 230.0);
        // Controls measures taller than the cap: clamped to it.
        o.record_body(2000.0, screen, cap);
        assert_eq!(o.body_h, cap);
        // Mid-visit content changes do not resize the panel.
        o.record_body(1600.0, screen, cap);
        assert_eq!(o.body_h, cap);
        o.back();
        assert_eq!(o.body_h, 230.0, "back to Main: its cached size");
        // A new screen size re-measures.
        let screen = egui::vec2(480.0, 400.0);
        o.record_body(200.0, screen, 0.8 * screen.y - 40.0);
        assert_eq!(o.body_h, 200.0);
    }

    /// Pointer events arrive in surface px and map to egui points by `ppp`
    /// alone: the egui screen rect is the whole surface, so cutout insets
    /// must not shift them (a shift made the close X untappable).
    #[test]
    fn pointer_events_ignore_the_safe_insets() {
        let mut o = Overlay::new();
        o.ppp = 2.0;
        o.insets_px = [140.0, 0.0, 0.0, 0.0];
        o.pointer_moved(60.0, 100.0);
        assert_eq!(
            o.events.pop(),
            Some(egui::Event::PointerMoved(egui::pos2(30.0, 50.0)))
        );
        o.events.clear();
        o.pointer_button(60.0, 100.0, true);
        match o.events.pop() {
            Some(egui::Event::PointerButton { pos, .. }) => assert_eq!(pos, egui::pos2(30.0, 50.0)),
            e => panic!("not a pointer button: {e:?}"),
        }
    }

    /// The panel's area loses each axis's larger inset on both sides: a
    /// cutout on the left only keeps the panel centred on the screen.
    #[test]
    fn safe_screen_is_symmetric() {
        let full = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 500.0));
        let s = safe_screen(full, [140.0, 0.0, 0.0, 20.0], 2.0);
        assert_eq!(s.center(), full.center());
        assert_eq!(s.width(), 1000.0 - 140.0);
        assert_eq!(s.height(), 500.0 - 20.0);
        assert_eq!(safe_screen(full, [0.0; 4], 2.0), full);
    }

    #[test]
    fn rows_pages_and_controls_row() {
        let mut o = Overlay::new();
        // Main: Resume, Controls, Move HUD, the three sub-pages, Volume, the
        // background-pause row, the gyrocopter's plane variant, Unlock
        // everything, Open save folder, Export / Import save, Quit (U2, U3,
        // U15, U26).
        let rows = o.rows();
        assert_eq!(rows.len(), 14);
        assert_eq!(rows[0], Row::Resume);
        assert_eq!(rows[1], Row::Controls);
        assert_eq!(rows[2], Row::HudLayout);
        assert_eq!(rows[3], Row::SplitScreen);
        assert_eq!(rows[4], Row::Graphics);
        assert_eq!(rows[5], Row::PerfPage);
        assert_eq!(rows[6], Row::Opt(Opt::Volume));
        assert_eq!(rows[7], Row::Opt(Opt::PauseBackground));
        assert_eq!(rows[8], Row::Opt(Opt::Plane));
        assert_eq!(rows[9], Row::UnlockAll);
        assert_eq!(rows[10], Row::OpenSaveFolder);
        assert_eq!(rows[11], Row::ExportSave);
        assert_eq!(rows[12], Row::ImportSave);
        assert_eq!(rows[13], Row::Quit);
        // The Gyrocopter row cycles Gyrocopter → Small plane → Big plane.
        o.plane = opts::PlaneMode::Gyrocopter;
        o.sel = 8;
        let labels: Vec<String> = (0..4)
            .map(|_| {
                o.change(1, true);
                o.row_text(Opt::Plane).1
            })
            .collect();
        assert_eq!(
            labels,
            ["Small plane", "Big plane", "Gyrocopter", "Small plane"]
        );
        o.change(-1, true);
        assert_eq!(o.plane, opts::PlaneMode::Gyrocopter);
        // Move HUD closes the overlay into the edit mode (once).
        o.sel = 2;
        o.confirm();
        assert!(o.take_hud_edit() && !o.take_hud_edit());
        o.show = true;
        // With an unlock backup, the restore row sits under Unlock everything.
        o.restore_available = true;
        let rows = o.rows();
        assert_eq!(rows.len(), 15);
        assert_eq!(rows[10], Row::RestoreUnlock);
        assert_eq!(rows[11], Row::OpenSaveFolder);
        o.restore_available = false;
        // The performance overlay page: the counter, the opt-in extras, Back.
        o.sel = 5;
        o.confirm();
        assert_eq!(o.page, Page::Perf);
        let rows = o.rows();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0], Row::Opt(Opt::ShowFps));
        assert_eq!(rows[6], Row::Opt(Opt::PerfCorner));
        assert_eq!(rows[7], Row::Back);
        o.back();
        assert_eq!(o.rows()[o.sel], Row::PerfPage);
        // Confirm on Display & graphics opens the Graphics page: the
        // ten graphics options, the texture-pack rows (pack + folder), the two
        // OLED care rows, Reset to defaults, and Back (no restart-pending
        // change yet, so no banner row, U16).
        o.sel = 4;
        o.confirm();
        assert_eq!(o.page, Page::Graphics);
        let rows = o.rows();
        assert_eq!(rows.len(), 18);
        assert_eq!(rows[0], Row::Opt(Opt::DisplayMode));
        assert_eq!(rows[9], Row::Opt(Opt::TexturePack));
        assert_eq!(rows[10], Row::OpenPacksFolder);
        assert_eq!(rows[11], Row::Opt(Opt::Msaa));
        assert_eq!(rows[12], Row::Opt(Opt::InfiniteLod));
        assert_eq!(rows[13], Row::Opt(Opt::InfiniteViewDistance));
        assert_eq!(rows[14], Row::Opt(Opt::OledDrift));
        assert_eq!(rows[15], Row::Opt(Opt::OledBrightness));
        assert_eq!(rows[16], Row::ResetGraphics);
        assert_eq!(rows[17], Row::Back);
        // Stage a restart-only change: the banner's "Restart now" row (U16)
        // appears first, right under the banner.
        o.msaa = 4;
        let rows = o.rows();
        assert_eq!(rows.len(), 19);
        assert_eq!(rows[0], Row::RestartNow);
        // Back (B / Escape / the Back row) returns to Main, selection on
        // the row that opened it.
        o.back();
        assert_eq!(o.page, Page::Main);
        assert_eq!(o.rows()[o.sel], Row::Graphics);
        // Confirm on Controls opens the Controls page with the two binding
        // grids in the U9 order (game controls first, unused slots last:
        // 18 keyboard + reset, 15 gamepad + reset), the settings trigger,
        // Controller setup, the Switch 2 (BLE) row and Back.
        o.sel = 1;
        o.confirm();
        assert_eq!(o.page, Page::Controls);
        let rows = o.rows();
        assert_eq!(rows.len(), 18 + 1 + 15 + 1 + 1 + 1 + 1 + 1);
        assert_eq!(rows[0], Row::Bind(Kind::Keyboard, 0));
        // The unused keyboard slots (L, the D-pad) moved last, after the
        // stick rows.
        assert_eq!(rows[9], Row::Bind(Kind::Keyboard, 14));
        assert_eq!(rows[13], Row::Bind(Kind::Keyboard, 3));
        assert_eq!(rows[17], Row::Bind(Kind::Keyboard, 13));
        assert_eq!(rows[18], Row::Reset(Kind::Keyboard));
        assert_eq!(rows[19], Row::Bind(Kind::Gamepad, 0));
        // Gamepad: the stick rows (d-pad by default) after the game's
        // buttons, then L and the N64 d-pad.
        assert_eq!(rows[25], Row::Bind(Kind::Gamepad, 11));
        assert_eq!(rows[29], Row::Bind(Kind::Gamepad, 3));
        assert_eq!(rows[33], Row::Bind(Kind::Gamepad, 10));
        assert_eq!(rows[34], Row::Reset(Kind::Gamepad));
        assert_eq!(rows[35], Row::PadTrigger);
        assert_eq!(rows[36], Row::PadSetup);
        assert_eq!(rows[37], Row::Opt(Opt::Ble));
        assert_eq!(rows[38], Row::Back);
        o.sel = 38;
        o.confirm();
        assert_eq!(o.page, Page::Main);
        assert_eq!(o.rows()[o.sel], Row::Controls);
        // Confirm on Split-screen opens its own page: on/off, player 2's
        // controller with "Assign player 2" directly under it, the layout,
        // the two rules, and Back.
        o.sel = 3;
        o.confirm();
        assert_eq!(o.page, Page::Split);
        assert_eq!(
            o.rows(),
            [
                Row::Opt(Opt::Split),
                Row::Opt(Opt::P2Input),
                Row::P2Assign,
                Row::Opt(Opt::SplitLayout),
                Row::Opt(Opt::Collisions),
                Row::Opt(Opt::ShareScores),
                Row::Back,
            ]
        );
        o.sel = 6;
        o.confirm();
        assert_eq!(o.page, Page::Main);
        assert_eq!(o.rows()[o.sel], Row::SplitScreen);
    }

    /// The Switch 2 controllers row: reachable by navigation (it sits
    /// between the gamepad reset and Back), player-facing wording, and
    /// locked without the input thread (`ble::init` never runs in tests,
    /// like `PW64_NO_INPUT`): confirm/left/right change nothing and
    /// nothing gets saved.
    #[test]
    fn ble_row_navigation_and_lock() {
        let mut o = Overlay::new();
        o.page = Page::Controls;
        let rows = o.rows();
        let back = rows.iter().position(|&r| r == Row::Back).unwrap();
        o.sel = back;
        o.move_sel(-1);
        assert_eq!(o.rows()[o.sel], Row::Opt(Opt::Ble));
        o.move_sel(-1);
        assert_eq!(o.rows()[o.sel], Row::PadSetup);
        o.move_sel(-1);
        assert_eq!(o.rows()[o.sel], Row::PadTrigger);
        o.move_sel(-1);
        assert_eq!(o.rows()[o.sel], Row::Reset(Kind::Gamepad));
        o.move_sel(3);
        assert_eq!(o.rows()[o.sel], Row::Opt(Opt::Ble));
        let (name, value, hint) = o.row_text(Opt::Ble);
        assert_eq!(
            (name, value.as_str(), hint),
            ("Switch 2 controllers (Bluetooth)", "Off", "(experimental)")
        );
        let snap = o.staged_settings();
        o.confirm();
        o.change(1, false);
        assert!(!o.ble, "locked row doesn't toggle");
        assert!(!crate::ble::is_on());
        assert_eq!(changed_since(o.staged_settings(), &snap).ble, None);
        // Unlocked (simulated): a toggle is saved, toggling back is not.
        o.ble = true;
        assert_eq!(changed_since(o.staged_settings(), &snap).ble, Some(true));
    }

    /// Controller setup: opened from Controls and back there; the guided
    /// setup owns the keyboard (Backspace skips, Escape stops, nothing is
    /// saved without a captured pad), pad navigation pauses while it runs,
    /// and another row stops it. No input thread here: no pads, no capture.
    /// The Controller setup tests share the input thread's globals (the
    /// raw capture, the diagnostics): one at a time.
    static SETUP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn pad_setup_page_and_wizard() {
        let _g = SETUP_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut o = Overlay::new();
        o.page = Page::Controls;
        o.sel = o.rows().iter().position(|&r| r == Row::PadSetup).unwrap();
        o.confirm();
        assert_eq!(o.page, Page::PadSetup);
        assert_eq!(o.rows(), [Row::SetupStart, Row::Back]);
        // Start, skip two steps with the keyboard, stop with Escape.
        o.confirm();
        assert!(o.wizard.is_some());
        assert!(input::generic::capturing());
        o.on_key(KeyCode::Backspace, false, true);
        o.on_key(KeyCode::Delete, false, true);
        assert_eq!(o.wizard.as_ref().unwrap().step, 2);
        // Arrow keys don't navigate while it runs.
        o.on_key(KeyCode::ArrowDown, false, true);
        assert_eq!(o.sel, 0);
        o.on_key(KeyCode::Escape, false, true);
        assert!(o.wizard.is_none());
        assert!(!input::generic::capturing());
        assert_eq!(
            o.page,
            Page::PadSetup,
            "Escape stopped the setup, not the page"
        );
        assert!(
            o.setup_status
                .as_ref()
                .unwrap()
                .0
                .contains("nothing changed")
        );
        // Skipping every step finishes without a pad: nothing is saved.
        o.confirm();
        for _ in 0..input::raw::STEPS.len() {
            o.confirm(); // a click on the running row skips
        }
        assert!(o.wizard.is_none());
        assert!(
            o.setup_status
                .as_ref()
                .unwrap()
                .0
                .contains("Nothing was captured")
        );
        // Another row (Back) stops a running setup and returns to Controls,
        // selection on Controller setup.
        o.sel = 0;
        o.confirm();
        o.sel = 1;
        o.confirm();
        assert!(o.wizard.is_none());
        assert!(!input::generic::capturing());
        assert_eq!(o.page, Page::Controls);
        assert_eq!(o.rows()[o.sel], Row::PadSetup);
        // Escape on the page itself goes back to Controls too.
        o.confirm();
        o.on_key(KeyCode::Escape, false, true);
        assert_eq!(o.page, Page::Controls);
    }

    /// The "Open settings" row: confirm arms the trigger capture (pad
    /// navigation pauses, the label asks to hold buttons), Escape cancels,
    /// a timeout leaves the red line, and the default trigger reads Select
    /// in the family's names. (A captured trigger would be saved to
    /// pw64.toml, so none is applied here.)
    #[test]
    fn pad_trigger_row_capture() {
        let _g = SETUP_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut o = Overlay::new();
        o.page = Page::Controls;
        o.sel = o.rows().iter().position(|&r| r == Row::PadTrigger).unwrap();
        o.confirm();
        assert!(o.trigger_capture.is_some());
        assert!(input::trigger::capturing());
        // Navigation keys wait while it runs; Escape cancels.
        let sel = o.sel;
        o.on_key(KeyCode::ArrowDown, false, true);
        assert_eq!(o.sel, sel);
        o.on_key(KeyCode::Escape, false, true);
        assert!(o.trigger_capture.is_none());
        assert!(!input::trigger::capturing());
        assert_eq!(o.page, Page::Controls, "Escape cancelled, didn't leave");
        // Timeout.
        o.confirm();
        o.trigger_capture = Some(Instant::now() - CAPTURE_TIMEOUT);
        o.poll_trigger_capture();
        assert!(o.trigger_capture.is_none());
        assert!(
            o.capture_error
                .as_deref()
                .unwrap()
                .contains("No button pressed")
        );
        assert!(!input::trigger::capturing());
        assert_eq!(
            input::trigger::PadTrigger::default().label(input::PadFamily::PlayStation),
            "Create"
        );
        // Closing the overlay ends a running capture.
        o.confirm();
        o.close();
        assert!(!input::trigger::capturing());
    }

    /// The setup page draws (a real egui pass through `build_ui`) idle,
    /// mid-setup and with a pad whose model has a custom setup (its Remove
    /// row).
    #[test]
    fn pad_setup_page_draws() {
        let _g = SETUP_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use input::generic::{Kind as K, PadDiag, Reading, Status};
        let pad = |name: &str, custom| PadDiag {
            name: name.into(),
            guid: "03000000790000000600000000000000".into(),
            status: Status::Unrecognised,
            custom,
            settable: true,
            readings: vec![Reading {
                code: "ABS(0)".into(),
                kind: K::Axis,
                value: 0.5,
            }],
        };
        input::generic::set_test_diagnostics(vec![pad("Pad A", false), pad("Pad B", true)]);
        let mut o = Overlay::new();
        o.show = true;
        o.page = Page::PadSetup;
        assert_eq!(o.rows(), [Row::SetupStart, Row::SetupRemove(1), Row::Back]);
        let ctx = o.ctx.clone();
        let frame = |o: &mut Overlay| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 720.0),
                )),
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| o.build_ui(ctx));
            assert!(!out.shapes.is_empty());
        };
        frame(&mut o);
        o.sel = 0;
        o.confirm();
        assert!(o.wizard.is_some());
        frame(&mut o);
        o.stop_wizard(false);
        o.sel = 2;
        frame(&mut o);
        input::generic::set_test_diagnostics(Vec::new());
    }

    /// The setup page's wording: pad status, the live readout (axis values
    /// with two decimals, hats whole), and the SDL mapping lines.
    #[test]
    fn pad_setup_texts() {
        use input::generic::{Kind as K, MappingsInfo, PadDiag, Reading, Status};
        let mut p = PadDiag {
            name: "USB Joystick".into(),
            guid: "03000000790000000600000000000000".into(),
            status: Status::Unrecognised,
            custom: false,
            settable: true,
            readings: Vec::new(),
        };
        assert!(pad_status_text(&p).starts_with("Not recognised"));
        p.custom = true;
        assert!(pad_status_text(&p).starts_with("Custom setup in use"));
        p.custom = false;
        p.status = Status::Mapped {
            name: "USB Joystick".into(),
            user: true,
        };
        assert_eq!(
            pad_status_text(&p),
            "Uses your SDL mapping \"USB Joystick\"."
        );
        let r = |code: &str, kind, value| Reading {
            code: code.into(),
            kind,
            value,
        };
        assert_eq!(
            live_text(&[
                r("ABS(0)", K::Axis, -0.4237),
                r("ABS(16)", K::Hat, 1.0),
                r("KEY(288)", K::Button, 1.0),
            ]),
            "Live: ABS(0) axis -0.42 \u{b7} ABS(16) hat +1 \u{b7} KEY(288) pressed"
        );
        assert!(live_text(&[]).contains("press a button"));
        let info = MappingsInfo {
            path: "/data/gamecontrollerdb.txt".into(),
            file_found: false,
            loaded: Vec::new(),
            notes: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        };
        let lines = mappings_lines(Some(&info));
        assert!(lines[0].0.contains("/data/gamecontrollerdb.txt"));
        assert_eq!(lines.len(), 1 + 3 + 1, "three notes, then a count");
        assert!(lines[1..].iter().all(|(_, warn)| *warn));
        let loaded = MappingsInfo {
            file_found: true,
            loaded: vec![("g".into(), "n".into())],
            notes: Vec::new(),
            ..info
        };
        assert!(
            mappings_lines(Some(&loaded))[0]
                .0
                .contains("1 of yours loaded")
        );
    }

    /// SS-UI: the Player-2 controller choices (all gamepads, one per pad,
    /// keyboard, Switch 2) and their cycling; a configured pad that isn't
    /// connected keeps its row so cycling doesn't lose it.
    #[test]
    fn p2_choices_list_and_cycle() {
        let pads = vec!["Pad A".to_string(), "Pad B".to_string()];
        let all = input::P2Input::Gamepad(None);
        let choices = p2_choices(&pads, &all);
        let labels: Vec<&str> = choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "All gamepads",
                "Pad A",
                "Pad B",
                "Keyboard",
                "Switch 2 (Bluetooth)"
            ]
        );
        // Cycling wraps: All gamepads → Pad A → Pad B → Keyboard → Switch 2
        // → All gamepads.
        let n = choices.len() as i32;
        let step = |sel: usize, d: i32| (sel as i32 + d).rem_euclid(n) as usize;
        let mut sel = p2_select(&choices, &pads, &all);
        assert_eq!(sel, 0);
        for want in ["Pad A", "Pad B", "Keyboard", "Switch 2 (Bluetooth)"] {
            sel = step(sel, 1);
            assert_eq!(choices[sel].label, want);
        }
        assert_eq!(step(sel, 1), 0, "wraps back to All gamepads");
        // A saved substring picks the pad whose full name contains it.
        let saved = input::P2Input::Gamepad(Some("pad b".into()));
        let choices = p2_choices(&pads, &saved);
        assert_eq!(p2_select(&choices, &pads, &saved), 2);
        // A saved pad that isn't connected keeps its entry (after the
        // connected pads), labelled.
        let saved = input::P2Input::Gamepad(Some("Retro".into()));
        let choices = p2_choices(&pads, &saved);
        assert_eq!(choices[3].label, "Retro (not connected)");
        assert_eq!(p2_select(&choices, &pads, &saved), 3);
    }

    /// A pad name contained in another ("Xbox Controller" in "Xbox
    /// Controller (Elite)"): the exact name wins over the substring, so the
    /// row selected is the pad routing gives player 2.
    #[test]
    fn p2_select_prefers_exact_name() {
        let pads = vec![
            "Xbox Controller (Elite)".to_string(),
            "Xbox Controller".to_string(),
        ];
        let saved = input::P2Input::Gamepad(Some("Xbox Controller".into()));
        let choices = p2_choices(&pads, &saved);
        assert_eq!(choices.len(), 5, "connected: no extra row");
        assert_eq!(p2_select(&choices, &pads, &saved), 2);
    }

    /// SS-UI: two connected pads sharing a name list as distinct choices —
    /// the second is `name (2)` with the value `gamepad:name#2`; unique
    /// names are unchanged.
    #[test]
    fn p2_choices_duplicate_pads() {
        let pads = vec!["Xbox Controller".to_string(), "Xbox Controller".to_string()];
        let all = input::P2Input::Gamepad(None);
        let choices = p2_choices(&pads, &all);
        let labels: Vec<&str> = choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "All gamepads",
                "Xbox Controller (1)",
                "Xbox Controller (2)",
                "Keyboard",
                "Switch 2 (Bluetooth)"
            ]
        );
        assert_eq!(choices[2].input.to_config(), "gamepad:Xbox Controller#2");
        // The first is spelled as the capture spells it: the plain name.
        assert_eq!(choices[1].input.to_config(), "gamepad:Xbox Controller");
        assert_eq!(
            choices[1].input,
            input::P2Input::Gamepad(Some(input::pad_value("Xbox Controller", 1)))
        );
        // The saved `#2` value selects the second row and counts as
        // connected (no extra "(not connected)" row is added).
        let saved = input::P2Input::Gamepad(Some("Xbox Controller#2".into()));
        let choices = p2_choices(&pads, &saved);
        assert_eq!(choices.len(), 5, "no extra not-connected row");
        assert_eq!(p2_select(&choices, &pads, &saved), 2);
        // A saved `#1` (older captures) is the first pad, connected.
        let saved = input::P2Input::parse("gamepad:Xbox Controller#1").unwrap();
        let choices = p2_choices(&pads, &saved);
        assert_eq!(choices.len(), 5, "#1 is not 'not connected'");
        assert_eq!(p2_select(&choices, &pads, &saved), 1);
    }

    /// SS-UI: the Split row toggles (live, no restart) and saves;
    /// the Player-2 controller row is disabled while split-screen is off
    /// and cycles (and saves) once it is on. A live routing change is out
    /// of scope here (`set_p2` needs a real boot with split-screen on).
    #[test]
    fn split_rows_stage_cycle_and_save() {
        let mut o = Overlay::new();
        o.page = Page::Split;
        o.split = false;
        let snap = o.staged_settings();
        let pos = |o: &Overlay, r: Row| o.rows().iter().position(|&x| x == r).unwrap();
        // The staged Split value is what saves; nothing yet.
        assert_eq!(
            changed_since(o.staged_settings(), &snap).splitscreen_enabled,
            None
        );
        // Toggle the Split row on (confirm cycles it).
        o.sel = pos(&o, Row::Opt(Opt::Split));
        o.confirm();
        assert!(o.split);
        let d = changed_since(o.staged_settings(), &snap);
        assert_eq!(d.splitscreen_enabled, Some(true));
        assert!(o.pending_restart().is_empty(), "split-screen switches live");
        // While split-screen is off the P2 row does nothing (disabled).
        o.p2_choices = p2_choices(
            &["Pad A".to_string(), "Pad B".to_string()],
            &input::P2Input::Gamepad(None),
        );
        o.p2_sel = 0;
        o.sel = pos(&o, Row::Opt(Opt::P2Input));
        o.confirm();
        o.change(-1, false);
        assert_eq!(o.p2_sel, 0);
        assert_eq!(changed_since(o.staged_settings(), &snap).p2_input, None);
        // Split-screen on: the row cycles and saves its choice.
        o.split = true;
        o.confirm(); // wraps 0 → 1: Pad A
        assert_eq!(o.p2_sel, 1);
        let d = changed_since(o.staged_settings(), &snap);
        assert_eq!(d.p2_input.as_deref(), Some("gamepad:Pad A"));
        // Left stops at the start without wrapping (arrows clamp).
        o.change(-1, false);
        o.change(-1, false);
        assert_eq!(o.p2_sel, 0);
        // The Pilot-collisions row: disabled (and nothing saved) while the
        // staged Split value is off.
        o.split = false;
        o.sel = pos(&o, Row::Opt(Opt::Collisions));
        o.confirm();
        o.change(1, false);
        assert!(!o.collisions);
        assert_eq!(
            changed_since(o.staged_settings(), &snap).splitscreen_collisions,
            None
        );
        // Split-screen on: the row toggles and saves (live: the change
        // applies from the next test start; the setter itself needs a
        // linked game module, out of scope in these tests).
        o.split = true;
        o.confirm();
        assert!(o.collisions);
        assert_eq!(
            changed_since(o.staged_settings(), &snap).splitscreen_collisions,
            Some(true)
        );
        o.confirm();
        assert!(!o.collisions);
        // Back to the snapshot value: nothing to save.
        assert_eq!(
            changed_since(o.staged_settings(), &snap).splitscreen_collisions,
            None
        );
        // The Split-layout row: same greying, then toggles and saves.
        o.split = false;
        o.sel = pos(&o, Row::Opt(Opt::SplitLayout));
        o.confirm();
        assert_eq!(o.split_layout, input::SplitLayout::TopBottom);
        o.split = true;
        o.confirm();
        assert_eq!(o.split_layout, input::SplitLayout::LeftRight);
        assert_eq!(o.row_text(Opt::SplitLayout).1, "Side by side");
        assert_eq!(
            changed_since(o.staged_settings(), &snap).split_layout,
            Some("left_right")
        );
        o.confirm();
        assert_eq!(changed_since(o.staged_settings(), &snap).split_layout, None);
    }

    /// SS-UI: the "Assign player 2" row. It sits directly under the
    /// Player-2 controller row, is disabled while the staged Split value is
    /// off (confirm arms nothing), confirming arms the source capture, any
    /// key but Escape assigns the keyboard, a captured pad keeps its own
    /// row, and a pad capture times out after 5 s.
    #[test]
    fn p2_assign_state_machine() {
        let mut o = Overlay::new();
        o.page = Page::Split;
        let pos = |o: &Overlay, r: Row| o.rows().iter().position(|&x| x == r).unwrap();
        assert_eq!(
            pos(&o, Row::P2Assign),
            pos(&o, Row::Opt(Opt::P2Input)) + 1,
            "directly under the Player-2 controller row"
        );
        // Split-screen off: the row is disabled, confirming arms nothing.
        o.split = false;
        o.sel = pos(&o, Row::P2Assign);
        o.confirm();
        assert!(o.p2_capture.is_none());
        assert!(input::take_captured_source().is_none());
        // Split-screen on: confirm arms the source capture; Escape cancels.
        o.split = true;
        o.confirm();
        assert!(o.p2_capture.is_some());
        o.on_key(KeyCode::Escape, false, true);
        assert!(o.p2_capture.is_none());
        // Arm again: a key (not Escape) assigns the keyboard — the
        // Player-2 controller row shows it and the staged value saves.
        let snap = o.staged_settings();
        o.confirm();
        o.on_key(KeyCode::KeyK, false, true);
        assert!(o.p2_capture.is_none());
        assert_eq!(o.p2_choices[o.p2_sel].input, input::P2Input::Keyboard);
        assert_eq!(
            changed_since(o.staged_settings(), &snap)
                .p2_input
                .as_deref(),
            Some("keyboard")
        );
        // The Assign row confirms the new assignment ("Player 2 now uses:
        // …") for a few seconds, then names the current controller.
        let (_, label) = o
            .p2_assigned
            .as_ref()
            .expect("keyboard assignment recorded")
            .clone();
        assert_eq!(label, "Keyboard");
        assert_eq!(o.p2_assign_text(), "Player 2 now uses: Keyboard");
        o.p2_assigned = Some((Instant::now() - Duration::from_secs(5), label));
        assert_eq!(o.p2_assign_text(), "Assign player 2\u{2026} (Keyboard)");
        // A captured pad whose name no pad matches (it dropped between the
        // press and the apply) keeps its own row, like a saved one would.
        let snap2 = o.staged_settings();
        o.apply_p2(input::P2Input::Gamepad(Some("Pad B".into())));
        assert_eq!(o.p2_choices[o.p2_sel].label, "Pad B (not connected)");
        assert_eq!(
            changed_since(o.staged_settings(), &snap2)
                .p2_input
                .as_deref(),
            Some("gamepad:Pad B")
        );
        // A pad capture times out after 5 s, with the red line.
        o.confirm();
        o.p2_capture = Some(P2Capture {
            started: Instant::now() - CAPTURE_TIMEOUT,
        });
        o.poll_p2_capture();
        assert!(o.p2_capture.is_none());
        assert!(o.capture_error.is_some());
    }

    /// The status lines under the BLE row.
    #[test]
    fn ble_status_lines_say_what_to_do() {
        use crate::ble::Status;
        assert!(ble_status_lines(None, &Status::Off).is_empty());
        let s = ble_status_lines(None, &Status::Searching);
        assert!(s[0].contains("Sync"), "{s:?}");
        assert!(s[1].contains("Don't pair"), "{s:?}");
        assert_eq!(
            ble_status_lines(
                None,
                &Status::Connected(vec!["Joy-Con 2 (L)", "Joy-Con 2 (R)"])
            ),
            vec!["Connected: Joy-Con 2 (L), Joy-Con 2 (R)".to_string()]
        );
        assert!(ble_status_lines(None, &Status::NoAdapter)[0].contains("No Bluetooth"));
        let s = ble_status_lines(Some("PW64_BLE"), &Status::Searching);
        assert!(s[0].contains("PW64_BLE") && s.len() == 3, "{s:?}");
        let s = ble_status_lines(Some("PW64_NO_INPUT"), &Status::Off);
        assert_eq!(s.len(), 1);
        assert!(s[0].contains("PW64_NO_INPUT"));
    }

    /// close() auto-save (D2) touches the process-wide data dir, so the two
    /// tests serialize on this (the first one to run claims it via
    /// `paths::set_data_dir`, which only works before the first
    /// `data_dir()` call).
    static DATA_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn close_with_changes_saves() {
        let _g = DATA_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("pw64-test-save-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        paths::set_data_dir(tmp);
        let file = paths::data_dir().join("pw64.toml");
        let _ = std::fs::remove_file(&file);

        let mut o = Overlay::new();
        o.volume = 350; // anything but the staged value at open
        o.close();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("volume = 0.35"),
            "the changed volume was written: {text}"
        );
    }

    #[test]
    fn close_without_changes_writes_nothing() {
        let _g = DATA_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("pw64-test-quiet-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        paths::set_data_dir(tmp);
        let file = paths::data_dir().join("pw64.toml");
        let before = std::fs::metadata(&file).ok().map(|m| m.modified().unwrap());

        let mut o = Overlay::new();
        // Mimics open(): the snapshot is what the screen shows right now.
        o.snapshot = o.staged_settings();
        o.close();
        let after = std::fs::metadata(&file).ok().map(|m| m.modified().unwrap());
        assert_eq!(
            before, after,
            "no staged change since open: pw64.toml untouched"
        );
    }

    /// The Controls capture state machine: a Bind row confirms into a
    /// capture, Escape cancels, a reserved key is rejected with a red line
    /// and the capture keeps waiting (no global binding state is touched:
    /// the bind itself is covered by `input.rs`).
    #[test]
    fn controls_capture_state_machine() {
        let mut o = Overlay::new();
        o.page = Page::Controls;
        // Confirm on the first keyboard Bind row (A) arms a capture.
        o.sel = 0;
        o.confirm();
        assert!(matches!(
            o.capture,
            Some(Capture {
                kind: Kind::Keyboard,
                slot: 0,
                ..
            })
        ));
        // A reserved key (F11; the settings key never reaches `on_key` in a
        // real run) is rejected with a red line, capture continues.
        o.on_key(KeyCode::F11, false, true);
        assert!(o.capture.is_some());
        assert!(o.capture_error.is_some());
        // Escape cancels.
        o.on_key(KeyCode::Escape, false, true);
        assert!(o.capture.is_none());
        assert!(o.capture_error.is_none());
        // A gamepad capture cancels too (disarming the pad capture).
        o.sel = 0;
        o.capture = Some(Capture {
            kind: Kind::Gamepad,
            slot: 3,
            name: "A",
            started: Instant::now(),
        });
        o.on_key(KeyCode::Escape, false, true);
        assert!(o.capture.is_none());
    }

    /// A timed-out gamepad Bind capture ends with the red line still set:
    /// `end_capture` clears the line, so the timeout message is set after
    /// it (like in `poll_p2_capture`).
    #[test]
    fn gamepad_capture_timeout_keeps_red_line() {
        let mut o = Overlay::new();
        o.page = Page::Controls;
        o.capture = Some(Capture {
            kind: Kind::Gamepad,
            slot: 3,
            name: "A",
            started: Instant::now() - CAPTURE_TIMEOUT,
        });
        o.poll_capture();
        assert!(o.capture.is_none());
        assert!(o.capture_error.is_some());
        assert_eq!(
            o.capture_error.as_deref(),
            Some("No button pressed. Select the row to try again.")
        );
    }

    #[test]
    fn pad_nav_directions() {
        let p = |button, stick_x, stick_y| input::Pad {
            button,
            stick_x,
            stick_y,
        };
        assert_eq!(nav_dir(p(input::CONT_UP, 0, 0)), Some(-1));
        assert_eq!(nav_dir(p(0, 0, -60)), Some(1));
        assert_eq!(nav_dir(p(0, 0, 20)), None);
        assert_eq!(nav_horizontal(p(0, -60, 0)), -1);
        assert_eq!(nav_horizontal(p(input::CONT_RIGHT, 0, 0)), 1);
    }

    /// The Quit row (U3): the first confirm arms, any other row or
    /// navigation disarms, an expired arm re-arms on the next confirm, and
    /// a second confirm inside the 3 s window quits.
    #[test]
    fn quit_row_arms_disarms_and_quits() {
        let mut o = Overlay::new();
        o.page = Page::Main;
        let quit_i = o.rows().iter().position(|&r| r == Row::Quit).unwrap();
        // First confirm: armed, not quitting.
        o.sel = quit_i;
        o.confirm();
        assert!(!o.quit_requested && o.quit_armed.is_some());
        // Any other row's confirm disarms.
        o.sel = 0; // Resume
        o.confirm();
        assert!(o.quit_armed.is_none());
        // Navigation disarms too.
        o.sel = quit_i;
        o.confirm();
        assert!(o.quit_armed.is_some());
        o.move_sel(-1);
        assert!(o.quit_armed.is_none());
        // An arm past its 3 s window expires (checked per overlay frame);
        // the next confirm arms again instead of quitting.
        o.confirm();
        o.quit_armed = Some(Instant::now() - Duration::from_secs(4));
        o.quit_check();
        assert!(o.quit_armed.is_none());
        o.sel = quit_i;
        o.confirm();
        assert!(!o.quit_requested && o.quit_armed.is_some());
        // Second confirm inside the window: quit (the window closes; the
        // overlay object stays, the window takes the flag after close()).
        o.confirm();
        assert!(o.quit_requested);
        assert!(!o.show);
    }

    /// Unlock everything: the first confirm only arms it (nothing edited),
    /// navigation disarms, the second confirm runs the edit; each outcome
    /// that doesn't restart leaves a status line and keeps the overlay open.
    #[test]
    fn unlock_row_arms_then_edits() {
        use crate::unlock::{FileResult, Refused};
        use pw64_platform::headless::EepEdit;
        let _g = DATA_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = Overlay::new();
        o.show = true;
        let i = o.rows().iter().position(|&r| r == Row::UnlockAll).unwrap();
        o.sel = i;
        o.confirm();
        assert!(o.unlock_armed.is_some());
        o.move_sel(1);
        assert!(o.unlock_armed.is_none(), "navigation disarms");
        // An expired arm doesn't unlock: the next confirm re-arms.
        o.sel = i;
        o.unlock_armed = Some(Instant::now() - UNLOCK_ARM);
        o.quit_check();
        assert!(o.unlock_armed.is_none());
        let ok = || Some(Ok(std::process::Command::new("pw64-no-such-exe")));
        // Already unlocked: no restart, a status line.
        o.unlock_armed = Some(Instant::now());
        o.unlock_with(
            || Ok((EepEdit::Unchanged, [FileResult::AlreadyUnlocked; 2])),
            ok(),
        );
        assert_eq!(
            o.unlock_status.as_deref(),
            Some("Everything is already unlocked.")
        );
        assert!(o.unlock_armed.is_none() && !o.restart_requested && o.show);
        // A failed edit: the save wasn't changed.
        o.unlock_with(|| Err("disk full".into()), ok());
        assert!(
            o.unlock_status
                .as_deref()
                .unwrap()
                .contains("wasn't changed")
        );
        // Unknown files: left alone, said so.
        o.unlock_with(
            || {
                Ok((
                    EepEdit::Unchanged,
                    [
                        FileResult::Refused(Refused::BadChecksum),
                        FileResult::AlreadyUnlocked,
                    ],
                ))
            },
            ok(),
        );
        assert!(o.unlock_status.as_deref().unwrap().contains("file 1"));
        // Written but the restart spawn failed: still open, told to restart.
        o.snapshot = o.staged_settings();
        o.unlock_with(
            || {
                Ok((
                    EepEdit::Written {
                        backup: "x.before-unlock".into(),
                    },
                    [FileResult::Unlocked; 2],
                ))
            },
            ok(),
        );
        let s = o.unlock_status.clone().unwrap();
        assert!(s.starts_with("Unlocked, but couldn't restart"), "{s}");
        assert!(!o.restart_requested && o.show);
        assert!(o.restart_error.is_none(), "moved into the unlock status");
        // Android (no restart command): the reopen ask and the Close row,
        // as after an import.
        assert!(!o.reopen_pending);
        o.unlock_with(
            || {
                Ok((
                    EepEdit::Written {
                        backup: "x.before-unlock".into(),
                    },
                    [FileResult::Unlocked; 2],
                ))
            },
            None,
        );
        assert_eq!(
            o.unlock_status.as_deref(),
            Some(format!("Unlocked. {REOPEN}").as_str())
        );
        assert!(o.reopen_pending && !o.restart_requested && o.show);
    }

    /// PC builds restart after a save change; Android/iOS have no restart
    /// command (the player reopens the app).
    #[test]
    fn reload_command_per_platform() {
        assert_eq!(reload_command().is_some(), !MOBILE);
    }

    /// The restore row: first confirm arms, navigation disarms, and each
    /// outcome that doesn't restart leaves a status line.
    #[test]
    fn restore_row_arms_then_restores() {
        use pw64_platform::headless::EepEdit;
        let _g = DATA_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = Overlay::new();
        o.show = true;
        o.restore_available = true;
        let i = o
            .rows()
            .iter()
            .position(|&r| r == Row::RestoreUnlock)
            .unwrap();
        o.sel = i;
        o.confirm();
        assert!(o.restore_armed.is_some() && o.restore_status.is_none());
        o.move_sel(-1);
        assert!(o.restore_armed.is_none(), "navigation disarms");
        let ok = || Some(Ok(std::process::Command::new("pw64-no-such-exe")));
        o.restore_with(|| Err("the backup is 512 bytes".into()), ok());
        assert!(
            o.restore_status
                .as_deref()
                .unwrap()
                .contains("wasn't changed")
        );
        o.restore_with(|| Ok(EepEdit::Unchanged), ok());
        assert!(o.restore_status.as_deref().unwrap().contains("already"));
        o.snapshot = o.staged_settings();
        o.restore_with(
            || {
                Ok(EepEdit::Written {
                    backup: "x.before-restore".into(),
                })
            },
            ok(),
        );
        let s = o.restore_status.clone().unwrap();
        assert!(s.starts_with("Restored, but couldn't restart"), "{s}");
        assert!(!o.restart_requested && o.show);
        o.restore_with(
            || {
                Ok(EepEdit::Written {
                    backup: "x.before-restore".into(),
                })
            },
            None,
        );
        assert_eq!(
            o.restore_status.as_deref(),
            Some(format!("Restored. {REOPEN}").as_str())
        );
        assert!(o.reopen_pending && o.rows().contains(&Row::CloseApp) == MOBILE);
    }

    /// Every row of every page has a help line (U5). A restart-only change
    /// is staged so the conditional "Restart now" row (U16) is covered too.
    #[test]
    fn every_row_has_help() {
        let mut o = Overlay::new();
        o.msaa = 4;
        o.restore_available = true;
        for page in [
            Page::Main,
            Page::Graphics,
            Page::Controls,
            Page::Split,
            Page::PadSetup,
        ] {
            o.page = page;
            for row in o.rows() {
                assert!(!help(row).is_empty(), "{row:?} on {page:?} has no help");
            }
        }
    }

    /// The player-facing wording (U5): no jargon labels or values left.
    #[test]
    fn row_wording_is_player_facing() {
        let mut o = Overlay::new();
        o.page = Page::Graphics;
        let (name, value, _) = o.row_text(Opt::Msaa);
        assert_eq!((name, value.as_str()), ("Anti-aliasing", "Off"));
        let (name, value, _) = o.row_text(Opt::Filter);
        assert_eq!((name, value.as_str()), ("Scaling filter", "Smooth"));
        let (name, value, _) = o.row_text(Opt::Widescreen);
        assert_eq!((name, value.as_str()), ("Widescreen", "Off (4:3)"));
        let (name, value, _) = o.row_text(Opt::DisplayMode);
        assert_eq!((name, value.as_str()), ("Display mode", "Window"));
        let (name, value, _) = o.row_text(Opt::Resolution);
        assert_eq!(
            (name, value.as_str()),
            ("Resolution", "Only for exclusive fullscreen")
        );
        // The restart banner names the row the way the row does.
        o.msaa = 4;
        assert_eq!(o.pending_restart(), vec!["Anti-aliasing"]);
        // Frame rate names the tracked rate (unknown monitor: no Hz).
        let (name, value, _) = o.row_text(Opt::Fps);
        assert_eq!((name, value.as_str()), ("Frame rate", "Match display"));
    }

    /// The U16 restart command construction: this exe plus the original
    /// command-line arguments with `argv[0]` dropped (never spawned here:
    /// that would start a second copy of the process).
    #[test]
    fn restart_command_runs_this_exe_with_the_original_args() {
        let cmd = restart_command().unwrap();
        assert_eq!(cmd.get_program(), std::env::current_exe().unwrap());
        let args: Vec<_> = cmd.get_args().collect();
        let expected: Vec<_> = std::env::args_os().skip(1).collect();
        assert_eq!(args, expected);
    }

    /// A failed "Restart now" (U16): the banner text stays and the status
    /// line names the error; nothing is queued for the window, the overlay
    /// stays open.
    #[test]
    fn restart_now_failure_keeps_the_banner() {
        let _g = DATA_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = Overlay::new();
        o.page = Page::Graphics;
        o.msaa = 4;
        o.snapshot = o.staged_settings(); // nothing to write either way
        o.show = true; // the overlay is open while the row runs
        // A command that can't run: spawn fails, nothing real starts.
        let bad = Ok(std::process::Command::new("pw64-no-such-exe"));
        o.restart_with(bad);
        assert!(
            o.restart_error
                .as_deref()
                .is_some_and(|e| e.starts_with("Couldn't restart: "))
        );
        assert!(!o.restart_requested);
        assert!(o.show, "a failed restart keeps the overlay open");
        // The banner still lists the pending change (its text stays).
        assert_eq!(o.pending_restart(), vec!["Anti-aliasing"]);
    }

    /// S7: restart-only rows stage what this session saved (restart still
    /// pending), else the running values.
    #[test]
    fn restart_rows_stage_the_saved_values() {
        let mut o = Overlay::new();
        o.stage_restart_rows();
        assert_eq!(o.msaa, o.running.msaa);
        assert_eq!(
            choice_aspect(&o.widescreen[o.widescreen_sel]),
            o.running.widescreen
        );
        assert_eq!(o.fill_screen, o.running.fill_screen);
        o.saved_restart = Some(Running {
            msaa: 8,
            widescreen: Some(21.0 / 9.0),
            fill_screen: true,
            texture_pack: Some("hd".into()),
            infinite_lod: false,
            infinite_view_distance: false,
        });
        o.stage_restart_rows();
        assert_eq!(o.msaa, 8);
        assert_eq!(o.widescreen[o.widescreen_sel].as_deref(), Some("21:9"));
        assert!(o.fill_screen);
        assert!(!o.widescreen_follow);
        // The saved pack keeps its row even when the folder is gone
        // (`pack_choices` appends it), Off stays row 0.
        assert_eq!(o.pack_choices[o.texture_pack_sel].as_deref(), Some("hd"));
        o.saved_restart = Some(Running {
            msaa: 8,
            widescreen: Some(21.0 / 9.0),
            fill_screen: true,
            texture_pack: None,
            infinite_lod: false,
            infinite_view_distance: false,
        });
        o.stage_restart_rows();
        assert_eq!(o.texture_pack_sel, 0);
    }

    /// The texture-pack row: Off first, cycles wrap, a staged change is
    /// restart-pending, and Reset stages Off.
    #[test]
    fn texture_pack_row_cycles_and_resets() {
        let mut o = Overlay::new();
        // Nothing configured: Off, row 0 (the folder's packs may follow).
        assert_eq!(o.pack_choices[0], None);
        assert_eq!(o.texture_pack_sel, 0);
        // Off first, then the pack folders; a configured-but-missing pack
        // keeps its own row (appended).
        let (choices, sel) = pack_choices(&Some("hd".into()));
        assert_eq!(choices, vec![None, Some("hd".into())]);
        assert_eq!(sel, 1);
        // Cycling wraps in both directions (select the row first: change
        // steps the selected row).
        o.page = Page::Graphics;
        o.sel = o
            .rows()
            .iter()
            .position(|r| *r == Row::Opt(Opt::TexturePack))
            .unwrap();
        o.pack_choices = vec![None, Some("a".into()), Some("b".into())];
        // Re-derive the row index before every change: a staged value that
        // differs from the running one shows the restart banner, whose row
        // shifts the page.
        let sel_row = |o: &Overlay| {
            o.rows()
                .iter()
                .position(|r| *r == Row::Opt(Opt::TexturePack))
                .unwrap()
        };
        o.texture_pack_sel = 2;
        o.sel = sel_row(&o);
        o.change(1, false);
        assert_eq!(o.texture_pack_sel, 0);
        o.sel = sel_row(&o);
        o.change(-1, false);
        assert_eq!(o.texture_pack_sel, 2);
        // A staged change is restart-pending (the banner names it).
        o.sel = sel_row(&o);
        o.change(1, false); // back to Off (still nothing pending)
        o.sel = sel_row(&o);
        o.change(1, false); // "a" differs from the running Off
        assert_eq!(o.pending_restart(), vec!["Texture pack"]);
        // Reset stages Off again.
        o.reset_graphics();
        assert_eq!(o.texture_pack_sel, 0);
        assert_eq!(o.staged_settings().texture_pack, Some(None));
    }

    /// The auto-save writes `[graphics] texture_pack` only when the staged
    /// pack changed (Off stages `Some(None)`, so the key is removed).
    #[test]
    fn auto_save_writes_and_removes_texture_pack() {
        let snap = config::SavedSettings {
            texture_pack: Some(Some("hd".into())),
            ..Default::default()
        };
        // Unchanged pack → nothing written (not pinned).
        let d = changed_since(snap.clone(), &snap);
        assert_eq!(d.texture_pack, None);
        // A different pack → written.
        let d = changed_since(
            config::SavedSettings {
                texture_pack: Some(Some("red".into())),
                ..snap.clone()
            },
            &snap,
        );
        assert_eq!(d.texture_pack, Some(Some("red".into())));
        // Off → the key is removed.
        let d = changed_since(
            config::SavedSettings {
                texture_pack: Some(None),
                ..snap.clone()
            },
            &snap,
        );
        assert_eq!(d.texture_pack, Some(None));
    }

    /// S8: Reset stages the monitor-default widescreen and saves it by
    /// removing the key ("" in `SavedSettings`); an explicit choice after
    /// that saves a value again.
    #[test]
    fn reset_widescreen_follows_the_monitor() {
        let mut o = Overlay::new();
        o.reset_graphics();
        assert!(o.widescreen_follow);
        assert_eq!(
            choice_aspect(&o.widescreen[o.widescreen_sel]),
            opts::widescreen_default()
        );
        assert_eq!(o.staged_settings().widescreen.as_deref(), Some(""));
        o.widescreen_follow = false;
        assert_ne!(o.staged_settings().widescreen.as_deref(), Some(""));
    }

    #[test]
    fn select_aspect_finds_or_appends() {
        let (mut l, _) = widescreen_choices(None);
        assert_eq!(select_aspect(&mut l, Some(21.0 / 9.0)), 2);
        assert_eq!(select_aspect(&mut l, None), 0);
        let n = l.len();
        assert_eq!(select_aspect(&mut l, Some(1.6)), n);
        assert_eq!(choice_aspect(&l[n]), Some(1.6));
    }
}
