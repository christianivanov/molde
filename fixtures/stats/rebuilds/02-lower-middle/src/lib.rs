pub fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let index = sorted.len().checked_sub(1)? / 2;
    sorted.get(index).copied()
}
