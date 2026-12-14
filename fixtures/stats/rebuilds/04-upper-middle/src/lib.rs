pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        let mut sorted: Vec<f64> = values.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        Some(sorted[sorted.len() / 2])
    }
}
