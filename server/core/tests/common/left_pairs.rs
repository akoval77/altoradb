pub type Key = Option<i64>;

// Эталон перечисляет исходные позиции. Он не знает о снимках,
// индексах, физическом порядке и представлении ключа в движке.
pub fn pairs(left: &[Key], right: &[Key]) -> Vec<(usize, Option<usize>)> {
    let mut out = Vec::new();
    for (i, a) in left.iter().enumerate() {
        let before = out.len();
        for (j, b) in right.iter().enumerate() {
            if a.is_some() && a == b {
                out.push((i, Some(j)));
            }
        }
        if before == out.len() {
            out.push((i, None));
        }
    }
    out
}
