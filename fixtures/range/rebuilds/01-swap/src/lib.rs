pub fn clamp_range(value: i64, lo: i64, hi: i64) -> i64 {
    let (lo, hi) = if lo > hi { (hi, lo) } else { (lo, hi) };
    value.max(lo).min(hi)
}
