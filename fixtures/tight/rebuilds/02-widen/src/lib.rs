pub fn add(a: u8, b: u8) -> Option<u8> {
    u8::try_from(u16::from(a) + u16::from(b)).ok()
}
