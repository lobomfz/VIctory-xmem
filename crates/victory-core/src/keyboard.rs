//! Which key a binding means on the keyboard the player has.
//!
//! Every binding in the game — the native keys file, the stand-in gamepad's
//! table, the static PC layout, the on-screen keycaps — names a key by its
//! *place* on a US keyboard: `W` is the key at the `W` place, not the key
//! labelled `W`. The key at each place is the one the layout the system
//! reports puts there (`MapVirtualKeyW`), so the bindings follow whatever
//! keyboard the player uses: on an AZERTY keyboard `ZQSD` drives the left
//! stick (the `W` place is the key labelled `Z`), on a QWERTZ one `Y` and `Z`
//! exchange, and on a US keyboard nothing moves.
//!
//! `VICTORY_KEYBOARD_LAYOUT=us` keeps the keys labelled as on a US keyboard
//! (the bindings driven by the key's label, not its place).

/// The place each key has on a US keyboard: its virtual key and its scan
/// code. Only the main block is listed — the keys whose place moves between
/// layouts (letters, digits and the signs). The function keys, the arrows and
/// the keypad sit at the same place on every layout and are left out.
const US_PLACES: [(u8, u8); 47] = [
    // The digits and the two signs above them.
    (0x31, 0x02),
    (0x32, 0x03),
    (0x33, 0x04),
    (0x34, 0x05),
    (0x35, 0x06),
    (0x36, 0x07),
    (0x37, 0x08),
    (0x38, 0x09),
    (0x39, 0x0A),
    (0x30, 0x0B),
    (0xBD, 0x0C),
    (0xBB, 0x0D),
    // The top row of letters and the brackets.
    (0x51, 0x10),
    (0x57, 0x11),
    (0x45, 0x12),
    (0x52, 0x13),
    (0x54, 0x14),
    (0x59, 0x15),
    (0x55, 0x16),
    (0x49, 0x17),
    (0x4F, 0x18),
    (0x50, 0x19),
    (0xDB, 0x1A),
    (0xDD, 0x1B),
    // The home row and its signs.
    (0x41, 0x1E),
    (0x53, 0x1F),
    (0x44, 0x20),
    (0x46, 0x21),
    (0x47, 0x22),
    (0x48, 0x23),
    (0x4A, 0x24),
    (0x4B, 0x25),
    (0x4C, 0x26),
    (0xBA, 0x27),
    (0xDE, 0x28),
    (0xC0, 0x29),
    (0xDC, 0x2B),
    // The bottom row and its signs.
    (0x5A, 0x2C),
    (0x58, 0x2D),
    (0x43, 0x2E),
    (0x56, 0x2F),
    (0x42, 0x30),
    (0x4E, 0x31),
    (0x4D, 0x32),
    (0xBC, 0x33),
    (0xBE, 0x34),
    (0xBF, 0x35),
];

/// The scan code of each virtual key on a US keyboard (0: not one of the
/// places that move between layouts).
const US_SCAN: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < US_PLACES.len() {
        let (vk, scan) = US_PLACES[i];
        table[vk as usize] = scan;
        i += 1;
    }
    table
};

/// The virtual key at each scan code of a US keyboard (0: no key there).
const US_KEY: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < US_PLACES.len() {
        let (vk, scan) = US_PLACES[i];
        table[scan as usize] = vk;
        i += 1;
    }
    table
};

/// The scan code of the place `vk` has on a US keyboard (0: not one that
/// moves between layouts).
#[must_use]
pub const fn us_scan(vk: u8) -> u8 {
    US_SCAN[vk as usize]
}

/// The virtual key at the place `scan` has on a US keyboard (0: no key).
#[must_use]
pub const fn us_key(scan: u8) -> u8 {
    US_KEY[scan as usize]
}

/// A keyboard layout: which virtual key sits at each scan code, and which
/// scan code each virtual key is. Only the main block is kept; the extended
/// keys and the keypad keep their place on every layout.
#[derive(Clone, Copy)]
pub struct Layout {
    scan_to_vk: [u8; 256],
    vk_to_scan: [u8; 256],
}

impl Layout {
    /// A layout from its two tables.
    #[must_use]
    pub const fn new(scan_to_vk: [u8; 256], vk_to_scan: [u8; 256]) -> Self {
        Self {
            scan_to_vk,
            vk_to_scan,
        }
    }

    /// The virtual key of the key at the place `vk` has on a US keyboard: the
    /// key that drives the binding `vk`.
    #[must_use]
    pub fn to_layout(&self, vk: u8) -> u8 {
        let scan = us_scan(vk);
        if scan == 0 {
            return vk;
        }
        let found = self.scan_to_vk[scan as usize];
        if found == 0 { vk } else { found }
    }

    /// The virtual key that drives the binding `vk` (a US key) on this
    /// layout: the key at the same place.
    #[must_use]
    pub fn to_position(&self, vk: u8) -> u8 {
        let scan = self.vk_to_scan[vk as usize];
        if scan == 0 {
            return vk;
        }
        let found = us_key(scan);
        if found == 0 { vk } else { found }
    }
}

/// Whether the bindings follow the place of the keys
/// (`VICTORY_KEYBOARD_LAYOUT`). `us` keeps the keys labelled as on a US
/// keyboard; anything else follows the keyboard the system reports.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("VICTORY_KEYBOARD_LAYOUT")
            .map(|v| v.trim().to_ascii_lowercase())
            .unwrap_or_default();
        match value.as_str() {
            "" | "auto" | "1" | "on" | "true" => true,
            "us" | "qwerty" | "0" | "off" | "false" => false,
            other => {
                tracing::warn!(
                    value = other,
                    "VICTORY_KEYBOARD_LAYOUT expects auto or us; following the keyboard"
                );
                true
            }
        }
    })
}

/// The layout the system reports, built once from its scan-code mapping.
#[cfg(windows)]
fn system_layout() -> Layout {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};

    let mut scan_to_vk = [0u8; 256];
    let mut vk_to_scan = [0u8; 256];
    for vk in 0x08u32..=0xFE {
        // SAFETY: plain query.
        let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
        // Only the main block moves between layouts; the extended keys and
        // the keypad keep their place and are left out.
        if scan == 0 || scan > 0x39 {
            continue;
        }
        let slot = scan as usize;
        if scan_to_vk[slot] == 0 {
            scan_to_vk[slot] = vk as u8;
        }
        if vk_to_scan[vk as usize] == 0 {
            vk_to_scan[vk as usize] = scan as u8;
        }
    }
    Layout::new(scan_to_vk, vk_to_scan)
}

/// The layout the system reports, built once.
#[cfg(windows)]
fn layout() -> &'static Layout {
    static LAYOUT: std::sync::OnceLock<Layout> = std::sync::OnceLock::new();
    LAYOUT.get_or_init(system_layout)
}

/// The virtual key of the key at the place `vk` has on a US keyboard, on the
/// layout the system reports.
#[cfg(windows)]
#[must_use]
pub fn to_layout(vk: u8) -> u8 {
    if !enabled() {
        return vk;
    }
    layout().to_layout(vk)
}

/// The virtual key that drives the binding `vk` (a US key) on the layout the
/// system reports: the key at the same place.
#[cfg(windows)]
#[must_use]
pub fn to_position(vk: u8) -> u8 {
    if !enabled() {
        return vk;
    }
    layout().to_position(vk)
}

/// Whether the key at the place `vk` has on a US keyboard is held down.
#[cfg(windows)]
#[must_use]
pub fn held(vk: u8) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // SAFETY: plain Windows key-state query.
    unsafe { GetAsyncKeyState(i32::from(to_layout(vk))) < 0 }
}

/// No layout to follow off Windows: the bindings are the keys themselves.
#[cfg(not(windows))]
#[must_use]
pub fn to_layout(vk: u8) -> u8 {
    vk
}

/// No layout to follow off Windows: the bindings are the keys themselves.
#[cfg(not(windows))]
#[must_use]
pub fn to_position(vk: u8) -> u8 {
    vk
}

/// No keyboard to read off Windows.
#[cfg(not(windows))]
#[must_use]
pub fn held(_vk: u8) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layout from its (virtual key, scan code) places.
    fn layout_from(places: &[(u8, u8)]) -> Layout {
        let mut scan_to_vk = [0u8; 256];
        let mut vk_to_scan = [0u8; 256];
        for &(vk, scan) in places {
            scan_to_vk[scan as usize] = vk;
            vk_to_scan[vk as usize] = scan;
        }
        Layout::new(scan_to_vk, vk_to_scan)
    }

    /// The AZERTY layout's places, as measured from Wine on an AZERTY
    /// keyboard: `A` and `Z` take the places of `Q` and `W`, and the rest of
    /// the letters keep theirs.
    fn azerty() -> Layout {
        layout_from(&[
            (0x41, 0x10),
            (0x5A, 0x11),
            (0x45, 0x12),
            (0x52, 0x13),
            (0x54, 0x14),
            (0x59, 0x15),
            (0x55, 0x16),
            (0x49, 0x17),
            (0x4F, 0x18),
            (0x50, 0x19),
            (0x51, 0x1E),
            (0x53, 0x1F),
            (0x44, 0x20),
            (0x46, 0x21),
            (0x47, 0x22),
            (0x48, 0x23),
            (0x4A, 0x24),
            (0x4B, 0x25),
            (0x4C, 0x26),
            (0x4D, 0x27),
            (0x57, 0x2C),
            (0x58, 0x2D),
            (0x43, 0x2E),
            (0x56, 0x2F),
            (0x42, 0x30),
            (0x4E, 0x31),
        ])
    }

    /// The QWERTZ (German) layout's places: `Y` and `Z` exchange the top and
    /// bottom rows, and the rest of the letters keep theirs.
    fn qwertz() -> Layout {
        layout_from(&[
            (0x51, 0x10),
            (0x57, 0x11),
            (0x45, 0x12),
            (0x52, 0x13),
            (0x54, 0x14),
            (0x5A, 0x15),
            (0x55, 0x16),
            (0x49, 0x17),
            (0x4F, 0x18),
            (0x50, 0x19),
            (0x41, 0x1E),
            (0x53, 0x1F),
            (0x44, 0x20),
            (0x46, 0x21),
            (0x47, 0x22),
            (0x48, 0x23),
            (0x4A, 0x24),
            (0x4B, 0x25),
            (0x4C, 0x26),
            (0x59, 0x2C),
            (0x58, 0x2D),
            (0x43, 0x2E),
            (0x56, 0x2F),
            (0x42, 0x30),
            (0x4E, 0x31),
            (0x4D, 0x32),
        ])
    }

    #[test]
    fn the_us_places_round_trip() {
        for &(vk, scan) in &US_PLACES {
            assert_eq!(us_scan(vk), scan, "{vk:#04x}");
            assert_eq!(us_key(scan), vk, "{scan:#04x}");
        }
    }

    #[test]
    fn on_azerty_the_bindings_follow_the_places() {
        let layout = azerty();
        // ZQSD drives the left stick: the binding W is the key at the W
        // place, which on AZERTY is the key labelled Z.
        assert_eq!(layout.to_layout(b'W'), b'Z');
        assert_eq!(layout.to_layout(b'A'), b'Q');
        assert_eq!(layout.to_layout(b'Z'), b'W');
        assert_eq!(layout.to_layout(b'Q'), b'A');
        // The other letters keep their place.
        assert_eq!(layout.to_layout(b'S'), b'S');
        assert_eq!(layout.to_layout(b'D'), b'D');
        // And back: the key labelled Z drives the binding W.
        assert_eq!(layout.to_position(b'Z'), b'W');
        assert_eq!(layout.to_position(b'Q'), b'A');
        assert_eq!(layout.to_position(b'W'), b'Z');
        assert_eq!(layout.to_position(b'A'), b'Q');
        assert_eq!(layout.to_position(b'S'), b'S');
    }

    #[test]
    fn on_qwertz_the_bindings_follow_the_places_too() {
        let layout = qwertz();
        // WASD is unaffected: W, A, S and D keep their places.
        assert_eq!(layout.to_layout(b'W'), b'W');
        assert_eq!(layout.to_layout(b'A'), b'A');
        assert_eq!(layout.to_layout(b'S'), b'S');
        assert_eq!(layout.to_layout(b'D'), b'D');
        // Y and Z exchange: the binding Y is the key labelled Z, and Z the
        // key labelled Y.
        assert_eq!(layout.to_layout(b'Y'), b'Z');
        assert_eq!(layout.to_layout(b'Z'), b'Y');
        // And back: the key labelled Z (top row) drives the binding Y.
        assert_eq!(layout.to_position(b'Z'), b'Y');
        assert_eq!(layout.to_position(b'Y'), b'Z');
        assert_eq!(layout.to_position(b'W'), b'W');
    }

    #[test]
    fn a_key_with_no_place_is_left_alone() {
        let layout = azerty();
        // The arrows and the keypad keep their place on every layout.
        assert_eq!(layout.to_layout(0x25), 0x25);
        assert_eq!(layout.to_position(0x25), 0x25);
        // A virtual key with no US place (a mouse button) is left alone.
        assert_eq!(layout.to_layout(0x01), 0x01);
        assert_eq!(layout.to_position(0x01), 0x01);
    }
}
