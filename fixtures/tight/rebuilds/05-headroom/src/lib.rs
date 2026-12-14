pub fn add(a: u8, b: u8) -> Option<u8> {
    if b <= u8::MAX - a {
        Some(a + b)
    } else {
        None
    }
}
