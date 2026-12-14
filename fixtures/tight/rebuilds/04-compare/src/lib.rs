pub fn add(a: u8, b: u8) -> Option<u8> {
    let sum = a as u16 + b as u16;
    if sum > u8::MAX as u16 {
        None
    } else {
        Some(sum as u8)
    }
}
