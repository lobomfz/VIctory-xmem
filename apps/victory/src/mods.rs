//! Mods: every DLL in the mods folder is loaded once the title's image is
//! mapped, before any title code runs. The folder is `VICTORY_MODS_DIR`, else
//! `mods` beside victory.exe; `VICTORY_MODS=0` loads none.
//!
//! This is what lets Xbox Game Trainer's `victory_cheats.dll` (the F8 cheats,
//! by edupode: https://github.com/edupode/Xbox-game-trainer) run here: loaded
//! without an engine table, it finds the title's image itself, takes the F8
//! key and draws its menu in a window of its own. A mod is someone's code run
//! inside the game: only DLLs the player put in that folder are loaded, and
//! each is named in the output.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
}

/// The folder mods are loaded from.
fn folder() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("VICTORY_MODS_DIR") {
        return Some(PathBuf::from(dir));
    }
    Some(std::env::current_exe().ok()?.parent()?.join("mods"))
}

/// Loads every DLL of the mods folder (in name order); how many loaded.
pub fn load() -> usize {
    if std::env::var_os("VICTORY_MODS").is_some_and(|v| v == "0") {
        return 0;
    }
    let Some(dir) = folder() else { return 0 };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut dlls: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")))
        .collect();
    dlls.sort();
    let mut loaded = 0;
    for path in dlls {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: a NUL-terminated path; a DLL the player put in the mods folder.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            println!("mod            {} could not be loaded: {}", path.display(), std::io::Error::last_os_error());
            tracing::warn!(path = %path.display(), error = %std::io::Error::last_os_error(), "mod: could not be loaded");
            continue;
        }
        loaded += 1;
        println!("mod            {}", path.display());
        tracing::warn!(path = %path.display(), "mod: loaded");
    }
    loaded
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_folder_loads_nothing() {
        // SAFETY: tests of this crate do not read this variable elsewhere.
        unsafe { std::env::set_var("VICTORY_MODS_DIR", r"C:\no\such\folder\for\mods") };
        assert_eq!(super::load(), 0);
        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORY_MODS", "0") };
        assert_eq!(super::load(), 0);
    }
}
