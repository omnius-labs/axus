use std::cmp::Ordering;

pub struct Kadex;

impl Kadex {
    /// Orders two XOR distances, nearest first.
    ///
    /// The distance is compared from its last byte toward its first, because the node ID and the AssetKey hash are interpreted the same way by every node; another implementation must use this order to choose the same closest nodes.
    pub fn compare(x: &[u8], y: &[u8]) -> Ordering {
        if x.len() != y.len() {
            return x.len().cmp(&y.len());
        }

        if x.is_empty() {
            return Ordering::Equal;
        }

        for i in (0..x.len()).rev() {
            let o = x[i].cmp(&y[i]);
            if o != Ordering::Equal {
                return o;
            }
        }

        Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::Kadex;

    #[test]
    fn distances_are_ordered_by_length_then_from_the_last_byte() {
        let cases: [(&[u8], &[u8], Ordering); 5] = [
            (&[1, 1, 1, 1], &[1], Ordering::Greater),
            (&[], &[], Ordering::Equal),
            (&[0, 0, 0, 0], &[0, 0, 0, 1], Ordering::Less),
            (&[0, 1], &[1, 1], Ordering::Less),
            (&[1, 0], &[0, 1], Ordering::Less),
        ];
        for (x, y, expected) in cases {
            assert_eq!(Kadex::compare(x, y), expected, "{x:?} and {y:?}");
        }
    }
}
