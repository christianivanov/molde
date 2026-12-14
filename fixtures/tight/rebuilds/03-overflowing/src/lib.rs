pub fn add(a: u8, b: u8) -> Option<u8> {
    match a.overflowing_add(b) {
        (sum, false) => Some(sum),
        (_, true) => None,
    }
}
