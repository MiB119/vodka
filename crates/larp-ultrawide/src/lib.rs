//! Ultrawide and any-resolution support, built into VODKA.
//!
//! This is VI-Ultrawide v0.1.9 by outcome (<https://github.com/outcome/VI-Ultrawide>,
//! commit 2368fc4), vendored as a library
//! with local changes for the options directory, image selection, VODKA's
//! Resolution option and memory budgets, and outcome's pause map fix (b97f616).
//! Its `dxgi.dll` proxy, Wine check and test pad are left out.
//!
//! [`start`] reads (or creates) `uw-options.ini` in the given folder and
//! starts the in-memory patcher, which waits for the title image to be mapped.
#![allow(unsafe_code, clippy::all)]
mod options;
mod patches;
mod sys;
mod tiles;
mod window;

use std::path::PathBuf;

use sys::{SetEnvironmentVariableW, wide};

fn set_env(k: &str, v: &str) {
    unsafe { SetEnvironmentVariableW(wide(k).as_ptr(), wide(v).as_ptr()) };
}

/// What [`start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The resolution the title is patched for, when one is set (res_x/res_y or auto_res).
    pub res: Option<(u32, u32)>,
    /// UI target including hud_scale and the pause map adjustment.
    pub ui: Option<(u32, u32)>,
    /// VODKA owns the heap, alias pool and back-buffer sizes.
    pub hosted: bool,
    /// True when any memory patch was asked for (and the patcher thread started).
    pub patching: bool,
    /// The options file.
    pub ini: PathBuf,
}

fn resolve_options(custom: Option<(u32, u32)>, ini: impl FnOnce() -> options::Options) -> options::Options {
    if let Some(res) = custom {
        return options::Options { res: Some(res), hosted: true, ..Default::default() };
    }
    let o = ini();
    options::Options { hosted: patches::host_covers(&o), ..o }
}

/// Reads `uw-options.ini` in `dir` (created there on first start) and starts
/// the patcher and the borderless watcher it asks for. `game_dir` is the
/// title's folder, for the version check (its `MicrosoftGame.Config`).
/// Call once, before the title is mapped.
pub fn start(dir: PathBuf, game_dir: Option<PathBuf>) -> Started {
    start_at(dir, game_dir, None)
}

/// [`start`] uses VODKA's pools where they cover the ini settings. With
/// an explicit `custom` size, always use VODKA's pools and apply only
/// the resolution, aspect and UI patches at that size, for VODKA's own
/// Resolution option asking for a size the title does not list (3440x1440 or 16:10).
/// `uw-options.ini` is then neither read nor made, and the back-buffer
/// block, the render-target heaps and the page pool are left to VODKA
/// ([`options::Options::hosted`]).
pub fn start_at(dir: PathBuf, game_dir: Option<PathBuf>, custom: Option<(u32, u32)>) -> Started {
    let _ = std::fs::create_dir_all(&dir);
    let _ = sys::DIR.set(dir.clone());
    if let Some(game) = game_dir
        && std::env::var_os("VICTORY_GAME_DIR").is_none()
    {
        set_env("VICTORY_GAME_DIR", &game.to_string_lossy());
    }
    patches::restore_exe();
    let o = resolve_options(custom, options::options);
    let ui = patches::ui_size(&o);
    if o.disable_upscaling != options::DisableUpscaling::Off {
        set_env("VICTORY_RENDER_SCALE", "1");
    }
    let patching = patches::wanted(&o) && {
        let o2 = o.clone();
        std::thread::Builder::new()
            .name("ultrawide-patcher".into())
            .spawn(move || patches::memory_patcher(o2))
            .is_ok()
    };
    if o.borderless != options::Borderless::Off {
        let (mode, res) = (o.borderless, o.res);
        std::thread::Builder::new()
            .name("ultrawide-window".into())
            .spawn(move || window::borderless_watcher(mode, res))
            .ok();
    }
    Started { res: o.res, ui, hosted: o.hosted, patching, ini: dir.join("uw-options.ini") }
}

/// VODKA: whether the patches [`start_at`] asked for are in the game, for
/// sizing memory from them: true once every patch of its list is written
/// (waiting while they are being written); otherwise false, and the
/// patcher then writes none for the rest of the run (no late patch to a
/// size the host has already gone without). Call once the game image is
/// loaded, before what depends on the answer.
pub fn settle() -> bool {
    patches::GATE.settle()
}

/// The size the UI is laid out at for a `res` output with the default
/// `hud_scale`, including the pause map adjustment, which the Series S
/// UI plane's target is sized to:
/// VODKA's back-buffer budget for a [`start_at`] `hosted` run makes room for it.
pub fn ui_size(res: (u32, u32)) -> (u32, u32) {
    let o = options::Options {
        res: Some(res),
        ..Default::default()
    };
    patches::ui_size(&o).unwrap_or(res)
}

/// The pause map switch `LARP_UW_MAP` as text: `plane` is on; unset, empty,
/// `0` and `off` are off. None for anything else.
fn parse_map_switch(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" => Some(false),
        "plane" => Some(true),
        _ => None,
    }
}

/// Whether this run has `LARP_UW_MAP=plane`, read once (off by default).
///
/// Below 4K VODKA turns the title's UI plane on at 3840x2160 and detours its
/// settings apply, which the pause map stubs read as a fork that forces a
/// 3840x2160 UI: they size the map's two overlay movies (blips, player,
/// route) and its camera window 3840x2160, although the UI is laid out at
/// [`ui_size`] (5160x2160 for 3440x1440), so the markers are drawn stretched.
/// With the switch the title is asked for a UI plane of the UI size
/// ([`map_plane`]) and the stubs keep the overlays, camera and cursor in it.
/// It generalises skuza-oss/vodka PR #1794 by DavidAlexIlie (2560x1080 with
/// a 5120x2160 UI) to whatever the UI size is.
pub fn map_keeps_ui_size() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let text = std::env::var("LARP_UW_MAP").unwrap_or_default();
        parse_map_switch(&text).unwrap_or_else(|| {
            eprintln!(
                "uw: LARP_UW_MAP is off or plane, not {:?}; off",
                text.trim()
            );
            false
        })
    })
}

/// Whether to ask the title for a UI plane of `ui` (the size the UI is laid
/// out at) in place of 3840x2160, for `LARP_UW_MAP=plane`.
pub fn map_plane(ui: (u32, u32)) -> bool {
    wants_map_plane(map_keeps_ui_size(), ui)
}

/// The title's planes are 2D textures: nothing past 16384.
fn wants_map_plane(on: bool, (w, h): (u32, u32)) -> bool {
    on && (1..=16384).contains(&w) && (1..=16384).contains(&h)
}

#[cfg(test)]
mod tests {
    use super::{options, patches, resolve_options};

    #[test]
    fn map_switch_values() {
        use super::{parse_map_switch, wants_map_plane};
        assert_eq!(parse_map_switch(""), Some(false));
        assert_eq!(parse_map_switch(" OFF "), Some(false));
        assert_eq!(parse_map_switch("0"), Some(false));
        assert_eq!(parse_map_switch("Plane\n"), Some(true));
        assert_eq!(parse_map_switch("1"), None);
        assert_eq!(parse_map_switch("viewport"), None);
        assert_eq!(super::ui_size((3440, 1440)), (5160, 2160));
        assert!(wants_map_plane(true, (5160, 2160)));
        assert!(!wants_map_plane(false, (5160, 2160)));
        assert!(!wants_map_plane(true, (0, 2160)));
        assert!(!wants_map_plane(true, (20000, 2160)));
    }

    #[test]
    fn toggle_path_is_hosted_while_preserving_ini_options() {
        let ini_opts = options::Options {
            res: Some((3440, 1440)),
            fov: Some(1.15),
            hud_scale: Some(0.8),
            loading_fill: true,
            hosted: false,
            ..Default::default()
        };
        let resolved = resolve_options(None, || ini_opts);
        assert!(resolved.hosted);
        assert_eq!(resolved.res, Some((3440, 1440)));
        assert_eq!(resolved.fov, Some(1.15));
        assert_eq!(resolved.hud_scale, Some(0.8));
        assert!(resolved.loading_fill);
        assert_eq!(patches::ui_size(&resolved), Some((6450, 2700)));
    }

    #[test]
    fn oversized_ui_keeps_the_mods_pools_and_scale() {
        let resolved = resolve_options(None, || options::Options {
            res: Some((5120, 2160)),
            hud_scale: Some(0.8),
            ..Default::default()
        });
        assert!(!resolved.hosted);
        assert_eq!(patches::ui_size(&resolved), Some((6400, 2700)));
    }

    #[test]
    fn explicit_hosted_size_ignores_ini_options() {
        let mut called = false;
        let resolved = resolve_options(Some((2560, 1600)), || {
            called = true;
            options::Options { res: Some((3440, 1440)), ..Default::default() }
        });
        assert!(!called);
        assert!(resolved.hosted);
        assert_eq!(resolved.res, Some((2560, 1600)));
        assert_eq!(resolved.hud_scale, None);
        assert_eq!(patches::ui_size(&resolved), Some((3840, 2400)));
    }
}
