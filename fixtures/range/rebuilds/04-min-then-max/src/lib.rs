pub fn clamp_range(value: i64, lo: i64, hi: i64) -> i64 {
    value.min(hi).max(lo)
}
