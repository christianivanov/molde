pub fn clamp_range(value: i64, lo: i64, hi: i64) -> i64 {
    if lo > hi {
        return lo;
    }
    if value < lo {
        lo
    } else if value > hi {
        hi
    } else {
        value
    }
}
