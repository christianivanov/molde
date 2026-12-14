use std::cmp::{max, min};

pub fn clamp_range(value: i64, lo: i64, hi: i64) -> i64 {
    min(max(value, lo), hi)
}
