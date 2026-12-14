//! Keys that several windows read the same way.
//!
//! The platform layers name number-row and letter keys by the key itself with Shift kept
//! (third_party/README.md); symbol keys come as the symbol they type, Shift cleared.

/// Zoom in: "+" or "=" on the main keys, "add" on the keypad (Linux names it so).
pub fn zoom_in(key: &str) -> bool {
    matches!(key, "+" | "=" | "add")
}

/// Zoom out: "-" (or "_", Shift with it) on the main keys, "subtract" on the keypad.
pub fn zoom_out(key: &str) -> bool {
    matches!(key, "-" | "_" | "subtract")
}

#[cfg(test)]
mod tests {
    #[test]
    fn keypad_keys_zoom_too() {
        assert!(["+", "=", "add"].into_iter().all(super::zoom_in));
        assert!(["-", "_", "subtract"].into_iter().all(super::zoom_out));
        assert!(!super::zoom_in("-") && !super::zoom_out("+"));
    }
}
